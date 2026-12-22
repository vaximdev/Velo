//! Clean-room Rust surgical recompilation of hot render-thread descriptor &
//! material binding functions (target title 1.0.2.1):
//!
//! - `vic_BindShaderMaterialParams` (`+0x4da8bd0`, 568 B — #4 hottest self on
//!   render threads): inlines texture handle resolution (`+0x4ee12a0`), base
//!   offset subtraction (`+0x4da8e10`), 4-byte root-constant updates
//!   (`+0x4da1210` / `+0x4e89080`), dynamic CBV record emission
//!   (`+0x4da8e30` → `+0x4da8e40` → `+0x4da8e70`), and null-slot fast paths for
//!   `+0x4da8e20` (`+0x6b10`) and `+0x4d9dcb0` (`+0x4430`).
//! - `vic_ClearBoundDescriptorSlots` (`+0x4da9ec0`, 129 B — 908 self on render
//!   threads): scans the contiguous 18 KiB pointer array `0xdb40..0x12180`
//!   (2,248 pointers = 562 × 32-byte AVX2 vectors) with `_mm256_testz_si256`
//!   instead of 2,248 scalar qword loads + branches.
//! - `vic_BindGraphicsDescriptorTables` (`+0x248c2a0`, 1,027 B — 4,293 incl on
//!   render threads) & `vic_BindComputeDescriptorTables` (`+0x248c6b0`, 935 B —
//!   978 incl): collapses the 7-hop thunk chain (`+0x2484aa0` → `+0x4d9f400` →
//!   `+0x4d9f410` → `+0x4d9f450` → `+0x49a0` → `+0x4d9d990` → `+0x4d9d9a0`)
//!   into an inline Rust `bump_alloc_fast_inner` fast path, and invokes
//!   `tables::fill_graphics_direct` / `tables::fill_compute_direct` directly in
//!   Rust with zero detour round-trips.

use super::check;
use super::check::BIND_MATERIAL;
use super::check::CLEAR_SLOTS;
use super::ring;
use super::sync;
use super::tables;
use super::tables::CMP_TABLE_FILL_RVA;
use super::tables::GFX_TABLE_FILL_RVA;
use std::mem;
use std::ptr;
use std::slice;
use std::sync::atomic::{
    AtomicU32, AtomicUsize,
    Ordering::{AcqRel, Relaxed},
};

use super::{FunctionTarget, RecompStatus};

// ---------------------------------------------------------------------------
// Image offsets & verified prologue signatures (target title 1.0.2.1).

pub const BIND_SHADER_PARAMS_RVA: usize = 0x4da_8bd0;
pub const CLEAR_BOUND_SLOTS_RVA: usize = 0x4da_9ec0;
pub const BIND_GFX_TABLES_RVA: usize = 0x248_c2a0;
pub const BIND_CMP_TABLES_RVA: usize = 0x248_c6b0;
pub const BIND_GFX_TABLES_ALT_RVA: usize = 0x003_2130;
pub const BIND_DRAW_VERTEX_STREAMS_RVA: usize = 0x003_3cc0;
pub const INDIRECT_DRAW_DISPATCH_RVA: usize = 0x4e3_3e10;
pub const INDIRECT_DRAW_OFFSET_RVA: usize = 0x555_e800;

// Callees & globals verified against Ghidra + PE disassembly.
const HEAP_BASE_PTR_RVA: usize = 0x75d_f140;
const INDIRECT_ARG_BUF_RVA: usize = 0x75d_f108;
const RING_BASE_PTR_RVA: usize = 0x75d_f1b8;
const DESC_STRIDE_RVA: usize = 0x75e_7000;
const DESC_GPU_OFFSET_RVA: usize = 0x75e_73b0;
const INDIRECT_CMD_SIG_RVA: usize = 0x75e_75f8;
const DEFAULT_CBV_REG_RVA: usize = 0x760_e1e2;
const DEVICE_PTR_RVA: usize = 0x875_9d00;
const TEX_HANDLE_TABLE_RVA: usize = 0x9c3_e108;
const FRAME_STAMP_RVA: usize = 0xa94_37ac;

const CLEAR_SRV_TRACKED_RVA: usize = 0x000_4430;
const CLEAR_CBV_TRACKED_RVA: usize = 0x000_6b10;
const FLUSH_STATE_FULL_RVA: usize = 0x003_2520;
const CLEAR_SLOTS_PRE_RVA: usize = 0x4e8_aa10;
const RELEASE_BOUND_SLOT_RVA: usize = 0x4da_9f50;

const GFX_ENSURE_CMDLIST_RVA: usize = 0x018_8430;
const CMP_ENSURE_CMDLIST_RVA: usize = 0x247_4a90;
const GFX_PRE_BIND_RVA: usize = 0x4e3_4010;
const CMP_PRE_BIND_RVA: usize = 0x4da_6190;
const GFX_ALLOC_SLOW_RVA: usize = 0x4d9_f450;
const CMP_ALLOC_SLOW_RVA: usize = 0x4e3_2460;

// Callees & globals for `vic_BindDrawVertexStreams` (`+0x0033cc0`).
const TLS_LAZY_INIT_RVA: usize = 0x55d_b994;
const MESH_CHECK_READY_RVA: usize = 0x4d9_db40;
const MESH_BIND_GEOM_RVA: usize = 0x555_ee70;
const PRE_DRAW_NOTIFY_RVA: usize = 0x4f2_2150;
const MAP_VERTEX_SLOT_RVA: usize = 0x078_b960;
const MAP_VERTEX_SLOT_TABLE_RVA: usize = 0x61e_0270;
const DUMMY_VB_GLOBAL_RVA: usize = 0x9ab_3b70;
const DUMMY_VB_INIT_RVA: usize = 0x43a_4ab0;
const ROOT_CBV0_REMAP_BASE_RVA: usize = 0x9e1_dac0;
const ROOT_CBV0_REMAP_SIZE_RVA: usize = 0x9e1_dac8;
const ROOT_CBV0_REMAP_DST_RVA: usize = 0x9e1_dad0;

pub(crate) const BIND_SHADER_PARAMS_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28,
    0x41, 0x0f, 0xb6, 0x28, 0x4c, 0x89, 0xc6, 0x48,
];

pub(crate) const CLEAR_BOUND_SLOTS_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xce, 0xe8, 0x42, 0x0b, 0x0e, 0x00, 0xbf, 0x40,
    0xdb, 0x00, 0x00, 0x66, 0x66, 0x66, 0x66, 0x2e,
];

pub(crate) const BIND_GFX_TABLES_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38,
    0x48, 0x8b, 0xb9, 0xc8, 0x27, 0x01, 0x00, 0x48,
];

pub(crate) const BIND_CMP_TABLES_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38,
    0x48, 0x8b, 0xb9, 0x48, 0x23, 0x01, 0x00, 0x48,
];

pub(crate) const BIND_GFX_TABLES_ALT_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38,
    0x48, 0x8b, 0xa9, 0x28, 0x23, 0x01, 0x00, 0x48,
];

/// First 24 bytes of `vic_BindDrawVertexStreams` (`+0x0033cc0`), stopping cleanly
/// right before `mov rcx, gs:[0x58]` at `+0x0033cd8`.
pub(crate) const BIND_DRAW_VERTEX_STREAMS_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x48,
    0x48, 0x89, 0x54, 0x24, 0x38, 0x49, 0x89, 0xce,
];

pub(crate) const INDIRECT_DRAW_DISPATCH_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0x48,
    0x8b, 0xb9, 0xc8, 0x27, 0x01, 0x00, 0x44, 0x89,
];

pub(crate) const INDIRECT_DRAW_OFFSET_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x38, 0x48, 0x8b, 0xb9,
    0xc8, 0x27, 0x01, 0x00, 0x48, 0x89, 0xd6, 0x48,
];

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

use super::check::{Direct, Journal, Mem};

// ---------------------------------------------------------------------------
// 1. `vic_BindShaderMaterialParams` (`+0x4da8bd0`).

type ClearTrackedFn = unsafe extern "win64" fn(*mut u8, usize, usize, u8);
type CreateCbvFn = unsafe extern "win64" fn(*mut u8, *const CbvDesc, *mut u8);

#[repr(C)]
struct CbvDesc {
    gpu_addr: u64,
    size_bytes: u32,
}

