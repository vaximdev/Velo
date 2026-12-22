//! Rules for single programs, keyed by hash: what the general forms cannot give a program, and
//! what in its console code justifies the exception. The title is never updated, so a program's
//! code never changes and a rule here is for good. A rule belongs here when only that program
//! needs it; what many programs need is a rule of the translation itself.
//!
//! Three kinds of rule, each with the key available where it is consulted:
//!
//! - Replaced code ([`CODE`]): a stretch of the program's GFX10 code is swapped for other
//!   GFX10 code before the program is decoded (a program may have several such stretches),
//!   on a host of 32-lane waves or on every host as the rule says ([`replace_code`],
//!   consulted from [`crate::native::NativeProgram::patched_code`], which every translation
//!   path builds its IR from). What follows – IR, structurisation, lowering – then treats the
//!   program like any other. The key is the length and FNV-1a of the code, the only bytes
//!   that path holds. Code replaced to keep more in LDS than the title's build of the program
//!   allocates gets its LDS by the same key ([`LDS_BYTES`]).
//! - Lowering rules ([`Rules`], [`TABLE`]): what the lowering does differently for the
//!   program ([`rules`], entered in `emit` for every form tried). The key is the first 8
//!   bytes of the BLAKE3 hash of the container's `DXIL` part (the console code and its stage
//!   data): the 16 hex digits whose first 8 the `translate` tool prints as `~code` beside a
//!   container's `#hash`.
//!
//! - Rules by the program's own hash ([`Rule`], [`WHOLE`], and the
//!   lowering lists [`ALIKE`], [`HALF_WAVE_LDS`], [`BATCHED_LANE_READS`], [`COUNTED_VIEWS`],
//!   [`CHOSEN_SAMPLERS`], [`OWN_BARRIERS`], [`ORDERED_VIEWS`], [`EXCHANGED_ADDS`],
//!   [`STRIPPED_GONE`]): a
//!   form chosen for the program in `emit`, or a lowering detail ([`rule`],
//!   [`lowering`], [`stripped_gone`]: the lists' analyses are general, the lists say for which
//!   programs they are on). The key is the hash a program is known by ([`hash`]): the first 16 hex digits of the BLAKE3 of
//!   its container, which the saved shaders, the logs and the crash reports name it with.
//!
//! Containers that differ only around the code share either of the first two keys, so such a
//! rule holds for each of them; a rule of the third kind is for the one container.

#[path = "by_hash/rr_raw.rs"]
pub(super) mod raw_sites;
use super::bitcode::opt;
use super::bitcode::opt::BlackwellRegProfile;
use super::blackwell_reg_config;
use super::cs_single_root_enabled;
use super::e3_gfx_uldc_ps_s2_cap;
use super::e3_gfx_uldc_s3_enabled;
use super::f1_fast_scan_enabled;
use super::f16_ssa_enabled;
use super::fixed_lds_stores_enabled;
use super::flm_fmad_enabled;
use super::hdr_join;
use super::host_nvidia;
use super::host_uses_wave32;
use super::legacy_mul_zero_sign_enabled;
use super::load_vectorize_align_enabled;
use super::lower;
use super::lower::WIDE_JOIN_PROGRAMS;
use super::mesh_f16_intrinsic_sram_enabled;
use super::mesh_fp16_io_enabled;
use super::mesh_guard_merge;
use super::native_blackwell_wave32;
use super::nv_uniform_size_view_enabled;
use super::promo_window_enabled;
use super::rayquery_dead_lds_enabled;
use super::root_translation_overrides;
use super::shadow_191ecaed_wave32_enabled;
use super::sites;
use super::sites::sun_shadows;
use super::translated_program;
use super::uldc_cs_s2_only_enabled;
use super::uldc_cs_s3_only_enabled;
use super::uldc_skip_mesh_enabled;
use super::unread_query_state_drop_enabled;
use super::w5_e2_lds_preload_enabled;
use super::w32_cbv_remat_enabled;
use super::w32_pressure_hoist_enabled;
use super::w32_pressure_v2_enabled;
use super::wave_scalar_tests_enabled;
use super::write_only_lds_strip_enabled;
use crate::HwStage;
use crate::NativeProgram;
use crate::SCOPED_DIGESTS;
use crate::dxbc;
use crate::gfx10;
use crate::gfx10::Encoding;
use crate::native::ComputeIo;
use crate::with_translation_setting;
pub(super) use raw_sites::with_rr_raw;
pub use raw_sites::{RR_RAW, RrRaw, rr_raw};
use std::env;
use std::iter;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
pub(crate) mod tune_table;

use super::bitcode::opt::sm120_picks;
use crate::dxbc::{Container, FourCC};
use crate::ir::Reg;

/// A stretch of one program's code replaced by other code.
pub(crate) struct Code {
    /// The key: the length in bytes and the FNV-1a (64-bit) of the program's GFX10 code as
    /// stored, which is what is replaced. (Containers that differ only around the code share a
    /// rule.)
    pub len: usize,
    pub fnv: u64,
    /// The bytes replaced, `from..to`: `words`, then `s_nop` up to `to`.
    pub from: usize,
    pub to: usize,
    pub words: &'static [u32],
    /// Whether the rule holds on every host, or only on one of 32-lane waves (code that has
    /// no form there; a host with the console's waves runs the title's code as it is).
    pub every_host: bool,
}

/// The table.
pub(crate) const CODE: &[Code] = include!("by_hash/code.rs");

/// The replacement of CS_DefragHeap_ComputeRelocations' scan (0xcc..0x5dc), for the two builds
/// of the program in [`CODE`]: see the comment of the first.
const DEFRAG_SCAN: &[u32] = include!("by_hash/defrag_scan.rs");

const S_NOP: u32 = 0xBF80_0000;

/// The rules of [`CODE`] for a program's GFX10 code as stored, on this host, in the table's
/// order: a program may have several, each a stretch of its own.
fn code_rules(code: &[u8]) -> impl Iterator<Item = &'static Code> {
    let (length, fnv) = (code.len(), code_key(code));
    CODE.iter()
        .filter(|this_code| this_code.every_host || host_uses_wave32())
        .filter(move |this_code| this_code.len == length && this_code.fnv == fnv)
}

/// `code` (a program's GFX10 code as stored) with what [`CODE`] replaces in that program on
/// this host.
pub(crate) fn replace_code(code: &mut [u8]) {
    let rules: Vec<&Code> = code_rules(code).collect();
    sun_shadows::patch_code(code);
    for rule in rules {
        let data_words = rule.words.iter().copied().chain(iter::repeat(S_NOP));
        for (index, data_word) in (rule.from..rule.to).step_by(4).zip(data_words) {
            code[index..index + 4].copy_from_slice(&data_word.to_le_bytes());
        }
    }
}

/// The FNV-1a (64-bit) of a program's code as stored: with the code's length, the key of a
/// [`Code`] rule.
pub fn code_key(raw_bytes: &[u8]) -> u64 {
    raw_bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Compute programs that get more LDS than their header allocates
/// (`native::ComputeIo::lds_bytes`): (the length and the FNV-1a of the program's code as
/// stored, the bytes of thread-group shared memory the program has on the host). For code that
/// [`CODE`] changes, on every host, to keep more in LDS than the title's build of the program
/// does, and keyed as those rules are so that the two cannot part: the lowering takes an LDS
/// address to be inside the program's LDS (the shortcut at `lower`'s `ds_*` instructions). What
/// each program keeps there: with the entries.
const LDS_BYTES: &[(usize, u64, u32)] = include!("by_hash/lds_bytes.rs");

/// [`LDS_BYTES`]' entry for a program's code as stored.
fn lds_rule(code: &[u8]) -> Option<u32> {
    let length = code.len();
    if !LDS_BYTES.iter().any(|lds_byte| lds_byte.0 == length) {
        return None;
    }
    lds_rule_for_key(length, code_key(code))
}

/// [`lds_rule`] of a program whose code has `len` bytes and [`code_key`] `fnv`.
fn lds_rule_for_key(length: usize, fnv: u64) -> Option<u32> {
    LDS_BYTES
        .iter()
        .find(|lds_byte| lds_byte.0 == length && lds_byte.1 == fnv)
        .map(|lds_byte| lds_byte.2)
}

/// The LDS of a compute program, in bytes: [`LDS_BYTES`]' for its code (as stored), or what
/// its header allocates.
pub(super) fn lds_bytes(code: &[u8], compute_io: &ComputeIo) -> u32 {
    lds_rule(code).unwrap_or_else(|| compute_io.lds_bytes())
}

/// What is overridden for one program. The default overrides nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Rules {
    /// `ds_swizzle_b32` gives 0 for a source lane outside EXEC, as the ISA has it (the
    /// instruction reads `thread_valid[j] ? data[j] : 0`), where every lane of the wave walks
    /// the code and EXEC is each lane's guard. Without the rule a swizzle reads whatever the
    /// source lane's register holds.
    pub swizzle_exec: bool,
    /// Registers whose values coming into a join over one of its edges the console never
    /// reads ([`Unread`]): the lowering takes those edges for dead (`Lower::live_edges`), so a
    /// value without a host form there stops nothing. The entry's comment says why no lane
    /// that comes that way reads them.
    pub unread: &'static [Unread],
}

/// Registers no lane carries to a read over one edge into a join: the join's and the
/// predecessor's block, each by the offset of its first instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unread {
    pub join: usize,
    pub from: usize,
    pub regs: &'static [Reg],
}

/// (code hash, the saved container and the program's name, what is overridden).
const TABLE: &[(u64, &str, Rules)] = include!("by_hash/rules.rs");

/// The key of the program in `c`: see the module notes. None without a `DXIL` part.
fn key(container: &Container) -> Option<u64> {
    let code = container.part(FourCC::DXIL)?.data;
    let digest = blake3::hash(code);
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest.as_bytes()[..8]);
    Some(u64::from_be_bytes(first))
}

/// The rules of the program in `c`.
pub(super) fn rules(container: &Container) -> Rules {
    let Some(lookup_key) = key(container) else {
        return Rules::default();
    };
    let Some(table_row) = TABLE.iter().find(|table_row| table_row.0 == lookup_key) else {
        return Rules::default();
    };
    table_row.2
}

thread_local! {
    /// The rules of the program being emitted on this thread ([`enter`]).
    static CURRENT: std::cell::Cell<Rules> =
        const { std::cell::Cell::new(Rules { swizzle_exec: false, unread: &[] }) };
}

/// Restores the rules that held before [`enter`] when dropped.
pub(super) struct Entered(Rules);

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(self.0);
    }
}

/// Makes `rules` the current ones on this thread until the result is dropped: the lowering
/// reads them ([`current`]) for every form of the program it tries.
pub(super) fn enter(rules: Rules) -> Entered {
    Entered(CURRENT.replace(rules))
}

/// The rules of the program being emitted on this thread; none outside [`enter`].
pub(super) fn current() -> Rules {
    CURRENT.get()
}

