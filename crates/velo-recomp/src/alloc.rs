//! Clean-room Rust surgical recompilation of the guest engine's lock-free LCM-aligned
//! double-ended bump allocator and relative alignment helpers
//! (target title 1.0.2.1):
//!
//! - `vic_AllocLcmBump` (`+0x31e30`, 684 B — #5 hottest self across the entire
//!   binary): the title executes Euclid's GCD loop with hardware 64-bit `DIV`,
//!   an `IMUL` + `DIV` for `LCM`, an out-of-line `swap`, and an out-of-line
//!   relative-alignment helper containing 1–2 more hardware 64-bit `DIV`
//!   instructions on every single allocation. For power-of-two alignments
//!   (almost every call), `lcm(a, b) = a.max(b)` and relative alignment reduces
//!   to 2–3 bitmask instructions with zero `DIV`s, falling back to exact
//!   general arithmetic for non-power-of-two alignments.
//! - `vic_AlignDownRel` (`+0x55b0c00`, 16 B) & `vic_AlignUpRel` (`+0x55b0890`,
//!   45 B): same power-of-two bitmask fast path for all other callers in the
//!   binary.

use super::sync;
use super::sync::CRIT_SECTION_LOCK_RVA;
use std::mem;
use std::ptr;
use std::sync::atomic::{
    AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed},
};

use super::{FunctionTarget, RecompStatus};

pub const ALLOC_LCM_BUMP_RVA: usize = 0x03_1e30;
pub const ALIGN_DOWN_REL_RVA: usize = 0x55b_0c00;
pub const ALIGN_UP_REL_RVA: usize = 0x55b_0890;
pub const FLUSH_CPU_CACHE_CLWB_RVA: usize = 0x4e4_b670;
pub const FLUSH_VIDEO_PLANES_CLWB_RVA: usize = 0x532_f140;
pub const FILL_BUFFER_NT_0XFF_RVA: usize = 0x4f1_81e0;
pub const ZERO_BUFFER_1024_NT_RVA: usize = 0x4d9_f6c0;
pub const SET_TLS_ALLOCATOR_RVA: usize = 0x4fd_9d80;
pub const PUSH_SCOPED_TLS_ALLOC_RVA: usize = 0x4fd_9dd0;
pub const ALLOC_ENGINE_ALIGNED_RVA: usize = 0x000_3a10;
pub const FREE_ENGINE_BLOCK_DIRECT_RVA: usize = 0x000_3ab0;
pub const PUSH_SCOPED_MEM_TYPE_HEAP_RVA: usize = 0x4fc_9930;
pub const PUSH_DEFAULT_HEAP_TLS_SCOPE_RVA: usize = 0x4ec_6720;
pub const POP_DEFAULT_HEAP_TLS_SCOPE_RVA: usize = 0x4ec_6670;

const TYPE_ALIGN_TABLE_RVA: usize = 0x620_85c0;
const POOL_SUB_BASE_RVA: usize = 0x77a_e1d0;
const POOL_BIAS_RVA: usize = 0x77a_e2a0;
const POOL_BASE_RVA: usize = 0x77a_e310;
const POOL_STATE_RVA: usize = 0x77a_e340;
const OOM_LOCK_RVA: usize = 0x77a_e4a8;
const OOM_GUARD_RVA: usize = 0x77a_e4c8;
const INIT_GUARD_ENTER_RVA: usize = 0x55d_b8cc;
const INIT_GUARD_LEAVE_RVA: usize = 0x55d_b934;
const TLS_INIT_HELPER_RVA: usize = 0x55d_b994;
const DEFAULT_HEAP_TABLE_RVA: usize = 0x0aad_45b0;
const ENGINE_ALLOC_DISPATCH_RVA: usize = 0x4fa_c3c0;
const ENGINE_FREE_DISPATCH_RVA: usize = 0x009_3420;
const STATIC_POOL0_BASE_RVA: usize = 0x09e1_dac0;
const STATIC_POOL_LEN_RVA: usize = 0x09e1_dac8;
const STATIC_POOL1_BASE_RVA: usize = 0x09e1_dad0;
const ALLOC_LIST_ITER_BEGIN_RVA: usize = 0x005_a140;
const ALLOC_LIST_ITER_END_RVA: usize = 0x005_a120;
const TLS_ALLOCATOR_OFFSET: usize = 0x13a8;
const TLS_HEAP_SCOPE_STACK_OFFSET: usize = 0x480;
const TLS_HEAP_SCOPE_DEPTH_OFFSET: usize = 0x500;
const TLS_HEAP_SCOPE_COUNT_OFFSET: usize = 0x874;