/// Inlined `vic_WriteDynamicCbvRecordGraphics` (`+0x4da8e70`) + `+0x4da8e30`/`+0x4da8e40`.
#[inline(always)]
unsafe fn write_dynamic_cbv_gfx<M: Mem>(
    m: &mut M,
    context: usize,
    register_code: u16,
    buffer_pointer: usize,
    cb_size: u32,
    base: usize,
) {
    // SAFETY: offsets verified directly against `+0x4da8e30`, `+0x4da8e40`, `+0x4da8e70`.
    unsafe {
        let heap_base = m.rd::<u64>(base + HEAP_BASE_PTR_RVA);
        let relative_off = (buffer_pointer as u32).wrapping_sub(heap_base as u32);
        let slot = (register_code as usize) >> 2;
        // `ctx + 0x12780 - 0xb340 = ctx + 0x7440`
        let slot_base = context + 0x7440 + (slot << 6);

        m.wr::<u32>(slot_base + 0x08, cb_size >> 4);
        let old_flags = m.rd::<u32>(slot_base + 0x0c);
        m.wr::<u16>(slot_base + 0x0c, ((old_flags & 0xffff_f000) | 0x10) as u16);
        m.wr::<u32>(slot_base + 0x14, relative_off);
        m.wr::<u64>(slot_base + 0x20, 0);

        let descriptor_target = m.rd::<usize>(slot_base + 0x38);
        let gpu_address = heap_base.wrapping_add(relative_off as u64);
        let size_plus_15 = cb_size.wrapping_add(15);
        let device = m.rd::<usize>(base + DEVICE_PTR_RVA);

        if m.rd::<u8>(device + 0x18) == 0 {
            m.wr::<u64>(
                descriptor_target,
                gpu_address.wrapping_add(0x0010_0000_0000_0000),
            );
            m.wr::<u64>(
                descriptor_target + 8,
                0x0002_403c_0000_0000u64 | ((size_plus_15 >> 4) as u64),
            );
        } else if m.runs_calls() {
            let descriptor = CbvDesc {
                gpu_addr: gpu_address,
                size_bytes: size_plus_15 & !15,
            };
            let vtable = *(device as *const *const usize);
            let create_cbv: CreateCbvFn = mem::transmute(*vtable.add(0x88 / 8));
            create_cbv(device as *mut u8, &descriptor, descriptor_target as *mut u8);
        }

        // `ctx + 0x12780 - 0x12760 = ctx + 0x20`; `ctx + 0x12780 - 0xd240 = ctx + 0x5540`.
        let is_dirty = m.rd::<u64>(context + 0x20);
        m.wr::<u64>(
            context + 0x20,
            is_dirty | (0x1000u64 << (register_code & 3)),
        );
        m.wr::<usize>(context + 0x5540 + slot * 8, slot_base);
    }
}

/// Fast-path for `+0x4da8e20` → `+0x6b10`: skips the call entirely when the
/// tracked slot at `ctx + 0xdb40 + slot * 8` is already zero.
#[inline(always)]
unsafe fn clear_tracked_cbv_slot<M: Mem>(m: &mut M, context: usize, slot: usize, base: usize) {
    // SAFETY: matches `+0x6b10` lines `140006b1d..140006b6f`.
    unsafe {
        if m.rd::<usize>(context + 0xdb40 + slot * 8) != 0 && m.runs_calls() {
            let clear_fn: ClearTrackedFn = mem::transmute(base + CLEAR_CBV_TRACKED_RVA);
            clear_fn(context as *mut u8, slot, 0, 1);
        }
    }
}

/// Fast-path for `+0x4d9dcb0` → `+0x4430`: skips the call entirely when the
/// tracked slot at `ctx + 0xe800 + slot * 8` is already zero.
#[inline(always)]
unsafe fn clear_tracked_srv_slot<M: Mem>(m: &mut M, context: usize, slot: usize, base: usize) {
    // SAFETY: matches `+0x4430` lines `14000443d..14000448f`.
    unsafe {
        if m.rd::<usize>(context + 0xe800 + slot * 8) != 0 && m.runs_calls() {
            let clear_fn: ClearTrackedFn = mem::transmute(base + CLEAR_SRV_TRACKED_RVA);
            clear_fn(context as *mut u8, slot, 0, 1);
        }
    }
}

/// Inlined `+0x4ee12a0`: resolves a shader texture/resource slot entry.
#[inline(always)]
unsafe fn resolve_material_resource<M: Mem>(
    m: &mut M,
    table: usize,
    index: usize,
    base: usize,
) -> usize {
    // SAFETY: verified against `+0x4ee12a0`.
    unsafe {
        let raw_value = m.rd::<usize>(table + index * 8);
        if (raw_value as isize) >= 0 {
            return raw_value;
        }
        let masked = raw_value & 0x7fff_ffff_ffff_ffff;
        if masked == 0 {
            return raw_value;
        }
        let raw_handle = m.rd::<u16>(masked + 6) as usize;
        let global_tbl = m.rd::<usize>(base + TEX_HANDLE_TABLE_RVA);
        let record = global_tbl + (raw_handle << 4);
        let flag_bits = m.rd::<u32>(record + 0x0c);
        let b14 = m.rd::<u8>(record + 0x0e);
        if b14.min(flag_bits as u8) == 0 {
            return 0;
        }
        let object = m.rd::<usize>(record);
        m.rd::<usize>(object + 0x28)
    }
}

#[inline(always)]
unsafe fn m00_of<M: Mem>(m: &mut M, mat: usize) -> usize {
    unsafe {
        let m0 = m.rd::<usize>(mat);
        m.rd::<usize>(m0)
    }
}

/// Core implementation of `vic_BindShaderMaterialParams` (`+0x4da8bd0`).
#[inline(always)]
unsafe fn bind_shader_material_params_inner<M: Mem>(
    m: &mut M,
    mat: usize,
    context: usize,
    mut bc: usize,
    base: usize,
) {
    // SAFETY: all offsets verified against `+0x4da8bd0` disassembly.
    unsafe {
        let b0 = m.rd::<u8>(bc);
        if b0 != 0xff {
            let m00 = m00_of(m, mat);
            let index = m.rd::<u8>(m00) as usize;
            let buffer_tbl = m.rd::<usize>(mat + 0x30);
            let buffer_pointer = m.rd::<usize>(buffer_tbl + (index << 4));
            let heap_base = m.rd::<usize>(base + HEAP_BASE_PTR_RVA);
            let relative = buffer_pointer.wrapping_sub(heap_base) as u32;
            let slot = (b0 & 0x7f) as usize;

            // Inlined `+0x4da1210` (b0 >= 0) / `+0x4e89080` → `+0x4e89380` (b0 < 0), 1 dword.
            let target_off = if (b0 & 0x80) == 0 { 0x47a48 } else { 0x475a0 };
            let target = context + target_off + slot * 4;
            if m.rd::<u32>(target) != relative {
                m.wr::<u32>(target, relative);
                let dirty_byte = m.rd::<u8>(context + 0x24);
                m.wr::<u8>(context + 0x24, dirty_byte | 0x40);
            }

            let m00_2 = m00_of(m, mat);
            let idx2 = m.rd::<u8>(m00_2) as usize;
            let timestamp = m.rd::<u32>(base + FRAME_STAMP_RVA) as u64;
            let buffer_tbl2 = m.rd::<usize>(mat + 0x30);
            m.wr::<u64>(buffer_tbl2 + (idx2 << 4) + 8, timestamp);
        } else if m.rd::<u8>(bc + 1) != 0 {
            let m0 = m.rd::<usize>(mat);
            let cb_words = m.rd::<u8>(m0 + 0xcfd) as u32;
            let mut m0_for_stamp = m0;
            if cb_words != 0 {
                let register_code = m.rd::<u16>(base + DEFAULT_CBV_REG_RVA);
                if register_code != 0 {
                    let m00 = m.rd::<usize>(m0);
                    let index = m.rd::<u8>(m00) as usize;
                    let buffer_tbl = m.rd::<usize>(mat + 0x30);
                    let buffer_pointer = m.rd::<usize>(buffer_tbl + (index << 4));
                    write_dynamic_cbv_gfx(
                        m,
                        context,
                        register_code,
                        buffer_pointer,
                        cb_words << 2,
                        base,
                    );
                    let slot = (register_code as usize) >> 2;
                    clear_tracked_cbv_slot(m, context, slot, base);
                    m.wr::<u16>(context + 0x70c0 + slot * 2, 0);
                    m0_for_stamp = m.rd::<usize>(mat);
                }
            }
            let m00 = m.rd::<usize>(m0_for_stamp);
            let index = m.rd::<u8>(m00) as usize;
            let timestamp = m.rd::<u32>(base + FRAME_STAMP_RVA) as u64;
            let buffer_tbl = m.rd::<usize>(mat + 0x30);
            m.wr::<u64>(buffer_tbl + (index << 4) + 8, timestamp);
        }

        let texture_count = m.rd::<u8>(bc + 2) as usize;
        bc += 3;

        // Bind texture / SRV slots.
        for _ in 0..texture_count {
            let parameter_index = m.rd::<u8>(bc) as usize;
            let resource_tbl = m.rd::<usize>(mat + 0x10);
            let texture_value = resolve_material_resource(m, resource_tbl, parameter_index, base);
            let m00 = m00_of(m, mat);
            let slot_map = m.rd::<usize>(m00 + 0x30);
            let register_code = m.rd::<u16>(slot_map + parameter_index * 2);
            if register_code != 0 {
                let slot = (register_code as usize) >> 2;
                let current = context + 0x40 + slot * 8;
                if m.rd::<usize>(current) != texture_value {
                    m.wr::<usize>(current, texture_value);
                    let is_dirty = m.rd::<u64>(context + 0x20);
                    m.wr::<u64>(context + 0x20, is_dirty | (1u64 << (register_code & 3)));
                    clear_tracked_srv_slot(m, context, slot, base);
                    m.wr::<u16>(context + 0x6200 + slot * 2, 0);
                }
            }
            bc += 1;
        }

        // Bind dynamic CBV slots.
        let cbv_count = m.rd::<u8>(bc) as usize;
        if cbv_count != 0 {
            let mut buffer_tbl = m.rd::<usize>(mat + 0x30);
            for index in 0..cbv_count {
                let parameter_index = m.rd::<u8>(bc + index + 1) as usize;
                let m00 = m00_of(m, mat);
                let size_map = m.rd::<usize>(m00 + 0x18);
                let cb_size = m.rd::<u16>(size_map + parameter_index * 2) as u32;
                if cb_size != 0 {
                    let register_map = m.rd::<usize>(m00 + 0x28);
                    let register_code = m.rd::<u16>(register_map + parameter_index * 2);
                    if register_code != 0 {
                        let buffer_pointer = m.rd::<usize>(buffer_tbl + (parameter_index << 4));
                        write_dynamic_cbv_gfx(
                            m,
                            context,
                            register_code,
                            buffer_pointer,
                            cb_size,
                            base,
                        );
                        let slot = (register_code as usize) >> 2;
                        clear_tracked_cbv_slot(m, context, slot, base);
                        m.wr::<u16>(context + 0x70c0 + slot * 2, 0);
                        buffer_tbl = m.rd::<usize>(mat + 0x30);
                    }
                }
                let timestamp = m.rd::<u32>(base + FRAME_STAMP_RVA) as u64;
                m.wr::<u64>(buffer_tbl + (parameter_index << 4) + 8, timestamp);
            }
        }
    }
}

