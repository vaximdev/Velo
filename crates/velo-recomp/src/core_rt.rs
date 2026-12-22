//! Clean-room Rust surgical recompilation of the guest engine's hottest core runtime
//! helpers (target title 1.0.2.1):
//!
//! - `Title_SetTlsBitsetPlaneFlags` (`+0x12ec180`, 3,423 xrefs): collapses 4
//!   nested calls + duplicated `Title_GetArrayElementPtr` into 1 leaf.
//! - `Title_PushAndCopyFivePlaneBitset` (`+0x1c86590`, 2,075 xrefs): collapses
//!   5 redundant array lookups + `VZEROUPPER` calls into 1 lookup + 5 384B copies.
//! - `Title_ClearFivePlaneBitsetArray` (`+0x1c864b0`, 1,299 xrefs): collapses
//!   5 array lookups + 5 `memset(0x180)` calls into 1 `write_bytes(0x780)`.
//! - `Title_SetTlsSecondaryBitsetFlags` (`+0x12ec470`, 865 xrefs): inlines
//!   `tls[+0x128]` load + 6 bitmask updates directly.
//! - `Title_CopyCStringBounded` (`+0x4dac8f0`, 506 xrefs): hoists `*src_ptr`
//!   load and null check outside the per-byte copy loop.
//! - `PED_FindActiveTaskInTree` (`+0x4f3ea40`, 1,633 xrefs) &
//!   `AI_SearchTaskTreeDfsByType` (`+0x4f3eaa0`): inlines active-task bitset
//!   check + fast zero-stack linear chain DFS.
//! - `ANIM_CheckClipStateActiveDispatch` (`+0x4f97ea0`, 860 xrefs) &
//!   `ANIM_CheckClipStateActiveBase` (`+0x4f97ff0`, 638 xrefs): devirtualizes
//!   base clip checks and eliminates duplicate `vtable[+0x28]`/`[+0x20]` call.
//! - `Title_UnlinkPoolListNode` (`+0x50cb0e0`, 3,633 xrefs) &
//!   `Title_AddWeakRefNodeToObject` (`+0x50caf90`, 838 xrefs): eliminates 64-bit
//!   hardware `DIV` (`(idx * stride) / stride == idx`), uses the title's lock
//!   entry, and adds `spin_loop()` on ABA CAS loops.

use super::sync;
use std::mem;
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::atomic::{
    AtomicU8, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Relaxed},
};

use super::{FunctionTarget, RecompStatus};

pub const SET_TLS_BITSET_PLANE_FLAGS_RVA: usize = 0x12e_c180;
pub const PUSH_AND_COPY_FIVE_PLANE_BITSET_RVA: usize = 0x1c8_6590;
pub const CLEAR_FIVE_PLANE_BITSET_ARRAY_RVA: usize = 0x1c8_64b0;
pub const SET_TLS_SECONDARY_BITSET_FLAGS_RVA: usize = 0x12e_c470;
pub const COPY_CSTRING_BOUNDED_RVA: usize = 0x4da_c8f0;
pub const PED_FIND_ACTIVE_TASK_IN_TREE_RVA: usize = 0x4f3_ea40;
pub const AI_SEARCH_TASK_TREE_DFS_RVA: usize = 0x4f3_eaa0;
pub const ANIM_CHECK_CLIP_ACTIVE_DISPATCH_RVA: usize = 0x4f9_7ea0;
pub const ANIM_CHECK_CLIP_ACTIVE_BASE_RVA: usize = 0x4f9_7ff0;
pub const UNLINK_POOL_LIST_NODE_RVA: usize = 0x50c_b0e0;
pub const ADD_WEAK_REF_NODE_TO_OBJECT_RVA: usize = 0x50c_af90;

const TLS_BITSET_CTX_OFFSET: usize = 0x128;
const PLANE_GUARD_MASKS_RVA: usize = 0x764_a8c0;
const PUSH_BITSET_FRAME_RVA: usize = 0x258_d750;
const ENGINE_ALLOC_RVA: usize = 0x4d9_c140;
const ENGINE_FREE_RVA: usize = 0x4d9_c130;
const ACTIVE_TASK_BANK_RVA: usize = 0x7c3_4258;
const ACTIVE_TASK_BITSET_RVA: usize = 0xa95_5010;
const ANIM_CLIP_ID_CHECK_RVA: usize = 0x4f9_82e0;
const ANIM_DEFAULT_END_TIME_FN_RVA: usize = 0x5ea_6300;
const ANIM_GET_FIELD_FC_FN_RVA: usize = 0x522_fbd0;
const ANIM_GET_ZERO_FN_RVA: usize = 0x4e5_9bb0;
const ANIM_GET_ONE_FN_RVA: usize = 0x093_cd00;
const WEAK_REF_CS_RVA: usize = 0xabb_f350;
const WEAK_REF_POOL_PTR_RVA: usize = 0xabb_f370;
const POOL_PIN_PAGES_RVA: usize = 0x004_c030;
const POOL_UNPIN_PAGES_RVA: usize = 0x018_9080;

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