pub(crate) const ALLOC_LCM_BUMP_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38,
    0x89, 0xd5, 0x44, 0x89, 0xc0, 0x48, 0x8d, 0x15,
];

pub(crate) const ALIGN_DOWN_REL_PROLOGUE: &[u8] = &[
    0x48, 0x8d, 0x04, 0x0a, 0x31, 0xd2, 0x49, 0xf7, 0xf0, 0x48, 0x29, 0xd1, 0x48, 0x89, 0xc8, 0xc3,
];

pub(crate) const ALIGN_UP_REL_PROLOGUE: &[u8] = &[
    0x49, 0x89, 0xd1, 0x31, 0xd2, 0x49, 0x01, 0xc9, 0x4c, 0x89, 0xc8, 0x49, 0xf7, 0xf0, 0x48, 0x85,
    0xd2, 0x75, 0x04, 0x48, 0x89, 0xc8, 0xc3, 0x4b,
];

#[allow(dead_code)]
pub(crate) const FLUSH_CPU_CACHE_CLWB_PROLOGUE: &[u8] = &[
    0x48, 0x8d, 0x44, 0x0a, 0xff, 0x48, 0x83, 0xe1, 0xc0, 0x0f, 0x1f, 0x80, 0x00, 0x00, 0x00, 0x00,
    0x66, 0x0f, 0xae, 0x31, 0x48, 0x83, 0xc1, 0x40,
];

#[allow(dead_code)]
pub(crate) const FLUSH_VIDEO_PLANES_CLWB_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x80, 0xb9, 0x98, 0x01, 0x00, 0x00, 0x00, 0x0f, 0x85,
    0xf5, 0x00, 0x00, 0x00, 0x8a, 0x81, 0xc4, 0x01,
];

pub(crate) const FILL_BUFFER_NT_0XFF_PROLOGUE: &[u8] = &[
    0x83, 0xfa, 0x10, 0x0f, 0x82, 0x83, 0x00, 0x00, 0x00, 0xc1, 0xea, 0x04, 0xf6, 0xc1, 0x1f, 0x74,
    0x0e, 0xc5, 0xf9, 0x76, 0xc0, 0xff, 0xca, 0xc5,
];

pub(crate) const ZERO_BUFFER_1024_NT_PROLOGUE: &[u8] = &[
    0xc5, 0xf8, 0x57, 0xc0, 0xc5, 0xfc, 0x2b, 0x01, 0xc5, 0xfc, 0x2b, 0x41, 0x20, 0xc5, 0xfc, 0x2b,
    0x41, 0x40, 0xc5, 0xfc, 0x2b, 0x41, 0x60, 0xc5,
];

/// Stops right before `mov rdx, gs:[0x58]` so verification passes both before
/// and after `victory_loader::tls::redirect`.
pub(crate) const SET_TLS_ALLOCATOR_PROLOGUE: &[u8] = &[
    0x56, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x05, 0xa1, 0xed, 0xe2, 0x01,
];

pub(crate) const PUSH_SCOPED_TLS_ALLOC_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xc8, 0x8b, 0x0d, 0x4c, 0xed, 0xe2, 0x01,
];

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

#[inline(always)]
pub(crate) fn lcm_u64(number: u64, this_number: u64) -> u64 {
    if number.is_power_of_two() && this_number.is_power_of_two() {
        return number.max(this_number);
    }
    let (mut x, mut y) = if number >= this_number {
        (number, this_number)
    } else {
        (this_number, number)
    };
    while y != 0 {
        let r = x % y;
        x = y;
        y = r;
    }
    number.wrapping_mul(this_number) / x
}

#[inline(always)]
pub(crate) fn align_down_rel_inner(displacement: u64, base_off: u64, alignment: u64) -> u64 {
    let running_sum = base_off.wrapping_add(displacement);
    if alignment.is_power_of_two() {
        displacement.wrapping_sub(running_sum & alignment.wrapping_sub(1))
    } else {
        displacement.wrapping_sub(running_sum % alignment)
    }
}