pub extern "win64" fn recomp_bind_shader_material_params(
    mat: *const u8,
    context: *mut u8,
    bc: *const u8,
) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: `IMAGE_BASE` is set once before detours are installed.
    unsafe {
        bind_shader_material_params_inner(
            &mut Direct,
            mat as usize,
            context as usize,
            bc as usize,
            base,
        )
    };
}

pub(crate) unsafe fn check_bind_material(
    mat: usize,
    context: usize,
    bc: usize,
    base: usize,
    initial: usize,
) -> u64 {
    let mut journal = Journal::new();
    unsafe { bind_shader_material_params_inner(&mut journal, mat, context, bc, base) };
    let transmute_result: extern "win64" fn(usize, usize, usize) -> u64 =
        unsafe { mem::transmute(initial) };
    let result = transmute_result(mat, context, bc);
    if journal.overflow {
        check::unverified(BIND_MATERIAL);
    } else {
        unsafe { journal.verify(BIND_MATERIAL, context) };
    }
    result
}

// ---------------------------------------------------------------------------
// 2. `vic_ClearBoundDescriptorSlots` (`+0x4da9ec0`) with AVX2 zero-skipping.

type ClearPreFn = unsafe extern "win64" fn(*mut u8);
type ReleaseSlotFn = unsafe extern "win64" fn(*mut u8, usize);

const CLEAR_SLOTS_START: usize = 0xdb40;
const CLEAR_SLOTS_END: usize = 0x12180;
const CLEAR_SLOTS_COUNT: usize = (CLEAR_SLOTS_END - CLEAR_SLOTS_START) / 8; // 2,248 pointers
const _: () = assert!(CLEAR_SLOTS_COUNT.is_multiple_of(8));

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[allow(clippy::incompatible_msrv)]
unsafe fn clear_slots_avx512(context: *mut u8, release: ReleaseSlotFn) {
    use std::arch::x86_64::{__m512i, _mm512_loadu_si512, _mm512_test_epi64_mask};

    let base_pointer = unsafe { context.add(CLEAR_SLOTS_START) as *mut usize };
    let mut i = 0usize;
    while i < CLEAR_SLOTS_COUNT {
        let add_result = unsafe { base_pointer.add(i) };
        let call_result = unsafe { _mm512_loadu_si512(add_result as *const __m512i) };
        let mut bit_mask = _mm512_test_epi64_mask(call_result, call_result);
        while bit_mask != 0 {
            let k = bit_mask.trailing_zeros() as usize;
            bit_mask &= bit_mask - 1;
            let slot_pointer = unsafe { add_result.add(k) };
            let value = unsafe { slot_pointer.read() };
            if value != 0 {
                unsafe {
                    release(context, value);
                    slot_pointer.write(0);
                }
            }
        }
        i += 8;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn clear_slots_avx2(context: *mut u8, release: ReleaseSlotFn) {
    use std::arch::x86_64::{__m256i, _mm256_loadu_si256, _mm256_testz_si256};

    let base_pointer = unsafe { context.add(CLEAR_SLOTS_START) as *mut usize };
    let mut i = 0usize;
    while i < CLEAR_SLOTS_COUNT {
        let add_result = unsafe { base_pointer.add(i) };
        let call_result = unsafe { _mm256_loadu_si256(add_result as *const __m256i) };
        if _mm256_testz_si256(call_result, call_result) == 0 {
            for index in 0..4 {
                let slot_pointer = unsafe { add_result.add(index) };
                let value = unsafe { slot_pointer.read() };
                if value != 0 {
                    unsafe {
                        release(context, value);
                        slot_pointer.write(0);
                    }
                }
            }
        }
        i += 4;
    }
}

unsafe fn clear_slots_scalar(context: *mut u8, release: ReleaseSlotFn) {
    let base_pointer = unsafe { context.add(CLEAR_SLOTS_START) as *mut usize };
    for index in 0..CLEAR_SLOTS_COUNT {
        let slot_pointer = unsafe { base_pointer.add(index) };
        let value = unsafe { slot_pointer.read() };
        if value != 0 {
            unsafe {
                release(context, value);
                slot_pointer.write(0);
            }
        }
    }
}

unsafe fn clear_slots_dispatch(context: *mut u8, release: ReleaseSlotFn) {
    unsafe {
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx512f") {
                clear_slots_avx512(context, release);
                return;
            }
            if std::arch::is_x86_feature_detected!("avx2") {
                clear_slots_avx2(context, release);
                return;
            }
        }
        clear_slots_scalar(context, release);
    }
}

pub extern "win64" fn recomp_clear_bound_descriptor_slots(context: *mut u8) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: matches `+0x4da9ec0` exactly.
    unsafe {
        let pre: ClearPreFn = mem::transmute(base + CLEAR_SLOTS_PRE_RVA);
        pre(context);
        let release: ReleaseSlotFn = mem::transmute(base + RELEASE_BOUND_SLOT_RVA);
        clear_slots_dispatch(context, release);
    }
}

unsafe extern "win64" fn released_into_shadow(_: *mut u8, _: usize) {}

thread_local! {
    static CLEAR_SHADOW: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) unsafe fn check_clear_slots(
    context: *mut u8,
    initial: unsafe extern "win64" fn(*mut u8),
) {
    CLEAR_SHADOW.with(|shadow| {
        let mut shadow = shadow.borrow_mut();
        shadow.resize(CLEAR_SLOTS_END, 0);
        unsafe {
            ptr::copy_nonoverlapping(
                context.add(CLEAR_SLOTS_START),
                shadow.as_mut_ptr().add(CLEAR_SLOTS_START),
                CLEAR_SLOTS_END - CLEAR_SLOTS_START,
            );
            initial(context);
            clear_slots_dispatch(shadow.as_mut_ptr(), released_into_shadow);
            let title = slice::from_raw_parts(
                context.add(CLEAR_SLOTS_START),
                CLEAR_SLOTS_END - CLEAR_SLOTS_START,
            );
            check::bytes(CLEAR_SLOTS, title, &shadow[CLEAR_SLOTS_START..]);
        }
    });
}

// ---------------------------------------------------------------------------
// 3. `vic_BindGraphicsDescriptorTables` (`+0x248c2a0`) &
//    `vic_BindComputeDescriptorTables` (`+0x248c6b0`).

type VoidCtxFn = unsafe extern "win64" fn(*mut u8);
type SetPsoVtableFn = unsafe extern "win64" fn(*mut u8, *const u8);
type SetRootSigVtableFn = unsafe extern "win64" fn(*mut u8, *const u8);
type SetRootTableVtableFn = unsafe extern "win64" fn(*mut u8, u32, u64);
type SetRootViewVtableFn = unsafe extern "win64" fn(*mut u8, u32, u64);
type SetRootConstsVtableFn = unsafe extern "win64" fn(*mut u8, u32, u32, *const u32, u32);
type RingAllocSlowFn = unsafe extern "win64" fn(*mut u8, u32, u32) -> *mut u8;
type FillTableFn = unsafe extern "win64" fn(*mut u8, *const u8, *mut u8);

#[inline(always)]
unsafe fn emit_root_table(command_list: *mut u8, root_index: u32, gpu_handle: u64) {
    // SAFETY: exact D3D12.X packet encoding verified against `+0x248c42c..+0x248c46b`.
    unsafe {
        let current = *(command_list.add(0x18) as *const *mut u8);
        let finish = *(command_list.add(0x30) as *const *mut u8);
        if current < finish {
            let header = *(command_list.add(0x344 + (root_index as usize) * 4) as *const u32);
            if header <= 0x3fff_ffff {
                *command_list.add(0x140) = 1;
            }
            (current as *mut u32).write(header);
            (current.add(4) as *mut u32).write(gpu_handle as u32);
            (command_list.add(0x18) as *mut *mut u8).write(current.add(8));
        } else {
            let vt = *(command_list as *const *const usize);
            let transmute_result: SetRootTableVtableFn = mem::transmute(*vt.add(0x118 / 8));
            transmute_result(command_list, root_index, gpu_handle);
        }
    }
}

#[inline(always)]
unsafe fn emit_root_view(command_list: *mut u8, root_index: u32, gpu_va: u64, vtable_off: usize) {
    // SAFETY: exact D3D12.X packet encoding verified against `+0x248c4ed..+0x248c52d`.
    unsafe {
        let current = *(command_list.add(0x18) as *const *mut u8);
        let finish = *(command_list.add(0x30) as *const *mut u8);
        if current < finish {
            let header = *(command_list.add(0x344 + (root_index as usize) * 4) as *const u32);
            if header <= 0x3fff_ffff {
                *command_list.add(0x140) = 1;
            }
            (current as *mut u32).write(header);
            (current.add(4) as *mut u64).write_unaligned(gpu_va);
            (command_list.add(0x18) as *mut *mut u8).write(current.add(12));
        } else {
            let vt = *(command_list as *const *const usize);
            let transmute_result: SetRootViewVtableFn = mem::transmute(*vt.add(vtable_off / 8));
            transmute_result(command_list, root_index, gpu_va);
        }
    }
}

