//! Clean-room Rust surgical recompilation of the guest engine's hottest core concurrency
//! and lock-free primitives (target title 1.0.2.1):
//!
//! - `vic_CriticalSectionLock` (`+0x4b40`, 201 B — #2 hottest self across the
//!   entire binary, 14,586 call sites): replaces the out-of-line `tls::redirect`
//!   thunk call and out-of-line `PAUSE; RET` call (`+0x4f4b620`) with a direct
//!   inline TLS read + TTAS (test-and-test-and-set) spin loop + inline `PAUSE`,
//!   eliminating cache-line RFO storms under contention.
//! - `vic_MpmcPriorityPop` (`+0x4d9d9f0`, 88 B — #8 hottest self): inlines both
//!   the empty-check (`+0x4d9da50`) and the bounded 2048-slot Vyukov MPMC
//!   dequeue (`+0x4d9da60`) into a single flat loop.
//! - `vic_MarkStreamingBit` (`+0x4d9ed60`, 53 B — #19 hottest self) and
//!   `vic_MarkStreamingBitRaw` (`+0x4d9edf0`, 93 B): flattens a 4-deep call
//!   chain (`+0x4d9eda0` → `+0x4d9edb0` → `+0x4d9ede0` → `+0x4d9edf0`) into a
//!   single leaf function and adds a read-before-`LOCK OR` check so already-set
//!   streaming residency bits cause zero cross-core atomic RFOs.

use std::mem;
use std::sync::atomic::{
    AtomicI64, AtomicPtr, AtomicU8, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};

use super::{FunctionTarget, RecompStatus, STATS};

// ---------------------------------------------------------------------------
// Image offsets & verified prologue signatures (target title 1.0.2.1).

pub const CRIT_SECTION_LOCK_RVA: usize = 0x000_4b40;
pub const CRIT_SECTION_LOCK_FAST_RVA: usize = 0x001_9ba0;
pub const NODE_SPIN_LOCK_RVA: usize = 0x4f4_b5f0;
pub const NODE_SPIN_TRY_LOCK_RVA: usize = 0x4f4_b630;
pub const CRIT_SECTION_UNLOCK_RVA: usize = 0x4d9_dab0;
pub const MPMC_PRIORITY_POP_RVA: usize = 0x4d9_d9f0;
pub const MPMC_PRIORITY_PUSH_RVA: usize = 0x4da_41a0;
pub const MPMC_DRAIN_QUEUE_RVA: usize = 0x4d9_d900;
pub const MARK_STREAMING_BIT_RVA: usize = 0x4d9_ed60;
pub const MARK_STREAMING_RAW_RVA: usize = 0x4d9_edf0;
pub const RWLOCK_ACQ_READ_RVA: usize = 0x007_16e0;
pub const RWLOCK_ACQ_WRITE_RVA: usize = 0x00f_d6e0;
pub const RWLOCK_REL_READ_RVA: usize = 0x02c_59f0;
pub const RWLOCK_REL_WRITE_RVA: usize = 0x046_5670;
pub const RWLOCK_REL_SHARED_DIRECT_RVA: usize = 0x032_3580;
pub const WAIT_GFX_FLUSH_RVA: usize = 0x003_7a50;

/// Title code each sync detour overwrites, as `(name, start_rva, end_rva_exclusive)`.
pub const TARGET_RANGES: &[(&str, usize, usize)] = &[
    detour_range("vic_CriticalSectionLock", CRIT_SECTION_LOCK_RVA),
    detour_range("CriticalSectionLockFast", CRIT_SECTION_LOCK_FAST_RVA),
    detour_range("NodeSpinLock", NODE_SPIN_LOCK_RVA),
    detour_range("NodeSpinTryLock", NODE_SPIN_TRY_LOCK_RVA),
    detour_range("SYNC_UnlockCriticalSection", CRIT_SECTION_UNLOCK_RVA),
    detour_range("vic_MpmcPriorityPop", MPMC_PRIORITY_POP_RVA),
    detour_range("SYNC_PushMpmcPriorityQueue", MPMC_PRIORITY_PUSH_RVA),
    detour_range("vic_MpmcDrainQueue", MPMC_DRAIN_QUEUE_RVA),
    detour_range("vic_MarkStreamingBit", MARK_STREAMING_BIT_RVA),
    detour_range("vic_MarkStreamingBitRaw", MARK_STREAMING_RAW_RVA),
    detour_range("SYNC_AcquireRwLockRead", RWLOCK_ACQ_READ_RVA),
    detour_range("SYNC_AcquireRwLockWrite", RWLOCK_ACQ_WRITE_RVA),
    detour_range("SYNC_UnlockRwLockRead", RWLOCK_REL_READ_RVA),
    detour_range("SYNC_UnlockRwLockWrite", RWLOCK_REL_WRITE_RVA),
    detour_range(
        "SYNC_ReleaseSharedRwLockDirect",
        RWLOCK_REL_SHARED_DIRECT_RVA,
    ),
    detour_range("D3D12_WaitGfxFlushSyncSignal", WAIT_GFX_FLUSH_RVA),
];

const fn detour_range(name: &'static str, image_offset: usize) -> (&'static str, usize, usize) {
    (name, image_offset, image_offset + 5)
}

const INIT_TLS_TID_RVA: usize = 0x10d_65a0;
const CRIT_SECTION_WAIT_RVA: usize = 0x0a7_c330;
const CRIT_SECTION_WAKE_RVA: usize = 0x001_9c50;
const RWLOCK_GET_TID_RVA: usize = 0x000_63f0;
const WAIT_EVENT_ACQ_SLOW_RVA: usize = 0x000_6180;
const WAIT_EVENT_REL_SLOW_RVA: usize = 0x000_62d0;
const GFX_FLUSH_EVENT_TABLE_RVA: usize = 0x75d_efc0;
const GFX_FLUSH_WAIT_OBJ_RVA: usize = 0x02a_1be0;
const STREAMING_MGR_PTR_RVA: usize = 0x764_b240;
const MPMC_DRAIN_ITEM_RVA: usize = 0x000_4330;

const TLS_TID_OFFSET: usize = 0x1454;
const TLS_RWLOCK_TID_OFFSET: usize = 0x1438;
const TLS_RWLOCK_INIT_OFFSET: usize = 0x1440;
const TLS_GFX_THREAD_IDX_OFFSET: usize = 0x1294;
const UNLOCKED_STATE: u64 = 0xffff_ffff_0000_0000;

/// First 18 bytes of `+0x4b40` (stops right before `mov rax, gs:[0x58]` at
/// `+0x4b52` so verification passes identically both before and after
/// `victory_loader::tls::redirect`).
pub(crate) const CRIT_SECTION_LOCK_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x8b, 0x69, 0x1c, 0x48,
    0x8b, 0x19,
];

pub(crate) const CRIT_SECTION_LOCK_FAST_PROLOGUE: &[u8] = &[
    0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x01, 0x48, 0x85, 0xc0, 0x74,
    0x6c,
];

pub(crate) const NODE_SPIN_LOCK_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x89, 0xd6, 0x48, 0x89, 0xcf, 0xe8, 0x30, 0x00, 0x00, 0x00,
];

pub(crate) const NODE_SPIN_TRY_LOCK_PROLOGUE: &[u8] = &[
    0x48, 0x8b, 0x41, 0x40, 0x89, 0xd2, 0x4c, 0x8b, 0x04, 0xd0, 0x41, 0x80, 0xb8, 0xe0, 0x00, 0x00,
    0x00, 0x03, 0x75, 0x2c,
];

