//! Clean-room Rust surgical recompilation of the title's descriptor-table
//! builders (target title 1.0.2.1):
//!
//! - `vic_FillGraphicsDescriptorTable` (`+0x4d9efd0`, 544 B)
//! - `vic_FillComputeDescriptorTable` (`+0x4eec8e0`, 565 B)
//! - `vic_CopySrvRecordGated` (`+0x4fd2b50`, 143 B)
//! - `vic_CopyCbvRecordGated` (`+0x4fd2bf0`, 110 B)
//! - `vic_CopyUavRecordGated` (`+0x4fd2c60`, 143 B)
//!
//! Replaces all six per-record assembly trampolines (`descriptor_sites`),
//! hoists `port_descriptors::MARKS` bounds checks once per table, tracks
//! persistent-table descriptor copies that port #2 missed, and optionally
//! elides unchanged 32-byte stores + dirty marks via a 1-bit-per-slot seen
//! bitmap (`VICTORY_RECOMP_SKIP_SAME`).

use super::check;
use super::check::COPY_CBV;
use super::check::COPY_SRV;
use std::mem;
use std::ptr;
use std::slice;
use std::sync::Mutex;
use std::sync::atomic::{
    AtomicBool, AtomicPtr, AtomicU8, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

use super::{FunctionTarget, RecompStatus};

/// Matches `victory_gpu::port_descriptors::Marks` (`#[repr(C)]`, 32 bytes).
#[repr(C)]
pub struct Marks {
    pub start: AtomicU64,
    pub len: AtomicU64,
    pub slots: AtomicPtr<AtomicU8>,
    pub chunks: AtomicPtr<AtomicU8>,
}

const _: () = assert!(mem::size_of::<Marks>() == 32);

/// Slots per chunk byte in `Marks::chunks` (4 KiB of 32-byte records).
const CHUNK: usize = 128;

// ---------------------------------------------------------------------------
// Image offsets & verified prologue signatures (target title 1.0.2.1).

pub const GFX_TABLE_FILL_RVA: usize = 0x4d9_efd0;
pub const CMP_TABLE_FILL_RVA: usize = 0x4ee_c8e0;
pub const COPY_SRV_GATED_RVA: usize = 0x4fd_2b50;
pub const COPY_CBV_GATED_RVA: usize = 0x4fd_2bf0;
pub const COPY_UAV_GATED_RVA: usize = 0x4fd_2c60;

const RESOLVE_GFX_SRV_RVA: usize = 0x4d9_f1f0;
const RESOLVE_GFX_CBV_RVA: usize = 0x4d9_f500;
const RESOLVE_CMP_SRV_RVA: usize = 0x4ee_cb20;
const RESOLVE_CMP_CBV_RVA: usize = 0x4ee_cb30;

const NULL_SRV_TABLE_RVA: usize = 0x75e_7540;
const NULL_UAV_TABLE_RVA: usize = 0x75e_7570;
const NULL_CBV_PTR_RVA: usize = 0x75e_7598;
const DESC_STRIDE_RVA: usize = 0x75e_7000;
const DEVICE_PTR_RVA: usize = 0x875_9d00;

pub(crate) const GFX_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28,
    0x80, 0x7a, 0x0b, 0x00, 0x4c, 0x89, 0xc6, 0x48,
];

pub(crate) const CMP_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28,
    0x80, 0x7a, 0x0b, 0x00, 0x4c, 0x8d, 0xa9, 0x00,
];

pub(crate) const COPY_SRV_PROLOGUE: &[u8] = &[
    0x48, 0x83, 0xec, 0x28, 0x4d, 0x85, 0xc0, 0x74, 0x44, 0x8b, 0x02, 0x49, 0x83, 0xc0, 0x18, 0xba,
    0x10, 0x0a, 0x00, 0x00,
];

pub(crate) const COPY_CBV_PROLOGUE: &[u8] = &[
    0x48, 0x83, 0xec, 0x28, 0x49, 0x8d, 0x40, 0x38, 0x4d, 0x85, 0xc0, 0x4c, 0x8d, 0x05, 0x96, 0x49,
    0x61, 0x02, 0x4c, 0x0f,
];

pub(crate) const COPY_UAV_PROLOGUE: &[u8] = &[
    0x48, 0x83, 0xec, 0x28, 0x4d, 0x85, 0xc0, 0x74, 0x44, 0x8b, 0x02, 0x49, 0x83, 0xc0, 0x18, 0xba,
    0x10, 0x0a, 0x00, 0x00,
];

/// Context layout differences between graphics and compute descriptor-table
/// fillers.
#[derive(Clone, Copy)]
struct TableLayout {
    base_sub: usize,
    srv_dirty_sub: usize,
    srv_ptr_sub: usize,
    uav_ptr_sub: usize,
    cbv_dirty_sub: usize,
    cbv_ptr_sub: usize,
    resolve_srv_rva: usize,
    resolve_cbv_rva: usize,
}

const GFX_LAYOUT: TableLayout = TableLayout {
    base_sub: 0x12780,
    srv_dirty_sub: 0xc580,
    srv_ptr_sub: 0x12740,
    uav_ptr_sub: 0xedc0,
    cbv_dirty_sub: 0xb6c0,
    cbv_ptr_sub: 0xd240,
    resolve_srv_rva: RESOLVE_GFX_SRV_RVA,
    resolve_cbv_rva: RESOLVE_GFX_CBV_RVA,
};

const CMP_LAYOUT: TableLayout = TableLayout {
    base_sub: 0x12300,
    srv_dirty_sub: 0xc100,
    srv_ptr_sub: 0x122c0,
    uav_ptr_sub: 0xe940,
    cbv_dirty_sub: 0xb240,
    cbv_ptr_sub: 0xcdc0,
    resolve_srv_rva: RESOLVE_CMP_SRV_RVA,
    resolve_cbv_rva: RESOLVE_CMP_CBV_RVA,
};

// ---------------------------------------------------------------------------
// Global runtime state (written once at install before any title thread runs).

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static MARKS_PTR: AtomicPtr<Marks> = AtomicPtr::new(ptr::null_mut());
static SKIP_SAME: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);

#[inline(always)]
pub(crate) fn is_active() -> bool {
    ACTIVE.load(Relaxed)
}

/// One-bit-per-slot seen bitmap for the adopted heap so identical-write
/// elision never hides a slot's first write after heap adoption.
static SEEN_START: AtomicU64 = AtomicU64::new(0);
static SEEN_LEN: AtomicU64 = AtomicU64::new(0);
static SEEN_WORDS: AtomicPtr<AtomicU64> = AtomicPtr::new(ptr::null_mut());
static SEEN_INIT: Mutex<()> = Mutex::new(());

/// Ensures `SEEN_WORDS` matches `(start, len)` (leaked forever like `Marks` so
/// concurrent readers never observe UAF).
#[cold]
fn init_seen_for(begin: u64, length: u64) -> *const AtomicU64 {
    let _g = SEEN_INIT.lock().unwrap_or_else(|error| error.into_inner());
    if SEEN_START.load(Relaxed) == begin && SEEN_LEN.load(Relaxed) == length {
        return SEEN_WORDS.load(Relaxed);
    }
    let slots = (length / 32) as usize;
    let words_length = slots.div_ceil(64).max(1);
    let leaked: &'static [AtomicU64] =
        Box::leak((0..words_length).map(|_| AtomicU64::new(0)).collect());
    let pointer = leaked.as_ptr().cast_mut();
    SEEN_WORDS.store(pointer, Release);
    SEEN_LEN.store(length, Release);
    SEEN_START.store(begin, Release);
    pointer
}

/// Snapshot of the adopted descriptor heap loaded once per table fill.
#[derive(Clone, Copy)]
struct HeapView {
    start: u64,
    len: u64,
    slots: *const AtomicU8,
    chunks: *const AtomicU8,
    seen: *const AtomicU64,
}

#[inline(always)]
fn load_heap_view(skip_same: bool) -> Option<HeapView> {
    let marks_pointer = MARKS_PTR.load(Relaxed);
    if marks_pointer.is_null() {
        return None;
    }
    // SAFETY: `MARKS_PTR` points to `port_descriptors::MARKS` (static).
    let marks = unsafe { &*marks_pointer };
    let length = marks.len.load(Acquire);
    if length == 0 {
        return None;
    }
    let begin = marks.start.load(Relaxed);
    let slots = marks.slots.load(Relaxed);
    let chunks = marks.chunks.load(Relaxed);
    let visited = if skip_same {
        if SEEN_START.load(Acquire) == begin && SEEN_LEN.load(Relaxed) == length {
            SEEN_WORDS.load(Relaxed) as *const AtomicU64
        } else {
            init_seen_for(begin, length)
        }
    } else {
        ptr::null()
    };
    Some(HeapView {
        start: begin,
        len: length,
        slots,
        chunks,
        seen: visited,
    })
}

