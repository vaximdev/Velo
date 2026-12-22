//! A DXIL vertex, pixel, compute or mesh shader under construction: the module,
//! the `dx.op` declarations it calls, its signatures and bound resources,
//! and the metadata and container that wrap it up (SM 6.6, validator 1.6).

use super::StaticSampler;
use super::StoreProvenance;
use super::bitcode::LdsState;
use super::bitcode::opt::D2;
use super::bitcode::opt::DEAD;
use super::bitcode::opt::FOLD;
use super::bitcode::opt::GUARDED;
use super::bitcode::opt::LOADS;
use super::bitcode::opt::MODULE;
use super::bitcode::opt::OptContext;
use super::bitcode::pass::PassConfig;
use super::bitcode::{Attr, Md, Module, Ty, V};
use super::by_hash::tune_table;
use super::container::{self, Binding, Psv, SigElement};
use super::e3_uniform_viewid_enabled;
use super::host_uses_wave32;
use super::lower;
use super::mesh_fold_dyn;
use super::mesh_guard_merge;
use super::rayquery_dead_lds_enabled;
use super::shader_d2;
use super::shader_opt;
use super::sites;
use super::sites::NVAPI_REGISTER;
use super::sites::NVAPI_SPACE;
use super::w4_table_span;
use super::w5_e2_lds_preload_enabled;
use super::w14_mesh_workgroup_fold_enabled;
use super::w14_mesh_workgroup_fold_v2_enabled;
use super::write_only_lds_strip_enabled;
use crate::HwStage;
use crate::det::HashMap;
use crate::det::HashSet;
use crate::with_translation_setting;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering;

#[cfg(test)]
thread_local! {
    /// `(sampler, nonuniform)` of each view-heap handle made on this thread
    /// ([`Shader::heap_handle`]), for tests.
    pub(crate) static HEAP_HANDLES: std::cell::RefCell<Vec<(bool, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
    pub(crate) static DECLARED_FLAGS: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    pub(crate) static FINISHED_CBUFFER_ROWS: std::cell::RefCell<Option<Vec<Vec<super::bitcode::cbuffer_rows::CbufferRow>>>> = const { std::cell::RefCell::new(None) };
}

/// Where the shader reads its user data: `b0` in this space.
pub const USER_DATA_SPACE: u32 = 0;
/// Where immediate samplers are bound: `s<n>` in this space.
pub const SAMPLER_SPACE: u32 = 0;
/// Where root CBVs and SRVs are bound: `b<root parameter index>` and
/// `t<root parameter index>` in this space.
pub const ROOT_CBV_SPACE: u32 = 1;
/// The layer's constants (velo-gpu `tonemap`): `b13 space50`, 32 dwords.
pub const LAYER_CONSTANTS_REGISTER: u32 = 13;
pub const LAYER_CONSTANTS_SPACE: u32 = 50;
pub const LAYER_CONSTANTS_BYTES: u32 = 128;
/// Draw arguments for pure-native `rect_list_ms` (`b0, space 51`):
/// `[total_rects, start_vertex, start_instance]`.
pub const RECT_DRAW_REGISTER: u32 = 0;
pub const RECT_DRAW_SPACE: u32 = 51;
pub const RECT_DRAW_DWORDS: u32 = 4;
pub const RECT_DRAW_BYTES: u32 = 16;
/// Where `W11-PROMO-CBV-ULDC` promoted constant-buffer Root CBVs are bound:
/// `b<reg>, space 2` (`reg in 0..stage_max_promo(stage)`).
pub const PROMO_CBV_SPACE: u32 = 2;
/// Maximum byte end reachable inside a promoted `space2` Root CBV (`65536 - 256 = 65280`),
/// guaranteeing `delta * 16 + max_bytes <= 65536` (4096 rows) even at max 4-bit row delta `15`.
pub const PROMO_CBV_MAX_BYTES: u32 = 65_280;
/// Where `W11-FLAT-TABLE-ULDC` flat descriptor-table Root CBVs are bound:
/// `b<table_root_slot>, space 3` (disjoint from space 0 user data, space 1
/// title root descriptors, and space 2 promoted CBVs).
pub const FLAT_TABLE_SPACE: u32 = 3;
/// Maximum descriptor-table entries addressable inside a 64 KiB D3D12 CBV
/// (`16384 * 4 = 65536` bytes).
pub const FLAT_TABLE_MAX_ENTRIES: u32 = 1 << 14;
/// Maximum promoted `space3` flat-table Root CBVs per graphics stage (`<= 6` DW/stage).
pub const MAX_FLAT_TABLES_GRAPHICS: usize = 3;
/// Maximum promoted `space3` flat-table Root CBVs per compute stage (`<= 8` DW).
pub const MAX_FLAT_TABLES_COMPUTE: usize = 4;
/// Register space of promoted static SRV/UAV descriptor table (`space4`:
/// compute uses `t0..t31` SRVs at offset `0..32` and `u0..u15` UAVs at offset `32..48`;
/// pixel uses `t0..t63` SRVs at offset `0..64` and `u0..u15` UAVs at offset `64..80`).
pub const STATIC_VIEW_SPACE: u32 = 4;
/// Maximum promoted `space4` static SRVs per compute shader (`t0..t31`).
pub const MAX_STATIC_SRVS_CS: usize = 32;
/// Maximum promoted `space4` static SRVs per pixel shader (`t0..t63`).
pub const MAX_STATIC_SRVS_PS: usize = 64;
/// Compute `space4` static SRV cap (`t0..t31`; kept for CS ABI compatibility).
pub const MAX_STATIC_SRVS: usize = MAX_STATIC_SRVS_CS;
/// Maximum promoted `space4` static SRVs across all stages (`t0..t63`).
pub const MAX_STATIC_SRVS_MAX: usize = MAX_STATIC_SRVS_PS;
/// Maximum promoted `space4` static UAVs per shader (`u0..u15`).
pub const MAX_STATIC_UAVS: usize = 16;

/// Stage-specific `space4` static SRV cap (`32` for CS, `64` for PS).
pub const fn stage_max_static_srvs(stage: HwStage) -> usize {
    match stage {
        HwStage::Cs => MAX_STATIC_SRVS_CS,
        HwStage::Ps => MAX_STATIC_SRVS_PS,
        _ => 0,
    }
}

/// One guest table SRV/UAV descriptor promoted out of bindless `ResourceDescriptorHeap`
/// into the 1-DW contiguous `space4` descriptor table (`t<reg>` for SRV, `u<reg>` for UAV).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StaticView {
    /// Assigned `space4` register (`t<reg>` in `0..MAX_STATIC_SRVS` or `u<reg>` in `0..MAX_STATIC_UAVS`).
    pub reg: u8,
    /// Guest descriptor-table root parameter slot (`RootParam::slot`).
    pub table_slot: u8,
    /// Descriptor entry index in that table (`byte_offset / 32`, `< FLAT_TABLE_MAX_ENTRIES`).
    pub entry_idx: u16,
    /// `false` for SRV (`t<reg> space4`), `true` for UAV (`u<reg> space4`).
    pub uav: bool,
    /// DXIL resource shape (`1` Tex1D, `2` Tex2D, `4` Tex2DArray, `5` Tex3D,
    /// `6` TexCube, `7` TexCubeArray, `9` Tex1DArray, `10` TypedBuffer, `11` RawBuffer).
    pub shape: u8,
    /// DXIL component type (`props.1 & 0xFF`) for typed views (`0` for raw `shape == 11`).
    pub comp_ty: u8,
    /// DXIL component count (`(props.1 >> 8) & 0xF`, `1..=4` for typed views, `0` for raw).
    pub comp_count: u8,
}

/// Shared stage cap for `W11-PROMO-CBV-ULDC` (`space2` promoted Root CBVs).
pub const fn stage_max_promo(stage: HwStage) -> usize {
    match stage {
        HwStage::Cs => 8,
        HwStage::Ps => 4,
        HwStage::Vs | HwStage::Ms => 2,
        _ => 0,
    }
}

/// One guest table constant buffer promoted to a `space2` Root CBV (`W11-PROMO-CBV-ULDC`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PromoCbv {
    /// Guest descriptor-table root parameter slot (`RootParam::slot`).
    pub table_slot: u8,
    /// Descriptor entry index in that table (`byte_offset / 32`, `< FLAT_TABLE_MAX_ENTRIES`).
    pub entry_idx: u16,
    /// Assigned `space2` CBV register (`b<reg>, space2`, `0..stage_max_promo(stage)`).
    pub reg: u8,
    /// Maximum byte offset + access width read via `space2` (`1..=PROMO_CBV_MAX_BYTES`).
    pub max_bytes: u32,
}

/// The root SRV `t<SLOT_STRIDES>` in [`ROOT_CBV_SPACE`] of a shader that
/// reads buffers through descriptors it picks from the view heap at an
/// index it computes (SM 6.6 dynamic resources): a raw buffer of
/// [`SLOT_STRIDES_COUNT`] dwords the host keeps, dword `i` the bytes per
/// element of the buffer view at heap slot `i` (0: none or not a buffer).
/// The console's descriptor holds that stride and its hardware multiplies
/// the element index by it; the program's code does not say it, and the
/// used-resource list only names what tables hold. A shader that has this
/// root SRV also tells the host that the buffer views of the whole heap
/// must be ready when it runs, not only those its tables name. The dword's
/// top bits say more of a typed buffer view ([`VIEW_INTEGER`],
/// [`VIEW_SIGNED`]): a reader of the stride takes [`VIEW_STRIDE_BITS`].
pub const SLOT_STRIDES: u8 = 255;
/// Dwords of the [`SLOT_STRIDES`] buffer: heap indices are clamped to it.
pub const SLOT_STRIDES_COUNT: u32 = 1 << 21;
/// The bits of a [`SLOT_STRIDES`] dword that hold the stride.
pub const VIEW_STRIDE_BITS: u32 = (1 << 30) - 1;
/// In a [`SLOT_STRIDES`] dword: a typed buffer view of an integer format
/// (`UINT` or `SINT`), whose 16-bit typed accesses (`_d16`) move the
/// channels' low 16 bits, not halves converted to and from floats (the
/// face network keeps its tensors in `R16G16B16A16_UINT` and `R16_UINT`
/// views).
pub const VIEW_INTEGER: u32 = 1 << 31;
/// With [`VIEW_INTEGER`]: a signed (`SINT`) format.
pub const VIEW_SIGNED: u32 = 1 << 30;
/// In a [`SLOT_STRIDES`] dword: a constant buffer view (`CBV`), distinct from
/// `0` (which marks a live texture `T#`, ray-tracing structure, or null slot).
/// Programs that pick buffers from the view heap by computed index only run
/// `cbufferLoad` when this bit is set, so a raced or reused texture slot can
/// never be read as a `V#` buffer descriptor on AMD RDNA (where `T#.WORD0`
/// holds `va >> 8` and triggers an immediate GPU page fault).
pub const VIEW_CONSTANT: u32 = 0;

/// The root SRV `t<SLOT_SHIFTS>` in [`ROOT_CBV_SPACE`] of a shader that
/// reads a buffer through a descriptor from a table or the view heap: a raw
/// buffer of [`SLOT_STRIDES_COUNT`] dwords the host keeps, dword `i` the
/// bytes (0, 4, 8 or 12) by which the raw view at host view heap slot `i`
/// begins before the console's view it was made from (0 for any other
/// kind of view). D3D12 requires a raw view to begin on 16 bytes; the
/// console's untyped views (structured and raw) begin on any dword (the
/// instance culling's index lists), so the host makes each from
/// the 16 bytes at or below its start. The shader adds the dword to every
/// byte offset through such a view, except where the sum passes 2^32 (an
/// offset the console finds outside the view stays outside it), and takes
/// it from the bytes a size query reports. Root views have their own
/// dword for it ([`USER_VIEW_BIAS`]).
///
/// A slot that shows a host ray-tracing structure has [`SHIFT_STRUCTURE`]
/// there instead.
pub const SLOT_SHIFTS: u8 = 253;

/// The [`SLOT_SHIFTS`] dword of a host view heap slot that shows a host
/// ray-tracing structure (`velo_gpu::rt::show`), and of no other slot. A
/// replacement that picks a structure from the view heap by a slot it reads
/// from memory (a light record's) traces only a slot with it
/// (`emit::rayquery` `heap_rtas_valid`): any other
/// descriptor read as a structure is undefined, and on AMD RDNA 2 the walk
/// took its bytes as a node address, page-faulted in the descriptor range
/// and removed the device, or never ended and hung the GPU, at the world's
/// first frames. No raw read goes through such a slot, so no offset takes it.
pub const SHIFT_STRUCTURE: u32 = 0x80;

/// `t<SLOT_TABLES>` in [`ROOT_CBV_SPACE`] is a raw buffer of host view
/// slots the host binds for the stage: a view table's user-data dword is
/// the byte offset of the table's list there times 8, and the descriptor at
/// byte `b` of the table (its address as the console code computes it) is
/// the view at the heap slot in dword `b / 32` of the list. A stage that
/// reads a view table's descriptor lists the slot in
/// [`super::HostShader::root_srvs`]. Sampler tables are not read through
/// lists.
///
/// The dword of a constant view says where its constants lie, and the
/// shader reads them as raw bytes: with [`CONSTANTS_IN_HEAP`] set, at the
/// offset in its low 28 bits, in units of 16 bytes, of the raw view at
/// heap slot [`heap_view_slot`]; otherwise at byte 0 of the raw view at the
/// heap slot the dword names.
///
/// The dword of a buffer view may say the same of the view's bytes
/// ([`BYTES_IN_HEAP`]), except where the shader takes the dword as a slot
/// alone ([`super::HostShader::slot_views`]): the host then makes no view
/// of them.
pub const SLOT_TABLES: u8 = 252;

/// Mask for the host view-heap slot in a [`SLOT_TABLES`] word (bits 0..=28;
/// bits 29..=30 carry the raw-view alignment shift and bit 31 is [`BYTES_IN_HEAP`]).
pub const TABLE_SLOT_MASK: u32 = 0x1fff_ffff;

/// The bit of a constant view's dword in a table's list ([`SLOT_TABLES`])
/// that says its constants lie in title memory the card reads in place.
pub const CONSTANTS_IN_HEAP: u32 = 1 << 31;

/// The bit of a buffer view's dword in a table's list ([`SLOT_TABLES`])
/// that says its bytes lie in title memory the card reads in place, in the
/// form of [`CONSTANTS_IN_HEAP`]: the view's first byte is at the offset in
/// the dword's low 28 bits, in units of 16 bytes, of the raw view at heap
/// slot [`heap_view_slot`]. The view has no end there: a read past its
/// bytes reads what lies after them in the title's memory. At no entry of
/// [`super::HostShader::slot_views`].
pub const BYTES_IN_HEAP: u32 = CONSTANTS_IN_HEAP;