#[inline(always)]
unsafe fn bind_descriptor_tables_impl<const IS_COMPUTE: bool>(context: *mut u8, base: usize) {
    let ring_off: usize = if IS_COMPUTE { 0x12300 } else { 0x12780 };
    let command_list_off: usize = if IS_COMPUTE { 0x12348 } else { 0x127c8 };
    let ensure_image_offset: usize = if IS_COMPUTE {
        CMP_ENSURE_CMDLIST_RVA
    } else {
        GFX_ENSURE_CMDLIST_RVA
    };
    let pipeline_state_cache_off: usize = if IS_COMPUTE { 0x31cc8 } else { 0x32148 };
    let root_signature_cache_off: usize = if IS_COMPUTE { 0x31cd0 } else { 0x32150 };
    let root_signature_dirty_off: usize = if IS_COMPUTE { 0x24 } else { 0x1252c };
    let pre_bind_image_offset: usize = if IS_COMPUTE {
        CMP_PRE_BIND_RVA
    } else {
        GFX_PRE_BIND_RVA
    };
    let dirty_mask_off: usize = if IS_COMPUTE { 0x20 } else { 0x12528 };
    let persistent_gpu_off: usize = if IS_COMPUTE { 0x31ce0 } else { 0x32160 };
    let cached_gpu_off: usize = if IS_COMPUTE { 0x31d00 } else { 0x479e0 };
    let alloc_slow_rva: usize = if IS_COMPUTE {
        CMP_ALLOC_SLOW_RVA
    } else {
        GFX_ALLOC_SLOW_RVA
    };
    let fill_fallback_rva: usize = if IS_COMPUTE {
        CMP_TABLE_FILL_RVA
    } else {
        GFX_TABLE_FILL_RVA
    };
    let root_consts_off: usize = if IS_COMPUTE { 0x47120 } else { 0x475a0 };

    // SAFETY: verified instruction-for-instruction against `+0x248c2a0` and `+0x248c6b0`.
    unsafe {
        let ring_context = context.add(ring_off);
        let mut command_list = *(context.add(command_list_off) as *const *mut u8);
        if command_list.is_null() {
            let ensure: VoidCtxFn = mem::transmute(base + ensure_image_offset);
            ensure(ring_context);
            command_list = *(context.add(command_list_off) as *const *mut u8);
        }

        let pipe = *(context.add(0x10) as *const *const u8);

        // 1. Pipeline state update (if changed).
        let pipeline_state = *(pipe.add(0x120) as *const *const u8);
        if *(context.add(pipeline_state_cache_off) as *const *const u8) != pipeline_state {
            let skip_pipeline_state = !IS_COMPUTE
                && ((*(pipe.add(0x50) as *const u64) & 0x0300_0000_0000_0000)
                    == 0x0200_0000_0000_0000);
            if !skip_pipeline_state {
                (context.add(pipeline_state_cache_off) as *mut *const u8).write(pipeline_state);
                ptr::copy_nonoverlapping(pipeline_state.add(0x10), command_list.add(0x544), 32);

                let current = *(command_list.add(0x18) as *const *mut u8);
                let finish = *(command_list.add(0x30) as *const *mut u8);
                if current < finish {
                    ptr::copy_nonoverlapping(pipeline_state.add(0x10), current, 28);
                    (command_list.add(0x18) as *mut *mut u8).write(current.add(0x1c));
                    *command_list.add(0x140) = 1;
                    let w20 = *(pipeline_state.add(0x20) as *const u32);
                    *command_list.add(0x141) = ((w20 >> 20) & 1) as u8;
                } else {
                    let vt = *(command_list as *const *const usize);
                    let set_pipeline_state: SetPsoVtableFn = mem::transmute(*vt.add(0xc8 / 8));
                    set_pipeline_state(command_list, pipeline_state);
                }

                if !IS_COMPUTE {
                    (context.add(0x123b0) as *mut u64).write(0);
                    (context.add(0x12520) as *mut u64).write(0x0000_03ff_fffd_ffff);
                }
            }
        }

        // 2. Root signature update (if changed).
        let root_signature = *(pipe.add(0x118) as *const *const u8);
        if *(context.add(root_signature_cache_off) as *const *const u8) != root_signature {
            let vt = *(command_list as *const *const usize);
            let set_rs: SetRootSigVtableFn = mem::transmute(*vt.add(0x108 / 8));
            set_rs(command_list, root_signature);
            let rs_after = *(pipe.add(0x118) as *const *const u8);
            (context.add(root_signature_cache_off) as *mut *const u8).write(rs_after);
            let dirty_b = context.add(root_signature_dirty_off);
            *dirty_b |= 0x70;
        }

        // 3. Title pre-bind hook.
        let pre_bind: VoidCtxFn = mem::transmute(base + pre_bind_image_offset);
        pre_bind(ring_context);

        // 4. Bind up to 4 root descriptor tables (directly calling Rust ring + table fill!).
        let skip_tables = !IS_COMPUTE && *(pipe.add(0x108) as *const i32) == -1;
        if !skip_tables {
            let tables_direct = tables::is_active();
            let stride = *((base + DESC_STRIDE_RVA) as *const u32);
            let ring_base = *((base + RING_BASE_PTR_RVA) as *const u64);
            let gpu_offset = *((base + DESC_GPU_OFFSET_RVA) as *const u64);

            for index in 0..4usize {
                let root_index = *pipe.add(0x108 + index);
                if root_index == 0xff {
                    continue;
                }
                let is_dirty = *(context.add(dirty_mask_off) as *const u64);
                let layout = *(pipe.add(0xe8 + index * 8) as *const *const u8);
                let persistent = *(context.add(persistent_gpu_off + index * 8) as *const u64);

                let table_dirty = ((is_dirty >> index) & 0x1011) != 0;
                let cached = *(context.add(cached_gpu_off + index * 8) as *const u64);

                if table_dirty || cached == 0 {
                    let gpu_handle = if persistent != 0 {
                        persistent
                    } else {
                        let total = *(layout.add(8) as *const u16) as u32;
                        let raw_bytes = total.wrapping_mul(stride);
                        // Collapsed 7-hop thunk chain -> direct inline bump alloc!
                        let mut cpu_pointer =
                            ring::bump_alloc_fast_inner(ring_context, raw_bytes, stride, ring_base);
                        if cpu_pointer.is_null() {
                            let slow: RingAllocSlowFn = mem::transmute(base + alloc_slow_rva);
                            cpu_pointer = slow(ring_context, raw_bytes, stride);
                        }
                        if tables_direct {
                            if IS_COMPUTE {
                                tables::fill_compute_direct(ring_context, layout, cpu_pointer);
                            } else {
                                tables::fill_graphics_direct(ring_context, layout, cpu_pointer);
                            }
                        } else {
                            let fill: FillTableFn = mem::transmute(base + fill_fallback_rva);
                            fill(ring_context, layout, cpu_pointer);
                        }
                        (cpu_pointer as u64).wrapping_add(gpu_offset)
                    };
                    (context.add(cached_gpu_off + index * 8) as *mut u64).write(gpu_handle);
                    let ridx = *pipe.add(0x108 + index) as u32;
                    emit_root_table(command_list, ridx, gpu_handle);
                } else if (is_dirty & (1u64 << 17)) != 0 {
                    emit_root_table(command_list, root_index as u32, cached);
                }
            }
        }

        // 5. Root CBVs (bit 36 = 0x24).
        let mut is_dirty = *(context.add(dirty_mask_off) as *const u64);
        if (is_dirty & (1u64 << 36)) != 0 {
            let mut total = *pipe.add(0x111);
            if total != 0 {
                let mut k = 0usize;
                while k < total as usize {
                    let ridx = (*pipe.add(0x110) as usize + k) as u32;
                    let gpu_va = *(context.add(0xdac0 + k * 8) as *const u64);
                    emit_root_view(command_list, ridx, gpu_va, 0x158);
                    total = *pipe.add(0x111);
                    k += 1;
                }
                is_dirty = *(context.add(dirty_mask_off) as *const u64);
            }
        }

        // 6. Root SRVs (bit 37 = 0x25).
        if (is_dirty & (1u64 << 37)) != 0 {
            let mut total = *pipe.add(0x113);
            if total != 0 {
                let mut k = 0usize;
                while k < total as usize {
                    let ridx = (*pipe.add(0x112) as usize + k) as u32;
                    let gpu_va = *(context.add(0xdb00 + k * 8) as *const u64);
                    emit_root_view(command_list, ridx, gpu_va, 0x168);
                    total = *pipe.add(0x113);
                    k += 1;
                }
                is_dirty = *(context.add(dirty_mask_off) as *const u64);
            }
        }

        // 7. Root 32-bit constants (bit 38 = 0x26).
        if (is_dirty & (1u64 << 38)) != 0 {
            let total = *pipe.add(0x10f) as u32;
            if total != 0 {
                let ridx = *pipe.add(0x10e) as u32;
                let source = context.add(root_consts_off) as *const u32;
                let current = *(command_list.add(0x18) as *const *mut u8);
                let finish = *(command_list.add(0x30) as *const *mut u8);
                if current < finish {
                    let header = *(command_list.add(0x344 + (ridx as usize) * 4) as *const u32);
                    if header <= 0x3fff_ffff {
                        *command_list.add(0x140) = 1;
                    }
                    let pkt = header.wrapping_add(total.wrapping_sub(1) << 16);
                    (current as *mut u32).write(pkt);
                    ptr::copy_nonoverlapping(source, current.add(4) as *mut u32, total as usize);
                    (command_list.add(0x18) as *mut *mut u8)
                        .write(current.add(4 + (total as usize) * 4));
                } else {
                    let vt = *(command_list as *const *const usize);
                    let set_consts: SetRootConstsVtableFn = mem::transmute(*vt.add(0x138 / 8));
                    set_consts(command_list, ridx, total, source, 0);
                }
            }
        }

        // Clear dirty mask.
        (context.add(dirty_mask_off) as *mut u64).write(0);
    }
}