pub(crate) const CRIT_SECTION_UNLOCK_PROLOGUE: &[u8] = &[
    0x48, 0x8b, 0x01, 0xff, 0x49, 0x10, 0x75, 0x2a, 0x49, 0xb8, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff,
    0xff, 0xff, 0x44, 0x8d, 0x48, 0xff, 0x48, 0x89,
];

pub(crate) const MPMC_PRIORITY_POP_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x63, 0x79, 0x18, 0x48, 0x85, 0xff, 0x78, 0x44,
    0x48, 0x69, 0xdf, 0x08, 0x60, 0x00, 0x00, 0x48,
];

pub(crate) const MPMC_PRIORITY_PUSH_PROLOGUE: &[u8] = &[
    0x0f, 0xb6, 0x42, 0x0c, 0x48, 0x69, 0xc0, 0x08, 0x60, 0x00, 0x00, 0x48, 0x01, 0xc1, 0xe9, 0x0d,
    0x00, 0x00, 0x00, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
];

pub(crate) const MPMC_DRAIN_QUEUE_PROLOGUE: &[u8] = &[
    0x56, 0x48, 0x83, 0xec, 0x20, 0xc6, 0x41, 0x11, 0x01, 0x48, 0x89, 0xce, 0x8b, 0x41, 0x2c, 0x8b,
    0x49, 0x30, 0xeb, 0x12, 0x66, 0x66, 0x66, 0x2e,
];

pub(crate) const MARK_STREAMING_BIT_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0x89, 0xd6, 0x89, 0xcf, 0xe8, 0x30, 0x00, 0x00, 0x00,
    0x48, 0x8d, 0x54, 0x24, 0x2c, 0x89, 0xf9, 0x41,
];

pub(crate) const MARK_STREAMING_RAW_PROLOGUE: &[u8] = &[
    0x81, 0xe2, 0xff, 0xff, 0xff, 0x0f, 0x81, 0xfa, 0xff, 0xff, 0xff, 0x0f, 0x74, 0x3c, 0x89, 0xd0,
    0x48, 0x69, 0xc0, 0xcd, 0x49, 0x49, 0x10, 0x49,
];

/// Stops right before `mov rax, gs:[0x58]` so verification passes both before
/// and after `victory_loader::tls::redirect`.
pub(crate) const RWLOCK_ACQ_READ_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x59,
    0x18,
];

pub(crate) const RWLOCK_ACQ_WRITE_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0x48,
    0x8b, 0x79, 0x18,
];

pub(crate) const RWLOCK_REL_READ_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x79, 0x18,
];

pub(crate) const RWLOCK_REL_WRITE_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x8b, 0x39, 0x48, 0x89,
    0xce, 0x89, 0xf9, 0x89, 0xf8, 0x81, 0xe1, 0xff,
];

pub(crate) const RWLOCK_REL_SHARED_DIRECT_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0xbf, 0xff, 0xff, 0xff,
];

pub(crate) const WAIT_GFX_FLUSH_PROLOGUE: &[u8] = &[
    0x56, 0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x00, 0x44, 0x0f, 0xb6,
    0x90, 0x94, 0x12, 0x00, 0x00, 0x44, 0x8b, 0x09,
];

// ---------------------------------------------------------------------------
// Global runtime state (written once at install before any title thread runs).

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static INIT_TLS_TID_ADDR: AtomicUsize = AtomicUsize::new(0);
static CRIT_SECTION_WAIT_ADDR: AtomicUsize = AtomicUsize::new(0);
static STREAMING_MGR_SLOT: AtomicUsize = AtomicUsize::new(0);

// ---------------------------------------------------------------------------
// 1. `vic_CriticalSectionLock` (`+0x4b40`).

type InitTlsTidFn = unsafe extern "win64" fn() -> u32;
type CritSectionWaitFn = unsafe extern "win64" fn(*mut u8, u32, u64) -> u8;

#[cfg(not(windows))]
pub(crate) unsafe fn current_title_tls_block() -> *mut u8 {
    panic!("title TLS requires Windows")
}

#[cfg(windows)]
#[inline(always)]
pub(crate) unsafe fn current_title_tls_block() -> *mut u8 {
    // install_detour refuses every TLS user until the loader publishes this slot.
    let tls_index =
        velo_loader::title_tls_index().expect("title TLS required for this detour") as usize;
    let tls_array: *const *mut u8;
    // SAFETY: Windows x64 TEB `gs:[0x58]` always holds `ThreadLocalStoragePointer`.
    unsafe {
        core::arch::asm!(
            "mov {}, gs:[0x58]",
            out(reg) tls_array,
            options(nostack, pure, readonly),
        );
        *tls_array.add(tls_index)
    }
}

/// Core TTAS recursive mutex lock shared by the live entry point and unit tests.
///
/// Matches `FUN_140004b40` bit-for-bit on layout and semantics:
/// - `[lock + 0x00]`: `AtomicU64` (`owner_tid << 32 | waiters_or_owned`; unlocked = `0xffff_ffff_0000_0000`)
/// - `[lock + 0x10]`: `u32` recursion depth
/// - `[lock + 0x1c]`: `u32` spin budget
#[inline(always)]
unsafe fn critical_section_lock_inner(
    lock: *mut u8,
    thread_id_slot: *mut u32,
    initial_thread_id: InitTlsTidFn,
    slow_wait: CritSectionWaitFn,
) {
    // SAFETY: caller ensures `lock` and `tid_slot` are valid for the title.
    let mut spin_budget = unsafe { (lock.add(0x1c) as *const u32).read() };
    let state_atomic = unsafe { &*(lock as *const AtomicU64) };
    let mut current_state = state_atomic.load(Relaxed);

    let mut thread_id = unsafe { thread_id_slot.read() };
    if thread_id == u32::MAX {
        thread_id = unsafe { initial_thread_id() };
        unsafe { thread_id_slot.write(thread_id) };
    }

    // Reentrant fast path: current thread already owns the lock.
    if (current_state >> 32) as u32 == thread_id {
        let depth = unsafe { lock.add(0x10) as *mut u32 };
        unsafe { depth.write(depth.read().wrapping_add(1)) };
        return;
    }

    let desired = ((thread_id as u64) << 32) | 1;

    // TTAS spin loop: test with a shared-cache-line read before issuing LOCK CMPXCHG,
    // and execute inline `PAUSE` instead of calling out-of-line `+0x4f4b620`.
    if spin_budget != 0 {
        loop {
            if current_state == UNLOCKED_STATE
                && state_atomic
                    .compare_exchange_weak(UNLOCKED_STATE, desired, Acquire, Relaxed)
                    .is_ok()
            {
                unsafe { (lock.add(0x10) as *mut u32).write(1) };
                return;
            }
            core::hint::spin_loop();
            spin_budget -= 1;
            if spin_budget == 0 {
                break;
            }
            current_state = state_atomic.load(Relaxed);
        }
        current_state = state_atomic.load(Relaxed);
    }

    // Contended fallback: CAS when unlocked, otherwise yield to the title's wait helper.
    loop {
        if current_state == UNLOCKED_STATE {
            match state_atomic.compare_exchange(UNLOCKED_STATE, desired, Acquire, Relaxed) {
                Ok(_) => {
                    unsafe { (lock.add(0x10) as *mut u32).write(1) };
                    return;
                }
                Err(actual) => {
                    current_state = actual;
                    continue;
                }
            }
        }
        if unsafe { slow_wait(lock, thread_id, current_state) } != 0 {
            return;
        }
        current_state = state_atomic.load(Relaxed);
    }
}