#[inline(always)]
pub(crate) fn align_up_rel_inner(displacement: u64, base_off: u64, alignment: u64) -> u64 {
    let running_sum = base_off.wrapping_add(displacement);
    if alignment.is_power_of_two() {
        let bit_mask = alignment.wrapping_sub(1);
        let rem = running_sum & bit_mask;
        if rem == 0 {
            displacement
        } else {
            displacement.wrapping_add(alignment - rem)
        }
    } else {
        let rem = running_sum % alignment;
        if rem == 0 {
            displacement
        } else {
            let am1 = alignment.wrapping_sub(1);
            let adj_sum = running_sum.wrapping_add(am1);
            displacement
                .wrapping_add(am1)
                .wrapping_sub(adj_sum % alignment)
        }
    }
}

pub extern "win64" fn recomp_align_down_rel(
    displacement: u64,
    base_off: u64,
    alignment: u64,
) -> u64 {
    align_down_rel_inner(displacement, base_off, alignment)
}

pub extern "win64" fn recomp_align_up_rel(displacement: u64, base_off: u64, alignment: u64) -> u64 {
    align_up_rel_inner(displacement, base_off, alignment)
}

type GuardFn = unsafe extern "win64" fn(*mut u8);
type LockFn = unsafe extern "win64" fn(*mut u8);

#[cold]
#[inline(never)]
unsafe fn oom_trap(base: usize) -> ! {
    // SAFETY: mirrors the exact static-init + lock + `int3` OOM path of `+0x31e30`.
    unsafe {
        let lock_guard = (base + OOM_GUARD_RVA) as *mut i32;
        let tls = sync::current_title_tls_block();
        let tls_epoch = (tls.add(4) as *const i32).read();
        if lock_guard.read() > tls_epoch {
            let enter: GuardFn = mem::transmute(base + INIT_GUARD_ENTER_RVA);
            enter(lock_guard.cast());
            if lock_guard.read() == -1 {
                let lock = (base + OOM_LOCK_RVA) as *mut u8;
                (lock.add(0x08) as *mut u64).write(0x7f);
                (lock as *mut u64).write(0xffff_ffff_0000_0000);
                (lock.add(0x10) as *mut u32).write(0);
                (lock.add(0x1c) as *mut u32).write(0x3e8);
                let leave: GuardFn = mem::transmute(base + INIT_GUARD_LEAVE_RVA);
                leave(lock_guard.cast());
            }
        }
        let lock_fn: LockFn = mem::transmute(base + CRIT_SECTION_LOCK_RVA);
        lock_fn((base + OOM_LOCK_RVA) as *mut u8);
        core::arch::asm!("int3", options(noreturn));
    }
}

/// Core lock-free double-ended LCM-aligned bump allocator matching `+0x31e30`.
#[inline(always)]
unsafe fn alloc_lcm_bump_core(
    size: u32,
    from_top: u8,
    align1: u64,
    align2: u64,
    base_off: u64,
    pool_base: u64,
    state_atomic: &AtomicU64,
) -> Option<u64> {
    let lcm = lcm_u64(align1, align2);
    let mut current_state = state_atomic.load(Relaxed);

    if from_top != 0 {
        loop {
            let low = current_state as i32;
            let high = (current_state >> 32) as u32;
            let cand = (high.wrapping_sub(size) & 0xffff_ff80) as u64;
            let aligned = align_down_rel_inner(cand, base_off, lcm);
            if low > (aligned as i32) {
                return None;
            }
            let new_state = ((low as i64) as u64) | (aligned << 32);
            match state_atomic.compare_exchange_weak(current_state, new_state, Acquire, Relaxed) {
                Ok(_) => return Some((aligned as u32 as u64).wrapping_add(pool_base)),
                Err(actual) => current_state = actual,
            }
        }
    } else {
        loop {
            let low = current_state as u32 as u64;
            let high = (current_state >> 32) as i32;
            let aligned = align_up_rel_inner(low, base_off, lcm);
            let next_low = (aligned as u32).wrapping_add(size) as i32;
            if next_low > high {
                return None;
            }
            let new_state = (current_state & 0xffff_ffff_0000_0000) | ((next_low as i64) as u64);
            match state_atomic.compare_exchange_weak(current_state, new_state, Acquire, Relaxed) {
                Ok(_) => return Some((aligned as u32 as u64).wrapping_add(pool_base)),
                Err(actual) => current_state = actual,
            }
        }
    }
}