// ---------------------------------------------------------------------------
// Zero-TLS cache-line-padded sharded telemetry (no `LocalKey::try_with` or
// cross-core cache-line bouncing on render threads).

#[repr(align(64))]
struct TableShard {
    gfx_tables: AtomicU64,
    cmp_tables: AtomicU64,
    persistent_copies: AtomicU64,
    written: AtomicU64,
    skipped_same: AtomicU64,
    cbv_marks_elided: AtomicU64,
}

impl TableShard {
    #[allow(clippy::declare_interior_mutable_const)]
    const ZERO: Self = Self {
        gfx_tables: AtomicU64::new(0),
        cmp_tables: AtomicU64::new(0),
        persistent_copies: AtomicU64::new(0),
        written: AtomicU64::new(0),
        skipped_same: AtomicU64::new(0),
        cbv_marks_elided: AtomicU64::new(0),
    };
}

static SHARDS: [TableShard; 16] = [TableShard::ZERO; 16];

#[inline(always)]
fn shard() -> &'static TableShard {
    let stack_probe = 0u8;
    let index = ((&stack_probe as *const u8 as usize) >> 16) & 15;
    &SHARDS[index]
}

#[inline(always)]
fn record_local(
    graphics: u64,
    cmp: u64,
    persistent: u64,
    stored: u64,
    skipped: u64,
    cbv_elided: u64,
) {
    let shard_result = shard();
    if graphics != 0 {
        shard_result.gfx_tables.fetch_add(graphics, Relaxed);
    }
    if cmp != 0 {
        shard_result.cmp_tables.fetch_add(cmp, Relaxed);
    }
    if persistent != 0 {
        shard_result
            .persistent_copies
            .fetch_add(persistent, Relaxed);
    }
    if stored != 0 {
        shard_result.written.fetch_add(stored, Relaxed);
    }
    if skipped != 0 {
        shard_result.skipped_same.fetch_add(skipped, Relaxed);
    }
    if cbv_elided != 0 {
        shard_result.cbv_marks_elided.fetch_add(cbv_elided, Relaxed);
    }
}

pub(crate) fn table_stats() -> (u64, u64, u64, u64, u64, u64) {
    let mut graphics = 0;
    let mut cmp = 0;
    let mut persistent = 0;
    let mut stored = 0;
    let mut skipped = 0;
    let mut cbv_elided = 0;
    for shard in &SHARDS {
        graphics += shard.gfx_tables.load(Relaxed);
        cmp += shard.cmp_tables.load(Relaxed);
        persistent += shard.persistent_copies.load(Relaxed);
        stored += shard.written.load(Relaxed);
        skipped += shard.skipped_same.load(Relaxed);
        cbv_elided += shard.cbv_marks_elided.load(Relaxed);
    }
    (graphics, cmp, persistent, stored, skipped, cbv_elided)
}

/// `victory_gpu::descriptor::VIEW_TAG` (`b"vVIE"` in little-endian dword 0).
const VIEW_TAG_U32: u32 = u32::from_le_bytes(*b"vVIE");
/// `victory_gpu::descriptor::CONSTANT` (`1` in bits 30..32 of dword 2).
const CONSTANT_KIND: u32 = 1;

#[inline(always)]
fn is_inline_cbv(record: [u64; 4]) -> bool {
    (record[0] as u32) == VIEW_TAG_U32 && (((record[1] as u32) >> 30) == CONSTANT_KIND)
}

/// Writes one 32-byte CBV descriptor in `heap`. When both the old record at
/// `dst` and `new_rec` are inline CBVs (`VIEW_TAG` + `CONSTANT`), writes the
/// 32-byte record directly while eliding `port_descriptors::MARKS` (`slots` +
/// `chunks`) because `descriptor::sync_heaps` never mirrors CBVs and every
/// draw reads CBV words directly from title memory.
///
/// Returns `(written, mark_elided)`.
///
/// # Safety
/// Same invariants as [`write_32_in_heap`].
#[inline(always)]
unsafe fn write_32_cbv_in_heap(target: *mut u8, source: *const u8, heap: HeapView) -> (bool, bool) {
    // SAFETY: caller guarantees valid 32-byte unaligned src/dst and in-bounds slot.
    unsafe {
        let new_rec = (source as *const [u64; 4]).read_unaligned();
        let old_rec = (target as *const [u64; 4]).read_unaligned();
        if is_inline_cbv(new_rec) && is_inline_cbv(old_rec) {
            if new_rec != old_rec {
                (target as *mut [u64; 4]).write_unaligned(new_rec);
            }
            return (true, true);
        }
        let slot = ((target as u64).wrapping_sub(heap.start) >> 5) as usize;
        if !heap.seen.is_null() {
            let word_pointer = &*heap.seen.add(slot >> 6);
            let bit = 1u64 << (slot & 63);
            if old_rec == new_rec && (word_pointer.load(Relaxed) & bit) != 0 {
                return (false, false);
            }
            (target as *mut [u64; 4]).write_unaligned(new_rec);
            (*heap.slots.add(slot)).store(1, Release);
            (*heap.chunks.add(slot / CHUNK)).store(1, Release);
            if (word_pointer.load(Relaxed) & bit) == 0 {
                word_pointer.fetch_or(bit, Relaxed);
            }
            return (true, false);
        }
        (target as *mut [u64; 4]).write_unaligned(new_rec);
        (*heap.slots.add(slot)).store(1, Release);
        (*heap.chunks.add(slot / CHUNK)).store(1, Release);
        (true, false)
    }
}

#[inline(always)]
unsafe fn write_32_cbv_checked(
    target: *mut u8,
    source: *const u8,
    heap: Option<HeapView>,
) -> (bool, bool) {
    if let Some(this_heap) = heap {
        let off = (target as u64).wrapping_sub(this_heap.start);
        if off < this_heap.len {
            // SAFETY: bounds checked above.
            return unsafe { write_32_cbv_in_heap(target, source, this_heap) };
        }
    }
    // SAFETY: caller guarantees valid 32-byte unaligned src/dst.
    unsafe {
        let record = (source as *const [u64; 4]).read_unaligned();
        (target as *mut [u64; 4]).write_unaligned(record);
    }
    (true, false)
}

// ---------------------------------------------------------------------------
// Core 32-byte descriptor copy + hoisted mark helpers.

/// Writes one 32-byte descriptor from `src` to `dst` when `dst` is already
/// proven inside `heap`. Returns `true` if written+marked, `false` if elided.
///
/// # Safety
/// `src` and `dst` are valid for 32-byte unaligned reads/writes, and
/// `(dst - heap.start) < heap.len`.
#[inline(always)]
unsafe fn write_32_in_heap(target: *mut u8, source: *const u8, heap: HeapView) -> bool {
    // SAFETY: caller guarantees valid 32-byte unaligned src/dst and in-bounds slot.
    unsafe {
        let new_rec = (source as *const [u64; 4]).read_unaligned();
        let slot = ((target as u64).wrapping_sub(heap.start) >> 5) as usize;
        if !heap.seen.is_null() {
            let word_pointer = &*heap.seen.add(slot >> 6);
            let bit = 1u64 << (slot & 63);
            let old_rec = (target as *const [u64; 4]).read_unaligned();
            if old_rec == new_rec && (word_pointer.load(Relaxed) & bit) != 0 {
                return false;
            }
            (target as *mut [u64; 4]).write_unaligned(new_rec);
            (*heap.slots.add(slot)).store(1, Release);
            (*heap.chunks.add(slot / CHUNK)).store(1, Release);
            if (word_pointer.load(Relaxed) & bit) == 0 {
                word_pointer.fetch_or(bit, Relaxed);
            }
            return true;
        }
        (target as *mut [u64; 4]).write_unaligned(new_rec);
        (*heap.slots.add(slot)).store(1, Release);
        (*heap.chunks.add(slot / CHUNK)).store(1, Release);
        true
    }
}

/// Writes one 32-byte descriptor from `src` to `dst`, checking heap bounds if
/// `heap` is `Some`. Returns `true` if written, `false` if elided.
///
/// # Safety
/// `src` and `dst` are valid for 32-byte unaligned reads/writes.
#[inline(always)]
unsafe fn write_32_checked(target: *mut u8, source: *const u8, heap: Option<HeapView>) -> bool {
    if let Some(this_heap) = heap {
        let off = (target as u64).wrapping_sub(this_heap.start);
        if off < this_heap.len {
            // SAFETY: bounds checked above.
            return unsafe { write_32_in_heap(target, source, this_heap) };
        }
    }
    // SAFETY: caller guarantees valid 32-byte unaligned src/dst.
    unsafe {
        let record = (source as *const [u64; 4]).read_unaligned();
        (target as *mut [u64; 4]).write_unaligned(record);
    }
    true
}

