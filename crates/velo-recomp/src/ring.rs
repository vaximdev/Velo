//! Clean-room Rust surgical recompilation of the title's per-frame constant
//! ring allocator (target title 1.0.2.1):
//!
//! - `vic_ConstantRingBumpAllocFast` (`+0x4d9d9a0`, 69 B)
//! - `vic_ConstantRingIncPageUsers` (`+0x4d9f420`, 39 B)
//! - `vic_ConstantRingAllocGraphics` (`+0x4d9f3e0`, 30 B)
//! - `vic_ConstantRingAllocCompute` (`+0x4e32420`, 30 B)
//!
//! In the original binary, every per-draw constant buffer allocation traverses
//! five nested calls/thunks and executes a hardware 64-bit `div` instruction
//! to divide `(ptr - ring_base)` by the 256 KiB page size. Here the entire
//! fast path (optional 256-byte CBV alignment raise, top-down bump allocation,
//! and power-of-two shift page-refcount increment) is collapsed into one
//! inlined Rust function, falling back to the title's page-acquisition slow
//! path (`+0x4d9f450` / `+0x4e32460`) only when a 256 KiB page runs out.

use super::check;
use super::check::BUMP_FAST;
use super::check::INC_USERS;
use super::check::RETURN;
use std::mem;
use std::ptr;
use std::sync::atomic::{
    AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{Relaxed, Release},
};

use super::{FunctionTarget, RecompStatus};

// ---------------------------------------------------------------------------
// Image offsets & verified prologue signatures (target title 1.0.2.1).

pub const RING_BUMP_FAST_RVA: usize = 0x4d9_d9a0;
pub const RING_INC_USERS_RVA: usize = 0x4d9_f420;
pub const RING_ALLOC_GFX_RVA: usize = 0x4d9_f3e0;
pub const RING_ALLOC_CMP_RVA: usize = 0x4e3_2420;
pub const RING_RELEASE_PAGE_RVA: usize = 0x4da_9f50;
pub const SET_BOUND_SRV_ENC_RVA: usize = 0x4d9_dcb0;
pub const SET_BOUND_SRV_DIR_RVA: usize = 0x000_4430;
pub const SET_BOUND_CBV_DIR_RVA: usize = 0x000_6b10;

const RING_SLOW_GFX_RVA: usize = 0x4d9_f450;
const RING_SLOW_CMP_RVA: usize = 0x4e3_2460;
const CHECK_FLUSH_NEEDED_RVA: usize = 0x4e8_8f60;
const SUBMIT_AND_RELEASE_RING_RVA: usize = 0x005_6cb0;
const WAIT_GFX_FLUSH_RVA: usize = 0x003_7a50;

const RING_BASE_GLOBAL_RVA: usize = 0x75d_f1b8;
const RING_RECORDS_GLOBAL_RVA: usize = 0x75d_f1c0;
const RING_PAGE_SIZE_GLOBAL_RVA: usize = 0x75d_f1cc;

const GFX_RING_CTX_OFFSET: usize = 0x12780;
const CMP_RING_CTX_OFFSET: usize = 0x12300;
const BOUND_SRV_TABLE_OFF: usize = 0xe800;
const BOUND_CBV_TABLE_OFF: usize = 0xdb40;
const PAGE_RECORD_STRIDE: usize = 0x58;
const PAGE_RECORD_USERS_OFF: usize = 0x20;

pub(crate) const BUMP_FAST_PROLOGUE: &[u8] = &[
    0x4c, 0x8b, 0x91, 0x90, 0x00, 0x00, 0x00, 0x4c, 0x8b, 0x1d, 0x0a, 0x18, 0x84, 0x02, 0x89, 0xd0,
    0x44, 0x8b, 0x89, 0x98, 0x00, 0x00, 0x00, 0x41,
];

pub(crate) const INC_USERS_PROLOGUE: &[u8] = &[
    0x48, 0x89, 0xc8, 0x48, 0x2b, 0x05, 0x8e, 0xfd, 0x83, 0x02, 0x8b, 0x0d, 0x9c, 0xfd, 0x83, 0x02,
    0x31, 0xd2, 0x48, 0xf7, 0xf1, 0x48, 0x8b, 0x0d,
];

pub(crate) const ALLOC_GFX_PROLOGUE: &[u8] = &[
    0x56, 0x48, 0x83, 0xec, 0x20, 0xe8, 0x16, 0x00, 0x00, 0x00, 0x48, 0x89, 0xc1, 0x48, 0x89, 0xc6,
    0xe8, 0x2b, 0x00, 0x00, 0x00, 0x48, 0x89, 0xf0,
];