pub extern "win64" fn recomp_bind_gfx_descriptor_tables(context: *mut u8) {
    let base = IMAGE_BASE.load(Relaxed);
    unsafe { bind_descriptor_tables_impl::<false>(context, base) };
}

pub extern "win64" fn recomp_bind_cmp_descriptor_tables(context: *mut u8) {
    let base = IMAGE_BASE.load(Relaxed);
    unsafe { bind_descriptor_tables_impl::<true>(context, base) };
}

// ---------------------------------------------------------------------------
// 3b. `vic_BindGraphicsDescriptorTablesAlt` (`+0x0032130`, FLUSH_STATE_LIGHT).
//
// Fast-path graphics descriptor/root-view/root-constant flusher used on every
// draw and ExecuteIndirect when only table/root dirty bits are set. Collapses
// the 7-hop ring allocator thunk (`+0x2484aa0`) into inline `bump_alloc_fast_inner`
// and calls `tables::fill_graphics_direct` directly in Rust.

#[inline(always)]
fn adjust_gfx_packet_hdr(header: u32, extra_add: u32, stage_flags: u8) -> u32 {
    let wrapping_add_result = header.wrapping_add(extra_add);
    if (wrapping_add_result & 0xff00) < 0xe100 && (stage_flags & 3) != 0 {
        wrapping_add_result.wrapping_add(0x400)
    } else {
        wrapping_add_result
    }
}

#[inline(always)]
unsafe fn emit_gfx_root_table(command_list: *mut u8, root_index: u32, gpu_handle: u64) {
    // SAFETY: exact D3D12.X graphics root-table packet encoding verified against
    // `+0x00321ec..+0x0032296` and `+0x003222a..+0x00322e8`.
    unsafe {
        let current = *(command_list.add(0x18) as *const *mut u8);
        let finish = *(command_list.add(0x30) as *const *mut u8);
        if current < finish {
            let mut header = *(command_list.add(0x144 + (root_index as usize) * 4) as *const u32);
            if header < 0x4000_0000 {
                *command_list.add(0x140) = 1;
            } else {
                header = adjust_gfx_packet_hdr(header, 0, *command_list.add(0x548));
            }
            (current as *mut u32).write(header);
            (current.add(4) as *mut u32).write(gpu_handle as u32);
            (command_list.add(0x18) as *mut *mut u8).write(current.add(8));
        } else {
            let vt = *(command_list as *const *const usize);
            let transmute_result: SetRootTableVtableFn = mem::transmute(*vt.add(0x120 / 8));
            transmute_result(command_list, root_index, gpu_handle);
        }
    }
}

#[inline(always)]
unsafe fn emit_gfx_root_view(
    command_list: *mut u8,
    root_index: u32,
    gpu_va: u64,
    vtable_off: usize,
) -> bool {
    // SAFETY: exact D3D12.X graphics root-view packet encoding verified against
    // `+0x003230e..+0x003238c` (CBV) and `+0x00323b3..+0x0032425` (SRV).
    unsafe {
        let current = *(command_list.add(0x18) as *const *mut u8);
        let finish = *(command_list.add(0x30) as *const *mut u8);
        if current < finish {
            let mut header = *(command_list.add(0x144 + (root_index as usize) * 4) as *const u32);
            if header < 0x4000_0000 {
                *command_list.add(0x140) = 1;
            } else {
                header = adjust_gfx_packet_hdr(header, 0x100, *command_list.add(0x548));
            }
            (current as *mut u32).write(header);
            (current.add(4) as *mut u64).write_unaligned(gpu_va);
            (command_list.add(0x18) as *mut *mut u8).write(current.add(12));
            false
        } else {
            let vt = *(command_list as *const *const usize);
            let transmute_result: SetRootViewVtableFn = mem::transmute(*vt.add(vtable_off / 8));
            transmute_result(command_list, root_index, gpu_va);
            true
        }
    }
}

#[inline(always)]
unsafe fn bind_gfx_descriptor_tables_alt_inner(context: *mut u8, is_dirty: u64, base: usize) {
    // SAFETY: verified instruction-for-instruction against `+0x0032130..+0x0032518`.
    unsafe {
        let pipe = *(context.add(0x12328) as *const *const u8);
        let ring_context = context.add(0x12780);
        let mut command_list = *(context.add(0x127c8) as *const *mut u8);
        if command_list.is_null() {
            let ensure: VoidCtxFn = mem::transmute(base + GFX_ENSURE_CMDLIST_RVA);
            ensure(ring_context);
            command_list = *(context.add(0x127c8) as *const *mut u8);
        }

        // 1. Bind up to 4 graphics root descriptor tables.
        let tables_direct = tables::is_active();
        let stride = *((base + DESC_STRIDE_RVA) as *const u32);
        let ring_base = *((base + RING_BASE_PTR_RVA) as *const u64);
        let gpu_offset = *((base + DESC_GPU_OFFSET_RVA) as *const u64);

        for index in 0..4usize {
            let root_index = *pipe.add(0x50 + index);
            if root_index == 0xff {
                continue;
            }
            let layout = *(pipe.add(0x30 + index * 8) as *const *const u8);
            let persistent = *(context.add(0x32160 + index * 8) as *const u64);
            let table_dirty = ((is_dirty >> index) & 0x1011) != 0;
            let cached = *(context.add(0x32180 + index * 8) as *const u64);

            if table_dirty || cached == 0 {
                let gpu_handle = if persistent != 0 {
                    persistent
                } else {
                    let total = *(layout.add(8) as *const u16) as u32;
                    if total == 0 {
                        continue;
                    }
                    let raw_bytes = total.wrapping_mul(stride);
                    let mut cpu_pointer =
                        ring::bump_alloc_fast_inner(ring_context, raw_bytes, stride, ring_base);
                    if cpu_pointer.is_null() {
                        let slow: RingAllocSlowFn = mem::transmute(base + GFX_ALLOC_SLOW_RVA);
                        cpu_pointer = slow(ring_context, raw_bytes, stride);
                    }
                    if tables_direct {
                        tables::fill_graphics_direct(ring_context, layout, cpu_pointer);
                    } else {
                        let fill: FillTableFn = mem::transmute(base + GFX_TABLE_FILL_RVA);
                        fill(ring_context, layout, cpu_pointer);
                    }
                    (cpu_pointer as u64).wrapping_add(gpu_offset)
                };
                (context.add(0x32180 + index * 8) as *mut u64).write(gpu_handle);
                let ridx = *pipe.add(0x50 + index) as u32;
                emit_gfx_root_table(command_list, ridx, gpu_handle);
            } else if (is_dirty & (1u64 << 16)) != 0 {
                emit_gfx_root_table(command_list, root_index as u32, cached);
            }
        }

        // 2. Graphics root CBVs (bit 36 = 0x24).
        if (is_dirty & (1u64 << 36)) != 0 {
            let mut total = *pipe.add(0x59);
            if total != 0 {
                let mut k = 0usize;
                while k < total as usize {
                    let ridx = (*pipe.add(0x58) as usize + k) as u32;
                    let gpu_va = *(context.add(0xda40 + k * 8) as *const u64);
                    if emit_gfx_root_view(command_list, ridx, gpu_va, 0x160) {
                        total = *pipe.add(0x59);
                    }
                    k += 1;
                }
            }
        }

        // 3. Graphics root SRVs (bit 37 = 0x25).
        if (is_dirty & (1u64 << 37)) != 0 {
            let mut total = *pipe.add(0x5b);
            if total != 0 {
                let mut k = 0usize;
                while k < total as usize {
                    let ridx = (*pipe.add(0x5a) as usize + k) as u32;
                    let gpu_va = *(context.add(0xda80 + k * 8) as *const u64);
                    if emit_gfx_root_view(command_list, ridx, gpu_va, 0x170) {
                        total = *pipe.add(0x5b);
                    }
                    k += 1;
                }
            }
        }

        // 4. Graphics root 32-bit constants (bit 38 = 0x26).
        if (is_dirty & (1u64 << 38)) != 0 {
            let total = *pipe.add(0x57) as u32;
            if total != 0 {
                let ridx = *pipe.add(0x56) as u32;
                let source = context.add(0x47a48) as *const u32;
                let current = *(command_list.add(0x18) as *const *mut u8);
                let finish = *(command_list.add(0x30) as *const *mut u8);
                if current < finish {
                    let mut header = *(command_list.add(0x144 + (ridx as usize) * 4) as *const u32);
                    if header < 0x4000_0000 {
                        *command_list.add(0x140) = 1;
                    } else {
                        let extra = match total {
                            1 => 0,
                            2 => 0x100,
                            4 => 0x200,
                            _ => 0x300,
                        };
                        header = adjust_gfx_packet_hdr(header, extra, *command_list.add(0x548));
                    }
                    let pkt = header.wrapping_add(total.wrapping_sub(1) << 16);
                    (current as *mut u32).write(pkt);
                    ptr::copy_nonoverlapping(source, current.add(4) as *mut u32, total as usize);
                    (command_list.add(0x18) as *mut *mut u8)
                        .write(current.add(4 + (total as usize) * 4));
                } else {
                    let vt = *(command_list as *const *const usize);
                    let set_consts: SetRootConstsVtableFn = mem::transmute(*vt.add(0x140 / 8));
                    set_consts(command_list, ridx, total, source, 0);
                }
            }
        }
    }
}

