//! The console's audio hardware (`AcpHal.dll`):
//!
//! * the APU heap: host memory with 32-bit device addresses;
//! * SHAPE context arrays allocated from it;
//! * the audio coprocessor's command and message queues, where every
//!   command completes at once and is acknowledged as the hardware would;
//! * the XMA decoder: enabled XMA contexts are decoded on a thread of ours
//!   into their output rings, like the hardware does.
//!
//! SHAPE's other units (rate conversion, EQ, filters, mixing through
//! flowgraphs) are not emulated, so voices that need them stay silent.
//! Mixed audio leaves through the host's WASAPI, which titles and
//! middleware reach through COM like on PC. fmod's console build sets up
//! the coprocessor inside `System_Create` and waits there for its first
//! command to be acknowledged; the title uses only XMA contexts.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::array;
use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::slice;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard};
use std::thread;
use std::thread::Builder;
use std::time::{Duration, Instant};

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

/// Measures how long `Sleep(1)` takes in diagnostics builds (1 ms vs 15.6 ms).
#[cfg(feature = "diagnostics")]
pub fn timing_probe() {
    if !tracing::enabled!(tracing::Level::TRACE) {
        return;
    }
    let _ = Builder::new().name("velo timing probe".into()).spawn(|| {
        loop {
            thread::sleep(Duration::from_secs(1));
            let location = Instant::now();
            // SAFETY: plain wait.
            unsafe { windows_sys::Win32::System::Threading::Sleep(1) };
            let ms = location.elapsed().as_secs_f32() * 1000.0;
            tracing::trace!(ms, "Sleep(1): took");
        }
    });
}

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|error| error.into_inner())
}

// The APU heap.

/// Owns a heap allocation until both the address mapping and all in-progress
/// audio accesses have released it.
struct Backing {
    ptr: *mut u8,
    layout: Layout,
    locked: bool,
}

// SAFETY: Backing owns the allocation. Access to individual regions still
// follows the XMA command and ring ownership rules.
unsafe impl Send for Backing {}
unsafe impl Sync for Backing {}

impl Drop for Backing {
    fn drop(&mut self) {
        if self.locked {
            unlock_audio_pages(self.ptr, self.layout.size());
        }
        // SAFETY: this is the exact layout used in heap_alloc.
        unsafe { std::alloc::dealloc(self.ptr, self.layout) };
    }
}

struct Block {
    size: usize,
    apu: u32,
    backing: Arc<Backing>,
    /// From the non-cached heap (APU_ALLOC_NONCACHED).
    non_cached: bool,
}

struct Heap {
    /// By host address.
    blocks: BTreeMap<usize, Block>,
    /// Host address by device address.
    by_apu: BTreeMap<u32, usize>,
    /// Free device address ranges, start to end, merged with neighbours.
    free: BTreeMap<u32, u32>,
    /// Set by `ApuCreateHeap` or the first allocation: the heap exists.
    created: bool,
    /// The cached and non-cached sizes `ApuCreateHeap` was given (0 for a
    /// heap made by the first allocation).
    sizes: [u32; 2],
}

static HEAP: Mutex<Heap> = Mutex::new(Heap {
    blocks: BTreeMap::new(),
    by_apu: BTreeMap::new(),
    free: BTreeMap::new(),
    created: false,
    sizes: [0; 2],
});

/// Device addresses start above 0, which means "none" to titles.
const APU_BASE: u32 = 0x0001_0000;

impl Heap {
    /// First fit in the free ranges.
    fn take(&mut self, size: u32, alignment: u32) -> Option<u32> {
        if self.free.is_empty() && !self.created {
            self.free.insert(APU_BASE, u32::MAX);
        }
        self.created = true;
        let (begin, finish, apu) = self.free.iter().find_map(|(&begin, &finish)| {
            let apu = begin.checked_next_multiple_of(alignment)?;
            (apu.checked_add(size)? <= finish).then_some((begin, finish, apu))
        })?;
        self.free.remove(&begin);
        if begin < apu {
            self.free.insert(begin, apu);
        }
        if apu + size < finish {
            self.free.insert(apu + size, finish);
        }
        Some(apu)
    }

    fn give_back(&mut self, mut begin: u32, mut finish: u32) {
        if let Some((&earlier, &before_end)) = self.free.range(..begin).next_back()
            && before_end == begin
        {
            self.free.remove(&earlier);
            begin = earlier;
        }
        if let Some(after_end) = self.free.remove(&finish) {
            finish = after_end;
        }
        self.free.insert(begin, finish);
    }
}

/// Why the APU heap could not give a block.
#[derive(Debug)]
enum HeapRefusal {
    /// No free device-address range fits the request.
    NoDeviceRange { size: usize, align: usize },
    /// The host allocator returned null for the block.
    HostAllocator { len_bytes: usize },
}

impl HeapRefusal {
    /// Reports the refusal. Called with no lock held: a host refusal is
    /// written to `crashes.log`, so its cause is on record if the title fails
    /// after it.
    fn report(&self) {
        match *self {
            Self::NoDeviceRange { size, align } => tracing::warn!(
                size,
                align,
                "no free APU device-address range fits the request"
            ),
            Self::HostAllocator { len_bytes } => {
                tracing::warn!(len_bytes, "host allocator refused APU heap allocation")
            }
        }
    }
}

/// Zeroed host memory and its device address.
fn heap_alloc(
    size: usize,
    alignment: usize,
    non_cached: bool,
) -> Result<(*mut u8, u32), HeapRefusal> {
    let earlier = (size >= 32 << 20).then(private_working_set);
    let mut heap = lock(&HEAP);
    let fit = Layout::from_size_align(size.max(1), alignment.max(16))
        .ok()
        .and_then(|layout| {
            let apu = heap.take(u32::try_from(layout.size()).ok()?, alignment as u32)?;
            Some((layout, apu))
        });
    let Some((layout, apu)) = fit else {
        return Err(HeapRefusal::NoDeviceRange {
            size,
            align: alignment,
        });
    };
    // SAFETY: non-zero size.
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
    if ptr.is_null() {
        heap.give_back(apu, apu + layout.size() as u32);
        return Err(HeapRefusal::HostAllocator {
            len_bytes: layout.size(),
        });
    }
    let locked = lock_audio_pages(ptr, layout.size());
    heap.blocks.insert(
        ptr as usize,
        Block {
            size,
            apu,
            non_cached,
            backing: Arc::new(Backing {
                ptr,
                layout,
                locked,
            }),
        },
    );
    heap.by_apu.insert(apu, ptr as usize);
    drop(heap);
    // The big ones are named in the log: they are the title's audio memory
    // given out of our allocator, which the memory line counts as ours.
    if let Some(earlier) = earlier {
        let delta = residency_delta(earlier, private_working_set());
        tracing::info!(
            mb = size >> 20,
            at = ?ptr,
            locked,
            private_ws_delta_mb = delta.map(|(_, bytes)| bytes / (1 << 20)),
            counter = delta.map(|(counter, _)| counter),
            "audio memory for the title from our allocator"
        );
    }
    Ok((ptr, apu))
}

type WorkingSetSample = (&'static str, u64);

fn residency_delta(
    earlier: Option<WorkingSetSample>,
    later: Option<WorkingSetSample>,
) -> Option<(&'static str, i64)> {
    let ((counter, earlier), (after_counter, later)) = (earlier?, later?);
    (counter == after_counter).then(|| (counter, later as i64 - earlier as i64))
}

#[cfg(windows)]
fn private_working_set() -> Option<WorkingSetSample> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        _page_faults: u32,
        _sizes: [usize; 6],
        pagefile: usize,
        _peak_pagefile: usize,
        _private_usage: usize,
        private_working_set: usize,
        _shared_commit: u64,
    }
    let mut counters = Counters {
        cb: size_of::<Counters>() as u32,
        ..Default::default()
    };
    let filled = unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), counters.cb)
    } != 0;
    if filled && counters.private_working_set != 0 {
        return Some(("private_ws", counters.private_working_set as u64));
    }
    counters = Counters {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    let filled = unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), counters.cb)
    } != 0;
    filled.then_some(("pagefile", counters.pagefile as u64))
}

#[cfg(not(windows))]
fn private_working_set() -> Option<WorkingSetSample> {
    None
}

fn heap_free(pointer: *mut u8) {
    let block = {
        let mut heap = lock(&HEAP);
        let Some(block) = heap.blocks.remove(&(pointer as usize)) else {
            return;
        };
        heap.by_apu.remove(&block.apu);
        heap.give_back(block.apu, block.apu + block.backing.layout.size() as u32);
        block
    };
    drop(block);
}

/// An opt-in `VELO_*` switch: set (`1`, `on`, `true`) means on; unset, `0`,
/// `off` or `false` means off.
fn env_switch_on(name: &str) -> bool {
    match env::var(name) {
        Ok(v) => {
            let trim_result = v.trim();
            !trim_result.is_empty()
                && trim_result != "0"
                && !trim_result.eq_ignore_ascii_case("off")
                && !trim_result.eq_ignore_ascii_case("false")
        }
        Err(_) => false,
    }
}

/// Whether a `VELO_*` switch, given as the environment would return it, is on.
#[cfg(test)]
fn env_switch_on_value(variable: Option<&str>) -> bool {
    match variable {
        Some(this_variable) => {
            let trim_result = this_variable.trim();
            !trim_result.is_empty()
                && trim_result != "0"
                && !trim_result.eq_ignore_ascii_case("off")
                && !trim_result.eq_ignore_ascii_case("false")
        }
        None => false,
    }
}

/// Whether APU heap blocks stay in the process's working set
/// (`VELO_AUDIO_LOCK=1`: yes). The title's XMA input and rings live on this
/// heap; when a long session has paged most of velo's committed memory out,
/// a burst of new voices (a camera move) waits on those pages and the mixer
/// misses its deadline, which is heard as crackle. Locking the heap keeps
/// those pages resident. Off until asked; at most 1 GiB is locked.
fn audio_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_switch_on("VELO_AUDIO_LOCK"))
}

/// Locked APU heap bytes so far (`VELO_AUDIO_LOCK`).
static AUDIO_LOCKED: AtomicUsize = AtomicUsize::new(0);
const AUDIO_LOCK_CAP: usize = 1 << 30;

/// Holds a newly allocated APU heap block in the working set; false if the
/// switch is off, the cap is full, or Windows refused.
fn lock_audio_pages(pointer: *mut u8, size: usize) -> bool {
    if !audio_lock() || size == 0 {
        return false;
    }
    let held = AUDIO_LOCKED.load(Ordering::Relaxed);
    if held.saturating_add(size) > AUDIO_LOCK_CAP {
        tracing::warn!(size, held, "audio heap block not locked: 1 GiB cap");
        return false;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Memory::VirtualLock;
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, GetProcessWorkingSetSize, SetProcessWorkingSetSize,
        };
        // Grow the working-set quota so VirtualLock can keep these pages.
        let process = unsafe { GetCurrentProcess() };
        let (mut minimum, mut maximum) = (0usize, 0usize);
        // SAFETY: this process, and two outputs for its working-set quota.
        let actual = unsafe { GetProcessWorkingSetSize(process, &mut minimum, &mut maximum) } != 0;
        if actual {
            let need = size.saturating_mul(2).max(64 << 20);
            let minimum = minimum.saturating_add(need);
            let maximum = maximum.max(minimum).saturating_add(need);
            // SAFETY: this process; the sizes are the current quota plus the block.
            unsafe { SetProcessWorkingSetSize(process, minimum, maximum) };
        }
        // SAFETY: a heap block we just allocated, of `size` bytes.
        let succeeded = unsafe { VirtualLock(pointer.cast(), size) } != 0;
        if succeeded {
            AUDIO_LOCKED.fetch_add(size, Ordering::Relaxed);
            if size >= 1 << 20 {
                tracing::info!(
                    mb = size >> 20,
                    "audio heap kept in the working set (VELO_AUDIO_LOCK)"
                );
            }
        } else {
            tracing::warn!(size, "VirtualLock of an audio heap block was refused");
        }
        succeeded
    }
    #[cfg(not(windows))]
    {
        let _ = pointer;
        false
    }
}

fn unlock_audio_pages(pointer: *mut u8, size: usize) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Memory::VirtualUnlock;
        // SAFETY: a block `lock_audio_pages` held with VirtualLock.
        unsafe { VirtualUnlock(pointer.cast(), size) };
        AUDIO_LOCKED.fetch_sub(size, Ordering::Relaxed);
    }
    #[cfg(not(windows))]
    {
        let _ = (pointer, size);
    }
}

/// Sizes the heap once, before anything is allocated from it. The console
/// reserves both parts up front; we allocate per block, so the sizes only
/// decide whether the call is valid.
// shortcut: the cached and non-cached sizes are not enforced as limits;
// enforce them if a title relies on running out.
pub extern "system" fn ApuCreateHeap(cached: u32, non_cached: u32) -> HRESULT {
    const ALREADY_ALLOCATED: HRESULT = 0x8ACA_0001_u32 as i32;
    if cached == 0 {
        return E_INVALIDARG;
    }
    let mut heap = lock(&HEAP);
    if heap.created {
        return ALREADY_ALLOCATED;
    }
    heap.created = true;
    heap.sizes = [cached, non_cached];
    heap.free.insert(APU_BASE, u32::MAX);
    S_OK
}

/// The host address of a device address, null outside the heap.
pub extern "system" fn ApuMapApuAddress(apu: u32) -> *mut c_void {
    heap_unmap(apu).map_or(ptr::null_mut(), |value| value.cast())
}

/// The device address of any byte of a heap block, 0 elsewhere.
fn heap_map(pointer: usize) -> u32 {
    let heap = lock(&HEAP);
    match heap.blocks.range(..=pointer).next_back() {
        Some((&begin, block)) if pointer < begin + block.size.max(1) => {
            block.apu + (pointer - begin) as u32
        }
        _ => 0,
    }
}

/// The host address of a device address, if a heap block holds it.
fn heap_unmap(apu: u32) -> Option<*mut u8> {
    let heap = lock(&HEAP);
    let (&begin, &host) = heap.by_apu.range(..=apu).next_back()?;
    let block = &heap.blocks[&host];
    (apu < begin.saturating_add(block.size.max(1) as u32))
        .then(|| (host + (apu - begin) as usize) as *mut u8)
}

fn heap_range_fits(size: usize, displacement: usize, length: usize) -> bool {
    displacement
        .checked_add(length)
        .is_some_and(|finish| finish <= size)
}

struct HeapSlice {
    _backing: Arc<Backing>,
    ptr: *mut u8,
    len: usize,
}

impl HeapSlice {
    /// The caller must hold the title's ownership of the bytes for this read.
    unsafe fn as_bytes(&self) -> &[u8] {
        // SAFETY: checked range, retained allocation, and caller ownership.
        unsafe { slice::from_raw_parts(self.ptr, self.len) }
    }