/// The most bytes the view at [`heap_view_slot`] may show: a list's dword
/// names an offset in 28 bits of 16 bytes ([`CONSTANTS_IN_HEAP`]), and the
/// translation keeps the byte offset of every raw load below 2^31 - 64.
pub const CONSTANTS_REACH: u64 = 0x7fff_0000;

/// The view-heap slot of the raw view of the title memory the card reads
/// in place (the title's graphics heap), which a table's constants are
/// read through by offset ([`CONSTANTS_IN_HEAP`]): the first slot past the
/// null slot that ends the title's slots ([`view_title_limit`]), the same
/// in every shader translated under one limit. The host makes the view
/// there once and never again.
pub fn heap_view_slot() -> u32 {
    view_title_limit() + 1
}

/// Entries of the loop report's buffer ([`loop_report_slot`]), a power of
/// two; an entry is four dwords.
pub const LOOP_REPORT_ENTRIES: u32 = 1 << 16;

/// The view-heap slot of the loop report's buffer ([`super::loop_report`]):
/// the slot after [`heap_view_slot`], the same in every shader translated
/// under one limit. The host shows the buffer there, writable; where it
/// does not, the slot is null and the stores do nothing.
pub fn loop_report_slot() -> u32 {
    heap_view_slot() + 1
}

/// What the loop at console offset `offset` of program `hash` stores when a
/// lane of it is stopped by the iteration limit: the entry it stores to,
/// and the entry's dwords (the hash's halves, the offset, and the three
/// exclusive-ored with a mark, by which [`loop_report_read`] tells an entry
/// two programs wrote at once from a whole one).
pub fn loop_report_entry(digest: u64, displacement: u32) -> (u32, [u32; 4]) {
    let (high, low) = ((digest >> 32) as u32, digest as u32);
    let record = (low ^ displacement.wrapping_mul(0x9e37_79b1)) & (LOOP_REPORT_ENTRIES - 1);
    (
        record,
        [
            high,
            low,
            displacement,
            high ^ low ^ displacement ^ LOOP_REPORT_MARK,
        ],
    )
}

const LOOP_REPORT_MARK: u32 = 0x4c4f_4f50;

/// The program and loop offset of a loop report entry, if it is whole
/// ([`loop_report_entry`]).
pub fn loop_report_read(d: [u32; 4]) -> Option<(u64, u32)> {
    (d[3] == d[0] ^ d[1] ^ d[2] ^ LOOP_REPORT_MARK)
        .then(|| (u64::from(d[0]) << 32 | u64::from(d[1]), d[2]))
}

/// Buckets of the mesh count report's buffer ([`mesh_report_slot`]): a
/// group adds to bucket `group id & 63`, which keeps the atomics apart.
pub const MESH_REPORT_BUCKETS: u32 = 64;
/// Dwords of one bucket of the mesh count report: the cells of
/// [`mesh_report_cell`], the rest unused.
pub const MESH_REPORT_DWORDS: u32 = 16;

/// The cells of a bucket of the mesh count report (`VELO_MESH_EXACT=report`
/// or `verify`, [`super::mesh_exact`]).
pub mod mesh_report_cell {
    pub const GROUPS: u32 = 0;
    pub const VERTICES: u32 = 1;
    pub const VERTICES_DECLARED: u32 = 2;
    pub const PRIMITIVES: u32 = 3;
    pub const PRIMITIVES_DECLARED: u32 = 4;
    pub const OVER_MAX: u32 = 5;
    pub const UNEQUAL: u32 = 6;
    pub const CUT_PRIMITIVES: u32 = 7;
    pub const CUT_VERTICES: u32 = 8;
    pub const CUT_INDICES: u32 = 9;
    pub const FALLBACK_GROUPS: u32 = 10;
    #[allow(dead_code)]
    pub const USED: u32 = 11;
}

/// The view-heap slot of the mesh count report's buffer: two past [`heap_view_slot`].
pub fn mesh_report_slot() -> u32 {
    heap_view_slot() + 2
}

/// Title memory by address (`resource::MEMORY`): console code reads and
/// writes through raw 40-bit addresses it takes from root constants,
/// descriptors and other memory (the ray-tracing structure builder and the
/// programs that walk its structures). The host keeps copies of the title
/// memory shaders use; a shader with such an access finds the copy by the
/// address:
///
/// - the root SRV `t<SLOT_MEMORY>` in [`ROOT_CBV_SPACE`] is a directory of
///   [`MEMORY_PAGES`] entries of two dwords, one per 64 KiB of title
///   address space: the number of the host copy holding that page (0: none
///   yet) and the page's byte offset in that copy;
/// - copy `n` is the raw buffer view at view-heap slot `base + n`, `base`
///   the user-data dword of kind [`USER_MEMORY_BASE`]; slot `base` itself
///   reads zeros and drops writes;
/// - the root UAV `u<SLOT_FAULTS>` takes the page numbers of accesses that
///   found no copy ([`MEMORY_FAULTS`] dwords, dword 0 a sink), which the
///   host reads afterwards to make those copies for the frames to come.
pub const SLOT_MEMORY: u8 = 254;
/// See [`SLOT_MEMORY`].
pub const SLOT_FAULTS: u8 = 253;
/// Entries of the [`SLOT_MEMORY`] directory: title addresses below 128 GiB.
pub const MEMORY_PAGES: u32 = 1 << 21;
/// Dwords of the [`SLOT_FAULTS`] buffer.
pub const MEMORY_FAULTS: u32 = 4096;
/// `RootType::Other` code of a user-data dword the host computes: the view
/// heap slot of the memory copies' views ([`SLOT_MEMORY`]).
pub const USER_MEMORY_BASE: u32 = 0x100;
/// `RootType::Other` code of a user-data dword the host computes: the low
/// 32 bits of the title address of the buffer view at dword `dword` of the
/// descriptor table of root parameter `slot`; [`USER_VIEW_ADDRESS`] + 1:
/// its bits from 32 up. (Console code reads the address out of a buffer
/// descriptor and uses it as a pointer.)
pub const USER_VIEW_ADDRESS: u32 = 0x101;
/// `RootType::Other` code of a user-data dword the host computes: the
/// bytes (0 to 15) by which the raw view the host binds for the root view
/// of root parameter `slot` begins before the title's address. A raw view
/// begins on 16 bytes of its host buffer; the console's root views begin
/// anywhere (the structure builder's counters sit at addresses ending in
/// 4 and c). The shader adds the dword to every byte offset through that
/// view. Asked for every root UAV, and for the root SRVs of programs with
/// a spilled user-data table.
pub const USER_VIEW_BIAS: u32 = 0x103;
/// `RootType::Other` code of a user-data dword the host sets: the number of
/// the first thread group in x. The console dispatches any number of groups
/// in one dimension; the host at most 65,535, so a larger dispatch runs in
/// parts, each with the groups before it here. Asked for by compute programs
/// that are told the x number alone (the one-dimensional ones).
pub const USER_GROUP_BASE: u32 = 0x104;
/// `RootType::Other` code of a user-data dword the host sets: the pixels of
/// a 2 x 2 quad the draw enables (the title's quad sample mask), bit
/// `(x & 1) | (y & 1) << 1` for the pixel at window position (x, y). Asked
/// for by the quad mask variant of a pixel program
/// (`super::translate_quad_masked`) and by the pixel stage a pipeline
/// without one gets in its variant (`super::quad_mask_ps`).
/// (`sites::USER_RTAS` takes 0x105 to 0x108.)
pub const USER_QUAD_MASK: u32 = 0x109;
/// `RootType::Other` code of a user-data dword the host sets to 0. On NVIDIA,
/// every other user-data read of a graphics stage adds it to its row
/// (`lower.rs` `user_at`, `user_zero_wanted`), avoiding stale root-constant
/// reads in mesh-shader pixel programs (#2811).
pub const USER_ZERO: u32 = 0x10a;
/// `RootType::Other` code of a user-data dword carrying packed 4-bit row deltas
/// (`delta_k = (word >> (4 * k)) & 0xF` for `k in 0..8`) for `W11-PROMO-CBV-ULDC`
/// `space2` promoted Root CBVs.
pub const USER_PROMO_DELTAS: u32 = 0x10b;
/// `RootType::Other` code of the user-data words carrying packed 12-bit `space2` row deltas, two per word.
pub const USER_PROMO_DELTAS_WIDE: u32 = 0x10c;

/// `ShaderFlags` bits (metadata) and their `SFI0` feature bits.
pub(crate) mod flags {
    pub const RAW_BUFFERS: u64 = 1 << 4;
    pub const DOUBLES: u64 = 1 << 2;
    pub const LOW_PRECISION: u64 = 1 << 5;
    pub const NATIVE_LOW_PRECISION: u64 = 1 << 23;
    /// Native 16-bit types: LowPrecisionPresent (1<<5) and UseNativeLowPrecision (1<<23); SFI0 0x4_0000.
    pub const NATIVE_16BIT: u64 = LOW_PRECISION | NATIVE_LOW_PRECISION;
    /// ForceEarlyDepthStencil (no `SFI0` bit).
    pub const EARLY_DEPTH: u64 = 1 << 3;
    pub const STENCIL_REF: u64 = 1 << 11;
    pub const TYPED_UAV_LOADS: u64 = 1 << 13;
    /// More than 8 declared UAVs (`m_b64UAVs`, SFI0 `0x8`).
    pub const UAVS_64: u64 = 1 << 15;
    pub const WAVE_OPS: u64 = 1 << 19;
    pub const BARYCENTRICS: u64 = 1 << 22;
    pub const INT64: u64 = 1 << 20;
    pub const ATOMIC_TYPED64: u64 = 1 << 27;
    pub const ATOMIC_HEAP64: u64 = 1 << 32;
    /// Inline ray queries (`crate::emit::sites`).
    pub const RAYTRACING_TIER_1_1: u64 = 1 << 25;
    /// Rasterizer-ordered views (`Shader::ordered_views`).
    pub const ROVS: u64 = 1 << 18;
    pub const RESOURCE_HEAP: u64 = 1 << 30;
    pub const SAMPLER_HEAP: u64 = 1 << 31;
}

pub(crate) struct Types {
    pub void: Ty,
    pub i1: Ty,
    pub i32: Ty,
    pub f32: Ty,
    pub handle: Ty,
    pub props: Ty,
    pub bind: Ty,
    pub cbuf_ret: Ty,
    pub res_ret: Ty,
}

/// What a mesh shader declares beyond its thread-group size.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Mesh {
    pub max_vertices: u32,
    pub max_primitives: u32,
    /// 1 lines, 2 triangles.
    pub topology: u8,
}

/// What a geometry shader declares: triangles in, triangle strips out on
/// stream 0, one instance.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Geometry {
    pub max_vertices: u32,
}

/// The null slot every host view heap keeps at its end (0: no limit). Shaders translated while
/// it is set read that slot for any view index at or past it. A read past a heap's end is
/// undefined: a host that caps its heap (NVIDIA at 1 000 000 views; a retail game's heap is
/// larger) hung its GPU (GPU-based validation: "descriptor heap index out of bounds"), and AMD
/// RDNA3 took a page fault and removed the device.
static VIEW_LIMIT: AtomicU32 = AtomicU32::new(0);

/// See [`VIEW_LIMIT`]: `null_slot` is the last slot of the host's view heap, kept null.
pub fn set_view_heap_limit(null_slot: u32) {
    VIEW_LIMIT.store(null_slot, Ordering::Relaxed);
}

/// See [`VIEW_LIMIT`]: the null slot shaders translated now clamp view indices to (0: none).
pub fn view_heap_limit() -> u32 {
    VIEW_LIMIT.load(Ordering::Relaxed)
}

/// The end of the title's slots in the host's view heap, itself a null
/// slot (0: none). The host's own regions lie past it,
/// so an index a program computes into the heap (root type `ResourceHeap`)
/// is clamped to it; indices read from a table's list are not.
static TITLE_LIMIT: AtomicU32 = AtomicU32::new(0);

/// See [`TITLE_LIMIT`].
pub fn set_view_title_limit(null_slot: u32) {
    TITLE_LIMIT.store(null_slot, Ordering::Relaxed);
}

/// See [`TITLE_LIMIT`].
pub fn view_title_limit() -> u32 {
    TITLE_LIMIT.load(Ordering::Relaxed)
}

pub(crate) struct Shader {
    pub m: Module,
    pub t: Types,
    pub pixel: bool,
    pub inputs: Vec<SigElement>,
    pub outputs: Vec<SigElement>,
    /// A mesh shader's per-primitive outputs.
    pub prims: Vec<SigElement>,
    /// A mesh shader (`threads` is its thread-group size).
    pub mesh: Option<Mesh>,
    /// A geometry shader (the rectangle stage, `rect.rs`); `pixel` is false.
    pub geometry: Option<Geometry>,
    /// Dwords of user data the shader reads (0: no user-data buffer).
    pub user_data: u32,
    /// Immediate sampler registers bound in [`SAMPLER_SPACE`].
    pub sampler_registers: Vec<u32>,
    /// When true and `sampler_registers` is non-empty, declare all 27 [`TITLE_SAMPLERS`].
    pub title_samplers: bool,
    /// Bit n: immediate sampler register n is a comparison sampler.
    pub cmp_samplers: u64,
    /// Cached immediate sampler handles emitted once in the entry block: `(slot, is_cmp, handle)`.
    sampler_handles: Vec<(u32, bool, V)>,
    /// Root CBVs read, by root parameter index, with their handles.
    pub root_cbvs: Vec<(u8, V)>,
    layer_cbv: Option<V>,
    rect_draw_cbv: Option<V>,
    /// Promoted flat descriptor-table Root CBVs in [`FLAT_TABLE_SPACE`]:
    /// `(table_root_slot, max_entries, handle)`.
    pub flat_tables: Vec<(u8, u32, V)>,
    /// Promoted constant-buffer Root CBVs in [`PROMO_CBV_SPACE`]:
    /// `(PromoCbv, handle)`.
    pub promo_cbvs: Vec<(PromoCbv, V)>,
    /// Promoted static SRV/UAV bindings in [`STATIC_VIEW_SPACE`]:
    /// `(StaticView, annotated handle)` created once in entry block.
    pub static_views: Vec<(StaticView, V)>,
    /// Root SRVs (raw buffers) read, likewise.
    pub root_srvs: Vec<(u8, V)>,
    /// Root UAVs (raw buffers) read or written, likewise.
    pub root_uavs: Vec<(u8, V)>,
    nvapi_handles: Option<(V, V)>,
    pub flags: u64,
    /// Every UAV heap handle is rasterizer ordered (`by_hash::ORDERED_VIEWS`).
    pub ordered_views: bool,
    /// The spilled BVH builder publishes payload across thread groups.
    /// Its release fences pair with globally coherent UAV declarations.
    pub(super) bvh_fences: bool,
    /// Compute shader that exchanges UAV data across group barriers on AMD WGPs
    /// (`lower::coherent_views_enabled`): every UAV is globally coherent (bit 14).
    pub(super) coherent_views: bool,
    /// This module actually uses the SM 6.10 triangle-position query.
    pub(super) triangle_positions_6_10: bool,
    /// A compute shader with this thread-group size.
    pub threads: Option<[u32; 3]>,
    /// The wave size a compute shader requires (`WaveSize`).
    pub wave_size: Option<u32>,
    /// A compute group of several rows declared as one row all the same ([`Shader::host_threads`]).
    pub flatten_1d: bool,
    /// Thread-group shared memory, in dwords.
    pub lds_dwords: u32,
    /// Whether `W5-RAYQUERY-DEAD-LDS` may strip/compact `@lds` in `finish()`.
    pub(super) strip_dead_lds_allowed: bool,
    lds: Option<V>,
    main: V,
    pub entry: usize,
    /// Offsets already bounded to `<= CONSTANTS_REACH` (e.g. `table_constants`).
    pub bounded: HashSet<V>,
    /// View shifts (at most `CONSTANTS_REACH`), whose `+ k` sums share one `UMin(..., CONSTANTS_REACH)`.
    pub shifts: HashSet<V>,
    /// Offsets already proven `<= 0x7fff_ffc0` (e.g. `shifted_raw`), returned as-is by [`Shader::bound`].
    pub(crate) clamped: HashSet<V>,
}