thread_local! {
    /// The hash of the program being emitted on this thread ([`enter_hash`]).
    static HASH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Restores the hash that held before [`enter_hash`] when dropped.
pub(super) struct EnteredHash(u64);

impl Drop for EnteredHash {
    fn drop(&mut self) {
        HASH.set(self.0);
    }
}

/// Makes `hash` ([`hash`]) the current program's on this thread until the result is dropped.
pub(super) fn enter_hash(digest: u64) -> EnteredHash {
    EnteredHash(HASH.replace(digest))
}

/// The hash of the program being emitted on this thread; 0 outside [`enter_hash`].
pub(super) fn current_hash() -> u64 {
    HASH.get()
}

/// Keep the original control flow where forwarding increases pressure on sm_120.
pub(super) fn keep_phi_forwarders() -> bool {
    current_hash() == 0xd85f_296e_a9ad_e00b && native_blackwell_wave32()
}

/// Keep the original shuffles where folding increased sm_120 code size, registers or
/// local memory, or reduced occupancy (RTX PRO 6000, 595.97, Wave C R2 host profile).
pub(super) fn keep_literal_quad_reads() -> bool {
    const KEEP: &[u64] = &[
        0x05e6_6d0b_e49e_027a,
        0x0d28_ae16_0c9e_5a6b,
        0x166f_b96b_4a45_84e0,
        0x19ac_d330_dacc_8f32,
        0x2374_acfc_10e2_856d,
        0x2e51_149d_58cc_6777,
        0x4919_1d94_c426_9c01,
        0x4a2b_54a7_5b9a_bb7c,
        0x65ff_39a8_ba36_44f8,
        0x7333_603e_0e1b_4e90,
        0x77dc_d54f_0a46_e795,
        0x7e39_ed4b_9938_3eeb,
        0x8866_d7d1_9733_564c,
        0x8efe_fcb5_85ea_794b,
        0x909d_7b7a_f414_d9e0,
        0xa4d6_fe2c_1450_281b,
        0xb423_982f_4628_4148,
        0xc3b4_b080_90e2_5acf,
        0xc516_14f3_ef3d_aea4,
        0xcb14_f065_db60_79f4,
        0xd1ba_b293_b985_5d7a,
        0xea32_2c53_00aa_2796,
        0xf23a_c518_7c49_056a,
        0xfd90_18fe_6521_9125,
    ];
    KEEP.binary_search(&current_hash()).is_ok()
        || (current_hash() == 0x8dc0_57ff_021f_c7f1 && native_blackwell_wave32())
}

/// Scratch placement costs on sm_120. Legality is checked in exchanges.rs.
pub(super) fn join_pair(width: u32) -> Option<u32> {
    match current_hash() {
        0x0903_8027_4598_5664
        | 0x12b0_005a_30bc_18a9
        | 0x1f1f_bd86_759b_3da2
        | 0x294e_7cdd_91eb_d1f1
        | 0x6f22_5b64_1c5b_0708
        | 0x888a_f37a_584a_cf98
        | 0x926c_46ba_b3b8_6bd6
        | 0xa53a_7977_fe76_2268
        | 0xa893_b565_f109_94b2
        | 0xb271_1644_ca55_66cc
        | 0xbc76_c37f_9fa3_672b
        | 0xbe14_e72d_8636_2031
        | 0xeb9a_057a_81d1_8c42 => None,
        _ => Some(width - 1),
    }
}

/// A smaller DXIL declaration can increase shared spill storage on sm_120.
/// The four tree kernels cost 48 bytes each and the light atlas costs 128.
/// The remaining five have no measured driver benefit.
pub(super) fn keep_lds_size() -> bool {
    matches!(
        current_hash(),
        0x21f7_ad78_6362_0328
            | 0x6b63_8f32_efd6_f858
            | 0x7c9a_6a83_826c_dfac
            | 0xda96_a811_7d87_567a
            | 0x2561_af95_77c4_7289
            | 0x22f4_9712_93b8_fdcc
            | 0x3d82_8e61_f0b6_bddd
            | 0x3e55_d5ea_47db_cfb1
            | 0x6608_1415_3af4_3185
            | 0xa929_1095_52ce_1e84
    )
}

const QUAD_PERM_TABLES: &[u64] = &[
    0x291b_e4e5_0b12_72f1,
    0x2da4_beb3_8650_9b77,
    0x5d06_1e6a_ed59_c57d,
    0x5dc3_b259_8662_2949,
    0xa96b_b7e1_9625_fc8d,
    0xc418_3d3c_bee2_8e8e,
    0xc8a9_2fb8_6f31_447f,
    0xdbdb_f362_9872_7135,
    0xe4a9_f58e_3acf_cf7b,
    0xf0c9_1b4d_2578_f5bf,
    0xf656_e96a_62bb_116b,
    0xffd9_788b_a9fe_c033,
];

pub(super) fn keep_quad_perm_tables() -> bool {
    QUAD_PERM_TABLES.binary_search(&current_hash()).is_ok()
}

/// What is done differently for a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form. For a program whose wave is its unit of work (a tile, a probe):
    /// each half-wave on its own would compute half-tile results.
    WaveWide,
    /// A console wave64 compute program on a host of 32-lane waves: before any other form
    /// for such a host, the program as the console runs it with every thread carrying two
    /// console lanes (`lane_pairs` in the parent module). A host wave then is a whole console
    /// wave and gives the wave-wide values itself: no group barrier, no group memory but the
    /// dword the host waves count themselves with. The entry's comment names the wave-wide
    /// values and why each half-wave's own would be wrong.
    LanePairs,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: before any approximate form, the program as the console runs it. The
    /// per-lane branches around its wave-wide values are taken by the whole console wave
    /// (`widen` in the parent module, on the program with every skip left in), and the two
    /// host waves exchange those values through group memory. The entry's comment names the
    /// wave-wide values and why each half-wave's own would be wrong.
    ///
    /// Unlike [`Rule::WaveWide`] it is tried after the exact forms, with the resources
    /// (waterfall proofs) tracked on the per-lane form of the program and with the lowering's
    /// rules for console branches (`lower::with_console_branches`: lane loops kept whole in
    /// their regions, values made of scalars read without an exchange).
    ConsoleBranches,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form – and its first-lane reads of values made of scalars alone
    /// given as what each thread's scalars make (`lower::with_made`, `made`), with no
    /// exchange. For a program whose wave is its unit of work: each half-wave on its own would
    /// compute half-wave results.
    ///
    /// Not `emit`'s own wave-wide form, which starts from the program with its skips left
    /// out: there a wave with no lane in EXEC walks into loops the console never enters with
    /// EXEC empty, and a loop left by a VCC test (`s_cbranch_vccz` back while no lane's compare
    /// holds) never ends, since no lane's compare can hold. It runs to the iteration limit
    /// with every group barrier inside it, which is what stood on the card in four runs
    /// (`ptfx_CS_lightAtlas_Sprite`, 0x3898..0x612c, entered with the skip at 0x377c gone).
    WaveWideMade,
    /// A console wave64 compute program on a host of 32-lane waves whose only wave-wide values
    /// are the allocation idiom's (`lower::wave_local` proves it, or the rule does nothing):
    /// before any other form, each host wave as a wave of its own (`lower::with_local_waves`).
    /// Each host wave counts its own lanes and reserves its own slots with its own atomic add:
    /// no group barrier and no group memory but the dword the host waves count themselves with.
    /// For a program whose first form translates, with the two host waves exchanging lane masks
    /// and the reservation's base through group memory, and loses one host wave's slots on a
    /// host: the entry's comment says what was seen.
    LocalWaves,
}

const WHOLE: &[(u64, Rule)] = include!("by_hash/whole.rs");

/// Opaque RT reflection denoiser shaders (`VELO_RR_RT_BLEND`, rickestrickster/velo v1.3.0-rr-release).
const RT_OPAQUE: [u64; 3] = include!("by_hash/rt_opaque.rs");
pub const RT_OPAQUE_TEMPORAL_RESOLVE: u64 = RT_OPAQUE[0];
pub const RT_OPAQUE_SPATIAL_FILTER_STD: u64 = RT_OPAQUE[1];
pub const RT_OPAQUE_SPATIAL_FILTER: u64 = RT_OPAQUE[2];

/// What `VELO_RR_RT_BLEND` asks of the [`RT_OPAQUE`] programs while DLSS-RR denoises: stock
/// only, the resolve's history weight capped (spatial filters stripped at full resolution), or all three stripped.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RrRtBlend {
    Off,
    Strip(f32),
    Raw,
}

/// The stripped sibling of one [`RT_OPAQUE`] program ([`super::translate_rr_stripped`]): the
/// resolve with its history weight capped, or a spatial filter on its no-samples path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RrStrip {
    Temporal(f32),
    Spatial,
}

impl RrStrip {
    /// Whether a dispatch binds the stripped sibling: only while DLSS-RR denoises, the spatial
    /// filters only at full-resolution reflections or under [`RrRtBlend::Raw`].
    pub fn engaged(self, blend: RrRtBlend, rr_denoising: bool, full_resource: bool) -> bool {
        rr_denoising
            && match self {
                Self::Temporal(_) => blend != RrRtBlend::Off,
                Self::Spatial => {
                    blend == RrRtBlend::Raw || (blend != RrRtBlend::Off && full_resource)
                }
            }
    }
}

pub fn parse_rr_rt_blend(value: Option<&str>) -> RrRtBlend {
    let Some(raw_value) = value.map(str::trim).filter(|item| !item.is_empty()) else {
        return RrRtBlend::Off;
    };
    if raw_value.eq_ignore_ascii_case("default")
        || raw_value.eq_ignore_ascii_case("auto")
        || raw_value.eq_ignore_ascii_case("off")
        || raw_value.eq_ignore_ascii_case("stock")
    {
        return RrRtBlend::Off;
    }
    if raw_value.eq_ignore_ascii_case("on") || raw_value.eq_ignore_ascii_case("strip") {
        return RrRtBlend::Strip(0.0);
    }
    if raw_value.eq_ignore_ascii_case("raw") || raw_value.eq_ignore_ascii_case("bypass") {
        return RrRtBlend::Raw;
    }
    match raw_value.parse::<f32>() {
        Ok(c) if c.is_finite() && c >= 0.999 => RrRtBlend::Off,
        Ok(c) if c.is_finite() && c <= 0.0 => RrRtBlend::Raw,
        Ok(c) if c.is_finite() => RrRtBlend::Strip(c.min(0.99)),
        _ => RrRtBlend::Off,
    }
}

/// `VELO_RR_RT_BLEND` as the process started with it.
pub fn rr_rt_blend() -> RrRtBlend {
    static BLEND: OnceLock<RrRtBlend> = OnceLock::new();
    *BLEND.get_or_init(|| parse_rr_rt_blend(env::var("VELO_RR_RT_BLEND").ok().as_deref()))
}

/// The stripped sibling program `h` has under `blend`, if any.
pub fn rr_strip(number: u64, blend: RrRtBlend) -> Option<RrStrip> {
    let limit = match blend {
        RrRtBlend::Off => return None,
        RrRtBlend::Strip(limit) => limit,
        RrRtBlend::Raw => 0.0,
    };
    match number {
        RT_OPAQUE_TEMPORAL_RESOLVE => Some(RrStrip::Temporal(limit)),
        RT_OPAQUE_SPATIAL_FILTER_STD | RT_OPAQUE_SPATIAL_FILTER => Some(RrStrip::Spatial),
        _ => None,
    }
}

thread_local! {
    static RR_STRIP_SCOPE: std::cell::Cell<Option<RrRtBlend>> = const { std::cell::Cell::new(None) };
}

pub(super) fn with_rr_strip<R>(blend: RrRtBlend, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&RR_STRIP_SCOPE, Some(blend), callback)
}

fn scoped_rr_strip(number: u64) -> Option<RrStrip> {
    RR_STRIP_SCOPE
        .get()
        .and_then(|blend| rr_strip(number, blend))
}

pub(super) fn rt_temporal_blend_cap(container: &Container) -> Option<f32> {
    match scoped_rr_strip(hash(container)) {
        Some(RrStrip::Temporal(limit)) => Some(limit),
        _ => None,
    }
}

pub(super) fn rt_spatial_filter_bypass(container: &Container) -> bool {
    scoped_rr_strip(hash(container)) == Some(RrStrip::Spatial)
}

fn feed_rr_strip(strip: Option<RrStrip>, feed: &mut Feed) -> bool {
    match strip {
        Some(RrStrip::Temporal(limit)) => {
            feed.u64(RR_TEMPORAL_TAG);
            feed.u32(limit.to_bits());
            true
        }
        Some(RrStrip::Spatial) => {
            feed.u64(RR_SPATIAL_TAG);
            true
        }
        None => false,
    }
}

/// The programs whose legacy multiplies are translated soundly ([`super::with_sound_legacy_muls`]):
/// the ray traced reflection and lighting denoisers and the bloom and corona passes.
const SOUND_LEGACY_MULS: &[u64] = include!("by_hash/sound_legacy_muls.rs");

/// Whether the program in `c` is one of [`SOUND_LEGACY_MULS`].
pub(super) fn sound_legacy_muls(container: &Container) -> bool {
    sound_legacy_muls_of(hash(container))
}

fn sound_legacy_muls_of(number: u64) -> bool {
    SOUND_LEGACY_MULS.contains(&number)
}

fn feed_sound_legacy_muls(table: &[u64], number: u64, feed: &mut Feed) -> bool {
    let enabled = table.contains(&number);
    if enabled {
        feed.u64(14);
    }
    enabled
}

const IDLE_RAW_LOADS: &[u64] = include!("by_hash/idle_raw_loads.rs");

pub(super) fn idle_raw_loads(container: &Container) -> bool {
    idle_raw_loads_of(hash(container))
}

fn idle_raw_loads_of(number: u64) -> bool {
    IDLE_RAW_LOADS.contains(&number)
}

/// Programs that are one console wave per group and keep wave-uniform data in VGPRs: the
/// lowering asks [`super::alike`] what every lane of the console wave holds alike and which
/// blocks the wave reaches together, instead of the plainer `lower::lane_uniform` and
/// `lower::all_lane_blocks`. A first-lane read of a value alike in every lane is then the
/// lane's own value (no exchange), and a branch on such values is one the wave takes
/// together (the two host waves can meet behind it).
const ALIKE: &[u64] = include!("by_hash/alike.rs");

/// Programs whose LDS is read and written in one lane-branch region that only lanes of one
/// half of the console wave enter (`lower::lds_meetings` with the lane's number): one host wave
/// holds all of them, and the halves meet before and after the region.
const HALF_WAVE_LDS: &[u64] = include!("by_hash/half_wave_lds.rs");

/// Programs whose lane reads (`v_readlane_b32` at a lane of the other host wave, in a block
/// every lane runs) that stand together in one block share their two group barriers, one LDS
/// dword each (`Lower::lane_reads`).
const BATCHED_LANE_READS: &[u64] = include!("by_hash/batched_lane_reads.rs");

/// Programs that load a 4-dword buffer view from their table only to read its record count
/// (dword 2) as a number, and use the view for nothing else (`Lower::descriptor_data`): the
/// count is the host view's size over the stride of the program's used-resource entry, as for
/// a view an instruction uses.
const COUNTED_VIEWS: &[u64] = include!("by_hash/counted_views.rs");

/// Programs whose immediate sampler is one of two constants by the branch the wave took
/// (`Lower::chosen_samplers`): each constant gets a static sampler of its own, the sample is made
/// with each at the same place and coordinates, and each channel is taken from the sample of the
/// edge the wave came into the join by. The host has no sampler handle that control flow picks
/// (neither a phi nor a select of handles), so the program does not translate otherwise. What
/// the console code does, and the places of each program: with the entries.
const CHOSEN_SAMPLERS: &[u64] = include!("by_hash/chosen_samplers.rs");

/// Programs of several console waves per group, on a host of 32-lane waves, whose LDS needs no
/// barrier beyond the console's own when each host wave runs as a wave of its own (local waves,
/// `lower::with_local_waves`): between two of the console's `s_barrier`s, every LDS dword that
/// one lane writes and another lane reads is touched only by atomics, or by one lane alone. The
/// two host waves of a console wave then keep every order the program relies on without the
/// group barriers a console wave split in two otherwise gets before its LDS accesses
/// (`lower::lds_meetings`), and the wave-wide values are the allocation idiom's, whose
/// reservation may be an atomic add on a counter in LDS (`lower::wave_local`), shared by the
/// whole group as a buffer counter is by every group. These programs' local waves reserve no
/// exchange dwords. (The host waves' own count, `wave_base`, keeps its barrier in the prologue.)
///
/// The number is the LDS the program's own arrays take, in dwords (the console allocates in
/// 512-byte steps): the dword the host waves count themselves with (`wave_base`) goes after it,
/// inside the 32 KiB a host group may have. Every form of the program gets its LDS cut to that
/// number, so the program must not reach past it: say in the entry what bounds its addresses.
const OWN_BARRIERS: &[(u64, u32)] = include!("by_hash/own_barriers.rs");

/// Pixel programs whose unordered views are all rasterizer ordered on the console (its
/// primitive-ordered section, which waits for the earlier overlapping waves before it reads
/// and writes them): every UAV handle of the program is declared rasterizer ordered
/// (`Shader::heap_handle`). What in the console code shows which views the section orders:
/// with the entries.
const ORDERED_VIEWS: &[u64] = include!("by_hash/ordered_views.rs");

/// Compute programs whose LDS atomic adds (`ds_add_u32`, `ds_add_rtn_u32`) are emitted as a
/// compare-exchange loop on the dword (`lower::Lower::lds_exchanged_add`) instead of an
/// `atomicrmw add`: the same value stored, the same old value returned, for a host driver that
/// refuses the pipeline of the program with the atomic add. What the program adds and what
/// the driver refuses: with the entries.
const EXCHANGED_ADDS: &[u64] = include!("by_hash/exchanged_adds.rs");