pub(crate) const ALLOC_CMP_PROLOGUE: &[u8] = &[
    0x56, 0x48, 0x83, 0xec, 0x20, 0xe8, 0x16, 0x00, 0x00, 0x00, 0x48, 0x89, 0xc1, 0x48, 0x89, 0xc6,
    0xe8, 0xeb, 0xcf, 0xf6, 0xff, 0x48, 0x89, 0xf0,
];

pub(crate) const RELEASE_PAGE_PROLOGUE: &[u8] = &[
    0x48, 0x89, 0xd0, 0x48, 0x2b, 0x05, 0x5e, 0x52, 0x83, 0x02, 0x44, 0x8b, 0x05, 0x6b, 0x52, 0x83,
    0x02, 0x31, 0xd2, 0x49, 0xf7, 0xf0, 0x89, 0xc0,
];

pub(crate) const SET_BOUND_SRV_ENC_PROLOGUE: &[u8] = &[
    0x0f, 0xb7, 0xd2, 0x41, 0xb1, 0x01, 0xc1, 0xea, 0x02, 0xe9, 0x72, 0x67, 0x26, 0xfb,
];

pub(crate) const SET_BOUND_SRV_DIR_PROLOGUE: &[u8] = &[
    0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xd7, 0x48, 0x8b, 0x94,
    0xd1, 0x00, 0xe8, 0x00, 0x00, 0x4c, 0x89, 0xc6,
];

pub(crate) const SET_BOUND_CBV_DIR_PROLOGUE: &[u8] = &[
    0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xd7, 0x48, 0x8b, 0x94,
    0xd1, 0x40, 0xdb, 0x00, 0x00, 0x4c, 0x89, 0xc6,
];

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static MIN_ALIGN: AtomicU32 = AtomicU32::new(1);

// ---------------------------------------------------------------------------
// Zero-TLS cache-line-padded sharded telemetry.

#[repr(align(64))]
struct RingShard {
    fast: AtomicU64,
    slow: AtomicU64,
    incs: AtomicU64,
}

impl RingShard {
    #[allow(clippy::declare_interior_mutable_const)]
    const ZERO: Self = Self {
        fast: AtomicU64::new(0),
        slow: AtomicU64::new(0),
        incs: AtomicU64::new(0),
    };
}

static SHARDS: [RingShard; 16] = [RingShard::ZERO; 16];

#[inline(always)]
fn count_ring(fast: u64, slow: u64, incs: u64) {
    let stack_probe = 0u8;
    let shard = &SHARDS[((&stack_probe as *const u8 as usize) >> 16) & 15];
    if fast != 0 {
        shard.fast.fetch_add(fast, Relaxed);
    }
    if slow != 0 {
        shard.slow.fetch_add(slow, Relaxed);
    }
    if incs != 0 {
        shard.incs.fetch_add(incs, Relaxed);
    }
}

pub(crate) fn ring_stats() -> (u64, u64, u64) {
    let (mut fast, mut slow, mut incs) = (0, 0, 0);
    for shard in &SHARDS {
        fast += shard.fast.load(Relaxed);
        slow += shard.slow.load(Relaxed);
        incs += shard.incs.load(Relaxed);
    }
    (fast, slow, incs)
}

// ---------------------------------------------------------------------------
// Pure inlined core operations (exact bit-for-bit semantics of the title).

/// Top-down aligned bump allocation inside a context's current ring page
/// (`ctx + 0x90`: cursor, `ctx + 0x98`: bytes left).
///
/// Exact arithmetic equivalence to `vic_ConstantRingBumpAllocFast`:
/// `next = ((cursor - (size + ring_base)) & !(align - 1)) + ring_base`.
///
/// # Safety
/// `ctx_ring` must be valid for reads/writes at `+0x90` (`u64`) and `+0x98` (`u32`).
#[inline(always)]
pub(crate) unsafe fn bump_alloc_fast_inner(
    context_ring: *mut u8,
    size: u32,
    alignment: u32,
    ring_base: u64,
) -> *mut u8 {
    // SAFETY: delegated to caller.
    unsafe {
        let cursor = *(context_ring.add(0x90) as *const u64);
        let left = *(context_ring.add(0x98) as *const u32);
        let bit_mask = alignment.wrapping_sub(1) as u64;
        let relative = cursor.wrapping_sub((size as u64).wrapping_add(ring_base));
        let following = (relative & !bit_mask).wrapping_add(ring_base);
        let consumed = (cursor as u32).wrapping_sub(following as u32);
        if left < consumed {
            return ptr::null_mut();
        }
        *(context_ring.add(0x90) as *mut u64) = following;
        *(context_ring.add(0x98) as *mut u32) = left - consumed;
        following as *mut u8
    }
}