    /// The caller must hold exclusive ownership of the bytes for this write.
    unsafe fn as_bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: checked range, retained allocation, and caller ownership.
        unsafe { slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

fn heap_slice(apu: u32, length: usize) -> Option<HeapSlice> {
    let heap = lock(&HEAP);
    let (&begin, &host) = heap.by_apu.range(..=apu).next_back()?;
    let block = &heap.blocks[&host];
    let displacement = (apu - begin) as usize;
    heap_range_fits(block.size, displacement, length).then(|| HeapSlice {
        _backing: Arc::clone(&block.backing),
        // SAFETY: the checked range fits inside this allocation.
        ptr: unsafe { block.backing.ptr.add(displacement) },
        len: length,
    })
}

pub extern "system" fn ApuAlloc(
    output: *mut *mut c_void,
    apu: *mut u32,
    size: u32,
    alignment: u32,
    flag_bits: u32,
) -> HRESULT {
    if output.is_null() || size == 0 || alignment < 4 || !alignment.is_power_of_two() {
        return E_INVALIDARG;
    }
    const NON_CACHED: u32 = 2;
    let (pointer, address) = match heap_alloc(
        size as usize,
        alignment as usize,
        flag_bits & NON_CACHED != 0,
    ) {
        Ok(block) => block,
        Err(refusal) => {
            refusal.report();
            return E_OUTOFMEMORY;
        }
    };
    // SAFETY: checked non-null; optional out parameter checked below.
    unsafe {
        output.write(pointer.cast());
        if !apu.is_null() {
            apu.write(address);
        }
    }
    S_OK
}

/// `ApuHeapState`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ApuHeapState {
    pub bytes_free: u32,
    pub bytes_allocated: u32,
    pub bytes_lost: u32,
    pub largest_free_block: u32,
    pub allocations: u32,
}

/// `ApuHeapGetState(state out, APU_ALLOC_CACHED or _NONCACHED)`: what the
/// title allocated from that heap; free is what is left of the size it
/// created the heap with (nothing for a heap made by the first
/// allocation), lost what blocks were rounded up by.
// shortcut: blocks are separate host allocations, so the free space is one
// block, as large as all of it.
pub extern "system" fn ApuHeapGetState(
    current_state: *mut ApuHeapState,
    flag_bits: u32,
) -> HRESULT {
    const NOT_ALLOCATED: HRESULT = 0x8ACA_0002_u32 as i32;
    let non_cached = match flag_bits {
        1 => false,
        2 => true,
        _ => return E_INVALIDARG,
    };
    if current_state.is_null() {
        return E_INVALIDARG;
    }
    let heap = lock(&HEAP);
    if !heap.created {
        return NOT_ALLOCATED;
    }
    let mut apu_heap_state = ApuHeapState::default();
    let mut consumed = 0u64;
    for block in heap
        .blocks
        .values()
        .filter(|this_block| this_block.non_cached == non_cached)
    {
        apu_heap_state.allocations += 1;
        apu_heap_state.bytes_allocated = apu_heap_state
            .bytes_allocated
            .saturating_add(block.size as u32);
        apu_heap_state.bytes_lost = apu_heap_state
            .bytes_lost
            .saturating_add((block.backing.layout.size() - block.size) as u32);
        consumed += block.backing.layout.size() as u64;
    }
    apu_heap_state.bytes_free =
        u64::from(heap.sizes[usize::from(non_cached)]).saturating_sub(consumed) as u32;
    apu_heap_state.largest_free_block = apu_heap_state.bytes_free;
    // SAFETY: checked non-null.
    unsafe { current_state.write(apu_heap_state) };
    S_OK
}

pub extern "system" fn ApuFree(pointer: *mut c_void) {
    heap_free(pointer.cast());
}

pub extern "system" fn ApuMapVirtualAddress(pointer: *const c_void) -> u32 {
    heap_map(pointer as usize)
}

pub extern "system" fn ApuIsVirtualAddressValid(pointer: *const c_void, alignment: u32) -> bool {
    let apu = heap_map(pointer as usize);
    apu != 0 && (alignment == 0 || apu.is_multiple_of(alignment))
}

// SHAPE context arrays.

/// Six counts (rate conversion, EQ/compression, filter/volume, DMA, XMA,
/// PCM), then the six arrays and their device addresses.
#[repr(C, packed)]
pub struct ShapeContexts {
    counts: [u32; 6],
    arrays: [*mut c_void; 6],
    apu: [u32; 6],
}

/// Bytes per context: rate conversion, DMA and XMA as fmod clears them;
/// the others (not seen yet) get a generous upper bound.
const CONTEXT_BYTES: [usize; 6] = [32, 256, 256, 16, 64, 256];

static CONTEXTS: Mutex<Option<[usize; 6]>> = Mutex::new(None);

pub extern "system" fn AcpHalAllocateShapeContexts(contexts: *mut ShapeContexts) -> HRESULT {
    if contexts.is_null() {
        return E_INVALIDARG;
    }
    let mut allocated = lock(&CONTEXTS);
    if allocated.is_some() {
        return E_FAIL;
    }
    // SAFETY: the title passes its request; packed fields are copied out.
    let counts = unsafe { std::ptr::addr_of!((*contexts).counts).read_unaligned() };
    let mut arrays: [*mut c_void; 6] = [ptr::null_mut(); 6];
    let mut addresses = [0u32; 6];
    for index in 0..6 {
        if counts[index] == 0 {
            continue;
        }
        let (pointer, apu) =
            match heap_alloc(counts[index] as usize * CONTEXT_BYTES[index], 256, false) {
                Ok(block) => block,
                Err(refusal) => {
                    arrays
                        .iter()
                        .for_each(|&this_array| heap_free(this_array.cast()));
                    drop(allocated);
                    refusal.report();
                    return E_OUTOFMEMORY;
                }
            };
        (arrays[index], addresses[index]) = (pointer.cast(), apu);
    }
    // SAFETY: as above.
    unsafe {
        std::ptr::addr_of_mut!((*contexts).arrays).write_unaligned(arrays);
        std::ptr::addr_of_mut!((*contexts).apu).write_unaligned(addresses);
    }
    *allocated = Some(arrays.map(|this_array| this_array as usize));
    let mut xma = XMA.write().unwrap_or_else(|error| error.into_inner());
    xma.array = arrays[4] as usize;
    xma.slots = (0..counts[4]).map(|_| Slot::default()).collect();
    *lock(&BUFFERS) = (0..counts[4])
        .map(|_| new_buffers(tuning().lead_ms))
        .collect();
    S_OK
}

pub extern "system" fn AcpHalReleaseShapeContexts() -> HRESULT {
    match lock(&CONTEXTS).take() {
        Some(arrays) => {
            *XMA.write().unwrap_or_else(|error| error.into_inner()) = Xma::EMPTY;
            *lock(&BUFFERS) = Vec::new();
            lock(&CARRIES).kept.clear();
            arrays.iter().for_each(|&array| heap_free(array as *mut u8));
            S_OK
        }
        None => E_FAIL,
    }
}

// The XMA decoder.
//
// An XMA context (16 words in the shared context array) names up to two
// input buffers of 2 KiB packets, a ring of 256-byte output blocks the
// hardware fills with 16-bit PCM, and the read offset the title advances
// by command. Words and bit fields, as titles write them:
// 0: input 0 size in packets (0-11), loop count (12-19, 255 forever),
//    valid inputs (20-21), output size in blocks (22-26), write block
//    (27-31, hardware);
// 1: input 1 size (0-11), loop end subframe (12-13), loop start subframes
//    to skip (17-19), subframes to skip at the start (24-26), sample rate
//    (27-28: 24, 32, 44.1, 48 kHz), stereo (29), output writable (31);
// 2: read position in bits (0-25), error status (26-30), error (31);
// 3: loop start in bits (0-25); 4: loop end in bits (0-25), current input
//    (31); 5, 6: input addresses; 7: output address; 8: overlap buffer;
//    9: read block (0-4).
// Titles read back only the write block, "writable" and the read block,
// and take whatever lies between read and write.
//
// The overlap buffer (word 8) is how one voice's consecutive contexts go
// on from each other: the title copies it from one to the next. A context
// with one keeps what its decoder carries when its input runs out, instead
// of flushing it into the output; a context enabled with one written so
// goes on from it, so the seam is not decoded from a cold state.
//
// The title sizes the buffer for the hardware's own state, which need not
// hold our decoder's carry (half a frame per channel, about 1 KiB stereo):
// writing it all could run past the buffer into the title's memory, or not
// fit the buffer's heap block and be lost. So the carry itself stays with
// us, and the buffer holds only a small marker naming it
// (`CARRY_MARK_BYTES`): whether the title passes the buffer's address on or
// copies its bytes, the marker reaches the next context.
//
// shortcut: a voice that ends on a context with an overlap buffer loses
// its last half frame (5 ms at 48 kHz), which the next context would have
// added to.

use velo_formats::xma;

const ENABLE_XMA: u32 = 5;
const ENABLE_XMAS: u32 = 6;
const DISABLE_XMA: u32 = 7;
const DISABLE_XMAS: u32 = 8;
const ADVANCE_XMA_READ: u32 = 18;

const BLOCK_BYTES: usize = 256;
const SAMPLES_PER_BLOCK: usize = BLOCK_BYTES / 2;
/// Error status: the input ran out.
const INPUT_INVALID: u32 = 4;

/// The marker in an overlap buffer: a tag, the channel count, three bytes
/// unused, then the key of the carry we keep for it.
const CARRY_TAG: [u8; 4] = *b"VXO2";
const CARRY_MARK_BYTES: usize = 16;
/// Carries kept at most; past this the oldest go (a voice that never went
/// on from its buffer).
const CARRIES_KEPT: usize = 1024;

/// The carries named by overlap-buffer markers, by key; keys only grow, so
/// the first is the oldest.
struct Carries {
    next: u64,
    kept: BTreeMap<u64, xma::Carry>,
}

static CARRIES: Mutex<Carries> = Mutex::new(Carries {
    next: 1,
    kept: BTreeMap::new(),
});

/// The key a marker names, if `bytes` hold one for `channels`.
fn carry_mark(raw_bytes: &[u8], channels: usize) -> Option<u64> {
    (raw_bytes[..4] == CARRY_TAG && usize::from(raw_bytes[4]) == channels)
        .then(|| u64::from_le_bytes(raw_bytes[8..16].try_into().unwrap()))
}

/// Keeps what `decoder` carries for the context's overlap buffer: whether
/// it was kept (there is a buffer, in the heap, with room for the marker).
fn save_carry(context: ContextWords, decoder: &xma::Decoder) -> bool {
    let address = context.get(8);
    let channels = decoder.channels();
    if address == 0 {
        return false;
    }
    let Some(mut output) = heap_slice(address, CARRY_MARK_BYTES) else {
        return false;
    };
    let mut carries = lock(&CARRIES);
    // SAFETY: marker reads and writes in the HLE are serialized by CARRIES.
    let bytes_mut = unsafe { output.as_bytes_mut() };
    // A marker already there names a carry nobody went on from: replaced.
    if let Some(previous) = carry_mark(bytes_mut, channels) {
        carries.kept.remove(&previous);
    }
    let lookup_key = carries.next;
    carries.next += 1;
    carries.kept.insert(lookup_key, decoder.carry());
    while carries.kept.len() > CARRIES_KEPT {
        carries.kept.pop_first();
    }
    bytes_mut[..4].copy_from_slice(&CARRY_TAG);
    bytes_mut[4] = channels as u8;
    bytes_mut[5..8].fill(0);
    bytes_mut[8..16].copy_from_slice(&lookup_key.to_le_bytes());
    true
}

/// A decoder that goes on from the carry the context's overlap buffer
/// names, if a context of the same channels kept one there; the marker is
/// cleared and the carry dropped, so a buffer is gone on from once.
fn resume_carry(context: ContextWords, channels: usize, rate: u32) -> Option<xma::Decoder> {
    let address = context.get(8);
    if address == 0 {
        return None;
    }
    let mut memory = heap_slice(address, CARRY_MARK_BYTES)?;
    let mut carries = lock(&CARRIES);
    // SAFETY: marker reads and writes in the HLE are serialized by CARRIES.
    let raw_bytes = unsafe { memory.as_bytes_mut() };
    let lookup_key = carry_mark(raw_bytes, channels)?;
    raw_bytes[..4].fill(0);
    let carry = carries.kept.remove(&lookup_key)?;
    drop(carries);
    let mut decoder = xma::Decoder::new(channels, rate);
    decoder.resume(&carry).then_some(decoder)
}

/// XMA ring-keeping switches:
/// - `VELO_AUDIO_BUFFER_MS=<ms>` (default 60 ms at runtime, 0 in tests; max 500):
///   keeps PCM decoded ahead of each voice's output ring and refills freed ring
///   blocks immediately inside `advance_read` via non-blocking `try_lock`.
/// - `VELO_XMA_HOLD_MS=<ms>` (fallback `VELO_XMA_STARVE_MS`, default 300 ms at
///   runtime, 0 in tests; max 1000): holds decoder overlap state when both
///   compressed inputs run dry before flushing the tail and marking `ended`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tuning {
    lead_ms: u32,
    hold_ms: u32,
}

const DEFAULT_AUDIO_BUFFER_MS: u32 = 60;
const MAX_AUDIO_BUFFER_MS: u32 = 500;
const DEFAULT_XMA_HOLD_MS: u32 = 300;
const MAX_XMA_HOLD_MS: u32 = 1000;

/// Milliseconds from a switch: `default` when unset or invalid, clamped to `max`.
fn parse_ms(value: Option<&str>, default: u32, maximum: u32) -> u32 {
    value
        .and_then(|this_value| this_value.trim().parse::<u32>().ok())
        .unwrap_or(default)
        .min(maximum)
}

fn resolve_lead_ms(buffer_environment: Option<&str>, default: u32) -> u32 {
    parse_ms(buffer_environment, default, MAX_AUDIO_BUFFER_MS)
}

fn resolve_hold_ms(
    hold_environment: Option<&str>,
    starve_environment: Option<&str>,
    default: u32,
) -> u32 {
    if let Some(millis) = hold_environment
        .and_then(|this_hold_environment| this_hold_environment.trim().parse::<u32>().ok())
    {
        return millis.min(MAX_XMA_HOLD_MS);
    }
    parse_ms(starve_environment, default, MAX_XMA_HOLD_MS)
}

fn tuning() -> Tuning {
    static TUNING: OnceLock<Tuning> = OnceLock::new();
    *TUNING.get_or_init(|| {
        let (default_lead, default_hold) = if cfg!(test) {
            (0, 0)
        } else {
            (DEFAULT_AUDIO_BUFFER_MS, DEFAULT_XMA_HOLD_MS)
        };
        let lead_environment = env::var("VELO_AUDIO_BUFFER_MS").ok();
        let hold_environment = env::var("VELO_XMA_HOLD_MS").ok();
        let starve_environment = env::var("VELO_XMA_STARVE_MS").ok();
        let tuning = Tuning {
            lead_ms: resolve_lead_ms(lead_environment.as_deref(), default_lead),
            hold_ms: resolve_hold_ms(
                hold_environment.as_deref(),
                starve_environment.as_deref(),
                default_hold,
            ),
        };
        tracing::info!(
            buffer_ms = tuning.lead_ms,
            hold_ms = tuning.hold_ms,
            "XMA ring keeping (VELO_AUDIO_BUFFER_MS / VELO_XMA_HOLD_MS / VELO_XMA_STARVE_MS)"
        );
        tuning
    })
}

/// Samples per channel in `ms` at `rate`.
fn lead_samples(rate: u32, millis: u32) -> usize {
    rate as usize * millis as usize / 1000
}

type VoiceBuffers = (VecDeque<i16>, Vec<i16>, Vec<u8>);

/// Scratch buffers pooled across XMA context disable/enable cycles so voice
/// creation on the mixer thread avoids repeated heap allocations.
static BUFFERS: Mutex<Vec<VoiceBuffers>> = Mutex::new(Vec::new());

fn new_buffers(lead_millis: u32) -> VoiceBuffers {
    let lead = lead_samples(48_000, lead_millis);
    let samples = 2 * (lead + 2 * (xma::FRAME_SAMPLES + SAMPLES_PER_BLOCK));
    (
        VecDeque::with_capacity(samples),
        Vec::with_capacity(2 * xma::FRAME_SAMPLES),
        // The encoded frame length is a 15-bit bit count.
        Vec::with_capacity(1 << (15 - 3)),
    )
}

fn take_buffers(pool: &Mutex<Vec<VoiceBuffers>>, lead_millis: u32) -> VoiceBuffers {
    let buffers = lock(pool).pop();
    buffers.unwrap_or_else(|| new_buffers(lead_millis))
}

fn give_buffers(pool: &Mutex<Vec<VoiceBuffers>>, buffers: VoiceBuffers) {
    let mut spare = lock(pool);
    if spare.len() < spare.capacity() {
        spare.push(buffers);
    }
}

struct Voice {
    decoder: Option<xma::Decoder>,
    pcm: VecDeque<i16>,
    /// Persistent scratch buffers reused across decoded frames and flushes.
    scratch: Vec<i16>,
    frame_buf: Vec<u8>,
    /// Within-packet frame index cache for O(1) sequential XMA reads.
    frame_cursor: xma::PacketCursor,
    /// Samples per channel still to drop (start or loop subframe skips).
    skip: usize,
    ended: bool,
    /// When the voice ran out of valid input while waiting for a late refill.
    starved_since: Option<Instant>,
    trace: Trace,
}

impl Voice {
    fn from_buffers(
        (mut pcm, mut scratch, mut frame_buffer): VoiceBuffers,
        decoder: Option<xma::Decoder>,
        skip: usize,
    ) -> Self {
        pcm.clear();
        scratch.clear();
        frame_buffer.clear();
        Self {
            decoder,
            pcm,
            scratch,
            frame_buf: frame_buffer,
            frame_cursor: xma::PacketCursor::default(),
            skip,
            ended: false,
            starved_since: None,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
            },
        }
    }

    fn into_buffers(self) -> VoiceBuffers {
        (self.pcm, self.scratch, self.frame_buf)
    }
}

const SLOT_INACTIVE: u8 = 0;
const SLOT_ACTIVE: u8 = 1;
const SLOT_DRAINED: u8 = 2;

/// What a voice did, for the debug log when it is disabled.
struct Trace {
    since: Instant,
    /// Samples per channel written to the ring.
    produced: usize,
    frames: u32,
    bad_frames: u32,
    /// The loudest sample written.
    peak: i16,
    /// Milliseconds after enabling when the input ran out.
    ended_ms: Option<u128>,
}

/// Counts read commands independently of the decoder's state.
#[derive(Clone, Copy, Default)]
struct Taken {
    blocks: usize,
    takes: u32,
    partial_takes: u32,
}

