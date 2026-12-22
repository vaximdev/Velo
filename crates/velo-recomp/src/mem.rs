//! Clean-room Rust surgical recompilation of the title's Heap 0 / Heap 2
//! GPU resource memory allocator & deallocator (target title 1.0.2.1):
//!
//! - `vic_AllocResourceMemoryFromHeap0or2` (`+0x2474690`, 61 B)
//! - `vic_FreeResourceMemoryFromHeap0or2` (`+0x1086b0`, 61 B)
//!
//! Every guest buffer (`vic_CreateBufferPlacedMemory`) and placed texture/resource
//! (`vic_CreateBufferResourceMemory`) allocated from Heap 0 (Cached, `0xd00000000`)
//! or Heap 2 (Write-Combined, `0xd49400000`) passes its exact `cpu_access` bits
//! (`0` = GPU-only, `1` = CPU-write, `2` = CPU-read, `3` = CPU-RW) and `heap_bits`
//! (`<= 1` = Heap 2 WC, `> 1` = Heap 0 Cached) to `vic_AllocResourceMemoryFromHeap0or2`,
//! and frees through `vic_FreeResourceMemoryFromHeap0or2`.
//!
//! Replacing these two small functions in Rust forwards each allocation's exact
//! `(address, effective_size, cpu_access, heap_bits)` and free `(address)` directly
//! into `velo-gpu::recomp_mem`, eliminating guesswork for GPU-only buffers and
//! non-CPU-read textures.

use std::mem;
use std::ptr;
use std::sync::atomic::{
    AtomicUsize,
    Ordering::{Relaxed, Release},
};

use super::{FunctionTarget, RecompStatus, STATS};

// ---------------------------------------------------------------------------
// Image offsets & verified prologue signatures (target title 1.0.2.1).

pub const ALLOC_HEAP0OR2_RVA: usize = 0x247_4690;
pub const FREE_HEAP0OR2_RVA: usize = 0x10_86b0;

const ALLOC_HEAP2_WC_RVA: usize = 0x221_ad20;
const ALLOC_HEAP0_CACHED_RVA: usize = 0x247_46d0;

const CHECK_SPECIAL_POOL_RVA: usize = 0x247_2e80;
const FREE_HEAP2_WC_RVA: usize = 0x247_2ef0;
const FREE_HEAP0_CACHED_RVA: usize = 0x0bf_ae70;

pub(crate) const ALLOC_HEAP0OR2_PROLOGUE: &[u8] = &[
    0x4d, 0x85, 0xc0, 0x74, 0x2d, 0xf6, 0xc1, 0x01, 0x74, 0x18, 0x49, 0x83, 0xc0, 0x7f, 0xb8, 0x80,
    0x00, 0x00, 0x00, 0x49, 0x83, 0xe0, 0x80, 0x49,
];

pub(crate) const FREE_HEAP0OR2_PROLOGUE: &[u8] = &[
    0x56, 0x53, 0x48, 0x83, 0xec, 0x28, 0x89, 0xcb, 0x48, 0x89, 0xd1, 0x48, 0x89, 0xd6, 0xe8, 0xbd,
    0xa7, 0x36, 0x02, 0x84, 0xc0, 0x74, 0x07, 0x48,
];

/// Callbacks into `velo-gpu::recomp_mem` passed from `apps/velo`.
#[derive(Clone, Copy, Default)]
pub struct Callbacks {
    /// `extern "system" fn(addr: u64, len: u64, cpu_access: u8, heap_bits: u8)`
    pub on_alloc: usize,
    /// `extern "system" fn(addr: u64)`
    pub on_free: usize,
    /// `extern "system" fn(size: u64, align: u64, cpu_access: u8, heap_bits: u8) -> u64`, an address to use in place of the heap's, or 0.
    pub on_place: usize,
    /// `extern "system" fn(addr: u64) -> u8`, nonzero when `addr` was placed by `on_place` and is now released.
    pub on_release: usize,
}

type OnAllocFn = unsafe extern "system" fn(u64, u64, u8, u8);
type OnFreeFn = unsafe extern "system" fn(u64);
type OnPlaceFn = unsafe extern "system" fn(u64, u64, u8, u8) -> u64;
type OnReleaseFn = unsafe extern "system" fn(u64) -> u8;

type HeapAllocFn = unsafe extern "win64" fn(u64, u64) -> *mut u8;
type CheckSpecialFn = unsafe extern "win64" fn(*mut u8) -> u8;
type HeapFreeFn = unsafe extern "win64" fn(*mut u8);

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static ON_ALLOC_CB: AtomicUsize = AtomicUsize::new(0);
static ON_FREE_CB: AtomicUsize = AtomicUsize::new(0);
static ON_PLACE_CB: AtomicUsize = AtomicUsize::new(0);
static ON_RELEASE_CB: AtomicUsize = AtomicUsize::new(0);