/// Follow the installed title entry so recompiled callers also honor host TTAS.
///
/// # Safety
/// `base` must be the mapped title and `lock` a live title critical section.
#[inline]
pub(crate) unsafe fn title_critical_section_lock(base: usize, lock: *mut u8) {
    // SAFETY: the stock entry and both replacements have this same ABI.
    let acquire: unsafe extern "win64" fn(*mut u8) =
        unsafe { mem::transmute(base + CRIT_SECTION_LOCK_RVA) };
    unsafe { acquire(lock) }
}

pub extern "win64" fn recomp_critical_section_lock(lock: *mut u8) {
    // SAFETY: globals initialized once at install before any title thread runs.
    unsafe {
        let tls = current_title_tls_block();
        let thread_id_slot = tls.add(TLS_TID_OFFSET) as *mut u32;
        let initial_thread_id: InitTlsTidFn = mem::transmute(INIT_TLS_TID_ADDR.load(Relaxed));
        let slow_wait: CritSectionWaitFn = mem::transmute(CRIT_SECTION_WAIT_ADDR.load(Relaxed));
        critical_section_lock_inner(lock, thread_id_slot, initial_thread_id, slow_wait);
    }
}

// ---------------------------------------------------------------------------
// 2. `vic_MpmcPriorityPop` (`+0x4d9d9f0`, inlining `+0x4d9da50` & `+0x4d9da60`).

const MPMC_RING_STRIDE: usize = 0x6008;
const MPMC_RING_MASK: u32 = 0x7ff; // 2048 slots
const MPMC_RING_CAP: u32 = 0x800;

/// Lock-free multi-priority Vyukov MPMC queue popper.
///
/// Layout of `pool` (`*const u8`):
/// - `[pool + 0x08]`: `*mut u8` base pointer to array of priority rings
/// - `[pool + 0x18]`: `i32` highest priority index (inclusive; `< 0` means none)
///
/// Layout of each ring (`0x6008` bytes):
/// - `[ring + 0x00]`: `AtomicU32` enqueue head
/// - `[ring + 0x04]`: `AtomicU32` dequeue tail
/// - `[ring + 0x08..0x2008]`: `[AtomicU32; 2048]` per-slot sequence numbers
/// - `[ring + 0x2008..0x6008]`: `[u64; 2048]` per-slot payloads
pub extern "win64" fn recomp_mpmc_priority_pop(pool: *const u8) -> usize {
    // SAFETY: `pool` is a valid guest priority queue array passed by the title.
    unsafe {
        let top_priority = (pool.add(0x18) as *const i32).read();
        if top_priority < 0 {
            return 0;
        }
        let mut priority = top_priority as isize;
        let base = (pool.add(0x08) as *const *mut u8).read();

        while priority >= 0 {
            let ring = base.add((priority as usize) * MPMC_RING_STRIDE);
            let head = (&*(ring as *const AtomicU32)).load(Relaxed);
            let tail_atomic = &*(ring.add(0x04) as *const AtomicU32);
            let mut tail = tail_atomic.load(Relaxed);

            // Fast empty check (inlined `+0x4d9da50`).
            if head != tail {
                // Vyukov bounded MPMC dequeue (inlined `+0x4d9da60`).
                loop {
                    let slot_index = (tail & MPMC_RING_MASK) as usize;
                    let sequence_atomic = &*(ring.add(0x08 + slot_index * 4) as *const AtomicU32);
                    let sequence = sequence_atomic.load(Acquire);
                    let difference = sequence.wrapping_sub(tail.wrapping_add(1)) as i32;
                    if difference == 0 {
                        match tail_atomic.compare_exchange_weak(
                            tail,
                            tail.wrapping_add(1),
                            Relaxed,
                            Relaxed,
                        ) {
                            Ok(_) => {
                                let value =
                                    (ring.add(0x2008 + slot_index * 8) as *const usize).read();
                                sequence_atomic.store(tail.wrapping_add(MPMC_RING_CAP), Release);
                                if value != 0 {
                                    return value;
                                }
                                break;
                            }
                            Err(actual) => {
                                tail = actual;
                            }
                        }
                    } else if difference > 0 {
                        // Another consumer advanced `tail`; reload and retry.
                        tail = tail_atomic.load(Relaxed);
                    } else {
                        // Queue is empty (`diff < 0`); try next lower priority.
                        break;
                    }
                }
            }
            priority -= 1;
        }
        0
    }
}

// ---------------------------------------------------------------------------
// 3. `vic_MarkStreamingBit` (`+0x4d9ed60`) & `vic_MarkStreamingBitRaw` (`+0x4d9edf0`).

#[inline(always)]
unsafe fn mark_streaming_bit_raw_inner(mgr: *const u8, identifier: u32) {
    let index = identifier & 0x0fff_ffff;
    // SAFETY: `mgr` points to the title's initialized streaming residency table.
    unsafe {
        if index == 0x0fff_ffff {
            let base = (mgr.add(0x7678) as *const *const u8).read();
            let slot = &*(base.add(0x10_4948) as *const AtomicU32);
            if (slot.load(Relaxed) & 0x4000) == 0 {
                slot.fetch_or(0x4000, Relaxed);
            }
            return;
        }

        // Exact magic-multiply division by 503 (`0x1f7`): `2^37 / 503 = 0x104949cd`.
        let prod = (index as u64).wrapping_mul(0x1049_49cd);
        let q = (prod >> 37) as u32;
        let word_index = (prod >> 42) as usize;
        let rem = index.wrapping_sub(q.wrapping_mul(503)) as usize;
        let bit_mask = 1u32 << (q & 31);

        let table_pointer = (mgr.add(rem * 160 + 0x58) as *const *const AtomicU32).read();
        let slot = &*table_pointer.add(word_index);
        // Test-before-LOCK OR: avoids exclusive cache-line RFOs when already marked.
        if (slot.load(Relaxed) & bit_mask) == 0 {
            slot.fetch_or(bit_mask, Relaxed);
        }
    }
}

pub extern "win64" fn recomp_mark_streaming_bit(base_id: u32, packed: u32) {
    // SAFETY: `STREAMING_MGR_SLOT` points to `[image_base + 0x764b240]`.
    unsafe {
        let mgr_slot = STREAMING_MGR_SLOT.load(Relaxed) as *const *const u8;
        let mgr = mgr_slot.read();
        let low = packed & 0x003f_ffff;
        let delta = if low == 0x003f_ffff { u32::MAX } else { low };
        let identifier = delta.wrapping_add(base_id);
        mark_streaming_bit_raw_inner(mgr, identifier);
    }
}

pub extern "win64" fn recomp_mark_streaming_bit_raw(mgr: *const u8, identifier: u32) {
    unsafe { mark_streaming_bit_raw_inner(mgr, identifier) };
}

// ---------------------------------------------------------------------------
// 4. `vic_MpmcDrainQueue` (`+0x4d9d900` — #12 hottest self).

type DrainItemFn = unsafe extern "win64" fn(*mut u8);