/// The mixer's read command must not wait for decoding: it only takes
/// `ring`, held only for live context snapshots and masked word updates.
/// All Rust accesses to shared context words use it; volatile alone does
/// not synchronize a read with the mixer's writes. Decoding uses a local
/// snapshot. A decoder pass takes `voice` for one block before moving to
/// the next context, so an empty voice gets a turn before another is filled.
/// When both locks are needed, take `voice` before `ring`.
/// Scheduling ported from the 67a25de source snapshot; decoder semantics,
/// overlap carry, input refill and ring-boundary fixes remain ours.
#[derive(Default)]
struct Slot {
    voice: Mutex<Option<Voice>>,
    ring: Mutex<Taken>,
    /// Lock-free state (`SLOT_INACTIVE` / `SLOT_ACTIVE` / `SLOT_DRAINED`) so
    /// `pump` and `voice_log` skip idle slots without locking `voice`.
    state: AtomicU8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PumpWait {
    Idle,
    Active { sleep_ms: u64 },
}

impl PumpWait {
    fn poll_at_most(&mut self, sleep_millis: u64) {
        *self = Self::Active {
            sleep_ms: match *self {
                Self::Idle => sleep_millis,
                Self::Active { sleep_ms: prior } => prior.min(sleep_millis),
            },
        };
    }
}

/// Use published output as the deadline. Queued PCM still needs a producer
/// turn when the mixer cannot take the voice lock.
fn ring_wait_ms(context: Context, _ring: &MutexGuard<'_, Taken>) -> u64 {
    let word0 = context.get(0);
    let word1 = context.get(1);
    let size = (word0 >> 22) & 31;
    if size == 0 {
        return 2;
    }
    let write = (word0 >> 27) % size;
    let read = (context.get(9) & 31) % size;
    let prepared = if write == read && word1 >> 31 == 0 {
        size
    } else {
        (write + size - read) % size
    };
    let lead_millis = u64::from(prepared) * SAMPLES_PER_BLOCK as u64 * 1000
        / (u64::from(xma_rate(word1)) * xma_channels(word1) as u64);
    match lead_millis {
        0..=3 => 1,
        4..=15 => 2,
        16..=19 => 4,
        _ => 8,
    }
}

struct Xma {
    /// Host address of the context array.
    array: usize,
    /// One entry per context, with separate decoding and ring locks.
    slots: Vec<Slot>,
}

impl Xma {
    const EMPTY: Xma = Xma {
        array: 0,
        slots: Vec::new(),
    };
}

/// Written only when the context arrays are allocated or released.
static XMA: RwLock<Xma> = RwLock::new(Xma::EMPTY);

fn xma() -> RwLockReadGuard<'static, Xma> {
    XMA.read().unwrap_or_else(|error| error.into_inner())
}

/// A context's words in title memory.
#[derive(Clone, Copy)]
struct Context(*mut u32);

impl Context {
    fn get(self, data_word: usize) -> u32 {
        // SAFETY: 64-byte contexts contain aligned 32-bit words; the XMA read
        // guard keeps the array alive throughout each command and decode pass.
        unsafe { AtomicU32::from_ptr(self.0.add(data_word)) }.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn set(self, data_word: usize, value: u32) {
        // SAFETY: same aligned context word as in `get`.
        unsafe { AtomicU32::from_ptr(self.0.add(data_word)) }.store(value, Ordering::Release);
    }

    fn field(self, data_word: usize, shift: u32, bit_pattern: u32) -> u32 {
        (self.get(data_word) >> shift) & ((1 << bit_pattern) - 1)
    }

    fn set_field(self, data_word: usize, shift: u32, bit_pattern: u32, value: u32) {
        let bit_mask = ((1u32 << bit_pattern) - 1) << shift;
        // The title can refill an input while the decoder publishes a write
        // cursor in the same word. Preserve fields changed since our load.
        // SAFETY: same aligned context word as in `get`.
        let cell = unsafe { AtomicU32::from_ptr(self.0.add(data_word)) };
        let _ = cell.fetch_update(Ordering::AcqRel, Ordering::Acquire, |previous| {
            Some((previous & !bit_mask) | ((value << shift) & bit_mask))
        });
    }

    /// The caller holds this slot's ring lock. Copying all words here
    /// also makes diagnostic reads use the same synchronization protocol.
    fn snapshot(self, _ring: &MutexGuard<'_, Taken>) -> ContextWords {
        ContextWords(array::from_fn(|data_word| self.get(data_word)))
    }
}

/// A worker's private view of the shared words, captured under `ring`.
/// Different fields in a word are still the same memory location: the
/// mixer's writable-bit update conflicts with an unguarded format read.
#[derive(Clone, Copy)]
struct ContextWords([u32; 16]);

impl ContextWords {
    fn get(&self, data_word: usize) -> u32 {
        self.0[data_word]
    }

    fn field(&self, data_word: usize, shift: u32, bit_pattern: u32) -> u32 {
        (self.get(data_word) >> shift) & ((1 << bit_pattern) - 1)
    }

    fn set_field(&mut self, data_word: usize, shift: u32, bit_pattern: u32, value: u32) {
        let bit_mask = ((1u32 << bit_pattern) - 1) << shift;
        self.0[data_word] = (self.get(data_word) & !bit_mask) | ((value << shift) & bit_mask);
    }

    fn channels(&self) -> usize {
        xma_channels(self.0[1])
    }

    fn rate(&self) -> u32 {
        xma_rate(self.0[1])
    }
}

fn xma_channels(format: u32) -> usize {
    1 + ((format >> 29) & 1) as usize
}

fn xma_rate(format: u32) -> u32 {
    const RATES: [u32; 4] = [24_000, 32_000, 44_100, 48_000];
    RATES[((format >> 27) & 3) as usize]
}

/// Decode from a private snapshot without holding `ring`. Changes to
/// cursor/error/input state are applied immediately, but only their bit
/// fields are merged into the live words under the short ring lock.
/// Never write back a whole stale snapshot over the mixer's updates.
struct DecoderContext<'a> {
    live: Context,
    words: ContextWords,
    ring: &'a Mutex<Taken>,
}

impl<'a> DecoderContext<'a> {
    fn new(alive: Context, ring: &'a Mutex<Taken>) -> Self {
        let data_words = alive.snapshot(&lock(ring));
        Self {
            live: alive,
            words: data_words,
            ring,
        }
    }

    fn get(&self, data_word: usize) -> u32 {
        self.words.get(data_word)
    }

    fn field(&self, data_word: usize, shift: u32, bit_pattern: u32) -> u32 {
        self.words.field(data_word, shift, bit_pattern)
    }

    fn channels(&self) -> usize {
        self.words.channels()
    }

    fn rate(&self) -> u32 {
        self.words.rate()
    }

    fn set_field(&mut self, data_word: usize, shift: u32, bit_pattern: u32, value: u32) {
        self.words.set_field(data_word, shift, bit_pattern, value);
        let _ring = lock(self.ring);
        // Word 0 is shared too: the mixer reads its ring-size field while
        // decoding changes its input-valid bits or loop count.
        self.live.set_field(data_word, shift, bit_pattern, value);
    }
}

impl Xma {
    fn context(&self, index: u32) -> Option<Context> {
        ((index as usize) < self.slots.len() && self.array != 0)
            .then(|| Context((self.array + index as usize * 64) as *mut u32))
    }

    fn enable(&self, index: u32) {
        let Some(context) = self.context(index) else {
            return;
        };
        let slot = &self.slots[index as usize];
        let mut voice = lock(&slot.voice);
        let words = {
            let mut ring = lock(&slot.ring);
            context.set_field(2, 26, 6, 0);
            *ring = Taken::default();
            context.snapshot(&ring)
        };
        tracing::debug!(
            index,
            words = ?words.0[..10].iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>(),
            "XMA voice enabled"
        );
        #[cfg(feature = "diagnostics")]
        dump_input(index, words);
        // Going on from the context before it, if that one kept its carry.
        let channels = words.channels();
        let decoder = resume_carry(words, channels, words.rate());
        if decoder.is_some() {
            tracing::debug!(index, "XMA voice goes on from its overlap buffer");
        }
        let buffers = voice.take().map_or_else(
            || take_buffers(&BUFFERS, tuning().lead_ms),
            Voice::into_buffers,
        );
        let skip = words.field(1, 24, 3) as usize * xma::SUBFRAME_SAMPLES;
        *voice = Some(Voice::from_buffers(buffers, decoder, skip));
        slot.state.store(SLOT_ACTIVE, Ordering::Release);
        drop(voice);
        wake_decoder_slot(index);
    }

    fn disable(&self, index: u32) {
        let Some(context) = self.context(index) else {
            return;
        };
        let slot = &self.slots[index as usize];
        let (voice, taken, words) = {
            let mut voice = lock(&slot.voice);
            let ring = lock(&slot.ring);
            slot.state.store(SLOT_INACTIVE, Ordering::Release);
            (voice.take(), *ring, context.snapshot(&ring))
        };
        let Some(voice) = voice else {
            return;
        };
        let t = &voice.trace;
        tracing::debug!(
            index,
            ms = t.since.elapsed().as_millis(),
            produced = t.produced,
            taken = taken.blocks * SAMPLES_PER_BLOCK / words.channels(),
            takes = taken.takes,
            partial_takes = taken.partial_takes,
            frames = t.frames,
            bad_frames = t.bad_frames,
            peak = t.peak,
            input_ended_ms = ?t.ended_ms,
            read_bit = words.field(2, 0, 26),
            input_bits = words.field(0, 0, 12) * xma::PACKET_BYTES as u32 * 8,
            "XMA voice disabled"
        );
        give_buffers(&BUFFERS, voice.into_buffers());
    }

    /// Moves the title's read block on, which frees output space.
    fn advance_read(&self, index: u32, blocks: u32) {
        self.advance_read_with(index, blocks, tuning());
    }

    fn advance_read_with(&self, index: u32, blocks: u32, tuning: Tuning) {
        let Some(context) = self.context(index) else {
            return;
        };
        let slot = &self.slots[index as usize];
        // Only short context snapshots/updates share this lock. The
        // decoder never holds it over decoding or copying output samples.
        let mut claimed = lock(&slot.ring);
        let size = context.field(0, 22, 5).max(1);
        // The count is the title's: reduced first, so the sum stays small.
        let old_read = context.field(9, 0, 5) % size;
        #[cfg(windows)]
        if blocks != 0 && slot.state.load(Ordering::Relaxed) == SLOT_ACTIVE {
            let write = context.field(0, 27, 5) % size;
            let prepared = if write == old_read && context.field(1, 31, 1) == 0 {
                size
            } else {
                (write + size - old_read) % size
            };
            if blocks > prepared {
                telemetry::XMA_RING_SHORT.hit();
            }
        }
        let read = (old_read + blocks % size) % size;
        context.set_field(9, 0, 5, read);
        if blocks > 0 {
            context.set_field(1, 31, 1, 1);
            // `VELO_AUDIO_BUFFER_MS`: refill freed ring blocks immediately from
            // already-decoded PCM without waiting for the decoder thread
            // (`try_lock` only: elsewhere `voice` is locked before `ring`).
            if tuning.lead_ms > 0
                && let Ok(mut voice) = slot.voice.try_lock()
                && let Some(voice) = &mut *voice
            {
                while let Some(write) = fill_block(&context.snapshot(&claimed), voice) {
                    publish_held(context, size, write);
                }
                if voice.ended && voice.pcm.is_empty() {
                    slot.state.store(SLOT_DRAINED, Ordering::Release);
                }
            }
        }
        claimed.blocks += blocks as usize;
        claimed.takes += 1;
        claimed.partial_takes += u32::from(blocks < size);
        drop(claimed);
        wake_decoder_slot(index);
    }

    #[cfg(test)]
    fn pump(&self, busy: &mut Vec<u32>) {
        self.pump_partition(0, 1, busy);
    }

    /// Fill enabled contexts owned by `worker` (`index % workers == worker`)
    /// one block per round, releasing the voice's lock between blocks.
    fn pump_partition(
        &self,
        worker_thread: usize,
        workers: usize,
        busy: &mut Vec<u32>,
    ) -> PumpWait {
        if self.array == 0 {
            return PumpWait::Idle;
        }
        let begin = Instant::now();
        let stride = workers.max(1);
        busy.clear();
        busy.extend(
            (worker_thread..self.slots.len())
                .step_by(stride)
                .filter_map(|this_index| {
                    (self.slots[this_index].state.load(Ordering::Acquire) != SLOT_INACTIVE)
                        .then_some(this_index as u32)
                }),
        );
        let mut active = 0;
        let mut first = true;
        let mut wait = PumpWait::Idle;
        let tuning = tuning();
        // Each round keeps contexts that published a block or decoded ahead;
        // 64 rounds cover the deepest ring (31 blocks) and the longest lead
        // decoded two frames a round.
        for _ in 0..64 {
            if busy.is_empty() {
                break;
            }
            busy.retain(|&index| {
                let Some(context) = self.context(index) else {
                    return false;
                };
                let slot = &self.slots[index as usize];
                let current_state = slot.state.load(Ordering::Acquire);
                if current_state == SLOT_INACTIVE {
                    return false;
                }
                if current_state == SLOT_DRAINED {
                    let ring = lock(&slot.ring);
                    if context.field(0, 20, 2) == 0 {
                        // Input-valid bits live in guest memory. A title
                        // refill can set them without an XMA command.
                        wait.poll_at_most(8);
                        return false;
                    }
                    drop(ring);
                }
                let mut voice = lock(&slot.voice);
                let Some(voice) = &mut *voice else {
                    return false;
                };
                active += u32::from(first);
                let more = step(context, voice, &slot.ring, tuning);
                let next_state = if voice.ended && voice.pcm.is_empty() {
                    SLOT_DRAINED
                } else {
                    SLOT_ACTIVE
                };
                slot.state.store(next_state, Ordering::Release);
                if !more {
                    let sleep_millis = if next_state == SLOT_DRAINED && context.field(0, 20, 2) == 0
                    {
                        8
                    } else {
                        ring_wait_ms(context, &lock(&slot.ring))
                    };
                    wait.poll_at_most(sleep_millis);
                }
                more
            });
            first = false;
        }
        if !busy.is_empty() {
            wait.poll_at_most(1);
        }
        let took = begin.elapsed();
        if took.as_millis() >= 4 {
            tracing::debug!(active, ms = took.as_millis(), "slow XMA decoding pass");
        }
        wait
    }
}

/// Decodes ahead (`VELO_AUDIO_BUFFER_MS`, up to two frames a turn) and
/// publishes at most one output block; false when it did neither. The mixer
/// can advance its read position throughout decoding; shared words are read
/// from a snapshot.
fn step(context: Context, voice: &mut Voice, ring: &Mutex<Taken>, tuning: Tuning) -> bool {
    let mut decoding = DecoderContext::new(context, ring);
    let size = decoding.field(0, 22, 5);
    if size == 0 {
        return false;
    }
    let mut busy = false;
    if tuning.lead_ms > 0 {
        let expected = lead_samples(decoding.rate(), tuning.lead_ms) * decoding.channels();
        for _ in 0..2 {
            if voice.ended
                || voice.pcm.len() >= expected
                || !decode(&mut decoding, voice, tuning.hold_ms)
            {
                break;
            }
            busy = true;
        }
    }
    // Full. "Writable" is cleared only under the voice's lock (or inside
    // `advance_read` after taking `try_lock` on `voice`), so room seen in the
    // snapshot is still there.
    if decoding.field(1, 31, 1) == 0 {
        return busy;
    }
    // Preserve complete-block publication and the bounded empty-step guard
    // for skipped frames, input boundaries and malformed looping streams.
    for _ in 0..8 {
        if voice.pcm.len() >= SAMPLES_PER_BLOCK || !decode(&mut decoding, voice, tuning.hold_ms) {
            break;
        }
    }
    let Some(write) = fill_block(&decoding.words, voice) else {
        return busy;
    };
    publish(context, size, write, ring);
    true
}

/// Copies one output block from `voice.pcm` into the ring if the ring is
/// writable and a complete block (or the padded tail of an ended voice) is
/// ready. Returns the next write-block index to publish.
fn fill_block(context: &ContextWords, voice: &mut Voice) -> Option<u32> {
    let size = context.field(0, 22, 5);
    if size == 0 || context.field(1, 31, 1) == 0 {
        return None;
    }
    if voice.pcm.is_empty() || (voice.pcm.len() < SAMPLES_PER_BLOCK && !voice.ended) {
        return None;
    }
    // Keep our out-of-range ring-offset fix. Only the decoder (or `advance_read`
    // while holding `voice`) moves this write position.
    let write = context.field(0, 27, 5) % size;
    let address = context.get(7).checked_add(write * BLOCK_BYTES as u32)?;
    let mut output = heap_slice(address, BLOCK_BYTES)?;
    // SAFETY: the writable ring region belongs to this producer until publish.
    let bytes_mut = unsafe { output.as_bytes_mut() };
    let take = voice.pcm.len().min(SAMPLES_PER_BLOCK);
    let (s0, s1) = voice.pcm.as_slices();
    let n0 = take.min(s0.len());
    let n1 = take - n0;
    let target = bytes_mut.as_chunks_mut::<2>().0;
    let mut peak = voice.trace.peak;
    for (target_pair, &sample) in target[..n0].iter_mut().zip(&s0[..n0]) {
        peak = peak.max(sample.saturating_abs());
        *target_pair = sample.to_le_bytes();
    }
    for (target_pair, &sample) in target[n0..n0 + n1].iter_mut().zip(&s1[..n1]) {
        peak = peak.max(sample.saturating_abs());
        *target_pair = sample.to_le_bytes();
    }
    if take < SAMPLES_PER_BLOCK {
        target[take..].fill([0, 0]);
    }
    voice.trace.peak = peak;
    voice.pcm.drain(..take);
    voice.trace.produced += SAMPLES_PER_BLOCK / context.channels();
    Some((write + 1) % size)
}

/// Recheck the live read position. A mixer read during decoding may have
/// freed room, so using the snapshot here could lose that update.
fn publish(context: Context, size: u32, write: u32, ring: &Mutex<Taken>) {
    let _ring = lock(ring);
    publish_held(context, size, write);
}

/// [`publish`] for a caller that already holds the ring lock.
fn publish_held(context: Context, size: u32, write: u32) {
    context.set_field(0, 27, 5, write);
    // Keep our read-offset wrap fix too: an out-of-range read block must
    // not leave a looping stream filling forever.
    if write == context.field(9, 0, 5) % size {
        context.set_field(1, 31, 1, 0);
    }
}