impl Shader {
    /// Whether a compute shader's thread group is declared as one row (see
    /// [`Shader::host_threads`]).
    pub fn flat_group(&self) -> bool {
        match (self.threads, self.wave_size, self.mesh) {
            (Some(t), Some(wave), None) => {
                wave != 0
                    && (t[0] % wave != 0 || self.flatten_1d)
                    && t.iter().product::<u32>() % wave == 0
            }
            _ => false,
        }
    }

    /// The thread group the DXIL declares: the console's, except that a
    /// compute shader requiring a wave size its group's width is not a
    /// multiple of (8x4 threads in waves of 32) declares the same threads
    /// in one row, and takes each thread's place in the console's group
    /// from its flat index.
    ///
    /// Such a shader takes a host wave to hold a wave-aligned run of the
    /// group's flat thread indices (`Lower::thread_id`). D3D12 drivers form
    /// waves that way. Vulkan promises full subgroups only to a compute
    /// shader whose group width is a multiple of the subgroup size, and
    /// vkd3d-proton asks for them only then (`state.c`: `cs_workgroup_size[0]
    /// % subgroup_size_alignment`); otherwise the lanes of a wave are the
    /// driver's choice, two threads can take the same place in the group,
    /// and the title's ray-tracing programs, which keep a stack per thread
    /// in shared memory, never finish (seen
    /// under Proton on an NVIDIA GPU: the submission stood on
    /// the card until the title's watchdog ended the run).
    pub fn host_threads(&self) -> Option<[u32; 3]> {
        let this_threads = self.threads?;
        Some(if self.flat_group() {
            [this_threads.iter().product(), 1, 1]
        } else {
            this_threads
        })
    }

    pub fn new(pixel: bool) -> Self {
        let mut module = Module::default();
        let void = module.void();
        let i1 = module.int(1);
        let i8 = module.int(8);
        let i32 = module.int(32);
        let f32 = module.float();
        let i8p = module.ptr(i8);
        let raw_handle = module.named_struct("dx.types.Handle", vec![i8p]);
        let props = module.named_struct("dx.types.ResourceProperties", vec![i32, i32]);
        let bind = module.named_struct("dx.types.ResBind", vec![i32, i32, i32, i8]);
        let cbuf_result = module.named_struct("dx.types.CBufRet.i32", vec![i32, i32, i32, i32]);
        let resource_result =
            module.named_struct("dx.types.ResRet.f32", vec![f32, f32, f32, f32, i32]);
        let main_ty = module.func_ty(void, vec![]);
        module.ptr(main_ty);
        let main = module.function("main", main_ty, None, true);
        let record = module.new_block();
        Shader {
            m: module,
            t: Types {
                void,
                i1,
                i32,
                f32,
                handle: raw_handle,
                props,
                bind,
                cbuf_ret: cbuf_result,
                res_ret: resource_result,
            },
            pixel,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh: None,
            geometry: None,
            user_data: 0,
            sampler_registers: Vec::new(),
            title_samplers: false,
            cmp_samplers: 0,
            sampler_handles: Vec::new(),
            root_cbvs: Vec::new(),
            layer_cbv: None,
            rect_draw_cbv: None,
            flat_tables: Vec::new(),
            promo_cbvs: Vec::new(),
            static_views: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            nvapi_handles: None,
            flags: 0,
            ordered_views: false,
            bvh_fences: false,
            coherent_views: false,
            triangle_positions_6_10: false,
            threads: None,
            wave_size: None,
            flatten_1d: false,
            lds_dwords: 0,
            strip_dead_lds_allowed: true,
            lds: None,
            main,
            entry: record,
            bounded: Default::default(),
            shifts: Default::default(),
            clamped: Default::default(),
        }
    }