/// Pure calculation of `(effective_size, effective_align)` matching
/// `vic_AllocResourceMemoryFromHeap0or2` bit-for-bit.
#[inline(always)]
pub(crate) fn effective_size_align(cpu_access: u64, size: u64, alignment: u64) -> (u64, u64) {
    if (cpu_access & 1) != 0 {
        let effective_size = size.wrapping_add(0x7f) & !0x7fu64;
        let effective_align = if alignment < 0x81 { 0x80 } else { alignment };
        (effective_size, effective_align)
    } else {
        (size, alignment)
    }
}

/// Replacement for `vic_AllocResourceMemoryFromHeap0or2` (`+0x2474690`).
unsafe extern "win64" fn recomp_alloc_heap0or2(
    cpu_access: u64,
    heap_bits: u8,
    size: u64,
    alignment: u64,
) -> *mut u8 {
    if size == 0 {
        return ptr::null_mut();
    }
    let (effective_size, effective_align) = effective_size_align(cpu_access, size, alignment);
    let base = IMAGE_BASE.load(Relaxed);
    let place = ON_PLACE_CB.load(Relaxed);
    let positioned = if place == 0 {
        0
    } else {
        unsafe {
            mem::transmute::<usize, OnPlaceFn>(place)(
                effective_size,
                effective_align,
                (cpu_access & 3) as u8,
                heap_bits,
            )
        }
    };
    // SAFETY: `IMAGE_BASE` is published before detours are installed; targets
    // verified against target title 1.0.2.1.
    let pointer = if positioned != 0 {
        positioned as *mut u8
    } else {
        unsafe {
            let allocation_fn: HeapAllocFn = if heap_bits <= 1 {
                mem::transmute::<usize, HeapAllocFn>(base + ALLOC_HEAP2_WC_RVA)
            } else {
                mem::transmute::<usize, HeapAllocFn>(base + ALLOC_HEAP0_CACHED_RVA)
            };
            allocation_fn(effective_size, effective_align)
        }
    };
    if !pointer.is_null() {
        STATS.mem_allocs.fetch_add(1, Relaxed);
        let cb = ON_ALLOC_CB.load(Relaxed);
        if cb != 0 {
            // SAFETY: registered by `apps/velo` as `OnAllocFn` living for `'static`.
            unsafe {
                let on_allocation: OnAllocFn = mem::transmute(cb);
                on_allocation(
                    pointer as u64,
                    effective_size,
                    (cpu_access & 3) as u8,
                    heap_bits,
                );
            }
        }
    }
    pointer
}

/// Replacement for `vic_FreeResourceMemoryFromHeap0or2` (`+0x1086b0`).
unsafe extern "win64" fn recomp_free_heap0or2(heap_bits: u8, pointer: *mut u8) {
    let base = IMAGE_BASE.load(Relaxed);
    let release = ON_RELEASE_CB.load(Relaxed);
    if release != 0 && unsafe { mem::transmute::<usize, OnReleaseFn>(release)(pointer as u64) } != 0
    {
        STATS.mem_frees.fetch_add(1, Relaxed);
        let cb = ON_FREE_CB.load(Relaxed);
        if cb != 0 {
            unsafe { mem::transmute::<usize, OnFreeFn>(cb)(pointer as u64) };
        }
        return;
    }
    // SAFETY: verified against `FUN_1401086b0`.
    unsafe {
        let check: CheckSpecialFn = mem::transmute(base + CHECK_SPECIAL_POOL_RVA);
        if check(pointer) != 0 {
            return;
        }
        STATS.mem_frees.fetch_add(1, Relaxed);
        let cb = ON_FREE_CB.load(Relaxed);
        if cb != 0 {
            let on_free: OnFreeFn = mem::transmute(cb);
            on_free(pointer as u64);
        }
        let free_fn: HeapFreeFn = if heap_bits <= 1 {
            mem::transmute::<usize, HeapFreeFn>(base + FREE_HEAP2_WC_RVA)
        } else {
            mem::transmute::<usize, HeapFreeFn>(base + FREE_HEAP0_CACHED_RVA)
        };
        free_fn(pointer);
    }
}