pub extern "win64" fn recomp_bind_gfx_descriptor_tables_alt(context: *mut u8, is_dirty: u64) {
    let base = IMAGE_BASE.load(Relaxed);
    unsafe { bind_gfx_descriptor_tables_alt_inner(context, is_dirty, base) };
}

// ---------------------------------------------------------------------------
// 3c. `vic_BindDrawVertexStreams` (`+0x0033cc0`, #2 hottest self on render
//     threads): collapses 16 `tls::redirect` thunk calls into a single inline
//     `gs:[0x58]` TLS read and inlines `0x14078b960` (slot lookup),
//     `0x1443a4ab0` (dummy VB singleton), and `0x144f80240` (root CBV0 bind).

type LazyTlsInitFn = unsafe extern "win64" fn();
type MeshCheckReadyFn = unsafe extern "win64" fn(*const u8) -> u8;
type MeshBindGeomFn = unsafe extern "win64" fn(*mut u8, usize);
type MapVertexSlotFn = unsafe extern "win64" fn(u32) -> i32;
type GetDummyVbFn = unsafe extern "win64" fn() -> usize;

#[inline(always)]
unsafe fn clear_vertex_stream_state(context: *mut u8) {
    // SAFETY: exact match to `+0x0033e2b..+0x0033ecc` and `+0x003426b..+0x003430c`.
    unsafe {
        if *(context.add(0x12530) as *const u32) != 0 {
            ptr::write_bytes(context.add(0x12420), 0, 256);
            ptr::write_bytes(context.add(0x12538), 0, 256);
            *context.add(0x12523) |= 0x20;
        }
        (context.add(0x12530) as *mut u32).write(0);
    }
}

#[inline(always)]
unsafe fn bind_root_cbv0_inline(context: *mut u8, mut vptr: u64, size: u32, base: usize) {
    // SAFETY: verified instruction-for-instruction against `FUN_144f80240` (`+0x4f80240`).
    unsafe {
        let previous = *(context.add(0x47a00) as *const usize);
        (context.add(0x47a00) as *mut usize).write(0);
        if previous != 0 {
            let release: ReleaseSlotFn = mem::transmute(base + RELEASE_BOUND_SLOT_RVA);
            release(context, previous);
        }
        let rbase = *((base + ROOT_CBV0_REMAP_BASE_RVA) as *const u64);
        let (difference, borrow) = vptr.overflowing_sub(rbase);
        if !borrow {
            let rend = rbase.wrapping_add(*((base + ROOT_CBV0_REMAP_SIZE_RVA) as *const u64));
            if rend > vptr {
                vptr = difference.wrapping_add(*((base + ROOT_CBV0_REMAP_DST_RVA) as *const u64));
            }
        }
        (context.add(0xda40) as *mut u64).write(vptr);
        (context.add(0xda60) as *mut u64).write(size as u64);
        *context.add(0x24) |= 0x10;
    }
}

#[inline(always)]
unsafe fn map_vertex_slot_inline(stream_id: u32, base: usize) -> i32 {
    // SAFETY: verified against `FUN_14078b960` (`+0x078b960`).
    const TRAP_MASK: u64 = 0x000f_fff0_08cc_c0ee;
    let index = (stream_id & 0xff) as usize;
    unsafe {
        if (TRAP_MASK & (1u64 << (index & 63))) == 0 {
            *((base + MAP_VERTEX_SLOT_TABLE_RVA) as *const i32).add(index)
        } else {
            let map_vertex_slot_fn: MapVertexSlotFn = mem::transmute(base + MAP_VERTEX_SLOT_RVA);
            map_vertex_slot_fn(stream_id)
        }
    }
}

#[inline(always)]
unsafe fn get_dummy_vb_inline(base: usize) -> usize {
    // SAFETY: verified against `FUN_1443a4ab0` (`+0x43a4ab0`).
    unsafe {
        let cached = *((base + DUMMY_VB_GLOBAL_RVA) as *const usize);
        if cached != 0 {
            cached
        } else {
            let initial: GetDummyVbFn = mem::transmute(base + DUMMY_VB_INIT_RVA);
            initial()
        }
    }
}

/// Core implementation of `vic_BindDrawVertexStreams` (`+0x0033cc0`).
#[inline(always)]
unsafe fn bind_draw_vertex_streams_inner(
    geom: *const u8,
    mask_pointer: *const u32,
    base: usize,
) -> u32 {
    // SAFETY: verified instruction-for-instruction against `+0x0033cc0..+0x003445f`.
    unsafe {
        // Single inline TLS lookup + lazy init check (replaces 16 `tls::redirect` calls!).
        let tls = sync::current_title_tls_block();
        if tls.add(0x08).read() == 0 {
            let initial: LazyTlsInitFn = mem::transmute(base + TLS_LAZY_INIT_RVA);
            initial();
        }
        let context_slot = tls.add(0x12a8) as *const *mut u8;
        let mut context = context_slot.read();
        let pipe = *(context.add(0x12328) as *const *const u8);

        let p79 = *pipe.add(0x79);
        if *context.add(0x1237d) != p79 {
            *context.add(0x1237d) = p79;
            let bit18 = u64::from(*context.add(0x123fd) != p79) << 18;
            let dirty_pointer = context.add(0x12520) as *mut u64;
            dirty_pointer.write((dirty_pointer.read() & !0x4_0000u64) | bit18);
        }

        let p8 = *(pipe.add(0x08) as *const *const u8);
        if !p8.is_null()
            && ((*(p8.add(0x50) as *const u64) & 0x0300_0000_0000_0000) == 0x0300_0000_0000_0000)
        {
            // Mesh-shader geometry path (`140033db0..140033f68`).
            let check_ready: MeshCheckReadyFn = mem::transmute(base + MESH_CHECK_READY_RVA);
            if check_ready(*(geom.add(0x40) as *const *const u8)) == 0 {
                return 0;
            }
            if *(context.add(0x12320) as *const usize) != 0 {
                (context.add(0x12320) as *mut usize).write(0);
                *context.add(0x12522) |= 0x80;
            }
            clear_vertex_stream_state(context);

            let vbuf = *(geom.add(0x08) as *const *const u8);
            let vptr = *(vbuf.add(0x18) as *const u64);
            if *(context.add(0xda40) as *const u64) != vptr {
                let stride = ((*(vbuf.add(0x0c) as *const u16)) & 0xfff) as u32;
                let size = stride.wrapping_mul(*(vbuf.add(0x08) as *const u32));
                bind_root_cbv0_inline(context, vptr, size, base);
            }

            let m40 = *(geom.add(0x40) as *const *const *const u8);
            let m28 = *((*(m40)).add(0x28) as *const usize);
            let bind_geom: MeshBindGeomFn = mem::transmute(base + MESH_BIND_GEOM_RVA);
            bind_geom(context_slot.read(), m28);
            return 2;
        }

        // Standard / vertex-pulling geometry path (`140033f6d..14003444c`).
        let pre_notify: LazyTlsInitFn = mem::transmute(base + PRE_DRAW_NOTIFY_RVA);
        pre_notify();
        context = context_slot.read();

        let g10 = *(geom.add(0x10) as *const usize);
        if *(context.add(0x12638) as *const usize) != g10 {
            (context.add(0x12638) as *mut usize).write(g10);
            *context.add(0x12523) |= 0x01;
        }

        let p8 = *(pipe.add(0x08) as *const *const u8);
        if p8.is_null() {
            return 0;
        }
        let vbuf0 = *(geom.add(0x08) as *const *const u8);
        let v40 = *(vbuf0.add(0x40) as *const *const u8);

        if (*p8.add(0x56) & 0x10) != 0 {
            // Vertex-pulling path (`1400341fc..140034368`).
            if *(v40 as *const u32) == 0 {
                return 0;
            }
            if *(context.add(0x12320) as *const usize) != 0 {
                (context.add(0x12320) as *mut usize).write(0);
                *context.add(0x12522) |= 0x80;
            }
            clear_vertex_stream_state(context);

            let vbuf = *(geom.add(0x08) as *const *const u8);
            let vptr = *(vbuf.add(0x18) as *const u64);
            if *(context.add(0xda40) as *const u64) != vptr {
                let stride = ((*(vbuf.add(0x0c) as *const u16)) & 0xfff) as u32;
                let size = stride.wrapping_mul(*(vbuf.add(0x08) as *const u32));
                bind_root_cbv0_inline(context, vptr, size, base);
            }
            return 1;
        }

        // Standard IA vertex stream binding (`140033fd3..140034447`).
        let mut pipe_mask = *(p8.add(0x48) as *const u64);
        let decl = *(geom.add(0x20) as *const *const u8);
        let element_arr = *(decl.add(0x118) as *const *const u32);
        let mut decl_mask = *(decl.add(0x08) as *const u64);

        if *(context.add(0x12320) as *const *const u8) != decl {
            (context.add(0x12320) as *mut *const u8).write(decl);
            *context.add(0x12522) |= 0x80;
        }

        if pipe_mask == 0 || decl_mask == 0 {
            if (*decl.add(0x55) as i8) < 0 {
                (context.add(0x12530) as *mut u32).write(0);
            }
            return 1;
        }

        let mut maximum_slot: i32 = -1;
        let mut bound_mask: u64 = 0;
        let mut element_index: usize = 0;

        loop {
            let stream_id = (*element_arr.add(element_index)) >> 26;
            let current_decl = *(geom.add(0x20) as *const *const u8);
            let slot = if (*current_decl.add(0x55) as i8) < 0 {
                map_vertex_slot_inline(stream_id, base)
            } else {
                element_index as i32
            };

            if slot >= 0 {
                let s = slot as usize;
                let override_mask = *mask_pointer;
                if (override_mask & (1u32 << (stream_id & 31))) != 0 {
                    let dummy_vb = get_dummy_vb_inline(base);
                    let p_vb = context.add(0x12420 + s * 8) as *mut usize;
                    let p_metadata = context.add(0x12538 + s * 8) as *mut u64;
                    if p_vb.read() != dummy_vb || p_metadata.read() != 4 {
                        p_vb.write(dummy_vb);
                        p_metadata.write(4);
                        *context.add(0x12523) |= 0x20;
                    }
                    (context.add(0x12530) as *mut u32).write((slot + 1) as u32);
                } else if *v40.add(0x104 + stream_id as usize) != 0 {
                    let stride_b = *v40.add(0xd0 + stream_id as usize) as u64;
                    let off_u32 = *(v40.add((stream_id as usize) * 4) as *const u32) as u64;
                    let packed = (off_u32 << 32) | stride_b;
                    let vb_pointer = *(geom.add(0x08) as *const usize);
                    let p_vb = context.add(0x12420 + s * 8) as *mut usize;
                    let p_metadata = context.add(0x12538 + s * 8) as *mut u64;
                    if p_vb.read() != vb_pointer || p_metadata.read() != packed {
                        p_vb.write(vb_pointer);
                        p_metadata.write(packed);
                        *context.add(0x12523) |= 0x20;
                    }
                    (context.add(0x12530) as *mut u32).write((slot + 1) as u32);
                } else {
                    let p_vb = context.add(0x12420 + s * 8) as *mut usize;
                    if p_vb.read() != 0 {
                        p_vb.write(0);
                        (context.add(0x12538 + s * 8) as *mut u64).write(0);
                        *context.add(0x12523) |= 0x20;
                    }
                    (context.add(0x12530) as *mut u32).write(slot as u32);
                }
                bound_mask |= 1u64 << (s & 63);
            }

            let shift = decl_mask.trailing_zeros().wrapping_add(1);
            if maximum_slot <= slot {
                maximum_slot = slot;
            }
            pipe_mask = pipe_mask.wrapping_shr(shift);
            if pipe_mask == 0 {
                break;
            }
            decl_mask = decl_mask.wrapping_shr(shift);
            element_index += 1;
            if decl_mask == 0 {
                break;
            }
        }

        let end_decl = *(geom.add(0x20) as *const *const u8);
        if (*end_decl.add(0x55) as i8) < 0 {
            let final_count = if maximum_slot >= 0 {
                let limit = (maximum_slot + 1) as usize;
                for index in 0..limit {
                    if (bound_mask & (1u64 << (index & 63))) == 0 {
                        let dummy_vb = get_dummy_vb_inline(base);
                        let p_vb = context.add(0x12420 + index * 8) as *mut usize;
                        let p_metadata = context.add(0x12538 + index * 8) as *mut u64;
                        if p_vb.read() != dummy_vb || p_metadata.read() != 4 {
                            p_vb.write(dummy_vb);
                            p_metadata.write(4);
                            *context.add(0x12523) |= 0x20;
                        }
                        (context.add(0x12530) as *mut u32).write((index + 1) as u32);
                    }
                }
                limit as u32
            } else {
                0
            };
            (context.add(0x12530) as *mut u32).write(final_count);
        }

        1
    }
}