/// Drains a lock-free Vyukov MPMC queue (`+0x4d9d900`), replacing the title's
/// implicit-`LOCK` `XCHG [mem], reg` sequence release with a plain `Release`
/// store (`MOV` on x86-64) and hoisting ring metadata outside the loop.
#[inline(always)]
unsafe fn mpmc_drain_queue_inner(q: *mut u8, handle_item: DrainItemFn) {
    // SAFETY: offsets verified against `+0x4d9d900` disassembly.
    unsafe {
        *q.add(0x11) = 1;
        let tail_atomic = &*(q.add(0x2c) as *const AtomicU32);
        let head_atomic = &*(q.add(0x30) as *const AtomicU32);

        if tail_atomic.load(Relaxed) == head_atomic.load(Relaxed) {
            return;
        }

        let limit = (q.add(0x28) as *const u32).read();
        let bit_mask = limit.wrapping_sub(1);
        let sequence_base = *(q.add(0x38) as *const *const AtomicU32);
        let value_base = *(q.add(0x40) as *const *const *mut u8);

        while tail_atomic.load(Relaxed) != head_atomic.load(Relaxed) {
            loop {
                let tail = tail_atomic.load(Relaxed);
                let slot = (tail & bit_mask) as usize;
                let sequence_atomic = &*sequence_base.add(slot);
                let sequence = sequence_atomic.load(Acquire);
                let following = tail.wrapping_add(1);
                if sequence == following {
                    if tail_atomic
                        .compare_exchange_weak(tail, following, Relaxed, Relaxed)
                        .is_ok()
                    {
                        let item = *value_base.add(slot);
                        // Plain Release store (`MOV`) replaces `XCHG [mem], reg` (`LOCK` barrier).
                        sequence_atomic.store(tail.wrapping_add(limit), Release);
                        if (*item.add(0x1c6)).wrapping_sub(1) <= 2 {
                            handle_item(item);
                        }
                        break;
                    }
                } else if following > sequence {
                    break;
                }
            }
        }
    }
}

pub extern "win64" fn recomp_mpmc_drain_queue(q: *mut u8) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: `IMAGE_BASE` is initialized once before detours are installed.
    unsafe {
        let handle_item: DrainItemFn = mem::transmute(base + MPMC_DRAIN_ITEM_RVA);
        mpmc_drain_queue_inner(q, handle_item);
    }
}

// ---------------------------------------------------------------------------
// 5. `SYNC_UnlockCriticalSection` (`+0x4d9dab0`, 15,073 xrefs).

type CritSectionWakeFn = unsafe extern "win64" fn(*mut u8);

#[inline(always)]
unsafe fn critical_section_unlock_inner(lock: *mut u8, wake: CritSectionWakeFn) {
    // SAFETY: mirrors `+0x4d9dab0` bit-for-bit.
    unsafe {
        let depth_pointer = lock.add(0x10) as *mut u32;
        let next_depth = depth_pointer.read().wrapping_sub(1);
        depth_pointer.write(next_depth);
        if next_depth != 0 {
            return;
        }
        let state_atomic = &*(lock as *const AtomicU64);
        let mut current_state = state_atomic.load(Relaxed);
        loop {
            let desired = UNLOCKED_STATE | u64::from((current_state as u32).wrapping_sub(1));
            match state_atomic.compare_exchange_weak(current_state, desired, Release, Relaxed) {
                Ok(_) => break,
                Err(actual) => {
                    current_state = actual;
                    core::hint::spin_loop();
                }
            }
        }
        if (current_state as u32) & 0xffff_fffe != 0 {
            wake(lock);
        }
    }
}

pub extern "win64" fn recomp_critical_section_unlock(lock: *mut u8) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: `IMAGE_BASE` is initialized before detours are installed.
    unsafe {
        let wake: CritSectionWakeFn = mem::transmute(base + CRIT_SECTION_WAKE_RVA);
        critical_section_unlock_inner(lock, wake);
    }
}

// ---------------------------------------------------------------------------
// 6. `SYNC_PushMpmcPriorityQueue` (`+0x4da41a0`).