    /// A compute shader written for waves of 64 lanes, rewritten for host waves of 32 whose
    /// threads each carry console lanes `n` and `n + 32` ([`super::bitcode`]'s lane pairs): it
    /// then requires waves of 32 and declares half the console's threads, in one row (a
    /// width that is a multiple of the wave size, so the host fills its waves). A group of
    /// several console waves gets one dword of group memory, from which its host waves take
    /// their console wave's number behind a group barrier of `mode` in the entry block.
    pub fn pair_lanes(&mut self, chosen_mode: u32) -> Result<(), &'static str> {
        let threads = self.threads.map(|thread| thread.iter().product::<u32>());
        let group = match (threads, self.wave_size, self.mesh) {
            (Some(g), Some(64), None) if g % 64 == 0 => g,
            _ => return Err("lane pairs: not a compute program of whole 64-lane waves"),
        };
        let counter = if group > 64 {
            if self.lds_dwords >= 8192 {
                return Err("lane pairs: group shared memory full");
            }
            let (lds, slot) = if self.lds.is_some() {
                let arr = self.m.array(1, self.t.i32);
                self.lds_dwords += 1;
                (self.m.global("pairs", arr, 3), 0)
            } else {
                let slot = self.lds_dwords;
                self.lds_dwords += 1;
                (self.lds(), slot)
            };
            Some((lds, slot, chosen_mode))
        } else {
            None
        };
        self.m.pair_lanes(counter)?;
        self.m.lane_pairs = true;
        self.threads = Some([group / 2, 1, 1]);
        self.wave_size = Some(32);
        self.flags |= flags::WAVE_OPS;
        Ok(())
    }

    /// The thread-group shared memory: `[lds_dwords x i32]` in address
    /// space 3.
    pub fn lds(&mut self) -> V {
        if let Some(this_lds) = self.lds {
            return this_lds;
        }
        let arr = self.m.array(self.lds_dwords, self.t.i32);
        let global_result = self.m.global("lds", arr, 3);
        self.lds = Some(global_result);
        global_result
    }

    pub(super) fn lds_global(&self) -> Option<V> {
        self.lds
    }

    fn sync_lds_global(&mut self) {
        match self.m.resolve_lds_state() {
            LdsState::Valid { global, dwords } => {
                self.lds = Some(global);
                self.lds_dwords = dwords;
            }
            LdsState::Absent => {
                if self.lds.take().is_some() {
                    self.lds_dwords = 0;
                }
            }
            LdsState::Unsupported => {}
        }
    }

    /// Calls `dx.op.<name>` (class and overload) with `opcode` and `args`.
    pub fn op(
        &mut self,
        block: usize,
        name: &str,
        attribute: Attr,
        result: Ty,
        opcode: u32,
        arguments: &[V],
    ) -> V {
        #[cfg(test)]
        record(|| name.to_owned());
        // A buffer offset or element index stays below 2 GiB of bytes.
        // Offsets the title computes from data wrap to near 2^32 (a record
        // before the first, `(x - 1) * stride`); the console reads zeros
        // there and so does a host that bounds the access, but NVIDIA's
        // card under vkd3d-proton adds such an offset to the buffer's
        // address without bounding it: an MMU fault on memory that is no
        // buffer's, a submission that never ends, and the title's watchdog
        // (its breadcrumbs named a different program every run; the base
        // project's pull requests 526 and 542 measured the same on an RTX
        // 5090). Clamped, the access is still past every host buffer, which
        // is bounded as before.
        let mut bounded_stack = [V::Const(0); 16];
        let bounded_heap: Vec<V>;
        let arguments = match opcode {
            // rawBufferLoad, rawBufferStore: bytes. bufferLoad, bufferStore:
            // elements of at most 16 bytes. atomicCompareExchange, atomicBinOp:
            // the first coordinate.
            139 | 140 | 68 | 69 | 79 | 78 => {
                let location = if opcode == 78 { 2 } else { 1 };
                let most = if matches!(opcode, 68 | 69) {
                    0x07ff_ffff
                } else {
                    0x7fff_ffc0
                };
                let i32t = self.t.i32;
                if arguments.len() > location && self.m.type_of(arguments[location]) == i32t {
                    let v = match self.m.int_sum(arguments[location]) {
                        Some(k) => self.m.i32(k.min(most)),
                        None => self.bound(block, arguments[location], most),
                    };
                    if arguments.len() <= bounded_stack.len() {
                        bounded_stack[..arguments.len()].copy_from_slice(arguments);
                        bounded_stack[location] = v;
                        &bounded_stack[..arguments.len()]
                    } else {
                        let mut everything = arguments.to_vec();
                        everything[location] = v;
                        bounded_heap = everything;
                        &bounded_heap[..]
                    }
                } else {
                    arguments
                }
            }
            _ => arguments,
        };
        self.dx_op(block, name, attribute, result, opcode, arguments)
    }

    pub(super) fn dx_op(
        &mut self,
        block: usize,
        name: &str,
        attribute: Attr,
        result: Ty,
        opcode: u32,
        arguments: &[V],
    ) -> V {
        let f = if let Some(f) = self.m.existing_dx_op(name, result, self.t.i32, arguments) {
            f
        } else {
            let mut parameters = Vec::with_capacity(1 + arguments.len());
            parameters.push(self.t.i32);
            parameters.extend(arguments.iter().map(|&argument| self.m.type_of(argument)));
            let fty = self.m.func_ty(result, parameters);
            self.m.ptr(fty);
            self.m
                .function(&format!("dx.op.{name}"), fty, Some(attribute), false)
        };
        let mut everything = Vec::with_capacity(1 + arguments.len());
        everything.push(self.m.i32(opcode));
        everything.extend_from_slice(arguments);
        self.m.call(block, f, everything)
    }

    /// Bounds buffer offset/index `x` to `<= most`, splitting `base + k` when
    /// `base` is in `bounded`/`shifts` so adjacent dword accesses
    /// share a single `UMin` on `base` and coalesce cleanly.
    fn bound(&mut self, block: usize, x: V, most: u32) -> V {
        if most >= 0x7fff_ffc0 && self.clamped.contains(&x) {
            return x;
        }
        let i32t = self.t.i32;
        let split = self.m.add_operands(x).and_then(|(left, right)| {
            let callback = |v: V| self.m.int_sum(v);
            match (callback(left), callback(right)) {
                (_, Some(k)) => Some((left, k)),
                (Some(k), _) => Some((right, k)),
                _ => None,
            }
        });
        let reach = CONSTANTS_REACH as u32;
        if let Some((base, k)) = split
            && k > 0
            && most >= reach
            && k <= most - reach
            && (self.bounded.contains(&base) || self.shifts.contains(&base))
        {
            let latest = self.m.i32(reach);
            let operation_result = self.op(
                block,
                "binary.i32",
                Attr::ReadNone,
                i32t,
                40,
                &[base, latest],
            );
            let i32_result = self.m.i32(k);
            return self.m.bin(
                block,
                super::bitcode::Bin::Add,
                operation_result,
                i32_result,
            );
        }
        if most >= reach && (self.bounded.contains(&x) || self.shifts.contains(&x)) {
            let latest = self.m.i32(reach);
            return self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[x, latest]);
        }
        let latest = self.m.i32(most);
        self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[x, latest])
    }

    /// The handle of the user-data constant buffer, made in the entry block.
    pub fn user_data_handle(&mut self) -> V {
        let bind = [
            self.m.i32(0),
            self.m.i32(0),
            self.m.i32(USER_DATA_SPACE),
            self.m.i8(2), // CBV
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let block = self.entry;
        let (i, f) = (self.m.i32(0), self.m.bool(false));
        let operation_result = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        // The size is known in `finish`, which fixes this placeholder.
        self.annotate(block, operation_result, 13, u32::MAX)
    }

    /// The handle of the root CBV of root parameter `slot`, made in the
    /// entry block.
    pub fn root_cbv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_cbvs.iter().find(|root_cbv| root_cbv.0 == slot) {
            return h;
        }
        let i32_result = self.m.i32(u32::from(slot));
        let bind = [
            i32_result,
            i32_result,
            self.m.i32(ROOT_CBV_SPACE),
            self.m.i8(2),
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let bool_result = self.m.bool(false);
        let block = self.entry;
        let operation_result = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i32_result, bool_result],
        );
        let annotate_result = self.annotate(block, operation_result, 13, 65536);
        self.root_cbvs.push((slot, annotate_result));
        annotate_result
    }

    /// The handle of the `space3` flat descriptor-table Root CBV `b<slot>, space3`
    /// (`W11-FLAT-TABLE-ULDC`), created once in the entry block.
    pub fn flat_table_handle(&mut self, slot: u8, entries: u32) -> V {
        if let Some(existing) = self
            .flat_tables
            .iter_mut()
            .find(|flat_table| flat_table.0 == slot)
        {
            if entries > existing.1 {
                existing.1 = entries;
            }
            return existing.2;
        }
        let i32_result = self.m.i32(u32::from(slot));
        let bind = [
            i32_result,
            i32_result,
            self.m.i32(FLAT_TABLE_SPACE),
            self.m.i8(2),
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let bool_result = self.m.bool(false);
        let block = self.entry;
        let operation_result = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i32_result, bool_result],
        );
        let annotate_result = self.annotate(block, operation_result, 13, 65536);
        self.flat_tables.push((slot, entries, annotate_result));
        annotate_result
    }

    /// The handle of the `space2` promoted constant-buffer Root CBV `cbv`
    /// (`W11-PROMO-CBV-ULDC`), created once in the entry block.
    pub fn promo_cbv_handle(&mut self, cbv: PromoCbv) -> V {
        if let Some(existing) = self
            .promo_cbvs
            .iter_mut()
            .find(|promo_cbv| promo_cbv.0.reg == cbv.reg)
        {
            if cbv.max_bytes > existing.0.max_bytes {
                existing.0.max_bytes = cbv.max_bytes;
            }
            return existing.1;
        }
        let i32_result = self.m.i32(u32::from(cbv.reg));
        let bind = [
            i32_result,
            i32_result,
            self.m.i32(PROMO_CBV_SPACE),
            self.m.i8(2),
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let bool_result = self.m.bool(false);
        let block = self.entry;
        let operation_result = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i32_result, bool_result],
        );
        let annotate_result = self.annotate(block, operation_result, 13, 65536);
        self.promo_cbvs.push((cbv, annotate_result));
        annotate_result
    }

    /// The handle of a `space4` promoted static SRV/UAV view (`t<reg>` or `u<reg>`),
    /// created once in the entry block.
    pub fn static_view_handle(&mut self, static_view: StaticView, props: (u32, u32)) -> V {
        if let Some(&(_, h)) = self.static_views.iter().find(|&&(existing, _)| {
            existing.uav == static_view.uav && existing.reg == static_view.reg
        }) {
            return h;
        }
        let i32_result = self.m.i32(u32::from(static_view.reg));
        let class = if static_view.uav { 1u8 } else { 0u8 };
        let bind = [
            i32_result,
            i32_result,
            self.m.i32(STATIC_VIEW_SPACE),
            self.m.i8(class),
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let bool_result = self.m.bool(false);
        let block = self.entry;
        let operation_result = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i32_result, bool_result],
        );
        let annotate_result = self.annotate(block, operation_result, props.0, props.1);
        self.static_views.push((static_view, annotate_result));
        annotate_result
    }

    fn static_view_md_type(&mut self, static_view: StaticView) -> Ty {
        if static_view.shape == 11 {
            let name = if static_view.uav {
                "struct.RWByteAddressBuffer"
            } else {
                "struct.ByteAddressBuffer"
            };
            return self.m.named_struct(name, vec![self.t.i32]);
        }
        let (scalar_ty, scalar_name) = match static_view.comp_ty {
            4 => (self.t.i32, "int"),
            5 => (self.t.i32, "uint"),
            _ => (self.t.f32, "float"),
        };
        let total = if (1..=4).contains(&static_view.comp_count) {
            u32::from(static_view.comp_count)
        } else {
            4
        };
        let (element_ty, element_name) = if total == 1 {
            (scalar_ty, scalar_name.to_string())
        } else {
            (
                self.m.vector(total, scalar_ty),
                format!("vector<{scalar_name}, {total}>"),
            )
        };
        let kind_name = match (static_view.uav, static_view.shape) {
            (false, 1) => "Texture1D",
            (false, 2) => "Texture2D",
            (false, 4) => "Texture2DArray",
            (false, 5) => "Texture3D",
            (false, 6) => "TextureCube",
            (false, 7) => "TextureCubeArray",
            (false, 9) => "Texture1DArray",
            (false, 10) => "Buffer",
            (true, 1) => "RWTexture1D",
            (true, 2) => "RWTexture2D",
            (true, 4) => "RWTexture2DArray",
            (true, 5) => "RWTexture3D",
            (true, 9) => "RWTexture1DArray",
            (true, 10) => "RWBuffer",
            _ => "Texture2D",
        };
        let name = format!("class.{kind_name}<{element_name}>");
        self.m.named_struct(&name, vec![element_ty])
    }

    /// The handle of the layer's constants, `b13 space50` (the HDR tone mapping's settings,
    /// velo-gpu `tonemap`: a root CBV the host adds to the pipelines
    /// of a program translated with [`super::hdr_join`]), made in the entry block.
    pub fn layer_constants_handle(&mut self) -> V {
        if let Some(this_layer_cbv) = self.layer_cbv {
            return this_layer_cbv;
        }
        let i32_result = self.m.i32(LAYER_CONSTANTS_REGISTER);
        let bind = [
            i32_result,
            i32_result,
            self.m.i32(LAYER_CONSTANTS_SPACE),
            self.m.i8(2),
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let bool_result = self.m.bool(false);
        let block = self.entry;
        let operation_result = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i32_result, bool_result],
        );
        let annotate_result = self.annotate(block, operation_result, 13, LAYER_CONSTANTS_BYTES);
        self.layer_cbv = Some(annotate_result);
        annotate_result
    }

    /// The handle of `rect_list_ms` draw-argument root constants (`b0 space51`:
    /// `[total_rects, start_vertex, start_instance]`), made in the entry block.
    pub(crate) fn rect_draw_cbv_handle(&mut self) -> V {
        if let Some(this_rect_draw_cbv) = self.rect_draw_cbv {
            return this_rect_draw_cbv;
        }
        let i32_result = self.m.i32(RECT_DRAW_REGISTER);
        let bind = [
            i32_result,
            i32_result,
            self.m.i32(RECT_DRAW_SPACE),
            self.m.i8(2),
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let bool_result = self.m.bool(false);
        let block = self.entry;
        let operation_result = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i32_result, bool_result],
        );
        let annotate_result = self.annotate(block, operation_result, 13, RECT_DRAW_BYTES);
        self.rect_draw_cbv = Some(annotate_result);
        annotate_result
    }

    /// The handle of the root SRV (a raw buffer) of root parameter `slot`.
    pub fn root_srv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|root_srv| root_srv.0 == slot) {
            return h;
        }
        let i32_result = self.m.i32(u32::from(slot));
        let bind = [
            i32_result,
            i32_result,
            self.m.i32(ROOT_CBV_SPACE),
            self.m.i8(0),
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let bool_result = self.m.bool(false);
        let block = self.entry;
        let operation_result = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i32_result, bool_result],
        );
        let annotate_result = self.annotate(block, operation_result, 11, 0);
        self.root_srvs.push((slot, annotate_result));
        annotate_result
    }

    /// The handle of the host ray-tracing structure `t<slot>` in [`ROOT_CBV_SPACE`]
    /// (`crate::emit::sites::SLOT_RTAS`), made in the entry block.
    pub fn rtas_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|root_srv| root_srv.0 == slot) {
            return h;
        }
        let i32_result = self.m.i32(u32::from(slot));
        let bind = [
            i32_result,
            i32_result,
            self.m.i32(ROOT_CBV_SPACE),
            self.m.i8(0),
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let bool_result = self.m.bool(false);
        let block = self.entry;
        let operation_result = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i32_result, bool_result],
        );
        // (shape 16: a ray-tracing structure)
        let annotate_result = self.annotate(block, operation_result, 16, 0);
        self.flags |= flags::RAYTRACING_TIER_1_1;
        self.root_srvs.push((slot, annotate_result));
        annotate_result
    }

    /// The acceleration structure in a directly indexed descriptor heap slot.
    pub fn rtas_heap_handle(&mut self, block: usize, index: V) -> V {
        let heap_handle_result = self.heap_handle(block, index, false, false, (16, 0));
        self.flags |= flags::RAYTRACING_TIER_1_1;
        heap_handle_result
    }

    pub(super) fn nvapi_handles(&mut self) -> (V, V) {
        if let Some(handles) = self.nvapi_handles {
            return handles;
        }
        let register = self.m.i32(NVAPI_REGISTER);
        let bind = [register, register, self.m.i32(NVAPI_SPACE), self.m.i8(1)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let uniform = self.m.bool(false);
        let operation_result = self.op(
            self.entry,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, register, uniform],
        );
        // RWStructuredBuffer, log2(alignment)=2, stride 256. Only the
        // IncrementCounter annotation carries the HasCounter property.
        let counter = self.annotate(self.entry, operation_result, 0x920c, 256);
        let stores = self.annotate(self.entry, operation_result, 0x120c, 256);
        self.nvapi_handles = Some((counter, stores));
        (counter, stores)
    }

    /// The handle of the root UAV (a raw buffer) of root parameter `slot`:
    /// `u<slot>` in [`ROOT_CBV_SPACE`].
    pub fn root_uav_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_uavs.iter().find(|root_uav| root_uav.0 == slot) {
            return h;
        }
        let i32_result = self.m.i32(u32::from(slot));
        let bind = [
            i32_result,
            i32_result,
            self.m.i32(ROOT_CBV_SPACE),
            self.m.i8(1),
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let bool_result = self.m.bool(false);
        let block = self.entry;
        let operation_result = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i32_result, bool_result],
        );
        let annotate_result = self.annotate(block, operation_result, 11 | 0x1000, 0);
        self.root_uavs.push((slot, annotate_result));
        let store_flags = if slot == SLOT_FAULTS {
            StoreProvenance::STORES_FAULT_RING
        } else {
            StoreProvenance::STORES_ROOT_UAV
        };
        self.m.note_store_handle(
            annotate_result,
            StoreProvenance {
                store_flags,
                ..StoreProvenance::no_stores()
            },
        );
        annotate_result
    }

    fn declared_samplers(&self) -> Vec<(u32, bool)> {
        let consumed: Vec<(u32, bool)> = self
            .sampler_registers
            .iter()
            .map(|&register| (register, self.cmp_samplers >> register & 1 != 0))
            .collect();
        if consumed.is_empty() || !self.title_samplers {
            return consumed;
        }
        let title: Vec<(u32, bool)> = (0..)
            .zip(StaticSampler::title().map(|item| item.compares()))
            .collect();
        assert!(
            consumed.iter().all(|sampler| title.contains(sampler)),
            "a title sampler compares as its filter does"
        );
        title
    }

    /// The handle of immediate sampler `n` (a comparison sampler when its
    /// bit in `cmp_samplers` is set), emitted once in the entry block and
    /// reused across blocks.
    pub fn sampler_handle(&mut self, _block: usize, number: u32) -> V {
        let is_cmp = number < u64::BITS && self.cmp_samplers >> number & 1 != 0;
        if let Some(&(_, _, h)) = self
            .sampler_handles
            .iter()
            .find(|&&(slot, item, _)| slot == number && item == is_cmp)
        {
            return h;
        }
        let bind = [
            self.m.i32(number),
            self.m.i32(number),
            self.m.i32(SAMPLER_SPACE),
            self.m.i8(3), // sampler
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let (i, f) = (self.m.i32(number), self.m.bool(false));
        let block = self.entry;
        let operation_result = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        let cmp = if is_cmp { 0x8000 } else { 0 };
        let annotate_result = self.annotate(block, operation_result, 14 | cmp, 0);
        self.sampler_handles.push((number, is_cmp, annotate_result));
        annotate_result
    }

    /// The mesh count report's buffer ([`mesh_report_slot`]) as a writable raw buffer.
    pub fn mesh_report_handle(&mut self, block: usize) -> V {
        let slot = self.m.i32(mesh_report_slot());
        let (s, n) = (self.m.bool(false), self.m.bool(false));
        let operation_result = self.op(
            block,
            "createHandleFromHeap",
            Attr::ReadNone,
            self.t.handle,
            218,
            &[slot, s, n],
        );
        let annotate_result = self.annotate(block, operation_result, 11 | 0x1000, 0);
        self.flags |= flags::RESOURCE_HEAP | flags::RAW_BUFFERS;
        annotate_result
    }

    pub fn annotate(&mut self, block: usize, h: V, props0: u32, props1: u32) -> V {
        // The same property covers reads and writes to a payload UAV.
        // UAV is bit 12 and globally coherent is bit 14 in DXIL.
        let props0 = if (self.bvh_fences || self.coherent_views) && props0 & 0x1000 != 0 {
            props0 | 0x4000
        } else {
            props0
        };
        #[cfg(test)]
        record(|| format!("handle {props0:#x} {props1:#x}"));
        let p = [self.m.i32(props0), self.m.i32(props1)];
        let aggregate_result = self.m.aggregate(self.t.props, &p);
        self.op(
            block,
            "annotateHandle",
            Attr::ReadNone,
            self.t.handle,
            216,
            &[h, aggregate_result],
        )
    }

    /// A descriptor heap handle, annotated with `props`; `nonuniform` when
    /// the index may differ between lanes (`NonUniformResourceIndex`).
    pub fn heap_handle(
        &mut self,
        block: usize,
        index: V,
        sampler: bool,
        nonuniform: bool,
        props: (u32, u32),
    ) -> V {
        // On AMD GPUs (`super::lower::heap_first_lane`), in a pixel shader an index without the
        // non-uniform mark is scalarized via WaveReadLaneFirst ahead of clamping so `amdxc64`
        // does not fault past the view heap inside divergent quad code (RDNA 2/3/4).
        let index = if lower::heap_first_lane()
            && self.pixel
            && !nonuniform
            && !matches!(index, V::Const(_))
            && !lower::in_lane_pairs()
        {
            self.flags |= flags::WAVE_OPS;
            let i32t = self.t.i32;
            self.op(
                block,
                "waveReadLaneFirst.i32",
                Attr::NoUnwind,
                i32t,
                118,
                &[index],
            )
        } else {
            index
        };
        // a view index past the host heap (`set_view_heap_limit`) reads its null slot instead
        let limit = VIEW_LIMIT.load(Ordering::Relaxed);
        // (as `dx.op.binary` UMin: a compare and select emitted here made the bitcode invalid)
        let index = if !sampler && limit != 0 {
            let null = self.m.i32(limit);
            let i32t = self.t.i32;
            let operation_result = self.op(
                block,
                "binary.i32",
                Attr::ReadNone,
                i32t,
                40,
                &[index, null],
            );
            operation_result
        } else if sampler {
            // A sampler heap has at most 2,048 samplers on any host: an
            // index past that (a number read from memory the host has not
            // got yet) stays inside the largest heap there is.
            // shortcut: not the bound heap's own count, which a title
            // heap smaller than 2,048 would need.
            let latest = self.m.i32(2047);
            let i32t = self.t.i32;
            let operation_result = self.op(
                block,
                "binary.i32",
                Attr::ReadNone,
                i32t,
                40,
                &[index, latest],
            );
            operation_result
        } else {
            index
        };
        self.flags |= if sampler {
            flags::SAMPLER_HEAP
        } else {
            flags::RESOURCE_HEAP
        };
        #[cfg(test)]
        HEAP_HANDLES.with(|h| h.borrow_mut().push((sampler, nonuniform)));
        let (s, n) = (self.m.bool(sampler), self.m.bool(nonuniform));
        let operation_result = self.op(
            block,
            "createHandleFromHeap",
            Attr::ReadNone,
            self.t.handle,
            218,
            &[index, s, n],
        );
        // a UAV (bit 12) of a program of ordered views: rasterizer ordered (bit 13)
        let props0 = if self.ordered_views && props.0 & 0x1000 != 0 {
            self.flags |= flags::ROVS;
            props.0 | 0x2000
        } else {
            props.0
        };
        self.annotate(block, operation_result, props0, props.1)
    }

    /// Stores, in `block`, the loop report's entry of the loop at console
    /// offset `offset` of program `hash` ([`loop_report_entry`]) through the
    /// view at [`loop_report_slot`]. Every lane that gets here stores the
    /// same dwords.
    pub fn report_loop(&mut self, block: usize, digest: u64, displacement: u32) {
        let (record, d) = loop_report_entry(digest, displacement);
        let slot = self.m.i32(loop_report_slot());
        let (s, n) = (self.m.bool(false), self.m.bool(false));
        let operation_result = self.op(
            block,
            "createHandleFromHeap",
            Attr::ReadNone,
            self.t.handle,
            218,
            &[slot, s, n],
        );
        // (a raw buffer, writable)
        let annotate_result = self.annotate(block, operation_result, 11 | 0x1000, 0);
        self.flags |= flags::RESOURCE_HEAP | flags::RAW_BUFFERS;
        let location = self.m.i32(record * 16);
        let undef = self.m.undef(self.t.i32);
        let [d0, d1, d2, d3] = d.map(|item| self.m.i32(item));
        let (everything, alignment) = (self.m.i8(15), self.m.i32(4));
        let void = self.t.void;
        self.op(
            block,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[
                annotate_result,
                location,
                undef,
                d0,
                d1,
                d2,
                d3,
                everything,
                alignment,
            ],
        );
    }

    /// Kills the pixel in `block` when its bit of `mask` (a [`USER_QUAD_MASK`]
    /// dword) is clear: bit `(x & 1) | (y & 1) << 1` of its window position,
    /// read from input element `position` (`SV_Position`, the pixel's
    /// centre). A killed pixel goes on as a helper of its quad: it writes no
    /// target, no depth or stencil and stores nothing.
    pub fn kill_by_quad_mask(&mut self, block: usize, position: usize, bit_mask: V) {
        use super::bitcode::{Bin, Cast, pred};
        self.inputs[position].usage |= 0b11;
        let single = self.m.i32(1);
        let parity = |s: &mut Self, column: u8| {
            let arguments = [
                s.m.i32(position as u32),
                s.m.i32(0),
                s.m.i8(column),
                s.m.undef(s.t.i32),
            ];
            let operation_result = s.op(
                block,
                "loadInput.f32",
                Attr::ReadNone,
                s.t.f32,
                4,
                &arguments,
            );
            let cast_result = s.m.cast(block, Cast::FpToUi, operation_result, s.t.i32);
            s.m.bin(block, Bin::And, cast_result, single)
        };
        let x = parity(self, 0);
        let y = parity(self, 1);
        let y = self.m.bin(block, Bin::Shl, y, single);
        let bit = self.m.bin(block, Bin::Or, x, y);
        let shifted = self.m.bin(block, Bin::LShr, bit_mask, bit);
        let keep = self.m.bin(block, Bin::And, shifted, single);
        let zero = self.m.i32(0);
        let kill = self.m.cmp(block, pred::EQ, keep, zero);
        self.op(block, "discard", Attr::NoUnwind, self.t.void, 82, &[kill]);
    }

    /// `W14-MESH-WORKGROUP-FOLD` (`Gitea#5441`) + `W14-MESH-WORKGROUP-FOLD-V2`:
    /// on Wave32 hosts, folds a 64/96/128-lane mesh shader whose lanes never interact
    /// into a single 32-lane warp looping `threads / 32` times, then hoists every-iteration
    /// lane-free reads into block 0 while preserving Blackwell occupancy.
    pub(crate) fn try_fold_mesh_wave32(&mut self, passes: u32) -> bool {
        use super::by_hash::tune_table::MeshFoldMode;
        let tune_mf = tune_table::current_tune().and_then(|tv| tv.mesh_fold);
        let enable_fold = match tune_mf {
            Some(MeshFoldMode::Off) => false,
            Some(MeshFoldMode::V1 | MeshFoldMode::V1DynTrip | MeshFoldMode::V2UniformHoist) => true,
            None => w14_mesh_workgroup_fold_enabled(),
        };
        if passes & FOLD == 0 || !enable_fold || !host_uses_wave32() {
            return false;
        }
        let Some(mesh) = self.mesh else {
            return false;
        };
        if mesh.topology != 2 || self.lds_dwords != 0 || self.lds.is_some() {
            return false;
        }
        if self.wave_size.is_some_and(|w| w != 32) {
            return false;
        }
        let Some([threads, 1, 1]) = self.threads else {
            return false;
        };
        if threads <= 32 || threads % 32 != 0 || threads > 128 {
            return false;
        }
        let fold_passes = threads / 32;
        if let Some((preheader, header, latch)) =
            self.m.fold_mesh_wave32_ex(fold_passes, self.t.i32)
        {
            let do_v2 = match tune_mf {
                Some(MeshFoldMode::V2UniformHoist) => true,
                Some(MeshFoldMode::Off | MeshFoldMode::V1 | MeshFoldMode::V1DynTrip) => false,
                None => w14_mesh_workgroup_fold_v2_enabled(),
            };
            if do_v2 {
                self.m.hoist_folded_mesh_reads_at(preheader, header, latch);
            }
            if mesh_fold_dyn() {
                let post = passes & (FOLD | DEAD | LOADS);
                if post != 0 {
                    self.m.optimise_cleanup(post);
                }
            }
            self.threads = Some([32, 1, 1]);
            true
        } else {
            false
        }
    }

    pub(crate) fn optimise_for_finish(&mut self) -> (u32, bool) {
        // The clean-up, before anything is declared about the code: a
        // feature whose last use it removed must not be declared (the
        // validator compares the flags with what the code uses).
        let mut passes = shader_opt() & MODULE;
        let mut rr_adjusted = 0usize;
        if RT_SPATIAL_BYPASS.get() {
            rr_adjusted += self.m.bypass_rt_spatial_filter();
        }
        if let Some(limit) = RT_TEMPORAL_CAP.get() {
            rr_adjusted += self.m.cap_rt_temporal_resolve(limit);
        }
        if rr_adjusted > 0 {
            passes |= FOLD | DEAD;
        }
        let mut early_counts = false;
        if passes != 0 {
            if shader_d2() {
                passes |= D2;
            }
            let context = OptContext {
                is_compute: self.threads.is_some()
                    && self.mesh.is_none()
                    && self.geometry.is_none(),
                is_mesh: self.mesh.is_some(),
                threads: self.threads,
                wave_size: self.wave_size,
                host_wave: if host_uses_wave32() { 32 } else { 64 },
                title_lds_dwords: self.lds_dwords,
                total_lds_dwords: self.lds_dwords,
            };
            self.m.set_pixel(self.pixel);
            if passes & LOADS != 0
                && w4_table_span()
                && !self.m.lane_pairs
                && tune_table::current_tune().and_then(|value| value.load_vec_span) != Some(0)
            {
                self.m.checked_rewrite(|m| m.join_table_words() != 0);
            }
            let config = PassConfig::resolve(passes);
            early_counts = config.early_counts;
            self.m.run_passes(&config, &context);
            if (self.threads.is_some() || self.pixel)
                && self.mesh.is_none()
                && self.geometry.is_none()
                && passes & GUARDED != 0
            {
                self.m.guard_material_work();
            }
            self.sync_lds_global();
        }
        self.m.verify_after("optimise");
        let compact_lds = rayquery_dead_lds_enabled();
        let rayquery_dead_lds = (compact_lds || write_only_lds_strip_enabled())
            && self.strip_dead_lds_allowed
            && self.mesh.is_none()
            && !self.pixel
            && self.geometry.is_none()
            && self.threads.is_some()
            && self.lds_dwords > 0;
        let mut stripped_lds = false;
        if rayquery_dead_lds {
            let new_lds = if compact_lds {
                self.m.strip_dead_lds(self.lds_dwords)
            } else {
                self.m.strip_write_only_lds(self.lds_dwords)
            };
            stripped_lds = new_lds != self.lds_dwords;
            self.lds_dwords = new_lds;
            self.sync_lds_global();
            self.m.verify_after("strip_dead_lds");
        }
        let preloaded = if w5_e2_lds_preload_enabled()
            && !self.pixel
            && self.mesh.is_none()
            && let Some(ht) = self.host_threads()
        {
            self.m
                .preload_loop_uniform_lds(ht, &mut self.lds, &mut self.lds_dwords)
        } else {
            false
        };
        if preloaded {
            self.m.verify_after("preload_loop_uniform_lds");
        }
        let cleanup = passes & (DEAD | FOLD);
        if preloaded && cleanup != 0 {
            self.m.optimise_cleanup(cleanup);
            self.m.verify_after("lds_preload_cleanup");
            self.sync_lds_global();
        }
        if self.mesh.is_some()
            && passes & FOLD != 0
            && mesh_guard_merge()
            && self.m.checked_rewrite(|m| m.merge_mesh_guards())
        {
            self.m.optimise_cleanup(cleanup);
            self.m.verify_after("merge_mesh_guards");
            self.sync_lds_global();
        }
        let exact = self.m.exact_mesh_counts
            && !self.m.lane_pairs
            && self.mesh.is_some_and(|mesh| mesh.topology == 2)
            && passes & FOLD != 0;
        let mesh_folded = self.try_fold_mesh_wave32(passes);
        if mesh_folded {
            self.m.verify_after("fold_mesh_wave32");
        }
        // Motion runs after folding and never changes thread count or broadcasts.
        if exact
            && !mesh_folded
            && self.threads == Some([128, 1, 1])
            && self.lds_dwords == 0
            && early_counts
            && self.m.checked_rewrite(|m| m.early_mesh_counts())
        {
            self.m.optimise_cleanup(cleanup);
            self.m.verify_after("early_mesh_counts");
        }
        (passes, stripped_lds || preloaded || mesh_folded)
    }

    /// The finished container.
    pub fn finish(self) -> Vec<u8> {
        self.finish_inner(None)
    }

    pub fn finish_with_stores(self, stores: &mut StoreProvenance) -> Vec<u8> {
        self.finish_inner(Some(stores))
    }

    fn finish_inner(mut self, stores: Option<&mut StoreProvenance>) -> Vec<u8> {
        let ud_size = (self.user_data * 4).next_multiple_of(16);
        self.fix_user_data_size(ud_size);
        // This point includes by-hash and site-injected operations. Keep
        // their destinations even if optimisation replaces their SSA handles.
        let stores = stores.map(|stores| {
            *stores = self.m.store_provenance();
            stores
        });
        let (passes, rewrote) = self.optimise_for_finish();
        if let Some(stores) = stores {
            stores.merge(&self.m.store_provenance());
            stores.written_table_uavs.sort_unstable();
            stores.written_table_uavs.dedup();
        }
        if passes != 0 || rewrote {
            let consumed = self.m.usage();
            for (flag, consumed) in [
                (flags::ROVS, consumed.rovs),
                (flags::WAVE_OPS, consumed.wave_ops),
                (flags::INT64, consumed.int64),
                (flags::TYPED_UAV_LOADS, consumed.typed_uav_loads),
                (flags::RESOURCE_HEAP, consumed.heap_views),
                (flags::SAMPLER_HEAP, consumed.heap_samplers),
                (
                    flags::ATOMIC_TYPED64 | flags::ATOMIC_HEAP64,
                    consumed.atomic64,
                ),
                (flags::NATIVE_16BIT, consumed.native_16bit),
            ] {
                if !consumed {
                    self.flags &= !flag;
                }
            }
            if consumed.wave_ops {
                self.flags |= flags::WAVE_OPS;
            }
        }
        let mut resources = None;
        let mut bindings = Vec::new();
        let i32c = |s: &mut Self, number: u32| {
            let i32_result = s.m.i32(number);
            s.m.md_value(i32_result)
        };
        if self.user_data > 0
            || !self.sampler_registers.is_empty()
            || !self.root_cbvs.is_empty()
            || self.layer_cbv.is_some()
            || self.rect_draw_cbv.is_some()
            || !self.flat_tables.is_empty()
            || !self.promo_cbvs.is_empty()
            || !self.static_views.is_empty()
            || !self.root_srvs.is_empty()
            || !self.root_uavs.is_empty()
            || self.nvapi_handles.is_some()
        {
            let empty = self.m.md_str("");
            let mut cbvs = None;
            let mut cbv_list = Vec::new();
            if self.user_data > 0 {
                let arr = self.m.array(self.user_data.next_multiple_of(4), self.t.i32);
                let type_id = self.m.named_struct("UserData", vec![arr]);
                let pointer_result = self.m.ptr(type_id);
                let u = self.m.undef(pointer_result);
                let operations = vec![
                    Some(i32c(&mut self, 0)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, USER_DATA_SPACE)),
                    Some(i32c(&mut self, 0)),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, ud_size)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(operations)));
                bindings.push(Binding {
                    kind: 2,
                    space: USER_DATA_SPACE,
                    register: 0,
                    dxil_kind: 13,
                });
            }
            let blob = self.m.array(16384, self.t.i32);
            let type_id = self.m.named_struct("RootCbv", vec![blob]);
            let pointer_result = self.m.ptr(type_id);
            let u = self.m.undef(pointer_result);
            for (slot, _) in self.root_cbvs.clone() {
                let operations = vec![
                    Some(i32c(&mut self, cbv_list.len() as u32)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, ROOT_CBV_SPACE)),
                    Some(i32c(&mut self, u32::from(slot))),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, 65536)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(operations)));
                bindings.push(Binding {
                    kind: 2,
                    space: ROOT_CBV_SPACE,
                    register: u32::from(slot),
                    dxil_kind: 13,
                });
            }
            let mut promo_sorted: Vec<PromoCbv> =
                self.promo_cbvs.iter().map(|&(item, _)| item).collect();
            promo_sorted.sort_unstable_by_key(|this_promo_sorted| this_promo_sorted.reg);
            for cbv in promo_sorted {
                let operations = vec![
                    Some(i32c(&mut self, cbv_list.len() as u32)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, PROMO_CBV_SPACE)),
                    Some(i32c(&mut self, u32::from(cbv.reg))),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, 65536)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(operations)));
                bindings.push(Binding {
                    kind: 2,
                    space: PROMO_CBV_SPACE,
                    register: u32::from(cbv.reg),
                    dxil_kind: 13,
                });
            }
            for (slot, _, _) in self.flat_tables.clone() {
                let operations = vec![
                    Some(i32c(&mut self, cbv_list.len() as u32)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, FLAT_TABLE_SPACE)),
                    Some(i32c(&mut self, u32::from(slot))),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, 65536)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(operations)));
                bindings.push(Binding {
                    kind: 2,
                    space: FLAT_TABLE_SPACE,
                    register: u32::from(slot),
                    dxil_kind: 13,
                });
            }
            if self.layer_cbv.is_some() {
                let blob = self.m.array(LAYER_CONSTANTS_BYTES / 4, self.t.i32);
                let type_id = self.m.named_struct("LayerConstants", vec![blob]);
                let pointer_result = self.m.ptr(type_id);
                let u = self.m.undef(pointer_result);
                let operations = vec![
                    Some(i32c(&mut self, cbv_list.len() as u32)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, LAYER_CONSTANTS_SPACE)),
                    Some(i32c(&mut self, LAYER_CONSTANTS_REGISTER)),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, LAYER_CONSTANTS_BYTES)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(operations)));
                bindings.push(Binding {
                    kind: 2,
                    space: LAYER_CONSTANTS_SPACE,
                    register: LAYER_CONSTANTS_REGISTER,
                    dxil_kind: 13,
                });
            }
            if self.rect_draw_cbv.is_some() {
                let blob = self.m.array(RECT_DRAW_BYTES / 4, self.t.i32);
                let type_id = self.m.named_struct("RectDraw", vec![blob]);
                let pointer_result = self.m.ptr(type_id);
                let u = self.m.undef(pointer_result);
                let operations = vec![
                    Some(i32c(&mut self, cbv_list.len() as u32)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, RECT_DRAW_SPACE)),
                    Some(i32c(&mut self, RECT_DRAW_REGISTER)),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, RECT_DRAW_BYTES)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(operations)));
                bindings.push(Binding {
                    kind: 2,
                    space: RECT_DRAW_SPACE,
                    register: RECT_DRAW_REGISTER,
                    dxil_kind: 13,
                });
            }
            if !cbv_list.is_empty() {
                cbvs = Some(self.m.md_node(cbv_list));
            }
            let mut static_srvs: Vec<StaticView> = self
                .static_views
                .iter()
                .filter_map(|&(sv, _)| (!sv.uav).then_some(sv))
                .collect();
            static_srvs.sort_unstable_by_key(|static_srv| static_srv.reg);
            let mut static_uavs: Vec<StaticView> = self
                .static_views
                .iter()
                .filter_map(|&(sv, _)| sv.uav.then_some(sv))
                .collect();
            static_uavs.sort_unstable_by_key(|static_uav| static_uav.reg);
            let mut srvs = None;
            if !self.root_srvs.is_empty() || !static_srvs.is_empty() {
                let mut list = Vec::new();
                if !self.root_srvs.is_empty() {
                    let type_id = self
                        .m
                        .named_struct("struct.ByteAddressBuffer", vec![self.t.i32]);
                    let pointer_result = self.m.ptr(type_id);
                    let u = self.m.undef(pointer_result);
                    for (slot, _) in self.root_srvs.clone() {
                        // A host ray-tracing structure (`crate::emit::sites`): shape 16, its element
                        // type (tag 0) i32 (4), as the HLSL compiler declares one.
                        let rtas = sites::is_rtas_slot(slot);
                        let (u, shape, extra) = if rtas {
                            let type_id = self.m.named_struct(
                                "struct.RaytracingAccelerationStructure",
                                vec![self.t.i32],
                            );
                            let pointer_result = self.m.ptr(type_id);
                            let extra = vec![Some(i32c(&mut self, 0)), Some(i32c(&mut self, 4))];
                            (
                                self.m.undef(pointer_result),
                                16,
                                Some(self.m.md_node(extra)),
                            )
                        } else {
                            (u, 11, None)
                        };
                        let operations = vec![
                            Some(i32c(&mut self, list.len() as u32)),
                            Some(self.m.md_value(u)),
                            Some(empty),
                            Some(i32c(&mut self, ROOT_CBV_SPACE)),
                            Some(i32c(&mut self, u32::from(slot))),
                            Some(i32c(&mut self, 1)),
                            Some(i32c(&mut self, shape)),
                            Some(i32c(&mut self, 0)),
                            extra,
                        ];
                        list.push(Some(self.m.md_node(operations)));
                        bindings.push(Binding {
                            kind: 4,
                            space: ROOT_CBV_SPACE,
                            register: u32::from(slot),
                            dxil_kind: shape,
                        });
                    }
                }
                for static_srv in static_srvs {
                    let type_id = self.static_view_md_type(static_srv);
                    let pointer_result = self.m.ptr(type_id);
                    let u = self.m.undef(pointer_result);
                    let extra = if static_srv.shape == 11 {
                        None
                    } else {
                        let ex = vec![
                            Some(i32c(&mut self, 0)),
                            Some(i32c(&mut self, u32::from(static_srv.comp_ty))),
                        ];
                        Some(self.m.md_node(ex))
                    };
                    let operations = vec![
                        Some(i32c(&mut self, list.len() as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, STATIC_VIEW_SPACE)),
                        Some(i32c(&mut self, u32::from(static_srv.reg))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, u32::from(static_srv.shape))),
                        Some(i32c(&mut self, 0)),
                        extra,
                    ];
                    list.push(Some(self.m.md_node(operations)));
                    bindings.push(Binding {
                        kind: if static_srv.shape == 11 { 4 } else { 3 },
                        space: STATIC_VIEW_SPACE,
                        register: u32::from(static_srv.reg),
                        dxil_kind: u32::from(static_srv.shape),
                    });
                }
                srvs = Some(self.m.md_node(list));
            }
            let mut uavs = None;
            if !self.root_uavs.is_empty() || self.nvapi_handles.is_some() || !static_uavs.is_empty()
            {
                let no = self.m.bool(false);
                let no = self.m.md_value(no);
                let mut list = Vec::new();
                if !self.root_uavs.is_empty() {
                    let type_id = self
                        .m
                        .named_struct("struct.RWByteAddressBuffer", vec![self.t.i32]);
                    let pointer_result = self.m.ptr(type_id);
                    let u = self.m.undef(pointer_result);
                    let coherent = if self.bvh_fences || self.coherent_views {
                        let yes = self.m.bool(true);
                        self.m.md_value(yes)
                    } else {
                        no
                    };
                    for (slot, _) in self.root_uavs.clone() {
                        // Id, variable, name, space, lower bound, range size,
                        // shape (11: raw buffer), globally coherent, counter,
                        // rasterizer ordered, no extra properties.
                        let operations = vec![
                            Some(i32c(&mut self, list.len() as u32)),
                            Some(self.m.md_value(u)),
                            Some(empty),
                            Some(i32c(&mut self, ROOT_CBV_SPACE)),
                            Some(i32c(&mut self, u32::from(slot))),
                            Some(i32c(&mut self, 1)),
                            Some(i32c(&mut self, 11)),
                            Some(coherent),
                            Some(no),
                            Some(no),
                            None,
                        ];
                        list.push(Some(self.m.md_node(operations)));
                        bindings.push(Binding {
                            kind: 7,
                            space: ROOT_CBV_SPACE,
                            register: u32::from(slot),
                            dxil_kind: 11,
                        });
                    }
                }
                for static_uav in static_uavs {
                    let type_id = self.static_view_md_type(static_uav);
                    let pointer_result = self.m.ptr(type_id);
                    let u = self.m.undef(pointer_result);
                    let extra = if static_uav.shape == 11 {
                        None
                    } else {
                        let ex = vec![
                            Some(i32c(&mut self, 0)),
                            Some(i32c(&mut self, u32::from(static_uav.comp_ty))),
                        ];
                        Some(self.m.md_node(ex))
                    };
                    let operations = vec![
                        Some(i32c(&mut self, list.len() as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, STATIC_VIEW_SPACE)),
                        Some(i32c(&mut self, u32::from(static_uav.reg))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, u32::from(static_uav.shape))),
                        Some(no),
                        Some(no),
                        Some(no),
                        extra,
                    ];
                    list.push(Some(self.m.md_node(operations)));
                    bindings.push(Binding {
                        kind: if static_uav.shape == 11 { 7 } else { 6 },
                        space: STATIC_VIEW_SPACE,
                        register: u32::from(static_uav.reg),
                        dxil_kind: u32::from(static_uav.shape),
                    });
                }
                if self.nvapi_handles.is_some() {
                    let payload = self.m.array(64, self.t.i32);
                    let element = self.m.named_struct("NvMagic", vec![payload]);
                    let buffer = self
                        .m
                        .named_struct("class.RWStructuredBuffer<NvMagic>", vec![element]);
                    let pointer = self.m.ptr(buffer);
                    let undef = self.m.undef(pointer);
                    let counter = self.m.bool(true);
                    let extra = vec![Some(i32c(&mut self, 1)), Some(i32c(&mut self, 256))];
                    let extra = self.m.md_node(extra);
                    let operations = vec![
                        Some(i32c(&mut self, list.len() as u32)),
                        Some(self.m.md_value(undef)),
                        Some(empty),
                        Some(i32c(&mut self, NVAPI_SPACE)),
                        Some(i32c(&mut self, NVAPI_REGISTER)),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, 12)),
                        Some(no),
                        Some(self.m.md_value(counter)),
                        Some(no),
                        Some(extra),
                    ];
                    list.push(Some(self.m.md_node(operations)));
                    bindings.push(Binding {
                        kind: 9,
                        space: NVAPI_SPACE,
                        register: NVAPI_REGISTER,
                        dxil_kind: 12,
                    });
                }
                uavs = Some(self.m.md_node(list));
            }
            let mut samplers = None;
            if !self.sampler_registers.is_empty() {
                let type_id = self.m.named_struct("struct.SamplerState", vec![self.t.i32]);
                let pointer_result = self.m.ptr(type_id);
                let u = self.m.undef(pointer_result);
                let mut list = Vec::new();
                for (index, (register, compares)) in
                    self.declared_samplers().into_iter().enumerate()
                {
                    let operations = vec![
                        Some(i32c(&mut self, index as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, SAMPLER_SPACE)),
                        Some(i32c(&mut self, register)),
                        Some(i32c(&mut self, 1)),
                        // Sampler kind: 1 comparison.
                        Some(i32c(&mut self, u32::from(compares))),
                        None,
                    ];
                    list.push(Some(self.m.md_node(operations)));
                    bindings.push(Binding {
                        kind: 1,
                        space: SAMPLER_SPACE,
                        register,
                        dxil_kind: 14,
                    });
                }
                samplers = Some(self.m.md_node(list));
            }
            resources = Some(self.m.md_node(vec![srvs, uavs, cbvs, samplers]));
            // PSV0 lists them as the module does: CBVs, samplers, SRVs, UAVs.
            bindings.sort_by_key(|binding| match binding.kind {
                2 => 0,
                1 => 1,
                6 | 7 | 8 | 9 => 3,
                _ => 2,
            });
        }
        if let Some(this_resources) = resources {
            self.m.named_md("dx.resources", vec![this_resources]);
        }

        let graphics = self.threads.is_none() || self.mesh.is_some();
        let mut exact_view_id_table: Option<Vec<u32>> = None;
        if graphics {
            // shortcut: every output is declared to depend on every input; the
            // exact sets need a dependence pass. Drivers read this state.
            let scalars = |els: &[SigElement]| {
                els.iter()
                    .filter_map(|this_els| {
                        this_els
                            .row
                            .map(|this_row| this_row * 4 + u32::from(this_els.col + this_els.cols))
                    })
                    .max()
                    .unwrap_or(0)
            };
            let (ni, no) = (scalars(&self.inputs), scalars(&self.outputs));
            let mut resource_view = vec![ni, no];
            // Mesh shaders have no inputs: then the primitive outputs' count.
            if self.mesh.is_some() {
                resource_view.push(scalars(&self.prims));
            }
            if ni > 0 && no > 0 && e3_uniform_viewid_enabled() {
                let exact = self
                    .m
                    .exact_view_id_state(&self.inputs, &self.outputs, ni, no);
                resource_view.extend(&exact);
                exact_view_id_table = Some(exact);
            } else {
                for _ in 0..ni {
                    for index in 0..no.div_ceil(32) {
                        let bit_pattern = (no - 32 * index).min(32);
                        resource_view.push(if bit_pattern == 32 {
                            u32::MAX
                        } else {
                            (1 << bit_pattern) - 1
                        });
                    }
                }
            }
            // A geometry shader lists four streams: the other three have
            // no outputs.
            if self.geometry.is_some() {
                resource_view.extend([0, 0, 0]);
            }
            let arr = self.m.array(resource_view.len() as u32, self.t.i32);
            let elements: Vec<V> = resource_view
                .iter()
                .map(|&this_view| self.m.i32(this_view))
                .collect();
            let arr = self.m.aggregate(arr, &elements);
            let arr = self.m.md_value(arr);
            let view_node = self.m.md_node(vec![Some(arr)]);
            self.m.named_md("dx.viewIdState", vec![view_node]);
        }

        let signature_16bit = graphics
            && self
                .inputs
                .iter()
                .chain(&self.outputs)
                .chain(&self.prims)
                .any(|item| item.is_16bit());
        let instruction_16bit = self.m.uses_16bit();
        let native_16bit = signature_16bit || instruction_16bit;
        if native_16bit {
            self.flags |= flags::NATIVE_LOW_PRECISION;
        } else {
            self.flags &= !(flags::NATIVE_LOW_PRECISION | flags::LOW_PRECISION);
        }
        if instruction_16bit {
            self.flags |= flags::LOW_PRECISION;
        } else {
            self.flags &= !flags::LOW_PRECISION;
        }

        if self.pixel {
            reconcile_row_interp(&mut self.inputs);
        }
        let sigs = if graphics {
            let instruction = self.signature_md(self.inputs.clone());
            let outs = self.signature_md(self.outputs.clone());
            let prims = self.signature_md(self.prims.clone());
            Some(self.m.md_node(vec![instruction, outs, prims]))
        } else {
            None
        };
        // A pixel shader with an SV_StencilRef output (as DXC collects it).
        if self.pixel && self.outputs.iter().any(|output| output.kind == 20) {
            self.flags |= flags::STENCIL_REF;
        }
        // fcd2f8a6: set RAW_BUFFERS from the declared raw root views at finalize
        // (RTAS-only root SRVs without SLOT_TABLES/raw SRV/UAV must NOT set RAW_BUFFERS).
        // DXIL SM 6.6 dxv sets RAW_BUFFERS (1<<4) strictly from declared dx.resources
        // raw/structured SRV/UAV bindings (NOT createHandleFromHeap dynamic resources).
        let declares_raw_view = self.nvapi_handles.is_some()
            || !self.root_uavs.is_empty()
            || self
                .root_srvs
                .iter()
                .any(|&(slot, _)| !sites::is_rtas_slot(slot))
            || self.static_views.iter().any(|&(sv, _)| sv.shape == 11);
        if declares_raw_view {
            self.flags |= flags::RAW_BUFFERS;
        } else {
            self.flags &= !flags::RAW_BUFFERS;
        }
        let total_uavs = self.root_uavs.len()
            + self.static_views.iter().filter(|&&(sv, _)| sv.uav).count()
            + usize::from(self.nvapi_handles.is_some());
        if total_uavs > 8 {
            self.flags |= flags::UAVS_64;
        } else {
            self.flags &= !flags::UAVS_64;
        }
        #[cfg(test)]
        DECLARED_FLAGS.with(|f| f.set(Some(self.flags)));
        // Entry properties: shader flags (tag 0), geometry state (1),
        // thread-group size (4), wave size (11).
        let mut props = Vec::new();
        if self.flags != 0 {
            props.push(i32c(&mut self, 0));
            let i64t = self.m.int(64);
            let int_const_result = self.m.int_const(i64t, self.flags as i64);
            props.push(self.m.md_value(int_const_result));
        }
        if let Some(this_geometry) = self.geometry {
            // Input primitive (3: triangles), maximum vertices, stream
            // mask, output topology (5: triangle strips), instances.
            props.push(i32c(&mut self, 1));
            let current_state =
                [3, this_geometry.max_vertices, 1, 5, 1].map(|item| Some(i32c(&mut self, item)));
            props.push(self.m.md_node(current_state.to_vec()));
        }
        if let Some(threads) = self.host_threads() {
            let map_result = threads.map(|thread| Some(i32c(&mut self, thread)));
            let md_node_result = self.m.md_node(map_result.to_vec());
            match self.mesh {
                // Mesh state (tag 9): threads, maximum vertices and
                // primitives, topology, payload bytes.
                Some(mesh) => {
                    props.push(i32c(&mut self, 9));
                    let current_state = [
                        mesh.max_vertices,
                        mesh.max_primitives,
                        mesh.topology.into(),
                        0,
                    ]
                    .map(|item| Some(i32c(&mut self, item)));
                    let mut node = vec![Some(md_node_result)];
                    node.extend(current_state);
                    props.push(self.m.md_node(node));
                }
                None => {
                    props.push(i32c(&mut self, 4));
                    props.push(md_node_result);
                }
            }
        }
        if let Some(this_wave_size) = self.wave_size {
            if self.triangle_positions_6_10 {
                props.push(i32c(&mut self, 23));
                let n = Some(i32c(&mut self, this_wave_size));
                let zero = Some(i32c(&mut self, 0));
                props.push(self.m.md_node(vec![n, zero, zero]));
            } else {
                props.push(i32c(&mut self, 11));
                let n = Some(i32c(&mut self, this_wave_size));
                props.push(self.m.md_node(vec![n]));
            }
        }
        let props =
            (!props.is_empty()).then(|| self.m.md_node(props.into_iter().map(Some).collect()));
        let main = self.m.md_value(self.main);
        let name = self.m.md_str("main");
        let record = self
            .m
            .md_node(vec![Some(main), Some(name), sigs, resources, props]);

        let ident = self.m.md_str("velo");
        let ident = self.m.md_node(vec![Some(ident)]);
        self.m.named_md("llvm.ident", vec![ident]);
        let single = i32c(&mut self, 1);
        let six = i32c(&mut self, 6);
        let minor = if self.triangle_positions_6_10 { 10 } else { 6 };
        let minor_md = i32c(&mut self, minor);
        let version = self.m.md_node(vec![Some(single), Some(minor_md)]);
        self.m.named_md("dx.version", vec![version]);
        self.m.named_md("dx.valver", vec![version]);
        // Program kinds: 0 pixel, 1 vertex, 2 geometry, 5 compute, 13 mesh.
        let (name, category) = match (self.threads, self.pixel) {
            _ if self.mesh.is_some() => ("ms", 13u32),
            _ if self.geometry.is_some() => ("gs", 2),
            (Some(_), _) => ("cs", 5u32),
            (None, true) => ("ps", 0),
            (None, false) => ("vs", 1),
        };
        let name = self.m.md_str(name);
        let sm = self.m.md_node(vec![Some(name), Some(six), Some(minor_md)]);
        self.m.named_md("dx.shaderModel", vec![sm]);
        self.m.named_md("dx.entryPoints", vec![record]);

        if passes & (FOLD | DEAD) != (FOLD | DEAD) {
            self.m.break_loop_guard_aborts();
        }
        // dxil-spirv's structurizer (vkd3d-proton v3.1-83 and later) takes
        // the module as the lowering made it, once every loop has one latch.
        self.m.single_latches();
        self.m.verify_after("final");
        #[cfg(test)]
        FINISHED_CBUFFER_ROWS.with_borrow_mut(|table_rows| {
            if let Some(table_rows) = table_rows {
                table_rows.push(self.m.cbuffer_rows());
            }
        });
        let bitcode = self.m.write_with(native_16bit);
        let mut dxil = Vec::with_capacity(24 + bitcode.len());
        dxil.extend((category << 16 | 0x60 | minor).to_le_bytes());
        dxil.extend((((24 + bitcode.len()) / 4) as u32).to_le_bytes());
        dxil.extend(b"DXIL");
        dxil.extend((0x100 | minor).to_le_bytes());
        dxil.extend(16u32.to_le_bytes());
        dxil.extend((bitcode.len() as u32).to_le_bytes());
        dxil.extend(&bitcode);

        let mut features = 0u64;
        if self.flags & flags::DOUBLES != 0 {
            features |= 0x1;
        }
        if self.flags & flags::UAVS_64 != 0 {
            features |= 0x8;
        }
        if self.flags & flags::STENCIL_REF != 0 {
            features |= 0x200;
        }
        if self.flags & flags::TYPED_UAV_LOADS != 0 {
            features |= 0x800;
        }
        if self.flags & flags::ROVS != 0 {
            features |= 0x1000;
        }
        if self.flags & flags::WAVE_OPS != 0 {
            features |= 0x4000;
        }
        if self.flags & flags::INT64 != 0 {
            features |= 0x8000;
        }
        if self.flags & flags::BARYCENTRICS != 0 {
            features |= 0x2_0000;
        }
        if self.flags & flags::RESOURCE_HEAP != 0 {
            features |= 0x200_0000;
        }
        if self.flags & flags::SAMPLER_HEAP != 0 {
            features |= 0x400_0000;
        }
        if self.flags & flags::ATOMIC_TYPED64 != 0 {
            features |= 0x40_0000;
        }
        if self.flags & flags::ATOMIC_HEAP64 != 0 {
            features |= 0x1000_0000;
        }
        if self.flags & flags::RAYTRACING_TIER_1_1 != 0 {
            features |= 0x10_0000;
        }
        if self.flags & flags::LOW_PRECISION != 0 && self.flags & flags::NATIVE_LOW_PRECISION != 0 {
            features |= 0x4_0000;
        }
        let sfi0 = features.to_le_bytes();
        let isg1 = program_signature(&self.inputs, true);
        let osg1 = program_signature(&self.outputs, false);
        let flag = if self.pixel {
            self.outputs
                .iter()
                .any(|output| (17..=19).contains(&output.kind))
        } else {
            self.outputs.iter().any(|output| output.kind == 3)
        };
        let psv0 = container::psv(&Psv {
            stage: category as u8,
            flag: flag && self.threads.is_none(),
            inputs: &self.inputs,
            outputs: &self.outputs,
            prims: &self.prims,
            mesh: self.mesh.map(|this_mesh| (this_mesh, self.lds_dwords * 4)),
            geometry: self
                .geometry
                .map(|this_geometry| this_geometry.max_vertices),
            bindings: &bindings,
            threads: self.host_threads().unwrap_or_default(),
            wave_size: self.wave_size,
            view_id_table: exact_view_id_table.as_deref(),
            group_shared_bytes: self
                .triangle_positions_6_10
                .then(|| self.m.group_shared_bytes()),
        });
        let digest = [0u8; 20];
        let psg1 = program_signature(&self.prims, false);
        let mut pieces: Vec<(&[u8; 4], &[u8])> =
            vec![(b"SFI0", &sfi0), (b"ISG1", &isg1), (b"OSG1", &osg1)];
        if self.mesh.is_some() {
            pieces.push((b"PSG1", &psg1));
        }
        pieces.extend([(b"PSV0", &psv0[..]), (b"HASH", &digest), (b"DXIL", &dxil)]);
        container::build(&pieces)
    }

    /// The user-data buffer's annotation carries its size, known only now.
    fn fix_user_data_size(&mut self, size: u32) {
        let previous = [self.m.i32(13), self.m.i32(u32::MAX)];
        let previous = self.m.aggregate(self.t.props, &previous);
        let updated = [self.m.i32(13), self.m.i32(size)];
        let updated = self.m.aggregate(self.t.props, &updated);
        self.m.replace_const(previous, updated);
    }

    fn signature_md(&mut self, elements: Vec<SigElement>) -> Option<Md> {
        if elements.is_empty() {
            return None;
        }
        let mut list = Vec::new();
        for (identifier, element) in elements.iter().enumerate() {
            let c32 = |s: &mut Self, number: u32| {
                let i32_result = s.m.i32(number);
                Some(s.m.md_value(i32_result))
            };
            let c8 = |s: &mut Self, number: u8| {
                let i8_result = s.m.i8(number);
                Some(s.m.md_value(i8_result))
            };
            let idx = c32(self, element.index);
            let indices = Some(self.m.md_node(vec![idx]));
            let usage = if element.usage != 0 {
                let (marker, bit_mask) = (c32(self, 3), c32(self, u32::from(element.usage)));
                Some(self.m.md_node(vec![marker, bit_mask]))
            } else {
                None
            };
            let operations = vec![
                c32(self, identifier as u32),
                Some(self.m.md_str(&element.name)),
                c8(self, element.comp),
                c8(self, element.kind),
                indices,
                c8(self, element.interp),
                c32(self, 1),
                c8(self, element.cols),
                c32(self, element.row.unwrap_or(u32::MAX)),
                c8(
                    self,
                    if element.row.is_some() {
                        element.col
                    } else {
                        u8::MAX
                    },
                ),
                usage,
            ];
            list.push(Some(self.m.md_node(operations)));
        }
        Some(self.m.md_node(list))
    }
}