pub extern "win64" fn recomp_alloc_lcm_bump(
    size: u64,
    from_top: u8,
    type_index: u32,
    align2: u64,
    pool_index: u32,
) -> u64 {
    let base = IMAGE_BASE.load(Relaxed);
    let index = pool_index as usize;
    // SAFETY: table/pool addresses verified against `+0x31e30` disassembly.
    unsafe {
        let align1 = *((base + TYPE_ALIGN_TABLE_RVA) as *const u64).add(type_index as usize);
        let bias = *((base + POOL_BIAS_RVA) as *const u32).add(index) as u64;
        let pool_base = *((base + POOL_BASE_RVA) as *const u64).add(index);
        let sub_base = *((base + POOL_SUB_BASE_RVA) as *const u64).add(index * 3);
        let base_off = bias.wrapping_add(pool_base).wrapping_sub(sub_base);
        let state_atomic = &*((base + POOL_STATE_RVA) as *const AtomicU64).add(index);

        match alloc_lcm_bump_core(
            size as u32,
            from_top,
            align1,
            align2,
            base_off,
            pool_base,
            state_atomic,
        ) {
            Some(pointer) => pointer,
            None => oom_trap(base),
        }
    }
}

/// Replacement for `MEM_FlushCpuCacheRangeClwb` (`+0x4e4b670`, 33 xrefs):
/// pure Xbox UMA `CLWB` loop that evicts CPU-written GPU buffers (4 LCM pools,
/// GPU culling params, indirect mesh draw batches) from L1/L2 right before
/// `velo-gpu` copies them on PC. Coherent PC RAM + D3D12 barriers make it a
/// no-op.
pub extern "win64" fn recomp_flush_cpu_cache_clwb(_ptr: *const u8, _len: usize) {}

/// Replacement for `GFX_FlushVideoDecoderPlanesClwb` (`+0x532f140`, 2 xrefs):
/// pure Xbox UMA `CLWB` loops over decoded video planes -> no-op on PC.
pub extern "win64" fn recomp_flush_video_planes_clwb(_decoder: *const u8) {}

/// Replacement for `GFX_FillBufferNonTemporal0xFF` (`+0x4f181e0`): replaces
/// cache-evicting `VMOVNTDQ` stores + `SFENCE` with cached `write_bytes` over
/// the exact `floor(len / 16) * 16` byte range.
pub extern "win64" fn recomp_fill_buffer_nt_0xff(target: *mut u8, length: u32) {
    let raw_bytes = (length as usize) & !15usize;
    if raw_bytes != 0 {
        // SAFETY: verified against `+0x4f181e0` (`len < 16` -> return; else `len & !15` bytes).
        unsafe { ptr::write_bytes(target, 0xff, raw_bytes) };
    }
}

/// Replacement for `AUDIO_ZeroBuffer1024NonTemporal` (`+0x4d9f6c0`, 13 xrefs):
/// replaces 32 cache-evicting `VMOVNTPS` stores + `SFENCE` with cached zeroing.
pub extern "win64" fn recomp_zero_buffer_1024_nt(target: *mut u8) {
    // SAFETY: verified against `+0x4d9f6c0` (writes 32 * 32 = 1024 bytes).
    unsafe { ptr::write_bytes(target, 0, 1024) };
}

type TlsInitHelperFn = unsafe extern "win64" fn();

#[inline(always)]
unsafe fn title_tls_allocator_slot(base: usize) -> *mut usize {
    // SAFETY: `victory_loader::tls::redirect` sets the title's `_tls_index` to
    // 0 and rewrites `mov reg, gs:[0x58]` to yield `&tls_array[image_tls_index()]`,
    // so both `[tls_array[_tls_index] + 8]` and `[tls_array[0] + 0x13a8]`
    // access the title's own TLS block (`current_title_tls_block()`).
    unsafe {
        let tls = sync::current_title_tls_block();
        if tls.add(8).read() == 0 {
            let initial_fn: TlsInitHelperFn = mem::transmute(base + TLS_INIT_HELPER_RVA);
            initial_fn();
        }
        tls.add(TLS_ALLOCATOR_OFFSET) as *mut usize
    }
}

/// Replacement for `MEM_SetTlsAllocator` (`+0x4fd9d80`, 2,268 xrefs).
pub extern "win64" fn recomp_set_tls_allocator(allocation: usize) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x4fd9d80`.
    unsafe {
        title_tls_allocator_slot(base).write(allocation);
    }
}

/// Replacement for `MEM_PushScopedTlsAllocator` (`+0x4fd9dd0`, 1,066 xrefs).
pub extern "win64" fn recomp_push_scoped_tls_allocator(
    out_previous: *mut usize,
    new_allocation: usize,
) -> *mut usize {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x4fd9dd0` (returns `out_prev` in `RAX`).
    unsafe {
        let slot = title_tls_allocator_slot(base);
        out_previous.write(slot.read());
        slot.write(new_allocation);
        out_previous
    }
}

