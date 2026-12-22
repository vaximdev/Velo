//! Clean-room Rust surgical recompilation of the guest engine's hot job-dependency ring
//! allocator and lock-free node enqueue (target title 1.0.2.1):
//!
//! - `JOB_AllocDependencySlotRing` (`+0x55ae4b0`): eliminates 32-bit hardware
//!   `DIV` inside the ring cursor `LOCK CMPXCHG` retry loop via branchless wrap
//!   and adds `spin_loop()` on contention.
//! - `JOB_EnqueueLockFreeNode16` (`+0x0054d50`, 833 xrefs): calls Rust
//!   `recomp_alloc_dependency_slot_ring` directly and adds `spin_loop()` backoff
//!   to the lock-free 16-bit tail append CAS loop.

use std::mem;
use std::sync::atomic::{
    AtomicU8, AtomicU16, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed},
};

use super::{FunctionTarget, RecompStatus};

pub const ALLOC_DEPENDENCY_SLOT_RING_RVA: usize = 0x55a_e4b0;
pub const ENQUEUE_LOCK_FREE_NODE16_RVA: usize = 0x005_4d50;

const DEP_RING_CAP_RVA: usize = 0x764_9c20;
const DEP_RING_SLOTS_RVA: usize = 0x764_9c28;
const DEP_RING_USED_RVA: usize = 0x764_9c30;
const DEP_RING_CURSOR_RVA: usize = 0x764_9c32;
const DEP_RING_FLUSH_RVA: usize = 0x0b8_39c0;

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

pub(crate) const ALLOC_DEPENDENCY_SLOT_RING_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x0f, 0xb7, 0x35, 0x62, 0xb7, 0x09, 0x02, 0x66, 0x8b,
];

pub(crate) const ENQUEUE_LOCK_FREE_NODE16_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce, 0x44, 0x89, 0xc1, 0x44, 0x89, 0xc3,
];

type DepRingFlushFn = unsafe extern "win64" fn() -> u8;

#[inline(always)]
fn advance_ring_cursor(cursor: &AtomicU16, limit: u32) -> u16 {
    let mut previous = cursor.load(Relaxed);
    loop {
        let next_u32 = u32::from(previous) + 1;
        let following = if next_u32 < limit {
            next_u32 as u16
        } else if next_u32 == limit {
            0u16
        } else {
            (next_u32 % limit) as u16
        };
        match cursor.compare_exchange_weak(previous, following, AcqRel, Relaxed) {
            Ok(_) => return following,
            Err(actual) => {
                previous = actual;
                core::hint::spin_loop();
            }
        }
    }
}

/// Replacement for `JOB_AllocDependencySlotRing` (`+0x55ae4b0`): replaces the
/// hardware `DIV` inside the cursor CAS loop with zero-DIV wrap and adds
/// `spin_loop()` on contention.
pub extern "win64" fn recomp_alloc_dependency_slot_ring(marker: u8) -> u16 {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified instruction-by-instruction against `+0x55ae4b0`.
    unsafe {
        let limit = u32::from(((base + DEP_RING_CAP_RVA) as *const u16).read());
        let cursor = &*((base + DEP_RING_CURSOR_RVA) as *const AtomicU16);
        let consumed = &*((base + DEP_RING_USED_RVA) as *const AtomicU16);
        let slots_pointer = (base + DEP_RING_SLOTS_RVA) as *const *mut u8;

        let index = advance_ring_cursor(cursor, limit);
        let slots = slots_pointer.read();
        let current_state = &*(slots.add(usize::from(index) * 6 + 4) as *const AtomicU8);
        if current_state
            .compare_exchange(0, marker, AcqRel, Relaxed)
            .is_ok()
        {
            consumed.fetch_add(1, AcqRel);
            let slots_now = slots_pointer.read();
            (slots_now.add(usize::from(index) * 6) as *mut u16).write(0xfffe);
            return index;
        }

        let flush_fn: DepRingFlushFn = mem::transmute(base + DEP_RING_FLUSH_RVA);
        let mut attempts = 1u32;
        loop {
            while u32::from(consumed.load(Acquire)) >= limit {
                let flushed = flush_fn();
                let u_now = u32::from(consumed.load(Acquire));
                if flushed != 0 && u_now >= limit {
                    #[cfg(target_arch = "x86_64")]
                    std::arch::asm!("int3", options(nostack, nomem));
                }
            }
            if attempts >= limit {
                #[cfg(target_arch = "x86_64")]
                std::arch::asm!("int3", options(nostack, nomem));
            }
            let next_index = advance_ring_cursor(cursor, limit);
            attempts += 1;
            let this_slots_pointer = slots_pointer.read();
            let st = &*(this_slots_pointer.add(usize::from(next_index) * 6 + 4) as *const AtomicU8);
            if st.compare_exchange(0, marker, AcqRel, Relaxed).is_ok() {
                consumed.fetch_add(1, AcqRel);
                let slots_now = slots_pointer.read();
                (slots_now.add(usize::from(next_index) * 6) as *mut u16).write(0xfffe);
                return next_index;
            }
        }
    }
}