/// Decodes the next frame of the current input into `voice.pcm`; false
/// when there is nothing left to decode or while a dry voice is held for
/// `hold_ms` (`VELO_XMA_HOLD_MS` / `VELO_XMA_STARVE_MS`).
fn decode(context: &mut DecoderContext<'_>, voice: &mut Voice, hold_millis: u32) -> bool {
    decode_with_clock(context, voice, hold_millis, Instant::now)
}

fn decode_with_clock(
    context: &mut DecoderContext<'_>,
    voice: &mut Voice,
    hold_millis: u32,
    clock: impl FnOnce() -> Instant,
) -> bool {
    let valid = context.field(0, 20, 2);
    if valid == 0 {
        if voice.ended {
            return false;
        }
        let current_time = clock();
        let since = *voice.starved_since.get_or_insert(current_time);
        if voice.trace.ended_ms.is_none() {
            voice.trace.ended_ms = Some(
                current_time
                    .saturating_duration_since(voice.trace.since)
                    .as_millis(),
            );
        }
        context.set_field(2, 26, 5, INPUT_INVALID);
        context.set_field(2, 31, 1, 1);
        // Hold decoder overlap state across late refills (e.g. slow frames on
        // low-FPS/6-core CPUs) so voices resume seamlessly without clicking.
        if hold_millis > 0
            && current_time.saturating_duration_since(since)
                < Duration::from_millis(u64::from(hold_millis))
        {
            return false;
        }
        voice.starved_since = None;
        if let Some(mut decoder) = voice.decoder.take()
            && !save_carry(context.words, &decoder)
        {
            voice.scratch.clear();
            decoder.flush(&mut voice.scratch);
            voice.pcm.extend(&voice.scratch);
            voice.decoder = Some(decoder);
        }
        voice.ended = true;
        return !voice.pcm.is_empty();
    }
    if voice.starved_since.take().is_some() || voice.ended {
        // A local refill and a chained context must compete for the same
        // saved overlap. If it was already consumed, start from fresh state.
        if voice.ended && voice.decoder.is_none() {
            voice.decoder = resume_carry(context.words, context.channels(), context.rate());
        }
        voice.ended = false;
        voice.trace.ended_ms = None;
        if context.field(2, 26, 5) == INPUT_INVALID {
            context.set_field(2, 26, 6, 0);
        }
    }
    let channels = context.channels();
    let mut current = context.field(4, 31, 1);
    if valid & (1 << current) == 0 {
        current = 1 - current;
        context.set_field(4, 31, 1, current);
        context.set_field(2, 0, 26, 0);
    }
    let (address, packets) = match current {
        0 => (context.get(5), context.field(0, 0, 12)),
        _ => (context.get(6), context.field(1, 0, 12)),
    };
    let Some(payload) = heap_slice(address & !0x7ff, packets as usize * xma::PACKET_BYTES) else {
        context.set_field(0, 20 + current, 1, 0);
        return true;
    };
    // SAFETY: a valid XMA input belongs to the decoder until we clear its bit.
    let raw_bytes = unsafe { payload.as_bytes() };
    let mut at = context.field(2, 0, 26) as usize;
    if at < 32 {
        at = 32 + xma::packet(raw_bytes, 0).map_or(0, |value| value.first_frame_bit as usize);
    }
    let Some(frame) = xma::read_frame_into_with_cursor(
        raw_bytes,
        at,
        &mut voice.frame_buf,
        &mut voice.frame_cursor,
    ) else {
        // This input is used up.
        context.set_field(0, 20 + current, 1, 0);
        return true;
    };
    voice.scratch.clear();
    voice.trace.frames += 1;
    if xma_no_endpoint_skip_active() {
        // Skip MDCT/Huffman synthesis while keeping exact XMA frame sample count,
        // input ring consumption, loop counters, and output publish cadence intact.
        voice.decoder = None;
        voice.scratch.resize(xma::FRAME_SAMPLES * channels, 0);
    } else {
        let decoder = voice
            .decoder
            .get_or_insert_with(|| xma::Decoder::new(channels, context.rate()));
        if let Err(e) = decoder.decode(&voice.frame_buf, frame.bits, &mut voice.scratch) {
            voice.trace.bad_frames += 1;
            if voice.trace.bad_frames <= 2 {
                tracing::debug!(
                    at,
                    bits = frame.bits,
                    head = ?&voice.frame_buf[..voice.frame_buf.len().min(8)],
                    %e,
                    "XMA frame did not decode"
                );
            }
        }
    }
    let mut following = frame.next.unwrap_or(0);
    let loops = context.field(0, 12, 8);
    let loop_end = context.field(4, 0, 26) as usize;
    let ends_loop = loop_end != 0
        && (frame.start == loop_end
            || (frame.start < loop_end && frame.next.is_none_or(|this_next| loop_end < this_next)));
    let looping = loops > 0 && ends_loop;
    if looping {
        let keep = (context.field(1, 12, 2) as usize + 1) * xma::SUBFRAME_SAMPLES * channels;
        voice.scratch.truncate(keep);
        following = context.field(3, 0, 26) as usize;
        if loops != 255 {
            context.set_field(0, 12, 8, loops - 1);
        }
    }
    // What is still to skip is this frame's (the stream's first, or a
    // loop's first when it is its last too).
    let skip = (voice.skip * channels).min(voice.scratch.len());
    voice.skip -= skip / channels;
    voice.pcm.extend(&voice.scratch[skip..]);
    if looping {
        // The loop's own skip is of its first frame, decoded next: not of
        // this one, its last.
        voice.skip = context.field(1, 17, 3) as usize * xma::SUBFRAME_SAMPLES;
    }
    if following == 0 {
        context.set_field(0, 20 + current, 1, 0);
    }
    context.set_field(2, 0, 26, following as u32);
    true
}

/// `VELO_XMA_DUMP=<dir>`: saves the context words (`<n>-<index>.ctx`)
/// and input buffer 0 (`.xma`) of the first 32 voices enabled, to test
/// the decoder on a title's streams outside the title.
#[cfg(feature = "diagnostics")]
fn dump_input(index: u32, context: ContextWords) {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let Some(folder) = env::var_os("VELO_XMA_DUMP") else {
        return;
    };
    let add = COUNT.fetch_add(1, Ordering::Relaxed);
    if add >= 32 {
        return;
    }
    let folder = std::path::PathBuf::from(folder);
    let data_words: Vec<u8> = (0..16)
        .flat_map(|this_index| context.get(this_index).to_le_bytes())
        .collect();
    let input = heap_slice(
        context.get(5) & !0x7ff,
        context.field(0, 0, 12) as usize * xma::PACKET_BYTES,
    );
    let _ = std::fs::create_dir_all(&folder);
    let _ = std::fs::write(folder.join(format!("{add:02}-{index}.ctx")), data_words);
    let _ = std::fs::write(
        folder.join(format!("{add:02}-{index}.xma")),
        input
            .as_ref()
            .map_or(&[][..], |payload| unsafe { payload.as_bytes() }),
    );
}

/// The ms of `VELO_VOICE_LOG=<ms>`, shared with the Opus decoder's log.
#[cfg(feature = "diagnostics")]
pub(crate) fn voice_log_ms() -> Option<u128> {
    static MS: OnceLock<Option<u128>> = OnceLock::new();
    *MS.get_or_init(|| {
        env::var("VELO_VOICE_LOG")
            .ok()
            .and_then(|value| value.parse().ok())
            .filter(|&millis| millis > 0)
    })
}

/// `VELO_VOICE_LOG=<ms>`: every `ms`, a line per enabled voice with the
/// samples per channel decoded into its ring and taken from it by the title
/// since it was enabled. A voice heard while these stand still would hold a
/// lip sync clip that follows its play position.
#[cfg(feature = "diagnostics")]
fn voice_log(xma: &Xma) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let Some(ms) = voice_log_ms() else {
        return;
    };
    let mut latest = lock(&LAST);
    if latest.is_some_and(|this_last| this_last.elapsed().as_millis() < ms) {
        return;
    }
    *latest = Some(Instant::now());
    drop(latest);
    for (index, slot) in xma.slots.iter().enumerate() {
        if slot.state.load(Ordering::Acquire) == SLOT_INACTIVE {
            continue;
        }
        let Some(context) = xma.context(index as u32) else {
            continue;
        };
        let voice = lock(&slot.voice);
        let Some(voice) = voice.as_ref() else {
            continue;
        };
        let (taken, words) = {
            let ring = lock(&slot.ring);
            (*ring, context.snapshot(&ring))
        };
        let taken = taken.blocks * SAMPLES_PER_BLOCK / words.channels();
        tracing::info!(
            index,
            ms = voice.trace.since.elapsed().as_millis(),
            produced = voice.trace.produced,
            taken,
            read_bit = words.field(2, 0, 26),
            ended = voice.ended,
            "XMA voice position"
        );
    }
}

/// In the default Pro Audio class, decoder jobs can make their refill deadline
/// even when higher-priority render/submit jobs fill the CPU. Explicit worker
/// priorities still take precedence for existing configurations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DecodePriority {
    ProAudio,
    Thread(i32),
}

fn decode_priority(
    audio_priority: Option<&str>,
    thread_priority: Option<i32>,
    fallback: i32,
) -> DecodePriority {
    if let Some(priority) = thread_priority {
        return DecodePriority::Thread(priority);
    }
    if audio_priority.map(str::trim).is_some_and(|value| {
        value == "0"
            || ["off", "no", "false"]
                .iter()
                .any(|off| value.eq_ignore_ascii_case(off))
    }) {
        DecodePriority::Thread(fallback)
    } else {
        DecodePriority::ProAudio
    }
}

#[cfg(windows)]
fn apply_decode_priority(priority: DecodePriority, worker: &str) -> Option<scheduling::AudioClass> {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    let baseline = match priority {
        DecodePriority::Thread(priority) => priority,
        DecodePriority::ProAudio => {
            if let Some(class) = scheduling::AudioClass::pro_audio() {
                tracing::info!(
                    worker,
                    "audio worker registered in Pro Audio (VELO_AUDIO_PRIORITY)"
                );
                return Some(class);
            }
            THREAD_PRIORITY_HIGHEST
        }
    };
    // SAFETY: changes the calling thread's priority alone.
    let applied = baseline == 0 || unsafe { SetThreadPriority(GetCurrentThread(), baseline) } != 0;
    tracing::info!(
        worker,
        ?priority,
        baseline,
        applied,
        "audio worker priority (VELO_AUDIO_PRIORITY)"
    );
    None
}

const XMA_MAX_WORKERS: usize = 2;

struct WorkerWake {
    thread: std::thread::Thread,
    parked: AtomicBool,
    dirty: AtomicBool,
}

impl WorkerWake {
    fn wake(&self) {
        self.dirty.store(true, Ordering::SeqCst);
        if self.parked.load(Ordering::SeqCst) && self.parked.swap(false, Ordering::AcqRel) {
            self.thread.unpark();
        }
    }

    fn wait(&self, wait: PumpWait) {
        if self.dirty.load(Ordering::Acquire) {
            return;
        }
        // The SeqCst parked store and dirty load pair with the producer's
        // dirty store and parked load. Either we see dirty or the producer
        // sees parked and gives us a token, even if park has yet to begin.
        self.parked.store(true, Ordering::SeqCst);
        if !self.dirty.load(Ordering::SeqCst) {
            match wait {
                PumpWait::Idle => thread::park(),
                PumpWait::Active {
                    sleep_ms: sleep_millis,
                } => thread::park_timeout(Duration::from_millis(sleep_millis)),
            }
        }
        self.parked.store(false, Ordering::Release);
    }
}

static NO_AUDIO_OUTPUT: AtomicBool = AtomicBool::new(false);

fn parse_no_endpoint_skip(contents: Option<&str>) -> bool {
    contents.map(str::trim).is_some_and(|value| {
        value == "1"
            || value.eq_ignore_ascii_case("true")
            || value.eq_ignore_ascii_case("on")
            || value.eq_ignore_ascii_case("yes")
    })
}

fn xma_no_endpoint_skip_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_no_endpoint_skip(env::var("VELO_XMA_NO_ENDPOINT_SKIP").ok().as_deref());
        tracing::info!(
            enabled = on,
            "audio XMA: no-endpoint silence skip (VELO_XMA_NO_ENDPOINT_SKIP)"
        );
        on
    })
}

#[inline]
fn xma_no_endpoint_skip_active() -> bool {
    xma_no_endpoint_skip_enabled() && NO_AUDIO_OUTPUT.load(Ordering::Relaxed)
}

/// Records whether the title currently has no audio output device (`aud_engine_set_no_output_q`).
pub fn set_no_audio_output(no_output: bool) {
    let was = NO_AUDIO_OUTPUT.swap(no_output, Ordering::Relaxed);
    let skip = xma_no_endpoint_skip_enabled();
    if skip && no_output != was {
        tracing::info!(
            no_output,
            "audio XMA: no-endpoint decode skip state updated (VELO_XMA_NO_ENDPOINT_SKIP=1)"
        );
    }
}

/// Starts `VELO_XMA_WORKERS` (default 2, `#2458`) parallel XMA decoder threads
/// partitioned by `slot_index % workers` and wakes the worker owning `slot`.
fn wake_decoder_slot(slot: u32) {
    static WORKERS: OnceLock<Vec<Arc<WorkerWake>>> = OnceLock::new();
    let workers = WORKERS.get_or_init(|| {
        let explicit = env::var("VELO_XMA_PRIORITY")
            .ok()
            .and_then(|value| value.trim().parse::<i32>().ok())
            .map(|priority| priority.clamp(-2, 2));
        let audio_priority = env::var("VELO_AUDIO_PRIORITY").ok();
        let priority = decode_priority(audio_priority.as_deref(), explicit, 1);
        let _ = xma_no_endpoint_skip_enabled();
        let desired = env::var("VELO_XMA_WORKERS")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .map_or(XMA_MAX_WORKERS, |value| value.clamp(1, XMA_MAX_WORKERS));
        let total = Arc::new(AtomicUsize::new(desired));
        let mut out: Vec<Arc<WorkerWake>> = Vec::with_capacity(desired);
        for worker in 0..desired {
            let wake_slot = Arc::new(OnceLock::<Arc<WorkerWake>>::new());
            let wake_initial = wake_slot.clone();
            let count_ref = total.clone();
            let name = format!("velo-xma-{worker}");
            match Builder::new().name(name).spawn(move || {
                #[cfg(windows)]
                let _audio_class = {
                    use velo_core::thread_policy::{AudioThread, place_audio_thread};
                    super::placement::console_float_mode();
                    // SAFETY: GetCurrentThread returns the calling worker's pseudo-handle.
                    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThread() };
                    place_audio_thread(thread, AudioThread::Xma, "velo-xma");
                    apply_decode_priority(priority, "XMA")
                };
                let wake = loop {
                    if let Some(w) = wake_initial.get() {
                        break w.clone();
                    }
                    thread::yield_now();
                };
                let mut busy = Vec::new();
                loop {
                    wake.dirty.store(false, Ordering::SeqCst);
                    #[cfg(feature = "diagnostics")]
                    if worker == 0 {
                        voice_log(&xma());
                    }
                    let active_workers = count_ref.load(Ordering::Acquire);
                    let wait = xma().pump_partition(worker, active_workers, &mut busy);
                    wake.wait(wait);
                }
            }) {
                Ok(raw_handle) => {
                    let wake = Arc::new(WorkerWake {
                        thread: raw_handle.thread().clone(),
                        parked: AtomicBool::new(false),
                        dirty: AtomicBool::new(false),
                    });
                    let _ = wake_slot.set(wake.clone());
                    out.push(wake);
                }
                Err(error) => {
                    tracing::error!(worker, %error, "XMA decoder: failed to spawn worker thread");
                    break;
                }
            }
        }
        if out.len() != desired {
            total.store(out.len().max(1), Ordering::Release);
            // A worker may already be parked after checking its old partition.
            for wake in &out {
                wake.wake();
            }
        }
        let ring_tuning = tuning();
        tracing::info!(
            workers = out.len(),
            ?priority,
            buffer_ms = ring_tuning.lead_ms,
            hold_ms = ring_tuning.hold_ms,
            "XMA decoder: started (VELO_XMA_WORKERS / VELO_XMA_PRIORITY / VELO_AUDIO_BUFFER_MS / VELO_XMA_HOLD_MS)"
        );
        out
    });
    if !workers.is_empty() {
        workers[(slot as usize) % workers.len()].wake();
    }
}

/// Runs an XMA command; false for one this does not know.
fn xma_command(command: u32, data_word: impl Fn(usize) -> Option<u32>) -> bool {
    let xma = xma();
    match command {
        ENABLE_XMA => xma.enable(data_word(0).unwrap_or(u32::MAX)),
        DISABLE_XMA => xma.disable(data_word(0).unwrap_or(u32::MAX)),
        ENABLE_XMAS | DISABLE_XMAS => {
            for index in 0..xma.slots.len() as u32 {
                if data_word(index as usize / 32).unwrap_or(0) & (1 << (index % 32)) != 0 {
                    match command {
                        ENABLE_XMAS => xma.enable(index),
                        _ => xma.disable(index),
                    }
                }
            }
        }
        ADVANCE_XMA_READ => {
            #[cfg(windows)]
            scheduling::mixer_read();
            xma.advance_read(data_word(0).unwrap_or(u32::MAX), data_word(1).unwrap_or(0));
        }
        _ => return false,
    }
    true
}

// The audio coprocessor.