pub extern "win64" fn recomp_bind_draw_vertex_streams(
    geom: *const u8,
    mask_pointer: *const u32,
) -> u32 {
    let base = IMAGE_BASE.load(Relaxed);
    unsafe { bind_draw_vertex_streams_inner(geom, mask_pointer, base) }
}

// ---------------------------------------------------------------------------
// 4. `vic_IndirectDrawDispatch` (`+0x4e33e10`) &
//    `vic_IndirectDrawOffset` (`+0x555e800`) — hot render-thread ExecuteIndirect
//    frontends (#5 & #11 on render threads).

type DirtyCbFn = unsafe extern "win64" fn(*mut u8, u64, usize);
type FlushStateFn = unsafe extern "win64" fn(*mut u8, u64);
type ExecuteIndirectVtableFn =
    unsafe extern "win64" fn(*mut u8, *const u8, u32, usize, u64, usize, u64);

const DIRTY_MASK_LO: u64 = 0x0000_03ff_fffd_ffff;
const DIRTY_MASK_HI: u64 = 0x0000_0372_0002_f0ff;
const DIRTY_TABLE_BITS: u64 = 0x0000_0070_0000_f0ff;

/// Shared state-flush prefix for `+0x4e33e10` and `+0x555e800`.
/// Replaces both `LOCK CMPXCHG` retry loops (`+0x4000000` / `-0x4000000`) with
/// single `fetch_add` / `fetch_sub` (`LOCK XADD`) instructions.
#[inline(always)]
unsafe fn indirect_draw_flush_prefix(context: *mut u8, base: usize) -> *mut u8 {
    // SAFETY: offsets verified directly against `+0x4e33e10` and `+0x555e800`.
    unsafe {
        let ring_context = context.add(0x12780);
        let mut command_list = *(context.add(0x127c8) as *const *mut u8);
        if command_list.is_null() {
            let ensure: VoidCtxFn = mem::transmute(base + GFX_ENSURE_CMDLIST_RVA);
            ensure(ring_context);
            command_list = *(context.add(0x127c8) as *const *mut u8);
        }

        let d0 = *(context.add(0x20) as *const u64);
        let current_low = *(context.add(0x12520) as *const u64);
        let current_high = *(context.add(0x12528) as *const u64);
        let merged_low = (d0 & DIRTY_MASK_LO) | current_low;
        let merged_high = (d0 & DIRTY_MASK_HI) | current_high;
        (context.add(0x12520) as *mut u64).write(merged_low);
        (context.add(0x12528) as *mut u64).write(merged_high);
        (context.add(0x20) as *mut u64).write(0);

        let mut flush_bits = merged_low;
        if (merged_low & 0x0000_0300_0000_0000) != 0 {
            let cb_address = *(context.add(0x122c0) as *const usize);
            if cb_address != 0 {
                let ref_atomic = &*(*(context.add(0x12198) as *const *const AtomicU32));
                ref_atomic.fetch_add(0x0400_0000, AcqRel);
                let dirty_cb_fn: DirtyCbFn = mem::transmute(cb_address);
                let user = *(context.add(0x122c8) as *const usize);
                dirty_cb_fn(context, merged_low, user);
                ref_atomic.fetch_sub(0x0400_0000, AcqRel);
                flush_bits = *(context.add(0x12520) as *const u64);
            }
        }

        if (flush_bits & !DIRTY_TABLE_BITS) != 0 {
            let d1 = *(context.add(0x20) as *const u64);
            (context.add(0x20) as *mut u64).write(0);
            let p_high = context.add(0x12528) as *mut u64;
            p_high.write(p_high.read() | d1);
            (context.add(0x12520) as *mut u64).write(0);
            let full_flush: FlushStateFn = mem::transmute(base + FLUSH_STATE_FULL_RVA);
            full_flush(context, flush_bits | d1);
        } else if flush_bits != 0 {
            let d1 = *(context.add(0x20) as *const u64);
            (context.add(0x20) as *mut u64).write(0);
            let p_high = context.add(0x12528) as *mut u64;
            p_high.write(p_high.read() | d1);
            (context.add(0x12520) as *mut u64).write(0);
            bind_gfx_descriptor_tables_alt_inner(context, flush_bits | d1, base);
        }

        if (merged_low & DIRTY_TABLE_BITS) != 0 {
            let p_high = context.add(0x12528) as *mut u64;
            p_high.write(p_high.read() | DIRTY_TABLE_BITS);
        }

        *context.add(0x121a4) = 1;
        let pre_bind: VoidCtxFn = mem::transmute(base + GFX_PRE_BIND_RVA);
        pre_bind(ring_context);
        command_list
    }
}