/// Increments the page-user count for `ptr` inside the constant ring, replacing
/// the title's 64-bit `div` with a single-cycle shift whenever `page_size` is
/// a power of two (always true for 256 KiB pages).
///
/// # Safety
/// `ptr` must lie within the ring backed by `records_base` with stride `0x58`.
#[inline(always)]
pub(crate) unsafe fn inc_page_users_inner(
    pointer: *mut u8,
    ring_base: u64,
    page_size: u32,
    records_base: usize,
) {
    let displacement = (pointer as u64).wrapping_sub(ring_base);
    let page_index = if page_size.is_power_of_two() {
        (displacement >> page_size.trailing_zeros()) as u32 as usize
    } else {
        (displacement / u64::from(page_size)) as u32 as usize
    };
    // SAFETY: verified against `FUN_144d9f420` (`records + idx * 0x58 + 0x20`).
    unsafe {
        let counter =
            (records_base + page_index * PAGE_RECORD_STRIDE + PAGE_RECORD_USERS_OFF) as *mut u32;
        *counter = (*counter).wrapping_add(1);
    }
}

type SlowAllocFn = unsafe extern "win64" fn(*mut u8, u32, u32) -> *mut u8;

#[inline(always)]
unsafe fn ring_alloc_entry(
    base_context: *mut u8,
    size: u32,
    alignment: u32,
    context_offset: usize,
    slow_image_offset: usize,
) -> *mut u8 {
    let base = IMAGE_BASE.load(Relaxed);
    let minimum_align = MIN_ALIGN.load(Relaxed);
    let effective_align = alignment.max(minimum_align);
    // SAFETY: globals live inside the mapped title image; `base_ctx` is a valid context.
    unsafe {
        let ring_base = *((base + RING_BASE_GLOBAL_RVA) as *const u64);
        let context_ring = base_context.wrapping_add(context_offset);
        let mut pointer = bump_alloc_fast_inner(context_ring, size, effective_align, ring_base);
        let slow_hit = if pointer.is_null() {
            let slow: SlowAllocFn = mem::transmute(base + slow_image_offset);
            pointer = slow(context_ring, size, effective_align);
            1u64
        } else {
            0u64
        };
        if !pointer.is_null() {
            let page_size = *((base + RING_PAGE_SIZE_GLOBAL_RVA) as *const u32);
            let records_base = *((base + RING_RECORDS_GLOBAL_RVA) as *const usize);
            inc_page_users_inner(pointer, ring_base, page_size, records_base);
        }
        count_ring(1 - slow_hit, slow_hit, 1);
        pointer
    }
}

// ---------------------------------------------------------------------------
// Exported Win64 ABI replacements.

/// Replacement for `vic_ConstantRingBumpAllocFast` (`+0x4d9d9a0`).
unsafe extern "win64" fn recomp_ring_bump_fast(
    context_ring: *mut u8,
    size: u32,
    alignment: u32,
) -> *mut u8 {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: `IMAGE_BASE` is set before detours are installed.
    unsafe {
        let ring_base = *((base + RING_BASE_GLOBAL_RVA) as *const u64);
        bump_alloc_fast_inner(context_ring, size, alignment, ring_base)
    }
}

/// Replacement for `vic_ConstantRingIncPageUsers` (`+0x4d9f420`).
unsafe extern "win64" fn recomp_ring_inc_users(pointer: *mut u8) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: `IMAGE_BASE` is set before detours are installed.
    unsafe {
        let ring_base = *((base + RING_BASE_GLOBAL_RVA) as *const u64);
        let page_size = *((base + RING_PAGE_SIZE_GLOBAL_RVA) as *const u32);
        let records_base = *((base + RING_RECORDS_GLOBAL_RVA) as *const usize);
        inc_page_users_inner(pointer, ring_base, page_size, records_base);
        count_ring(0, 0, 1);
    }
}

/// Replacement for `vic_ConstantRingAllocGraphics` (`+0x4d9f3e0`).
unsafe extern "win64" fn recomp_ring_alloc_gfx(
    base_context: *mut u8,
    size: u32,
    alignment: u32,
) -> *mut u8 {
    // SAFETY: verified against `+0x4d9f3e0` -> `+0x4d9f400` -> `+0x4d9f410` -> `+0x4d9f450`.
    unsafe {
        ring_alloc_entry(
            base_context,
            size,
            alignment,
            GFX_RING_CTX_OFFSET,
            RING_SLOW_GFX_RVA,
        )
    }
}