const LOAD_FLOWGRAPH: u32 = 1;
const REGISTER_MESSAGES: u32 = 2;
const UNREGISTER_MESSAGES: u32 = 3;

const FLOWGRAPH_COMPLETED: u32 = 0x02;
const COMMAND_COMPLETED: u32 = 0x10;
const DISCONNECTED: u32 = 0x80;

/// Audio frames of 128 samples at 48 kHz.
const FRAMES_PER_SECOND: u64 = 375;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Message {
    kind: u32,
    dropped: u32,
    usec: u32,
    data: [u8; 16],
}

struct State {
    connected: bool,
    /// Message kinds the title registered for.
    mask: u32,
    messages: VecDeque<Message>,
    /// Queue size given to `connect`.
    capacity: usize,
    /// Messages lost to a full queue since the last one queued.
    dropped: u32,
    since: Instant,
}

impl State {
    fn usec(&self) -> u64 {
        self.since.elapsed().as_micros() as u64
    }

    fn frame(&self) -> u32 {
        (self.usec() * FRAMES_PER_SECOND / 1_000_000) as u32
    }

    /// Queues a registered message; a full queue drops it and counts it in
    /// the next one that fits.
    fn post(&mut self, kind: u32, raw_bytes: &[u8]) {
        if self.mask & kind == 0 {
            return;
        }
        if self.messages.len() >= self.capacity {
            self.dropped = self.dropped.saturating_add(1);
            tracing::debug!(kind, dropped = self.dropped, "coprocessor message dropped");
            return;
        }
        let mut notice = Message {
            kind,
            dropped: mem::take(&mut self.dropped),
            usec: self.usec() as u32,
            data: [0; 16],
        };
        notice.data[..raw_bytes.len()].copy_from_slice(raw_bytes);
        self.messages.push_back(notice);
    }
}

/// The interface object: its method table, then our state.
#[repr(C)]
pub struct Acp {
    vtable: &'static AcpMethods,
    state: Mutex<State>,
}

/// Past the methods we know: a newer title's.
extern "system" fn beyond<const SLOT: usize>(_: *mut Acp) -> HRESULT {
    tracing::warn!(
        slot = format_args!("{SLOT:#x}"),
        "audio coprocessor method not implemented"
    );
    E_NOTIMPL
}

#[repr(C)]
struct AcpMethods {
    connect: extern "system" fn(*mut Acp, u32, u32) -> HRESULT,
    disconnect: extern "system" fn(*mut Acp) -> HRESULT,
    submit: extern "system" fn(*mut Acp, u32, u64, u32, *const c_void, u32) -> HRESULT,
    pop_message: extern "system" fn(*mut Acp, *mut Message) -> bool,
    message_count: extern "system" fn(*mut Acp) -> u32,
    release: extern "system" fn(*mut Acp),
    /// So that a method a newer title adds logs instead of jumping into
    /// whatever follows the table.
    spare: [extern "system" fn(*mut Acp) -> HRESULT; 8],
}

static ACP_METHODS: AcpMethods = AcpMethods {
    connect,
    disconnect,
    submit,
    pop_message,
    message_count,
    release,
    spare: [
        beyond::<0x30>,
        beyond::<0x38>,
        beyond::<0x40>,
        beyond::<0x48>,
        beyond::<0x50>,
        beyond::<0x58>,
        beyond::<0x60>,
        beyond::<0x68>,
    ],
};

fn state(acp: *mut Acp) -> MutexGuard<'static, State> {
    // SAFETY: title code calls methods on the object `AcpHalCreate` made,
    // which lives until `release`.
    lock(unsafe { &(*acp).state })
}

extern "system" fn connect(acp: *mut Acp, commands: u32, messages: u32) -> HRESULT {
    if commands == 0 {
        return E_INVALIDARG;
    }
    let mut current_state = state(acp);
    current_state.connected = true;
    current_state.capacity = messages as usize;
    S_OK
}

extern "system" fn disconnect(acp: *mut Acp) -> HRESULT {
    let mut current_state = state(acp);
    if !current_state.connected {
        return E_FAIL;
    }
    current_state.post(DISCONNECTED, &[]);
    current_state.connected = false;
    S_OK
}

fn write_notification(address: u32) {
    if address == 0 || !address.is_multiple_of(4) {
        return;
    }
    let Some(data_word) = heap_slice(address, size_of::<u32>()) else {
        return;
    };
    // SAFETY: an aligned, retained word owned by the command's notification.
    unsafe { AtomicU32::from_ptr(data_word.ptr.cast()).store(1, Ordering::Release) };
}

/// Done at once: message registrations take effect, a flowgraph completes
/// unprocessed, a command with an id is acknowledged, and its notification
/// word is set.
extern "system" fn submit(
    acp: *mut Acp,
    command: u32,
    identifier: u64,
    _frame: u32,
    payload: *const c_void,
    notification: u32,
) -> HRESULT {
    static SEEN: AtomicU64 = AtomicU64::new(0);
    if command < 64 {
        let bit = 1u64 << command;
        if SEEN.load(Ordering::Relaxed) & bit == 0
            && SEEN.fetch_or(bit, Ordering::Relaxed) & bit == 0
        {
            tracing::info!(command, "first coprocessor command of this kind");
        }
    }
    let mut current_state = state(acp);
    let data_word = |location: usize| -> Option<u32> {
        // SAFETY: the command's data starts with these u32 fields.
        (!payload.is_null())
            .then(|| unsafe { payload.cast::<u32>().add(location).read_unaligned() })
    };
    match command {
        REGISTER_MESSAGES => current_state.mask |= data_word(0).unwrap_or(0),
        UNREGISTER_MESSAGES => current_state.mask &= !data_word(0).unwrap_or(0),
        LOAD_FLOWGRAPH => {
            let flowgraph = data_word(1).unwrap_or(0);
            current_state.post(FLOWGRAPH_COMPLETED, &flowgraph.to_le_bytes());
        }
        _ if xma_command(command, data_word) => {}
        // shortcut: context updates and the other SHAPE units' commands are
        // acknowledged but not carried out; add them when a title sends
        // them (each kind is logged once above).
        _ => {}
    }
    if identifier != 0 {
        let mut finished = [0u8; 16];
        finished[..4].copy_from_slice(&command.to_le_bytes());
        finished[4..12].copy_from_slice(&identifier.to_le_bytes());
        finished[12..].copy_from_slice(&current_state.frame().to_le_bytes());
        current_state.post(COMMAND_COMPLETED, &finished);
    }
    write_notification(notification);
    S_OK
}

extern "system" fn pop_message(acp: *mut Acp, output: *mut Message) -> bool {
    let Some(notice) = state(acp).messages.pop_front() else {
        return false;
    };
    if !output.is_null() {
        // SAFETY: the title passes room for one message.
        unsafe { output.write_unaligned(notice) };
    }
    true
}

extern "system" fn message_count(acp: *mut Acp) -> u32 {
    state(acp).messages.len() as u32
}

extern "system" fn release(acp: *mut Acp) {
    // SAFETY: made by `AcpHalCreate` with `Box::into_raw`; released once.
    drop(unsafe { Box::from_raw(acp) });
}

pub extern "system" fn AcpHalCreate(output: *mut *mut Acp) -> HRESULT {
    if output.is_null() {
        return E_INVALIDARG;
    }
    let acp = Box::new(Acp {
        vtable: &ACP_METHODS,
        state: Mutex::new(State {
            connected: false,
            mask: 0,
            messages: VecDeque::new(),
            capacity: 0,
            dropped: 0,
            since: Instant::now(),
        }),
    });
    // SAFETY: checked non-null.
    unsafe { output.write(Box::into_raw(acp)) };
    S_OK
}

#[cfg(windows)]
#[path = "audio/device.rs"]
mod device;
#[cfg(windows)]
#[path = "audio/scheduling.rs"]
pub(super) mod scheduling;
#[cfg(windows)]
#[path = "audio/telemetry.rs"]
pub(super) mod telemetry;
#[cfg(test)]
#[path = "audio/virtual_clock.rs"]
mod virtual_clock;