fn program_signature(elements: &[SigElement], input: bool) -> Vec<u8> {
    let mut signature = container::signature(elements, input);
    const HEADER_SIZE: usize = 8;
    const ROW_SIZE: usize = 32;
    let table_rows = &mut signature[HEADER_SIZE..HEADER_SIZE + elements.len() * ROW_SIZE];
    let (table_rows, []) = table_rows.as_chunks_mut::<ROW_SIZE>() else {
        unreachable!()
    };
    // The validator orders elements packed in the same register by their
    // semantic-name offsets. The names themselves stay in metadata order.
    table_rows.sort_by_key(|table_row| {
        let field = |begin| u32::from_le_bytes(table_row[begin..begin + 4].try_into().unwrap());
        (field(20), field(4))
    });
    signature
}

#[cfg(test)]
#[test]
fn packed_signature_rows_follow_semantic_name_offsets() {
    let element = |name: &str, table_row, column| SigElement {
        name: name.into(),
        index: 0,
        kind: 0,
        comp: 9,
        interp: 2,
        row: Some(table_row),
        col: column,
        cols: 1,
        usage: 1,
        half: false,
    };
    let elements = [
        element("COLUMN_Y", 1, 1),
        element("LATER_REGISTER", 2, 0),
        element("COLUMN_X", 1, 0),
    ];
    for input in [true, false] {
        let signature = program_signature(&elements, input);
        let name_start = 8 + 32 * elements.len();
        let bit_mask = |table_row: usize| signature[8 + 32 * table_row + 24];
        let name_offset = |table_row: usize| {
            let location = 8 + 32 * table_row + 4;
            u32::from_le_bytes(signature[location..location + 4].try_into().unwrap()) as usize
        };
        assert_eq!([bit_mask(0), bit_mask(1), bit_mask(2)], [2, 1, 1]);
        assert_eq!(name_offset(0), name_start);
        assert_eq!(name_offset(1), name_start + 9 + 15);
        assert_eq!(name_offset(2), name_start + 9);
        assert_eq!(
            &signature[name_start..],
            b"COLUMN_Y\0LATER_REGISTER\0COLUMN_X\0"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::{Bin, Term};

    fn slow_op(
        shader: &mut Shader,
        block: usize,
        name: &str,
        attribute: Attr,
        result: Ty,
        opcode: u32,
        arguments: &[V],
    ) -> V {
        let mut parameters = vec![shader.t.i32];
        parameters.extend(arguments.iter().map(|&argument| shader.m.type_of(argument)));
        let fty = shader.m.func_ty(result, parameters);
        shader.m.ptr(fty);
        let function_result =
            shader
                .m
                .function(&format!("dx.op.{name}"), fty, Some(attribute), false);
        let mut everything = vec![shader.m.i32(opcode)];
        everything.extend(arguments);
        shader.m.call(block, function_result, everything)
    }

    #[test]
    fn store_provenance_scans_injected_stores_and_ignores_a_read_only_root() {
        use crate::emit::StoreProvenance as Stores;
        let build = |write| {
            let mut shader = Shader::new(false);
            shader.threads = Some([1, 1, 1]);
            let block = shader.entry;
            let raw_handle = shader.root_uav_handle(0);
            let zero = shader.m.i32(0);
            let unused = shader.m.undef(shader.t.i32);
            let bit_mask = shader.m.i8(1);
            let alignment = shader.m.i32(4);
            if write {
                shader.op(
                    block,
                    "rawBufferStore.i32",
                    Attr::NoUnwind,
                    shader.t.void,
                    140,
                    &[
                        raw_handle, zero, unused, zero, unused, unused, unused, bit_mask, alignment,
                    ],
                );
            }
            shader.m.terminate(block, Term::Ret);
            let mut stores = Stores::no_stores();
            let raw_bytes = shader.finish_with_stores(&mut stores);
            (raw_bytes, stores)
        };
        let (reader, stores) = build(false);
        assert!(stores.is_read_only());
        assert!(Stores::scan_dxil(&reader).is_read_only());
        let (writer, stores) = build(true);
        assert_eq!(stores.store_flags, Stores::STORES_ROOT_UAV);
        assert!(stores.accesses_resources);
        assert_eq!(
            Stores::scan_dxil(&writer).store_flags,
            Stores::STORES_ROOT_UAV | Stores::STORES_DYNAMIC_HEAP_BUF
        );
        assert_eq!(
            Stores::scan_dxil(&writer[..writer.len() - 1]),
            Stores::unknown()
        );
    }

    fn build_shader(use_fast: bool) -> Vec<u8> {
        let mut shader = Shader::new(false);
        shader.threads = Some([64, 1, 1]);
        let this_entry = shader.entry;
        let h_srv = shader.root_srv_handle(0);
        let h_uav = shader.root_uav_handle(1);
        let zero = shader.m.i32(0);
        let single = shader.m.i32(1);
        let undef = shader.m.undef(shader.t.i32);
        let four = shader.m.i32(4);
        let bit_mask = shader.m.i8(15);
        let i32t = shader.t.i32;
        let resource_result = shader
            .m
            .named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let voidt = shader.t.void;
        let mut accumulated = zero;
        let thread_id = if use_fast {
            shader.op(
                this_entry,
                "threadId.i32",
                Attr::ReadNone,
                i32t,
                93,
                &[zero],
            )
        } else {
            slow_op(
                &mut shader,
                this_entry,
                "threadId.i32",
                Attr::ReadNone,
                i32t,
                93,
                &[zero],
            )
        };
        for step in 0..16u32 {
            let off = shader.m.i32(step * 4);
            let loaded = if use_fast {
                shader.op(
                    this_entry,
                    "rawBufferLoad.i32",
                    Attr::ReadOnly,
                    resource_result,
                    139,
                    &[h_srv, off, undef, bit_mask, four],
                )
            } else {
                slow_op(
                    &mut shader,
                    this_entry,
                    "rawBufferLoad.i32",
                    Attr::ReadOnly,
                    resource_result,
                    139,
                    &[h_srv, off, undef, bit_mask, four],
                )
            };
            let v0 = shader.m.extract(this_entry, loaded, 0);
            let running_sum = if use_fast {
                shader.op(
                    this_entry,
                    "binary.i32",
                    Attr::ReadNone,
                    i32t,
                    40,
                    &[v0, accumulated],
                )
            } else {
                slow_op(
                    &mut shader,
                    this_entry,
                    "binary.i32",
                    Attr::ReadNone,
                    i32t,
                    40,
                    &[v0, accumulated],
                )
            };
            accumulated = shader.m.bin(this_entry, Bin::Add, running_sum, single);
        }
        let store_off = thread_id;
        if use_fast {
            shader.op(
                this_entry,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                voidt,
                140,
                &[
                    h_uav,
                    store_off,
                    undef,
                    accumulated,
                    accumulated,
                    accumulated,
                    accumulated,
                    bit_mask,
                    four,
                ],
            );
        } else {
            let latest = shader.m.i32(0x7fff_ffc0);
            let clamped = slow_op(
                &mut shader,
                this_entry,
                "binary.i32",
                Attr::ReadNone,
                i32t,
                40,
                &[store_off, latest],
            );
            slow_op(
                &mut shader,
                this_entry,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                voidt,
                140,
                &[
                    h_uav,
                    clamped,
                    undef,
                    accumulated,
                    accumulated,
                    accumulated,
                    accumulated,
                    bit_mask,
                    four,
                ],
            );
        }
        shader.m.terminate(this_entry, Term::Ret);
        shader.finish()
    }

    #[test]
    fn bvh_fences_make_root_and_heap_uavs_globally_coherent() {
        let emit = |enabled| {
            super::recording(|| {
                let mut shader = Shader::new(false);
                shader.threads = Some([64, 1, 1]);
                shader.bvh_fences = enabled;
                let this_entry = shader.entry;
                shader.root_uav_handle(0);
                shader.root_srv_handle(0);
                let slot = shader.m.i32(7);
                shader.heap_handle(this_entry, slot, false, true, (0x100b, 0));
                shader.heap_handle(this_entry, slot, false, true, (0x100a, 0x105));
                shader.m.terminate(this_entry, Term::Ret);
                shader.finish()
            })
        };
        let (off, off_operations) = emit(false);
        let (on, on_operations) = emit(true);
        assert_ne!(off, on);
        let handles = |operations: &[String]| {
            operations
                .iter()
                .filter(|operation| operation.starts_with("handle "))
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            handles(&off_operations),
            [
                "handle 0x100b 0x0",
                "handle 0xb 0x0",
                "handle 0x100b 0x0",
                "handle 0x100a 0x105"
            ]
        );
        assert_eq!(
            handles(&on_operations),
            [
                "handle 0x500b 0x0",
                "handle 0xb 0x0",
                "handle 0x500b 0x0",
                "handle 0x500a 0x105"
            ]
        );
    }

    #[test]
    fn coherent_views_make_root_and_heap_uavs_globally_coherent() {
        let emit = |enabled| {
            super::recording(|| {
                let mut shader = Shader::new(false);
                shader.threads = Some([1024, 1, 1]);
                shader.coherent_views = enabled;
                let this_entry = shader.entry;
                shader.root_uav_handle(0);
                shader.root_srv_handle(0);
                let slot = shader.m.i32(7);
                shader.heap_handle(this_entry, slot, false, false, (0x100a, 0x405));
                shader.m.terminate(this_entry, Term::Ret);
                shader.finish()
            })
        };
        let (off, off_operations) = emit(false);
        let (on, on_operations) = emit(true);
        assert_ne!(off, on);
        let handles = |operations: &[String]| {
            operations
                .iter()
                .filter(|operation| operation.starts_with("handle "))
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            handles(&off_operations),
            ["handle 0x100b 0x0", "handle 0xb 0x0", "handle 0x100a 0x405"]
        );
        assert_eq!(
            handles(&on_operations),
            ["handle 0x500b 0x0", "handle 0xb 0x0", "handle 0x500a 0x405"]
        );
    }

    #[test]
    fn shader_op_fast_path_matches_slow_path_bit_exact() {
        assert_eq!(build_shader(true), build_shader(false));
    }

    #[test]
    fn raw_load_bound_clamps_the_wrapped_sum_not_its_base() {
        use crate::emit::bitcode::Cast;

        let mut shader = Shader::new(false);
        shader.threads = Some([64, 1, 1]);
        let this_entry = shader.entry;
        let h_srv = shader.root_srv_handle(0);
        let (zero, k4, undef, four, bit_mask) = (
            shader.m.i32(0),
            shader.m.i32(4),
            shader.m.undef(shader.t.i32),
            shader.m.i32(4),
            shader.m.i8(15),
        );
        let resource_result = shader.t.res_ret;
        let initial = shader.op(
            this_entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            resource_result,
            139,
            &[h_srv, zero, undef, bit_mask, four],
        );
        let base_f = shader.m.extract(this_entry, initial, 0);
        let base = shader
            .m
            .cast(this_entry, Cast::Bitcast, base_f, shader.t.i32);
        let running_sum = shader.m.bin(this_entry, Bin::Add, base, k4);
        let load = shader.op(
            this_entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            resource_result,
            139,
            &[h_srv, running_sum, undef, bit_mask, four],
        );
        let location = shader.m.call_operand(load, 2).expect("the load's offset");
        for (value, read) in [
            (0xFFFF_FFFC, 0),
            (0xFFFF_FFFF, 3),
            (8, 12),
            (0x7fff_ff90, 0x7fff_ff94),
            (0x7fff_ffd0, 0x7fff_ffc0),
        ] {
            assert_eq!(
                shader
                    .m
                    .offset_given(location, &|x| (x == base).then_some(value)),
                Some(read),
                "base {value:#x} plus 4"
            );
        }
    }

    #[test]
    fn raw_load_bound_shares_constants_reach_base_and_skips_preclamped() {
        use crate::emit::bitcode::{Bin, Cast, Term};

        let (raw_bytes, recorded) = super::recording(|| {
            let mut shader = Shader::new(false);
            shader.threads = Some([64, 1, 1]);
            let this_entry = shader.entry;
            let h_srv = shader.root_srv_handle(0);
            let h_uav = shader.root_uav_handle(1);
            let zero = shader.m.i32(0);
            let k4 = shader.m.i32(4);
            let k1032 = shader.m.i32(1032);
            let undef = shader.m.undef(shader.t.i32);
            let four = shader.m.i32(4);
            let bit_mask = shader.m.i8(15);
            let resource_result = shader.t.res_ret;

            let initial = shader.op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                resource_result,
                139,
                &[h_srv, zero, undef, bit_mask, four],
            );
            let shift_f = shader.m.extract(this_entry, initial, 0);
            let shift = shader
                .m
                .cast(this_entry, Cast::Bitcast, shift_f, shader.t.i32);
            shader.shifts.insert(shift);

            let dyn_raw_f = shader.m.extract(this_entry, initial, 1);
            let dyn_raw = shader
                .m
                .cast(this_entry, Cast::Bitcast, dyn_raw_f, shader.t.i32);
            let bound = shader.m.i32(0x7FFF_FFB0);
            let dyn_clamped = shader.op(
                this_entry,
                "binary.i32",
                Attr::ReadNone,
                shader.t.i32,
                40,
                &[dyn_raw, bound],
            );
            shader.clamped.insert(dyn_clamped);

            let off4 = shader.m.bin(this_entry, Bin::Add, shift, k4);
            let off1032 = shader.m.bin(this_entry, Bin::Add, shift, k1032);
            let r0 = shader.op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                resource_result,
                139,
                &[h_srv, shift, undef, bit_mask, four],
            );
            let r1 = shader.op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                resource_result,
                139,
                &[h_srv, off4, undef, bit_mask, four],
            );
            let r2 = shader.op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                resource_result,
                139,
                &[h_srv, off1032, undef, bit_mask, four],
            );
            let r3 = shader.op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                resource_result,
                139,
                &[h_srv, dyn_clamped, undef, bit_mask, four],
            );
            let v0 = shader.m.extract(this_entry, r0, 0);
            let v1 = shader.m.extract(this_entry, r1, 0);
            let v2 = shader.m.extract(this_entry, r2, 0);
            let v3 = shader.m.extract(this_entry, r3, 0);
            shader.op(
                this_entry,
                "rawBufferStore.f32",
                Attr::NoUnwind,
                shader.t.void,
                140,
                &[h_uav, zero, undef, v0, v1, v2, v3, bit_mask, four],
            );
            shader.m.terminate(this_entry, Term::Ret);
            shader.finish()
        });
        assert!(!raw_bytes.is_empty());
        let umins = recorded
            .iter()
            .filter(|this_recorded| *this_recorded == "binary.i32")
            .count();
        assert_eq!(
            umins, 4,
            "1 explicit dyn_clamped + 3 shared UMin(shift, CONSTANTS_REACH), 0 extra on dyn_clamped or const 0"
        );
    }
}