/// Programs whose point samples through an immediate sampler that rounds (truncation bit clear)
/// move their coordinates up by 1/512 of a texel, half the 1/256 grid read back on PC RDNA2 (the
/// console's own is not measured), so the host reads the texel that grid rounds to at an edge
/// (`lower`, `point_rounds`). Each entry's comment says which samples read at texel edges and
/// what reading the texel before them breaks.
const ROUNDED_POINT_SAMPLES: &[u64] = include!("by_hash/rounded_point_samples.rs");

/// Programs whose scalar buffer reads (`s_buffer_load_dword*`) of a table's SRV at an offset
/// the code computes must stop at the title's view (`Lower::smem`): each such entry is taken
/// as a slot alone (`HostShader::slot_views`), so the host binds a raw view with the title's
/// bounds and D3D12 gives zero past it, as the console's range check does.
const BOUNDED_SCALAR_READS: &[u64] = include!("by_hash/bounded_scalar_reads.rs");

/// Programs whose samples of the console's 2D array dimension read a cube array: the code works
/// out a face (`v_cubeid`) and adds 8 times the slice, and the title binds a cube array view
/// (`lower`, `array_kind`). Read as a 2D array, the sample gets nothing (black).
/// What each reads: with the entries.
const CUBE_ARRAYS: &[u64] = include!("by_hash/cube_arrays.rs");

/// `VELO_CUBE_ARRAYS=0` leaves [`CUBE_ARRAYS`] out (those reads come back black, as before).
/// The key of each listed program takes it ([`rules_for`]); no other program reads it.
fn cube_arrays_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env::var("VELO_CUBE_ARRAYS").ok().as_deref().map(str::trim) != Some("0"))
}

/// Programs of one console wave per group whose waterfall loops read a lane of a value by each
/// lane's own index (`lower::snapshot_reads`): every thread stores the value to a snapshot in
/// LDS where every lane runs, the group meets, and each read is a load of the snapshot at the
/// lane read.
const SNAPSHOT_LANE_READS: &[u64] = include!("by_hash/snapshot_lane_reads.rs");

/// Newly-translated local shadow-atlas shaders whose byte layout is rewritten in IR from
/// `class << 6 | value` to `value << 2 | class` so all nine shadow-atlas shaders stay
/// layout-consistent with the two `code.rs` translated writers (0xeb9a057a81d18c42,
/// 0xe6ac855a4cddb16d).
const SHADOW_ATLAS_LAYOUT: &[u64] = &[
    0x002e_93a6_cc2a_a355,
    0x07c9_3bfb_77fe_cebb,
    0x0e64_f14f_ae06_0d04,
    0x96cc_b14e_f981_fd85,
    0xdbdb_f362_9872_7135,
    0xb1eb_5db3_61c1_0621,
    0xc078_2359_1d4c_66c0,
];

/// Submerged volume transmission compute pass that partitions 3D volume XY columns by dispatch
/// group using shared half-open cell boundaries for non-native render/volume aspect ratios.
const SUBMERGED_VOLUME_COLUMNS: u64 = 0x926c_46ba_b3b8_6bd6;

/// Decal passes that guard transcendental reciprocals and square roots against non-finite outputs:
/// `1` guards `v_rsq_f32`/`v_sqrt_f32`.
const DECAL_FINITE_MATH: &[(u64, u8)] = &[(0xb968_8048_2a17_f632, 1), (0xc418_3d3c_bee2_8e8e, 1)];

const DECAL_GUARDED_RECIPROCALS: &[(u64, &[usize])] =
    &[(0xc418_3d3c_bee2_8e8e, &[0x33c, 0x2e64, 0x2ed0])];

/// The seven shadow-atlas hashes rewritten in IR (`value << 2 | class`).
pub fn shadow_atlas_layout_hashes() -> &'static [u64] {
    SHADOW_ATLAS_LAYOUT
}

/// The submerged volume transmission hash whose 3D stores are partitioned per dispatch group.
pub fn submerged_volume_columns_hash() -> u64 {
    SUBMERGED_VOLUME_COLUMNS
}

/// The lowering details switched on for one program. The default switches nothing on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Lowering {
    /// [`ALIKE`].
    pub alike: bool,
    /// [`HALF_WAVE_LDS`].
    pub halves: bool,
    /// [`BATCHED_LANE_READS`].
    pub batch: bool,
    /// [`COUNTED_VIEWS`].
    pub counted: bool,
    /// [`CHOSEN_SAMPLERS`].
    pub chosen_samplers: bool,
    /// [`OWN_BARRIERS`]: the dwords of LDS the program's own arrays take.
    pub own_barriers: Option<u32>,
    /// [`ORDERED_VIEWS`].
    pub ordered_views: bool,
    /// [`EXCHANGED_ADDS`].
    pub exchanged_adds: bool,
    /// [`ROUNDED_POINT_SAMPLES`].
    pub rounded_points: bool,
    /// [`BOUNDED_SCALAR_READS`].
    pub bounded_scalar_reads: bool,
    /// [`CUBE_ARRAYS`].
    pub cube_arrays: bool,
    /// Table view containing a scalar unsigned UAV: user-data index and table dword.
    pub uint_buffer: Option<(u8, u32)>,
    /// [`SNAPSHOT_LANE_READS`].
    pub snapshots: bool,
    /// [`SHADOW_ATLAS_LAYOUT`]: rewrite shadow-atlas packing/unpacking to `value << 2 | class`.
    pub shadow_atlas: bool,
    /// [`SUBMERGED_VOLUME_COLUMNS`]: partition 3D volume XY columns by dispatch group.
    pub submerged_volume_columns: bool,
    /// [`DECAL_FINITE_MATH`]: 0 off, 1 guard `rsq`/`sqrt`.
    pub decal_finite_math: u8,
    pub decal_guarded_reciprocals: &'static [usize],
}

/// The lowering details of the program in `c`.
pub(super) fn lowering(container: &Container) -> Lowering {
    lowering_of(hash(container))
}

fn lowering_of(h: u64) -> Lowering {
    Lowering {
        alike: ALIKE.contains(&h),
        halves: HALF_WAVE_LDS.contains(&h),
        batch: BATCHED_LANE_READS.contains(&h),
        counted: COUNTED_VIEWS.contains(&h),
        chosen_samplers: CHOSEN_SAMPLERS.contains(&h),
        own_barriers: OWN_BARRIERS
            .iter()
            .find(|own_barrier| own_barrier.0 == h)
            .map(|own_barrier| own_barrier.1),
        ordered_views: ORDERED_VIEWS.contains(&h),
        exchanged_adds: EXCHANGED_ADDS.contains(&h),
        rounded_points: ROUNDED_POINT_SAMPLES.contains(&h),
        bounded_scalar_reads: BOUNDED_SCALAR_READS.contains(&h),
        cube_arrays: CUBE_ARRAYS.contains(&h) && cube_arrays_on(),
        // The shadow and raster classifiers access packed tile flags through R32_UINT.
        uint_buffer: matches!(
            h,
            0x9991e29feaa26e3e
                | 0x67353810417f6c19
                | 0x4e9b58cc637d9272
                | 0xeae3498e6553afa8
                | 0xb8f3f7979d6bbc50
        )
        .then_some((4, 480)),
        snapshots: SNAPSHOT_LANE_READS.contains(&h),
        shadow_atlas: SHADOW_ATLAS_LAYOUT.contains(&h),
        submerged_volume_columns: h == SUBMERGED_VOLUME_COLUMNS,
        decal_finite_math: DECAL_FINITE_MATH
            .iter()
            .find(|this_decal_finite_math| this_decal_finite_math.0 == h)
            .map_or(0, |this_decal_finite_math| this_decal_finite_math.1),
        decal_guarded_reciprocals: DECAL_GUARDED_RECIPROCALS
            .iter()
            .find(|item| item.0 == h)
            .map_or(&[], |value| value.1),
    }
}

thread_local! {
    /// The lowering details of the program being emitted on this thread ([`enter_lowering`]).
    static LOWERING: std::cell::Cell<Lowering> =
        const { std::cell::Cell::new(Lowering {
            alike: false,
            halves: false,
            batch: false,
            counted: false,
            chosen_samplers: false,
            own_barriers: None,
            ordered_views: false,
            exchanged_adds: false,
            rounded_points: false,
            bounded_scalar_reads: false,
            cube_arrays: false,
            uint_buffer: None,
            snapshots: false,
            shadow_atlas: false,
            submerged_volume_columns: false,
            decal_finite_math: 0,
            decal_guarded_reciprocals: &[],
        }) };
}

/// Restores the details that held before [`enter_lowering`] when dropped.
pub(super) struct EnteredLowering(Lowering);

impl Drop for EnteredLowering {
    fn drop(&mut self) {
        LOWERING.set(self.0);
    }
}

/// Makes `l` the current details on this thread until the result is dropped: the lowering
/// reads them ([`current_lowering`]) for every form of the program it tries.
pub(super) fn enter_lowering(lowering: Lowering) -> EnteredLowering {
    EnteredLowering(LOWERING.replace(lowering))
}

/// The lowering details of the program being emitted on this thread; none outside
/// [`enter_lowering`].
pub(super) fn current_lowering() -> Lowering {
    LOWERING.get()
}

/// Programs whose stripped forms (`ir::without_early_outs`, `ir::without_skips`, alone or under
/// the wave-wide branches) keep each `s_cbranch_execz` they leave out as a mark, and keep a wave
/// that has no lane left there from what the console does not run behind it (`ir::gone_on`,
/// `lower::Lower::gone`): at an early-out it ends; behind a skip it loads and stores nothing and
/// leaves every loop at its next test. What in the console code asks for it: with the entries.
///
/// Keyed by hash so that no other program reaches the code: CS_ClusterLightsWorldSpace
/// (d3e5b737ea7cc150), whose APPROXIMATE local-waves form also leaves early-outs out, chose
/// another form with it and stays as it was.
pub(super) const STRIPPED_GONE: &[u64] = include!("by_hash/stripped_gone.rs");

/// Whether the program in `c` is one of [`STRIPPED_GONE`].
pub(super) fn stripped_gone(container: &Container) -> bool {
    stripped_gone_of(hash(container))
}

/// Programs of [`STRIPPED_GONE`] whose stripped forms can leave out the cautious half of the
/// stall guard (`ir::loops_open`) when opted in via `VELO_TILED_SHADOWS_OPEN=1`: all 10 tiled
/// shadow programs (including `CS_ShadowRenderTiledCascades`, velo-rt-ultra 2.0).
pub(super) const LOOPS_OPEN: &[u64] = include!("by_hash/loops_open.rs");

/// The four tiled hair shadow programs (`VELO_HAIR_SHADOWS=stripped|guarded|pairs`).
const HAIR_SHADOWS: &[u64] = include!("by_hash/hair_shadows.rs");

#[derive(Clone, Copy, PartialEq, Eq)]
enum HairShadows {
    /// Follow the default tiled-shadow policy (stripped or lane-pairs on NVIDIA Windows).
    Default,
    /// `stripped`: force stripped form (respecting `VELO_TILED_SHADOWS_OPEN`).
    Stripped,
    /// `guarded`: stripped with the full stall guard kept.
    Guarded,
    /// `pairs`: two console lanes per host thread (whole console wave).
    Pairs,
}

fn hair_shadows() -> HairShadows {
    static MODE: OnceLock<HairShadows> = OnceLock::new();
    *MODE.get_or_init(|| {
        match env::var("VELO_HAIR_SHADOWS")
            .map(|item| item.trim().to_ascii_lowercase())
            .as_deref()
        {
            Ok("stripped") => HairShadows::Stripped,
            Ok("guarded") => HairShadows::Guarded,
            Ok("pairs") => HairShadows::Pairs,
            _ => HairShadows::Default,
        }
    })
}

fn loops_open_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env::var("VELO_TILED_SHADOWS_OPEN").is_ok_and(|value| value.trim() == "1"))
}

pub(super) fn loops_open(container: &Container) -> bool {
    loops_open_of(hash(container))
}

fn loops_open_of(number: u64) -> bool {
    loops_open_asked()
        && !(matches!(hair_shadows(), HairShadows::Guarded | HairShadows::Pairs)
            && HAIR_SHADOWS.contains(&number))
        && LOOPS_OPEN.contains(&number)
}

fn stripped_gone_of(number: u64) -> bool {
    if HAIR_SHADOWS.contains(&number) {
        match hair_shadows() {
            HairShadows::Pairs => return false,
            HairShadows::Stripped | HairShadows::Guarded => return STRIPPED_GONE.contains(&number),
            HairShadows::Default => {}
        }
    }
    if tiled_shadow_pairs() && TILED_SHADOW_PAIRS.contains(&number) {
        return false;
    }
    STRIPPED_GONE.contains(&number)
}

/// The host is an NVIDIA card on Windows' own D3D12 (set when the host device is made, before any
/// program is translated): [`tiled_shadows_mode`]'s default.
static HOST_NVIDIA_WINDOWS: AtomicBool = AtomicBool::new(false);

/// Called by the GPU layer when its device is made.
pub fn set_host_nvidia_windows(enabled: bool) {
    HOST_NVIDIA_WINDOWS.store(enabled, Ordering::Relaxed);
}

/// `VELO_TILED_SHADOWS` (read once): unset or `default` selects lane-pair mode on an NVIDIA card on
/// native Windows (clears 16x16 shadow stair-stepping on RTX 40/50 without affecting Wine/AMD),
/// `stripped` forces the stripped forms anywhere, and lane-pair mode enables them anywhere.
fn tiled_shadows_mode() -> &'static str {
    static MODE: OnceLock<String> = OnceLock::new();
    MODE.get_or_init(|| {
        let requested = env::var("VELO_TILED_SHADOWS")
            .map(|item| item.trim().to_ascii_lowercase())
            .unwrap_or_default();
        tiled_shadows_mode_for(requested, HOST_NVIDIA_WINDOWS.load(Ordering::Relaxed))
    })
}

fn tiled_shadows_mode_for(requested: String, nvidia_windows: bool) -> String {
    match requested.as_str() {
        "" | "default" if nvidia_windows => "pairs".to_owned(),
        "" | "default" => String::new(),
        _ => requested,
    }
}

fn tiled_shadow_pairs() -> bool {
    matches!(tiled_shadows_mode(), "all" | "pairs")
}