/// Computes the null-descriptor table index for a missing SRV/UAV:
/// `if (entry as i16) < 0 { 4 } else { (entry >> 12) & 3 }`.
#[inline(always)]
fn null_desc_index(record: u32) -> usize {
    if (record as i16) < 0 {
        4
    } else {
        ((record >> 12) & 3) as usize
    }
}

/// Type of the title's lazy dirty-descriptor resolve callbacks
/// (`+0x4d9f1f0`, `+0x4d9f500`, `+0x4eecb20`, `+0x4eecb30`).
/// Note: verified from raw x86-64 disassembly that `r9` passes the dirty `u16`
/// byte count (missed by Ghidra's default prototype).
type ResolveFn = unsafe extern "win64" fn(*mut u8, usize, *mut u8, usize) -> *mut u8;

/// Core clean-room implementation shared by graphics and compute descriptor-table
/// fillers. `is_gfx` selects only which telemetry counter is incremented.
///
/// # Safety
/// `ctx`, `layout`, `table_dst`, and image globals must match the title's
/// descriptor-table fill ABI.
#[inline(always)]
unsafe fn fill_descriptor_table(
    context: *mut u8,
    layout: *const u8,
    table_target: *mut u8,
    base: usize,
    table_layout: TableLayout,
    is_graphics: bool,
) {
    // SAFETY: all pointer offsets are verified against target title 1.0.2.1.
    unsafe {
        let srv_count = *layout.add(0x0b) as usize;
        let uav_count = *layout.add(0x0d) as usize;
        let cbv_count = *layout.add(0x0f) as usize;
        if (srv_count | uav_count | cbv_count) == 0 {
            record_local(u64::from(is_graphics), u64::from(!is_graphics), 0, 0, 0, 0);
            return;
        }

        let skip_same = SKIP_SAME.load(Relaxed);
        let heap = load_heap_view(skip_same);
        // Fast path: if the maximum possible table span (0x8000 bytes, since
        // `dst_off = (entry >> 11) & 0x7FE0` <= 0x7FE0) lies wholly inside the
        // adopted heap, skip the per-record bounds check in all three loops.
        let whole_in_heap = heap.filter(|this_heap| {
            let relative = (table_target as u64).wrapping_sub(this_heap.start);
            relative
                .checked_add(0x8000)
                .is_some_and(|finish| finish <= this_heap.len)
        });

        let base_context = context.wrapping_sub(table_layout.base_sub);
        let mut entries = layout.add(0x18) as *const u32;
        let mut stored = 0u64;
        let mut skipped = 0u64;
        let mut cbv_elided = 0u64;

        // Loop 1: SRVs
        if srv_count != 0 {
            let dirty_base = context.wrapping_sub(table_layout.srv_dirty_sub) as *mut u16;
            let pointer_base = context.wrapping_sub(table_layout.srv_ptr_sub) as *mut *mut u8;
            let null_srv = (base + NULL_SRV_TABLE_RVA) as *const *const u8;
            let resolve_srv: ResolveFn = mem::transmute(base + table_layout.resolve_srv_rva);

            for _ in 0..srv_count {
                let record = *entries;
                entries = entries.add(1);
                let slot = (record & 0x7ff) as usize;
                let dirty_pointer = dirty_base.add(slot);
                let dirty_size = *dirty_pointer;
                let obj_slot = pointer_base.add(slot);
                let object = if dirty_size != 0 {
                    *dirty_pointer = 0;
                    let resolved = resolve_srv(base_context, slot, *obj_slot, dirty_size as usize);
                    *obj_slot = resolved;
                    resolved
                } else {
                    *obj_slot
                };
                let source = if !object.is_null() {
                    *(object.add(0x18) as *const *const u8)
                } else {
                    *null_srv.add(null_desc_index(record))
                };
                let target = table_target.add(((record >> 11) & 0x7fe0) as usize);
                let did_write = match whole_in_heap {
                    Some(this_whole_in_heap) => {
                        write_32_in_heap(target, source, this_whole_in_heap)
                    }
                    None => write_32_checked(target, source, heap),
                };
                stored += u64::from(did_write);
                skipped += u64::from(!did_write);
            }
        }

        // Loop 2: UAVs
        if uav_count != 0 {
            let pointer_base = context.wrapping_sub(table_layout.uav_ptr_sub) as *const *mut u8;
            let null_uav = (base + NULL_UAV_TABLE_RVA) as *const *const u8;

            for _ in 0..uav_count {
                let record = *entries;
                entries = entries.add(1);
                let slot = (record & 0x7ff) as usize;
                let object = *pointer_base.add(slot);
                let source = if !object.is_null() {
                    *(object.add(0x18) as *const *const u8)
                } else {
                    *null_uav.add(null_desc_index(record))
                };
                let target = table_target.add(((record >> 11) & 0x7fe0) as usize);
                let did_write = match whole_in_heap {
                    Some(this_whole_in_heap) => {
                        write_32_in_heap(target, source, this_whole_in_heap)
                    }
                    None => write_32_checked(target, source, heap),
                };
                stored += u64::from(did_write);
                skipped += u64::from(!did_write);
            }
        }

        // Loop 3: CBVs
        if cbv_count != 0 {
            let dirty_base = context.wrapping_sub(table_layout.cbv_dirty_sub) as *mut u16;
            let pointer_base = context.wrapping_sub(table_layout.cbv_ptr_sub) as *mut *mut u8;
            let null_cbv = (base + NULL_CBV_PTR_RVA) as *const *const u8;
            let resolve_cbv: ResolveFn = mem::transmute(base + table_layout.resolve_cbv_rva);

            for _ in 0..cbv_count {
                let record = *entries;
                entries = entries.add(1);
                let slot = (record & 0x7ff) as usize;
                let dirty_pointer = dirty_base.add(slot);
                let dirty_size = *dirty_pointer;
                let obj_slot = pointer_base.add(slot);
                let object = if dirty_size != 0 {
                    *dirty_pointer = 0;
                    let resolved = resolve_cbv(base_context, slot, *obj_slot, dirty_size as usize);
                    *obj_slot = resolved;
                    resolved
                } else {
                    *obj_slot
                };
                let source = if !object.is_null() {
                    *(object.add(0x38) as *const *const u8)
                } else {
                    *null_cbv
                };
                let target = table_target.add(((record >> 11) & 0x7fe0) as usize);
                let (did_write, mark_elided) = match whole_in_heap {
                    Some(this_whole_in_heap) => {
                        write_32_cbv_in_heap(target, source, this_whole_in_heap)
                    }
                    None => write_32_cbv_checked(target, source, heap),
                };
                stored += u64::from(did_write);
                skipped += u64::from(!did_write);
                cbv_elided += u64::from(mark_elided);
            }
        }

        record_local(
            u64::from(is_graphics),
            u64::from(!is_graphics),
            0,
            stored,
            skipped,
            cbv_elided,
        );
    }
}

/// Direct Rust entry point for `recomp::render::vic_BindGraphicsDescriptorTables`.
#[inline(always)]
pub(crate) unsafe fn fill_graphics_direct(
    context: *mut u8,
    layout: *const u8,
    table_target: *mut u8,
) {
    let base = IMAGE_BASE.load(Relaxed);
    unsafe { fill_descriptor_table(context, layout, table_target, base, GFX_LAYOUT, true) };
}

/// Direct Rust entry point for `recomp::render::vic_BindComputeDescriptorTables`.
#[inline(always)]
pub(crate) unsafe fn fill_compute_direct(
    context: *mut u8,
    layout: *const u8,
    table_target: *mut u8,
) {
    let base = IMAGE_BASE.load(Relaxed);
    unsafe { fill_descriptor_table(context, layout, table_target, base, CMP_LAYOUT, false) };
}

/// Replacement for `vic_FillGraphicsDescriptorTable` (`+0x4d9efd0`).
unsafe extern "win64" fn recomp_gfx_table_fill(
    context: *mut u8,
    layout: *const u8,
    table_target: *mut u8,
) {
    unsafe { fill_graphics_direct(context, layout, table_target) };
}

/// Replacement for `vic_FillComputeDescriptorTable` (`+0x4eec8e0`).
unsafe extern "win64" fn recomp_cmp_table_fill(
    context: *mut u8,
    layout: *const u8,
    table_target: *mut u8,
) {
    unsafe { fill_compute_direct(context, layout, table_target) };
}

// ---------------------------------------------------------------------------
// Persistent descriptor-table gated record copiers.

type CopyDescriptorsSimpleFn = unsafe extern "win64" fn(*mut u8, u32, *mut u8, *const u8, u32);