pub(crate) const SET_TLS_BITSET_PLANE_FLAGS_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x44, 0x89, 0xc3, 0x89,
];

pub(crate) const PUSH_AND_COPY_FIVE_PLANE_BITSET_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x58,
];

pub(crate) const CLEAR_FIVE_PLANE_BITSET_ARRAY_PROLOGUE: &[u8] = &[
    0x56, 0x48, 0x83, 0xec, 0x20, 0xe8, 0x36, 0x5d, 0x66, 0xff, 0x48, 0x89, 0xc6, 0x48, 0x8b, 0x80,
];

pub(crate) const SET_TLS_SECONDARY_BITSET_FLAGS_PROLOGUE: &[u8] = &[
    0x56, 0x48, 0x83, 0xec, 0x20, 0x89, 0xce, 0xe8, 0x94, 0xfd, 0xff, 0xff, 0x48, 0x89, 0xc1, 0x89,
];

pub(crate) const COPY_CSTRING_BOUNDED_PROLOGUE: &[u8] = &[
    0x48, 0x89, 0xc8, 0x49, 0xff, 0xc8, 0x74, 0x2f, 0x45, 0x31, 0xc9, 0x48, 0x89, 0xc1, 0x66, 0x90,
];

pub(crate) const PED_FIND_ACTIVE_TASK_IN_TREE_PROLOGUE: &[u8] = &[
    0x44, 0x8b, 0x41, 0x10, 0x41, 0x83, 0xf8, 0xff, 0x0f, 0x85, 0x12, 0x00, 0x00, 0x00, 0x31, 0xc0,
];

pub(crate) const AI_SEARCH_TASK_TREE_DFS_PROLOGUE: &[u8] = &[
    0x48, 0x81, 0xec, 0x08, 0x01, 0x00, 0x00, 0x48, 0x89, 0xd0, 0x8b, 0x92, 0xd0, 0x00, 0x00, 0x00,
];

pub(crate) const ANIM_CHECK_CLIP_ACTIVE_DISPATCH_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x20, 0x48, 0x8b, 0x01,
];

pub(crate) const ANIM_CHECK_CLIP_ACTIVE_BASE_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x20, 0xf6, 0x41, 0x1c,
];

pub(crate) const UNLINK_POOL_LIST_NODE_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28,
];

pub(crate) const ADD_WEAK_REF_NODE_TO_OBJECT_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce, 0x48, 0x8d, 0x0d, 0xaf, 0x43, 0xaf,
];

// ---------------------------------------------------------------------------
// 1. Five-plane TLS bitset helpers (`+0x12ec180`, `+0x1c86590`, `+0x1c864b0`, `+0x12ec470`).

#[inline(always)]
unsafe fn tls_bitset_ctx() -> *mut u8 {
    // SAFETY: verified against `Title_GetTlsBitsetStackContext` (`+0x12ec210`).
    unsafe {
        let tls = sync::current_title_tls_block();
        (tls.add(TLS_BITSET_CTX_OFFSET) as *const *mut u8).read()
    }
}

#[inline(always)]
unsafe fn top_bitset_frame(context: *mut u8) -> *mut u8 {
    // SAFETY: verified against `Title_GetTopBitsetStackFrame` (`+0x12ec1f0`).
    unsafe {
        let total = (context.add(0x3c) as *const u32).read().wrapping_sub(1);
        let arr = (context.add(0x40) as *const *const *mut u8).read();
        arr.add(total as usize).read()
    }
}

#[inline(always)]
unsafe fn frame_bitset_element(frame: *mut u8) -> *mut u8 {
    // SAFETY: verified against `Title_GetArrayElementPtr` (`+0x4f2e340`).
    unsafe {
        let outer = (frame.add(0x80) as *const *const u8).read();
        let index = (frame.add(0x88) as *const u32).read();
        let table = (outer.add(0x20) as *const *const *mut u8).read();
        table.add(index as usize).read()
    }
}

#[inline(always)]
unsafe fn update_five_plane_bitset_mask(
    element: *mut u8,
    bit_index: i16,
    flag_a: u8,
    flag_b: u8,
    plane_mask: u64,
    guards: *const u64,
) {
    let bit = i32::from(bit_index) as u32;
    let word_off = ((bit >> 6) as usize) * 8;
    let set_mask = 1u64 << (bit & 63);
    let clr_mask = !set_mask;
    let mask_a = u64::from(flag_a).wrapping_sub(1) & set_mask;
    let mask_b = u64::from(flag_b).wrapping_sub(1) & set_mask;

    // SAFETY: verified instruction-by-instruction against `+0x12ec230`.
    unsafe {
        for index in 0..5usize {
            let request = guards.add(index).read();
            if (!plane_mask & request) == 0 {
                let base_word = element.add(index * 0x180 + word_off);
                let w0 = base_word as *mut u64;
                let w1 = base_word.add(0x40) as *mut u64;
                let w2 = base_word.add(0x80) as *mut u64;
                let w3 = base_word.add(0xc0) as *mut u64;
                let w4 = base_word.add(0x100) as *mut u64;
                let w5 = base_word.add(0x140) as *mut u64;

                w0.write(w0.read() | set_mask);
                w1.write((w1.read() & clr_mask) | mask_a);
                w2.write(w2.read() | set_mask);
                w3.write((w3.read() & clr_mask) | mask_b);
                w4.write(w4.read() & clr_mask);
                w5.write(w5.read() & clr_mask);
            }
        }
    }
}