/// Installs both Heap 0/2 resource allocator & deallocator detours
/// all-or-nothing (if either prologue fails verification, neither is patched).
///
/// # Safety
/// The title image of `size` bytes at `base` stays mapped and no thread runs
/// its code yet. `callbacks` must contain 0 or valid `'static` function pointers
/// matching [`OnAllocFn`] / [`OnFreeFn`].
#[cfg(windows)]
pub(crate) unsafe fn install(
    base: usize,
    size: usize,
    callbacks: Callbacks,
    pool: &mut super::DetourPool,
) -> bool {
    let targets = [
        FunctionTarget {
            name: "vic_AllocResourceMemoryFromHeap0or2",
            offset: ALLOC_HEAP0OR2_RVA,
            prologue: ALLOC_HEAP0OR2_PROLOGUE,
            replacement: recomp_alloc_heap0or2 as *const () as usize,
        },
        FunctionTarget {
            name: "vic_FreeResourceMemoryFromHeap0or2",
            offset: FREE_HEAP0OR2_RVA,
            prologue: FREE_HEAP0OR2_PROLOGUE,
            replacement: recomp_free_heap0or2 as *const () as usize,
        },
    ];

    for target in &targets {
        // SAFETY: delegated to caller.
        let check = unsafe { super::verify_target(base, size, target) };
        if check != RecompStatus::Done {
            tracing::warn!(
                func = target.name,
                offset = format_args!("{:#x}", target.offset),
                ?check,
                "surgical recomp [mem]: target did not verify"
            );
            return false;
        }
    }

    IMAGE_BASE.store(base, Release);
    ON_ALLOC_CB.store(callbacks.on_alloc, Release);
    ON_FREE_CB.store(callbacks.on_free, Release);
    ON_PLACE_CB.store(callbacks.on_place, Release);
    ON_RELEASE_CB.store(callbacks.on_release, Release);

    for target in &targets {
        // SAFETY: verified above, no thread executing title code yet.
        let status = unsafe { super::install_detour(base, size, pool, target) };
        if status != RecompStatus::Done {
            tracing::warn!(
                func = target.name,
                ?status,
                "surgical recomp [mem]: failed installing detour"
            );
            return false;
        }
        tracing::info!(
            func = target.name,
            offset = format_args!("{:#x}", target.offset),
            "surgical recomp [mem]: replaced"
        );
    }
    true
}

#[cfg(test)]
#[allow(clippy::unusual_byte_groupings)]
mod tests {
    use super::*;

    #[test]
    fn effective_size_align_matches_title_logic() {
        // cpu_access bit 0 clear (0 = GPU-only, 2 = CPU-read): unchanged.
        assert_eq!(effective_size_align(0, 100, 16), (100, 16));
        assert_eq!(effective_size_align(2, 100, 16), (100, 16));
        assert_eq!(effective_size_align(0, 4096, 4096), (4096, 4096));
        // cpu_access bit 0 set (1 = CPU-write, 3 = CPU-RW): size rounded to 128, align >= 128 if < 129.
        assert_eq!(effective_size_align(1, 1, 16), (128, 128));
        assert_eq!(effective_size_align(1, 128, 128), (128, 128));
        assert_eq!(effective_size_align(1, 129, 256), (256, 256));
        assert_eq!(effective_size_align(3, 500, 64), (512, 128));
    }