/// Decrements the page-user count for `ptr` inside the constant ring
/// (`MEM_ReleaseConstantRingPageForPtr` `+0x4da9f50` + `MEM_DecConstantRingPageUsers`
/// `+0x4da9f80`), replacing the title's 64-bit hardware `DIV` with a shift when
/// `page_size` is a power of two. Returns `1` iff the page's user count reached
/// zero (and appends the page record to the context's retired list), else `0`.
///
/// # Safety
/// `ctx` and `ptr` must match the contract of `MEM_ReleaseConstantRingPageForPtr`.
#[inline(always)]
pub(crate) unsafe fn release_page_users_inner(
    context: *mut u8,
    pointer: *mut u8,
    ring_base: u64,
    page_size: u32,
    records_base: usize,
) -> u8 {
    let displacement = (pointer as u64).wrapping_sub(ring_base);
    let page_index = if page_size.is_power_of_two() {
        (displacement >> page_size.trailing_zeros()) as u32 as usize
    } else {
        (displacement / u64::from(page_size)) as u32 as usize
    };
    // SAFETY: verified against `+0x4da9f50` and `+0x4da9f80`.
    unsafe {
        let record = (records_base + page_index * PAGE_RECORD_STRIDE) as *mut u8;
        let counter = record.add(PAGE_RECORD_USERS_OFF) as *mut u32;
        let following = (*counter).wrapping_sub(1);
        *counter = following;
        if following == 0 {
            *(record.add(0x40) as *mut u64) = 0;
            let tail_slot = context.add(0x12200) as *mut *mut *mut u8;
            let tail = *tail_slot;
            *tail = record;
            *tail_slot = record.add(0x38) as *mut *mut u8;
            let count_slot = context.add(0x12208) as *mut u32;
            *count_slot = (*count_slot).wrapping_add(1);
            1
        } else {
            0
        }
    }
}

#[cold]
#[inline(never)]
unsafe fn maybe_flush_retired_ring_pages(context: *mut u8, base: usize) {
    // SAFETY: mirrors `+0x0004462..+0x00044bf` and `+0x0006b42..+0x0006b9f`.
    unsafe {
        let sync_pointer = *(context.add(0x12198) as *const *const u32);
        if (*sync_pointer & 0x0c00_0000) != 0 {
            return;
        }
        let check: unsafe extern "win64" fn(*mut u8) -> u8 =
            mem::transmute(base + CHECK_FLUSH_NEEDED_RVA);
        if check(context) == 0 {
            return;
        }
        let sync_pointer = *(context.add(0x12198) as *const *mut u32);
        let sync_word = &*(sync_pointer as *const AtomicU32);
        let wait_fn: unsafe extern "win64" fn(*mut u32, u8, u8) =
            mem::transmute(base + WAIT_GFX_FLUSH_RVA);
        while (sync_word.load(std::sync::atomic::Ordering::Acquire) & 0x0e00_0000) != 0x0200_0000 {
            wait_fn(sync_pointer, 0, 1);
        }
        let submit: unsafe extern "win64" fn(*mut u8) =
            mem::transmute(base + SUBMIT_AND_RELEASE_RING_RVA);
        submit(context);
    }
}

#[inline(always)]
unsafe fn set_bound_ring_ptr_inner(
    context: *mut u8,
    slot: usize,
    new_pointer: *mut u8,
    allow_flush: u8,
    table_off: usize,
) {
    // SAFETY: verified against `+0x0004430` (`+0xe800`) and `+0x0006b10` (`+0xdb40`).
    unsafe {
        let record = (context.add(table_off) as *mut *mut u8).add(slot);
        let old_pointer = *record;
        if !old_pointer.is_null() {
            let base = IMAGE_BASE.load(Relaxed);
            let ring_base = *((base + RING_BASE_GLOBAL_RVA) as *const u64);
            let page_size = *((base + RING_PAGE_SIZE_GLOBAL_RVA) as *const u32);
            let records_base = *((base + RING_RECORDS_GLOBAL_RVA) as *const usize);
            let freed =
                release_page_users_inner(context, old_pointer, ring_base, page_size, records_base);
            if (freed & allow_flush) == 1 {
                maybe_flush_retired_ring_pages(context, base);
            }
        }
        *record = new_pointer;
    }
}

/// Replacement for `vic_ConstantRingAllocCompute` (`+0x4e32420`).
unsafe extern "win64" fn recomp_ring_alloc_cmp(
    base_context: *mut u8,
    size: u32,
    alignment: u32,
) -> *mut u8 {
    // SAFETY: verified against `+0x4e32420` -> `+0x4e32440` -> `+0x4e32450` -> `+0x4e32460`.
    unsafe {
        ring_alloc_entry(
            base_context,
            size,
            alignment,
            CMP_RING_CTX_OFFSET,
            RING_SLOW_CMP_RVA,
        )
    }
}