/// Tiled shadow programs (no LDS, no `s_barrier`, no cross-lane value moves) whose stripped forms
/// leave 16x16 stair-step blocks on native Windows NVIDIA cards (RTX 40/50); running them as lane
/// pairs removes the blocks.
const TILED_SHADOW_PAIRS: &[u64] = include!("by_hash/tiled_shadow_pairs.rs");

/// The hash `c` is known by, as a number (its 16 hex digits).
pub(super) fn hash(container: &Container) -> u64 {
    let hash_result = blake3::hash(container.raw);
    u64::from_be_bytes(hash_result.as_bytes()[..8].try_into().expect("8 bytes"))
}

/// The rule for the program in `c`, if it has one.
pub(super) fn rule(container: &Container) -> Option<Rule> {
    rule_of(hash(container))
}

fn rule_of(number: u64) -> Option<Rule> {
    if let Some(wm) = tune_table::tune_for(number).and_then(|tv| tv.wave_mode) {
        return wm.to_rule();
    }
    rule_for_host(number, nvidia_pairs(host_nvidia(), tiled_shadows_mode()))
}

fn nvidia_pairs(nvidia: bool, tiled_shadows: &str) -> bool {
    nvidia && tiled_shadows != "stripped"
}

const CASCADES_ALPHA_CB: u64 = include!("by_hash/cascades_alpha_cb.rs");

fn rule_for_host(number: u64, nvidia_pairs: bool) -> Option<Rule> {
    if number == CASCADES_ALPHA_CB && nvidia_pairs {
        return Some(Rule::LanePairs);
    }
    if HAIR_SHADOWS.contains(&number) {
        match hair_shadows() {
            HairShadows::Pairs => return Some(Rule::LanePairs),
            HairShadows::Stripped | HairShadows::Guarded => {
                return WHOLE
                    .iter()
                    .find(|entire| entire.0 == number)
                    .map(|entire| entire.1);
            }
            HairShadows::Default => {}
        }
    }
    if tiled_shadow_pairs() && TILED_SHADOW_PAIRS.contains(&number) {
        return Some(Rule::LanePairs);
    }
    if number == SHADOW_RENDER_TILED_CASCADES && shadow_191ecaed_wave32_enabled() {
        return None;
    }
    if tiled_shadows_mode() == "stripped" && stripped_tiled_shadow(number) {
        return None;
    }
    WHOLE
        .iter()
        .find(|entire| entire.0 == number)
        .map(|entire| entire.1)
}

const SHADOW_RENDER_TILED_CASCADES: u64 = 0x191e_caed_66ee_a3b1;

fn stripped_tiled_shadow(number: u64) -> bool {
    number == SHADOW_RENDER_TILED_CASCADES || TILED_SHADOW_PAIRS.contains(&number)
}

// CS_TemporalResolve2_Water. Adapted from upstream community
// shader-translator contributors (GPL-3.0-or-later). The two five-tap
// fallback searches omit the depth-guided taps' ray-ID check. These are
// byte offsets in this exact program.
const WATER_RESOLVE: u64 = 0x9a33_a94e_2820_9a2f;
const WATER_FALLBACK_LOADS: &[usize] = &[
    0x12244, 0x12294, 0x122d0, 0x12314, 0x1236c, 0x1246c, 0x124bc, 0x124f8, 0x1253c, 0x12594,
];
// (root table slot, dword in the table), as returned by Lower::table_place.
const WATER_RADIANCE: (u8, u32) = (1, 13 * 8);
const WATER_RAY_ID: (u8, u32) = (1, 6 * 8);
// The center and all 85 guided neighbors mask bit 29 before accepting
// radiance (first v_and_b32 at 0x5f8). The no-ray sentinel also sets it.
pub(super) const WATER_REJECT_BIT: u32 = 1 << 29;
const WATER_FALLBACK_TAG: u64 = 15;

pub(super) fn water_ray_load(digest: u64, place: Option<(u8, u32)>) -> bool {
    digest == WATER_RESOLVE && place == Some(WATER_RAY_ID)
}

pub(super) fn water_fallback_load(digest: u64, displacement: usize) -> bool {
    digest == WATER_RESOLVE && WATER_FALLBACK_LOADS.contains(&displacement)
}

/// Reuse the ray ID only if the same table already supplies its texture SRV.
pub(super) fn water_ray_view(
    radiance: Option<(u8, u32)>,
    user_data: u8,
    consumed: &[crate::UsedResource],
) -> Option<(u8, u32)> {
    (radiance == Some(WATER_RADIANCE)
        && consumed.iter().any(|this_consumed| {
            this_consumed.root == crate::RootType::Table
                && this_consumed.kind == crate::ResourceType::Srv
                && this_consumed.user_data == user_data
                && (this_consumed.slot, this_consumed.table_offset_dwords) == WATER_RAY_ID
                && this_consumed.dwords == 8
        }))
    .then_some(WATER_RAY_ID)
}

fn feed_water_fallback(feed: &mut Feed, digest: u64) -> bool {
    if digest != WATER_RESOLVE {
        return false;
    }
    feed.u64(WATER_FALLBACK_TAG);
    feed.u32(WATER_REJECT_BIT);
    for (slot, dword) in [WATER_RADIANCE, WATER_RAY_ID] {
        feed.u8(slot);
        feed.u32(dword);
    }
    feed.list(WATER_FALLBACK_LOADS, |f, &displacement| {
        f.usize(displacement)
    });
    true
}

/// [`rules_for`] of a program no table names.
pub const NO_RULES: [u8; 32] = [0; 32];

/// The rules by hash that apply to the program in `container`, as one digest of their values
/// (not of their source text, so that a comment or the order of a table's entries changes
/// nothing): the scoped root and descriptor overrides, what each lookup above gives for it, the same lookups [`super::translate`]
/// consults, and the [`super::sites`] entry ([`super::sites::feed`]), each in a canonical
/// encoding behind a tag of its own; [`NO_RULES`] when none applies. The shader cache keys
/// each translation on it (`velo-gpu` `shader_cache`), and the tables' data files
/// (`by_hash/`, `sites/`) are not among the translator's sources ([`crate::sources`]): an
/// entry edited, added or removed changes the key of the programs it applies to and of no
/// other. What an entry's fields mean is this file's and the lowering's code, which are.
pub fn rules_for(container: &[u8]) -> [u8; 32] {
    rules_for_in(container, SOUND_LEGACY_MULS)
}

const HOT4K_TAG: u64 = 0x0048_4f54_344b;
const WIDE_JOINS_TAG: u64 = 40;
const RR_TEMPORAL_TAG: u64 = 0x5252_5f42_4c45_4e44;
const RR_SPATIAL_TAG: u64 = 0x5252_5f53_5041_5449;
const RT_PROCEDURAL_TAG: u64 = 44;
const RT_POSITIONS_6_10_TAG: u64 = 45;
const RT_NVAPI_OP98_TAG: u64 = 0x4e56_4f50_3938;
const RT_COMMITTED_GUARD_TAG: u64 = 46;
const SCOPED_TAG: u64 = 0x7363_6f70_6564_7631;
const OVERRIDE_TAG: u64 = 0x6f76_6572_7269_6431;
const BLACKWELL_CLIFF_TAG: u64 = 52;
const SUN_SHADOWS_TAG: u64 = 0x5355_4e5f_4c45_4146;
const SCOPED_DOMAIN: &[u8] = b"velo-scoped-v1";
const OVERRIDE_DOMAIN: &[u8] = b"override-v1";
/// Sub-tags used inside the tag-4 [`Lowering`] record in [`rules_for_in`].
#[cfg(test)]
const LOWERING_SUB_TAGS: &[u64] = &[8, 9, 10, 18, 19, 20, 21, 22, 40];

#[cfg(test)]
const TOP_LEVEL_TAGS: &[u64] = &[
    1,
    2,
    3,
    4,
    5,
    6,
    7,
    8,
    9,
    11,
    12,
    13,
    14,
    41,
    42,
    43,
    47,
    WATER_FALLBACK_TAG,
    30,
    HOT4K_TAG,
    WIDE_JOINS_TAG,
    RR_TEMPORAL_TAG,
    RR_SPATIAL_TAG,
    raw_sites::RR_RAW_TAG,
    RT_PROCEDURAL_TAG,
    RT_POSITIONS_6_10_TAG,
    RT_COMMITTED_GUARD_TAG,
    RT_NVAPI_OP98_TAG,
    sm120_picks::UNSUNK_TAG,
    sm120_picks::UNSUNK_UNHOISTED_TAG,
    SCOPED_TAG,
    OVERRIDE_TAG,
    BLACKWELL_CLIFF_TAG,
    SUN_SHADOWS_TAG,
];