pub(crate) fn module() -> HleModule {
    #[cfg(windows)]
    {
        telemetry::install();
        device::install();
    }
    HleModule {
        name: "audio",
        dlls: &["acphal.dll"],
        exports: vec![
            hle_export!(AcpHalAllocateShapeContexts),
            hle_export!(AcpHalReleaseShapeContexts),
            hle_export!(AcpHalCreate),
            hle_export!(ApuAlloc),
            hle_export!(ApuCreateHeap),
            hle_export!(ApuFree),
            hle_export!(ApuHeapGetState),
            hle_export!(ApuIsVirtualAddressValid),
            hle_export!(ApuMapApuAddress),
            hle_export!(ApuMapVirtualAddress),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::iter;

    #[test]
    fn xma_inactive_partition_parks_but_drained_context_polls_guest_refills() {
        let mut data_words = [0u32; 32];
        let xma = Xma {
            array: data_words.as_mut_ptr() as usize,
            slots: vec![Slot::default(), Slot::default()],
        };
        let mut busy = Vec::new();
        assert_eq!(Xma::EMPTY.pump_partition(0, 2, &mut busy), PumpWait::Idle);
        xma.slots[1].state.store(SLOT_DRAINED, Ordering::Release);
        assert_eq!(xma.pump_partition(0, 2, &mut busy), PumpWait::Idle);
        assert_eq!(
            xma.pump_partition(1, 2, &mut busy),
            PumpWait::Active { sleep_ms: 8 }
        );
    }

    #[test]
    fn xma_idle_worker_wakes_at_the_scan_to_park_boundary() {
        use std::sync::{Arc, mpsc};
        const ROUNDS: u32 = 3_000;
        let (wake_tx, wake_rx) = mpsc::sync_channel(0);
        let (done_tx, done_rx) = mpsc::channel();
        let published = Arc::new(AtomicU32::new(0));
        let producer = published.clone();
        let worker_thread = std::thread::spawn(move || {
            let wake = Arc::new(WorkerWake {
                thread: std::thread::current(),
                parked: AtomicBool::new(false),
                dirty: AtomicBool::new(false),
            });
            wake_tx.send(wake.clone()).unwrap();
            for round in 1..=ROUNDS {
                loop {
                    wake.dirty.store(false, Ordering::SeqCst);
                    if published.load(Ordering::Acquire) >= round {
                        break;
                    }
                    wake.wait(PumpWait::Idle);
                }
                done_tx.send(round).unwrap();
            }
        });
        let wake = wake_rx.recv().unwrap();
        for round in 1..=ROUNDS {
            if round % 2 == 0 {
                std::thread::yield_now();
            }
            producer.store(round, Ordering::Release);
            wake.wake();
            assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap(), round);
        }
        worker_thread.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "idle worker CPU timing"]
    fn xma_idle_worker_polling_vs_park() {
        use std::sync::{Arc, mpsc};
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};

        let thread_cpu = || {
            let blank = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let (mut created, mut exited, mut kernel, mut user) = (blank, blank, blank, blank);
            // SAFETY: the handle names this thread; the outputs are live stack storage.
            assert_ne!(
                unsafe {
                    GetThreadTimes(
                        GetCurrentThread(),
                        &mut created,
                        &mut exited,
                        &mut kernel,
                        &mut user,
                    )
                },
                0
            );
            let ticks = |filetime: FILETIME| {
                u64::from(filetime.dwHighDateTime) << 32 | u64::from(filetime.dwLowDateTime)
            };
            Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
        };
        for timed_poll in [true, false] {
            let (wake_tx, wake_rx) = mpsc::sync_channel(0);
            let stop = Arc::new(AtomicBool::new(false));
            let worker_stop = stop.clone();
            let worker_thread = std::thread::spawn(move || {
                let wake = Arc::new(WorkerWake {
                    thread: std::thread::current(),
                    parked: AtomicBool::new(false),
                    dirty: AtomicBool::new(false),
                });
                let mut scans = 0;
                let mut busy = Vec::new();
                let begin = thread_cpu();
                wake_tx.send(wake.clone()).unwrap();
                while !worker_stop.load(Ordering::Acquire) {
                    let wait = Xma::EMPTY.pump_partition(0, 1, &mut busy);
                    scans += 1;
                    wake.wait(if timed_poll {
                        PumpWait::Active { sleep_ms: 2 }
                    } else {
                        wait
                    });
                }
                (scans, thread_cpu().saturating_sub(begin))
            });
            let wake = wake_rx.recv().unwrap();
            std::thread::sleep(Duration::from_secs(1));
            stop.store(true, Ordering::Release);
            wake.wake();
            let (scans, cpu) = worker_thread.join().unwrap();
            println!(
                "XMA_IDLE timed_poll={timed_poll} scans={scans} thread_cpu_ms={:.3}",
                cpu.as_secs_f64() * 1000.0
            );
        }
    }

    #[test]
    fn xma_adaptive_wait_uses_the_lowest_published_lead() {
        let mut data_words = [0u32; 16];
        let context = Context(data_words.as_mut_ptr());
        let mutex = Mutex::new(Taken::default());
        let ring = lock(&mutex);
        context.set(0, 16 << 22);
        context.set(1, 3 << 27);
        assert_eq!(ring_wait_ms(context, &ring), 8); // Full mono ring.
        context.set(1, (1 << 31) | (3 << 27));
        assert_eq!(ring_wait_ms(context, &ring), 1); // Empty with equal cursors.
        context.set(0, (7 << 27) | (16 << 22));
        assert_eq!(ring_wait_ms(context, &ring), 4);
        context.set(1, (1 << 31) | (1 << 29) | (3 << 27));
        assert_eq!(ring_wait_ms(context, &ring), 2); // Same blocks, stereo.
        let mut wait = PumpWait::Idle;
        wait.poll_at_most(8);
        wait.poll_at_most(1);
        wait.poll_at_most(4);
        assert_eq!(wait, PumpWait::Active { sleep_ms: 1 });
    }

    #[test]
    fn heap_range_check_rejects_overflow_and_out_of_bounds() {
        assert!(heap_range_fits(16, 8, 8));
        assert!(heap_range_fits(16, 16, 0));
        assert!(!heap_range_fits(16, 8, 9));
        assert!(!heap_range_fits(16, usize::MAX - 7, 16));
    }

    #[test]
    fn audio_lock_is_off_until_asked() {
        assert!(!env_switch_on_value(None));
        assert!(!env_switch_on_value(Some("")));
        assert!(!env_switch_on_value(Some("0")));
        assert!(!env_switch_on_value(Some(" off ")));
        assert!(!env_switch_on_value(Some("False")));
        assert!(env_switch_on_value(Some("1")));
        assert!(env_switch_on_value(Some("on")));
        assert!(env_switch_on_value(Some("TRUE")));
    }

    #[test]
    fn the_coprocessor_table_has_room_after_its_last_method() {
        let raw_bytes = size_of::<AcpMethods>();
        assert!(raw_bytes >= (6 + 8) * 8, "{raw_bytes} bytes of table");
        let table = std::ptr::from_ref(&ACP_METHODS).cast::<*const ()>();
        let mut visited = Vec::new();
        for index in 6..6 + 8 {
            // SAFETY: a `repr(C)` table of function pointers, of at least this many.
            let record = unsafe { table.add(index).read() };
            assert!(!record.is_null(), "entry {index}");
            assert!(!visited.contains(&record), "entry {index} repeats");
            visited.push(record);
            type Spare = extern "system" fn(*mut Acp) -> HRESULT;
            // SAFETY: a spare entry, which takes the object and returns a result.
            let spare: Spare = unsafe { std::mem::transmute(record) };
            assert_eq!(
                spare(std::ptr::null_mut()),
                crate::modules::xasync::E_NOTIMPL
            );
        }
    }

    #[test]
    fn heap_maps_every_byte_of_a_block() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut pointer, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut pointer, &mut apu, 0x100, 128, 1), S_OK);
        assert!(apu != 0 && apu.is_multiple_of(128));
        let nested = pointer.cast::<u8>().wrapping_add(0x40).cast_const().cast();
        assert_eq!(ApuMapVirtualAddress(nested), apu + 0x40);
        assert!(ApuIsVirtualAddressValid(pointer, 128));
        assert_eq!(
            heap_unmap(apu + 4),
            Some(pointer.cast::<u8>().wrapping_add(4))
        );
        ApuFree(pointer);
        assert_eq!(ApuMapVirtualAddress(pointer), 0);
        assert_eq!(ApuAlloc(&mut pointer, &mut apu, 0x100, 6, 1), E_INVALIDARG);
    }

    /// The context arrays and the heap exist once per process: tests that
    /// allocate from them run one at a time (a concurrent allocation could
    /// take a freed range a test expects back).
    static CONTEXT_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn heap_reuses_freed_addresses() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut left, mut right, mut c) = (
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        let (mut apu_a, mut apu_b, mut apu_c) = (0, 0, 0);
        assert_eq!(ApuAlloc(&mut left, &mut apu_a, 0x1000, 0x1000, 1), S_OK);
        assert_eq!(ApuAlloc(&mut right, &mut apu_b, 0x1000, 0x1000, 1), S_OK);
        ApuFree(left);
        assert_eq!(ApuAlloc(&mut c, &mut apu_c, 0x800, 0x800, 1), S_OK);
        // The freed range is free again, whichever part `c` took.
        assert!(
            lock(&HEAP)
                .free
                .iter()
                .any(|(&s, &e)| s <= apu_a + 0x800 && apu_a + 0x1000 <= e)
                || apu_c == apu_a
        );
        assert_eq!(
            ApuMapApuAddress(apu_b + 8),
            right.cast::<u8>().wrapping_add(8).cast()
        );
        assert!(ApuMapApuAddress(0).is_null());
        assert_eq!(
            ApuCreateHeap(64 << 20, 0),
            0x8ACA_0001_u32 as i32,
            "too late"
        );
        ApuFree(right);
        ApuFree(c);
    }

    /// The state of each heap counts what was allocated from it. (Other
    /// tests share the heap, so the counts are lower bounds.)
    #[test]
    fn heap_state_counts_each_heap() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut pointer = std::ptr::null_mut();
        assert_eq!(
            ApuAlloc(&mut pointer, std::ptr::null_mut(), 100, 64, 2),
            S_OK
        );
        let mut current_state = ApuHeapState::default();
        assert_eq!(ApuHeapGetState(&mut current_state, 2), S_OK);
        assert!(
            current_state.allocations >= 1 && current_state.bytes_allocated >= 100,
            "{current_state:?}"
        );
        assert_eq!(ApuHeapGetState(&mut current_state, 3), E_INVALIDARG);
        assert_eq!(ApuHeapGetState(std::ptr::null_mut(), 1), E_INVALIDARG);
        assert_eq!(size_of::<ApuHeapState>(), 20);
        ApuFree(pointer);
    }

    /// Two packets of three silent mono frames each: a fixed one-subframe
    /// layout, no transmitted coefficients.
    fn silent_stream() -> Vec<u8> {
        let mut payload = vec![0xffu8; 2 * xma::PACKET_BYTES];
        let mut put = |location: usize, value: u32, width: usize| {
            for index in 0..width {
                let (p, bit) = (location + index, (value >> (width - 1 - index)) & 1);
                payload[p / 8] =
                    (payload[p / 8] & !(0x80 >> (p % 8))) | ((bit as u8) << (7 - p % 8));
            }
        };
        for packet in 0..2 {
            let base = packet * xma::PACKET_BYTES * 8;
            put(base, 3 << 26, 32);
            for frame in 0..3 {
                let location = base + 32 + frame * 31;
                put(location, 31, 15); // length
                put(location + 15, 0b10, 2); // fixed layout, one 512-sample subframe
                put(location + 17, 0, 8 + 1 + 3 + 2); // gain, no trim, empty subframe
            }
        }
        payload
    }

    fn observed_context(index: u32) -> ContextWords {
        let xma = xma();
        let ring = lock(&xma.slots[index as usize].ring);
        xma.context(index).unwrap().snapshot(&ring)
    }

    fn set_context_field(index: u32, data_word: usize, shift: u32, bit_pattern: u32, value: u32) {
        let xma = xma();
        let _ring = lock(&xma.slots[index as usize].ring);
        xma.context(index)
            .unwrap()
            .set_field(data_word, shift, bit_pattern, value);
    }

    /// Run real decoding while the mixer's read command updates the same
    /// context. Also run this under ThreadSanitizer: progress alone does
    /// not detect unsynchronized volatile reads/writes of shared words.
    #[test]
    fn xma_decode_and_mixer_reads_share_context_safely() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut data_words = [0u32; 16];
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: the input allocation holds both packets.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut output, &mut output_apu, 4 * BLOCK_BYTES as u32, 256, 2),
            S_OK
        );
        let mut voice = queued_voice(0);
        voice.ended = false;
        let current_state = std::sync::Arc::new(Xma {
            array: data_words.as_mut_ptr() as usize,
            slots: vec![Slot {
                voice: Mutex::new(Some(voice)),
                ring: Mutex::new(Taken::default()),
                state: AtomicU8::new(SLOT_ACTIVE),
            }],
        });
        let context = current_state.context(0).unwrap();
        context.set(0, 2 | 20 << 12 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(3, 32);
        context.set(4, 63);
        context.set(5, input_apu);
        context.set(7, output_apu);
        let begin = std::sync::Arc::new(std::sync::Barrier::new(2));
        let decoder = current_state.clone();
        let decoder_start = begin.clone();
        let worker_thread = std::thread::spawn(move || {
            decoder_start.wait();
            let mut busy = Vec::new();
            for _ in 0..1000 {
                decoder.pump(&mut busy);
                #[cfg(feature = "diagnostics")]
                voice_log(&decoder);
                std::thread::yield_now();
            }
        });
        begin.wait();
        for _ in 0..1000 {
            current_state.advance_read(0, 1);
            std::thread::yield_now();
        }
        worker_thread.join().unwrap();
        assert_eq!(lock(&current_state.slots[0].ring).blocks, 1000);
        assert!(
            lock(&current_state.slots[0].voice)
                .as_ref()
                .unwrap()
                .trace
                .frames
                > 0
        );
        ApuFree(input);
        ApuFree(output);
    }

    #[test]
    fn xma_snapshot_keeps_format_and_merges_only_changed_fields() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut data_words = [0u32; 16];
        let current_state = Xma {
            array: data_words.as_mut_ptr() as usize,
            slots: vec![Slot::default()],
        };
        let context = current_state.context(0).unwrap();
        context.set(0, 2 | 1 << 20 | 4 << 22 | 3 << 27);
        // Input 1 size, loop end/start skips, initial skip, 48 kHz stereo;
        // the output starts full (writable is clear).
        context.set(1, 3 | 2 << 12 | 5 << 17 | 2 << 24 | 3 << 27 | 1 << 29);
        let mut decoding = DecoderContext::new(context, &current_state.slots[0].ring);
        // The snapshot is alive, but holds no ring guard: the mixer can
        // free a block and set writable immediately.
        current_state.advance_read(0, 1);
        {
            let _ring = lock(&current_state.slots[0].ring);
            // Model live changes after the snapshot was taken.
            context.set_field(0, 0, 12, 9);
            context.set_field(0, 27, 5, 2);
        }
        decoding.set_field(0, 20, 1, 0);
        let alive = context.snapshot(&lock(&current_state.slots[0].ring));
        assert_eq!(decoding.channels(), 2);
        assert_eq!(decoding.rate(), 48_000);
        assert_eq!(decoding.field(1, 0, 12), 3);
        assert_eq!(decoding.field(1, 12, 2), 2);
        assert_eq!(decoding.field(1, 17, 3), 5);
        assert_eq!(decoding.field(1, 24, 3), 2);
        assert_eq!(
            decoding.field(1, 31, 1),
            0,
            "format reads use the private snapshot"
        );
        assert_eq!(alive.field(1, 31, 1), 1, "the mixer's update survives");
        assert_eq!(alive.field(9, 0, 5), 1);
        assert_eq!(alive.field(0, 20, 1), 0, "decoder change was applied");
        assert_eq!(
            alive.field(0, 0, 12),
            9,
            "unrelated live fields were not overwritten"
        );
        assert_eq!(alive.field(0, 27, 5), 2);
    }

    #[test]
    fn xma_publication_uses_the_live_read_position() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut data_words = [0u32; 16];
        let current_state = Xma {
            array: data_words.as_mut_ptr() as usize,
            slots: vec![Slot::default()],
        };
        let context = current_state.context(0).unwrap();
        context.set(0, 4 << 22 | 3 << 27);
        context.set(1, 1 << 31);
        let ring = &current_state.slots[0].ring;
        let decoding = DecoderContext::new(context, ring);
        assert_eq!(decoding.field(9, 0, 5), 0);
        // A write wrapping to 0 would fill the ring against the snapshot's
        // old read position. A mixer read during decoding makes room.
        current_state.advance_read(0, 1);
        publish(context, 4, 0, ring);
        let alive = context.snapshot(&lock(ring));
        assert_eq!(alive.field(0, 27, 5), 0);
        assert_eq!(alive.field(9, 0, 5), 1);
        assert_eq!(
            alive.field(1, 31, 1),
            1,
            "do not lose the mixer's freed space"
        );
        // Publication still marks a ring full when its LIVE positions meet.
        current_state.advance_read(0, 3);
        publish(context, 4, 0, ring);
        assert_eq!(context.snapshot(&lock(ring)).field(1, 31, 1), 0);
    }

    #[test]
    fn xma_read_commands_do_not_wait_for_decoder_state() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut data_words = [0u32; 16];
        let current_state = std::sync::Arc::new(Xma {
            array: data_words.as_mut_ptr() as usize,
            slots: vec![Slot::default()],
        });
        let context = current_state.context(0).unwrap();
        context.set(0, 4 << 22);
        let decoding = lock(&current_state.slots[0].voice);
        let reader = current_state.clone();
        let (done, finished) = std::sync::mpsc::channel();
        let worker_thread = std::thread::spawn(move || {
            reader.advance_read(0, 1);
            done.send(()).unwrap();
        });
        let completed = finished
            .recv_timeout(std::time::Duration::from_secs(5))
            .is_ok();
        // Always release/join before asserting, so a regression does not
        // leave a thread using the context after its storage is released.
        drop(decoding);
        worker_thread.join().unwrap();
        assert!(completed, "the mixer waited for the decoder's voice lock");
        assert_eq!(context.field(9, 0, 5), 1);
        assert_eq!(context.field(1, 31, 1), 1);
        assert_eq!(lock(&current_state.slots[0].ring).blocks, 1);
    }

    fn queued_voice(blocks: usize) -> Voice {
        Voice {
            decoder: None,
            pcm: iter::repeat_n(0, blocks * SAMPLES_PER_BLOCK).collect(),
            scratch: Vec::new(),
            frame_buf: Vec::new(),
            frame_cursor: xma::PacketCursor::default(),
            skip: 0,
            ended: true,
            starved_since: None,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
            },
        }
    }

    #[test]
    fn xma_visits_the_next_voice_before_refilling_the_first() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut data_words = [0u32; 32];
        let current_state = std::sync::Arc::new(Xma {
            array: data_words.as_mut_ptr() as usize,
            slots: (0..2)
                .map(|_| Slot {
                    voice: Mutex::new(Some(queued_voice(4))),
                    ring: Mutex::new(Taken::default()),
                    state: AtomicU8::new(SLOT_ACTIVE),
                })
                .collect(),
        });
        let mut outputs = Vec::new();
        for index in 0..2 {
            let (mut output, mut apu) = (std::ptr::null_mut(), 0);
            assert_eq!(
                ApuAlloc(&mut output, &mut apu, 4 * BLOCK_BYTES as u32, 256, 2),
                S_OK
            );
            outputs.push(output);
            let context = current_state.context(index).unwrap();
            context.set(0, 4 << 22);
            context.set(1, 1 << 31);
            context.set(7, apu);
        }
        // Block voice 1. Voice 0 must publish only its first block before
        // the scheduler visits voice 1, regardless of CPU timing.
        let second = lock(&current_state.slots[1].voice);
        let decoder = current_state.clone();
        let worker_thread = std::thread::spawn(move || decoder.pump(&mut Vec::new()));
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let first = loop {
            let produced = current_state.slots[0]
                .voice
                .try_lock()
                .ok()
                .and_then(|value| value.as_ref().map(|item| item.trace.produced));
            if produced.is_some_and(|this_produced| this_produced > 0) || Instant::now() >= deadline
            {
                break produced;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        drop(second);
        worker_thread.join().unwrap();
        outputs
            .into_iter()
            .for_each(|this_output| ApuFree(this_output));
        assert_eq!(
            first,
            Some(SAMPLES_PER_BLOCK),
            "one voice filled before the next got a turn"
        );
    }

    /// A read block past the end of the ring (6 on a ring of four) is block
    /// 2 of it: a stream that loops forever fills blocks 0 and 1 and the
    /// pass ends. It used to fill the ring for good, holding the voice.
    #[test]
    fn xma_read_blocks_past_the_ring_end_wrap() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 4, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let context = Context(request.arrays[4].cast::<u32>().wrapping_add(16));
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut output, &mut output_apu, 0x400, 0x100, 2),
            S_OK
        );
        // SAFETY: the ring was just allocated.
        unsafe { output.cast::<u8>().write_bytes(0x55, 0x400) };

        // As in `xma_contexts_decode_into_their_output_rings`, but looping
        // forever from the first frame to the last, and read block 6.
        context.set(0, 2 | 255 << 12 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(3, 32);
        context.set(4, (xma::PACKET_BYTES * 8 + 32 + 2 * 31) as u32);
        context.set(5, input_apu);
        context.set(7, output_apu);
        context.set(9, 6);

        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let this_vtable = unsafe { (*acp).vtable };
        assert_eq!((this_vtable.connect)(acp, 0x1000, 0x1000), S_OK);
        let submit = |command: u32, data_words: &[u32]| {
            assert_eq!(
                (this_vtable.submit)(acp, command, 0xf1, u32::MAX, data_words.as_ptr().cast(), 0),
                S_OK
            );
        };
        submit(ENABLE_XMA, &[1]);
        // A pass on a thread of its own (the decoding thread runs them too),
        // so that one that never ends fails this test instead of hanging it.
        let (finished, passed) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            xma().pump(&mut Vec::new());
            let _ = finished.send(());
        });
        let five = std::time::Duration::from_secs(5);
        let wait = || passed.recv_timeout(five).is_ok();
        let ended = wait();
        if !ended {
            // End it as a full ring would, to release the contexts below.
            set_context_field(1, 1, 31, 1, 0);
            assert!(wait(), "the XMA pass did not end on a full ring either");
        }
        let data_words = observed_context(1);
        let (write, writable) = (data_words.field(0, 27, 5), data_words.field(1, 31, 1));
        // SAFETY: the ring.
        let ring = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), 0x400) }.to_vec();

        submit(DISABLE_XMA, &[1]);
        (this_vtable.release)(acp);
        ApuFree(input);
        ApuFree(output);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        assert!(ended, "the XMA pass never ended");
        // Blocks 0 and 1 written (silence), 2 and 3 left for the title.
        assert_eq!((write, writable), (2, 0));
        assert!(ring[..0x200].iter().all(|&item| item == 0));
        assert!(ring[0x200..].iter().all(|&item| item == 0x55));
    }

    /// A write block past the end of the ring (6 on a ring of four) is block
    /// 2 of it: blocks 2, 3 and 0 are filled, up to the read block (1). It
    /// used to write block 6 first, past the ring's end.
    #[test]
    fn xma_write_blocks_past_the_ring_end_wrap() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 4, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let context = Context(request.arrays[4].cast::<u32>().wrapping_add(16));
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut output, &mut output_apu, 0x800, 0x100, 2),
            S_OK
        );
        // SAFETY: the allocation was just made: the ring (four blocks) and a guard
        // area after it, which the pass must not touch.
        unsafe { output.cast::<u8>().write_bytes(0x55, 0x800) };

        // As in `xma_contexts_decode_into_their_output_rings`, but looping
        // forever from the first frame to the last; write block 6, read block 1.
        context.set(0, 2 | 255 << 12 | 1 << 20 | 4 << 22 | 6 << 27);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(3, 32);
        context.set(4, (xma::PACKET_BYTES * 8 + 32 + 2 * 31) as u32);
        context.set(5, input_apu);
        context.set(7, output_apu);
        context.set(9, 1);

        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let this_vtable = unsafe { (*acp).vtable };
        assert_eq!((this_vtable.connect)(acp, 0x1000, 0x1000), S_OK);
        let submit = |command: u32, data_words: &[u32]| {
            assert_eq!(
                (this_vtable.submit)(acp, command, 0xf1, u32::MAX, data_words.as_ptr().cast(), 0),
                S_OK
            );
        };
        submit(ENABLE_XMA, &[1]);
        // A pass on a thread of its own (the decoding thread runs them too),
        // so that one that never ends fails this test instead of hanging it.
        let (finished, passed) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            xma().pump(&mut Vec::new());
            let _ = finished.send(());
        });
        let five = std::time::Duration::from_secs(5);
        let wait = || passed.recv_timeout(five).is_ok();
        let ended = wait();
        if !ended {
            // End it as a full ring would, to release the contexts below.
            set_context_field(1, 1, 31, 1, 0);
            assert!(wait(), "the XMA pass did not end on a full ring either");
        }
        let data_words = observed_context(1);
        let (write, writable) = (data_words.field(0, 27, 5), data_words.field(1, 31, 1));
        // SAFETY: the ring.
        let ring = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), 0x800) }.to_vec();

        submit(DISABLE_XMA, &[1]);
        (this_vtable.release)(acp);
        ApuFree(input);
        ApuFree(output);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        assert!(ended, "the XMA pass never ended");
        // Blocks 2, 3 and 0 written (silence), 1 left for the title, and
        // nothing past the ring.
        assert_eq!((write, writable), (1, 0));
        assert!(
            ring[0x400..].iter().all(|&item| item == 0x55),
            "written past the ring"
        );
        let block = |number: usize| &ring[number * 0x100..(number + 1) * 0x100];
        assert!(
            [0, 2, 3]
                .iter()
                .all(|&item| block(item).iter().all(|&this_item| this_item == 0))
        );
        assert!(block(1).iter().all(|&item| item == 0x55));
    }

    #[test]
    fn xma_contexts_decode_into_their_output_rings() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 4, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let context = Context(request.arrays[4].cast::<u32>().wrapping_add(16));

        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut output, &mut output_apu, 0x400, 0x100, 2),
            S_OK
        );
        // SAFETY: the ring was just allocated.
        unsafe { output.cast::<u8>().write_bytes(0x55, 0x400) };

        // As the title sets one up: two packets, input 0 valid, a ring of
        // four blocks, writable, 48 kHz mono, reading from the first frame.
        context.set(0, 2 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(5, input_apu);
        context.set(7, output_apu);

        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let this_vtable = unsafe { (*acp).vtable };
        assert_eq!((this_vtable.connect)(acp, 0x1000, 0x1000), S_OK);
        let submit = |command: u32, data_words: &[u32]| {
            assert_eq!(
                (this_vtable.submit)(acp, command, 0xf1, u32::MAX, data_words.as_ptr().cast(), 0),
                S_OK
            );
        };
        submit(ENABLE_XMA, &[1]);
        xma().pump(&mut Vec::new());
        // Full: all four blocks written (silence), the write block wrapped
        // onto the read block, and the ring no longer writable.
        assert_eq!(observed_context(1).field(0, 27, 5), 0);
        assert_eq!(observed_context(1).field(1, 31, 1), 0);
        // SAFETY: the ring.
        let ring = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), 0x400) };
        assert!(ring.iter().all(|&this_ring| this_ring == 0));

        // Read four blocks at a time until the input has run out and the
        // ring keeps room (the decoding thread may fill it too).
        for _ in 0..20 {
            submit(ADVANCE_XMA_READ, &[1, 4]);
            xma().pump(&mut Vec::new());
            let data_words = observed_context(1);
            if data_words.field(2, 31, 1) == 1 && data_words.field(1, 31, 1) == 1 {
                break;
            }
        }
        // Six frames and the flushed tail: 3,328 samples, 26 blocks.
        let produced = |x: &Xma| {
            lock(&x.slots[1].voice)
                .as_ref()
                .map(|item| item.trace.produced)
        };
        assert_eq!(produced(&xma()), Some(26 * SAMPLES_PER_BLOCK));
        assert_eq!(observed_context(1).field(0, 20, 2), 0, "input used up");
        assert_eq!(observed_context(1).field(2, 26, 5), INPUT_INVALID);

        // A count near `u32::MAX` wraps the read block like any other
        // (3 + 0xffff_ffff blocks on a ring of four is block 2); the sum
        // used to overflow.
        set_context_field(1, 9, 0, 5, 3);
        submit(ADVANCE_XMA_READ, &[1, u32::MAX]);
        assert_eq!(observed_context(1).field(9, 0, 5), 2);

        // Refill the other input without disabling the voice. The next
        // block must take a fresh snapshot, notice the new valid bit and
        // packet count, and clear the old input-exhaustion flags.
        {
            let current_state = xma();
            let _ring = lock(&current_state.slots[1].ring);
            context.set(6, input_apu);
            context.set_field(1, 0, 12, 2);
            context.set_field(0, 21, 1, 1);
        }
        xma().pump(&mut Vec::new());
        assert!(produced(&xma()).unwrap() > 26 * SAMPLES_PER_BLOCK);
        let data_words = observed_context(1);
        assert_eq!(
            data_words.field(4, 31, 1),
            1,
            "switched to the refilled input"
        );
        assert_eq!(
            data_words.field(2, 26, 6),
            0,
            "input exhaustion flags cleared"
        );

        submit(DISABLE_XMA, &[1]);
        assert_eq!(produced(&xma()), None);
        (this_vtable.release)(acp);
        ApuFree(input);
        ApuFree(output);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
    }

    /// A context with an overlap buffer keeps its carry there when its
    /// input runs out, instead of flushing it; the next context of the voice
    /// goes on from it, once.
    #[test]
    fn consecutive_contexts_go_on_through_the_overlap_buffer() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        // A small buffer in a block of its own, smaller than the whole
        // carry: it used to be refused there, so the carry was never kept.
        let (mut overlap, mut overlap_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut overlap, &mut overlap_apu, 0x100, 0x80, 2),
            S_OK
        );
        // SAFETY: the buffer just allocated.
        unsafe { overlap.cast::<u8>().write_bytes(0x55, 0x100) };

        let mut data_words = [0u32; 16];
        let context = Context(data_words.as_mut_ptr());
        // Two packets, input 0 valid, 48 kHz mono, an overlap buffer.
        context.set(0, 2 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(5, input_apu);
        context.set(8, overlap_apu);
        let mut voice = Voice {
            decoder: None,
            pcm: VecDeque::new(),
            scratch: Vec::new(),
            frame_buf: Vec::new(),
            frame_cursor: xma::PacketCursor::default(),
            skip: 0,
            ended: false,
            starved_since: None,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
            },
        };
        let ring = Mutex::new(Taken::default());
        let mut decoding = DecoderContext::new(context, &ring);
        for _ in 0..32 {
            if !decode(&mut decoding, &mut voice, 0) || voice.ended {
                break;
            }
        }
        assert!(voice.ended);
        // Six frames, and no tail: it went to the buffer.
        assert_eq!(voice.pcm.len(), 6 * xma::FRAME_SAMPLES);
        // SAFETY: the buffer just allocated.
        let retained = unsafe { std::slice::from_raw_parts(overlap.cast::<u8>(), 0x100) }.to_vec();
        assert_eq!((&retained[..4], retained[4]), (&CARRY_TAG[..], 1));
        assert!(
            retained[CARRY_MARK_BYTES..]
                .iter()
                .all(|&item| item == 0x55),
            "written past the marker"
        );

        // The next context, given the same buffer, goes on from it; once.
        let mut next = [0u32; 16];
        let following = Context(next.as_mut_ptr());
        following.set(1, 3 << 27);
        following.set(8, overlap_apu);
        let following = following.snapshot(&lock(&ring));
        let continued = resume_carry(following, 1, following.rate())
            .expect("next context gets the saved overlap");
        assert!(
            resume_carry(following, 1, following.rate()).is_none(),
            "gone on from once"
        );
        // Save again from the new owner. A context of other channels does not take it.
        assert!(save_carry(decoding.words, &continued));
        assert!(resume_carry(following, 2, 48_000).is_none());

        // A title that copies the buffer's bytes to another buffer: the
        // marker goes with them, and the carry with it.
        let (mut duplicate, mut copy_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut duplicate, &mut copy_apu, 0x100, 0x80, 2),
            S_OK
        );
        // SAFETY: both buffers are 0x100 bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(overlap.cast::<u8>(), duplicate.cast::<u8>(), 0x100)
        };
        let following = overlap_context(copy_apu);
        assert!(
            resume_carry(following, 1, following.rate()).is_some(),
            "went on from the copy"
        );
        ApuFree(input);
        ApuFree(overlap);
        ApuFree(duplicate);
    }

    /// A context of 48 kHz mono reading its overlap from `apu`, as a
    /// worker sees it.
    fn overlap_context(apu: u32) -> ContextWords {
        let mut data_words = [0u32; 16];
        data_words[1] = 3 << 27;
        data_words[8] = apu;
        ContextWords(data_words)
    }

    /// Past `CARRIES_KEPT` carries the oldest is dropped: its marker then
    /// names nothing, so the context starts afresh rather than going on
    /// from a carry of another voice; newer markers still go on.
    #[test]
    fn the_oldest_carry_is_dropped_and_its_marker_fails_closed() {
        let _serial = lock(&CONTEXT_TESTS);
        let decoder = xma::Decoder::new(1, 48_000);
        let (mut first, mut a_apu) = (std::ptr::null_mut(), 0);
        let (mut second, mut b_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut first, &mut a_apu, 0x100, 0x80, 2), S_OK);
        assert_eq!(ApuAlloc(&mut second, &mut b_apu, 0x100, 0x80, 2), S_OK);
        lock(&CARRIES).kept.clear();
        let (context_a, context_b) = (overlap_context(a_apu), overlap_context(b_apu));

        assert!(save_carry(context_a, &decoder));
        // Each save into `b` over a cleared marker leaves the one before
        // behind, as a buffer the title reused for something else would.
        for _ in 0..CARRIES_KEPT {
            // SAFETY: the buffer just allocated.
            unsafe { second.cast::<u8>().write_bytes(0, CARRY_MARK_BYTES) };
            assert!(save_carry(context_b, &decoder));
        }
        assert_eq!(lock(&CARRIES).kept.len(), CARRIES_KEPT);

        let kept_before = lock(&CARRIES).kept.len();
        assert!(resume_carry(context_a, 1, 48_000).is_none(), "dropped");
        // SAFETY: the buffer just allocated.
        let marker = unsafe { std::slice::from_raw_parts(first.cast::<u8>(), 4) };
        assert_eq!(marker, [0; 4], "the stale marker is cleared");
        assert_eq!(
            lock(&CARRIES).kept.len(),
            kept_before,
            "no other carry taken"
        );
        assert!(resume_carry(context_a, 1, 48_000).is_none());

        // The newest goes on, once.
        assert!(resume_carry(context_b, 1, 48_000).is_some());
        assert!(resume_carry(context_b, 1, 48_000).is_none());
        lock(&CARRIES).kept.clear();
        ApuFree(first);
        ApuFree(second);
    }

    /// Releasing the contexts drops every kept carry: a marker left in a
    /// buffer from before does not go on in the contexts allocated after.
    #[test]
    fn releasing_the_contexts_drops_the_carries() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 1, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let (mut buffer, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut buffer, &mut apu, 0x100, 0x80, 2), S_OK);
        let context = overlap_context(apu);
        assert!(save_carry(context, &xma::Decoder::new(1, 48_000)));
        assert!(!lock(&CARRIES).kept.is_empty());

        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        assert!(lock(&CARRIES).kept.is_empty());
        assert!(resume_carry(context, 1, 48_000).is_none());
        ApuFree(buffer);
    }

    /// A loop over the first two frames, which ends after the second
    /// frame's second subframe and starts two subframes into the first.
    /// Each end of the loop is cut in its own frame.
    #[test]
    fn a_loop_skips_subframes_of_its_first_frame() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };

        // Frames start at bits 32, 63 and 94 of each packet.
        let (first, second, third) = (32, 63, 94);
        let (end_subframe, skip_subframes) = (1, 2);
        let mut data_words = [0u32; 16];
        let context = Context(data_words.as_mut_ptr());
        // Two packets, one loop, input 0 valid; 48 kHz mono.
        context.set(0, 2 | 1 << 12 | 1 << 20 | 4 << 22);
        context.set(
            1,
            1 << 31 | 3 << 27 | end_subframe << 12 | skip_subframes << 17,
        );
        context.set(2, first);
        context.set(3, first);
        context.set(4, second);
        context.set(5, input_apu);
        let mut voice = Voice {
            decoder: None,
            pcm: VecDeque::new(),
            scratch: Vec::new(),
            frame_buf: Vec::new(),
            frame_cursor: xma::PacketCursor::default(),
            skip: 0,
            ended: false,
            starved_since: None,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
            },
        };
        let ring = Mutex::new(Taken::default());
        let mut decoding = DecoderContext::new(context, &ring);
        let mut step = |expect_next: u32| {
            let earlier = voice.pcm.len();
            assert!(decode(&mut decoding, &mut voice, 0));
            assert_eq!(context.field(2, 0, 26), expect_next);
            voice.pcm.len() - earlier
        };
        let subframe = xma::SUBFRAME_SAMPLES;
        // Before the loop: the first frame whole.
        assert_eq!(step(second), 4 * subframe);
        // The loop's last frame: its first two subframes, then back.
        assert_eq!(step(first), 2 * subframe, "the loop's last frame");
        assert_eq!(context.field(0, 12, 8), 0, "one loop, taken");
        // The loop's first frame again: without its first two subframes.
        assert_eq!(step(second), 2 * subframe, "the loop's first frame");
        // No loops left: both frames whole, and on to the third.
        assert_eq!(step(third), 4 * subframe);
        ApuFree(input);
    }

    #[test]
    fn full_message_queues_count_drops() {
        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let this_vtable = unsafe { (*acp).vtable };
        assert_eq!((this_vtable.connect)(acp, 16, 2), S_OK);
        let bit_mask = COMMAND_COMPLETED;
        assert_eq!(
            (this_vtable.submit)(
                acp,
                REGISTER_MESSAGES,
                0,
                u32::MAX,
                (&raw const bit_mask).cast(),
                0
            ),
            S_OK
        );
        for index in 1..=4 {
            assert_eq!(
                (this_vtable.submit)(acp, 12, index, u32::MAX, std::ptr::null(), 0),
                S_OK
            );
        }
        assert_eq!((this_vtable.message_count)(acp), 2);
        let mut notice = Message {
            kind: 0,
            dropped: 0,
            usec: 0,
            data: [0; 16],
        };
        assert!(
            (this_vtable.pop_message)(acp, &mut notice)
                && (this_vtable.pop_message)(acp, &mut notice)
        );
        assert_eq!(
            (this_vtable.submit)(acp, 12, 5, u32::MAX, std::ptr::null(), 0),
            S_OK
        );
        assert!((this_vtable.pop_message)(acp, &mut notice));
        let discarded = notice.dropped;
        assert_eq!(discarded, 2);
        (this_vtable.release)(acp);
    }

    #[test]
    fn startup_as_fmod_does_it() {
        let _serial = lock(&CONTEXT_TESTS);
        // Context arrays: rate conversion, DMA and XMA.
        let mut request = ShapeContexts {
            counts: [0x200, 0, 0, 0x400, 0x200, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(size_of::<ShapeContexts>(), 0x60);
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let arrays = request.arrays;
        assert!(!arrays[0].is_null() && !arrays[3].is_null() && !arrays[4].is_null());
        assert!(arrays[1].is_null());
        // SAFETY: 0x200 rate-conversion contexts of 32 bytes were allocated.
        unsafe { arrays[0].cast::<u8>().write_bytes(0, 0x200 << 5) };

        // Connect, register every message but frame starts, then wait for
        // the registration to be acknowledged.
        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let this_vtable = unsafe { (*acp).vtable };
        assert_eq!((this_vtable.connect)(acp, 0x804, 0x804), S_OK);
        let bit_mask = 0xfe_u32;
        let payload = (&raw const bit_mask).cast();
        assert_eq!(
            (this_vtable.submit)(acp, REGISTER_MESSAGES, 1, u32::MAX, payload, 0),
            S_OK
        );
        let mut notice = Message {
            kind: 0,
            dropped: 0,
            usec: 0,
            data: [0; 16],
        };
        assert!((this_vtable.pop_message)(acp, &mut notice));
        let (category, discarded) = (notice.kind, notice.dropped);
        assert_eq!((category, discarded), (COMMAND_COMPLETED, 0));
        assert_eq!(
            u64::from_le_bytes(notice.data[4..12].try_into().unwrap()),
            1
        );
        assert!(!(this_vtable.pop_message)(acp, &mut notice));
        assert_eq!((this_vtable.disconnect)(acp), S_OK);
        assert_eq!((this_vtable.message_count)(acp), 1, "disconnected");
        (this_vtable.release)(acp);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
    }

    #[test]
    fn step_copies_wrapped_pcm_ring_via_as_slices() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut output, &mut output_apu, 0x400, 0x100, 2),
            S_OK
        );

        let mut data_words = [0u32; 16];
        let context = Context(data_words.as_mut_ptr());
        // 2 output blocks, writable, 48 kHz mono, no valid input (ended=true tail drain).
        context.set(0, 2 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(7, output_apu);
        context.set(9, 1);

        let mut pcm = VecDeque::with_capacity(SAMPLES_PER_BLOCK + 16);
        let limit = pcm.capacity();
        let keep_first = 16usize;
        let pop_count = limit - 32;
        for _ in 0..pop_count {
            pcm.push_back(0);
        }
        for index in 0..keep_first as i16 {
            pcm.push_back((index - 64) * 10);
        }
        for _ in 0..pop_count {
            pcm.pop_front();
        }
        for index in keep_first as i16..SAMPLES_PER_BLOCK as i16 {
            pcm.push_back((index - 64) * 10);
        }
        let (s0, s1) = pcm.as_slices();
        assert!(
            !s0.is_empty() && !s1.is_empty(),
            "expected wrapped VecDeque slices"
        );

        let mut voice = Voice {
            decoder: None,
            pcm,
            scratch: Vec::new(),
            frame_buf: Vec::new(),
            frame_cursor: xma::PacketCursor::default(),
            skip: 0,
            ended: true,
            starved_since: None,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
            },
        };
        let ring = Mutex::new(Taken::default());
        assert!(step(context, &mut voice, &ring, Tuning::default()));
        assert!(voice.pcm.is_empty());
        assert_eq!(voice.trace.peak, 640);
        // SAFETY: output holds at least one 256-byte block.
        let stored = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), BLOCK_BYTES) };
        for (index, chunk) in stored.as_chunks::<2>().0.iter().enumerate() {
            assert_eq!(i16::from_le_bytes(*chunk), (index as i16 - 64) * 10);
        }
        ApuFree(output);
    }

    #[test]
    fn ring_keeping_switches_parse_and_clamp() {
        assert_eq!(parse_ms(None, 0, 500), 0);
        assert_eq!(parse_ms(Some(" 80 "), 0, 500), 80);
        assert_eq!(parse_ms(Some("9000"), 0, 500), 500);
        assert_eq!(parse_ms(Some("lots"), 60, 500), 60);
        assert_eq!(resolve_lead_ms(None, DEFAULT_AUDIO_BUFFER_MS), 60);
        assert_eq!(resolve_lead_ms(Some("0"), DEFAULT_AUDIO_BUFFER_MS), 0);
        assert_eq!(resolve_lead_ms(Some("750"), DEFAULT_AUDIO_BUFFER_MS), 500);
        assert_eq!(resolve_hold_ms(None, None, DEFAULT_XMA_HOLD_MS), 300);
        assert_eq!(resolve_hold_ms(None, Some("120"), DEFAULT_XMA_HOLD_MS), 120);
        assert_eq!(
            resolve_hold_ms(Some("50"), Some("120"), DEFAULT_XMA_HOLD_MS),
            50
        );
        assert_eq!(
            resolve_hold_ms(Some("0"), Some("120"), DEFAULT_XMA_HOLD_MS),
            0
        );
        assert_eq!(
            resolve_hold_ms(Some("5000"), None, DEFAULT_XMA_HOLD_MS),
            1000
        );
        assert_eq!(lead_samples(48_000, 60), 2880);
    }

    /// Decoded-ahead PCM fills freed ring blocks in whole blocks (holding a
    /// partial tail until `voice.ended` is true), even when the write index
    /// starts past the ring's end.
    #[test]
    fn decoded_ahead_refills_the_ring_in_whole_blocks() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(
                &mut output,
                &mut output_apu,
                4 * BLOCK_BYTES as u32,
                0x100,
                2
            ),
            S_OK
        );
        // A ring of four blocks, writable, 48 kHz mono, write block at 6 (wraps to block 2).
        let mut data_words = [0u32; 16];
        let context = Context(data_words.as_mut_ptr());
        context.set(0, 6 << 27 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(7, output_apu);
        context.set(9, 2);
        let ring = Mutex::new(Taken::default());
        let mut voice = queued_voice(0);
        voice.ended = false;
        voice.pcm = (1..=(4 * SAMPLES_PER_BLOCK + 50) as i16).collect();
        let words_snap = || context.snapshot(&lock(&ring));
        let mut blocks = 0;
        loop {
            let current_time = words_snap();
            let Some(write) = fill_block(&current_time, &mut voice) else {
                break;
            };
            publish(context, 4, write, &ring);
            blocks += 1;
        }
        assert_eq!(blocks, 4, "the ring filled");
        assert_eq!(
            (context.field(0, 27, 5), context.field(1, 31, 1)),
            (2, 0),
            "full: not writable"
        );
        // SAFETY: block 2 is the first block written; its first i16 sample must be 1.
        assert_eq!(
            unsafe {
                output
                    .cast::<u8>()
                    .add(2 * BLOCK_BYTES)
                    .cast::<i16>()
                    .read()
            },
            1
        );
        // The title consumes two blocks: 50 samples are held until input ends.
        context.set_field(9, 0, 5, 0);
        context.set_field(1, 31, 1, 1);
        assert_eq!(fill_block(&words_snap(), &mut voice), None);
        voice.ended = true;
        let write = fill_block(&words_snap(), &mut voice).expect("padded tail block");
        publish(context, 4, write, &ring);
        assert_eq!((write, context.field(1, 31, 1), voice.pcm.len()), (3, 1, 0));
        ApuFree(output);
    }

    /// `advance_read` refills freed ring blocks immediately from decoded-ahead
    /// PCM without waiting for the decoder thread, skips without blocking when
    /// the decoder holds `slot.voice`, and marks the slot drained once the tail
    /// empties.
    #[test]
    fn advance_read_refills_freed_blocks_from_decoded_ahead_pcm() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(
                &mut output,
                &mut output_apu,
                4 * BLOCK_BYTES as u32,
                0x100,
                2
            ),
            S_OK
        );
        let mut data_words = [0u32; 16];
        let mut voice = queued_voice(0);
        voice.ended = false;
        voice.pcm = (1..=(3 * SAMPLES_PER_BLOCK) as i16).collect();
        let current_state = Xma {
            array: data_words.as_mut_ptr() as usize,
            slots: vec![Slot {
                voice: Mutex::new(Some(voice)),
                ring: Mutex::new(Taken::default()),
                state: AtomicU8::new(SLOT_ACTIVE),
            }],
        };
        let context = current_state.context(0).unwrap();
        // Full 4-block ring (write == read == 0, writable == 0), 48 kHz mono.
        context.set(0, 4 << 22);
        context.set(1, 3 << 27);
        context.set(7, output_apu);
        context.set(9, 0);

        // Mixer advances read by 2 blocks: immediate refill publishes 2 blocks
        // directly from `voice.pcm` so the ring stays full (`writable == 0`).
        current_state.advance_read_with(
            0,
            2,
            Tuning {
                lead_ms: 60,
                hold_ms: 50,
            },
        );
        assert_eq!(context.field(9, 0, 5), 2);
        assert_eq!(context.field(0, 27, 5), 2);
        assert_eq!(context.field(1, 31, 1), 0, "refilled to full immediately");
        assert_eq!(
            lock(&current_state.slots[0].voice)
                .as_ref()
                .unwrap()
                .pcm
                .len(),
            SAMPLES_PER_BLOCK
        );

        // If the decoder holds `voice`, `advance_read` must not block: it leaves
        // `writable == 1` and does not touch `voice.pcm`.
        let held_voice = lock(&current_state.slots[0].voice);
        current_state.advance_read_with(
            0,
            1,
            Tuning {
                lead_ms: 60,
                hold_ms: 50,
            },
        );
        assert_eq!(context.field(9, 0, 5), 3);
        assert_eq!(context.field(0, 27, 5), 2);
        assert_eq!(
            context.field(1, 31, 1),
            1,
            "writable left set while voice locked"
        );
        drop(held_voice);

        // Mark ended and read 1 more block: final block drains and marks slot drained.
        lock(&current_state.slots[0].voice).as_mut().unwrap().ended = true;
        current_state.advance_read_with(
            0,
            1,
            Tuning {
                lead_ms: 60,
                hold_ms: 50,
            },
        );
        assert!(
            lock(&current_state.slots[0].voice)
                .as_ref()
                .unwrap()
                .pcm
                .is_empty()
        );
        assert_eq!(
            current_state.slots[0].state.load(Ordering::Acquire),
            SLOT_DRAINED
        );
        ApuFree(output);
    }

    /// With `lead_ms > 0`, `step` decodes ahead into `voice.pcm` even when the
    /// output ring is full (`writable == 0`).
    #[test]
    fn step_decodes_ahead_while_ring_is_full() {
        let _serial = lock(&CONTEXT_TESTS);
        let stream = silent_stream();
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut input, &mut input_apu, stream.len() as u32, 0x800, 2),
            S_OK
        );
        // SAFETY: `input` is newly allocated for `stream.len()` bytes.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast::<u8>(), stream.len()) };

        let mut data_words = [0u32; 16];
        let context = Context(data_words.as_mut_ptr());
        let packets = (stream.len() / xma::PACKET_BYTES) as u32;
        // Ring of 4 blocks, FULL (`writable == 0`), input 0 valid, 48 kHz mono.
        context.set(0, 4 << 22 | 1 << 20 | packets);
        context.set(1, 3 << 27);
        context.set(5, input_apu);
        let ring = Mutex::new(Taken::default());
        let mut voice = queued_voice(0);
        voice.ended = false;
        let tuning = Tuning {
            lead_ms: 60,
            hold_ms: 0,
        };

        let mut rounds = 0;
        while step(context, &mut voice, &ring, tuning) {
            rounds += 1;
            assert!(rounds <= 32, "decode-ahead must terminate");
        }
        assert!(rounds > 0, "decoded ahead while ring was full");
        assert!(
            voice.pcm.len() >= lead_samples(48_000, 60).min(xma::FRAME_SAMPLES),
            "decoded PCM buffered ahead ({} samples)",
            voice.pcm.len()
        );
        ApuFree(input);
    }

    #[test]
    fn retained_audio_range_outlives_unmapping_and_notifications_stay_in_bounds() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut host, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut host, &mut apu, 10, 16, 1), S_OK);
        let memory = heap_slice(apu, 10).unwrap();
        write_notification(apu + 1);
        write_notification(apu + 8);
        // SAFETY: the fixture owns these bytes and there is no concurrent writer.
        assert_eq!(unsafe { memory.as_bytes() }, &[0; 10]);
        write_notification(apu + 4);
        ApuFree(host);
        assert!(heap_slice(apu, 10).is_none());
        // SAFETY: memory retained the allocation and this thread is its sole reader.
        assert_eq!(
            unsafe { memory.as_bytes() },
            &[0, 0, 0, 0, 1, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn xma_dry_overlap_is_consumed_once_by_local_or_chained_refill() {
        let _serial = lock(&CONTEXT_TESTS);
        for chain_first in [false, true] {
            let (mut host, mut apu) = (std::ptr::null_mut(), 0);
            assert_eq!(ApuAlloc(&mut host, &mut apu, 64, 16, 1), S_OK);
            let mut data_words = [0u32; 16];
            let context = Context(data_words.as_mut_ptr());
            context.set(1, 3 << 27);
            context.set(8, apu);
            let ring = Mutex::new(Taken::default());
            let mut voice = queued_voice(0);
            voice.ended = false;
            voice.decoder = Some(xma::Decoder::new(1, 48_000));
            let begin = Instant::now();
            let mut decoding = DecoderContext::new(context, &ring);
            assert!(!decode_with_clock(&mut decoding, &mut voice, 50, || begin));
            assert!(voice.decoder.is_some());
            assert!(!decode_with_clock(&mut decoding, &mut voice, 50, || begin
                + Duration::from_millis(51)));
            assert!(voice.ended && voice.decoder.is_none());
            if chain_first {
                assert!(resume_carry(decoding.words, 1, 48_000).is_some());
            }
            context.set_field(0, 20, 1, 1);
            let mut decoding = DecoderContext::new(context, &ring);
            assert!(decode_with_clock(&mut decoding, &mut voice, 50, || begin
                + Duration::from_millis(52)));
            assert!(!voice.ended);
            assert_eq!(voice.decoder.is_some(), !chain_first);
            assert!(resume_carry(decoding.words, 1, 48_000).is_none());
            ApuFree(host);
        }
    }

    /// `VELO_XMA_HOLD_MS` / `VELO_XMA_STARVE_MS`: a dry voice reports
    /// `INPUT_INVALID` immediately and holds overlap state; a refill during
    /// the hold resumes seamlessly without ending; past the hold its tail ends
    /// and a later refill brings it back.
    #[test]
    fn a_dry_voice_is_held_then_ends_then_resumes() {
        let mut data_words = [0u32; 16];
        let context = Context(data_words.as_mut_ptr());
        context.set(1, 3 << 27);
        let ring = Mutex::new(Taken::default());
        let mut voice = queued_voice(0);
        voice.ended = false;

        // Dry input -> held immediately with INPUT_INVALID reported to title.
        let mut decoding = DecoderContext::new(context, &ring);
        assert!(!decode(&mut decoding, &mut voice, 50));
        assert!(
            !voice.ended && voice.starved_since.is_some(),
            "held during grace window"
        );
        assert_eq!(
            (context.field(2, 26, 5), context.field(2, 31, 1)),
            (INPUT_INVALID, 1)
        );

        // Refill arriving before the hold expires clears status without ending.
        context.set_field(0, 20, 1, 1);
        let mut decoding = DecoderContext::new(context, &ring);
        assert!(decode(&mut decoding, &mut voice, 50));
        assert!(
            !voice.ended && voice.starved_since.is_none(),
            "resumed seamlessly during hold"
        );
        assert_eq!((context.field(2, 26, 5), context.field(2, 31, 1)), (0, 0));

        // Run dry again, then expire the hold -> voice ends and clears starved_since.
        let mut decoding = DecoderContext::new(context, &ring);
        assert!(!decode(&mut decoding, &mut voice, 50));
        assert!(voice.starved_since.is_some());
        voice.starved_since = Instant::now().checked_sub(Duration::from_secs(2));
        assert!(!decode(&mut decoding, &mut voice, 50));
        assert!(
            voice.ended && voice.starved_since.is_none(),
            "ended past the hold"
        );

        // Refill arriving after ending still brings the voice back cleanly.
        context.set_field(0, 20, 1, 1);
        let mut decoding = DecoderContext::new(context, &ring);
        assert!(decode(&mut decoding, &mut voice, 50));
        assert!(!voice.ended);
        assert_eq!((context.field(2, 26, 5), context.field(2, 31, 1)), (0, 0));
    }
}

/// Sizes and offsets as the console lays them out.
#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(ShapeContexts, 96, { counts: 0, arrays: 24, apu: 72 });
        assert_layout!(Message, 28, { kind: 0, dropped: 4, usec: 8, data: 12 });
    }
}