/// Replacement for `MEM_ReleaseConstantRingPageForPtr` (`+0x4da9f50`).
unsafe extern "win64" fn recomp_ring_release_page(context: *mut u8, pointer: *mut u8) -> u8 {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: `IMAGE_BASE` is set before detours are installed.
    unsafe {
        let ring_base = *((base + RING_BASE_GLOBAL_RVA) as *const u64);
        let page_size = *((base + RING_PAGE_SIZE_GLOBAL_RVA) as *const u32);
        let records_base = *((base + RING_RECORDS_GLOBAL_RVA) as *const usize);
        release_page_users_inner(context, pointer, ring_base, page_size, records_base)
    }
}

/// Replacement for `GFX_SetBoundSrvRingPtrEncoded` (`+0x4d9dcb0`, 1,668 xrefs).
unsafe extern "win64" fn recomp_set_bound_srv_enc(
    context: *mut u8,
    encoded_slot: u16,
    new_pointer: *mut u8,
) {
    // SAFETY: verified against `+0x4d9dcb0` (`(slot & 0xffff) >> 2`, `allow_flush = 1`).
    unsafe {
        set_bound_ring_ptr_inner(
            context,
            usize::from(encoded_slot >> 2),
            new_pointer,
            1,
            BOUND_SRV_TABLE_OFF,
        )
    }
}

/// Replacement for `GFX_SetBoundSrvRingPtrDirect` (`+0x0004430`).
unsafe extern "win64" fn recomp_set_bound_srv_dir(
    context: *mut u8,
    slot: usize,
    new_pointer: *mut u8,
    allow_flush: u8,
) {
    // SAFETY: verified against `+0x0004430`.
    unsafe {
        set_bound_ring_ptr_inner(context, slot, new_pointer, allow_flush, BOUND_SRV_TABLE_OFF)
    }
}

/// Replacement for `GFX_SetBoundCbvRingPtrDirect` (`+0x0006b10`).
unsafe extern "win64" fn recomp_set_bound_cbv_dir(
    context: *mut u8,
    slot: usize,
    new_pointer: *mut u8,
    allow_flush: u8,
) {
    // SAFETY: verified against `+0x0006b10`.
    unsafe {
        set_bound_ring_ptr_inner(context, slot, new_pointer, allow_flush, BOUND_CBV_TABLE_OFF)
    }
}

type BumpFn = unsafe extern "win64" fn(*mut u8, u32, u32) -> *mut u8;
type IncFn = unsafe extern "win64" fn(*mut u8);

unsafe fn ring_globals(base: usize) -> (u64, u32, usize) {
    unsafe {
        (
            *((base + RING_BASE_GLOBAL_RVA) as *const u64),
            *((base + RING_PAGE_SIZE_GLOBAL_RVA) as *const u32),
            *((base + RING_RECORDS_GLOBAL_RVA) as *const usize),
        )
    }
}

fn users_counter(pointer: usize, ring_base: u64, page_size: u32, records_base: usize) -> usize {
    let displacement = (pointer as u64).wrapping_sub(ring_base);
    let page_index = if page_size.is_power_of_two() {
        (displacement >> page_size.trailing_zeros()) as u32 as usize
    } else {
        (displacement / u64::from(page_size.max(1))) as u32 as usize
    };
    records_base + page_index * PAGE_RECORD_STRIDE + PAGE_RECORD_USERS_OFF
}

unsafe fn shadow_bump(
    context_ring: *mut u8,
    size: u32,
    alignment: u32,
    ring_base: u64,
) -> ([u8; 0xa0], usize) {
    let mut shadow = [0u8; 0xa0];
    unsafe {
        ptr::copy_nonoverlapping(context_ring.add(0x90), shadow.as_mut_ptr().add(0x90), 0x10);
        let actual = bump_alloc_fast_inner(shadow.as_mut_ptr(), size, alignment, ring_base);
        (shadow, actual as usize)
    }
}

unsafe fn ring_fields(context_ring: *const u8, shadow: &[u8; 0xa0]) -> [(usize, u64, u64); 2] {
    let rd64 = |b: *const u8| unsafe { (b.add(0x90) as *const u64).read_unaligned() };
    let rd32 = |b: *const u8| unsafe { u64::from((b.add(0x98) as *const u32).read_unaligned()) };
    [
        (0x90, rd64(context_ring), rd64(shadow.as_ptr())),
        (0x98, rd32(context_ring), rd32(shadow.as_ptr())),
    ]
}

pub(crate) unsafe fn check_bump_fast(
    context_ring: *mut u8,
    size: u32,
    alignment: u32,
    base: usize,
    initial: usize,
) -> *mut u8 {
    unsafe {
        let (ring_base, _, _) = ring_globals(base);
        let (shadow, actual) = shadow_bump(context_ring, size, alignment, ring_base);
        let bump_fn: BumpFn = mem::transmute(initial);
        let result = bump_fn(context_ring, size, alignment);
        let [cursor, left] = ring_fields(context_ring, &shadow);
        check::fields(
            BUMP_FAST,
            &[cursor, left, (RETURN, result as u64, actual as u64)],
        );
        result
    }
}