/// Replacement for `Title_SetTlsBitsetPlaneFlags` (`+0x12ec180`, 3,423 xrefs).
pub extern "win64" fn recomp_set_tls_bitset_plane_flags(bit_index: i16, flag_a: u8, flag_b: u8) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x12ec180` + `+0x12ec1f0` + `+0x12ec210` + `+0x4f2e340` + `+0x12ec230`.
    unsafe {
        let context = tls_bitset_ctx();
        let frame = top_bitset_frame(context);
        let element = frame_bitset_element(frame);
        let plane_mask = (element.add(0xf20) as *const u64).read();
        let guards = (base + PLANE_GUARD_MASKS_RVA) as *const u64;
        update_five_plane_bitset_mask(element, bit_index, flag_a, flag_b, plane_mask, guards);
    }
}

type PushBitsetFrameFn = unsafe extern "win64" fn(*mut u8, *const [u8; 32], u32) -> *mut u8;
type EngineAllocFn = unsafe extern "win64" fn(u32, u32) -> *mut usize;
type EngineFreeFn = unsafe extern "win64" fn(*mut usize);

/// Replacement for `Title_PushAndCopyFivePlaneBitset` (`+0x1c86590`, 2,075 xrefs).
pub extern "win64" fn recomp_push_and_copy_five_plane_bitset(
    descriptor: *const [u8; 32],
    arg2: u32,
    extra_item: usize,
) -> *mut u8 {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified instruction-by-instruction against `+0x1c86590`.
    unsafe {
        let context = tls_bitset_ctx();
        let local_descriptor = descriptor.read();
        let push_frame: PushBitsetFrameFn = mem::transmute(base + PUSH_BITSET_FRAME_RVA);
        let new_frame = push_frame(context, &local_descriptor, arg2);

        if extra_item != 0 {
            let top = top_bitset_frame(context);
            let element = frame_bitset_element(top);
            let length_pointer = element.add(0xf08) as *mut u16;
            let cap_pointer = element.add(0xf0a) as *mut u16;
            let buffer_pointer = element.add(0xf00) as *mut *mut usize;
            let mut length = length_pointer.read();
            let limit = cap_pointer.read();
            let mut buffer = buffer_pointer.read();
            if length == limit {
                let allocation_fn: EngineAllocFn = mem::transmute(base + ENGINE_ALLOC_RVA);
                let new_buffer = allocation_fn(8, u32::from(length) * 8 + 0x20);
                if length != 0 {
                    ptr::copy_nonoverlapping(buffer, new_buffer, usize::from(length));
                }
                if !buffer.is_null() {
                    let free_fn: EngineFreeFn = mem::transmute(base + ENGINE_FREE_RVA);
                    free_fn(buffer);
                }
                cap_pointer.write(length.wrapping_add(4));
                buffer_pointer.write(new_buffer);
                buffer = new_buffer;
                length = length_pointer.read();
            }
            length_pointer.write(length.wrapping_add(1));
            buffer.add(usize::from(length)).write(extra_item);
            top.add(0xf6).write(1);
        }

        (new_frame.add(0xd8) as *mut u32).write((context.add(0x120) as *const u32).read());
        let target = frame_bitset_element(new_frame);
        let source = context.add(0x128);
        for index in 0..5usize {
            ptr::copy_nonoverlapping(source, target.add(index * 0x180), 0x180);
        }
        (context.add(0x478) as *mut u16).write(0);
        new_frame
    }
}

/// Replacement for `Title_ClearFivePlaneBitsetArray` (`+0x1c864b0`, 1,299 xrefs).
pub extern "win64" fn recomp_clear_five_plane_bitset_array() {
    // SAFETY: verified against `+0x1c864b0` (5 contiguous 0x180-byte planes = 0x780 bytes).
    unsafe {
        let context = tls_bitset_ctx();
        let frame = top_bitset_frame(context);
        let element = frame_bitset_element(frame);
        ptr::write_bytes(element, 0, 0x780);
    }
}

/// Replacement for `Title_SetTlsSecondaryBitsetFlags` (`+0x12ec470`, 865 xrefs).
pub extern "win64" fn recomp_set_tls_secondary_bitset_flags(bit_index: u16) {
    // SAFETY: verified instruction-by-instruction against `+0x12ec470` + `+0x12ec490`.
    unsafe {
        let context = tls_bitset_ctx();
        let bit = u32::from(bit_index);
        let word_off = ((bit >> 6) as usize) * 8;
        let set_mask = 1u64 << (bit & 63);
        let clr_mask = !set_mask;

        let p0 = context.add(0x2b8 + word_off) as *mut u64;
        let p1 = context.add(0x2f8 + word_off) as *mut u64;
        let p2 = context.add(0x338 + word_off) as *mut u64;
        let p3 = context.add(0x378 + word_off) as *mut u64;
        let p4 = context.add(0x3b8 + word_off) as *mut u64;
        let p5 = context.add(0x3f8 + word_off) as *mut u64;

        p0.write(p0.read() | set_mask);
        p1.write(p1.read() & clr_mask);
        p2.write(p2.read() | set_mask);
        p3.write(p3.read() | set_mask);
        p4.write(p4.read() & clr_mask);
        p5.write(p5.read() & clr_mask);
    }
}

// ---------------------------------------------------------------------------
// 2. Bounded C-string copy (`+0x4dac8f0`).

/// Replacement for `Title_CopyCStringBounded` (`+0x4dac8f0`, 506 xrefs):
/// hoists `*src_ptr` dereference and null check outside the byte copy loop.
pub extern "win64" fn recomp_copy_cstring_bounded(
    target: *mut u8,
    source_pointer: *const *const u8,
    limit: usize,
) -> *mut u8 {
    let maximum_copy = limit.wrapping_sub(1);
    // SAFETY: verified instruction-by-instruction against `+0x4dac8f0`.
    unsafe {
        if maximum_copy == 0 {
            target.write(0);
            return target;
        }
        let source = source_pointer.read();
        if source.is_null() {
            target.write(0);
            return target;
        }
        let mut i = 0usize;
        while i < maximum_copy {
            let add_result = source.add(i).read();
            if add_result == 0 {
                break;
            }
            target.add(i).write(add_result);
            i += 1;
        }
        target.add(i).write(0);
        target
    }
}

// ---------------------------------------------------------------------------
// 3. Ped task tree lookup & DFS (`+0x4f3ea40`, `+0x4f3eaa0`).

/// Replacement for `AI_SearchTaskTreeDfsByType` (`+0x4f3eaa0`): fast zero-stack
/// linear chain traversal for single-child chains (~95% of task trees) with
/// uninitialized LIFO stack fallback for multi-child branches.
pub extern "win64" fn recomp_ai_search_task_tree_dfs(task_type: i32, root: *mut u8) -> *mut u8 {
    let mut stack = [MaybeUninit::<*mut u8>::uninit(); 64];
    let mut sp = 0usize;
    let mut current = root;
    // SAFETY: verified instruction-by-instruction against `+0x4f3eaa0`.
    unsafe {
        loop {
            let raw_value = (current.add(0xd0) as *const i32).read();
            let node_type = raw_value.wrapping_shl(21) >> 21;
            if node_type == task_type {
                return current;
            }
            let total = (current.add(0x68) as *const i32).read();
            if total > 0 {
                let children = current.add(0x20) as *const *mut u8;
                // Push children in reverse order `[count - 1 ..= 0]` so `children[0]`
                // is visited first (matching original pre-order DFS), keeping the
                // next child in `cur` directly to avoid stack spills on linear chains.
                let mut next_current: *mut u8 = ptr::null_mut();
                let mut i = (total as usize) - 1;
                loop {
                    let child = children.add(i).read();
                    if !child.is_null() {
                        if !next_current.is_null() {
                            stack[sp].write(next_current);
                            sp += 1;
                        }
                        next_current = child;
                    }
                    if i == 0 {
                        break;
                    }
                    i -= 1;
                }
                if !next_current.is_null() {
                    current = next_current;
                    continue;
                }
            }
            if sp == 0 {
                return ptr::null_mut();
            }
            sp -= 1;
            current = stack[sp].assume_init();
        }
    }
}

/// Replacement for `PED_FindActiveTaskInTree` (`+0x4f3ea40`, 1,633 xrefs).
pub extern "win64" fn recomp_ped_find_active_task_in_tree(
    tree: *const u8,
    task_type: i32,
) -> *mut u8 {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified instruction-by-instruction against `+0x4f3ea40` + `+0x4f3ea60`.
    unsafe {
        let slot_index = (tree.add(0x10) as *const i32).read();
        if slot_index == -1 {
            return ptr::null_mut();
        }
        let bank = ((base + ACTIVE_TASK_BANK_RVA) as *const u32).read() as usize;
        let bitset = (base + ACTIVE_TASK_BITSET_RVA + (bank << 7)) as *const u64;
        let t = task_type as u32;
        let data_word = bitset.add((t >> 6) as usize).read();
        if (data_word & (1u64 << (t & 63))) == 0 {
            return ptr::null_mut();
        }
        let root = (tree.add(0x20) as *const *mut u8)
            .add(slot_index as u32 as usize)
            .read();
        if root.is_null() {
            return ptr::null_mut();
        }
        recomp_ai_search_task_tree_dfs(task_type, root)
    }
}

// ---------------------------------------------------------------------------
// 4. Animation clip active-state checks (`+0x4f97ea0`, `+0x4f97ff0`).

type AnimClipBoolMethodFn = unsafe extern "win64" fn(*const u8) -> u8;
type AnimClipFloatMethodFn = unsafe extern "win64" fn(*const u8) -> f32;
type AnimClipIdCheckFn = unsafe extern "win64" fn(u32) -> u8;

#[inline(always)]
unsafe fn anim_check_clip_state_active_base_inner(current: *const u8, base: usize) -> u8 {
    // SAFETY: verified instruction-by-instruction against `+0x4f97ff0`.
    unsafe {
        if (current.add(0x1c).read() & 0x1f) != 0 {
            return 1;
        }
        if (current.add(0x28).read() & 0x10) == 0 {
            let vt = (current as *const *const usize).read();
            let f_c0: AnimClipBoolMethodFn = mem::transmute(vt.add(0xc0 / 8).read());
            if f_c0(current) != 0 {
                return 0;
            }
            let vt2 = (current as *const *const usize).read();
            let f_c8: AnimClipBoolMethodFn = mem::transmute(vt2.add(0xc8 / 8).read());
            if f_c8(current) != 0 {
                return 0;
            }
        }
        let id_check: AnimClipIdCheckFn = mem::transmute(base + ANIM_CLIP_ID_CHECK_RVA);
        if id_check((current.add(0x30) as *const u32).read()) != 0 {
            return 0;
        }
        if (current.add(0x20).read() & 1) != 0 {
            return u8::from((current.add(0x1c).read() & 0x1f) != 0);
        }

        let vt = (current as *const *const usize).read();
        let v28 = vt.add(0x28 / 8).read();
        let end_time = if v28 == base + ANIM_DEFAULT_END_TIME_FN_RVA {
            let v20 = vt.add(0x20 / 8).read();
            let raw_end = if v20 == base + ANIM_GET_FIELD_FC_FN_RVA {
                (current.add(0xfc) as *const f32).read()
            } else if v20 == base + ANIM_GET_ZERO_FN_RVA {
                0.0f32
            } else if v20 == base + ANIM_GET_ONE_FN_RVA {
                1.0f32
            } else {
                let f20: AnimClipFloatMethodFn = mem::transmute(v20);
                f20(current)
            };
            raw_end + (current.add(0x2c) as *const f32).read()
        } else {
            let f28: AnimClipFloatMethodFn = mem::transmute(v28);
            f28(current)
        };

        let current_time = (current.add(0x14) as *const f32).read();
        if current_time > end_time {
            return 1;
        }
        let rate = (current.add(0x18) as *const f32).read();
        if rate >= 0.0 && current_time >= end_time {
            return 1;
        }
        u8::from((current.add(0x1c).read() & 0x1f) != 0)
    }
}

/// Replacement for `ANIM_CheckClipStateActiveDispatch` (`+0x4f97ea0`, 860 xrefs).
pub extern "win64" fn recomp_anim_check_clip_active_dispatch(current: *const u8) -> u8 {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x4f97ea0`.
    unsafe {
        let vt = (current as *const *const usize).read();
        let v40 = vt.add(0x40 / 8).read();
        if v40 != base + ANIM_CHECK_CLIP_ACTIVE_BASE_RVA {
            let override_fn: AnimClipBoolMethodFn = mem::transmute(v40);
            return override_fn(current);
        }
        anim_check_clip_state_active_base_inner(current, base)
    }
}