#[cfg(test)]
mod no_endpoint_skip_tests {
    use super::*;

    #[test]
    fn no_endpoint_skip_defaults_off_and_parses_values() {
        assert!(!parse_no_endpoint_skip(None));
        for off in ["", "0", "false", "off", "no"] {
            assert!(!parse_no_endpoint_skip(Some(off)), "{off}");
        }
        for enabled in ["1", " 1 ", "true", "ON", "yes"] {
            assert!(parse_no_endpoint_skip(Some(enabled)), "{enabled}");
        }
    }
}

#[cfg(test)]
mod deadline_priority_tests {
    use super::*;

    #[test]
    fn deadline_workers_default_to_pro_audio() {
        assert_eq!(decode_priority(None, None, 0), DecodePriority::ProAudio);
        assert_eq!(decode_priority(None, None, 1), DecodePriority::ProAudio);
        assert_eq!(
            decode_priority(Some("on"), None, 0),
            DecodePriority::ProAudio
        );
    }

    #[test]
    fn disabling_audio_priority_restores_the_previous_baseline() {
        for value in ["0", "Off", " false ", "NO"] {
            assert_eq!(
                decode_priority(Some(value), None, 0),
                DecodePriority::Thread(0)
            );
            assert_eq!(
                decode_priority(Some(value), None, 1),
                DecodePriority::Thread(1)
            );
        }
    }