pub(crate) unsafe fn check_inc_users(pointer: *mut u8, base: usize, initial: usize) {
    unsafe {
        let (ring_base, page_size, records_base) = ring_globals(base);
        let counter =
            users_counter(pointer as usize, ring_base, page_size, records_base) as *const u32;
        let earlier = counter.read_volatile();
        let inc_fn: IncFn = mem::transmute(initial);
        inc_fn(pointer);
        let later = counter.read_volatile();
        let grew = later.wrapping_sub(earlier) >= 1 && later.wrapping_sub(earlier) < 0x8000_0000;
        let expected = if grew {
            u64::from(later)
        } else {
            u64::from(earlier.wrapping_add(1))
        };
        check::fields(
            INC_USERS,
            &[(
                (counter as usize).wrapping_sub(records_base),
                expected,
                u64::from(later),
            )],
        );
    }
}

pub(crate) unsafe fn check_alloc(
    site: usize,
    base_context: *mut u8,
    size: u32,
    alignment: u32,
    graphics: bool,
    base: usize,
    initial: usize,
) -> *mut u8 {
    unsafe {
        let context_ring = base_context.wrapping_add(if graphics {
            GFX_RING_CTX_OFFSET
        } else {
            CMP_RING_CTX_OFFSET
        });
        let (ring_base, page_size, records_base) = ring_globals(base);
        let (shadow, actual) = shadow_bump(context_ring, size, alignment, ring_base);
        let counter = (actual != 0)
            .then(|| users_counter(actual, ring_base, page_size, records_base) as *const u32);
        let earlier = counter.map(|this_counter| this_counter.read_volatile());
        let bump_fn: BumpFn = mem::transmute(initial);
        let result = bump_fn(base_context, size, alignment);
        match (counter, earlier) {
            (Some(c), Some(earlier)) => {
                let later = c.read_volatile();
                let grew = later.wrapping_sub(earlier).wrapping_sub(1) < 0x8000_0000;
                let [cursor, left] = ring_fields(context_ring, &shadow);
                check::fields(
                    site,
                    &[
                        cursor,
                        left,
                        (RETURN, result as u64, actual as u64),
                        ((c as usize).wrapping_sub(records_base), u64::from(grew), 1),
                    ],
                );
            }
            _ => check::unverified(site),
        }
        result
    }
}

// ---------------------------------------------------------------------------
// Installer.