pub(crate) const ALLOC_ENGINE_ALIGNED_PROLOGUE: &[u8] = &[
    0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xd6, 0x8b, 0x05, 0x0a, 0x51,
];

pub(crate) const FREE_ENGINE_BLOCK_DIRECT_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0x48, 0x85, 0xc9, 0x0f, 0x84, 0x35, 0x01, 0x00, 0x00,
];

/// Stops at 13 bytes right before `mov r8, gs:[0x58]` so `tls::same_code`
/// matches both before and after `victory_loader::tls::redirect`.
pub(crate) const PUSH_SCOPED_MEM_TYPE_HEAP_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x05, 0xef, 0xf1, 0xe3, 0x01,
];

pub(crate) const PUSH_DEFAULT_HEAP_TLS_SCOPE_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0xe8, 0x13, 0x01, 0x00, 0x00, 0x8b, 0x05, 0xf9,
];

/// Includes the complete 9-byte `mov rax, gs:[0x58]` at bytes 5..14 so
/// `tls::same_code` accepts it both before and after `tls::redirect`.
pub(crate) const POP_DEFAULT_HEAP_TLS_SCOPE_PROLOGUE: &[u8] = &[
    0x56, 0x48, 0x83, 0xec, 0x20, 0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00, 0x48, 0x8b,
];

type EngineAllocDispatchFn = unsafe extern "win64" fn(usize, usize, usize) -> usize;
type EngineFreeDispatchFn = unsafe extern "win64" fn(usize, usize);
type AllocOwnsBlockFn = unsafe extern "win64" fn(usize, usize) -> u8;
type AllocIterFn = unsafe extern "win64" fn(*mut [usize; 2]);

/// Replacement for `MEM_AllocEngineAligned` (`+0x0003a10`, 1,895 xrefs).
pub extern "win64" fn recomp_alloc_engine_aligned(size: usize, alignment: usize) -> usize {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified instruction-by-instruction against `+0x0003a10`.
    unsafe {
        let slot = title_tls_allocator_slot(base);
        let mut allocation = slot.read();
        if allocation == 0 {
            allocation = ((base + DEFAULT_HEAP_TABLE_RVA) as *const usize).read();
            slot.write(allocation);
        }
        let dispatch: EngineAllocDispatchFn = mem::transmute(base + ENGINE_ALLOC_DISPATCH_RVA);
        dispatch(allocation, size, alignment)
    }
}

/// Replacement for `MEM_FreeEngineBlockDirect` (`+0x0003ab0`, 1,813 xrefs).
pub extern "win64" fn recomp_free_engine_block_direct(pointer: usize) {
    if pointer == 0 {
        return;
    }
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified instruction-by-instruction against `+0x0003ab0`.
    unsafe {
        let slot = title_tls_allocator_slot(base);
        let mut allocation = slot.read();
        if allocation == 0 {
            allocation = ((base + DEFAULT_HEAP_TABLE_RVA) as *const usize).read();
            slot.write(allocation);
        }
        let vtable = (allocation as *const *const usize).read();
        let owns: AllocOwnsBlockFn = mem::transmute(vtable.add(0xc8 / 8).read());
        let free_fn: EngineFreeDispatchFn = mem::transmute(base + ENGINE_FREE_DISPATCH_RVA);
        if owns(allocation, pointer) != 0 {
            free_fn(allocation, pointer);
            return;
        }
        let s0 = ((base + STATIC_POOL0_BASE_RVA) as *const usize).read();
        let length = ((base + STATIC_POOL_LEN_RVA) as *const usize).read();
        if pointer >= s0 && pointer < s0.wrapping_add(length) {
            return;
        }
        let s1 = ((base + STATIC_POOL1_BASE_RVA) as *const usize).read();
        if pointer >= s1 && pointer < s1.wrapping_add(length) {
            return;
        }
        let items_begin: AllocIterFn = mem::transmute(base + ALLOC_LIST_ITER_BEGIN_RVA);
        let items_end: AllocIterFn = mem::transmute(base + ALLOC_LIST_ITER_END_RVA);
        let mut items = [0usize; 2];
        items_begin(&mut items);
        while items[0] != 0 {
            let item = items[0];
            let vt = (item as *const *const usize).read();
            let current_owns: AllocOwnsBlockFn = mem::transmute(vt.add(0xc8 / 8).read());
            if current_owns(item, pointer) != 0 {
                items_end(&mut items);
                free_fn(item, pointer);
                return;
            }
            if item == items[1] {
                items[0] = 0;
                break;
            }
            items[0] = ((item + 8) as *const usize).read();
        }
        items_end(&mut items);
        #[cfg(target_arch = "x86_64")]
        std::arch::asm!("int3", options(nostack, nomem));
    }
}

