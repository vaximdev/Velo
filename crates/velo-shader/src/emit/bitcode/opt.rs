//! Clean-up of a finished module before it is written: the lowering emits
//! one instruction after another as the console code names them, and
//! nothing stands between it and the driver's compiler. Every pass here is
//! exact: the module computes the same values and has the same effects for
//! every input.
//!
//! - [`DEAD`]: instructions without an effect whose result nothing reads
//!   are left out (the lowering computes every dword of every register a
//!   console instruction writes; a guarded write reads the register's old
//!   value whether anything reads the new one or not).
//! - [`FOLD`]: integer arithmetic on constants is done here, and identities
//!   (`x + 0`, `x & -1`, a select between a value and itself, a cast there
//!   and back, a join of one value) give their operand. Float identities are
//!   unsafe in general: `x + 0.0` and `x * 1.0` are not `x` for every `x`.
//! - [`REUSE`]: an instruction without an effect whose operands are those
//!   of an earlier one that every path to it has run gives that one's
//!   result (a descriptor handle made again in each block, an index clamped
//!   again, a register read as a float again).
//! - [`FACTS`]: in the blocks only one side of a branch leads to, the
//!   branch's condition is that side's constant, and so is what the
//!   condition was made of (both terms of an `and` that held, the opposite
//!   comparison). The lowering branches on a lane's condition and then
//!   guards each instruction behind the branch with the same condition.
//! - [`LOADS`]: within a block, a read of the same place as an earlier read
//!   gives that one's result while no store, atomic, barrier or other call
//!   with an effect stands between them (another thread's unsynchronised
//!   store may fall between any two reads or before both: the title's code
//!   cannot tell which).
//! - [`FIXED`]: a read of a buffer the program cannot change gives the
//!   result of the same read in a block above it (one every path to it has
//!   run), as a value without an effect does: in a program that stores to
//!   no buffer, every buffer read; in any program, the reads of the host's
//!   own tables (the lists of view slots, the views' shifts, memory map, and strides).
//! - [`DOM_LOADS`] extends this to raw SRV loads across dominated blocks when
//!   every path from the first load is free of writes and barriers.
//!
//! Which passes run is `emit::shader_opt()` (`VELO_SHADER_OPT`), part of
//! the translation and so of the shader cache's key.

use super::Block;
use super::fmf::FAST;
use super::pass::{PassConfig, Pipeline};
use super::reuse;
use super::uniform_analysis::{Level, Scope, UniformAnalysis};
use crate::det::{HashMap, HashSet};
use crate::emit;
use crate::emit::by_hash::tune_table;
use crate::emit::container::SigElement;
use crate::emit::lower;
pub(crate) use blackwell_reg::{BlackwellRegConfig, BlackwellRegProfile, lookup_cliff_profile};
pub use blackwell_reg::{
    blackwell_cliff_table_entries, blackwell_reg_table_digest, with_blackwell_reg_table,
};
use std::cell::OnceCell;
use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::env;
use std::mem;
use std::sync::OnceLock;
pub(crate) use use_recompute::{RecomputeConfig, recompute_config};

mod bitcode_passes;
mod blackwell_reg;
mod bounded_loops;
mod cbv_remat;
mod certain_loads;
mod finite_legacy_mul;
mod flm3;
mod flm_bounds;
mod gfx_flow;
mod guarded;
mod guarded_facts;
mod half_lanes;
pub(in crate::emit) mod hot4k;
mod lds_init;
mod loop_guard_break;
mod mesh_fold_v2;
mod phi_forwarders;
mod pressure;
mod resolve_reads;
mod retry;
pub(in crate::emit) mod sm120_picks;
mod trial;
mod use_recompute;
mod wavec_barriers;

use super::{
    Attr, Bin, Cast, Const, Func, Inst, MdDef, Module, Op, Term, Ty, TypeDef, V, for_each_operand,
    pred, successors,
};
use crate::emit::shader::{ROOT_CBV_SPACE, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES};

/// Dead-code elimination.
pub const DEAD: u32 = 1;
/// Constants folded, identities removed.
pub const FOLD: u32 = 2;
/// One instruction for one value.
pub const REUSE: u32 = 4;
/// What a branch taken says about its condition.
pub const FACTS: u32 = 8;
/// One read for one place within a block, while nothing is stored.
pub const LOADS: u32 = 16;
/// Not a pass over the module: the lowering of a first-lane read in a
/// wave64 program run as two host waves skips the exchange that asks which
/// half has a lane where every lane is in EXEC (`lower.rs`,
/// `v_readfirstlane_b32`).
pub const FIRST: u32 = 32;
/// One read for one place of a buffer the program cannot change, over the
/// blocks above it.
pub const FIXED: u32 = 64;
pub const HOIST: u32 = 128;
/// Pure loop-invariant code motion to dominating loop preheaders (U06/MiniXS).
pub const LICM: u32 = 256;
pub const GUARDED: u32 = 512;
/// Redundant adjacent and read-after-read `dx.op.barrier` elimination within a block.
pub const BARRIERS: u32 = 1024;
/// D2-1 (C47/C64/C65B): barrier necessity and uniform-reachability refinement (compute & mesh).
pub const BARRIER: u32 = 2048;
/// D2-2 (C47): proof-based LDS index range analysis and bounds-check elimination.
pub const LDSRANGE: u32 = 4096;
/// D2-3 (C47): wave64 split-wave uniform specialization and cross-half exchange elimination.
pub const WAVESPLIT: u32 = 8192;
/// D2-4 (C47/C65B): occupancy-capped descriptor hoisting and adjacent/out-of-order scalar SRV load merging.
pub const DESCHOIST: u32 = 16384;
/// D2-5 (C47): effect-aware memory-barrier coalescing.
pub const MEMFENCE: u32 = 32768;
/// Coalesce contiguous raw SRV loads within a block/memory region and
/// rewrite cooperative interval scans.
pub const WIDE: u32 = 1 << 16;
/// Reuse raw SRV loads across blocks dominated by the original load, while
/// every path preserves its memory.
pub const DOM_LOADS: u32 = 1 << 17;
/// All D2 exact lifting passes (gated by `VELO_SHADER_D2`, default ON; `=0` disables).
pub const D2: u32 = BARRIER | LDSRANGE | WAVESPLIT | DESCHOIST | MEMFENCE;
/// The passes over the module.
pub const MODULE: u32 = DEAD
    | FOLD
    | REUSE
    | FACTS
    | LOADS
    | FIXED
    | HOIST
    | LICM
    | GUARDED
    | BARRIERS
    | WIDE
    | DOM_LOADS;
/// Every pass.
pub const ALL: u32 = MODULE | FIRST;

const RAW_RUN_LIMIT: u64 = 0x7FFF_FFB0;

/// Structural metadata supplied by `Shader::finish` to D2 module passes.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct OptContext {
    pub is_compute: bool,
    pub is_mesh: bool,
    pub threads: Option<[u32; 3]>,
    pub wave_size: Option<u32>,
    pub host_wave: u32,
    pub title_lds_dwords: u32,
    pub total_lds_dwords: u32,
}

fn licm_cbuf() -> u32 {
    static LEVEL: OnceLock<u32> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        env::var("VELO_LICM_CBUF")
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(1)
    })
}

/// What the instructions a module writes use, of the features a shader
/// declares by flag (the validator's "flags must match usage").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    /// A wave or quad operation.
    pub wave_ops: bool,
    /// A rasterizer ordered view.
    pub rovs: bool,
    /// A 64-bit integer, as a result or an operand.
    pub int64: bool,
    /// A typed load of several components from a UAV.
    pub typed_uav_loads: bool,
    /// A handle from the view heap.
    pub heap_views: bool,
    /// A handle from the sampler heap.
    pub heap_samplers: bool,
    /// A 64-bit atomic.
    pub atomic64: bool,
    /// Native 16-bit types (`half` or `i16`).
    pub native_16bit: bool,
    /// Any reachable raw or structured buffer access or handle annotation.
    pub raw_buffers: bool,
}

/// What makes two instructions without an effect the same value.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    BufferRead(usize, u32, Vec<V>),
    LdsRead(usize, V),
    MemRead(usize, u32, Vec<V>),
    Bin(u8, u8, V, V),
    Cast(u8, Ty, V),
    Cmp(u8, V, V),
    Select(V, V, V),
    Extract(V, u32),
    Call(u32, Vec<V>),
    Gep(Ty, V, Vec<V>),
    Load(V),
}

/// The blocks reached from the entry, each after the blocks that dominate
/// it, and each block's children in the dominator tree.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WriteDomain {
    None,
    Lds,
    Res,
    Lanes,
    LdsAndRes,
    All,
}

#[allow(dead_code)]
pub(super) struct FixedFuncs {
    pub(super) buf_load: Vec<bool>,
    pub(super) annotate: Option<u32>,
    pub(super) binding: Option<u32>,
}

/// Resolves effective pressure-budgeted loop hoisting with strict precedence:
/// explicit `sm_120` cliff cap > per-hash `ShaderTuneVec::pressure_hoist` > global switch (unless `GuaranteedReads`).
#[inline]
pub(super) fn resolve_pressure_hoist(
    cliff: bool,
    tune_ph: Option<bool>,
    global_ph: bool,
    tune_force_licm: bool,
) -> bool {
    cliff
        || match tune_ph {
            Some(this_tune_ph) => this_tune_ph,
            None => {
                global_ph
                    && !tune_force_licm
                    && !hot4k::plain_hoist(crate::emit::by_hash::current_hash())
            }
        }
}

pub(super) const MEGA_LOOP_INSTS: usize = 1500;

impl Module {
    pub(super) fn fixed_funcs(&self) -> FixedFuncs {
        let mut buffer_load = Vec::with_capacity(self.funcs.len());
        let mut annotate = None;
        let mut binding = None;
        for (index, function) in self.funcs.iter().enumerate() {
            let name = function.name.as_str();
            let short = name.strip_prefix("dx.op.").unwrap_or(name);
            buffer_load.push(short.starts_with("rawBufferLoad") || short.starts_with("bufferLoad"));
            if name == "dx.op.annotateHandle" {
                annotate = Some(index as u32);
            } else if name == "dx.op.createHandleFromBinding" {
                binding = Some(index as u32);
            }
        }
        FixedFuncs {
            buf_load: buffer_load,
            annotate,
            binding,
        }
    }
}

#[allow(dead_code)]
pub(super) fn reverse_postorder(
    succs: &[Vec<usize>],
    begin: usize,
    visited: &mut [bool],
) -> Vec<usize> {
    let mut order = Vec::new();
    let mut stack = vec![(begin, 0usize)];
    visited[begin] = true;
    while let Some((b, i)) = stack.last_mut() {
        if *i < succs[*b].len() {
            let following = succs[*b][*i];
            *i += 1;
            if !visited[following] {
                visited[following] = true;
                stack.push((following, 0));
            }
        } else {
            order.push(*b);
            stack.pop();
        }
    }
    order.reverse();
    order
}

#[allow(dead_code)]
pub(super) fn immediate_dominators(order: &[usize], predicates: &[Vec<usize>]) -> Vec<usize> {
    let predicate_count = predicates.len();
    let mut rpo = vec![usize::MAX; predicate_count];
    for (position, &second) in order.iter().enumerate() {
        rpo[second] = position;
    }
    let mut idom = vec![usize::MAX; predicate_count];
    if let Some(&record) = order.first() {
        idom[record] = record;
    }
    let intersect = |mut number: usize, mut this_number: usize, idom: &[usize]| {
        while number != this_number {
            while rpo[number] > rpo[this_number] {
                number = idom[number];
            }
            while rpo[this_number] > rpo[number] {
                this_number = idom[this_number];
            }
        }
        number
    };
    let mut modified = true;
    while modified {
        modified = false;
        for &item in order.iter().skip(1) {
            let mut new_idom = usize::MAX;
            for &this_item in &predicates[item] {
                if idom[this_item] != usize::MAX {
                    new_idom = if new_idom == usize::MAX {
                        this_item
                    } else {
                        intersect(this_item, new_idom, &idom)
                    };
                }
            }
            if new_idom != usize::MAX && idom[item] != new_idom {
                idom[item] = new_idom;
                modified = true;
            }
        }
    }
    idom
}

#[cfg(test)]
thread_local! {
    static FRESH_TREES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) struct Tree {
    pub(super) order: Vec<usize>,
    pub(super) rpo: Vec<usize>,
    pub(super) idom: Vec<usize>,
    pub(super) children: Vec<Vec<usize>>,
    /// Per block: the reached blocks that branch to it, once per edge.
    pub(super) preds: Vec<Vec<usize>>,
}

impl Tree {
    pub(super) fn dominates(&self, number: usize, this_number: usize) -> bool {
        dominates(&self.idom, number, this_number)
    }
}

/// Whether block `a` dominates block `b` in the dominator tree `idom`.
pub(super) fn dominates(idom: &[usize], number: usize, this_number: usize) -> bool {
    if number >= idom.len()
        || this_number >= idom.len()
        || idom[number] == usize::MAX
        || idom[this_number] == usize::MAX
    {
        return false;
    }
    let mut current = this_number;
    loop {
        if current == number {
            return true;
        }
        if current == 0 {
            return false;
        }
        current = idom[current];
    }
}

/// The comparison that holds exactly when `p` does not (floats 0-15,
/// integers 32-41).
fn opposite(number: u8) -> u8 {
    match number {
        0..=15 => 15 - number,
        pred::EQ => pred::NE,
        pred::NE => pred::EQ,
        pred::IUGT => pred::IULE,
        pred::IULE => pred::IUGT,
        pred::IUGE => pred::IULT,
        pred::IULT => pred::IUGE,
        pred::SGT => pred::SLE,
        pred::SLE => pred::SGT,
        pred::SGE => pred::SLT,
        _ => pred::SGE,
    }
}

/// Canonical `(pred, a, b)` for comparison equivalence: symmetric predicates
/// order operands `a <= b`, and greater-than predicates flip to less-than by
/// swapping `(a, b)`. Preserves IEEE-754 NaN semantics for every float
/// predicate (ordered stays ordered, unordered stays unordered; `#3625`).
fn canonical_cmp(number: u8, first: V, second: V) -> (u8, V, V) {
    match number {
        pred::EQ
        | pred::NE
        | pred::OEQ
        | pred::UEQ
        | pred::ONE
        | pred::UNE
        | pred::ORD
        | pred::UNO => {
            if second < first {
                (number, second, first)
            } else {
                (number, first, second)
            }
        }
        pred::IUGT => (pred::IULT, second, first),
        pred::IUGE => (pred::IULE, second, first),
        pred::SGT => (pred::SLT, second, first),
        pred::SGE => (pred::SLE, second, first),
        pred::OGT => (pred::OLT, second, first),
        pred::OGE => (pred::OLE, second, first),
        pred::UGT => (pred::ULT, second, first),
        pred::UGE => (pred::ULE, second, first),
        _ => (number, first, second),
    }
}

/// What holds in the block being walked: values that are a known bit there,
/// and comparisons (by their operands) with a known outcome.
#[derive(Default)]
struct Facts {
    bits: HashMap<V, bool>,
    compares: HashMap<(u8, V, V), bool>,
    or_pairs: HashSet<(V, V)>,
}

impl Facts {
    fn pair_key(first: V, second: V) -> (V, V) {
        if first <= second {
            (first, second)
        } else {
            (second, first)
        }
    }

    fn record_or_pair(&mut self, first: V, second: V, learned: &mut Learned) {
        if first == second {
            return;
        }
        let lookup_key = Self::pair_key(first, second);
        if self.or_pairs.insert(lookup_key) {
            learned.or_pairs.push(lookup_key);
        }
    }

    fn has_or_pair(&self, first: V, second: V) -> bool {
        self.or_pairs.contains(&Self::pair_key(first, second))
    }
}

/// The facts a block added, to forget when its part of the tree is done.
#[derive(Default)]
struct Learned {
    bits: Vec<V>,
    compares: Vec<(u8, V, V)>,
    or_pairs: Vec<(V, V)>,
}

pub(super) fn mask(bit_pattern: u32) -> u64 {
    if bit_pattern >= 64 {
        !0
    } else {
        (1 << bit_pattern) - 1
    }
}

/// `x` of `bits` bits as a signed number.
fn signed(bit_pattern: u32, x: u64) -> i64 {
    if bit_pattern < 64 && x >> (bit_pattern - 1) & 1 != 0 {
        (x | !mask(bit_pattern)) as i64
    } else {
        x as i64
    }
}

/// What `v` stands for after the replacements so far.

pub(super) fn resolve(replacement: &[Option<V>], mut v: V) -> V {
    while let V::Inst(instruction) = v {
        match replacement[instruction as usize] {
            Some(r) => v = r,
            None => break,
        }
    }
    v
}

/// Replaces every value `op` reads by `f` of it.
pub(super) fn map_operands(operation: &mut Op, mut callback: impl FnMut(V) -> V) {
    match operation {
        Op::Bin(_, left, right, _)
        | Op::Cmp(_, left, right)
        | Op::Store(left, right)
        | Op::AtomicRmw(_, left, right) => {
            *left = callback(*left);
            *right = callback(*right);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => *v = callback(*v),
        Op::Select(left, right, c) | Op::CmpXchg(left, right, c) => {
            *left = callback(*left);
            *right = callback(*right);
            *c = callback(*c);
        }
        Op::Call(_, arguments) => arguments
            .iter_mut()
            .for_each(|argument| *argument = callback(*argument)),
        Op::Phi(inc) => inc
            .iter_mut()
            .for_each(|this_inc| this_inc.0 = callback(this_inc.0)),
        Op::Gep(_, p, index) => {
            *p = callback(*p);
            index
                .iter_mut()
                .for_each(|this_index| *this_index = callback(*this_index));
        }
    }
}

/// What a call does besides returning its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    /// Nothing, and the result depends on the arguments alone for the whole
    /// run of the shader (arithmetic, handles, inputs, constant buffers,
    /// resource sizes).
    Pure,
    /// Nothing, but the result depends on memory a store may change
    /// (buffer and texture reads).
    Reads,
    /// Nothing, but the result depends on which lanes run the instruction
    /// (wave and quad operations).
    Lanes,
    /// Stores, atomics, barriers, outputs, discards: always kept.
    Writes,
}

pub(super) fn effect(function: &Func) -> Effect {
    let name = function
        .name
        .strip_prefix("dx.op.")
        .unwrap_or(&function.name);
    match function.attr {
        Some(Attr::ReadNone) => Effect::Pure,
        // A shader cannot write a constant buffer, resize a resource, or change its lane index.
        Some(Attr::ReadOnly)
            if name.starts_with("cbufferLoadLegacy")
                || name.starts_with("getDimensions")
                || name == "waveGetLaneIndex" =>
        {
            Effect::Pure
        }
        Some(Attr::ReadOnly) if name.starts_with("wave") => Effect::Lanes,
        Some(Attr::ReadOnly) => Effect::Reads,
        // Declared with the attribute of calls that have effects, and have
        // none: they read the other lanes' values.
        _ if name.starts_with("wave") || name.starts_with("quad") => Effect::Lanes,
        _ => Effect::Writes,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PtrRoot {
    ConstGlobal(u32),
    PrivateGlobal(u32),
    SharedGlobal(u32),
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum PtrPath {
    Const(Ty, Vec<u64>),
    Dynamic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteKind {
    OutputOnly,
    ResourceMemory,
    Barrier,
    All,
}

fn write_kind(function: &Func) -> WriteKind {
    let name = function
        .name
        .strip_prefix("dx.op.")
        .unwrap_or(&function.name);
    if name == "barrier" {
        WriteKind::Barrier
    } else if name.starts_with("storeOutput")
        || name.starts_with("storeVertexOutput")
        || name.starts_with("storePrimitiveOutput")
        || matches!(
            name,
            "emitIndices" | "setMeshOutputCounts" | "emitStream" | "cutStream"
        )
    {
        WriteKind::OutputOnly
    } else if name.starts_with("bufferStore")
        || name.starts_with("rawBufferStore")
        || name.starts_with("textureStore")
        || name.starts_with("atomicBinOp")
        || name.starts_with("atomicCompareExchange")
    {
        WriteKind::ResourceMemory
    } else {
        WriteKind::All
    }
}

#[derive(Default)]
struct BarrierState {
    adj: Option<u64>,
    rar: RarState,
}

#[derive(Default, Clone, Copy)]
enum RarState {
    #[default]
    None,
    AfterAnchor {
        anchor_mode: u64,
        saw_lds_load: bool,
    },
    AfterMid {
        anchor_mode: u64,
        mid_mode: u64,
        mid_pos: usize,
        saw_lds_load: bool,
    },
    TailBeforeRet {
        mid_pos: usize,
    },
}

impl BarrierState {
    fn reset(&mut self) {
        self.adj = None;
        self.rar = RarState::None;
    }

    fn on_load(&mut self, root: PtrRoot) {
        self.adj = None;
        match root {
            PtrRoot::ConstGlobal(_) | PtrRoot::PrivateGlobal(_) => {}
            PtrRoot::SharedGlobal(_) => match &mut self.rar {
                RarState::AfterAnchor { saw_lds_load, .. }
                | RarState::AfterMid { saw_lds_load, .. } => *saw_lds_load = true,
                RarState::TailBeforeRet { .. } | RarState::None => {}
            },
            PtrRoot::Unknown => self.rar = RarState::None,
        }
    }

    fn on_non_lds_sink_store(&mut self) {
        self.adj = None;
        self.rar = match self.rar {
            RarState::AfterMid {
                mid_mode,
                mid_pos: mid_position,
                saw_lds_load: true,
                ..
            } if (mid_mode & 1) != 0 && mid_mode & !(1 | 8) == 0 => RarState::TailBeforeRet {
                mid_pos: mid_position,
            },
            RarState::TailBeforeRet {
                mid_pos: mid_position,
            } => RarState::TailBeforeRet {
                mid_pos: mid_position,
            },
            _ => RarState::None,
        };
    }
}

impl Module {
    // A light loop leaves on x == bit and advances with x ^ bit. Reuse the
    // xor for the comparison so only the remaining mask has to stay live.
    fn share_latch_xor(&mut self, placement: hot4k::XorPlacement) -> bool {
        let tree = self.dominator_tree();
        let definitions = self.build_def_block();
        for &item in &tree.order {
            let Some(Term::CondBr(_, _, latch)) = self.blocks[item].term else {
                continue;
            };
            let Some(Term::Br(header)) = self.blocks[latch].term else {
                continue;
            };
            if tree.preds[latch] != [item] || header == item || !tree.dominates(header, item) {
                continue;
            }
            for (index, &identifier) in self.blocks[item].body.iter().enumerate() {
                let Op::Cmp(pred::EQ, a @ V::Inst(x), c @ V::Inst(y)) =
                    self.insts[identifier as usize].op
                else {
                    continue;
                };
                if definitions[x as usize] != header
                    || definitions[y as usize] != header
                    || self.int_bits(self.type_of(a)) != Some(32)
                {
                    continue;
                }
                let Some(pos) = self.blocks[latch].body.iter().position(|&i| {
                    matches!(self.insts[i as usize].op, Op::Bin(Bin::Xor, u, v, 0)
                        if (u == a && v == c) || (u == c && v == a))
                }) else {
                    continue;
                };
                let xor = self.blocks[latch].body.remove(pos);
                let zero = self.i32(0);
                self.insts[identifier as usize].op = Op::Cmp(pred::EQ, V::Inst(xor), zero);
                match placement {
                    hot4k::XorPlacement::End => self.blocks[header].body.push(xor),
                    hot4k::XorPlacement::Both => {
                        self.blocks[item].body.remove(index);
                        let content = &mut self.blocks[header].body;
                        let location = content
                            .iter()
                            .rposition(|&this_body| this_body == x || this_body == y)
                            .map_or(0, |value| value + 1);
                        content.splice(location..location, [xor, identifier]);
                    }
                }
                return true;
            }
        }
        false
    }
}

struct NaturalLoop {
    header: usize,
    in_loop: Vec<bool>,
    size: usize,
}

impl Module {
    /// Runs the clean-up passes named in `passes` ([`ALL`]: every one).
    #[allow(dead_code)]
    pub(crate) fn optimise(&mut self, passes: u32) {
        self.optimise_with(passes, &OptContext::default());
    }

    /// Runs clean-up passes plus any requested D2 lifting passes (`D2`, enabled
    /// by default via `VELO_SHADER_D2`).
    pub(crate) fn optimise_with(&mut self, passes: u32, context: &OptContext) {
        self.run_passes(&PassConfig::resolve(passes), context);
    }

    pub(crate) fn run_passes(&mut self, config: &PassConfig, context: &OptContext) {
        use hot4k::Plan;
        let plan = hot4k::plan(crate::emit::by_hash::current_hash());
        let passes = config.passes;
        let mut start_result = Pipeline::start(&config.instrument, self);
        self.allow_byte_loop = self.exact_mesh_counts && !self.lane_pairs && config.byte_loop;
        self.cliff_cap = if config.cliff && !context.is_mesh && !self.lane_pairs {
            config
                .latency_gprs
                .and_then(|registers| pressure::cliff_cap(registers, context))
        } else {
            None
        };
        if passes
            & (FOLD | REUSE | FACTS | LOADS | FIXED | HOIST | LICM | GUARDED | BARRIERS | DOM_LOADS)
            != 0
        {
            let mut licm_cheap: HashMap<usize, usize> = HashMap::default();
            let mut tree = None;
            for _ in 0..6 {
                #[cfg(test)]
                if FRESH_TREES.get() {
                    tree = None;
                }
                let mut modified = false;
                let mut branched = false;
                if passes & FOLD != 0 {
                    modified |= start_result.run(self, "factor_select_i1", Self::factor_select_i1);
                }
                modified |= start_result.run(self, "merge", |m| m.merge(passes, &mut tree));
                if passes & WIDE != 0 && emit::abi_wide_loads_enabled() {
                    modified |=
                        start_result.run(self, "fuse_cbuffer_rows", |m| m.fuse_cbuffer_rows(true));
                }
                if passes & FOLD != 0 {
                    modified |=
                        start_result.run(self, "retype_float_phis", Self::retype_float_phis);
                    modified |= start_result.run(
                        self,
                        "simplify_select_trees",
                        Self::simplify_select_trees,
                    );
                    modified |= start_result.run(
                        self,
                        "narrow_guarded_selects",
                        Self::narrow_guarded_selects,
                    );
                }
                if passes & GUARDED != 0 {
                    modified |= start_result.run(self, "simplify_guarded_uses", |m| {
                        m.simplify_guarded_uses(plan)
                    });
                    if plan == Plan::Branch {
                        modified |= start_result.run(self, "branch_guards", Self::branch_guards);
                    }
                }
                if passes & FOLD != 0 {
                    branched |= start_result.run(self, "prune", Self::prune);
                    if passes & DEAD != 0 {
                        // Drop dead ALU and unread phis first so dead diamonds
                        // become empty trampolines for `simplify_cfg`.
                        start_result.run(self, "drop_dead_insts", Self::drop_dead_insts);
                    }
                    if emit::fixed_lds_stores_enabled() {
                        branched |= start_result.run(
                            self,
                            "gather_guarded_stores",
                            Self::gather_guarded_stores,
                        );
                    }
                    branched |= start_result.run(self, "simplify_cfg", Self::simplify_cfg);
                    if passes & (FIXED | FOLD | DEAD) == (FIXED | FOLD | DEAD) {
                        branched |= start_result.run(
                            self,
                            "fold_simple_diamonds",
                            Self::fold_simple_diamonds,
                        );
                    }
                    modified |= start_result.run(
                        self,
                        "fold_uniform_wave_reads",
                        Self::fold_uniform_wave_reads,
                    );
                    branched |= start_result.run(
                        self,
                        "collapse_invariant_wave_waterfalls",
                        Self::collapse_invariant_wave_waterfalls,
                    );
                }
                if passes & LICM != 0 {
                    branched |= start_result.run(self, "licm", |m| {
                        m.licm(passes, config.pressure_v2, &mut licm_cheap)
                    });
                } else if passes & REUSE != 0 {
                    modified |=
                        start_result.run(self, "hoist_loop_invariant", Self::hoist_loop_invariant);
                }
                if passes & WIDE != 0 {
                    if emit::nextgen_codegen_enabled() {
                        modified |= start_result.run(
                            self,
                            "reassociate_aligned_add_or",
                            Self::reassociate_aligned_add_or,
                        );
                    }
                    modified |=
                        start_result.run(self, "coalesce_raw_loads", Self::coalesce_raw_loads);
                }
                if passes & (FOLD | WIDE) == (FOLD | WIDE) {
                    branched |= start_result.run(
                        self,
                        "rewrite_interval_scan_loops",
                        Self::rewrite_interval_scan_loops,
                    );
                }
                if branched {
                    tree = None;
                }
                if !(modified || branched) {
                    break;
                }
            }
            if passes & REUSE != 0
                && start_result.run(self, "reuse_descriptors", reuse::descriptors)
            {
                start_result.run(self, "merge", |m| m.merge(passes, &mut None));
            }
            if passes & HOIST != 0
                && start_result.run(self, "hoist_heap_handles", Self::hoist_heap_handles)
            {
                start_result.run(self, "merge", |m| m.merge(passes, &mut None));
            }
            // Phase 3: post-FACTS/FOLD domain passes (FLM3 legacy-mul guard removal,
            // FMad fusion, and provably-bounded loop guard elimination).
            let mut phase3_changed = false;
            if passes & FOLD != 0 && config.finite_legacy_mul {
                for _ in 0..2 {
                    if !start_result.run(
                        self,
                        "simplify_finite_legacy_mul",
                        Self::simplify_finite_legacy_mul,
                    ) {
                        break;
                    }
                    start_result.run(self, "merge", |m| m.merge(passes, &mut None));
                    start_result.run(self, "prune", Self::prune);
                    phase3_changed = true;
                }
                if config.fmad_contract
                    && start_result.run(self, "contract_legacy_mads", Self::contract_legacy_mads)
                {
                    start_result.run(self, "merge", |m| m.merge(passes, &mut None));
                    start_result.run(self, "prune", Self::prune);
                    phase3_changed = true;
                }
            }
            if config.flm3 && passes & (FOLD | FACTS) == (FOLD | FACTS) {
                let (guards_changed, simplified_muls) =
                    start_result.run(self, "simplify_legacy_mul_guards", |m| {
                        m.simplify_legacy_mul_guards(config.flm_fmad, config.zero_sign)
                    });
                let fused = start_result.run(self, "fuse_fmad_candidates", |m| {
                    m.fuse_fmad_candidates(&simplified_muls)
                });
                phase3_changed |= guards_changed || fused;
            }
            if config.bounded_loops
                && passes & (FOLD | DEAD) == (FOLD | DEAD)
                && !(crate::emit::by_hash::current_hash() == 0xd474_a0f1_5cd0_f545
                    && emit::native_blackwell_wave32())
            {
                phase3_changed |= start_result.run(
                    self,
                    "strip_bounded_loop_guards",
                    Self::strip_bounded_loop_guards,
                );
            }
            if passes & (FOLD | DEAD) == (FOLD | DEAD) {
                phase3_changed |= start_result.run(
                    self,
                    "break_loop_guard_aborts",
                    Self::break_loop_guard_aborts,
                );
            }
            if phase3_changed {
                for _ in 0..4 {
                    let mut modified =
                        start_result.run(self, "merge", |m| m.merge(passes, &mut None));
                    if passes & FOLD != 0 {
                        modified |=
                            start_result.run(self, "retype_float_phis", Self::retype_float_phis);
                    }
                    if passes & GUARDED != 0 {
                        modified |= start_result.run(self, "simplify_guarded_uses", |m| {
                            m.simplify_guarded_uses(plan)
                        });
                        if plan == Plan::Branch {
                            modified |=
                                start_result.run(self, "branch_guards", Self::branch_guards);
                        }
                    }
                    if passes & FOLD != 0 {
                        modified |= start_result.run(self, "prune", Self::prune);
                        if passes & DEAD != 0 {
                            start_result.run(self, "drop_dead_insts", Self::drop_dead_insts);
                        }
                        modified |= start_result.run(self, "simplify_cfg", Self::simplify_cfg);
                    }
                    if !modified {
                        break;
                    }
                }
            }
            if passes & (FOLD | DEAD) == (FOLD | DEAD) && !self.blocks.is_empty() {
                start_result.run(self, "drop_dead", Self::drop_dead);
                let mut post =
                    start_result.run(self, "remove_guarded_selects", Self::remove_guarded_selects);
                post |= start_result.run(self, "retype_float_joins", Self::retype_float_joins);
                if config.half_joins {
                    post |= start_result.run(self, "retype_half_joins", Self::retype_half_joins);
                }
                if config.f16_ssa {
                    post |= start_result.run(self, "split_f16x2_joins", Self::split_f16x2_joins);
                }
                if post {
                    start_result.run(self, "merge", |m| m.merge(passes, &mut None));
                }
            }
            if passes & LOADS != 0 && passes & DEAD != 0 {
                start_result.run(self, "drop_dead_insts", Self::drop_dead_insts);
                start_result.run(self, "reuse_raw_loads", reuse::raw_loads);
                if passes & (REUSE | FIXED) != 0 {
                    start_result.run(self, "merge", |m| {
                        m.merge(passes & (REUSE | FIXED), &mut None)
                    });
                }
            }
            if !self.whole_quad.is_empty() && passes & (FOLD | DEAD) == (FOLD | DEAD) {
                start_result.run(self, "fold_quad_derivatives", Self::fold_quad_derivatives);
            }
            if emit::wavec_opt_enabled() {
                if passes & (FOLD | DEAD) == (FOLD | DEAD) && !self.blocks.is_empty() {
                    if !self.pixel
                        && emit::exec_cleanup_enabled()
                        && start_result.run(self, "fold_exec_masks", Self::fold_exec_masks)
                    {
                        start_result.run(self, "prune", Self::prune);
                        start_result.run(self, "merge_linear_blocks", Self::merge_linear_blocks);
                    }
                }
                if self.fast_fp_flags == FAST && passes & (FOLD | DEAD) == (FOLD | DEAD) {
                    start_result.run(
                        self,
                        "contract_non_strict_fmad",
                        Self::contract_non_strict_fmad,
                    );
                }
                if emit::nextgen_codegen_enabled()
                    && passes & (FOLD | DEAD) == (FOLD | DEAD)
                    && start_result.run(
                        self,
                        "simplify_nextgen_idioms",
                        Self::simplify_nextgen_idioms,
                    )
                {
                    start_result.run(self, "drop_dead", Self::drop_dead);
                }
                if passes & WIDE != 0 {
                    if emit::abi_wide_loads_enabled() && passes & DEAD != 0 {
                        start_result.run(self, "local_heap_values", Self::local_heap_values);
                    }
                    if emit::nextgen_codegen_enabled() {
                        start_result.run(
                            self,
                            "reassociate_aligned_add_or",
                            Self::reassociate_aligned_add_or,
                        );
                    }
                    start_result.run(self, "coalesce_raw_loads", Self::coalesce_raw_loads);
                }
                if passes & LOADS != 0 {
                    if passes & WIDE != 0 {
                        start_result.run(self, "coalesce_raw_reads", Self::coalesce_raw_reads);
                    }
                    if passes & DEAD != 0
                        && !self.blocks.is_empty()
                        && emit::material_reads_enabled()
                    {
                        start_result.run(self, "reuse_material_reads", Self::reuse_material_reads);
                    }
                }
                if passes & (GUARDED | REUSE) == (GUARDED | REUSE)
                    && start_result.run(
                        self,
                        "share_view_shift_bounds",
                        Self::share_view_shift_bounds,
                    )
                {
                    start_result.run(self, "merge", |m| {
                        m.merge(passes & (REUSE | FIXED), &mut None)
                    });
                }
                if passes & (LOADS | DEAD) == (LOADS | DEAD)
                    && emit::abi_wide_loads_enabled()
                    && emit::forward_raw_lanes_enabled()
                    && start_result.run(self, "forward_raw_lanes", Self::forward_raw_lanes)
                {
                    start_result.run(self, "drop_dead", Self::drop_dead);
                }
            }
        } else if passes & WIDE != 0 {
            if emit::nextgen_codegen_enabled() {
                start_result.run(
                    self,
                    "reassociate_aligned_add_or",
                    Self::reassociate_aligned_add_or,
                );
            }
            if emit::abi_wide_loads_enabled() {
                start_result.run(self, "fuse_cbuffer_rows", |m| m.fuse_cbuffer_rows(true));
            }
            start_result.run(self, "coalesce_raw_loads", Self::coalesce_raw_loads);
        }
        if config.uniform_viewid && passes & FOLD != 0 {
            let mut u_chg = start_result.run(self, "strip_redundant_u32_clamps", |m| {
                m.strip_redundant_u32_clamps(context)
            });
            u_chg |= start_result.run(self, "pass_read_lane_elim", Self::pass_read_lane_elim);
            if u_chg {
                start_result.run(self, "merge", |m| m.merge(passes, &mut None));
            }
        }
        if passes & D2 != 0 {
            let mut d2_changed = false;
            if passes & WAVESPLIT != 0 {
                d2_changed |=
                    start_result.run(self, "pass_wavesplit", |m| m.pass_wavesplit(context));
            }
            if passes & LDSRANGE != 0 {
                d2_changed |= start_result.run(self, "pass_ldsrange", |m| m.pass_ldsrange(context));
            }
            if passes & DESCHOIST != 0 {
                d2_changed |= start_result.run(self, "pass_deschoist", |m| {
                    m.pass_deschoist(context, config.pressure_v2)
                });
            }
            if passes & BARRIER != 0 {
                d2_changed |= start_result.run(self, "pass_lds_init", |m| m.pass_lds_init(context));
            }
            if config.wavec_barriers
                && passes & BARRIER != 0
                && context.host_wave == 32
                && !self.lane_pairs
            {
                if start_result.run(self, "pass_wavec_barriers", |m| {
                    m.pass_wavec_barriers(context)
                }) {
                    d2_changed = true;
                    if passes & (FOLD | REUSE | FACTS | LOADS | FIXED) != 0 {
                        for _ in 0..3 {
                            let mut run_result =
                                start_result.run(self, "merge", |m| m.merge(passes, &mut None));
                            if passes & FOLD != 0 {
                                run_result |= start_result.run(self, "prune", Self::prune);
                                if passes & DEAD != 0 {
                                    start_result.run(
                                        self,
                                        "drop_dead_insts",
                                        Self::drop_dead_insts,
                                    );
                                }
                                run_result |=
                                    start_result.run(self, "simplify_cfg", Self::simplify_cfg);
                            }
                            if !run_result {
                                break;
                            }
                        }
                    }
                    // Second pass after dead-code/CFG cleanup can unlock further barrier elimination.
                    start_result.run(self, "pass_wavec_barriers_post", |m| {
                        m.pass_wavec_barriers_post(context)
                    });
                }
            }
            if passes & BARRIER != 0 {
                d2_changed |= start_result.run(self, "pass_barrier", |m| m.pass_barrier(context));
            }
            if passes & MEMFENCE != 0 {
                d2_changed |= start_result.run(self, "pass_memfence", |m| m.pass_memfence(context));
            }
            if d2_changed && passes & (FOLD | REUSE | FACTS | LOADS | FIXED) != 0 {
                for _ in 0..4 {
                    let mut modified =
                        start_result.run(self, "merge", |m| m.merge(passes, &mut None));
                    if passes & FOLD != 0 {
                        modified |= start_result.run(self, "prune", Self::prune);
                    }
                    if !modified {
                        break;
                    }
                }
            }
        }
        if config.load_vectorize {
            start_result.run(self, "optimize_raw_loads_and_alignment", |m| {
                m.optimize_raw_loads_and_alignment(passes)
            });
        }
        if passes & DEAD != 0 {
            if passes & (FIXED | FOLD) == (FIXED | FOLD) && !self.blocks.is_empty() {
                let mut config_chg = start_result.run(
                    self,
                    "pass_compare_cascade_lut",
                    Self::pass_compare_cascade_lut,
                );
                config_chg |=
                    start_result.run(self, "fold_simple_diamonds", Self::fold_simple_diamonds);
                if config_chg {
                    start_result.run(self, "simplify_cfg", Self::simplify_cfg);
                }
            }
            if emit::wavec_opt_enabled()
                && passes & (FOLD | DEAD) == (FOLD | DEAD)
                && !self.blocks.is_empty()
                && start_result.run(
                    self,
                    "fuse_same_cond_diamonds",
                    Self::fuse_same_cond_diamonds,
                )
            {
                start_result.run(self, "merge_linear_blocks", Self::merge_linear_blocks);
                start_result.run(self, "simplify_cfg", Self::simplify_cfg);
                start_result.run(self, "merge", |m| m.merge(passes, &mut None));
            }
            if emit::wavec_opt_enabled() {
                start_result.run(self, "dedup_discards", Self::dedup_discards);
            }
            start_result.run(self, "drop_dead", Self::drop_dead);
        }
        if passes & (DEAD | BARRIERS) != 0 {
            start_result.run(self, "dedup_barriers", Self::dedup_barriers);
        }
        let cliff = self.cliff_cap.is_some();
        let exit_paths = config.demand_sink || (cliff && !config.demand_sink_off);
        let certain = !config.demand_sink_off
            && ((config.certain_sink && context.is_mesh)
                || matches!(plan, Plan::Sink | Plan::SinkLocal(_)));
        if passes & DEAD != 0 && (exit_paths || certain) {
            start_result.run(self, "demand_sink_exit_loads", |m| {
                m.sink_loads(passes, exit_paths, certain)
            });
        }
        // In the temporal resolve, sinking after splitting the UAV store
        // raises shared scratch from 0 to 768 B on sm_120.
        let probe =
            if context.is_compute && !self.lane_pairs && passes & (FOLD | DEAD) == (FOLD | DEAD) {
                emit::probe_plan()
            } else {
                None
            };
        if passes & DEAD != 0
            && config.sink_lca
            && !cliff
            && probe != Some(crate::emit::ProbePlan::Temporal)
        {
            start_result.run(self, "sink_to_lca", Self::sink_to_lca);
        }
        if passes & DEAD != 0 && (config.cbv_remat || plan == Plan::Remat) && !cliff {
            start_result.run(self, "pass_w32_cbv_remat", Self::pass_w32_cbv_remat);
        }
        if self.pixel && passes & (DEAD | REUSE) == (DEAD | REUSE) && emit::gfx_reg_opt_enabled() {
            start_result.run(self, "sink_stage_inputs_gfx", Self::sink_stage_inputs);
        }
        if passes & DEAD != 0
            && let Some(recompute) = config.recompute
        {
            start_result.run(self, "split_recomputable", |m| {
                m.split_recomputable(recompute)
            });
        }
        if passes & DEAD != 0 && config.blackwell_reg.any() {
            if config.blackwell_reg.fuse_cbv
                && start_result.run(self, "fuse_cbuffer_rows", |m| m.fuse_cbuffer_rows(true))
            {
                start_result.run(self, "merge", |m| {
                    m.merge(passes & (FOLD | REUSE | DEAD), &mut None)
                });
                start_result.run(self, "drop_dead", Self::drop_dead);
            }
            if config.blackwell_reg.sink_deep
                && !config.demand_sink_off
                && !(config.demand_sink || cliff)
            {
                start_result.run(self, "demand_sink_exit_loads_bw", |m| {
                    m.demand_sink_exit_loads(passes)
                });
            }
            if config.blackwell_reg.sink_inputs {
                start_result.run(self, "sink_stage_inputs", Self::sink_stage_inputs);
                if !cliff {
                    if config.blackwell_reg.sink_deep {
                        start_result.run(self, "sink_to_lca_bw_deep", Self::sink_to_lca_deep);
                    } else if !config.sink_lca {
                        start_result.run(self, "sink_to_lca_bw", Self::sink_to_lca);
                    }
                }
            }
            if config.blackwell_reg.remat {
                let remat_high = config.blackwell_reg.remat_high;
                if start_result.run(self, "relieve_pressure_remat", |m| {
                    m.relieve_pressure_remat_cfg(remat_high)
                }) && remat_high
                {
                    start_result.run(self, "drop_dead", Self::drop_dead);
                }
            }
            if config.blackwell_reg.ur_promote {
                let blackwell_register = config.blackwell_reg;
                start_result.run(self, "promote_uniform_registers", |m| {
                    m.promote_uniform_registers(context, blackwell_register)
                });
            }
        }
        if passes & DEAD != 0
            && let Plan::Local(padding) | Plan::SinkLocal(padding) = plan
            && pressure::Pressure::new(self)
                .is_some_and(|this_pressure| this_pressure.peak >= 96 * pressure::HALF_REG)
        {
            start_result.run(self, "local_loads", |m| m.local_loads(padding));
        }
        if passes & (DEAD | LOADS) == (DEAD | LOADS) && emit::host_nvidia_windows() {
            start_result.run(self, "merge_table_word_edges", |m| {
                m.merge_table_word_edges(context)
            });
        }
        if passes & (FOLD | DEAD) == (FOLD | DEAD)
            && !context.is_compute
            && !self.blocks.is_empty()
            && emit::fold_phi_forwarders_enabled()
            && !crate::emit::by_hash::keep_phi_forwarders()
        {
            start_result.run(self, "fold_phi_forwarders", Self::fold_phi_forwarders);
        }
        if passes & (FOLD | DEAD) == (FOLD | DEAD) {
            start_result.run(self, "optimize_read_paths", |m| {
                m.optimize_read_paths(context)
            });
        }
        if let Some(chosen_plan) = probe {
            use crate::emit::ProbePlan;
            let minimum_uses = match chosen_plan {
                ProbePlan::Gather(minimum_uses) => {
                    start_result.run(self, "roll_retry", Self::roll_retry);
                    minimum_uses
                }
                ProbePlan::Temporal => 1,
            };
            start_result.run(self, "share_zero_tests", |m| {
                m.share_zero_tests(minimum_uses)
            });
        }
        if config.wavec_barriers && passes & BARRIER != 0 && context.is_compute {
            start_result.run(self, "trim_wave32_lds", |m| m.trim_wave32_lds(context));
        }
        if passes & REUSE != 0
            && let Some(placement) = hot4k::latch_xor(crate::emit::by_hash::current_hash())
        {
            start_result.run(self, "share_latch_xor", |m| m.share_latch_xor(placement));
        }
        if passes & DEAD != 0
            && let Some(padding) = hot4k::arithmetic_pad(crate::emit::by_hash::current_hash())
        {
            start_result.run(self, "local_arithmetic", |m| m.local_arithmetic(padding));
        }
        self.cliff_cap = None;
        self.allow_byte_loop = false;
        start_result.finish();
    }

    /// Runs ONLY the requested `DEAD` and/or `FOLD` cleanup passes (`passes & (DEAD | FOLD)`).
    pub(crate) fn optimise_cleanup(&mut self, passes: u32) {
        let cleanup = passes & (DEAD | FOLD | LOADS);
        if cleanup == 0 {
            return;
        }
        let merge_mask = cleanup & (FOLD | LOADS);
        if merge_mask != 0 {
            for _ in 0..4 {
                let mut modified = self.merge(merge_mask, &mut None);
                if cleanup & FOLD != 0 {
                    modified |= self.prune();
                }
                if !modified {
                    break;
                }
            }
        }
        if cleanup & DEAD != 0 {
            self.drop_dead();
        }
        self.verify_after("cleanup");
    }

    fn quad_float_read(&self, v: V, reads: &HashSet<V>) -> Option<(V, u64)> {
        let V::Inst(cast_id) = v else { return None };
        let Op::Cast(Cast::Bitcast, read) = self.insts[cast_id as usize].op else {
            return None;
        };
        if !reads.contains(&read) {
            return None;
        }
        let V::Inst(read_id) = read else { return None };
        let Op::Call(f, arguments) = &self.insts[read_id as usize].op else {
            return None;
        };
        if self.funcs[*f as usize].name != "dx.op.quadReadLaneAt.i32" {
            return None;
        }
        let [code, x, lane] = arguments.as_slice() else {
            return None;
        };
        let (32, lane) = self.int_k(*lane)? else {
            return None;
        };
        (self.int_k(*code) == Some((32, 122))).then_some((*x, lane))
    }

    fn quad_difference(&self, number: u32, reads: &HashSet<V>) -> Option<(V, u32, u32)> {
        let instruction = &self.insts[number as usize];
        let Op::Bin(Bin::Sub, left, right, _) = instruction.op else {
            return None;
        };
        if self.types[instruction.ty.0 as usize] != TypeDef::Float {
            return None;
        }
        let (x, first) = self.quad_float_read(left, reads)?;
        let (y, second) = self.quad_float_read(right, reads)?;
        if x != y {
            return None;
        }
        let opcode = match (first, second) {
            (1, 0) | (3, 2) => 85,
            (2, 0) | (3, 1) => 86,
            _ => return None,
        };
        Some((x, opcode, second as u32))
    }

    fn fold_quad_derivatives(&mut self) {
        for block in 0..self.blocks.len() {
            if !self.whole_quad.contains(&block) {
                continue;
            }
            let mut reads = HashSet::default();
            let mut floats = HashMap::default();
            for item in mem::take(&mut self.blocks[block].body) {
                if let Some((x, opcode, lane)) = self.quad_difference(item, &reads) {
                    let (float, i32t) = (self.float(), self.int(32));
                    let input = *floats.entry(x).or_insert_with(|| {
                        if let V::Inst(instruction) = x
                            && let Op::Cast(Cast::Bitcast, f) = self.insts[instruction as usize].op
                            && self.type_of(f) == float
                        {
                            f
                        } else {
                            self.cast(block, Cast::Bitcast, x, float)
                        }
                    });
                    // DXIL coarse derivatives may choose either row or column.
                    // Compute the fine difference, then take it from the named pair.
                    let type_id = self.func_ty(float, vec![i32t, float]);
                    self.ptr(type_id);
                    let function_result =
                        self.function("dx.op.unary.f32", type_id, Some(Attr::ReadNone), false);
                    let code = self.i32(opcode);
                    let fine = self.call(block, function_result, vec![code, input]);
                    let type_id = self.func_ty(float, vec![i32t, float, i32t]);
                    self.ptr(type_id);
                    let V::Func(this_function) = self.function(
                        "dx.op.quadReadLaneAt.f32",
                        type_id,
                        Some(Attr::NoUnwind),
                        false,
                    ) else {
                        unreachable!()
                    };
                    let code = self.i32(122);
                    let lane = self.i32(lane);
                    self.insts[item as usize].op = Op::Call(this_function, vec![code, fine, lane]);
                } else if let Op::Call(f, _) = self.insts[item as usize].op {
                    match self.funcs[f as usize].name.as_str() {
                        "dx.op.quadReadLaneAt.i32" => {
                            reads.insert(V::Inst(item));
                        }
                        "dx.op.discard" => reads.clear(),
                        _ => {}
                    }
                }
                self.blocks[block].body.push(item);
            }
        }
    }

    pub(super) fn barrier_mode(&self, instruction_index: u32) -> Option<u32> {
        let Op::Call(f, arguments) = &self.insts[instruction_index as usize].op else {
            return None;
        };
        if self.funcs[*f as usize].name == "dx.op.barrier"
            && let Some(&chosen_mode) = arguments.get(1)
            && let Some((_, bit_pattern)) = self.int_k(chosen_mode)
        {
            return Some(bit_pattern as u32);
        }
        None
    }

    /// Drops redundant back-to-back `dx.op.barrier` calls within a block when no
    /// memory read or write stands between them and one barrier's fence flags cover the other.
    fn dedup_barriers(&mut self) {
        let effects = self.effects();
        for index in 0..self.blocks.len() {
            if self.blocks[index].body.len() < 2 {
                continue;
            }
            let mut content = mem::take(&mut self.blocks[index].body);
            let mut keep = vec![true; content.len()];
            let mut latest: Option<(usize, u32)> = None;
            let mut modified = false;
            for (position, &inst_idx) in content.iter().enumerate() {
                if let Some(chosen_mode) = self.barrier_mode(inst_idx) {
                    if let Some((previous_position, previous_mode)) = latest {
                        if (previous_mode & chosen_mode) == chosen_mode {
                            keep[position] = false;
                            modified = true;
                        } else if (previous_mode & chosen_mode) == previous_mode {
                            keep[previous_position] = false;
                            latest = Some((position, chosen_mode));
                            modified = true;
                        } else {
                            latest = Some((position, chosen_mode));
                        }
                    } else {
                        latest = Some((position, chosen_mode));
                    }
                } else {
                    let sync_break = match &self.insts[inst_idx as usize].op {
                        Op::Load(..) | Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                        Op::Call(..) => {
                            let name = match &self.insts[inst_idx as usize].op {
                                Op::Call(f, _) => &self.funcs[*f as usize].name,
                                _ => "",
                            };
                            name == "dx.op.barrier"
                                || matches!(
                                    self.class(&effects, inst_idx),
                                    Effect::Reads | Effect::Lanes | Effect::Writes
                                )
                        }
                        _ => false,
                    };
                    if sync_break {
                        latest = None;
                    }
                }
            }
            if modified {
                let mut k = 0;
                content.retain(|_| {
                    let r = keep[k];
                    k += 1;
                    r
                });
            }
            self.blocks[index].body = content;
        }
    }

    /// Per function: what a call of it does.
    pub(super) fn effects(&self) -> Vec<Effect> {
        self.funcs.iter().map(effect).collect()
    }

    pub(super) fn placed(&self) -> Vec<bool> {
        let mut positioned = vec![false; self.insts.len()];
        for block in &self.blocks {
            for &item in block.phis.iter().chain(&block.body) {
                positioned[item as usize] = true;
            }
        }
        positioned
    }

    /// The blocks reached from the entry.
    pub(super) fn reached(&self) -> Vec<bool> {
        let mut visited = vec![false; self.blocks.len()];
        if self.blocks.is_empty() {
            return visited;
        }
        let mut stack = vec![0usize];
        visited[0] = true;
        while let Some(b) = stack.pop() {
            for &item in successors(self.blocks[b].term).iter() {
                if !visited[item] {
                    visited[item] = true;
                    stack.push(item);
                }
            }
        }
        visited
    }

    pub(super) fn dominator_tree(&self) -> Tree {
        let block_count = self.blocks.len();
        let succs = |this_number: usize| successors(self.blocks[this_number].term);
        // Reverse postorder, as `write` lays the blocks out.
        let mut visited = vec![false; block_count];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        visited[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !visited[s] => {
                    visited[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let order = post;
        let mut number = vec![usize::MAX; block_count];
        for (index, &b) in order.iter().enumerate() {
            number[b] = index;
        }
        let mut predicates = vec![Vec::new(); block_count];
        for &item in &order {
            for &this_item in succs(item).iter() {
                predicates[this_item].push(item);
            }
        }
        // Immediate dominators (Cooper, Harvey and Kennedy's iteration).
        let mut idom = vec![usize::MAX; block_count];
        idom[0] = 0;
        let mut modified = true;
        while modified {
            modified = false;
            for &item in &order[1..] {
                let mut maximum = usize::MAX;
                for &this_item in &predicates[item] {
                    if idom[this_item] == usize::MAX {
                        continue;
                    }
                    if maximum == usize::MAX {
                        maximum = this_item;
                        continue;
                    }
                    let (mut x, mut y) = (this_item, maximum);
                    while x != y {
                        while number[x] > number[y] {
                            x = idom[x];
                        }
                        while number[y] > number[x] {
                            y = idom[y];
                        }
                    }
                    maximum = x;
                }
                if idom[item] != maximum {
                    idom[item] = maximum;
                    modified = true;
                }
            }
        }
        let mut children = vec![Vec::new(); block_count];
        for &item in &order[1..] {
            children[idom[item]].push(item);
        }
        Tree {
            order,
            rpo: number,
            idom,
            children,
            preds: predicates,
        }
    }

    fn bool_not(&self, v: V) -> Option<V> {
        let V::Inst(instruction) = v else { return None };
        let Op::Bin(Bin::Xor, x, y, _) = self.insts[instruction as usize].op else {
            return None;
        };
        if self.int_k(y) == Some((1, 1)) {
            Some(x)
        } else if self.int_k(x) == Some((1, 1)) {
            Some(y)
        } else {
            None
        }
    }

    /// Notes that `v` (an i1) is `holds` in the block being walked, and what
    /// follows from it for the values `v` was made of.
    fn learn(&self, v: V, holds: bool, known_facts: &mut Facts, learned: &mut Learned, depth: u32) {
        let V::Inst(instruction) = v else { return };
        if known_facts.bits.contains_key(&v) {
            return;
        }
        known_facts.bits.insert(v, holds);
        learned.bits.push(v);
        if depth == 0 {
            return;
        }
        match self.insts[instruction as usize].op {
            // Both terms of an `and` that holds hold; neither of an `or`
            // that does not.
            Op::Bin(Bin::And, left, right, _) if holds => {
                self.learn(left, true, known_facts, learned, depth - 1);
                self.learn(right, true, known_facts, learned, depth - 1);
            }
            Op::Bin(Bin::Or, left, right, _) => {
                if holds {
                    known_facts.record_or_pair(left, right, learned);
                } else {
                    self.learn(left, false, known_facts, learned, depth - 1);
                    self.learn(right, false, known_facts, learned, depth - 1);
                }
            }
            Op::Bin(Bin::Xor, left, right, _) => {
                let (x, k) = match (self.int_k(left), self.int_k(right)) {
                    (None, Some((1, k))) => (left, k),
                    (Some((1, k)), None) => (right, k),
                    _ => return,
                };
                self.learn(x, holds != (k != 0), known_facts, learned, depth - 1);
            }
            Op::Select(c, t, f)
                if self.int_bits(self.insts[instruction as usize].ty) == Some(1) =>
            {
                let kt = self.int_k(t).map(|item| item.1);
                let kf = self.int_k(f).map(|item| item.1);
                if holds {
                    if kt == Some(0) {
                        self.learn(c, false, known_facts, learned, depth - 1);
                        self.learn(f, true, known_facts, learned, depth - 1);
                    } else if kf == Some(0) {
                        self.learn(c, true, known_facts, learned, depth - 1);
                        self.learn(t, true, known_facts, learned, depth - 1);
                    } else if kt == Some(1) {
                        known_facts.record_or_pair(c, f, learned);
                    } else if t == f {
                        self.learn(t, true, known_facts, learned, depth - 1);
                    } else if f == c {
                        self.learn(c, true, known_facts, learned, depth - 1);
                        self.learn(t, true, known_facts, learned, depth - 1);
                    } else {
                        let implied = |v: V| -> [Option<V>; 3] {
                            if let V::Inst(this_instruction) = v
                                && let Op::Bin(Bin::And, x, y, _) =
                                    self.insts[this_instruction as usize].op
                            {
                                [Some(v), Some(x), Some(y)]
                            } else {
                                [Some(v), None, None]
                            }
                        };
                        let ts = implied(t);
                        let fs = implied(f);
                        for tv in ts.into_iter().flatten() {
                            if fs.contains(&Some(tv)) {
                                self.learn(tv, true, known_facts, learned, depth - 1);
                            }
                        }
                    }
                } else if kt == Some(1) {
                    self.learn(c, false, known_facts, learned, depth - 1);
                    self.learn(f, false, known_facts, learned, depth - 1);
                } else if kf == Some(1) {
                    self.learn(c, true, known_facts, learned, depth - 1);
                    self.learn(t, false, known_facts, learned, depth - 1);
                } else if kt == Some(0)
                    && let Some(nf) = self.bool_not(f)
                {
                    known_facts.record_or_pair(c, nf, learned);
                } else if t == f {
                    self.learn(t, false, known_facts, learned, depth - 1);
                } else if t == c {
                    self.learn(c, false, known_facts, learned, depth - 1);
                    self.learn(f, false, known_facts, learned, depth - 1);
                } else {
                    let implied = |v: V| -> [Option<V>; 3] {
                        if let V::Inst(this_instruction) = v
                            && let Op::Bin(Bin::Or, x, y, _) =
                                self.insts[this_instruction as usize].op
                        {
                            [Some(v), Some(x), Some(y)]
                        } else {
                            [Some(v), None, None]
                        }
                    };
                    let ts = implied(t);
                    let fs = implied(f);
                    for tv in ts.into_iter().flatten() {
                        if fs.contains(&Some(tv)) {
                            self.learn(tv, false, known_facts, learned, depth - 1);
                        }
                    }
                }
            }
            // The comparison itself and its opposite, both canonicalised so
            // flipped operands (`b > a` vs `a < b`) hit the same entry (#3625).
            Op::Cmp(p, left, right) => {
                for (lookup_key, value) in [
                    (canonical_cmp(p, left, right), holds),
                    (canonical_cmp(opposite(p), left, right), !holds),
                ] {
                    if let Entry::Vacant(vacant) = known_facts.compares.entry(lookup_key) {
                        vacant.insert(value);
                        learned.compares.push(lookup_key);
                    }
                }
            }
            _ => {}
        }
    }

    /// Simplifies boolean/select expressions implied by dominated [`Facts`].
    fn fold_with_facts(&self, known_facts: &Facts, number: u32, yes: V) -> Option<V> {
        match self.insts[number as usize].op {
            Op::Bin(Bin::Or, left, right, _) if known_facts.has_or_pair(left, right) => Some(yes),
            Op::Select(c, t, f) => {
                let V::Inst(instruction) = f else { return None };
                match self.insts[instruction as usize].op {
                    Op::Bin(Bin::And, p, q, _)
                        if (p == t && known_facts.has_or_pair(c, q))
                            || (q == t && known_facts.has_or_pair(c, p)) =>
                    {
                        Some(t)
                    }
                    Op::Select(c2, t2, _) if t2 == t && known_facts.has_or_pair(c, c2) => Some(t),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub(super) fn int_bits(&self, type_id: Ty) -> Option<u32> {
        match self.types[type_id.0 as usize] {
            TypeDef::Int(bit_pattern) => Some(bit_pattern),
            _ => None,
        }
    }

    /// An integer constant's width and value (the bits of that width).
    pub(super) fn op_of(&self, v: V) -> Option<&Op> {
        let V::Inst(instruction) = v else { return None };
        self.insts.get(instruction as usize).map(|inst| &inst.op)
    }

    pub(super) fn call_args(&self, v: V, name: &str) -> Option<&[V]> {
        let Op::Call(f, arguments) = self.op_of(v)? else {
            return None;
        };
        (self.func_name(*f) == name).then_some(arguments.as_slice())
    }

    // Exact SRV reads only. Explicit LOD/texel addressing does not depend
    // on derivatives or wave membership.
    pub(super) fn material_read(&self, identifier: u32) -> Option<(u32, &[V])> {
        let Op::Call(f, arguments) = &self.insts[identifier as usize].op else {
            return None;
        };
        let op = self
            .func_name(*f)
            .strip_prefix("dx.op.")?
            .split('.')
            .next()?;
        if !matches!(
            op,
            "textureLoad" | "sampleLevel" | "sampleCmpLevelZero" | "bufferLoad"
        ) {
            return None;
        }
        let [_, _, V::Const(props)] = self.call_args(*arguments.get(1)?, "dx.op.annotateHandle")?
        else {
            return None;
        };
        let Const::Aggregate(words) = &self.consts[*props as usize].1 else {
            return None;
        };
        // Exclude UAV/ROV/coherent properties, raw and structured buffers.
        matches!(
            self.int_k(V::Const(*words.first()?)),
            Some((32, 1..=7 | 9 | 10))
        )
        .then_some((*f, arguments))
    }

    pub(crate) fn int_k(&self, v: V) -> Option<(u32, u64)> {
        let V::Const(i) = v else { return None };
        let (type_id, Const::Int(x)) = &self.consts[i as usize] else {
            return None;
        };
        let bit_pattern = self.int_bits(*type_id)?;
        Some((bit_pattern, *x as u64 & mask(bit_pattern)))
    }

    /// The bits of a 32-bit float that is a constant, given as one or as a
    /// cast of an integer constant.
    pub(crate) fn float_k(&self, v: V) -> Option<f32> {
        let (v, cast) = match v {
            V::Inst(instruction) => match self.insts[instruction as usize].op {
                Op::Cast(Cast::Bitcast, x) => (x, true),
                _ => return None,
            },
            _ => (v, false),
        };
        let V::Const(i) = v else { return None };
        match &self.consts[i as usize].1 {
            Const::Float(bit_pattern) if !cast => Some(f32::from_bits(*bit_pattern)),
            Const::Int(_) if cast => {
                let (bit_pattern, x) = self.int_k(v)?;
                (bit_pattern == 32).then_some(f32::from_bits(x as u32))
            }
            _ => None,
        }
    }

    /// For a float that is a number and not an infinity whatever the program
    /// reads: a power of two its magnitude does not pass.
    pub(crate) fn bounded(&self, v: V, depth: u32) -> Option<f32> {
        if let Some(k) = self.float_k(v) {
            return k.is_finite().then(|| k.abs().max(1e-30).log2().ceil());
        }
        let V::Inst(instruction) = v else { return None };
        let depth = depth.checked_sub(1)?;
        let of = |v: V| self.bounded(v, depth);
        if !matches!(self.types[self.type_of(v).0 as usize], TypeDef::Float) {
            return None;
        }
        // (A power that overflows, or might with rounding, is no bound.)
        let retained = |amount: f32| (amount < 126.0).then_some(amount);
        match &self.insts[instruction as usize].op {
            Op::Cast(Cast::UiToFp, x) => {
                let bit_pattern = self.int_bits(self.type_of(*x))?;
                if bit_pattern <= 32 {
                    let ub = self.u32_upper_bound(*x, 4);
                    let exp = if ub == 0 {
                        0.0
                    } else {
                        (32 - ub.leading_zeros()) as f32
                    };
                    retained(exp.min(bit_pattern as f32))
                } else {
                    retained(bit_pattern as f32)
                }
            }
            Op::Cast(Cast::SiToFp, x) => {
                let bit_pattern = self.int_bits(self.type_of(*x))?;
                retained(bit_pattern.saturating_sub(1) as f32)
            }
            Op::Cast(Cast::Bitcast, x) => match *x {
                V::Inst(this_instruction) => match self.insts[this_instruction as usize].op {
                    Op::Cast(Cast::Bitcast, y) if self.type_of(y) == self.type_of(v) => of(y),
                    _ => None,
                },
                _ => None,
            },
            Op::Bin(Bin::Mul, left, right, _) => retained(of(*left)? + of(*right)?),
            Op::Bin(Bin::Add | Bin::Sub, left, right, _) => {
                retained(of(*left)?.max(of(*right)?) + 1.0)
            }
            Op::Select(_, left, right) => Some(of(*left)?.max(of(*right)?)),
            Op::Call(_, arguments) => {
                let (_, code) = self.int_k(*arguments.first()?)?;
                match (code, &arguments[1..]) {
                    // Saturated, a fraction, a cosine or sine (of a number).
                    (7, [_]) => Some(0.0),
                    (6, [x]) => of(*x),
                    (22 | 12 | 13, [x]) => of(*x).map(|_| 0.0),
                    (26..=29, [x]) => retained(of(*x)? + 1.0),
                    // Of two numbers; or one of them the other way round: the
                    // minimum (36) of a constant and a maximum of another.
                    (35 | 36, [left, right]) => match (of(*left), of(*right)) {
                        (Some(x), Some(y)) => Some(x.max(y)),
                        _ => {
                            let another = if code == 35 { 36 } else { 35 };
                            let (nested, k) = if self.float_k(*right).is_some() {
                                (*left, *right)
                            } else {
                                (*right, *left)
                            };
                            let and_then_result = self.float_k(k).and_then(|_| of(k))?;
                            let V::Inst(this_instruction) = nested else {
                                return None;
                            };
                            let Op::Call(_, nested) = &self.insts[this_instruction as usize].op
                            else {
                                return None;
                            };
                            let (_, code) = self.int_k(*nested.first()?)?;
                            let low = nested[1..]
                                .iter()
                                .find(|item| self.float_k(**item).is_some())?;
                            (code == another).then_some(())?;
                            Some(and_then_result.max(of(*low)?))
                        }
                    },
                    (46, [left, right, c]) => {
                        retained((of(*left)? + of(*right)?).max(of(*c)?) + 1.0)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The constant `x` of the integer type `ty`, kept sign-extended as
    /// [`Module::i32`] and [`Module::bool`] keep theirs.
    fn k(&mut self, type_id: Ty, bit_pattern: u32, x: u64) -> V {
        self.int_const(type_id, signed(bit_pattern, x & mask(bit_pattern)))
    }

    /// The value instruction `i` is known to have without it, if any: a
    /// constant or an earlier value. May instead give `i` simpler operands
    /// (`changed` says so).
    fn match_mbcnt_clamped_32(&self, v: V) -> Option<V> {
        let V::Inst(index) = v else {
            return None;
        };
        match &self.insts[index as usize].op {
            Op::Select(condition, t, f) => {
                let V::Inst(instruction) = *condition else {
                    return None;
                };
                let Op::Cmp(p, x, k) = self.insts[instruction as usize].op else {
                    return None;
                };
                if self.int_k(k) != Some((32, 32)) {
                    return None;
                }
                match p {
                    pred::IUGE if self.int_k(*t) == Some((32, 32)) && *f == x => Some(x),
                    pred::IULT if self.int_k(*f) == Some((32, 32)) && *t == x => Some(x),
                    _ => None,
                }
            }
            Op::Call(f, arguments) if self.funcs[*f as usize].name == "dx.op.binary.i32" => {
                let [operation_v, left, right] = arguments.as_slice() else {
                    return None;
                };
                if self.int_k(*operation_v) != Some((32, 40)) {
                    return None;
                }
                if self.int_k(*right) == Some((32, 32)) {
                    Some(*left)
                } else if self.int_k(*left) == Some((32, 32)) {
                    Some(*right)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn match_mbcnt_excess_32(&self, v: V) -> Option<V> {
        let V::Inst(index) = v else {
            return None;
        };
        let Op::Select(condition, t, f) = self.insts[index as usize].op else {
            return None;
        };
        let V::Inst(instruction) = condition else {
            return None;
        };
        let Op::Cmp(p, x, k) = self.insts[instruction as usize].op else {
            return None;
        };
        if self.int_k(k) != Some((32, 32)) {
            return None;
        }
        let is_sub_32 = |sub_v: V| -> bool {
            let V::Inst(si) = sub_v else { return false };
            matches!(
                self.insts[si as usize].op,
                Op::Bin(Bin::Sub, a, b, _) if a == x && self.int_k(b) == Some((32, 32))
            )
        };
        match p {
            pred::IULT if self.int_k(t) == Some((32, 0)) && is_sub_32(f) => Some(x),
            pred::IUGE if self.int_k(f) == Some((32, 0)) && is_sub_32(t) => Some(x),
            _ => None,
        }
    }

    fn u32_upper_bound(&self, v: V, depth: u32) -> u32 {
        if let Some((32, k)) = self.int_k(v) {
            return k as u32;
        }
        if depth == 0 {
            return u32::MAX;
        }
        let V::Inst(index) = v else {
            return u32::MAX;
        };
        match &self.insts[index as usize].op {
            Op::Bin(Bin::And, left, right, _) => self
                .u32_upper_bound(*left, depth - 1)
                .min(self.u32_upper_bound(*right, depth - 1)),
            Op::Bin(Bin::LShr, left, right, _) => {
                if let Some((32, sh)) = self.int_k(*right)
                    && sh < 32
                {
                    self.u32_upper_bound(*left, depth - 1) >> sh
                } else {
                    u32::MAX
                }
            }
            Op::Bin(Bin::Add, left, right, _) => self
                .u32_upper_bound(*left, depth - 1)
                .saturating_add(self.u32_upper_bound(*right, depth - 1)),
            Op::Cast(Cast::ZExt, x) => {
                if let Some(from_bits) = self.int_bits(self.type_of(*x))
                    && from_bits < 32
                {
                    let source_maximum = ((1u64 << from_bits) - 1) as u32;
                    self.u32_upper_bound(*x, depth - 1).min(source_maximum)
                } else {
                    u32::MAX
                }
            }
            Op::Select(condition, t, f) => {
                if let Some(x) = self.match_mbcnt_excess_32(v) {
                    let ub = self.u32_upper_bound(x, depth - 1);
                    if ub < u32::MAX {
                        return ub.saturating_sub(32);
                    }
                }
                let _ = condition;
                self.u32_upper_bound(*t, depth - 1)
                    .max(self.u32_upper_bound(*f, depth - 1))
            }
            Op::Call(f, arguments) if self.funcs[*f as usize].name == "dx.op.binary.i32" => {
                if let [operation_v, left, right] = arguments.as_slice()
                    && self.int_k(*operation_v) == Some((32, 40))
                {
                    self.u32_upper_bound(*left, depth - 1)
                        .min(self.u32_upper_bound(*right, depth - 1))
                } else {
                    u32::MAX
                }
            }
            Op::Call(f, _) if self.funcs[*f as usize].name == "dx.op.waveGetLaneIndex" => {
                let mw = lower::host_max_wave();
                if mw > 0 && mw <= 64 { mw - 1 } else { u32::MAX }
            }
            _ => u32::MAX,
        }
    }

    pub(crate) fn raw_run_in_range(
        &self,
        base: Option<V>,
        run_start: u32,
        span: u32,
        shift_maximum: u64,
    ) -> bool {
        let base_maximum = match base {
            None => Some(0),
            Some(bv) => self.u32_max_bound(bv, 8).map(u64::from),
        };
        base_maximum.is_some_and(|maximum| {
            maximum + u64::from(run_start) + u64::from(span) + shift_maximum <= RAW_RUN_LIMIT
        })
    }

    /// A sound unsigned `u32` upper bound on integer `v` (up to `depth` ops deep),
    /// returning `None` if unbounded.
    pub(crate) fn u32_max_bound(&self, v: V, depth: u8) -> Option<u32> {
        if let Some((bit_pattern, k)) = self.int_k(v) {
            return (bit_pattern > 0 && bit_pattern <= 32).then_some(k as u32);
        }
        let V::Inst(instruction) = v else { return None };
        let following = depth.checked_sub(1)?;
        let bit_pattern = self.int_bits(self.insts[instruction as usize].ty)?;
        if bit_pattern == 0 || bit_pattern > 32 {
            return None;
        }
        let ty_maximum = if bit_pattern == 32 {
            u32::MAX
        } else {
            (1u32 << bit_pattern) - 1
        };
        match &self.insts[instruction as usize].op {
            Op::Cast(Cast::ZExt, x) => {
                let xb = self.int_bits(self.type_of(*x))?;
                if xb == 0 || xb > 32 {
                    return None;
                }
                let x_maximum = if xb == 32 { u32::MAX } else { (1u32 << xb) - 1 };
                Some(
                    self.u32_max_bound(*x, following)
                        .unwrap_or(x_maximum)
                        .min(ty_maximum),
                )
            }
            Op::Cast(Cast::Trunc, x) => Some(
                self.u32_max_bound(*x, following)
                    .map_or(ty_maximum, |this_value| this_value.min(ty_maximum)),
            ),
            Op::Bin(Bin::And, left, right, _) => {
                match (
                    self.u32_max_bound(*left, following),
                    self.u32_max_bound(*right, following),
                ) {
                    (Some(x), Some(y)) => Some(x.min(y)),
                    (Some(x), None) | (None, Some(x)) => Some(x.min(ty_maximum)),
                    (None, None) => None,
                }
            }
            Op::Bin(Bin::Or | Bin::Xor, left, right, _) => {
                let ba = self.u32_max_bound(*left, following)?;
                let bb = self.u32_max_bound(*right, following)?;
                let union = ba | bb;
                let bound = if union == 0 {
                    0
                } else {
                    u32::MAX >> union.leading_zeros()
                };
                Some(bound.min(ty_maximum))
            }
            Op::Bin(Bin::LShr, left, right, _) => {
                if let Some((_, sh)) = self.int_k(*right) {
                    if sh >= u64::from(bit_pattern) {
                        return None;
                    }
                    let ba = self.u32_max_bound(*left, following).unwrap_or(ty_maximum);
                    Some(ba >> sh)
                } else {
                    self.u32_max_bound(*left, following)
                }
            }
            Op::Bin(Bin::URem, left, right, _) => {
                let rem_maximum = if let Some((_, k)) = self.int_k(*right) {
                    (k > 0).then(|| (k as u32) - 1)
                } else {
                    self.u32_max_bound(*right, following)
                        .and_then(|bb| bb.checked_sub(1))
                };
                match (self.u32_max_bound(*left, following), rem_maximum) {
                    (Some(x), Some(y)) => Some(x.min(y)),
                    (Some(x), None) | (None, Some(x)) => Some(x.min(ty_maximum)),
                    (None, None) => None,
                }
            }
            Op::Bin(Bin::UDiv, left, right, _) => {
                if let Some((_, d)) = self.int_k(*right) {
                    if d == 0 {
                        return None;
                    }
                    let ba = self.u32_max_bound(*left, following).unwrap_or(ty_maximum);
                    Some(ba / (d as u32))
                } else {
                    self.u32_max_bound(*left, following)
                }
            }
            Op::Bin(Bin::Add, left, right, _) => {
                let ba = self.u32_max_bound(*left, following)?;
                let bb = self.u32_max_bound(*right, following)?;
                ba.checked_add(bb).filter(|&item| item <= ty_maximum)
            }
            Op::Bin(Bin::Mul, left, right, _) => {
                let ba = self.u32_max_bound(*left, following)?;
                let bb = self.u32_max_bound(*right, following)?;
                ba.checked_mul(bb).filter(|&item| item <= ty_maximum)
            }
            Op::Bin(Bin::Shl, left, right, _) => {
                let (_, sh) = self.int_k(*right)?;
                if sh >= u64::from(bit_pattern) {
                    return None;
                }
                let ba = self.u32_max_bound(*left, following)?;
                let shifted = u64::from(ba) << sh;
                (shifted <= u64::from(ty_maximum)).then_some(shifted as u32)
            }
            Op::Select(_, t, f) => Some(
                self.u32_max_bound(*t, following)?
                    .max(self.u32_max_bound(*f, following)?),
            ),
            Op::Phi(inc) => {
                if inc.is_empty() {
                    return None;
                }
                let mut m = 0u32;
                for &(value, _) in inc {
                    m = m.max(self.u32_max_bound(value, following)?);
                }
                Some(m)
            }
            Op::Call(f, arguments) => {
                let fname = self.funcs[*f as usize].name.as_str();
                let fname = fname.strip_prefix("dx.op.").unwrap_or(fname);
                if fname.starts_with("threadIdInGroup") {
                    return Some(
                        if arguments
                            .get(1)
                            .and_then(|&argument| self.int_k(argument))
                            .is_some_and(|(_, k)| k == 2)
                        {
                            63
                        } else {
                            1023
                        },
                    );
                }
                if fname.starts_with("flattenedThreadIdInGroup") {
                    return Some(1023);
                }
                if fname == "waveGetLaneIndex" {
                    return Some(127);
                }
                if fname.starts_with("binary.") && arguments.len() == 3 {
                    match self.int_k(arguments[0]) {
                        Some((_, 40)) => {
                            return match (
                                self.u32_max_bound(arguments[1], following),
                                self.u32_max_bound(arguments[2], following),
                            ) {
                                (Some(x), Some(y)) => Some(x.min(y)),
                                (Some(x), None) | (None, Some(x)) => Some(x.min(ty_maximum)),
                                (None, None) => None,
                            };
                        }
                        Some((_, 39)) => {
                            return Some(
                                self.u32_max_bound(arguments[1], following)?
                                    .max(self.u32_max_bound(arguments[2], following)?),
                            );
                        }
                        _ => {}
                    }
                }
                if fname.starts_with("tertiary.")
                    && arguments.len() == 4
                    && self
                        .int_k(arguments[0])
                        .is_some_and(|(_, operation)| operation == 52)
                {
                    let width_bound = self
                        .u32_max_bound(arguments[1], following)
                        .map(|wb| if wb >= 32 { u32::MAX } else { (1u32 << wb) - 1 });
                    let value_bound = self.u32_max_bound(arguments[3], following).map(|vb| {
                        if let Some((_, succeeded)) = self.int_k(arguments[2])
                            && succeeded < 32
                        {
                            vb >> succeeded
                        } else {
                            vb
                        }
                    });
                    return match (width_bound, value_bound) {
                        (Some(left), Some(right)) => Some(left.min(right)),
                        (Some(first), None) | (None, Some(first)) => Some(first),
                        (None, None) => None,
                    };
                }
                None
            }
            _ => None,
        }
    }

    /// Number of guaranteed trailing zero bits on integer `v` (up to `depth` ops deep).
    pub(crate) fn even_low_bits(&self, v: V, depth: u8) -> u32 {
        if let Some((bit_pattern, k)) = self.int_k(v) {
            return if k == 0 {
                bit_pattern.min(32)
            } else {
                k.trailing_zeros().min(bit_pattern).min(32)
            };
        }
        let V::Inst(instruction) = v else { return 0 };
        let Some(following) = depth.checked_sub(1) else {
            return 0;
        };
        match &self.insts[instruction as usize].op {
            Op::Bin(Bin::Add | Bin::Sub | Bin::Or | Bin::Xor, left, right, _) => self
                .even_low_bits(*left, following)
                .min(self.even_low_bits(*right, following)),
            Op::Bin(Bin::And, left, right, _) => self
                .even_low_bits(*left, following)
                .max(self.even_low_bits(*right, following)),
            Op::Bin(Bin::Mul, left, right, _) => (self.even_low_bits(*left, following)
                + self.even_low_bits(*right, following))
            .min(32),
            Op::Bin(Bin::Shl, left, right, _) => {
                if let Some((_, sh)) = self.int_k(*right)
                    && sh < 32
                {
                    (self.even_low_bits(*left, following) + sh as u32).min(32)
                } else {
                    self.even_low_bits(*left, following)
                }
            }
            Op::Bin(Bin::LShr, left, right, _) => {
                if let Some((_, sh)) = self.int_k(*right)
                    && sh < 32
                {
                    self.even_low_bits(*left, following)
                        .saturating_sub(sh as u32)
                } else {
                    0
                }
            }
            Op::Select(_, t, f) => self
                .even_low_bits(*t, following)
                .min(self.even_low_bits(*f, following)),
            Op::Phi(inc) => inc
                .iter()
                .map(|&(value, _)| self.even_low_bits(value, following))
                .min()
                .unwrap_or(0),
            Op::Cast(Cast::ZExt | Cast::SExt, x) => self.even_low_bits(*x, following),
            Op::Call(f, arguments) => {
                let fname = self.funcs[*f as usize].name.as_str();
                let fname = fname.strip_prefix("dx.op.").unwrap_or(fname);
                if fname.starts_with("binary.")
                    && arguments.len() == 3
                    && self
                        .int_k(arguments[0])
                        .is_some_and(|(_, operation)| (37..=40).contains(&operation))
                {
                    self.even_low_bits(arguments[1], following)
                        .min(self.even_low_bits(arguments[2], following))
                } else {
                    0
                }
            }
            _ => 0,
        }
    }

    fn split_add_sub_k(&self, bit_pattern: u32, v: V) -> Option<(V, u64)> {
        let V::Inst(instruction) = v else { return None };
        match self.insts[instruction as usize].op {
            Op::Bin(Bin::Add, left, right, _) => {
                if let Some((b_bits, kb)) = self.int_k(right)
                    && b_bits == bit_pattern
                {
                    Some((left, kb))
                } else if let Some((a_bits, ka)) = self.int_k(left)
                    && a_bits == bit_pattern
                {
                    Some((right, ka))
                } else {
                    None
                }
            }
            Op::Bin(Bin::Sub, left, right, _) => {
                if let Some((b_bits, kb)) = self.int_k(right)
                    && b_bits == bit_pattern
                {
                    Some((left, kb.wrapping_neg()))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Whether 32-bit integer value `v` is provably zero in bits `16..31`.
    fn fits_in_u16(&self, v: V) -> bool {
        if self.int_bits(self.type_of(v)) != Some(32) {
            return false;
        }
        if let Some((_, k)) = self.int_k(v) {
            return k <= 0xFFFF;
        }
        let V::Inst(instruction) = v else {
            return false;
        };
        match self.insts[instruction as usize].op {
            Op::Cast(Cast::ZExt, u) => self
                .int_bits(self.type_of(u))
                .is_some_and(|value| value <= 16),
            Op::Bin(Bin::And, left, right, _) => {
                self.int_k(left).is_some_and(|(_, k)| k <= 0xFFFF)
                    || self.int_k(right).is_some_and(|(_, k)| k <= 0xFFFF)
            }
            Op::Bin(Bin::LShr, _, sh, _) => self.int_k(sh).is_some_and(|(_, k)| k >= 16),
            _ => false,
        }
    }

    /// Whether 32-bit integer value `v` is provably zero in bits `0..15`.
    fn has_zero_low_16(&self, v: V) -> bool {
        if self.int_bits(self.type_of(v)) != Some(32) {
            return false;
        }
        if let Some((_, k)) = self.int_k(v) {
            return (k & 0xFFFF) == 0;
        }
        let V::Inst(instruction) = v else {
            return false;
        };
        match self.insts[instruction as usize].op {
            Op::Bin(Bin::Shl, _, sh, _) => self.int_k(sh).is_some_and(|(_, k)| k >= 16),
            Op::Bin(Bin::And, left, right, _) => {
                self.int_k(left).is_some_and(|(_, k)| (k & 0xFFFF) == 0)
                    || self.int_k(right).is_some_and(|(_, k)| (k & 0xFFFF) == 0)
            }
            _ => false,
        }
    }

    /// If 32-bit `v` combines a low-16 payload with a high-16-only operand via `or`/`xor`/`add`,
    /// returns the low-16 operand.
    fn strip_high_16_half(&self, v: V) -> Option<V> {
        if self.int_bits(self.type_of(v)) != Some(32) {
            return None;
        }
        let V::Inst(instruction) = v else { return None };
        let Op::Bin(Bin::Or | Bin::Xor | Bin::Add, left, right, _) =
            self.insts[instruction as usize].op
        else {
            return None;
        };
        if self.has_zero_low_16(right) {
            Some(left)
        } else if self.has_zero_low_16(left) {
            Some(right)
        } else {
            None
        }
    }

    /// Extracts `(lo, hi)` when 32-bit `v` packs a u16-bounded low half and a `<< 16` high half.
    fn split_packed_halves(&self, v: V) -> Option<(V, V)> {
        if self.int_bits(self.type_of(v)) != Some(32) {
            return None;
        }
        let V::Inst(instruction) = v else { return None };
        let Op::Bin(Bin::Or | Bin::Xor | Bin::Add, left, right, _) =
            self.insts[instruction as usize].op
        else {
            return None;
        };
        if let V::Inst(si) = right
            && let Op::Bin(Bin::Shl, high, sh, _) = self.insts[si as usize].op
            && self.int_k(sh).is_some_and(|(_, k)| k == 16)
            && self.fits_in_u16(left)
        {
            return Some((left, high));
        }
        if let V::Inst(si) = left
            && let Op::Bin(Bin::Shl, high, sh, _) = self.insts[si as usize].op
            && self.int_k(sh).is_some_and(|(_, k)| k == 16)
            && self.fits_in_u16(right)
        {
            return Some((right, high));
        }
        None
    }

    /// If `v`'s low 16 bits are directly the bit representation of a `half` value `h`
    /// (`zext(bitcast(h to i16) to i32)` possibly masked with `0xFFFF` or ORed with `<< 16`),
    /// returns `Some(h)`.
    fn unwrap_low_half(&self, mut v: V) -> Option<V> {
        for _ in 0..4 {
            let V::Inst(instruction) = v else { return None };
            match self.insts[instruction as usize].op {
                Op::Cast(Cast::ZExt, u) => {
                    if self.int_bits(self.type_of(u)) != Some(16) {
                        return None;
                    }
                    let V::Inst(bi) = u else { return None };
                    if let Op::Cast(Cast::Bitcast, h) = self.insts[bi as usize].op
                        && matches!(self.types[self.type_of(h).0 as usize], TypeDef::Half)
                    {
                        return Some(h);
                    }
                    return None;
                }
                Op::Bin(Bin::And, left, right, _) => {
                    if self.int_k(right).is_some_and(|(_, k)| k & 0xFFFF == 0xFFFF) {
                        v = left;
                    } else if self.int_k(left).is_some_and(|(_, k)| k & 0xFFFF == 0xFFFF) {
                        v = right;
                    } else {
                        return None;
                    }
                }
                Op::Bin(Bin::Or | Bin::Xor | Bin::Add, ..) => {
                    v = self.strip_high_16_half(v)?;
                }
                _ => return None,
            }
        }
        None
    }

    /// Whether a `half` value is provably not a signalling NaN (so `fptrunc(fpext(h))` is
    /// bit-identical without needing a NaN-quieting instruction).
    fn is_quiet_half(&self, h: V) -> bool {
        match h {
            V::Const(c) => match self.consts[c as usize].1 {
                Const::Half(bit_pattern) => {
                    (bit_pattern & 0x7FFF) <= 0x7C00 || (bit_pattern & 0x0200) != 0
                }
                _ => false,
            },
            V::Inst(i) => matches!(self.insts[i as usize].op, Op::Cast(Cast::FpTrunc, _)),
            _ => false,
        }
    }

    fn simplify(&mut self, number: u32, modified: &mut bool) -> Option<V> {
        let f16_intrinsic = emit::mesh_f16_intrinsic_sram_enabled();
        let ty = self.insts[number as usize].ty;
        match self.insts[number as usize].op {
            Op::Bin(operation @ (Bin::Add | Bin::Mul), left, right, _)
                if self.folded_quad_zero && Some(ty) == self.ty_f32 =>
            {
                // Propagate literal quad zeros without assuming x * 0 is zero for arbitrary x.
                match (operation, self.float_bits(left)?, self.float_bits(right)?) {
                    (Bin::Add | Bin::Mul, 0, 0) => Some(left),
                    (Bin::Mul, 0, 0x0080_0000..=0x7f7f_ffff) => Some(left),
                    (Bin::Mul, 0x0080_0000..=0x7f7f_ffff, 0) => Some(right),
                    _ => None,
                }
            }
            Op::Bin(op, left, right, _) => {
                // Floats: `x + 0.0`, `x * 1.0` and the like are not `x` for
                // every `x` (a negative zero, a signalling NaN).
                let bit_pattern = self.int_bits(ty)?;
                let (ka, kb) = (
                    self.int_k(left).map(|item| item.1),
                    self.int_k(right).map(|item| item.1),
                );
                let everything = mask(bit_pattern);
                if let (Some(x), Some(y)) = (ka, kb) {
                    // A shift by the width or more and a division by zero
                    // have no defined result: left as they are.
                    let amount = u32::try_from(y).ok().filter(|&item| item < bit_pattern);
                    let r = match op {
                        Bin::Add => x.wrapping_add(y),
                        Bin::Sub => x.wrapping_sub(y),
                        Bin::Mul => x.wrapping_mul(y),
                        Bin::And => x & y,
                        Bin::Or => x | y,
                        Bin::Xor => x ^ y,
                        Bin::Shl => x << amount?,
                        Bin::LShr => x >> amount?,
                        Bin::AShr => (signed(bit_pattern, x) >> amount?) as u64,
                        Bin::UDiv if y != 0 => x / y,
                        Bin::URem if y != 0 => x % y,
                        _ => return None,
                    };
                    return Some(self.k(ty, bit_pattern, r));
                }
                let earlier = *modified;
                let direct = match (op, ka, kb) {
                    (
                        Bin::Add | Bin::Sub | Bin::Or | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr,
                        _,
                        Some(0),
                    ) => Some(left),
                    (Bin::Add | Bin::Or | Bin::Xor, Some(0), _) => Some(right),
                    (Bin::Mul | Bin::UDiv, _, Some(1)) => Some(left),
                    (Bin::Mul, Some(1), _) => Some(right),
                    (Bin::Mul | Bin::And, _, Some(0)) => Some(right),
                    (Bin::Mul | Bin::And, Some(0), _) => Some(left),
                    (Bin::And, _, Some(m)) if m == everything => Some(left),
                    (Bin::And, Some(m), _) if m == everything => Some(right),
                    (Bin::And, _, Some(m)) | (Bin::And, Some(m), _) if bit_pattern == 32 => {
                        let (inner, kv) = if kb.is_some() {
                            (left, right)
                        } else {
                            (right, left)
                        };
                        let m32 = m as u32;
                        if f16_intrinsic
                            && m & 0xFFFF == 0xFFFF
                            && matches!(inner, V::Inst(zi) if matches!(self.insts[zi as usize].op, Op::Cast(Cast::ZExt, u) if self.int_bits(self.type_of(u)) == Some(16)))
                        {
                            Some(inner)
                        } else if f16_intrinsic
                            && m32 == 0xFFFF
                            && let Some(low) = self.strip_high_16_half(inner)
                        {
                            if self.fits_in_u16(low) {
                                Some(low)
                            } else {
                                self.insts[number as usize].op = Op::Bin(Bin::And, low, kv, 0);
                                *modified = true;
                                None
                            }
                        } else if let V::Inst(instruction) = inner
                            && let Op::Bin(Bin::LShr, sv, lshr_kv, _) =
                                self.insts[instruction as usize].op
                            && let Some((32, k_sh)) = self.int_k(lshr_kv)
                            && k_sh > 0
                            && k_sh < 32
                            && let V::Inst(si) = sv
                            && let Op::Bin(Bin::Shl, x, shl_kv, _) = self.insts[si as usize].op
                            && self.int_k(shl_kv) == Some((32, k_sh))
                            && (m32 >> (32 - k_sh)) == 0
                        {
                            self.insts[number as usize].op = Op::Bin(Bin::And, x, kv, 0);
                            *modified = true;
                            None
                        } else if m32 < u32::MAX && (m32 + 1).is_power_of_two() {
                            if self.u32_upper_bound(inner, 4) <= m32 {
                                Some(inner)
                            } else if let V::Inst(instruction) = inner
                                && let Op::Bin(Bin::Add, x, y, _) =
                                    self.insts[instruction as usize].op
                            {
                                let p_bits = (m32 + 1).trailing_zeros();
                                let rem = if self.low_zero_bits(x) >= p_bits {
                                    Some(y)
                                } else if self.low_zero_bits(y) >= p_bits {
                                    Some(x)
                                } else {
                                    None
                                };
                                if let Some(another) = rem {
                                    if self.u32_upper_bound(another, 4) <= m32 {
                                        Some(another)
                                    } else {
                                        self.insts[number as usize].op =
                                            Op::Bin(Bin::And, another, kv, 0);
                                        *modified = true;
                                        None
                                    }
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                    (Bin::UDiv, _, Some(kb))
                        if bit_pattern == 32 && kb > 1 && (kb as u32).is_power_of_two() =>
                    {
                        let shift = self.k(ty, 32, u64::from((kb as u32).trailing_zeros()));
                        self.insts[number as usize].op = Op::Bin(Bin::LShr, left, shift, 0);
                        *modified = true;
                        None
                    }
                    (Bin::URem, _, Some(kb))
                        if bit_pattern == 32 && kb != 0 && (kb as u32).is_power_of_two() =>
                    {
                        let k_result = self.k(ty, 32, kb - 1);
                        self.insts[number as usize].op = Op::Bin(Bin::And, left, k_result, 0);
                        *modified = true;
                        None
                    }
                    (Bin::Or, _, Some(m)) if m == everything => Some(right),
                    (Bin::Or, Some(m), _) if m == everything => Some(left),
                    (Bin::And | Bin::Or, _, _) if left == right => Some(left),
                    (Bin::And | Bin::Or, _, _) if bit_pattern == 1 => {
                        if self.bool_not(left) == Some(right) || self.bool_not(right) == Some(left)
                        {
                            Some(self.bool(op == Bin::Or))
                        } else {
                            None
                        }
                    }
                    (Bin::Sub | Bin::Xor, _, _) if left == right => {
                        Some(self.k(ty, bit_pattern, 0))
                    }
                    (Bin::LShr, _, Some(kb)) if bit_pattern == 32 && kb < 32 => {
                        if f16_intrinsic
                            && kb == 16
                            && let Some((_, high)) = self.split_packed_halves(left)
                            && self.fits_in_u16(high)
                        {
                            Some(high)
                        } else if let V::Inst(instruction) = left
                            && let Op::Bin(Bin::Shl, x, shl_kv, _) =
                                self.insts[instruction as usize].op
                            && let Some((32, ka)) = self.int_k(shl_kv)
                            && ka > 0
                            && ka <= kb
                            && (self.u32_upper_bound(x, 4) <= (u32::MAX >> (ka as u32))
                                || (f16_intrinsic && ka == 16 && self.fits_in_u16(x)))
                        {
                            if ka == kb {
                                Some(x)
                            } else {
                                let difference = self.k(ty, 32, kb - ka);
                                self.insts[number as usize].op =
                                    Op::Bin(Bin::LShr, x, difference, 0);
                                *modified = true;
                                None
                            }
                        } else {
                            None
                        }
                    }
                    (Bin::Add, _, Some(kb)) => {
                        if let Some((x, k_inner)) = self.split_add_sub_k(bit_pattern, left) {
                            let net = k_inner.wrapping_add(kb) & everything;
                            if net == 0 {
                                Some(x)
                            } else {
                                let kv = self.k(ty, bit_pattern, net);
                                self.insts[number as usize].op = Op::Bin(Bin::Add, x, kv, 0);
                                *modified = true;
                                None
                            }
                        } else {
                            None
                        }
                    }
                    (Bin::Add, Some(ka), _) => {
                        if let Some((x, k_inner)) = self.split_add_sub_k(bit_pattern, right) {
                            let net = k_inner.wrapping_add(ka) & everything;
                            if net == 0 {
                                Some(x)
                            } else {
                                let kv = self.k(ty, bit_pattern, net);
                                self.insts[number as usize].op = Op::Bin(Bin::Add, x, kv, 0);
                                *modified = true;
                                None
                            }
                        } else {
                            None
                        }
                    }
                    (Bin::Sub, _, Some(kb)) => {
                        if let Some((x, k_inner)) = self.split_add_sub_k(bit_pattern, left) {
                            let net = k_inner.wrapping_sub(kb) & everything;
                            if net == 0 {
                                Some(x)
                            } else {
                                let kv = self.k(ty, bit_pattern, net);
                                self.insts[number as usize].op = Op::Bin(Bin::Add, x, kv, 0);
                                *modified = true;
                                None
                            }
                        } else {
                            None
                        }
                    }
                    (Bin::Add, _, _) => {
                        if let (Some(x1), Some(x2)) = (
                            self.match_mbcnt_clamped_32(left),
                            self.match_mbcnt_excess_32(right),
                        ) && x1 == x2
                        {
                            Some(x1)
                        } else if let (Some(x1), Some(x2)) = (
                            self.match_mbcnt_clamped_32(right),
                            self.match_mbcnt_excess_32(left),
                        ) && x1 == x2
                        {
                            Some(x1)
                        } else {
                            let countbits_zero_select = |v: V| -> Option<(u32, V, V, bool, V)> {
                                let V::Inst(instruction) = v else { return None };
                                let Op::Call(f, arguments) = &self.insts[instruction as usize].op
                                else {
                                    return None;
                                };
                                if self.funcs[*f as usize].name != "dx.op.unaryBits.i32" {
                                    return None;
                                }
                                let [operation_v, sel_v] = arguments.as_slice() else {
                                    return None;
                                };
                                if self.int_k(*operation_v) != Some((32, 31)) {
                                    return None;
                                }
                                let V::Inst(si) = *sel_v else { return None };
                                let Op::Select(c, t, f_arm) = self.insts[si as usize].op else {
                                    return None;
                                };
                                if self.int_k(t) == Some((32, 0)) {
                                    Some((*f, *operation_v, c, false, f_arm))
                                } else if self.int_k(f_arm) == Some((32, 0)) {
                                    Some((*f, *operation_v, c, true, t))
                                } else {
                                    None
                                }
                            };
                            if let (
                                Some((f, operation_v, ca, xa_on_true, xa)),
                                Some((_, _, cb, xb_on_true, xb)),
                            ) = (countbits_zero_select(left), countbits_zero_select(right))
                                && ca == cb
                                && xa == xb
                                && xa_on_true != xb_on_true
                            {
                                self.insts[number as usize].op = Op::Call(f, vec![operation_v, xa]);
                                *modified = true;
                                None
                            } else {
                                None
                            }
                        }
                    }
                    _ => None,
                };
                if direct.is_some() || (!earlier && *modified) {
                    return direct;
                }
                // Collapse nested constant bitmasks: `(x & m1) & m2 -> x & (m1 & m2)` and
                // `(x | m1) | m2 -> x | (m1 | m2)` (eliminates redundant masks after lowering).
                if matches!(op, Bin::And | Bin::Or)
                    && let Some((inner_v, m2)) = match (ka, kb) {
                        (None, Some(m)) => Some((left, m)),
                        (Some(m), None) => Some((right, m)),
                        _ => None,
                    }
                    && let V::Inst(inner_id) = inner_v
                    && let Op::Bin(inner_operation, x, y, 0) = self.insts[inner_id as usize].op
                    && inner_operation == op
                {
                    let inner_const = match (self.int_k(x), self.int_k(y)) {
                        (None, Some((_, m1))) => Some((x, m1)),
                        (Some((_, m1)), None) => Some((y, m1)),
                        _ => None,
                    };
                    if let Some((base, m1)) = inner_const {
                        if op == Bin::And {
                            let combined = m1 & m2;
                            if combined == 0 {
                                return Some(self.k(ty, bit_pattern, 0));
                            }
                            if combined == m1 {
                                return Some(inner_v);
                            }
                            let ck = self.k(ty, bit_pattern, combined);
                            self.insts[number as usize].op = Op::Bin(Bin::And, base, ck, 0);
                            *modified = true;
                        } else {
                            let combined = m1 | m2;
                            if combined == m1 {
                                return Some(inner_v);
                            }
                            if combined == everything {
                                return Some(self.k(ty, bit_pattern, everything));
                            }
                            let ck = self.k(ty, bit_pattern, combined);
                            self.insts[number as usize].op = Op::Bin(Bin::Or, base, ck, 0);
                            *modified = true;
                        }
                    }
                }
                None
            }
            Op::Cmp(p, left, right) if p <= pred::TRUE => {
                // Two float constants compare one way (`v_mul_legacy` asks
                // whether its constant factor is zero).
                let (V::Const(x), V::Const(y)) = (left, right) else {
                    return None;
                };
                let (Const::Float(x), Const::Float(y)) =
                    (&self.consts[x as usize].1, &self.consts[y as usize].1)
                else {
                    return None;
                };
                let (x, y) = (f32::from_bits(*x), f32::from_bits(*y));
                let unordered = x.is_nan() || y.is_nan();
                // Bits 0-2 of a predicate: equal, greater, less; bit 3:
                // or unordered.
                let holds = if unordered {
                    p & 8 != 0
                } else {
                    (p & 1 != 0 && x == y) || (p & 2 != 0 && x > y) || (p & 4 != 0 && x < y)
                };
                Some(self.bool(holds))
            }
            Op::Cmp(p, left, right) => {
                if !(pred::EQ..=pred::SLE).contains(&p) {
                    return None;
                }
                let holds = |x: u64, y: u64, bit_pattern: u32| {
                    let (sx, sy) = (signed(bit_pattern, x), signed(bit_pattern, y));
                    match p {
                        pred::EQ => x == y,
                        pred::NE => x != y,
                        pred::IUGT => x > y,
                        pred::IUGE => x >= y,
                        pred::IULT => x < y,
                        pred::IULE => x <= y,
                        pred::SGT => sx > sy,
                        pred::SGE => sx >= sy,
                        pred::SLT => sx < sy,
                        _ => sx <= sy,
                    }
                };
                if let (Some((bit_pattern, x)), Some((_, y))) =
                    (self.int_k(left), self.int_k(right))
                {
                    return Some(self.bool(holds(x, y, bit_pattern)));
                }
                if left == right {
                    return Some(self.bool(holds(0, 0, 32)));
                }
                if let Some((32, kb)) = self.int_k(right) {
                    let ub = self.u32_upper_bound(left, 4);
                    if ub < kb as u32 {
                        return match p {
                            pred::IULT | pred::IULE | pred::NE => Some(self.bool(true)),
                            pred::IUGE | pred::IUGT | pred::EQ => Some(self.bool(false)),
                            _ => None,
                        };
                    }
                }
                // A bit widened and tested again is the bit.
                if p == pred::NE
                    && self
                        .int_k(right)
                        .is_some_and(|this_value| this_value.1 == 0)
                    && let V::Inst(instruction) = left
                    && let Op::Cast(Cast::ZExt, x) = self.insts[instruction as usize].op
                    && self.type_of(x) == ty
                {
                    return Some(x);
                }
                if matches!(p, pred::EQ | pred::NE) {
                    for (cand, another) in [(left, right), (right, left)] {
                        if self.int_k(another) == Some((32, 0))
                            && let V::Inst(instruction) = cand
                            && let Op::Call(f, arguments) = &self.insts[instruction as usize].op
                            && self.funcs[*f as usize].name == "dx.op.unaryBits.i32"
                            && let [operation_v, x] = arguments.as_slice()
                            && self.int_k(*operation_v) == Some((32, 31))
                        {
                            self.insts[number as usize].op = Op::Cmp(p, *x, another);
                            *modified = true;
                            return None;
                        }
                        if self.int_k(another) == Some((32, 0))
                            && let V::Inst(instruction) = cand
                            && let Op::Call(f, arguments) = &self.insts[instruction as usize].op
                            && self.funcs[*f as usize].name == "dx.op.binary.i32"
                            && let [operation_v, x, k_v] = arguments.as_slice()
                            && self.int_k(*operation_v) == Some((32, 40))
                            && (self.int_k(*k_v).is_some_and(|(kb, kv)| kb == 32 && kv != 0)
                                || self.int_k(*x).is_some_and(|(kb, kv)| kb == 32 && kv != 0))
                        {
                            let val =
                                if self.int_k(*k_v).is_some_and(|(kb, kv)| kb == 32 && kv != 0) {
                                    *x
                                } else {
                                    *k_v
                                };
                            self.insts[number as usize].op = Op::Cmp(p, val, another);
                            *modified = true;
                            return None;
                        }
                        if let Some((bits_k, k)) = self.int_k(another)
                            && let V::Inst(instruction) = cand
                            && let Op::Select(c, t, f) = self.insts[instruction as usize].op
                            && let (Some((bits_t, kt)), Some((bits_f, kf))) =
                                (self.int_k(t), self.int_k(f))
                            && bits_t == bits_k
                            && bits_f == bits_k
                            && self.int_bits(self.type_of(c)) == Some(1)
                        {
                            if k == kt && k != kf {
                                if p == pred::EQ {
                                    return Some(c);
                                }
                                let bt = self.bool(true);
                                self.insts[number as usize].op = Op::Bin(Bin::Xor, c, bt, 0);
                                *modified = true;
                                return None;
                            }
                            if k == kf && k != kt {
                                if p == pred::NE {
                                    return Some(c);
                                }
                                let bt = self.bool(true);
                                self.insts[number as usize].op = Op::Bin(Bin::Xor, c, bt, 0);
                                *modified = true;
                                return None;
                            }
                            if k != kt && k != kf {
                                return Some(self.bool(p == pred::NE));
                            }
                        }
                    }
                }
                // Exact float magnitude bound: if `x` is finite with
                // `|x| <= 2^e < |k|` (`k != 0`), fold float comparisons against `k`
                // (e.g. `v_cvt_i32_f32`/`v_cvt_u32_f32` overflow checks).
                if matches!(p, 1..=14) {
                    let (x, k, effective_p) = if let Some(k) = self.float_k(right) {
                        (left, k, p)
                    } else if let Some(k) = self.float_k(left) {
                        let sw = (p & 9) | ((p & 2) << 1) | ((p & 4) >> 1);
                        (right, k, sw)
                    } else {
                        return None;
                    };
                    if k.is_finite()
                        && k != 0.0
                        && let Some(e) = self.bounded(x, 12)
                        && 2.0f32.powf(e) < k.abs()
                    {
                        let holds = if k > 0.0 {
                            (effective_p & 4) != 0
                        } else {
                            (effective_p & 2) != 0
                        };
                        return Some(self.bool(holds));
                    }
                }
                None
            }
            Op::Select(mut c, mut t, mut f) => {
                if let Some((_, c)) = self.int_k(c) {
                    return Some(if c != 0 { t } else { f });
                }
                let mut inner = false;
                while let V::Inst(instruction) = c
                    && let Op::Bin(Bin::Xor, x, y, _) = self.insts[instruction as usize].op
                {
                    let following = if self.int_k(y) == Some((1, 1)) {
                        Some(x)
                    } else if self.int_k(x) == Some((1, 1)) {
                        Some(y)
                    } else {
                        None
                    };
                    let Some(following) = following else { break };
                    c = following;
                    mem::swap(&mut t, &mut f);
                    inner = true;
                }
                // Under the same condition an inner select is one of its
                // operands (two guarded writes of one register in a row).
                while let V::Inst(instruction) = t
                    && let Op::Select(c2, t2, _) = self.insts[instruction as usize].op
                    && c2 == c
                {
                    (t, inner) = (t2, true);
                }
                while let V::Inst(instruction) = f
                    && let Op::Select(c2, _, f2) = self.insts[instruction as usize].op
                    && c2 == c
                {
                    (f, inner) = (f2, true);
                }
                if t == f {
                    return Some(t);
                }
                if self.int_bits(ty) == Some(1) && self.int_bits(self.type_of(c)) == Some(1) {
                    let kt = self.int_k(t).map(|item| item.1);
                    let kf = self.int_k(f).map(|item| item.1);
                    match (kt, kf) {
                        (Some(1), Some(0)) => return Some(c),
                        (Some(0), Some(1)) => {
                            let bt = self.bool(true);
                            self.insts[number as usize].op = Op::Bin(Bin::Xor, c, bt, 0);
                            *modified = true;
                            return None;
                        }
                        (Some(1), _) => {
                            self.insts[number as usize].op = Op::Bin(Bin::Or, c, f, 0);
                            *modified = true;
                            return None;
                        }
                        (_, Some(0)) => {
                            self.insts[number as usize].op = Op::Bin(Bin::And, c, t, 0);
                            *modified = true;
                            return None;
                        }
                        _ => {}
                    }
                }
                if inner {
                    self.insts[number as usize].op = Op::Select(c, t, f);
                    *modified = true;
                }
                None
            }
            Op::Cast(operation, x) => {
                let from = self.type_of(x);
                let through = match x {
                    V::Inst(instruction) => match self.insts[instruction as usize].op {
                        Op::Cast(op2, z) => Some((op2, z)),
                        _ => None,
                    },
                    _ => None,
                };
                match operation {
                    Cast::Bitcast => {
                        if from == ty {
                            return Some(x);
                        }
                        // There and back: the bits are the same.
                        if let Some((Cast::Bitcast, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        if let V::Inst(sel_i) = x
                            && let Op::Select(c, t, f) = self.insts[sel_i as usize].op
                        {
                            enum Arm {
                                Value(V),
                                ToFloat(u32),
                                ToInt(u32),
                            }
                            let to_float = matches!(self.types[ty.0 as usize], TypeDef::Float);
                            let from_float = matches!(self.types[from.0 as usize], TypeDef::Float);
                            let unwrap = |v: V| -> Option<Arm> {
                                match v {
                                    V::Inst(instruction) => {
                                        match self.insts[instruction as usize].op {
                                            Op::Cast(Cast::Bitcast, initial)
                                                if self.type_of(initial) == ty =>
                                            {
                                                Some(Arm::Value(initial))
                                            }
                                            _ => None,
                                        }
                                    }
                                    V::Const(ci) => match self.consts[ci as usize].1 {
                                        Const::Int(bit_pattern)
                                            if to_float && self.int_bits(from) == Some(32) =>
                                        {
                                            let b32 = bit_pattern as u32;
                                            if (b32 & 0x7fc0_0000) == 0x7f80_0000
                                                && (b32 & 0x003f_ffff) != 0
                                            {
                                                None
                                            } else {
                                                Some(Arm::ToFloat(b32))
                                            }
                                        }
                                        Const::Float(bit_pattern)
                                            if self.int_bits(ty) == Some(32) && from_float =>
                                        {
                                            Some(Arm::ToInt(bit_pattern))
                                        }
                                        _ => None,
                                    },
                                    _ => None,
                                }
                            };
                            if let (Some(location), Some(af)) = (unwrap(t), unwrap(f)) {
                                let nt = match location {
                                    Arm::Value(this_value) => this_value,
                                    Arm::ToFloat(bit_pattern) => self.f32(bit_pattern),
                                    Arm::ToInt(bit_pattern) => {
                                        self.int_const(ty, i64::from(bit_pattern as i32))
                                    }
                                };
                                let nf = match af {
                                    Arm::Value(this_value) => this_value,
                                    Arm::ToFloat(bit_pattern) => self.f32(bit_pattern),
                                    Arm::ToInt(bit_pattern) => {
                                        self.int_const(ty, i64::from(bit_pattern as i32))
                                    }
                                };
                                self.insts[number as usize].op = Op::Select(c, nt, nf);
                                *modified = true;
                                return None;
                            }
                        }
                        let V::Const(c) = x else { return None };
                        let to_float = matches!(self.types[ty.0 as usize], TypeDef::Float);
                        let to_half = matches!(self.types[ty.0 as usize], TypeDef::Half);
                        match self.consts[c as usize].1 {
                            Const::Int(bit_pattern)
                                if to_float && self.int_bits(from) == Some(32) =>
                            {
                                let b32 = bit_pattern as u32;
                                // Reject signaling NaN bit patterns into f32 (#3883).
                                if (b32 & 0x7fc0_0000) == 0x7f80_0000 && (b32 & 0x003f_ffff) != 0 {
                                    return None;
                                }
                                Some(self.f32(b32))
                            }
                            Const::Int(bit_pattern)
                                if to_half && self.int_bits(from) == Some(16) =>
                            {
                                Some(self.f16(bit_pattern as u16))
                            }
                            Const::Float(bit_pattern) if self.int_bits(ty) == Some(32) => {
                                Some(self.int_const(ty, i64::from(bit_pattern as i32)))
                            }
                            Const::Half(bit_pattern) if self.int_bits(ty) == Some(16) => {
                                Some(self.int_const(ty, i64::from(bit_pattern as i16)))
                            }
                            Const::Undef => Some(self.undef(ty)),
                            _ => None,
                        }
                    }
                    Cast::ZExt | Cast::SExt | Cast::Trunc => {
                        let destination = self.int_bits(ty)?;
                        if let Some((bit_pattern, k)) = self.int_k(x) {
                            let k = if operation == Cast::SExt {
                                signed(bit_pattern, k) as u64
                            } else {
                                k
                            };
                            return Some(self.k(ty, destination, k));
                        }
                        // Widened and narrowed again.
                        if operation == Cast::Trunc
                            && let Some((Cast::ZExt | Cast::SExt, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        if operation == Cast::Trunc
                            && destination == 16
                            && emit::native_f16_ext_on()
                            && let V::Inst(instruction) = x
                            && let Op::Bin(Bin::And, lhs, rhs, _) =
                                self.insts[instruction as usize].op
                        {
                            let inner = if self.int_k(rhs) == Some((32, 0xFFFF)) {
                                Some(lhs)
                            } else if self.int_k(lhs) == Some((32, 0xFFFF)) {
                                Some(rhs)
                            } else {
                                None
                            };
                            if let Some(inner) = inner {
                                self.insts[number as usize].op = Op::Cast(Cast::Trunc, inner);
                                *modified = true;
                                return None;
                            }
                        }
                        if f16_intrinsic
                            && operation == Cast::Trunc
                            && destination == 16
                            && let V::Inst(instruction) = x
                            && let Op::Bin(Bin::Or | Bin::Xor | Bin::Add, low, high, _) =
                                self.insts[instruction as usize].op
                        {
                            if let V::Inst(si) = high
                                && let Op::Bin(Bin::Shl, _, sh, _) = self.insts[si as usize].op
                                && self.int_k(sh).is_some_and(|(_, k)| k >= 16)
                            {
                                self.insts[number as usize].op = Op::Cast(Cast::Trunc, low);
                                *modified = true;
                                return None;
                            }
                            if let V::Inst(si) = low
                                && let Op::Bin(Bin::Shl, _, sh, _) = self.insts[si as usize].op
                                && self.int_k(sh).is_some_and(|(_, k)| k >= 16)
                            {
                                self.insts[number as usize].op = Op::Cast(Cast::Trunc, high);
                                *modified = true;
                                return None;
                            }
                        }
                        if f16_intrinsic
                            && operation == Cast::Trunc
                            && destination == 16
                            && let Some(low) = self.strip_high_16_half(x)
                        {
                            self.insts[number as usize].op = Op::Cast(Cast::Trunc, low);
                            *modified = true;
                            return None;
                        }
                        if f16_intrinsic
                            && operation == Cast::Trunc
                            && destination == 16
                            && let V::Inst(instruction) = x
                            && let Op::Bin(Bin::LShr, source, sh, _) =
                                self.insts[instruction as usize].op
                            && self.int_k(sh).is_some_and(|(_, k)| k == 16)
                        {
                            if let Some((_, high)) = self.split_packed_halves(source) {
                                self.insts[number as usize].op = Op::Cast(Cast::Trunc, high);
                                *modified = true;
                                return None;
                            }
                            if let V::Inst(si) = source
                                && let Op::Bin(Bin::Shl, high, sh2, _) = self.insts[si as usize].op
                                && self.int_k(sh2).is_some_and(|(_, k)| k == 16)
                            {
                                self.insts[number as usize].op = Op::Cast(Cast::Trunc, high);
                                *modified = true;
                                return None;
                            }
                        }
                        None
                    }
                    Cast::FpTrunc
                        if f16_intrinsic && matches!(self.types[ty.0 as usize], TypeDef::Half) =>
                    {
                        if let Some((Cast::FpExt, h)) = through
                            && self.type_of(h) == ty
                            && self.is_quiet_half(h)
                        {
                            return Some(h);
                        }
                        if let V::Const(c) = x
                            && let Const::Float(bit_pattern) = self.consts[c as usize].1
                        {
                            return Some(self.f16(lower::half_bits(bit_pattern, false) as u16));
                        }
                        None
                    }
                    _ => None,
                }
            }
            Op::Extract(V::Inst(agg), index) => {
                if let Op::Call(f, _) = &self.insts[agg as usize].op
                    && self.funcs[*f as usize].name == "dx.op.waveActiveBallot"
                {
                    let mw = lower::host_max_wave();
                    if (mw > 0 && mw <= 32 && index >= 1) || (mw > 0 && mw <= 64 && index >= 2) {
                        return Some(self.k(ty, 32, 0));
                    }
                }
                None
            }
            Op::Call(f, ref arguments) => {
                let name = self.funcs[f as usize].name.as_str();
                // Every defined quad read sees the same literal, including on helper lanes.
                if self.pixel
                    && let &[opcode, value @ V::Const(identifier), selector] = arguments.as_slice()
                    && self.type_of(value) == ty
                {
                    let kind = &self.consts[identifier as usize].1;
                    let valid = match (name, kind) {
                        ("dx.op.quadOp.i32", Const::Int(_))
                        | ("dx.op.quadOp.f32", Const::Float(_)) => {
                            self.int_k(opcode) == Some((32, 123))
                                && matches!(self.int_k(selector), Some((8, 0..=2)))
                        }
                        ("dx.op.quadReadLaneAt.i32", Const::Int(_))
                        | ("dx.op.quadReadLaneAt.f32", Const::Float(_)) => {
                            self.int_k(opcode) == Some((32, 122))
                                && matches!(self.int_k(selector), Some((32, 0..=3)))
                        }
                        _ => false,
                    };
                    if valid && !crate::emit::by_hash::keep_literal_quad_reads() {
                        self.folded_quad_zero |= matches!(kind, Const::Int(0) | Const::Float(0));
                        return Some(value);
                    }
                }
                if f16_intrinsic && name == "dx.op.legacyF16ToF32" && arguments.len() == 2 {
                    if let Some(h) = self.unwrap_low_half(arguments[1]) {
                        self.insts[number as usize].op = Op::Cast(Cast::FpExt, h);
                        *modified = true;
                    }
                    return None;
                }
                if name == "dx.op.unaryBits.i32"
                    && let [operation_v, x] = arguments.as_slice()
                    && let Some((32, operation_code @ (31 | 32))) = self.int_k(*operation_v)
                    && let Some((32, kx)) = self.int_k(*x)
                {
                    let resource = match operation_code {
                        31 => u64::from((kx as u32).count_ones()),
                        32 => {
                            let k32 = kx as u32;
                            if k32 == 0 {
                                u64::from(u32::MAX)
                            } else {
                                u64::from(k32.trailing_zeros())
                            }
                        }
                        _ => unreachable!(),
                    };
                    return Some(self.k(ty, 32, resource));
                }
                if name == "dx.op.unary.i32"
                    && let [operation_v, x] = arguments.as_slice()
                    && self.int_k(*operation_v) == Some((32, 30))
                    && let Some((32, kx)) = self.int_k(*x)
                {
                    return Some(self.k(ty, 32, u64::from((kx as u32).reverse_bits())));
                }
                if name == "dx.op.binary.f32"
                    && let [operation_v, left, right] = arguments.as_slice()
                    && let Some((32, operation_code @ (35 | 36))) = self.int_k(*operation_v)
                {
                    let (left, right) = (*left, *right);
                    if let (Some(ka), Some(kb)) = (self.float_k(left), self.float_k(right))
                        && ka.is_finite()
                        && kb.is_finite()
                        && !(ka == 0.0 && kb == 0.0 && ka.to_bits() != kb.to_bits())
                    {
                        let resource = if operation_code == 35 {
                            ka.max(kb)
                        } else {
                            ka.min(kb)
                        };
                        return Some(self.f32(resource.to_bits()));
                    }
                    if left == right && self.bounded(left, 12).is_some() {
                        return Some(left);
                    }
                    // Exact range-redundant FMax/FMin elimination:
                    // - `FMax(x, k)` with finite `k < 0` and `|x| <= 2^e < |k|` -> `x`
                    // - `FMin(x, k)` with finite `k > 0` and `|x| <= 2^e < k` -> `x`
                    for (variable, kv) in [(left, right), (right, left)] {
                        if let Some(k) = self.float_k(kv)
                            && k.is_finite()
                            && k != 0.0
                            && ((operation_code == 35 && k < 0.0)
                                || (operation_code == 36 && k > 0.0))
                            && let Some(e) = self.bounded(variable, 12)
                            && 2.0f32.powf(e) < k.abs()
                        {
                            return Some(variable);
                        }
                    }
                    let same_operation = |v: V| -> Option<(V, V)> {
                        let V::Inst(instruction) = v else { return None };
                        let Op::Call(vf, vargs) = &self.insts[instruction as usize].op else {
                            return None;
                        };
                        if self.funcs[*vf as usize].name == "dx.op.binary.f32"
                            && let [vop, va, vb] = vargs.as_slice()
                            && self.int_k(*vop) == Some((32, operation_code))
                        {
                            Some((*va, *vb))
                        } else {
                            None
                        }
                    };
                    if let Some((ia, ib)) = same_operation(left)
                        && (ia == right || ib == right)
                    {
                        return Some(left);
                    }
                    if let Some((ia, ib)) = same_operation(right)
                        && (ia == left || ib == left)
                    {
                        return Some(right);
                    }
                    for (nested, outer_k_v) in [(left, right), (right, left)] {
                        if let Some(k2) = self.float_k(outer_k_v)
                            && k2.is_finite()
                            && let Some((ia, ib)) = same_operation(nested)
                        {
                            for (inner_x, inner_k_v) in [(ia, ib), (ib, ia)] {
                                if let Some(k1) = self.float_k(inner_k_v)
                                    && k1.is_finite()
                                    && !(k1 == 0.0 && k2 == 0.0 && k1.to_bits() != k2.to_bits())
                                {
                                    let merged_k = if operation_code == 35 {
                                        k1.max(k2)
                                    } else {
                                        k1.min(k2)
                                    };
                                    let kv = self.f32(merged_k.to_bits());
                                    if let Op::Call(_, ref mut mut_arguments) =
                                        self.insts[number as usize].op
                                    {
                                        mut_arguments[1] = inner_x;
                                        mut_arguments[2] = kv;
                                        *modified = true;
                                    }
                                    return None;
                                }
                            }
                        }
                    }
                }
                if name == "dx.op.tertiary.f32"
                    && let [operation_v, left, right, c] = arguments.as_slice()
                    && self.int_k(*operation_v) == Some((32, 46))
                    && let (Some(ka), Some(kb), Some(kc)) =
                        (self.float_k(*left), self.float_k(*right), self.float_k(*c))
                    && ka.is_finite()
                    && kb.is_finite()
                    && kc.is_finite()
                {
                    let resource = ka.mul_add(kb, kc);
                    if resource != 0.0
                        || ((ka.is_sign_negative() ^ kb.is_sign_negative())
                            == kc.is_sign_negative())
                    {
                        return Some(self.f32(resource.to_bits()));
                    }
                }
                if name == "dx.op.binary.i32"
                    && let [operation_v, left, right] = arguments.as_slice()
                    && let Some((32, operation_code @ 37..=40)) = self.int_k(*operation_v)
                {
                    let (opcode, left, right) = (*operation_v, *left, *right);
                    if left == right {
                        return Some(left);
                    }
                    let (ka, kb) = (
                        self.int_k(left).map(|item| item.1),
                        self.int_k(right).map(|item| item.1),
                    );
                    if let (Some(x), Some(y)) = (ka, kb) {
                        let resource = match operation_code {
                            37 => signed(32, x).max(signed(32, y)) as u32 as u64,
                            38 => signed(32, x).min(signed(32, y)) as u32 as u64,
                            39 => (x as u32).max(y as u32) as u64,
                            _ => (x as u32).min(y as u32) as u64,
                        };
                        return Some(self.k(ty, 32, resource));
                    }
                    match operation_code {
                        40 => {
                            let (variable, k) = match (ka, kb) {
                                (None, Some(k)) => (left, k as u32),
                                (Some(k), None) => (right, k as u32),
                                _ => return None,
                            };
                            if k == 0 {
                                return Some(self.i32(0));
                            }
                            if k == u32::MAX {
                                return Some(variable);
                            }
                            if let V::Inst(vid) = variable {
                                match &self.insts[vid as usize].op {
                                    Op::Call(f2, args2)
                                        if *f2 == f
                                            && args2.len() == 3
                                            && self.int_k(args2[0]) == Some((32, 40)) =>
                                    {
                                        let (a2, b2) = (args2[1], args2[2]);
                                        let inner = match (self.int_k(a2), self.int_k(b2)) {
                                            (None, Some((_, k1))) => Some((a2, k1 as u32)),
                                            (Some((_, k1)), None) => Some((b2, k1 as u32)),
                                            _ => None,
                                        };
                                        if let Some((base, k1)) = inner {
                                            if k1 <= k {
                                                return Some(variable);
                                            }
                                            let kc = self.i32(k);
                                            self.insts[number as usize].op =
                                                Op::Call(f, vec![opcode, base, kc]);
                                            *modified = true;
                                        }
                                    }
                                    Op::Bin(Bin::And, x, y, 0) => {
                                        let m = match (self.int_k(*x), self.int_k(*y)) {
                                            (None, Some((_, m))) | (Some((_, m)), None) => {
                                                Some(m as u32)
                                            }
                                            _ => None,
                                        };
                                        if m.is_some_and(|this_value| this_value <= k) {
                                            return Some(variable);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            return None;
                        }
                        39 => {
                            return match (ka, kb) {
                                (None, Some(0)) => Some(left),
                                (Some(0), None) => Some(right),
                                (None, Some(k)) if k as u32 == u32::MAX => Some(right),
                                (Some(k), None) if k as u32 == u32::MAX => Some(left),
                                _ => None,
                            };
                        }
                        _ => {}
                    }
                }
                if name == "dx.op.unaryBits.i32"
                    && let [operation_v, x] = arguments.as_slice()
                    && self.int_k(*operation_v) == Some((32, 31))
                {
                    let extract_low_mask_shift = |val: V| -> Option<V> {
                        let V::Inst(sub_i) = val else { return None };
                        let Op::Bin(Bin::Sub, shl_v, one_v, _) = self.insts[sub_i as usize].op
                        else {
                            return None;
                        };
                        if self.int_k(one_v) != Some((32, 1)) {
                            return None;
                        }
                        let V::Inst(shl_i) = shl_v else { return None };
                        let Op::Bin(Bin::Shl, one2_v, sh_v, _) = self.insts[shl_i as usize].op
                        else {
                            return None;
                        };
                        (self.int_k(one2_v) == Some((32, 1))).then_some(sh_v)
                    };
                    if let Some(sh_v) = extract_low_mask_shift(*x) {
                        if let V::Inst(sh_i) = sh_v
                            && let Op::Bin(Bin::And, _, m31, _) = self.insts[sh_i as usize].op
                            && self.int_k(m31) == Some((32, 31))
                        {
                            return Some(sh_v);
                        }
                        if self.u32_upper_bound(sh_v, 4) < 32 {
                            return Some(sh_v);
                        }
                    }
                }
                let mut rewrite_select = None;
                if name == "dx.op.unaryBits.i32"
                    && let [operation_v, x] = arguments.as_slice()
                    && self.int_k(*operation_v) == Some((32, 31))
                    && let V::Inst(sel_i) = *x
                    && let Op::Select(condition, t, f) = self.insts[sel_i as usize].op
                    && let V::Inst(cmp_i) = condition
                    && let Op::Cmp(p, below, k32) = self.insts[cmp_i as usize].op
                    && self.int_k(k32) == Some((32, 32))
                {
                    let matches_low_mask = |val: V| -> bool {
                        let V::Inst(sub_i) = val else { return false };
                        let Op::Bin(Bin::Sub, shl_v, one_v, _) = self.insts[sub_i as usize].op
                        else {
                            return false;
                        };
                        if self.int_k(one_v) != Some((32, 1)) {
                            return false;
                        }
                        let V::Inst(shl_i) = shl_v else { return false };
                        let Op::Bin(Bin::Shl, one2_v, sh_v, _) = self.insts[shl_i as usize].op
                        else {
                            return false;
                        };
                        if self.int_k(one2_v) != Some((32, 1)) {
                            return false;
                        }
                        if sh_v == below {
                            return true;
                        }
                        let V::Inst(and_i) = sh_v else { return false };
                        let Op::Bin(Bin::And, b2, m31, _) = self.insts[and_i as usize].op else {
                            return false;
                        };
                        if self.int_k(m31) != Some((32, 31)) {
                            return false;
                        }
                        if b2 == below {
                            return true;
                        }
                        // Nested bitmask folding turns `(x & m) & 31` into `x & 31` when `(m & 31) == 31`.
                        if let V::Inst(instruction) = below
                            && let Op::Bin(Bin::And, base, m, _) =
                                self.insts[instruction as usize].op
                        {
                            (base == b2 && self.int_k(m).is_some_and(|(_, mk)| (mk & 31) == 31))
                                || (m == b2
                                    && self.int_k(base).is_some_and(|(_, mk)| (mk & 31) == 31))
                        } else {
                            false
                        }
                    };
                    if p == pred::IUGE
                        && self.int_k(t) == Some((32, 0xffff_ffff))
                        && matches_low_mask(f)
                    {
                        rewrite_select = Some(Op::Select(condition, k32, below));
                    } else if p == pred::IULT
                        && self.int_k(f) == Some((32, 0xffff_ffff))
                        && matches_low_mask(t)
                    {
                        rewrite_select = Some(Op::Select(condition, below, k32));
                    }
                }
                if let Some(operation) = rewrite_select {
                    self.insts[number as usize].op = operation;
                    *modified = true;
                    return None;
                }
                if name == "dx.op.createHandleFromHeap"
                    && let Some(&index) = arguments.get(1)
                    && let Some(&argument) = arguments.get(3)
                    && self.int_k(argument) == Some((1, 1))
                    && self.is_wave_uniform_handle_index(index)
                {
                    let f_false = self.bool(false);
                    if let Op::Call(_, ref mut mut_arguments) = self.insts[number as usize].op {
                        mut_arguments[3] = f_false;
                        *modified = true;
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn is_wave_uniform_handle_index(&self, v: V) -> bool {
        if self.int_k(v).is_some() {
            return true;
        }
        let V::Inst(instruction) = v else {
            return false;
        };
        let Op::Call(f, _) = &self.insts[instruction as usize].op else {
            return false;
        };
        self.funcs[*f as usize].name == "dx.op.waveReadLaneFirst.i32"
    }

    #[cfg(test)]
    fn oracle_heap_indices(&self) {
        use super::uniform_analysis::{Level, Scope, oracle};
        if !oracle::armed() {
            return;
        }
        let reached = self.reached();
        let mut sites = Vec::new();
        for (this_index, block) in self.blocks.iter().enumerate() {
            if !reached[this_index] {
                continue;
            }
            for &item in &block.body {
                if let Op::Call(f, arguments) = &self.insts[item as usize].op
                    && self.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
                    && arguments
                        .get(3)
                        .is_some_and(|&argument| self.int_k(argument) == Some((1, 1)))
                    && let Some(&index) = arguments.get(1)
                {
                    sites.push((index, this_index, self.is_wave_uniform_handle_index(index)));
                }
            }
        }
        oracle::sites(
            self,
            Scope::plain(),
            "is_wave_uniform_handle_index",
            Level::Wave,
            &sites,
        );
    }

    /// Whether `v` is a `Const::Undef`.
    fn is_undef(&self, v: V) -> bool {
        matches!(v, V::Const(i) if self.consts[i as usize].1 == Const::Undef)
    }

    /// Rewrites single-use `select i1 (c, a, and(a, b))` into `and(a, or(c, b))`
    /// and `select i1 (c, or(a, b), a)` into `or(a, and(c, b))` in place (2 -> 2
    /// ops, zero new allocations) when the inner `and`/`or` is in the same block
    /// and `c` dominates it, unlocking `FACTS` `learn(And/Or)` and CSE.
    fn factor_select_i1(&mut self) -> bool {
        let n_instructions = self.insts.len();
        if self.blocks.is_empty() || n_instructions == 0 {
            return false;
        }
        let reached = self.reached();
        let mut use_count = vec![0u32; n_instructions];
        for block in &self.blocks {
            for &identifier in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(source) = v {
                        use_count[source as usize] = use_count[source as usize].saturating_add(1);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = block.term {
                use_count[c as usize] = use_count[c as usize].saturating_add(1);
            }
        }
        let mut definition_block = vec![usize::MAX; n_instructions];
        let mut definition_position = vec![0usize; n_instructions];
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &item in &block.phis {
                definition_block[item as usize] = index;
                definition_position[item as usize] = 0;
            }
            for (this_index, &identifier) in block.body.iter().enumerate() {
                definition_block[identifier as usize] = index;
                definition_position[identifier as usize] = this_index + 1;
            }
        }

        let mut mutated = vec![false; n_instructions];
        let mut modified = false;

        for index in 0..self.blocks.len() {
            if !reached[index] {
                continue;
            }
            let body_length = self.blocks[index].body.len();
            for idx in 0..body_length {
                let identifier = self.blocks[index].body[idx];
                let type_id = self.insts[identifier as usize].ty;
                if mutated[identifier as usize] || self.int_bits(type_id) != Some(1) {
                    continue;
                }
                let Op::Select(c, t, f) = self.insts[identifier as usize].op else {
                    continue;
                };
                if self.is_undef(c)
                    || self.int_k(c).is_some()
                    || self.is_undef(t)
                    || self.is_undef(f)
                {
                    continue;
                }
                let c_doms_u = |u: u32| -> bool {
                    match c {
                        V::Inst(cid) => {
                            let cb = definition_block[cid as usize];
                            if cb == usize::MAX {
                                false
                            } else if cb == index {
                                definition_position[cid as usize] < definition_position[u as usize]
                            } else {
                                true
                            }
                        }
                        _ => true,
                    }
                };

                // Pattern 1: `select(c, a, u)` where single-use `u = and(a, b)` ->
                // `u = or(c, b)`, `id = and(a, u)`.
                if let V::Inst(instruction) = f
                    && instruction != identifier
                    && use_count[instruction as usize] == 1
                    && !mutated[instruction as usize]
                    && definition_block[instruction as usize] == index
                    && self.insts[instruction as usize].ty == type_id
                    && c_doms_u(instruction)
                    && let Op::Bin(Bin::And, x, y, _) = self.insts[instruction as usize].op
                {
                    let another = if x == t {
                        Some(y)
                    } else if y == t {
                        Some(x)
                    } else {
                        None
                    };
                    if let Some(another) = another
                        && !self.is_undef(another)
                    {
                        self.insts[instruction as usize].op = Op::Bin(Bin::Or, c, another, 0);
                        self.insts[identifier as usize].op =
                            Op::Bin(Bin::And, t, V::Inst(instruction), 0);
                        mutated[instruction as usize] = true;
                        mutated[identifier as usize] = true;
                        modified = true;
                        continue;
                    }
                }

                // Pattern 2: `select(c, u, a)` where single-use `u = or(a, b)` ->
                // `u = and(c, b)`, `id = or(a, u)`.
                if let V::Inst(instruction) = t
                    && instruction != identifier
                    && use_count[instruction as usize] == 1
                    && !mutated[instruction as usize]
                    && definition_block[instruction as usize] == index
                    && self.insts[instruction as usize].ty == type_id
                    && c_doms_u(instruction)
                    && let Op::Bin(Bin::Or, x, y, _) = self.insts[instruction as usize].op
                {
                    let another = if x == f {
                        Some(y)
                    } else if y == f {
                        Some(x)
                    } else {
                        None
                    };
                    if let Some(another) = another
                        && !self.is_undef(another)
                    {
                        self.insts[instruction as usize].op = Op::Bin(Bin::And, c, another, 0);
                        self.insts[identifier as usize].op =
                            Op::Bin(Bin::Or, f, V::Inst(instruction), 0);
                        mutated[instruction as usize] = true;
                        mutated[identifier as usize] = true;
                        modified = true;
                    }
                }
            }
        }
        modified
    }

    /// Whether `v` is a raw load from the host `SLOT_SHIFTS` table or decoded
    /// from `t252` bits `29..30` via `(entry >> 27) & 12` (values are always `0|4|8|12`).
    pub(super) fn is_slot_shifts_val(&self, mut v: V) -> bool {
        if let V::Inst(instruction) = v
            && let Op::Bin(Bin::And, left, right, _) = self.insts[instruction as usize].op
        {
            let another = if self.int_k(right) == Some((32, 12)) {
                Some(left)
            } else if self.int_k(left) == Some((32, 12)) {
                Some(right)
            } else {
                None
            };
            if let Some(V::Inst(sh)) = another
                && let Op::Bin(Bin::LShr, _, sh_amt, _) = self.insts[sh as usize].op
                && self.int_k(sh_amt) == Some((32, 27))
            {
                return true;
            }
        }
        if let V::Inst(instruction) = v
            && let Op::Cast(Cast::Bitcast, nested) = self.insts[instruction as usize].op
        {
            v = nested;
        }
        let V::Inst(ex_id) = v else { return false };
        let Op::Extract(V::Inst(load_id), 0) = self.insts[ex_id as usize].op else {
            return false;
        };
        let Op::Call(f, arguments) = &self.insts[load_id as usize].op else {
            return false;
        };
        let fname = self.funcs[*f as usize].name.as_str();
        if fname != "dx.op.rawBufferLoad.f32" && fname != "dx.op.rawBufferLoad.i32" {
            return false;
        }
        let Some(&V::Inst(h_id)) = arguments.get(1) else {
            return false;
        };
        let Op::Call(af, aargs) = &self.insts[h_id as usize].op else {
            return false;
        };
        if self.funcs[*af as usize].name != "dx.op.annotateHandle" {
            return false;
        }
        let Some(&V::Inst(c_id)) = aargs.get(1) else {
            return false;
        };
        let Op::Call(cf, cargs) = &self.insts[c_id as usize].op else {
            return false;
        };
        if self.funcs[*cf as usize].name != "dx.op.createHandleFromBinding" {
            return false;
        }
        let Some(&V::Const(bind_c)) = cargs.get(1) else {
            return false;
        };
        let Const::Aggregate(pieces) = &self.consts[bind_c as usize].1 else {
            return false;
        };
        let [lower, upper, space, category] = pieces.as_slice() else {
            return false;
        };
        self.int_k(V::Const(*lower)) == Some((32, u64::from(SLOT_SHIFTS)))
            && self.int_k(V::Const(*upper)) == Some((32, u64::from(SLOT_SHIFTS)))
            && self.int_k(V::Const(*space)) == Some((32, u64::from(ROOT_CBV_SPACE)))
            && self.int_k(V::Const(*category)) == Some((8, 0))
    }

    /// Merges contiguous non-overlapping raw-buffer SRV `rawBufferLoad` calls in
    /// the same block and memory region (up to 4 dwords, `mask = 1/3/7`) into a
    /// single wide load placed at the earliest load in the run.
    fn coalesce_raw_loads(&mut self) -> bool {
        self.coalesce_checked(false)
    }

    // After scheduling, keep the complete shifted SSA base. Peeling a slot
    // shift here can hide out-of-order 3+1 and 1+1+2 runs. Never fill a gap
    // or cross a clamp in the late pass.
    fn coalesce_checked(&mut self, late: bool) -> bool {
        let mut replacement_extract: HashMap<(u32, u32), (V, u32)> = HashMap::default();
        let mut only_extract_uses = vec![true; self.insts.len()];
        for block in &self.blocks {
            for &item in &block.phis {
                for_each_operand(&self.insts[item as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        only_extract_uses[instruction as usize] = false;
                    }
                });
            }
            for &identifier in &block.body {
                if let Op::Extract(v @ V::Inst(_), lane @ 0..=3) =
                    self.insts[identifier as usize].op
                    && (!late
                        || self
                            .raw_read_args(v)
                            .is_some_and(|(_, _, width)| lane < width))
                {
                    continue;
                }
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(source) = v {
                        only_extract_uses[source as usize] = false;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(identifier), _, _)) = block.term {
                only_extract_uses[identifier as usize] = false;
            }
        }
        let effects = self.effects();
        let i32_ty = self.int(32);
        let mut definition_block = vec![usize::MAX; self.insts.len()];
        let mut definition_position = vec![usize::MAX; self.insts.len()];
        for (this_index, block) in self.blocks.iter().enumerate() {
            for &item in &block.phis {
                definition_block[item as usize] = this_index;
            }
            for (position, &identifier) in block.body.iter().enumerate() {
                definition_block[identifier as usize] = this_index;
                definition_position[identifier as usize] = position;
            }
        }
        let is_before = |v: V, number: usize, position: usize| -> bool {
            let V::Inst(instruction) = v else {
                return true;
            };
            (instruction as usize) < definition_block.len()
                && (definition_block[instruction as usize] != number
                    || definition_position[instruction as usize] < position)
        };

        #[derive(Clone, Copy)]
        struct Candidate {
            pos: usize,
            inst: u32,
            handle: V,
            shift: Option<V>,
            base: Option<V>,
            off: u32,
            width: u32,
            addr: V,
            clamped: bool,
        }

        let mut any_changed = false;
        let number_blocks = self.blocks.len();
        for this_index in 0..number_blocks {
            let body_length = self.blocks[this_index].body.len();
            let mut region_id = 0usize;
            let mut by_key_order: Vec<(usize, V, Option<V>, Option<V>, u32)> = Vec::new();
            let mut by_key: HashMap<(usize, V, Option<V>, Option<V>, u32), Vec<Candidate>> =
                HashMap::default();
            for position in 0..body_length {
                let identifier = self.blocks[this_index].body[position];
                if self.class(&effects, identifier) == Effect::Writes {
                    region_id += 1;
                    continue;
                }
                let Some((f, arguments, _)) = self.raw_srv_load(identifier) else {
                    continue;
                };
                if late
                    && !matches!(
                        self.func_name(f),
                        "dx.op.rawBufferLoad.f32" | "dx.op.rawBufferLoad.i32"
                    )
                {
                    continue;
                }
                if !only_extract_uses[identifier as usize] {
                    continue;
                }
                let [_, raw_handle, index, elem_off, mask_v, align_v] = arguments else {
                    continue;
                };
                if !matches!(
                    elem_off,
                    V::Const(c) if matches!(self.consts[*c as usize].1, Const::Undef)
                ) {
                    continue;
                }
                if self.int_k(*align_v) != Some((32, 4)) {
                    continue;
                }
                let Some((8, mask_bits)) = self.int_k(*mask_v) else {
                    continue;
                };
                let width = match mask_bits {
                    1 => 1,
                    3 => 2,
                    7 => 3,
                    _ => continue,
                };
                // Peel outer `Shader::bound` `UMin(x, >= 0x7FFF_FFC0)` without discarding
                // tighter bounds like `CONSTANTS_REACH` (`0x7FFF_0000`).
                let peel_outer_umin = |mut v: V| -> (V, bool) {
                    let mut peeled = false;
                    for _ in 0..4 {
                        if let V::Inst(instruction) = v
                            && let Op::Call(cf, cargs) = &self.insts[instruction as usize].op
                            && self.funcs[*cf as usize].name == "dx.op.binary.i32"
                            && cargs.len() == 3
                            && self.int_k(cargs[0]) == Some((32, 40))
                        {
                            if self
                                .int_k(cargs[2])
                                .is_some_and(|(_, lim)| lim >= 0x7FFF_FFC0)
                            {
                                v = cargs[1];
                                peeled = true;
                                continue;
                            }
                            if self
                                .int_k(cargs[1])
                                .is_some_and(|(_, lim)| lim >= 0x7FFF_FFC0)
                            {
                                v = cargs[2];
                                peeled = true;
                                continue;
                            }
                        }
                        break;
                    }
                    (v, peeled)
                };
                let (peeled, mut clamped) = if late {
                    (*index, false)
                } else {
                    peel_outer_umin(*index)
                };
                let Some((nested, c1)) = self.raw_addr_base_offset(peeled) else {
                    continue;
                };
                let (shift, base, off) = match nested {
                    _ if late => (None, nested, c1),
                    None => (None, None, c1),
                    Some(u) if self.is_slot_shifts_val(u) => (Some(u), None, c1),
                    Some(u) => {
                        let sh_split = if let V::Inst(instruction) = u
                            && let Op::Bin(Bin::Add, x, y, _) = self.insts[instruction as usize].op
                        {
                            if self.is_slot_shifts_val(y) {
                                Some((y, peel_outer_umin(x)))
                            } else if self.is_slot_shifts_val(x) {
                                Some((x, peel_outer_umin(y)))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some((sh, (remainder, rest_clamped))) = sh_split {
                            clamped |= rest_clamped;
                            if let Some((base, c2)) = self.raw_addr_base_offset(remainder)
                                && let Some(total_c) = c1.checked_add(c2)
                            {
                                (Some(sh), base, total_c)
                            } else {
                                (Some(sh), Some(remainder), c1)
                            }
                        } else {
                            (None, Some(u), c1)
                        }
                    }
                };
                if base.is_some() && off >= 0x1000_0000 {
                    continue;
                }
                let lookup_key = (region_id, *raw_handle, shift, base, f);
                by_key
                    .entry(lookup_key)
                    .or_insert_with(|| {
                        by_key_order.push(lookup_key);
                        Vec::new()
                    })
                    .push(Candidate {
                        pos: position,
                        inst: identifier,
                        handle: *raw_handle,
                        shift,
                        base,
                        off,
                        width,
                        addr: *index,
                        clamped,
                    });
            }
            if by_key.is_empty() {
                continue;
            }
            let mut removed = vec![false; body_length];
            let mut insertions: Vec<(usize, u32)> = Vec::new();
            for lookup_key in by_key_order {
                let Some(mut cands) = by_key.remove(&lookup_key) else {
                    continue;
                };
                let (_, _, shift, base, _) = lookup_key;
                if cands.len() < 2 {
                    continue;
                }
                let shift_slack = if shift.is_some() { 12u64 } else { 0 };
                cands.sort_by_key(|cand| (cand.off, Reverse(cand.width), cand.pos));
                let mut i = 0;
                while i < cands.len() {
                    let run_start = cands[i].off;
                    if !run_start.is_multiple_of(4) {
                        i += 1;
                        continue;
                    }
                    let mut run = vec![cands[i]];
                    let begin = u64::from(run_start);
                    let mut current_end = begin + 4 * u64::from(cands[i].width);
                    let mut j = i + 1;
                    while j < cands.len() && current_end - begin < 16 {
                        let off = u64::from(cands[j].off);
                        let new_end = off + 4 * u64::from(cands[j].width);
                        let gap = if late { 0 } else { 4 };
                        if off >= current_end
                            && off <= current_end + gap
                            && (off - begin).is_multiple_of(4)
                            && new_end - begin <= 16
                        {
                            current_end = new_end;
                            run.push(cands[j]);
                            j += 1;
                        } else if off < current_end {
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    let total_dwords = ((current_end - begin) / 4) as u32;
                    let span = 4 * (total_dwords - 1);
                    let no_wrap = match base {
                        Some(this_base) if late => {
                            let high = self.unsigned_max(this_base, 32, 8).min(u64::from(
                                self.u32_max_bound(this_base, 8).unwrap_or(u32::MAX),
                            ));
                            high + begin + u64::from(span) <= RAW_RUN_LIMIT
                        }
                        None => self.raw_run_in_range(None, run_start, span, shift_slack),
                        Some(bv) => {
                            self.raw_run_in_range(Some(bv), run_start, span, shift_slack)
                                || (shift.is_none()
                                    && !run.iter().any(|this_run| this_run.clamped)
                                    && {
                                        let tz = self.even_low_bits(bv, 8).min(4);
                                        tz >= 2 && {
                                            let alignment = 1u32 << tz;
                                            (run_start & (alignment - 1)) + span < alignment
                                        }
                                    })
                        }
                    };
                    if run.len() < 2 || !no_wrap {
                        i += 1;
                        continue;
                    }
                    i = j;
                    let first_position = run.iter().map(|this_run| this_run.pos).min().unwrap();
                    let minimum_cand = run[0];
                    if !is_before(minimum_cand.handle, this_index, first_position) {
                        continue;
                    }
                    if let Some(base) = minimum_cand.base
                        && !is_before(base, this_index, first_position)
                    {
                        continue;
                    }
                    if let Some(sh) = minimum_cand.shift
                        && !is_before(sh, this_index, first_position)
                    {
                        continue;
                    }
                    let wide_mask = self.i8(((1u32 << total_dwords) - 1) as u8);
                    let wide_address = if is_before(minimum_cand.addr, this_index, first_position) {
                        minimum_cand.addr
                    } else if minimum_cand.shift.is_none()
                        && let Some(base) = minimum_cand.base
                    {
                        if minimum_cand.off == 0 {
                            base
                        } else {
                            let off_c = self.i32(minimum_cand.off);
                            let add_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i32_ty,
                                op: Op::Bin(Bin::Add, base, off_c, 0),
                            });
                            insertions.push((first_position, add_id));
                            V::Inst(add_id)
                        }
                    } else {
                        continue;
                    };

                    if let Op::Call(_, ref mut arguments) =
                        self.insts[minimum_cand.inst as usize].op
                    {
                        arguments[2] = wide_address;
                        arguments[4] = wide_mask;
                    }
                    if minimum_cand.pos != first_position {
                        removed[minimum_cand.pos] = true;
                        insertions.push((first_position, minimum_cand.inst));
                    }
                    let wide_v = V::Inst(minimum_cand.inst);
                    for item in &run {
                        let lane_base = (item.off - run_start) / 4;
                        if item.inst != minimum_cand.inst {
                            removed[item.pos] = true;
                        }
                        for this_item in 0..item.width {
                            let target_lane = lane_base + this_item;
                            if !(item.inst == minimum_cand.inst && target_lane == this_item) {
                                replacement_extract
                                    .insert((item.inst, this_item), (wide_v, target_lane));
                            }
                        }
                    }
                    any_changed = true;
                }
            }
            if !removed.iter().any(|&this_removed| this_removed) && insertions.is_empty() {
                continue;
            }
            insertions.sort_by_key(|&(position, _)| position);
            let old_body = mem::take(&mut self.blocks[this_index].body);
            let mut new_body = Vec::with_capacity(old_body.len() + insertions.len());
            let mut instruction_it = insertions.into_iter().peekable();
            for (position, identifier) in old_body.into_iter().enumerate() {
                while let Some(&(instruction_position, instruction_id)) = instruction_it.peek()
                    && instruction_position == position
                {
                    new_body.push(instruction_id);
                    instruction_it.next();
                }
                if !removed[position] {
                    new_body.push(identifier);
                }
            }
            for (_, instruction_id) in instruction_it {
                new_body.push(instruction_id);
            }
            self.blocks[this_index].body = new_body;
        }
        if !replacement_extract.is_empty() {
            for instruction in &mut self.insts {
                if let Op::Extract(V::Inst(source), k) = instruction.op
                    && let Some(&(new_v, new_k)) = replacement_extract.get(&(source, k))
                {
                    instruction.op = Op::Extract(new_v, new_k);
                }
            }
        }
        any_changed
    }

    fn raw_addr_base_offset(&self, v: V) -> Option<(Option<V>, u32)> {
        if let Some((32, k)) = self.int_k(v) {
            return Some((None, k as u32));
        }
        if let V::Inst(instruction) = v {
            match &self.insts[instruction as usize].op {
                Op::Bin(Bin::Add, left, right, _) => {
                    if let Some((32, k)) = self.int_k(*right) {
                        return Some((Some(*left), k as u32));
                    }
                    if let Some((32, k)) = self.int_k(*left) {
                        return Some((Some(*right), k as u32));
                    }
                }
                Op::Bin(Bin::Or, left, right, _) => {
                    let (base, k) = if let Some((32, k)) = self.int_k(*right) {
                        (*left, k as u32)
                    } else if let Some((32, k)) = self.int_k(*left) {
                        (*right, k as u32)
                    } else {
                        return Some((Some(v), 0));
                    };
                    if k == 0 || self.low_zero_bits(base) >= (32 - k.leading_zeros()) {
                        return Some((Some(base), k));
                    }
                }
                _ => {}
            }
        }
        Some((Some(v), 0))
    }

    fn low_zero_bits(&self, v: V) -> u32 {
        if let Some((32, k)) = self.int_k(v) {
            return (k as u32).trailing_zeros();
        }
        let V::Inst(instruction) = v else {
            return 0;
        };
        match &self.insts[instruction as usize].op {
            Op::Bin(Bin::Shl, _, s, _) => self.int_k(*s).map_or(0, |(_, k)| k.min(32) as u32),
            Op::Bin(Bin::Mul | Bin::And, left, right, _) => {
                let za = self
                    .int_k(*left)
                    .map_or(0, |(_, k)| (k as u32).trailing_zeros());
                let zb = self
                    .int_k(*right)
                    .map_or(0, |(_, k)| (k as u32).trailing_zeros());
                za.max(zb)
            }
            _ => 0,
        }
    }

    /// What kind of instruction `i` is for merging.
    pub(super) fn class(&self, effects: &[Effect], number: u32) -> Effect {
        match &self.insts[number as usize].op {
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => Effect::Pure,
            Op::Load(load) => {
                // A constant table reads the same whatever is stored.
                let base = match *load {
                    V::Inst(instruction) => match &self.insts[instruction as usize].op {
                        Op::Gep(_, base, _) => *base,
                        _ => *load,
                    },
                    _ => *load,
                };
                match base {
                    V::Global(global) if self.globals[global as usize].init.is_some() => {
                        Effect::Pure
                    }
                    _ => Effect::Reads,
                }
            }
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => Effect::Writes,
            Op::Phi(_) => Effect::Lanes,
            Op::Call(f, _) => {
                if self.is_host_table_read(number) {
                    Effect::Pure
                } else {
                    effects[*f as usize]
                }
            }
        }
    }

    fn key(&self, number: u32) -> Option<Key> {
        let instruction = &self.insts[number as usize];
        Some(match &instruction.op {
            Op::Bin(op, left, right, fmf) => {
                // Integer sums, products and bit operations whichever way
                // round; float ones as written (which NaN an operation of
                // two NaNs gives is the hardware's choice by operand).
                let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && self.int_bits(instruction.ty).is_some();
                let (left, right) = if commutes && right < left {
                    (*right, *left)
                } else {
                    (*left, *right)
                };
                Key::Bin(*op as u8, *fmf, left, right)
            }
            Op::Cast(operation, v) => Key::Cast(*operation as u8, instruction.ty, *v),
            Op::Cmp(p, left, right) => {
                let (p, left, right) = canonical_cmp(*p, *left, *right);
                Key::Cmp(p, left, right)
            }
            Op::Select(c, t, f) => Key::Select(*c, *t, *f),
            Op::Extract(first, n) => Key::Extract(*first, *n),
            Op::Call(f, arguments) => Key::Call(*f, arguments.clone()),
            Op::Gep(type_id, p, index) => Key::Gep(*type_id, *p, index.clone()),
            Op::Load(load) => Key::Load(*load),
            _ => return None,
        })
    }

    // A block inherits its predecessors' last memory definition only when
    // they all agree. An unvisited back edge starts a new region at the
    // header. A write anywhere on a branch (including a barrier or atomic)
    // therefore cuts reuse through the join. Block and instruction IDs use
    // disjoint ranges.
    fn memory_regions(&self, tree: &Tree, writes: impl Fn(u32) -> bool) -> Vec<usize> {
        let block_count = self.blocks.len();
        let mut record: Vec<_> = (0..block_count).collect();
        let mut exit = vec![None; block_count];
        for &item in &tree.order {
            if let Some((&p, remainder)) = tree.preds[item].split_first()
                && let Some(region) = exit[p]
                && remainder
                    .iter()
                    .all(|&this_remainder| exit[this_remainder] == Some(region))
            {
                record[item] = region;
            }
            exit[item] = Some(
                self.blocks[item]
                    .body
                    .iter()
                    .rev()
                    .find(|&&this_body| writes(this_body))
                    .map_or(record[item], |&this_body| block_count + this_body as usize),
            );
        }
        record
    }

    /// For a raw-buffer SRV `dx.op.rawBufferLoad.*` (`ResourceProperties` kind
    /// `11`), returns `(func, args, source_handle)` from `annotateHandle`.
    fn raw_srv_load(&self, number: u32) -> Option<(u32, &[V], V)> {
        let Op::Call(f, arguments) = &self.insts[number as usize].op else {
            return None;
        };
        if !self.funcs[*f as usize]
            .name
            .starts_with("dx.op.rawBufferLoad.")
        {
            return None;
        }
        let V::Inst(raw_handle) = *arguments.get(1)? else {
            return None;
        };
        let Op::Call(annotate, a) = &self.insts[raw_handle as usize].op else {
            return None;
        };
        if self.funcs[*annotate as usize].name != "dx.op.annotateHandle" {
            return None;
        }
        let V::Const(props) = *a.get(2)? else {
            return None;
        };
        let Const::Aggregate(data_words) = &self.consts[props as usize].1 else {
            return None;
        };
        // RawBuffer SRV, no UAV/coherent/ROV flags.
        let source = *a.get(1)?;
        (self.int_k(V::Const(*data_words.first()?)) == Some((32, 11))).then_some((
            *f,
            arguments.as_slice(),
            source,
        ))
    }

    /// Whether the program holds a store to a buffer or an atomic in any
    /// reached block (texture stores change no buffer, and dead blocks cannot store).
    pub(super) fn has_any_buffer_stores(&self) -> bool {
        let everything: Vec<usize> = (0..self.blocks.len()).collect();
        self.stores_to_buffers(&everything)
    }

    pub(super) fn stores_to_buffers(&self, order: &[usize]) -> bool {
        order
            .iter()
            .flat_map(|&this_order| &self.blocks[this_order].body)
            .any(|&item| {
                let Op::Call(f, _) = &self.insts[item as usize].op else {
                    return false;
                };
                let name = self.funcs[*f as usize].name.as_str();
                let name = name.strip_prefix("dx.op.").unwrap_or(name);
                name.starts_with("bufferStore")
                    || name.starts_with("rawBufferStore")
                    || name.starts_with("atomic")
            })
    }

    /// Whether the program holds a store to a texture or an atomic in any reached block.
    fn stores_to_textures(&self, order: &[usize]) -> bool {
        order
            .iter()
            .flat_map(|&this_order| &self.blocks[this_order].body)
            .any(|&item| {
                let Op::Call(f, _) = &self.insts[item as usize].op else {
                    return false;
                };
                let name = self.funcs[*f as usize].name.as_str();
                let name = name.strip_prefix("dx.op.").unwrap_or(name);
                name.starts_with("textureStore") || name.starts_with("atomic")
            })
    }

    /// True if `handle` is an annotated SRV (neither UAV `0x1000` nor ROV `0x2000` bit set).
    fn is_annotated_srv(&self, raw_handle: V) -> bool {
        let V::Inst(instruction) = raw_handle else {
            return false;
        };
        let Op::Call(f, arguments) = &self.insts[instruction as usize].op else {
            return false;
        };
        if self.funcs[*f as usize].name != "dx.op.annotateHandle" {
            return false;
        }
        let Some(&V::Const(props)) = arguments.get(2) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
            return false;
        };
        fields
            .first()
            .and_then(|&field| self.int_k(V::Const(field)))
            .is_some_and(|(_, category)| category & 0x3000 == 0)
    }

    /// Whether `i` is an explicit-coordinate SRV buffer or texture read safe for
    /// region-scoped dominating CSE (excludes implicit-derivative `sample*` calls
    /// and UAV/ROV handles that another wave may mutate).
    fn is_explicit_resource_read(&self, number: u32) -> bool {
        let Op::Call(f, arguments) = &self.insts[number as usize].op else {
            return false;
        };
        let name = self.funcs[*f as usize].name.as_str();
        let short = name.strip_prefix("dx.op.").unwrap_or(name);
        (short.starts_with("rawBufferLoad.")
            || short.starts_with("bufferLoad.")
            || short.starts_with("textureLoad.")
            || short.starts_with("sampleLevel.")
            || short.starts_with("sampleGrad.")
            || short.starts_with("sampleCmpLevelZero.")
            || short.starts_with("textureGather."))
            && arguments
                .get(1)
                .is_some_and(|&argument| self.is_annotated_srv(argument))
    }

    /// [`FIXED`] for textures: when the shader has no texture stores or atomics,
    /// explicit-coordinate reads from annotated SRV textures give identical values
    /// across dominating blocks.
    fn fixed_texture_read(&self, number: u32, no_texture_stores: bool) -> bool {
        if !no_texture_stores {
            return false;
        }
        let Op::Call(f, arguments) = &self.insts[number as usize].op else {
            return false;
        };
        let name = self.funcs[*f as usize].name.as_str();
        let short = name.strip_prefix("dx.op.").unwrap_or(name);
        (short.starts_with("textureLoad.")
            || short.starts_with("sampleLevel.")
            || short.starts_with("sampleGrad.")
            || short.starts_with("sampleCmpLevelZero.")
            || short.starts_with("textureGather."))
            && arguments
                .get(1)
                .is_some_and(|&argument| self.is_annotated_srv(argument))
    }

    /// Whether `i` reads the fixed `SLOT_SHIFTS` or `SLOT_STRIDES` root SRV table
    /// (always clamped in bounds by lowering; safe to speculate out of loops).
    fn is_slot_table_shift_or_stride_read(&self, number: u32) -> bool {
        let Some((_, _, V::Inst(create))) = self.raw_srv_load(number) else {
            return false;
        };
        let Op::Call(f, arguments) = &self.insts[create as usize].op else {
            return false;
        };
        if self.funcs[*f as usize].name != "dx.op.createHandleFromBinding" {
            return false;
        }
        let Some(V::Const(bind)) = arguments.get(1) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[*bind as usize].1 else {
            return false;
        };
        let [lower, upper, space, category] = fields.as_slice() else {
            return false;
        };
        let Some((32, slot)) = self.int_k(V::Const(*lower)) else {
            return false;
        };
        let Ok(slot_u8) = u8::try_from(slot) else {
            return false;
        };
        self.int_k(V::Const(*upper)) == Some((32, slot))
            && self.int_k(V::Const(*space)) == Some((32, u64::from(ROOT_CBV_SPACE)))
            && self.int_k(V::Const(*category)) == Some((8, 0))
            && matches!(slot_u8, SLOT_SHIFTS | SLOT_STRIDES)
    }

    /// [`FIXED`]: whether `i` reads a buffer the program cannot change:
    /// any buffer read where the program stores to none (`every`), else a
    /// read of one of the host's own tables, which no view of the title's
    /// lies in.
    pub(super) fn write_domain(&self, number: u32) -> WriteDomain {
        match &self.insts[number as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => WriteDomain::Lds,
            Op::Call(f, _) => {
                let name = self.funcs[*f as usize].name.as_str();
                let name = name.strip_prefix("dx.op.").unwrap_or(name);
                if name.starts_with("storeOutput")
                    || name.starts_with("storeVertexOutput")
                    || name.starts_with("storePrimitiveOutput")
                    || name.starts_with("emitIndices")
                    || name.starts_with("setMeshOutputCounts")
                    || name.starts_with("emitStream")
                    || name.starts_with("cutStream")
                    || name.starts_with("emitThenCutStream")
                    || name.starts_with("storePatchConstant")
                {
                    WriteDomain::None
                } else if name == "discard" {
                    WriteDomain::Lanes
                } else if name.starts_with("rawBufferStore")
                    || name.starts_with("bufferStore")
                    || name.starts_with("textureStore")
                    || name.starts_with("atomicBinOp")
                    || name.starts_with("atomicCompareExchange")
                {
                    WriteDomain::Res
                } else if name == "barrier" {
                    WriteDomain::LdsAndRes
                } else {
                    WriteDomain::All
                }
            }
            _ => WriteDomain::None,
        }
    }

    fn invalidates_lds_reads(&self, i: u32) -> bool {
        !matches!(self.write_domain(i), WriteDomain::Res | WriteDomain::None)
    }

    pub(super) fn fixed_read(&self, number: u32, every: bool) -> bool {
        let Op::Call(f, _) = &self.insts[number as usize].op else {
            return false;
        };
        let name = self.funcs[*f as usize].name.as_str();
        let name = name.strip_prefix("dx.op.").unwrap_or(name);
        if !(name.starts_with("rawBufferLoad") || name.starts_with("bufferLoad")) {
            return false;
        }
        if every {
            return true;
        }
        self.is_host_table_read(number)
    }

    /// Host-populated read-only root SRV tables (`SLOT_TABLES`, `SLOT_SHIFTS`,
    /// `SLOT_MEMORY`, `SLOT_STRIDES`) in [`ROOT_CBV_SPACE`] are never
    /// written or aliased by shaders, so reads from them are pure.
    fn is_host_table_read(&self, number: u32) -> bool {
        let Some((_, _, V::Inst(create))) = self.raw_srv_load(number) else {
            return false;
        };
        let Op::Call(f, arguments) = &self.insts[create as usize].op else {
            return false;
        };
        if self.funcs[*f as usize].name != "dx.op.createHandleFromBinding" {
            return false;
        }
        let Some(V::Const(bind)) = arguments.get(1) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[*bind as usize].1 else {
            return false;
        };
        let [lower, upper, space, category] = fields.as_slice() else {
            return false;
        };
        let Some((32, slot)) = self.int_k(V::Const(*lower)) else {
            return false;
        };
        let Ok(slot_u8) = u8::try_from(slot) else {
            return false;
        };
        self.int_k(V::Const(*upper)) == Some((32, slot))
            && self.int_k(V::Const(*space)) == Some((32, u64::from(ROOT_CBV_SPACE)))
            && self.int_k(V::Const(*category)) == Some((8, 0))
            && matches!(
                slot_u8,
                SLOT_TABLES | SLOT_SHIFTS | SLOT_MEMORY | SLOT_STRIDES
            )
    }

    /// A predecessor ends by fetching one table word solely for the join.
    /// Requiring a direct edge prevents delaying a read into a nested loop
    /// or crossing a discard, barrier, or intervening access.
    fn table_word_edge(&self, value: V, origin: usize, join: usize) -> Option<u32> {
        let V::Inst(word) = value else { return None };
        let block = &self.blocks[origin];
        if origin == join || !matches!(block.term, Some(Term::Br(to)) if to == join) {
            return None;
        }
        let [.., raw, latest] = block.body.as_slice() else {
            return None;
        };
        if *latest != word
            || !matches!(self.insts[word as usize].op, Op::Extract(V::Inst(v), 0) if v == *raw)
        {
            return None;
        }
        let (f, arguments, _) = self.raw_srv_load(*raw)?;
        (self.funcs[f as usize].name == "dx.op.rawBufferLoad.i32"
            && arguments.len() == 6
            && self.int_k(arguments[4]) == Some((8, 1))
            && self.is_host_table_read(*raw))
        .then_some(*raw)
    }

    /// Merge two private scalar metadata reads by selecting their byte address
    /// on the incoming edges. The bound handle and all other call operands
    /// must agree. Every lane reaching the join reads precisely its old word.
    fn merge_table_word_edges(&mut self, context: &OptContext) -> bool {
        // sm_120 can trade the address PHI for a larger shared allocation
        // in kernels with group-shared storage. Keep those kernels out.
        if !context.is_compute || context.host_wave != 32 || context.total_lds_dwords != 0 {
            return false;
        }
        let mut uses = None;
        let mut modified = false;
        for join in 1..self.blocks.len() {
            for position in 0..self.blocks[join].phis.len() {
                let phi = self.blocks[join].phis[position];
                let Op::Phi(edges) = &self.insts[phi as usize].op else {
                    continue;
                };
                let &[(left, a), (right, b)] = edges.as_slice() else {
                    continue;
                };
                if a == b
                    || self.whole_quad.contains(&join)
                    || self.whole_quad.contains(&a)
                    || self.whole_quad.contains(&b)
                {
                    continue;
                }
                let Some(x) = self.table_word_edge(left, a, join) else {
                    continue;
                };
                let Some(y) = self.table_word_edge(right, b, join) else {
                    continue;
                };
                let (fx, ax, _) = self.raw_srv_load(x).unwrap();
                let (fy, ay, _) = self.raw_srv_load(y).unwrap();
                if fx != fy || ax[..2] != ay[..2] || ax[3..] != ay[3..] || ax[2] == ay[2] {
                    continue;
                }
                let counts = uses.get_or_insert_with(|| self.operand_use_counts());
                if ![left, right, V::Inst(x), V::Inst(y)]
                    .iter()
                    .all(|v| matches!(v, V::Inst(id) if counts.get(*id as usize) == Some(&1)))
                {
                    continue;
                }
                let incoming = vec![(ax[2], a), (ay[2], b)];
                let address = self.phi(join, self.insts[phi as usize].ty);
                self.set_phi(address, incoming);
                let Op::Call(_, arguments) = &mut self.insts[x as usize].op else {
                    unreachable!()
                };
                arguments[2] = address;
                self.insts[phi as usize].op = Op::Extract(V::Inst(x), 0);
                for predicate in [a, b] {
                    let n = self.blocks[predicate].body.len();
                    self.blocks[predicate].body.truncate(n - 2);
                }
                self.blocks[join].phis.remove(position);
                self.blocks[join].body.splice(..0, [x, phi]);
                modified = true;
                break;
            }
        }
        modified
    }

    fn raw_srv_key(&self, number: u32, region: usize) -> Option<Key> {
        let (f, arguments, _) = self.raw_srv_load(number)?;
        // Handle, offset, mask and alignment must all match the dominating load.
        Some(Key::BufferRead(region, f, arguments.to_vec()))
    }

    /// Per instruction: how the handles `createHandleFromHeap` makes with it as their index
    /// take it (`1` = uniform, `2` = non-uniform, `0` = none).
    ///
    /// Keeps a `getDimensions` non-uniform handle's index separate from a uniform load handle's
    /// index in [`Self::merge`] so AMD's `amdxc64` does not crash (`+0x861b9f`, read `0x8`,
    /// upstream `#1723`).
    fn heap_index_kinds(&self) -> Vec<u8> {
        const UNIFORM_INDEX: u8 = 1;
        const NON_UNIFORM_INDEX: u8 = 2;
        let mut kinds = vec![0u8; self.insts.len()];
        for block in &self.blocks {
            for &identifier in &block.body {
                let Some(instruction) = self.insts.get(identifier as usize) else {
                    continue;
                };
                let Op::Call(f, arguments) = &instruction.op else {
                    continue;
                };
                let Some(function) = self.funcs.get(*f as usize) else {
                    continue;
                };
                if !function.name.starts_with("dx.op.createHandleFromHeap") {
                    continue;
                }
                let (Some(&V::Inst(index)), Some(&flag)) = (arguments.get(1), arguments.get(3))
                else {
                    continue;
                };
                if let Some(slot) = kinds.get_mut(index as usize) {
                    *slot |= match self.int_k(flag) {
                        Some((_, 0)) => UNIFORM_INDEX,
                        _ => NON_UNIFORM_INDEX,
                    };
                }
            }
        }
        kinds
    }

    /// [`FOLD`], [`REUSE`], [`FACTS`] and [`LOADS`]: one walk over the
    /// dominator tree. Returns whether anything changed.
    pub(super) fn merge(&mut self, passes: u32, tree: &mut Option<Tree>) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        #[cfg(test)]
        self.oracle_heap_indices();
        let mut index_kinds = self.heap_index_kinds();
        let kinds_apart = |kinds: &[u8], number: u32, first: V| {
            let V::Inst(instruction) = first else {
                return false;
            };
            let (left, right) = (kinds[number as usize], kinds[instruction as usize]);
            left != 0 && right != 0 && left != right
        };
        let effects = self.effects();
        let tree = &*tree.get_or_insert_with(|| self.dominator_tree());
        let escaped = if passes & BARRIERS != 0 {
            self.escaped_globals(&tree.order)
        } else {
            Vec::new()
        };
        let fixed = (passes & FIXED != 0).then(|| !self.stores_to_buffers(&tree.order));
        let fixed_texture = (passes & FIXED != 0).then(|| !self.stores_to_textures(&tree.order));
        let regions = (passes & DOM_LOADS != 0)
            .then(|| self.memory_regions(tree, |i| self.class(&effects, i) == Effect::Writes));
        let lds_regions = (regions.is_some() && self.guarded_lds_zero).then(|| {
            self.memory_regions(tree, |i| {
                self.class(&effects, i) == Effect::Writes && self.invalidates_lds_reads(i)
            })
        });
        let mut replacement: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut modified = false;
        // Joins of one value: until none is left (one gone can leave
        // another with one value).
        if passes & FOLD != 0 {
            let mut again = true;
            while again {
                again = false;
                for &item in &tree.order {
                    for &this_item in &self.blocks[item].phis {
                        if replacement[this_item as usize].is_some() {
                            continue;
                        }
                        let Op::Phi(incoming) = &self.insts[this_item as usize].op else {
                            continue;
                        };
                        let mut none = None;
                        let mut same = true;
                        for &(inner_item, _) in incoming {
                            let resolve_result = resolve(&replacement, inner_item);
                            if resolve_result == V::Inst(this_item) {
                                continue;
                            }
                            match none {
                                None => none = Some(resolve_result),
                                Some(this_none) if this_none == resolve_result => {}
                                Some(_) => same = false,
                            }
                        }
                        if let (true, Some(v)) = (same, none)
                            && !kinds_apart(&index_kinds, this_item, v)
                        {
                            if let V::Inst(instruction) = v {
                                index_kinds[instruction as usize] |=
                                    index_kinds[this_item as usize];
                            }
                            replacement[this_item as usize] = Some(v);
                            again = true;
                            modified = true;
                        }
                    }
                }
            }
        }
        // The values every path to the block being walked has computed
        // (those of the blocks above it in the tree, and its own so far).
        let mut known: HashMap<Key, V> = HashMap::default();
        // The reads of the block being walked since its last store.
        let mut read: HashMap<Key, V> = HashMap::default();
        let mut known_facts = Facts::default();
        let mut joins: HashMap<Vec<(usize, V)>, V> = HashMap::default();
        let mut lookup_key: Vec<(usize, V)> = Vec::new();
        let mut spare_keys: Vec<Vec<(usize, V)>> = Vec::new();
        let (yes, no) = (self.bool(true), self.bool(false));
        enum Step {
            Enter(usize),
            Leave(Vec<Key>, Learned),
        }
        let mut steps = vec![Step::Enter(0)];
        while let Some(step) = steps.pop() {
            let b = match step {
                Step::Enter(enter) => enter,
                Step::Leave(keys, learned) => {
                    for this_key in keys {
                        known.remove(&this_key);
                    }
                    for this_bit in learned.bits {
                        known_facts.bits.remove(&this_bit);
                    }
                    for compare in learned.compares {
                        known_facts.compares.remove(&compare);
                    }
                    for pair in learned.or_pairs {
                        known_facts.or_pairs.remove(&pair);
                    }
                    continue;
                }
            };
            let mut added = Vec::new();
            // Reached from one block alone, by one side of its branch: the
            // condition is that side's, here and in every block below.
            let mut learned = Learned::default();
            if passes & FACTS != 0
                && let [p] = tree.preds[b][..]
                && let Some(Term::CondBr(c, t, f)) = self.blocks[p].term
                && t != f
            {
                self.learn(
                    resolve(&replacement, c),
                    b == t,
                    &mut known_facts,
                    &mut learned,
                    8,
                );
            }
            let known_bit = |known_facts: &Facts, v: V| match known_facts.bits.get(&v) {
                Some(true) => yes,
                Some(false) => no,
                None => v,
            };
            let mut region = regions.as_ref().map_or(0, |this_regions| this_regions[b]);
            let mut lds_region = lds_regions
                .as_ref()
                .map_or(0, |this_lds_regions| this_lds_regions[b]);
            read.clear();
            // Two joins of the same values from the same blocks are one.
            if passes & REUSE != 0 && self.blocks[b].phis.len() > 1 {
                spare_keys.extend(joins.drain().map(|(k, _)| k));
                for &item in &self.blocks[b].phis {
                    if replacement[item as usize].is_some() {
                        continue;
                    }
                    let type_id = self.insts[item as usize].ty;
                    let Op::Phi(incoming) = &self.insts[item as usize].op else {
                        continue;
                    };
                    lookup_key.clear();
                    lookup_key.extend(
                        incoming
                            .iter()
                            .map(|&(this_item, origin)| (origin, resolve(&replacement, this_item))),
                    );
                    lookup_key.sort();
                    // The type too: an undefined value of one type is not
                    // that of another.
                    lookup_key.push((type_id.0 as usize, V::Global(u32::MAX)));
                    match joins.get(&lookup_key) {
                        Some(&first) if !kinds_apart(&index_kinds, item, first) => {
                            if let V::Inst(instruction) = first {
                                index_kinds[instruction as usize] |= index_kinds[item as usize];
                            }
                            replacement[item as usize] = Some(first);
                            modified = true;
                        }
                        Some(_) => {}
                        None => {
                            let following = spare_keys.pop().unwrap_or_default();
                            joins.insert(mem::replace(&mut lookup_key, following), V::Inst(item));
                        }
                    }
                }
            }
            let content = mem::take(&mut self.blocks[b].body);
            let mut retained = Vec::with_capacity(content.len());
            let mut barriers = BarrierState::default();
            let mut dropped_kept = false;
            for i in content {
                map_operands(&mut self.insts[i as usize].op, |v| {
                    let resolve_result = resolve(&replacement, v);
                    let bit = known_bit(&known_facts, resolve_result);
                    modified |= bit != resolve_result;
                    bit
                });
                if let Op::Cmp(p, x, y) = self.insts[i as usize].op
                    && let Some(&holds) = known_facts.compares.get(&canonical_cmp(p, x, y))
                {
                    replacement[i as usize] = Some(if holds { yes } else { no });
                    modified = true;
                    continue;
                }
                if passes & FOLD != 0 {
                    if let Some(v) = self.simplify(i, &mut modified) {
                        replacement[i as usize] = Some(v);
                        modified = true;
                        continue;
                    }
                    if let Some(v) = self.simplify_integer(i, &mut modified) {
                        replacement[i as usize] = Some(v);
                        modified = true;
                        continue;
                    }
                }
                if passes & FACTS != 0
                    && let Some(v) = self.fold_with_facts(&known_facts, i, yes)
                {
                    replacement[i as usize] = Some(v);
                    modified = true;
                    continue;
                }
                let class = self.class(&effects, i);
                let across = if passes & REUSE != 0 && class == Effect::Pure {
                    self.key(i)
                } else if fixed.is_some_and(|every| self.fixed_read(i, every))
                    || fixed_texture
                        .is_some_and(|no_texture| self.fixed_texture_read(i, no_texture))
                {
                    self.key(i)
                } else if regions.is_some() && class == Effect::Reads {
                    if lds_regions.is_some()
                        && let Op::Load(load) = self.insts[i as usize].op
                        && self
                            .lds_gep_index(load)
                            .is_some_and(|value| self.int_k(value) == Some((32, 0)))
                    {
                        Some(Key::LdsRead(lds_region, load))
                    } else if let Some(lookup_key) = self.raw_srv_key(i, region) {
                        Some(lookup_key)
                    } else if self.is_explicit_resource_read(i)
                        && let Op::Call(f, arguments) = &self.insts[i as usize].op
                    {
                        Some(Key::MemRead(region, *f, arguments.clone()))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(lookup_key) = across {
                    if let Some(&first) = known.get(&lookup_key) {
                        if !kinds_apart(&index_kinds, i, first) {
                            if let V::Inst(instruction) = first {
                                index_kinds[instruction as usize] |= index_kinds[i as usize];
                            }
                            replacement[i as usize] = Some(first);
                            modified = true;
                            continue;
                        }
                    } else {
                        known.insert(lookup_key.clone(), V::Inst(i));
                        added.push(lookup_key);
                    }
                }
                // Reads of memory, and wave operations (the same lanes run
                // the whole block): the block's own earlier one.
                if passes & LOADS != 0
                    && matches!(class, Effect::Reads | Effect::Lanes)
                    && let Some(lookup_key) = self.key(i)
                {
                    if let Some(&first) = read.get(&lookup_key) {
                        if !kinds_apart(&index_kinds, i, first) {
                            if let V::Inst(instruction) = first {
                                index_kinds[instruction as usize] |= index_kinds[i as usize];
                            }
                            replacement[i as usize] = Some(first);
                            modified = true;
                            continue;
                        }
                    } else {
                        read.insert(lookup_key, V::Inst(i));
                    }
                }
                if class == Effect::Writes {
                    region = self.blocks.len() + i as usize;
                    if lds_regions.is_some() && self.invalidates_lds_reads(i) {
                        lds_region = region;
                    }
                    read.clear();
                }
                if passes & BARRIERS != 0 {
                    match &self.insts[i as usize].op {
                        Op::Load(load) => {
                            let (root, _) = self.trace_ptr(*load, &escaped);
                            barriers.on_load(root);
                        }
                        Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) | Op::Phi(_) => {
                            barriers.reset();
                        }
                        Op::Call(f, arguments) => match class {
                            Effect::Reads | Effect::Lanes => barriers.reset(),
                            Effect::Pure => {
                                if self.funcs[*f as usize].attr != Some(Attr::ReadNone) {
                                    barriers.reset();
                                }
                            }
                            Effect::Writes => match write_kind(&self.funcs[*f as usize]) {
                                WriteKind::Barrier => {
                                    let chosen_mode = if arguments.len() == 2
                                        && self
                                            .int_k(arguments[0])
                                            .is_some_and(|(_, operation)| operation == 80)
                                    {
                                        self.int_k(arguments[1]).map(|(_, m)| m)
                                    } else {
                                        None
                                    };
                                    if matches!(
                                        self.types[self.insts[i as usize].ty.0 as usize],
                                        TypeDef::Void
                                    ) {
                                        if let (Some(previous), Some(m)) =
                                            (barriers.adj, chosen_mode)
                                            && (previous & m) == m
                                        {
                                            modified = true;
                                            continue;
                                        }
                                        if let Some(this_mode) = chosen_mode {
                                            let next_position = retained.len();
                                            barriers.rar = match barriers.rar {
                                                RarState::AfterAnchor {
                                                    anchor_mode,
                                                    saw_lds_load: true,
                                                } if (this_mode & 9) != 0
                                                    && (anchor_mode & this_mode) == this_mode =>
                                                {
                                                    RarState::AfterMid {
                                                        anchor_mode,
                                                        mid_mode: this_mode,
                                                        mid_pos: next_position,
                                                        saw_lds_load: false,
                                                    }
                                                }
                                                RarState::AfterMid {
                                                    anchor_mode,
                                                    mid_mode,
                                                    mid_pos: mid_position,
                                                    saw_lds_load: true,
                                                } => {
                                                    if (this_mode & 9) == 9
                                                        && (this_mode & mid_mode) == mid_mode
                                                    {
                                                        retained[mid_position] = u32::MAX;
                                                        dropped_kept = true;
                                                        modified = true;
                                                        if (anchor_mode & this_mode) == this_mode {
                                                            RarState::AfterMid {
                                                                anchor_mode,
                                                                mid_mode: this_mode,
                                                                mid_pos: next_position,
                                                                saw_lds_load: false,
                                                            }
                                                        } else {
                                                            RarState::AfterAnchor {
                                                                anchor_mode: this_mode,
                                                                saw_lds_load: false,
                                                            }
                                                        }
                                                    } else if (mid_mode & 9) == 9
                                                        && (this_mode & 9) != 0
                                                        && (mid_mode & this_mode) == this_mode
                                                    {
                                                        RarState::AfterMid {
                                                            anchor_mode: mid_mode,
                                                            mid_mode: this_mode,
                                                            mid_pos: next_position,
                                                            saw_lds_load: false,
                                                        }
                                                    } else if (this_mode & 9) == 9 {
                                                        RarState::AfterAnchor {
                                                            anchor_mode: this_mode,
                                                            saw_lds_load: false,
                                                        }
                                                    } else {
                                                        RarState::None
                                                    }
                                                }
                                                _ if (this_mode & 9) == 9 => {
                                                    RarState::AfterAnchor {
                                                        anchor_mode: this_mode,
                                                        saw_lds_load: false,
                                                    }
                                                }
                                                _ => RarState::None,
                                            };
                                            barriers.adj = Some(this_mode);
                                        } else {
                                            barriers.reset();
                                        }
                                    } else {
                                        barriers.reset();
                                    }
                                }
                                WriteKind::OutputOnly => barriers.on_non_lds_sink_store(),
                                WriteKind::ResourceMemory => {
                                    let name = self.funcs[*f as usize].name.as_str();
                                    let name = name.strip_prefix("dx.op.").unwrap_or(name);
                                    if name.starts_with("atomic") {
                                        barriers.reset();
                                    } else {
                                        barriers.on_non_lds_sink_store();
                                    }
                                }
                                WriteKind::All => barriers.reset(),
                            },
                        },
                        _ => {}
                    }
                }
                retained.push(i);
            }
            if passes & BARRIERS != 0 && matches!(self.blocks[b].term, Some(Term::Ret)) {
                match barriers.rar {
                    RarState::AfterMid {
                        mid_mode,
                        mid_pos: mid_position,
                        saw_lds_load: true,
                        ..
                    } if (mid_mode & 1) != 0 && mid_mode & !(1 | 8) == 0 => {
                        retained[mid_position] = u32::MAX;
                        dropped_kept = true;
                        modified = true;
                    }
                    RarState::TailBeforeRet {
                        mid_pos: mid_position,
                    } => {
                        retained[mid_position] = u32::MAX;
                        dropped_kept = true;
                        modified = true;
                    }
                    _ => {}
                }
            }
            if dropped_kept {
                retained.retain(|&identifier| identifier != u32::MAX);
            }
            self.blocks[b].body = retained;
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                let known_bit_result = known_bit(&known_facts, resolve(&replacement, c));
                self.blocks[b].term = Some(Term::CondBr(known_bit_result, t, f));
            }
            steps.push(Step::Leave(added, learned));
            for &item in tree.children[b].iter().rev() {
                steps.push(Step::Enter(item));
            }
        }
        if !modified {
            return false;
        }
        // Everything that read a replaced value reads its replacement
        // (joins read values from blocks walked after them).
        for block in &mut self.blocks {
            block
                .phis
                .retain(|&this_phis| replacement[this_phis as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = block.term {
                block.term = Some(Term::CondBr(resolve(&replacement, c), t, f));
            }
        }
        let (blocks, instructions) = (&self.blocks, &mut self.insts);
        for block in blocks {
            for &item in block.phis.iter().chain(&block.body) {
                map_operands(&mut instructions[item as usize].op, |v| {
                    resolve(&replacement, v)
                });
            }
        }
        true
    }

    /// [`FOLD`]: a branch on a constant goes one way. The side not taken
    /// loses the branching block's values at its joins, and so do the joins
    /// of blocks that nothing reaches any more. Returns whether a branch
    /// changed.
    pub(super) fn prune(&mut self) -> bool {
        let mut modified = false;
        for index in 0..self.blocks.len() {
            let Some(Term::CondBr(c, t, f)) = self.blocks[index].term else {
                continue;
            };
            // Both sides one block: two edges into it, left as they are.
            if t == f {
                continue;
            }
            let Some((_, k)) = self.int_k(c) else {
                continue;
            };
            let (claimed, not) = if k != 0 { (t, f) } else { (f, t) };
            self.blocks[index].term = Some(Term::Br(claimed));
            modified = true;
            for this_index in 0..self.blocks[not].phis.len() {
                let p = self.blocks[not].phis[this_index];
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                    incoming.retain(|&(_, origin)| origin != index);
                }
            }
        }
        if !modified {
            return false;
        }
        let reached = self.reached();
        let (blocks, instructions) = (&self.blocks, &mut self.insts);
        for (_, block) in blocks
            .iter()
            .enumerate()
            .filter(|(index, _)| reached[*index])
        {
            for &item in &block.phis {
                if let Op::Phi(incoming) = &mut instructions[item as usize].op {
                    incoming.retain(|&(_, origin)| reached[origin]);
                }
            }
        }
        true
    }

    /// Whether instruction `i` must stay whatever reads it.
    pub(super) fn has_effect(&self, effects: &[Effect], number: u32) -> bool {
        match &self.insts[number as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
            Op::Call(f, _) => effects[*f as usize] == Effect::Writes,
            _ => false,
        }
    }

    fn reads_query_state(&self, i: u32) -> bool {
        matches!(&self.insts[i as usize].op, Op::Call(f, _) if self.funcs[*f as usize].name.starts_with("dx.op.rayQuery_State"))
    }

    /// Removes dead instructions and phis from reachable blocks and empties unreachable blocks.
    fn drop_dead_insts(&mut self) {
        let effects = self.effects();
        let reached = self.reached();
        let unread_state = emit::unread_query_state_drop_enabled();
        let mut alive = vec![false; self.insts.len()];
        let mut workload: Vec<u32> = Vec::new();
        let mark = |alive: &mut [bool], workload: &mut Vec<u32>, v: V| {
            if let V::Inst(instruction) = v
                && !alive[instruction as usize]
            {
                alive[instruction as usize] = true;
                workload.push(instruction);
            }
        };
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &item in &block.body {
                if self.has_effect(&effects, item)
                    && !(unread_state && self.reads_query_state(item))
                {
                    mark(&mut alive, &mut workload, V::Inst(item));
                }
            }
            if let Some(Term::CondBr(c, ..)) = block.term {
                mark(&mut alive, &mut workload, c);
            }
        }
        while let Some(i) = workload.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut alive, &mut workload, v)
            });
        }
        for (index, block) in self.blocks.iter_mut().enumerate() {
            if reached[index] {
                block.body.retain(|&this_body| alive[this_body as usize]);
                block.phis.retain(|&this_phis| alive[this_phis as usize]);
            } else {
                block.body.clear();
                block.phis.clear();
            }
        }
    }

    /// [`DEAD`]: keeps the instructions with an effect, the branch
    /// conditions, and what they read, transitively; the rest leave their
    /// blocks. Blocks no branch reaches are emptied (they are not written).
    pub(super) fn drop_dead(&mut self) {
        self.drop_dead_insts();
        self.drop_unused_functions();
        self.drop_unused_tables();
    }

    pub(super) fn is_speculatable_pure_call(&self, name: &str, arguments: &[V]) -> bool {
        let base = name.split('.').next().unwrap_or(name);
        if base == "unary" {
            // Derivatives (83..=86: DerivCoarseX/Y, DerivFineX/Y) depend on neighbouring
            // lanes even though their declaration is ReadNone; never speculate them.
            return arguments
                .first()
                .and_then(|&argument| self.int_k(argument))
                .is_some_and(|(_, code)| !matches!(code, 83..=86));
        }
        matches!(
            base,
            "unaryBits"
                | "binary"
                | "binaryWithTwoOuts"
                | "tertiary"
                | "quaternary"
                | "isSpecialFloat"
                | "legacyF16ToF32"
                | "legacyF32ToF16"
                | "bitcastI16toF16"
                | "bitcastF16toI16"
                | "makeDouble"
                | "splitDouble"
                | "dot2AddHalf"
                | "dot2"
                | "dot3"
                | "dot4"
        )
    }

    fn is_scalar_ty(&self, ty: Ty) -> bool {
        matches!(
            self.types[ty.0 as usize],
            TypeDef::Int(_) | TypeDef::Float | TypeDef::Double | TypeDef::Ptr(..)
        )
    }

    fn trace_ptr(&self, mut v: V, escaped: &[bool]) -> (PtrRoot, PtrPath) {
        let mut hops: Vec<(Ty, Ty, Vec<V>)> = Vec::new();
        for _ in 0..=self.insts.len() {
            match v {
                V::Global(this_global) => {
                    let global = &self.globals[this_global as usize];
                    let root = if global.init.is_some() {
                        PtrRoot::ConstGlobal(this_global)
                    } else if escaped.get(this_global as usize).copied().unwrap_or(true) {
                        PtrRoot::Unknown
                    } else if global.space == 0 {
                        PtrRoot::PrivateGlobal(this_global)
                    } else if global.space == 3 {
                        PtrRoot::SharedGlobal(this_global)
                    } else {
                        PtrRoot::Unknown
                    };
                    let mut cur_ty = global.ty;
                    let g_space = global.space;
                    let mut file_path: Vec<u64> = Vec::new();
                    let mut parent_array_length: Option<u32> = None;
                    for (gep_ty, res_ty, index) in hops.into_iter().rev() {
                        if gep_ty != cur_ty || index.is_empty() {
                            return (root, PtrPath::Dynamic);
                        }
                        let mut consts = Vec::with_capacity(index.len());
                        for ix in index {
                            let Some((bit_pattern, k)) = self.int_k(ix) else {
                                return (root, PtrPath::Dynamic);
                            };
                            if bit_pattern == 0 {
                                return (root, PtrPath::Dynamic);
                            }
                            consts.push(signed(bit_pattern, k));
                        }
                        let s0 = consts[0];
                        if s0 != 0 {
                            let (Some(length), Some(latest)) =
                                (parent_array_length, file_path.last_mut())
                            else {
                                return (root, PtrPath::Dynamic);
                            };
                            let following = i128::from(*latest) + i128::from(s0);
                            if following < 0 || following >= i128::from(length) {
                                return (root, PtrPath::Dynamic);
                            }
                            *latest = following as u64;
                        }
                        for &item in &consts[1..] {
                            if item < 0 {
                                return (root, PtrPath::Dynamic);
                            }
                            match &self.types[cur_ty.0 as usize] {
                                TypeDef::Array(length, element)
                                    if (item as u64) < u64::from(*length) =>
                                {
                                    file_path.push(item as u64);
                                    parent_array_length = Some(*length);
                                    cur_ty = *element;
                                }
                                TypeDef::Struct(_, fields)
                                    if (item as u64) < fields.len() as u64 =>
                                {
                                    file_path.push(item as u64);
                                    parent_array_length = None;
                                    cur_ty = fields[item as usize];
                                }
                                _ => return (root, PtrPath::Dynamic),
                            }
                        }
                        if !matches!(
                            self.types[res_ty.0 as usize],
                            TypeDef::Ptr(pt, sp) if pt == cur_ty && sp == g_space
                        ) {
                            return (root, PtrPath::Dynamic);
                        }
                    }
                    if !self.is_scalar_ty(cur_ty) {
                        return (root, PtrPath::Dynamic);
                    }
                    return (root, PtrPath::Const(cur_ty, file_path));
                }
                V::Inst(instruction) => {
                    let inst = &self.insts[instruction as usize];
                    let Op::Gep(gep_ty, base, index) = &inst.op else {
                        return (PtrRoot::Unknown, PtrPath::Dynamic);
                    };
                    hops.push((*gep_ty, inst.ty, index.clone()));
                    v = *base;
                }
                _ => return (PtrRoot::Unknown, PtrPath::Dynamic),
            }
        }
        (PtrRoot::Unknown, PtrPath::Dynamic)
    }

    fn escaped_globals(&self, order: &[usize]) -> Vec<bool> {
        let mut escaped = vec![false; self.globals.len()];
        if escaped.is_empty() {
            return escaped;
        }
        let mut gep_root: Vec<Option<u32>> = vec![None; self.insts.len()];
        let root_of = |gep_root: &[Option<u32>], v: V| match v {
            V::Global(global) => Some(global),
            V::Inst(instruction) => gep_root[instruction as usize],
            _ => None,
        };
        for &item in order {
            for &this_item in &self.blocks[item].body {
                if let Op::Gep(_, base, _) = self.insts[this_item as usize].op {
                    gep_root[this_item as usize] = root_of(&gep_root, base);
                }
            }
        }
        let mark = |escaped: &mut [bool], gep_root: &[Option<u32>], v: V| {
            if let Some(g) = root_of(gep_root, v) {
                escaped[g as usize] = true;
            }
        };
        for &item in order {
            for &this_item in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                match &self.insts[this_item as usize].op {
                    Op::Gep(_, _, index) => {
                        for &ix in index {
                            mark(&mut escaped, &gep_root, ix);
                        }
                    }
                    Op::Load(_) => {}
                    Op::Store(_, value) | Op::AtomicRmw(_, _, value) => {
                        mark(&mut escaped, &gep_root, *value);
                    }
                    Op::CmpXchg(_, exp, updated) => {
                        mark(&mut escaped, &gep_root, *exp);
                        mark(&mut escaped, &gep_root, *updated);
                    }
                    operation => {
                        for_each_operand(operation, |v| mark(&mut escaped, &gep_root, v));
                    }
                }
            }
        }
        escaped
    }

    fn is_in_bounds_const_global_ptr(&self, p: V, val_ty: Ty) -> bool {
        matches!(
            self.trace_ptr(p, &[]),
            (PtrRoot::ConstGlobal(_), PtrPath::Const(leaf_ty, _)) if leaf_ty == val_ty
        )
    }

    fn is_ro_handle(&self, h: V) -> bool {
        let V::Inst(instruction) = h else {
            return false;
        };
        let Op::Call(f, arguments) = &self.insts[instruction as usize].op else {
            return false;
        };
        match self.funcs[*f as usize].name.as_str() {
            "dx.op.annotateHandle" => {
                let Some(&V::Const(props)) = arguments.get(2) else {
                    return false;
                };
                let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
                    return false;
                };
                let Some(&kind_c) = fields.first() else {
                    return false;
                };
                if !matches!(
                    self.int_k(V::Const(kind_c)),
                    Some((32, k)) if (k & 0x7000) == 0 && (1..=13).contains(&(k & 0xff))
                ) {
                    return false;
                }
                if let Some(&V::Inst(nested)) = arguments.get(1)
                    && let Op::Call(inner_f, _) = &self.insts[nested as usize].op
                    && self.funcs[*inner_f as usize].name == "dx.op.createHandleFromBinding"
                {
                    return self.is_ro_handle(V::Inst(nested));
                }
                true
            }
            "dx.op.createHandleFromBinding" => {
                let Some(&V::Const(bind)) = arguments.get(1) else {
                    return false;
                };
                let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
                    return false;
                };
                let Some(&class_c) = fields.get(3) else {
                    return false;
                };
                if !matches!(self.int_k(V::Const(class_c)), Some((_, 0 | 2))) {
                    return false;
                }
                let is_slot_memory = matches!(
                    (
                        fields.first().and_then(|&c| self.int_k(V::Const(c))),
                        fields.get(1).and_then(|&c| self.int_k(V::Const(c))),
                        fields.get(2).and_then(|&c| self.int_k(V::Const(c))),
                    ),
                    (Some((_, lo)), Some((_, hi)), Some((_, space)))
                        if space == u64::from(ROOT_CBV_SPACE)
                            && lo <= u64::from(SLOT_MEMORY)
                            && u64::from(SLOT_MEMORY) <= hi
                );
                !is_slot_memory
            }
            _ => false,
        }
    }

    fn natural_loops(&self, tree: &Tree) -> Vec<NaturalLoop> {
        let mut latches_by_header: HashMap<usize, Vec<usize>> = HashMap::default();
        for &item in &tree.order {
            for &this_item in successors(self.blocks[item].term).iter() {
                if dominates(&tree.idom, this_item, item) {
                    latches_by_header.entry(this_item).or_default().push(item);
                }
            }
        }
        let n_blocks = self.blocks.len();
        let mut loops: Vec<NaturalLoop> = Vec::with_capacity(latches_by_header.len());
        for (header, latches) in latches_by_header {
            if header == 0 {
                continue;
            }
            let mut in_loop = vec![false; n_blocks];
            in_loop[header] = true;
            let mut workload = Vec::new();
            for latch in latches {
                if !in_loop[latch] {
                    in_loop[latch] = true;
                    workload.push(latch);
                }
            }
            while let Some(b) = workload.pop() {
                for &item in &tree.preds[b] {
                    if !in_loop[item] {
                        in_loop[item] = true;
                        workload.push(item);
                    }
                }
            }
            let size = in_loop.iter().filter(|&&this_in_loop| this_in_loop).count();
            loops.push(NaturalLoop {
                header,
                in_loop,
                size,
            });
        }
        loops.sort_by_key(|this_loops| (this_loops.size, this_loops.header));
        loops
    }

    fn can_hoist(
        &self,
        effects: &[Effect],
        global_uni: &[bool],
        raw_srv_handles: &[bool],
        fixed_every: Option<bool>,
        fixed_texture: Option<bool>,
        number: u32,
        guaranteed: bool,
        loop_has_no_writes: bool,
    ) -> bool {
        let is_u = |v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(instruction) => global_uni[instruction as usize],
        };
        match &self.insts[number as usize].op {
            Op::Bin(Bin::UDiv | Bin::URem, _, rhs, _) => {
                self.int_k(*rhs).is_some_and(|(_, k)| k != 0)
            }
            Op::Bin(Bin::SDiv, _, rhs, _) => self
                .int_k(*rhs)
                .is_some_and(|(bit_pattern, k)| k != 0 && signed(bit_pattern, k) != -1),
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => true,
            Op::Load(load) => {
                self.class(effects, number) == Effect::Pure
                    && (guaranteed
                        || self
                            .is_in_bounds_const_global_ptr(*load, self.insts[number as usize].ty))
            }
            Op::Call(f, arguments) => {
                let cls = self.class(effects, number);
                if cls == Effect::Reads {
                    let tune_licm = tune_table::current_tune().and_then(|tv| tv.licm_mode);
                    if matches!(
                        tune_licm,
                        Some(crate::emit::by_hash::tune_table::LicmMode::PureOnly)
                    ) {
                        return false;
                    }
                    let allow_spec = !matches!(
                        tune_licm,
                        Some(crate::emit::by_hash::tune_table::LicmMode::GuaranteedReads)
                    );
                    let allow_uncond = guaranteed
                        || (allow_spec
                            && !emit::demand_sink_exit_loads_on()
                            && self.is_slot_table_shift_or_stride_read(number));
                    if allow_uncond
                        && (fixed_every.is_some_and(|every| self.fixed_read(number, every))
                            || fixed_texture.is_some_and(|no_texture| {
                                self.fixed_texture_read(number, no_texture)
                            }))
                    {
                        return true;
                    }
                    if !guaranteed {
                        return false;
                    }
                    if !loop_has_no_writes {
                        return false;
                    }
                    let name = self.funcs[*f as usize].name.as_str();
                    let name = name.strip_prefix("dx.op.").unwrap_or(name);
                    if name.starts_with("cbufferLoad") {
                        return true;
                    }
                    if name.starts_with("rawBufferLoad")
                        || name.starts_with("bufferLoad")
                        || name.starts_with("textureLoad")
                    {
                        return arguments
                            .get(1)
                            .is_some_and(|&argument| self.is_ro_handle(argument));
                    }
                    return false;
                }
                if cls != Effect::Pure {
                    return false;
                }
                let name = self.funcs[*f as usize].name.as_str();
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                if short.starts_with("deriv") {
                    return false;
                }
                if name == "dx.op.createHandleFromHeap" {
                    let non_uniform = arguments
                        .get(3)
                        .is_some_and(|&argument| self.int_k(argument) == Some((1, 1)));
                    if non_uniform {
                        return false;
                    }
                    if guaranteed
                        && raw_srv_handles
                            .get(number as usize)
                            .copied()
                            .unwrap_or(false)
                    {
                        return true;
                    }
                    if !arguments.get(1).is_some_and(|&argument| is_u(argument)) {
                        return false;
                    }
                    return guaranteed
                        || (licm_cbuf() >= 2
                            && arguments
                                .get(1)
                                .is_some_and(|&argument| self.is_clamped_heap_index(argument)));
                }
                if name == "dx.op.createHandleFromBinding" {
                    let non_uniform = arguments
                        .get(3)
                        .is_some_and(|&argument| self.int_k(argument) == Some((1, 1)));
                    if non_uniform || !arguments.get(2).is_none_or(|&argument| is_u(argument)) {
                        return false;
                    }
                    return guaranteed || licm_cbuf() >= 2;
                }
                if self.is_host_table_read(number) {
                    return guaranteed;
                }
                if guaranteed {
                    return true;
                }
                if self.is_speculatable_pure_call(short, arguments) {
                    return true;
                }
                (licm_cbuf() >= 1
                    && short.starts_with("cbufferLoadLegacy")
                    && arguments
                        .get(2)
                        .is_some_and(|&argument| self.int_k(argument).is_some()))
                    || (licm_cbuf() >= 2 && short == "annotateHandle")
            }
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) | Op::Phi(_) => false,
        }
    }

    fn operands_invariant(
        &self,
        number: u32,
        in_loop: &[bool],
        definition_block: &[usize],
        idom: &[usize],
        dom_target: usize,
    ) -> bool {
        let mut succeeded = true;
        for_each_operand(&self.insts[number as usize].op, |v| {
            if let V::Inst(instruction) = v {
                let b = definition_block[instruction as usize];
                if b == usize::MAX || in_loop[b] || !dominates(idom, b, dom_target) {
                    succeeded = false;
                }
            }
        });
        succeeded
    }

    fn split_preheader(
        &mut self,
        entry_predicate: usize,
        header: usize,
        tree: &mut Tree,
        loops: &mut [NaturalLoop],
        current_index: usize,
    ) -> usize {
        let block = self.new_block();
        self.blocks[block].term = Some(Term::Br(header));
        match self.blocks[entry_predicate].term {
            Some(Term::CondBr(c, t, f)) => {
                let t = if t == header { block } else { t };
                let f = if f == header { block } else { f };
                self.blocks[entry_predicate].term = Some(Term::CondBr(c, t, f));
            }
            _ => unreachable!("split_preheader called on non-CondBr predecessor"),
        }
        for index in 0..self.blocks[header].phis.len() {
            let p = self.blocks[header].phis[index];
            if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                for (_, origin) in incoming {
                    if *origin == entry_predicate {
                        *origin = block;
                    }
                }
            }
        }
        tree.idom.push(entry_predicate);
        tree.idom[header] = block;
        tree.preds.push(vec![entry_predicate]);
        for item in &mut tree.preds[header] {
            if *item == entry_predicate {
                *item = block;
            }
        }
        tree.children.push(vec![header]);
        for item in &mut tree.children[entry_predicate] {
            if *item == header {
                *item = block;
            }
        }
        if let Some(pos) = tree
            .order
            .iter()
            .position(|&this_order| this_order == header)
        {
            tree.order.insert(pos, block);
        }
        for (index, lp) in loops.iter_mut().enumerate() {
            let in_outer =
                index != current_index && lp.in_loop[entry_predicate] && lp.in_loop[header];
            lp.in_loop.push(in_outer);
            if in_outer {
                lp.size += 1;
            }
        }
        block
    }

    /// [`LICM`]: hoists pure, non-trapping loop-invariant instructions out of
    /// natural loops (innermost first) to their dominating preheader (splitting
    /// conditional entry edges as needed, capped at 32 cheap ops/header).
    fn licm(
        &mut self,
        passes: u32,
        pressure_v2: bool,
        licm_cheap: &mut HashMap<usize, usize>,
    ) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        if !sm120_picks::Pick::of(crate::emit::by_hash::current_hash())
            .hoists(tune_table::current_tune().and_then(|tv| tv.licm_mode))
        {
            return false;
        }
        let mut tree = self.dominator_tree();
        let mut loops = self.natural_loops(&tree);
        if loops.is_empty() {
            return false;
        }
        let effects = self.effects();
        let global_uni = self.wave_uniform_set();
        let raw_srv_handles = self.raw_srv_heap_handles();
        let fixed_every = (passes & FIXED != 0).then(|| !self.stores_to_buffers(&tree.order));
        let fixed_texture = (passes & FIXED != 0).then(|| !self.stores_to_textures(&tree.order));

        let mut definition_block = vec![usize::MAX; self.insts.len()];
        for &item in &tree.order {
            for &this_item in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                definition_block[this_item as usize] = item;
            }
        }

        let mut any_changed = false;
        for index in 0..loops.len() {
            let header = loops[index].header;
            let outside_predicates: Vec<usize> = tree.preds[header]
                .iter()
                .copied()
                .filter(|&predicate| !loops[index].in_loop[predicate])
                .collect();
            if outside_predicates.len() != 1 {
                continue;
            }
            let entry_predicate = outside_predicates[0];
            let mut preheader = match self.blocks[entry_predicate].term {
                Some(Term::Br(t)) if t == header => Some(entry_predicate),
                Some(Term::CondBr(_, t, f)) if (t == header) != (f == header) => None,
                _ => continue,
            };

            let mut guaranteed_blocks = vec![false; self.blocks.len()];
            let mut current = header;
            loop {
                if guaranteed_blocks[current] {
                    break;
                }
                guaranteed_blocks[current] = true;
                let has_barrier_exit = self.blocks[current].body.iter().any(|&inst_id| {
                    matches!(self.insts[inst_id as usize].op, Op::Call(f, _)
                        if effects[f as usize] == Effect::Writes
                            && write_kind(&self.funcs[f as usize]) == WriteKind::All)
                });
                if has_barrier_exit {
                    break;
                }
                match self.blocks[current].term {
                    Some(Term::Br(following))
                        if loops[index].in_loop[following]
                            && following != header
                            && tree.preds[following].len() == 1
                            && tree.preds[following][0] == current =>
                    {
                        current = following;
                    }
                    _ => break,
                }
            }
            let loop_blocks: Vec<usize> = tree
                .order
                .iter()
                .copied()
                .filter(|&this_order| loops[index].in_loop[this_order])
                .collect();
            let loop_has_no_writes = !loop_blocks.iter().any(|&loop_block| {
                self.blocks[loop_block].body.iter().any(|&instruction_id| {
                    match &self.insts[instruction_id as usize].op {
                        Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                        Op::Call(f, _) => effects[*f as usize] == Effect::Writes,
                        _ => false,
                    }
                })
            });

            const MAX_CHEAP_HOIST: usize = 32;
            let tune_force_licm = matches!(
                crate::emit::by_hash::tune_table::current_tune().and_then(|tv| tv.licm_mode),
                Some(crate::emit::by_hash::tune_table::LicmMode::GuaranteedReads)
            );
            let cliff = self.cliff_cap.is_some();
            // Precedence: explicit sm_120 cliff cap > per-hash `pressure_hoist` > global switch (unless GuaranteedReads).
            let tune_ph = tune_table::current_tune().and_then(|tv| tv.pressure_hoist);
            let pressure_hoist = resolve_pressure_hoist(
                cliff,
                tune_ph,
                emit::w32_pressure_hoist_enabled(),
                tune_force_licm,
            );
            let v2 = pressure_v2 && pressure_hoist && !cliff;
            let width = |m: &Self, identifier: u32| {
                if cliff { m.cliff_width(identifier) } else { 1 }
            };
            let loop_instruction_count: usize = if pressure_hoist {
                loop_blocks
                    .iter()
                    .map(|&loop_block| self.blocks[loop_block].body.len())
                    .sum()
            } else {
                0
            };
            let restrained = pressure_hoist && !(v2 && loop_instruction_count < MEGA_LOOP_INSTS);
            let live_in_cap = self
                .cliff_cap
                .unwrap_or(32)
                .min(if loop_instruction_count >= 500 {
                    24
                } else {
                    32
                });
            let mut loop_live_in: usize = if restrained || emit::demand_sink_exit_loads_on() {
                let mut li = HashSet::default();
                for &loop_block in &loop_blocks {
                    for &identifier in self.blocks[loop_block]
                        .phis
                        .iter()
                        .chain(&self.blocks[loop_block].body)
                    {
                        for_each_operand(&self.insts[identifier as usize].op, |v| {
                            if let V::Inst(instruction) = v
                                && definition_block[instruction as usize] != usize::MAX
                                && !loops[index].in_loop[definition_block[instruction as usize]]
                            {
                                li.insert(instruction);
                            }
                        });
                    }
                    if let Some(Term::CondBr(V::Inst(u), ..)) = self.blocks[loop_block].term
                        && definition_block[u as usize] != usize::MAX
                        && !loops[index].in_loop[definition_block[u as usize]]
                    {
                        li.insert(u);
                    }
                }
                if cliff {
                    li.into_iter()
                        .map(|identifier| width(self, identifier))
                        .sum()
                } else {
                    li.len()
                }
            } else {
                0
            };
            let hoisted_cheap = licm_cheap.entry(header).or_insert(0);
            loop {
                let mut round_changed = false;
                for &loop_block in &loop_blocks {
                    let mut guaranteed = guaranteed_blocks[loop_block];
                    let content = mem::take(&mut self.blocks[loop_block].body);
                    let mut retained = Vec::with_capacity(content.len());
                    for i in content {
                        if let Op::Call(f, _) = self.insts[i as usize].op
                            && effects[f as usize] == Effect::Writes
                            && write_kind(&self.funcs[f as usize]) == WriteKind::All
                        {
                            guaranteed = false;
                        }
                        let dom_target = preheader.unwrap_or(entry_predicate);
                        let is_memory_load = matches!(
                            &self.insts[i as usize].op,
                            Op::Call(f, _) if {
                                let nm = self.funcs[*f as usize].name.as_str();
                                let sn = nm.strip_prefix("dx.op.").unwrap_or(nm);
                                sn.starts_with("rawBufferLoad")
                                    || sn.starts_with("bufferLoad")
                                    || sn.starts_with("textureLoad")
                            }
                        );
                        let is_expensive =
                            matches!(self.insts[i as usize].op, Op::Call(..) | Op::Load(..));
                        // P2 fix: check projected live-in count (`loop_live_in + 1 <= 32`) before hoisting.
                        let is_cheap_alu = matches!(
                            self.insts[i as usize].op,
                            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..)
                        );
                        let load_live_ok = if restrained {
                            (!cliff || guaranteed)
                                && loop_live_in + width(self, i) <= live_in_cap
                                && !(loop_instruction_count >= 400 && is_cheap_alu)
                        } else {
                            !emit::demand_sink_exit_loads_on()
                                || !is_memory_load
                                || loop_live_in < 32
                        };
                        let under_budget =
                            load_live_ok && (is_expensive || *hoisted_cheap < MAX_CHEAP_HOIST);
                        if under_budget
                            && self.can_hoist(
                                &effects,
                                &global_uni,
                                &raw_srv_handles,
                                fixed_every,
                                fixed_texture,
                                i,
                                guaranteed,
                                loop_has_no_writes,
                            )
                            && self.operands_invariant(
                                i,
                                &loops[index].in_loop,
                                &definition_block,
                                &tree.idom,
                                dom_target,
                            )
                        {
                            if !is_expensive {
                                *hoisted_cheap += 1;
                            }
                            if restrained || is_memory_load {
                                loop_live_in += width(self, i);
                            }
                            let ph = match preheader {
                                Some(ph) => ph,
                                None => {
                                    let ph = self.split_preheader(
                                        entry_predicate,
                                        header,
                                        &mut tree,
                                        &mut loops,
                                        index,
                                    );
                                    preheader = Some(ph);
                                    ph
                                }
                            };
                            self.blocks[ph].body.push(i);
                            definition_block[i as usize] = ph;
                            round_changed = true;
                            any_changed = true;
                        } else {
                            retained.push(i);
                        }
                    }
                    self.blocks[loop_block].body = retained;
                }
                if !round_changed {
                    break;
                }
            }
        }
        any_changed
    }

    /// [`FOLD`]: retypes `i32` block-entry PHIs that strictly carry float bit
    /// patterns directly to `f32` (#3883).
    fn retype_float_phis(&mut self) -> bool {
        let Some(i32t) = self
            .types
            .iter()
            .position(|this_types| *this_types == TypeDef::Int(32))
            .map(|item| Ty(item as u32))
        else {
            return false;
        };
        let Some(f32t) = self
            .types
            .iter()
            .position(|this_types| *this_types == TypeDef::Float)
            .map(|item| Ty(item as u32))
        else {
            return false;
        };

        let mut candidates: HashSet<u32> = HashSet::default();
        for block in &self.blocks {
            for &p in &block.phis {
                if self.insts[p as usize].ty == i32t
                    && matches!(&self.insts[p as usize].op, Op::Phi(inc) if !inc.is_empty())
                {
                    candidates.insert(p);
                }
            }
        }
        if candidates.is_empty() {
            return false;
        }

        let mut non_phi_users: HashMap<u32, Vec<u32>> = HashMap::default();
        let mut phi_consumers: HashMap<u32, Vec<u32>> = HashMap::default();
        let mut bad_phi_term: HashSet<u32> = HashSet::default();
        for block in &self.blocks {
            for &item in &block.phis {
                if let Op::Phi(inc) = &self.insts[item as usize].op {
                    for &(this_item, _) in inc {
                        if let V::Inst(source) = this_item
                            && candidates.contains(&source)
                        {
                            phi_consumers.entry(source).or_default().push(item);
                        }
                    }
                }
            }
            for &identifier in &block.body {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(source) = v
                        && candidates.contains(&source)
                    {
                        non_phi_users.entry(source).or_default().push(identifier);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(source), _, _)) = block.term
                && candidates.contains(&source)
            {
                bad_phi_term.insert(source);
            }
        }

        let is_bitcast_f32_to_i32 = |m: &Self, v: V| -> Option<V> {
            let V::Inst(source) = v else { return None };
            match m.insts[source as usize].op {
                Op::Cast(Cast::Bitcast, f_value) if m.type_of(f_value) == f32t => Some(f_value),
                _ => None,
            }
        };
        let is_bitcast_i32_to_f32 = |m: &Self, uid: u32, pid: u32| -> bool {
            matches!(
                m.insts[uid as usize].op,
                Op::Cast(Cast::Bitcast, V::Inst(src)) if src == pid && m.insts[uid as usize].ty == f32t
            )
        };

        candidates.retain(|&option| {
            !bad_phi_term.contains(&option)
                && non_phi_users.get(&option).is_none_or(|non_phi_user| {
                    non_phi_user.iter().all(|&this_non_phi_user| {
                        is_bitcast_i32_to_f32(self, this_non_phi_user, option)
                    })
                })
        });

        let prune = |candidates: &mut HashSet<u32>| loop {
            let earlier = candidates.len();
            let snapshot = candidates.clone();
            candidates.retain(|&option| {
                let consumers_ok = phi_consumers.get(&option).is_none_or(|phi_consumer| {
                    phi_consumer
                        .iter()
                        .all(|this_phi_consumer| snapshot.contains(this_phi_consumer))
                });
                if !consumers_ok {
                    return false;
                }
                let Op::Phi(inc) = &self.insts[option as usize].op else {
                    return false;
                };
                inc.iter().all(|&(item, _)| match item {
                    V::Inst(source) => {
                        snapshot.contains(&source) || is_bitcast_f32_to_i32(self, item).is_some()
                    }
                    V::Const(c) => match self.consts[c as usize].1 {
                        Const::Int(bit_pattern) => {
                            let b32 = bit_pattern as u32;
                            !((b32 & 0x7fc0_0000) == 0x7f80_0000 && (b32 & 0x003f_ffff) != 0)
                        }
                        Const::Undef => true,
                        _ => false,
                    },
                    _ => false,
                })
            });
            if candidates.len() == earlier {
                break;
            }
        };
        prune(&mut candidates);

        let mut reaches_bitcast: HashSet<u32> = candidates
            .iter()
            .copied()
            .filter(|option| !non_phi_users.get(option).is_none_or(Vec::is_empty))
            .collect();
        loop {
            let earlier = reaches_bitcast.len();
            for &option in &candidates {
                if !reaches_bitcast.contains(&option)
                    && phi_consumers.get(&option).is_some_and(|phi_consumer| {
                        phi_consumer
                            .iter()
                            .any(|this_phi_consumer| reaches_bitcast.contains(this_phi_consumer))
                    })
                {
                    reaches_bitcast.insert(option);
                }
            }
            if reaches_bitcast.len() == earlier {
                break;
            }
        }
        candidates.retain(|option| reaches_bitcast.contains(option));
        prune(&mut candidates);
        if candidates.is_empty() {
            return false;
        }

        let mut replacement: Vec<Option<V>> = vec![None; self.insts.len()];
        for &option in &candidates {
            if let Some(users) = non_phi_users.get(&option) {
                for &user in users {
                    replacement[user as usize] = Some(V::Inst(option));
                }
            }
        }
        let mut new_phis: Vec<(u32, Vec<(V, usize)>)> = Vec::with_capacity(candidates.len());
        let mut cand_list: Vec<u32> = candidates.iter().copied().collect();
        cand_list.sort_unstable();
        for item in cand_list {
            let Op::Phi(inc) = self.insts[item as usize].op.clone() else {
                continue;
            };
            let mut next_inc = Vec::with_capacity(inc.len());
            for (v, predicate_block) in inc {
                let mapped = match v {
                    V::Inst(source) if candidates.contains(&source) => V::Inst(source),
                    V::Inst(source) => match self.insts[source as usize].op {
                        Op::Cast(Cast::Bitcast, f_value) => resolve(&replacement, f_value),
                        _ => unreachable!(),
                    },
                    V::Const(c) => match self.consts[c as usize].1 {
                        Const::Int(bit_pattern) => self.f32(bit_pattern as u32),
                        Const::Undef => self.undef(f32t),
                        _ => unreachable!(),
                    },
                    _ => unreachable!(),
                };
                next_inc.push((mapped, predicate_block));
            }
            new_phis.push((item, next_inc));
        }
        for (p, next_inc) in new_phis {
            self.insts[p as usize].ty = f32t;
            self.insts[p as usize].op = Op::Phi(next_inc);
        }
        for block in &mut self.blocks {
            block
                .body
                .retain(|&identifier| replacement[identifier as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = block.term {
                block.term = Some(Term::CondBr(resolve(&replacement, c), t, f));
            }
        }
        let (blocks, instructions) = (&self.blocks, &mut self.insts);
        for block in blocks {
            for &item in block.phis.iter().chain(&block.body) {
                map_operands(&mut instructions[item as usize].op, |v| {
                    resolve(&replacement, v)
                });
            }
        }
        true
    }

    pub(super) fn gather_guarded_stores(&mut self) -> bool {
        let block_count = self.blocks.len();
        let reached = self.reached();
        let effects = self.effects();
        let mut predicates = vec![0usize; block_count];
        for index in (0..block_count).filter(|&index| reached[index]) {
            for &item in successors(self.blocks[index].term).iter() {
                predicates[item] += 1;
            }
        }
        let mut modified = false;
        for index in (0..block_count).filter(|&index| reached[index]) {
            let Some(Term::CondBr(test, arm, join)) = self.blocks[index].term else {
                continue;
            };
            let Some(Term::CondBr(again, next_arm, next_join)) = self.blocks[join].term else {
                continue;
            };
            let apart = [index, arm, join, next_arm, next_join];
            if (0..4).any(|this_index| apart[this_index + 1..].contains(&apart[this_index]))
                || arm == 0
                || next_arm == 0
            {
                continue;
            }
            let alone = |m: &Self, number: usize, origin: usize| {
                predicates[number] == origin && m.blocks[number].phis.is_empty()
            };
            if again != test
                || !alone(self, arm, 1)
                || !alone(self, join, 2)
                || !alone(self, next_arm, 1)
                || !matches!(self.blocks[arm].term, Some(Term::Br(to)) if to == join)
                || self.blocks[arm].body.is_empty()
                || !self.blocks[arm]
                    .body
                    .iter()
                    .all(|&i| matches!(self.insts[i as usize].op, Op::Store(..) | Op::Gep(..)))
            {
                continue;
            }
            let computes = self.blocks[join].body.iter().all(|&this_body| {
                match &self.insts[this_body as usize].op {
                    Op::Bin(..)
                    | Op::Cast(..)
                    | Op::Cmp(..)
                    | Op::Select(..)
                    | Op::Extract(..)
                    | Op::Gep(..) => true,
                    Op::Call(f, _) => effects[*f as usize] == Effect::Pure,
                    _ => false,
                }
            });
            if !computes {
                continue;
            }
            let mut moved = mem::take(&mut self.blocks[arm].body);
            moved.append(&mut self.blocks[next_arm].body);
            self.blocks[next_arm].body = moved;
            self.blocks[index].term = Some(Term::Br(join));
            predicates[arm] = 0;
            predicates[join] = 1;
            modified = true;
        }
        modified
    }

    /// Simplifies the CFG in place (`CondBr(_, t, t)` -> `Br(t)`, single-pred
    /// chain coalescing, empty phi-free trampoline threading, #3758).
    fn simplify_cfg(&mut self) -> bool {
        let block_count = self.blocks.len();
        if block_count <= 1 {
            return false;
        }
        let mut reached = self.reached();
        let mut predicate_count = vec![0usize; block_count];
        for index in 0..block_count {
            if !reached[index] {
                continue;
            }
            for &item in successors(self.blocks[index].term).iter() {
                predicate_count[item] += 1;
            }
        }
        let mut replacement: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut any_changed = false;
        let mut any_phi_replaced = false;

        loop {
            let mut round = false;

            for index in 0..block_count {
                if !reached[index] {
                    continue;
                }
                let Some(Term::CondBr(_, t, f)) = self.blocks[index].term else {
                    continue;
                };
                if t != f {
                    continue;
                }
                let mut can_fold = true;
                for &item in &self.blocks[t].phis {
                    let Op::Phi(incoming) = &self.insts[item as usize].op else {
                        can_fold = false;
                        break;
                    };
                    let mut values = incoming
                        .iter()
                        .filter(|&&(_, origin)| origin == index)
                        .map(|&(this_item, _)| resolve(&replacement, this_item));
                    if let Some(first) = values.next()
                        && !values.all(|value| value == first)
                    {
                        can_fold = false;
                        break;
                    }
                }
                if !can_fold {
                    continue;
                }
                for &item in &self.blocks[t].phis {
                    if let Op::Phi(incoming) = &mut self.insts[item as usize].op {
                        let mut kept_one = false;
                        incoming.retain(|&(_, origin)| {
                            if origin == index {
                                if kept_one {
                                    return false;
                                }
                                kept_one = true;
                            }
                            true
                        });
                    }
                }
                self.blocks[index].term = Some(Term::Br(t));
                predicate_count[t] -= 1;
                round = true;
                any_changed = true;
            }

            for index in 0..block_count {
                if !reached[index] {
                    continue;
                }
                while let Some(Term::Br(second)) = self.blocks[index].term {
                    if second == 0 || second == index || predicate_count[second] != 1 {
                        break;
                    }
                    let mut phi_values: Vec<(u32, V)> = Vec::new();
                    let mut succeeded = true;
                    for &item in &self.blocks[second].phis {
                        let Op::Phi(incoming) = &self.insts[item as usize].op else {
                            succeeded = false;
                            break;
                        };
                        let mut from_a = incoming
                            .iter()
                            .filter(|&&(_, origin)| origin == index)
                            .map(|&(this_item, _)| resolve(&replacement, this_item));
                        let Some(first) = from_a.next() else {
                            succeeded = false;
                            break;
                        };
                        if !from_a.all(|this_from_a| this_from_a == first) {
                            succeeded = false;
                            break;
                        }
                        if let V::Inst(instruction) = first
                            && self.blocks[second].phis.contains(&instruction)
                        {
                            succeeded = false;
                            break;
                        }
                        phi_values.push((item, first));
                    }
                    if !succeeded {
                        break;
                    }
                    for (p, v) in phi_values {
                        replacement[p as usize] = Some(v);
                        any_phi_replaced = true;
                    }
                    let b_body = mem::take(&mut self.blocks[second].body);
                    let b_term = self.blocks[second].term.take();
                    self.blocks[second].phis.clear();
                    self.blocks[index].body.extend(b_body);
                    self.blocks[index].term = b_term;
                    reached[second] = false;
                    predicate_count[second] = 0;

                    let succs = successors(b_term);
                    for (idx, &succ) in succs.iter().enumerate() {
                        if succs[..idx].contains(&succ) {
                            continue;
                        }
                        for &item in &self.blocks[succ].phis {
                            if let Op::Phi(incoming) = &mut self.insts[item as usize].op {
                                for (_, origin) in incoming.iter_mut() {
                                    if *origin == second {
                                        *origin = index;
                                    }
                                }
                            }
                        }
                    }
                    round = true;
                    any_changed = true;
                }
            }

            for index in 1..block_count {
                if !reached[index] {
                    continue;
                }
                if !self.blocks[index].phis.is_empty() || !self.blocks[index].body.is_empty() {
                    continue;
                }
                let Some(Term::Br(t)) = self.blocks[index].term else {
                    continue;
                };
                if t == index || !self.blocks[t].phis.is_empty() {
                    continue;
                }
                for this_index in 0..block_count {
                    if !reached[this_index] || this_index == index {
                        continue;
                    }
                    match self.blocks[this_index].term {
                        Some(Term::Br(target)) if target == index => {
                            self.blocks[this_index].term = Some(Term::Br(t));
                            predicate_count[index] -= 1;
                            predicate_count[t] += 1;
                        }
                        Some(Term::CondBr(c, mut left, mut right))
                            if left == index || right == index =>
                        {
                            if left == index {
                                left = t;
                                predicate_count[index] -= 1;
                                predicate_count[t] += 1;
                            }
                            if right == index {
                                right = t;
                                predicate_count[index] -= 1;
                                predicate_count[t] += 1;
                            }
                            self.blocks[this_index].term = Some(Term::CondBr(c, left, right));
                        }
                        _ => {}
                    }
                }
                debug_assert_eq!(predicate_count[index], 0);
                reached[index] = false;
                self.blocks[index].term = None;
                predicate_count[t] -= 1;
                round = true;
                any_changed = true;
            }

            if !round {
                break;
            }
        }

        if any_phi_replaced {
            for index in 0..block_count {
                if !reached[index] {
                    continue;
                }
                if let Some(Term::CondBr(c, t, f)) = self.blocks[index].term {
                    self.blocks[index].term = Some(Term::CondBr(resolve(&replacement, c), t, f));
                }
            }
            let (blocks, instructions) = (&self.blocks, &mut self.insts);
            for (index, block) in blocks.iter().enumerate() {
                if !reached[index] {
                    continue;
                }
                for &item in block.phis.iter().chain(&block.body) {
                    map_operands(&mut instructions[item as usize].op, |v| {
                        resolve(&replacement, v)
                    });
                }
            }
        }

        any_changed
    }

    fn dominates(idom: &[usize], number: usize, mut this_number: usize) -> bool {
        loop {
            if this_number == number {
                return true;
            }
            let p = idom[this_number];
            if p == this_number || p == usize::MAX {
                return false;
            }
            this_number = p;
        }
    }

    /// True if `idx` can execute in the loop preheader without altering faults or
    /// wave/quad semantics (`in_header`: block unconditionally executes whenever
    /// the loop header runs).
    /// True if `v` is provably a clamped/constant heap descriptor index so
    /// speculating `createHandleFromHeap` stays in-bounds and fault-free.
    fn is_clamped_heap_index(&self, v: V) -> bool {
        if self.int_k(v).is_some() {
            return true;
        }
        let V::Inst(instruction) = v else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Call(f, arguments) => {
                let name = self.funcs[*f as usize].name.as_str();
                (name == "dx.op.binary.i32"
                    && arguments
                        .first()
                        .is_some_and(|&argument| self.int_k(argument) == Some((32, 40)))
                    && arguments
                        .get(2)
                        .is_some_and(|&lim| self.int_k(lim).is_some()))
                    || (name == "dx.op.waveReadLaneFirst.i32"
                        && arguments
                            .get(1)
                            .is_some_and(|&source| self.is_clamped_heap_index(source)))
            }
            Op::Bin(Bin::Or | Bin::Add, left, right, _) => {
                (self.int_k(*right).is_some() && self.is_clamped_heap_index(*left))
                    || (self.int_k(*left).is_some() && self.is_clamped_heap_index(*right))
            }
            _ => false,
        }
    }

    fn is_hoistable_pure(
        &self,
        effects: &[Effect],
        global_uni: &[bool],
        index: u32,
        in_header: bool,
    ) -> bool {
        if self.class(effects, index) != Effect::Pure {
            return false;
        }
        let is_u = |v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(instruction) => global_uni[instruction as usize],
        };
        match &self.insts[index as usize].op {
            Op::Bin(op, ..) => in_header || !matches!(op, Bin::SDiv | Bin::UDiv | Bin::URem),
            Op::Call(f, arguments) => {
                let name = self.func_name(*f);
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                if short.starts_with("deriv") {
                    return false;
                }
                if name == "dx.op.createHandleFromHeap" {
                    let non_uniform = arguments
                        .get(3)
                        .is_some_and(|&argument| self.int_k(argument) == Some((1, 1)));
                    if non_uniform {
                        return false;
                    }
                    let index_uniform = arguments.get(1).is_some_and(|&argument| is_u(argument));
                    return index_uniform
                        && (in_header
                            || arguments
                                .get(1)
                                .is_some_and(|&argument| self.is_clamped_heap_index(argument)));
                }
                if name == "dx.op.createHandleFromBinding" {
                    let non_uniform = arguments
                        .get(3)
                        .is_some_and(|&argument| self.int_k(argument) == Some((1, 1)));
                    if non_uniform || !arguments.get(2).is_none_or(|&argument| is_u(argument)) {
                        return false;
                    }
                }
                if self.is_host_table_read(index) {
                    return in_header;
                }
                true
            }
            _ => true,
        }
    }

    fn operands_outside_loop(
        &self,
        definition_block: &[usize],
        in_loop: &[bool],
        operation: &Op,
    ) -> bool {
        let mut succeeded = true;
        for_each_operand(operation, |v| {
            if let V::Inst(instruction) = v {
                let db = definition_block[instruction as usize];
                if db == usize::MAX || in_loop[db] {
                    succeeded = false;
                }
            }
        });
        succeeded
    }

    /// [`REUSE`]: hoists pure loop-invariant instructions (handles, annotations,
    /// cbuffer/immutable-table loads, invariant address arithmetic) out of
    /// natural loops into their single unconditional preheader.
    fn hoist_loop_invariant(&mut self) -> bool {
        let block_count = self.blocks.len();
        if block_count == 0 {
            return false;
        }
        let tree = self.dominator_tree();
        let mut headers: HashMap<usize, Vec<usize>> = HashMap::default();
        for &item in &tree.order {
            for &this_item in &tree.preds[item] {
                if Self::dominates(&tree.idom, item, this_item) {
                    headers.entry(item).or_default().push(this_item);
                }
            }
        }
        if headers.is_empty() {
            return false;
        }
        let effects = self.effects();
        let global_uni = self.wave_uniform_set();
        let mut definition_block = vec![usize::MAX; self.insts.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            for &item in &block.phis {
                definition_block[item as usize] = index;
            }
            for &identifier in &block.body {
                definition_block[identifier as usize] = index;
            }
        }
        let mut any_changed = false;
        // Innermost headers appear latest in reverse postorder; outer loops may
        // still inherit newly hoisted instructions, so iterate while progress holds.
        loop {
            let mut round_changed = false;
            for &h in tree.order.iter().rev() {
                let Some(tails) = headers.get(&h) else {
                    continue;
                };
                let preheader = tree.idom[h];
                if preheader == h
                    || preheader >= block_count
                    || !matches!(self.blocks[preheader].term, Some(Term::Br(t)) if t == h)
                {
                    continue;
                }
                let mut in_loop = vec![false; block_count];
                in_loop[h] = true;
                let mut workload = Vec::new();
                for &tail in tails {
                    if !in_loop[tail] {
                        in_loop[tail] = true;
                        workload.push(tail);
                    }
                }
                while let Some(b) = workload.pop() {
                    for &item in &tree.preds[b] {
                        if item < block_count && !in_loop[item] {
                            in_loop[item] = true;
                            workload.push(item);
                        }
                    }
                }
                if !tree.preds[h]
                    .iter()
                    .all(|&predicate| in_loop[predicate] || predicate == preheader)
                {
                    continue;
                }
                let loop_blocks: Vec<usize> = tree
                    .order
                    .iter()
                    .copied()
                    .filter(|&this_order| in_loop[this_order])
                    .collect();
                let mut hoisted = Vec::new();
                for &loop_block in &loop_blocks {
                    let in_header = loop_block == h;
                    let content = mem::take(&mut self.blocks[loop_block].body);
                    let mut keep = Vec::with_capacity(content.len());
                    for identifier in content {
                        if self.is_hoistable_pure(&effects, &global_uni, identifier, in_header)
                            && self.operands_outside_loop(
                                &definition_block,
                                &in_loop,
                                &self.insts[identifier as usize].op,
                            )
                        {
                            definition_block[identifier as usize] = preheader;
                            hoisted.push(identifier);
                            round_changed = true;
                            any_changed = true;
                        } else {
                            keep.push(identifier);
                        }
                    }
                    self.blocks[loop_block].body = keep;
                }
                if !hoisted.is_empty() {
                    self.blocks[preheader].body.extend(hoisted);
                }
            }
            if !round_changed {
                break;
            }
        }
        any_changed
    }

    fn emit_dx_op(
        &mut self,
        block: usize,
        suffix: &str,
        attribute: Attr,
        result: Ty,
        opcode: u32,
        arguments: &[V],
    ) -> V {
        let i32t = self.int(32);
        let mut parameters = Vec::with_capacity(arguments.len() + 1);
        parameters.push(i32t);
        for &argument in arguments {
            parameters.push(self.type_of(argument));
        }
        let fty = self.func_ty(result, parameters);
        self.ptr(fty);
        let fn_v = self.function(&format!("dx.op.{suffix}"), fty, Some(attribute), false);
        let mut call_arguments = Vec::with_capacity(arguments.len() + 1);
        call_arguments.push(self.i32(opcode));
        call_arguments.extend_from_slice(arguments);
        self.call(block, fn_v, call_arguments)
    }

    /// Computes which SSA values are guaranteed wave-uniform across all active lanes.
    fn wave_uniform_set(&self) -> Vec<bool> {
        self.wave_uniformity(Scope::plain(), Self::wave_uniform_set_from)
            .1
    }

    fn wave_uniform_set_from(&self, unified: &UniformAnalysis) -> Vec<bool> {
        let mut uni = vec![false; self.insts.len()];
        let tree = (!self.blocks.is_empty()).then(|| self.dominator_tree());
        let mut definition_block = vec![usize::MAX; self.insts.len()];
        let mut entry_before_discard = vec![false; self.insts.len()];
        let entry_has_no_predicates = tree
            .as_ref()
            .is_some_and(|this_tree| this_tree.preds[0].is_empty());
        for (index, block) in self.blocks.iter().enumerate() {
            for &item in &block.phis {
                definition_block[item as usize] = index;
            }
            let mut saw_discard = false;
            for &identifier in &block.body {
                definition_block[identifier as usize] = index;
                if index == 0 && entry_has_no_predicates && !saw_discard {
                    if let Op::Call(f, _) = &self.insts[identifier as usize].op
                        && self.funcs[*f as usize].name == "dx.op.discard"
                    {
                        saw_discard = true;
                    } else {
                        entry_before_discard[identifier as usize] = true;
                    }
                }
            }
        }
        let operation_uniform = |identifier: u32, uni: &[bool]| -> bool {
            let is_u = |v: V| match v {
                V::Const(_) | V::Global(_) | V::Func(_) => true,
                V::Inst(instruction) => uni[instruction as usize],
            };
            match &self.insts[identifier as usize].op {
                Op::Bin(_, left, right, _) | Op::Cmp(_, left, right) => is_u(*left) && is_u(*right),
                Op::Cast(_, v) | Op::Extract(v, _) => is_u(*v),
                // Only addrspace 3 (LDS group-shared) loads/GEPs can be wave-uniform;
                // addrspace 0 (`alloca`) is thread-private and must NEVER be marked uniform.
                Op::Load(p) => {
                    matches!(self.types[self.type_of(*p).0 as usize], TypeDef::Ptr(_, 3))
                        && is_u(*p)
                }
                Op::Gep(_, p, index) => {
                    matches!(self.types[self.type_of(*p).0 as usize], TypeDef::Ptr(_, 3))
                        && is_u(*p)
                        && index.iter().all(|&this_index| is_u(this_index))
                }
                Op::Select(c, t, f) => {
                    (is_u(*t) && is_u(*f))
                        && (is_u(*c)
                            || self.wave_rlf_arg(*t) == Some(*f)
                            || self.wave_rlf_arg(*f) == Some(*t))
                }
                Op::Phi(incoming) => {
                    let Some(ref tree) = tree else {
                        return false;
                    };
                    let second = definition_block[identifier as usize];
                    if second == usize::MAX || second == 0 || tree.idom[second] == usize::MAX {
                        return false;
                    }
                    if !incoming.iter().all(|&(item, _)| is_u(item)) {
                        return false;
                    }
                    let n_blocks = self.blocks.len();
                    let mut visited = vec![false; n_blocks];
                    let mut can_escape = vec![false; n_blocks];
                    let mut region = Vec::new();
                    let mut stack = Vec::new();
                    for &(_, predicate) in incoming {
                        if predicate >= n_blocks || tree.idom[predicate] == usize::MAX {
                            return false;
                        }
                        let stop = if Self::dominates(&tree.idom, second, predicate) {
                            second
                        } else {
                            tree.idom[second]
                        };
                        for &item in &region {
                            visited[item] = false;
                            can_escape[item] = false;
                        }
                        region.clear();
                        stack.clear();
                        stack.push(predicate);
                        visited[predicate] = true;
                        region.push(predicate);
                        while let Some(x) = stack.pop() {
                            if x == stop {
                                continue;
                            }
                            if x == 0 {
                                return false;
                            }
                            for &item in &tree.preds[x] {
                                if !visited[item] {
                                    visited[item] = true;
                                    region.push(item);
                                    stack.push(item);
                                }
                            }
                        }
                        let mut changed_esc = true;
                        while changed_esc {
                            changed_esc = false;
                            for &item in &region {
                                if item == predicate || item == stop || can_escape[item] {
                                    continue;
                                }
                                let escapes =
                                    successors(self.blocks[item].term).iter().any(|&this_item| {
                                        !visited[this_item]
                                            || (stop == second && this_item == stop)
                                            || (this_item != predicate
                                                && this_item != stop
                                                && can_escape[this_item])
                                    });
                                if escapes {
                                    can_escape[item] = true;
                                    changed_esc = true;
                                }
                            }
                        }
                        for &item in &region {
                            let Some(Term::CondBr(c, t, f)) = self.blocks[item].term else {
                                continue;
                            };
                            if is_u(c) {
                                continue;
                            }
                            if item == predicate || item == stop {
                                return false;
                            }
                            if !visited[t]
                                || !visited[f]
                                || (stop == second && (t == stop || f == stop))
                                || can_escape[t]
                                || can_escape[f]
                            {
                                return false;
                            }
                        }
                    }
                    true
                }
                Op::Call(f, arguments) => {
                    let name = self.funcs[*f as usize].name.as_str();
                    let short = name.strip_prefix("dx.op.").unwrap_or(name);
                    if short.starts_with("groupId.") {
                        true
                    } else if short.starts_with("waveReadLaneFirst.") {
                        arguments.get(1).is_some_and(|&argument| is_u(argument))
                    } else if entry_before_discard[identifier as usize]
                        && (short.starts_with("waveActiveAllEqual.")
                            || short.starts_with("waveActiveOp.")
                            || short.starts_with("waveActiveBit.")
                            || short == "waveAnyTrue"
                            || short == "waveAllTrue"
                            || short == "waveActiveBallot")
                    {
                        true
                    } else if short == "createHandleFromBinding" {
                        arguments
                            .get(3)
                            .is_some_and(|&argument| self.int_k(argument) == Some((1, 0)))
                            && arguments.get(2).is_none_or(|&index| is_u(index))
                    } else if short.starts_with("cbufferLoadLegacy.") {
                        arguments.get(1).is_some_and(|&argument| is_u(argument))
                            && arguments.get(2).is_some_and(|&table_row| is_u(table_row))
                    } else if short == "createHandleFromHeap" {
                        arguments.get(1).is_some_and(|&index| is_u(index))
                    } else if short == "annotateHandle" {
                        arguments.get(1).is_some_and(|&argument| is_u(argument))
                    } else if short.starts_with("rawBufferLoad.") {
                        self.raw_srv_load(identifier).is_some()
                            && arguments.get(1).is_some_and(|&argument| is_u(argument))
                            && arguments.get(2).is_some_and(|&index| is_u(index))
                            && arguments.get(3).is_none_or(|&off| {
                                matches!(
                                    off,
                                    V::Const(c) if matches!(self.consts[c as usize].1, Const::Undef)
                                ) || is_u(off)
                            })
                    } else if short.starts_with("unary.") {
                        arguments
                            .first()
                            .and_then(|&argument| self.int_k(argument))
                            .is_some_and(|(_, code)| !matches!(code, 83..=86))
                            && arguments.iter().skip(1).all(|&argument| is_u(argument))
                    } else if short.starts_with("unaryBits.")
                        || short.starts_with("binary.")
                        || short.starts_with("binaryWithTwoOuts.")
                        || short.starts_with("tertiary.")
                        || short.starts_with("isSpecialFloat.")
                        || short.starts_with("dot")
                    {
                        arguments.iter().skip(1).all(|&argument| is_u(argument))
                    } else {
                        false
                    }
                }
                _ => false,
            }
        };
        for id in 0..self.insts.len() as u32 {
            if definition_block[id as usize] != usize::MAX
                && matches!(
                    self.insts[id as usize].op,
                    Op::Bin(..)
                        | Op::Cmp(..)
                        | Op::Cast(..)
                        | Op::Extract(..)
                        | Op::Select(..)
                        | Op::Phi(..)
                        | Op::Call(..)
                )
                && (!unified.reached(V::Inst(id)) || unified.level(V::Inst(id)) <= Level::Wave)
            {
                uni[id as usize] = true;
            }
        }
        loop {
            let mut modified = false;
            for index in 0..self.insts.len() as u32 {
                if uni[index as usize] && !operation_uniform(index, &uni) {
                    uni[index as usize] = false;
                    modified = true;
                }
            }
            if !modified {
                break;
            }
        }
        #[cfg(test)]
        super::uniform_analysis::oracle::values(
            self,
            Scope::plain(),
            &[("wave_uniform_set", Level::Wave, uni.as_slice())],
        );
        uni
    }

    /// Eliminates `dx.op.waveReadLaneFirst.*(v)` when `v` is provably wave-uniform,
    /// and clears `nonUniformIndex` on `dx.op.createHandleFromHeap` when its index is
    /// provably wave-uniform. Wave-intrinsic uniformity is tracked strictly block-locally
    /// (and cleared on `dx.op.discard`) so uniformity inside a divergent loop cannot leak
    /// across loop exits.
    fn fold_uniform_wave_reads(&mut self) -> bool {
        let (unified, uni) = self.wave_uniformity(Scope::plain(), Self::wave_uniform_set_from);
        let admit = |local: &mut HashSet<u32>, identifier: u32| {
            if !unified.reached(V::Inst(identifier))
                || unified.defined_level(V::Inst(identifier)) <= Level::Wave
            {
                local.insert(identifier);
            }
        };
        // Keep `nonUniformIndex = true` on handles that feed `dx.op.getDimensions`
        // (directly or via `annotateHandle`) to prevent AMD `amdxc64.dll+0x861b9f` crashes.
        let mut keep_nu = vec![false; self.insts.len()];
        for block in &self.blocks {
            for &identifier in &block.body {
                let Some(instruction) = self.insts.get(identifier as usize) else {
                    continue;
                };
                if let Op::Call(f, arguments) = &instruction.op
                    && self
                        .funcs
                        .get(*f as usize)
                        .is_some_and(|function| function.name == "dx.op.getDimensions")
                    && let Some(&V::Inst(mut this_instruction)) = arguments.get(1)
                {
                    if let Some(slot) = keep_nu.get_mut(this_instruction as usize) {
                        *slot = true;
                    }
                    if let Some(h_instruction) = self.insts.get(this_instruction as usize)
                        && let Op::Call(af, aargs) = &h_instruction.op
                        && self
                            .funcs
                            .get(*af as usize)
                            .is_some_and(|function| function.name == "dx.op.annotateHandle")
                        && let Some(&V::Inst(nested)) = aargs.get(1)
                    {
                        this_instruction = nested;
                        if let Some(slot) = keep_nu.get_mut(this_instruction as usize) {
                            *slot = true;
                        }
                    }
                }
            }
        }
        let mut replacement: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut clear_nu: Vec<usize> = Vec::new();
        let mut all_equal_ids: Vec<u32> = Vec::new();
        let mut substituted: Vec<u32> = Vec::new();
        let is_u = |v: V, local: &HashSet<u32>| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(instruction) => uni[instruction as usize] || local.contains(&instruction),
        };
        #[cfg(test)]
        let mut oracle_local: Vec<u32> = Vec::new();
        for block in &self.blocks {
            let mut local_uni: HashSet<u32> = HashSet::default();
            for &identifier in &block.body {
                match &self.insts[identifier as usize].op {
                    Op::Bin(_, left, right, _) | Op::Cmp(_, left, right) => {
                        if is_u(*left, &local_uni) && is_u(*right, &local_uni) {
                            admit(&mut local_uni, identifier);
                        }
                    }
                    Op::Cast(_, v) | Op::Extract(v, _) => {
                        if is_u(*v, &local_uni) {
                            admit(&mut local_uni, identifier);
                        }
                    }
                    Op::Load(p) => {
                        if matches!(self.types[self.type_of(*p).0 as usize], TypeDef::Ptr(_, 3))
                            && is_u(*p, &local_uni)
                        {
                            admit(&mut local_uni, identifier);
                        }
                    }
                    Op::Gep(_, p, index) => {
                        if matches!(self.types[self.type_of(*p).0 as usize], TypeDef::Ptr(_, 3))
                            && is_u(*p, &local_uni)
                            && index.iter().all(|&this_index| is_u(this_index, &local_uni))
                        {
                            admit(&mut local_uni, identifier);
                        }
                    }
                    Op::Select(c, t, f) => {
                        if is_u(*c, &local_uni) && is_u(*t, &local_uni) && is_u(*f, &local_uni) {
                            admit(&mut local_uni, identifier);
                        }
                    }
                    Op::Call(f, arguments) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        let short = name.strip_prefix("dx.op.").unwrap_or(name);
                        if short == "discard" {
                            #[cfg(test)]
                            oracle_local.extend(local_uni.iter().copied());
                            local_uni.clear();
                        } else if ((name.starts_with("dx.op.waveReadLaneFirst.")
                            && arguments
                                .first()
                                .is_some_and(|&argument| self.int_k(argument) == Some((32, 118))))
                            || (name.starts_with("dx.op.waveReadLaneAt.")
                                && arguments.first().is_some_and(|&argument| {
                                    self.int_k(argument) == Some((32, 117))
                                }))
                            || (name == "dx.op.waveAnyTrue"
                                && arguments.first().is_some_and(|&argument| {
                                    self.int_k(argument) == Some((32, 113))
                                }))
                            || (name == "dx.op.waveAllTrue"
                                && arguments.first().is_some_and(|&argument| {
                                    self.int_k(argument) == Some((32, 114))
                                })))
                            && let Some(&argument) = arguments.get(1)
                        {
                            if is_u(argument, &local_uni) {
                                replacement[identifier as usize] = Some(argument);
                                substituted.push(identifier);
                            }
                            if !name.starts_with("dx.op.waveReadLaneAt.")
                                || arguments.get(2).is_some_and(|&lane| is_u(lane, &local_uni))
                                || is_u(argument, &local_uni)
                            {
                                admit(&mut local_uni, identifier);
                            }
                        } else if name.starts_with("dx.op.waveActiveAllEqual.")
                            && arguments
                                .first()
                                .is_some_and(|&argument| self.int_k(argument) == Some((32, 115)))
                        {
                            // Restrict folding to integer types so float NaN != NaN is preserved.
                            if let Some(&argument) = arguments.get(1)
                                && self.int_bits(self.type_of(argument)).is_some()
                                && is_u(argument, &local_uni)
                            {
                                all_equal_ids.push(identifier);
                            }
                            admit(&mut local_uni, identifier);
                        } else if name.starts_with("dx.op.waveActiveOp.")
                            && arguments
                                .first()
                                .is_some_and(|&argument| self.int_k(argument) == Some((32, 119)))
                        {
                            if let Some(&argument) = arguments.get(1)
                                && arguments.get(2).is_some_and(|&kind| {
                                    matches!(self.int_k(kind), Some((8, 2 | 3)))
                                })
                                && is_u(argument, &local_uni)
                            {
                                replacement[identifier as usize] = Some(argument);
                                substituted.push(identifier);
                            }
                            admit(&mut local_uni, identifier);
                        } else if name.starts_with("dx.op.waveActiveBit.")
                            && arguments
                                .first()
                                .is_some_and(|&argument| self.int_k(argument) == Some((32, 120)))
                        {
                            if let Some(&argument) = arguments.get(1)
                                && arguments.get(2).is_some_and(|&kind| {
                                    matches!(self.int_k(kind), Some((8, 0 | 1)))
                                })
                                && is_u(argument, &local_uni)
                            {
                                replacement[identifier as usize] = Some(argument);
                                substituted.push(identifier);
                            }
                            admit(&mut local_uni, identifier);
                        } else if name == "dx.op.createHandleFromHeap" {
                            if let Some(&index) = arguments.get(1)
                                && is_u(index, &local_uni)
                            {
                                if !keep_nu[identifier as usize]
                                    && arguments.get(3).is_some_and(|&argument| {
                                        self.int_k(argument) == Some((1, 1))
                                    })
                                {
                                    clear_nu.push(identifier as usize);
                                }
                                admit(&mut local_uni, identifier);
                            }
                        } else if short == "waveActiveBallot" {
                            admit(&mut local_uni, identifier);
                        } else if short == "annotateHandle" {
                            if arguments
                                .get(1)
                                .is_some_and(|&argument| is_u(argument, &local_uni))
                            {
                                admit(&mut local_uni, identifier);
                            }
                        } else if short.starts_with("cbufferLoadLegacy.") {
                            if arguments
                                .get(1)
                                .is_some_and(|&argument| is_u(argument, &local_uni))
                                && arguments
                                    .get(2)
                                    .is_some_and(|&table_row| is_u(table_row, &local_uni))
                            {
                                admit(&mut local_uni, identifier);
                            }
                        } else if short.starts_with("rawBufferLoad.") {
                            if self.raw_srv_load(identifier).is_some()
                                && arguments.get(1).is_some_and(|&argument| is_u(argument, &local_uni))
                                && arguments.get(2).is_some_and(|&index| is_u(index, &local_uni))
                                && arguments.get(3).is_none_or(|&off| {
                                    matches!(
                                        off,
                                        V::Const(c) if matches!(self.consts[c as usize].1, Const::Undef)
                                    ) || is_u(off, &local_uni)
                                })
                            {
                                admit(&mut local_uni, identifier);
                            }
                        } else if short.starts_with("unary.") {
                            if arguments
                                .first()
                                .and_then(|&argument| self.int_k(argument))
                                .is_some_and(|(_, code)| !matches!(code, 83..=86))
                                && arguments
                                    .iter()
                                    .skip(1)
                                    .all(|&argument| is_u(argument, &local_uni))
                            {
                                admit(&mut local_uni, identifier);
                            }
                        } else if short.starts_with("unaryBits.")
                            || short.starts_with("binary.")
                            || short.starts_with("binaryWithTwoOuts.")
                            || short.starts_with("tertiary.")
                            || short.starts_with("isSpecialFloat.")
                            || short.starts_with("dot")
                        {
                            if arguments
                                .iter()
                                .skip(1)
                                .all(|&argument| is_u(argument, &local_uni))
                            {
                                admit(&mut local_uni, identifier);
                            }
                        }
                    }
                    _ => {}
                }
            }
            #[cfg(test)]
            oracle_local.extend(local_uni.iter().copied());
        }
        #[cfg(test)]
        super::uniform_analysis::oracle::fold(self, &uni, &oracle_local);
        unified.keep_uniform_substitutions(&mut replacement, &substituted);
        let mut any_replacement = replacement.iter().any(Option::is_some);
        if !all_equal_ids.is_empty() {
            let kt = self.bool(true);
            for all_equal_id in all_equal_ids {
                replacement[all_equal_id as usize] = Some(kt);
            }
            any_replacement = true;
        }
        if !any_replacement && clear_nu.is_empty() {
            return false;
        }
        if !clear_nu.is_empty() {
            let f_false = self.bool(false);
            for identifier in clear_nu {
                if let Op::Call(_, ref mut arguments) = self.insts[identifier].op {
                    arguments[3] = f_false;
                }
            }
        }
        if any_replacement {
            for instruction in &mut self.insts {
                map_operands(&mut instruction.op, |v| resolve(&replacement, v));
            }
            for block in &mut self.blocks {
                if let Some(Term::CondBr(c, t, f)) = block.term {
                    block.term = Some(Term::CondBr(resolve(&replacement, c), t, f));
                }
            }
        }
        true
    }

    fn wave_rlf_arg(&self, v: V) -> Option<V> {
        let V::Inst(instruction) = v else { return None };
        let Op::Call(f, arguments) = &self.insts[instruction as usize].op else {
            return None;
        };
        if self.funcs[*f as usize]
            .name
            .starts_with("dx.op.waveReadLaneFirst.")
            && arguments
                .first()
                .is_some_and(|&argument| self.int_k(argument) == Some((32, 118)))
        {
            arguments.get(1).copied()
        } else {
            None
        }
    }

    /// Checks that `rlf_v`, after replacing `dx.op.waveReadLaneFirst(118, arg)`
    /// calls inside `hdr` with `arg`, is structurally equal to loop-invariant `inv_v`.
    fn strip_rlf_eq(&self, in_header: &[bool], rlf_v: V, inv_v: V, depth: u8) -> bool {
        if depth > 16 {
            return false;
        }
        if let Some(argument) = self.wave_rlf_arg(rlf_v) {
            return self.strip_rlf_eq(in_header, argument, inv_v, depth + 1);
        }
        if let V::Inst(instruction) = rlf_v
            && let Op::Select(_, t, f) = &self.insts[instruction as usize].op
            && (self.wave_rlf_arg(*t) == Some(*f) || self.wave_rlf_arg(*f) == Some(*t))
        {
            let nested = if self.wave_rlf_arg(*t) == Some(*f) {
                *f
            } else {
                *t
            };
            return self.strip_rlf_eq(in_header, nested, inv_v, depth + 1);
        }
        if let (Some(ka), Some(kb)) = (self.int_k(rlf_v), self.int_k(inv_v)) {
            return ka == kb;
        }
        if let V::Inst(instruction) = rlf_v
            && !in_header[instruction as usize]
        {
            return rlf_v == inv_v;
        }
        let (V::Inst(ri), V::Inst(ii)) = (rlf_v, inv_v) else {
            return rlf_v == inv_v;
        };
        if in_header[ii as usize] {
            return false;
        }
        match (&self.insts[ri as usize].op, &self.insts[ii as usize].op) {
            (Op::Cast(ca, xa), Op::Cast(cb, xb)) => {
                ca == cb && self.strip_rlf_eq(in_header, *xa, *xb, depth + 1)
            }
            (Op::Extract(xa, ia), Op::Extract(xb, ib)) => {
                ia == ib && self.strip_rlf_eq(in_header, *xa, *xb, depth + 1)
            }
            (Op::Bin(oa, la, ra, fa), Op::Bin(ob, lb, rb, fb)) if oa == ob && fa == fb => {
                let direct = self.strip_rlf_eq(in_header, *la, *lb, depth + 1)
                    && self.strip_rlf_eq(in_header, *ra, *rb, depth + 1);
                if direct {
                    return true;
                }
                matches!(oa, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && self.strip_rlf_eq(in_header, *la, *rb, depth + 1)
                    && self.strip_rlf_eq(in_header, *ra, *lb, depth + 1)
            }
            (Op::Cmp(pa, la, ra), Op::Cmp(pb, lb, rb)) if pa == pb => {
                let direct = self.strip_rlf_eq(in_header, *la, *lb, depth + 1)
                    && self.strip_rlf_eq(in_header, *ra, *rb, depth + 1);
                if direct {
                    return true;
                }
                matches!(
                    *pa,
                    pred::EQ | pred::NE | pred::OEQ | pred::ONE | pred::UEQ | pred::UNE
                ) && self.strip_rlf_eq(in_header, *la, *rb, depth + 1)
                    && self.strip_rlf_eq(in_header, *ra, *lb, depth + 1)
            }
            (Op::Select(ca, ta, fa), Op::Select(cb, tb, fb)) => {
                self.strip_rlf_eq(in_header, *ca, *cb, depth + 1)
                    && self.strip_rlf_eq(in_header, *ta, *tb, depth + 1)
                    && self.strip_rlf_eq(in_header, *fa, *fb, depth + 1)
            }
            _ => false,
        }
    }

    fn flatten_bool_and(&self, v: V, output: &mut Vec<V>, depth: u8) {
        if depth < 16
            && let V::Inst(instruction) = v
            && let Op::Bin(Bin::And, left, right, _) = self.insts[instruction as usize].op
        {
            self.flatten_bool_and(left, output, depth + 1);
            self.flatten_bool_and(right, output, depth + 1);
            return;
        }
        output.push(v);
    }

    fn collect_negated_conjuncts(&self, v: V, output: &mut Vec<V>, depth: u8) -> bool {
        if depth > 16 {
            return false;
        }
        let V::Inst(instruction) = v else {
            return false;
        };
        match self.insts[instruction as usize].op {
            Op::Bin(Bin::Xor, left, right, _) => {
                if self.int_k(right) == Some((1, 1)) {
                    self.flatten_bool_and(left, output, 0);
                    true
                } else if self.int_k(left) == Some((1, 1)) {
                    self.flatten_bool_and(right, output, 0);
                    true
                } else {
                    false
                }
            }
            Op::Select(condition, t, f) if self.int_k(f) == Some((1, 1)) => {
                self.flatten_bool_and(condition, output, 0);
                self.collect_negated_conjuncts(t, output, depth + 1)
            }
            Op::Select(condition, t, f) if self.int_k(t) == Some((1, 1)) => {
                let V::Inst(cid) = condition else {
                    return false;
                };
                let Op::Bin(Bin::Xor, left, right, _) = self.insts[cid as usize].op else {
                    return false;
                };
                if self.int_k(right) == Some((1, 1)) {
                    self.flatten_bool_and(left, output, 0);
                } else if self.int_k(left) == Some((1, 1)) {
                    self.flatten_bool_and(right, output, 0);
                } else {
                    return false;
                }
                self.collect_negated_conjuncts(f, output, depth + 1)
            }
            Op::Bin(Bin::Or, left, right, _) => {
                self.collect_negated_conjuncts(left, output, depth + 1)
                    && self.collect_negated_conjuncts(right, output, depth + 1)
            }
            _ => false,
        }
    }

    fn operand_use_counts(&self) -> Vec<u32> {
        let mut uses = vec![0u32; self.insts.len()];
        for block in &self.blocks {
            for &identifier in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        uses[instruction as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), _, _)) = block.term {
                uses[c as usize] += 1;
            }
        }
        uses
    }

    /// [`FOLD`]: collapses single-block `dx.op.waveReadLaneFirst` waterfall
    /// self-loops whose match payload is loop-invariant (pure ALU / reads) and
    /// whose match condition compares `waveReadLaneFirst`-scalarized tuple words
    /// against the lane's own pre-loop tuple over `>= 64` iterations.
    fn collapse_invariant_wave_waterfalls(&mut self) -> bool {
        let n_blocks = self.blocks.len();
        if n_blocks < 3 {
            return false;
        }
        let has_self_loop_header = self.blocks.iter().enumerate().skip(1).any(|(b, blk)| {
            !blk.phis.is_empty()
                && matches!(blk.term, Some(Term::CondBr(_, t, f)) if (t == b) != (f == b))
        });
        if !has_self_loop_header {
            return false;
        }
        let effects = self.effects();
        let mut predicates: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
        for (index, block) in self.blocks.iter().enumerate() {
            for &item in successors(block.term).iter() {
                predicates[item].push(index);
            }
        }
        let mut entry_uses: Option<Vec<u32>> = None;
        let mut global_uni: Option<Vec<bool>> = None;

        let mut replacement: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut any = false;

        for hdr in 1..n_blocks {
            if predicates[hdr].len() != 2 {
                continue;
            }
            let pre = if predicates[hdr][0] == hdr && predicates[hdr][1] != hdr {
                predicates[hdr][1]
            } else if predicates[hdr][1] == hdr && predicates[hdr][0] != hdr {
                predicates[hdr][0]
            } else {
                continue;
            };
            if !matches!(self.blocks[pre].term, Some(Term::Br(t)) if t == hdr) {
                continue;
            }
            let Some(Term::CondBr(condition_v, t_block, f_block)) = self.blocks[hdr].term else {
                continue;
            };
            let (cont_on_true, exit_b) = if t_block == hdr && f_block != hdr {
                (true, f_block)
            } else if f_block == hdr && t_block != hdr {
                (false, t_block)
            } else {
                continue;
            };
            if self.blocks[hdr].phis.is_empty() {
                continue;
            }

            // Ensure no writes or unsupported wave/quad ops inside `hdr`.
            let effects_ok = self.blocks[hdr].body.iter().all(|&identifier| {
                match self.class(&effects, identifier) {
                    Effect::Pure | Effect::Reads => true,
                    Effect::Lanes => self.wave_rlf_arg(V::Inst(identifier)).is_some(),
                    Effect::Writes => false,
                }
            });
            if !effects_ok {
                continue;
            }

            let mut in_hdr = vec![false; self.insts.len()];
            for &identifier in self.blocks[hdr].phis.iter().chain(&self.blocks[hdr].body) {
                in_hdr[identifier as usize] = true;
            }

            // Identify counter PHI (`i_phi = phi(0, i_phi + 1)`) and accumulator PHIs
            // (`acc = phi(init, select(match_cond, val_m, acc))`).
            let two_arm = |phi_id: u32| -> Option<(V, V)> {
                let Op::Phi(inc) = &self.insts[phi_id as usize].op else {
                    return None;
                };
                if inc.len() != 2 {
                    return None;
                }
                if inc[0].1 == pre && inc[1].1 == hdr {
                    Some((inc[0].0, inc[1].0))
                } else if inc[1].1 == pre && inc[0].1 == hdr {
                    Some((inc[1].0, inc[0].0))
                } else {
                    None
                }
            };

            let mut counter: Option<(u32, u32, u32)> = None;
            let mut acc_phis: Vec<(u32, u32)> = Vec::new();
            let mut match_condition: Option<V> = None;
            let mut phis_ok = true;
            for &phi_id in &self.blocks[hdr].phis {
                let Some((pre_v, back_v)) = two_arm(phi_id) else {
                    phis_ok = false;
                    break;
                };
                if let Some((w, 0)) = self.int_k(pre_v)
                    && let V::Inst(next_id) = back_v
                    && in_hdr[next_id as usize]
                    && let Op::Bin(Bin::Add, left, right, _) = self.insts[next_id as usize].op
                    && ((left == V::Inst(phi_id) && self.int_k(right) == Some((w, 1)))
                        || (right == V::Inst(phi_id) && self.int_k(left) == Some((w, 1))))
                {
                    if counter.is_some() {
                        phis_ok = false;
                        break;
                    }
                    counter = Some((phi_id, w, next_id));
                    continue;
                }
                let V::Inst(upd_id) = back_v else {
                    phis_ok = false;
                    break;
                };
                let Op::Select(sel_c, _, sel_f) = self.insts[upd_id as usize].op else {
                    phis_ok = false;
                    break;
                };
                if !in_hdr[upd_id as usize] || sel_f != V::Inst(phi_id) {
                    phis_ok = false;
                    break;
                }
                match match_condition {
                    None => match_condition = Some(sel_c),
                    Some(previous_c) if previous_c == sel_c => {}
                    Some(_) => {
                        phis_ok = false;
                        break;
                    }
                }
                acc_phis.push((phi_id, upd_id));
            }
            if !phis_ok {
                continue;
            }
            let Some((i_phi, count_w, i_next)) = counter else {
                continue;
            };
            if acc_phis.is_empty() != match_condition.is_none() {
                continue;
            }

            // Check either `cond_v == And(no_match, i_next < K)` (when looping on true)
            // or `cond_v == Or(match_cond, i_next >= K)` (when exiting on true), with `K >= 64`.
            let V::Inst(condition_id) = condition_v else {
                continue;
            };
            let is_bound = |v: V| -> bool {
                let V::Inst(instruction) = v else {
                    return false;
                };
                let Op::Cmp(p, x, y) = self.insts[instruction as usize].op else {
                    return false;
                };
                let next_v = V::Inst(i_next);
                if cont_on_true {
                    match (p, x == next_v, y == next_v) {
                        (pred::IULT, true, false) => {
                            self.int_k(y).is_some_and(|(w, k)| w == count_w && k >= 64)
                        }
                        (pred::IULE, true, false) => {
                            self.int_k(y).is_some_and(|(w, k)| w == count_w && k >= 63)
                        }
                        (pred::IUGT, false, true) => {
                            self.int_k(x).is_some_and(|(w, k)| w == count_w && k >= 64)
                        }
                        (pred::IUGE, false, true) => {
                            self.int_k(x).is_some_and(|(w, k)| w == count_w && k >= 63)
                        }
                        _ => false,
                    }
                } else {
                    match (p, x == next_v, y == next_v) {
                        (pred::IUGE, true, false) => {
                            self.int_k(y).is_some_and(|(w, k)| w == count_w && k >= 64)
                        }
                        (pred::IUGT, true, false) => {
                            self.int_k(y).is_some_and(|(w, k)| w == count_w && k >= 63)
                        }
                        (pred::IULE, false, true) => {
                            self.int_k(x).is_some_and(|(w, k)| w == count_w && k >= 64)
                        }
                        (pred::IULT, false, true) => {
                            self.int_k(x).is_some_and(|(w, k)| w == count_w && k >= 63)
                        }
                        _ => false,
                    }
                }
            };
            let mut conjs = Vec::new();
            let mut branch_ok = false;
            match self.insts[condition_id as usize].op {
                Op::Bin(Bin::And, ca, cb, _) if cont_on_true => {
                    let no_match = if is_bound(cb) {
                        Some(ca)
                    } else if is_bound(ca) {
                        Some(cb)
                    } else {
                        None
                    };
                    if let (Some(no_match), Some(mc)) = (no_match, match_condition) {
                        self.flatten_bool_and(mc, &mut conjs, 0);
                        let mut neg_conjs = Vec::new();
                        if self.collect_negated_conjuncts(no_match, &mut neg_conjs, 0)
                            && conjs.len() == neg_conjs.len()
                            && conjs.iter().all(|conj| neg_conjs.contains(conj))
                            && neg_conjs.iter().all(|neg_conj| conjs.contains(neg_conj))
                        {
                            branch_ok = true;
                        }
                    }
                }
                Op::Bin(Bin::Or, ca, cb, _) if !cont_on_true => {
                    let position_match = if is_bound(cb) {
                        Some(ca)
                    } else if is_bound(ca) {
                        Some(cb)
                    } else {
                        None
                    };
                    if let Some(pm) = position_match {
                        self.flatten_bool_and(pm, &mut conjs, 0);
                        if let Some(mc) = match_condition {
                            let mut mc_conjs = Vec::new();
                            self.flatten_bool_and(mc, &mut mc_conjs, 0);
                            branch_ok = conjs.len() == mc_conjs.len()
                                && conjs.iter().all(|conj| mc_conjs.contains(conj))
                                && mc_conjs.iter().all(|mc_conj| conjs.contains(mc_conj));
                        } else {
                            branch_ok = !conjs.is_empty();
                        }
                    }
                }
                _ => {}
            }
            if !branch_ok {
                continue;
            }

            // Every conjunct in `match_cond` must compare a `waveReadLaneFirst`
            // expression against the matching pre-loop expression, ensuring the
            // first active lane matches on every iteration and every active
            // lane exits within <= 64 <= K iterations.
            let conjuncts_ok = conjs.iter().all(|&conj| {
                let V::Inst(cid) = conj else { return false };
                let Op::Cmp(pred::EQ, lhs, rhs) = self.insts[cid as usize].op else {
                    return false;
                };
                let inv_lhs = !matches!(lhs, V::Inst(i) if in_hdr[i as usize]);
                let inv_rhs = !matches!(rhs, V::Inst(i) if in_hdr[i as usize]);
                (inv_rhs && self.strip_rlf_eq(&in_hdr, lhs, rhs, 0))
                    || (inv_lhs && self.strip_rlf_eq(&in_hdr, rhs, lhs, 0))
            });
            if !conjuncts_ok {
                continue;
            }

            // Counter and accumulator PHIs must stay internal to `hdr`:
            // `i_phi` used only by `i_next`, `acc_m` used only by `upd_m`.
            let uses = entry_uses.get_or_insert_with(|| self.operand_use_counts());
            if uses[i_phi as usize] != 1
                || acc_phis
                    .iter()
                    .any(|&(accumulated, _)| uses[accumulated as usize] != 1)
            {
                continue;
            }

            // Collect all instructions inside `hdr` that may be observed outside
            // `hdr`: all `val_m`s of accumulator selects plus any `hdr.body`
            // instruction other than `upd_m`s used outside `hdr`.
            let mut is_upd = vec![false; self.insts.len()];
            let mut roots = Vec::new();
            for &(_, upd_id) in &acc_phis {
                is_upd[upd_id as usize] = true;
                let Op::Select(_, value_m, _) = self.insts[upd_id as usize].op else {
                    unreachable!();
                };
                roots.push(value_m);
            }
            let mut ext_uses = vec![0u32; self.insts.len()];
            for &identifier in self.blocks[hdr].phis.iter().chain(&self.blocks[hdr].body) {
                ext_uses[identifier as usize] = uses[identifier as usize];
            }
            for &identifier in self.blocks[hdr].phis.iter().chain(&self.blocks[hdr].body) {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v
                        && in_hdr[instruction as usize]
                    {
                        ext_uses[instruction as usize] -= 1;
                    }
                });
            }
            if let Term::CondBr(V::Inst(c), _, _) = self.blocks[hdr].term.unwrap()
                && in_hdr[c as usize]
            {
                ext_uses[c as usize] -= 1;
            }
            if ext_uses[i_phi as usize] != 0
                || ext_uses[i_next as usize] != 0
                || acc_phis
                    .iter()
                    .any(|&(accumulated, _)| ext_uses[accumulated as usize] != 0)
            {
                continue;
            }
            for &identifier in &self.blocks[hdr].body {
                if !is_upd[identifier as usize] && ext_uses[identifier as usize] > 0 {
                    roots.push(V::Inst(identifier));
                }
            }

            // Traverse operands inside `hdr` backwards from `roots`: none may
            // depend on any PHI of `hdr` or on any `Effect::Writes`/`Lanes`.
            let mut hoist_mark = vec![false; self.insts.len()];
            let mut stack = roots;
            let mut payload_ok = true;
            while let Some(v) = stack.pop() {
                let V::Inst(id) = v else { continue };
                if !in_hdr[id as usize] || hoist_mark[id as usize] {
                    continue;
                }
                let divergent_uniform_handle = matches!(
                    &self.insts[id as usize].op,
                    Op::Call(f, args)
                        if self.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
                            && args.get(3).is_some_and(|&nu| self.int_k(nu) == Some((1, 0)))
                            && !args.get(1).is_some_and(|&idx| match idx {
                                V::Const(_) | V::Global(_) | V::Func(_) => true,
                                V::Inst(u) => {
                                    global_uni.get_or_insert_with(|| self.wave_uniform_set())[u as usize]
                                }
                            })
                );
                if matches!(self.insts[id as usize].op, Op::Phi(..))
                    || is_upd[id as usize]
                    || matches!(self.class(&effects, id), Effect::Lanes | Effect::Writes)
                    || divergent_uniform_handle
                {
                    payload_ok = false;
                    break;
                }
                hoist_mark[id as usize] = true;
                for_each_operand(&self.insts[id as usize].op, |operation| {
                    stack.push(operation)
                });
            }
            if !payload_ok {
                continue;
            }

            // Hoist payload instructions into `pre` in dependency order.
            let hoisted: Vec<u32> = self.blocks[hdr]
                .body
                .iter()
                .copied()
                .filter(|&identifier| hoist_mark[identifier as usize])
                .collect();
            self.blocks[pre].body.extend(hoisted);
            for &(_, upd_id) in &acc_phis {
                let Op::Select(_, value_m, _) = self.insts[upd_id as usize].op else {
                    unreachable!();
                };
                replacement[upd_id as usize] = Some(value_m);
            }

            self.blocks[pre].term = Some(Term::Br(exit_b));
            for &phi_id in &self.blocks[exit_b].phis {
                if let Op::Phi(inc) = &mut self.insts[phi_id as usize].op {
                    for (_, second) in inc.iter_mut() {
                        if *second == hdr {
                            *second = pre;
                        }
                    }
                }
            }
            self.blocks[hdr].phis.clear();
            self.blocks[hdr].body.clear();
            self.blocks[hdr].term = Some(Term::Ret);
            predicates[hdr].clear();
            predicates[exit_b].retain(|&predicate| predicate != hdr);
            predicates[exit_b].push(pre);
            global_uni = None;
            any = true;
        }

        if !any {
            return false;
        }
        for instruction in &mut self.insts {
            map_operands(&mut instruction.op, |v| resolve(&replacement, v));
        }
        for block in &mut self.blocks {
            if let Some(Term::CondBr(c, t, f)) = block.term {
                block.term = Some(Term::CondBr(resolve(&replacement, c), t, f));
            }
        }
        true
    }
    /// (`[start, start + len)` covering `tid`) into a 32-lane wave-cooperative scan.
    fn rewrite_interval_scan_loops(&mut self) -> bool {
        if self.blocks.len() < 5
            || !self
                .funcs
                .iter()
                .any(|function| function.name.starts_with("dx.op.rawBufferLoad."))
        {
            return false;
        }
        let uni = OnceCell::new();
        let is_u = |v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(instruction) => {
                uni.get_or_init(|| self.wave_uniform_set())[instruction as usize]
            }
        };
        let tree = self.dominator_tree();
        let block_count = self.blocks.len();
        let mut uses = vec![0u32; self.insts.len()];
        for block in &self.blocks {
            for &identifier in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        uses[instruction as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), _, _)) = block.term {
                uses[c as usize] += 1;
            }
        }

        let match_add_one = |instructions: &[Inst], v: V| -> Option<u32> {
            let V::Inst(instruction) = v else { return None };
            let Op::Bin(Bin::Add, left, right, _) = instructions[instruction as usize].op else {
                return None;
            };
            if self.int_k(right) == Some((32, 1))
                && let V::Inst(this_instruction) = left
            {
                Some(this_instruction)
            } else if self.int_k(left) == Some((32, 1))
                && let V::Inst(this_instruction) = right
            {
                Some(this_instruction)
            } else {
                None
            }
        };

        let match_exit_cmp = |instructions: &[Inst], v: V| -> Option<(u32, V)> {
            let V::Inst(instruction) = v else { return None };
            let Op::Cmp(predicate, left, right) = instructions[instruction as usize].op else {
                return None;
            };
            match predicate {
                pred::IUGE => Some((match_add_one(instructions, left)?, right)),
                pred::IULE => Some((match_add_one(instructions, right)?, left)),
                _ => None,
            }
        };

        let match_bound_cmp = |instructions: &[Inst], v: V| -> Option<(bool, V, V)> {
            // Returns (is_lower_bound_le, bound_val, tid)
            let V::Inst(instruction) = v else { return None };
            let Op::Cmp(predicate, left, right) = instructions[instruction as usize].op else {
                return None;
            };
            match predicate {
                pred::IULE => Some((true, left, right)),
                pred::IUGE => Some((true, right, left)),
                pred::IUGT => Some((false, left, right)),
                pred::IULT => Some((false, right, left)),
                _ => None,
            }
        };

        struct Match {
            pre_blk: usize,
            hdr: usize,
            latch_blk: usize,
            found_blk: usize,
            miss_blk: usize,
            join_blk: usize,
            res_phi: u32,
            handle: V,
            base: V,
            count: V,
            cap: Option<u32>,
            tid: V,
        }

        let mut matches = Vec::new();
        for hdr in 0..block_count {
            if tree
                .preds
                .get(hdr)
                .is_none_or(|predicate| predicate.len() != 2)
            {
                continue;
            }
            let Some(Term::CondBr(V::Inst(hit_id), found_block, latch_block)) =
                self.blocks[hdr].term
            else {
                continue;
            };
            if found_block >= block_count
                || latch_block >= block_count
                || found_block == hdr
                || latch_block == hdr
                || found_block == latch_block
                || tree.preds[latch_block] != [hdr]
                || tree.preds[found_block] != [hdr]
            {
                continue;
            }
            let Some(Term::CondBr(V::Inst(exit_id), miss_block, back)) =
                self.blocks[latch_block].term
            else {
                continue;
            };
            if back != hdr || miss_block >= block_count || tree.preds[miss_block] != [latch_block] {
                continue;
            }
            if !self.blocks[found_block].body.is_empty() || !self.blocks[miss_block].body.is_empty()
            {
                continue;
            }
            let (Some(Term::Br(j1)), Some(Term::Br(j2))) =
                (self.blocks[found_block].term, self.blocks[miss_block].term)
            else {
                continue;
            };
            if j1 != j2
                || j1 >= block_count
                || tree.preds[j1] != [found_block, miss_block]
                    && tree.preds[j1] != [miss_block, found_block]
            {
                continue;
            }
            let join_block = j1;
            if self.blocks[join_block].phis.len() != 1 {
                continue;
            }
            let resource_phi = self.blocks[join_block].phis[0];
            let Op::Phi(ref join_inc) = self.insts[resource_phi as usize].op else {
                continue;
            };
            let mut found_v = None;
            let mut miss_is_neg1 = false;
            for &(item, this_item) in join_inc {
                if this_item == found_block {
                    found_v = Some(item);
                } else if this_item == miss_block {
                    miss_is_neg1 = self.int_k(item) == Some((32, 0xffff_ffff));
                }
            }
            let Some(V::Inst(match_id)) = found_v else {
                continue;
            };
            if !miss_is_neg1 {
                continue;
            }
            let pre_blk = if tree.preds[hdr][0] == latch_block {
                tree.preds[hdr][1]
            } else {
                tree.preds[hdr][0]
            };
            if !matches!(self.blocks[pre_blk].term, Some(Term::Br(b)) if b == hdr) {
                continue;
            }

            // Match `match_id = add(idx_phi, base)`.
            let Op::Bin(Bin::Add, ma, megabytes, _) = self.insts[match_id as usize].op else {
                continue;
            };
            let is_zero_inc_phi = |number: u32| -> bool {
                if !self.blocks[hdr].phis.contains(&number) {
                    return false;
                }
                let Op::Phi(ref inc) = self.insts[number as usize].op else {
                    return false;
                };
                let mut z = false;
                let mut s = false;
                for &(item, this_item) in inc {
                    if this_item == pre_blk && self.int_k(item) == Some((32, 0)) {
                        z = true;
                    } else if this_item == latch_block
                        && match_add_one(&self.insts, item) == Some(number)
                    {
                        s = true;
                    }
                }
                z && s
            };
            let (index_phi, base) = if let V::Inst(instruction) = ma
                && is_zero_inc_phi(instruction)
            {
                (instruction, megabytes)
            } else if let V::Inst(instruction) = megabytes
                && is_zero_inc_phi(instruction)
            {
                (instruction, ma)
            } else {
                continue;
            };

            // Verify exit condition bounds (`idx_phi + 1 >= count` and optional `k_phi + 1 >= 4096`).
            let mut exit_terms = Vec::new();
            match &self.insts[exit_id as usize].op {
                Op::Bin(Bin::Or, ea, eb, _) => {
                    if let Some(t) = match_exit_cmp(&self.insts, *ea) {
                        exit_terms.push(t);
                    }
                    if let Some(t) = match_exit_cmp(&self.insts, *eb) {
                        exit_terms.push(t);
                    }
                }
                _ => {
                    if let Some(t) = match_exit_cmp(&self.insts, V::Inst(exit_id)) {
                        exit_terms.push(t);
                    }
                }
            }
            let Some(&(_, total)) = exit_terms
                .iter()
                .find(|&&(item, lim)| item == index_phi && self.int_k(lim).is_none())
            else {
                continue;
            };
            let limit = if exit_terms.len() == 2 {
                let another = exit_terms
                    .iter()
                    .find(|&&(item, lim)| is_zero_inc_phi(item) && self.int_k(lim).is_some());
                let Some(&(_, lim)) = another else { continue };
                let Some((32, cap_v)) = self.int_k(lim) else {
                    continue;
                };
                Some(cap_v as u32)
            } else if exit_terms.len() == 1 {
                None
            } else {
                continue;
            };

            // Match `hit_id = and(ule(start, tid), ugt(add(start, len), tid))`
            let Op::Bin(Bin::And, hc1, hc2, _) = self.insts[hit_id as usize].op else {
                continue;
            };
            let Some((b1_le, v1, tid1)) = match_bound_cmp(&self.insts, hc1) else {
                continue;
            };
            let Some((b2_le, v2, tid2)) = match_bound_cmp(&self.insts, hc2) else {
                continue;
            };
            if tid1 != tid2 || b1_le == b2_le {
                continue;
            }
            let thread_id = tid1;
            let (start_v, end_v) = if b1_le { (v1, v2) } else { (v2, v1) };
            let (V::Inst(start_cast), V::Inst(end_add)) = (start_v, end_v) else {
                continue;
            };
            let Op::Bin(Bin::Add, ea, eb, _) = self.insts[end_add as usize].op else {
                continue;
            };
            let length_v = if ea == start_v {
                eb
            } else if eb == start_v {
                ea
            } else {
                continue;
            };
            let V::Inst(length_cast) = length_v else {
                continue;
            };
            let (Op::Cast(Cast::Bitcast, f_start), Op::Cast(Cast::Bitcast, f_length)) = (
                self.insts[start_cast as usize].op.clone(),
                self.insts[length_cast as usize].op.clone(),
            ) else {
                continue;
            };
            let (V::Inst(ex0), V::Inst(ex1)) = (f_start, f_length) else {
                continue;
            };
            let (Op::Extract(raw0, 0), Op::Extract(raw1, 1)) = (
                self.insts[ex0 as usize].op.clone(),
                self.insts[ex1 as usize].op.clone(),
            ) else {
                continue;
            };
            if raw0 != raw1 {
                continue;
            }
            let V::Inst(raw_id) = raw0 else { continue };
            let Op::Call(raw_f, ref raw_arguments) = self.insts[raw_id as usize].op else {
                continue;
            };
            if !self.funcs[raw_f as usize]
                .name
                .starts_with("dx.op.rawBufferLoad.")
                || raw_arguments.len() < 6
                || self.int_k(raw_arguments[4]) != Some((8, 3))
            {
                continue;
            }
            let raw_handle = raw_arguments[1];
            let byte_off = raw_arguments[2];
            let V::Inst(off_add) = byte_off else {
                continue;
            };
            let Op::Bin(Bin::Add, oa, ob, _) = self.insts[off_add as usize].op else {
                continue;
            };
            let mul_v = if self.int_k(ob) == Some((32, 64)) {
                oa
            } else if self.int_k(oa) == Some((32, 64)) {
                ob
            } else {
                continue;
            };
            let V::Inst(mul_id) = mul_v else { continue };
            let Op::Bin(Bin::Mul, ma2, mb2, _) = self.insts[mul_id as usize].op else {
                continue;
            };
            let mul_ok = (ma2 == V::Inst(match_id) && self.int_k(mb2) == Some((32, 176)))
                || (mb2 == V::Inst(match_id) && self.int_k(ma2) == Some((32, 176)));
            if !mul_ok {
                continue;
            }

            // Soundness: `handle`, `base`, and `count` must be wave-uniform and outside the loop;
            // `pre_blk` must be reached by all lanes in the wave (no divergent skip around it);
            // no value inside `{hdr, latch_blk}` except `match_id` in `res_phi` may escape.
            if !is_u(raw_handle) || !is_u(base) || !is_u(total) {
                continue;
            }
            let pre_uniform = {
                let mut succeeded = pre_blk == 0 || tree.idom[pre_blk] != usize::MAX;
                if succeeded && pre_blk != 0 {
                    let mut visited = vec![false; block_count];
                    let mut region = Vec::new();
                    let mut stack = vec![pre_blk];
                    visited[pre_blk] = true;
                    region.push(pre_blk);
                    while let Some(x) = stack.pop() {
                        if x == 0 {
                            continue;
                        }
                        for &item in &tree.preds[x] {
                            if !visited[item] {
                                visited[item] = true;
                                region.push(item);
                                stack.push(item);
                            }
                        }
                    }
                    if !visited[0] {
                        succeeded = false;
                    } else {
                        let mut can_escape = vec![false; block_count];
                        let mut changed_esc = true;
                        while changed_esc {
                            changed_esc = false;
                            for &item in &region {
                                if item == pre_blk || can_escape[item] {
                                    continue;
                                }
                                let escapes =
                                    successors(self.blocks[item].term).iter().any(|&this_item| {
                                        !visited[this_item]
                                            || (this_item != pre_blk && can_escape[this_item])
                                    });
                                if escapes {
                                    can_escape[item] = true;
                                    changed_esc = true;
                                }
                            }
                        }
                        for &item in &region {
                            if item == pre_blk {
                                continue;
                            }
                            if let Some(Term::CondBr(c, t, f)) = self.blocks[item].term
                                && !is_u(c)
                                && (!visited[t] || !visited[f] || can_escape[t] || can_escape[f])
                            {
                                succeeded = false;
                                break;
                            }
                        }
                    }
                }
                succeeded
            };
            if !pre_uniform {
                continue;
            }
            let in_loop = |v: V| -> bool {
                let V::Inst(instruction) = v else {
                    return false;
                };
                self.blocks[hdr].phis.contains(&instruction)
                    || self.blocks[hdr].body.contains(&instruction)
                    || self.blocks[latch_block].body.contains(&instruction)
            };
            if in_loop(raw_handle) || in_loop(base) || in_loop(total) || in_loop(thread_id) {
                continue;
            }
            let mut internal_uses = vec![0u32; self.insts.len()];
            for item in [hdr, latch_block] {
                for &identifier in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                    for_each_operand(&self.insts[identifier as usize].op, |v| {
                        if let V::Inst(instruction) = v {
                            internal_uses[instruction as usize] += 1;
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(c), _, _)) = self.blocks[item].term {
                    internal_uses[c as usize] += 1;
                }
            }
            let mut leaks = false;
            for item in [hdr, latch_block] {
                for &identifier in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                    let allowed_extra = u32::from(identifier == match_id);
                    if uses[identifier as usize]
                        > internal_uses[identifier as usize] + allowed_extra
                    {
                        leaks = true;
                        break;
                    }
                }
                if leaks {
                    break;
                }
            }
            if leaks {
                continue;
            }
            matches.push(Match {
                pre_blk,
                hdr,
                latch_blk: latch_block,
                found_blk: found_block,
                miss_blk: miss_block,
                join_blk: join_block,
                res_phi: resource_phi,
                handle: raw_handle,
                base,
                count: total,
                cap: limit,
                tid: thread_id,
            });
        }

        if matches.is_empty() {
            return false;
        }

        let i32t = self.int(32);
        let i1t = self.int(1);
        let i8t = self.int(8);
        let fouri32 = self.named_struct("dx.types.fouri32", vec![i32t; 4]);
        let f32t = self.float();
        let result_load_ty =
            self.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);

        for item in matches {
            let k0 = self.i32(0);
            let k1 = self.i32(1);
            let k32 = self.i32(32);
            let k64 = self.i32(64);
            let k176 = self.i32(176);
            let kneg1 = self.i32((-1i32) as u32);
            let u32_undef = self.undef(i32t);
            let mask3 = self.i8(3);
            let align4 = self.i32(4);

            // In `pre_blk`: compute `eff_limit`, `lane`, `lo_tid`, `hi_tid`.
            let effective_limit = if let Some(cap_v) = item.cap {
                let kcap = self.i32(cap_v);
                self.emit_dx_op(
                    item.pre_blk,
                    "binary.i32",
                    Attr::ReadNone,
                    i32t,
                    40,
                    &[item.count, kcap],
                )
            } else {
                item.count
            };
            let has_items = self.cmp(item.pre_blk, pred::NE, effective_limit, k0);
            let lane = self.emit_dx_op(
                item.pre_blk,
                "waveGetLaneIndex",
                Attr::ReadOnly,
                i32t,
                111,
                &[],
            );
            let operation_minimum = self.k(i8t, 8, 2);
            let operation_maximum = self.k(i8t, 8, 3);
            let operation_unsigned = self.k(i8t, 8, 1);
            let low_thread_id = self.emit_dx_op(
                item.pre_blk,
                "waveActiveOp.i32",
                Attr::NoUnwind,
                i32t,
                119,
                &[item.tid, operation_minimum, operation_unsigned],
            );
            let high_thread_id = self.emit_dx_op(
                item.pre_blk,
                "waveActiveOp.i32",
                Attr::NoUnwind,
                i32t,
                119,
                &[item.tid, operation_maximum, operation_unsigned],
            );

            let coop_header = self.new_block();
            let coop_inner = self.new_block();
            let coop_inner_latch = self.new_block();
            let coop_next = self.new_block();
            let coop_exit = self.new_block();

            self.terminate(
                item.pre_blk,
                Term::CondBr(has_items, coop_header, item.join_blk),
            );

            // `coop_hdr`
            let items_k = self.phi(coop_header, i32t);
            let current_match = self.phi(coop_header, i32t);
            let my_i = self.bin(coop_header, Bin::Add, items_k, lane);
            let in_range = self.cmp(coop_header, pred::IULT, my_i, effective_limit);
            let safe_i = self.select(coop_header, in_range, my_i, k0);
            let safe_index = self.bin(coop_header, Bin::Add, safe_i, item.base);
            let scaled = self.bin(coop_header, Bin::Mul, safe_index, k176);
            let address = self.bin(coop_header, Bin::Add, scaled, k64);
            let raw_value = self.emit_dx_op(
                coop_header,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                result_load_ty,
                139,
                &[item.handle, address, u32_undef, mask3, align4],
            );
            let f_s = self.extract(coop_header, raw_value, 0);
            let begin = self.cast(coop_header, Cast::Bitcast, f_s, i32t);
            let f_l = self.extract(coop_header, raw_value, 1);
            let length = self.cast(coop_header, Cast::Bitcast, f_l, i32t);
            let finish = self.bin(coop_header, Bin::Add, begin, length);
            let hit_low = self.cmp(coop_header, pred::IULE, begin, high_thread_id);
            let hit_high = self.cmp(coop_header, pred::IUGT, finish, low_thread_id);
            let hit_nonempty = self.cmp(coop_header, pred::NE, length, k0);
            let hit_both = self.bin(coop_header, Bin::And, hit_low, hit_high);
            let hit_ne_both = self.bin(coop_header, Bin::And, hit_nonempty, hit_both);
            let hit_wave = self.bin(coop_header, Bin::And, in_range, hit_ne_both);
            let ballot = self.emit_dx_op(
                coop_header,
                "waveActiveBallot",
                Attr::NoUnwind,
                fouri32,
                116,
                &[hit_wave],
            );
            let initial_mask = self.extract(coop_header, ballot, 0);
            let any_hit = self.cmp(coop_header, pred::NE, initial_mask, k0);
            self.terminate(coop_header, Term::CondBr(any_hit, coop_inner, coop_next));

            // `coop_inner`
            let current_mask = self.phi(coop_inner, i32t);
            let in_match = self.phi(coop_inner, i32t);
            let emit_dx_operation_result = self.emit_dx_op(
                coop_inner,
                "unaryBits.i32",
                Attr::ReadNone,
                i32t,
                32,
                &[current_mask],
            );
            let result = self.emit_dx_op(
                coop_inner,
                "waveReadLaneAt.i32",
                Attr::NoUnwind,
                i32t,
                117,
                &[begin, emit_dx_operation_result],
            );
            let outcome = self.emit_dx_op(
                coop_inner,
                "waveReadLaneAt.i32",
                Attr::NoUnwind,
                i32t,
                117,
                &[finish, emit_dx_operation_result],
            );
            let unmatched = self.cmp(coop_inner, pred::EQ, in_match, kneg1);
            let ge_s = self.cmp(coop_inner, pred::IULE, result, item.tid);
            let lt_e = self.cmp(coop_inner, pred::IUGT, outcome, item.tid);
            let in_span = self.bin(coop_inner, Bin::And, ge_s, lt_e);
            let hit_me = self.bin(coop_inner, Bin::And, unmatched, in_span);
            let base_k = self.bin(coop_inner, Bin::Add, items_k, item.base);
            let cand_index = self.bin(coop_inner, Bin::Add, base_k, emit_dx_operation_result);
            let upd_match = self.select(coop_inner, hit_me, cand_index, in_match);
            let bit = self.bin(coop_inner, Bin::Shl, k1, emit_dx_operation_result);
            let rem_mask = self.bin(coop_inner, Bin::Xor, current_mask, bit);
            self.terminate(coop_inner, Term::Br(coop_inner_latch));

            // `coop_inner_latch`
            let have_bits = self.cmp(coop_inner_latch, pred::NE, rem_mask, k0);
            let still_need = self.cmp(coop_inner_latch, pred::EQ, upd_match, kneg1);
            let any_need = self.emit_dx_op(
                coop_inner_latch,
                "waveAnyTrue",
                Attr::NoUnwind,
                i1t,
                113,
                &[still_need],
            );
            let keep_inner = self.bin(coop_inner_latch, Bin::And, have_bits, any_need);
            self.terminate(
                coop_inner_latch,
                Term::CondBr(keep_inner, coop_inner, coop_next),
            );

            // `coop_next`
            let next_match_outer = self.phi(coop_next, i32t);
            let next_k = self.bin(coop_next, Bin::Add, items_k, k32);
            let more_items = self.cmp(coop_next, pred::IULT, next_k, effective_limit);
            let outer_need = self.cmp(coop_next, pred::EQ, next_match_outer, kneg1);
            let outer_any_need = self.emit_dx_op(
                coop_next,
                "waveAnyTrue",
                Attr::NoUnwind,
                i1t,
                113,
                &[outer_need],
            );
            let keep_outer = self.bin(coop_next, Bin::And, more_items, outer_any_need);
            self.terminate(coop_next, Term::CondBr(keep_outer, coop_header, coop_exit));

            // `coop_exit`
            self.terminate(coop_exit, Term::Br(item.join_blk));

            // Wire PHIs and disconnect old blocks.
            self.set_phi(items_k, vec![(k0, item.pre_blk), (next_k, coop_next)]);
            self.set_phi(
                current_match,
                vec![(kneg1, item.pre_blk), (next_match_outer, coop_next)],
            );
            self.set_phi(
                current_mask,
                vec![(initial_mask, coop_header), (rem_mask, coop_inner_latch)],
            );
            self.set_phi(
                in_match,
                vec![(current_match, coop_header), (upd_match, coop_inner_latch)],
            );
            self.set_phi(
                next_match_outer,
                vec![(current_match, coop_header), (upd_match, coop_inner_latch)],
            );
            self.set_phi(
                V::Inst(item.res_phi),
                vec![(next_match_outer, coop_exit), (kneg1, item.pre_blk)],
            );
            for previous in [item.hdr, item.latch_blk, item.found_blk, item.miss_blk] {
                self.blocks[previous].term = Some(Term::Ret);
                self.blocks[previous].phis.clear();
                self.blocks[previous].body.clear();
            }
        }
        true
    }

    /// Raw-buffer SRV (`{11, 0}`) heap handle pairs `(createHandleFromHeap, annotateHandle)`
    /// eligible for guaranteed [`LICM`] outside `Rule::LanePairs`.
    fn raw_srv_heap_handles(&self) -> Vec<bool> {
        let instruction_count = self.insts.len();
        if self.lane_pairs || instruction_count == 0 {
            return vec![false; instruction_count];
        }
        let is_raw_srv_annotate = |number: u32| -> Option<u32> {
            let Op::Call(f, arguments) = &self.insts[number as usize].op else {
                return None;
            };
            if self.funcs[*f as usize].name != "dx.op.annotateHandle" {
                return None;
            }
            let &V::Inst(source_h) = arguments.get(1)? else {
                return None;
            };
            let &V::Const(props_c) = arguments.get(2)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[props_c as usize].1 else {
                return None;
            };
            if fields.len() != 2
                || self.int_k(V::Const(fields[0])) != Some((32, 11))
                || self.int_k(V::Const(fields[1])) != Some((32, 0))
            {
                return None;
            }
            let Op::Call(hf, hargs) = &self.insts[source_h as usize].op else {
                return None;
            };
            if self.funcs[*hf as usize].name != "dx.op.createHandleFromHeap" {
                return None;
            }
            if self.int_k(*hargs.get(2)?) != Some((1, 0)) {
                return None;
            }
            Some(source_h)
        };

        let reached = self.reached();
        let mut has_use = vec![false; instruction_count];
        let mut has_non_raw_srv_use = vec![false; instruction_count];
        for (index, &is_reached) in reached.iter().enumerate() {
            if !is_reached {
                continue;
            }
            for &item in &self.blocks[index].phis {
                for_each_operand(&self.insts[item as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        has_use[instruction as usize] = true;
                        has_non_raw_srv_use[instruction as usize] = true;
                    }
                });
            }
            for &item in &self.blocks[index].body {
                let allowed_source = is_raw_srv_annotate(item);
                for_each_operand(&self.insts[item as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        has_use[instruction as usize] = true;
                        if allowed_source != Some(instruction) {
                            has_non_raw_srv_use[instruction as usize] = true;
                        }
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), ..)) = self.blocks[index].term {
                has_use[u as usize] = true;
                has_non_raw_srv_use[u as usize] = true;
            }
        }

        let mut output = vec![false; instruction_count];
        for (index, &is_reached) in reached.iter().enumerate() {
            if !is_reached {
                continue;
            }
            for &item in &self.blocks[index].body {
                if let Some(source_h) = is_raw_srv_annotate(item)
                    && has_use[source_h as usize]
                    && !has_non_raw_srv_use[source_h as usize]
                {
                    output[item as usize] = true;
                    output[source_h as usize] = true;
                }
            }
        }
        output
    }

    fn is_handle_call_inst(&self, id: u32) -> bool {
        matches!(
            &self.insts[id as usize].op,
            Op::Call(f, _)
                if matches!(
                    self.funcs[*f as usize].name.as_str(),
                    "dx.op.createHandle"
                        | "dx.op.createHandleFromBinding"
                        | "dx.op.createHandleFromHeap"
                        | "dx.op.annotateHandle"
                )
        )
    }

    /// Folds small two-arm diamonds whose body contains only pure scalar/select/handle
    /// ops (`<= 6` ops) into branchless `select`s, eliminating CFG overhead and unlocking CSE/LICM.
    fn fold_simple_diamonds(&mut self) -> bool {
        let mut any_changed = false;
        for _ in 0..8 {
            if self.blocks.len() < 3 {
                break;
            }
            let reached = self.reached();
            let mut incoming_edges = vec![0usize; self.blocks.len()];
            for (index, block) in self.blocks.iter().enumerate() {
                if !reached[index] {
                    continue;
                }
                for &destination in successors(block.term).iter() {
                    incoming_edges[destination] += 1;
                }
            }
            let mut touched = vec![false; self.blocks.len()];
            let mut replacement = vec![None; self.insts.len()];
            let mut modified = false;

            for record in 0..self.blocks.len() {
                if !reached[record] || touched[record] {
                    continue;
                }
                let Some(Term::CondBr(condition, t, f)) = self.blocks[record].term else {
                    continue;
                };
                if t == f {
                    continue;
                }
                let is_arm = |b: usize, m: usize, incoming: &[usize], touched: &[bool]| {
                    b != 0
                        && b != record
                        && b != m
                        && !touched[b]
                        && incoming[b] == 1
                        && self.blocks[b].phis.is_empty()
                        && matches!(self.blocks[b].term, Some(Term::Br(x)) if x == m)
                };

                let Some(Term::Br(m)) = self.blocks[t].term else {
                    continue;
                };
                if m == 0
                    || m == record
                    || touched[m]
                    || !is_arm(t, m, &incoming_edges, &touched)
                    || !is_arm(f, m, &incoming_edges, &touched)
                {
                    continue;
                }

                let pure_instruction = |number: u32| match &self.insts[number as usize].op {
                    Op::Extract(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Gep(..) => {
                        true
                    }
                    Op::Bin(op, ..) => !matches!(op, Bin::SDiv | Bin::UDiv | Bin::URem),
                    Op::Call(function_id, arguments) => {
                        let function = &self.funcs[*function_id as usize];
                        if function.attr != Some(Attr::ReadNone) {
                            return false;
                        }
                        let short = function
                            .name
                            .strip_prefix("dx.op.")
                            .unwrap_or(&function.name);
                        if short.starts_with("deriv")
                            || (short.starts_with("unary.")
                                && arguments
                                    .first()
                                    .and_then(|&argument| self.int_k(argument))
                                    .is_some_and(|(_, code)| matches!(code, 83..=86)))
                        {
                            return false;
                        }
                        function.name != "dx.op.createHandleFromHeap"
                            || arguments
                                .get(3)
                                .is_some_and(|&argument| self.int_k(argument) == Some((1, 0)))
                    }
                    _ => false,
                };
                let tb = &self.blocks[t].body;
                let fb = &self.blocks[f].body;
                if tb.len() + fb.len() > 6
                    || !tb.iter().all(|&item| pure_instruction(item))
                    || !fb.iter().all(|&item| pure_instruction(item))
                {
                    continue;
                }

                let mut phi_pairs = Vec::with_capacity(self.blocks[m].phis.len());
                let mut phis_ok = true;
                for &item in &self.blocks[m].phis {
                    let Op::Phi(incoming) = &self.insts[item as usize].op else {
                        phis_ok = false;
                        break;
                    };
                    let vt = incoming
                        .iter()
                        .rfind(|&&(_, origin)| origin == t)
                        .map(|&(this_item, _)| this_item);
                    let vf = incoming
                        .iter()
                        .rfind(|&&(_, origin)| origin == f)
                        .map(|&(this_item, _)| this_item);
                    let (Some(vt), Some(vf)) = (vt, vf) else {
                        phis_ok = false;
                        break;
                    };
                    let ty = self.insts[item as usize].ty;
                    let select_legal = matches!(
                        self.types[ty.0 as usize],
                        TypeDef::Int(_) | TypeDef::Half | TypeDef::Float | TypeDef::Double
                    );
                    if vt != vf && !select_legal {
                        phis_ok = false;
                        break;
                    }
                    phi_pairs.push((item, vt, vf));
                }
                if !phis_ok {
                    continue;
                }

                let arm_t = mem::take(&mut self.blocks[t]);
                self.blocks[record].body.extend(arm_t.body);
                let arm_f = mem::take(&mut self.blocks[f]);
                self.blocks[record].body.extend(arm_f.body);
                touched[t] = true;
                touched[f] = true;

                let mut remaining_phis = Vec::new();
                for (p, vt, vf) in phi_pairs {
                    let sel = if vt == vf {
                        vt
                    } else {
                        self.select(record, condition, vt, vf)
                    };
                    let Op::Phi(incoming) = &mut self.insts[p as usize].op else {
                        unreachable!()
                    };
                    incoming.retain(|&(_, origin)| reached[origin] && origin != t && origin != f);
                    if incoming.is_empty() {
                        replacement[p as usize] = Some(sel);
                    } else {
                        incoming.push((sel, record));
                        remaining_phis.push(p);
                    }
                }
                self.blocks[m].phis = remaining_phis;
                self.blocks[record].term = Some(Term::Br(m));
                incoming_edges[m] = incoming_edges[m].saturating_sub(1);
                touched[record] = true;
                touched[m] = true;
                modified = true;
            }

            if !modified {
                break;
            }
            any_changed = true;
            if replacement.iter().any(Option::is_some) {
                replacement.resize(self.insts.len(), None);
                let (blocks, instructions) = (&mut self.blocks, &mut self.insts);
                for (index, blk) in blocks.iter_mut().enumerate() {
                    if !reached[index] {
                        continue;
                    }
                    for &item in blk.phis.iter().chain(&blk.body) {
                        map_operands(&mut instructions[item as usize].op, |v| {
                            resolve(&replacement, v)
                        });
                    }
                    if let Some(Term::CondBr(c, t, f)) = blk.term {
                        blk.term = Some(Term::CondBr(resolve(&replacement, c), t, f));
                    }
                }
            }
        }
        any_changed
    }

    /// Collapses nested `select` chains and factors common outer `select`/`and`/`or`
    /// operations out of `select` arms so duplicated guard trees shrink and expose CSE.
    fn simplify_select_trees(&mut self) -> bool {
        let mut any_changed = false;
        let i1_ty = self.int(1);
        for _ in 0..4 {
            let reached = self.reached();
            let mut uses = vec![0u32; self.insts.len()];
            for (index, block) in self.blocks.iter().enumerate() {
                if !reached[index] {
                    continue;
                }
                for &identifier in block.phis.iter().chain(&block.body) {
                    for_each_operand(&self.insts[identifier as usize].op, |v| {
                        if let V::Inst(instruction) = v {
                            uses[instruction as usize] += 1;
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(u), _, _)) = block.term {
                    uses[u as usize] += 1;
                }
            }
            let mut round_changed = false;
            for index in 0..self.blocks.len() {
                if !reached[index] || self.blocks[index].body.is_empty() {
                    continue;
                }
                let old_body = mem::take(&mut self.blocks[index].body);
                let mut new_body = Vec::with_capacity(old_body.len());
                for item in old_body {
                    let type_id = self.insts[item as usize].ty;
                    if let Op::Select(c, t, f) = self.insts[item as usize].op {
                        // 1. `select(c1, select(c2, a, b), b)` -> `select(c1 & c2, a, b)`
                        if let V::Inst(instruction) = t
                            && uses[instruction as usize] == 1
                            && let Op::Select(c2, a, b_arm) = self.insts[instruction as usize].op
                            && b_arm == f
                        {
                            let m_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i1_ty,
                                op: Op::Bin(Bin::And, c, c2, 0),
                            });
                            uses.push(1);
                            uses[instruction as usize] = 0;
                            self.insts[item as usize].op = Op::Select(V::Inst(m_id), a, f);
                            new_body.push(m_id);
                            new_body.push(item);
                            round_changed = true;
                            continue;
                        }
                        // 2. `select(c1, a, select(c2, a, b))` -> `select(c1 | c2, a, b)`
                        if let V::Inst(instruction) = f
                            && uses[instruction as usize] == 1
                            && let Op::Select(c2, a, b_arm) = self.insts[instruction as usize].op
                            && a == t
                        {
                            let m_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i1_ty,
                                op: Op::Bin(Bin::Or, c, c2, 0),
                            });
                            uses.push(1);
                            uses[instruction as usize] = 0;
                            self.insts[item as usize].op = Op::Select(V::Inst(m_id), t, b_arm);
                            new_body.push(m_id);
                            new_body.push(item);
                            round_changed = true;
                            continue;
                        }
                        // 3. `select(c1, or(c2, x), x)` (i1) -> `or(c1 & c2, x)`
                        if type_id == i1_ty
                            && let V::Inst(instruction) = t
                            && uses[instruction as usize] == 1
                            && let Op::Bin(Bin::Or, oa, ob, 0) = self.insts[instruction as usize].op
                            && (oa == f || ob == f)
                        {
                            let c2 = if oa == f { ob } else { oa };
                            let m_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i1_ty,
                                op: Op::Bin(Bin::And, c, c2, 0),
                            });
                            uses.push(1);
                            uses[instruction as usize] = 0;
                            self.insts[item as usize].op = Op::Bin(Bin::Or, V::Inst(m_id), f, 0);
                            new_body.push(m_id);
                            new_body.push(item);
                            round_changed = true;
                            continue;
                        }
                        // 4. Factor identical outer select/and/or out of both arms when at least
                        //    one arm is single-use: `select(c, op(k, a), op(k, b))` -> `op(k, select(c, a, b))`.
                        if let (V::Inst(ti), V::Inst(fi)) = (t, f)
                            && ti != fi
                            && (uses[ti as usize] == 1 || uses[fi as usize] == 1)
                        {
                            let factored = match (
                                self.insts[ti as usize].op.clone(),
                                self.insts[fi as usize].op.clone(),
                            ) {
                                (Op::Select(d1, a1, b1), Op::Select(d2, a2, b2)) if d1 == d2 => {
                                    if a1 == a2 {
                                        Some((b1, b2, true, d1, a1))
                                    } else if b1 == b2 {
                                        Some((a1, a2, false, d1, b1))
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            };
                            if let Some((x1, x2, shared_true, d1, k)) = factored {
                                let s_id = self.insts.len() as u32;
                                self.insts.push(Inst {
                                    ty: type_id,
                                    op: Op::Select(c, x1, x2),
                                });
                                uses.push(1);
                                for this_item in [d1, k, x1, x2] {
                                    if let V::Inst(instruction) = this_item {
                                        uses[instruction as usize] += 1;
                                    }
                                }
                                uses[ti as usize] = uses[ti as usize].saturating_sub(1);
                                uses[fi as usize] = uses[fi as usize].saturating_sub(1);
                                self.insts[item as usize].op = if shared_true {
                                    Op::Select(d1, k, V::Inst(s_id))
                                } else {
                                    Op::Select(d1, V::Inst(s_id), k)
                                };
                                new_body.push(s_id);
                                new_body.push(item);
                                round_changed = true;
                                continue;
                            }
                            if self.int_bits(type_id).is_some()
                                && let (Op::Bin(bop1, a1, b1, 0), Op::Bin(bop2, a2, b2, 0)) = (
                                    self.insts[ti as usize].op.clone(),
                                    self.insts[fi as usize].op.clone(),
                                )
                                && bop1 == bop2
                                && matches!(bop1, Bin::And | Bin::Or)
                            {
                                let shared = if a1 == a2 {
                                    Some((a1, b1, b2))
                                } else if a1 == b2 {
                                    Some((a1, b1, a2))
                                } else if b1 == a2 {
                                    Some((b1, a1, b2))
                                } else if b1 == b2 {
                                    Some((b1, a1, a2))
                                } else {
                                    None
                                };
                                if let Some((k, o1, o2)) = shared {
                                    let s_id = self.insts.len() as u32;
                                    self.insts.push(Inst {
                                        ty: type_id,
                                        op: Op::Select(c, o1, o2),
                                    });
                                    uses.push(1);
                                    for this_item in [k, o1, o2] {
                                        if let V::Inst(instruction) = this_item {
                                            uses[instruction as usize] += 1;
                                        }
                                    }
                                    uses[ti as usize] = uses[ti as usize].saturating_sub(1);
                                    uses[fi as usize] = uses[fi as usize].saturating_sub(1);
                                    self.insts[item as usize].op =
                                        Op::Bin(bop1, k, V::Inst(s_id), 0);
                                    new_body.push(s_id);
                                    new_body.push(item);
                                    round_changed = true;
                                    continue;
                                }
                            }
                        }
                    }
                    new_body.push(item);
                }
                self.blocks[index].body = new_body;
            }
            if !round_changed {
                break;
            }
            any_changed = true;
        }
        any_changed
    }

    /// Whether instruction `id` is a single-lane pure ALU/cast/select value
    /// whose operands may be narrowed when every live use requires `cond == want`.
    fn is_safe_guard_passthrough(&self, effects: &[Effect], identifier: u32) -> bool {
        match &self.insts[identifier as usize].op {
            Op::Bin(b, ..) => !matches!(b, Bin::SDiv | Bin::UDiv | Bin::URem),
            Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) | Op::Select(..) => true,
            Op::Call(f, arguments) => {
                if effects[*f as usize] != Effect::Pure {
                    return false;
                }
                let name = self.funcs[*f as usize].name.as_str();
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                !matches!(
                    short,
                    "createHandleFromHeap"
                        | "createHandleFromBinding"
                        | "annotateHandle"
                        | "createHandle"
                ) && self.is_speculatable_pure_call(short, arguments)
            }
            _ => false,
        }
    }

    /// Narrows guarded `select` arms and single-guard pure DAG passthroughs
    /// backward within each block while strictly pinning resource handles.
    fn narrow_guarded_selects(&mut self) -> bool {
        let effects = self.effects();
        let reached = self.reached();
        let mut uses = vec![0u32; self.insts.len()];
        for (index, blk) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &identifier in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        uses[instruction as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), _, _)) = blk.term {
                uses[u as usize] += 1;
            }
        }
        let mut is_host_table = vec![false; self.insts.len()];
        for (index, blk) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &identifier in &blk.body {
                if self.fixed_read(identifier, false) {
                    is_host_table[identifier as usize] = true;
                }
            }
        }
        let mut dead_q = Vec::new();
        let mut discarded = vec![false; self.insts.len()];
        let drop_dead_uses = |dead_q: &mut Vec<u32>,
                              discarded: &mut [bool],
                              uses: &mut [u32],
                              instructions: &[Inst]| {
            while let Some(d) = dead_q.pop() {
                if uses[d as usize] != 0 || discarded[d as usize] {
                    continue;
                }
                discarded[d as usize] = true;
                let is_pure = match &instructions[d as usize].op {
                    Op::Call(f, _) => {
                        effects[*f as usize] == Effect::Pure || is_host_table[d as usize]
                    }
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => false,
                    _ => true,
                };
                if !is_pure {
                    continue;
                }
                for_each_operand(&instructions[d as usize].op, |v| {
                    if let V::Inst(instruction) = v
                        && uses[instruction as usize] > 0
                    {
                        uses[instruction as usize] -= 1;
                        if uses[instruction as usize] == 0 && !discarded[instruction as usize] {
                            dead_q.push(instruction);
                        }
                    }
                });
            }
        };
        for (index, blk) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &identifier in blk.phis.iter().chain(&blk.body) {
                if uses[identifier as usize] == 0 {
                    dead_q.push(identifier);
                }
            }
        }
        drop_dead_uses(&mut dead_q, &mut discarded, &mut uses, &self.insts);

        #[derive(Clone, Copy)]
        enum GuardUse {
            Unseen,
            Same {
                block: usize,
                cond: V,
                want: bool,
                hits: u32,
            },
            Blocked,
        }
        let mut current_state = vec![GuardUse::Unseen; self.insts.len()];
        let note_guard =
            |current_state: &mut [GuardUse], block: usize, v: V, condition: V, expected: bool| {
                let V::Inst(instruction) = v else { return };
                match &mut current_state[instruction as usize] {
                    s @ GuardUse::Unseen => {
                        *s = GuardUse::Same {
                            block,
                            cond: condition,
                            want: expected,
                            hits: 1,
                        };
                    }
                    GuardUse::Same {
                        block: sb,
                        cond: sc,
                        want: sw,
                        hits,
                    } if *sb == block && *sc == condition && *sw == expected => {
                        *hits += 1;
                    }
                    s => *s = GuardUse::Blocked,
                }
            };
        let unwrap_select = |instructions: &[Inst], mut v: V, condition: V, expected: bool| -> V {
            while let V::Inst(instruction) = v
                && let Op::Select(c2, t2, f2) = instructions[instruction as usize].op
                && c2 == condition
            {
                let following = if expected { t2 } else { f2 };
                if following == v {
                    break;
                }
                v = following;
            }
            v
        };

        let mut modified = false;
        let block_count = self.blocks.len();
        for index in (0..block_count).rev() {
            if !reached[index] {
                continue;
            }
            for idx in (0..self.blocks[index].body.len()).rev() {
                let identifier = self.blocks[index].body[idx];
                if uses[identifier as usize] == 0 {
                    continue;
                }
                let outer_guard = match current_state[identifier as usize] {
                    GuardUse::Same {
                        block: sb,
                        cond: condition,
                        want: expected,
                        hits,
                    } if sb == index && hits == uses[identifier as usize] => {
                        Some((condition, expected))
                    }
                    _ => None,
                };

                if let Op::Select(condition, t, f) = self.insts[identifier as usize].op {
                    let mut new_t = unwrap_select(&self.insts, t, condition, true);
                    let mut new_f = unwrap_select(&self.insts, f, condition, false);
                    let mut new_condition = condition;
                    if let Some((outer_c, outer_w)) = outer_guard
                        && outer_c != condition
                    {
                        new_condition = unwrap_select(&self.insts, new_condition, outer_c, outer_w);
                        new_t = unwrap_select(&self.insts, new_t, outer_c, outer_w);
                        new_f = unwrap_select(&self.insts, new_f, outer_c, outer_w);
                    }
                    if new_condition != condition || new_t != t || new_f != f {
                        for (old_v, next_v) in [(condition, new_condition), (t, new_t), (f, new_f)]
                        {
                            if old_v != next_v
                                && let V::Inst(instruction) = next_v
                            {
                                uses[instruction as usize] += 1;
                            }
                        }
                        for (old_v, next_v) in [(condition, new_condition), (t, new_t), (f, new_f)]
                        {
                            if old_v != next_v
                                && let V::Inst(instruction) = old_v
                                && uses[instruction as usize] > 0
                            {
                                uses[instruction as usize] -= 1;
                                if uses[instruction as usize] == 0
                                    && !discarded[instruction as usize]
                                {
                                    dead_q.push(instruction);
                                }
                            }
                        }
                        drop_dead_uses(&mut dead_q, &mut discarded, &mut uses, &self.insts);
                        self.insts[identifier as usize].op =
                            Op::Select(new_condition, new_t, new_f);
                        modified = true;
                    }
                    if new_t != new_f {
                        note_guard(&mut current_state, index, new_t, new_condition, true);
                        note_guard(&mut current_state, index, new_f, new_condition, false);
                    }
                    if let V::Inst(instruction) = new_condition {
                        current_state[instruction as usize] = GuardUse::Blocked;
                    }
                    continue;
                }

                if let Some((condition, expected)) = outer_guard
                    && self.is_safe_guard_passthrough(&effects, identifier)
                {
                    let mut operation = self.insts[identifier as usize].op.clone();
                    let mut local_changed = false;
                    let mut replaced_old = Vec::new();
                    map_operands(&mut operation, |v| {
                        let chosen = unwrap_select(&self.insts, v, condition, expected);
                        if chosen != v {
                            if let V::Inst(instruction) = chosen {
                                uses[instruction as usize] += 1;
                            }
                            if let V::Inst(instruction) = v {
                                replaced_old.push(instruction);
                            }
                            local_changed = true;
                            chosen
                        } else {
                            v
                        }
                    });
                    if local_changed {
                        for oi in replaced_old {
                            if uses[oi as usize] > 0 {
                                uses[oi as usize] -= 1;
                                if uses[oi as usize] == 0 && !discarded[oi as usize] {
                                    dead_q.push(oi);
                                }
                            }
                        }
                        drop_dead_uses(&mut dead_q, &mut discarded, &mut uses, &self.insts);
                        self.insts[identifier as usize].op = operation;
                        modified = true;
                    }
                    for_each_operand(&self.insts[identifier as usize].op, |v| {
                        note_guard(&mut current_state, index, v, condition, expected);
                    });
                }
            }
        }
        modified
    }

    fn is_lca_sinkable_op_mode(&self, identifier: u32, deep: bool) -> bool {
        let inst = &self.insts[identifier as usize];
        if matches!(self.types[inst.ty.0 as usize], TypeDef::Void)
            || self.is_handle_call_inst(identifier)
        {
            return false;
        }
        if matches!(
            crate::emit::by_hash::tune_table::current_tune().and_then(|tv| tv.sink_lca),
            Some(crate::emit::by_hash::tune_table::SinkLcaMode::CbvOnly)
        ) {
            return match &inst.op {
                Op::Extract(V::Inst(sid), _) => matches!(
                    self.insts.get(*sid as usize).map(|i| &i.op),
                    Some(Op::Call(f, args))
                        if self
                            .funcs
                            .get(*f as usize)
                            .is_some_and(|func| func.name.starts_with("dx.op.cbufferLoadLegacy."))
                            && args.get(2).is_some_and(|&row| self.int_k(row).is_some())
                ),
                Op::Call(f, arguments) => {
                    let name = self.funcs[*f as usize].name.as_str();
                    name.starts_with("dx.op.cbufferLoadLegacy.")
                        && arguments
                            .get(2)
                            .is_some_and(|&table_row| self.int_k(table_row).is_some())
                }
                _ => false,
            };
        }
        match &inst.op {
            Op::Bin(
                Bin::Add
                | Bin::Sub
                | Bin::Shl
                | Bin::LShr
                | Bin::AShr
                | Bin::And
                | Bin::Or
                | Bin::Xor,
                a,
                b,
                _,
            ) => {
                deep || self.int_bits(inst.ty).is_some()
                    || !matches!(a, V::Inst(_))
                    || !matches!(b, V::Inst(_))
            }
            Op::Bin(Bin::Mul, a, b, _) => {
                deep || !matches!(a, V::Inst(_)) || !matches!(b, V::Inst(_))
            }
            Op::Bin(Bin::SDiv, a, b, _) => {
                self.int_bits(inst.ty).is_none()
                    && (!matches!(a, V::Inst(_)) || !matches!(b, V::Inst(_)))
            }
            Op::Cast(_, _) => true,
            Op::Cmp(_, a, b) => {
                deep || self.int_bits(self.type_of(*a)).is_some()
                    || !matches!(a, V::Inst(_))
                    || !matches!(b, V::Inst(_))
            }
            Op::Select(_, t, f) => {
                deep || self.int_bits(inst.ty).is_some()
                    || (!matches!(t, V::Inst(_)) && !matches!(f, V::Inst(_)))
            }
            Op::Extract(V::Inst(sid), _) => matches!(
                self.insts.get(*sid as usize).map(|i| &i.op),
                Some(Op::Call(f, args))
                    if self
                        .funcs
                        .get(*f as usize)
                        .is_some_and(|func| func.name.starts_with("dx.op.cbufferLoadLegacy."))
                        && args.get(2).is_some_and(|&row| self.int_k(row).is_some())
            ),
            Op::Call(f, arguments) => {
                let name = self.func_name(*f);
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                if short == "createHandle" {
                    return false;
                }
                if short.starts_with("cbufferLoadLegacy.") {
                    return arguments
                        .get(2)
                        .is_some_and(|&table_row| self.int_k(table_row).is_some());
                }
                if short == "binary.i32" {
                    return arguments.len() == 3
                        && self
                            .int_k(arguments[0])
                            .is_some_and(|(_, op)| matches!(op, 37..=40));
                }
                if deep && short == "binary.f32" {
                    return arguments.len() == 3
                        && self
                            .int_k(arguments[0])
                            .is_some_and(|(_, op)| matches!(op, 35 | 36));
                }
                if deep && short == "tertiary.f32" {
                    return arguments.len() == 4
                        && self
                            .int_k(arguments[0])
                            .is_some_and(|(_, op)| matches!(op, 46..=48));
                }
                if short.starts_with("unaryBits.")
                    || short.starts_with("isSpecialFloat.")
                    || matches!(short, "legacyF16ToF32" | "legacyF32ToF16")
                {
                    return true;
                }
                if short.starts_with("unary.") {
                    // Exclude quad derivatives (DerivCoarseX/Y=83..84, DerivFineX/Y=85..86).
                    return !arguments
                        .first()
                        .and_then(|&argument| self.int_k(argument))
                        .is_some_and(|(_, op)| matches!(op, 83..=86));
                }
                false
            }
            _ => false,
        }
    }

    /// Expanded 2-pass dominator-tree LCA sinking of pure `<=1` VGPR-operand ops
    /// and constant-row CBV loads (`VELO_SHADER_SINK_LCA`).
    /// Epoch-3 Lever #7: Pure load-only exit-path `DEMAND-SINK` (strict 4-rule gate):
    /// 1) `ALU_sunk == 0` — ONLY read-only `rawBufferLoad`, `bufferLoad`, `textureLoad`,
    ///    and `sampleLevel` (never gradient `sample`) on proven read-only/no-write handles,
    ///    moved together with their zero-cost `Op::Extract` projections in `b`.
    /// 2) Never sink into loops (`block_loops[lca] ⊆ block_loops[b]`).
    /// 3) Zero intervening `Effect::Writes` / `Store` / `AtomicRmw` / `CmpXchg` on any path `b -> lca`.
    /// 4) `!post_dominates(lca, b)` — mathematically guarantees at least one exit/discard path
    ///    out of `b` now skips the cold-L2 load entirely (`exit_path_mem_loads_after < before`).
    pub(crate) fn demand_sink_exit_loads(&mut self, passes: u32) -> bool {
        self.sink_loads(passes, true, false)
    }

    // Post-dominating joins offer no skipped paths. Only sink to those
    // joins when fewer operands are stretched than projections released.
    fn sink_loads(&mut self, passes: u32, exit_paths: bool, certain: bool) -> bool {
        if self.blocks.len() < 2 || self.insts.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        if tree.order.len() < 2 {
            return false;
        }
        let n_blocks = self.blocks.len();
        let n_instructions = self.insts.len();
        let effects = self.effects();
        let pd = pressure::post_dominators(self, &tree);

        let post_dominates = |number: usize, mut this_number: usize| -> bool {
            let mut steps = 0usize;
            while this_number < n_blocks && steps <= n_blocks {
                if this_number == number {
                    return true;
                }
                let following = pd[this_number];
                if following == this_number {
                    break;
                }
                this_number = following;
                steps += 1;
            }
            false
        };

        let mut depth = vec![0u32; n_blocks];
        for &item in &tree.order {
            if item != 0 && tree.idom[item] != usize::MAX {
                depth[item] = depth[tree.idom[item]] + 1;
            }
        }
        let dom_lca = |mut number: usize, mut this_number: usize| -> usize {
            while depth[number] > depth[this_number] {
                number = tree.idom[number];
            }
            while depth[this_number] > depth[number] {
                this_number = tree.idom[this_number];
            }
            while number != this_number {
                number = tree.idom[number];
                this_number = tree.idom[this_number];
            }
            number
        };

        let mut block_loops: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
        let mut stack = Vec::new();
        let mut visited = vec![false; n_blocks];
        for &item in &tree.order {
            for &this_item in successors(self.blocks[item].term).iter() {
                if !Self::dominates(&tree.idom, this_item, item) {
                    continue;
                }
                visited.fill(false);
                visited[this_item] = true;
                block_loops[this_item].push(this_item);
                if item != this_item {
                    visited[item] = true;
                    block_loops[item].push(this_item);
                    stack.push(item);
                    while let Some(current) = stack.pop() {
                        for &inner_item in &tree.preds[current] {
                            if !visited[inner_item] {
                                visited[inner_item] = true;
                                block_loops[inner_item].push(this_item);
                                stack.push(inner_item);
                            }
                        }
                    }
                }
            }
        }
        for block_loop in &mut block_loops {
            block_loop.sort_unstable();
            block_loop.dedup();
        }

        let is_write_instruction = |m: &Self, identifier: u32| -> bool {
            match &m.insts[identifier as usize].op {
                Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                Op::Call(f, _) => effects[*f as usize] == Effect::Writes,
                _ => false,
            }
        };
        let mut block_has_write = vec![false; n_blocks];
        for &item in &tree.order {
            block_has_write[item] = self.blocks[item]
                .body
                .iter()
                .any(|&identifier| is_write_instruction(self, identifier));
        }

        let fixed_every = (passes & FIXED != 0).then(|| !self.stores_to_buffers(&tree.order));
        let fixed_texture = (passes & FIXED != 0).then(|| !self.stores_to_textures(&tree.order));
        let is_demand_sinkable_load = |m: &Self, identifier: u32| -> bool {
            let Op::Call(f, arguments) = &m.insts[identifier as usize].op else {
                return false;
            };
            if effects[*f as usize] != Effect::Reads {
                return false;
            }
            let name = m.funcs[*f as usize].name.as_str();
            let short = name.strip_prefix("dx.op.").unwrap_or(name);
            let ok_operation = short.starts_with("rawBufferLoad")
                || short.starts_with("bufferLoad")
                || short.starts_with("textureLoad")
                || (short.starts_with("sampleLevel")
                    && arguments
                        .first()
                        .and_then(|&argument| m.int_value(argument))
                        == Some(62));
            if !ok_operation {
                return false;
            }
            arguments
                .get(1)
                .is_some_and(|&argument| m.is_ro_handle(argument))
                || fixed_every.is_some_and(|every| m.fixed_read(identifier, every))
                || fixed_texture
                    .is_some_and(|no_texture| m.fixed_texture_read(identifier, no_texture))
        };

        // Collect all use sites for every instruction, and track owner block.
        let mut holder = vec![usize::MAX; n_instructions];
        let mut use_sites: Vec<Vec<(u32, usize)>> = vec![Vec::new(); n_instructions];
        for &item in &tree.order {
            for &identifier in &self.blocks[item].phis {
                holder[identifier as usize] = item;
                if let Op::Phi(ref inc) = self.insts[identifier as usize].op {
                    for &(this_item, predicate_b) in inc {
                        if let V::Inst(operation_id) = this_item
                            && (operation_id as usize) < n_instructions
                        {
                            use_sites[operation_id as usize].push((u32::MAX, predicate_b));
                        }
                    }
                }
            }
            for &identifier in &self.blocks[item].body {
                holder[identifier as usize] = item;
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(operation_id) = v
                        && (operation_id as usize) < n_instructions
                    {
                        use_sites[operation_id as usize].push((identifier, item));
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c_id), _, _)) = self.blocks[item].term
                && (c_id as usize) < n_instructions
            {
                use_sites[c_id as usize].push((u32::MAX, item));
            }
        }

        // Check whether any path strictly between `b` and `lca` crosses a block with writes.
        let path_has_write = |number: usize, lca: usize| -> bool {
            let mut seen = vec![false; n_blocks];
            let mut workload: Vec<usize> = tree.preds[lca].clone();
            while let Some(current) = workload.pop() {
                if current == number || seen[current] {
                    continue;
                }
                seen[current] = true;
                if block_has_write[current] {
                    return true;
                }
                workload.extend_from_slice(&tree.preds[current]);
            }
            false
        };

        let mut moved = vec![false; n_instructions];
        let mut prepend: Vec<Vec<u32>> = vec![Vec::new(); n_blocks];
        let mut any_moved = false;

        for &item in tree.order.iter().rev() {
            let body_length = self.blocks[item].body.len();
            // Compute suffix write-presence in block `b` so we know in O(1) if any write follows pos.
            let mut write_after = vec![false; body_length];
            let mut seen_w = false;
            for pos in (0..body_length).rev() {
                write_after[pos] = seen_w;
                if is_write_instruction(self, self.blocks[item].body[pos]) {
                    seen_w = true;
                }
            }
            for pos in (0..body_length).rev() {
                let id = self.blocks[item].body[pos];
                if moved[id as usize] || write_after[pos] || !is_demand_sinkable_load(self, id) {
                    continue;
                }
                let direct_sites = &use_sites[id as usize];
                if direct_sites.is_empty() {
                    continue;
                }
                // Gather zero-cost `Op::Extract(id, _)` projections living in `b` alongside `id`,
                // and collect all true consumer blocks.
                let mut extracts_in_b: Vec<u32> = Vec::new();
                let mut consumer_blocks: Vec<usize> = Vec::new();
                let mut abort = false;
                for &(uid, ub) in direct_sites {
                    if ub == item {
                        if uid != u32::MAX
                            && matches!(self.insts[uid as usize].op, Op::Extract(V::Inst(src), _) if src == id)
                        {
                            if !extracts_in_b.contains(&uid) {
                                extracts_in_b.push(uid);
                            }
                            for &(euid, eub) in &use_sites[uid as usize] {
                                if eub == item || (euid != u32::MAX && self.needs_neighbours(euid))
                                {
                                    abort = true;
                                    break;
                                }
                                consumer_blocks.push(eub);
                            }
                        } else {
                            abort = true;
                        }
                    } else if uid != u32::MAX && self.needs_neighbours(uid) {
                        abort = true;
                    } else {
                        consumer_blocks.push(ub);
                    }
                    if abort {
                        break;
                    }
                }
                if abort || consumer_blocks.is_empty() {
                    continue;
                }
                let mut lca = consumer_blocks[0];
                let mut valid = lca < n_blocks && (lca == 0 || tree.idom[lca] != usize::MAX);
                for &ub in &consumer_blocks[1..] {
                    if ub >= n_blocks || (ub != 0 && tree.idom[ub] == usize::MAX) {
                        valid = false;
                        break;
                    }
                    lca = dom_lca(lca, ub);
                }
                if !valid || lca == item || !Self::dominates(&tree.idom, item, lca) {
                    continue;
                }
                // Rule 2: Never sink into deeper loops (`block_loops[lca] ⊆ block_loops[b]`),
                // AND P2 fix: reject sinks into multi-entry/irreducible cycles where `lca` can
                // repeat without re-executing `b`.
                if !block_loops[lca]
                    .iter()
                    .all(|block_loop| block_loops[item].binary_search(block_loop).is_ok())
                {
                    continue;
                }
                let lca_can_repeat_without_b = {
                    let mut seen = vec![false; n_blocks];
                    let mut stack: Vec<usize> = successors(self.blocks[lca].term).to_vec();
                    let mut repeats = false;
                    while let Some(current) = stack.pop() {
                        if current == lca {
                            repeats = true;
                            break;
                        }
                        if current == item || current >= n_blocks || seen[current] {
                            continue;
                        }
                        seen[current] = true;
                        stack.extend(successors(self.blocks[current].term).iter().copied());
                    }
                    repeats
                };
                if lca_can_repeat_without_b {
                    continue;
                }
                // Rule 4: Exit-path reduction proof (`!post_dominates(lca, b)`).
                if post_dominates(lca, item) {
                    if !certain
                        || !self.sinking_narrows(
                            id,
                            extracts_in_b.len(),
                            lca,
                            &use_sites,
                            &tree.idom,
                        )
                    {
                        continue;
                    }
                } else if !exit_paths {
                    continue;
                }
                // Rule 3: Zero intervening writes on any path `b -> lca`.
                if path_has_write(item, lca) {
                    continue;
                }
                // Preserve relative order of extracts in `b`.
                extracts_in_b.sort_by_key(|eid| {
                    self.blocks[item]
                        .body
                        .iter()
                        .position(|this_body| this_body == eid)
                        .unwrap_or(usize::MAX)
                });
                moved[id as usize] = true;
                for &eid in &extracts_in_b {
                    moved[eid as usize] = true;
                }
                // Push in reverse since `prepend[lca]` is reversed at insertion time (or push in forward order
                // into a dedicated list of groups). We store forward order per group and reverse group order:
                let mut group = Vec::with_capacity(1 + extracts_in_b.len());
                group.push(id);
                group.extend(extracts_in_b);
                // Store reversed inside prepend[lca] so reversing prepend[lca] restores `id` before `extracts`!
                for this_item in group.into_iter().rev() {
                    prepend[lca].push(this_item);
                }
                any_moved = true;
            }
        }

        if !any_moved {
            return false;
        }
        for index in 0..n_blocks {
            if !self.blocks[index].body.is_empty() {
                self.blocks[index]
                    .body
                    .retain(|&identifier| !moved[identifier as usize]);
            }
        }
        for (index, mut items) in prepend.into_iter().enumerate() {
            if items.is_empty() {
                continue;
            }
            items.reverse();
            let previous = mem::take(&mut self.blocks[index].body);
            items.extend(previous);
            self.blocks[index].body = items;
        }
        debug_assert!(
            self.well_formed().is_ok(),
            "demand_sink_exit_loads produced malformed SSA"
        );
        true
    }

    /// Epoch-3 Lever #10: Computes exact backward def-use + control-dependence
    /// `dx.viewIdState` bitmasks (`ni` input scalars x `no.div_ceil(32)` output words)
    /// for DXIL graphics shaders, allowing `nvgpucomp64` to prune dead inter-stage attributes.
    pub(crate) fn exact_view_id_state(
        &self,
        inputs: &[SigElement],
        outputs: &[SigElement],
        ni: u32,
        no: u32,
    ) -> Vec<u32> {
        let words_per_in = no.div_ceil(32) as usize;
        let mut table = vec![0u32; (ni as usize) * words_per_in];
        if self.blocks.is_empty() || ni == 0 || no == 0 {
            return table;
        }
        let n_instructions = self.insts.len();
        let n_blocks = self.blocks.len();
        let reached = self.reached();
        let tree = self.dominator_tree();
        let pd = pressure::post_dominators(self, &tree);

        let post_dominates = |number: usize, mut this_number: usize| -> bool {
            let mut steps = 0usize;
            while this_number < n_blocks && steps <= n_blocks {
                if this_number == number {
                    return true;
                }
                let following = pd[this_number];
                if following == this_number {
                    break;
                }
                this_number = following;
                steps += 1;
            }
            false
        };

        // Precompute backward-reachable input scalar bitmask (u128 supports up to 128 input scalars = 32 vec4s)
        // for every SSA instruction! Fallback to all-1s if ni > 128.
        if ni > 128 {
            for in_index in 0..ni as usize {
                for index in 0..words_per_in {
                    let bit_pattern = (no - 32 * index as u32).min(32);
                    table[in_index * words_per_in + index] = if bit_pattern == 32 {
                        u32::MAX
                    } else {
                        (1 << bit_pattern) - 1
                    };
                }
            }
            return table;
        }
        let all_in_mask: u128 = if ni == 128 {
            u128::MAX
        } else {
            (1u128 << ni) - 1
        };

        // Map each block to its control-dependence branch conditions (conservative: any conditional
        // branch `br` such that `b` is reachable from `br` and `b` does not post-dominate `br`).
        let mut condition_blks: Vec<(usize, V)> = Vec::new();
        for &item in &tree.order {
            if let Some(Term::CondBr(c, _, _)) = self.blocks[item].term {
                condition_blks.push((item, c));
            }
        }
        let mut block_control_deps: Vec<Vec<V>> = vec![Vec::new(); n_blocks];
        for &(cb, cv) in &condition_blks {
            let mut visited = vec![false; n_blocks];
            let mut workload: Vec<usize> =
                successors(self.blocks[cb].term).iter().copied().collect();
            while let Some(current) = workload.pop() {
                if visited[current] || current == cb {
                    continue;
                }
                visited[current] = true;
                if !post_dominates(current, cb) {
                    block_control_deps[current].push(cv);
                    workload.extend(successors(self.blocks[current].term).iter().copied());
                }
            }
        }

        // Seed input masks for `loadInput(4)`, `attributeAtVertex(137)`, and `EvaluateAttribute*(87..=89)`
        // (plus conservative `all_in_mask` for any unmodeled signature read).
        let signature_read_mask = |arguments: &[V]| -> u128 {
            if arguments.len() >= 4
                && let Some((_, signature_id)) = self.int_k(arguments[1])
                && let Some(input) = inputs.get(signature_id as usize)
                && let Some(base_row) = input.row
            {
                let row_off = self.int_k(arguments[2]).map(|(_, r)| r as u32);
                let column_off = self.int_k(arguments[3]).map(|(_, c)| c as u32);
                match (row_off, column_off) {
                    (Some(ro), Some(co)) => {
                        let sc = (base_row + ro) * 4 + u32::from(input.col) + co;
                        if sc < ni { 1u128 << sc } else { 0 }
                    }
                    _ => {
                        let mut m = 0u128;
                        for index in 0..u32::from(input.cols) {
                            let sc = base_row * 4 + u32::from(input.col) + index;
                            if sc < ni {
                                m |= 1u128 << sc;
                            }
                        }
                        m
                    }
                }
            } else {
                all_in_mask
            }
        };
        let mut in_deps = vec![0u128; n_instructions];
        for &item in &tree.order {
            if !reached[item] {
                continue;
            }
            for &this_item in &self.blocks[item].body {
                if let Op::Call(f, arguments) = &self.insts[this_item as usize].op {
                    let fname = self.funcs[*f as usize].name.as_str();
                    let code = arguments
                        .first()
                        .and_then(|&argument| self.int_k(argument))
                        .map(|(_, c)| c);
                    let is_indexed_sig_read = (fname.starts_with("dx.op.loadInput.")
                        && code == Some(4))
                        || (fname.starts_with("dx.op.attributeAtVertex.") && code == Some(137))
                        || ((fname.starts_with("dx.op.evalSnapped.")
                            || fname.starts_with("dx.op.evalSampleIndex.")
                            || fname.starts_with("dx.op.evalCentroid."))
                            && matches!(code, Some(87 | 88 | 89)));
                    if is_indexed_sig_read {
                        in_deps[this_item as usize] |= signature_read_mask(arguments);
                    } else if fname.starts_with("dx.op.eval")
                        || fname.starts_with("dx.op.loadInput")
                        || fname.starts_with("dx.op.attributeAtVertex")
                    {
                        in_deps[this_item as usize] |= all_in_mask;
                    }
                }
            }
        }
        let value_deps = |v: V, deps: &[u128]| -> u128 {
            match v {
                V::Inst(instruction) => deps[instruction as usize],
                _ => 0,
            }
        };
        loop {
            let mut modified = false;
            for &item in &tree.order {
                if !reached[item] {
                    continue;
                }
                let mut phi_control = 0u128;
                for &cv in &block_control_deps[item] {
                    phi_control |= value_deps(cv, &in_deps);
                }
                for &this_item in &self.blocks[item].phis {
                    let mut m = in_deps[this_item as usize] | phi_control;
                    if let Op::Phi(inc) = &self.insts[this_item as usize].op {
                        for &(inner_item, predicate_b) in inc {
                            m |= value_deps(inner_item, &in_deps);
                            for &cv in &block_control_deps[predicate_b] {
                                m |= value_deps(cv, &in_deps);
                            }
                        }
                    }
                    if m != in_deps[this_item as usize] {
                        in_deps[this_item as usize] = m;
                        modified = true;
                    }
                }
                for &this_item in &self.blocks[item].body {
                    let mut in_dep = in_deps[this_item as usize];
                    for_each_operand(&self.insts[this_item as usize].op, |v| {
                        in_dep |= value_deps(v, &in_deps);
                    });
                    // Wave/quad ops can implicitly depend on active lane control mask!
                    if let Op::Call(f, _) = &self.insts[this_item as usize].op {
                        let nm = self.funcs[*f as usize].name.as_str();
                        if nm.starts_with("dx.op.wave")
                            || nm.starts_with("dx.op.quad")
                            || nm.starts_with("dx.op.sample.")
                            || nm.starts_with("dx.op.deriv")
                        {
                            in_dep |= phi_control;
                        }
                    }
                    if in_dep != in_deps[this_item as usize] {
                        in_deps[this_item as usize] = in_dep;
                        modified = true;
                    }
                }
            }
            if !modified {
                break;
            }
        }

        // Collect discard(cond) input dependencies (discard affects all PS outputs in dxv!).
        let mut discard_deps = 0u128;
        for &item in &tree.order {
            if !reached[item] {
                continue;
            }
            let mut b_control = 0u128;
            for &cv in &block_control_deps[item] {
                b_control |= value_deps(cv, &in_deps);
            }
            for &this_item in &self.blocks[item].body {
                if let Op::Call(f, arguments) = &self.insts[this_item as usize].op
                    && self.funcs[*f as usize].name == "dx.op.discard"
                    && arguments.len() >= 2
                {
                    discard_deps |= b_control | value_deps(arguments[1], &in_deps);
                }
            }
        }

        // Accumulate output bits for every reachable storeOutput(5).
        for &item in &tree.order {
            if !reached[item] {
                continue;
            }
            let mut b_control = discard_deps;
            for &cv in &block_control_deps[item] {
                b_control |= value_deps(cv, &in_deps);
            }
            for &this_item in &self.blocks[item].body {
                if let Op::Call(f, arguments) = &self.insts[this_item as usize].op
                    && self.funcs[*f as usize]
                        .name
                        .starts_with("dx.op.storeOutput.")
                    && arguments.len() >= 5
                    && self.int_k(arguments[0]) == Some((32, 5))
                {
                    let deps = b_control
                        | value_deps(arguments[2], &in_deps)
                        | value_deps(arguments[3], &in_deps)
                        | value_deps(arguments[4], &in_deps);
                    let mut out_scalars: Vec<u32> = Vec::new();
                    if let Some((_, signature_id)) = self.int_k(arguments[1])
                        && let Some(output) = outputs.get(signature_id as usize)
                        && let Some(base_row) = output.row
                    {
                        match (self.int_k(arguments[2]), self.int_k(arguments[3])) {
                            (Some((_, ro)), Some((_, co))) => {
                                let sc =
                                    (base_row + ro as u32) * 4 + u32::from(output.col) + co as u32;
                                if sc < no {
                                    out_scalars.push(sc);
                                }
                            }
                            _ => {
                                for index in 0..u32::from(output.cols) {
                                    let sc = base_row * 4 + u32::from(output.col) + index;
                                    if sc < no {
                                        out_scalars.push(sc);
                                    }
                                }
                            }
                        }
                    } else {
                        out_scalars.extend(0..no);
                    }
                    for in_sc in 0..ni {
                        if (deps >> in_sc) & 1 != 0 {
                            for &out_sc in &out_scalars {
                                table[(in_sc as usize) * words_per_in + (out_sc as usize) / 32] |=
                                    1u32 << (out_sc % 32);
                            }
                        }
                    }
                }
            }
        }
        table
    }

    fn sink_to_lca(&mut self) -> bool {
        if self.blocks.len() < 2 || self.insts.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        if tree.order.len() < 2 {
            return false;
        }
        let n_blocks = self.blocks.len();
        let mut depth = vec![0u32; n_blocks];
        for &item in &tree.order {
            if item != 0 && tree.idom[item] != usize::MAX {
                depth[item] = depth[tree.idom[item]] + 1;
            }
        }
        let mut block_loops: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
        let mut stack = Vec::new();
        let mut visited = vec![false; n_blocks];
        for &item in &tree.order {
            for &this_item in successors(self.blocks[item].term).iter() {
                if !Self::dominates(&tree.idom, this_item, item) {
                    continue;
                }
                visited.fill(false);
                visited[this_item] = true;
                block_loops[this_item].push(this_item);
                if item != this_item {
                    visited[item] = true;
                    block_loops[item].push(this_item);
                    stack.push(item);
                    while let Some(current) = stack.pop() {
                        for &inner_item in &tree.preds[current] {
                            if !visited[inner_item] {
                                visited[inner_item] = true;
                                block_loops[inner_item].push(this_item);
                                stack.push(inner_item);
                            }
                        }
                    }
                }
            }
        }
        for block_loop in &mut block_loops {
            block_loop.sort_unstable();
            block_loop.dedup();
        }
        let moved = self.sink_to_lca_pass(&tree, &depth, &block_loops, false);
        if moved {
            self.sink_to_lca_pass(&tree, &depth, &block_loops, false);
        }
        moved
    }

    pub(crate) fn sink_to_lca_deep(&mut self) -> bool {
        if self.blocks.len() < 2 || self.insts.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        if tree.order.len() < 2 {
            return false;
        }
        let n_blocks = self.blocks.len();
        let mut depth = vec![0u32; n_blocks];
        for &item in &tree.order {
            if item != 0 && tree.idom[item] != usize::MAX {
                depth[item] = depth[tree.idom[item]] + 1;
            }
        }
        let mut block_loops: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
        let mut stack = Vec::new();
        let mut visited = vec![false; n_blocks];
        for &item in &tree.order {
            for &this_item in successors(self.blocks[item].term).iter() {
                if !Self::dominates(&tree.idom, this_item, item) {
                    continue;
                }
                visited.fill(false);
                visited[this_item] = true;
                block_loops[this_item].push(this_item);
                if item != this_item {
                    visited[item] = true;
                    block_loops[item].push(this_item);
                    stack.push(item);
                    while let Some(current) = stack.pop() {
                        for &predicate in &tree.preds[current] {
                            if !visited[predicate] {
                                visited[predicate] = true;
                                block_loops[predicate].push(this_item);
                                stack.push(predicate);
                            }
                        }
                    }
                }
            }
        }
        for block_loop in &mut block_loops {
            block_loop.sort_unstable();
            block_loop.dedup();
        }
        let mut any = false;
        for _ in 0..4 {
            if self.sink_to_lca_pass(&tree, &depth, &block_loops, true) {
                any = true;
            } else {
                break;
            }
        }
        any
    }

    fn sink_to_lca_pass(
        &mut self,
        tree: &Tree,
        depth: &[u32],
        block_loops: &[Vec<usize>],
        deep: bool,
    ) -> bool {
        let dom_lca = |mut number: usize, mut this_number: usize| {
            while depth[number] > depth[this_number] {
                number = tree.idom[number];
            }
            while depth[this_number] > depth[number] {
                this_number = tree.idom[this_number];
            }
            while number != this_number {
                number = tree.idom[number];
                this_number = tree.idom[this_number];
            }
            number
        };
        let n_instructions = self.insts.len();
        let n_blocks = self.blocks.len();
        let mut use_sites: Vec<Vec<(u32, usize)>> = vec![Vec::new(); n_instructions];

        for &item in &tree.order {
            for &identifier in &self.blocks[item].phis {
                if let Op::Phi(ref inc) = self.insts[identifier as usize].op {
                    for &(this_item, predicate_b) in inc {
                        if let V::Inst(operation_id) = this_item
                            && (operation_id as usize) < n_instructions
                        {
                            use_sites[operation_id as usize].push((u32::MAX, predicate_b));
                        }
                    }
                }
            }
            for &identifier in &self.blocks[item].body {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(operation_id) = v
                        && (operation_id as usize) < n_instructions
                    {
                        use_sites[operation_id as usize].push((identifier, item));
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c_id), _, _)) = self.blocks[item].term
                && (c_id as usize) < n_instructions
            {
                use_sites[c_id as usize].push((u32::MAX, item));
            }
        }

        let mut moved = vec![false; n_instructions];
        let mut prepend: Vec<Vec<u32>> = vec![Vec::new(); n_blocks];
        let mut any_moved = false;

        for &item in tree.order.iter().rev() {
            for &identifier in self.blocks[item].body.iter().rev() {
                if !self.is_lca_sinkable_op_mode(identifier, deep) {
                    continue;
                }
                let sites = &use_sites[identifier as usize];
                if sites.is_empty() {
                    continue;
                }
                if deep
                    && sites
                        .iter()
                        .any(|&(user, _)| user != u32::MAX && self.needs_neighbours(user))
                {
                    continue;
                }
                let mut lca = sites[0].1;
                let mut valid = lca < n_blocks && (lca == 0 || tree.idom[lca] != usize::MAX);
                for &(_, ub) in &sites[1..] {
                    if ub >= n_blocks || (ub != 0 && tree.idom[ub] == usize::MAX) {
                        valid = false;
                        break;
                    }
                    lca = dom_lca(lca, ub);
                }
                if !valid || lca == item || !Self::dominates(&tree.idom, item, lca) {
                    continue;
                }
                if !block_loops[lca]
                    .iter()
                    .all(|block_loop| block_loops[item].binary_search(block_loop).is_ok())
                {
                    continue;
                }
                moved[identifier as usize] = true;
                prepend[lca].push(identifier);
                any_moved = true;

                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(operation_id) = v
                        && (operation_id as usize) < n_instructions
                    {
                        for (user, ub) in &mut use_sites[operation_id as usize] {
                            if *user == identifier {
                                *ub = lca;
                            }
                        }
                    }
                });
            }
        }

        if !any_moved {
            return false;
        }
        for &item in &tree.order {
            if self.blocks[item]
                .body
                .iter()
                .any(|&identifier| moved[identifier as usize])
            {
                self.blocks[item]
                    .body
                    .retain(|&identifier| !moved[identifier as usize]);
            }
            if !prepend[item].is_empty() {
                prepend[item].reverse();
                let mut new_body =
                    Vec::with_capacity(prepend[item].len() + self.blocks[item].body.len());
                new_body.extend_from_slice(&prepend[item]);
                new_body.extend_from_slice(&self.blocks[item].body);
                self.blocks[item].body = new_body;
            }
        }
        true
    }

    /// [`REUSE`]: hoists duplicate pure `createHandleFromHeap` / `annotateHandle`
    /// chains across sibling branches to their lowest common dominator when all
    /// operands already dominate that block, then lets `merge()` deduplicate them.
    fn hoist_heap_handles(&mut self) -> bool {
        let effects = self.effects();
        let global_uni = self.wave_uniform_set();
        let is_u = |v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(instruction) => global_uni[instruction as usize],
        };
        let is_safe_uniform_heap_handle = |arguments: &[V]| -> bool {
            arguments
                .get(3)
                .is_some_and(|&argument| self.int_k(argument) == Some((1, 0)))
                && arguments
                    .get(1)
                    .is_some_and(|&index| is_u(index) && self.is_clamped_heap_index(index))
        };
        let is_pure_handle_operation = |identifier: u32| -> bool {
            if self.class(&effects, identifier) != Effect::Pure {
                return false;
            }
            match &self.insts[identifier as usize].op {
                Op::Bin(op, ..) => !matches!(op, Bin::SDiv | Bin::UDiv | Bin::URem),
                Op::Cmp(..) | Op::Select(..) | Op::Cast(..) => true,
                Op::Call(f, arguments) => {
                    let function = &self.funcs[*f as usize];
                    let short = function
                        .name
                        .strip_prefix("dx.op.")
                        .unwrap_or(&function.name);
                    function.attr == Some(Attr::ReadNone)
                        && !short.starts_with("deriv")
                        && (function.name != "dx.op.createHandleFromHeap"
                            || is_safe_uniform_heap_handle(arguments))
                }
                _ => false,
            }
        };

        let mut needed = vec![false; self.insts.len()];
        let mut workload = Vec::new();
        for block in &self.blocks {
            for &id in &block.body {
                if !needed[id as usize]
                    && (self.is_host_table_read(id)
                        || matches!(
                            &self.insts[id as usize].op,
                            Op::Call(f, args)
                                if self.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
                                    && is_safe_uniform_heap_handle(args)
                        ))
                {
                    needed[id as usize] = true;
                    workload.push(id);
                }
            }
        }
        if workload.is_empty() {
            return false;
        }
        while let Some(identifier) = workload.pop() {
            for_each_operand(&self.insts[identifier as usize].op, |v| {
                if let V::Inst(instruction) = v
                    && !needed[instruction as usize]
                    && is_pure_handle_operation(instruction)
                {
                    needed[instruction as usize] = true;
                    workload.push(instruction);
                }
            });
        }
        for block in &self.blocks {
            for &identifier in &block.body {
                if let Op::Call(f, arguments) = &self.insts[identifier as usize].op
                    && self.funcs[*f as usize].name == "dx.op.annotateHandle"
                    && let Some(&V::Inst(instruction)) = arguments.get(1)
                    && needed[instruction as usize]
                {
                    needed[identifier as usize] = true;
                }
            }
        }

        let cap_handle_hoist = self.pixel;
        let is_handle_call = |inst: &Inst, funcs: &[Func]| -> bool {
            matches!(
                &inst.op,
                Op::Call(f, _)
                    if matches!(
                        funcs[*f as usize].name.as_str(),
                        "dx.op.createHandleFromHeap" | "dx.op.annotateHandle"
                    )
            )
        };
        let mut any_changed = false;
        for _ in 0..8 {
            let tree = self.dominator_tree();
            if tree.order.len() < 3 {
                break;
            }
            let block_count = self.blocks.len();
            let mut depth = vec![0usize; block_count];
            for &item in tree.order.iter().skip(1) {
                depth[item] = depth[tree.idom[item]] + 1;
            }
            let lca_of = |mut number: usize, mut this_number: usize| -> usize {
                while depth[number] > depth[this_number] {
                    number = tree.idom[number];
                }
                while depth[this_number] > depth[number] {
                    this_number = tree.idom[this_number];
                }
                while number != this_number {
                    number = tree.idom[number];
                    this_number = tree.idom[this_number];
                }
                number
            };

            let mut definition_block = vec![usize::MAX; self.insts.len()];
            for &item in &tree.order {
                for &identifier in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                    definition_block[identifier as usize] = item;
                }
            }

            let mut index_by_key: HashMap<Key, usize> = HashMap::default();
            let mut groups: Vec<Vec<(usize, u32)>> = Vec::new();
            for &item in &tree.order {
                if item == 0 {
                    continue;
                }
                for &identifier in &self.blocks[item].body {
                    if !needed[identifier as usize] {
                        continue;
                    }
                    let Some(lookup_key) = self.key(identifier) else {
                        continue;
                    };
                    if let Some(&gi) = index_by_key.get(&lookup_key) {
                        groups[gi].push((item, identifier));
                    } else {
                        index_by_key.insert(lookup_key, groups.len());
                        groups.push(vec![(item, identifier)]);
                    }
                }
            }

            let mut handles_in_block = vec![0usize; block_count];
            if cap_handle_hoist {
                for &item in &tree.order {
                    handles_in_block[item] = self.blocks[item]
                        .body
                        .iter()
                        .filter(|&&id| {
                            matches!(
                                &self.insts[id as usize].op,
                                Op::Call(f, _) if self.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
                            )
                        })
                        .count();
                }
            }

            let mut move_out = vec![false; self.insts.len()];
            let mut replacement: Vec<Option<V>> = vec![None; self.insts.len()];
            let mut hoist_to: Vec<Vec<u32>> = vec![Vec::new(); block_count];
            let mut round_changed = false;

            for occs in groups {
                if occs.len() < 2 {
                    continue;
                }
                let first_b = occs[0].0;
                if occs.iter().all(|&(item, _)| item == first_b) {
                    continue;
                }
                let lca = occs
                    .iter()
                    .skip(1)
                    .fold(first_b, |accumulated, &(second, _)| {
                        lca_of(accumulated, second)
                    });
                if occs.iter().any(|&(item, _)| item == lca) {
                    continue;
                }
                let rep = occs[0].1;
                if cap_handle_hoist && is_handle_call(&self.insts[rep as usize], &self.funcs) {
                    // Only hoist across immediate sibling branches (depth delta <= 2)
                    // and never flood Block 0 / a single dominator past 6 long-lived
                    // heap handles in pixel shaders (prevents SGPR spills; `R10 fd58300`).
                    let maximum_delta = occs
                        .iter()
                        .map(|&(item, _)| depth[item].saturating_sub(depth[lca]))
                        .max()
                        .unwrap_or(0);
                    if lca == 0 || maximum_delta > 2 || handles_in_block[lca] >= 6 {
                        continue;
                    }
                }
                let mut prepared = true;
                for_each_operand(&self.insts[rep as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        let db = definition_block[instruction as usize];
                        if db == usize::MAX || !Self::dominates(&tree.idom, db, lca) {
                            prepared = false;
                        }
                    }
                });
                if !prepared {
                    continue;
                }
                if cap_handle_hoist
                    && matches!(
                        &self.insts[rep as usize].op,
                        Op::Call(f, _) if self.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
                    )
                {
                    handles_in_block[lca] += 1;
                }
                move_out[rep as usize] = true;
                hoist_to[lca].push(rep);
                for &(_, another) in &occs[1..] {
                    replacement[another as usize] = Some(V::Inst(rep));
                }
                round_changed = true;
            }

            if !round_changed {
                break;
            }
            any_changed = true;
            for &item in &tree.order {
                self.blocks[item].body.retain(|&identifier| {
                    !move_out[identifier as usize] && replacement[identifier as usize].is_none()
                });
                if !hoist_to[item].is_empty() {
                    self.blocks[item]
                        .body
                        .extend(hoist_to[item].iter().copied());
                }
            }
            for block in &mut self.blocks {
                for &identifier in block.phis.iter().chain(&block.body) {
                    map_operands(&mut self.insts[identifier as usize].op, |v| {
                        resolve(&replacement, v)
                    });
                }
                if let Some(Term::CondBr(c, t, f)) = block.term {
                    block.term = Some(Term::CondBr(resolve(&replacement, c), t, f));
                }
            }
        }
        any_changed
    }

    /// See [`Usage`]: over the blocks reached from the entry.
    pub(crate) fn usage(&self) -> Usage {
        let mut u = Usage::default();
        let reached = self.reached();
        let wide = |type_id: Ty| self.types[type_id.0 as usize] == TypeDef::Int(64);
        let narrow16 =
            |ty: Ty| matches!(self.types[ty.0 as usize], TypeDef::Half | TypeDef::Int(16));
        // The first field of a handle's annotation: its kind, with the UAV
        // bit; the second: the component type and count.
        let annotation = |h: V| -> Option<(i64, i64)> {
            let V::Inst(instruction) = h else { return None };
            let Op::Call(f, arguments) = &self.insts[instruction as usize].op else {
                return None;
            };
            if self.funcs[*f as usize].name != "dx.op.annotateHandle" {
                return None;
            }
            let V::Const(props) = *arguments.get(2)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
                return None;
            };
            match (
                &self.consts[fields[0] as usize].1,
                &self.consts[fields[1] as usize].1,
            ) {
                (Const::Int(category), Const::Int(components)) => Some((*category, *components)),
                _ => None,
            }
        };
        for (_, block) in self
            .blocks
            .iter()
            .enumerate()
            .filter(|(index, _)| reached[*index])
        {
            for &item in block.phis.iter().chain(&block.body) {
                let instruction = &self.insts[item as usize];
                u.int64 |= wide(instruction.ty);
                u.native_16bit |= narrow16(instruction.ty);
                for_each_operand(&instruction.op, |v| {
                    let type_of_result = self.type_of(v);
                    u.int64 |= wide(type_of_result);
                    u.native_16bit |= narrow16(type_of_result);
                });
                let Op::Call(f, arguments) = &instruction.op else {
                    continue;
                };
                let name = self.funcs[*f as usize].name.as_str();
                let name = name.strip_prefix("dx.op.").unwrap_or(name);
                if name.starts_with("wave") || name.starts_with("quad") {
                    u.wave_ops = true;
                } else if name == "createHandleFromHeap" {
                    match arguments.get(2).and_then(|&argument| self.int_k(argument)) {
                        Some((_, 0)) => u.heap_views = true,
                        _ => u.heap_samplers = true,
                    }
                } else if name == "annotateHandle" {
                    if let Some((kind, _)) = annotation(V::Inst(item)) {
                        u.rovs |= kind & 0x2000 != 0;
                        u.raw_buffers |= matches!(kind & 0xF, 11 | 12);
                    }
                } else if name.starts_with("rawBuffer") {
                    u.raw_buffers = true;
                } else if name.starts_with("atomic") && name.ends_with(".i64") {
                    u.atomic64 = true;
                } else if name.starts_with("textureLoad") || name.starts_with("bufferLoad") {
                    u.typed_uav_loads |= arguments
                        .get(1)
                        .and_then(|&argument| annotation(argument))
                        .is_none_or(|(category, components)| {
                            category & 0x1000 != 0 && components >> 8 & 0xff > 1
                        });
                }
            }
        }
        u
    }

    /// A constant table no remaining load reads leaves the module (the
    /// validator refuses an internal declaration nothing uses). Shared
    /// memory stays declared whether it is read or not.
    fn drop_unused_tables(&mut self) {
        let mut consumed: Vec<bool> = self
            .globals
            .iter()
            .map(|global| global.init.is_none())
            .collect();
        if consumed.iter().all(|&this_consumed| this_consumed) {
            return;
        }
        for block in &self.blocks {
            for &item in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[item as usize].op, |v| {
                    if let V::Global(global) = v {
                        consumed[global as usize] = true;
                    }
                });
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Global(g)) = md {
                consumed[*g as usize] = true;
            }
        }
        if consumed.iter().all(|&this_consumed| this_consumed) {
            return;
        }
        let mut updated = vec![u32::MAX; consumed.len()];
        for (following, (index, _)) in consumed
            .iter()
            .enumerate()
            .filter(|item| *item.1)
            .enumerate()
        {
            updated[index] = following as u32;
        }
        let mut previous = 0;
        self.globals.retain(|_| {
            previous += 1;
            consumed[previous - 1]
        });
        let renumber = |v: V| match v {
            V::Global(global) if consumed[global as usize] => V::Global(updated[global as usize]),
            v => v,
        };
        for instruction in &mut self.insts {
            map_operands(&mut instruction.op, renumber);
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = renumber(*v);
            }
        }
    }

    /// Declarations no remaining call names leave the module (the validator
    /// refuses an external function nothing uses); the others keep their
    /// order, so `main` stays function 0.
    fn drop_unused_functions(&mut self) {
        let positioned = self.placed();
        for (index, instruction) in self.insts.iter_mut().enumerate() {
            if !positioned[index]
                && let Op::Call(f, _) = &mut instruction.op
            {
                *f = u32::MAX;
            }
        }
        let mut consumed: Vec<bool> = self.funcs.iter().map(|function| function.body).collect();
        for block in &self.blocks {
            for &item in block.phis.iter().chain(&block.body) {
                if let Op::Call(f, _) = self.insts[item as usize].op {
                    consumed[f as usize] = true;
                }
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                consumed[*f as usize] = true;
            }
        }
        if consumed.iter().all(|&this_consumed| this_consumed) {
            return;
        }
        let mut updated = vec![u32::MAX; consumed.len()];
        for (following, (index, _)) in consumed
            .iter()
            .enumerate()
            .filter(|item| *item.1)
            .enumerate()
        {
            updated[index] = following as u32;
        }
        let mut previous = 0;
        self.funcs.retain(|_| {
            previous += 1;
            consumed[previous - 1]
        });
        self.func_ids = self
            .funcs
            .iter()
            .enumerate()
            .map(|(index, function)| (function.name.clone(), index as u32))
            .collect();
        for block in &self.blocks {
            for &item in block.phis.iter().chain(&block.body) {
                if let Op::Call(f, _) = &mut self.insts[item as usize].op {
                    *f = updated[*f as usize];
                }
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                *f = updated[*f as usize];
            }
        }
    }
}

impl Module {
    /// For `VELO_RR_RT_BLEND`: adjusts the title's opaque RT reflection temporal
    /// history blend `FMad(history - current, history_weight, current)` (where
    /// `history_weight` derives from `FMax(0.25, ...)`):
    /// - `cap <= 0.0`: replaces the `FMad`s with `current` directly (raw 1-frame
    ///   input; `drop_dead` strips the unused history gathers).
    /// - `0.0 < cap < 1.0`: clamps `history_weight` via `FMin(weight, cap)`
    ///   (e.g. `0.75` = ~4 frames of parallax-reprojected accumulation so
    ///   half-res 0.25-spp rays reach ~1.0 spp without 31-frame lag/smearing).
    pub(crate) fn cap_rt_temporal_resolve(&mut self, limit: f32) -> usize {
        let (Some(&bin_f32), Some(&ter_f32)) = (
            self.func_ids.get("dx.op.binary.f32"),
            self.func_ids.get("dx.op.tertiary.f32"),
        ) else {
            return 0;
        };
        let is_i32 = |consts: &[(Ty, Const)], v: V, want: i64| matches!(v, V::Const(c) if matches!(consts.get(c as usize), Some((_, Const::Int(k))) if *k == want));
        let strip_bitcast = |instructions: &[Inst], mut v: V| -> V {
            for _ in 0..4 {
                if let V::Inst(instruction) = v
                    && let Some(Inst {
                        op: Op::Cast(Cast::Bitcast, nested),
                        ..
                    }) = instructions.get(instruction as usize)
                {
                    v = *nested;
                } else {
                    break;
                }
            }
            v
        };
        let is_f32_bits = |instructions: &[Inst],
                           types: &[TypeDef],
                           consts: &[(Ty, Const)],
                           v: V,
                           expected: u32| {
            let raw_value = strip_bitcast(instructions, v);
            let V::Const(c) = raw_value else { return false };
            match consts.get(c as usize) {
                Some((_, Const::Float(second))) => *second == expected,
                Some((type_id, Const::Int(k))) => {
                    types.get(type_id.0 as usize) == Some(&TypeDef::Int(32))
                        && (*k as u32) == expected
                }
                _ => false,
            }
        };
        let is_f32_ty =
            |types: &[TypeDef], ty: Ty| matches!(types.get(ty.0 as usize), Some(TypeDef::Float));
        let is_unit_f32 =
            |instructions: &[Inst], types: &[TypeDef], consts: &[(Ty, Const)], v: V| {
                let V::Const(c) = strip_bitcast(instructions, v) else {
                    return false;
                };
                let bit_pattern = match consts.get(c as usize) {
                    Some((_, Const::Float(second))) => *second,
                    Some((type_id, Const::Int(k)))
                        if types.get(type_id.0 as usize) == Some(&TypeDef::Int(32)) =>
                    {
                        *k as u32
                    }
                    _ => return false,
                };
                (0.0..=1.0).contains(&f32::from_bits(bit_pattern))
            };
        let is_lerp_difference =
            |insts: &[Inst], types: &[TypeDef], difference: V, current: V| -> bool {
                let V::Inst(did) = strip_bitcast(insts, difference) else {
                    return false;
                };
                let Some(inst) = insts.get(did as usize) else {
                    return false;
                };
                is_f32_ty(types, inst.ty)
                    && matches!(
                        &inst.op,
                        Op::Bin(Bin::Sub, _, rhs, _)
                            if strip_bitcast(insts, *rhs) == strip_bitcast(insts, current)
                    )
            };
        let positioned = self.placed();
        let mut weights = HashSet::default();
        let mut fmax_pairs: Vec<(V, V, V)> = Vec::new();
        for (index, instruction) in self.insts.iter().enumerate() {
            if positioned[index]
                && let Op::Call(f, arguments) = &instruction.op
                && *f == bin_f32
                && arguments.len() == 3
                && is_i32(&self.consts, arguments[0], 35)
                && (is_f32_bits(
                    &self.insts,
                    &self.types,
                    &self.consts,
                    arguments[1],
                    0x3E80_0000,
                ) || is_f32_bits(
                    &self.insts,
                    &self.types,
                    &self.consts,
                    arguments[2],
                    0x3E80_0000,
                ))
            {
                let v = V::Inst(index as u32);
                weights.insert(v);
                fmax_pairs.push((v, arguments[1], arguments[2]));
            }
        }
        if weights.is_empty() {
            return 0;
        }
        // Only propagate through lossless bitcasts, max_min signed-zero fixup
        // Select(Oeq(a, b), bitcast(and(bitcast(a), bitcast(b))), fmax), or
        // Select/Phi where every other arm is also a weight or 0.0. Never
        // propagate through arbitrary EXEC-masked selects or register-reuse phis.
        let is_signed_zero_fixup = |insts: &[Inst], condition: V, t: V, f: V| -> bool {
            let V::Inst(cid) = condition else {
                return false;
            };
            let Some(Inst {
                op: Op::Cmp(pred::OEQ, ca, cb),
                ..
            }) = insts.get(cid as usize)
            else {
                return false;
            };
            let matches_fmax = fmax_pairs.iter().any(|&(fv, left, right)| {
                f == fv && ((*ca == left && *cb == right) || (*ca == right && *cb == left))
            });
            if !matches_fmax {
                return false;
            }
            let V::Inst(tid) = strip_bitcast(insts, t) else {
                return false;
            };
            matches!(
                insts.get(tid as usize).map(|inst| &inst.op),
                Some(Op::Bin(Bin::And, ba, bb, _))
                    if (strip_bitcast(insts, *ba) == strip_bitcast(insts, *ca)
                        && strip_bitcast(insts, *bb) == strip_bitcast(insts, *cb))
                        || (strip_bitcast(insts, *ba) == strip_bitcast(insts, *cb)
                            && strip_bitcast(insts, *bb) == strip_bitcast(insts, *ca))
            )
        };
        loop {
            let earlier = weights.len();
            for (index, instruction) in self.insts.iter().enumerate() {
                let propagate = positioned[index]
                    && match &instruction.op {
                        Op::Cast(Cast::Bitcast, x) => weights.contains(x),
                        Op::Select(condition, left, right) => {
                            (weights.contains(left) && weights.contains(right))
                                || is_signed_zero_fixup(&self.insts, *condition, *left, *right)
                                || (weights.contains(left)
                                    && is_f32_bits(
                                        &self.insts,
                                        &self.types,
                                        &self.consts,
                                        *right,
                                        0,
                                    ))
                                || (weights.contains(right)
                                    && is_f32_bits(
                                        &self.insts,
                                        &self.types,
                                        &self.consts,
                                        *left,
                                        0,
                                    ))
                                || (weights.contains(left)
                                    && is_unit_f32(&self.insts, &self.types, &self.consts, *right))
                                || (weights.contains(right)
                                    && is_unit_f32(&self.insts, &self.types, &self.consts, *left))
                        }
                        Op::Phi(arms) => {
                            !arms.is_empty()
                                && arms.iter().any(|(v, _)| weights.contains(v))
                                && arms.iter().all(|(v, _)| {
                                    weights.contains(v)
                                        || is_f32_bits(
                                            &self.insts,
                                            &self.types,
                                            &self.consts,
                                            *v,
                                            0,
                                        )
                                })
                        }
                        _ => false,
                    };
                if propagate {
                    weights.insert(V::Inst(index as u32));
                }
            }
            if weights.len() == earlier {
                break;
            }
        }
        let match_lerp_fmad = |instructions: &[Inst],
                               types: &[TypeDef],
                               consts: &[(Ty, Const)],
                               operation: &Op|
         -> Option<(usize, V, V)> {
            let Op::Call(f, arguments) = operation else {
                return None;
            };
            if *f != ter_f32 || arguments.len() != 4 || !is_i32(consts, arguments[0], 46) {
                return None;
            }
            if weights.contains(&arguments[1])
                && is_lerp_difference(instructions, types, arguments[2], arguments[3])
            {
                Some((1, arguments[1], arguments[3]))
            } else if weights.contains(&arguments[2])
                && is_lerp_difference(instructions, types, arguments[1], arguments[3])
            {
                Some((2, arguments[2], arguments[3]))
            } else {
                None
            }
        };
        if limit <= 0.0 {
            let mut replacement: Vec<Option<V>> = vec![None; self.insts.len()];
            let mut replaced = 0usize;
            for (index, instruction) in self.insts.iter().enumerate() {
                if positioned[index]
                    && let Some((_, _, current)) =
                        match_lerp_fmad(&self.insts, &self.types, &self.consts, &instruction.op)
                {
                    replacement[index] = Some(current);
                    replaced += 1;
                }
            }
            if replaced == 0 {
                return 0;
            }
            for block in &mut self.blocks {
                if let Some(Term::CondBr(c, t, f)) = block.term {
                    block.term = Some(Term::CondBr(resolve(&replacement, c), t, f));
                }
            }
            let (blocks, instructions) = (&self.blocks, &mut self.insts);
            for block in blocks {
                for &item in block.phis.iter().chain(&block.body) {
                    map_operands(&mut instructions[item as usize].op, |v| {
                        resolve(&replacement, v)
                    });
                }
            }
            return replaced;
        }

        // Clamp mode (`0.0 < cap < 1.0`): insert `FMin(weight, cap)` right before
        // each matched `FMad` in its block (reusing one clamp per `(block, weight)`).
        let operation_fmin = self.i32(36);
        let c_cap = self.f32(limit.to_bits());
        let f32t = self.float();
        let mut clamped_count = 0usize;
        for index in 0..self.blocks.len() {
            let mut new_body = Vec::with_capacity(self.blocks[index].body.len() + 2);
            let mut clamped_in_block: HashMap<V, V> = HashMap::default();
            let old_body = mem::take(&mut self.blocks[index].body);
            for instruction_id in old_body {
                let matched_slot = match_lerp_fmad(
                    &self.insts,
                    &self.types,
                    &self.consts,
                    &self.insts[instruction_id as usize].op,
                )
                .map(|(slot, w, _)| (slot, w));
                if let Some((slot, w)) = matched_slot {
                    let capped = *clamped_in_block.entry(w).or_insert_with(|| {
                        let new_id = self.insts.len() as u32;
                        self.insts.push(Inst {
                            ty: f32t,
                            op: Op::Call(bin_f32, vec![operation_fmin, w, c_cap]),
                        });
                        new_body.push(new_id);
                        V::Inst(new_id)
                    });
                    if let Op::Call(_, arguments) = &mut self.insts[instruction_id as usize].op {
                        arguments[slot] = capped;
                    }
                    clamped_count += 1;
                }
                new_body.push(instruction_id);
            }
            self.blocks[index].body = new_body;
        }
        clamped_count
    }

    /// For `VELO_RR_RT_BLEND=0` (`raw`/`bypass`): forces
    /// `SpatialFilter_Std` (`63381c3250b287fa`) and `SpatialFilter`
    /// (`ff6fdf23ce0b9048`) onto their built-in `num_spatial_samples == 0`
    /// mirror fast-path by replacing the `i32` sample count feeding the
    /// `0x915F_77F5` (`-1856014347`) PCG spatial neighbor blur loop with `0`.
    ///
    /// Pre-blurring 1-ray-per-`2x2`-quad GGX Monte Carlo noise across a wide
    /// frame-animated PCG kernel turns uncorrelated pixel noise into multi-pixel
    /// flickering blotches ("boiling") that DLSS-RR Preset F preserves as real
    /// animated lighting. With `num_spatial_samples == 0`, every pixel in each
    /// `2x2` quad reads its quad's unblurred center ray (`weight = 1.0`) while
    /// keeping sky fallback, YCoCg->RGB decode, and hit-distance/normal writes.
    pub(crate) fn bypass_rt_spatial_filter(&mut self) -> usize {
        const PCG_MUL: u64 = 0x915F_77F5;
        let has_pcg_mul = |m: &Self, mut block: usize| -> bool {
            if m.blocks[block].body.is_empty()
                && let Some(Term::Br(following)) = m.blocks[block].term
            {
                block = following;
            }
            m.blocks[block].body.iter().any(|&id| {
                matches!(
                    m.insts[id as usize].op,
                    Op::Bin(Bin::Mul, a, b, _)
                        if m.int_k(a) == Some((32, PCG_MUL)) || m.int_k(b) == Some((32, PCG_MUL))
                )
            })
        };
        let mut targets = Vec::new();
        for index in 0..self.blocks.len() {
            let Some(Term::CondBr(V::Inst(cmp_id), t_block, f_block)) = self.blocks[index].term
            else {
                continue;
            };
            if t_block == f_block {
                continue;
            }
            let Op::Cmp(p, first, b_operation) = self.insts[cmp_id as usize].op else {
                continue;
            };
            let pcg_block = match p {
                pred::NE => t_block,
                pred::EQ => f_block,
                _ => continue,
            };
            let sample_instruction = if self.int_k(first) == Some((32, 0)) {
                b_operation
            } else if self.int_k(b_operation) == Some((32, 0)) {
                first
            } else {
                continue;
            };
            let V::Inst(sample_id) = sample_instruction else {
                continue;
            };
            if self.int_bits(self.insts[sample_id as usize].ty) == Some(32)
                && has_pcg_mul(self, pcg_block)
                && !targets.contains(&sample_id)
            {
                targets.push(sample_id);
            }
        }
        if targets.is_empty() {
            return 0;
        }
        let zero = self.i32(0);
        let mut replacement: Vec<Option<V>> = vec![None; self.insts.len()];
        for &target in &targets {
            replacement[target as usize] = Some(zero);
        }
        for block in &mut self.blocks {
            if let Some(Term::CondBr(c, t, f)) = block.term {
                block.term = Some(Term::CondBr(resolve(&replacement, c), t, f));
            }
        }
        let (blocks, instructions) = (&self.blocks, &mut self.insts);
        for block in blocks {
            for &item in block.phis.iter().chain(&block.body) {
                map_operands(&mut instructions[item as usize].op, |v| {
                    resolve(&replacement, v)
                });
            }
        }
        targets.len()
    }
}

struct RawRead {
    inst: u32,
    func: u32,
    handle: V,
    align: V,
    terms: Vec<V>,
    offset: u32,
    width: u32,
}

impl Module {
    fn undef_value(&self, v: V) -> bool {
        matches!(v, V::Const(c) if matches!(self.consts[c as usize].1, Const::Undef))
    }

    fn unary_arg(&self, v: V, name: &str, opcode: i64) -> Option<V> {
        let &[code, x] = self.call_args(v, name)? else {
            return None;
        };
        (self.int_value(code) == Some(opcode)).then_some(x)
    }

    fn binary_i32_operands(&self, operation: &Op, opcode: i64) -> Option<(V, V)> {
        let Op::Call(f, arguments) = operation else {
            return None;
        };
        let [code, left, right] = arguments[..] else {
            return None;
        };
        (self.int_value(code) == Some(opcode) && self.func_name(*f) == "dx.op.binary.i32")
            .then_some((left, right))
    }

    fn umin_limit(&self, operation: &Op) -> Option<(V, u64)> {
        let (left, right) = self.binary_i32_operands(operation, 40)?;
        self.int_k(right)
            .map(|(_, limit)| (left, limit))
            .or_else(|| self.int_k(left).map(|(_, limit)| (right, limit)))
    }

    fn low_bits_zero_b(&self, v: V, total: u32, depth: u32) -> bool {
        if total == 0 {
            return true;
        }
        if total >= 32 {
            return self.int_k(v).is_some_and(|(_, k)| k == 0);
        }
        let bit_mask = (1u64 << total) - 1;
        if let Some((_, k)) = self.int_k(v) {
            return k & bit_mask == 0;
        }
        if depth == 0 {
            return false;
        }
        let Some(operation) = self.op_of(v) else {
            return false;
        };
        match *operation {
            Op::Bin(Bin::Shl, _, shift, _) => self
                .int_k(shift)
                .is_some_and(|(_, s)| s >= u64::from(total)),
            Op::Bin(Bin::And, left, right, _) => {
                self.low_bits_zero_b(left, total, depth - 1)
                    || self.low_bits_zero_b(right, total, depth - 1)
            }
            Op::Bin(Bin::Or | Bin::Xor | Bin::Add | Bin::Sub, left, right, _) => {
                self.low_bits_zero_b(left, total, depth - 1)
                    && self.low_bits_zero_b(right, total, depth - 1)
            }
            Op::Bin(Bin::Mul, left, right, _) => {
                let tz = |x: V| {
                    self.int_k(x)
                        .map_or(0, |(_, k)| (k as u32).trailing_zeros())
                };
                let ka = tz(left);
                let kb = tz(right);
                ka >= total
                    || kb >= total
                    || (ka > 0 && self.low_bits_zero_b(right, total.saturating_sub(ka), depth - 1))
                    || (kb > 0 && self.low_bits_zero_b(left, total.saturating_sub(kb), depth - 1))
                    || self.low_bits_zero_b(left, total, depth - 1)
                    || self.low_bits_zero_b(right, total, depth - 1)
            }
            Op::Select(_, left, right) => {
                self.low_bits_zero_b(left, total, depth - 1)
                    && self.low_bits_zero_b(right, total, depth - 1)
            }
            _ => false,
        }
    }

    fn add_cannot_wrap_b(&self, first: V, second: V, bit_pattern: u32, depth: u32) -> bool {
        let limit = if bit_pattern >= 64 {
            u64::MAX
        } else {
            (1u64 << bit_pattern) - 1
        };
        let ma = self.unsigned_max(first, bit_pattern, depth);
        let megabytes = self.unsigned_max(second, bit_pattern, depth);
        ma.checked_add(megabytes)
            .is_some_and(|running_sum| running_sum <= limit)
    }

    fn nonwrapping_max_sum_b(&self, operation: &Op) -> Option<V> {
        let (left, right) = self.binary_i32_operands(operation, 39)?;
        for (running_sum, term) in [(left, right), (right, left)] {
            if let Some(&Op::Bin(Bin::Add, x, y, _)) = self.op_of(running_sum)
                && (term == x || term == y)
                && self.add_cannot_wrap_b(x, y, 32, 8)
            {
                return Some(running_sum);
            }
        }
        None
    }

    fn rewrite_values_b(&mut self, replacement: &[Option<V>]) {
        for block in &mut self.blocks {
            for &identifier in block.phis.iter().chain(&block.body) {
                map_operands(&mut self.insts[identifier as usize].op, |v| {
                    resolve(replacement, v)
                });
            }
            if let Some(Term::CondBr(c, t, f)) = block.term {
                block.term = Some(Term::CondBr(resolve(replacement, c), t, f));
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = resolve(replacement, *v);
            }
        }
    }

    fn instruction_uses_b(&self) -> Vec<u32> {
        let mut uses = vec![0u32; self.insts.len()];
        for block in &self.blocks {
            for &identifier in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        uses[instruction as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), _, _)) = block.term {
                uses[c as usize] += 1;
            }
        }
        uses
    }

    fn merge_linear_blocks(&mut self) -> bool {
        if self.blocks.len() < 2 {
            return false;
        }
        let reached = self.reached();
        let mut incoming_edges = vec![0usize; self.blocks.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &destination in successors(block.term).iter() {
                incoming_edges[destination] += 1;
            }
        }
        let mut replacement = vec![None; self.insts.len()];
        let mut merged_any = false;
        for index in (0..self.blocks.len()).filter(|&index| reached[index]) {
            while let Some(Term::Br(destination)) = self.blocks[index].term {
                if destination == 0 || destination == index || incoming_edges[destination] != 1 {
                    break;
                }
                let following = mem::take(&mut self.blocks[destination]);
                for item in following.phis {
                    let Op::Phi(incoming) = &self.insts[item as usize].op else {
                        unreachable!()
                    };
                    let &[(value, origin)] = incoming.as_slice() else {
                        unreachable!("one incoming edge")
                    };
                    debug_assert_eq!(origin, index);
                    replacement[item as usize] = Some(value);
                }
                self.blocks[index].body.extend(following.body);
                self.blocks[index].term = following.term;
                for &succ in successors(following.term).iter() {
                    for &item in &self.blocks[succ].phis {
                        let Op::Phi(incoming) = &mut self.insts[item as usize].op else {
                            unreachable!()
                        };
                        for (_, origin) in incoming {
                            if *origin == destination {
                                *origin = index;
                            }
                        }
                    }
                }
                incoming_edges[destination] = 0;
                merged_any = true;
            }
        }
        if replacement.iter().any(Option::is_some) {
            self.rewrite_values_b(&replacement);
        }
        merged_any
    }

    /// #2512: a discard is idempotent for the exact same SSA predicate in one
    /// block. Keep its first position relative to every side effect.
    fn dedup_discards(&mut self) -> bool {
        if !self.pixel {
            return false;
        }
        let Some(discard) = self
            .funcs
            .iter()
            .position(|function| function.name == "dx.op.discard")
        else {
            return false;
        };
        let mut visited = Vec::new();
        let mut modified = false;
        for index in 0..self.blocks.len() {
            visited.clear();
            let mut content = mem::take(&mut self.blocks[index].body);
            let earlier = content.len();
            content.retain(|&identifier| {
                let Op::Call(f, arguments) = &self.insts[identifier as usize].op else {
                    return true;
                };
                if *f as usize != discard || arguments.len() != 2 {
                    return true;
                }
                let cond = arguments[1];
                if self.int_k(cond) == Some((1, 0)) || visited.contains(&cond) {
                    return false;
                }
                if matches!(cond, V::Inst(_)) {
                    visited.push(cond);
                }
                true
            });
            modified |= content.len() != earlier;
            self.blocks[index].body = content;
        }
        modified
    }

    /// Contracts single-use, same-block `fmul` + `fadd` (and `fmul` + `fsub`
    /// with a finite constant) into `dx.op.tertiary.f32(FMad)` ONLY for
    /// instructions outside [`Module::strict_fp_insts`], preserving 100%
    /// bit-exact `SV_Position`, `SV_Depth*`, and `isSpecialFloat`/`ord`/`uno`.
    fn contract_non_strict_fmad(&mut self) -> bool {
        let strict_fp = self.strict_fp_insts();
        let reached = self.reached();
        let mut uses = vec![0u32; self.insts.len()];
        let mut definition_block = vec![usize::MAX; self.insts.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &item in &block.phis {
                definition_block[item as usize] = index;
            }
            for &identifier in &block.body {
                definition_block[identifier as usize] = index;
            }
            for &identifier in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        uses[instruction as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), _, _)) = block.term {
                uses[u as usize] += 1;
            }
        }
        let mut fmad_decl: Option<(u32, V)> = None;
        let mut contracted: HashSet<u32> = HashSet::default();
        let mut modified = false;
        let number_blocks = self.blocks.len();
        for index in 0..number_blocks {
            if !reached[index] {
                continue;
            }
            for position in 0..self.blocks[index].body.len() {
                let i = self.blocks[index].body[position];
                if strict_fp[i as usize]
                    || !matches!(
                        self.types[self.insts[i as usize].ty.0 as usize],
                        TypeDef::Float
                    )
                {
                    continue;
                }
                let fmad_operands = match self.insts[i as usize].op {
                    Op::Bin(Bin::Add, a, b_operation, _) => {
                        let single_mul = |v: V| -> Option<(V, V)> {
                            let V::Inst(instruction) = v else { return None };
                            if uses[instruction as usize] != 1
                                || definition_block[instruction as usize] != index
                                || strict_fp[instruction as usize]
                            {
                                return None;
                            }
                            match self.insts[instruction as usize].op {
                                Op::Bin(Bin::Mul, x, y, _) => Some((x, y)),
                                _ => None,
                            }
                        };
                        if let Some((x, y)) = single_mul(a) {
                            Some((x, y, b_operation))
                        } else if let Some((x, y)) = single_mul(b_operation) {
                            Some((x, y, a))
                        } else {
                            None
                        }
                    }
                    Op::Bin(Bin::Sub, a, b_operation, _) => {
                        let single_mul = |v: V| -> Option<(V, V)> {
                            let V::Inst(instruction) = v else { return None };
                            if uses[instruction as usize] != 1
                                || definition_block[instruction as usize] != index
                                || strict_fp[instruction as usize]
                            {
                                return None;
                            }
                            match self.insts[instruction as usize].op {
                                Op::Bin(Bin::Mul, x, y, _) => Some((x, y)),
                                _ => None,
                            }
                        };
                        if let Some((x, y)) = single_mul(a)
                            && let Some(kb) =
                                self.float_k(b_operation).filter(|item| item.is_finite())
                        {
                            Some((x, y, self.f32((-kb).to_bits())))
                        } else if let Some((x, y)) = single_mul(b_operation) {
                            if let Some(kx) = self.float_k(x).filter(|item| item.is_finite()) {
                                Some((self.f32((-kx).to_bits()), y, a))
                            } else if let Some(ky) = self.float_k(y).filter(|item| item.is_finite())
                            {
                                Some((x, self.f32((-ky).to_bits()), a))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some((x, y, z)) = fmad_operands {
                    let (fmad_fn, k46) = *fmad_decl.get_or_insert_with(|| {
                        let f32t = self.float();
                        let i32t = self.int(32);
                        let signature = self.func_ty(f32t, vec![i32t, f32t, f32t, f32t]);
                        self.ptr(signature);
                        let V::Func(this_function) = self.function(
                            "dx.op.tertiary.f32",
                            signature,
                            Some(Attr::ReadNone),
                            false,
                        ) else {
                            unreachable!()
                        };
                        (this_function, self.i32(46))
                    });
                    self.insts[i as usize].op = Op::Call(fmad_fn, vec![k46, x, y, z]);
                    contracted.insert(i);
                    modified = true;
                }
            }
        }
        self.forget_hints(|identifier| contracted.contains(&identifier));
        modified
    }

    fn is_diamond_movable_pure(&self, effects: &[Effect], index: u32) -> bool {
        if self.class(effects, index) != Effect::Pure {
            return false;
        }
        match &self.insts[index as usize].op {
            Op::Bin(Bin::SDiv | Bin::UDiv | Bin::URem, ..) => false,
            Op::Call(f, arguments) => {
                let name = self.func_name(*f);
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                if short.starts_with("deriv")
                    || short.starts_with("quad")
                    || short.starts_with("wave")
                {
                    return false;
                }
                if name == "dx.op.unary.f32"
                    && arguments
                        .first()
                        .and_then(|&argument| self.int_k(argument))
                        .is_some_and(|(_, k)| matches!(k, 83..=86))
                {
                    return false;
                }
                if name == "dx.op.createHandleFromHeap" {
                    let non_uniform = arguments
                        .get(3)
                        .is_some_and(|&argument| self.int_k(argument) == Some((1, 1)));
                    return !non_uniform
                        && arguments
                            .get(1)
                            .is_some_and(|&argument| self.int_k(argument).is_some());
                }
                if self.is_host_table_read(index) {
                    return false;
                }
                if short.starts_with("cbufferLoadLegacy") {
                    // Only bound constant views are guaranteed safe to relocate across arms.
                    let is_bound = arguments.get(1).is_some_and(|&argument| {
                        self.call_args(argument, "dx.op.createHandleFromBinding")
                            .is_some()
                            || self
                                .call_args(argument, "dx.op.annotateHandle")
                                .and_then(|value| value.get(1))
                                .is_some_and(|&nested| {
                                    self.call_args(nested, "dx.op.createHandleFromBinding")
                                        .is_some()
                                })
                    });
                    return is_bound;
                }
                true
            }
            _ => true,
        }
    }

    fn fuse_same_cond_diamonds(&mut self) -> bool {
        let mut any_changed = false;
        for _round in 0..32 {
            if self.blocks.len() < 4 {
                break;
            }
            let tree = self.dominator_tree();
            let effects = self.effects();
            let block_count = self.blocks.len();
            let mut use_sites: Vec<Vec<(usize, Option<u32>)>> = vec![Vec::new(); self.insts.len()];
            for &item in &tree.order {
                for &this_item in &self.blocks[item].phis {
                    for_each_operand(&self.insts[this_item as usize].op, |v| {
                        if let V::Inst(instruction) = v {
                            use_sites[instruction as usize].push((item, Some(this_item)));
                        }
                    });
                }
                for &identifier in &self.blocks[item].body {
                    for_each_operand(&self.insts[identifier as usize].op, |v| {
                        if let V::Inst(instruction) = v {
                            use_sites[instruction as usize].push((item, Some(identifier)));
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(u), _, _)) = self.blocks[item].term {
                    use_sites[u as usize].push((item, None));
                }
            }

            let collect_region = |begin: usize,
                                  record: usize,
                                  join: usize,
                                  blocks: &[Block],
                                  tree: &Tree|
             -> Option<(Vec<usize>, usize)> {
                if begin == join {
                    return Some((Vec::new(), record));
                }
                if begin == 0
                    || begin == record
                    || tree.preds[begin].len() != 1
                    || tree.preds[begin][0] != record
                    || tree.idom[begin] != record
                {
                    return None;
                }
                let mut register = Vec::new();
                let mut visited = HashSet::default();
                let mut stack = vec![begin];
                visited.insert(begin);
                let mut exit: Option<usize> = None;
                while let Some(b) = stack.pop() {
                    if !Self::dominates(&tree.idom, begin, b) {
                        return None;
                    }
                    register.push(b);
                    let Some(term) = blocks[b].term else {
                        return None;
                    };
                    for &item in successors(Some(term)).iter() {
                        if item == join {
                            if !matches!(term, Term::Br(x) if x == join) {
                                return None;
                            }
                            if let Some(previous) = exit
                                && previous != b
                            {
                                return None;
                            }
                            exit = Some(b);
                        } else if visited.insert(item) {
                            stack.push(item);
                        }
                    }
                }
                let exit = exit?;
                Some((register, exit))
            };

            let mut touched = vec![false; block_count];
            let mut round_changed = false;

            for &record in &tree.order {
                if touched[record] {
                    continue;
                }
                let Some(Term::CondBr(c1, t1, f1)) = self.blocks[record].term else {
                    continue;
                };
                if t1 == f1 {
                    continue;
                }
                let join1_cand = if tree.preds[t1].len() == 2 && tree.preds[t1].contains(&record) {
                    Some(t1)
                } else if tree.preds[f1].len() == 2 && tree.preds[f1].contains(&record) {
                    Some(f1)
                } else {
                    let mut current = t1;
                    let mut steps = 0;
                    let mut located = None;
                    while steps < 16 {
                        steps += 1;
                        match self.blocks[current].term {
                            Some(Term::Br(following)) => {
                                if tree.preds[following].len() == 2
                                    && Self::dominates(&tree.idom, record, following)
                                {
                                    located = Some(following);
                                    break;
                                }
                                current = following;
                            }
                            _ => break,
                        }
                    }
                    located
                };
                let Some(join1) = join1_cand else {
                    continue;
                };
                if join1 == 0
                    || join1 == record
                    || touched[join1]
                    || tree.preds[join1].len() != 2
                    || !Self::dominates(&tree.idom, record, join1)
                {
                    continue;
                }
                let Some((register_t1, predicate_t1)) =
                    collect_region(t1, record, join1, &self.blocks, &tree)
                else {
                    continue;
                };
                let Some((register_f1, predicate_f1)) =
                    collect_region(f1, record, join1, &self.blocks, &tree)
                else {
                    continue;
                };
                if predicate_t1 == predicate_f1
                    || !tree.preds[join1].contains(&predicate_t1)
                    || !tree.preds[join1].contains(&predicate_f1)
                {
                    continue;
                }
                if register_t1
                    .iter()
                    .chain(&register_f1)
                    .any(|&item| touched[item])
                {
                    continue;
                }

                let Some(Term::CondBr(c2, raw_t2, raw_f2)) = self.blocks[join1].term else {
                    continue;
                };
                if raw_t2 == raw_f2 {
                    continue;
                }
                let (t2, f2) = if c2 == c1 {
                    (raw_t2, raw_f2)
                } else if self.bool_not(c2) == Some(c1) || self.bool_not(c1) == Some(c2) {
                    (raw_f2, raw_t2)
                } else {
                    continue;
                };

                let join2_cand = if tree.preds[t2].len() == 2 && tree.preds[t2].contains(&join1) {
                    Some(t2)
                } else if tree.preds[f2].len() == 2 && tree.preds[f2].contains(&join1) {
                    Some(f2)
                } else {
                    let mut current = t2;
                    let mut steps = 0;
                    let mut located = None;
                    while steps < 16 {
                        steps += 1;
                        match self.blocks[current].term {
                            Some(Term::Br(following)) => {
                                if tree.preds[following].len() == 2
                                    && Self::dominates(&tree.idom, join1, following)
                                {
                                    located = Some(following);
                                    break;
                                }
                                current = following;
                            }
                            _ => break,
                        }
                    }
                    located
                };
                let Some(join2) = join2_cand else {
                    continue;
                };
                if join2 == 0
                    || join2 == record
                    || join2 == join1
                    || touched[join2]
                    || tree.preds[join2].len() != 2
                    || !Self::dominates(&tree.idom, join1, join2)
                {
                    continue;
                }
                let Some((register_t2, predicate_t2)) =
                    collect_region(t2, join1, join2, &self.blocks, &tree)
                else {
                    continue;
                };
                let Some((register_f2, predicate_f2)) =
                    collect_region(f2, join1, join2, &self.blocks, &tree)
                else {
                    continue;
                };
                if predicate_t2 == predicate_f2
                    || !tree.preds[join2].contains(&predicate_t2)
                    || !tree.preds[join2].contains(&predicate_f2)
                {
                    continue;
                }
                if register_t2.iter().chain(&register_f2).any(|&item| {
                    touched[item]
                        || item == record
                        || item == join1
                        || item == join2
                        || register_t1.contains(&item)
                        || register_f1.contains(&item)
                }) {
                    continue;
                }
                if register_t1.contains(&join2) || register_f1.contains(&join2) {
                    continue;
                }
                // In large compute shaders near occupancy cliffs (e.g. GI 940c2635 at 80 GPR / 24 w/SM),
                // fusing two diamonds whose arms perform memory/texture loads extends live ranges across
                // both latency regions and pushes ptxas over the 80 -> 96 GPR cliff.
                if !self.pixel && self.insts.len() >= 1500 {
                    let arms_have_memory = register_t1
                        .iter()
                        .chain(&register_f1)
                        .chain(&register_t2)
                        .chain(&register_f2)
                        .any(|&item| {
                            self.blocks[item]
                                .body
                                .iter()
                                .any(|&identifier| self.class(&effects, identifier) != Effect::Pure)
                        });
                    if arms_have_memory {
                        continue;
                    }
                }

                let join1_phis_set: HashSet<u32> =
                    self.blocks[join1].phis.iter().copied().collect();
                let join1_body_set: HashSet<u32> =
                    self.blocks[join1].body.iter().copied().collect();
                let register_t2_set: HashSet<usize> = register_t2.iter().copied().collect();
                let register_f2_set: HashSet<usize> = register_f2.iter().copied().collect();
                let join2_phis_set: HashSet<u32> =
                    self.blocks[join2].phis.iter().copied().collect();

                let mut placement: HashMap<u32, u8> = HashMap::default();
                let mut sink_t2: Vec<u32> = Vec::new();
                let mut sink_f2: Vec<u32> = Vec::new();
                let mut sink_j2: Vec<u32> = Vec::new();
                let mut hoist_e: Vec<u32> = Vec::new();
                let mut succeeded = true;

                for &m in self.blocks[join1].body.iter().rev() {
                    if !self.is_diamond_movable_pure(&effects, m) {
                        succeeded = false;
                        break;
                    }
                    let mut in_t2 = false;
                    let mut in_f2 = false;
                    let mut in_j2 = false;
                    let mut in_entry = false;
                    let mut bad_use = false;
                    for &(ub, uinst) in &use_sites[m as usize] {
                        if ub == join1 {
                            if let Some(ui) = uinst {
                                if let Some(&pl) = placement.get(&ui) {
                                    match pl {
                                        0 => in_t2 = true,
                                        1 => in_f2 = true,
                                        2 => in_j2 = true,
                                        3 => in_entry = true,
                                        _ => bad_use = true,
                                    }
                                } else {
                                    bad_use = true;
                                }
                            } else {
                                in_entry = true;
                            }
                        } else if register_t2_set.contains(&ub) {
                            in_t2 = true;
                        } else if register_f2_set.contains(&ub) {
                            in_f2 = true;
                        } else if ub == join2
                            && uinst.is_some_and(|ui| join2_phis_set.contains(&ui))
                        {
                            let ui = uinst.unwrap();
                            if let Op::Phi(inc) = &self.insts[ui as usize].op {
                                for &(value, origin) in inc {
                                    if value == V::Inst(m) {
                                        if origin == predicate_t2 {
                                            in_t2 = true;
                                        } else if origin == predicate_f2 {
                                            in_f2 = true;
                                        } else {
                                            bad_use = true;
                                        }
                                    }
                                }
                            } else {
                                bad_use = true;
                            }
                        } else if Self::dominates(&tree.idom, join2, ub) {
                            in_j2 = true;
                        } else {
                            bad_use = true;
                        }
                    }
                    if bad_use {
                        succeeded = false;
                        break;
                    }
                    let uses_j1_phi = {
                        let mut f = false;
                        for_each_operand(&self.insts[m as usize].op, |v| {
                            if let V::Inst(instruction) = v
                                && join1_phis_set.contains(&instruction)
                            {
                                f = true;
                            }
                        });
                        f
                    };
                    let pl = if !in_entry && in_t2 && !in_f2 && !in_j2 && t2 != join2 {
                        0u8
                    } else if !in_entry && in_f2 && !in_t2 && !in_j2 && f2 != join2 {
                        1u8
                    } else if !in_entry && !in_t2 && !in_f2 {
                        2u8
                    } else if in_entry
                        && !in_t2
                        && !in_f2
                        && !in_j2
                        && !uses_j1_phi
                        && matches!(self.insts[m as usize].op, Op::Bin(Bin::Xor, _, _, _))
                    {
                        3u8
                    } else {
                        succeeded = false;
                        break;
                    };
                    placement.insert(m, pl);
                    match pl {
                        0 => sink_t2.push(m),
                        1 => sink_f2.push(m),
                        2 => sink_j2.push(m),
                        3 => hoist_e.push(m),
                        _ => unreachable!(),
                    }
                }
                if !succeeded {
                    continue;
                }
                for &item in &self.blocks[join1].body {
                    let pl_m = placement[&item];
                    for_each_operand(&self.insts[item as usize].op, |v| {
                        if let V::Inst(instruction) = v
                            && join1_body_set.contains(&instruction)
                        {
                            let pl_u = placement[&instruction];
                            let legal = pl_u == 3 || pl_u == pl_m;
                            if !legal {
                                succeeded = false;
                            }
                        }
                    });
                }
                if !succeeded {
                    continue;
                }

                let mut j1_phi_map: HashMap<u32, (V, V)> = HashMap::default();
                for &item in &self.blocks[join1].phis {
                    let Op::Phi(inc) = &self.insts[item as usize].op else {
                        succeeded = false;
                        break;
                    };
                    let vt = inc
                        .iter()
                        .rfind(|&&(_, origin)| origin == predicate_t1)
                        .map(|&(this_item, _)| this_item);
                    let vf = inc
                        .iter()
                        .rfind(|&&(_, origin)| origin == predicate_f1)
                        .map(|&(this_item, _)| this_item);
                    let (Some(vt), Some(vf)) = (vt, vf) else {
                        succeeded = false;
                        break;
                    };
                    j1_phi_map.insert(item, (vt, vf));
                }
                if !succeeded {
                    continue;
                }

                hoist_e.reverse();
                sink_t2.reverse();
                sink_f2.reverse();
                sink_j2.reverse();

                self.blocks[record].body.extend(hoist_e);
                if !sink_t2.is_empty() {
                    let previous = mem::take(&mut self.blocks[t2].body);
                    sink_t2.extend(previous);
                    self.blocks[t2].body = sink_t2;
                }
                if !sink_f2.is_empty() {
                    let previous = mem::take(&mut self.blocks[f2].body);
                    sink_f2.extend(previous);
                    self.blocks[f2].body = sink_f2;
                }
                if !sink_j2.is_empty() {
                    let previous = mem::take(&mut self.blocks[join2].body);
                    sink_j2.extend(previous);
                    self.blocks[join2].body = sink_j2;
                }

                if !j1_phi_map.is_empty() {
                    for &item in &register_t2 {
                        for &identifier in
                            self.blocks[item].phis.iter().chain(&self.blocks[item].body)
                        {
                            map_operands(&mut self.insts[identifier as usize].op, |v| {
                                if let V::Inst(instruction) = v
                                    && let Some(&(vt, _)) = j1_phi_map.get(&instruction)
                                {
                                    vt
                                } else {
                                    v
                                }
                            });
                        }
                        if let Some(Term::CondBr(V::Inst(u), bt, bf)) = self.blocks[item].term
                            && let Some(&(vt, _)) = j1_phi_map.get(&u)
                        {
                            self.blocks[item].term = Some(Term::CondBr(vt, bt, bf));
                        }
                    }
                    for &item in &register_f2 {
                        for &identifier in
                            self.blocks[item].phis.iter().chain(&self.blocks[item].body)
                        {
                            map_operands(&mut self.insts[identifier as usize].op, |v| {
                                if let V::Inst(instruction) = v
                                    && let Some(&(_, vf)) = j1_phi_map.get(&instruction)
                                {
                                    vf
                                } else {
                                    v
                                }
                            });
                        }
                        if let Some(Term::CondBr(V::Inst(u), bt, bf)) = self.blocks[item].term
                            && let Some(&(_, vf)) = j1_phi_map.get(&u)
                        {
                            self.blocks[item].term = Some(Term::CondBr(vf, bt, bf));
                        }
                    }
                }

                let new_true_entry_target = if t1 != join1 {
                    t1
                } else if t2 != join2 {
                    t2
                } else {
                    join2
                };
                let new_false_entry_target = if f1 != join1 {
                    f1
                } else if f2 != join2 {
                    f2
                } else {
                    join2
                };
                self.blocks[record].term = Some(Term::CondBr(
                    c1,
                    new_true_entry_target,
                    new_false_entry_target,
                ));

                if t1 != join1 {
                    self.blocks[predicate_t1].term =
                        Some(Term::Br(if t2 != join2 { t2 } else { join2 }));
                }
                if f1 != join1 {
                    self.blocks[predicate_f1].term =
                        Some(Term::Br(if f2 != join2 { f2 } else { join2 }));
                }
                if t2 != join2 {
                    let new_t2_predicate = predicate_t1;
                    for &item in &self.blocks[t2].phis {
                        if let Op::Phi(inc) = &mut self.insts[item as usize].op {
                            for entry_inc in inc.iter_mut() {
                                if entry_inc.1 == join1 {
                                    entry_inc.1 = new_t2_predicate;
                                }
                            }
                        }
                    }
                }
                if f2 != join2 {
                    let new_f2_predicate = predicate_f1;
                    for &item in &self.blocks[f2].phis {
                        if let Op::Phi(inc) = &mut self.insts[item as usize].op {
                            for entry_inc in inc.iter_mut() {
                                if entry_inc.1 == join1 {
                                    entry_inc.1 = new_f2_predicate;
                                }
                            }
                        }
                    }
                }

                let new_predicate_t = if t2 != join2 {
                    predicate_t2
                } else {
                    predicate_t1
                };
                let new_predicate_f = if f2 != join2 {
                    predicate_f2
                } else {
                    predicate_f1
                };
                for &item in &self.blocks[join2].phis {
                    if let Op::Phi(inc) = &mut self.insts[item as usize].op {
                        for (value, origin) in inc.iter_mut() {
                            if *origin == predicate_t2 {
                                if let V::Inst(instruction) = *value
                                    && let Some(&(vt, _)) = j1_phi_map.get(&instruction)
                                {
                                    *value = vt;
                                }
                                *origin = new_predicate_t;
                            } else if *origin == predicate_f2 {
                                if let V::Inst(instruction) = *value
                                    && let Some(&(_, vf)) = j1_phi_map.get(&instruction)
                                {
                                    *value = vf;
                                }
                                *origin = new_predicate_f;
                            }
                        }
                    }
                }
                let old_j1_phis = mem::take(&mut self.blocks[join1].phis);
                for item in old_j1_phis {
                    let (vt, vf) = j1_phi_map[&item];
                    self.insts[item as usize].op =
                        Op::Phi(vec![(vt, new_predicate_t), (vf, new_predicate_f)]);
                    self.blocks[join2].phis.push(item);
                }

                self.blocks[join1].body.clear();
                self.blocks[join1].term = None;
                touched[record] = true;
                touched[join1] = true;
                touched[join2] = true;
                for &item in register_t1
                    .iter()
                    .chain(&register_f1)
                    .chain(&register_t2)
                    .chain(&register_f2)
                {
                    touched[item] = true;
                }
                round_changed = true;
                any_changed = true;
            }
            if !round_changed {
                break;
            }
        }
        any_changed
    }

    fn local_heap_values(&mut self) -> bool {
        let mut index_kinds = self.heap_index_kinds();
        let kinds_apart = |kinds: &[u8], number: u32, cand: V| {
            let V::Inst(instruction) = cand else {
                return false;
            };
            let (left, right) = (kinds[number as usize], kinds[instruction as usize]);
            left != 0 && right != 0 && left != right
        };
        let mut replacement = vec![None; self.insts.len()];
        let mut modified = false;
        for block in &self.blocks {
            let mut visited: HashMap<(u32, Vec<V>), Vec<V>> = HashMap::default();
            for &identifier in &block.body {
                map_operands(&mut self.insts[identifier as usize].op, |v| {
                    resolve(&replacement, v)
                });
                let instruction = &self.insts[identifier as usize];
                let Op::Call(f, arguments) = &instruction.op else {
                    continue;
                };
                let name = self.func_name(*f);
                if !matches!(
                    name,
                    "dx.op.createHandleFromHeap" | "dx.op.annotateHandle" | "dx.op.binary.i32"
                ) {
                    continue;
                }
                if let Some(running_sum) = self.nonwrapping_max_sum_b(&instruction.op) {
                    if !kinds_apart(&index_kinds, identifier, running_sum) {
                        if let V::Inst(this_instruction) = running_sum {
                            index_kinds[this_instruction as usize] |=
                                index_kinds[identifier as usize];
                        }
                        replacement[identifier as usize] = Some(running_sum);
                        modified = true;
                    }
                } else if let Some((base, limit)) = self.umin_limit(&instruction.op)
                    && self.unsigned_max(base, 32, 8) <= limit
                {
                    if !kinds_apart(&index_kinds, identifier, base) {
                        if let V::Inst(this_instruction) = base {
                            index_kinds[this_instruction as usize] |=
                                index_kinds[identifier as usize];
                        }
                        replacement[identifier as usize] = Some(base);
                        modified = true;
                    }
                } else {
                    let record = visited.entry((*f, arguments.clone())).or_default();
                    if let Some(&first) = record
                        .iter()
                        .find(|&&this_record| !kinds_apart(&index_kinds, identifier, this_record))
                    {
                        if let V::Inst(this_instruction) = first {
                            index_kinds[this_instruction as usize] |=
                                index_kinds[identifier as usize];
                        }
                        replacement[identifier as usize] = Some(first);
                        modified = true;
                    } else {
                        record.push(V::Inst(identifier));
                    }
                }
            }
        }
        if modified {
            self.rewrite_values_b(&replacement);
        }
        modified
    }

    fn split_byte_address(
        &self,
        location: V,
        depth: u32,
        terms: &mut Vec<V>,
        displacement: &mut u32,
    ) {
        if let Some((32, k)) = self.int_k(location) {
            *displacement = displacement.wrapping_add(k as u32);
            return;
        }
        if depth != 0
            && let Some(operation) = self.op_of(location)
        {
            let following = depth - 1;
            if let Some((x, limit)) = self.umin_limit(operation)
                && self.unsigned_max(x, 32, 8) <= limit
            {
                return self.split_byte_address(x, following, terms, displacement);
            }
            if let Some(running_sum) = self.nonwrapping_max_sum_b(operation) {
                return self.split_byte_address(running_sum, following, terms, displacement);
            }
            if let Op::Select(c, _, running_sum) = *operation
                && let Some(&Op::Cmp(pred::IULT, checked_sum, base)) = self.op_of(c)
                && running_sum == checked_sum
                && let Some(&Op::Bin(Bin::Add, left, right, _)) = self.op_of(running_sum)
                && (base == left || base == right)
                && self.add_cannot_wrap_b(left, right, 32, 8)
            {
                return self.split_byte_address(running_sum, following, terms, displacement);
            }
            if let Op::Bin(Bin::Add, left, right, _) = *operation
                && self.add_cannot_wrap_b(left, right, 32, 8)
            {
                self.split_byte_address(left, following, terms, displacement);
                return self.split_byte_address(right, following, terms, displacement);
            }
            if let Op::Bin(Bin::Or, left, right, _) = *operation {
                for (base, literal) in [(left, right), (right, left)] {
                    if let Some((32, k)) = self.int_k(literal)
                        && k != 0
                        && self.low_bits_zero_b(base, u64::BITS - k.leading_zeros(), 6)
                    {
                        *displacement = displacement.wrapping_add(k as u32);
                        return self.split_byte_address(base, following, terms, displacement);
                    }
                }
            }
        }
        terms.push(location);
    }

    fn raw_read_args(&self, v: V) -> Option<(u32, &[V], u32)> {
        let Op::Call(f, arguments) = self.op_of(v)? else {
            return None;
        };
        if !matches!(
            self.func_name(*f),
            "dx.op.rawBufferLoad.i32" | "dx.op.rawBufferLoad.f32"
        ) {
            return None;
        }
        let [_, _, location, element, bit_mask, alignment] = arguments[..] else {
            return None;
        };
        if !self.undef_value(element)
            || self.undef_value(location)
            || !self
                .int_k(alignment)
                .is_some_and(|(bit_pattern, k)| bit_pattern == 32 && k >= 4)
        {
            return None;
        }
        let width = match self.int_k(bit_mask) {
            Some((8, 1)) => 1,
            Some((8, 3)) => 2,
            Some((8, 7)) => 3,
            Some((8, 15)) => 4,
            _ => return None,
        };
        Some((*f, arguments, width))
    }

    fn raw_read(&self, number: u32) -> Option<RawRead> {
        let (function, arguments, width) = self.raw_read_args(V::Inst(number))?;
        if width == 4 {
            return None;
        }
        let [_, raw_handle, location, _, _, alignment] = arguments[..] else {
            unreachable!()
        };
        let mut terms = Vec::new();
        let mut displacement = 0;
        self.split_byte_address(location, 6, &mut terms, &mut displacement);
        terms.sort_unstable();
        if terms.is_empty() && displacement % 4 != 0 {
            return None;
        }
        Some(RawRead {
            inst: number,
            func: function,
            handle: raw_handle,
            align: alignment,
            terms,
            offset: displacement,
            width,
        })
    }

    fn coalesce_raw_reads(&mut self) -> bool {
        let effects = self.effects();
        let mut unmergeable = vec![false; self.insts.len()];
        for block in &self.blocks {
            for &item in block.phis.iter().chain(&block.body) {
                let operation = &self.insts[item as usize].op;
                if let Op::Extract(v, lane @ 0..=3) = *operation
                    && self
                        .raw_read_args(v)
                        .is_some_and(|(_, _, width)| lane < width)
                {
                    continue;
                }
                for_each_operand(operation, |v| {
                    if let V::Inst(instruction) = v {
                        unmergeable[instruction as usize] = true;
                    }
                });
            }
        }
        let mut lanes = vec![None; self.insts.len()];
        let mut waiting = Vec::<RawRead>::with_capacity(4);
        let mut width = 0;
        for index in 0..self.blocks.len() {
            for this_index in 0..self.blocks[index].body.len() {
                let i = self.blocks[index].body[this_index];
                if let Some(read) = self.raw_read(i) {
                    if waiting.first().is_some_and(|first| {
                        first.func != read.func
                            || first.handle != read.handle
                            || first.align != read.align
                            || first.terms != read.terms
                            || first.offset.checked_add(4 * width) != Some(read.offset)
                            || read.width + width > 4
                    }) || unmergeable[i as usize]
                    {
                        self.widen_raw_reads(&mut waiting, &mut lanes);
                        width = 0;
                    }
                    if !unmergeable[i as usize] {
                        width += read.width;
                        waiting.push(read);
                        if width == 4 {
                            self.widen_raw_reads(&mut waiting, &mut lanes);
                            width = 0;
                        }
                    }
                } else if self.class(&effects, i) == Effect::Writes {
                    self.widen_raw_reads(&mut waiting, &mut lanes);
                    width = 0;
                }
            }
            self.widen_raw_reads(&mut waiting, &mut lanes);
            width = 0;
        }
        if lanes.iter().all(Option::is_none) {
            return false;
        }
        for block in &mut self.blocks {
            block
                .body
                .retain(|&this_body| lanes[this_body as usize].is_none());
            for &item in &block.body {
                if let Op::Extract(V::Inst(r), lane) = &mut self.insts[item as usize].op
                    && let Some((first, component)) = lanes[*r as usize]
                {
                    *r = first;
                    *lane += component;
                }
            }
        }
        true
    }

    fn widen_raw_reads(&mut self, waiting: &mut Vec<RawRead>, lanes: &mut [Option<(u32, u32)>]) {
        if let [first, later @ ..] = waiting.as_slice()
            && !later.is_empty()
        {
            let mut width = first.width;
            for read in later {
                lanes[read.inst as usize] = Some((first.inst, width));
                width += read.width;
            }
            let bit_mask = self.i8((1 << width) - 1);
            let Op::Call(_, arguments) = &mut self.insts[first.inst as usize].op else {
                unreachable!()
            };
            arguments[4] = bit_mask;
        }
        waiting.clear();
    }

    fn reuse_material_reads(&mut self) -> bool {
        if !self.funcs.iter().any(|f| {
            matches!(
                f.name.split('.').nth(2),
                Some("textureLoad" | "sampleLevel" | "sampleCmpLevelZero" | "bufferLoad")
            )
        }) {
            return false;
        }
        let tree = self.dominator_tree();
        let effects = self.effects();
        let mut replacement = vec![None; self.insts.len()];
        let mut visited = HashMap::default();
        let mut modified = false;
        for &item in &tree.order {
            let &[parent] = tree.preds[item].as_slice() else {
                continue;
            };
            if parent == item || tree.idom[item] != parent {
                continue;
            }
            visited.clear();
            for (distance, &identifier) in
                self.blocks[parent].body.iter().rev().take(32).enumerate()
            {
                if self.class(&effects, identifier) == Effect::Writes {
                    break;
                }
                if let Some((f, arguments)) = self.material_read(identifier) {
                    visited
                        .entry((f, arguments.to_vec()))
                        .or_insert((identifier, distance));
                }
            }
            if visited.is_empty() {
                continue;
            }
            for (position, &identifier) in self.blocks[item].body.iter().take(32).enumerate() {
                if self.class(&effects, identifier) == Effect::Writes {
                    break;
                }
                if let Some((f, arguments)) = self.material_read(identifier)
                    && let Some(&(first, distance)) = visited.get(&(f, arguments.to_vec()))
                    && distance + position < 32
                {
                    replacement[identifier as usize] = Some(V::Inst(first));
                    modified = true;
                }
            }
        }
        if modified {
            self.rewrite_values_b(&replacement);
        }
        modified
    }

    /// Share the remaining address range across reads of the same shifted view.
    /// For shift <= L <= INT_MAX, min(max(off, off + shift), L) is exactly
    /// min(off, L - shift) + shift.
    fn share_view_shift_bounds(&mut self) -> bool {
        let mut uses = None;
        let mut modified = false;
        for block in &self.blocks {
            for &identifier in &block.body {
                let operation = &self.insts[identifier as usize].op;
                let Some((V::Inst(maximum), limit @ 0x7fff_ffc0)) = self.umin_limit(operation)
                else {
                    continue;
                };
                let Some((left, right)) =
                    self.binary_i32_operands(&self.insts[maximum as usize].op, 39)
                else {
                    continue;
                };
                for (running_sum, off) in [(left, right), (right, left)] {
                    let V::Inst(add) = running_sum else { continue };
                    let Op::Bin(Bin::Add, x, y, _) = self.insts[add as usize].op else {
                        continue;
                    };
                    let shift = if off == x {
                        y
                    } else if off == y {
                        x
                    } else {
                        continue;
                    };
                    if !matches!(shift, V::Inst(_)) || self.unsigned_max(shift, 32, 6) > limit {
                        continue;
                    }
                    let counts = uses.get_or_insert_with(|| self.instruction_uses_b());
                    if counts[add as usize] != 1 || counts[maximum as usize] != 1 {
                        continue;
                    }
                    let Op::Call(f, arguments) = &self.insts[identifier as usize].op else {
                        unreachable!()
                    };
                    let bound = if arguments[1] == V::Inst(maximum) {
                        arguments[2]
                    } else {
                        arguments[1]
                    };
                    let clamp = Op::Call(*f, vec![arguments[0], off, running_sum]);
                    self.insts[add as usize].op = Op::Bin(Bin::Sub, bound, shift, 0);
                    self.insts[maximum as usize].op = clamp;
                    self.insts[identifier as usize].op =
                        Op::Bin(Bin::Add, V::Inst(maximum), shift, 0);
                    modified = true;
                    break;
                }
            }
        }
        modified
    }

    // Forward overlapping scalar/short reads out of an existing vector
    // without moving or widening either address.
    fn forward_raw_lanes(&mut self) -> bool {
        let effects = self.effects();
        let mut lanes = HashMap::default();
        let mut forward = HashMap::default();
        for block in &self.blocks {
            lanes.clear();
            for (position, &identifier) in block.body.iter().enumerate() {
                if self.class(&effects, identifier) == Effect::Writes {
                    lanes.clear();
                    continue;
                }
                let Some((f, arguments, width)) = self.raw_read_args(V::Inst(identifier)) else {
                    continue;
                };
                if self.raw_srv_load(identifier).is_none()
                    || self.int_k(arguments[5]) != Some((32, 4))
                {
                    continue;
                }
                let mut terms = Vec::new();
                let mut begin = 0;
                self.split_byte_address(arguments[2], 6, &mut terms, &mut begin);
                if begin & 3 != 0 {
                    continue;
                }
                terms.sort_unstable();
                for lane in 0..width {
                    let Some(byte) = begin.checked_add(4 * lane) else {
                        break;
                    };
                    let lookup_key = (f, arguments[1], terms.clone(), byte);
                    if let Some(&(prior, component, location)) = lanes.get(&lookup_key)
                        && position - location <= 48
                    {
                        forward.insert((identifier, lane), (prior, component));
                    } else if width > 1 {
                        lanes.insert(lookup_key, (identifier, lane, position));
                    }
                }
            }
        }
        if forward.is_empty() {
            return false;
        }
        let mut modified = false;
        for block in &self.blocks {
            for &identifier in &block.body {
                if let Op::Extract(V::Inst(source), component) =
                    &mut self.insts[identifier as usize].op
                    && let Some(&(origin, lane)) = forward.get(&(*source, *component))
                {
                    *source = origin;
                    *component = lane;
                    modified = true;
                }
            }
        }
        modified
    }

    fn guard_implies(&self, lock_guard: V, holds: bool, target: V, depth: u32) -> Option<bool> {
        if lock_guard == target {
            return Some(holds);
        }
        if depth == 0 {
            return None;
        }
        if let Some(operation) = self.op_of(lock_guard) {
            match *operation {
                Op::Bin(Bin::And, left, right, _) if holds => {
                    if let Some(r) = self.guard_implies(left, true, target, depth - 1) {
                        return Some(r);
                    }
                    if let Some(r) = self.guard_implies(right, true, target, depth - 1) {
                        return Some(r);
                    }
                }
                Op::Bin(Bin::Or, left, right, _) if !holds => {
                    if let Some(r) = self.guard_implies(left, false, target, depth - 1) {
                        return Some(r);
                    }
                    if let Some(r) = self.guard_implies(right, false, target, depth - 1) {
                        return Some(r);
                    }
                }
                Op::Bin(Bin::Xor, left, right, _) => {
                    let nested = match (self.int_k(left), self.int_k(right)) {
                        (None, Some((1, 1))) => Some(left),
                        (Some((1, 1)), None) => Some(right),
                        _ => None,
                    };
                    if let Some(x) = nested
                        && let Some(r) = self.guard_implies(x, !holds, target, depth - 1)
                    {
                        return Some(r);
                    }
                }
                Op::Select(c, t, f) if self.int_bits(self.type_of(lock_guard)) == Some(1) => {
                    let kt = self.int_k(t).map(|item| item.1);
                    let kf = self.int_k(f).map(|item| item.1);
                    if holds {
                        if kt == Some(0) {
                            if let Some(r) = self.guard_implies(c, false, target, depth - 1) {
                                return Some(r);
                            }
                            if let Some(r) = self.guard_implies(f, true, target, depth - 1) {
                                return Some(r);
                            }
                        } else if kf == Some(0) {
                            if let Some(r) = self.guard_implies(c, true, target, depth - 1) {
                                return Some(r);
                            }
                            if let Some(r) = self.guard_implies(t, true, target, depth - 1) {
                                return Some(r);
                            }
                        }
                    } else if kt == Some(1) {
                        if let Some(r) = self.guard_implies(c, false, target, depth - 1) {
                            return Some(r);
                        }
                        if let Some(r) = self.guard_implies(f, false, target, depth - 1) {
                            return Some(r);
                        }
                    } else if kf == Some(1) {
                        if let Some(r) = self.guard_implies(c, true, target, depth - 1) {
                            return Some(r);
                        }
                        if let Some(r) = self.guard_implies(t, false, target, depth - 1) {
                            return Some(r);
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(nt) = self.bool_not(target) {
            return self
                .guard_implies(lock_guard, holds, nt, depth - 1)
                .map(|item| !item);
        }
        None
    }

    // A single incoming branch edge fixes its predicate for every
    // participating lane. A vote on that predicate therefore has the
    // same answer. Never propagate votes through joins or pixel discards.
    fn fold_exec_masks(&mut self) -> bool {
        let tree = self.dominator_tree();
        let mut replacement = vec![None; self.insts.len()];
        let mut modified = false;
        let uses = self.instruction_uses_b();
        let yes_value = self.bool(true);
        let no_value = self.bool(false);
        for &item in &tree.order {
            let mut votes = HashMap::default();
            let mut edge = None;
            let mut vote_edge = None;
            if let &[parent] = tree.preds[item].as_slice()
                && let Some(Term::CondBr(condition, yes, no)) = self.blocks[parent].term
                && yes != no
            {
                let value = self.bool(item == yes);
                votes.insert(condition, value);
                edge = Some((condition, item == yes));
                if let Some([_, predicate]) = self.call_args(condition, "dx.op.waveAnyTrue") {
                    vote_edge = Some((*predicate, item == yes));
                    votes.insert(*predicate, value);
                }
            }
            let mut previous = None;
            for &identifier in &self.blocks[item].body {
                let v = V::Inst(identifier);
                if let Some(&[_, predicate]) = self.call_args(v, "dx.op.waveAnyTrue") {
                    let mut implied = None;
                    if !votes.contains_key(&predicate) {
                        if let Some((test, holds)) = edge {
                            implied = self.guard_implies(test, holds, predicate, 4);
                        }
                        if implied.is_none()
                            && let Some((bit_mask, any)) = vote_edge
                        {
                            implied = if any {
                                self.guard_implies(bit_mask, true, predicate, 4)
                                    .filter(|&this_item| this_item)
                            } else {
                                self.guard_implies(bit_mask, false, predicate, 4)
                            };
                        }
                    }
                    let first = *votes.entry(predicate).or_insert(match implied {
                        Some(true) => yes_value,
                        Some(false) => no_value,
                        None => v,
                    });
                    if first != v {
                        replacement[identifier as usize] = Some(first);
                        modified = true;
                    }
                }
                if let Op::Select(c, t, f) = self.insts[identifier as usize].op {
                    let mut arms = [t, f];
                    for (side, arm) in arms.iter_mut().enumerate() {
                        if Some(*arm) == previous
                            && matches!(*arm, V::Inst(i) if uses[i as usize] == 1)
                            && let Some(&Op::Select(nested, left, right)) = self.op_of(*arm)
                            && nested == c
                        {
                            *arm = [left, right][side];
                            modified = true;
                        }
                    }
                    self.insts[identifier as usize].op = Op::Select(c, arms[0], arms[1]);
                }
                previous = Some(v);
            }
        }
        if modified {
            self.rewrite_values_b(&replacement);
        }
        modified
    }

    /// Reassociates `add(other, or/add(base, k))` into `or(add(other, base), k)`
    /// when both `other` and `base` have all low bits covering `k` provably zero.
    fn reassociate_aligned_add_or(&mut self) -> bool {
        let mut any_changed = false;
        let number_blocks = self.blocks.len();
        for index in 0..number_blocks {
            if self.blocks[index].body.is_empty() {
                continue;
            }
            let old_body = mem::take(&mut self.blocks[index].body);
            let mut new_body = Vec::with_capacity(old_body.len());
            let mut existing_adds: HashMap<(V, V), V> = HashMap::default();
            for identifier in old_body {
                if let Op::Bin(Bin::Add, a, rhs, _) = self.insts[identifier as usize].op
                    && self.int_bits(self.insts[identifier as usize].ty) == Some(32)
                {
                    let mut matched = None;
                    for (another, cand) in [(a, rhs), (rhs, a)] {
                        if self.int_k(another).is_some() {
                            continue;
                        }
                        if let Some(&Op::Bin(Bin::Or | Bin::Add, x, y, _)) = self.op_of(cand) {
                            let nested = self
                                .int_k(y)
                                .filter(|&(item, this_item)| item == 32 && this_item != 0)
                                .map(|(_, k)| (x, y, k))
                                .or_else(|| {
                                    self.int_k(x)
                                        .filter(|&(item, this_item)| item == 32 && this_item != 0)
                                        .map(|(_, k)| (y, x, k))
                                });
                            if let Some((base, kv, k)) = nested
                                && self.int_k(base).is_none()
                            {
                                let m = u64::BITS - k.leading_zeros();
                                if m < 32
                                    && self.low_bits_zero_b(another, m, 6)
                                    && self.low_bits_zero_b(base, m, 6)
                                {
                                    matched = Some((another, base, kv));
                                    break;
                                }
                            }
                        }
                    }
                    if let Some((another, base, kv)) = matched {
                        let lookup_key = if another <= base {
                            (another, base)
                        } else {
                            (base, another)
                        };
                        let sum_v = if let Some(&existing) = existing_adds.get(&lookup_key) {
                            existing
                        } else {
                            let type_id = self.insts[identifier as usize].ty;
                            let sum_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: type_id,
                                op: Op::Bin(Bin::Add, lookup_key.0, lookup_key.1, 0),
                            });
                            new_body.push(sum_id);
                            let v = V::Inst(sum_id);
                            existing_adds.insert(lookup_key, v);
                            v
                        };
                        self.insts[identifier as usize].op = Op::Bin(Bin::Or, sum_v, kv, 0);
                        any_changed = true;
                        new_body.push(identifier);
                        continue;
                    }
                    let lookup_key = if a <= rhs { (a, rhs) } else { (rhs, a) };
                    existing_adds
                        .entry(lookup_key)
                        .or_insert(V::Inst(identifier));
                }
                new_body.push(identifier);
            }
            self.blocks[index].body = new_body;
        }
        any_changed
    }

    fn simplify_nextgen_idioms(&mut self) -> bool {
        let reached = self.reached();
        let fast_fp = self.fast_fp_flags == FAST;
        let protected = if fast_fp {
            self.strict_fp_insts()
        } else {
            Vec::new()
        };

        let mut replacement: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut any = false;
        let mut mutated = false;
        for index in 0..self.blocks.len() {
            if !reached[index] {
                continue;
            }
            for position in 0..self.blocks[index].body.len() {
                let identifier = self.blocks[index].body[position];
                let operation = self.insts[identifier as usize].op.clone();
                match operation {
                    Op::Select(_, a, b_v) if a == b_v => {
                        replacement[identifier as usize] = Some(a);
                        any = true;
                    }
                    Op::Cmp(pred::NE, x, y) => {
                        let sel = if self.int_k(y).is_some_and(|(_, k)| k == 0) {
                            Some(x)
                        } else if self.int_k(x).is_some_and(|(_, k)| k == 0) {
                            Some(y)
                        } else {
                            None
                        };
                        if let Some(this_sel) = sel
                            && let Some(&Op::Select(c, t, f)) = self.op_of(this_sel)
                            && self.int_k(t).is_some_and(|(_, k)| k != 0)
                            && self.int_k(f).is_some_and(|(_, k)| k == 0)
                        {
                            replacement[identifier as usize] = Some(c);
                            any = true;
                        }
                    }
                    Op::Cmp(pred::EQ, x, y) => {
                        let sel = if self.int_k(y).is_some_and(|(_, k)| k == 0) {
                            Some(x)
                        } else if self.int_k(x).is_some_and(|(_, k)| k == 0) {
                            Some(y)
                        } else {
                            None
                        };
                        if let Some(this_sel) = sel
                            && let Some(&Op::Select(c, t, f)) = self.op_of(this_sel)
                            && self.int_k(t).is_some_and(|(_, k)| k == 0)
                            && self.int_k(f).is_some_and(|(_, k)| k != 0)
                        {
                            replacement[identifier as usize] = Some(c);
                            any = true;
                        }
                    }
                    Op::Call(f, arguments) => {
                        let name = self.func_name(f);
                        let code = arguments
                            .first()
                            .and_then(|&argument| self.int_k(argument))
                            .map(|(_, k)| k);
                        match (name, code, arguments.as_slice()) {
                            ("dx.op.unary.f32", Some(7), [_, nested]) => {
                                if self.unary_arg(*nested, "dx.op.unary.f32", 7).is_some() {
                                    replacement[identifier as usize] = Some(*nested);
                                    any = true;
                                }
                            }
                            ("dx.op.unary.f32", Some(6), [_, nested]) => {
                                if self.unary_arg(*nested, "dx.op.unary.f32", 6).is_some()
                                    || self.unary_arg(*nested, "dx.op.unary.f32", 7).is_some()
                                {
                                    replacement[identifier as usize] = Some(*nested);
                                    any = true;
                                }
                            }
                            ("dx.op.binary.f32", Some(35 | 36), [_, a, b_v]) if a == b_v => {
                                replacement[identifier as usize] = Some(*a);
                                any = true;
                            }
                            ("dx.op.binary.i32", Some(operation_k @ (39 | 40)), [_, a, b_v]) => {
                                let pair = if let Some((32, c2)) = self.int_k(*b_v) {
                                    Some((*a, c2 as u32))
                                } else if let Some((32, c2)) = self.int_k(*a) {
                                    Some((*b_v, c2 as u32))
                                } else {
                                    None
                                };
                                if let Some((nested, c2)) = pair
                                    && let Some((ia, ib)) = self.op_of(nested).and_then(|value| {
                                        self.binary_i32_operands(value, operation_k as i64)
                                    })
                                {
                                    let inner_pair = if let Some((32, c1)) = self.int_k(ib) {
                                        Some((ia, c1 as u32))
                                    } else if let Some((32, c1)) = self.int_k(ia) {
                                        Some((ib, c1 as u32))
                                    } else {
                                        None
                                    };
                                    if let Some((x, c1)) = inner_pair {
                                        let combined = if operation_k == 40 {
                                            c1.min(c2)
                                        } else {
                                            c1.max(c2)
                                        };
                                        if combined == c1 {
                                            replacement[identifier as usize] = Some(nested);
                                            any = true;
                                        } else {
                                            let c_value = self.i32(combined);
                                            if let Op::Call(_, ref mut cargs) =
                                                self.insts[identifier as usize].op
                                            {
                                                cargs[1] = x;
                                                cargs[2] = c_value;
                                                mutated = true;
                                            }
                                        }
                                    }
                                }
                            }
                            ("dx.op.tertiary.f32", Some(46), [_, a, b_v, c])
                                if fast_fp && !protected[identifier as usize] =>
                            {
                                let a_zero = self.float_k(*a).map(f32::to_bits) == Some(0);
                                let b_zero = self.float_k(*b_v).map(f32::to_bits) == Some(0);
                                if (a_zero && self.bounded(*b_v, 6).is_some())
                                    || (b_zero && self.bounded(*a, 6).is_some())
                                {
                                    replacement[identifier as usize] = Some(*c);
                                    any = true;
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
        if any {
            for block in &mut self.blocks {
                block
                    .body
                    .retain(|&this_body| replacement[this_body as usize].is_none());
            }
            self.rewrite_values_b(&replacement);
        }
        any || mutated
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit;
    use std::mem;

    fn shader_with_calls_dropped_by_dead_code_elimination()
    -> (crate::emit::shader::Shader, [u32; 2]) {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(false);
        let record = s.entry;
        let header = s.m.new_block();
        let exit = s.m.new_block();
        let zero = s.m.i32(0);
        let single = s.m.i32(1);
        let finish = s.m.i32(4);
        let fone = s.m.f32(1.0f32.to_bits());
        let V::Inst(bit_pattern) = s.op(
            record,
            "unaryBits.i32",
            Attr::ReadNone,
            s.t.i32,
            31,
            &[single],
        ) else {
            unreachable!()
        };
        let V::Inst(sqrt) = s.op(record, "unary.f32", Attr::ReadNone, s.t.f32, 24, &[fone]) else {
            unreachable!()
        };
        s.m.terminate(record, Term::Br(header));
        let iv = s.m.phi(header, s.t.i32);
        let following = s.m.bin(header, Bin::Add, iv, single);
        s.m.set_phi(iv, vec![(zero, record), (following, header)]);
        let more = s.m.cmp(header, pred::IULT, following, finish);
        s.m.terminate(header, Term::CondBr(more, header, exit));
        s.m.terminate(exit, Term::Ret);
        s.m.drop_dead();
        for dead in [bit_pattern, sqrt] {
            assert!(!s.m.placed()[dead as usize]);
            assert!(
                matches!(s.m.insts[dead as usize].op, Op::Call(f, _) if f as usize >= s.m.funcs.len())
            );
        }
        (s, [bit_pattern, sqrt])
    }

    #[test]
    fn wave_uniform_set_skips_calls_dropped_by_dead_code_elimination() {
        let (s, dead) = shader_with_calls_dropped_by_dead_code_elimination();
        let uni = s.m.wave_uniform_set();
        assert_eq!(uni.len(), s.m.insts.len());
        for identifier in dead {
            assert!(!uni[identifier as usize]);
        }
        let positioned = s.m.placed();
        assert!(positioned.iter().zip(&uni).any(|(&p, &u)| p && u));
    }

    #[test]
    fn cap_rt_temporal_resolve_counts_only_lerps_still_in_a_block() {
        use crate::emit::shader::Shader;
        let build = || {
            let mut this_shader = Shader::new(false);
            let b0 = this_shader.entry;
            let x = this_shader.m.f32(1.5f32.to_bits());
            let quarter = this_shader.m.f32(0.25f32.to_bits());
            let hist = this_shader.m.f32(3.0f32.to_bits());
            let curr = this_shader.m.f32(2.0f32.to_bits());
            let weight = this_shader.op(
                b0,
                "binary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                35,
                &[x, quarter],
            );
            let difference = this_shader.m.bin(b0, Bin::Sub, hist, curr);
            let lerp = this_shader.op(
                b0,
                "tertiary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                46,
                &[difference, weight, curr],
            );
            let V::Inst(user) = this_shader.m.bin(b0, Bin::Add, lerp, x) else {
                unreachable!()
            };
            this_shader.m.terminate(b0, Term::Ret);
            let V::Inst(lerp) = lerp else { unreachable!() };
            (this_shader, lerp, user, curr, x)
        };
        let reads_current = |s: &crate::emit::shader::Shader, user: u32, curr: V, x: V| matches!(s.m.insts[user as usize].op, Op::Bin(Bin::Add, a, b, _) if a == curr && b == x);
        let (mut placed_only, _, user, curr, x) = build();
        assert_eq!(placed_only.m.cap_rt_temporal_resolve(0.0), 1);
        assert!(reads_current(&placed_only, user, curr, x));
        let (mut with_unplaced, lerp, user, curr, x) = build();
        let duplicate = with_unplaced.m.insts[lerp as usize].clone();
        with_unplaced.m.insts.push(duplicate);
        assert_eq!(with_unplaced.m.cap_rt_temporal_resolve(0.0), 1);
        assert!(reads_current(&with_unplaced, user, curr, x));
    }

    #[test]
    fn cap_rt_temporal_resolve_follows_a_weight_selected_against_a_fixed_one() {
        use crate::emit::shader::Shader;
        let build = |fixed: f32| {
            let mut this_shader = Shader::new(false);
            let b0 = this_shader.entry;
            let x = this_shader.m.f32(1.5f32.to_bits());
            let quarter = this_shader.m.f32(0.25f32.to_bits());
            let hist = this_shader.m.f32(3.0f32.to_bits());
            let curr = this_shader.m.f32(2.0f32.to_bits());
            let another = this_shader.m.f32(fixed.to_bits());
            let weight = this_shader.op(
                b0,
                "binary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                35,
                &[x, quarter],
            );
            let condition = this_shader.m.cmp(b0, pred::OEQ, x, quarter);
            let picked = this_shader.m.select(b0, condition, weight, another);
            let difference = this_shader.m.bin(b0, Bin::Sub, hist, curr);
            let lerp = this_shader.op(
                b0,
                "tertiary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                46,
                &[difference, picked, curr],
            );
            let V::Inst(user) = this_shader.m.bin(b0, Bin::Add, lerp, x) else {
                unreachable!()
            };
            this_shader.m.terminate(b0, Term::Ret);
            let V::Inst(lerp) = lerp else { unreachable!() };
            (this_shader, lerp, user, picked, curr)
        };
        let (mut raw, _, user, _, curr) = build(0.98);
        assert_eq!(raw.m.cap_rt_temporal_resolve(0.0), 1);
        assert!(matches!(raw.m.insts[user as usize].op, Op::Bin(Bin::Add, a, _, _) if a == curr));
        let (mut capped, lerp, _, picked, _) = build(0.98);
        assert_eq!(capped.m.cap_rt_temporal_resolve(0.5), 1);
        let Op::Call(_, arguments) = &capped.m.insts[lerp as usize].op else {
            unreachable!()
        };
        let V::Inst(clamp) = arguments[2] else {
            panic!("the weight is not clamped: {:?}", arguments[2])
        };
        let Op::Call(_, clamp_arguments) = &capped.m.insts[clamp as usize].op else {
            unreachable!()
        };
        assert_eq!(clamp_arguments[1], picked);
        for outside in [1.5, -0.5] {
            let (mut retained, ..) = build(outside);
            assert_eq!(retained.m.cap_rt_temporal_resolve(0.0), 0, "{outside}");
        }
    }

    /// `main` with one block and a function of each kind of effect.
    struct Kit {
        m: Module,
        b: usize,
        pure: V,
        reads: V,
        writes: V,
    }

    fn kit() -> Kit {
        let mut module = Module::default();
        let i32t = module.int(32);
        let void = module.void();
        let fty = module.func_ty(i32t, vec![i32t, i32t]);
        module.ptr(fty);
        let pure = module.function("dx.op.pure.i32", fty, Some(Attr::ReadNone), false);
        let reads = module.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = module.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = module.func_ty(void, vec![]);
        module.ptr(main_ty);
        module.function("main", main_ty, None, true);
        let block = module.new_block();
        Kit {
            m: module,
            b: block,
            pure,
            reads,
            writes,
        }
    }

    fn body(module: &Module, number: usize) -> usize {
        module.blocks[number].body.len()
    }

    #[test]
    fn unread_results_without_effect_are_dropped() {
        let Kit {
            mut m,
            b,
            pure,
            reads,
            writes,
        } = kit();
        let (single, two) = (m.i32(1), m.i32(2));
        let consumed = m.call(b, reads, vec![single, two]);
        let dead = m.call(b, reads, vec![two, single]);
        let chain = m.bin(b, Bin::Add, dead, single);
        let _unread = m.call(b, pure, vec![chain, two]);
        // A store's result is unread and stays, with what it reads.
        let retained = m.bin(b, Bin::Add, consumed, two);
        m.call(b, writes, vec![retained, single]);
        m.terminate(b, Term::Ret);
        m.optimise(DEAD);
        assert_eq!(body(&m, b), 3, "the load, the add and the store");
        m.write();
    }

    #[test]
    fn branch_conditions_and_phi_cycles() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let (zero, single) = (m.i32(0), m.i32(1));
        let (head, exit) = (m.new_block(), m.new_block());
        m.terminate(b, Term::Br(head));
        // A counter that decides the branch, and a register that only
        // feeds itself round the loop.
        let total = m.phi(head, i32t);
        let idle = m.phi(head, i32t);
        let following = m.bin(head, Bin::Add, total, single);
        let idle_next = m.call(head, reads, vec![idle, single]);
        let more = m.cmp(head, pred::IULT, following, single);
        m.terminate(head, Term::CondBr(more, head, exit));
        m.set_phi(total, vec![(zero, b), (following, head)]);
        m.set_phi(idle, vec![(zero, b), (idle_next, head)]);
        m.call(exit, writes, vec![zero, single]);
        m.terminate(exit, Term::Ret);
        m.optimise(DEAD);
        assert_eq!(m.blocks[head].phis.len(), 1, "the counter");
        assert_eq!(body(&m, head), 2, "the step and the test");
        assert_eq!(body(&m, exit), 1);
        m.write();
    }

    #[test]
    fn half_joins_drop_only_masks_with_fully_converted_uses() {
        let Kit {
            mut m, b: second, ..
        } = kit();
        m.half();
        let i16t = m.int(16);
        let (c, first, z, bit_mask) = (m.bool(true), m.i32(0x3c00), m.i32(0), m.i32(0xffff));
        let join = m.select(second, c, first, z);
        let another = m.select(second, c, z, first);
        let blocked = m.bin(second, Bin::And, another, bit_mask);
        m.bin(second, Bin::Add, blocked, first);
        m.cast(second, Cast::Trunc, blocked, i16t);
        let mut casts = Vec::new();
        for (x, y) in [(join, bit_mask), (bit_mask, join)] {
            let masked = m.bin(second, Bin::And, x, y);
            for _ in 0..2 {
                casts.push(m.cast(second, Cast::Trunc, masked, i16t));
            }
        }
        m.terminate(second, Term::Ret);
        assert!(m.retype_half_joins());
        assert_eq!(m.verify(), Ok(()));
        for v in casts {
            let V::Inst(i) = v else { unreachable!() };
            assert!(matches!(m.insts[i as usize].op, Op::Cast(Cast::Bitcast, v) if v == join));
        }
        let masks: Vec<_> = m.blocks[second]
            .body
            .iter()
            .filter_map(|&i| {
                matches!(m.insts[i as usize].op, Op::Bin(Bin::And, ..)).then_some(V::Inst(i))
            })
            .collect();
        assert_eq!(masks, [blocked]);
    }

    #[test]
    fn wave_operations_have_no_effect_of_their_own() {
        let mut kit_result = kit();
        let i32t = kit_result.m.int(32);
        let fty = kit_result.m.func_ty(i32t, vec![i32t, i32t]);
        let first = kit_result.m.function(
            "dx.op.waveReadLaneFirst.i32",
            fty,
            Some(Attr::NoUnwind),
            false,
        );
        let barrier = kit_result
            .m
            .function("dx.op.barrier", fty, Some(Attr::NoDuplicate), false);
        let single = kit_result.m.i32(1);
        kit_result.m.call(kit_result.b, first, vec![single, single]);
        kit_result
            .m
            .call(kit_result.b, barrier, vec![single, single]);
        kit_result.m.terminate(kit_result.b, Term::Ret);
        kit_result.m.optimise(DEAD);
        assert_eq!(body(&kit_result.m, kit_result.b), 1, "the barrier");
        // The declarations nothing calls any more are gone, and the call
        // that stayed names its function by the new number.
        let names: Vec<&str> = kit_result
            .m
            .funcs
            .iter()
            .map(|func| func.name.as_str())
            .collect();
        assert_eq!(names, ["main", "dx.op.barrier"]);
        let Op::Call(f, _) =
            kit_result.m.insts[kit_result.m.blocks[kit_result.b].body[0] as usize].op
        else {
            panic!("a call");
        };
        assert_eq!(kit_result.m.funcs[f as usize].name, "dx.op.barrier");
        kit_result.m.write();
    }

    /// The operands of each store left in block `b`.
    fn stores(module: &Module, number: usize) -> Vec<Vec<V>> {
        module.blocks[number]
            .body
            .iter()
            .filter_map(|&this_body| match &module.insts[this_body as usize].op {
                Op::Call(g, arguments) if module.funcs[*g as usize].name.contains("Store") => {
                    Some(arguments.clone())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn constants_and_identities_fold() {
        let Kit {
            mut m,
            b: second,
            reads,
            writes,
            ..
        } = kit();
        let (i32t, f32t) = (m.int(32), m.float());
        let (zero, single, everything) = (m.i32(0), m.i32(1), m.i32(u32::MAX));
        let x = m.call(second, reads, vec![single, single]);
        // x + 0, -1 & x, x >> 0, x * 1, x | x: all x.
        let bin_result = m.bin(second, Bin::Add, x, zero);
        let bin_result = m.bin(second, Bin::And, everything, bin_result);
        let bin_result = m.bin(second, Bin::LShr, bin_result, zero);
        let bin_result = m.bin(second, Bin::Mul, bin_result, single);
        let bin_result = m.bin(second, Bin::Or, bin_result, bin_result);
        // There and back.
        let cast_result = m.cast(second, Cast::Bitcast, bin_result, f32t);
        let result = m.cast(second, Cast::Bitcast, cast_result, i32t);
        // Constants: (262168 >> 16) & 127 = 4, 7 & 31 = 7, -8 >>s 1 = -4.
        let i32_result = m.i32(262168);
        let sixteen = m.i32(16);
        let outcome = m.bin(second, Bin::LShr, i32_result, sixteen);
        let k127 = m.i32(127);
        let outcome = m.bin(second, Bin::And, outcome, k127);
        let minus8 = m.i32(-8i32 as u32);
        let s = m.bin(second, Bin::AShr, minus8, single);
        // A shift by the width is left alone.
        let k32 = m.i32(32);
        let wide = m.bin(second, Bin::Shl, single, k32);
        // A select between a value and itself, and on a constant.
        let cmp_result = m.cmp(second, pred::IULT, zero, single);
        let sel = m.select(second, cmp_result, result, wide);
        let same = m.select(second, cmp_result, sel, sel);
        m.call(second, writes, vec![same, outcome]);
        m.call(second, writes, vec![s, wide]);
        m.terminate(second, Term::Ret);
        m.optimise(FOLD | DEAD);
        assert_eq!(
            body(&m, second),
            4,
            "the read, the wide shift and two stores"
        );
        let four = m.i32(4);
        let minus4 = m.i32(-4i32 as u32);
        let stores = stores(&m, second);
        assert_eq!(stores, [vec![x, four], vec![minus4, wide]]);
        m.write();
    }

    #[test]
    fn float_arithmetic_is_not_folded() {
        let Kit {
            mut m, b: second, ..
        } = kit();
        let f32t = m.float();
        let fty = m.func_ty(f32t, vec![f32t, f32t]);
        let input = m.function("dx.op.loadInput.f32", fty, Some(Attr::ReadNone), false);
        let void = m.void();
        let sink_ty = m.func_ty(void, vec![f32t, f32t]);
        let writes = m.function(
            "dx.op.bufferStore.f32",
            sink_ty,
            Some(Attr::NoUnwind),
            false,
        );
        let (zero, single, two) = (m.f32(0), m.f32(1.0f32.to_bits()), m.f32(2.0f32.to_bits()));
        let x = m.call(second, input, vec![zero, zero]);
        let y = m.call(second, input, vec![single, single]);
        let bin_result = m.bin(second, Bin::Add, x, zero);
        let result = m.bin(second, Bin::Mul, bin_result, single);
        // The same sum the other way round is another instruction.
        let xy = m.bin(second, Bin::Add, x, y);
        let yx = m.bin(second, Bin::Add, y, x);
        // Constants compare here: 1 < 2, and nothing equals a NaN.
        let nan = m.f32(f32::NAN.to_bits());
        let lt = m.cmp(second, pred::OLT, single, two);
        let eq = m.cmp(second, pred::OEQ, nan, nan);
        let une = m.cmp(second, pred::UNE, nan, single);
        let sel = m.select(second, lt, xy, yx);
        let sel = m.select(second, eq, result, sel);
        let sel = m.select(second, une, sel, result);
        m.call(second, writes, vec![sel, result]);
        m.terminate(second, Term::Ret);
        m.optimise(ALL);
        // Two inputs, x + 0.0, * 1.0, x + y and the store: y + x and the
        // selects are gone.
        assert_eq!(body(&m, second), 6);
        assert_eq!(stores(&m, second), [[xy, result]]);
        m.write();
    }

    /// entry: `c = x < y`, branch to `then` or `other`, which join.
    struct Diamond {
        k: Kit,
        x: V,
        y: V,
        c: V,
        then: usize,
        other: usize,
        join: usize,
    }

    fn diamond() -> Diamond {
        let mut kit_result = kit();
        let (single, two) = (kit_result.m.i32(1), kit_result.m.i32(2));
        let x = kit_result
            .m
            .call(kit_result.b, kit_result.reads, vec![single, single]);
        let y = kit_result
            .m
            .call(kit_result.b, kit_result.reads, vec![two, two]);
        let cmp_result = kit_result.m.cmp(kit_result.b, pred::IULT, x, y);
        let (then, another, join) = (
            kit_result.m.new_block(),
            kit_result.m.new_block(),
            kit_result.m.new_block(),
        );
        kit_result
            .m
            .terminate(kit_result.b, Term::CondBr(cmp_result, then, another));
        kit_result.m.terminate(then, Term::Br(join));
        kit_result.m.terminate(another, Term::Br(join));
        kit_result.m.terminate(join, Term::Ret);
        Diamond {
            k: kit_result,
            x,
            y,
            c: cmp_result,
            then,
            other: another,
            join,
        }
    }

    #[test]
    fn a_value_is_reused_below_its_block_and_not_beside_it() {
        let Diamond {
            k:
                Kit {
                    mut m,
                    b,
                    pure,
                    writes,
                    ..
                },
            x,
            y,
            then,
            other: another,
            join,
            ..
        } = diamond();
        // The entry's value again in a branch; a branch's value again in
        // the other branch and in the join (neither is on every path).
        let top = m.call(b, pure, vec![x, y]);
        m.call(b, writes, vec![top, top]);
        let again = m.call(then, pure, vec![x, y]);
        let side = m.bin(then, Bin::Add, y, x);
        m.call(then, writes, vec![again, side]);
        let beside = m.bin(another, Bin::Add, x, y);
        m.call(another, writes, vec![beside, beside]);
        let later = m.bin(join, Bin::Add, x, y);
        m.call(join, writes, vec![later, later]);
        m.optimise(REUSE);
        assert_eq!(stores(&m, then), [[top, side]]);
        assert_eq!(body(&m, then), 2);
        assert_eq!(body(&m, another), 2);
        assert_eq!(body(&m, join), 2);
        m.write();
    }

    #[test]
    fn a_branch_taken_says_what_its_condition_is() {
        let Diamond {
            k:
                Kit {
                    mut m,
                    b: second,
                    reads,
                    writes,
                    ..
                },
            x,
            y,
            c,
            then,
            other: another,
            join,
        } = diamond();
        let three = m.i32(3);
        let d = m.call(second, reads, vec![three, three]);
        let d = m.cmp(second, pred::NE, d, three);
        let both = m.bin(second, Bin::And, c, d);
        // Behind the branch: the condition again (a guard), its opposite
        // comparison, and a guarded write.
        let lock_guard = m.bin(then, Bin::And, c, d);
        let previous = m.select(then, lock_guard, x, y);
        let not = m.cmp(then, pred::IUGE, x, y);
        let updated = m.select(then, not, y, previous);
        m.call(then, writes, vec![updated, updated]);
        let retained = m.select(another, c, x, y);
        m.call(another, writes, vec![retained, retained]);
        // After the join nothing is known.
        let open = m.select(join, c, x, y);
        m.call(join, writes, vec![open, open]);
        m.optimise(FOLD | FACTS);
        // then: select(d, x, y) and the store; other: y is stored.
        assert_eq!(body(&m, then), 2);
        let V::Inst(sel) = stores(&m, then)[0][0] else {
            panic!()
        };
        assert!(matches!(m.insts[sel as usize].op, Op::Select(g, a, z) if (g, a, z) == (d, x, y)));
        assert_eq!(stores(&m, another), [[y, y]]);
        assert_eq!(body(&m, join), 2);
        let _ = both;
        m.write();

        // Both terms of an `and` that held hold behind it.
        let Diamond {
            k:
                Kit {
                    mut m,
                    b: second,
                    reads,
                    writes,
                    ..
                },
            x,
            y,
            c,
            ..
        } = diamond();
        let three = m.i32(3);
        let call_result = m.call(second, reads, vec![three, three]);
        let cmp_result = m.cmp(second, pred::NE, call_result, three);
        let both = m.bin(second, Bin::And, c, cmp_result);
        let (nested, output) = (m.new_block(), m.new_block());
        m.terminate(second, Term::CondBr(both, nested, output));
        let select_result = m.select(nested, c, x, y);
        let z = m.select(nested, cmp_result, select_result, y);
        m.call(nested, writes, vec![z, z]);
        m.terminate(nested, Term::Br(output));
        // Where the `and` did not hold either term may.
        let w = m.select(output, cmp_result, x, y);
        m.call(output, writes, vec![w, w]);
        m.terminate(output, Term::Ret);
        m.optimise(FOLD | FACTS);
        assert_eq!(stores(&m, nested), [[x, x]]);
        assert_eq!(body(&m, output), 2);
        m.write();
    }

    #[test]
    fn a_branch_on_a_constant_goes_one_way() {
        let Diamond {
            k: Kit {
                mut m, b, writes, ..
            },
            x,
            y,
            c,
            then,
            other: another,
            join,
        } = diamond();
        let i32t = m.int(32);
        // Behind the branch the same test again: its other side is never
        // run, and the join behind it has one value.
        let (deep, never, meet) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(then, Term::CondBr(c, deep, never));
        m.terminate(deep, Term::Br(meet));
        m.call(never, writes, vec![y, y]);
        m.terminate(never, Term::Br(meet));
        let phi_result = m.phi(meet, i32t);
        m.set_phi(phi_result, vec![(x, deep), (y, never)]);
        m.call(meet, writes, vec![phi_result, phi_result]);
        m.terminate(meet, Term::Br(join));
        let result = m.phi(join, i32t);
        m.set_phi(result, vec![(phi_result, meet), (y, another)]);
        m.call(join, writes, vec![result, result]);
        m.optimise(ALL);
        // `then -> deep -> meet` coalesces directly into `then` via `simplify_cfg`.
        assert!(matches!(m.blocks[then].term, Some(Term::Br(t)) if t == join));
        assert_eq!(stores(&m, then), [[x, x]]);
        assert!(m.blocks[meet].phis.is_empty());
        assert_eq!(body(&m, never), 0, "emptied: nothing reaches it");
        assert_eq!(body(&m, deep), 0, "coalesced into then");
        assert_eq!(body(&m, meet), 0, "coalesced into then");
        let Op::Phi(incoming) = &m.insts[m.blocks[join].phis[0] as usize].op else {
            panic!()
        };
        assert_eq!(incoming, &vec![(x, then), (y, another)]);
        let _ = b;
        m.write();
    }

    #[test]
    fn a_read_is_reused_within_its_block_until_a_store() {
        let Diamond {
            k:
                Kit {
                    mut m,
                    b: second,
                    reads,
                    writes,
                    ..
                },
            x,
            y,
            then,
            ..
        } = diamond();
        let i32t = m.int(32);
        // The entry reads (1, 1) for x: again in the entry it is x; in the
        // next block it is read again.
        let single = m.i32(1);
        let again = m.call(second, reads, vec![single, single]);
        m.call(second, writes, vec![again, y]);
        let after = m.call(second, reads, vec![single, single]);
        let twice = m.call(second, reads, vec![single, single]);
        let sum = m.bin(second, Bin::Add, after, twice);
        m.call(second, writes, vec![sum, sum]);
        let below = m.call(then, reads, vec![single, single]);
        m.call(then, writes, vec![below, below]);
        // A constant buffer cannot change: one load for the function.
        let cfty = m.func_ty(i32t, vec![i32t, i32t]);
        let cb = m.function(
            "dx.op.cbufferLoadLegacy.i32",
            cfty,
            Some(Attr::ReadOnly),
            false,
        );
        let top = m.call(second, cb, vec![single, single]);
        m.call(second, writes, vec![top, top]);
        let under = m.call(then, cb, vec![single, single]);
        m.call(then, writes, vec![under, under]);
        m.optimise(REUSE | LOADS);
        let stores = stores(&m, second);
        assert_eq!(stores[0], [x, y], "the second read is the first");
        let V::Inst(sum) = stores[1][0] else { panic!() };
        assert!(
            matches!(m.insts[sum as usize].op, Op::Bin(Bin::Add, a, z, _) if a == after && z == after),
            "read again after the store, once"
        );
        assert_eq!(stores[2], [top, top]);
        assert_eq!(
            super::tests::stores(&m, then),
            [vec![below, below], vec![top, top]]
        );
        m.write();
    }

    #[test]
    fn guarded_lds_zero_reuses_a_read_only_across_paths_with_no_lds_write_or_barrier() {
        for (write_lds, sync) in [(false, false), (true, false), (false, true)] {
            let Diamond {
                k: Kit {
                    mut m, b, writes, ..
                },
                x,
                y,
                other: another,
                join,
                ..
            } = diamond();
            let i32t = m.int(32);
            let array = m.array(32, i32t);
            let lds = m.global("lds", array, 3);
            let zero = m.i32(0);
            let pointer = m.element(b, lds, zero);
            m.guarded_lds_zero = true;
            let first = m.load(b, pointer);
            m.call(another, writes, vec![x, y]);
            if write_lds {
                m.store(another, pointer, x);
            }
            if sync {
                let void = m.void();
                let type_id = m.func_ty(void, vec![i32t, i32t]);
                let barrier = m.function("dx.op.barrier", type_id, Some(Attr::NoDuplicate), false);
                let (operation, chosen_mode) = (m.i32(80), m.i32(9));
                m.call(another, barrier, vec![operation, chosen_mode]);
            }
            let second = m.load(join, pointer);
            m.call(join, writes, vec![first, second]);
            m.optimise(DOM_LOADS);
            let expected = if write_lds || sync { second } else { first };
            assert_eq!(stores(&m, join), [vec![first, expected]]);
        }
    }

    #[test]
    fn raw_srv_reuse_requires_dominance_and_an_unbroken_memory_region() {
        for (uav, write, back_edge, different_offset, same) in [
            (false, false, false, false, true),
            (false, true, false, false, false),
            (false, false, true, false, false),
            (true, false, false, false, false),
            (false, false, false, true, false),
        ] {
            let Diamond {
                k: Kit {
                    mut m, b, writes, ..
                },
                then,
                other: another,
                join,
                x,
                y,
                c,
            } = diamond();
            let i32t = m.int(32);
            let props = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let type_id = m.func_ty(i32t, vec![i32t, i32t, props]);
            let annotate = m.function("dx.op.annotateHandle", type_id, Some(Attr::ReadNone), false);
            let type_id = m.func_ty(i32t, vec![i32t, i32t, i32t]);
            let load = m.function(
                "dx.op.rawBufferLoad.i32",
                type_id,
                Some(Attr::ReadOnly),
                false,
            );
            let (operation, zero) = (m.i32(216), m.i32(0));
            let category = m.i32(if uav { 0x100b } else { 11 });
            let descriptor = m.aggregate(props, &[category, zero]);
            let call_result = m.call(b, annotate, vec![operation, x, descriptor]);
            let operation = m.i32(139);
            let first = m.call(b, load, vec![operation, call_result, x]);
            if write {
                m.call(another, writes, vec![x, y]);
            }
            if back_edge {
                let tail = m.new_block();
                m.terminate(join, Term::CondBr(c, then, tail));
                m.terminate(tail, Term::Ret);
                // The next iteration observes this store before reaching join.
                m.call(then, writes, vec![y, x]);
            }
            let second = m.call(
                join,
                load,
                vec![operation, call_result, if different_offset { y } else { x }],
            );
            m.call(join, writes, vec![first, second]);
            m.optimise(DOM_LOADS);
            assert_eq!(
                stores(&m, join),
                [vec![first, if same { first } else { second }]]
            );
        }
    }

    #[test]
    fn host_table_raw_srv_reads_are_reused_across_writes_and_back_edges() {
        for (slot, space, category, expected_pure) in [
            (u32::from(SLOT_STRIDES), ROOT_CBV_SPACE, 0i8, true),
            (u32::from(SLOT_SHIFTS), ROOT_CBV_SPACE, 0i8, true),
            (u32::from(SLOT_TABLES), ROOT_CBV_SPACE, 0i8, true),
            (u32::from(SLOT_MEMORY), ROOT_CBV_SPACE, 0i8, true),
            // SLOT_FAULTS shares slot 253 with SLOT_SHIFTS, but is a UAV (kind 2), not an SRV.
            (u32::from(SLOT_SHIFTS), ROOT_CBV_SPACE, 2i8, false),
            (u32::from(SLOT_STRIDES), 0, 0i8, false),
            (10, ROOT_CBV_SPACE, 0i8, false),
        ] {
            let Diamond {
                k: Kit {
                    mut m, b, writes, ..
                },
                then,
                join,
                x,
                y,
                c,
                ..
            } = diamond();
            let i8t = m.int(8);
            let i1t = m.int(1);
            let i32t = m.int(32);
            let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
            let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let create_ty = m.func_ty(i32t, vec![i32t, bind_ty, i32t, i1t]);
            let create = m.function(
                "dx.op.createHandleFromBinding",
                create_ty,
                Some(Attr::ReadNone),
                false,
            );
            let ann_ty = m.func_ty(i32t, vec![i32t, i32t, props_ty]);
            let annotate = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
            let load_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
            let load = m.function(
                "dx.op.rawBufferLoad.i32",
                load_ty,
                Some(Attr::ReadOnly),
                false,
            );

            let slot_c = m.i32(slot);
            let space_c = m.i32(space);
            let srv_kind = m.i8(category as u8);
            let bind = m.aggregate(bind_ty, &[slot_c, slot_c, space_c, srv_kind]);
            let zero = m.i32(0);
            let eleven = m.i32(11);
            let props = m.aggregate(props_ty, &[eleven, zero]);
            let operation_create = m.i32(217);
            let operation_ann = m.i32(216);
            let operation_load = m.i32(139);
            let non_unif = m.bool(false);

            let raw_h = m.call(b, create, vec![operation_create, bind, slot_c, non_unif]);
            let call_result = m.call(b, annotate, vec![operation_ann, raw_h, props]);
            let first = m.call(b, load, vec![operation_load, call_result, x]);
            let tail = m.new_block();
            m.terminate(join, Term::CondBr(c, then, tail));
            m.terminate(tail, Term::Ret);
            m.call(then, writes, vec![y, x]);
            let second = m.call(join, load, vec![operation_load, call_result, x]);
            m.call(join, writes, vec![first, second]);
            m.optimise(REUSE);
            assert_eq!(
                stores(&m, join),
                [vec![first, if expected_pure { first } else { second }]]
            );
        }
    }

    #[test]
    fn contiguous_scalar_raw_srv_loads_coalesce_unless_separated_by_write() {
        let Diamond {
            k: Kit {
                mut m, b, writes, ..
            },
            x,
            y,
            ..
        } = diamond();
        let i1t = m.int(1);
        let i8t = m.int(8);
        let i32t = m.int(32);
        let f32t = m.float();
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let result_ty = m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let create_ty = m.func_ty(i32t, vec![i32t, bind_ty, i32t, i1t]);
        let create = m.function(
            "dx.op.createHandleFromBinding",
            create_ty,
            Some(Attr::ReadNone),
            false,
        );
        let ann_ty = m.func_ty(i32t, vec![i32t, i32t, props_ty]);
        let annotate = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
        let load_ty = m.func_ty(result_ty, vec![i32t, i32t, i32t, i32t, i8t, i32t]);
        let load = m.function(
            "dx.op.rawBufferLoad.f32",
            load_ty,
            Some(Attr::ReadOnly),
            false,
        );

        let zero = m.i32(0);
        let srv_kind = m.i8(0);
        let bind = m.aggregate(bind_ty, &[zero, zero, zero, srv_kind]);
        let eleven = m.i32(11);
        let props = m.aggregate(props_ty, &[eleven, zero]);
        let operation_create = m.i32(217);
        let operation_ann = m.i32(216);
        let operation_load = m.i32(139);
        let undef = m.undef(i32t);
        let mask1 = m.i8(1);
        let align4 = m.i32(4);
        let non_unif = m.bool(false);
        let raw_h = m.call(b, create, vec![operation_create, bind, zero, non_unif]);
        let call_result = m.call(b, annotate, vec![operation_ann, raw_h, props]);

        // Out-of-order base offsets (x + 12, x + 0, x + 8, x + 4) coalesce to one mask=15 load
        // when the base is bounded below CONSTANTS_REACH (proving no u32 wrap).
        let bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        let bin_fn = m.function("dx.op.binary.i32", bin_ty, Some(Attr::ReadNone), false);
        let operation_umin = m.i32(40);
        let reach = m.i32(crate::emit::shader::CONSTANTS_REACH as u32);
        let x_clamped = m.call(b, bin_fn, vec![operation_umin, x, reach]);
        let y_clamped = m.call(b, bin_fn, vec![operation_umin, y, reach]);
        let o12 = m.i32(12);
        let o8 = m.i32(8);
        let o4 = m.i32(4);
        let a12 = m.bin(b, Bin::Add, x_clamped, o12);
        let l12 = m.call(
            b,
            load,
            vec![operation_load, call_result, a12, undef, mask1, align4],
        );
        let l0 = m.call(
            b,
            load,
            vec![operation_load, call_result, x_clamped, undef, mask1, align4],
        );
        let a8 = m.bin(b, Bin::Add, x_clamped, o8);
        let l8 = m.call(
            b,
            load,
            vec![operation_load, call_result, a8, undef, mask1, align4],
        );
        let a4 = m.bin(b, Bin::Add, x_clamped, o4);
        let l4 = m.call(
            b,
            load,
            vec![operation_load, call_result, a4, undef, mask1, align4],
        );
        let e12 = m.extract(b, l12, 0);
        let e0 = m.extract(b, l0, 0);
        let e8 = m.extract(b, l8, 0);
        let e4 = m.extract(b, l4, 0);
        let v12 = m.cast(b, Cast::Bitcast, e12, i32t);
        let v0 = m.cast(b, Cast::Bitcast, e0, i32t);
        let v8 = m.cast(b, Cast::Bitcast, e8, i32t);
        let v4 = m.cast(b, Cast::Bitcast, e4, i32t);
        m.call(b, writes, vec![v0, v4]);
        m.call(b, writes, vec![v8, v12]);

        // Constant offsets separated by a write stay two separate loads.
        let c0 = m.i32(64);
        let c4 = m.i32(68);
        let lc0 = m.call(
            b,
            load,
            vec![operation_load, call_result, c0, undef, mask1, align4],
        );
        m.call(b, writes, vec![x, y]);
        let lc4 = m.call(
            b,
            load,
            vec![operation_load, call_result, c4, undef, mask1, align4],
        );
        let ec0 = m.extract(b, lc0, 0);
        let ec4 = m.extract(b, lc4, 0);
        let vc0 = m.cast(b, Cast::Bitcast, ec0, i32t);
        let vc4 = m.cast(b, Cast::Bitcast, ec4, i32t);
        m.call(b, writes, vec![vc0, vc4]);

        // Loads separated by a 1-dword gap (y + 16, y + 24) merge into mask=7 (lanes 0 and 2).
        let o16 = m.i32(16);
        let o24 = m.i32(24);
        let g16 = m.bin(b, Bin::Add, y_clamped, o16);
        let g24 = m.bin(b, Bin::Add, y_clamped, o24);
        let lg16 = m.call(
            b,
            load,
            vec![operation_load, call_result, g16, undef, mask1, align4],
        );
        let lg24 = m.call(
            b,
            load,
            vec![operation_load, call_result, g24, undef, mask1, align4],
        );
        let eg16 = m.extract(b, lg16, 0);
        let eg24 = m.extract(b, lg24, 0);
        let vg16 = m.cast(b, Cast::Bitcast, eg16, i32t);
        let vg24 = m.cast(b, Cast::Bitcast, eg24, i32t);
        m.call(b, writes, vec![vg16, vg24]);

        m.optimise(WIDE | DEAD | FOLD | REUSE);

        let raw_loads: Vec<_> = m.blocks[b]
            .body
            .iter()
            .filter_map(|&identifier| match &m.insts[identifier as usize].op {
                Op::Call(f, arguments)
                    if m.funcs[*f as usize].name == "dx.op.rawBufferLoad.f32" =>
                {
                    Some((arguments[2], m.int_k(arguments[4]).unwrap().1))
                }
                _ => None,
            })
            .collect();
        assert_eq!(raw_loads, vec![(x_clamped, 15), (c0, 1), (c4, 1), (g16, 7)]);
        let lanes: Vec<_> = m.blocks[b]
            .body
            .iter()
            .filter_map(|&identifier| match m.insts[identifier as usize].op {
                Op::Extract(V::Inst(_), lane) => Some(lane),
                _ => None,
            })
            .collect();
        assert_eq!(lanes, vec![3, 0, 2, 1, 0, 0, 0, 2]);
    }

    fn fptoui_uitofp_round_trip(value: impl FnOnce(&mut Module, usize, V) -> V) -> (Module, V, V) {
        let Kit {
            mut m,
            b,
            reads,
            writes,
            ..
        } = kit();
        let (i32t, f32t) = (m.int(32), m.float());
        let zero = m.i32(0);
        let loaded = m.call(b, reads, vec![zero, zero]);
        let x = value(&mut m, b, loaded);
        let cast_result = m.cast(b, Cast::UiToFp, x, f32t);
        let back = m.cast(b, Cast::FpToUi, cast_result, i32t);
        m.call(b, writes, vec![zero, back]);
        m.terminate(b, Term::Ret);
        m.optimise(FOLD | DEAD);
        let stored = m.blocks[b]
            .body
            .iter()
            .find_map(|&identifier| match &m.insts[identifier as usize].op {
                Op::Call(f, arguments) if m.funcs[*f as usize].name == "dx.op.bufferStore.i32" => {
                    Some(arguments[1])
                }
                _ => None,
            })
            .unwrap();
        (m, x, stored)
    }

    fn masked(bit_mask: u32) -> impl FnOnce(&mut Module, usize, V) -> V {
        move |m, b, loaded| {
            let i32_result = m.i32(bit_mask);
            m.bin(b, Bin::And, loaded, i32_result)
        }
    }

    #[test]
    fn fptoui_uitofp_bounded_folds_to_identity() {
        let (m, x, stored) = fptoui_uitofp_round_trip(masked(0x00FF_FFFF));
        assert_eq!(stored, x);
        assert!(!m.insts.iter().zip(0..).any(|(inst, index)| {
            matches!(inst.op, Op::Cast(Cast::UiToFp | Cast::FpToUi, _))
                && m.blocks.iter().any(|block| block.body.contains(&index))
        }));
    }

    #[test]
    fn fptoui_uitofp_unbounded_does_not_fold() {
        let (m, x, stored) = fptoui_uitofp_round_trip(masked(0x01FF_FFFF));
        assert_ne!(stored, x);
        let V::Inst(back) = stored else {
            panic!("the round trip stays an instruction")
        };
        assert!(matches!(
            m.insts[back as usize].op,
            Op::Cast(Cast::FpToUi, _)
        ));
    }

    #[test]
    fn fptoui_uitofp_of_a_group_thread_index_folds_to_identity() {
        let (_, x, stored) = fptoui_uitofp_round_trip(|m, b, _| {
            let i32t = m.int(32);
            let type_id = m.func_ty(i32t, vec![i32t, i32t]);
            let function_result = m.function(
                "dx.op.threadIdInGroup.i32",
                type_id,
                Some(Attr::ReadNone),
                false,
            );
            let (operation, x, four) = (m.i32(95), m.i32(0), m.i32(4));
            let thread_id = m.call(b, function_result, vec![operation, x]);
            m.bin(b, Bin::LShr, thread_id, four)
        });
        assert_eq!(stored, x);
    }

    #[test]
    fn a_group_thread_index_mask_outside_the_cast_round_trip_stays() {
        let (m, x, stored) = fptoui_uitofp_round_trip(|m, b, _| {
            let i32t = m.int(32);
            let type_id = m.func_ty(i32t, vec![i32t, i32t]);
            let function_result = m.function(
                "dx.op.threadIdInGroup.i32",
                type_id,
                Some(Attr::ReadNone),
                false,
            );
            let (operation, x, bit_mask) = (m.i32(95), m.i32(0), m.i32(1023));
            let thread_id = m.call(b, function_result, vec![operation, x]);
            m.bin(b, Bin::And, thread_id, bit_mask)
        });
        assert_eq!(stored, x);
        let V::Inst(and) = x else {
            panic!("the mask is an instruction")
        };
        assert!(matches!(m.insts[and as usize].op, Op::Bin(Bin::And, ..)));
        assert!(
            m.blocks.iter().any(|block| block.body.contains(&and)),
            "the mask stays live"
        );
    }

    #[test]
    fn binary_umin_and_const_heap_handle_fold() {
        let Kit {
            mut m, b, writes, ..
        } = kit();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        let bin_fn = m.function("dx.op.binary.i32", bin_ty, Some(Attr::ReadNone), false);
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
        let heap_fn = m.function(
            "dx.op.createHandleFromHeap",
            heap_ty,
            Some(Attr::ReadNone),
            false,
        );
        let operation_bin = m.i32(40); // UMin
        let c75 = m.i32(75);
        let c2047 = m.i32(2047);
        let clamped = m.call(b, bin_fn, vec![operation_bin, c75, c2047]);
        let operation_heap = m.i32(218);
        let f_false = m.bool(false);
        let f_true = m.bool(true);
        let call_result = m.call(b, heap_fn, vec![operation_heap, clamped, f_false, f_true]);
        m.call(b, writes, vec![call_result, clamped]);
        m.terminate(b, Term::Ret);
        m.optimise(FOLD | DEAD);

        let heap_arguments = m.blocks[b]
            .body
            .iter()
            .find_map(|&identifier| match &m.insts[identifier as usize].op {
                Op::Call(f, arguments)
                    if m.funcs[*f as usize].name == "dx.op.createHandleFromHeap" =>
                {
                    Some(arguments.clone())
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(m.int_k(heap_arguments[1]), Some((32, 75)));
        assert_eq!(m.int_k(heap_arguments[3]), Some((1, 0)));
    }

    #[test]
    fn loop_invariant_handles_and_host_table_reads_hoist_to_preheader() {
        let Kit {
            mut m,
            b: pre,
            writes,
            ..
        } = kit();
        let i1t = m.int(1);
        let i8t = m.int(8);
        let i32t = m.int(32);
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let create_ty = m.func_ty(i32t, vec![i32t, bind_ty, i32t, i1t]);
        let create = m.function(
            "dx.op.createHandleFromBinding",
            create_ty,
            Some(Attr::ReadNone),
            false,
        );
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
        let create_heap = m.function(
            "dx.op.createHandleFromHeap",
            heap_ty,
            Some(Attr::ReadNone),
            false,
        );
        let ann_ty = m.func_ty(i32t, vec![i32t, i32t, props_ty]);
        let annotate = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
        let load_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        let load = m.function(
            "dx.op.rawBufferLoad.i32",
            load_ty,
            Some(Attr::ReadOnly),
            false,
        );

        let slot_c = m.i32(u32::from(SLOT_MEMORY));
        let space_c = m.i32(ROOT_CBV_SPACE);
        let srv_kind = m.i8(0);
        let bind = m.aggregate(bind_ty, &[slot_c, slot_c, space_c, srv_kind]);
        let zero = m.i32(0);
        let single = m.i32(1);
        let limit = m.i32(4);
        let eleven = m.i32(11);
        let props = m.aggregate(props_ty, &[eleven, zero]);
        let operation_create = m.i32(217);
        let operation_heap = m.i32(218);
        let operation_ann = m.i32(216);
        let operation_load = m.i32(139);
        let f_false = m.bool(false);
        let f_true = m.bool(true);

        let header = m.new_block();
        let exit = m.new_block();
        let gid_ty = m.func_ty(i32t, vec![i32t]);
        let gid_fn = m.function("dx.op.groupId.i32", gid_ty, Some(Attr::ReadNone), false);
        let index = m.call(pre, gid_fn, vec![zero]);
        m.terminate(pre, Term::Br(header));

        let iv = m.phi(header, i32t);
        let raw_tbl = m.call(
            header,
            create,
            vec![operation_create, bind, slot_c, f_false],
        );
        let tbl = m.call(header, annotate, vec![operation_ann, raw_tbl, props]);
        let inv_read = m.call(header, load, vec![operation_load, tbl, index]);
        let variable_read = m.call(header, load, vec![operation_load, tbl, iv]);
        let raw_heap = m.call(
            header,
            create_heap,
            vec![operation_heap, inv_read, f_false, f_false],
        );
        let h_heap = m.call(header, annotate, vec![operation_ann, raw_heap, props]);
        m.call(header, writes, vec![h_heap, variable_read]);
        // Non-uniform heap handle with variant index must stay in the loop.
        let raw_nu = m.call(
            header,
            create_heap,
            vec![operation_heap, index, f_false, f_true],
        );
        m.call(header, writes, vec![raw_nu, variable_read]);
        let next_iv = m.bin(header, Bin::Add, iv, single);
        m.set_phi(iv, vec![(zero, pre), (next_iv, header)]);
        let condition = m.cmp(header, pred::IULT, next_iv, limit);
        m.terminate(header, Term::CondBr(condition, header, exit));
        m.terminate(exit, Term::Ret);

        m.optimise(REUSE);

        let pre_calls: Vec<&str> = m.blocks[pre]
            .body
            .iter()
            .filter_map(|&identifier| match &m.insts[identifier as usize].op {
                Op::Call(f, _) => Some(m.funcs[*f as usize].name.as_str()),
                _ => None,
            })
            .collect();
        assert!(pre_calls.contains(&"dx.op.createHandleFromBinding"));
        assert!(pre_calls.contains(&"dx.op.rawBufferLoad.i32"));
        assert!(pre_calls.contains(&"dx.op.createHandleFromHeap"));
        assert_eq!(
            pre_calls
                .iter()
                .filter(|&&pre_call| pre_call == "dx.op.annotateHandle")
                .count(),
            2
        );
        // Only the variant table read and non-uniform handle call remain in hdr.
        let header_loads = m.blocks[header]
            .body
            .iter()
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.rawBufferLoad.i32"))
            .count();
        assert_eq!(header_loads, 1);
    }

    #[test]
    fn a_join_of_one_value_and_two_equal_joins() {
        let Diamond {
            k: Kit { mut m, writes, .. },
            x,
            y,
            then,
            other: another,
            join,
            ..
        } = diamond();
        let i32t = m.int(32);
        let single = m.phi(join, i32t);
        m.set_phi(single, vec![(x, then), (x, another)]);
        let phi_result = m.phi(join, i32t);
        m.set_phi(phi_result, vec![(x, then), (y, another)]);
        let result = m.phi(join, i32t);
        m.set_phi(result, vec![(y, another), (x, then)]);
        m.call(join, writes, vec![single, phi_result]);
        let running_sum = m.bin(join, Bin::Add, phi_result, result);
        m.call(join, writes, vec![running_sum, result]);
        m.optimise(FOLD | REUSE);
        assert_eq!(
            m.blocks[join].phis,
            [match phi_result {
                V::Inst(instruction) => instruction,
                _ => unreachable!(),
            }]
        );
        let stores = stores(&m, join);
        assert_eq!(stores[0], [x, phi_result]);
        assert_eq!(stores[1][1], phi_result);
        m.write();
    }

    // ---- the passes against an interpreter, on random programs ----

    /// Runs `m` on `inputs`: the stores it makes, in order (and how it
    /// ended). Reads a value before its definition ran: a panic.
    pub(super) fn run(module: &Module, inputs: &[u32]) -> Vec<(String, Vec<u64>)> {
        let mut values: Vec<Option<u64>> = vec![None; module.insts.len()];
        let mut memory = [0u64; 16];
        let mut trace = Vec::new();
        let eval = |values: &[Option<u64>], v: V| -> u64 {
            match v {
                V::Inst(instruction) => {
                    values[instruction as usize].expect("a value defined before its use")
                }
                V::Const(c) => {
                    match (
                        &module.consts[c as usize].1,
                        module.int_bits(module.consts[c as usize].0),
                    ) {
                        (Const::Int(x), Some(bit_pattern)) => *x as u64 & mask(bit_pattern),
                        (Const::Half(bit_pattern), _) => u64::from(*bit_pattern),
                        (Const::Float(bit_pattern), _) => u64::from(*bit_pattern),
                        _ => 0,
                    }
                }
                _ => panic!("a global or function as a value"),
            }
        };
        let (mut second, mut origin) = (0usize, usize::MAX);
        for _ in 0..4000 {
            let block = &module.blocks[second];
            // Joins take their values together, before any is assigned.
            let joined: Vec<(u32, u64)> = block
                .phis
                .iter()
                .map(|&this_phis| {
                    let Op::Phi(incoming) = &module.insts[this_phis as usize].op else {
                        panic!("a join")
                    };
                    let v = incoming
                        .iter()
                        .find(|this_incoming| this_incoming.1 == origin)
                        .expect("a value for the edge taken");
                    (this_phis, eval(&values, v.0))
                })
                .collect();
            for (p, x) in joined {
                values[p as usize] = Some(x);
            }
            for &item in &block.body {
                let instruction = &module.insts[item as usize];
                let bit_pattern = module.int_bits(instruction.ty);
                let float = |x: u64| f32::from_bits(x as u32);
                let r = match &instruction.op {
                    Op::Bin(operation, x, y, _) => {
                        let (x, y) = (eval(&values, *x), eval(&values, *y));
                        match bit_pattern {
                            Some(bit_pattern) => {
                                let r = match operation {
                                    Bin::Add => x.wrapping_add(y),
                                    Bin::Sub => x.wrapping_sub(y),
                                    Bin::Mul => x.wrapping_mul(y),
                                    Bin::And => x & y,
                                    Bin::Or => x | y,
                                    Bin::Xor => x ^ y,
                                    Bin::Shl => x << y,
                                    Bin::LShr => x >> y,
                                    Bin::AShr => (signed(bit_pattern, x) >> y) as u64,
                                    _ => panic!("no divisions here"),
                                };
                                r & mask(bit_pattern)
                            }
                            None => {
                                let (x, y) = (float(x), float(y));
                                let r = match operation {
                                    Bin::Add => x + y,
                                    Bin::Sub => x - y,
                                    Bin::SDiv => x / y,
                                    _ => x * y,
                                };
                                u64::from(r.to_bits())
                            }
                        }
                    }
                    Op::Cmp(p, x, y) => {
                        let wide = module.int_bits(module.type_of(*x));
                        let (x, y) = (eval(&values, *x), eval(&values, *y));
                        let holds = match wide {
                            Some(bit_pattern) => {
                                let (sx, sy) = (signed(bit_pattern, x), signed(bit_pattern, y));
                                match *p {
                                    pred::EQ => x == y,
                                    pred::NE => x != y,
                                    pred::IUGT => x > y,
                                    pred::IUGE => x >= y,
                                    pred::IULT => x < y,
                                    pred::IULE => x <= y,
                                    pred::SGT => sx > sy,
                                    pred::SGE => sx >= sy,
                                    pred::SLT => sx < sy,
                                    _ => sx <= sy,
                                }
                            }
                            None => {
                                let (x, y) = (float(x), float(y));
                                if x.is_nan() || y.is_nan() {
                                    p & 8 != 0
                                } else {
                                    (p & 1 != 0 && x == y)
                                        || (p & 2 != 0 && x > y)
                                        || (p & 4 != 0 && x < y)
                                }
                            }
                        };
                        u64::from(holds)
                    }
                    Op::Select(c, t, f) => {
                        if eval(&values, *c) != 0 {
                            eval(&values, *t)
                        } else {
                            eval(&values, *f)
                        }
                    }
                    Op::Cast(operation, x) => {
                        let from_bits = module.int_bits(module.type_of(*x));
                        let x = eval(&values, *x);
                        match (operation, from_bits, bit_pattern) {
                            (Cast::Bitcast, _, _) => x,
                            (Cast::ZExt, _, _) => x,
                            (Cast::SExt, Some(f), Some(t)) => signed(f, x) as u64 & mask(t),
                            (Cast::Trunc, _, Some(t)) => x & mask(t),
                            (Cast::UiToFp, Some(_), None) => u64::from((x as f32).to_bits()),
                            (Cast::SiToFp, Some(f), None) => {
                                u64::from((signed(f, x) as f32).to_bits())
                            }
                            _ => panic!("a cast the generator does not make"),
                        }
                    }
                    Op::Call(f, arguments) => {
                        let first: Vec<u64> = arguments
                            .iter()
                            .map(|&argument| eval(&values, argument))
                            .collect();
                        let name = module.funcs[*f as usize].name.as_str();
                        match name {
                            "dx.op.loadInput.i32" => {
                                u64::from(inputs[(first[0] ^ first[1]) as usize % inputs.len()])
                            }
                            "dx.op.loadInput.f16" => u64::from(
                                inputs[(first[0] ^ first[1]) as usize % inputs.len()] as u16,
                            ),
                            "dx.op.unaryBits.i32" if first[0] == 31 => {
                                u64::from((first[1] as u32).count_ones())
                            }
                            "dx.op.pure.i32" => first[0].min(first[1]),
                            "dx.op.cbufferLoadLegacy.i32" => u64::from(
                                inputs[first[0] as usize % inputs.len()]
                                    .rotate_left(first[1] as u32 & 31),
                            ),
                            "dx.op.bufferLoad.i32" => memory[(first[0] ^ first[1]) as usize % 16],
                            "dx.op.waveReadLaneFirst.i32" => first[0] ^ first[1],
                            "dx.op.loadInput.f32" | "dx.op.sampleLevel.f32" => {
                                u64::from(inputs[first[1] as usize % inputs.len()])
                            }
                            "dx.op.unary.f32" | "dx.op.binary.f32" | "dx.op.tertiary.f32" => {
                                u64::from(float_op(first[0], &first[1..]).to_bits())
                            }
                            _ => {
                                memory[first[0] as usize % 16] = first[1];
                                trace.push((name.to_owned(), first));
                                0
                            }
                        }
                    }
                    Op::Extract(x, _) => eval(&values, *x),
                    _ => panic!("an instruction the generator does not make"),
                };
                values[item as usize] = Some(r);
            }
            origin = second;
            second = match block.term.expect("a terminator") {
                Term::Ret => {
                    trace.push(("ret".into(), Vec::new()));
                    return trace;
                }
                Term::Br(t) => t,
                Term::CondBr(c, t, f) => {
                    if eval(&values, c) != 0 {
                        t
                    } else {
                        f
                    }
                }
            };
        }
        trace.push(("still running".into(), Vec::new()));
        trace
    }

    fn float_op(code: u64, a: &[u64]) -> f32 {
        let f: Vec<f32> = a.iter().map(|&item| f32::from_bits(item as u32)).collect();
        match (code, f.as_slice()) {
            (6, [x]) => x.abs(),
            (7, [x]) if x.is_nan() => 0.0,
            (7, [x]) => x.clamp(0.0, 1.0),
            (35, [x, y]) => x.max(*y),
            (36, [x, y]) => x.min(*y),
            (46, [x, y, z]) => x.mul_add(*y, *z),
            _ => panic!("a float operation the interpreter does not run"),
        }
    }

    /// A random structured program over a few registers, as the lowering
    /// makes them: every register joined at every join, conditions tested
    /// again behind their branch, values computed again.
    struct Gen {
        k: Kit,
        rng: u64,
        regs: Vec<V>,
        conds: Vec<V>,
        cur: usize,
        input: V,
        table: V,
        wave: V,
        /// The operands of the block's last read (to read the place again,
        /// and to store to it).
        last: Option<(V, V)>,
    }

    impl Gen {
        fn next(&mut self, number: u64) -> u64 {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 7;
            self.rng ^= self.rng << 17;
            (self.rng >> 11) % number
        }

        fn reg(&mut self) -> V {
            let n = self.next(self.regs.len() as u64) as usize;
            self.regs[n]
        }

        /// A register or a small constant.
        fn value(&mut self) -> V {
            match self.next(4) {
                0 => {
                    let k = [0u32, 1, 2, 31, u32::MAX, 0x8000_0000, 7][self.next(7) as usize];
                    self.k.m.i32(k)
                }
                _ => self.reg(),
            }
        }

        fn cond(&mut self) -> V {
            let current = self.cur;
            let created = match self.next(6) {
                0 if !self.conds.is_empty() => {
                    let n = self.next(self.conds.len() as u64) as usize;
                    return self.conds[n];
                }
                1 if self.conds.len() > 1 => {
                    let (left, right) = (
                        self.next(self.conds.len() as u64),
                        self.next(self.conds.len() as u64),
                    );
                    let operation = [Bin::And, Bin::Or, Bin::Xor][self.next(3) as usize];
                    self.k.m.bin(
                        current,
                        operation,
                        self.conds[left as usize],
                        self.conds[right as usize],
                    )
                }
                2 if !self.conds.is_empty() => {
                    let n = self.next(self.conds.len() as u64) as usize;
                    let bool_result = self.k.m.bool(true);
                    self.k.m.bin(current, Bin::Xor, self.conds[n], bool_result)
                }
                _ => {
                    let p = pred::EQ + self.next(10) as u8;
                    let (x, y) = (self.reg(), self.value());
                    self.k.m.cmp(current, p, x, y)
                }
            };
            self.conds.push(created);
            created
        }

        fn statement(&mut self) {
            let current = self.cur;
            let d = self.next(self.regs.len() as u64) as usize;
            let i32t = self.k.m.int(32);
            let f32t = self.k.m.float();
            let r = match self.next(14) {
                0..=3 => {
                    let operation = [Bin::Add, Bin::Sub, Bin::Mul, Bin::And, Bin::Or, Bin::Xor]
                        [self.next(6) as usize];
                    let (x, y) = (self.value(), self.value());
                    self.k.m.bin(current, operation, x, y)
                }
                4 => {
                    let operation = [Bin::Shl, Bin::LShr, Bin::AShr][self.next(3) as usize];
                    let x = self.value();
                    let by = self.next(32) as u32;
                    let by = self.k.m.i32(by);
                    self.k.m.bin(current, operation, x, by)
                }
                5 | 6 => {
                    // A guarded write: the old value where the guard fails.
                    let g = self.cond();
                    let x = self.value();
                    self.k.m.select(self.cur, g, x, self.regs[d])
                }
                7 => {
                    let (x, y) = (self.value(), self.value());
                    let f = [self.k.pure, self.input, self.table, self.wave][self.next(4) as usize];
                    self.k.m.call(current, f, vec![x, y])
                }
                8 | 9 => {
                    let again = self.next(2) == 0;
                    let (x, y) = match self.last {
                        Some(latest) if again => latest,
                        _ => (self.value(), self.value()),
                    };
                    self.last = Some((x, y));
                    self.k.m.call(current, self.k.reads, vec![x, y])
                }
                10 => {
                    // A store, half the time to the place read last.
                    let (mut x, y) = (self.value(), self.value());
                    let there = self.next(2) == 0;
                    if let Some((a, b)) = self.last
                        && there
                    {
                        x = self.k.m.bin(current, Bin::Xor, a, b);
                    }
                    self.k.m.call(current, self.k.writes, vec![x, y]);
                    return;
                }
                11 => {
                    // Float arithmetic, read back as bits.
                    let (x, y) = (self.value(), self.value());
                    let (x, y) = (
                        self.k.m.cast(current, Cast::Bitcast, x, f32t),
                        self.k.m.cast(current, Cast::Bitcast, y, f32t),
                    );
                    let operation = [Bin::Add, Bin::Sub, Bin::Mul][self.next(3) as usize];
                    let bin_result = self.k.m.bin(current, operation, x, y);
                    if self.next(2) == 0 {
                        let p = self.next(16) as u8;
                        let cmp_result = self.k.m.cmp(current, p, bin_result, y);
                        self.conds.push(cmp_result);
                    }
                    self.k.m.cast(current, Cast::Bitcast, bin_result, i32t)
                }
                12 => {
                    let g = self.cond();
                    self.k.m.cast(self.cur, Cast::ZExt, g, i32t)
                }
                _ => {
                    let x = self.value();
                    let cast_result = self.k.m.cast(current, Cast::Bitcast, x, f32t);
                    self.k.m.cast(current, Cast::Bitcast, cast_result, i32t)
                }
            };
            self.regs[d] = r;
        }

        fn code(&mut self, depth: u32) {
            for _ in 0..1 + self.next(6) {
                match self.next(8) {
                    0 | 1 if depth > 0 => self.branch(depth - 1),
                    2 if depth > 0 => self.repeat(depth - 1),
                    _ => self.statement(),
                }
            }
        }

        /// if / else, every register joined.
        fn branch(&mut self, depth: u32) {
            let condition_result = self.cond();
            let i32t = self.k.m.int(32);
            let (then, another, join) = (
                self.k.m.new_block(),
                self.k.m.new_block(),
                self.k.m.new_block(),
            );
            self.k
                .m
                .terminate(self.cur, Term::CondBr(condition_result, then, another));
            let (earlier, known) = (self.regs.clone(), self.conds.len());
            self.cur = then;
            self.last = None;
            self.code(depth);
            let (then_registers, then_end) = (mem::replace(&mut self.regs, earlier), self.cur);
            self.k.m.terminate(then_end, Term::Br(join));
            self.conds.truncate(known);
            self.cur = another;
            self.last = None;
            if self.next(3) != 0 {
                self.code(depth);
            }
            let other_end = self.cur;
            self.k.m.terminate(other_end, Term::Br(join));
            self.conds.truncate(known);
            for (index, &then_register) in then_registers.iter().enumerate() {
                let phi_result = self.k.m.phi(join, i32t);
                self.k.m.set_phi(
                    phi_result,
                    vec![(then_register, then_end), (self.regs[index], other_end)],
                );
                self.regs[index] = phi_result;
            }
            self.cur = join;
            self.last = None;
        }

        /// A loop that runs at most a few times, every register joined at
        /// its head.
        fn repeat(&mut self, depth: u32) {
            let i32t = self.k.m.int(32);
            let (head, exit) = (self.k.m.new_block(), self.k.m.new_block());
            let earlier = self.cur;
            self.k.m.terminate(earlier, Term::Br(head));
            let entering = self.regs.clone();
            let joins: Vec<V> = (0..self.regs.len())
                .map(|_| self.k.m.phi(head, i32t))
                .collect();
            let total = self.k.m.phi(head, i32t);
            self.regs = joins.clone();
            let known = self.conds.len();
            self.cur = head;
            self.last = None;
            self.code(depth);
            let single = self.k.m.i32(1);
            let following = self.k.m.bin(self.cur, Bin::Add, total, single);
            let limit = 1 + self.next(3) as u32;
            let limit = self.k.m.i32(limit);
            let mut more = self.k.m.cmp(self.cur, pred::IULT, following, limit);
            if self.next(2) == 0 {
                let condition_result = self.cond();
                more = self.k.m.bin(self.cur, Bin::And, more, condition_result);
            }
            let latch = self.cur;
            self.k.m.terminate(latch, Term::CondBr(more, head, exit));
            for (index, &join) in joins.iter().enumerate() {
                self.k.m.set_phi(
                    join,
                    vec![(entering[index], earlier), (self.regs[index], latch)],
                );
            }
            let zero = self.k.m.i32(0);
            self.k
                .m
                .set_phi(total, vec![(zero, earlier), (following, latch)]);
            self.conds.truncate(known);
            self.cur = exit;
            self.last = None;
        }
    }

    fn random_program(random_seed: u64) -> Module {
        let mut kit_result = kit();
        let i32t = kit_result.m.int(32);
        let fty = kit_result.m.func_ty(i32t, vec![i32t, i32t]);
        let input = kit_result
            .m
            .function("dx.op.loadInput.i32", fty, Some(Attr::ReadNone), false);
        let table = kit_result.m.function(
            "dx.op.cbufferLoadLegacy.i32",
            fty,
            Some(Attr::ReadOnly),
            false,
        );
        let wave = kit_result.m.function(
            "dx.op.waveReadLaneFirst.i32",
            fty,
            Some(Attr::NoUnwind),
            false,
        );
        let b = kit_result.b;
        let mut g = Gen {
            k: kit_result,
            rng: random_seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            regs: Vec::new(),
            conds: Vec::new(),
            cur: b,
            input,
            table,
            wave,
            last: None,
        };
        for index in 0..5 {
            let (x, y) = (g.k.m.i32(index), g.k.m.i32(index * 3));
            let call_result = g.k.m.call(b, input, vec![x, y]);
            g.regs.push(call_result);
        }
        g.code(3);
        g.code(2);
        // Every register is read at the end.
        for index in 0..g.regs.len() {
            let location = g.k.m.i32(index as u32);
            g.k.m.call(g.cur, g.k.writes, vec![location, g.regs[index]]);
        }
        g.k.m.terminate(g.cur, Term::Ret);
        g.k.m
    }

    #[test]
    fn redundant_barriers_collapse_unless_separated_by_memory_ops() {
        let mut kit_result = kit();
        let i32t = kit_result.m.int(32);
        let void = kit_result.m.void();
        let fty = kit_result.m.func_ty(void, vec![i32t, i32t]);
        kit_result.m.ptr(fty);
        let barrier = kit_result
            .m
            .function("dx.op.barrier", fty, Some(Attr::NoDuplicate), false);
        let op80 = kit_result.m.i32(80);
        let m9 = kit_result.m.i32(9);
        let m1 = kit_result.m.i32(1);
        let zero = kit_result.m.i32(0);
        kit_result.m.call(kit_result.b, barrier, vec![op80, m1]);
        kit_result.m.call(kit_result.b, barrier, vec![op80, m9]);
        kit_result.m.call(kit_result.b, barrier, vec![op80, m9]);
        kit_result
            .m
            .call(kit_result.b, kit_result.writes, vec![zero, zero]);
        kit_result.m.call(kit_result.b, barrier, vec![op80, m9]);
        kit_result.m.terminate(kit_result.b, Term::Ret);
        kit_result.m.optimise(DEAD);
        let barriers: Vec<u32> = kit_result.m.blocks[kit_result.b]
            .body
            .iter()
            .filter_map(|&index| kit_result.m.barrier_mode(index))
            .collect();
        assert_eq!(barriers, vec![9, 9]);
        kit_result.m.write();
    }

    #[test]
    fn every_pass_leaves_what_random_programs_store() {
        let mut removed = 0;
        for random_seed in 1..=400u64 {
            let plain = random_program(random_seed);
            let inputs: Vec<Vec<u32>> = (0..6u32)
                .map(|index| {
                    (0..7u32)
                        .map(|this_index| match index {
                            0 => 0,
                            1 => this_index,
                            2 => u32::MAX - this_index,
                            _ => {
                                (random_seed as u32 ^ index)
                                    .wrapping_mul(0x9E37_79B9)
                                    .rotate_left(this_index * 5)
                                    ^ (this_index << 28)
                            }
                        })
                        .collect()
                })
                .collect();
            let expected: Vec<_> = inputs.iter().map(|input| run(&plain, input)).collect();
            let stored: usize = plain
                .blocks
                .iter()
                .map(|block| block.body.len() + block.phis.len())
                .sum();
            for passes in [
                DEAD,
                FOLD,
                REUSE,
                FACTS,
                LOADS,
                FIXED,
                DOM_LOADS,
                WIDE,
                FOLD | FACTS,
                FOLD | REUSE | DEAD,
                ALL,
            ] {
                let mut random_program_result = random_program(random_seed);
                random_program_result.optimise(passes);
                for (input, want) in inputs.iter().zip(&expected) {
                    assert_eq!(
                        &run(&random_program_result, input),
                        want,
                        "seed {random_seed}, passes {passes}"
                    );
                }
                if passes == ALL {
                    let left: usize = random_program_result
                        .blocks
                        .iter()
                        .map(|block| block.body.len() + block.phis.len())
                        .sum();
                    removed += stored - left;
                }
                random_program_result.write();
            }
        }
        // The programs are of the wasteful kind: the passes find work.
        assert!(removed > 4000, "{removed} instructions removed");
    }

    #[test]
    fn a_tree_kept_across_rounds_writes_what_a_fresh_tree_writes() {
        for random_seed in 0..60u64 {
            let mut retained = random_program(random_seed);
            retained.optimise(ALL);
            let mut renewed = random_program(random_seed);
            FRESH_TREES.set(true);
            renewed.optimise(ALL);
            FRESH_TREES.set(false);
            assert_eq!(retained.write(), renewed.write(), "seed {random_seed}");
        }
    }

    #[test]
    fn joins_of_sibling_blocks_reuse_keys_and_start_each_one_empty() {
        let mut kit_result = kit();
        let i32t = kit_result.m.int(32);
        let ks: Vec<V> = (0..7).map(|index| kit_result.m.i32(index)).collect();
        let reads: Vec<V> = (0..4)
            .map(|index| {
                kit_result
                    .m
                    .call(kit_result.b, kit_result.reads, vec![ks[index], ks[index]])
            })
            .collect();
        let c0 = kit_result
            .m
            .cmp(kit_result.b, pred::IULT, reads[0], reads[1]);
        let (p, q, j1, j2) = (
            kit_result.m.new_block(),
            kit_result.m.new_block(),
            kit_result.m.new_block(),
            kit_result.m.new_block(),
        );
        kit_result.m.terminate(kit_result.b, Term::CondBr(c0, p, q));
        let cp = kit_result.m.cmp(p, pred::IULT, reads[1], reads[2]);
        kit_result.m.terminate(p, Term::CondBr(cp, j1, j2));
        let cq = kit_result.m.cmp(q, pred::IULT, reads[2], reads[3]);
        kit_result.m.terminate(q, Term::CondBr(cq, j1, j2));
        let mut joins = Vec::new();
        for (j, (x, y, z, w)) in [
            (j1, (reads[0], reads[1], reads[2], reads[3])),
            (j2, (reads[3], reads[2], reads[1], reads[0])),
        ] {
            let ab = [kit_result.m.phi(j, i32t), kit_result.m.phi(j, i32t)];
            let cd = [kit_result.m.phi(j, i32t), kit_result.m.phi(j, i32t)];
            for &phi in &ab {
                kit_result.m.set_phi(phi, vec![(x, p), (y, q)]);
            }
            for &phi in &cd {
                kit_result.m.set_phi(phi, vec![(z, p), (w, q)]);
            }
            kit_result.m.call(j, kit_result.writes, ab.to_vec());
            kit_result.m.call(j, kit_result.writes, cd.to_vec());
            kit_result.m.terminate(j, Term::Ret);
            joins.push((j, ab, cd));
        }
        let tree = kit_result.m.dominator_tree();
        assert_eq!(
            tree.children[kit_result.b]
                .iter()
                .filter(|item| [j1, j2].contains(item))
                .count(),
            2
        );
        joins.sort_by_key(|&(item, ..)| {
            tree.order.iter().position(|&this_order| this_order == item)
        });

        assert!(kit_result.m.merge(REUSE, &mut Some(tree)));
        let identifier = |v: V| match v {
            V::Inst(instruction) => instruction,
            _ => panic!("expected a phi"),
        };
        let left: Vec<_> = joins
            .iter()
            .map(|&(item, ..)| kit_result.m.blocks[item].phis.clone())
            .collect();
        let expected: Vec<_> = joins
            .iter()
            .map(|&(_, [item, _], [this_item, _])| vec![identifier(item), identifier(this_item)])
            .collect();
        assert_eq!(
            left, expected,
            "phis left in the blocks walked first and second"
        );
        for &(item, [this_item, _], [inner_item, _]) in &joins {
            assert_eq!(
                stores(&kit_result.m, item),
                [[this_item, this_item], [inner_item, inner_item]],
                "block {item}"
            );
        }
        kit_result.m.write();
    }

    #[test]
    fn a_branch_gone_one_way_leaves_facts_to_the_next_rounds_tree() {
        let mut kit_result = kit();
        let (k0, k1, k2) = (
            kit_result.m.i32(0),
            kit_result.m.i32(1),
            kit_result.m.i32(2),
        );
        let x = kit_result
            .m
            .call(kit_result.b, kit_result.reads, vec![k0, k0]);
        let y = kit_result
            .m
            .call(kit_result.b, kit_result.reads, vec![k1, k1]);
        let yes = kit_result.m.bool(true);
        let (left, dead, right, e, b_then, b_else) = (
            kit_result.m.new_block(),
            kit_result.m.new_block(),
            kit_result.m.new_block(),
            kit_result.m.new_block(),
            kit_result.m.new_block(),
            kit_result.m.new_block(),
        );
        let cmp_result = kit_result.m.cmp(kit_result.b, pred::IULT, x, y);
        kit_result
            .m
            .terminate(kit_result.b, Term::CondBr(yes, left, dead));
        kit_result.m.terminate(dead, Term::Br(right));
        kit_result
            .m
            .terminate(left, Term::CondBr(cmp_result, right, e));
        kit_result.m.call(e, kit_result.writes, vec![x, k0]);
        kit_result.m.terminate(e, Term::Ret);
        kit_result
            .m
            .terminate(right, Term::CondBr(cmp_result, b_then, b_else));
        kit_result.m.call(b_then, kit_result.writes, vec![x, k1]);
        kit_result.m.terminate(b_then, Term::Ret);
        kit_result.m.call(b_else, kit_result.writes, vec![y, k2]);
        kit_result.m.terminate(b_else, Term::Ret);
        assert_eq!(kit_result.m.dominator_tree().preds[right].len(), 2);

        kit_result.m.optimise(FOLD | FACTS);
        let reached = kit_result.m.reached();
        assert!(!reached[dead]);
        assert!(!reached[b_else], "c holds in b once b has one way in");
        assert!(reached[e]);
        kit_result.m.write();
    }

    #[test]
    fn countbits_mask_lt_pair_folds_to_console_lane() {
        let Kit {
            mut m,
            b: record,
            pure: _,
            reads: _,
            writes,
        } = kit();
        let i32t = m.int(32);
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        let load_input = m.function("dx.op.loadInput.i32", fty, Some(Attr::ReadNone), false);
        let unary_bits = m.function("dx.op.unaryBits.i32", fty, Some(Attr::ReadNone), false);
        let k63 = m.i32(63);
        let k32 = m.i32(32);
        let k31 = m.i32(31);
        let k1 = m.i32(1);
        let k0 = m.i32(0);
        let km1 = m.i32(u32::MAX);
        let k_cb = m.i32(31);

        let thread_id = m.call(record, load_input, vec![k0, k0]);
        let cl = m.bin(record, Bin::And, thread_id, k63);
        // Low half mask < cl
        let sh_low = m.bin(record, Bin::And, cl, k31);
        let s1_low = m.bin(record, Bin::Shl, k1, sh_low);
        let sub_low = m.bin(record, Bin::Sub, s1_low, k1);
        let uge_low = m.cmp(record, pred::IUGE, cl, k32);
        let sel_low = m.select(record, uge_low, km1, sub_low);
        let count_low = m.call(record, unary_bits, vec![k_cb, sel_low]);
        // High half mask < cl
        let ult_cl = m.cmp(record, pred::IULT, cl, k32);
        let cl_m32 = m.bin(record, Bin::Sub, cl, k32);
        let below_high = m.select(record, ult_cl, k0, cl_m32);
        let sh_high = m.bin(record, Bin::And, below_high, k31);
        let s1_high = m.bin(record, Bin::Shl, k1, sh_high);
        let sub_high = m.bin(record, Bin::Sub, s1_high, k1);
        let uge_high = m.cmp(record, pred::IUGE, below_high, k32);
        let sel_high = m.select(record, uge_high, km1, sub_high);
        let count_high = m.call(record, unary_bits, vec![k_cb, sel_high]);
        let total = m.bin(record, Bin::Add, count_high, count_low);
        m.call(record, writes, vec![total, k0]);
        m.terminate(record, Term::Ret);

        let expected: Vec<_> = [0u32, 1, 17, 31, 32, 45, 63, 64, 127]
            .into_iter()
            .map(|item| run(&m, &[item])[0].1[0])
            .collect();
        m.optimise(ALL);
        let retained: Vec<_> = m.blocks[record]
            .body
            .iter()
            .filter_map(|&identifier| match &m.insts[identifier as usize].op {
                Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.unaryBits.i32" => {
                    Some(identifier)
                }
                _ => None,
            })
            .collect();
        assert!(
            retained.is_empty(),
            "expected Countbits pair to fold away: {retained:?}"
        );
        for (x, want) in [0u32, 1, 17, 31, 32, 45, 63, 64, 127]
            .into_iter()
            .zip(expected)
        {
            assert_eq!(want, (x & 63) as u64);
            assert_eq!(run(&m, &[x])[0].1[0], want);
        }
    }

    #[test]
    fn shared_sibling_heap_handles_hoist_to_lca() {
        let Diamond {
            k:
                Kit {
                    mut m,
                    b: record,
                    pure,
                    reads: _,
                    writes,
                },
            x: base,
            y: _,
            c: _,
            then: left,
            other: right,
            join: _,
        } = diamond();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
        let heap = m.function(
            "dx.op.createHandleFromHeap",
            heap_ty,
            Some(Attr::ReadNone),
            false,
        );
        let ann_ty = m.func_ty(i32t, vec![i32t, i32t, props_ty]);
        let ann = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
        let (k11, k0, k448, k5, k40, k999999, k218, k216) = (
            m.i32(11),
            m.i32(0),
            m.i32(448),
            m.i32(5),
            m.i32(40),
            m.i32(999999),
            m.i32(218),
            m.i32(216),
        );
        let f_false = m.bool(false);
        let props = m.aggregate(props_ty, &[k11, k0]);
        let bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        let bin_fn = m.function("dx.op.binary.i32", bin_ty, Some(Attr::ReadNone), false);
        let gid = m.emit_dx_op(record, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let _ = (base, pure);

        for item in [left, right] {
            let running_sum = m.bin(item, Bin::Add, gid, k448);
            let index = m.bin(item, Bin::LShr, running_sum, k5);
            let clamped = m.call(item, bin_fn, vec![k40, index, k999999]);
            let call_result = m.call(item, heap, vec![k218, clamped, f_false, f_false]);
            let ah = m.call(item, ann, vec![k216, call_result, props]);
            let bk = m.i32(item as u32);
            m.call(item, writes, vec![ah, bk]);
        }

        m.optimise(ALL);
        let count_in = |block: usize, operation_name: &str| {
            m.blocks[block]
                .body
                .iter()
                .filter(|&&identifier| match &m.insts[identifier as usize].op {
                    Op::Call(f, _) => m.funcs[*f as usize].name == operation_name,
                    _ => false,
                })
                .count()
        };
        assert_eq!(count_in(record, "dx.op.createHandleFromHeap"), 1);
        assert_eq!(count_in(record, "dx.op.annotateHandle"), 1);
        assert_eq!(count_in(left, "dx.op.createHandleFromHeap"), 0);
        assert_eq!(count_in(right, "dx.op.createHandleFromHeap"), 0);
    }

    #[test]
    fn bitcast_select_and_guarded_select_chains_collapse() {
        let Kit {
            mut m,
            b: record,
            pure: _,
            reads,
            writes,
        } = kit();
        let f32t = m.float();
        let i32t = m.int(32);
        let zero_i = m.i32(0);
        let one_i = m.i32(1);
        let half_f = m.f32(0.5f32.to_bits());
        let scale_f = m.f32(2.0f32.to_bits());

        let raw_a = m.call(record, reads, vec![zero_i, zero_i]);
        let raw_b = m.call(record, reads, vec![one_i, one_i]);
        let condition = m.cmp(record, pred::NE, raw_a, zero_i);
        let a_f = m.cast(record, Cast::Bitcast, raw_a, f32t);
        let sel1_i = m.select(record, condition, raw_a, zero_i);
        let sel1_f = m.cast(record, Cast::Bitcast, sel1_i, f32t);
        let sum_f = m.bin(record, Bin::Add, sel1_f, half_f);
        let sum_i = m.cast(record, Cast::Bitcast, sum_f, i32t);
        let sel2_i = m.select(record, condition, sum_i, raw_b);
        let sel2_f = m.cast(record, Cast::Bitcast, sel2_i, f32t);
        let prod_f = m.bin(record, Bin::Mul, scale_f, sel2_f);
        let prod_i = m.cast(record, Cast::Bitcast, prod_f, i32t);
        let final_i = m.select(record, condition, prod_i, zero_i);
        let _ = a_f;
        m.call(record, writes, vec![final_i, zero_i]);
        m.terminate(record, Term::Ret);

        let expected: Vec<_> = [(0u32, 7u32), (1065353216, 99)]
            .into_iter()
            .map(|(left, right)| run(&m, &[left, right])[0].1[0])
            .collect();
        m.optimise(ALL);
        let selects = m.blocks[record]
            .body
            .iter()
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Select(..)))
            .count();
        assert_eq!(
            selects, 1,
            "expected intermediate guarded selects to collapse"
        );
        for ((left, right), want) in [(0u32, 7u32), (1065353216, 99)].into_iter().zip(expected) {
            assert_eq!(run(&m, &[left, right])[0].1[0], want);
        }
    }

    #[test]
    fn uniform_wave_read_lane_first_folds() {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let fty = m.func_ty(void, vec![]);
        m.ptr(fty);
        let main = m.function("main", fty, None, true);
        let record = m.new_block();
        let k0 = m.i32(0);
        let k5 = m.i32(5);
        let gid = m.emit_dx_op(record, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let scaled = m.bin(record, Bin::Shl, gid, k5);
        let rd = m.emit_dx_op(
            record,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            i32t,
            118,
            &[scaled],
        );
        let (_, _, writes, _) = {
            let _ = main;
            let write_ty = m.func_ty(void, vec![i32t, i32t]);
            m.ptr(write_ty);
            let wf = m.function("test.write", write_ty, Some(Attr::NoUnwind), false);
            ((), (), wf, ())
        };
        m.call(record, writes, vec![rd, k0]);
        m.terminate(record, Term::Ret);
        m.optimise(ALL);
        assert!(
            !m.blocks[record].body.iter().any(|&id| {
                matches!(&m.insts[id as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.waveReadLaneFirst.i32")
            }),
            "uniform waveReadLaneFirst should fold away"
        );
    }

    #[test]
    fn wave32_cooperative_interval_scan_rewrites_176b_lookup() {
        let Kit {
            mut m,
            b: record,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k4 = m.i32(4);
        let k5 = m.i32(5);
        let k64 = m.i32(64);
        let k176 = m.i32(176);
        let k4096 = m.i32(4096);
        let kneg1 = m.i32((-1i32) as u32);
        let bfalse = m.bool(false);
        let undef32 = m.undef(i32t);
        let k3_i8 = m.k(i8t, 8, 3);
        let resource_ty = m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let raw_handle = m.emit_dx_op(
            record,
            "createHandleFromHeap",
            Attr::ReadOnly,
            i32t,
            218,
            &[k0, k0, bfalse, bfalse],
        );
        let gid = m.emit_dx_op(record, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let lid = m.emit_dx_op(
            record,
            "threadIdInGroup.i32",
            Attr::ReadNone,
            i32t,
            95,
            &[k0],
        );
        let gbase = m.bin(record, Bin::Shl, gid, k5);
        let thread_id = m.bin(record, Bin::Add, gbase, lid);
        let base = k4;
        let cbuf_ty = m.named_struct("dx.types.CBufRet.i32", vec![i32t; 4]);
        let cbuf = m.emit_dx_op(
            record,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            cbuf_ty,
            59,
            &[raw_handle, k0],
        );
        let total = m.extract(record, cbuf, 0);
        let pre = m.new_block();
        let header = m.new_block();
        let latch = m.new_block();
        let located = m.new_block();
        let miss = m.new_block();
        let join = m.new_block();

        m.terminate(record, Term::Br(pre));
        m.terminate(pre, Term::Br(header));

        let k_phi = m.phi(header, i32t);
        let i_phi = m.phi(header, i32t);
        let index = m.bin(header, Bin::Add, i_phi, base);
        let off_mul = m.bin(header, Bin::Mul, index, k176);
        let byte_off = m.bin(header, Bin::Add, off_mul, k64);
        let raw_value = m.emit_dx_op(
            header,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            resource_ty,
            139,
            &[raw_handle, byte_off, undef32, k3_i8, k4],
        );
        let fs = m.extract(header, raw_value, 0);
        let begin = m.cast(header, Cast::Bitcast, fs, i32t);
        let fl = m.extract(header, raw_value, 1);
        let length = m.cast(header, Cast::Bitcast, fl, i32t);
        let finish = m.bin(header, Bin::Add, begin, length);
        let c1 = m.cmp(header, pred::IULE, begin, thread_id);
        let c2 = m.cmp(header, pred::IUGT, finish, thread_id);
        let hit = m.bin(header, Bin::And, c1, c2);
        m.terminate(header, Term::CondBr(hit, located, latch));

        let next_i = m.bin(latch, Bin::Add, i_phi, k1);
        let dc = m.cmp(latch, pred::IUGE, next_i, total);
        let next_k = m.bin(latch, Bin::Add, k_phi, k1);
        let dl = m.cmp(latch, pred::IUGE, next_k, k4096);
        let exit = m.bin(latch, Bin::Or, dc, dl);
        m.terminate(latch, Term::CondBr(exit, miss, header));

        m.terminate(located, Term::Br(join));
        m.terminate(miss, Term::Br(join));
        let resource = m.phi(join, i32t);
        m.set_phi(k_phi, vec![(k0, pre), (next_k, latch)]);
        m.set_phi(i_phi, vec![(k0, pre), (next_i, latch)]);
        m.set_phi(resource, vec![(index, located), (kneg1, miss)]);
        m.call(join, writes, vec![resource, k0]);
        m.terminate(join, Term::Ret);

        m.optimise(ALL);
        assert!(
            m.funcs
                .iter()
                .any(|function| function.name == "dx.op.waveActiveBallot"),
            "expected cooperative interval scan rewrite to introduce waveActiveBallot"
        );
    }

    #[test]
    fn invariant_wave_waterfall_loop_collapses() {
        let Kit {
            mut m,
            b: record,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let i64t = m.int(64);
        let f32t = m.float();
        let bfalse = m.bool(false);
        let btrue = m.bool(true);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k32 = m.k(i64t, 64, 32);
        let k256 = m.i32(256);
        let h_ty = m.named_struct("dx.types.Handle", vec![i32t]);
        let resource_ty = m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let coordinate = m.emit_dx_op(record, "loadInput.f32", Attr::ReadNone, f32t, 4, &[k0, k0]);
        let d0 = m.emit_dx_op(record, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k1, k0]);
        let d1 = m.emit_dx_op(record, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k1, k1]);
        let d2 = m.emit_dx_op(record, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k1]);
        let d3 = m.emit_dx_op(record, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k0]);
        let srv = m.emit_dx_op(
            record,
            "createHandleFromHeap",
            Attr::ReadOnly,
            h_ty,
            218,
            &[k0, bfalse, bfalse],
        );
        let smp = m.emit_dx_op(
            record,
            "createHandleFromHeap",
            Attr::ReadOnly,
            h_ty,
            218,
            &[k1, btrue, bfalse],
        );
        let z0 = m.cast(record, Cast::ZExt, d0, i64t);
        let z1 = m.cast(record, Cast::ZExt, d1, i64t);
        let s1 = m.bin(record, Bin::Shl, z1, k32);
        let p0 = m.bin(record, Bin::Or, z0, s1);
        let z2 = m.cast(record, Cast::ZExt, d2, i64t);
        let z3 = m.cast(record, Cast::ZExt, d3, i64t);
        let s3 = m.bin(record, Bin::Shl, z3, k32);
        let p1 = m.bin(record, Bin::Or, z2, s3);

        let header = m.new_block();
        let exit = m.new_block();
        m.terminate(record, Term::Br(header));

        let i_phi = m.phi(header, i32t);
        let acc0 = m.phi(header, i32t);
        let acc1 = m.phi(header, i32t);
        let r0 = m.emit_dx_op(
            header,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            i32t,
            118,
            &[d0],
        );
        let r1 = m.emit_dx_op(
            header,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            i32t,
            118,
            &[d1],
        );
        let r2 = m.emit_dx_op(
            header,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            i32t,
            118,
            &[d2],
        );
        let r3 = m.emit_dx_op(
            header,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            i32t,
            118,
            &[d3],
        );
        let rz0 = m.cast(header, Cast::ZExt, r0, i64t);
        let rz1 = m.cast(header, Cast::ZExt, r1, i64t);
        let rs1 = m.bin(header, Bin::Shl, rz1, k32);
        let rp0 = m.bin(header, Bin::Or, rz0, rs1);
        let eq0 = m.cmp(header, pred::EQ, rp0, p0);
        let rz2 = m.cast(header, Cast::ZExt, r2, i64t);
        let rz3 = m.cast(header, Cast::ZExt, r3, i64t);
        let rs3 = m.bin(header, Bin::Shl, rz3, k32);
        let rp1 = m.bin(header, Bin::Or, rz2, rs3);
        let eq1 = m.cmp(header, pred::EQ, rp1, p1);
        let mcond = m.bin(header, Bin::And, eq0, eq1);
        let samp = m.emit_dx_op(
            header,
            "sampleLevel.f32",
            Attr::ReadOnly,
            resource_ty,
            62,
            &[
                srv, smp, coordinate, coordinate, coordinate, coordinate, k0, k0, k0, coordinate,
            ],
        );
        let ex0 = m.extract(header, samp, 0);
        let ex1 = m.extract(header, samp, 1);
        let b0 = m.cast(header, Cast::Bitcast, ex0, i32t);
        let b1 = m.cast(header, Cast::Bitcast, ex1, i32t);
        let upd0 = m.select(header, mcond, b0, acc0);
        let upd1 = m.select(header, mcond, b1, acc1);
        let neg1 = m.bin(header, Bin::Xor, eq1, btrue);
        let nomatch = m.select(header, eq0, neg1, btrue);
        let i_next = m.bin(header, Bin::Add, i_phi, k1);
        let bound = m.cmp(header, pred::IULT, i_next, k256);
        let cont = m.bin(header, Bin::And, nomatch, bound);
        m.terminate(header, Term::CondBr(cont, header, exit));
        m.set_phi(i_phi, vec![(k0, record), (i_next, header)]);
        m.set_phi(acc0, vec![(k0, record), (upd0, header)]);
        m.set_phi(acc1, vec![(k1, record), (upd1, header)]);

        let running_sum = m.bin(exit, Bin::Add, upd0, upd1);
        let _w = m.call(exit, writes, vec![running_sum, k0]);
        m.terminate(exit, Term::Ret);

        m.optimise(ALL);
        let reached = m.reached();
        assert!(!reached[header], "waterfall loop header should be bypassed");
        let has_rlf = (0..m.blocks.len())
            .filter(|&index| reached[index])
            .flat_map(|index| m.blocks[index].body.iter().copied())
            .any(|identifier| m.wave_rlf_arg(V::Inst(identifier)).is_some());
        assert!(
            !has_rlf,
            "collapsed waterfall should leave no waveReadLaneFirst"
        );
    }

    #[test]
    fn empty_wave_waterfall_spinloop_collapses() {
        let Kit {
            mut m,
            b: record,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k4096 = m.i32(4096);
        let index = m.emit_dx_op(record, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k0]);
        let header = m.new_block();
        let exit = m.new_block();
        m.terminate(record, Term::Br(header));

        let i_phi = m.phi(header, i32t);
        let rlf = m.emit_dx_op(
            header,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            i32t,
            118,
            &[index],
        );
        let eq = m.cmp(header, pred::EQ, rlf, index);
        let i_next = m.bin(header, Bin::Add, i_phi, k1);
        let bound = m.cmp(header, pred::IUGE, i_next, k4096);
        let exit_condition = m.bin(header, Bin::Or, eq, bound);
        m.terminate(header, Term::CondBr(exit_condition, exit, header));
        m.set_phi(i_phi, vec![(k0, record), (i_next, header)]);

        let _w = m.call(exit, writes, vec![index, k0]);
        m.terminate(exit, Term::Ret);

        m.optimise(ALL);
        let reached = m.reached();
        assert!(!reached[header], "empty waterfall spinloop should collapse");
    }

    #[test]
    fn folds_add_sub_shift_mask_bfrev_float_ops_and_uniform_heap_nu() {
        let Kit {
            mut m,
            b: record,
            writes,
            ..
        } = kit();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let f32t = m.float();
        let h_ty = m.named_struct("dx.types.Handle", vec![i32t]);
        let r_ty = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let cbuf_ty = m.named_struct("dx.types.CBufRet.i32", vec![i32t; 4]);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k4 = m.i32(4);
        let k8 = m.i32(8);
        let k16 = m.i32(16);
        let k255 = m.i32(255);
        let k65535 = m.i32(65535);
        let k17336 = m.i32(17336);
        let bfalse = m.bool(false);
        let btrue = m.bool(true);

        let thread_id = m.emit_dx_op(record, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
        // (tid + 17336) - 17336 -> tid
        let add_k = m.bin(record, Bin::Add, thread_id, k17336);
        let cancel_k = m.bin(record, Bin::Sub, add_k, k17336);
        // zext(tid < 10) + (tid & 255) <= 256 -> ((x << 16) >> 16) -> x
        let cmp = m.cmp(record, pred::IULT, cancel_k, k8);
        let z = m.cast(record, Cast::ZExt, cmp, i32t);
        let low = m.bin(record, Bin::And, cancel_k, k255);
        let sum_bounded = m.bin(record, Bin::Add, z, low);
        let shl16 = m.bin(record, Bin::Shl, sum_bounded, k16);
        let lshr16 = m.bin(record, Bin::LShr, shl16, k16);
        // ((tid << 16) >> 16) & 65535 -> tid & 65535
        let shl_u = m.bin(record, Bin::Shl, thread_id, k16);
        let lshr_u = m.bin(record, Bin::LShr, shl_u, k16);
        let masked = m.bin(record, Bin::And, lshr_u, k65535);
        // Bfrev(1) -> 0x80000000
        let bfrev = m.emit_dx_op(record, "unary.i32", Attr::ReadNone, i32t, 30, &[k1]);

        // FMax / FMin / FMad
        let f1 = m.f32(1.0f32.to_bits());
        let f2 = m.f32(2.0f32.to_bits());
        let f3 = m.f32(3.0f32.to_bits());
        let fmax_const = m.emit_dx_op(record, "binary.f32", Attr::ReadNone, f32t, 35, &[f1, f2]);
        let fmad_const = m.emit_dx_op(
            record,
            "tertiary.f32",
            Attr::ReadNone,
            f32t,
            46,
            &[f2, f3, fmax_const],
        );
        let f_in = m.cast(record, Cast::SiToFp, thread_id, f32t);
        let fmax1 = m.emit_dx_op(record, "binary.f32", Attr::ReadNone, f32t, 35, &[f_in, f1]);
        let fmax2 = m.emit_dx_op(record, "binary.f32", Attr::ReadNone, f32t, 35, &[fmax1, f2]);
        let fmin1 = m.emit_dx_op(
            record,
            "binary.f32",
            Attr::ReadNone,
            f32t,
            36,
            &[fmax2, fmad_const],
        );
        let fmin2 = m.emit_dx_op(
            record,
            "binary.f32",
            Attr::ReadNone,
            f32t,
            36,
            &[fmin1, fmad_const],
        );
        let f_bits = m.cast(record, Cast::Bitcast, fmin2, i32t);

        // Uniform heap handle with nonUniformIndex = true -> cleared to false
        let cbuf_h = m.emit_dx_op(
            record,
            "createHandleFromHeap",
            Attr::ReadNone,
            h_ty,
            218,
            &[k0, bfalse, bfalse],
        );
        let cb_load = m.emit_dx_op(
            record,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            cbuf_ty,
            59,
            &[cbuf_h, k0],
        );
        let cb_w = m.extract(record, cb_load, 0);
        let cb_index = m.bin(record, Bin::Add, cb_w, k4);
        let nu_h = m.emit_dx_op(
            record,
            "createHandleFromHeap",
            Attr::ReadNone,
            h_ty,
            218,
            &[cb_index, bfalse, btrue],
        );
        let ann = m.emit_dx_op(
            record,
            "annotateHandle",
            Attr::ReadNone,
            h_ty,
            216,
            &[nu_h, k0],
        );
        let mask1 = m.i8(1);
        let buffer = m.emit_dx_op(
            record,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            r_ty,
            139,
            &[ann, lshr16, k0, mask1, k4],
        );
        let bw = m.extract(record, buffer, 0);

        let a1 = m.bin(record, Bin::Add, bw, masked);
        let a2 = m.bin(record, Bin::Add, a1, bfrev);
        let a3 = m.bin(record, Bin::Add, a2, f_bits);
        let _w = m.call(record, writes, vec![a3, k0]);
        m.terminate(record, Term::Ret);
        let _ = i1t;

        m.optimise(ALL);

        let mut heap_calls = 0usize;
        let mut heap_nu_true = 0usize;
        let mut shl_count = 0usize;
        let mut lshr_count = 0usize;
        let mut bfrev_count = 0usize;
        let mut fmax_count = 0usize;
        let mut fmin_count = 0usize;
        let mut fmad_count = 0usize;
        let mut has_80000000 = false;
        let mut has_17336 = false;
        for &identifier in &m.blocks[record].body {
            match &m.insts[identifier as usize].op {
                Op::Bin(Bin::Shl, _, _, _) => shl_count += 1,
                Op::Bin(Bin::LShr, _, _, _) => lshr_count += 1,
                Op::Bin(Bin::Add, _, k, _) | Op::Bin(Bin::Sub, _, k, _) => {
                    if m.int_k(*k) == Some((32, 0x8000_0000)) {
                        has_80000000 = true;
                    }
                    if m.int_k(*k) == Some((32, 17336)) {
                        has_17336 = true;
                    }
                }
                Op::Call(f, arguments) => match m.funcs[*f as usize].name.as_str() {
                    "dx.op.createHandleFromHeap" => {
                        heap_calls += 1;
                        if arguments
                            .get(3)
                            .is_some_and(|&argument| m.int_k(argument) == Some((1, 1)))
                        {
                            heap_nu_true += 1;
                        }
                    }
                    "dx.op.unary.i32" => bfrev_count += 1,
                    "dx.op.binary.f32" => {
                        if m.int_k(arguments[0]) == Some((32, 35)) {
                            fmax_count += 1;
                        } else if m.int_k(arguments[0]) == Some((32, 36)) {
                            fmin_count += 1;
                        }
                    }
                    "dx.op.tertiary.f32" => fmad_count += 1,
                    _ => {}
                },
                _ => {}
            }
        }
        assert!(!has_17336, "17336 add/sub pair should cancel");
        assert_eq!(shl_count, 0, "both shl(16) should fold away");
        assert_eq!(lshr_count, 0, "both lshr(16) should fold away");
        assert_eq!(bfrev_count, 0, "Bfrev(1) should constant fold");
        assert!(
            has_80000000,
            "folded Bfrev(1) constant 0x80000000 should be used"
        );
        assert_eq!(fmax_count, 1, "nested FMax should collapse to one");
        assert_eq!(fmin_count, 1, "redundant FMin should collapse to one");
        assert_eq!(fmad_count, 0, "constant FMad should fold");
        assert!(heap_calls >= 1);
        assert_eq!(
            heap_nu_true, 0,
            "wave-uniform heap handle should clear nonUniformIndex"
        );
    }

    #[test]
    fn folds_urem_pow2_add_low_mask_umin_cmp0_and_bool_selects() {
        let Kit {
            mut m,
            b: record,
            writes,
            ..
        } = kit();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let k0 = m.i32(0);
        let kneg1 = m.k(i32t, 32, u64::from(u32::MAX));
        let kneg32 = m.k(i32t, 32, u64::from((-32i32) as u32));
        let k32 = m.i32(32);
        let k4096 = m.i32(4096);
        let bfalse = m.bool(false);
        let btrue = m.bool(true);

        let thread_id = m.emit_dx_op(record, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
        let lane = m.emit_dx_op(record, "waveGetLaneIndex", Attr::ReadNone, i32t, 111, &[]);
        // ((tid & -32) + (lane & 31)) % 32 -> (lane & 31)
        let aligned = m.bin(record, Bin::And, thread_id, kneg32);
        let k31 = m.k(i32t, 32, 31);
        let lane_bound = m.bin(record, Bin::And, lane, k31);
        let running_sum = m.bin(record, Bin::Add, aligned, lane_bound);
        let urem = m.bin(record, Bin::URem, running_sum, k32);

        // cmp ne (UMin(tid, 4096)), 0 inside known != 0 branch -> folds
        let not_zero = m.cmp(record, pred::EQ, thread_id, k0);
        let nz_block = m.new_block();
        let join = m.new_block();
        m.terminate(record, Term::CondBr(not_zero, join, nz_block));

        let umin_z = m.emit_dx_op(
            nz_block,
            "binary.i32",
            Attr::ReadNone,
            i32t,
            40,
            &[thread_id, k4096],
        );
        let cmp_umin = m.cmp(nz_block, pred::NE, umin_z, k0);
        // select(c, -1, 0) == -1 -> c, plus select(c, false, true), select(c, true, x), select(c, x, false)
        let extra_c = m.cmp(nz_block, pred::IULT, thread_id, k32);
        let neg_or_zero = m.select(nz_block, cmp_umin, kneg1, k0);
        let is_neg = m.cmp(nz_block, pred::EQ, neg_or_zero, kneg1);
        let inv = m.select(nz_block, is_neg, bfalse, btrue);
        let or_x = m.select(nz_block, inv, btrue, extra_c);
        let and_x = m.select(nz_block, or_x, extra_c, bfalse);
        let sel_z = m.cast(nz_block, Cast::ZExt, and_x, i32t);
        m.terminate(nz_block, Term::Br(join));

        let phi_b = m.phi(join, i1t);
        m.set_phi(phi_b, vec![(btrue, record), (and_x, nz_block)]);
        let phi_resource = m.phi(join, i32t);
        m.set_phi(phi_resource, vec![(k0, record), (sel_z, nz_block)]);
        let output = m.bin(join, Bin::Add, urem, phi_resource);
        let _w = m.call(join, writes, vec![output, k0]);
        m.terminate(join, Term::Ret);

        m.optimise(ALL);

        let reached = m.reached();
        for (index, block) in m.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &id in &block.body {
                assert!(
                    !matches!(m.insts[id as usize].op, Op::Bin(Bin::URem, _, _, _)),
                    "URem pow2 should lower to And"
                );
                if matches!(m.insts[id as usize].op, Op::Select(..)) {
                    panic!("i1 selects and cmp_umin select should all simplify away");
                }
            }
        }
    }

    #[test]
    fn folds_pow2_udiv_xor_select_unary_bits_and_wave32_ballot() {
        let earlier = crate::emit::lower::TEST_HOST_WAVE.replace(Some(32));
        let result = std::panic::catch_unwind(|| {
            let Kit {
                mut m,
                b: record,
                writes,
                ..
            } = kit();
            let i32t = m.int(32);
            let four = m.named_struct("dx.types.fouri32", vec![i32t; 4]);
            let k0 = m.i32(0);
            let k1 = m.i32(1);
            let k8 = m.i32(8);
            let k32 = m.i32(32);
            let k_dead = m.k(i32t, 32, 0x0000_00F0);
            let btrue = m.bool(true);
            let bfalse = m.bool(false);

            let thread_id = m.emit_dx_op(record, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
            let tid2 = m.emit_dx_op(record, "threadId.i32", Attr::ReadNone, i32t, 93, &[k1]);
            let lane = m.emit_dx_op(record, "waveGetLaneIndex", Attr::ReadNone, i32t, 111, &[]);
            let lane_uge_32 = m.cmp(record, pred::IUGE, lane, k32);
            let div8 = m.bin(record, Bin::UDiv, thread_id, k8);

            let ballot = m.emit_dx_op(
                record,
                "waveActiveBallot",
                Attr::NoUnwind,
                four,
                116,
                &[btrue],
            );
            let high = m.extract(record, ballot, 1);
            let low = m.extract(record, ballot, 0);
            let cmp_result = m.cmp(record, pred::IULT, thread_id, k32);
            let s0 = m.select(record, cmp_result, k0, low);
            let s1 = m.select(record, cmp_result, low, k0);
            let cb0 = m.emit_dx_op(record, "unaryBits.i32", Attr::ReadNone, i32t, 31, &[s0]);
            let cb1 = m.emit_dx_op(record, "unaryBits.i32", Attr::ReadNone, i32t, 31, &[s1]);
            let sum_cb = m.bin(record, Bin::Add, cb0, cb1);
            let any_set = m.cmp(record, pred::NE, sum_cb, k0);

            let c_neg = m.bin(record, Bin::Xor, cmp_result, btrue);
            let c2 = m.cmp(record, pred::IULT, tid2, k32);
            let sel_not = m.select(record, c_neg, bfalse, c2);
            let sel_not_neg = m.bin(record, Bin::Xor, sel_not, btrue);
            let taut = m.bin(record, Bin::Or, sel_not, sel_not_neg);

            let fbl0 = m.emit_dx_op(record, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[k0]);
            let fbl4 = m.emit_dx_op(record, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[k_dead]);

            let sel_not_i = m.cast(record, Cast::ZExt, sel_not, i32t);
            let any_set_i = m.cast(record, Cast::ZExt, any_set, i32t);
            let lane_guard_i = m.select(record, lane_uge_32, k32, k8);
            let taut_i = m.select(record, taut, k1, high);

            let _w0 = m.call(record, writes, vec![div8, high]);
            let _w1 = m.call(record, writes, vec![any_set_i, sel_not_i]);
            let _w2 = m.call(record, writes, vec![lane_guard_i, taut_i]);
            let _w3 = m.call(record, writes, vec![fbl0, fbl4]);
            m.terminate(record, Term::Ret);

            m.optimise(ALL);

            let mut saw_lshr = false;
            let content = &m.blocks[record].body;
            for &identifier in content {
                let op = &m.insts[identifier as usize].op;
                if let Op::Bin(Bin::LShr, _, sh, _) = op
                    && m.int_k(*sh) == Some((32, 3))
                {
                    saw_lshr = true;
                }
                assert!(
                    !matches!(op, Op::Bin(Bin::UDiv, _, _, _)),
                    "pow2 UDiv should lower to LShr"
                );
                assert!(
                    !matches!(op, Op::Extract(_, 1)),
                    "Wave32 ballot extract 1 should fold to 0"
                );
                if let Op::Call(f, arguments) = op
                    && m.funcs[*f as usize].name == "dx.op.unaryBits.i32"
                {
                    panic!(
                        "all unaryBits (countbits + const FirstbitLo) should fold or be eliminated, found {:?}",
                        arguments
                    );
                }
                assert!(
                    !matches!(op, Op::Select(..)),
                    "inverted/constant i1 select and lane_uge_32 select should fold"
                );
            }
            assert!(saw_lshr, "div8 should become lshr by 3");
        });
        crate::emit::lower::TEST_HOST_WAVE.set(earlier);
        result.unwrap();
    }

    #[test]
    fn wave_uniform_tracks_srv_loads_and_uniform_phis_and_rejects_divergent_phis() {
        let Kit {
            mut m,
            b: record,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let h_ty = m.named_struct("dx.types.Handle", vec![i32t]);
        let r_ty = m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let i8t = m.int(8);
        let k8_0 = m.i8(0);
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k11 = m.i32(11);
        let u_undef = m.undef(i32t);
        let mask1 = m.i8(1);
        let k4 = m.i32(4);
        let k32 = m.i32(32);
        let bfalse = m.bool(false);
        let btrue = m.bool(true);
        let props = m.aggregate(props_ty, &[k11, k0]);
        let bind = m.aggregate(bind_ty, &[k0, k0, k0, k8_0]);

        let gid = m.emit_dx_op(record, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let thread_id = m.emit_dx_op(record, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
        let srv_b = m.emit_dx_op(
            record,
            "createHandleFromBinding",
            Attr::ReadNone,
            h_ty,
            217,
            &[bind, k0, bfalse],
        );
        let srv_h = m.emit_dx_op(
            record,
            "annotateHandle",
            Attr::ReadNone,
            h_ty,
            216,
            &[srv_b, props],
        );

        // Uniform diamond: uniform groupId branch + uniform SRV rawBufferLoad -> Phi -> uniform heap index.
        let uni_c = m.cmp(record, pred::NE, gid, k0);
        let u_left = m.new_block();
        let u_right = m.new_block();
        let u_join = m.new_block();
        m.terminate(record, Term::CondBr(uni_c, u_left, u_right));

        let off_l = m.bin(u_left, Bin::Shl, gid, k4);
        let load_l = m.emit_dx_op(
            u_left,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            r_ty,
            139,
            &[srv_h, off_l, u_undef, mask1, k4],
        );
        let value_l = m.extract(u_left, load_l, 0);
        m.terminate(u_left, Term::Br(u_join));

        let load_r = m.emit_dx_op(
            u_right,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            r_ty,
            139,
            &[srv_h, k32, u_undef, mask1, k4],
        );
        let value_r = m.extract(u_right, load_r, 0);
        m.terminate(u_right, Term::Br(u_join));

        let phi_u = m.phi(u_join, i32t);
        m.set_phi(phi_u, vec![(value_l, u_left), (value_r, u_right)]);
        let nu_cleared = m.emit_dx_op(
            u_join,
            "createHandleFromHeap",
            Attr::ReadNone,
            h_ty,
            218,
            &[phi_u, bfalse, btrue],
        );
        let ann_u = m.emit_dx_op(
            u_join,
            "annotateHandle",
            Attr::ReadNone,
            h_ty,
            216,
            &[nu_cleared, props],
        );
        let use_u = m.emit_dx_op(
            u_join,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            r_ty,
            139,
            &[ann_u, k0, u_undef, mask1, k4],
        );
        let use_u0 = m.extract(u_join, use_u, 0);

        // Divergent diamond: divergent threadId branch joining constant inputs -> Phi must stay non-uniform.
        let div_c = m.cmp(u_join, pred::NE, thread_id, k0);
        let d_left = m.new_block();
        let d_right = m.new_block();
        let d_join = m.new_block();
        m.terminate(u_join, Term::CondBr(div_c, d_left, d_right));
        m.terminate(d_left, Term::Br(d_join));
        m.terminate(d_right, Term::Br(d_join));

        let phi_d = m.phi(d_join, i32t);
        m.set_phi(phi_d, vec![(k0, d_left), (k1, d_right)]);
        let nu_kept = m.emit_dx_op(
            d_join,
            "createHandleFromHeap",
            Attr::ReadNone,
            h_ty,
            218,
            &[phi_d, bfalse, btrue],
        );
        let ann_d = m.emit_dx_op(
            d_join,
            "annotateHandle",
            Attr::ReadNone,
            h_ty,
            216,
            &[nu_kept, props],
        );
        let use_d = m.emit_dx_op(
            d_join,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            r_ty,
            139,
            &[ann_d, k0, u_undef, mask1, k4],
        );
        let use_d0 = m.extract(d_join, use_d, 0);
        let _w = m.call(d_join, writes, vec![use_u0, use_d0]);
        m.terminate(d_join, Term::Ret);

        m.optimise(ALL);

        let heap_nu_flag = |target: V| -> Option<bool> {
            let V::Inst(instruction) = target else {
                return None;
            };
            let Op::Call(f, arguments) = &m.insts[instruction as usize].op else {
                return None;
            };
            if m.funcs[*f as usize].name != "dx.op.createHandleFromHeap" {
                return None;
            }
            let &argument = arguments.get(3)?;
            let (1, v) = m.int_k(argument)? else {
                return None;
            };
            Some(v != 0)
        };
        assert_eq!(
            heap_nu_flag(nu_cleared),
            Some(false),
            "uniform SRV + uniform Phi should clear nonUniformIndex"
        );
        assert_eq!(
            heap_nu_flag(nu_kept),
            Some(true),
            "divergent diamond Phi must keep nonUniformIndex=true"
        );
    }

    #[test]
    fn wave_uniform_and_rlf_fold_collapse_helper_lane_select() {
        let Kit {
            mut m,
            b: record,
            writes,
            ..
        } = kit();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k8 = m.i32(8);

        let block = m.new_block();
        let exit = m.new_block();
        m.terminate(record, Term::Br(block));

        let index = m.phi(block, i32t);
        let rlf = m.emit_dx_op(
            block,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            i32t,
            118,
            &[index],
        );
        let helper = m.emit_dx_op(block, "isHelperLane.i1", Attr::ReadNone, i1t, 221, &[]);
        let sel = m.select(block, helper, index, rlf);
        let following = m.bin(block, Bin::Add, sel, k1);
        m.set_phi(index, vec![(k0, record), (following, block)]);
        let finished = m.cmp(block, pred::IULT, following, k8);
        m.terminate(block, Term::CondBr(finished, block, exit));

        let _w = m.call(exit, writes, vec![following, k0]);
        m.terminate(exit, Term::Ret);

        m.optimise(ALL);

        for item in [record, block, exit] {
            for &identifier in &m.blocks[item].body {
                if let Op::Call(f, _) = &m.insts[identifier as usize].op {
                    let name = &m.funcs[*f as usize].name;
                    assert!(
                        !name.starts_with("dx.op.waveReadLaneFirst"),
                        "uniform helper-lane RLF select should fold away, found {name}"
                    );
                    assert_ne!(
                        name, "dx.op.isHelperLane.i1",
                        "isHelperLane guard should fold away"
                    );
                }
            }
        }
    }

    #[test]
    fn select_facts_and_or_pairs_collapse_exec_chains() {
        let Kit {
            mut m,
            b: record,
            reads,
            writes,
            ..
        } = kit();
        let kt = m.bool(true);
        let kf = m.bool(false);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k2 = m.i32(2);

        let lock_guard = m.call(record, reads, vec![k0, k1]);
        let cmp_result = m.cmp(record, pred::NE, lock_guard, k0);
        let result = m.cmp(record, pred::NE, lock_guard, k1);
        let not_b = m.bin(record, Bin::Xor, result, kt);
        // !a || !b == false on false branch => both `a` and `b` hold.
        let exit_condition = m.select(record, cmp_result, not_b, kt);
        let content = m.new_block();
        let early = m.new_block();
        m.terminate(record, Term::CondBr(exit_condition, early, content));
        m.terminate(early, Term::Ret);

        let g2 = m.call(content, reads, vec![k1, k0]);
        let outcome = m.cmp(content, pred::EQ, g2, k0);
        let q = m.cmp(content, pred::EQ, g2, k1);
        let not_q = m.bin(content, Bin::Xor, q, kt);
        // !p && !q == false on false branch => `p || q` holds.
        let pair_condition = m.select(content, outcome, kf, not_q);
        let nested = m.new_block();
        m.terminate(content, Term::CondBr(pair_condition, early, nested));

        let x = m.call(nested, reads, vec![k2, k0]);
        let flag = m.cmp(nested, pred::EQ, x, k2);
        let and_inner = m.bin(nested, Bin::And, q, flag);
        let sel_or = m.select(nested, outcome, flag, and_inner);
        let exec_and = m.bin(nested, Bin::And, result, sel_or);
        let exec_final = m.bin(nested, Bin::And, cmp_result, exec_and);
        let output = m.select(nested, exec_final, x, k0);
        let _w = m.call(nested, writes, vec![output, k0]);
        m.terminate(nested, Term::Ret);

        m.optimise(ALL);

        let writes_argument = m.blocks[nested]
            .body
            .iter()
            .rev()
            .find_map(|&identifier| match &m.insts[identifier as usize].op {
                Op::Call(_, arguments) => Some(arguments[0]),
                _ => None,
            })
            .unwrap();
        let V::Inst(si) = writes_argument else {
            panic!("expected select")
        };
        assert!(
            matches!(m.insts[si as usize].op, Op::Select(c, t, f) if c == flag && t == x && f == k0),
            "expected select and or-pair chain to collapse directly to `flag`"
        );
    }

    #[test]
    fn reconvergent_divergent_branch_in_loop_preserves_uniform_counter_phi() {
        let Kit {
            mut m,
            b: record,
            reads,
            writes,
            ..
        } = kit();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let k0 = m.i32(0);
        let k1 = m.i32(1);

        let begin = m.emit_dx_op(record, "waveActiveOp.i32", Attr::NoUnwind, i32t, 119, &[k0]);
        let limit = m.emit_dx_op(record, "waveActiveOp.i32", Attr::NoUnwind, i32t, 119, &[k1]);
        let header = m.new_block();
        let content = m.new_block();
        let arm_t = m.new_block();
        let arm_f = m.new_block();
        let latch = m.new_block();
        let exit = m.new_block();
        m.terminate(record, Term::Br(header));

        let index = m.phi(header, i32t);
        let rlf = m.emit_dx_op(
            header,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            i32t,
            118,
            &[index],
        );
        let helper = m.emit_dx_op(header, "isHelperLane.i1", Attr::ReadNone, i1t, 221, &[]);
        let uni_index = m.select(header, helper, index, rlf);
        let following = m.bin(header, Bin::Add, uni_index, k1);
        let more = m.cmp(header, pred::IULT, uni_index, limit);
        m.terminate(header, Term::CondBr(more, content, exit));

        // Divergent if/else diamond inside loop that reconverges cleanly at `latch`.
        let lane_value = m.call(content, reads, vec![uni_index, k0]);
        let div_condition = m.cmp(content, pred::EQ, lane_value, k0);
        m.terminate(content, Term::CondBr(div_condition, arm_t, arm_f));
        let _wt = m.call(arm_t, writes, vec![uni_index, k0]);
        m.terminate(arm_t, Term::Br(latch));
        let _wf = m.call(arm_f, writes, vec![uni_index, k1]);
        m.terminate(arm_f, Term::Br(latch));
        m.terminate(latch, Term::Br(header));

        m.set_phi(index, vec![(begin, record), (following, latch)]);
        m.terminate(exit, Term::Ret);

        m.optimise(ALL);

        for item in [record, header, content, arm_t, arm_f, latch, exit] {
            for &identifier in &m.blocks[item].body {
                if let Op::Call(f, _) = &m.insts[identifier as usize].op {
                    let name = &m.funcs[*f as usize].name;
                    assert!(
                        !name.starts_with("dx.op.waveReadLaneFirst"),
                        "uniform loop counter Phi with reconvergent inner branch should fold {name}"
                    );
                }
            }
        }
    }

    #[test]
    fn divergent_cbuffer_load_keeps_wave_read_lane_first() {
        let Kit {
            mut m,
            b: record,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let cbuf_ty = m.named_struct("dx.types.CBufRet.i32", vec![i32t; 4]);
        let h_ty = m.named_struct("dx.types.Handle", vec![i32t]);
        let k0 = m.i32(0);
        let bfalse = m.bool(false);

        let thread_id = m.emit_dx_op(record, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
        let emit_dx_operation_result = m.emit_dx_op(
            record,
            "createHandleFromHeap",
            Attr::ReadNone,
            h_ty,
            218,
            &[k0, bfalse, bfalse],
        );
        let cb = m.emit_dx_op(
            record,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            cbuf_ty,
            59,
            &[emit_dx_operation_result, thread_id],
        );
        let w0 = m.extract(record, cb, 0);
        let rlf = m.emit_dx_op(
            record,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            i32t,
            118,
            &[w0],
        );
        let _w = m.call(record, writes, vec![rlf, k0]);
        m.terminate(record, Term::Ret);

        m.optimise(ALL);
        let has_rlf = m.blocks[record]
            .body
            .iter()
            .any(|&identifier| m.wave_rlf_arg(V::Inst(identifier)).is_some());
        assert!(
            has_rlf,
            "divergent cbufferLoadLegacy row must not fold waveReadLaneFirst"
        );
    }

    #[test]
    fn fixed_reuses_reads_across_blocks_only_without_buffer_stores() {
        for has_store in [false, true] {
            let Diamond {
                k:
                    Kit {
                        mut m,
                        b,
                        reads,
                        writes,
                        ..
                    },
                x,
                y,
                other: another,
                join,
                ..
            } = diamond();
            let i32t = m.int(32);
            let fty = m.func_ty(i32t, vec![i32t, i32t]);
            let store_out = m.function("dx.op.storeOutput.i32", fty, Some(Attr::NoUnwind), false);
            let first = m.call(b, reads, vec![x, y]);
            if has_store {
                m.call(another, writes, vec![x, y]);
            }
            let second = m.call(join, reads, vec![x, y]);
            m.call(join, store_out, vec![first, second]);
            m.optimise(FIXED);
            let out_arguments = m.blocks[join]
                .body
                .iter()
                .find_map(|&this_body| match &m.insts[this_body as usize].op {
                    Op::Call(g, arguments)
                        if m.funcs[*g as usize].name == "dx.op.storeOutput.i32" =>
                    {
                        Some(arguments.clone())
                    }
                    _ => None,
                })
                .unwrap();
            assert_eq!(
                out_arguments,
                vec![first, if has_store { second } else { first }]
            );
        }
    }

    #[test]
    fn divergent_guarded_interval_scan_is_not_rewritten() {
        let Kit {
            mut m,
            b: record,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k4 = m.i32(4);
        let k5 = m.i32(5);
        let k64 = m.i32(64);
        let k176 = m.i32(176);
        let kneg1 = m.i32((-1i32) as u32);
        let bfalse = m.bool(false);
        let undef32 = m.undef(i32t);
        let k3_i8 = m.k(i8t, 8, 3);
        let resource_ty = m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let raw_handle = m.emit_dx_op(
            record,
            "createHandleFromHeap",
            Attr::ReadOnly,
            i32t,
            218,
            &[k0, k0, bfalse, bfalse],
        );
        let gid = m.emit_dx_op(record, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let lid = m.emit_dx_op(
            record,
            "threadIdInGroup.i32",
            Attr::ReadNone,
            i32t,
            95,
            &[k0],
        );
        let gbase = m.bin(record, Bin::Shl, gid, k5);
        let thread_id = m.bin(record, Bin::Add, gbase, lid);
        let cbuf_ty = m.named_struct("dx.types.CBufRet.i32", vec![i32t; 4]);
        let cbuf = m.emit_dx_op(
            record,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            cbuf_ty,
            59,
            &[raw_handle, k0],
        );
        let total = m.extract(record, cbuf, 0);
        let div_guard = m.cmp(record, pred::NE, lid, k0);
        let pre = m.new_block();
        let header = m.new_block();
        let latch = m.new_block();
        let located = m.new_block();
        let miss = m.new_block();
        let join = m.new_block();
        let outer_exit = m.new_block();

        m.terminate(record, Term::CondBr(div_guard, pre, outer_exit));
        m.terminate(pre, Term::Br(header));

        let i_phi = m.phi(header, i32t);
        let index = m.bin(header, Bin::Add, i_phi, k4);
        let off_mul = m.bin(header, Bin::Mul, index, k176);
        let byte_off = m.bin(header, Bin::Add, off_mul, k64);
        let raw_value = m.emit_dx_op(
            header,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            resource_ty,
            139,
            &[raw_handle, byte_off, undef32, k3_i8, k4],
        );
        let fs = m.extract(header, raw_value, 0);
        let begin = m.cast(header, Cast::Bitcast, fs, i32t);
        let fl = m.extract(header, raw_value, 1);
        let length = m.cast(header, Cast::Bitcast, fl, i32t);
        let finish = m.bin(header, Bin::Add, begin, length);
        let c1 = m.cmp(header, pred::IULE, begin, thread_id);
        let c2 = m.cmp(header, pred::IUGT, finish, thread_id);
        let hit = m.bin(header, Bin::And, c1, c2);
        m.terminate(header, Term::CondBr(hit, located, latch));

        let next_i = m.bin(latch, Bin::Add, i_phi, k1);
        let dc = m.cmp(latch, pred::IUGE, next_i, total);
        m.terminate(latch, Term::CondBr(dc, miss, header));

        m.terminate(located, Term::Br(join));
        m.terminate(miss, Term::Br(join));
        let resource = m.phi(join, i32t);
        m.set_phi(i_phi, vec![(k0, pre), (next_i, latch)]);
        m.set_phi(resource, vec![(index, located), (kneg1, miss)]);
        m.call(join, writes, vec![resource, k0]);
        m.terminate(join, Term::Br(outer_exit));
        m.terminate(outer_exit, Term::Ret);

        m.optimise(ALL);
        assert!(
            !m.funcs
                .iter()
                .any(|function| function.name == "dx.op.waveActiveBallot"),
            "divergent-guarded interval scan must not be rewritten to waveActiveBallot"
        );
    }

    #[test]
    fn literal_quad_zero_does_not_absorb_exceptional_operands() {
        use crate::emit::shader::Shader;

        let mut this_shader = Shader::new(true);
        this_shader.m.set_pixel(true);
        let this_entry = this_shader.entry;
        let zero = this_shader.m.f32(0);
        let lane = this_shader.m.i32(0);
        let read = this_shader.op(
            this_entry,
            "quadReadLaneAt.f32",
            Attr::NoUnwind,
            this_shader.t.f32,
            122,
            &[zero, lane],
        );
        let V::Inst(instruction) = read else {
            unreachable!()
        };
        assert_eq!(this_shader.m.simplify(instruction, &mut false), Some(zero));
        for bit_pattern in [0x8000_0000, 0xbf80_0000, 0x7f80_0000, 0x7fc0_1234, 1] {
            let another = this_shader.m.f32(bit_pattern);
            for operation in [Bin::Mul, Bin::Add] {
                let V::Inst(instruction) = this_shader.m.bin(this_entry, operation, another, zero)
                else {
                    unreachable!()
                };
                assert_eq!(this_shader.m.simplify(instruction, &mut false), None);
            }
        }
    }

    #[test]
    fn literal_quad_keeps_screened_regressor() {
        use crate::emit::{by_hash, shader::Shader};

        let _hash = by_hash::enter_hash(0xd1ba_b293_b985_5d7a);
        let mut this_shader = Shader::new(true);
        this_shader.m.set_pixel(true);
        let zero = this_shader.m.i32(0);
        let folder = this_shader.m.i8(0);
        let x = this_shader.op(
            this_shader.entry,
            "quadOp.i32",
            Attr::NoUnwind,
            this_shader.t.i32,
            123,
            &[zero, folder],
        );
        let V::Inst(instruction) = x else {
            unreachable!()
        };
        assert_eq!(this_shader.m.simplify(instruction, &mut false), None);
    }

    #[test]
    fn literal_quad_zeros_propagate_through_averaging() {
        use crate::emit::shader::Shader;

        let mut s = Shader::new(true);
        s.m.set_pixel(true);
        let this_entry = s.entry;
        let zero = s.m.i32(0);
        let folder = s.m.i8(0);
        let x = s.op(
            this_entry,
            "quadOp.i32",
            Attr::NoUnwind,
            s.t.i32,
            123,
            &[zero, folder],
        );
        let x = s.m.cast(this_entry, Cast::Bitcast, x, s.t.f32);
        let running_sum = s.m.bin(this_entry, Bin::Add, x, x);
        let factor = s.m.f32(0.25f32.to_bits());
        let average = s.m.bin(this_entry, Bin::Mul, factor, running_sum);
        let z = s.m.f32(0);
        let pointer = s.m.global("out", s.t.f32, 3);
        s.m.store(this_entry, pointer, average);
        s.m.terminate(this_entry, Term::Ret);
        s.m.optimise(FOLD);
        assert!(
            s.m.blocks[this_entry]
                .body
                .iter()
                .any(|&i| { matches!(s.m.insts[i as usize].op, Op::Store(_, v) if v == z) })
        );
    }

    #[test]
    fn literal_quad_reads_preserve_bits_after_discard() {
        use crate::emit::shader::Shader;

        let mut this_shader = Shader::new(true);
        this_shader.m.set_pixel(true);
        let this_entry = this_shader.entry;
        let pointer = this_shader.m.global("out", this_shader.t.i32, 3);
        let input = this_shader.m.load(this_entry, pointer);
        let zero = this_shader.m.i32(0);
        let condition = this_shader.m.cmp(this_entry, pred::EQ, input, zero);
        this_shader.op(
            this_entry,
            "discard",
            Attr::NoUnwind,
            this_shader.t.void,
            82,
            &[condition],
        );
        let mut value = zero;
        for chosen_mode in 0..=2 {
            let folder = this_shader.m.i8(chosen_mode);
            value = this_shader.op(
                this_entry,
                "quadOp.i32",
                Attr::NoUnwind,
                this_shader.t.i32,
                123,
                &[value, folder],
            );
        }
        this_shader.m.store(this_entry, pointer, value);
        let output = this_shader.m.global("bits", this_shader.t.f32, 3);
        let mut expected = vec![zero];
        for (lane, bit_pattern) in [0x8000_0000, 0x7fc0_1234, 0x7f80_0001, 1]
            .into_iter()
            .enumerate()
        {
            let f32_result = this_shader.m.f32(bit_pattern);
            let i32_result = this_shader.m.i32(lane as u32);
            let operation_result = this_shader.op(
                this_entry,
                "quadReadLaneAt.f32",
                Attr::NoUnwind,
                this_shader.t.f32,
                122,
                &[f32_result, i32_result],
            );
            let folder = this_shader.m.i8(2);
            let result = this_shader.op(
                this_entry,
                "quadOp.f32",
                Attr::NoUnwind,
                this_shader.t.f32,
                123,
                &[operation_result, folder],
            );
            this_shader.m.store(this_entry, output, result);
            expected.push(f32_result);
        }
        this_shader.m.terminate(this_entry, Term::Ret);
        this_shader.m.optimise(FOLD | DEAD);
        let stored: Vec<_> = this_shader.m.blocks[this_entry]
            .body
            .iter()
            .filter_map(
                |&this_body| match this_shader.m.insts[this_body as usize].op {
                    Op::Store(_, v) => Some(v),
                    _ => None,
                },
            )
            .collect();
        assert_eq!(stored, expected);
    }

    #[test]
    fn literal_quad_reads_require_pixel_literals_and_valid_immediates() {
        use crate::emit::shader::Shader;

        let mut this_shader = Shader::new(true);
        let this_entry = this_shader.entry;
        let type_id = this_shader.t.i32;
        let pointer = this_shader.m.global("in", type_id, 3);
        let dynamic = this_shader.m.load(this_entry, pointer);
        let undef = this_shader.m.undef(type_id);
        let value = this_shader.m.i32(0xdead_beef);
        let folder = this_shader.m.i8(0);
        let bad_folder = this_shader.m.i8(3);
        let lane = this_shader.m.i32(3);
        let bad_lane = this_shader.m.i32(4);
        for (name, opcode, x, k, folds) in [
            ("quadOp.i32", 123, value, folder, true),
            ("quadOp.i32", 123, undef, folder, false),
            ("quadOp.i32", 123, dynamic, folder, false),
            ("quadOp.i32", 123, value, bad_folder, false),
            ("quadOp.i32", 122, value, folder, false),
            ("quadReadLaneAt.i32", 122, value, lane, true),
            ("quadReadLaneAt.i32", 122, value, bad_lane, false),
            ("quadReadLaneAt.i32", 122, value, dynamic, false),
            ("quadReadLaneAt.i32", 122, undef, lane, false),
            ("quadReadLaneAt.i32", 123, value, lane, false),
        ] {
            let V::Inst(instruction) =
                this_shader.op(this_entry, name, Attr::NoUnwind, type_id, opcode, &[x, k])
            else {
                unreachable!()
            };
            for pixel in [false, true] {
                this_shader.m.set_pixel(pixel);
                assert_eq!(
                    this_shader.m.simplify(instruction, &mut false),
                    (pixel && folds).then_some(value)
                );
            }
        }
    }

    #[test]
    fn quad_differences_fold_to_fine_derivatives() {
        use crate::emit::shader::Shader;
        for (entire, split) in [(true, false), (false, false), (true, true)] {
            let mut s = Shader::new(true);
            let this_entry = s.entry;
            let global_result = s.m.global("out", s.t.f32, 3);
            let load_result = s.m.load(this_entry, global_result);
            let x = s.m.cast(this_entry, Cast::Bitcast, load_result, s.t.i32);
            let lanes = std::array::from_fn::<_, 4, _>(|lane| {
                let lane = s.m.i32(lane as u32);
                let operation_result = s.op(
                    this_entry,
                    "quadReadLaneAt.i32",
                    Attr::NoUnwind,
                    s.t.i32,
                    122,
                    &[x, lane],
                );
                s.m.cast(this_entry, Cast::Bitcast, operation_result, s.t.f32)
            });
            let content = if split {
                let following = s.m.new_block();
                s.m.terminate(this_entry, Term::Br(following));
                following
            } else {
                this_entry
            };
            if entire {
                s.m.mark_whole_quad(this_entry);
                s.m.mark_whole_quad(content);
            }
            let pairs = [(1, 0, 85), (2, 0, 86), (3, 2, 85), (3, 1, 86), (0, 1, 0)];
            for (first, z, _) in pairs {
                let difference = s.m.bin(content, Bin::Sub, lanes[first], lanes[z]);
                s.m.store(content, global_result, difference);
            }
            s.m.terminate(content, Term::Ret);
            s.m.optimise(FOLD | DEAD);
            let broadcast: Vec<u32> = s.m.blocks[content]
                .body
                .iter()
                .copied()
                .filter(|&id| {
                    matches!(
                        &s.m.insts[id as usize].op,
                        Op::Call(fn_id, _) if s.m.funcs[*fn_id as usize].name == "dx.op.quadReadLaneAt.f32"
                    )
                })
                .collect();
            if !entire || split {
                assert!(broadcast.is_empty());
                continue;
            }
            assert_eq!(broadcast.len(), 4);
            for (&bc_id, (_, lane, der)) in broadcast.iter().zip(pairs) {
                let Op::Call(_, ref arguments) = s.m.insts[bc_id as usize].op else {
                    unreachable!()
                };
                assert_eq!(s.m.int_k(arguments[2]), Some((32, lane as u64)));
                let V::Inst(fine_id) = arguments[1] else {
                    panic!("expected derivative call");
                };
                let Op::Call(df, ref dargs) = s.m.insts[fine_id as usize].op else {
                    panic!("expected derivative call");
                };
                assert_eq!(s.m.funcs[df as usize].name, "dx.op.unary.f32");
                assert_eq!(s.m.int_k(dargs[0]), Some((32, der as u64)));
                assert_eq!(dargs[1], load_result);
            }
        }
    }

    #[test]
    fn guarded_uses_keep_derivatives_sound() {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(true);
        let record = s.entry;
        let pointer = s.m.global("v", s.t.i32, 3);
        let x = s.m.load(record, pointer);
        let y = s.m.load(record, pointer);
        let zero = s.m.i32(0);
        let single = s.m.i32(1);
        let lock_guard = s.m.cmp(record, pred::NE, x, zero);
        let inner = s.m.select(record, lock_guard, x, y);
        let running_sum = s.m.bin(record, Bin::Add, inner, single);
        let float = s.m.cast(record, Cast::Bitcast, running_sum, s.t.f32);
        let deriv = s.op(record, "unary.f32", Attr::ReadNone, s.t.f32, 83, &[float]);
        let bit_pattern = s.m.cast(record, Cast::Bitcast, deriv, s.t.i32);
        let result = s.m.select(record, lock_guard, bit_pattern, x);
        s.m.store(record, pointer, result);
        s.m.terminate(record, Term::Ret);
        s.m.optimise(FOLD | DEAD);
        let V::Inst(sum_id) = running_sum else {
            unreachable!()
        };
        assert!(
            matches!(s.m.insts[sum_id as usize].op, Op::Bin(Bin::Add, v, _, _) if v == inner),
            "guarded_facts must not eliminate select feeding DerivCoarseX (opcode 83)"
        );
    }

    #[test]
    fn coalesce_raw_loads_peels_umin_and_slot_shifts() {
        use crate::emit::shader::{CONSTANTS_REACH, SLOT_SHIFTS, Shader};
        let mut this_shader = Shader::new(false);
        this_shader.threads = Some([64, 1, 1]);
        let this_entry = this_shader.entry;
        let zero = this_shader.m.i32(0);
        let reach = this_shader.m.i32(CONSTANTS_REACH as u32);
        let thread_id = this_shader.op(
            this_entry,
            "threadId.i32",
            Attr::ReadNone,
            this_shader.t.i32,
            93,
            &[zero],
        );
        let uav = this_shader.root_uav_handle(0);
        let sh_h = this_shader.root_srv_handle(SLOT_SHIFTS);
        let srv = this_shader.root_srv_handle(1);
        let u = this_shader.m.undef(this_shader.t.i32);
        let m1 = this_shader.m.i8(1);
        let al4 = this_shader.m.i32(4);

        let resource_result_i32 = this_shader
            .m
            .named_struct("dx.types.ResRet.i32", vec![this_shader.t.i32; 5]);
        let sh_load = this_shader.op(
            this_entry,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            resource_result_i32,
            139,
            &[sh_h, zero, u, m1, al4],
        );
        let slot_shift = this_shader.m.extract(this_entry, sh_load, 0);

        let dyn_raw = this_shader.op(
            this_entry,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            resource_result_i32,
            139,
            &[srv, thread_id, u, m1, al4],
        );
        let dyn_base = this_shader.m.extract(this_entry, dyn_raw, 0);
        let clamped_base = this_shader.op(
            this_entry,
            "binary.i32",
            Attr::ReadNone,
            this_shader.t.i32,
            40,
            &[dyn_base, reach],
        );
        let base_sum = this_shader
            .m
            .bin(this_entry, Bin::Add, clamped_base, slot_shift);

        let mut xs = Vec::new();
        for item in [0u32, 4, 8, 12] {
            let off = if item == 0 {
                base_sum
            } else {
                let kv = this_shader.m.i32(item);
                this_shader.m.bin(this_entry, Bin::Add, base_sum, kv)
            };
            this_shader.clamped.insert(off);
            let ld = this_shader.op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                this_shader.t.res_ret,
                139,
                &[srv, off, u, m1, al4],
            );
            xs.push(this_shader.m.extract(this_entry, ld, 0));
        }
        let s0 = this_shader.m.bin(this_entry, Bin::Add, xs[0], xs[1]);
        let s1 = this_shader.m.bin(this_entry, Bin::Add, xs[2], xs[3]);
        let running_sum = this_shader.m.bin(this_entry, Bin::Add, s0, s1);
        let bit_pattern =
            this_shader
                .m
                .cast(this_entry, Cast::Bitcast, running_sum, this_shader.t.i32);
        this_shader.op(
            this_entry,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            this_shader.t.void,
            140,
            &[uav, zero, u, bit_pattern, u, u, u, m1, al4],
        );
        this_shader.m.terminate(this_entry, Term::Ret);
        this_shader.m.optimise(ALL);

        let masks: Vec<u64> = this_shader.m.blocks[this_entry]
            .body
            .iter()
            .filter_map(
                |&identifier| match &this_shader.m.insts[identifier as usize].op {
                    Op::Call(f, arguments)
                        if this_shader.m.funcs[*f as usize].name == "dx.op.rawBufferLoad.f32" =>
                    {
                        this_shader.m.int_k(arguments[4]).map(|(_, k)| k)
                    }
                    _ => None,
                },
            )
            .collect();
        assert_eq!(
            masks,
            vec![15],
            "expected 4 clamped_base + slot_shift loads to coalesce to mask=15"
        );
    }

    #[derive(Clone, Copy, Debug)]
    enum Through {
        All,
        AllD2,
        Finish,
    }

    const SATURATING_PAIRS: [[u32; 2]; 2] = [[80, 84], [92, 96]];
    const THROUGH: [Through; 3] = [Through::All, Through::AllD2, Through::Finish];

    fn saturating_clamp_pair_masks(
        base_mask: Option<u32>,
        offsets: [u32; 2],
        through: Through,
    ) -> Vec<u64> {
        use crate::emit::shader::Shader;
        let mut this_shader = Shader::new(false);
        this_shader.threads = Some([64, 1, 1]);
        let this_entry = this_shader.entry;
        let zero = this_shader.m.i32(0);
        let thread_id = this_shader.op(
            this_entry,
            "threadId.i32",
            Attr::ReadNone,
            this_shader.t.i32,
            93,
            &[zero],
        );
        let uav = this_shader.root_uav_handle(0);
        let srv = this_shader.root_srv_handle(1);
        let u = this_shader.m.undef(this_shader.t.i32);
        let m1 = this_shader.m.i8(1);
        let al4 = this_shader.m.i32(4);
        let four = this_shader.m.i32(4);
        let limit = this_shader.m.i32(0x7FFF_FFC0);
        let resource_result_i32 = this_shader
            .m
            .named_struct("dx.types.ResRet.i32", vec![this_shader.t.i32; 5]);
        let dyn_raw = this_shader.op(
            this_entry,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            resource_result_i32,
            139,
            &[srv, thread_id, u, m1, al4],
        );
        let mut dyn_v = this_shader.m.extract(this_entry, dyn_raw, 0);
        if let Some(bit_mask) = base_mask {
            let mask_v = this_shader.m.i32(bit_mask);
            dyn_v = this_shader.m.bin(this_entry, Bin::And, dyn_v, mask_v);
        }
        let base = this_shader.m.bin(this_entry, Bin::Shl, dyn_v, four);
        let mut xs = Vec::new();
        for displacement in offsets {
            let kv = this_shader.m.i32(displacement);
            let address = this_shader.m.bin(this_entry, Bin::Add, base, kv);
            let clamped = this_shader.op(
                this_entry,
                "binary.i32",
                Attr::ReadNone,
                this_shader.t.i32,
                40,
                &[address, limit],
            );
            let ld = this_shader.op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                this_shader.t.res_ret,
                139,
                &[srv, clamped, u, m1, al4],
            );
            xs.push(this_shader.m.extract(this_entry, ld, 0));
        }
        let running_sum = this_shader.m.bin(this_entry, Bin::Add, xs[0], xs[1]);
        let bit_pattern =
            this_shader
                .m
                .cast(this_entry, Cast::Bitcast, running_sum, this_shader.t.i32);
        this_shader.op(
            this_entry,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            this_shader.t.void,
            140,
            &[uav, zero, u, bit_pattern, u, u, u, m1, al4],
        );
        this_shader.m.terminate(this_entry, Term::Ret);
        match through {
            Through::All => this_shader.m.optimise(ALL),
            Through::AllD2 => {
                let context = OptContext {
                    is_compute: true,
                    threads: Some([64, 1, 1]),
                    host_wave: 32,
                    ..OptContext::default()
                };
                this_shader.m.optimise_with(ALL | D2, &context);
            }
            Through::Finish => {
                this_shader.optimise_for_finish();
            }
        }
        this_shader.m.blocks[this_entry]
            .body
            .iter()
            .filter_map(
                |&identifier| match &this_shader.m.insts[identifier as usize].op {
                    Op::Call(f, arguments)
                        if this_shader.m.funcs[*f as usize].name == "dx.op.rawBufferLoad.f32" =>
                    {
                        this_shader.m.int_k(arguments[4]).map(|(_, k)| k)
                    }
                    _ => None,
                },
            )
            .collect()
    }

    #[derive(Clone, Copy, Debug)]
    enum Route {
        Fold,
        Wavesplit,
        AllD2,
        Finish,
    }

    #[derive(Clone, Copy, Debug)]
    enum Broadcast {
        Counter,
        FirstLane,
    }

    fn loop_exit_broadcast_reads(divergent_exit: bool, of: Broadcast, route: Route) -> usize {
        use crate::emit::shader::Shader;
        let mut this_shader = Shader::new(false);
        this_shader.threads = Some([64, 1, 1]);
        let record = this_shader.entry;
        let header = this_shader.m.new_block();
        let latch = this_shader.m.new_block();
        let exit = this_shader.m.new_block();
        let zero = this_shader.m.i32(0);
        let single = this_shader.m.i32(1);
        let four = this_shader.m.i32(4);
        let thread_id = this_shader.op(
            record,
            "threadId.i32",
            Attr::ReadNone,
            this_shader.t.i32,
            93,
            &[zero],
        );
        let gid = this_shader.op(
            record,
            "groupId.i32",
            Attr::ReadNone,
            this_shader.t.i32,
            94,
            &[zero],
        );
        let bound = if divergent_exit { thread_id } else { gid };
        this_shader.m.terminate(record, Term::Br(header));
        let counter = this_shader.m.phi(header, this_shader.t.i32);
        let source = match of {
            Broadcast::Counter => counter,
            Broadcast::FirstLane => this_shader.op(
                header,
                "waveReadLaneFirst.i32",
                Attr::NoUnwind,
                this_shader.t.i32,
                118,
                &[thread_id],
            ),
        };
        let more = this_shader.m.cmp(header, pred::IULT, counter, bound);
        this_shader
            .m
            .terminate(header, Term::CondBr(more, latch, exit));
        let following = this_shader.m.bin(latch, Bin::Add, counter, single);
        this_shader.m.terminate(latch, Term::Br(header));
        this_shader
            .m
            .set_phi(counter, vec![(zero, record), (following, latch)]);
        let broadcast = this_shader.op(
            exit,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            this_shader.t.i32,
            118,
            &[source],
        );
        let uav = this_shader.root_uav_handle(0);
        let u = this_shader.m.undef(this_shader.t.i32);
        let m1 = this_shader.m.i8(1);
        let address = this_shader.m.bin(exit, Bin::Mul, thread_id, four);
        this_shader.op(
            exit,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            this_shader.t.void,
            140,
            &[uav, address, u, broadcast, u, u, u, m1, four],
        );
        this_shader.m.terminate(exit, Term::Ret);
        let context = OptContext {
            is_compute: true,
            threads: Some([64, 1, 1]),
            host_wave: 32,
            ..OptContext::default()
        };
        match route {
            Route::Fold => {
                this_shader.m.fold_uniform_wave_reads();
            }
            Route::Wavesplit => {
                this_shader.m.pass_wavesplit(&context);
            }
            Route::AllD2 => this_shader.m.optimise_with(ALL | D2, &context),
            Route::Finish => {
                this_shader.optimise_for_finish();
            }
        }
        let reached = this_shader.m.reached();
        let callee = |v: V| match v {
            V::Inst(instruction) => match &this_shader.m.insts[instruction as usize].op {
                Op::Call(f, arguments) => Some((
                    this_shader.m.funcs[*f as usize].name.as_str(),
                    arguments.clone(),
                )),
                _ => None,
            },
            _ => None,
        };
        let stored: Vec<V> = this_shader
            .m
            .blocks
            .iter()
            .enumerate()
            .filter(|&(index, _)| reached[index])
            .flat_map(|(_, block)| block.body.iter().copied())
            .filter_map(|item| callee(V::Inst(item)))
            .filter(|(name, _)| name.starts_with("dx.op.rawBufferStore."))
            .map(|(_, arguments)| arguments[4])
            .collect();
        assert_eq!(stored.len(), 1);
        let mut v = stored[0];
        let mut reads = 0;
        while let Some((name, arguments)) = callee(v)
            && name.starts_with("dx.op.waveReadLaneFirst.")
        {
            reads += 1;
            v = arguments[1];
        }
        reads
    }

    const ROUTES: [Route; 4] = [Route::Fold, Route::Wavesplit, Route::AllD2, Route::Finish];

    #[test]
    fn keeps_a_first_lane_read_of_a_value_that_left_a_divergent_loop() {
        for route in ROUTES {
            assert_eq!(
                loop_exit_broadcast_reads(true, Broadcast::Counter, route),
                1,
                "{route:?}"
            );
            assert_eq!(
                loop_exit_broadcast_reads(true, Broadcast::FirstLane, route),
                2,
                "{route:?}"
            );
        }
    }

    #[test]
    fn folds_a_first_lane_read_of_a_value_that_left_a_uniform_loop() {
        let counter: Vec<usize> = ROUTES
            .iter()
            .map(|&route| loop_exit_broadcast_reads(false, Broadcast::Counter, route))
            .collect();
        assert_eq!(counter, [0, 1, 0, 0]);
        let first_lane: Vec<usize> = ROUTES
            .iter()
            .map(|&route| loop_exit_broadcast_reads(false, Broadcast::FirstLane, route))
            .collect();
        assert_eq!(first_lane, [2, 1, 1, 1]);
    }

    fn loop_exit_ballot_of_a_first_lane_read(route: Route) -> usize {
        use crate::emit::shader::Shader;
        let mut this_shader = Shader::new(false);
        this_shader.threads = Some([64, 1, 1]);
        let record = this_shader.entry;
        let header = this_shader.m.new_block();
        let side = this_shader.m.new_block();
        let tail = this_shader.m.new_block();
        let exit = this_shader.m.new_block();
        let zero = this_shader.m.i32(0);
        let single = this_shader.m.i32(1);
        let four = this_shader.m.i32(4);
        let sixty_four = this_shader.m.i32(64);
        let yes = this_shader.m.bool(true);
        let uav = this_shader.root_uav_handle(0);
        let u = this_shader.m.undef(this_shader.t.i32);
        let m1 = this_shader.m.i8(1);
        let fouri32 = this_shader
            .m
            .named_struct("dx.types.fouri32", vec![this_shader.t.i32; 4]);
        let identifier = this_shader.op(
            record,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            this_shader.t.i32,
            96,
            &[],
        );
        let gid = this_shader.op(
            record,
            "groupId.i32",
            Attr::ReadNone,
            this_shader.t.i32,
            94,
            &[zero],
        );
        this_shader.m.terminate(record, Term::Br(header));
        let phi_result = this_shader.m.phi(header, this_shader.t.i32);
        let first = this_shader.m.cmp(header, pred::EQ, identifier, zero);
        let x = this_shader.op(
            header,
            "waveReadLaneFirst.i1",
            Attr::NoUnwind,
            this_shader.t.i1,
            118,
            &[first],
        );
        let odd = this_shader.m.bin(header, Bin::And, gid, single);
        let take = this_shader.m.cmp(header, pred::NE, odd, zero);
        this_shader
            .m
            .terminate(header, Term::CondBr(take, side, tail));
        let slot = this_shader.m.bin(side, Bin::Add, identifier, sixty_four);
        let side_address = this_shader.m.bin(side, Bin::Mul, slot, four);
        this_shader.op(
            side,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            this_shader.t.void,
            140,
            &[uav, side_address, u, phi_result, u, u, u, m1, four],
        );
        this_shader.m.terminate(side, Term::Br(tail));
        let y = this_shader.op(
            tail,
            "waveReadLaneFirst.i1",
            Attr::NoUnwind,
            this_shader.t.i1,
            118,
            &[x],
        );
        let following = this_shader.m.bin(tail, Bin::Add, phi_result, single);
        let more = this_shader.m.cmp(tail, pred::IULT, phi_result, identifier);
        this_shader
            .m
            .terminate(tail, Term::CondBr(more, header, exit));
        this_shader
            .m
            .set_phi(phi_result, vec![(zero, record), (following, tail)]);
        let everything = this_shader.op(
            exit,
            "waveActiveBallot",
            Attr::NoUnwind,
            fouri32,
            116,
            &[yes],
        );
        let extract_result = this_shader.m.extract(exit, everything, 0);
        let some = this_shader.op(exit, "waveActiveBallot", Attr::NoUnwind, fouri32, 116, &[y]);
        let result = this_shader.m.extract(exit, some, 0);
        let output = this_shader.m.bin(exit, Bin::Xor, extract_result, result);
        let address = this_shader.m.bin(exit, Bin::Mul, identifier, four);
        this_shader.op(
            exit,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            this_shader.t.void,
            140,
            &[uav, address, u, output, u, u, u, m1, four],
        );
        this_shader.m.terminate(exit, Term::Ret);
        let context = OptContext {
            is_compute: true,
            threads: Some([64, 1, 1]),
            host_wave: 32,
            ..OptContext::default()
        };
        match route {
            Route::Fold => {
                this_shader.m.fold_uniform_wave_reads();
            }
            Route::Wavesplit => {
                this_shader.m.pass_wavesplit(&context);
            }
            Route::AllD2 => this_shader.m.optimise_with(ALL | D2, &context),
            Route::Finish => {
                this_shader.optimise_for_finish();
            }
        }
        let reached = this_shader.m.reached();
        let stored: Vec<V> = this_shader
            .m
            .blocks
            .iter()
            .enumerate()
            .filter(|&(index, _)| reached[index])
            .flat_map(|(_, block)| block.body.iter().copied())
            .filter_map(|item| match &this_shader.m.insts[item as usize].op {
                Op::Call(f, arguments)
                    if this_shader.m.funcs[*f as usize]
                        .name
                        .starts_with("dx.op.rawBufferStore.") =>
                {
                    Some(arguments[4])
                }
                _ => None,
            })
            .collect();
        assert_eq!(stored.len(), 2);
        let mut visited = HashSet::default();
        let mut stack = stored;
        let mut live_predicate_ballots = 0;
        while let Some(v) = stack.pop() {
            let V::Inst(instruction) = v else { continue };
            if !visited.insert(instruction) {
                continue;
            }
            let operation = &this_shader.m.insts[instruction as usize].op;
            if let Op::Call(f, args) = operation
                && this_shader.m.funcs[*f as usize].name == "dx.op.waveActiveBallot"
                && !matches!(args[1], V::Const(_))
            {
                live_predicate_ballots += 1;
            }
            for_each_operand(operation, |w| stack.push(w));
        }
        live_predicate_ballots
    }

    #[test]
    fn keeps_an_exit_ballot_of_a_first_lane_read_that_left_a_divergent_loop() {
        for route in [Route::Wavesplit, Route::AllD2, Route::Finish] {
            assert_eq!(loop_exit_ballot_of_a_first_lane_read(route), 1, "{route:?}");
        }
    }

    #[test]
    fn coalesce_raw_loads_refuses_saturable_peeled_clamps() {
        for offsets in SATURATING_PAIRS {
            for through in THROUGH {
                assert_eq!(
                    saturating_clamp_pair_masks(None, offsets, through),
                    vec![1, 1],
                    "{offsets:?} {through:?}"
                );
            }
        }
    }

    #[test]
    fn coalesce_raw_loads_keeps_peeled_clamps_proven_inactive() {
        for offsets in SATURATING_PAIRS {
            for through in THROUGH {
                assert_eq!(
                    saturating_clamp_pair_masks(Some(0xFFFF), offsets, through),
                    vec![3],
                    "{offsets:?} {through:?}"
                );
            }
        }
    }

    #[test]
    fn raw_run_range_counts_the_base_bound_offset_span_and_shift() {
        let mut module = Module::default();
        let i32t = module.int(32);
        let block = module.new_block();
        let wide = module.i32(0xFFFF_FFFF);
        let narrow = module.i32(0xFFFF);
        let thread_id = module.undef(i32t);
        let bounded = module.bin(block, Bin::And, thread_id, narrow);
        let unbounded = module.bin(block, Bin::Or, thread_id, wide);
        assert!(module.raw_run_in_range(None, 0x7FFF_FFA4, 12, 0));
        assert!(!module.raw_run_in_range(None, 0x7FFF_FFA4, 12, 4));
        assert!(!module.raw_run_in_range(None, u32::MAX, 12, 0));
        assert!(module.raw_run_in_range(Some(bounded), 92, 4, 12));
        assert!(!module.raw_run_in_range(Some(unbounded), 92, 4, 0));
    }

    #[test]
    fn coalesce_raw_loads_handles_constant_runs_at_the_top_of_u32() {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let this_entry = s.entry;
        let zero = s.m.i32(0);
        let uav = s.root_uav_handle(0);
        let srv = s.root_srv_handle(1);
        let u = s.m.undef(s.t.i32);
        let m1 = s.m.i8(1);
        let al4 = s.m.i32(4);
        let mut xs = Vec::new();
        for (k, bit_mask) in [(u32::MAX - 7, 1), (u32::MAX - 3, 3)] {
            let address = s.m.i32(k);
            let bit_mask = s.m.i8(bit_mask);
            let ld = s.op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[srv, address, u, bit_mask, al4],
            );
            if let V::Inst(instruction) = ld
                && let Op::Call(_, arguments) = &mut s.m.insts[instruction as usize].op
            {
                arguments[2] = address;
            }
            xs.push(s.m.extract(this_entry, ld, 0));
        }
        let running_sum = s.m.bin(this_entry, Bin::Add, xs[0], xs[1]);
        let bit_pattern = s.m.cast(this_entry, Cast::Bitcast, running_sum, s.t.i32);
        s.op(
            this_entry,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, zero, u, bit_pattern, u, u, u, m1, al4],
        );
        s.m.terminate(this_entry, Term::Ret);
        assert!(!s.m.coalesce_raw_loads());
        let loads = s.m.blocks[this_entry]
            .body
            .iter()
            .filter(|&&id| matches!(&s.m.insts[id as usize].op, Op::Call(f, _) if s.m.funcs[*f as usize].name == "dx.op.rawBufferLoad.f32"))
            .count();
        assert_eq!(loads, 2);
    }

    #[test]
    fn table_word_join_preserves_selected_addresses_and_access_scope() {
        use crate::emit::shader::{SLOT_TABLES, Shader};
        for case in [
            "merge",
            "other binding",
            "extra use",
            "side exit",
            "after read",
            "quad",
            "alignment",
            "shared allocation",
            "wave64",
            "graphics",
        ] {
            let mut s = Shader::new(false);
            let left = s.m.new_block();
            let right = s.m.new_block();
            let join = s.m.new_block();
            let edge = s.m.new_block();
            let result = s.m.named_struct("dx.types.ResRet.i32", vec![s.t.i32; 5]);
            let raw_handle = s.root_srv_handle(SLOT_TABLES);
            let alt = if case == "other binding" {
                s.root_srv_handle(SLOT_SHIFTS)
            } else {
                raw_handle
            };
            let condition = s.m.bool(true);
            let zero = s.m.i32(0);
            let four = s.m.i32(4);
            let undef = s.m.undef(s.t.i32);
            let bit_mask = s.m.i8(1);
            let rhs_align = if case == "alignment" {
                s.m.i32(8)
            } else {
                four
            };
            s.m.terminate(s.entry, Term::CondBr(condition, left, right));
            let mut data_words = Vec::new();
            for (block, h, address, alignment) in [
                (left, raw_handle, zero, four),
                (right, alt, four, rhs_align),
            ] {
                let raw_value = s.op(
                    block,
                    "rawBufferLoad.i32",
                    Attr::ReadOnly,
                    result,
                    139,
                    &[h, address, undef, bit_mask, alignment],
                );
                data_words.push(s.m.extract(block, raw_value, 0));
                s.m.terminate(block, Term::Br(join));
            }
            if case == "after read" {
                s.m.bin(left, Bin::Add, zero, four);
            }
            if case == "side exit" {
                s.m.terminate(right, Term::CondBr(condition, join, edge));
            }
            s.m.terminate(edge, Term::Ret);
            if case == "quad" {
                s.m.whole_quad.insert(right);
            }
            let phi = s.m.phi(join, s.t.i32);
            s.m.set_phi(phi, vec![(data_words[0], left), (data_words[1], right)]);
            if case == "extra use" {
                let another = s.m.phi(join, s.t.i32);
                s.m.set_phi(another, vec![(data_words[0], left), (zero, right)]);
            }
            s.m.terminate(join, Term::Ret);
            let context = OptContext {
                is_compute: case != "graphics",
                host_wave: if case == "wave64" { 64 } else { 32 },
                total_lds_dwords: u32::from(case == "shared allocation"),
                ..OptContext::default()
            };
            assert_eq!(
                s.m.merge_table_word_edges(&context),
                case == "merge",
                "{case}"
            );
            if case == "merge" {
                let addr = s.m.blocks[join].phis[0];
                assert!(matches!(&s.m.insts[addr as usize].op, Op::Phi(edges)
                    if *edges == [(zero, left), (four, right)]));
                assert!(s.m.blocks[left].body.is_empty() && s.m.blocks[right].body.is_empty());
                let Op::Call(_, arguments) = &s.m.insts[s.m.blocks[join].body[0] as usize].op
                else {
                    panic!()
                };
                assert_eq!(arguments[2], V::Inst(addr));
            }
            assert!(s.m.well_formed().is_ok(), "{case}");
        }
    }

    #[test]
    fn e3_demand_sink_sinks_only_exit_path_loads_and_obeys_4_rules() {
        use crate::emit::shader::Shader;
        use crate::emit::with_e3_demand_sink;

        // CFG: entry(b0) -> CondBr(c, work(b1), early_exit(b2))
        // b0 performs a read-only rawBufferLoad + Extract used ONLY in b1 (not b2!).
        // DEMAND-SINK must sink the load + extract into b1 (reducing exit-path loads 1 -> 0).
        let mut this_shader = Shader::new(false);
        let b0 = this_shader.entry;
        let block = this_shader.m.new_block();
        let b2 = this_shader.m.new_block();
        let root_srv_handle_result = this_shader.root_srv_handle(crate::emit::shader::SLOT_TABLES);
        let z = this_shader.m.i32(0);
        let u = this_shader.m.undef(this_shader.t.i32);
        let m1 = this_shader.m.i8(1);
        let a4 = this_shader.m.i32(4);
        let ld = this_shader.op(
            b0,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            this_shader.t.res_ret,
            139,
            &[root_srv_handle_result, z, u, m1, a4],
        );
        let ex = this_shader.m.extract(b0, ld, 0);
        let thread_id = this_shader.op(
            b0,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            this_shader.t.i32,
            96,
            &[],
        );
        let condition = this_shader.m.cmp(b0, pred::NE, thread_id, z);
        this_shader
            .m
            .terminate(b0, Term::CondBr(condition, block, b2));
        // b1 consumes `ex` and stores to UAV
        let uh = this_shader.root_uav_handle(0);
        this_shader.op(
            block,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            this_shader.t.void,
            140,
            &[uh, z, u, ex, u, u, u, m1, a4],
        );
        this_shader.m.terminate(block, Term::Ret);
        // b2 exits early without using `ld`!
        this_shader.m.terminate(b2, Term::Ret);

        let V::Inst(ld_id) = ld else { unreachable!() };
        let V::Inst(ex_id) = ex else { unreachable!() };
        assert!(this_shader.m.blocks[b0].body.contains(&ld_id));
        let moved = with_e3_demand_sink(true, || this_shader.m.demand_sink_exit_loads(ALL));
        assert!(moved, "exit-path load must sink into b1");
        assert!(
            !this_shader.m.blocks[b0].body.contains(&ld_id),
            "load must leave entry b0"
        );
        assert!(
            this_shader.m.blocks[block].body.contains(&ld_id),
            "load must land in b1"
        );
        assert!(
            this_shader.m.blocks[block].body.contains(&ex_id),
            "extract must land in b1"
        );
        assert!(this_shader.m.well_formed().is_ok());

        // Rule 4 negative test: if b1 post-dominates b0 (unconditional Br(b1)), must NOT sink!
        let mut s2 = Shader::new(false);
        let e0 = s2.entry;
        let e1 = s2.m.new_block();
        let h2 = s2.root_srv_handle(crate::emit::shader::SLOT_TABLES);
        let z2 = s2.m.i32(0);
        let u2 = s2.m.undef(s2.t.i32);
        let m2 = s2.m.i8(1);
        let a2 = s2.m.i32(4);
        let ld2 = s2.op(
            e0,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            s2.t.res_ret,
            139,
            &[h2, z2, u2, m2, a2],
        );
        let ex2 = s2.m.extract(e0, ld2, 0);
        s2.m.terminate(e0, Term::Br(e1));
        let uh2 = s2.root_uav_handle(0);
        s2.op(
            e1,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s2.t.void,
            140,
            &[uh2, z2, u2, ex2, u2, u2, u2, m2, a2],
        );
        s2.m.terminate(e1, Term::Ret);
        assert!(
            !with_e3_demand_sink(true, || s2.m.demand_sink_exit_loads(ALL)),
            "post-dominated block must NOT sink"
        );
    }

    #[test]
    fn deep_sink_and_demand_sink_block_quad_neighbour_consumers() {
        use crate::emit::shader::Shader;

        // Case A: `sink_to_lca_deep` must NOT sink 2-operand f32 coordinate math into a conditional
        // block when consumed by `dx.op.sample.f32` or `dx.op.unary.f32` DerivCoarseX (opcode 83),
        // while an identical 2-operand f32 op feeding a non-neighbour `rawBufferStore` DOES sink.
        let mut this_shader = Shader::new(false);
        let b0 = this_shader.entry;
        let block = this_shader.m.new_block();
        let b2 = this_shader.m.new_block();
        let root_srv_handle_result = this_shader.root_srv_handle(crate::emit::shader::SLOT_TABLES);
        let z = this_shader.m.i32(0);
        let k4 = this_shader.m.i32(4);
        let ui = this_shader.m.undef(this_shader.t.i32);
        let uf = this_shader.m.undef(this_shader.t.f32);
        let m1 = this_shader.m.i8(1);
        let a4 = this_shader.m.i32(4);
        let ld0 = this_shader.op(
            b0,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            this_shader.t.res_ret,
            139,
            &[root_srv_handle_result, z, ui, m1, a4],
        );
        let ld1 = this_shader.op(
            b0,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            this_shader.t.res_ret,
            139,
            &[root_srv_handle_result, k4, ui, m1, a4],
        );
        let x = this_shader.m.extract(b0, ld0, 0);
        let y = this_shader.m.extract(b0, ld1, 0);
        let uv_for_sample = this_shader.m.bin(b0, Bin::Mul, x, y);
        let value_for_deriv = this_shader.m.bin(b0, Bin::Add, x, y);
        let plain_alu = this_shader.m.bin(b0, Bin::Mul, y, x);
        let thread_id = this_shader.op(
            b0,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            this_shader.t.i32,
            96,
            &[],
        );
        let condition = this_shader.m.cmp(b0, pred::NE, thread_id, z);
        this_shader
            .m
            .terminate(b0, Term::CondBr(condition, block, b2));

        let samp_h = this_shader.root_srv_handle(1);
        let smp_resource = this_shader.op(
            block,
            "sample.f32",
            Attr::ReadOnly,
            this_shader.t.res_ret,
            60,
            &[
                root_srv_handle_result,
                samp_h,
                uv_for_sample,
                uf,
                uf,
                uf,
                ui,
                ui,
                ui,
                uf,
            ],
        );
        let smp_x = this_shader.m.extract(block, smp_resource, 0);
        let ddx = this_shader.op(
            block,
            "unary.f32",
            Attr::ReadNone,
            this_shader.t.f32,
            83,
            &[value_for_deriv],
        );
        let uh = this_shader.root_uav_handle(0);
        this_shader.op(
            block,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            this_shader.t.void,
            140,
            &[uh, z, ui, plain_alu, smp_x, ddx, uf, m1, a4],
        );
        this_shader.m.terminate(block, Term::Ret);
        this_shader.m.terminate(b2, Term::Ret);

        let (V::Inst(uv_id), V::Inst(deriv_id), V::Inst(plain_id)) =
            (uv_for_sample, value_for_deriv, plain_alu)
        else {
            unreachable!();
        };
        assert!(
            this_shader.m.sink_to_lca_deep(),
            "positive control: non-neighbour ALU must sink"
        );
        assert!(
            this_shader.m.blocks[b0].body.contains(&uv_id),
            "sample coordinate must stay in b0"
        );
        assert!(
            this_shader.m.blocks[b0].body.contains(&deriv_id),
            "DerivCoarseX input must stay in b0"
        );
        assert!(
            !this_shader.m.blocks[b0].body.contains(&plain_id)
                && this_shader.m.blocks[block].body.contains(&plain_id),
            "plain ALU must sink into b1"
        );
        assert!(this_shader.m.well_formed().is_ok());

        // Case B: `demand_sink_exit_loads` must NOT sink a load+extract into a conditional block
        // when its extract directly feeds an implicit-derivative `dx.op.sample.f32`.
        let mut s2 = Shader::new(false);
        let e0 = s2.entry;
        let e1 = s2.m.new_block();
        let e2 = s2.m.new_block();
        let h2 = s2.root_srv_handle(crate::emit::shader::SLOT_TABLES);
        let z2 = s2.m.i32(0);
        let ui2 = s2.m.undef(s2.t.i32);
        let uf2 = s2.m.undef(s2.t.f32);
        let m2 = s2.m.i8(1);
        let a2 = s2.m.i32(4);
        let ld2 = s2.op(
            e0,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            s2.t.res_ret,
            139,
            &[h2, z2, ui2, m2, a2],
        );
        let ex2 = s2.m.extract(e0, ld2, 0);
        let tid2 = s2.op(
            e0,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            s2.t.i32,
            96,
            &[],
        );
        let cond2 = s2.m.cmp(e0, pred::NE, tid2, z2);
        s2.m.terminate(e0, Term::CondBr(cond2, e1, e2));
        let samp_h2 = s2.root_srv_handle(1);
        let smp2 = s2.op(
            e1,
            "sample.f32",
            Attr::ReadOnly,
            s2.t.res_ret,
            60,
            &[h2, samp_h2, ex2, uf2, uf2, uf2, ui2, ui2, ui2, uf2],
        );
        let smp2_x = s2.m.extract(e1, smp2, 0);
        let uh2 = s2.root_uav_handle(0);
        s2.op(
            e1,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s2.t.void,
            140,
            &[uh2, z2, ui2, smp2_x, uf2, uf2, uf2, m2, a2],
        );
        s2.m.terminate(e1, Term::Ret);
        s2.m.terminate(e2, Term::Ret);

        let (V::Inst(ld2_id), V::Inst(ex2_id)) = (ld2, ex2) else {
            unreachable!()
        };
        assert!(
            !s2.m.demand_sink_exit_loads(ALL),
            "load feeding sample.f32 must NOT sink into conditional block"
        );
        assert!(s2.m.blocks[e0].body.contains(&ld2_id));
        assert!(s2.m.blocks[e0].body.contains(&ex2_id));
        assert!(s2.m.well_formed().is_ok());
    }

    #[test]
    fn cap_rt_temporal_resolve_matches_pre_fold_bitcast_and_guards_non_lerp_fmad() {
        use crate::emit::shader::Shader;
        let build = || {
            let mut this_shader = Shader::new(false);
            let b0 = this_shader.entry;
            let root_srv_handle_result =
                this_shader.root_srv_handle(crate::emit::shader::SLOT_TABLES);
            let z = this_shader.m.i32(0);
            let k4 = this_shader.m.i32(4);
            let k8 = this_shader.m.i32(8);
            let k12 = this_shader.m.i32(12);
            let ui = this_shader.m.undef(this_shader.t.i32);
            let uf = this_shader.m.undef(this_shader.t.f32);
            let m1 = this_shader.m.i8(1);
            let alignment = this_shader.m.i32(4);
            let ld_x = this_shader.op(
                b0,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                this_shader.t.res_ret,
                139,
                &[root_srv_handle_result, z, ui, m1, alignment],
            );
            let x = this_shader.m.extract(b0, ld_x, 0);
            let ld_hist = this_shader.op(
                b0,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                this_shader.t.res_ret,
                139,
                &[root_srv_handle_result, k4, ui, m1, alignment],
            );
            let hist = this_shader.m.extract(b0, ld_hist, 0);
            let ld_curr = this_shader.op(
                b0,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                this_shader.t.res_ret,
                139,
                &[root_srv_handle_result, k8, ui, m1, alignment],
            );
            let curr = this_shader.m.extract(b0, ld_curr, 0);
            let ld_other = this_shader.op(
                b0,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                this_shader.t.res_ret,
                139,
                &[root_srv_handle_result, k12, ui, m1, alignment],
            );
            let another = this_shader.m.extract(b0, ld_other, 0);

            // Pre-FOLD RDNA2 lowering form: bitcast i32 0x3E80_0000 -> float, FMax(0.25, x),
            // plus max_min signed-zero fixup Select(Oeq(c, x), bitcast(and(bitcast(c), bitcast(x))), fmax).
            let k025_i = this_shader.m.i32(0x3E80_0000);
            let k025 = this_shader
                .m
                .cast(b0, Cast::Bitcast, k025_i, this_shader.t.f32);
            let fmax = this_shader.op(
                b0,
                "binary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                35,
                &[k025, x],
            );
            let eq = this_shader.m.cmp(b0, pred::OEQ, k025, x);
            let bc_a = this_shader
                .m
                .cast(b0, Cast::Bitcast, k025, this_shader.t.i32);
            let bc_b = this_shader.m.cast(b0, Cast::Bitcast, x, this_shader.t.i32);
            let and_ab = this_shader.m.bin(b0, Bin::And, bc_a, bc_b);
            let joined = this_shader
                .m
                .cast(b0, Cast::Bitcast, and_ab, this_shader.t.f32);
            let weight = this_shader.m.select(b0, eq, joined, fmax);

            // Real temporal lerp FMad(hist - curr, weight, curr) with bitcast roundtrip on both diff and curr.
            let curr_i = this_shader
                .m
                .cast(b0, Cast::Bitcast, curr, this_shader.t.i32);
            let curr_sub = this_shader
                .m
                .cast(b0, Cast::Bitcast, curr_i, this_shader.t.f32);
            let curr_acc = this_shader
                .m
                .cast(b0, Cast::Bitcast, curr_i, this_shader.t.f32);
            let difference = this_shader.m.bin(b0, Bin::Sub, hist, curr_sub);
            let difference_i = this_shader
                .m
                .cast(b0, Cast::Bitcast, difference, this_shader.t.i32);
            let difference_f =
                this_shader
                    .m
                    .cast(b0, Cast::Bitcast, difference_i, this_shader.t.f32);
            let lerp_fmad = this_shader.op(
                b0,
                "tertiary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                46,
                &[difference_f, weight, curr_acc],
            );

            // Negative case 1: unrelated EXEC-masked VGPR reuse Select + non-lerp FMad.
            let condition = this_shader.m.cmp(b0, pred::ONE, x, curr);
            let reused = this_shader.m.select(b0, condition, another, weight);
            let k_luma = this_shader.m.f32(0.0722f32.to_bits());
            let non_lerp_fmad = this_shader.op(
                b0,
                "tertiary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                46,
                &[k_luma, reused, another],
            );

            // Negative case 2 (P1-2): integer subtraction bitcast to f32 MUST NOT match as f32 lerp.
            let k_int = this_shader.m.i32(0x7F00_0000);
            let int_sub = this_shader.m.bin(b0, Bin::Sub, k_int, curr_i);
            let int_sub_f = this_shader
                .m
                .cast(b0, Cast::Bitcast, int_sub, this_shader.t.f32);
            let int_sub_fmad = this_shader.op(
                b0,
                "tertiary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                46,
                &[int_sub_f, weight, curr_acc],
            );

            // Negative case 3 (P2-1): all-zero Phi MUST NOT become a temporal weight.
            let block = this_shader.m.new_block();
            let b2 = this_shader.m.new_block();
            let b3 = this_shader.m.new_block();
            this_shader
                .m
                .terminate(b0, Term::CondBr(condition, block, b2));
            this_shader.m.terminate(block, Term::Br(b3));
            this_shader.m.terminate(b2, Term::Br(b3));
            let zero_f = this_shader.m.f32(0);
            let zero_phi = this_shader.m.phi(b3, this_shader.t.f32);
            this_shader
                .m
                .set_phi(zero_phi, vec![(zero_f, block), (zero_f, b2)]);
            let zero_phi_fmad = this_shader.op(
                b3,
                "tertiary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                46,
                &[difference, zero_phi, curr_acc],
            );

            let uh = this_shader.root_uav_handle(0);
            let s1 = this_shader.m.bin(b3, Bin::Add, lerp_fmad, non_lerp_fmad);
            let s2 = this_shader.m.bin(b3, Bin::Add, int_sub_fmad, zero_phi_fmad);
            let running_sum = this_shader.m.bin(b3, Bin::Add, s1, s2);
            this_shader.op(
                b3,
                "rawBufferStore.f32",
                Attr::NoUnwind,
                this_shader.t.void,
                140,
                &[uh, z, ui, running_sum, uf, uf, uf, m1, alignment],
            );
            this_shader.m.terminate(b3, Term::Ret);
            (
                this_shader,
                lerp_fmad,
                non_lerp_fmad,
                int_sub_fmad,
                zero_phi_fmad,
            )
        };

        // Clamp mode (cap = 0.5): ONLY the 1 genuine f32 lerp FMad is clamped via FMin(weight, 0.5).
        let (mut s_clamp, lerp_v, non_lerp_v, int_sub_v, zero_phi_v) = build();
        assert_eq!(s_clamp.m.cap_rt_temporal_resolve(0.5), 1);
        assert!(s_clamp.m.well_formed().is_ok());
        let V::Inst(lerp_id) = lerp_v else {
            unreachable!()
        };
        let Op::Call(_, ref lerp_arguments) = s_clamp.m.insts[lerp_id as usize].op else {
            unreachable!()
        };
        let V::Inst(clamped_w) = lerp_arguments[2] else {
            panic!("expected FMin instruction")
        };
        assert!(matches!(
            &s_clamp.m.insts[clamped_w as usize].op,
            Op::Call(f, args) if s_clamp.m.funcs[*f as usize].name == "dx.op.binary.f32"
                && s_clamp.m.int_k(args[0]) == Some((32, 36))
                && s_clamp.m.float_bits(args[2]) == Some(0.5f32.to_bits())
        ));
        for untouched in [non_lerp_v, int_sub_v, zero_phi_v] {
            let V::Inst(uid) = untouched else {
                unreachable!()
            };
            let Op::Call(_, ref uargs) = s_clamp.m.insts[uid as usize].op else {
                unreachable!()
            };
            assert_ne!(
                uargs[2], lerp_arguments[2],
                "negative-case FMad must not receive FMin clamp"
            );
        }

        // Raw bypass mode (cap = 0.0): ONLY the 1 genuine f32 lerp FMad is elided; all 3 negative-case FMads stay intact.
        let (mut s_raw, lerp_r, non_lerp_r, int_sub_r, zero_phi_r) = build();
        assert_eq!(s_raw.m.cap_rt_temporal_resolve(0.0), 1);
        assert!(s_raw.m.well_formed().is_ok());
        s_raw.m.optimise(FOLD | DEAD);
        let remaining_fmads: Vec<u32> = s_raw
            .m
            .blocks
            .iter()
            .flat_map(|block| &block.body)
            .copied()
            .filter(|&id| {
                matches!(&s_raw.m.insts[id as usize].op, Op::Call(f, args)
                if s_raw.m.funcs[*f as usize].name == "dx.op.tertiary.f32"
                && s_raw.m.int_k(args[0]) == Some((32, 46)))
            })
            .collect();
        let instruction_id = |v| match v {
            V::Inst(instruction) => instruction,
            _ => panic!("expected V::Inst"),
        };
        assert!(
            !remaining_fmads.contains(&instruction_id(lerp_r)),
            "genuine f32 lerp FMad must be elided at cap=0"
        );
        assert!(
            remaining_fmads.contains(&instruction_id(non_lerp_r)),
            "non-lerp FMad must remain intact"
        );
        assert!(
            remaining_fmads.contains(&instruction_id(int_sub_r)),
            "int-sub bitcast FMad must remain intact"
        );
        assert!(
            remaining_fmads.contains(&instruction_id(zero_phi_r)),
            "all-zero Phi FMad must remain intact"
        );
        assert_eq!(
            remaining_fmads.len(),
            3,
            "exact 3 negative-case FMads remain"
        );
    }

    struct Restraint {
        m: Module,
        pre: usize,
        load: V,
        uniform_alu: V,
        divergent_alu: V,
        swap: V,
    }

    fn restraint(padding: usize, uniform_live_instruction: bool) -> Restraint {
        let Kit {
            mut m,
            b: pre,
            pure,
            reads,
            writes,
        } = kit();
        let i32t = m.int(32);
        let gid_ty = m.func_ty(i32t, vec![i32t]);
        let gid_fn = m.function("dx.op.groupId.i32", gid_ty, Some(Attr::ReadNone), false);
        let i1t = m.int(1);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
        let heap = m.function(
            "dx.op.createHandleFromHeap",
            heap_ty,
            Some(Attr::ReadNone),
            false,
        );
        let ann_ty = m.func_ty(i32t, vec![i32t, i32t, props_ty]);
        let annotate = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
        let (zero, single, seven, limit) = (m.i32(0), m.i32(1), m.i32(7), m.i32(4));
        let (op218, op216, eleven, no) = (m.i32(218), m.i32(216), m.i32(11), m.bool(false));
        let props = m.aggregate(props_ty, &[eleven, zero]);
        let raw_value = m.call(pre, heap, vec![op218, zero, no, no]);
        let srv = m.call(pre, annotate, vec![op216, raw_value, props]);
        let gid = m.call(pre, gid_fn, vec![zero]);
        let alive: Vec<V> = (0..32)
            .map(|index| {
                let i32_result = m.i32(index);
                if uniform_live_instruction {
                    m.bin(pre, Bin::Add, gid, i32_result)
                } else {
                    m.call(pre, reads, vec![gid, i32_result])
                }
            })
            .collect();
        let sole = m.call(pre, reads, vec![gid, seven]);
        let header = m.new_block();
        let exit = m.new_block();
        m.terminate(pre, Term::Br(header));
        let iv = m.phi(header, i32t);
        let accumulated = m.phi(header, i32t);
        let load = m.call(header, reads, vec![alive[0], srv]);
        let uniform_alu = m.bin(header, Bin::Add, gid, seven);
        let divergent_alu = m.bin(header, Bin::Mul, alive[1], seven);
        let swap = m.bin(header, Bin::Add, sole, seven);
        let mut call_result = m.call(header, pure, vec![accumulated, load]);
        for item in alive
            .iter()
            .copied()
            .chain([uniform_alu, divergent_alu, swap])
        {
            call_result = m.call(header, pure, vec![call_result, item]);
        }
        for _ in 0..padding {
            call_result = m.bin(header, Bin::Xor, call_result, iv);
        }
        let following = m.bin(header, Bin::Add, iv, single);
        m.set_phi(iv, vec![(zero, pre), (following, header)]);
        m.set_phi(accumulated, vec![(zero, pre), (call_result, header)]);
        let condition = m.cmp(header, pred::IULT, following, limit);
        m.terminate(header, Term::CondBr(condition, header, exit));
        m.call(exit, writes, vec![call_result, zero]);
        m.terminate(exit, Term::Ret);
        Restraint {
            m,
            pre,
            load,
            uniform_alu,
            divergent_alu,
            swap,
        }
    }

    fn hoisted(
        padding: usize,
        uniform_live_instruction: bool,
        pressure: bool,
        v2: bool,
    ) -> [bool; 4] {
        let Restraint {
            mut m,
            pre,
            load,
            uniform_alu,
            divergent_alu,
            swap,
        } = restraint(padding, uniform_live_instruction);
        emit::with_w32_pressure_hoist(pressure, || m.licm(LICM, v2, &mut HashMap::default()));
        [load, uniform_alu, divergent_alu, swap]
            .map(|v| matches!(v, V::Inst(u) if m.blocks[pre].body.contains(&u)))
    }

    const MID_LOOP: usize = 600;
    const MEGA_LOOP: usize = MEGA_LOOP_INSTS;

    #[test]
    fn plain_licm_hoists_every_invariant_of_the_restraint_fixture() {
        assert_eq!(hoisted(MEGA_LOOP, false, false, false), [true; 4]);
        assert_eq!(hoisted(MID_LOOP, false, false, false), [true; 4]);
    }

    #[test]
    fn pressure_hoist_v1_restrains_every_invariant_past_the_live_in_cap() {
        assert_eq!(hoisted(MEGA_LOOP, false, true, false), [false; 4]);
        assert_eq!(hoisted(MID_LOOP, false, true, false), [false; 4]);
    }

    #[test]
    fn pressure_hoist_v2_leaves_loops_short_of_mega_to_plain_licm() {
        assert_eq!(
            hoisted(MID_LOOP, false, true, true),
            hoisted(MID_LOOP, false, false, false)
        );
    }

    #[test]
    fn pressure_hoist_v2_keeps_the_v1_restraint_on_mega_loops() {
        assert_eq!(hoisted(MEGA_LOOP, false, true, true), [false; 4]);
        assert_eq!(hoisted(MEGA_LOOP, true, true, true), [false; 4]);
    }

    #[test]
    fn pressure_hoist_precedence_cliff_over_tune_over_global() {
        // Explicit cliff cap always wins, even over per-hash pressure_hoist=false.
        assert!(resolve_pressure_hoist(true, Some(false), false, true));
        assert!(resolve_pressure_hoist(true, None, false, true));
        // Per-hash override beats global switch and GuaranteedReads suppression.
        assert!(!resolve_pressure_hoist(false, Some(false), true, false));
        assert!(resolve_pressure_hoist(false, Some(true), false, true));
        // Without cliff or per-hash override, global switch applies unless GuaranteedReads suppresses it.
        assert!(resolve_pressure_hoist(false, None, true, false));
        assert!(!resolve_pressure_hoist(false, None, true, true));
        assert!(!resolve_pressure_hoist(false, None, false, false));
    }

    #[test]
    fn coalesce_raw_loads_is_deterministic_across_multiple_groups() {
        use crate::emit::shader::Shader;
        let compile_once = || {
            let mut this_shader = Shader::new(false);
            let b0 = this_shader.entry;
            let h1 = this_shader.root_srv_handle(crate::emit::shader::SLOT_TABLES);
            let h2 = this_shader.root_srv_handle(crate::emit::shader::SLOT_TABLES + 1);
            let ui = this_shader.m.undef(this_shader.t.i32);
            let uf = this_shader.m.undef(this_shader.t.f32);
            let m1 = this_shader.m.i8(1);
            let alignment = this_shader.m.i32(4);
            let a0 = this_shader.m.i32(0);
            let a1 = this_shader.m.i32(4);
            let la0 = this_shader.op(
                b0,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                this_shader.t.res_ret,
                139,
                &[h1, a0, ui, m1, alignment],
            );
            let la1 = this_shader.op(
                b0,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                this_shader.t.res_ret,
                139,
                &[h1, a1, ui, m1, alignment],
            );
            let ea0 = this_shader.m.extract(b0, la0, 0);
            let ea1 = this_shader.m.extract(b0, la1, 0);
            let b0o = this_shader.m.i32(16);
            let b1o = this_shader.m.i32(20);
            let b2o = this_shader.m.i32(24);
            let lb0 = this_shader.op(
                b0,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                this_shader.t.res_ret,
                139,
                &[h2, b0o, ui, m1, alignment],
            );
            let lb1 = this_shader.op(
                b0,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                this_shader.t.res_ret,
                139,
                &[h2, b1o, ui, m1, alignment],
            );
            let lb2 = this_shader.op(
                b0,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                this_shader.t.res_ret,
                139,
                &[h2, b2o, ui, m1, alignment],
            );
            let eb0 = this_shader.m.extract(b0, lb0, 0);
            let eb1 = this_shader.m.extract(b0, lb1, 0);
            let eb2 = this_shader.m.extract(b0, lb2, 0);
            let s0 = this_shader.m.bin(b0, Bin::Add, ea0, ea1);
            let s1 = this_shader.m.bin(b0, Bin::Add, eb0, eb1);
            let s2 = this_shader.m.bin(b0, Bin::Add, s0, s1);
            let s3 = this_shader.m.bin(b0, Bin::Add, s2, eb2);
            let uh = this_shader.root_uav_handle(0);
            this_shader.op(
                b0,
                "rawBufferStore.f32",
                Attr::NoUnwind,
                this_shader.t.void,
                140,
                &[uh, a0, ui, s3, uf, uf, uf, m1, alignment],
            );
            this_shader.m.terminate(b0, Term::Ret);
            assert!(this_shader.m.coalesce_raw_loads());
            assert!(this_shader.m.well_formed().is_ok());
            this_shader.m.write()
        };
        let first = compile_once();
        for _ in 0..20 {
            assert_eq!(compile_once(), first);
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum HighLane {
        Swapped,
        Raw,
    }

    fn packed_lane_loop(high: HighLane, store_register: bool) -> Module {
        let mut module = Module::default();
        let i32t = module.int(32);
        let i16t = module.int(16);
        let half = module.half();
        let void = module.void();
        let fty = module.func_ty(i32t, vec![i32t, i32t]);
        module.ptr(fty);
        let input = module.function("dx.op.loadInput.i32", fty, Some(Attr::ReadNone), false);
        let writes = module.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let input_ty = module.func_ty(half, vec![i32t, i32t]);
        module.ptr(input_ty);
        let half_input =
            module.function("dx.op.loadInput.f16", input_ty, Some(Attr::ReadNone), false);
        let hty = module.func_ty(void, vec![i32t, half]);
        module.ptr(hty);
        let write_half = module.function("dx.op.storeHalf.f16", hty, Some(Attr::NoUnwind), false);
        let main_ty = module.func_ty(void, vec![]);
        module.ptr(main_ty);
        module.function("main", main_ty, None, true);
        let (record, content, exit) = (module.new_block(), module.new_block(), module.new_block());
        let (zero, single, three) = (module.i32(0), module.i32(1), module.i32(3));
        let (eight, sixteen) = (module.i32(8), module.i32(16));
        let to_half = |module: &mut Module, number: usize, v: V| {
            let w = module.cast(number, Cast::Trunc, v, i16t);
            module.cast(number, Cast::Bitcast, w, half)
        };
        let data_word = |module: &mut Module, number: usize, h: V| {
            let w = module.cast(number, Cast::Bitcast, h, i16t);
            module.cast(number, Cast::ZExt, w, i32t)
        };
        let pack = |module: &mut Module, number: usize, low: V, hi: V| {
            let bin_result = module.bin(number, Bin::Shl, hi, sixteen);
            module.bin(number, Bin::Or, low, bin_result)
        };
        let hx = module.call(record, half_input, vec![zero, zero]);
        let hy = module.call(record, half_input, vec![single, zero]);
        let y = module.call(record, input, vec![single, zero]);
        let (wx, wy) = (
            data_word(&mut module, record, hx),
            data_word(&mut module, record, hy),
        );
        let initial = pack(&mut module, record, wx, wy);
        module.terminate(record, Term::Br(content));
        let register = module.phi(content, i32t);
        let iv = module.phi(content, i32t);
        let low = to_half(&mut module, content, register);
        let shifted = module.bin(content, Bin::LShr, register, sixteen);
        let hi = to_half(&mut module, content, shifted);
        module.call(content, write_half, vec![iv, low]);
        let high_slot = module.bin(content, Bin::Add, iv, eight);
        module.call(content, write_half, vec![high_slot, hi]);
        let new_low = data_word(&mut module, content, hi);
        let new_high = match high {
            HighLane::Swapped => data_word(&mut module, content, low),
            HighLane::Raw => y,
        };
        let following = pack(&mut module, content, new_low, new_high);
        let step = module.bin(content, Bin::Add, iv, single);
        module.set_phi(register, vec![(initial, record), (following, content)]);
        module.set_phi(iv, vec![(zero, record), (step, content)]);
        let more = module.cmp(content, pred::IULT, step, three);
        module.terminate(content, Term::CondBr(more, content, exit));
        if store_register {
            module.call(exit, writes, vec![three, register]);
        }
        module.terminate(exit, Term::Ret);
        module
    }

    const LANE_INPUTS: [[u32; 2]; 3] = [
        [0x3C00_4000, 0xC500_7BFF],
        [0x7E01_8001, 0x0001_FC00],
        [0, 0xFFFF_FFFF],
    ];

    fn lane_traces(module: &Module) -> Vec<Vec<(String, Vec<u64>)>> {
        LANE_INPUTS
            .iter()
            .map(|inputs| run(module, inputs))
            .collect()
    }

    fn joins_by_type(high: HighLane, store_register: bool, f16_ssa: bool) -> (usize, usize) {
        let mut packed_lane_loop_result = packed_lane_loop(high, store_register);
        let expected = lane_traces(&packed_lane_loop_result);
        emit::with_f16_ssa(f16_ssa, || packed_lane_loop_result.optimise(ALL));
        assert_eq!(
            lane_traces(&packed_lane_loop_result),
            expected,
            "f16_ssa={f16_ssa}"
        );
        let (half, i32t) = (
            packed_lane_loop_result.half(),
            packed_lane_loop_result.int(32),
        );
        let phis_of = |type_id: Ty| {
            packed_lane_loop_result
                .blocks
                .iter()
                .flat_map(|block| &block.phis)
                .filter(|&&item| packed_lane_loop_result.insts[item as usize].ty == type_id)
                .count()
        };
        (phis_of(half), phis_of(i32t))
    }

    #[test]
    fn f16_ssa_carries_a_packed_loop_register_as_two_half_joins() {
        assert_eq!(joins_by_type(HighLane::Swapped, false, true), (2, 1));
        assert_eq!(joins_by_type(HighLane::Swapped, false, false), (0, 2));
    }

    #[test]
    fn f16_ssa_leaves_a_packed_register_read_as_i32_exact_and_unsplit() {
        assert_eq!(joins_by_type(HighLane::Swapped, true, true), (0, 2));
        assert_eq!(joins_by_type(HighLane::Swapped, true, false), (0, 2));
    }

    #[test]
    fn f16_ssa_does_not_split_a_register_whose_high_lane_is_not_a_half() {
        assert_eq!(joins_by_type(HighLane::Raw, false, true), (0, 2));
        assert_eq!(joins_by_type(HighLane::Raw, false, false), (0, 2));
    }

    fn packed_lane_select() -> Module {
        let mut module = Module::default();
        let i32t = module.int(32);
        let i16t = module.int(16);
        let half = module.half();
        let void = module.void();
        let fty = module.func_ty(i32t, vec![i32t, i32t]);
        module.ptr(fty);
        let input = module.function("dx.op.loadInput.i32", fty, Some(Attr::ReadNone), false);
        let input_ty = module.func_ty(half, vec![i32t, i32t]);
        module.ptr(input_ty);
        let half_input =
            module.function("dx.op.loadInput.f16", input_ty, Some(Attr::ReadNone), false);
        let hty = module.func_ty(void, vec![i32t, half]);
        module.ptr(hty);
        let write_half = module.function("dx.op.storeHalf.f16", hty, Some(Attr::NoUnwind), false);
        let main_ty = module.func_ty(void, vec![]);
        module.ptr(main_ty);
        module.function("main", main_ty, None, true);
        let record = module.new_block();
        let (zero, single, eight, sixteen) =
            (module.i32(0), module.i32(1), module.i32(8), module.i32(16));
        let data_word = |module: &mut Module, h: V| {
            let w = module.cast(record, Cast::Bitcast, h, i16t);
            module.cast(record, Cast::ZExt, w, i32t)
        };
        let pack = |module: &mut Module, low: V, high: V| {
            let bin_result = module.bin(record, Bin::Shl, high, sixteen);
            module.bin(record, Bin::Or, low, bin_result)
        };
        let to_half = |module: &mut Module, v: V| {
            let w = module.cast(record, Cast::Trunc, v, i16t);
            module.cast(record, Cast::Bitcast, w, half)
        };
        let hx = module.call(record, half_input, vec![zero, zero]);
        let hy = module.call(record, half_input, vec![single, zero]);
        let x = module.call(record, input, vec![zero, zero]);
        let y = module.call(record, input, vec![single, zero]);
        let (wx, wy) = (data_word(&mut module, hx), data_word(&mut module, hy));
        let straight = pack(&mut module, wx, wy);
        let crossed = pack(&mut module, wy, wx);
        let choice = module.cmp(record, pred::IULT, x, y);
        let register = module.select(record, choice, straight, crossed);
        let low = to_half(&mut module, register);
        let shifted = module.bin(record, Bin::LShr, register, sixteen);
        let high = to_half(&mut module, shifted);
        module.call(record, write_half, vec![zero, low]);
        module.call(record, write_half, vec![eight, high]);
        module.terminate(record, Term::Ret);
        module
    }

    fn selects_by_type(f16_ssa: bool) -> (usize, usize) {
        let mut call_result = packed_lane_select();
        let expected = lane_traces(&call_result);
        emit::with_f16_ssa(f16_ssa, || call_result.optimise(ALL));
        assert_eq!(lane_traces(&call_result), expected, "f16_ssa={f16_ssa}");
        let (half, i32t) = (call_result.half(), call_result.int(32));
        let selects_of = |type_id: Ty| {
            call_result
                .blocks
                .iter()
                .flat_map(|block| &block.body)
                .map(|&item| &call_result.insts[item as usize])
                .filter(|inst| inst.ty == type_id && matches!(inst.op, Op::Select(..)))
                .count()
        };
        (selects_of(half), selects_of(i32t))
    }

    #[test]
    fn f16_ssa_carries_a_packed_select_as_two_half_selects_with_exact_lanes() {
        assert_eq!(selects_by_type(true), (2, 0));
        assert_eq!(selects_by_type(false), (0, 1));
    }
}

#[cfg(test)]
mod wavec_bucket_d_tests {
    use super::*;
    use crate::emit::bitcode::fmf;
    use crate::emit::shader::Shader;

    #[test]
    fn contract_non_strict_fmad_contracts_non_strict_and_protects_strict_outputs() {
        let mut s = Shader::new(false);
        let this_entry = s.entry;
        let pointer_a = s.m.global("fa", s.t.f32, 3);
        let pointer_b = s.m.global("fb", s.t.f32, 3);
        let pointer_c = s.m.global("fc", s.t.f32, 3);
        let load_result = s.m.load(this_entry, pointer_a);
        let bv = s.m.load(this_entry, pointer_b);
        let result = s.m.load(this_entry, pointer_c);
        // Non-strict mul+add -> contracts to FMad(46)
        let prod1 = s.m.bin(this_entry, Bin::Mul, load_result, bv);
        let sum1 = s.m.bin(this_entry, Bin::Add, prod1, result);
        let o0 = s.m.i32(0);
        let zero = s.m.i32(0);
        let c0 = s.m.i8(0);
        s.op(
            this_entry,
            "storeOutput.f32",
            Attr::NoUnwind,
            s.t.void,
            5,
            &[o0, zero, c0, sum1],
        );
        // Strict SV_Position output (sig_id 1) -> stays separate fmul + fadd
        let prod2 = s.m.bin(this_entry, Bin::Mul, load_result, result);
        let sum2 = s.m.bin(this_entry, Bin::Add, prod2, bv);
        let o1 = s.m.i32(1);
        s.op(
            this_entry,
            "storeOutput.f32",
            Attr::NoUnwind,
            s.t.void,
            5,
            &[o1, zero, c0, sum2],
        );
        s.m.terminate(this_entry, Term::Ret);
        s.m.set_fast_fp_flags(fmf::FAST);
        s.m.set_strict_outputs(vec![1]);

        assert!(s.m.contract_non_strict_fmad());
        let V::Inst(id1) = sum1 else { unreachable!() };
        let V::Inst(id2) = sum2 else { unreachable!() };
        assert!(
            s.m.call_args(V::Inst(id1), "dx.op.tertiary.f32").is_some(),
            "non-strict mul+add must contract to FMad"
        );
        assert!(
            matches!(s.m.insts[id2 as usize].op, Op::Bin(Bin::Add, ..)),
            "strict SV_Position output cone must never contract to FMad"
        );
    }

    #[test]
    fn contract_non_strict_fmad_forgets_the_mad_hint_of_a_contracted_add() {
        let mut shader = Shader::new(false);
        let this_entry = shader.entry;
        let pointer_a = shader.m.global("ha", shader.t.f32, 3);
        let pointer_b = shader.m.global("hb", shader.t.f32, 3);
        let pointer_c = shader.m.global("hc", shader.t.f32, 3);
        let load_result = shader.m.load(this_entry, pointer_a);
        let bv = shader.m.load(this_entry, pointer_b);
        let result = shader.m.load(this_entry, pointer_c);
        let (zero, single, column) = (shader.m.i32(0), shader.m.i32(1), shader.m.i8(0));
        let loose_prod = shader.m.bin(this_entry, Bin::Mul, load_result, bv);
        let loose_sum = shader.m.bin(this_entry, Bin::Add, loose_prod, result);
        shader.m.mark_legacy_mad_site(loose_sum, loose_prod);
        shader.op(
            this_entry,
            "storeOutput.f32",
            Attr::NoUnwind,
            shader.t.void,
            5,
            &[zero, zero, column, loose_sum],
        );
        let strict_prod = shader.m.bin(this_entry, Bin::Mul, load_result, result);
        let strict_sum = shader.m.bin(this_entry, Bin::Add, strict_prod, bv);
        shader.m.mark_legacy_mad_site(strict_sum, strict_prod);
        shader.op(
            this_entry,
            "storeOutput.f32",
            Attr::NoUnwind,
            shader.t.void,
            5,
            &[single, zero, column, strict_sum],
        );
        shader.m.terminate(this_entry, Term::Ret);
        shader.m.set_fast_fp_flags(fmf::FAST);
        shader.m.set_strict_outputs(vec![1]);
        let (V::Inst(kept_sum), V::Inst(kept_prod)) = (strict_sum, strict_prod) else {
            unreachable!()
        };
        assert_eq!(shader.m.verify(), Ok(()));

        assert!(shader.m.contract_non_strict_fmad());
        assert_eq!(shader.m.legacy_mad_sites, vec![(kept_sum, kept_prod)]);
        assert_eq!(shader.m.verify(), Ok(()));
    }

    #[test]
    fn dedup_discards_collapses_duplicate_and_false_discards_in_pixel_shader() {
        let mut shader = Shader::new(true);
        shader.m.set_pixel(true);
        let this_entry = shader.entry;
        let pointer_x = shader.m.global("dx", shader.t.i32, 3);
        let x = shader.m.load(this_entry, pointer_x);
        let zero = shader.m.i32(0);
        let condition = shader.m.cmp(this_entry, pred::EQ, x, zero);
        let f_false = shader.m.bool(false);
        shader.op(
            this_entry,
            "discard",
            Attr::NoUnwind,
            shader.t.void,
            82,
            &[condition],
        );
        shader.op(
            this_entry,
            "discard",
            Attr::NoUnwind,
            shader.t.void,
            82,
            &[f_false],
        );
        shader.op(
            this_entry,
            "discard",
            Attr::NoUnwind,
            shader.t.void,
            82,
            &[condition],
        );
        shader.op(
            this_entry,
            "discard",
            Attr::NoUnwind,
            shader.t.void,
            82,
            &[condition],
        );
        shader.m.terminate(this_entry, Term::Ret);

        assert!(shader.m.dedup_discards());
        let discards = shader.m.blocks[this_entry]
            .body
            .iter()
            .filter(|&&identifier| {
                shader
                    .m
                    .call_args(V::Inst(identifier), "dx.op.discard")
                    .is_some()
            })
            .count();
        assert_eq!(
            discards, 1,
            "expected 4 discards (incl false) to collapse to 1"
        );
    }

    #[test]
    fn fuse_same_cond_diamonds_merges_two_consecutive_diamonds() {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let block = shader.m.new_block();
        let f1 = shader.m.new_block();
        let j1 = shader.m.new_block();
        let t2 = shader.m.new_block();
        let f2 = shader.m.new_block();
        let j2 = shader.m.new_block();

        let pointer_x = shader.m.global("fx", shader.t.i32, 3);
        let pointer_o = shader.m.global("fo", shader.t.i32, 3);
        let x = shader.m.load(record, pointer_x);
        let zero = shader.m.i32(0);
        let single = shader.m.i32(1);
        let two = shader.m.i32(2);
        let condition = shader.m.cmp(record, pred::NE, x, zero);
        shader
            .m
            .terminate(record, Term::CondBr(condition, block, f1));

        let a1 = shader.m.bin(block, Bin::Add, x, single);
        shader.m.terminate(block, Term::Br(j1));
        let b1 = shader.m.bin(f1, Bin::Add, x, two);
        shader.m.terminate(f1, Term::Br(j1));

        let p1 = shader.m.phi(j1, shader.t.i32);
        shader.m.set_phi(p1, vec![(a1, block), (b1, f1)]);
        shader.m.terminate(j1, Term::CondBr(condition, t2, f2));

        let a2 = shader.m.bin(t2, Bin::Add, p1, single);
        shader.m.terminate(t2, Term::Br(j2));
        let b2 = shader.m.bin(f2, Bin::Add, p1, two);
        shader.m.terminate(f2, Term::Br(j2));

        let p2 = shader.m.phi(j2, shader.t.i32);
        shader.m.set_phi(p2, vec![(a2, t2), (b2, f2)]);
        shader.m.store(j2, pointer_o, p2);
        shader.m.terminate(j2, Term::Ret);

        assert!(shader.m.fuse_same_cond_diamonds());
        shader.m.merge_linear_blocks();
        shader.m.verify_after("fuse_same_cond_diamonds");
        // Both diamonds merged: j1 is detached, t1 branches directly to t2 (then merged).
        assert!(shader.m.blocks[j1].term.is_none());
    }

    #[test]
    fn reassociate_aligned_add_or_exposes_shared_base_add() {
        let mut s = Shader::new(false);
        let this_entry = s.entry;
        let pointer_a = s.m.global("ra", s.t.i32, 3);
        let pointer_b = s.m.global("rb", s.t.i32, 3);
        let pointer_o = s.m.global("ro", s.t.i32, 3);
        let load_result = s.m.load(this_entry, pointer_a);
        let bv = s.m.load(this_entry, pointer_b);
        let k4 = s.m.i32(4);
        let k8 = s.m.i32(8);
        let a_al = s.m.bin(this_entry, Bin::Shl, load_result, k4);
        let b_al = s.m.bin(this_entry, Bin::Shl, bv, k4);
        let b_plus_8 = s.m.bin(this_entry, Bin::Or, b_al, k8);
        let running_sum = s.m.bin(this_entry, Bin::Add, a_al, b_plus_8);
        s.m.store(this_entry, pointer_o, running_sum);
        s.m.terminate(this_entry, Term::Ret);

        assert!(s.m.reassociate_aligned_add_or());
        let V::Inst(sid) = running_sum else {
            unreachable!()
        };
        assert!(
            matches!(s.m.insts[sid as usize].op, Op::Bin(Bin::Or, _, k, _) if k == k8),
            "aligned add(a_al, or(b_al, 8)) must reassociate to or(add(a_al, b_al), 8)"
        );
        s.m.verify_after("reassociate_aligned_add_or");
    }

    #[test]
    fn simplify_nextgen_idioms_folds_redundant_sat_and_select_cmp() {
        let mut s = Shader::new(false);
        let this_entry = s.entry;
        let pointer_x = s.m.global("nx", s.t.f32, 3);
        let pointer_i = s.m.global("ni", s.t.i32, 3);
        let pointer_o = s.m.global("no", s.t.f32, 3);
        let x = s.m.load(this_entry, pointer_x);
        let iv = s.m.load(this_entry, pointer_i);
        let s1 = s.op(this_entry, "unary.f32", Attr::ReadNone, s.t.f32, 7, &[x]);
        let s2 = s.op(this_entry, "unary.f32", Attr::ReadNone, s.t.f32, 7, &[s1]);
        let zero = s.m.i32(0);
        let single = s.m.i32(1);
        let c = s.m.cmp(this_entry, pred::NE, iv, zero);
        let sel = s.m.select(this_entry, c, single, zero);
        let cmp2 = s.m.cmp(this_entry, pred::NE, sel, zero);
        let output = s.m.select(this_entry, cmp2, s2, x);
        s.m.store(this_entry, pointer_o, output);
        s.m.terminate(this_entry, Term::Ret);

        assert!(s.m.simplify_nextgen_idioms());
        let V::Inst(oid) = output else { unreachable!() };
        assert!(
            matches!(s.m.insts[oid as usize].op, Op::Select(cc, t, _) if cc == c && t == s1),
            "expected sat(sat(x)) -> sat(x) and ne(select(c,1,0),0) -> c"
        );
        s.m.verify_after("simplify_nextgen_idioms");
    }
}