pub extern "win64" fn recomp_mpmc_priority_push(queue: *mut u8, item: *mut u8) {
    // SAFETY: mirrors `+0x4da41a0` bit-for-bit with `spin_loop()` backoff.
    unsafe {
        let priority = item.add(0x0c).read() as usize;
        let ring = queue.add(priority * 0x6008);
        let tail_atomic = &*(ring as *const AtomicU32);
        let mut position = tail_atomic.load(Relaxed);
        loop {
            let slot = (position & 0x7ff) as usize;
            let sequence_slot = &*(ring.add(0x08 + slot * 4) as *const AtomicU32);
            if sequence_slot.load(Acquire) != position {
                core::hint::spin_loop();
                position = tail_atomic.load(Relaxed);
                continue;
            }
            let following = position.wrapping_add(1);
            match tail_atomic.compare_exchange_weak(position, following, Relaxed, Relaxed) {
                Ok(_) => {
                    (ring.add(0x2008 + slot * 8) as *mut *mut u8).write(item);
                    sequence_slot.store(following, Release);
                    return;
                }
                Err(actual) => {
                    position = actual;
                    core::hint::spin_loop();
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 7. RWLock acquire/release family (`+0x00716e0`, `+0x00fd6e0`, `+0x02c59f0`, `+0x0465670`).

type GetRwTidFn = unsafe extern "win64" fn() -> u64;
type WaitEventSlowFn = unsafe extern "win64" fn(*mut u8, u32, *mut i64) -> u8;

#[inline(always)]
unsafe fn rwlock_thread_id(base: usize) -> u64 {
    // SAFETY: collapses 3-4 redundant `gs:[0x58]` TLS redirect calls into 1 inline read.
    unsafe {
        let tls = current_title_tls_block();
        let initial_flag = tls.add(TLS_RWLOCK_INIT_OFFSET);
        let thread_id_slot = tls.add(TLS_RWLOCK_TID_OFFSET) as *mut u64;
        if initial_flag.read() != 1 {
            initial_flag.write(1);
            let get_thread_id: GetRwTidFn = mem::transmute(base + RWLOCK_GET_TID_RVA);
            let thread_id = get_thread_id();
            thread_id_slot.write(thread_id);
            thread_id
        } else {
            thread_id_slot.read()
        }
    }
}

#[cold]
#[inline(never)]
unsafe fn rwlock_sem_acquire(sem: *mut u8, base: usize) {
    // SAFETY: mirrors the exact spin + `WAIT_EVENT_ACQ_SLOW_RVA` semaphore wait.
    unsafe {
        let sem_atomic = &*(sem as *const AtomicI64);
        let mut spins = ((sem_atomic.load(Relaxed) as u64 as u32) >> 7) & 0x00ff_ffff;
        let mut current = sem_atomic.load(Relaxed);
        while spins != 0 {
            if current >= 0x1_0000_0000i64 {
                match sem_atomic.compare_exchange_weak(
                    current,
                    current.wrapping_sub(0x1_0000_0000),
                    Acquire,
                    Relaxed,
                ) {
                    Ok(_) => return,
                    Err(actual) => current = actual,
                }
            } else {
                core::hint::spin_loop();
                current = sem_atomic.load(Relaxed);
            }
            spins -= 1;
        }
        let slow: WaitEventSlowFn = mem::transmute(base + WAIT_EVENT_ACQ_SLOW_RVA);
        let mut current_state = sem_atomic.load(Relaxed);
        loop {
            if current_state < 0x1_0000_0000i64 {
                if slow(sem, 1, &mut current_state) != 0 {
                    return;
                }
            } else {
                match sem_atomic.compare_exchange_weak(
                    current_state,
                    current_state.wrapping_sub(0x1_0000_0000),
                    Acquire,
                    Relaxed,
                ) {
                    Ok(_) => return,
                    Err(actual) => current_state = actual,
                }
            }
        }
    }
}

#[cold]
#[inline(never)]
unsafe fn rwlock_sem_release(sem: *mut u8, total: u32, base: usize) {
    // SAFETY: mirrors the exact semaphore release + `WAIT_EVENT_REL_SLOW_RVA` wake.
    unsafe {
        let sem_atomic = &*(sem as *const AtomicI64);
        let add = i64::from(total) << 32;
        let slow: WaitEventSlowFn = mem::transmute(base + WAIT_EVENT_REL_SLOW_RVA);
        let mut current_state = sem_atomic.load(Relaxed);
        loop {
            if current_state < 0 {
                if slow(sem, total, &mut current_state) != 0 {
                    return;
                }
            } else {
                match sem_atomic.compare_exchange_weak(
                    current_state,
                    current_state.wrapping_add(add),
                    Release,
                    Relaxed,
                ) {
                    Ok(_) => return,
                    Err(actual) => {
                        current_state = actual;
                        core::hint::spin_loop();
                    }
                }
            }
        }
    }
}

#[inline(always)]
unsafe fn rwlock_wake_waiters(
    lock: *mut u8,
    state_atomic: &AtomicU32,
    mut current: u32,
    base: usize,
) {
    // SAFETY: mirrors `+0x02c5a51..+0x02c5b4c` and `+0x0465693..+0x0465787`.
    unsafe {
        if (current & 0x00ff_0000) != 0 {
            while (current & 0x00ff_0000) != 0 {
                match state_atomic.compare_exchange_weak(
                    current,
                    current.wrapping_sub(0x1_0000),
                    AcqRel,
                    Relaxed,
                ) {
                    Ok(_) => {
                        rwlock_sem_release(lock.add(0x10), 1, base);
                        return;
                    }
                    Err(actual) => {
                        current = actual;
                        core::hint::spin_loop();
                    }
                }
            }
            return;
        }
        if (current & 0xff00) != 0 {
            let mut previous = state_atomic.load(Relaxed);
            loop {
                match state_atomic.compare_exchange_weak(
                    previous,
                    previous & 0xffff_00ff,
                    AcqRel,
                    Relaxed,
                ) {
                    Ok(_) => break,
                    Err(actual) => {
                        previous = actual;
                        core::hint::spin_loop();
                    }
                }
            }
            let readers = (previous >> 8) & 0xff;
            if readers != 0 {
                rwlock_sem_release(lock.add(0x08), readers, base);
            }
        }
    }
}

pub extern "win64" fn recomp_rwlock_acquire_read(lock: *mut u8) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x00716e0`.
    unsafe {
        let holder = (lock.add(0x18) as *const u64).read();
        if rwlock_thread_id(base) == holder {
            return;
        }
        let state_atomic = &*(lock as *const AtomicU32);
        let mut current_state = state_atomic.load(Relaxed);
        loop {
            if (current_state & 0x01ff_0000) == 0 {
                match state_atomic.compare_exchange_weak(
                    current_state,
                    current_state.wrapping_add(1),
                    Acquire,
                    Relaxed,
                ) {
                    Ok(_) => return,
                    Err(actual) => {
                        current_state = actual;
                        core::hint::spin_loop();
                    }
                }
            } else {
                match state_atomic.compare_exchange_weak(
                    current_state,
                    current_state.wrapping_add(0x100),
                    Acquire,
                    Relaxed,
                ) {
                    Ok(_) => {
                        rwlock_sem_acquire(lock.add(0x08), base);
                        current_state = state_atomic.load(Relaxed);
                    }
                    Err(actual) => {
                        current_state = actual;
                        core::hint::spin_loop();
                    }
                }
            }
        }
    }
}

pub extern "win64" fn recomp_rwlock_acquire_write(lock: *mut u8) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x00fd6e0`.
    unsafe {
        let thread_id = rwlock_thread_id(base);
        if (lock.add(0x18) as *const u64).read() == thread_id {
            let depth = lock.add(0x20);
            depth.write(depth.read().wrapping_add(1));
            return;
        }
        let state_atomic = &*(lock as *const AtomicU32);
        let mut current_state = state_atomic.load(Relaxed);
        loop {
            if (current_state & 0x0100_00ff) == 0 {
                match state_atomic.compare_exchange_weak(
                    current_state,
                    current_state | 0x0100_0000,
                    Acquire,
                    Relaxed,
                ) {
                    Ok(_) => {
                        lock.add(0x20).write(1);
                        (lock.add(0x18) as *mut u64).write(thread_id);
                        return;
                    }
                    Err(actual) => {
                        current_state = actual;
                        core::hint::spin_loop();
                    }
                }
            } else {
                match state_atomic.compare_exchange_weak(
                    current_state,
                    current_state.wrapping_add(0x1_0000),
                    Acquire,
                    Relaxed,
                ) {
                    Ok(_) => {
                        rwlock_sem_acquire(lock.add(0x10), base);
                        current_state = state_atomic.load(Relaxed);
                    }
                    Err(actual) => {
                        current_state = actual;
                        core::hint::spin_loop();
                    }
                }
            }
        }
    }
}

pub extern "win64" fn recomp_rwlock_unlock_read(lock: *mut u8) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x02c59f0`.
    unsafe {
        let holder = (lock.add(0x18) as *const u64).read();
        if rwlock_thread_id(base) == holder {
            return;
        }
        let state_atomic = &*(lock as *const AtomicU32);
        let current = state_atomic.fetch_sub(1, Release).wrapping_sub(1);
        if (current & 0xff) != 0 {
            return;
        }
        rwlock_wake_waiters(lock, state_atomic, current, base);
    }
}

pub extern "win64" fn recomp_rwlock_unlock_write(lock: *mut u8) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x0465670`.
    unsafe {
        let state_atomic = &*(lock as *const AtomicU32);
        let previous = state_atomic.fetch_and(0xfeff_ffff, Release);
        rwlock_wake_waiters(lock, state_atomic, previous & 0xfeff_ffff, base);
    }
}

// ---------------------------------------------------------------------------
// 8. `D3D12_WaitGfxFlushSyncSignal` (`+0x0037a50`, 808 xrefs).

type FlushWaitObjFn = unsafe extern "win64" fn(*mut u8, u32);

pub extern "win64" fn recomp_wait_gfx_flush_sync(
    sync_pointer: *mut u32,
    chosen_mode: u8,
    flag: u8,
) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x0037a50`.
    unsafe {
        let tls = current_title_tls_block();
        let thread_index = tls.add(TLS_GFX_THREAD_IDX_OFFSET).read() as usize;
        let signal_bit = ((thread_index as u32) << 28).wrapping_add(0x1000_0000);
        let data_word = &*(sync_pointer as *const AtomicU32);
        let mut current = data_word.load(Relaxed);
        if chosen_mode != 0 {
            let target = (current >> 8) & 0xff;
            let bit_mask = (u32::from(flag) << 25) | 0xff;
            loop {
                if target < (current & bit_mask) {
                    return;
                }
                match data_word.compare_exchange_weak(
                    current,
                    current | signal_bit,
                    AcqRel,
                    Relaxed,
                ) {
                    Ok(_) => break,
                    Err(actual) => {
                        current = actual;
                        core::hint::spin_loop();
                    }
                }
            }
        } else {
            loop {
                if (current & (1 << 25)) != 0 {
                    return;
                }
                match data_word.compare_exchange_weak(
                    current,
                    current | signal_bit,
                    AcqRel,
                    Relaxed,
                ) {
                    Ok(_) => break,
                    Err(actual) => {
                        current = actual;
                        core::hint::spin_loop();
                    }
                }
            }
        }
        let table = (base + GFX_FLUSH_EVENT_TABLE_RVA) as *const *mut u8;
        let event = table.add(thread_index).read();
        let wait_obj: FlushWaitObjFn = mem::transmute(base + GFX_FLUSH_WAIT_OBJ_RVA);
        wait_obj(event, 1);
    }
}

// ---------------------------------------------------------------------------
// Installation & introspection.

/// Replacement for `SYNC_ReleaseSharedRwLockDirect` (`+0x0323580`, 842 xrefs):
/// direct shared-reader RWLock release with `spin_loop()` backoff on waiter
/// wakeup CAS loops.
pub extern "win64" fn recomp_rwlock_release_shared_direct(rw: *mut u8) {
    // SAFETY: verified instruction-by-instruction against `+0x0323580`.
    unsafe {
        let state_atom = &*(rw as *const AtomicU32);
        let mut current = state_atom.fetch_sub(1, AcqRel).wrapping_sub(1);
        if (current & 0xff) != 0 {
            return;
        }
        let base = IMAGE_BASE.load(Relaxed);
        if (current & 0x00ff_0000) != 0 {
            while (current & 0x00ff_0000) != 0 {
                match state_atom.compare_exchange_weak(
                    current,
                    current.wrapping_sub(0x0001_0000),
                    AcqRel,
                    Relaxed,
                ) {
                    Ok(_) => {
                        rwlock_sem_release(rw.add(0x10), 1, base);
                        return;
                    }
                    Err(actual) => {
                        current = actual;
                        core::hint::spin_loop();
                    }
                }
            }
            return;
        }
        if (current & 0x0000_ff00) != 0 {
            let mut load_result = state_atom.load(Relaxed);
            loop {
                match state_atom.compare_exchange_weak(
                    load_result,
                    load_result & 0xffff_00ff,
                    AcqRel,
                    Relaxed,
                ) {
                    Ok(_) => break,
                    Err(actual) => {
                        load_result = actual;
                        core::hint::spin_loop();
                    }
                }
            }
            let n_readers = (load_result >> 8) & 0xff;
            if n_readers != 0 {
                rwlock_sem_release(rw.add(0x08), n_readers, base);
            }
        }
    }
}

/// Core logic of `CriticalSectionLockFast` (`+0x19ba0`): early-returns when
/// `[lock] == 0` (disabled token), otherwise performs inline TLS read + short
/// 16-round TTAS spin before falling back to `slow_wait`.
#[inline(always)]
unsafe fn critical_section_lock_fast_inner(
    lock: *mut u8,
    thread_id_slot: *mut u32,
    initial_thread_id: InitTlsTidFn,
    slow_wait: CritSectionWaitFn,
) {
    let state_atomic = unsafe { &*(lock as *const AtomicU64) };
    let mut current_state = state_atomic.load(Relaxed);
    if current_state == 0 {
        return;
    }

    let mut thread_id = unsafe { thread_id_slot.read() };
    if thread_id == u32::MAX {
        thread_id = unsafe { initial_thread_id() };
        unsafe { thread_id_slot.write(thread_id) };
    }

    if (current_state >> 32) as u32 == thread_id {
        let depth = unsafe { lock.add(0x10) as *mut u32 };
        unsafe { depth.write(depth.read().wrapping_add(1)) };
        return;
    }

    let desired = ((thread_id as u64) << 32) | 1;
    for _ in 0..16 {
        if current_state == UNLOCKED_STATE
            && state_atomic
                .compare_exchange_weak(UNLOCKED_STATE, desired, Acquire, Relaxed)
                .is_ok()
        {
            unsafe { (lock.add(0x10) as *mut u32).write(1) };
            return;
        }
        core::hint::spin_loop();
        current_state = state_atomic.load(Relaxed);
    }

    loop {
        if current_state == UNLOCKED_STATE {
            match state_atomic.compare_exchange(UNLOCKED_STATE, desired, Acquire, Relaxed) {
                Ok(_) => {
                    unsafe { (lock.add(0x10) as *mut u32).write(1) };
                    return;
                }
                Err(actual) => {
                    current_state = actual;
                    continue;
                }
            }
        }
        if unsafe { slow_wait(lock, thread_id, current_state) } != 0 {
            return;
        }
        current_state = state_atomic.load(Relaxed);
    }
}

pub extern "win64" fn recomp_critical_section_lock_fast(lock: *mut u8) {
    // SAFETY: globals and `title_tls_index` initialized once at install before any title thread runs.
    unsafe {
        let tls = current_title_tls_block();
        let thread_id_slot = tls.add(TLS_TID_OFFSET) as *mut u32;
        let initial_thread_id: InitTlsTidFn = mem::transmute(INIT_TLS_TID_ADDR.load(Relaxed));
        let slow_wait: CritSectionWaitFn = mem::transmute(CRIT_SECTION_WAIT_ADDR.load(Relaxed));
        critical_section_lock_fast_inner(lock, thread_id_slot, initial_thread_id, slow_wait);
    }
}

/// TTAS replacement for `+0x4f4b630`: tests `[node + 0xe0] == 3` and performs a
/// shared read of `[node + 0xf0] == 0` BEFORE issuing `LOCK CMPXCHG`, avoiding
/// cross-core L3 cache-line invalidation storms across recording workers.
///
/// Uses `AtomicPtr`/`AtomicU8` `Acquire` loads (NOT non-atomic `.read()`) so
/// LLVM cannot hoist the state check out of [`recomp_node_spin_lock`]'s loop.
#[inline(always)]
pub extern "win64" fn recomp_node_spin_try_lock(mgr: *mut u8, index: u32) -> u8 {
    // SAFETY: matches `+0x4f4b630` layout (`[mgr+0x40]` node table, `[mgr+0xb0]` refcount).
    unsafe {
        let table = (&*(mgr.add(0x40) as *const AtomicPtr<*mut u8>)).load(Acquire);
        let node = (&*(table.add(index as usize) as *const AtomicPtr<u8>)).load(Acquire);
        if (&*(node.add(0xe0) as *const AtomicU8)).load(Acquire) != 3 {
            return 0;
        }
        let lock_word = &*(node.add(0xf0) as *const AtomicU32);
        if lock_word.load(Relaxed) != 0 {
            return 0;
        }
        if lock_word.compare_exchange(0, 1, Acquire, Relaxed).is_err() {
            return 0;
        }
        let ref_word = &*(mgr.add(0xb0) as *const AtomicU32);
        let previous = ref_word.fetch_add(1, AcqRel);
        if previous.wrapping_sub(1) >= 0xffff_fffe {
            ref_word.fetch_sub(1, AcqRel);
            let _ = lock_word.compare_exchange(1, 0, Release, Relaxed);
            return 0;
        }
        1
    }
}

/// Inlined TTAS spinlock replacement for `+0x4f4b5f0`: eliminates both
/// out-of-line `call +0x4f4b630` and out-of-line `call +0x4f4b620` (`PAUSE; RET`)
/// inside every spin iteration.
pub extern "win64" fn recomp_node_spin_lock(mgr: *mut u8, index: u32) {
    while recomp_node_spin_try_lock(mgr, index) == 0 {
        core::hint::spin_loop();
    }
}

/// Initializes image-base globals used by cross-module callers (e.g. `lookup`,
/// `core_rt`, `stream_gc`) even when `VICTORY_RECOMP_SYNC=0`.
#[cfg(windows)]
pub(crate) fn init_base(base: usize) {
    IMAGE_BASE.store(base, Relaxed);
    INIT_TLS_TID_ADDR.store(base + INIT_TLS_TID_RVA, Relaxed);
    CRIT_SECTION_WAIT_ADDR.store(base + CRIT_SECTION_WAIT_RVA, Relaxed);
    STREAMING_MGR_SLOT.store(base + STREAMING_MGR_PTR_RVA, Relaxed);
}

// Priority pop inlines the dequeue at +0x4d9da60. Replacing the caller
// would bypass a host PAUSE hook even though the caller's own entry matches.
#[cfg(any(windows, test))]
unsafe fn stock_mpmc_pop(base: usize, size: usize) -> bool {
    const POP: usize = 0x4d9_da60;
    const ENTRY: &[u8] = &[0x8b, 0x41, 0x04, 0x41, 0x89, 0xc0, 0x89, 0xc2];
    if size < POP + ENTRY.len() {
        return false;
    }
    // SAFETY: the caller provides the mapped image, and the entry fits above.
    unsafe { std::slice::from_raw_parts((base + POP) as *const u8, ENTRY.len()) == ENTRY }
}

#[cfg(windows)]
pub(crate) unsafe fn apply(base: usize, size: usize, pool: &mut super::DetourPool) -> usize {
    init_base(base);

    let targets = [
        FunctionTarget {
            name: "vic_CriticalSectionLock",
            offset: CRIT_SECTION_LOCK_RVA,
            prologue: CRIT_SECTION_LOCK_PROLOGUE,
            replacement: recomp_critical_section_lock as *const () as usize,
        },
        FunctionTarget {
            name: "CriticalSectionLockFast",
            offset: CRIT_SECTION_LOCK_FAST_RVA,
            prologue: CRIT_SECTION_LOCK_FAST_PROLOGUE,
            replacement: recomp_critical_section_lock_fast as *const () as usize,
        },
        FunctionTarget {
            name: "NodeSpinLock",
            offset: NODE_SPIN_LOCK_RVA,
            prologue: NODE_SPIN_LOCK_PROLOGUE,
            replacement: recomp_node_spin_lock as *const () as usize,
        },
        FunctionTarget {
            name: "NodeSpinTryLock",
            offset: NODE_SPIN_TRY_LOCK_RVA,
            prologue: NODE_SPIN_TRY_LOCK_PROLOGUE,
            replacement: recomp_node_spin_try_lock as *const () as usize,
        },
        FunctionTarget {
            name: "SYNC_UnlockCriticalSection",
            offset: CRIT_SECTION_UNLOCK_RVA,
            prologue: CRIT_SECTION_UNLOCK_PROLOGUE,
            replacement: recomp_critical_section_unlock as *const () as usize,
        },
        FunctionTarget {
            name: "vic_MpmcPriorityPop",
            offset: MPMC_PRIORITY_POP_RVA,
            prologue: MPMC_PRIORITY_POP_PROLOGUE,
            replacement: recomp_mpmc_priority_pop as *const () as usize,
        },
        FunctionTarget {
            name: "SYNC_PushMpmcPriorityQueue",
            offset: MPMC_PRIORITY_PUSH_RVA,
            prologue: MPMC_PRIORITY_PUSH_PROLOGUE,
            replacement: recomp_mpmc_priority_push as *const () as usize,
        },
        FunctionTarget {
            name: "vic_MpmcDrainQueue",
            offset: MPMC_DRAIN_QUEUE_RVA,
            prologue: MPMC_DRAIN_QUEUE_PROLOGUE,
            replacement: recomp_mpmc_drain_queue as *const () as usize,
        },
        FunctionTarget {
            name: "vic_MarkStreamingBit",
            offset: MARK_STREAMING_BIT_RVA,
            prologue: MARK_STREAMING_BIT_PROLOGUE,
            replacement: recomp_mark_streaming_bit as *const () as usize,
        },
        FunctionTarget {
            name: "vic_MarkStreamingBitRaw",
            offset: MARK_STREAMING_RAW_RVA,
            prologue: MARK_STREAMING_RAW_PROLOGUE,
            replacement: recomp_mark_streaming_bit_raw as *const () as usize,
        },
        FunctionTarget {
            name: "SYNC_AcquireRwLockRead",
            offset: RWLOCK_ACQ_READ_RVA,
            prologue: RWLOCK_ACQ_READ_PROLOGUE,
            replacement: recomp_rwlock_acquire_read as *const () as usize,
        },
        FunctionTarget {
            name: "SYNC_AcquireRwLockWrite",
            offset: RWLOCK_ACQ_WRITE_RVA,
            prologue: RWLOCK_ACQ_WRITE_PROLOGUE,
            replacement: recomp_rwlock_acquire_write as *const () as usize,
        },
        FunctionTarget {
            name: "SYNC_UnlockRwLockRead",
            offset: RWLOCK_REL_READ_RVA,
            prologue: RWLOCK_REL_READ_PROLOGUE,
            replacement: recomp_rwlock_unlock_read as *const () as usize,
        },
        FunctionTarget {
            name: "SYNC_UnlockRwLockWrite",
            offset: RWLOCK_REL_WRITE_RVA,
            prologue: RWLOCK_REL_WRITE_PROLOGUE,
            replacement: recomp_rwlock_unlock_write as *const () as usize,
        },
        FunctionTarget {
            name: "SYNC_ReleaseSharedRwLockDirect",
            offset: RWLOCK_REL_SHARED_DIRECT_RVA,
            prologue: RWLOCK_REL_SHARED_DIRECT_PROLOGUE,
            replacement: recomp_rwlock_release_shared_direct as *const () as usize,
        },
        FunctionTarget {
            name: "D3D12_WaitGfxFlushSyncSignal",
            offset: WAIT_GFX_FLUSH_RVA,
            prologue: WAIT_GFX_FLUSH_PROLOGUE,
            replacement: recomp_wait_gfx_flush_sync as *const () as usize,
        },
    ];

    let mut replaced = 0usize;
    for t in &targets {
        // SAFETY: same mapped image as the detour below.
        if t.offset == MPMC_PRIORITY_POP_RVA && !unsafe { stock_mpmc_pop(base, size) } {
            tracing::info!("surgical recomp [sync]: preserving modified MPMC pop");
            continue;
        }
        let status = unsafe { super::install_detour(base, size, pool, t) };
        match status {
            RecompStatus::Done => {
                replaced += 1;
                tracing::info!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    "surgical recomp [sync]: replaced"
                );
            }
            RecompStatus::Differs => {
                tracing::warn!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    "surgical recomp [sync]: prologue differs, skipped"
                );
            }
            RecompStatus::Failed(why) => {
                tracing::warn!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    why,
                    "surgical recomp [sync]: detour install failed"
                );
            }
        }
    }
    let _ = &STATS;
    replaced
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_ranges_cover_every_sync_detour_once() {
        assert_eq!(TARGET_RANGES.len(), 16);
        let mut starts: Vec<usize> = TARGET_RANGES
            .iter()
            .map(|target_range| target_range.1)
            .collect();
        starts.sort_unstable();
        starts.dedup();
        assert_eq!(starts.len(), 16);
        assert!(
            TARGET_RANGES
                .iter()
                .all(|target_range| target_range.2 == target_range.1 + 5)
        );
        assert!(TARGET_RANGES.contains(&("vic_MarkStreamingBitRaw", 0x4d9_edf0, 0x4d9_edf5)));
    }

    #[test]
    fn indirect_lock_follows_the_title_entry() {
        unsafe extern "win64" fn host_lock(lock: *mut u8) {
            unsafe { lock.write(42) };
        }
        let base = host_lock as *const () as usize - CRIT_SECTION_LOCK_RVA;
        let mut marker = 0u8;
        // SAFETY: the synthetic entry points to host_lock and marker is writable.
        unsafe { title_critical_section_lock(base, &mut marker) };
        assert_eq!(marker, 42);
    }

    #[test]
    fn priority_pop_must_not_inline_a_hooked_dequeue() {
        const POP: usize = 0x4d9_da60;
        let mut picture = vec![0u8; POP + 8];
        picture[POP..].copy_from_slice(&[0x8b, 0x41, 0x04, 0x41, 0x89, 0xc0, 0x89, 0xc2]);
        // SAFETY: the synthetic image includes the full dequeue entry.
        unsafe {
            assert!(stock_mpmc_pop(picture.as_ptr() as usize, picture.len()));
            picture[POP] = 0xe9;
            assert!(!stock_mpmc_pop(picture.as_ptr() as usize, picture.len()));
            assert!(!stock_mpmc_pop(picture.as_ptr() as usize, POP));
        }
    }

    static INIT_CALLS: AtomicU32 = AtomicU32::new(0);
    static WAIT_CALLS: AtomicU32 = AtomicU32::new(0);

    unsafe extern "win64" fn fake_init_tid() -> u32 {
        INIT_CALLS.fetch_add(1, Relaxed);
        0x42
    }

    unsafe extern "win64" fn fake_slow_wait(lock: *mut u8, thread_id: u32, _state: u64) -> u8 {
        WAIT_CALLS.fetch_add(1, Relaxed);
        // Simulate acquiring the lock inside the OS wait helper.
        unsafe {
            (&*(lock as *const AtomicU64)).store(((thread_id as u64) << 32) | 1, Release);
            (lock.add(0x10) as *mut u32).write(1);
        }
        1
    }

    #[test]
    fn critical_section_lock_covers_lazy_tid_reentrant_ttas_and_slow_wait() {
        INIT_CALLS.store(0, Relaxed);
        WAIT_CALLS.store(0, Relaxed);

        let mut lock_words = [0u64; 5];
        let lock = lock_words.as_mut_ptr() as *mut u8;
        let mut thread_id_slot: u32 = u32::MAX;
        unsafe {
            (lock as *mut u64).write(UNLOCKED_STATE);
            (lock.add(0x1c) as *mut u32).write(4);

            // First acquire: initializes lazy TID and acquires via TTAS CAS.
            critical_section_lock_inner(lock, &mut thread_id_slot, fake_init_tid, fake_slow_wait);
            assert_eq!(thread_id_slot, 0x42);
            assert_eq!(INIT_CALLS.load(Relaxed), 1);
            assert_eq!(WAIT_CALLS.load(Relaxed), 0);
            assert_eq!((lock as *const u64).read(), (0x42u64 << 32) | 1);
            assert_eq!((lock.add(0x10) as *const u32).read(), 1);

            // Reentrant acquire: increments recursion depth without CAS or wait.
            critical_section_lock_inner(lock, &mut thread_id_slot, fake_init_tid, fake_slow_wait);
            assert_eq!((lock.add(0x10) as *const u32).read(), 2);
            assert_eq!(WAIT_CALLS.load(Relaxed), 0);

            // Held by another thread (TID 0x99): exhausts spin budget and calls slow_wait.
            (lock as *mut u64).write((0x99u64 << 32) | 1);
            (lock.add(0x10) as *mut u32).write(1);
            critical_section_lock_inner(lock, &mut thread_id_slot, fake_init_tid, fake_slow_wait);
            assert_eq!(WAIT_CALLS.load(Relaxed), 1);
            assert_eq!((lock as *const u64).read(), (0x42u64 << 32) | 1);
            assert_eq!((lock.add(0x10) as *const u32).read(), 1);
        }
    }

    #[test]
    fn mpmc_priority_pop_pops_highest_nonempty_priority_and_updates_seq() {
        let mut rings = vec![0u8; 2 * MPMC_RING_STRIDE];
        // Ring 0 has one ready item at slot 0: head=1, tail=0, seq[0]=1, val[0]=0x1234_5678.
        // Ring 1 is empty: head=5, tail=5.
        unsafe {
            let mut_pointer = rings.as_mut_ptr();
            (mut_pointer as *mut u32).write(1); // head
            (mut_pointer.add(0x04) as *mut u32).write(0); // tail
            (mut_pointer.add(0x08) as *mut u32).write(1); // seq[0] = tail + 1
            (mut_pointer.add(0x2008) as *mut usize).write(0x1234_5678);

            let r1 = rings.as_mut_ptr().add(MPMC_RING_STRIDE);
            (r1 as *mut u32).write(5);
            (r1.add(0x04) as *mut u32).write(5);

            let mut pool_words = [0u64; 4];
            let pool = pool_words.as_mut_ptr() as *mut u8;
            (pool.add(0x08) as *mut *mut u8).write(rings.as_mut_ptr());
            (pool.add(0x18) as *mut i32).write(1);

            let actual = recomp_mpmc_priority_pop(pool);
            assert_eq!(actual, 0x1234_5678);
            assert_eq!((mut_pointer.add(0x04) as *const u32).read(), 1);
            assert_eq!((mut_pointer.add(0x08) as *const u32).read(), MPMC_RING_CAP);

            // Second pop finds both rings empty.
            assert_eq!(recomp_mpmc_priority_pop(pool), 0);
        }
    }

    #[test]
    fn mark_streaming_bit_matches_magic_mod_503_and_sentinel() {
        let mut mgr = vec![0u8; 0x10_0000];
        let mut bitset = vec![0u32; 4096];
        let mut sentinel_buffer = vec![0u8; 0x10_5000];

        // Pick idx = 503 * 37 + 19 = 18630 -> q = 37, rem = 19, word = 1, bit = 5.
        let index: u32 = 503 * 37 + 19;
        unsafe {
            (mgr.as_mut_ptr().add(19 * 160 + 0x58) as *mut *mut u32).write(bitset.as_mut_ptr());
            (mgr.as_mut_ptr().add(0x7678) as *mut *mut u8).write(sentinel_buffer.as_mut_ptr());

            mark_streaming_bit_raw_inner(mgr.as_ptr(), index);
            assert_eq!(bitset[1], 1u32 << 5);

            // Calling again hits the read-only fast path and keeps bit set.
            mark_streaming_bit_raw_inner(mgr.as_ptr(), index);
            assert_eq!(bitset[1], 1u32 << 5);

            // Sentinel id 0x0fff_ffff sets bit 0x4000 at [base + 0x104948].
            mark_streaming_bit_raw_inner(mgr.as_ptr(), 0xffff_ffff);
            assert_eq!(
                (sentinel_buffer.as_ptr().add(0x10_4948) as *const u32).read(),
                0x4000
            );
        }
    }

    static DRAINED: AtomicU32 = AtomicU32::new(0);
    unsafe extern "win64" fn count_drained(_item: *mut u8) {
        DRAINED.fetch_add(1, Relaxed);
    }

    #[test]
    fn mpmc_drain_queue_drains_items_and_filters_state_1_to_3() {
        DRAINED.store(0, Relaxed);
        let mut item0 = vec![0u8; 0x200];
        let mut item1 = vec![0u8; 0x200];
        item0[0x1c6] = 2; // within 1..=3 -> calls handler
        item1[0x1c6] = 0; // outside 1..=3 -> skipped

        let mut seqs = [1u32, 2u32, 0u32, 0u32];
        let values = [
            item0.as_mut_ptr(),
            item1.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ];
        let mut q_words = [0u64; 10];
        let q = q_words.as_mut_ptr() as *mut u8;
        unsafe {
            (q.add(0x28) as *mut u32).write(4); // cap
            (q.add(0x2c) as *mut u32).write(0); // tail
            (q.add(0x30) as *mut u32).write(2); // head
            (q.add(0x38) as *mut *mut u32).write(seqs.as_mut_ptr());
            (q.add(0x40) as *mut *const *mut u8).write(values.as_ptr());

            mpmc_drain_queue_inner(q, count_drained);

            assert_eq!(*q.add(0x11), 1);
            assert_eq!((q.add(0x2c) as *const u32).read(), 2);
            assert_eq!(seqs[0], 4);
            assert_eq!(seqs[1], 5);
            assert_eq!(DRAINED.load(Relaxed), 1);
        }
    }
}