/// Installs the constant-ring surgical recompilations.
/// Returns `(replaced_count, entries_owned)` where `entries_owned` is true
/// when both `+0x4d9f3e0` and `+0x4e32420` were replaced.
///
/// # Safety
/// The title image of `size` bytes at `base` stays mapped and no thread runs
/// its code yet.
#[cfg(windows)]
pub(crate) unsafe fn install(
    base: usize,
    size: usize,
    cbv_minimum_align: u32,
    pool: &mut super::DetourPool,
) -> (usize, bool) {
    IMAGE_BASE.store(base, Release);
    MIN_ALIGN.store(cbv_minimum_align.max(1), Release);

    let targets = [
        FunctionTarget {
            name: "vic_ConstantRingBumpAllocFast",
            offset: RING_BUMP_FAST_RVA,
            prologue: BUMP_FAST_PROLOGUE,
            replacement: recomp_ring_bump_fast as *const () as usize,
        },
        FunctionTarget {
            name: "vic_ConstantRingIncPageUsers",
            offset: RING_INC_USERS_RVA,
            prologue: INC_USERS_PROLOGUE,
            replacement: recomp_ring_inc_users as *const () as usize,
        },
        FunctionTarget {
            name: "vic_ConstantRingAllocGraphics",
            offset: RING_ALLOC_GFX_RVA,
            prologue: ALLOC_GFX_PROLOGUE,
            replacement: recomp_ring_alloc_gfx as *const () as usize,
        },
        FunctionTarget {
            name: "vic_ConstantRingAllocCompute",
            offset: RING_ALLOC_CMP_RVA,
            prologue: ALLOC_CMP_PROLOGUE,
            replacement: recomp_ring_alloc_cmp as *const () as usize,
        },
        FunctionTarget {
            name: "MEM_ReleaseConstantRingPageForPtr",
            offset: RING_RELEASE_PAGE_RVA,
            prologue: RELEASE_PAGE_PROLOGUE,
            replacement: recomp_ring_release_page as *const () as usize,
        },
        FunctionTarget {
            name: "GFX_SetBoundSrvRingPtrEncoded",
            offset: SET_BOUND_SRV_ENC_RVA,
            prologue: SET_BOUND_SRV_ENC_PROLOGUE,
            replacement: recomp_set_bound_srv_enc as *const () as usize,
        },
        FunctionTarget {
            name: "GFX_SetBoundSrvRingPtrDirect",
            offset: SET_BOUND_SRV_DIR_RVA,
            prologue: SET_BOUND_SRV_DIR_PROLOGUE,
            replacement: recomp_set_bound_srv_dir as *const () as usize,
        },
        FunctionTarget {
            name: "GFX_SetBoundCbvRingPtrDirect",
            offset: SET_BOUND_CBV_DIR_RVA,
            prologue: SET_BOUND_CBV_DIR_PROLOGUE,
            replacement: recomp_set_bound_cbv_dir as *const () as usize,
        },
    ];

    let mut replaced = 0usize;
    let mut graphics_ok = false;
    let mut cmp_ok = false;

    for target in &targets {
        // SAFETY: delegated to caller.
        let status = unsafe { super::install_detour(base, size, pool, target) };
        if status == RecompStatus::Done {
            replaced += 1;
            if target.offset == RING_ALLOC_GFX_RVA {
                graphics_ok = true;
            }
            if target.offset == RING_ALLOC_CMP_RVA {
                cmp_ok = true;
            }
            tracing::info!(
                func = target.name,
                offset = format_args!("{:#x}", target.offset),
                "surgical recomp [ring]: replaced"
            );
        } else {
            tracing::warn!(
                func = target.name,
                ?status,
                "surgical recomp [ring]: target left untouched"
            );
        }
    }

    (replaced, graphics_ok && cmp_ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exact reference model translating the x86-64 instructions of
    /// `vic_ConstantRingBumpAllocFast` verbatim for differential testing.
    fn reference_bump(
        cursor: u64,
        left: u32,
        size: u32,
        alignment: u32,
        ring_base: u64,
    ) -> (u64, u64, u32) {
        let r8 = alignment.wrapping_sub(1) as u64;
        let rax = (size as u64).wrapping_add(ring_base);
        let rdx = cursor.wrapping_sub(rax);
        let following = (!r8 & rdx).wrapping_add(ring_base);
        let consumed = (cursor as u32).wrapping_sub(following as u32);
        let (new_left, borrow) = left.overflowing_sub(consumed);
        if borrow {
            (0, cursor, left)
        } else {
            (following, following, new_left)
        }
    }

    #[test]
    fn bump_alloc_matches_title_instructions_bit_for_bit() {
        let ring_base = 0x34e1_0000u64;
        let page_size = 0x40000u32;
        let mut context = vec![0u8; 0x100];
        let mut cursor = ring_base + u64::from(page_size);
        let mut left = page_size;
        unsafe {
            *(context.as_mut_ptr().add(0x90) as *mut u64) = cursor;
            *(context.as_mut_ptr().add(0x98) as *mut u32) = left;
        }

        for &(size, alignment) in &[
            (16u32, 16u32),
            (48, 256),
            (1, 256),
            (128, 16),
            (4096, 256),
            (65536, 4096),
            (200_000, 256), // overflows remaining bytes -> must return null and leave state unchanged
        ] {
            let (exp_result, exp_cursor, exp_left) =
                reference_bump(cursor, left, size, alignment, ring_base);
            let got_result =
                unsafe { bump_alloc_fast_inner(context.as_mut_ptr(), size, alignment, ring_base) }
                    as u64;
            let got_cursor = unsafe { *(context.as_ptr().add(0x90) as *const u64) };
            let got_left = unsafe { *(context.as_ptr().add(0x98) as *const u32) };
            assert_eq!(
                (got_result, got_cursor, got_left),
                (exp_result, exp_cursor, exp_left)
            );
            cursor = got_cursor;
            left = got_left;
        }
    }

    #[test]
    fn inc_page_users_matches_division_for_pow2_and_non_pow2() {
        let ring_base = 0x34e1_0000u64;
        let number_pages = 64usize;
        let records = vec![0u8; number_pages * PAGE_RECORD_STRIDE];

        // Power-of-two (256 KiB): shift path.
        for page in [0usize, 1, 17, 63] {
            let pointer = (ring_base + (page as u64) * 0x40000 + 0x1230) as *mut u8;
            unsafe { inc_page_users_inner(pointer, ring_base, 0x40000, records.as_ptr() as usize) };
            let total = unsafe {
                *(records
                    .as_ptr()
                    .add(page * PAGE_RECORD_STRIDE + PAGE_RECORD_USERS_OFF)
                    as *const u32)
            };
            assert_eq!(total, 1);
        }

        // Non-power-of-two fallback (e.g. 0x30000).
        let pointer = (ring_base + 5 * 0x30000 + 0x40) as *mut u8;
        unsafe { inc_page_users_inner(pointer, ring_base, 0x30000, records.as_ptr() as usize) };
        let total = unsafe {
            *(records
                .as_ptr()
                .add(5 * PAGE_RECORD_STRIDE + PAGE_RECORD_USERS_OFF) as *const u32)
        };
        assert_eq!(total, 1);
    }

    #[cfg(windows)]
    #[test]
    fn ring_alloc_entry_fast_path_min_align_and_slow_fallback() {
        use std::sync::atomic::AtomicUsize;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        static SLOW_CALLS: AtomicUsize = AtomicUsize::new(0);
        static SLOW_ALIGN_SEEN: AtomicU32 = AtomicU32::new(0);
        static SLOW_RET: AtomicUsize = AtomicUsize::new(0);

        extern "win64" fn fake_slow_gfx(_ctx_ring: *mut u8, _size: u32, alignment: u32) -> *mut u8 {
            SLOW_CALLS.fetch_add(1, Relaxed);
            SLOW_ALIGN_SEEN.store(alignment, Relaxed);
            SLOW_RET.load(Relaxed) as *mut u8
        }

        let image_size = 0x800_0000usize;
        unsafe {
            let base = VirtualAlloc(
                std::ptr::null(),
                image_size,
                MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as usize;
            assert_ne!(base, 0);
            for image_offset in [RING_SLOW_GFX_RVA, RING_BASE_GLOBAL_RVA] {
                let page = (base + image_offset) & !0xfff;
                assert!(
                    !VirtualAlloc(page as *const _, 0x2000, MEM_COMMIT, PAGE_EXECUTE_READWRITE)
                        .is_null()
                );
            }

            let stub = super::super::tail_jump_stub(fake_slow_gfx as *const () as usize);
            std::ptr::copy_nonoverlapping(
                stub.as_ptr(),
                (base + RING_SLOW_GFX_RVA) as *mut u8,
                stub.len(),
            );

            let ring_base = 0x34e1_0000u64;
            let page_size = 0x40000u32;
            let records = vec![0u8; 8 * PAGE_RECORD_STRIDE];
            *((base + RING_BASE_GLOBAL_RVA) as *mut u64) = ring_base;
            *((base + RING_RECORDS_GLOBAL_RVA) as *mut usize) = records.as_ptr() as usize;
            *((base + RING_PAGE_SIZE_GLOBAL_RVA) as *mut u32) = page_size;

            let mut full_context = vec![0u8; GFX_RING_CTX_OFFSET + 0x100];
            let context_ring = full_context.as_mut_ptr().add(GFX_RING_CTX_OFFSET);
            // Start on page 2 with 512 bytes left.
            *(context_ring.add(0x90) as *mut u64) = ring_base + 2 * u64::from(page_size) + 512;
            *(context_ring.add(0x98) as *mut u32) = 512;

            let previous_base = IMAGE_BASE.swap(base, Release);
            let previous_align = MIN_ALIGN.swap(256, Release);

            // Fast path: request 48 bytes at align 16 -> raised to 256, succeeds from page 2.
            let p1 = recomp_ring_alloc_gfx(full_context.as_mut_ptr(), 48, 16);
            assert_eq!(p1 as u64, ring_base + 2 * u64::from(page_size) + 256);
            assert_eq!((p1 as u64) % 256, 0);
            assert_eq!(SLOW_CALLS.load(Relaxed), 0);
            assert_eq!(
                *(records
                    .as_ptr()
                    .add(2 * PAGE_RECORD_STRIDE + PAGE_RECORD_USERS_OFF)
                    as *const u32),
                1
            );

            // Slow path: request 512 bytes when only 256 remain -> calls slow_gfx with align=256,
            // increments page 3 users on returned pointer.
            let slow_pointer = (ring_base + 3 * u64::from(page_size) + 0x1000) as usize;
            SLOW_RET.store(slow_pointer, Relaxed);
            let p2 = recomp_ring_alloc_gfx(full_context.as_mut_ptr(), 512, 16);
            assert_eq!(p2 as usize, slow_pointer);
            assert_eq!(SLOW_CALLS.load(Relaxed), 1);
            assert_eq!(SLOW_ALIGN_SEEN.load(Relaxed), 256);
            assert_eq!(
                *(records
                    .as_ptr()
                    .add(3 * PAGE_RECORD_STRIDE + PAGE_RECORD_USERS_OFF)
                    as *const u32),
                1
            );

            IMAGE_BASE.store(previous_base, Release);
            MIN_ALIGN.store(previous_align, Release);
            VirtualFree(base as *mut _, 0, MEM_RELEASE);
        }
    }
}