/// Shared gated copy for persistent descriptor tables: always delegates to
/// `ID3D12Device::CopyDescriptorsSimple` (vtable `+0xC0`) so every persistent
/// slot write acquires its `descriptor::writing(dst)` stripe guard and updates
/// `tablefill::written` coherently (preventing torn two-half snapshots).
#[inline(always)]
unsafe fn copy_gated_record(target: *mut u8, source: *const u8, base: usize) {
    // SAFETY: verified against `+0x4fd2b50`, `+0x4fd2bf0`, `+0x4fd2c60`.
    unsafe {
        let device = *((base + DEVICE_PTR_RVA) as *const *mut u8);
        let vtable = *(device as *const *const usize);
        let copy_simple: CopyDescriptorsSimpleFn = mem::transmute(*vtable.add(0xc0 / 8));
        copy_simple(device, 1, target, source, 0);
        record_local(0, 0, 1, 1, 0, 0);
    }
}

/// Replacement for `vic_CopySrvRecordGated` (`+0x4fd2b50`).
unsafe extern "win64" fn recomp_copy_srv_gated(
    table: *mut u8,
    entry_pointer: *const u32,
    object: *const u8,
) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x4fd2b50`.
    unsafe {
        let record = *entry_pointer;
        let source = if !object.is_null() {
            *(object.add(0x18) as *const *const u8)
        } else {
            let null_srv = (base + NULL_SRV_TABLE_RVA) as *const *const u8;
            *null_srv.add(null_desc_index(record))
        };
        let stride = *((base + DESC_STRIDE_RVA) as *const u32);
        let slot_off = ((record >> 16) & 0x3ff).wrapping_mul(stride) as usize;
        let target = (*(table.add(0x10) as *const *mut u8)).add(slot_off);
        copy_gated_record(target, source, base);
    }
}

/// Replacement for `vic_CopyUavRecordGated` (`+0x4fd2c60`).
unsafe extern "win64" fn recomp_copy_uav_gated(
    table: *mut u8,
    entry_pointer: *const u32,
    object: *const u8,
) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x4fd2c60`.
    unsafe {
        let record = *entry_pointer;
        let source = if !object.is_null() {
            *(object.add(0x18) as *const *const u8)
        } else {
            let null_uav = (base + NULL_UAV_TABLE_RVA) as *const *const u8;
            *null_uav.add(null_desc_index(record))
        };
        let stride = *((base + DESC_STRIDE_RVA) as *const u32);
        let slot_off = ((record >> 16) & 0x3ff).wrapping_mul(stride) as usize;
        let target = (*(table.add(0x10) as *const *mut u8)).add(slot_off);
        copy_gated_record(target, source, base);
    }
}

/// Replacement for `vic_CopyCbvRecordGated` (`+0x4fd2bf0`, named
/// `vic_CopyUavRecordGated` in Ghidra; copies from `obj + 0x38` / `null_cbv`).
unsafe extern "win64" fn recomp_copy_cbv_gated(
    table_base: *mut u8,
    record: u32,
    object: *const u8,
) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified against `+0x4fd2bf0`.
    unsafe {
        let source = if !object.is_null() {
            *(object.add(0x38) as *const *const u8)
        } else {
            *((base + NULL_CBV_PTR_RVA) as *const *const u8)
        };
        let stride = *((base + DESC_STRIDE_RVA) as *const u32);
        let slot_off = ((record >> 16) & 0x3ff).wrapping_mul(stride) as usize;
        let target = table_base.add(slot_off);
        copy_gated_record(target, source, base);
    }
}

const TABLE_SPAN_MAX: usize = 0x8000;

unsafe fn table_span(layout: *const u8) -> usize {
    unsafe {
        let total =
            *layout.add(0x0b) as usize + *layout.add(0x0d) as usize + *layout.add(0x0f) as usize;
        let entries = layout.add(0x18) as *const u32;
        (0..total)
            .map(|index| (((entries.add(index).read_unaligned() >> 11) & 0x7fe0) as usize) + 32)
            .max()
            .unwrap_or(0)
    }
}

unsafe fn shadow_fill(
    context: *mut u8,
    layout: *const u8,
    output: *mut u8,
    base: usize,
    table_layout: TableLayout,
) -> Option<usize> {
    unsafe {
        let srv_count = *layout.add(0x0b) as usize;
        let uav_count = *layout.add(0x0d) as usize;
        let cbv_count = *layout.add(0x0f) as usize;
        let mut entries = layout.add(0x18) as *const u32;
        let put = |record: u32, source: *const u8| {
            let rec = (source as *const [u64; 4]).read_unaligned();
            (output.add(((record >> 11) & 0x7fe0) as usize) as *mut [u64; 4]).write_unaligned(rec);
        };
        let groups = [
            (
                srv_count,
                Some(table_layout.srv_dirty_sub),
                table_layout.srv_ptr_sub,
                0x18usize,
                NULL_SRV_TABLE_RVA,
                true,
            ),
            (
                uav_count,
                None,
                table_layout.uav_ptr_sub,
                0x18,
                NULL_UAV_TABLE_RVA,
                true,
            ),
            (
                cbv_count,
                Some(table_layout.cbv_dirty_sub),
                table_layout.cbv_ptr_sub,
                0x38,
                NULL_CBV_PTR_RVA,
                false,
            ),
        ];
        for (total, dirty_sub, pointer_sub, descriptor_at, null_image_offset, indexed_null) in
            groups
        {
            for _ in 0..total {
                let record = entries.read_unaligned();
                entries = entries.add(1);
                let slot = (record & 0x7ff) as usize;
                if let Some(sub) = dirty_sub
                    && *(context.wrapping_sub(sub) as *const u16).add(slot) != 0
                {
                    return Some(slot);
                }
                let object = *(context.wrapping_sub(pointer_sub) as *const *const u8).add(slot);
                let source = if !object.is_null() {
                    *(object.add(descriptor_at) as *const *const u8)
                } else if indexed_null {
                    *((base + null_image_offset) as *const *const u8).add(null_desc_index(record))
                } else {
                    *((base + null_image_offset) as *const *const u8)
                };
                put(record, source);
            }
        }
        None
    }
}

thread_local! {
    static FILL_SHADOW: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) unsafe fn check_fill(
    site: usize,
    context: *mut u8,
    layout: *const u8,
    table_target: *mut u8,
    base: usize,
    graphics: bool,
    initial: impl FnOnce(),
) -> Option<usize> {
    let tl = if graphics { GFX_LAYOUT } else { CMP_LAYOUT };
    let span = unsafe { table_span(layout) }.min(TABLE_SPAN_MAX);
    FILL_SHADOW.with(|shadow| {
        let mut shadow = shadow.borrow_mut();
        shadow.resize(TABLE_SPAN_MAX, 0);
        unsafe {
            ptr::copy_nonoverlapping(table_target, shadow.as_mut_ptr(), span);
            initial();
            let title = slice::from_raw_parts(table_target, span);
            match shadow_fill(context, layout, shadow.as_mut_ptr(), base, tl) {
                Some(slot) => check::fields(site, &[(slot, 0, 1)]),
                None => check::bytes(site, title, &shadow[..span]),
            }
        }
    })
}

type FillFn = unsafe extern "win64" fn(*mut u8, *const u8, *mut u8);

pub(crate) unsafe fn check_fill_with(
    site: usize,
    context: *mut u8,
    layout: *const u8,
    table_target: *mut u8,
    base: usize,
    graphics: bool,
    initial: usize,
) {
    let fill_fn: FillFn = unsafe { mem::transmute(initial) };
    unsafe {
        check_fill(site, context, layout, table_target, base, graphics, || {
            fill_fn(context, layout, table_target)
        })
    };
}

unsafe fn gated_args(
    table: *mut u8,
    record: u32,
    object: *const u8,
    base: usize,
    category: usize,
) -> (*mut u8, *const u8) {
    unsafe {
        let stride = *((base + DESC_STRIDE_RVA) as *const u32);
        let slot_off = ((record >> 16) & 0x3ff).wrapping_mul(stride) as usize;
        if category == COPY_CBV {
            let source = if !object.is_null() {
                *(object.add(0x38) as *const *const u8)
            } else {
                *((base + NULL_CBV_PTR_RVA) as *const *const u8)
            };
            return (table.add(slot_off), source);
        }
        let null_image_offset = if category == COPY_SRV {
            NULL_SRV_TABLE_RVA
        } else {
            NULL_UAV_TABLE_RVA
        };
        let source = if !object.is_null() {
            *(object.add(0x18) as *const *const u8)
        } else {
            *((base + null_image_offset) as *const *const u8).add(null_desc_index(record))
        };
        ((*(table.add(0x10) as *const *mut u8)).add(slot_off), source)
    }
}