/// Replacement for `MEM_PushScopedMemTypeHeap` (`+0x4fc9930`, 1,204 xrefs).
pub extern "win64" fn recomp_push_scoped_mem_type_heap(
    out_previous: *mut usize,
    memory_type: u32,
) -> *mut usize {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified instruction-by-instruction against `+0x4fc9930` + `+0x4fc99c0`.
    unsafe {
        let slot = title_tls_allocator_slot(base);
        out_previous.write(slot.read());
        let heap = ((base + DEFAULT_HEAP_TABLE_RVA + 8 + ((memory_type as u8) as usize) * 8)
            as *const usize)
            .read();
        slot.write(heap);
        out_previous
    }
}

/// Replacement for `MEM_PushDefaultHeapTlsScope` (`+0x4ec6720`, 814 xrefs).
pub extern "win64" fn recomp_push_default_heap_tls_scope() {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified instruction-by-instruction against `+0x4ec6720` + `+0x4ec6840` + `+0x4fc99c0`.
    unsafe {
        let tls = sync::current_title_tls_block();
        let total = tls.add(TLS_HEAP_SCOPE_COUNT_OFFSET) as *mut u32;
        total.write(total.read().wrapping_add(1));
        if tls.add(8).read() == 0 {
            let initial_fn: TlsInitHelperFn = mem::transmute(base + TLS_INIT_HELPER_RVA);
            initial_fn();
        }
        let slot = tls.add(TLS_ALLOCATOR_OFFSET) as *mut usize;
        let mut previous = slot.read();
        if previous == 0 {
            previous = ((base + DEFAULT_HEAP_TABLE_RVA) as *const usize).read();
            slot.write(previous);
        }
        let default_heap = ((base + DEFAULT_HEAP_TABLE_RVA + 8) as *const usize).read();
        slot.write(default_heap);
        let depth_pointer = tls.add(TLS_HEAP_SCOPE_DEPTH_OFFSET) as *mut u32;
        let depth = depth_pointer.read();
        (tls.add(TLS_HEAP_SCOPE_STACK_OFFSET) as *mut usize)
            .add(depth as usize)
            .write(previous);
        depth_pointer.write(depth.wrapping_add(1));
    }
}

/// Replacement for `MEM_PopDefaultHeapTlsScope` (`+0x4ec6670`, 809 xrefs).
pub extern "win64" fn recomp_pop_default_heap_tls_scope() {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified instruction-by-instruction against `+0x4ec6670` + `+0x4ec66d0`.
    unsafe {
        let tls = sync::current_title_tls_block();
        let depth_pointer = tls.add(TLS_HEAP_SCOPE_DEPTH_OFFSET) as *mut u32;
        let depth = depth_pointer.read().wrapping_sub(1);
        depth_pointer.write(depth);
        let stored = (tls.add(TLS_HEAP_SCOPE_STACK_OFFSET) as *const usize)
            .add(depth as usize)
            .read();
        if tls.add(8).read() == 0 {
            let initial_fn: TlsInitHelperFn = mem::transmute(base + TLS_INIT_HELPER_RVA);
            initial_fn();
        }
        (tls.add(TLS_ALLOCATOR_OFFSET) as *mut usize).write(stored);
        let total = tls.add(TLS_HEAP_SCOPE_COUNT_OFFSET) as *mut u32;
        total.write(total.read().wrapping_sub(1));
    }
}

/// Initializes image-base global so cross-module callers (e.g. `stream_gc`)
/// work even when `VICTORY_RECOMP_ALLOC=0`.
#[cfg(windows)]
pub(crate) fn init_base(base: usize) {
    IMAGE_BASE.store(base, Relaxed);
}