fn scoped_gates(
    program: Option<&NativeProgram>,
    features: crate::gfx10::Features,
    number: u64,
    sited: bool,
) -> [(&'static str, bool); 16] {
    let raw_value = raw_sites::scoped_rr_raw(number).is_some();
    let everything = program.is_none() || sited;
    let sun = everything || sun_shadows::rules(number).is_some();
    let millis = program
        .is_none_or(|p| p.stage == HwStage::Ms || matches!(p.io, crate::native::StageIo::Ms(_)));
    let cs64 = program.is_none_or(|p| matches!(p.io, crate::native::StageIo::Cs(_)) && p.wave64);
    let wave32_cs64 = cs64 && (lower::host_max_wave() == 0 || lower::host_uses_wave32());
    [
        ("emit/by_hash/rr_raw.rs", raw_value),
        ("emit/lower/rr_raw.rs", raw_value),
        (
            "emit/hdr_join.rs",
            everything
                || hdr_join::needs_layer_constants(number)
                || hdr_join::finite_composite(number),
        ),
        (
            "emit/join.rs",
            everything || hdr_join::cache_tag(number) == Some(41),
        ),
        ("emit/alike.rs", everything || lowering_of(number).alike),
        ("emit/bitcode/mesh_fold.rs", everything || millis),
        ("emit/bitcode/opt/mesh_fold_v2.rs", everything || millis),
        ("emit/exchanges.rs", everything || wave32_cs64),
        ("emit/intersect.rs", everything || features.bvh),
        ("emit/lower/perm.rs", everything || features.perm_or_movrel),
        ("emit/own_bits.rs", everything || cs64),
        ("emit/rayquery.rs", everything),
        ("emit/sites.rs", everything),
        ("emit/sites/sun_shadows.rs", sun),
        ("emit/sun_alpha.rs", sun),
        ("emit/sun_rr.rs", sun),
    ]
}

fn scoped_digest(name: &str) -> [u8; 32] {
    SCOPED_DIGESTS
        .iter()
        .find(|(n, _)| *n == name)
        .map_or([0xff; 32], |(_, d)| *d)
}

fn feed_scoped(gates: &[(&'static str, bool)], feed: &mut Feed) -> bool {
    let open: Vec<&str> = gates
        .iter()
        .filter(|(_, enabled)| *enabled)
        .map(|(n, _)| *n)
        .collect();
    if open.is_empty() {
        return false;
    }
    feed.u64(SCOPED_TAG);
    feed.bytes(SCOPED_DOMAIN);
    feed.list(&open, |f, name| {
        f.bytes(name.as_bytes());
        f.bytes(&scoped_digest(name));
    });
    true
}

fn feed_override(shader_tune_vec: Option<tune_table::ShaderTuneVec>, this_feed: &mut Feed) -> bool {
    let Some(tv) = shader_tune_vec else {
        return false;
    };
    this_feed.u64(OVERRIDE_TAG);
    this_feed.bytes(OVERRIDE_DOMAIN);
    tv.feed(this_feed);
    true
}

fn rules_for_in(container: &[u8], sound_legacy_muls: &[u64]) -> [u8; 32] {
    let Ok(c) = Container::parse(container) else {
        return NO_RULES;
    };
    let hash_result = hash(&c);
    let mut f = Feed(blake3::Hasher::new());
    let mut any = false;
    // [`CODE`], by the code of the program `translate` builds from
    // (`NativeProgram::patched_code`), on this host
    let program = translated_program(&c).ok();
    for rule in program
        .iter()
        .flat_map(|this_program| code_rules(&this_program.code))
    {
        let Code {
            len: length,
            fnv,
            from: origin,
            to: destination,
            words: data_words,
            every_host,
        } = rule;
        f.u64(1);
        f.usize(*length);
        f.u64(*fnv);
        f.usize(*origin);
        f.usize(*destination);
        f.list(data_words, |f, &w| f.u32(w));
        f.bool(*every_host);
        any = true;
    }
    // [`LDS_BYTES`], by the same code
    if let Some(raw_bytes) = program
        .as_ref()
        .and_then(|this_program| lds_rule(&this_program.code))
    {
        f.u64(9);
        f.u32(raw_bytes);
        any = true;
    }
    // [`TABLE`], by the code's key
    let rules_result = rules(&c);
    if rules_result != Rules::default() {
        let Rules {
            swizzle_exec,
            unread,
        } = rules_result;
        f.u64(2);
        f.bool(swizzle_exec);
        f.list(unread, |f, u| {
            let Unread {
                join,
                from: origin,
                regs: registers,
            } = u;
            f.usize(*join);
            f.usize(*origin);
            f.list(registers, |f, &r| f.reg(r));
        });
        any = true;
    }
    // [`WHOLE`]
    if let Some(rule) = rule_of(hash_result) {
        f.u64(3);
        f.u64(match rule {
            Rule::WaveWide => 0,
            Rule::LanePairs => 1,
            Rule::ConsoleBranches => 2,
            Rule::WaveWideMade => 3,
            Rule::LocalWaves => 4,
        });
        any = true;
    }
    // the lowering lists
    let lowering_of_result = lowering_of(hash_result);
    if lowering_of_result != Lowering::default() {
        let Lowering {
            alike,
            halves,
            batch,
            counted,
            chosen_samplers,
            own_barriers,
            ordered_views,
            exchanged_adds,
            rounded_points,
            bounded_scalar_reads,
            cube_arrays,
            uint_buffer,
            snapshots,
            shadow_atlas,
            submerged_volume_columns,
            decal_finite_math,
            decal_guarded_reciprocals,
        } = lowering_of_result;
        f.u64(4);
        for enabled in [alike, halves, batch, counted, chosen_samplers] {
            f.bool(enabled);
        }
        match own_barriers {
            None => f.u64(0),
            Some(dwords) => {
                f.u64(1);
                f.u32(dwords);
            }
        }
        f.bool(ordered_views);
        f.bool(exchanged_adds);
        if let Some((user_data, dword)) = uint_buffer {
            f.u64(8);
            f.u64(u64::from(user_data));
            f.u32(dword);
        }
        // (fed only when on, so the keys of the programs listed before it stay as they were)
        if rounded_points {
            f.u64(9);
        }
        if bounded_scalar_reads {
            f.u64(10);
        }
        if cube_arrays {
            f.u64(40);
        }
        if snapshots {
            f.u64(18);
        }
        if shadow_atlas {
            f.u64(19);
            f.u32(0);
        }
        if submerged_volume_columns {
            f.u64(20);
            f.u32(0);
        }
        if decal_finite_math != 0 {
            f.u64(21);
            f.u32(1);
            f.u8(decal_finite_math);
        }
        if !decal_guarded_reciprocals.is_empty() {
            f.u64(22);
            f.u32(decal_guarded_reciprocals.len() as u32);
            for &location in decal_guarded_reciprocals {
                f.u64(location as u64);
            }
        }
        any = true;
    }
    if idle_raw_loads_of(hash_result) {
        f.u64(11);
        any = true;
    }
    if stripped_gone_of(hash_result) {
        f.u64(6);
        any = true;
    }
    if loops_open_of(hash_result) {
        f.u64(13);
        any = true;
    }
    any |= feed_sound_legacy_muls(sound_legacy_muls, hash_result, &mut f);
    any |= feed_water_fallback(&mut f, hash_result);
    // (tag 7)
    let sited = sites::feed(hash_result, &mut f);
    if sited {
        f.u64(RT_PROCEDURAL_TAG);
        f.bool(sites::skip_procedural());
        if sites::triangle_positions_6_10() && sites::has_extended_fields(hash_result) {
            f.u64(RT_POSITIONS_6_10_TAG);
        }
        if sites::nvapi_op98() && sites::has_vertex_consumers(hash_result) {
            f.u64(RT_NVAPI_OP98_TAG);
        }
        if sites::committed_guard() {
            f.u64(RT_COMMITTED_GUARD_TAG);
        }
    }
    any |= sited;
    if let Some(data_words) = sun_shadows::rules(hash_result) {
        f.u64(SUN_SHADOWS_TAG);
        f.list(&data_words, |f, w| f.u32(*w));
        any = true;
    }
    if let Some(this_program) = program.as_ref() {
        any |= feed_translator_toggles(&c, this_program, &mut f);
    }
    let root_overrides = root_translation_overrides();
    if root_overrides.iter().any(Option::is_some) {
        f.u64(30);
        for value in root_overrides {
            f.u64(value.map_or(0, |enabled| if enabled { 2 } else { 1 }));
        }
        any = true;
    }
    // (tag 12: Cache: PARTIAL per-hash ShaderTuneVec)
    if let Some(tv) = tune_table::tune_for(hash_result) {
        tv.feed(&mut f);
        any = true;
    }
    use super::bitcode::opt::hot4k;
    if hot4k::plan(hash_result) != hot4k::Plan::Stock
        || hot4k::latch_xor(hash_result).is_some()
        || hot4k::plain_hoist(hash_result)
        || hot4k::mesh_sink(hash_result)
        || hot4k::arithmetic_pad(hash_result).is_some()
    {
        f.u64(HOT4K_TAG);
        any = true;
    }
    if let Some(marker) = sm120_picks::Pick::of(hash_result).tag() {
        f.u64(marker);
        any = true;
    }
    if blackwell_reg_config().auto_table {
        let prof = opt::lookup_cliff_profile(hash_result);
        if prof != BlackwellRegProfile::Stock {
            f.u64(BLACKWELL_CLIFF_TAG);
            f.bytes(prof.as_str().as_bytes());
            any = true;
        }
    }
    any |= feed_rr_strip(scoped_rr_strip(hash_result), &mut f);
    any |= raw_sites::feed_rr_raw(hash_result, &mut f);
    let wide_joins = lower::wide_joins_switch();
    if wide_joins == 2 || (wide_joins == 1 && WIDE_JOIN_PROGRAMS.contains(&hash_result)) {
        f.u64(WIDE_JOINS_TAG);
        any = true;
    }
    let features = program
        .as_ref()
        .map_or(crate::gfx10::Features::ALL, |this_program| {
            let (code, patched) = (
                gfx10::scan_features(&this_program.code),
                gfx10::scan_features(&this_program.patched_code()),
            );
            crate::gfx10::Features {
                bvh: code.bvh || patched.bvh,
                perm_or_movrel: code.perm_or_movrel || patched.perm_or_movrel,
            }
        });
    any |= feed_scoped(
        &scoped_gates(program.as_ref(), features, hash_result, sited),
        &mut f,
    );
    any |= feed_override(tune_table::override_for(hash_result), &mut f);
    if let Some(marker) = hdr_join::cache_tag(hash_result) {
        f.u64(marker);
        if marker == 41 {
            f.list(hdr_join::digest(), |f, &b| f.u64(u64::from(b)));
        }
        any = true;
    }
    if any {
        *f.0.finalize().as_bytes()
    } else {
        NO_RULES
    }
}

fn sig_part_has_fp16(piece: &[u8]) -> bool {
    let Ok(total) = dxbc::u32_at(piece, 0) else {
        return true;
    };
    let Ok(base) = dxbc::u32_at(piece, 4) else {
        return true;
    };
    for index in 0..total as usize {
        let Some(location) = (base as usize).checked_add(32 * index) else {
            return true;
        };
        let (Ok(category), Ok(raw)) = (
            dxbc::u32_at(piece, location + 12),
            dxbc::u32_at(piece, location + 16),
        ) else {
            return true;
        };
        if category == 0 && matches!(raw, 4..=6) {
            return true;
        }
    }
    false
}

fn container_has_fp16_sig(container: &Container, stage: HwStage) -> bool {
    let pieces: &[crate::FourCC] = match stage {
        HwStage::Ps => &[crate::FourCC::ISG1],
        HwStage::Ms => &[crate::FourCC::OSG1, crate::FourCC::PSG1],
        _ => &[crate::FourCC::OSG1],
    };
    pieces.iter().any(|&fourcc| {
        container
            .part(fourcc)
            .is_some_and(|piece| sig_part_has_fp16(piece.data))
    })
}

fn code_uses_f16_ops(code: &[u8]) -> bool {
    let Ok(instructions) = gfx10::decode(code) else {
        return true;
    };
    instructions.iter().any(|instruction| {
        if instruction.encoding == Encoding::Mimg
            && instruction
                .words
                .get(1)
                .is_some_and(|data_word| (data_word >> 31) & 1 != 0)
        {
            return true;
        }
        instruction.name().is_some_and(|name| {
            matches!(
                name,
                "v_fma_mix_f32"
                    | "v_fma_mixlo_f16"
                    | "v_fma_mixhi_f16"
                    | "v_cvt_pkrtz_f16_f32"
                    | "v_cvt_f16_f32"
                    | "v_cvt_f32_f16"
            ) || name.ends_with("_f16")
                || name.ends_with("_u16")
                || name.ends_with("_i16")
                || name.ends_with("_b16")
                || name.contains("_d16")
        })
    })
}

fn w6_mesh_f16_applies(container: &Container, native_program: &NativeProgram) -> bool {
    native_program.stage == HwStage::Ms
        || container_has_fp16_sig(container, native_program.stage)
        || code_uses_f16_ops(&native_program.patched_code())
}

fn w4_mesh_fp16_io_applies(container: &Container, native_program: &NativeProgram) -> bool {
    native_program.stage != HwStage::Cs && container_has_fp16_sig(container, native_program.stage)
}

fn w5_rayquery_dead_lds_applies(p: &NativeProgram) -> bool {
    p.stage == HwStage::Cs && matches!(p.io, crate::native::StageIo::Cs(cs) if cs.lds_bytes() > 0)
}

fn w5_e2_lds_preload_applies(p: &NativeProgram) -> bool {
    p.stage == HwStage::Cs
        && matches!(p.io, crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() > 0)
}

fn feed_translator_toggles(
    container: &Container,
    native_program: &NativeProgram,
    feed: &mut Feed,
) -> bool {
    let mut any = false;
    if mesh_f16_intrinsic_sram_enabled() && w6_mesh_f16_applies(container, native_program) {
        feed.u64(8);
        feed.u64(1);
        any = true;
    }
    if rayquery_dead_lds_enabled() && w5_rayquery_dead_lds_applies(native_program) {
        feed.u64(8);
        feed.u64(2);
        any = true;
    }
    if w5_e2_lds_preload_enabled() && w5_e2_lds_preload_applies(native_program) {
        feed.u64(8);
        feed.u64(5);
        any = true;
    }
    if mesh_fp16_io_enabled() && w4_mesh_fp16_io_applies(container, native_program) {
        feed.u64(8);
        feed.u64(7);
        any = true;
    }
    if load_vectorize_align_enabled() {
        feed.u64(8);
        feed.u64(11);
        any = true;
    }
    let cs_only = uldc_cs_s3_only_enabled() || uldc_cs_s2_only_enabled();
    let flat_active = lower::uldc_flat_for(native_program.stage);
    let promo_active = lower::uldc_promo_for(native_program.stage);
    if flat_active {
        feed.u64(8);
        feed.u64(24);
        any = true;
    }
    if promo_active {
        feed.u64(8);
        feed.u64(25);
        any = true;
    }
    if e3_gfx_uldc_s3_enabled() {
        feed.u64(8);
        feed.u64(29);
        feed.u64(u64::from(e3_gfx_uldc_ps_s2_cap()));
        any = true;
    }
    if promo_active && promo_window_enabled() {
        feed.u64(8);
        feed.u64(27);
        any = true;
    }
    if uldc_skip_mesh_enabled() && !cs_only && (flat_active || promo_active) {
        feed.u64(8);
        feed.u64(26);
        any = true;
    }
    if native_program.stage == HwStage::Cs && cs_single_root_enabled() {
        feed.u64(8);
        feed.u64(28);
        any = true;
    }
    if w32_pressure_hoist_enabled() {
        feed.u64(8);
        feed.u64(30);
        any = true;
    }
    if w32_pressure_v2_enabled() {
        feed.u64(8);
        feed.u64(38);
        any = true;
    }
    if nv_uniform_size_view_enabled() {
        feed.u64(8);
        feed.u64(33);
        any = true;
    }
    if f16_ssa_enabled() {
        feed.u64(8);
        feed.u64(34);
        any = true;
    }
    if mesh_guard_merge() && native_program.stage == HwStage::Ms {
        feed.u64(8);
        feed.u64(35);
        any = true;
    }
    if flm_fmad_enabled() {
        feed.u64(8);
        feed.u64(37);
        any = true;
    }
    if legacy_mul_zero_sign_enabled() {
        feed.u64(8);
        feed.u64(39);
        any = true;
    }
    if w32_cbv_remat_enabled() {
        feed.u64(8);
        feed.u64(31);
        any = true;
    }
    if native_program.stage == HwStage::Cs && !f1_fast_scan_enabled() {
        feed.u64(8);
        feed.u64(40);
        any = true;
    }
    if !fixed_lds_stores_enabled() {
        feed.u64(8);
        feed.u64(43);
        any = true;
    }
    if !wave_scalar_tests_enabled() {
        feed.u64(8);
        feed.u64(47);
        any = true;
    }
    if !write_only_lds_strip_enabled() && w5_rayquery_dead_lds_applies(native_program) {
        feed.u64(8);
        feed.u64(41);
        any = true;
    }
    if !unread_query_state_drop_enabled() {
        feed.u64(8);
        feed.u64(42);
        any = true;
    }
    any
}

/// The encoding [`rules_for`] digests: every number as 8 bytes little-endian, a list with its
/// length first, a choice by a number of its own.
pub(super) struct Feed(blake3::Hasher);

impl Feed {
    pub(super) fn u64(&mut self, number: u64) {
        self.0.update(&number.to_le_bytes());
    }

    pub(super) fn usize(&mut self, number: usize) {
        self.u64(number as u64);
    }

    pub(super) fn u32(&mut self, number: u32) {
        self.u64(u64::from(number));
    }

    pub(super) fn u8(&mut self, number: u8) {
        self.u64(u64::from(number));
    }

    pub(super) fn bool(&mut self, flag: bool) {
        self.u64(u64::from(flag));
    }

    pub(super) fn bytes(&mut self, this_bytes: &[u8]) {
        self.usize(this_bytes.len());
        self.0.update(this_bytes);
    }

    pub(super) fn reg(&mut self, register: Reg) {
        match register {
            Reg::S(n) => {
                self.u64(0);
                self.u8(n);
            }
            Reg::Scc => self.u64(1),
            Reg::V(n) => {
                self.u64(2);
                self.u8(n);
            }
        }
    }

    pub(super) fn list<T>(&mut self, items: &[T], mut each: impl FnMut(&mut Self, &T)) {
        self.usize(items.len());
        for item in items {
            each(self, item);
        }
    }
}

#[cfg(test)]
#[path = "../../tests/page_boundaries/page_boundary_input.rs"]
mod page_boundary_input;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cascades_alpha_cb_takes_lane_pairs_on_nvidia_only() {
        assert_eq!(
            rule_for_host(CASCADES_ALPHA_CB, true),
            Some(Rule::LanePairs)
        );
        assert_eq!(rule_for_host(CASCADES_ALPHA_CB, false), None);
        assert!(STRIPPED_GONE.contains(&CASCADES_ALPHA_CB));
        let others = STRIPPED_GONE
            .iter()
            .copied()
            .chain(WHOLE.iter().map(|entire| entire.0));
        for another in others.filter(|&another| another != CASCADES_ALPHA_CB) {
            assert_eq!(
                rule_for_host(another, true),
                rule_for_host(another, false),
                "{another:016x}"
            );
        }
    }

    #[test]
    fn stripped_tiled_shadows_stay_stripped_on_every_host() {
        for nvidia_windows in [true, false] {
            assert_eq!(
                tiled_shadows_mode_for("stripped".to_owned(), nvidia_windows),
                "stripped"
            );
            assert_eq!(
                tiled_shadows_mode_for("pairs".to_owned(), nvidia_windows),
                "pairs"
            );
            assert_eq!(
                tiled_shadows_mode_for(String::new(), nvidia_windows).is_empty(),
                !nvidia_windows
            );
        }
        assert_eq!(tiled_shadows_mode_for("default".to_owned(), true), "pairs");
        assert!(tiled_shadows_mode_for("default".to_owned(), false).is_empty());
        assert!(!nvidia_pairs(true, "stripped"));
        assert!(nvidia_pairs(true, ""));
        assert!(nvidia_pairs(true, "pairs"));
        assert!(!nvidia_pairs(false, ""));
    }

    const TILED_SHADOW_RULES_CHILD: &str = "VELO_TILED_SHADOW_RULES_CHILD";

    fn stripped_tiled_shadows() -> impl Iterator<Item = u64> {
        TILED_SHADOW_PAIRS
            .iter()
            .copied()
            .chain([SHADOW_RENDER_TILED_CASCADES])
    }

    #[test]
    fn stripped_tiled_shadows_keep_their_whole_lane_pairs_entries() {
        assert_eq!(stripped_tiled_shadows().count(), 12);
        assert!(!TILED_SHADOW_PAIRS.contains(&SHADOW_RENDER_TILED_CASCADES));
        for item in stripped_tiled_shadows() {
            assert!(stripped_tiled_shadow(item), "{item:016x}");
            assert_eq!(
                WHOLE
                    .iter()
                    .find(|entire| entire.0 == item)
                    .map(|entire| entire.1),
                Some(Rule::LanePairs),
                "{item:016x}"
            );
            assert!(STRIPPED_GONE.contains(&item), "{item:016x}");
            assert!(tune_table::tune_for(item).is_none(), "{item:016x}");
        }
        assert!(HAIR_SHADOWS.iter().all(|&h| stripped_tiled_shadow(h)));
        assert!(!stripped_tiled_shadow(CASCADES_ALPHA_CB));
    }

    fn check_tiled_shadow_rules(case: &str) {
        let pieces: Vec<&str> = case.split(',').collect();
        let [host, tiled, hair] = <[&str; 3]>::try_from(pieces).expect(case);
        set_host_nvidia_windows(host == "nvw");
        for item in stripped_tiled_shadows() {
            let hair_program = HAIR_SHADOWS.contains(&item);
            let pairs = if hair_program { hair } else { tiled } == "1";
            assert_eq!(
                rule_of(item),
                pairs.then_some(Rule::LanePairs),
                "{case}: {item:016x}"
            );
            if !pairs {
                assert!(stripped_gone_of(item), "{case}: {item:016x}");
            }
        }
        assert!(stripped_gone_of(SHADOW_RENDER_TILED_CASCADES), "{case}");
    }

    #[test]
    fn tiled_shadow_rules_follow_their_switches() {
        if let Ok(case) = std::env::var(TILED_SHADOW_RULES_CHILD) {
            check_tiled_shadow_rules(&case);
            return;
        }
        let name = concat!(module_path!(), "::tiled_shadow_rules_follow_their_switches");
        let name = name
            .split_once("::")
            .map_or(name, |(_, remainder)| remainder);
        let cases: [(&str, Option<&str>, Option<&str>, &str); 12] = [
            ("nvw", None, None, "1,1"),
            ("nvw", Some("default"), None, "1,1"),
            ("nvw", Some("pairs"), None, "1,1"),
            ("nvw", Some("stripped"), None, "0,0"),
            ("nvw", Some(" Stripped "), None, "0,0"),
            ("other", None, None, "1,1"),
            ("other", Some("default"), None, "1,1"),
            ("other", Some("pairs"), None, "1,1"),
            ("other", Some("all"), None, "1,1"),
            ("other", Some("stripped"), None, "0,0"),
            ("other", Some("stripped"), Some("pairs"), "0,1"),
            ("nvw", Some("stripped"), Some("pairs"), "0,1"),
        ];
        for (host, tiled, hair, expect) in cases {
            let case = format!("{host},{expect}");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([name, "--exact", "--test-threads=1"])
                .env(TILED_SHADOW_RULES_CHILD, &case)
                .env_remove("VELO_TILED_SHADOWS")
                .env_remove("VELO_HAIR_SHADOWS")
                .env_remove("VELO_TILED_SHADOWS_OPEN");
            if let Some(this_tiled) = tiled {
                child.env("VELO_TILED_SHADOWS", this_tiled);
            }
            if let Some(this_hair) = hair {
                child.env("VELO_HAIR_SHADOWS", this_hair);
            }
            let out = child.output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains("test result: ok. 1 passed"),
                "{case} VELO_TILED_SHADOWS={tiled:?} VELO_HAIR_SHADOWS={hair:?}\n{stdout}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    /// Each program once per table: of a hash [`TABLE`], [`WHOLE`] or [`OWN_BARRIERS`] names
    /// twice only the first entry would be read, and a list that names one twice holds a copy
    /// meant for another program. ([`CODE`] may hold several stretches of one program's code.)
    /// The tables are grouped by program family, not sorted; lookups and [`rules_for`] do not
    /// depend on the order.
    #[test]
    fn rounded_point_samples_reach_the_lowering() {
        assert!(!ROUNDED_POINT_SAMPLES.is_empty());
        for &rounded_point_sample in ROUNDED_POINT_SAMPLES {
            assert!(
                lowering_of(rounded_point_sample).rounded_points,
                "{rounded_point_sample:016x}"
            );
        }
        assert!(!lowering_of(0).rounded_points);
    }

    #[test]
    fn quad_perm_tables_are_sorted_and_distinct() {
        assert!(QUAD_PERM_TABLES.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(QUAD_PERM_TABLES.len(), 12);
    }

    #[test]
    fn cube_array_programs_reach_the_lowering() {
        assert_eq!(CUBE_ARRAYS.len(), 6);
        for &cube_array in CUBE_ARRAYS {
            assert!(lowering_of(cube_array).cube_arrays, "{cube_array:016x}");
        }
        assert!(!lowering_of(0).cube_arrays);
    }

    #[test]
    fn tables_name_each_program_once() {
        let tables = [
            ("CUBE_ARRAYS", CUBE_ARRAYS.to_vec()),
            (
                "TABLE",
                TABLE.iter().map(|this_table| this_table.0).collect(),
            ),
            ("WHOLE", WHOLE.iter().map(|entire| entire.0).collect()),
            (
                "OWN_BARRIERS",
                OWN_BARRIERS
                    .iter()
                    .map(|own_barrier| own_barrier.0)
                    .collect(),
            ),
            ("ALIKE", ALIKE.to_vec()),
            ("HALF_WAVE_LDS", HALF_WAVE_LDS.to_vec()),
            ("BATCHED_LANE_READS", BATCHED_LANE_READS.to_vec()),
            ("COUNTED_VIEWS", COUNTED_VIEWS.to_vec()),
            ("CHOSEN_SAMPLERS", CHOSEN_SAMPLERS.to_vec()),
            ("ORDERED_VIEWS", ORDERED_VIEWS.to_vec()),
            ("EXCHANGED_ADDS", EXCHANGED_ADDS.to_vec()),
            ("ROUNDED_POINT_SAMPLES", ROUNDED_POINT_SAMPLES.to_vec()),
            ("BOUNDED_SCALAR_READS", BOUNDED_SCALAR_READS.to_vec()),
            ("STRIPPED_GONE", STRIPPED_GONE.to_vec()),
            ("SOUND_LEGACY_MULS", SOUND_LEGACY_MULS.to_vec()),
        ];
        for (name, table) in tables {
            let mut visited = crate::det::HashSet::default();
            let twice: Vec<String> = table
                .iter()
                .filter(|&&this_table| !visited.insert(this_table))
                .map(|this_table| format!("{this_table:016x}"))
                .collect();
            assert!(twice.is_empty(), "{name} names {twice:?} more than once");
        }
    }

    /// An entry of [`LDS_BYTES`] goes with code [`CODE`] replaces on every host (the header's
    /// LDS is right for the title's own code), in a header's 512-byte steps and inside the
    /// 32 KiB a host group may have.
    #[test]
    fn lds_bytes_go_with_replaced_code() {
        for &(length, fnv, raw_bytes) in LDS_BYTES {
            assert!(
                CODE.iter().any(|this_code| this_code.len == length
                    && this_code.fnv == fnv
                    && this_code.every_host),
                "{length} bytes, {fnv:#018x}: LDS for code no rule of CODE replaces on every host"
            );
            assert!(
                raw_bytes.is_multiple_of(512) && raw_bytes <= 32 * 1024,
                "{fnv:#018x}: {raw_bytes} bytes of LDS"
            );
            assert_eq!(
                LDS_BYTES
                    .iter()
                    .filter(|lds_byte| lds_byte.0 == length && lds_byte.1 == fnv)
                    .count(),
                1
            );
            assert_eq!(lds_rule_for_key(length, fnv), Some(raw_bytes));
        }
        let s_endpgm_s_nop = [0x00, 0x00, 0x81, 0xBF, 0x00, 0x00, 0x80, 0xBF];
        assert_eq!(lds_rule(&s_endpgm_s_nop), None);
        let header = crate::native::ComputeIo {
            rsrc2: 3 << 15,
            threads: [8, 8, 1],
        };
        assert_eq!(lds_bytes(&s_endpgm_s_nop, &header), 1536);
    }

    fn compute_container() -> Vec<u8> {
        super::page_boundary_input::boundary_container(&[0xBF81_0000], 4, 0, [64, 1, 1])
    }

    #[test]
    fn shader_keys_distinguish_root_budget_and_replacement_translation() {
        use crate::emit::{
            CsBank0, with_cs_bank0, with_cs_single_root, with_flat_table_uldc, with_promo_cbv_uldc,
        };

        let container = compute_container();
        let digest = || rules_for(&container);
        let normal = digest();
        let promo_only_retry = with_promo_cbv_uldc(false, digest);
        let flat_and_promo_retry =
            with_flat_table_uldc(false, || with_promo_cbv_uldc(false, digest));
        let replacement = with_cs_bank0(CsBank0::default(), || {
            with_cs_single_root(false, || {
                with_flat_table_uldc(false, || with_promo_cbv_uldc(false, digest))
            })
        });
        let unique = std::collections::BTreeSet::from([
            normal,
            promo_only_retry,
            flat_and_promo_retry,
            replacement,
            with_flat_table_uldc(true, digest),
        ]);
        assert_eq!(unique.len(), 5);
        assert_eq!(digest(), normal);
    }

    #[test]
    fn w32_scoped_switches_reach_the_rules_digest() {
        use crate::emit::{with_w32_cbv_remat, with_w32_pressure_hoist};
        let container = compute_container();
        let dxbc: &[u8] = &container;
        let digest = |hoist: bool, remat: bool| {
            with_w32_pressure_hoist(hoist, || with_w32_cbv_remat(remat, || rules_for(dxbc)))
        };
        let (plain, hoist, remat, both) = (
            digest(false, false),
            digest(true, false),
            digest(false, true),
            digest(true, true),
        );
        assert_eq!(plain, digest(false, false));
        assert_ne!(plain, hoist);
        assert_ne!(plain, remat);
        assert_ne!(hoist, remat);
        assert_ne!(both, hoist);
        assert_ne!(both, remat);
    }

    #[test]
    fn sound_legacy_muls_key_only_the_listed_programs() {
        let digest = |number: u64| {
            let mut f = Feed(blake3::Hasher::new());
            feed_sound_legacy_muls(SOUND_LEGACY_MULS, number, &mut f)
                .then(|| *f.0.finalize().as_bytes())
        };
        for &sound_legacy_mul in SOUND_LEGACY_MULS {
            assert!(
                digest(sound_legacy_mul).is_some(),
                "{sound_legacy_mul:016x}"
            );
        }
        assert_eq!(digest(0x71883e40620a567a), digest(0xff6fdf23ce0b9048));
        for item in [
            0,
            0x6d7fe7745ab9c6d8,
            0x36f04a4ed0ad1d9b,
            0xeae3498e6553afa8,
        ] {
            assert_eq!(digest(item), None, "{item:016x}");
        }
    }

    #[test]
    fn audited_hdr_passes_use_sound_legacy_mul_and_key_it() {
        let mut marker = Feed(blake3::Hasher::new());
        marker.u64(14);
        let guarded = marker.0.finalize();
        let unchanged = blake3::hash(&[]);
        assert_eq!(SOUND_LEGACY_MULS.len(), 57);
        for digest in [
            0x93cbd0fbe56c13e3,
            0x78f54f95839e3adf,
            0x84cab312955c0693,
            0x0b922bb75dab88ed,
            0x17e736204a05a105,
            0x2da4beb386509b77,
            0x0a5ecfee6b79e13b,
            0x0ea6fac38d096770,
            0x27eda70a9b51b1b7,
            0x34fb51b8a0312e82,
            0x5cf00dc39042edaf,
            0xc89f7bd38af4f529,
            0x2dc364df5d3278b8,
            0x940c2635dc1312f4,
        ] {
            let mut feed = Feed(blake3::Hasher::new());
            assert!(
                feed_sound_legacy_muls(SOUND_LEGACY_MULS, digest, &mut feed),
                "{digest:016x}"
            );
            assert_eq!(feed.0.finalize(), guarded);
            let mut another = Feed(blake3::Hasher::new());
            assert!(!feed_sound_legacy_muls(
                SOUND_LEGACY_MULS,
                digest ^ 1,
                &mut another
            ));
            assert_eq!(another.0.finalize(), unchanged);
        }
    }

    #[test]
    fn w32_pressure_v2_reaches_the_rules_digest() {
        use crate::emit::{with_w32_pressure_hoist, with_w32_pressure_v2};
        let container = compute_container();
        let dxbc: &[u8] = &container;
        let digest = |v2: bool| {
            with_w32_pressure_hoist(true, || with_w32_pressure_v2(v2, || rules_for(dxbc)))
        };
        assert_eq!(digest(false), digest(false));
        assert_ne!(digest(false), digest(true));
    }

    #[test]
    fn nv_uniform_size_view_reaches_the_rules_digest() {
        use crate::emit::with_nv_uniform_size_view;
        let container = compute_container();
        let dxbc: &[u8] = &container;
        let digest = |enabled: bool| with_nv_uniform_size_view(enabled, || rules_for(dxbc));
        assert_eq!(digest(false), digest(false));
        assert_ne!(digest(false), digest(true));
    }

    #[test]
    fn f16_ssa_reaches_the_rules_digest() {
        use crate::emit::with_f16_ssa;
        let container = compute_container();
        let dxbc: &[u8] = &container;
        let digest = |enabled: bool| with_f16_ssa(enabled, || rules_for(dxbc));
        assert_eq!(digest(false), digest(false));
        assert_ne!(digest(false), digest(true));
    }

    #[test]
    fn flm_fmad_reaches_the_rules_digest() {
        use crate::emit::with_flm_fmad;
        let container = compute_container();
        let dxbc: &[u8] = &container;
        let digest = |enabled: bool| with_flm_fmad(enabled, || rules_for(dxbc));
        assert_eq!(digest(false), digest(false));
        assert_ne!(digest(false), digest(true));
    }

    #[test]
    fn bounded_scalar_reads_name_the_decoration_blur_only() {
        for item in [0xfd67_a8f1_ed9d_bd52, 0x99c7_7b68_6a2d_332c] {
            let lowering = Lowering {
                bounded_scalar_reads: true,
                ..Lowering::default()
            };
            assert_eq!(lowering_of(item), lowering, "{item:016x}");
        }
        assert!(!lowering_of(0xfd67_a8f1_ed9d_bd53).bounded_scalar_reads);
        assert_eq!(BOUNDED_SCALAR_READS.len(), 2);
    }
}

#[cfg(test)]
mod rr_blend_cache_tests {
    use super::*;

    fn digest_for(strip: Option<RrStrip>) -> [u8; 32] {
        let mut f = Feed(blake3::Hasher::new());
        if feed_rr_strip(strip, &mut f) {
            *f.0.finalize().as_bytes()
        } else {
            NO_RULES
        }
    }

    fn scoped_digest(number: u64) -> [u8; 32] {
        digest_for(scoped_rr_strip(number))
    }

    #[test]
    fn parse_rr_rt_blend_defaults_to_off_and_preserves_explicit_opt_ins() {
        for off in [
            None,
            Some(""),
            Some("  "),
            Some("auto"),
            Some("default"),
            Some("off"),
            Some("OFF"),
            Some("stock"),
            Some("1"),
            Some("0.999"),
            Some("2"),
            Some("nonsense"),
            Some("NaN"),
            Some("inf"),
        ] {
            assert_eq!(parse_rr_rt_blend(off), RrRtBlend::Off, "{off:?}");
        }
        for strip in ["on", "ON", "strip", "STRIP"] {
            assert_eq!(
                parse_rr_rt_blend(Some(strip)),
                RrRtBlend::Strip(0.0),
                "{strip}"
            );
        }
        for raw_value in ["raw", "bypass", "0", "0.0", "-1"] {
            assert_eq!(
                parse_rr_rt_blend(Some(raw_value)),
                RrRtBlend::Raw,
                "{raw_value}"
            );
        }
        assert_eq!(parse_rr_rt_blend(Some(" 0.5 ")), RrRtBlend::Strip(0.5));
        assert_eq!(parse_rr_rt_blend(Some("0.995")), RrRtBlend::Strip(0.99));
    }

    #[test]
    fn rr_raw_is_scoped_and_only_cull_keys_the_mask() {
        let raw_digest = |h| {
            let mut f = Feed(blake3::Hasher::new());
            if raw_sites::feed_rr_raw(h, &mut f) {
                *f.0.finalize().as_bytes()
            } else {
                NO_RULES
            }
        };
        assert_eq!(RrRaw::default().keep, 0x444);
        assert_eq!(
            RR_RAW,
            [
                0xfd8393c7f4e0e3da,
                0x049459e0c78e0d50,
                0x11276d0c8bbe180a,
                0x03e3e26783a5799b,
                0xf0c91b4d2578f5bf,
            ]
        );
        for item in RR_RAW {
            assert!(rr_raw(item));
            assert_eq!(raw_digest(item), NO_RULES, "raw tag on stock {item:016x}");
            let keyed = |keep| with_rr_raw(RrRaw { keep }, || raw_digest(item));
            let keys = [0x444, 0x244, 0x144, 0x744, 0x440].map(keyed);
            assert!(!keys.contains(&NO_RULES));
            assert_eq!(keyed(0xf444), keys[0]);
            assert_eq!(
                keys.into_iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len(),
                if item == raw_sites::CULL { 5 } else { 1 }
            );
            assert_eq!(raw_digest(item), NO_RULES);
        }
        with_rr_raw(RrRaw::default(), || {
            assert!(stripped_gone_of(raw_sites::CULL));
            assert_eq!(rule_of(raw_sites::MATERIAL), Some(Rule::LanePairs));
            for item in RT_OPAQUE.into_iter().chain([0x4031c6c05fa7ec48]) {
                assert!(!rr_raw(item));
                assert_eq!(raw_digest(item), NO_RULES);
            }
        });
    }

    #[test]
    fn rr_raw_scope_restores_after_a_nested_failure() {
        use raw_sites::{CULL, scoped_rr_raw};
        with_rr_raw(RrRaw::default(), || {
            assert!(
                std::panic::catch_unwind(|| with_rr_raw(RrRaw { keep: 0x744 }, || {
                    assert_eq!(scoped_rr_raw(CULL).unwrap().keep, 0x744);
                    panic!("translation failed");
                }))
                .is_err()
            );
            assert_eq!(scoped_rr_raw(CULL), Some(RrRaw::default()));
        });
        assert_eq!(scoped_rr_raw(CULL), None);
    }

    #[test]
    fn rr_strip_cache_digests_are_isolated_per_variant_and_hash() {
        let stock = digest_for(None);
        let temporal_0 = digest_for(Some(RrStrip::Temporal(0.0)));
        let temporal_05 = digest_for(Some(RrStrip::Temporal(0.5)));
        let spatial = digest_for(Some(RrStrip::Spatial));
        assert_eq!(stock, NO_RULES);
        let everything = [stock, temporal_0, temporal_05, spatial];
        for (index, first) in everything.iter().enumerate() {
            for item in &everything[index + 1..] {
                assert_ne!(first, item);
            }
        }

        for item in RT_OPAQUE.into_iter().chain([0x002e_93a6_cc2a_a355]) {
            assert_eq!(
                scoped_digest(item),
                NO_RULES,
                "{item:016x} outside the strip scope"
            );
            with_rr_strip(RrRtBlend::Off, || {
                assert_eq!(scoped_digest(item), NO_RULES, "{item:016x} under off")
            });
        }
        for (blend, temporal) in [
            (RrRtBlend::Strip(0.0), temporal_0),
            (RrRtBlend::Raw, temporal_0),
            (RrRtBlend::Strip(0.5), temporal_05),
        ] {
            with_rr_strip(blend, || {
                assert_eq!(
                    scoped_digest(RT_OPAQUE_TEMPORAL_RESOLVE),
                    temporal,
                    "{blend:?}"
                );
                assert_eq!(
                    scoped_digest(RT_OPAQUE_SPATIAL_FILTER_STD),
                    spatial,
                    "{blend:?}"
                );
                assert_eq!(
                    scoped_digest(RT_OPAQUE_SPATIAL_FILTER),
                    spatial,
                    "{blend:?}"
                );
                assert_eq!(scoped_digest(0x002e_93a6_cc2a_a355), NO_RULES, "{blend:?}");
            });
        }
        assert_eq!(
            RT_OPAQUE,
            [
                0x7188_3e40_620a_567a,
                0x6338_1c32_50b2_87fa,
                0xff6f_df23_ce0b_9048
            ]
        );
    }

    #[test]
    fn rr_strip_switches_live_with_rr_denoising_and_reflection_resolution() {
        let temporal = |blend| rr_strip(RT_OPAQUE_TEMPORAL_RESOLVE, blend);
        let spatial = |blend| rr_strip(RT_OPAQUE_SPATIAL_FILTER, blend);
        assert_eq!(temporal(RrRtBlend::Off), None);
        assert_eq!(spatial(RrRtBlend::Off), None);
        assert_eq!(rr_strip(RT_OPAQUE_SPATIAL_FILTER_STD, RrRtBlend::Off), None);
        assert_eq!(
            temporal(RrRtBlend::Strip(0.0)),
            Some(RrStrip::Temporal(0.0))
        );
        assert_eq!(
            temporal(RrRtBlend::Strip(0.5)),
            Some(RrStrip::Temporal(0.5))
        );
        assert_eq!(temporal(RrRtBlend::Raw), Some(RrStrip::Temporal(0.0)));
        for blend in [RrRtBlend::Strip(0.0), RrRtBlend::Strip(0.5), RrRtBlend::Raw] {
            assert_eq!(spatial(blend), Some(RrStrip::Spatial));
            assert_eq!(
                rr_strip(RT_OPAQUE_SPATIAL_FILTER_STD, blend),
                Some(RrStrip::Spatial)
            );
            assert_eq!(rr_strip(0x002e_93a6_cc2a_a355, blend), None);
        }

        let engaged = |blend, rr, full| -> (bool, bool) {
            let is_some_and_result =
                temporal(blend).is_some_and(|value| value.engaged(blend, rr, full));
            let result = spatial(blend).is_some_and(|value| value.engaged(blend, rr, full));
            (is_some_and_result, result)
        };
        for (blend, rr, full, expected) in [
            (RrRtBlend::Off, false, false, (false, false)),
            (RrRtBlend::Off, true, false, (false, false)),
            (RrRtBlend::Off, true, true, (false, false)),
            (RrRtBlend::Strip(0.0), false, false, (false, false)),
            (RrRtBlend::Strip(0.0), false, true, (false, false)),
            (RrRtBlend::Strip(0.0), true, false, (true, false)),
            (RrRtBlend::Strip(0.0), true, true, (true, true)),
            (RrRtBlend::Strip(0.5), false, true, (false, false)),
            (RrRtBlend::Strip(0.5), true, false, (true, false)),
            (RrRtBlend::Strip(0.5), true, true, (true, true)),
            (RrRtBlend::Raw, false, false, (false, false)),
            (RrRtBlend::Raw, false, true, (false, false)),
            (RrRtBlend::Raw, true, false, (true, true)),
            (RrRtBlend::Raw, true, true, (true, true)),
        ] {
            assert_eq!(
                engaged(blend, rr, full),
                expected,
                "{blend:?} rr_denoising={rr} full_res={full}"
            );
        }
    }

    #[test]
    fn rr_strip_scope_restores_on_unwind() {
        assert_eq!(RR_STRIP_SCOPE.get(), None);
        let unwound = std::panic::catch_unwind(|| {
            with_rr_strip(RrRtBlend::Raw, || {
                assert_eq!(RR_STRIP_SCOPE.get(), Some(RrRtBlend::Raw));
                panic!("translation panicked");
            })
        });
        assert!(unwound.is_err());
        assert_eq!(RR_STRIP_SCOPE.get(), None);
    }
}

#[cfg(test)]
mod scoped_cache_tests {
    use super::*;
    use crate::gfx10::Features;

    fn container(vgprs: u16) -> Vec<u8> {
        super::page_boundary_input::boundary_container(&[0xBF81_0000], vgprs, 0, [64, 1, 1])
    }

    fn digest(feed: impl FnOnce(&mut Feed) -> bool) -> Option<[u8; 32]> {
        let mut f = Feed(blake3::Hasher::new());
        feed(&mut f).then(|| *f.0.finalize().as_bytes())
    }

    #[test]
    fn adding_a_sound_legacy_muls_hash_rekeys_only_that_program() {
        let containers: Vec<Vec<u8>> = (4..9).map(container).collect();
        let target = &containers[0];
        let hash_result = hash(&Container::parse(target).unwrap());
        assert!(!SOUND_LEGACY_MULS.contains(&hash_result));
        let grown: Vec<u64> = SOUND_LEGACY_MULS
            .iter()
            .copied()
            .chain([hash_result])
            .collect();
        assert_eq!(rules_for(target), rules_for_in(target, SOUND_LEGACY_MULS));
        assert_ne!(
            rules_for_in(target, SOUND_LEGACY_MULS),
            rules_for_in(target, &grown)
        );
        for another in &containers[1..] {
            assert_eq!(
                rules_for_in(another, SOUND_LEGACY_MULS),
                rules_for_in(another, &grown)
            );
        }
    }

    #[test]
    fn scoped_gates_cover_every_scoped_source_and_open_all_when_unsure() {
        let names: Vec<&str> = scoped_gates(None, Features::default(), 0, false)
            .iter()
            .map(|item| item.0)
            .collect();
        assert_eq!(names, crate::scoped_sources());
        let conservative = |gates: &[(&str, bool)]| {
            for &(name, open) in gates {
                assert_eq!(open, !name.ends_with("/rr_raw.rs"), "{name}");
            }
        };
        conservative(&scoped_gates(None, Features::default(), 0, false));
        for name in crate::scoped_sources() {
            assert_ne!(scoped_digest(name), [0xff; 32], "{name}");
        }
        let container_result = container(4);
        let parsed = Container::parse(&container_result).unwrap();
        let call_result = super::super::translated_program(&parsed).unwrap();
        let hash_result = hash(&parsed);
        conservative(&scoped_gates(
            Some(&call_result),
            Features::default(),
            hash_result,
            true,
        ));
        let gate = |features: Features, name: &str| {
            scoped_gates(Some(&call_result), features, hash_result, false)
                .iter()
                .find(|item| item.0 == name)
                .unwrap()
                .1
        };
        let plain = Features::default();
        assert!(!gate(plain, "emit/rayquery.rs"));
        assert!(!gate(plain, "emit/intersect.rs"));
        assert!(!gate(plain, "emit/lower/perm.rs"));
        assert!(!gate(plain, "emit/bitcode/mesh_fold.rs"));
        assert!(gate(
            Features {
                bvh: true,
                perm_or_movrel: false
            },
            "emit/intersect.rs"
        ));
        assert!(gate(
            Features {
                bvh: false,
                perm_or_movrel: true
            },
            "emit/lower/perm.rs"
        ));
        let closed = scoped_gates(Some(&call_result), plain, hash_result, false);
        let bvh = scoped_gates(
            Some(&call_result),
            Features {
                bvh: true,
                perm_or_movrel: false,
            },
            hash_result,
            false,
        );
        let none = closed.map(|(n, _)| (n, false));
        assert_eq!(digest(|f| feed_scoped(&none, f)), None);
        assert_ne!(
            digest(|f| feed_scoped(&closed, f)),
            digest(|f| feed_scoped(&bvh, f))
        );
    }

    #[test]
    fn top_level_tags_and_domains_are_unique() {
        let tags: std::collections::BTreeSet<u64> = TOP_LEVEL_TAGS.iter().copied().collect();
        assert_eq!(
            tags.len(),
            TOP_LEVEL_TAGS.len(),
            "duplicate top-level rule tag"
        );
        let sub_tags: std::collections::BTreeSet<u64> = LOWERING_SUB_TAGS.iter().copied().collect();
        assert_eq!(
            sub_tags.len(),
            LOWERING_SUB_TAGS.len(),
            "duplicate lowering sub-tag"
        );
        assert_ne!(SCOPED_DOMAIN, OVERRIDE_DOMAIN);
    }

    #[test]
    fn nonrt_lowering_rules_cover_expected_hashes_and_key_distinctly() {
        assert_eq!(SHADOW_ATLAS_LAYOUT.len(), 7);
        for &item in SHADOW_ATLAS_LAYOUT {
            assert!(
                lowering_of(item).shadow_atlas,
                "{item:#018x} missing shadow_atlas"
            );
        }
        assert!(lowering_of(SUBMERGED_VOLUME_COLUMNS).submerged_volume_columns);
        assert_eq!(lowering_of(0xb968_8048_2a17_f632).decal_finite_math, 1);
        assert_eq!(lowering_of(0xc418_3d3c_bee2_8e8e).decal_finite_math, 1);
        assert_eq!(
            lowering_of(0xc418_3d3c_bee2_8e8e).decal_guarded_reciprocals,
            &[0x33c, 0x2e64, 0x2ed0]
        );
        assert!(
            lowering_of(0xb968_8048_2a17_f632)
                .decal_guarded_reciprocals
                .is_empty()
        );
        assert!(SOUND_LEGACY_MULS.contains(&0xb968_8048_2a17_f632));
        assert!(SOUND_LEGACY_MULS.contains(&0xc418_3d3c_bee2_8e8e));
        assert!(SNAPSHOT_LANE_READS.contains(&0xb1eb_5db3_61c1_0621));
        assert!(SNAPSHOT_LANE_READS.contains(&0xc078_2359_1d4c_66c0));
    }

    #[test]
    fn an_override_is_keyed_apart_from_the_same_tune_entry() {
        assert_eq!(digest(|f| feed_override(None, f)), None);
        let shader_tune_vec = tune_table::ShaderTuneVec {
            wave_mode: Some(tune_table::WaveMode::LanePairs),
            ..Default::default()
        };
        let another = tune_table::ShaderTuneVec {
            wave_mode: Some(tune_table::WaveMode::WaveWide),
            ..Default::default()
        };
        let tuned = digest(|f| {
            shader_tune_vec.feed(f);
            true
        });
        assert_ne!(digest(|f| feed_override(Some(shader_tune_vec), f)), tuned);
        assert_ne!(
            digest(|f| feed_override(Some(shader_tune_vec), f)),
            digest(|f| feed_override(Some(another), f))
        );
    }
}

#[cfg(test)]
mod water_fallback_tests {
    use super::*;
    use crate::{ResourceType, RootType, UsedResource};

    #[test]
    fn only_two_five_tap_searches_are_guarded_and_keyed() {
        let mut expected = Feed(blake3::Hasher::new());
        expected.u64(WATER_FALLBACK_TAG);
        expected.u32(0x2000_0000);
        for dword in [104, 48] {
            expected.u8(1);
            expected.u32(dword);
        }
        expected.usize(10);
        for base in [0x12244, 0x1246c] {
            for delta in [0, 0x50, 0x8c, 0xd0, 0x128] {
                let displacement = base + delta;
                assert!(water_fallback_load(0x9a33_a94e_2820_9a2f, displacement));
                assert!(!water_fallback_load(WATER_RESOLVE ^ 1, displacement));
                expected.usize(displacement);
            }
        }
        assert!(!water_fallback_load(WATER_RESOLVE, 0x112bc)); // depth-guided tap
        assert!(!water_fallback_load(WATER_RESOLVE, 0x127b8)); // history input
        let mut actual = Feed(blake3::Hasher::new());
        assert!(!feed_water_fallback(&mut actual, WATER_RESOLVE ^ 1));
        assert!(feed_water_fallback(&mut actual, WATER_RESOLVE));
        assert_eq!(actual.0.finalize(), expected.0.finalize());
    }

    #[test]
    fn ray_id_requires_the_matching_table_and_texture_view() {
        let used_resource = UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 48,
            lower_bound: 6,
            stride: 0,
            dwords: 8,
            user_data: 4,
            slot: 1,
        };
        let color = Some((1, 104));
        assert!(water_ray_load(WATER_RESOLVE, Some((1, 48))));
        assert!(!water_ray_load(WATER_RESOLVE ^ 1, Some((1, 48))));
        for wrong in [None, Some((2, 48)), Some((1, 40)), color] {
            assert!(!water_ray_load(WATER_RESOLVE, wrong));
        }
        assert_eq!(water_ray_view(color, 4, &[used_resource]), Some((1, 48)));
        for wrong in [None, Some((2, 104)), Some((1, 96))] {
            assert_eq!(water_ray_view(wrong, 4, &[used_resource]), None);
        }
        assert_eq!(water_ray_view(color, 4, &[]), None);
        for wrong in [
            UsedResource {
                slot: 2,
                ..used_resource
            },
            UsedResource {
                user_data: 5,
                ..used_resource
            },
            UsedResource {
                table_offset_dwords: 56,
                ..used_resource
            },
            UsedResource {
                root: RootType::Descriptor,
                ..used_resource
            },
            UsedResource {
                kind: ResourceType::Uav,
                ..used_resource
            },
            UsedResource {
                dwords: 4,
                ..used_resource
            },
        ] {
            assert_eq!(water_ray_view(color, 4, &[wrong]), None);
        }
    }

    #[test]
    fn water_code_patches_match_only_water_resolve_and_do_not_overlap() {
        const WATER_LEN: usize = 78528;
        const WATER_FNV: u64 = 0x50dd_1599_dd20_8467;
        let rules: Vec<&Code> = CODE
            .iter()
            .filter(|code| code.len == WATER_LEN && code.fnv == WATER_FNV)
            .collect();
        assert_eq!(rules.len(), 5);
        let mut occupied = vec![false; WATER_LEN];
        for rule in &rules {
            assert!(rule.every_host);
            assert_eq!((rule.from % 4, rule.to % 4), (0, 0));
            let padding = match rule.from {
                0x88 => 16,
                0x11e8c => 1,
                _ => 0,
            };
            assert_eq!(rule.to, rule.from + 4 * (rule.words.len() + padding));
            assert!(!occupied[rule.from..rule.to].contains(&true));
            occupied[rule.from..rule.to].fill(true);
        }
        // None of the 10 fallback image_load offsets are overwritten or shifted.
        for &displacement in WATER_FALLBACK_LOADS {
            assert!(
                !occupied[displacement],
                "fallback load at {displacement:#x} overlaps patch"
            );
        }
        // Unrelated code of the same length is left untouched.
        let mut unrelated = vec![0u8; WATER_LEN];
        replace_code(&mut unrelated);
        assert!(unrelated.iter().all(|&this_unrelated| this_unrelated == 0));
    }

    #[test]
    fn trace_shadow_rays_full_res_has_unshifted_offsets() {
        const FULL_RES_FNV: u64 = 0x40c3_10aa_bce1_82f4;
        let rules: Vec<&Code> = CODE
            .iter()
            .filter(|code| code.fnv == FULL_RES_FNV)
            .collect();
        assert_eq!(rules.len(), 2);
        // Both code.rs patches replace exact-length ranges before 0x631c / 0x6324,
        // so the EXEC restore at 0x6318, v1=0 at 0x631c, and LDS[0] read at 0x6324
        // remain at their exact offsets.
        for rule in rules {
            assert_eq!(rule.to - rule.from, 4 * rule.words.len());
            assert!(rule.to <= 0x631c);
        }
    }
}

#[cfg(test)]
mod shadow_classifier_tests {
    use super::*;
    use crate::gfx10;
    use std::iter;

    struct Classifier {
        hash: u64,
        len: usize,
        fnv: u64,
        endpgm: usize,
        wave_end: usize,
        clear_done: usize,
        sums_skip: usize,
        counts: bool,
    }

    const CLASSIFIERS: [Classifier; 4] = [
        Classifier {
            hash: 0xeae3498e6553afa8,
            len: 4864,
            fnv: 0x42c4_d6d2_d42c_eca5,
            endpgm: 0x1240,
            wave_end: 0x138,
            clear_done: 0xf30,
            sums_skip: 0x1240,
            counts: true,
        },
        Classifier {
            hash: 0x67353810417f6c19,
            len: 4800,
            fnv: 0xf674_d57a_15df_1e2c,
            endpgm: 0x1230,
            wave_end: 0x138,
            clear_done: 0xf20,
            sums_skip: 0x1230,
            counts: true,
        },
        Classifier {
            hash: 0xb8f3f7979d6bbc50,
            len: 4544,
            fnv: 0xd906_e19b_df67_973c,
            endpgm: 0x1110,
            wave_end: 0x134,
            clear_done: 0xf2c,
            sums_skip: 0x1054,
            counts: false,
        },
        Classifier {
            hash: 0x4e9b58cc637d9272,
            len: 4544,
            fnv: 0x4fdb_e2f0_c8d3_ea21,
            endpgm: 0x1100,
            wave_end: 0x134,
            clear_done: 0xf1c,
            sums_skip: 0x1044,
            counts: false,
        },
    ];

    fn patched_text(classifier: &Classifier) -> Vec<(usize, String)> {
        let mut code: Vec<u8> = iter::repeat_n(S_NOP.to_le_bytes(), classifier.len / 4)
            .flatten()
            .collect();
        code[classifier.endpgm..classifier.endpgm + 4]
            .copy_from_slice(&0xBF81_0000u32.to_le_bytes());
        let rules: Vec<&Code> = CODE
            .iter()
            .filter(|this_code| this_code.len == classifier.len && this_code.fnv == classifier.fnv)
            .collect();
        assert!(!rules.is_empty(), "{:016x}", classifier.hash);
        for rule in rules {
            assert!(rule.every_host, "{:016x}", classifier.hash);
            // The wide-X writer branches into bounded padding after the original
            // endpgm and returns to the live store. Other classifier edits remain
            // before endpgm, and no edit may overwrite the termination instruction.
            let wide_cave =
                classifier.fnv == 0x4fdb_e2f0_c8d3_ea21 && rule.from == 0x1104 && rule.to == 0x1128;
            assert!((rule.to <= classifier.endpgm || wide_cave) && rule.to <= classifier.len);
            assert!(4 * rule.words.len() <= rule.to - rule.from);
            let data_words = rule.words.iter().copied().chain(iter::repeat(S_NOP));
            for (index, data_word) in (rule.from..rule.to).step_by(4).zip(data_words) {
                code[index..index + 4].copy_from_slice(&data_word.to_le_bytes());
            }
        }
        gfx10::decode(&code)
            .unwrap()
            .iter()
            .map(|item| (item.offset, item.text(true)))
            .collect()
    }

    fn has_run(contents: &[(usize, String)], run: &[&str]) -> bool {
        contents
            .windows(run.len())
            .any(|pair| pair.iter().zip(run).all(|((_, t), expected)| t == expected))
    }

    #[test]
    fn shadow_classifiers_read_tile_flags_through_u32_views() {
        for classifier in &CLASSIFIERS {
            assert_eq!(
                lowering_of(classifier.hash).uint_buffer,
                Some((4, 480)),
                "{:016x}",
                classifier.hash
            );
        }
        assert_eq!(lowering_of(0x6d7fe7745ab9c6d8).uint_buffer, None);
    }

    #[test]
    fn shadow_classifier_thread_zero_is_chosen_from_every_lane_and_dead_waves_stay() {
        for classifier in &CLASSIFIERS {
            let contents = patched_text(classifier);
            let location = |number: usize| {
                contents
                    .iter()
                    .find(|(off, _)| *off == number)
                    .map(|(_, t)| t.as_str())
            };
            assert_eq!(
                location(classifier.wave_end),
                Some("s_nop 0x0000"),
                "{:016x}",
                classifier.hash
            );
            let clear = format!("s_cbranch_execz label_{:04X}", classifier.clear_done);
            let select = [
                "s_or_saveexec_b64 s[0:1], -1",
                "v_cmp_eq_u32 vcc, 0, v0",
                "s_mov_b64 exec, vcc",
                &clear,
            ];
            assert!(has_run(&contents, &select), "{:016x}", classifier.hash);
            let sums = format!("s_cbranch_execz label_{:04X}", classifier.sums_skip);
            let stored = if classifier.counts {
                "s_mov_b64 s[0:1], exec"
            } else {
                "s_mov_b64 s[4:5], exec"
            };
            assert!(
                has_run(&contents, &[stored, "s_mov_b64 exec, vcc", &sums]),
                "{:016x}",
                classifier.hash
            );
            let masks = contents
                .iter()
                .filter(|(_, t)| t.contains("_saveexec_b64"))
                .count();
            assert_eq!(masks, 1, "{:016x}", classifier.hash);
        }
    }

    #[test]
    fn shadow_count_kernels_store_only_for_groups_with_a_live_lane() {
        const FLAG: u32 = 784;
        assert!((0..25u32).all(|c| (0..16u32).all(|w| c * 32 + w != FLAG)) && FLAG < 800);
        assert_eq!((64 + 3072, 96 + 3040), (FLAG * 4, FLAG * 4));
        for classifier in &CLASSIFIERS {
            let contents = patched_text(classifier);
            let finish = format!("s_cbranch_execz label_{:04X}", classifier.endpgm);
            let mark = contents
                .iter()
                .any(|(_, t)| t == "ds_write_b32 v4, v4 offset:3072")
                && contents.iter().any(|(_, t)| t == "v_mov_b32 v4, 64");
            let gate = has_run(
                &contents,
                &[
                    "ds_read_b32 v0, v1 offset:3040",
                    "s_waitcnt lgkmcnt(0)",
                    "v_cmpx_ne_u32 exec, 0, v0",
                    &finish,
                ],
            );
            assert_eq!(
                (mark, gate),
                (classifier.counts, classifier.counts),
                "{:016x}",
                classifier.hash
            );
        }
    }
}

#[cfg(test)]
#[path = "by_hash/wide_tiles_tests.rs"]
mod wide_tiles_tests;