    #[test]
    fn explicit_priority_is_preserved() {
        assert_eq!(decode_priority(None, Some(0), 1), DecodePriority::Thread(0));
        assert_eq!(
            decode_priority(Some("1"), Some(-1), 0),
            DecodePriority::Thread(-1)
        );
    }

    #[test]
    fn context_set_field_cas_preserves_concurrent_disjoint_bits() {
        let mut data_words = [0u32; 16];
        let pointer = data_words.as_mut_ptr() as usize;
        std::thread::scope(|s| {
            let t1 = s.spawn(move || {
                let context = Context(pointer as *mut u32);
                for index in 1..=2000u32 {
                    context.set_field(0, 0, 12, index & 0xfff);
                }
            });
            let t2 = s.spawn(move || {
                let context = Context(pointer as *mut u32);
                for index in 1..=2000u32 {
                    context.set_field(0, 20, 2, index & 3);
                }
            });
            t1.join().unwrap();
            t2.join().unwrap();
        });
        let context = Context(data_words.as_mut_ptr());
        assert_eq!(context.field(0, 0, 12), 2000 & 0xfff);
        assert_eq!(context.field(0, 20, 2), 2000 & 3);
    }

    #[test]
    fn voice_buffers_pool_reuses_allocations_within_capacity() {
        let pool = Mutex::new(Vec::with_capacity(2));
        let first = take_buffers(&pool, 10);
        let pcm_cap = first.0.capacity();
        let scratch_cap = first.1.capacity();
        let frame_cap = first.2.capacity();
        assert!(pcm_cap > 0 && scratch_cap >= 2 * xma::FRAME_SAMPLES && frame_cap >= 4096);

        let voice = Voice::from_buffers(first, None, 0);
        give_buffers(&pool, voice.into_buffers());
        assert_eq!(lock(&pool).len(), 1);

        let reused = take_buffers(&pool, 10);
        assert_eq!(
            (
                reused.0.capacity(),
                reused.1.capacity(),
                reused.2.capacity()
            ),
            (pcm_cap, scratch_cap, frame_cap)
        );
        assert_eq!(lock(&pool).len(), 0);

        // Pool respects capacity and drops excess buffers.
        give_buffers(&pool, reused);
        give_buffers(&pool, new_buffers(10));
        give_buffers(&pool, new_buffers(10));
        assert_eq!(lock(&pool).len(), 2);
    }
}

#[cfg(test)]
mod residency_tests {
    use super::*;

    #[test]
    fn a_large_apu_block_is_zeroed_and_its_residency_probe_reads_a_counter() {
        let size = 32 << 20;
        let (pointer, _) = heap_alloc(size, 256, false).unwrap();
        let raw_bytes = unsafe { std::slice::from_raw_parts(pointer, size) };
        assert!(raw_bytes.iter().step_by(4096).all(|&byte| byte == 0));
        heap_free(pointer);
        if cfg!(windows) {
            let (counter, resident) = private_working_set().unwrap();
            assert!(resident > 0);
            assert!(matches!(counter, "private_ws" | "pagefile"), "{counter}");
        }
    }

    #[test]
    fn a_residency_delta_needs_two_samples_of_one_counter() {
        let mib = 1u64 << 20;
        assert_eq!(
            residency_delta(
                Some(("private_ws", 100 * mib)),
                Some(("private_ws", 501 * mib))
            ),
            Some(("private_ws", 401 << 20))
        );
        assert_eq!(
            residency_delta(Some(("pagefile", 500)), Some(("pagefile", 200))),
            Some(("pagefile", -300))
        );
        assert_eq!(
            residency_delta(Some(("private_ws", 100)), Some(("pagefile", 900))),
            None
        );
        assert_eq!(
            residency_delta(Some(("pagefile", 900)), Some(("private_ws", 100))),
            None
        );
        assert_eq!(residency_delta(None, Some(("private_ws", 900))), None);
        assert_eq!(residency_delta(Some(("private_ws", 100)), None), None);
    }
}