#[cfg(windows)]
pub(crate) unsafe fn apply(base: usize, size: usize, pool: &mut super::DetourPool) -> usize {
    init_base(base);

    let targets = [
        FunctionTarget {
            name: "vic_AllocLcmBump",
            offset: ALLOC_LCM_BUMP_RVA,
            prologue: ALLOC_LCM_BUMP_PROLOGUE,
            replacement: recomp_alloc_lcm_bump as *const () as usize,
        },
        FunctionTarget {
            name: "vic_AlignDownRel",
            offset: ALIGN_DOWN_REL_RVA,
            prologue: ALIGN_DOWN_REL_PROLOGUE,
            replacement: recomp_align_down_rel as *const () as usize,
        },
        FunctionTarget {
            name: "vic_AlignUpRel",
            offset: ALIGN_UP_REL_RVA,
            prologue: ALIGN_UP_REL_PROLOGUE,
            replacement: recomp_align_up_rel as *const () as usize,
        },
        // NOTE: `FLUSH_CPU_CACHE_CLWB_RVA` (`0x4e4b670`) is owned by `apps/velo/src/heap_events.rs`
        // (`xmem_cache_writeback_range` -> `heapfeed`) and `FLUSH_VIDEO_PLANES_CLWB_RVA` (`0x532f140`)
        // is owned by `apps/velo/src/hooks.rs::video_planes` (`texevents`). Both are intentionally
        // excluded here so `heapfeed` and Bink video textures remain 100% intact.
        FunctionTarget {
            name: "GFX_FillBufferNonTemporal0xFF",
            offset: FILL_BUFFER_NT_0XFF_RVA,
            prologue: FILL_BUFFER_NT_0XFF_PROLOGUE,
            replacement: recomp_fill_buffer_nt_0xff as *const () as usize,
        },
        FunctionTarget {
            name: "AUDIO_ZeroBuffer1024NonTemporal",
            offset: ZERO_BUFFER_1024_NT_RVA,
            prologue: ZERO_BUFFER_1024_NT_PROLOGUE,
            replacement: recomp_zero_buffer_1024_nt as *const () as usize,
        },
        FunctionTarget {
            name: "MEM_SetTlsAllocator",
            offset: SET_TLS_ALLOCATOR_RVA,
            prologue: SET_TLS_ALLOCATOR_PROLOGUE,
            replacement: recomp_set_tls_allocator as *const () as usize,
        },
        FunctionTarget {
            name: "MEM_PushScopedTlsAllocator",
            offset: PUSH_SCOPED_TLS_ALLOC_RVA,
            prologue: PUSH_SCOPED_TLS_ALLOC_PROLOGUE,
            replacement: recomp_push_scoped_tls_allocator as *const () as usize,
        },
        FunctionTarget {
            name: "MEM_AllocEngineAligned",
            offset: ALLOC_ENGINE_ALIGNED_RVA,
            prologue: ALLOC_ENGINE_ALIGNED_PROLOGUE,
            replacement: recomp_alloc_engine_aligned as *const () as usize,
        },
        FunctionTarget {
            name: "MEM_FreeEngineBlockDirect",
            offset: FREE_ENGINE_BLOCK_DIRECT_RVA,
            prologue: FREE_ENGINE_BLOCK_DIRECT_PROLOGUE,
            replacement: recomp_free_engine_block_direct as *const () as usize,
        },
        FunctionTarget {
            name: "MEM_PushScopedMemTypeHeap",
            offset: PUSH_SCOPED_MEM_TYPE_HEAP_RVA,
            prologue: PUSH_SCOPED_MEM_TYPE_HEAP_PROLOGUE,
            replacement: recomp_push_scoped_mem_type_heap as *const () as usize,
        },
        FunctionTarget {
            name: "MEM_PushDefaultHeapTlsScope",
            offset: PUSH_DEFAULT_HEAP_TLS_SCOPE_RVA,
            prologue: PUSH_DEFAULT_HEAP_TLS_SCOPE_PROLOGUE,
            replacement: recomp_push_default_heap_tls_scope as *const () as usize,
        },
        FunctionTarget {
            name: "MEM_PopDefaultHeapTlsScope",
            offset: POP_DEFAULT_HEAP_TLS_SCOPE_RVA,
            prologue: POP_DEFAULT_HEAP_TLS_SCOPE_PROLOGUE,
            replacement: recomp_pop_default_heap_tls_scope as *const () as usize,
        },
    ];

    let mut replaced = 0usize;
    for t in &targets {
        let status = unsafe { super::install_detour(base, size, pool, t) };
        match status {
            RecompStatus::Done => {
                replaced += 1;
                tracing::info!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    "surgical recomp [alloc]: replaced"
                );
            }
            RecompStatus::Differs => {
                tracing::warn!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    "surgical recomp [alloc]: prologue differs, skipped"
                );
            }
            RecompStatus::Failed(why) => {
                tracing::warn!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    why,
                    "surgical recomp [alloc]: detour install failed"
                );
            }
        }
    }
    replaced
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lcm_and_relative_align_match_reference_for_pow2_and_non_pow2() {
        for item in [1u64, 4, 16, 64, 128, 256, 3, 12, 24] {
            for this_item in [1u64, 8, 16, 64, 256, 5, 12, 18] {
                let actual = lcm_u64(item, this_item);
                // Reference Euclid GCD
                let (mut x, mut y) = (item, this_item);
                while y != 0 {
                    let r = x % y;
                    x = y;
                    y = r;
                }
                assert_eq!(actual, (item * this_item) / x, "lcm({item}, {this_item})");
            }
        }

        for alignment in [1u64, 16, 64, 128, 256, 12, 48] {
            for base_off in [0u64, 7, 16, 64, 100] {
                for off in [0u64, 1, 15, 16, 63, 64, 127, 255, 300] {
                    // Compare bit-for-bit against exact original asm formulas.
                    let running_sum = base_off.wrapping_add(off);
                    let ref_down = off.wrapping_sub(running_sum % alignment);
                    let down = align_down_rel_inner(off, base_off, alignment);
                    assert_eq!(down, ref_down, "down({off}, {base_off}, {alignment})");

                    let ref_up = if running_sum % alignment == 0 {
                        off
                    } else {
                        let am1 = alignment - 1;
                        off.wrapping_add(am1)
                            .wrapping_sub(running_sum.wrapping_add(am1) % alignment)
                    };
                    let up = align_up_rel_inner(off, base_off, alignment);
                    assert_eq!(up, ref_up, "up({off}, {base_off}, {alignment})");
                }
            }
        }
    }

    #[test]
    fn double_ended_bump_alloc_matches_top_and_bottom_semantics() {
        let current_state = AtomicU64::new(0x1000u64 << 32);
        let pool_base = 0x1_0000_0000u64;

        // Bottom allocation: size=0x30, align1=16, align2=64 -> lcm=64 -> offset 0, lo becomes 0x30.
        let p0 = unsafe { alloc_lcm_bump_core(0x30, 0, 16, 64, 0, pool_base, &current_state) };
        assert_eq!(p0, Some(pool_base));
        assert_eq!(current_state.load(Relaxed) as u32, 0x30);

        // Next bottom allocation: size=0x10, align1=64, align2=32 -> aligns 0x30 up to 0x40, lo becomes 0x50.
        let p1 = unsafe { alloc_lcm_bump_core(0x10, 0, 64, 32, 0, pool_base, &current_state) };
        assert_eq!(p1, Some(pool_base + 0x40));
        assert_eq!(current_state.load(Relaxed) as u32, 0x50);

        // Top allocation: size=0x90, align1=128, align2=256 -> (0x1000 - 0x90) & !0x7f = 0xf00, aligned down to 256 = 0xf00.
        let p2 = unsafe { alloc_lcm_bump_core(0x90, 1, 128, 256, 0, pool_base, &current_state) };
        assert_eq!(p2, Some(pool_base + 0xf00));
        assert_eq!((current_state.load(Relaxed) >> 32) as u32, 0xf00);

        // Overflow returns None.
        let oom = unsafe { alloc_lcm_bump_core(0x1000, 0, 16, 16, 0, pool_base, &current_state) };
        assert_eq!(oom, None);
    }

    #[test]
    fn cached_fill_0xff_and_zero_1024_match_exact_byte_counts() {
        let mut buffer = [0x55u8; 64];
        recomp_fill_buffer_nt_0xff(buffer.as_mut_ptr(), 15);
        assert!(
            buffer.iter().all(|&this_buffer| this_buffer == 0x55),
            "len < 16 must leave buffer untouched"
        );
        recomp_fill_buffer_nt_0xff(buffer.as_mut_ptr(), 47);
        assert!(buffer[..32].iter().all(|&item| item == 0xff));
        assert!(buffer[32..].iter().all(|&item| item == 0x55));

        let mut audio = [0xaau8; 1040];
        recomp_zero_buffer_1024_nt(audio.as_mut_ptr());
        assert!(audio[..1024].iter().all(|&item| item == 0));
        assert!(audio[1024..].iter().all(|&item| item == 0xaa));
    }
}