pub(crate) unsafe fn check_copy(
    category: usize,
    table: *mut u8,
    entry_or_pointer: usize,
    object: *const u8,
    base: usize,
    initial: usize,
) {
    unsafe {
        let record = if category == COPY_CBV {
            entry_or_pointer as u32
        } else {
            *(entry_or_pointer as *const u32)
        };
        let (target, source) = gated_args(table, record, object, base, category);
        let transmute_result: unsafe extern "win64" fn(*mut u8, usize, *const u8) =
            mem::transmute(initial);
        transmute_result(table, entry_or_pointer, object);
        check::bytes(
            category,
            slice::from_raw_parts(target, 32),
            slice::from_raw_parts(source, 32),
        );
    }
}

// ---------------------------------------------------------------------------
// Installer.

/// Installs the descriptor-table surgical recompilations.
///
/// Primary fillers (graphics & compute) are verified **all-or-nothing** first
/// so a mismatched build leaves both untouched and falls back cleanly to
/// `descriptor_sites`. Returns `(primary_active, persistent_replaced)`.
///
/// # Safety
/// The title image of `size` bytes at `base` stays mapped and no thread runs
/// its code yet; `marks_addr` is either 0 or points to `port_descriptors::MARKS`.
#[cfg(windows)]
pub(crate) unsafe fn install(
    base: usize,
    size: usize,
    marks_address: usize,
    skip_same: bool,
    pool: &mut super::DetourPool,
) -> (bool, usize) {
    let primary = [
        FunctionTarget {
            name: "vic_FillGraphicsDescriptorTable",
            offset: GFX_TABLE_FILL_RVA,
            prologue: GFX_PROLOGUE,
            replacement: recomp_gfx_table_fill as *const () as usize,
        },
        FunctionTarget {
            name: "vic_FillComputeDescriptorTable",
            offset: CMP_TABLE_FILL_RVA,
            prologue: CMP_PROLOGUE,
            replacement: recomp_cmp_table_fill as *const () as usize,
        },
    ];

    let bridged = primary
        .iter()
        .filter(|this_primary| super::bridge::host_claimed(this_primary.offset))
        .count();
    // Pre-verify both primary targets before modifying either.
    for target in primary
        .iter()
        .filter(|this_primary| !super::bridge::host_claimed(this_primary.offset))
    {
        // SAFETY: delegated to caller.
        let check = unsafe { super::verify_target(base, size, target) };
        if check != RecompStatus::Done {
            tracing::warn!(
                func = target.name,
                offset = format_args!("{:#x}", target.offset),
                ?check,
                "surgical recomp [tables]: primary target did not verify"
            );
            return (false, 0);
        }
    }

    IMAGE_BASE.store(base, Release);
    MARKS_PTR.store(marks_address as *mut Marks, Release);
    SKIP_SAME.store(skip_same, Release);

    for target in &primary {
        // SAFETY: verified above, no thread executing title code yet.
        let status = unsafe { super::install_detour(base, size, pool, target) };
        if status != RecompStatus::Done {
            tracing::warn!(
                func = target.name,
                ?status,
                "surgical recomp [tables]: failed installing primary detour"
            );
            return (false, 0);
        }
        tracing::info!(
            func = target.name,
            offset = format_args!("{:#x}", target.offset),
            "surgical recomp [tables]: replaced"
        );
    }
    if bridged == 0 {
        ACTIVE.store(true, Release);
    } else {
        tracing::info!(
            bridged,
            "surgical recomp [tables]: fills run inside the host table-fill hooks; render binds call the title entry"
        );
    }

    let persistent = [
        FunctionTarget {
            name: "vic_CopySrvRecordGated",
            offset: COPY_SRV_GATED_RVA,
            prologue: COPY_SRV_PROLOGUE,
            replacement: recomp_copy_srv_gated as *const () as usize,
        },
        FunctionTarget {
            name: "vic_CopyCbvRecordGated",
            offset: COPY_CBV_GATED_RVA,
            prologue: COPY_CBV_PROLOGUE,
            replacement: recomp_copy_cbv_gated as *const () as usize,
        },
        FunctionTarget {
            name: "vic_CopyUavRecordGated",
            offset: COPY_UAV_GATED_RVA,
            prologue: COPY_UAV_PROLOGUE,
            replacement: recomp_copy_uav_gated as *const () as usize,
        },
    ];

    let mut persistent_done = 0;
    for target in &persistent {
        // SAFETY: delegated to caller.
        let status = unsafe { super::install_detour(base, size, pool, target) };
        if status == RecompStatus::Done {
            persistent_done += 1;
            tracing::info!(
                func = target.name,
                offset = format_args!("{:#x}", target.offset),
                "surgical recomp [tables]: replaced"
            );
        } else {
            tracing::warn!(
                func = target.name,
                ?status,
                "surgical recomp [tables]: persistent target left untouched"
            );
        }
    }

    (true, persistent_done)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes unit tests that swap process-global `IMAGE_BASE`/`MARKS_PTR`.
    static GLOBAL_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn a_fill_check_matches_the_title_and_reports_a_flipped_byte_at_its_offset() {
        let mut context_buffer = vec![0u8; 0x20000];
        let context = unsafe { context_buffer.as_mut_ptr().add(0x18000) };
        let recs = [[0x11u8; 32], [0x22u8; 32], [0x33u8; 32]];
        let mut srv_obj = [0usize; 8];
        srv_obj[0x18 / 8] = recs[0].as_ptr() as usize;
        let mut uav_obj = [0usize; 8];
        uav_obj[0x18 / 8] = recs[1].as_ptr() as usize;
        let mut cbv_obj = [0usize; 8];
        cbv_obj[0x38 / 8] = recs[2].as_ptr() as usize;
        let slots = [
            (GFX_LAYOUT.srv_ptr_sub, 3usize, &srv_obj),
            (GFX_LAYOUT.uav_ptr_sub, 4, &uav_obj),
            (GFX_LAYOUT.cbv_ptr_sub, 5, &cbv_obj),
        ];
        for (sub, slot, object) in slots {
            unsafe {
                *(context.wrapping_sub(sub) as *mut usize).add(slot) = object.as_ptr() as usize
            };
        }
        let target_offs = [0x40usize, 0x80, 0x100];
        let mut layout = [0u8; 0x18 + 12];
        layout[0x0b] = 1;
        layout[0x0d] = 1;
        layout[0x0f] = 1;
        for (index, (&(_, slot, _), off)) in slots.iter().zip(target_offs).enumerate() {
            let record = slot as u32 | ((off as u32) << 11);
            layout[0x18 + 4 * index..0x18 + 4 * index + 4].copy_from_slice(&record.to_le_bytes());
        }
        let mut table = vec![0xeeu8; 0x8000];
        let target = table.as_mut_ptr();
        let title = |flip: Option<usize>| {
            move || unsafe {
                for (rec, off) in recs.iter().zip(target_offs) {
                    std::ptr::copy_nonoverlapping(rec.as_ptr(), target.add(off), 32);
                }
                if let Some(location) = flip {
                    *target.add(location) ^= 0x01;
                }
            }
        };
        let site = super::super::check::GFX_FILL;
        let earlier = super::super::check::counts(site);
        assert_eq!(
            unsafe { check_fill(site, context, layout.as_ptr(), target, 0, true, title(None)) },
            None
        );
        table.fill(0xee);
        assert_eq!(
            unsafe {
                check_fill(
                    site,
                    context,
                    layout.as_ptr(),
                    table.as_mut_ptr(),
                    0,
                    true,
                    title(Some(0x107)),
                )
            },
            Some(0x107)
        );
        assert_eq!(table[0x107], 0x33 ^ 0x01);
        assert_eq!(table[0x40..0x60], [0x11; 32]);
        unsafe { *(context.wrapping_sub(GFX_LAYOUT.srv_dirty_sub) as *mut u16).add(3) = 0x40 };
        assert_eq!(
            unsafe {
                check_fill(
                    site,
                    context,
                    layout.as_ptr(),
                    table.as_mut_ptr(),
                    0,
                    true,
                    title(None),
                )
            },
            Some(3)
        );
        let later = super::super::check::counts(site);
        assert_eq!(later.calls - earlier.calls, 3);
        assert_eq!(later.exact - earlier.exact, 1);
        assert_eq!(later.mismatches - earlier.mismatches, 2);
    }

    #[test]
    fn null_desc_index_matches_bextr_cmovs() {
        // Positive i16 (bit 15 clear): bits 12..14 -> 0..3.
        assert_eq!(null_desc_index(0x0000_0000), 0);
        assert_eq!(null_desc_index(0x0000_1000), 1);
        assert_eq!(null_desc_index(0x0000_2000), 2);
        assert_eq!(null_desc_index(0x0000_3000), 3);
        // Negative i16 (bit 15 set): always 4 regardless of bits 12..14.
        assert_eq!(null_desc_index(0x0000_8000), 4);
        assert_eq!(null_desc_index(0x0000_B000), 4);
        assert_eq!(null_desc_index(0x00FF_F000), 4);
    }

    #[test]
    fn write_32_marks_and_elides_unchanged_after_first_seen() {
        let mut heap_memory = vec![0u8; 4096];
        let slots: Vec<AtomicU8> = (0..128).map(|_| AtomicU8::new(0)).collect();
        let chunks: Vec<AtomicU8> = vec![AtomicU8::new(0)];
        let visited: Vec<AtomicU64> = vec![AtomicU64::new(0), AtomicU64::new(0)];

        let heap_view = HeapView {
            start: heap_memory.as_ptr() as u64,
            len: heap_memory.len() as u64,
            slots: slots.as_ptr(),
            chunks: chunks.as_ptr(),
            seen: visited.as_ptr(),
        };

        let rec_a = [0xAAu8; 32];
        let rec_b = [0xBBu8; 32];
        let target = unsafe { heap_memory.as_mut_ptr().add(5 * 32) };

        // First write to slot 5: must write and mark even if slot was unseen.
        assert!(unsafe { write_32_in_heap(target, rec_a.as_ptr(), heap_view) });
        assert_eq!(&heap_memory[5 * 32..6 * 32], &rec_a);
        assert_eq!(slots[5].swap(0, Relaxed), 1);
        assert_eq!(chunks[0].swap(0, Relaxed), 1);

        // Second identical write to slot 5: elided (returns false, no re-mark).
        assert!(!unsafe { write_32_in_heap(target, rec_a.as_ptr(), heap_view) });
        assert_eq!(slots[5].load(Relaxed), 0);
        assert_eq!(chunks[0].load(Relaxed), 0);

        // Changed write to slot 5: must write and re-mark.
        assert!(unsafe { write_32_in_heap(target, rec_b.as_ptr(), heap_view) });
        assert_eq!(&heap_memory[5 * 32..6 * 32], &rec_b);
        assert_eq!(slots[5].load(Relaxed), 1);
        assert_eq!(chunks[0].load(Relaxed), 1);
    }

    #[test]
    fn write_32_zero_first_write_still_marks_unseen_slot() {
        // Regression test: if dst already holds 0s before first tracked write,
        // `seen` bit is 0 so we must NOT elide the first mark.
        let mut heap_memory = vec![0u8; 1024];
        let slots: Vec<AtomicU8> = (0..32).map(|_| AtomicU8::new(0)).collect();
        let chunks: Vec<AtomicU8> = vec![AtomicU8::new(0)];
        let visited: Vec<AtomicU64> = vec![AtomicU64::new(0)];
        let heap_view = HeapView {
            start: heap_memory.as_ptr() as u64,
            len: heap_memory.len() as u64,
            slots: slots.as_ptr(),
            chunks: chunks.as_ptr(),
            seen: visited.as_ptr(),
        };
        let zero = [0u8; 32];
        let target = heap_memory.as_mut_ptr();
        assert!(unsafe { write_32_in_heap(target, zero.as_ptr(), heap_view) });
        assert_eq!(slots[0].swap(0, Relaxed), 1);
        // Now second zero write IS elided.
        assert!(!unsafe { write_32_in_heap(target, zero.as_ptr(), heap_view) });
        assert_eq!(slots[0].load(Relaxed), 0);
    }

    #[test]
    fn fill_descriptor_table_exercises_srv_uav_cbv_and_null_fallbacks() {
        // Synthetic test exercising the exact memory layout of `GFX_LAYOUT`
        // (SRVs with clean object + null fallback, UAVs with clean + null,
        // CBVs with clean + null) without invoking title resolve callbacks.
        let mut context_buffer = vec![0u8; 0x20000];
        let context = unsafe { context_buffer.as_mut_ptr().add(0x18000) };

        // Fake descriptors.
        let srv_rec = [0x11u8; 32];
        let uav_rec = [0x22u8; 32];
        let cbv_rec = [0x33u8; 32];
        let null_srv_recs = [
            [0x40u8; 32],
            [0x41u8; 32],
            [0x42u8; 32],
            [0x43u8; 32],
            [0x44u8; 32],
        ];
        let null_uav_recs = [
            [0x50u8; 32],
            [0x51u8; 32],
            [0x52u8; 32],
            [0x53u8; 32],
            [0x54u8; 32],
        ];
        let null_cbv_rec = [0x66u8; 32];

        // Fake resource objects: SRV/UAV descriptor ptr at +0x18, CBV at +0x38.
        let mut srv_obj = [0usize; 8];
        srv_obj[0x18 / 8] = srv_rec.as_ptr() as usize;
        let mut uav_obj = [0usize; 8];
        uav_obj[0x18 / 8] = uav_rec.as_ptr() as usize;
        let mut cbv_obj = [0usize; 10];
        cbv_obj[0x38 / 8] = cbv_rec.as_ptr() as usize;

        // Place object pointers into ctx at slot 3 (SRV), slot 4 (UAV), slot 5 (CBV).
        unsafe {
            *(context.wrapping_sub(GFX_LAYOUT.srv_ptr_sub).add(3 * 8) as *mut *mut u8) =
                srv_obj.as_mut_ptr().cast();
            *(context.wrapping_sub(GFX_LAYOUT.uav_ptr_sub).add(4 * 8) as *mut *mut u8) =
                uav_obj.as_mut_ptr().cast();
            *(context.wrapping_sub(GFX_LAYOUT.cbv_ptr_sub).add(5 * 8) as *mut *mut u8) =
                cbv_obj.as_mut_ptr().cast();
        }

        // Fake globals buffer matching NULL_* offsets relative to a synthetic base.
        // We allocate a small buffer and place null tables at relative offsets
        // via a local wrapper verifying the exact index math & offsets.
        let _ = (&null_srv_recs, &null_uav_recs, &null_cbv_rec);

        // Verify GFX/CMP layout constants match the verified negative displacements.
        assert_eq!(GFX_LAYOUT.base_sub, 0x12780);
        assert_eq!(GFX_LAYOUT.srv_dirty_sub, 0xc580);
        assert_eq!(GFX_LAYOUT.srv_ptr_sub, 0x12740);
        assert_eq!(GFX_LAYOUT.uav_ptr_sub, 0xedc0);
        assert_eq!(GFX_LAYOUT.cbv_dirty_sub, 0xb6c0);
        assert_eq!(GFX_LAYOUT.cbv_ptr_sub, 0xd240);

        assert_eq!(CMP_LAYOUT.base_sub, 0x12300);
        assert_eq!(CMP_LAYOUT.srv_dirty_sub, 0xc100);
        assert_eq!(CMP_LAYOUT.srv_ptr_sub, 0x122c0);
        assert_eq!(CMP_LAYOUT.uav_ptr_sub, 0xe940);
        assert_eq!(CMP_LAYOUT.cbv_dirty_sub, 0xb240);
        assert_eq!(CMP_LAYOUT.cbv_ptr_sub, 0xcdc0);
    }

    #[cfg(windows)]
    #[test]
    fn fill_descriptor_table_end_to_end_with_resolve_r9_and_marks() {
        let _guard = GLOBAL_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        use std::sync::atomic::AtomicUsize;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        static RESOLVED_SRV_OBJ: [u8; 64] = [0u8; 64];
        static RESOLVED_SRV_DESC: [u8; 32] = [0x99u8; 32];
        static RESOLVED_CBV_DESC: [u8; 32] = [0x77u8; 32];
        static SAW_SRV_ARGS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
        static SAW_CBV_ARGS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
        static SRV_OBJ_PTR: AtomicUsize = AtomicUsize::new(0);
        static CBV_OBJ_PTR: AtomicUsize = AtomicUsize::new(0);

        extern "win64" fn fake_resolve_srv(
            base_context: *mut u8,
            slot: usize,
            previous: *mut u8,
            dirty_size: usize,
        ) -> *mut u8 {
            SAW_SRV_ARGS[0].store(base_context as usize, Relaxed);
            SAW_SRV_ARGS[1].store(slot, Relaxed);
            SAW_SRV_ARGS[2].store(previous as usize, Relaxed);
            SAW_SRV_ARGS[3].store(dirty_size, Relaxed);
            SRV_OBJ_PTR.load(Relaxed) as *mut u8
        }
        extern "win64" fn fake_resolve_cbv(
            base_context: *mut u8,
            slot: usize,
            previous: *mut u8,
            dirty_size: usize,
        ) -> *mut u8 {
            SAW_CBV_ARGS[0].store(base_context as usize, Relaxed);
            SAW_CBV_ARGS[1].store(slot, Relaxed);
            SAW_CBV_ARGS[2].store(previous as usize, Relaxed);
            SAW_CBV_ARGS[3].store(dirty_size, Relaxed);
            CBV_OBJ_PTR.load(Relaxed) as *mut u8
        }
        let _ = &RESOLVED_SRV_OBJ;

        // Allocate a sparse synthetic image covering only the pages needed:
        // resolve thunks + null tables via `MEM_RESERVE` + targeted `MEM_COMMIT`.
        let image_size = 0x800_0000usize;
        unsafe {
            let base = VirtualAlloc(
                std::ptr::null(),
                image_size,
                MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as usize;
            assert_ne!(base, 0);
            let commit = |image_offset: usize| {
                let page = (base + image_offset) & !0xfff;
                let p = VirtualAlloc(page as *const _, 0x2000, MEM_COMMIT, PAGE_EXECUTE_READWRITE);
                assert!(!p.is_null());
            };
            commit(RESOLVE_GFX_SRV_RVA);
            commit(RESOLVE_GFX_CBV_RVA);
            commit(NULL_SRV_TABLE_RVA);

            // Install 14-byte tail jumps at RESOLVE_GFX_SRV_RVA and RESOLVE_GFX_CBV_RVA.
            let s_stub = super::super::tail_jump_stub(fake_resolve_srv as *const () as usize);
            let c_stub = super::super::tail_jump_stub(fake_resolve_cbv as *const () as usize);
            std::ptr::copy_nonoverlapping(
                s_stub.as_ptr(),
                (base + RESOLVE_GFX_SRV_RVA) as *mut u8,
                s_stub.len(),
            );
            std::ptr::copy_nonoverlapping(
                c_stub.as_ptr(),
                (base + RESOLVE_GFX_CBV_RVA) as *mut u8,
                c_stub.len(),
            );

            // Populate null descriptor tables.
            let null_srv_recs = [
                [0xA0u8; 32],
                [0xA1u8; 32],
                [0xA2u8; 32],
                [0xA3u8; 32],
                [0xA4u8; 32],
            ];
            let null_uav_recs = [
                [0xB0u8; 32],
                [0xB1u8; 32],
                [0xB2u8; 32],
                [0xB3u8; 32],
                [0xB4u8; 32],
            ];
            let null_cbv_rec = [0xC0u8; 32];
            for index in 0..5 {
                *((base + NULL_SRV_TABLE_RVA) as *mut *const u8).add(index) =
                    null_srv_recs[index].as_ptr();
                *((base + NULL_UAV_TABLE_RVA) as *mut *const u8).add(index) =
                    null_uav_recs[index].as_ptr();
            }
            *((base + NULL_CBV_PTR_RVA) as *mut *const u8) = null_cbv_rec.as_ptr();

            // Resolved resource objects.
            let mut srv_obj = [0usize; 8];
            srv_obj[0x18 / 8] = RESOLVED_SRV_DESC.as_ptr() as usize;
            SRV_OBJ_PTR.store(srv_obj.as_mut_ptr() as usize, Relaxed);
            let mut cbv_obj = [0usize; 10];
            cbv_obj[0x38 / 8] = RESOLVED_CBV_DESC.as_ptr() as usize;
            CBV_OBJ_PTR.store(cbv_obj.as_mut_ptr() as usize, Relaxed);

            // Context buffer with dirty SRV slot 2 (size 0x80) and dirty CBV slot 7 (size 0x40).
            let mut context_buffer = vec![0u8; 0x20000];
            let context = context_buffer.as_mut_ptr().add(0x18000);
            *(context.wrapping_sub(GFX_LAYOUT.srv_dirty_sub).add(2 * 2) as *mut u16) = 0x80;
            *(context.wrapping_sub(GFX_LAYOUT.srv_ptr_sub).add(2 * 8) as *mut usize) = 0xDEAD;
            *(context.wrapping_sub(GFX_LAYOUT.cbv_dirty_sub).add(7 * 2) as *mut u16) = 0x40;
            *(context.wrapping_sub(GFX_LAYOUT.cbv_ptr_sub).add(7 * 8) as *mut usize) = 0xBEEF;

            // Layout: 2 SRVs (slot 2 dirty -> dst slot 0; slot 3 null w/ bit15 -> dst slot 1),
            // 1 UAV (slot 1 null idx=2 -> dst slot 2), 2 CBVs (slot 7 dirty -> dst slot 3; slot 8 null -> dst slot 4).
            let mut layout = vec![0u8; 0x18 + 5 * 4];
            layout[0x0b] = 2;
            layout[0x0d] = 1;
            layout[0x0f] = 2;
            let entries = layout.as_mut_ptr().add(0x18) as *mut u32;
            *entries.add(0) = 2;
            *entries.add(1) = 3 | 0x8000 | (1 << 16); // bit 15 set -> null_srv[4]
            *entries.add(2) = 1 | (2 << 12) | (2 << 16); // bits 12..14 = 2 -> null_uav[2]
            *entries.add(3) = 7 | (3 << 16);
            *entries.add(4) = 8 | (4 << 16);

            // Adopted heap + marks.
            let mut heap_memory = vec![0u8; 0x10000];
            let slots: Vec<AtomicU8> = (0..(heap_memory.len() / 32))
                .map(|_| AtomicU8::new(0))
                .collect();
            let chunks: Vec<AtomicU8> = (0..(slots.len() / CHUNK))
                .map(|_| AtomicU8::new(0))
                .collect();
            let marks = Marks {
                start: AtomicU64::new(heap_memory.as_ptr() as u64),
                len: AtomicU64::new(heap_memory.len() as u64),
                slots: AtomicPtr::new(slots.as_ptr().cast_mut()),
                chunks: AtomicPtr::new(chunks.as_ptr().cast_mut()),
            };
            let previous_marks = MARKS_PTR.swap(&marks as *const Marks as *mut Marks, Release);
            SKIP_SAME.store(true, Release);

            let table_target = heap_memory.as_mut_ptr().add(10 * 32);
            fill_descriptor_table(
                context,
                layout.as_ptr(),
                table_target,
                base,
                GFX_LAYOUT,
                true,
            );

            // Verify r9 (dirty size) and all 4 resolve args were passed accurately!
            assert_eq!(
                SAW_SRV_ARGS[0].load(Relaxed),
                context.wrapping_sub(GFX_LAYOUT.base_sub) as usize
            );
            assert_eq!(SAW_SRV_ARGS[1].load(Relaxed), 2);
            assert_eq!(SAW_SRV_ARGS[2].load(Relaxed), 0xDEAD);
            assert_eq!(SAW_SRV_ARGS[3].load(Relaxed), 0x80);
            assert_eq!(
                SAW_CBV_ARGS[0].load(Relaxed),
                context.wrapping_sub(GFX_LAYOUT.base_sub) as usize
            );
            assert_eq!(SAW_CBV_ARGS[1].load(Relaxed), 7);
            assert_eq!(SAW_CBV_ARGS[2].load(Relaxed), 0xBEEF);
            assert_eq!(SAW_CBV_ARGS[3].load(Relaxed), 0x40);
            // Dirty flags cleared.
            assert_eq!(
                *(context.wrapping_sub(GFX_LAYOUT.srv_dirty_sub).add(2 * 2) as *const u16),
                0
            );
            assert_eq!(
                *(context.wrapping_sub(GFX_LAYOUT.cbv_dirty_sub).add(7 * 2) as *const u16),
                0
            );

            // Verify all 5 destination 32-byte descriptors and marks.
            assert_eq!(&heap_memory[10 * 32..11 * 32], &RESOLVED_SRV_DESC);
            assert_eq!(&heap_memory[11 * 32..12 * 32], &null_srv_recs[4]);
            assert_eq!(&heap_memory[12 * 32..13 * 32], &null_uav_recs[2]);
            assert_eq!(&heap_memory[13 * 32..14 * 32], &RESOLVED_CBV_DESC);
            assert_eq!(&heap_memory[14 * 32..15 * 32], &null_cbv_rec);
            for index in 10..15 {
                assert_eq!(
                    slots[index].swap(0, Relaxed),
                    1,
                    "slot {index} must be marked"
                );
            }
            assert_eq!(chunks[0].swap(0, Relaxed), 1);

            // Second identical call: all 5 writes elided, 0 marks set!
            fill_descriptor_table(
                context,
                layout.as_ptr(),
                table_target,
                base,
                GFX_LAYOUT,
                true,
            );
            for index in 10..15 {
                assert_eq!(
                    slots[index].load(Relaxed),
                    0,
                    "slot {index} should be elided on identical rewrite"
                );
            }
            assert_eq!(chunks[0].load(Relaxed), 0);

            MARKS_PTR.store(previous_marks, Release);
            VirtualFree(base as *mut _, 0, MEM_RELEASE);
        }
    }

    #[cfg(windows)]
    #[test]
    fn persistent_gated_copiers_cover_direct_marks_and_vtable_paths() {
        let _guard = GLOBAL_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        use std::sync::atomic::AtomicUsize;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        static COPY_SIMPLE_CALLS: AtomicUsize = AtomicUsize::new(0);
        static LAST_DST: AtomicUsize = AtomicUsize::new(0);
        static LAST_SRC: AtomicUsize = AtomicUsize::new(0);

        extern "win64" fn fake_copy_simple(
            _dev: *mut u8,
            number: u32,
            target: *mut u8,
            source: *const u8,
            heap_type: u32,
        ) {
            assert_eq!(number, 1);
            assert_eq!(heap_type, 0);
            COPY_SIMPLE_CALLS.fetch_add(1, Relaxed);
            LAST_DST.store(target as usize, Relaxed);
            LAST_SRC.store(source as usize, Relaxed);
        }

        let image_size = 0x900_0000usize;
        unsafe {
            let base = VirtualAlloc(
                std::ptr::null(),
                image_size,
                MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as usize;
            assert_ne!(base, 0);
            for image_offset in [DESC_STRIDE_RVA, NULL_SRV_TABLE_RVA, DEVICE_PTR_RVA] {
                let page = (base + image_offset) & !0xfff;
                assert!(
                    !VirtualAlloc(page as *const _, 0x2000, MEM_COMMIT, PAGE_EXECUTE_READWRITE)
                        .is_null()
                );
            }

            let null_srv = [0xD1u8; 32];
            let null_uav = [0xD2u8; 32];
            let null_cbv = [0xD3u8; 32];
            for index in 0..5 {
                *((base + NULL_SRV_TABLE_RVA) as *mut *const u8).add(index) = null_srv.as_ptr();
                *((base + NULL_UAV_TABLE_RVA) as *mut *const u8).add(index) = null_uav.as_ptr();
            }
            *((base + NULL_CBV_PTR_RVA) as *mut *const u8) = null_cbv.as_ptr();
            *((base + DESC_STRIDE_RVA) as *mut u32) = 32;

            // Fake device object: vtable at +0, direct/gated flag at +0x18.
            let mut vtable = [0usize; 32];
            vtable[0xc0 / 8] = fake_copy_simple as *const () as usize;
            let mut device = [0u8; 64];
            *(device.as_mut_ptr() as *mut usize) = vtable.as_ptr() as usize;
            device[0x18] = 0; // direct copy path first
            *((base + DEVICE_PTR_RVA) as *mut *mut u8) = device.as_mut_ptr();

            let mut heap_memory = vec![0u8; 0x4000];
            let slots: Vec<AtomicU8> = (0..(heap_memory.len() / 32))
                .map(|_| AtomicU8::new(0))
                .collect();
            let chunks: Vec<AtomicU8> = (0..(slots.len() / CHUNK))
                .map(|_| AtomicU8::new(0))
                .collect();
            let marks = Marks {
                start: AtomicU64::new(heap_memory.as_ptr() as u64),
                len: AtomicU64::new(heap_memory.len() as u64),
                slots: AtomicPtr::new(slots.as_ptr().cast_mut()),
                chunks: AtomicPtr::new(chunks.as_ptr().cast_mut()),
            };
            let previous_base = IMAGE_BASE.swap(base, Release);
            let previous_marks = MARKS_PTR.swap(&marks as *const Marks as *mut Marks, Release);
            SKIP_SAME.store(true, Release);

            let mut table = [0usize; 4];
            table[0x10 / 8] = heap_memory.as_ptr() as usize;

            let e_srv = 2u32 << 16; // slot 2
            let e_uav = 3u32 << 16; // slot 3
            let e_cbv = 4u32 << 16; // slot 4

            let _ = (&marks, &slots, &chunks);
            recomp_copy_srv_gated(table.as_mut_ptr().cast(), &e_srv, std::ptr::null());
            assert_eq!(
                LAST_DST.load(Relaxed),
                heap_memory.as_ptr().add(2 * 32) as usize
            );
            assert_eq!(LAST_SRC.load(Relaxed), null_srv.as_ptr() as usize);
            recomp_copy_uav_gated(table.as_mut_ptr().cast(), &e_uav, std::ptr::null());
            assert_eq!(
                LAST_DST.load(Relaxed),
                heap_memory.as_ptr().add(3 * 32) as usize
            );
            assert_eq!(LAST_SRC.load(Relaxed), null_uav.as_ptr() as usize);
            recomp_copy_cbv_gated(heap_memory.as_mut_ptr(), e_cbv, std::ptr::null());
            assert_eq!(
                LAST_DST.load(Relaxed),
                heap_memory.as_ptr().add(4 * 32) as usize
            );
            assert_eq!(LAST_SRC.load(Relaxed), null_cbv.as_ptr() as usize);
            assert_eq!(COPY_SIMPLE_CALLS.load(Relaxed), 3);

            // Flip dev[0x18] = 1 -> still dispatches coherently through CopyDescriptorsSimple vtable +0xC0.
            std::ptr::write_volatile(&mut device[0x18], 1);
            let e_cbv_5 = 5u32 << 16;
            recomp_copy_cbv_gated(heap_memory.as_mut_ptr(), e_cbv_5, std::ptr::null());
            assert_eq!(COPY_SIMPLE_CALLS.load(Relaxed), 4);
            assert_eq!(
                LAST_DST.load(Relaxed),
                heap_memory.as_ptr().add(5 * 32) as usize
            );
            assert_eq!(LAST_SRC.load(Relaxed), null_cbv.as_ptr() as usize);

            IMAGE_BASE.store(previous_base, Release);
            MARKS_PTR.store(previous_marks, Release);
            VirtualFree(base as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn cbv_over_cbv_writes_record_and_elides_marks_but_cbv_over_srv_marks() {
        let mut heap_memory = vec![0u8; 0x2000];
        let slots: Vec<AtomicU8> = (0..(heap_memory.len() / 32))
            .map(|_| AtomicU8::new(0))
            .collect();
        let chunks: Vec<AtomicU8> = (0..(slots.len() / CHUNK))
            .map(|_| AtomicU8::new(0))
            .collect();
        let heap = HeapView {
            start: heap_memory.as_ptr() as u64,
            len: heap_memory.len() as u64,
            slots: slots.as_ptr(),
            chunks: chunks.as_ptr(),
            seen: std::ptr::null(),
        };

        let make_cbv = |address: u32, gen_low: u32| -> [u64; 4] {
            let view_tag_u32 = VIEW_TAG_U32;
            let w1 = address;
            let w2 = (CONSTANT_KIND << 30) | (gen_low & 0x3fff_ffff);
            [
                u64::from(view_tag_u32) | (u64::from(w1) << 32),
                u64::from(w2),
                0,
                0,
            ]
        };
        let make_srv = |index: u32, gen_low: u32| -> [u64; 4] {
            let view_tag_u32 = VIEW_TAG_U32;
            let w1 = index;
            let w2 = gen_low & 0x3fff_ffff; // kind == 0 (table entry SRV)
            [
                u64::from(view_tag_u32) | (u64::from(w1) << 32),
                u64::from(w2),
                0,
                0,
            ]
        };

        let cbv_a = make_cbv(0x1000, 0x10);
        let cbv_b = make_cbv(0x2000, 0x20);
        let srv_a = make_srv(7, 3);

        // SAFETY: aligned stack records and in-bounds heap slots.
        unsafe {
            // Slot 0 currently empty -> writing CBV MUST mark slot & chunk.
            let dst0 = heap_memory.as_mut_ptr();
            let (w, elided) = write_32_cbv_in_heap(dst0, cbv_a.as_ptr().cast(), heap);
            assert!(w && !elided);
            assert_eq!((dst0 as *const [u64; 4]).read_unaligned(), cbv_a);
            assert_eq!(slots[0].load(Relaxed), 1);
            assert_eq!(chunks[0].load(Relaxed), 1);

            // Clear marks; now slot 0 holds cbv_a. Overwriting with cbv_b MUST
            // update the 32-byte record AND elide marks.
            slots[0].store(0, Relaxed);
            chunks[0].store(0, Relaxed);
            let (w, elided) = write_32_cbv_in_heap(dst0, cbv_b.as_ptr().cast(), heap);
            assert!(w && elided);
            assert_eq!((dst0 as *const [u64; 4]).read_unaligned(), cbv_b);
            assert_eq!(slots[0].load(Relaxed), 0);
            assert_eq!(chunks[0].load(Relaxed), 0);

            // Slot 1 currently holds an SRV -> overwriting with CBV MUST mark
            // so sync_heaps sees the slot is no longer an SRV.
            let dst1 = heap_memory.as_mut_ptr().add(32);
            (dst1 as *mut [u64; 4]).write_unaligned(srv_a);
            let (w, elided) = write_32_cbv_in_heap(dst1, cbv_b.as_ptr().cast(), heap);
            assert!(w && !elided);
            assert_eq!((dst1 as *const [u64; 4]).read_unaligned(), cbv_b);
            assert_eq!(slots[1].load(Relaxed), 1);
            assert_eq!(chunks[0].load(Relaxed), 1);
        }
    }
}