#[cfg(test)]
thread_local! {
    /// While set ([`recording`]): the `dx.op` calls a translation on this
    /// thread emits, by name, and its handles' properties, in order.
    static RECORDED: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn record(subject: impl FnOnce() -> String) {
    RECORDED.with(|r| {
        if let Some(everything) = r.borrow_mut().as_mut() {
            everything.push(subject());
        }
    });
}

/// Runs `f`, and gives what it emitted ([`RECORDED`]) with its result.
#[cfg(test)]
pub(crate) fn recording<T>(callback: impl FnOnce() -> T) -> (T, Vec<String>) {
    RECORDED.with(|r| *r.borrow_mut() = Some(Vec::new()));
    let output = callback();
    let everything = RECORDED.with(|r| r.borrow_mut().take()).unwrap_or_default();
    (output, everything)
}

fn reconcile_row_interp(elements: &mut [SigElement]) {
    let mut table_rows: HashMap<u32, (bool, Option<u8>)> = HashMap::default();
    for e in elements.iter().filter(|element| element.interp != 0) {
        let Some(table_row) = e.row else { continue };
        let record = table_rows.entry(table_row).or_insert((false, None));
        if e.kind == 13 || !matches!(e.comp, 8 | 9) {
            record.0 = true;
        } else if e.usage != 0 && record.1.is_none() {
            record.1 = Some(e.interp);
        }
    }
    for element in elements.iter_mut().filter(|element| element.interp != 0) {
        let Some(&(constant, consumed)) =
            element.row.and_then(|table_row| table_rows.get(&table_row))
        else {
            continue;
        };
        if constant {
            element.interp = 1;
        } else if let Some(chosen_mode) = consumed.filter(|_| element.usage == 0) {
            element.interp = chosen_mode;
        }
    }
}

#[cfg(test)]
mod reconcile_row_interp_tests {
    use super::{SigElement, reconcile_row_interp};

    fn sig(
        table_row: u32,
        column: u8,
        category: u8,
        comp: u8,
        interp: u8,
        usage: u8,
    ) -> SigElement {
        SigElement {
            name: "TEXCOORD".into(),
            index: u32::from(column),
            kind: category,
            comp,
            interp,
            row: Some(table_row),
            col: column,
            cols: 1,
            usage,
            half: comp == 8,
        }
    }

    fn modes(elements: &[SigElement]) -> Vec<u8> {
        elements.iter().map(|element| element.interp).collect()
    }

    #[test]
    fn reconcile_row_interp_gives_unread_siblings_the_mode_of_the_read_element() {
        let mut table_row = vec![
            sig(0, 0, 0, 9, 1, 1),
            sig(0, 1, 0, 9, 2, 0),
            sig(1, 0, 0, 9, 2, 1),
        ];
        reconcile_row_interp(&mut table_row);
        assert_eq!(modes(&table_row), [1, 1, 2]);
    }

    #[test]
    fn reconcile_row_interp_keeps_f16_rows_interpolated() {
        let mut table_row = vec![
            sig(0, 0, 0, 8, 2, 1),
            sig(0, 1, 0, 8, 2, 0),
            sig(0, 2, 0, 9, 2, 0),
        ];
        reconcile_row_interp(&mut table_row);
        assert_eq!(modes(&table_row), [2, 2, 2]);
    }

    #[test]
    fn reconcile_row_interp_makes_a_row_with_an_integer_or_front_face_constant() {
        let mut table_row = vec![
            sig(0, 0, 0, 5, 1, 1),
            sig(0, 1, 0, 9, 2, 1),
            sig(1, 0, 13, 9, 2, 1),
            sig(1, 1, 0, 8, 4, 0),
        ];
        reconcile_row_interp(&mut table_row);
        assert_eq!(modes(&table_row), [1, 1, 1, 1]);
    }

    #[test]
    fn reconcile_row_interp_leaves_rowless_and_modeless_elements_alone() {
        let mut table_row = vec![
            sig(0, 0, 0, 9, 0, 1),
            sig(0, 1, 0, 5, 1, 1),
            SigElement {
                row: None,
                ..sig(0, 2, 3, 9, 4, 1)
            },
        ];
        reconcile_row_interp(&mut table_row);
        assert_eq!(modes(&table_row), [0, 1, 4]);
    }
}

thread_local! {
    static RT_TEMPORAL_CAP: std::cell::Cell<Option<f32>> = const { std::cell::Cell::new(None) };
    static RT_SPATIAL_BYPASS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn with_rt_temporal_cap<R>(
    limit: Option<f32>,
    bypass_spatial: bool,
    callback: impl FnOnce() -> R,
) -> R {
    with_translation_setting(&RT_TEMPORAL_CAP, limit, || {
        with_translation_setting(&RT_SPATIAL_BYPASS, bypass_spatial, callback)
    })
}

#[cfg(test)]
mod rt_cap_tls_tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    #[test]
    fn with_rt_temporal_cap_restores_on_unwind() {
        assert_eq!(RT_TEMPORAL_CAP.get(), None);
        assert!(!RT_SPATIAL_BYPASS.get());
        let catch_unwind_result = catch_unwind(AssertUnwindSafe(|| {
            with_rt_temporal_cap(Some(0.5), true, || {
                assert_eq!(RT_TEMPORAL_CAP.get(), Some(0.5));
                assert!(RT_SPATIAL_BYPASS.get());
                panic!("rt temporal cap unwind");
            })
        }));
        assert!(catch_unwind_result.is_err());
        assert_eq!(RT_TEMPORAL_CAP.get(), None);
        assert!(!RT_SPATIAL_BYPASS.get());
    }
}