/// Replacement for `JOB_EnqueueLockFreeNode16` (`+0x0054d50`, 833 xrefs):
/// calls Rust `recomp_alloc_dependency_slot_ring` directly and adds
/// `spin_loop()` backoff on the lock-free tail append CAS loop.
pub extern "win64" fn recomp_enqueue_lock_free_node16(queue: *mut u8, payload: u16, marker: u8) {
    let base = IMAGE_BASE.load(Relaxed);
    let index = recomp_alloc_dependency_slot_ring(marker);
    // SAFETY: verified instruction-by-instruction against `+0x0054d50`.
    unsafe {
        let slots_pointer = (base + DEP_RING_SLOTS_RVA) as *const *mut u8;
        let slots = slots_pointer.read();
        (slots.add(usize::from(index) * 6 + 2) as *mut u16).write(payload);

        let tail = &*(queue.add(0x186) as *const AtomicU16);
        loop {
            let current = tail.load(Acquire);
            if current == 0xffff {
                if tail
                    .compare_exchange_weak(0xffff, index, AcqRel, Relaxed)
                    .is_ok()
                {
                    let head = &*(queue.add(0x184) as *const AtomicU16);
                    head.swap(index, AcqRel);
                    break;
                }
            } else {
                let this_slots_pointer = slots_pointer.read();
                let previous_next =
                    &*(this_slots_pointer.add(usize::from(current) * 6) as *const AtomicU16);
                if previous_next
                    .compare_exchange_weak(0xfffe, index, AcqRel, Relaxed)
                    .is_ok()
                {
                    tail.swap(index, AcqRel);
                    break;
                }
            }
            core::hint::spin_loop();
        }

        if marker <= 7 && ((0xca_u32 >> marker) & 1) != 0 {
            let flag = &*(queue.add(0x188) as *const AtomicU8);
            flag.swap(1, AcqRel);
        }
    }
}

#[cfg(windows)]
pub(crate) unsafe fn apply(base: usize, size: usize, pool: &mut super::DetourPool) -> usize {
    IMAGE_BASE.store(base, Relaxed);

    let targets = [
        FunctionTarget {
            name: "JOB_AllocDependencySlotRing",
            offset: ALLOC_DEPENDENCY_SLOT_RING_RVA,
            prologue: ALLOC_DEPENDENCY_SLOT_RING_PROLOGUE,
            replacement: recomp_alloc_dependency_slot_ring as *const () as usize,
        },
        FunctionTarget {
            name: "JOB_EnqueueLockFreeNode16",
            offset: ENQUEUE_LOCK_FREE_NODE16_RVA,
            prologue: ENQUEUE_LOCK_FREE_NODE16_PROLOGUE,
            replacement: recomp_enqueue_lock_free_node16 as *const () as usize,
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
                    "surgical recomp [jobs]: replaced"
                );
            }
            RecompStatus::Differs => {
                tracing::warn!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    "surgical recomp [jobs]: prologue differs, skipped"
                );
            }
            RecompStatus::Failed(why) => {
                tracing::warn!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    why,
                    "surgical recomp [jobs]: detour install failed"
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
    fn advance_ring_cursor_matches_modulo_across_wraparound() {
        for limit in [1u32, 7, 16, 255, 1024, 4096] {
            let cursor = AtomicU16::new(0);
            for step in 1..=(limit * 2 + 3) {
                let actual = advance_ring_cursor(&cursor, limit);
                assert_eq!(u32::from(actual), step % limit, "cap={limit} step={step}");
            }
        }
    }
}