    #[cfg(windows)]
    #[test]
    fn alloc_and_free_route_to_heap0_heap2_and_invoke_callbacks() {
        use std::sync::atomic::{AtomicU8, AtomicU64};
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        static LAST_ALLOC: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
        static LAST_ACCESS: AtomicU8 = AtomicU8::new(0xff);
        static LAST_HEAP: AtomicU8 = AtomicU8::new(0xff);
        static LAST_FREE: AtomicU64 = AtomicU64::new(0);
        static HEAP2_CALLS: AtomicU64 = AtomicU64::new(0);
        static HEAP0_CALLS: AtomicU64 = AtomicU64::new(0);
        static FREE2_CALLS: AtomicU64 = AtomicU64::new(0);
        static FREE0_CALLS: AtomicU64 = AtomicU64::new(0);

        extern "win64" fn fake_alloc_h2(size: u64, _align: u64) -> *mut u8 {
            HEAP2_CALLS.fetch_add(1, Relaxed);
            (0xd5000_0000u64 + size) as *mut u8
        }
        extern "win64" fn fake_alloc_h0(size: u64, _align: u64) -> *mut u8 {
            HEAP0_CALLS.fetch_add(1, Relaxed);
            (0xd0010_0000u64 + size) as *mut u8
        }
        extern "win64" fn fake_check_special(pointer: *mut u8) -> u8 {
            u8::from(pointer as u64 == 0x1111)
        }
        extern "win64" fn fake_free_h2(_ptr: *mut u8) {
            FREE2_CALLS.fetch_add(1, Relaxed);
        }
        extern "win64" fn fake_free_h0(_ptr: *mut u8) {
            FREE0_CALLS.fetch_add(1, Relaxed);
        }
        extern "system" fn cb_alloc(address: u64, length: u64, access: u8, heap: u8) {
            LAST_ALLOC[0].store(address, Relaxed);
            LAST_ALLOC[1].store(length, Relaxed);
            LAST_ACCESS.store(access, Relaxed);
            LAST_HEAP.store(heap, Relaxed);
        }
        extern "system" fn cb_free(address: u64) {
            LAST_FREE.store(address, Relaxed);
        }

        let image_size = 0x300_0000usize;
        unsafe {
            let base = VirtualAlloc(
                std::ptr::null(),
                image_size,
                MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as usize;
            assert_ne!(base, 0);
            for image_offset in [
                ALLOC_HEAP2_WC_RVA,
                ALLOC_HEAP0_CACHED_RVA,
                CHECK_SPECIAL_POOL_RVA,
                FREE_HEAP2_WC_RVA,
                FREE_HEAP0_CACHED_RVA,
            ] {
                let page = (base + image_offset) & !0xfff;
                assert!(
                    !VirtualAlloc(page as *const _, 0x2000, MEM_COMMIT, PAGE_EXECUTE_READWRITE)
                        .is_null()
                );
            }

            let put = |image_offset: usize, target: usize| {
                let tail_jump_stub_result = super::super::tail_jump_stub(target);
                std::ptr::copy_nonoverlapping(
                    tail_jump_stub_result.as_ptr(),
                    (base + image_offset) as *mut u8,
                    tail_jump_stub_result.len(),
                );
            };
            put(ALLOC_HEAP2_WC_RVA, fake_alloc_h2 as *const () as usize);
            put(ALLOC_HEAP0_CACHED_RVA, fake_alloc_h0 as *const () as usize);
            put(
                CHECK_SPECIAL_POOL_RVA,
                fake_check_special as *const () as usize,
            );
            put(FREE_HEAP2_WC_RVA, fake_free_h2 as *const () as usize);
            put(FREE_HEAP0_CACHED_RVA, fake_free_h0 as *const () as usize);

            let previous_base = IMAGE_BASE.swap(base, Release);
            let previous_a = ON_ALLOC_CB.swap(cb_alloc as *const () as usize, Release);
            let previous_f = ON_FREE_CB.swap(cb_free as *const () as usize, Release);

            // Size 0 -> null, no alloc calls.
            assert!(recomp_alloc_heap0or2(0, 1, 0, 16).is_null());
            assert_eq!(HEAP2_CALLS.load(Relaxed), 0);

            // Heap 2 (heap_bits=1), cpu_access=0 (GPU-only).
            let p1 = recomp_alloc_heap0or2(0, 1, 0x8000, 4096);
            assert_eq!(p1 as u64, 0xd5000_8000);
            assert_eq!(HEAP2_CALLS.load(Relaxed), 1);
            assert_eq!(LAST_ALLOC[0].load(Relaxed), 0xd5000_8000);
            assert_eq!(LAST_ALLOC[1].load(Relaxed), 0x8000);
            assert_eq!(LAST_ACCESS.load(Relaxed), 0);
            assert_eq!(LAST_HEAP.load(Relaxed), 1);

            // Heap 0 (heap_bits=2), cpu_access=3 (CPU-RW) -> size rounded to 128.
            let p2 = recomp_alloc_heap0or2(3, 2, 100, 16);
            assert_eq!(p2 as u64, 0xd0010_0080);
            assert_eq!(HEAP0_CALLS.load(Relaxed), 1);
            assert_eq!(LAST_ALLOC[1].load(Relaxed), 128);
            assert_eq!(LAST_ACCESS.load(Relaxed), 3);

            // Special pool pointer skips free & callback.
            recomp_free_heap0or2(1, 0x1111 as *mut u8);
            assert_eq!(FREE2_CALLS.load(Relaxed), 0);
            assert_eq!(LAST_FREE.load(Relaxed), 0);

            // Normal Heap 2 & Heap 0 frees invoke callback and underlying freer.
            recomp_free_heap0or2(1, p1);
            assert_eq!(FREE2_CALLS.load(Relaxed), 1);
            assert_eq!(LAST_FREE.load(Relaxed), p1 as u64);

            recomp_free_heap0or2(2, p2);
            assert_eq!(FREE0_CALLS.load(Relaxed), 1);
            assert_eq!(LAST_FREE.load(Relaxed), p2 as u64);

            IMAGE_BASE.store(previous_base, Release);
            ON_ALLOC_CB.store(previous_a, Release);
            ON_FREE_CB.store(previous_f, Release);
            VirtualFree(base as *mut _, 0, MEM_RELEASE);
        }
    }
}