/// Replacement for `ANIM_CheckClipStateActiveBase` (`+0x4f97ff0`, 638 xrefs).
pub extern "win64" fn recomp_anim_check_clip_active_base(current: *const u8) -> u8 {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x4f97ff0`.
    unsafe { anim_check_clip_state_active_base_inner(current, base) }
}

// ---------------------------------------------------------------------------
// 5. Weak-ref intrusive pool list unlink & insert (`+0x50cb0e0`, `+0x50caf90`).

type PoolPageHookFn = unsafe extern "win64" fn(*mut u8, *mut u8);

#[inline(always)]
unsafe fn pool_slot_if_used(
    storage: *mut u8,
    stride: u32,
    bitmap: *const u8,
    index: u16,
) -> *mut u8 {
    let i = usize::from(index);
    // SAFETY: caller holds weak-ref pool critical section.
    unsafe {
        if (bitmap.add(i >> 3).read() & (1u8 << (i & 7))) != 0 {
            storage.add(i * (stride as usize))
        } else {
            ptr::null_mut()
        }
    }
}

/// Replacement for `Title_UnlinkPoolListNode` (`+0x50cb0e0`, 3,633 xrefs):
/// eliminates 64-bit hardware `DIV`, follows the title's lock entry, and
/// adds `spin_loop()` on the ABA freelist CAS.
pub extern "win64" fn recomp_unlink_pool_list_node(object: *mut u8, target: usize) {
    let base = IMAGE_BASE.load(Relaxed);
    let cs = (base + WEAK_REF_CS_RVA) as *mut u8;
    // SAFETY: verified instruction-by-instruction against `+0x50cb0e0`.
    unsafe {
        sync::title_critical_section_lock(base, cs);
        let mut index = (object.add(0x8) as *const u16).read();
        if index != 0xffff {
            let pool = ((base + WEAK_REF_POOL_PTR_RVA) as *const *mut u8).read();
            let storage = (pool as *const *mut u8).read();
            let stride = (pool.add(0x8) as *const u32).read();
            let bitmap = (pool.add(0x28) as *const *mut u8).read();
            loop {
                if index == 0xffff {
                    break;
                }
                let node = pool_slot_if_used(storage, stride, bitmap, index);
                let value = (node as *const usize).read();
                if value == target {
                    let previous = (node.add(0x8) as *const u16).read();
                    let following = (node.add(0xa) as *const u16).read();
                    if previous == 0xffff {
                        (object.add(0x8) as *mut u16).write(following);
                    } else {
                        let previous_node = pool_slot_if_used(storage, stride, bitmap, previous);
                        (previous_node.add(0xa) as *mut u16).write(following);
                    }
                    if following != 0xffff {
                        let next_node = pool_slot_if_used(storage, stride, bitmap, following);
                        (next_node.add(0x8) as *mut u16).write(previous);
                    }

                    // Clear used bit and return `idx` directly (eliminates 64-bit `DIV`).
                    let slot = u32::from(index);
                    let byte_atom = &*(bitmap.add((slot >> 3) as usize) as *const AtomicU8);
                    byte_atom.fetch_and(!(1u8 << (slot & 7)), AcqRel);
                    let active_atom = &*(pool.add(0x10) as *const AtomicU32);
                    active_atom.fetch_sub(1, AcqRel);

                    let free_atom = &*(pool.add(0x20) as *const AtomicU64);
                    let mut old = free_atom.load(Relaxed);
                    loop {
                        (node as *mut u32).write(old as u32);
                        let next_aba = (old & 0xffff_ffff_0000_0000)
                            .wrapping_add(0x0000_0001_0000_0000)
                            | u64::from(slot);
                        match free_atom.compare_exchange_weak(old, next_aba, AcqRel, Relaxed) {
                            Ok(_) => break,
                            Err(actual) => {
                                old = actual;
                                core::hint::spin_loop();
                            }
                        }
                    }

                    if (pool.add(0x18) as *const usize).read() != 0 {
                        let unpin: PoolPageHookFn = mem::transmute(base + POOL_UNPIN_PAGES_RVA);
                        unpin(pool, node);
                    }
                    break;
                }
                index = (node.add(0xa) as *const u16).read();
            }
        }
        sync::recomp_critical_section_unlock(cs);
    }
}

/// Replacement for `Title_AddWeakRefNodeToObject` (`+0x50caf90`, 838 xrefs):
/// eliminates 64-bit hardware `DIV`, follows the title's lock entry, and
/// adds `spin_loop()` on the ABA freelist CAS.
pub extern "win64" fn recomp_add_weak_ref_node_to_object(object: *mut u8, target: usize) -> u32 {
    let base = IMAGE_BASE.load(Relaxed);
    let cs = (base + WEAK_REF_CS_RVA) as *mut u8;
    // SAFETY: verified instruction-by-instruction against `+0x50caf90`.
    unsafe {
        sync::title_critical_section_lock(base, cs);
        let pool = ((base + WEAK_REF_POOL_PTR_RVA) as *const *mut u8).read();
        let free_atom = &*(pool.add(0x20) as *const AtomicU64);
        let mut previous = free_atom.load(Relaxed);
        let slot: u32 = loop {
            let head = previous as u32;
            if head == 0xffff_fffe {
                #[cfg(target_arch = "x86_64")]
                std::arch::asm!("int3", options(nostack, nomem));
                return 0;
            }
            let storage = (pool as *const *mut u8).read();
            let stride = (pool.add(0x8) as *const u32).read();
            let next_head = (storage.add((head as usize) * (stride as usize)) as *const u32).read();
            let next_aba = (previous & 0xffff_ffff_0000_0000) | u64::from(next_head);
            match free_atom.compare_exchange_weak(previous, next_aba, AcqRel, Relaxed) {
                Ok(_) => break head,
                Err(actual) => {
                    previous = actual;
                    core::hint::spin_loop();
                }
            }
        };

        let active_atom = &*(pool.add(0x10) as *const AtomicU32);
        active_atom.fetch_add(1, AcqRel);
        let bitmap = (pool.add(0x28) as *const *mut u8).read();
        let byte_atom = &*(bitmap.add((slot >> 3) as usize) as *const AtomicU8);
        byte_atom.fetch_or(1u8 << (slot & 7), AcqRel);

        let storage = (pool as *const *mut u8).read();
        if storage.is_null() {
            #[cfg(target_arch = "x86_64")]
            std::arch::asm!("int3", options(nostack, nomem));
            return 0;
        }
        let stride = (pool.add(0x8) as *const u32).read();
        let node = storage.add((slot as usize) * (stride as usize));
        if (pool.add(0x18) as *const usize).read() != 0 {
            let pin: PoolPageHookFn = mem::transmute(base + POOL_PIN_PAGES_RVA);
            pin(pool, node);
        }

        let old_head = (object.add(0x8) as *const u16).read();
        // Inline `FUN_1450cb0c0(node, target, old_head)`.
        (node as *mut usize).write(target);
        (node.add(0x8) as *mut u16).write(0xffff);
        (node.add(0xa) as *mut u16).write(old_head);

        if old_head != 0xffff {
            let head_node = pool_slot_if_used(storage, stride, bitmap, old_head);
            (head_node.add(0x8) as *mut u16).write(slot as u16);
        }
        (object.add(0x8) as *mut u16).write(slot as u16);

        sync::recomp_critical_section_unlock(cs);
        slot
    }
}

#[cfg(windows)]
pub(crate) unsafe fn apply(base: usize, size: usize, pool: &mut super::DetourPool) -> usize {
    IMAGE_BASE.store(base, Relaxed);

    let targets = [
        FunctionTarget {
            name: "Title_SetTlsBitsetPlaneFlags",
            offset: SET_TLS_BITSET_PLANE_FLAGS_RVA,
            prologue: SET_TLS_BITSET_PLANE_FLAGS_PROLOGUE,
            replacement: recomp_set_tls_bitset_plane_flags as *const () as usize,
        },
        FunctionTarget {
            name: "Title_PushAndCopyFivePlaneBitset",
            offset: PUSH_AND_COPY_FIVE_PLANE_BITSET_RVA,
            prologue: PUSH_AND_COPY_FIVE_PLANE_BITSET_PROLOGUE,
            replacement: recomp_push_and_copy_five_plane_bitset as *const () as usize,
        },
        FunctionTarget {
            name: "Title_ClearFivePlaneBitsetArray",
            offset: CLEAR_FIVE_PLANE_BITSET_ARRAY_RVA,
            prologue: CLEAR_FIVE_PLANE_BITSET_ARRAY_PROLOGUE,
            replacement: recomp_clear_five_plane_bitset_array as *const () as usize,
        },
        FunctionTarget {
            name: "Title_SetTlsSecondaryBitsetFlags",
            offset: SET_TLS_SECONDARY_BITSET_FLAGS_RVA,
            prologue: SET_TLS_SECONDARY_BITSET_FLAGS_PROLOGUE,
            replacement: recomp_set_tls_secondary_bitset_flags as *const () as usize,
        },
        FunctionTarget {
            name: "Title_CopyCStringBounded",
            offset: COPY_CSTRING_BOUNDED_RVA,
            prologue: COPY_CSTRING_BOUNDED_PROLOGUE,
            replacement: recomp_copy_cstring_bounded as *const () as usize,
        },
        FunctionTarget {
            name: "PED_FindActiveTaskInTree",
            offset: PED_FIND_ACTIVE_TASK_IN_TREE_RVA,
            prologue: PED_FIND_ACTIVE_TASK_IN_TREE_PROLOGUE,
            replacement: recomp_ped_find_active_task_in_tree as *const () as usize,
        },
        FunctionTarget {
            name: "AI_SearchTaskTreeDfsByType",
            offset: AI_SEARCH_TASK_TREE_DFS_RVA,
            prologue: AI_SEARCH_TASK_TREE_DFS_PROLOGUE,
            replacement: recomp_ai_search_task_tree_dfs as *const () as usize,
        },
        FunctionTarget {
            name: "ANIM_CheckClipStateActiveDispatch",
            offset: ANIM_CHECK_CLIP_ACTIVE_DISPATCH_RVA,
            prologue: ANIM_CHECK_CLIP_ACTIVE_DISPATCH_PROLOGUE,
            replacement: recomp_anim_check_clip_active_dispatch as *const () as usize,
        },
        FunctionTarget {
            name: "ANIM_CheckClipStateActiveBase",
            offset: ANIM_CHECK_CLIP_ACTIVE_BASE_RVA,
            prologue: ANIM_CHECK_CLIP_ACTIVE_BASE_PROLOGUE,
            replacement: recomp_anim_check_clip_active_base as *const () as usize,
        },
        FunctionTarget {
            name: "Title_UnlinkPoolListNode",
            offset: UNLINK_POOL_LIST_NODE_RVA,
            prologue: UNLINK_POOL_LIST_NODE_PROLOGUE,
            replacement: recomp_unlink_pool_list_node as *const () as usize,
        },
        FunctionTarget {
            name: "Title_AddWeakRefNodeToObject",
            offset: ADD_WEAK_REF_NODE_TO_OBJECT_RVA,
            prologue: ADD_WEAK_REF_NODE_TO_OBJECT_PROLOGUE,
            replacement: recomp_add_weak_ref_node_to_object as *const () as usize,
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
                    "surgical recomp [core_rt]: replaced"
                );
            }
            RecompStatus::Differs => {
                tracing::warn!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    "surgical recomp [core_rt]: prologue differs, skipped"
                );
            }
            RecompStatus::Failed(why) => {
                tracing::warn!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    why,
                    "surgical recomp [core_rt]: detour install failed"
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
    fn copy_cstring_bounded_handles_null_truncation_and_exact_fit() {
        let mut target = [0x55u8; 8];
        let source = b"abcdef\0";
        let pointer = source.as_ptr();
        let result = recomp_copy_cstring_bounded(target.as_mut_ptr(), &pointer, 5);
        assert_eq!(result, target.as_mut_ptr());
        assert_eq!(&target[..5], b"abcd\0");
        assert_eq!(target[5], 0x55);

        let null_pointer: *const u8 = std::ptr::null();
        recomp_copy_cstring_bounded(target.as_mut_ptr(), &null_pointer, 5);
        assert_eq!(target[0], 0);

        target[0] = 0x77;
        recomp_copy_cstring_bounded(target.as_mut_ptr(), &pointer, 1);
        assert_eq!(target[0], 0);
    }

    #[test]
    fn task_tree_dfs_traverses_linear_and_branching_trees_in_preorder() {
        let mut root = vec![0u8; 0x100];
        let mut c0 = vec![0u8; 0x100];
        let mut c1 = vec![0u8; 0x100];
        let mut gc0 = vec![0u8; 0x100];
        unsafe {
            // 11-bit signed task type stored in low 11 bits of `[node + 0xd0]`.
            (root.as_mut_ptr().add(0xd0) as *mut i32).write(10);
            (c0.as_mut_ptr().add(0xd0) as *mut i32).write(20);
            (c1.as_mut_ptr().add(0xd0) as *mut i32).write(30);
            // Negative 11-bit type (-5 = 0x7fb) with high garbage bits set.
            (gc0.as_mut_ptr().add(0xd0) as *mut i32).write((0x55 << 11) | 0x7fb);

            (root.as_mut_ptr().add(0x68) as *mut i32).write(2);
            (root.as_mut_ptr().add(0x20) as *mut *mut u8).write(c0.as_mut_ptr());
            (root.as_mut_ptr().add(0x28) as *mut *mut u8).write(c1.as_mut_ptr());

            (c0.as_mut_ptr().add(0x68) as *mut i32).write(1);
            (c0.as_mut_ptr().add(0x20) as *mut *mut u8).write(gc0.as_mut_ptr());
        }

        assert_eq!(
            recomp_ai_search_task_tree_dfs(10, root.as_mut_ptr()),
            root.as_mut_ptr()
        );
        assert_eq!(
            recomp_ai_search_task_tree_dfs(20, root.as_mut_ptr()),
            c0.as_mut_ptr()
        );
        assert_eq!(
            recomp_ai_search_task_tree_dfs(-5, root.as_mut_ptr()),
            gc0.as_mut_ptr()
        );
        assert_eq!(
            recomp_ai_search_task_tree_dfs(30, root.as_mut_ptr()),
            c1.as_mut_ptr()
        );
        assert_eq!(
            recomp_ai_search_task_tree_dfs(99, root.as_mut_ptr()),
            std::ptr::null_mut()
        );
    }

    #[test]
    fn five_plane_bitset_update_respects_plane_guards_and_flag_masks() {
        let mut element = vec![0u8; 0x780];
        let guards = [0b001u64, 0b010, 0b100, 0b011, 0b101];
        unsafe {
            // Plane mask enables planes 0, 1, 3 (bits 0 and 1 set).
            update_five_plane_bitset_mask(element.as_mut_ptr(), 67, 0, 1, 0b011, guards.as_ptr());
            let bit = 1u64 << 3;
            for index in 0..5usize {
                let w0 = (element.as_ptr().add(index * 0x180 + 8) as *const u64).read();
                let w1 = (element.as_ptr().add(index * 0x180 + 0x48) as *const u64).read();
                let w3 = (element.as_ptr().add(index * 0x180 + 0xc8) as *const u64).read();
                if index == 0 || index == 1 || index == 3 {
                    assert_eq!(w0, bit);
                    assert_eq!(w1, bit); // flag_a = 0 -> sets bit
                    assert_eq!(w3, 0); // flag_b = 1 -> clears bit
                } else {
                    assert_eq!(w0, 0);
                }
            }
        }
    }
}