/// Replacement for `FUN_144e33e10` (`+0x4e33e10`).
pub extern "win64" fn recomp_indirect_draw_dispatch(
    context: *mut u8,
    argument_obj: *const u8,
    extra_off: u32,
) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x4e33e10` lines `144e33f4d..144e33ffc`.
    unsafe {
        let command_list = indirect_draw_flush_prefix(context, base);
        if *(context.add(0x32148) as *const usize) != 0 {
            let argument_buffer = *(argument_obj.add(0x20) as *const usize);
            let flag_bits = *(argument_obj.add(0x10) as *const u16);
            let base_off = if (flag_bits & 0x2040) != 0 {
                *(argument_obj.add(0x14) as *const u32)
            } else {
                0
            };
            let argument_offset = base_off.wrapping_add(extra_off) as u64;
            let command_signature = *((base + INDIRECT_CMD_SIG_RVA) as *const *const u8);
            let vt = *(command_list as *const *const usize);
            let exec_ind: ExecuteIndirectVtableFn = mem::transmute(*vt.add(0x1e8 / 8));
            exec_ind(
                command_list,
                command_signature,
                1,
                argument_buffer,
                argument_offset,
                0,
                0,
            );
        }
    }
}

/// Replacement for `FUN_14555e800` (`+0x555e800`).
pub extern "win64" fn recomp_indirect_draw_offset(context: *mut u8, pointer: u64) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x555e800` lines `14555e93c..14555e97c`.
    unsafe {
        let command_list = indirect_draw_flush_prefix(context, base);
        if *(context.add(0x32148) as *const usize) != 0 {
            let heap_base = *((base + HEAP_BASE_PTR_RVA) as *const u64);
            let argument_offset = pointer.wrapping_sub(heap_base);
            let argument_buffer = *((base + INDIRECT_ARG_BUF_RVA) as *const usize);
            let command_signature = *((base + INDIRECT_CMD_SIG_RVA) as *const *const u8);
            let vt = *(command_list as *const *const usize);
            let exec_ind: ExecuteIndirectVtableFn = mem::transmute(*vt.add(0x1e8 / 8));
            exec_ind(
                command_list,
                command_signature,
                1,
                argument_buffer,
                argument_offset,
                0,
                0,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Installation.

#[cfg(windows)]
pub(crate) unsafe fn apply(base: usize, size: usize, pool: &mut super::DetourPool) -> usize {
    IMAGE_BASE.store(base, Relaxed);

    let targets = [
        FunctionTarget {
            name: "vic_BindShaderMaterialParams",
            offset: BIND_SHADER_PARAMS_RVA,
            prologue: BIND_SHADER_PARAMS_PROLOGUE,
            replacement: recomp_bind_shader_material_params as *const () as usize,
        },
        FunctionTarget {
            name: "vic_ClearBoundDescriptorSlots",
            offset: CLEAR_BOUND_SLOTS_RVA,
            prologue: CLEAR_BOUND_SLOTS_PROLOGUE,
            replacement: recomp_clear_bound_descriptor_slots as *const () as usize,
        },
        FunctionTarget {
            name: "vic_BindGraphicsDescriptorTables",
            offset: BIND_GFX_TABLES_RVA,
            prologue: BIND_GFX_TABLES_PROLOGUE,
            replacement: recomp_bind_gfx_descriptor_tables as *const () as usize,
        },
        FunctionTarget {
            name: "vic_BindComputeDescriptorTables",
            offset: BIND_CMP_TABLES_RVA,
            prologue: BIND_CMP_TABLES_PROLOGUE,
            replacement: recomp_bind_cmp_descriptor_tables as *const () as usize,
        },
        FunctionTarget {
            name: "vic_BindGraphicsDescriptorTablesAlt",
            offset: BIND_GFX_TABLES_ALT_RVA,
            prologue: BIND_GFX_TABLES_ALT_PROLOGUE,
            replacement: recomp_bind_gfx_descriptor_tables_alt as *const () as usize,
        },
        FunctionTarget {
            name: "vic_BindDrawVertexStreams",
            offset: BIND_DRAW_VERTEX_STREAMS_RVA,
            prologue: BIND_DRAW_VERTEX_STREAMS_PROLOGUE,
            replacement: recomp_bind_draw_vertex_streams as *const () as usize,
        },
        FunctionTarget {
            name: "vic_IndirectDrawDispatch",
            offset: INDIRECT_DRAW_DISPATCH_RVA,
            prologue: INDIRECT_DRAW_DISPATCH_PROLOGUE,
            replacement: recomp_indirect_draw_dispatch as *const () as usize,
        },
        FunctionTarget {
            name: "vic_IndirectDrawOffset",
            offset: INDIRECT_DRAW_OFFSET_RVA,
            prologue: INDIRECT_DRAW_OFFSET_PROLOGUE,
            replacement: recomp_indirect_draw_offset as *const () as usize,
        },
    ];

    let mut replaced = 0usize;
    for t in &targets {
        if super::bridge::recomp_owns(t.offset) {
            tracing::info!(
                func = t.name,
                offset = format_args!("{:#x}", t.offset),
                "surgical recomp [render]: entry owned by sga record, skipped"
            );
            continue;
        }
        let status = unsafe { super::install_detour(base, size, pool, t) };
        match status {
            RecompStatus::Done => {
                replaced += 1;
                tracing::info!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    "surgical recomp [render]: replaced"
                );
            }
            RecompStatus::Differs => {
                tracing::warn!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    "surgical recomp [render]: prologue differs, skipped"
                );
            }
            RecompStatus::Failed(why) => {
                tracing::warn!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    why,
                    "surgical recomp [render]: detour install failed"
                );
            }
        }
    }
    replaced
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static RELEASED: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    unsafe extern "win64" fn record_release(_ctx: *mut u8, value: usize) {
        RELEASED.lock().unwrap().push(value);
    }

    #[test]
    fn clear_slots_avx2_and_scalar_preserve_exact_order_and_zero_all() {
        let mut context_words = vec![0u64; (CLEAR_SLOTS_END + 64) / 8];
        let context = context_words.as_mut_ptr() as *mut u8;
        let base_pointer = unsafe { context.add(CLEAR_SLOTS_START) as *mut usize };
        let indices = [0usize, 3, 4, 17, 407, 408, 1025, CLEAR_SLOTS_COUNT - 1];
        for (index, &idx) in indices.iter().enumerate() {
            unsafe { base_pointer.add(idx).write(0x1000 + index) };
        }

        RELEASED.lock().unwrap().clear();
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe { clear_slots_avx2(context, record_release) };
        } else {
            unsafe { clear_slots_scalar(context, record_release) };
        }

        let released = RELEASED.lock().unwrap().clone();
        let expected: Vec<usize> = (0..indices.len()).map(|index| 0x1000 + index).collect();
        assert_eq!(released, expected);
        for index in 0..CLEAR_SLOTS_COUNT {
            assert_eq!(unsafe { base_pointer.add(index).read() }, 0);
        }
    }

    static RELEASED_AVX512: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    unsafe extern "win64" fn record_release_avx512(_ctx: *mut u8, value: usize) {
        RELEASED_AVX512.lock().unwrap().push(value);
    }

    /// AVX-512 equivalence: the 8-pointers-per-`_mm512_loadu_si512` path must
    /// release slots in exactly the same ascending order as AVX2/scalar and
    /// invalidate all slots.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn clear_slots_avx512_matches_scalar_exact_order_and_zero_all() {
        if !std::arch::is_x86_feature_detected!("avx512f") {
            eprintln!("skipping clear_slots_avx512 equivalence test: CPU lacks avx512f");
            return;
        }
        let mut context_words = vec![0u64; (CLEAR_SLOTS_END + 64) / 8];
        let context = context_words.as_mut_ptr() as *mut u8;
        let base_pointer = unsafe { context.add(CLEAR_SLOTS_START) as *mut usize };
        // Spans a fully-populated 8-lane group (40..=47), adjacent lanes, a
        // sparse middle region and the very last slot.
        let indices = [
            0usize,
            3,
            4,
            17,
            40,
            41,
            42,
            43,
            44,
            45,
            46,
            47,
            407,
            408,
            1025,
            CLEAR_SLOTS_COUNT - 1,
        ];
        let expected: Vec<usize> = (0..indices.len()).map(|index| 0x1000 + index).collect();
        let refill = |base_pointer: *mut usize| {
            for (index, &idx) in indices.iter().enumerate() {
                unsafe { base_pointer.add(idx).write(0x1000 + index) };
            }
        };

        // Scalar reference order.
        refill(base_pointer);
        RELEASED_AVX512.lock().unwrap().clear();
        unsafe { clear_slots_scalar(context, record_release_avx512) };
        let scalar_released = RELEASED_AVX512.lock().unwrap().clone();
        assert_eq!(scalar_released, expected, "scalar release order");
        for index in 0..CLEAR_SLOTS_COUNT {
            assert_eq!(unsafe { base_pointer.add(index).read() }, 0);
        }

        // AVX-512 must reproduce the exact same order and invalidation.
        refill(base_pointer);
        RELEASED_AVX512.lock().unwrap().clear();
        unsafe { clear_slots_avx512(context, record_release_avx512) };
        let avx512_released = RELEASED_AVX512.lock().unwrap().clone();
        assert_eq!(avx512_released, expected, "avx512 release order");
        for index in 0..CLEAR_SLOTS_COUNT {
            assert_eq!(unsafe { base_pointer.add(index).read() }, 0);
        }

        // A second pass over the already-zeroed array must release nothing.
        RELEASED_AVX512.lock().unwrap().clear();
        unsafe { clear_slots_avx512(context, record_release_avx512) };
        assert!(RELEASED_AVX512.lock().unwrap().is_empty());
    }

    #[test]
    fn gfx_packet_hdr_adjustment_matches_title_rules() {
        // Below 0xe100 with stage flag bits (&3) set -> +0x400.
        assert_eq!(adjust_gfx_packet_hdr(0xc000_d000, 0, 1), 0xc000_d400);
        assert_eq!(adjust_gfx_packet_hdr(0xc000_d000, 0x100, 2), 0xc000_d500);
        // Stage flags clear -> no +0x400.
        assert_eq!(adjust_gfx_packet_hdr(0xc000_d000, 0, 0), 0xc000_d000);
        assert_eq!(adjust_gfx_packet_hdr(0xc000_d000, 0x100, 0x04), 0xc000_d100);
        // At or above 0xe100 -> no +0x400 even with stage flags set.
        assert_eq!(adjust_gfx_packet_hdr(0xc000_e100, 0, 3), 0xc000_e100);
        assert_eq!(adjust_gfx_packet_hdr(0xc000_e000, 0x100, 3), 0xc000_e100);
    }
}
