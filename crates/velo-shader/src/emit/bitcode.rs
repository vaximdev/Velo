//! A DXIL module and its LLVM 3.7 bitcode, written with unabbreviated
//! records only (the format DXIL fixes; codes from LLVM's `LLVMBitCodes.h`).
//!
//! Values are symbolic while the module is built ([`V`]) and numbered when
//! it is written: functions, then constants (all at module level), then the
//! instructions of `main` in block order.

#[cfg(test)]
pub(crate) mod cbuffer_rows;
mod d2;
mod lds_preload;
mod load_vec;
mod mesh_fold;
pub mod opt;
mod pairs;
pub(super) mod pass;
mod reuse;
mod structural;
mod uniform_analysis;
mod uniformity;
mod verify;

use super::store_provenance;
use crate::det::HashMap;
use crate::det::HashSet;
use std::cell::Cell;
use std::ops;

pub(super) type FxHashMap<K, V> = HashMap<K, V>;
pub(super) type FxHashSet<K> = HashSet<K>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Ty(u32);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TypeDef {
    Void,
    Int(u32),
    Float,
    Double,
    /// A 16-bit float (native 16-bit modules only, [`Module::layout`]).
    Half,
    /// Pointee and address space.
    Ptr(Ty, u32),
    Struct(Option<String>, Vec<Ty>),
    Array(u32, Ty),
    Vector(u32, Ty),
    Func(Ty, Vec<Ty>),
}

pub(crate) enum LdsState {
    Absent,
    Valid { global: V, dwords: u32 },
    Unsupported,
}

/// A value: a global variable, a function, a module constant, or an
/// instruction result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum V {
    Global(u32),
    Func(u32),
    Const(u32),
    Inst(u32),
}

/// A global variable declaration (thread-group shared memory).
struct Global {
    name: String,
    ty: Ty,
    /// Its pointer type.
    ptr: Ty,
    space: u32,
    /// An internal constant with this initialiser (a constant table).
    init: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Const {
    Int(i64),
    Half(u16),
    Float(u32),
    Undef,
    Aggregate(Vec<u32>),
}

/// LLVM binary opcodes (the same codes serve the float forms).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Bin {
    Add = 0,
    Sub = 1,
    Mul = 2,
    UDiv = 3,
    SDiv = 4,
    URem = 5,
    Shl = 7,
    LShr = 8,
    AShr = 9,
    And = 10,
    Or = 11,
    Xor = 12,
}

/// `atomicrmw` operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rmw {
    Xchg = 0,
    Add = 1,
    Sub = 2,
    And = 3,
    Or = 5,
    Xor = 6,
    Max = 7,
    Min = 8,
    UMax = 9,
    UMin = 10,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cast {
    Trunc = 0,
    ZExt = 1,
    SExt = 2,
    FpToUi = 3,
    FpToSi = 4,
    UiToFp = 5,
    SiToFp = 6,
    #[allow(dead_code)]
    FpTrunc = 7,
    #[allow(dead_code)]
    FpExt = 8,
    Bitcast = 11,
}

/// Compare predicates: floats 0-15, integers 32-41.
pub(crate) mod pred {
    // FALSE and TRUE are not emitted: WARP removes its device on them (and
    // DXC folds them away), so constant compares lower as constants.
    #[allow(dead_code)]
    pub const FALSE: u8 = 0;
    pub const OEQ: u8 = 1;
    pub const OGT: u8 = 2;
    pub const OGE: u8 = 3;
    pub const OLT: u8 = 4;
    pub const OLE: u8 = 5;
    // Not emitted: the AMD D3D12 driver treats it as UNE, so `v_cmp_lg`
    // lowers as OLT | OGT instead.
    #[allow(dead_code)]
    pub const ONE: u8 = 6;
    pub const ORD: u8 = 7;
    pub const UNO: u8 = 8;
    pub const UEQ: u8 = 9;
    pub const UGT: u8 = 10;
    pub const UGE: u8 = 11;
    pub const ULT: u8 = 12;
    pub const ULE: u8 = 13;
    pub const UNE: u8 = 14;
    #[allow(dead_code)]
    pub const TRUE: u8 = 15;
    pub const EQ: u8 = 32;
    pub const NE: u8 = 33;
    pub const IUGT: u8 = 34;
    pub const IUGE: u8 = 35;
    pub const IULT: u8 = 36;
    pub const IULE: u8 = 37;
    pub const SGT: u8 = 38;
    pub const SGE: u8 = 39;
    pub const SLT: u8 = 40;
    pub const SLE: u8 = 41;
}

/// LLVM 3.7 `FastMathMap` flags for floating-point `Op::Bin` (`FUNC_CODE_INST_BINOP`).
pub(crate) mod fmf {
    /// `UnsafeAlgebra`: permits algebraic reassociation and FMA contraction.
    pub const UNSAFE_ALGEBRA: u8 = 1 << 0;
    /// `NoNaNs` (`nnan`).
    pub const NO_NANS: u8 = 1 << 1;
    /// `NoInfs` (`ninf`).
    pub const NO_INFS: u8 = 1 << 2;
    /// `NoSignedZeros` (`nsz`).
    pub const NO_SIGNED_ZEROS: u8 = 1 << 3;
    /// `AllowReciprocal` (`arcp`): permits lowering `1.0 / x` to hardware `rcp(x)`
    /// without assuming inputs are non-NaN/non-Inf or ignoring signed zeros.
    pub const ARCP: u8 = 1 << 4;
    /// NaN/Inf-preserving subset (`NoSignedZeros | AllowReciprocal`, `0x18`).
    /// Note: in LLVM 3.7 bitcode, `UnsafeAlgebra` (`1 << 0`) implicitly sets all 5 `fast` bits
    /// (including `NoNaNs` and `NoInfs`), so `0x18` is the maximal NaN/Inf-preserving mask.
    pub const SAFE: u8 = NO_SIGNED_ZEROS | ARCP;
    /// Full LLVM 3.7 `fast` (`0x1f`).
    pub const FAST: u8 = UNSAFE_ALGEBRA | NO_NANS | NO_INFS | NO_SIGNED_ZEROS | ARCP;
}

/// LLVM 3.7 `OverflowingBinaryOperatorOptionalFlags` for integer `Op::Bin` (`FUNC_CODE_INST_BINOP`).
pub(crate) mod bin_flags {
    pub const OBO_NUW: u8 = 1 << 0;
    pub const OBO_NSW: u8 = 1 << 1;
}

#[derive(Debug, Clone, PartialEq)]
enum Op {
    Bin(Bin, V, V, u8),
    Cast(Cast, V),
    Cmp(u8, V, V),
    Select(V, V, V),
    Extract(V, u32),
    Call(u32, Vec<V>),
    /// Filled in later: (value, block).
    Phi(Vec<(V, usize)>),
    /// `getelementptr` over the pointee type, from a pointer.
    Gep(Ty, V, Vec<V>),
    Load(V),
    /// Pointer, value.
    Store(V, V),
    AtomicRmw(Rmw, V, V),
    /// Pointer, expected, new; returns `{i32, i1}`.
    CmpXchg(V, V, V),
}

#[derive(Debug, Clone)]
struct Inst {
    ty: Ty,
    op: Op,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Term {
    Br(usize),
    CondBr(V, usize, usize),
    Ret,
}

#[derive(Debug, Clone, Default)]
struct Block {
    phis: Vec<u32>,
    body: Vec<u32>,
    term: Option<Term>,
}

/// Function attributes of a `dx.op` declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attr {
    ReadNone = 1,
    NoUnwind = 2,
    ReadOnly = 3,
    /// Barriers.
    NoDuplicate = 4,
}

struct Func {
    name: String,
    ty: Ty,
    attr: Option<Attr>,
    body: bool,
}

/// A metadata node operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Md(u32);

enum MdDef {
    Str(String),
    Value(Ty, V),
    Node(Vec<Option<Md>>),
}

#[derive(Default)]
pub(crate) struct Module {
    types: Vec<TypeDef>,
    type_ids: FxHashMap<TypeDef, u32>,
    /// Cached primitive type ids, populated on first insertion so `types` order
    /// is unchanged while hot queries (`i32`, `bool`, `void`, `f32`) avoid hashing.
    ty_void: Option<Ty>,
    ty_i1: Option<Ty>,
    ty_i8: Option<Ty>,
    ty_i32: Option<Ty>,
    ty_f32: Option<Ty>,
    consts: Vec<(Ty, Const)>,
    const_ids: FxHashMap<(Ty, Const), u32>,
    globals: Vec<Global>,
    funcs: Vec<Func>,
    func_ids: FxHashMap<String, u32>,
    insts: Vec<Inst>,
    store_handles: FxHashMap<V, super::StoreProvenance>,
    blocks: Vec<Block>,
    mds: Vec<MdDef>,
    named: Vec<(String, Vec<Md>)>,
    pub(crate) legacy_mul_sites: FxHashSet<u32>,
    /// `Bin::Add` instruction ids emitted by console `v_mad_legacy_f32` /
    /// `v_mac_legacy_f32`, eligible for Bitwuzla-verified `FMad` contraction.
    pub(crate) legacy_mad_sites: Vec<(u32, u32)>,
    /// `Select` instruction ids emitted by `Lower::legacy_mul` eligible for post-FACTS
    /// elimination in `Module::simplify_legacy_mul_guards`.
    legacy_mul_guards: Vec<u32>,
    /// `Bin::Add` instruction ids emitted by `v_mad_legacy_f32`/`v_mac_legacy_f32` eligible
    /// for post-guard `FMad` fusion in `Module::fuse_fmad_candidates`.
    fmad_candidates: Vec<u32>,
    /// Synthetic `LOOP_LIMIT` compare instruction ids eligible for `Module::strip_bounded_loop_guards`.
    loop_limit_guards: Vec<u32>,
    /// Set only for an all-lane, exact count plan with real count operands.
    pub(crate) exact_mesh_counts: bool,
    allow_byte_loop: bool,
    /// A guarded read can collapse to dword zero and reuse a dominating read of that slot.
    guarded_lds_zero: bool,
    /// Before CSE, direct t252 projections keyed by original base and byte displacement.
    table_words: Vec<(usize, V, u32, V)>,
    /// Optional live-in dword budget for a profiled Blackwell cliff.
    cliff_cap: Option<usize>,
    /// Whether this module is a pixel shader (helper lanes restrict `WaveReadLaneFirst` waterfalls).
    pixel: bool,
    folded_quad_zero: bool,
    /// Whether `Rule::LanePairs` pairing was applied to this module.
    pub(crate) lane_pairs: bool,
    /// Pixel blocks where the lowerer proved the quad executes together.
    whole_quad: HashSet<usize>,
    uniform_solutions: uniform_analysis::UniformityCache,
    /// LLVM 3.7 fast-math bitmask (`0` = off, `fmf::SAFE`, or `fmf::FAST`) emitted on
    /// non-strict f32 arithmetic in [`Self::write`].
    fast_fp_flags: u8,
    /// Output signature element ids (`SV_Position`, `SV_Depth*`, `SV_ClipDistance`,
    /// `SV_CullDistance`) whose full backward dataflow cone stays strictly IEEE-exact.
    strict_outputs: Vec<u32>,
}

impl Module {
    pub(crate) fn set_fast_fp_flags(&mut self, flag_bits: u8) {
        self.fast_fp_flags = flag_bits;
    }

    pub(crate) fn set_strict_outputs(&mut self, outputs: Vec<u32>) {
        self.strict_outputs = outputs;
    }

    #[inline]
    pub(super) fn func_name(&self, number: u32) -> &str {
        self.funcs
            .get(number as usize)
            .map_or("", |function| function.name.as_str())
    }

    /// Protect both the strict dataflow cone and local operations that can
    /// produce or consume non-finite values from `fast` and `FMad` contraction.
    pub(super) fn strict_fp_insts(&self) -> Vec<bool> {
        // Cone split adapted from Arkenoz's vodka PR #1141 (1dad346e).
        // The walk uses the strict bit as its visited marker. Setting it for
        // local guards first would stop the walk before their operands.
        let mut strict = self.strict_fp_cone();
        // Even outside the cone, keep expected infinities such as 1.0 / 0.0
        // in ShallowWaterSim and log2(0.0) * 0.25 in PS_FoamIntensity.
        for block in &self.blocks {
            for &item in &block.body {
                let inst = &self.insts[item as usize];
                if strict[item as usize]
                    || !matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                {
                    continue;
                }
                strict[item as usize] = match &inst.op {
                    Op::Bin(Bin::SDiv, _, _, _) => true,
                    Op::Bin(Bin::Add | Bin::Sub | Bin::Mul, left, right, _) => {
                        self.may_be_non_finite_fast(*left, 2, None)
                            || self.may_be_non_finite_fast(*right, 2, None)
                    }
                    _ => false,
                };
            }
        }
        strict
    }

    /// Instructions contributing to outputs and checks that require strict math:
    /// - The full backward dataflow cone of every `storeOutput` /
    ///   `storeVertexOutput` targeting `self.strict_outputs` (`SV_Position`,
    ///   `SV_Depth*`, `SV_ClipDistance`, `SV_CullDistance`), including through
    ///   LDS loads/stores.
    /// - The full backward dataflow cone of `dx.op.isSpecialFloat.*` and
    ///   `fcmp ord` / `uno` so `nnan`/`ninf` never eliminates NaN/Inf checks
    ///   in iterative simulations (`ShallowWaterSim`, `PS_InteractionFoam`).
    fn strict_fp_cone(&self) -> Vec<bool> {
        let mut strict = vec![false; self.insts.len()];
        let mut workload: Vec<u32> = Vec::new();
        let mark = |v: V, strict: &mut [bool], workload: &mut Vec<u32>| {
            if let V::Inst(index) = v
                && !strict[index as usize]
            {
                strict[index as usize] = true;
                workload.push(index);
            }
        };
        let mut has_stores = false;
        for block in &self.blocks {
            for &item in &block.body {
                match &self.insts[item as usize].op {
                    Op::Store(..) => has_stores = true,
                    Op::Cmp(p, left, right) if matches!(*p, pred::ORD | pred::UNO) => {
                        mark(*left, &mut strict, &mut workload);
                        mark(*right, &mut strict, &mut workload);
                    }
                    Op::Call(f, arguments) => {
                        let name = self.func_name(*f);
                        if !self.strict_outputs.is_empty()
                            && (name.starts_with("dx.op.storeOutput.")
                                || name.starts_with("dx.op.storeVertexOutput."))
                            && let Some(&signature_v) = arguments.get(1)
                            && let Some(signature_id) = self.int_value(signature_v)
                            && u32::try_from(signature_id)
                                .ok()
                                .is_some_and(|identifier| self.strict_outputs.contains(&identifier))
                            && let Some(&argument) = arguments.get(4)
                        {
                            mark(argument, &mut strict, &mut workload);
                        } else if name.starts_with("dx.op.isSpecialFloat.")
                            && let Some(&argument) = arguments.get(1)
                        {
                            mark(argument, &mut strict, &mut workload);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut seeded_lds = false;
        while let Some(i) = workload.pop() {
            if matches!(self.insts[i as usize].op, Op::Load(..)) && has_stores && !seeded_lds {
                seeded_lds = true;
                for block in &self.blocks {
                    for &item in &block.body {
                        if let Op::Store(_, value) = self.insts[item as usize].op {
                            mark(value, &mut strict, &mut workload);
                        }
                    }
                }
            }
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(v, &mut strict, &mut workload);
            });
        }
        strict
    }

    pub(super) fn note_store_handle(&mut self, raw_handle: V, stores: super::StoreProvenance) {
        let record = self
            .store_handles
            .entry(raw_handle)
            .or_insert_with(super::StoreProvenance::no_stores);
        if *record != stores {
            record.merge(&stores);
        }
    }

    /// Visit the assembled module, including host-injected and optimizer-generated writes.
    /// A rewritten handle with no trace falls back to its annotated domain.
    pub(super) fn store_provenance(&self) -> super::StoreProvenance {
        use super::{StoreKind, StoreProvenance as Stores};
        let mut output = Stores::no_stores();
        for &item in self.blocks.iter().flat_map(|block| &block.body) {
            let (raw_handle, category, atomic) = match &self.insts[item as usize].op {
                Op::Call(f, arguments) => {
                    let name = self.funcs[*f as usize].name.as_str();
                    let base = name.strip_prefix("dx.op.").unwrap_or(name);
                    let class = base.split('.').next().unwrap_or(base);
                    let raw_handle = arguments.get(1).copied();
                    let (category, atomic) = match class {
                        "annotateHandle"
                        | "createHandle"
                        | "createHandleFromBinding"
                        | "createHandleFromHeap"
                        | "createHandleForLib" => {
                            output.accesses_resources = true;
                            continue;
                        }
                        "rawBufferStore"
                        | "rawBufferVectorStore"
                        | "bufferStore"
                        | "bufferUpdateCounter" => {
                            (Some(StoreKind::Buffer), class == "bufferUpdateCounter")
                        }
                        "textureStore" | "textureStoreSample" => (Some(StoreKind::Image), false),
                        "atomicBinOp" | "atomicCompareExchange" => (None, true),
                        class if store_provenance::known_no_store(class) => continue,
                        _ => {
                            output.merge(&Stores::unknown());
                            continue;
                        }
                    };
                    (raw_handle, category, atomic)
                }
                Op::Store(pointer, _)
                | Op::AtomicRmw(_, pointer, _)
                | Op::CmpXchg(pointer, _, _)
                    if !self.is_lds_ptr(*pointer) =>
                {
                    output.merge(&Stores::unknown());
                    continue;
                }
                _ => continue,
            };
            output.accesses_resources = true;
            if atomic {
                output.store_flags |= Stores::HAS_ATOMICS;
            }
            if let Some(stores) =
                raw_handle.and_then(|this_handle| self.store_handles.get(&this_handle))
            {
                output.merge(stores);
                continue;
            }
            let category = category.or_else(|| {
                let (props, _) = self.handle_annotation(raw_handle?)?;
                match props & 0xff {
                    1..=9 | 17..=19 => Some(StoreKind::Image),
                    10..=12 => Some(StoreKind::Buffer),
                    _ => None,
                }
            });
            if let Some(category) = category {
                output.note_dynamic(category);
                // An untracked buffer handle could be a root or an address-based write.
                if category == StoreKind::Buffer {
                    output.store_flags |= Stores::STORES_ROOT_UAV | Stores::STORES_RAW_MEMORY_ADDR;
                }
            } else {
                output.merge(&Stores::unknown());
            }
        }
        output.written_table_uavs.sort_unstable();
        output.written_table_uavs.dedup();
        output
    }

    fn ty(&mut self, definition: TypeDef) -> Ty {
        if let Some(&type_id) = self.type_ids.get(&definition) {
            return Ty(type_id);
        }
        let t = Ty(self.types.len() as u32);
        match definition {
            TypeDef::Void => self.ty_void = Some(t),
            TypeDef::Int(1) => self.ty_i1 = Some(t),
            TypeDef::Int(8) => self.ty_i8 = Some(t),
            TypeDef::Int(32) => self.ty_i32 = Some(t),
            TypeDef::Float => self.ty_f32 = Some(t),
            _ => {}
        }
        self.types.push(definition.clone());
        self.type_ids.insert(definition, t.0);
        t
    }

    pub fn void(&mut self) -> Ty {
        if let Some(this_ty_void) = self.ty_void {
            return this_ty_void;
        }
        self.ty(TypeDef::Void)
    }
    pub fn int(&mut self, bit_pattern: u32) -> Ty {
        match bit_pattern {
            1 => {
                if let Some(this_ty_i1) = self.ty_i1 {
                    return this_ty_i1;
                }
            }
            8 => {
                if let Some(this_ty_i8) = self.ty_i8 {
                    return this_ty_i8;
                }
            }
            32 => {
                if let Some(this_ty_i32) = self.ty_i32 {
                    return this_ty_i32;
                }
            }
            _ => {}
        }
        self.ty(TypeDef::Int(bit_pattern))
    }
    pub fn float(&mut self) -> Ty {
        if let Some(this_ty_f32) = self.ty_f32 {
            return this_ty_f32;
        }
        self.ty(TypeDef::Float)
    }
    pub fn double(&mut self) -> Ty {
        self.ty(TypeDef::Double)
    }
    pub fn half(&mut self) -> Ty {
        self.ty(TypeDef::Half)
    }
    pub fn ptr(&mut self, destination: Ty) -> Ty {
        self.ty(TypeDef::Ptr(destination, 0))
    }
    pub fn ptr_in(&mut self, destination: Ty, space: u32) -> Ty {
        self.ty(TypeDef::Ptr(destination, space))
    }
    pub fn vector(&mut self, number: u32, of: Ty) -> Ty {
        self.ty(TypeDef::Vector(number, of))
    }

    pub fn array(&mut self, number: u32, of: Ty) -> Ty {
        self.ty(TypeDef::Array(number, of))
    }
    pub fn named_struct(&mut self, name: &str, fields: Vec<Ty>) -> Ty {
        self.ty(TypeDef::Struct(Some(name.into()), fields))
    }
    pub fn func_ty(&mut self, result: Ty, parameters: Vec<Ty>) -> Ty {
        self.ty(TypeDef::Func(result, parameters))
    }

    fn is_void(&self, t: Ty) -> bool {
        self.types[t.0 as usize] == TypeDef::Void
    }

    fn constant(&mut self, type_id: Ty, c: Const) -> V {
        let lookup_key = (type_id, c);
        if let Some(&const_id) = self.const_ids.get(&lookup_key) {
            return V::Const(const_id);
        }
        let i = self.consts.len() as u32;
        self.consts.push(lookup_key.clone());
        self.const_ids.insert(lookup_key, i);
        V::Const(i)
    }

    pub fn int_const(&mut self, type_id: Ty, number: i64) -> V {
        self.constant(type_id, Const::Int(number))
    }
    pub fn i32(&mut self, number: u32) -> V {
        let int_result = self.int(32);
        self.int_const(int_result, i64::from(number as i32))
    }
    #[cfg_attr(not(feature = "host"), allow(dead_code))]
    pub fn i16(&mut self, number: u16) -> V {
        let int_result = self.int(16);
        self.int_const(int_result, i64::from(number as i16))
    }
    pub fn i8(&mut self, number: u8) -> V {
        let int_result = self.int(8);
        self.int_const(int_result, i64::from(number as i8))
    }
    pub fn bool(&mut self, flag: bool) -> V {
        let int_result = self.int(1);
        self.int_const(int_result, -i64::from(flag))
    }
    #[cfg_attr(not(feature = "host"), allow(dead_code))]
    pub fn f16(&mut self, bit_pattern: u16) -> V {
        let half_result = self.half();
        self.constant(half_result, Const::Half(bit_pattern))
    }
    pub fn f32(&mut self, bit_pattern: u32) -> V {
        let float_result = self.float();
        self.constant(float_result, Const::Float(bit_pattern))
    }
    pub fn f32_constant_bits(&self, v: V) -> Option<u32> {
        if !matches!(self.types[self.type_of(v).0 as usize], TypeDef::Float) {
            return None;
        }
        match v {
            V::Const(i) => match self.consts[i as usize].1 {
                Const::Float(bit_pattern) => Some(bit_pattern),
                _ => None,
            },
            V::Inst(instruction) => match self.insts[instruction as usize].op {
                Op::Cast(Cast::Bitcast, x)
                    if matches!(self.types[self.type_of(x).0 as usize], TypeDef::Int(32)) =>
                {
                    self.int_value(x).map(|bit_pattern| bit_pattern as u32)
                }
                _ => None,
            },
            _ => None,
        }
    }
    pub fn undef(&mut self, type_id: Ty) -> V {
        self.constant(type_id, Const::Undef)
    }
    /// A constant struct or array of constants.
    pub fn aggregate(&mut self, type_id: Ty, fields: &[V]) -> V {
        let ids = fields
            .iter()
            .map(|field| match field {
                V::Const(i) => *i,
                _ => panic!("aggregate of a non-constant"),
            })
            .collect();
        self.constant(type_id, Const::Aggregate(ids))
    }

    /// The value of an integer constant; `None` for anything else.
    pub fn int_value(&self, v: V) -> Option<i64> {
        match v {
            V::Const(i) => match self.consts[i as usize].1 {
                Const::Int(int) => Some(int),
                _ => None,
            },
            _ => None,
        }
    }

    /// The IEEE 754 bit pattern of an f32 constant; `None` for anything else.
    pub fn float_bits(&self, v: V) -> Option<u32> {
        match v {
            V::Const(i) => match self.consts[i as usize].1 {
                Const::Float(bit_pattern) => Some(bit_pattern),
                _ => None,
            },
            _ => None,
        }
    }

    /// The IEEE 754 bit pattern of an f16 constant; `None` for anything else.
    pub fn half_bits(&self, v: V) -> Option<u16> {
        match v {
            V::Const(i) => match self.consts[i as usize].1 {
                Const::Half(bit_pattern) => Some(bit_pattern),
                _ => None,
            },
            _ => None,
        }
    }

    pub(crate) fn mark_legacy_mad_site(&mut self, add: V, prod: V) {
        let V::Inst(add_i) = add else { return };
        let V::Inst(mut prod_i) = prod else { return };
        // Unwrap legacy_mul guard Select(..., 0.0, mul) to the exact underlying Bin::Mul
        // so `contract_legacy_mads` only ever contracts the tagged product operand.
        for _ in 0..4 {
            match self.insts[prod_i as usize].op {
                Op::Bin(Bin::Mul, _, _, _) => {
                    self.legacy_mad_sites.push((add_i, prod_i));
                    return;
                }
                Op::Select(_, left, right) => {
                    if let V::Inst(bi) = right
                        && matches!(
                            self.insts[bi as usize].op,
                            Op::Bin(Bin::Mul, _, _, _) | Op::Select(..)
                        )
                    {
                        prod_i = bi;
                    } else if let V::Inst(ai) = left
                        && matches!(
                            self.insts[ai as usize].op,
                            Op::Bin(Bin::Mul, _, _, _) | Op::Select(..)
                        )
                    {
                        prod_i = ai;
                    } else {
                        return;
                    }
                }
                _ => return,
            }
        }
    }

    pub(crate) fn forget_hints(&mut self, rewritten: impl Fn(u32) -> bool) {
        self.legacy_mul_sites
            .retain(|&legacy_mul_site| !rewritten(legacy_mul_site));
        self.legacy_mad_sites
            .retain(|&(add, prod)| !rewritten(add) && !rewritten(prod));
        self.legacy_mul_guards
            .retain(|&legacy_mul_guard| !rewritten(legacy_mul_guard));
        self.fmad_candidates
            .retain(|&fmad_candidate| !rewritten(fmad_candidate));
        self.loop_limit_guards
            .retain(|&loop_limit_guard| !rewritten(loop_limit_guard));
    }

    pub(crate) fn mark_legacy_mul_guard(&mut self, v: V) {
        if let V::Inst(instruction) = v {
            self.legacy_mul_guards.push(instruction);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn mark_fmad_candidate(&mut self, v: V) {
        if let V::Inst(instruction) = v {
            self.fmad_candidates.push(instruction);
        }
    }

    pub(crate) fn mark_loop_limit_guard(&mut self, v: V) {
        if let V::Inst(instruction) = v {
            self.loop_limit_guards.push(instruction);
        }
    }

    pub(crate) fn set_pixel(&mut self, pixel: bool) {
        self.pixel = pixel;
    }

    pub(crate) fn block_count(&self) -> usize {
        self.blocks.len()
    }

    #[cfg(all(test, windows))]
    pub(super) fn typed_buffer_accesses(
        &self,
    ) -> impl Iterator<Item = (&str, [i64; 2], Option<i64>)> {
        self.insts.iter().filter_map(move |instruction| {
            let Op::Call(function, arguments) = &instruction.op else {
                return None;
            };
            let name = self.funcs[*function as usize].name.as_str();
            let store = name.starts_with("dx.op.bufferStore.");
            if !store && !name.starts_with("dx.op.bufferLoad.") {
                return None;
            }
            let V::Inst(raw_handle) = *arguments.get(1)? else {
                return None;
            };
            let Op::Call(annotate, props) = &self.insts[raw_handle as usize].op else {
                return None;
            };
            if self.funcs[*annotate as usize].name != "dx.op.annotateHandle" {
                return None;
            }
            let V::Const(props) = *props.get(2)? else {
                return None;
            };
            let Const::Aggregate(values) = &self.consts[props as usize].1 else {
                return None;
            };
            let [category, format] = values.as_slice() else {
                return None;
            };
            let props = [
                self.int_value(V::Const(*category))?,
                self.int_value(V::Const(*format))?,
            ];
            let bit_mask = if store {
                self.int_value(*arguments.last()?)
            } else {
                None
            };
            Some((name, props, bit_mask))
        })
    }

    /// Gives constant `old` the content of `new` (both stay valid).
    pub fn replace_const(&mut self, previous: V, updated: V) {
        if let (V::Const(o), V::Const(n)) = (previous, updated) {
            self.consts[o as usize] = self.consts[n as usize].clone();
        }
    }

    /// Looks up an already-declared `dx.op.<name>` function without allocating
    /// a `String` or parameter `Vec<Ty>` on hit, verifying its stored signature
    /// matches `(ret, [opcode_ty, args...])` so no type-table side effect is
    /// ever bypassed on a mismatch.
    pub(crate) fn existing_dx_op(
        &self,
        name: &str,
        result: Ty,
        opcode_ty: Ty,
        arguments: &[V],
    ) -> Option<V> {
        let mut buffer = [0u8; 64];
        let identifier = if 6 + name.len() <= buffer.len() {
            buffer[..6].copy_from_slice(b"dx.op.");
            buffer[6..6 + name.len()].copy_from_slice(name.as_bytes());
            let lookup_key = std::str::from_utf8(&buffer[..6 + name.len()]).ok()?;
            *self.func_ids.get(lookup_key)?
        } else {
            let full = format!("dx.op.{name}");
            *self.func_ids.get(&full)?
        };
        let fty = self.funcs[identifier as usize].ty;
        let TypeDef::Func(f_result, ref f_parameters) = self.types[fty.0 as usize] else {
            return None;
        };
        if f_result != result
            || f_parameters.len() != 1 + arguments.len()
            || f_parameters[0] != opcode_ty
        {
            return None;
        }
        for (&p, &argument) in f_parameters[1..].iter().zip(arguments) {
            if p != self.type_of(argument) {
                return None;
            }
        }
        Some(V::Func(identifier))
    }

    /// A function declaration (or `main` with `body`), found by name.
    pub fn function(
        &mut self,
        name: &str,
        type_id: Ty,
        attribute: Option<Attr>,
        content: bool,
    ) -> V {
        if let Some(&function_id) = self.func_ids.get(name) {
            return V::Func(function_id);
        }
        let i = self.funcs.len() as u32;
        self.funcs.push(Func {
            name: name.into(),
            ty: type_id,
            attr: attribute,
            body: content,
        });
        self.func_ids.insert(name.into(), i);
        V::Func(i)
    }

    /// An external global of type `ty` in address space `space` (DXIL
    /// declares thread-group shared memory this way).
    pub fn global(&mut self, name: &str, type_id: Ty, space: u32) -> V {
        let pointer = self.ptr_in(type_id, space);
        self.globals.push(Global {
            name: name.into(),
            ty: type_id,
            ptr: pointer,
            space,
            init: None,
        });
        V::Global(self.globals.len() as u32 - 1)
    }

    /// Byte size of all group-shared allocations as serialized in the module.
    pub(crate) fn group_shared_bytes(&self) -> u32 {
        self.globals
            .iter()
            .filter(|global| global.space == 3)
            .map(|global| {
                let TypeDef::Array(n, element) = self.types[global.ty.0 as usize] else {
                    unreachable!("group shared memory is emitted as a dword array");
                };
                assert_eq!(self.types[element.0 as usize], TypeDef::Int(32));
                n * 4
            })
            .sum()
    }

    pub(crate) fn resolve_lds_state(&self) -> LdsState {
        let mut located: Option<(u32, u32)> = None;
        for (index, this_global) in self.globals.iter().enumerate() {
            if this_global.space != 3 {
                continue;
            }
            if located.is_some() || this_global.init.is_some() || this_global.name != "lds" {
                return LdsState::Unsupported;
            }
            let TypeDef::Array(length, element_ty) = self.types[this_global.ty.0 as usize] else {
                return LdsState::Unsupported;
            };
            if length == 0 || self.types[element_ty.0 as usize] != TypeDef::Int(32) {
                return LdsState::Unsupported;
            }
            if self.types[this_global.ptr.0 as usize] != TypeDef::Ptr(this_global.ty, 3) {
                return LdsState::Unsupported;
            }
            located = Some((index as u32, length));
        }
        match located {
            None => LdsState::Absent,
            Some((index, dwords)) => LdsState::Valid {
                global: V::Global(index),
                dwords,
            },
        }
    }

    /// An internal constant global initialised with the constant `init`.
    pub fn constant_global(&mut self, name: &str, initial: V) -> V {
        let V::Const(i) = initial else {
            panic!("a global initialised with a non-constant")
        };
        let type_id = self.consts[i as usize].0;
        let global_result = self.global(name, type_id, 0);
        if let V::Global(this_global) = global_result {
            self.globals[this_global as usize].init = Some(i);
        }
        global_result
    }

    pub fn new_block(&mut self) -> usize {
        self.blocks.push(Block::default());
        self.blocks.len() - 1
    }

    pub fn type_of(&self, v: V) -> Ty {
        match v {
            V::Global(global) => self.globals[global as usize].ptr,
            V::Const(i) => self.consts[i as usize].0,
            V::Inst(instruction) => self.insts[instruction as usize].ty,
            V::Func(function) => {
                let t = self.funcs[function as usize].ty;
                *self
                    .type_ids
                    .get(&TypeDef::Ptr(t, 0))
                    .map(|type_id| Ty(*type_id))
                    .as_ref()
                    .expect("function pointer type")
            }
        }
    }

    fn push(&mut self, block: usize, type_id: Ty, operation: Op) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst {
            ty: type_id,
            op: operation,
        });
        // Terminators are kept apart, so a block can still grow at its end.
        self.blocks[block].body.push(i);
        V::Inst(i)
    }

    pub fn bin(&mut self, block: usize, operation: Bin, first: V, second: V) -> V {
        let type_id = self.type_of(first);
        self.push(block, type_id, Op::Bin(operation, first, second, 0))
    }
    pub fn bin_fmf(&mut self, block: usize, bin: Bin, first: V, second: V, fmf: u8) -> V {
        let type_id = self.type_of(first);
        self.push(block, type_id, Op::Bin(bin, first, second, fmf))
    }
    pub fn bin_flags(&mut self, block: usize, bin: Bin, first: V, second: V, flag_bits: u8) -> V {
        let type_id = self.type_of(first);
        self.push(block, type_id, Op::Bin(bin, first, second, flag_bits))
    }
    pub fn mark_whole_quad(&mut self, block: usize) {
        self.whole_quad.insert(block);
    }
    pub(crate) fn proven_most(&self, v: V) -> Option<u32> {
        self.proven_most_within(v, 12, &Cell::new(PROOF_VISITS))
    }
    fn proven_most_within(&self, v: V, depth: u8, visits: &Cell<u32>) -> Option<u32> {
        visits.set(visits.get().checked_sub(1)?);
        if let Some((bit_pattern, k)) = self.int_k(v) {
            return (bit_pattern <= 32).then_some(k as u32);
        }
        let V::Inst(instruction) = v else { return None };
        let inst = &self.insts[instruction as usize];
        if self.int_bits(inst.ty)? > 32 {
            return None;
        }
        let following = depth.checked_sub(1)?;
        let location = |x: V| self.proven_most_within(x, following, visits);
        let lower = |x: Option<u32>, y: Option<u32>| match (x, y) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        };
        let amount = |x: V| self.known_int(x, visits).map(|item| item & 31);
        match &inst.op {
            Op::Bin(Bin::And, left, right, _) => lower(location(*left), location(*right)),
            Op::Bin(Bin::Or | Bin::Xor, left, right, _) => Some(
                u32::MAX
                    .checked_shr(location(*left)?.max(location(*right)?).leading_zeros())
                    .unwrap_or(0),
            ),
            Op::Bin(Bin::Add, left, right, _) => location(*left)?.checked_add(location(*right)?),
            Op::Bin(Bin::Mul, left, right, _) => location(*left)?.checked_mul(location(*right)?),
            Op::Bin(Bin::Shl, left, right, _) => {
                let (most, by) = (location(*left)?, amount(*right)?);
                (most.leading_zeros() >= by).then(|| most << by)
            }
            Op::Bin(Bin::LShr, left, right, _) => {
                Some(location(*left).unwrap_or(u32::MAX) >> amount(*right).unwrap_or(0))
            }
            Op::Bin(Bin::UDiv, left, right, _) => {
                let by = self.known_int(*right, visits).filter(|&by| by != 0)?;
                Some(location(*left).unwrap_or(u32::MAX) / by)
            }
            Op::Bin(Bin::URem, left, right, _) => {
                let by = self.known_int(*right, visits).filter(|&by| by != 0)?;
                lower(location(*left), Some(by - 1))
            }
            Op::Cast(Cast::Bitcast, a) => location(*a),
            Op::Cast(Cast::ZExt, a) => {
                let bit_pattern = self.int_bits(self.type_of(*a))?;
                lower(
                    location(*a),
                    (bit_pattern < 32).then(|| (1u32 << bit_pattern) - 1),
                )
            }
            Op::Select(_, left, right) => Some(location(*left)?.max(location(*right)?)),
            Op::Call(_, arguments) => match self.int_sum(*arguments.first()?)? {
                39 => Some(location(arguments[1])?.max(location(arguments[2])?)),
                40 => lower(location(arguments[1]), location(arguments[2])),
                52 => Some(
                    u32::MAX
                        .checked_shr(32 - amount(arguments[1])?)
                        .unwrap_or(0),
                ),
                93 => Some(65_535 * 1024 + 1023),
                94 => Some(65_535),
                95 | 96 => Some(1023),
                111 => Some(127),
                117 => location(arguments[1]),
                _ => None,
            },
            _ => None,
        }
    }
    fn known_int(&self, v: V, visits: &Cell<u32>) -> Option<u32> {
        visits.set(visits.get().checked_sub(1)?);
        if let Some((bit_pattern, k)) = self.int_k(v) {
            return (bit_pattern <= 32).then_some(k as u32);
        }
        let V::Inst(instruction) = v else { return None };
        let inst = &self.insts[instruction as usize];
        if self.int_bits(inst.ty)? != 32 {
            return None;
        }
        match inst.op {
            Op::Bin(Bin::And, left, right, _) => {
                Some(self.known_int(left, visits)? & self.known_int(right, visits)?)
            }
            Op::Bin(Bin::Add, left, right, _) => Some(
                self.known_int(left, visits)?
                    .wrapping_add(self.known_int(right, visits)?),
            ),
            _ => None,
        }
    }
    pub(crate) fn add_operands(&self, v: V) -> Option<(V, V)> {
        let V::Inst(instruction) = v else { return None };
        match self.insts[instruction as usize].op {
            Op::Bin(Bin::Add, left, right, _) => Some((left, right)),
            _ => None,
        }
    }
    #[cfg(test)]
    pub(crate) fn call_operand(&self, call: V, number: usize) -> Option<V> {
        let V::Inst(instruction) = call else {
            return None;
        };
        let Op::Call(_, arguments) = &self.insts[instruction as usize].op else {
            return None;
        };
        arguments.get(number).copied()
    }
    #[cfg(test)]
    pub(crate) fn offset_given(&self, v: V, given: &dyn Fn(V) -> Option<u32>) -> Option<u32> {
        if let Some(value) = given(v) {
            return Some(value);
        }
        if let Some(k) = self.int_sum(v) {
            return Some(k);
        }
        let V::Inst(instruction) = v else { return None };
        let location = |x: V| self.offset_given(x, given);
        match &self.insts[instruction as usize].op {
            Op::Bin(Bin::Add, left, right, _) => {
                Some(location(*left)?.wrapping_add(location(*right)?))
            }
            Op::Bin(Bin::Sub, left, right, _) => {
                Some(location(*left)?.wrapping_sub(location(*right)?))
            }
            Op::Call(_, arguments) if self.int_sum(arguments[0]) == Some(40) => {
                Some(location(arguments[1])?.min(location(arguments[2])?))
            }
            _ => None,
        }
    }
    pub(crate) fn int_sum(&self, v: V) -> Option<u32> {
        self.int_sum_depth(v, 8)
    }
    fn int_sum_depth(&self, v: V, depth: u8) -> Option<u32> {
        if let Some((32, k)) = self.int_k(v) {
            return Some(k as u32);
        }
        let following = depth.checked_sub(1)?;
        let (left, right) = self.add_operands(v)?;
        Some(
            self.int_sum_depth(left, following)?
                .wrapping_add(self.int_sum_depth(right, following)?),
        )
    }
    pub fn cast(&mut self, block: usize, operation: Cast, v: V, destination: Ty) -> V {
        self.push(block, destination, Op::Cast(operation, v))
    }
    pub fn cmp(&mut self, block: usize, predicate: u8, first: V, second: V) -> V {
        let int_result = self.int(1);
        self.push(block, int_result, Op::Cmp(predicate, first, second))
    }
    fn same_test(&self, first: V, second: V) -> bool {
        match (first, second) {
            _ if first == second => true,
            (V::Inst(x), V::Inst(y)) => {
                match (&self.insts[x as usize].op, &self.insts[y as usize].op) {
                    (Op::Bin(Bin::And, p, q, _), Op::Bin(Bin::And, r, s, _)) => p == r && q == s,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    pub(crate) fn fixed_when(&self, lock_guard: V, v: V) -> Option<u32> {
        self.fixed_when_within(lock_guard, v, 8)
    }

    fn fixed_when_within(&self, lock_guard: V, v: V, depth: u32) -> Option<u32> {
        if let Some((_, k)) = self.int_k(v) {
            return u32::try_from(k).ok();
        }
        let (V::Inst(i), true) = (v, depth > 0) else {
            return None;
        };
        match self.insts[i as usize].op {
            Op::Select(when, retained, _) if self.same_test(lock_guard, when) => {
                self.fixed_when_within(lock_guard, retained, depth - 1)
            }
            Op::Bin(Bin::Add, left, right, _) => self
                .fixed_when_within(lock_guard, left, depth - 1)?
                .checked_add(self.fixed_when_within(lock_guard, right, depth - 1)?),
            _ => None,
        }
    }

    pub(super) fn lds_dword(
        &mut self,
        block: usize,
        address: V,
        raw_bytes: u32,
        lock_guard: Option<V>,
        title_words: u32,
        dwords: u32,
    ) -> V {
        let base = match (lock_guard, address) {
            (Some(g), V::Inst(i)) => match self.insts[i as usize].op {
                Op::Select(condition, active, _) if self.same_test(g, condition) => active,
                _ => address,
            },
            _ => address,
        };
        let reads_zero = base != address && self.int_k(base) == Some((32, 0)) && raw_bytes < 4;
        // When EXEC selects slot zero, keep an already safe inactive address instead of
        // introducing an unconditional read of slot zero before the group initialized it.
        let bounded = reads_zero
            && self
                .proven_most(address)
                .and_then(|value| value.checked_add(raw_bytes))
                .is_some_and(|value| value / 4 < title_words);
        self.guarded_lds_zero |= reads_zero && !bounded;
        let base = if bounded { address } else { base };
        let index = if lock_guard.is_some()
            && let Some((32, k)) = self.int_k(base)
        {
            self.i32((k as u32).wrapping_add(raw_bytes) >> 2)
        } else {
            let displacement = self.i32(raw_bytes);
            let location = self.bin(block, Bin::Add, base, displacement);
            let two = self.i32(2);
            self.bin(block, Bin::LShr, location, two)
        };
        if let Some(this_lock_guard) = lock_guard
            && !bounded
            && !(address == base
                && self
                    .int_k(index)
                    .is_some_and(|(_, k)| k < u64::from(dwords)))
        {
            let zero = self.i32(0);
            return self.select(block, this_lock_guard, index, zero);
        }
        index
    }

    pub fn select(&mut self, block: usize, c: V, t: V, f: V) -> V {
        let type_id = self.type_of(t);
        self.push(block, type_id, Op::Select(c, t, f))
    }
    pub fn extract(&mut self, block: usize, agg: V, index: u32) -> V {
        let type_id = match &self.types[self.type_of(agg).0 as usize] {
            TypeDef::Struct(_, f) => f[index as usize],
            TypeDef::Array(n, t) if index < *n => *t,
            TypeDef::Vector(n, t) if index < *n => {
                let elem = *t;
                self.i32(index);
                elem
            }
            t => panic!("invalid extraction of element {index} from {t:?}"),
        };
        self.push(block, type_id, Op::Extract(agg, index))
    }
    pub fn call(&mut self, block: usize, f: V, arguments: Vec<V>) -> V {
        let V::Func(function) = f else {
            panic!("call of a non-function")
        };
        let TypeDef::Func(result, _) = self.types[self.funcs[function as usize].ty.0 as usize]
        else {
            unreachable!()
        };
        self.push(block, result, Op::Call(function, arguments))
    }
    /// A phi at the top of `block`; incoming values come with [`Module::set_phi`].
    pub fn phi(&mut self, block: usize, type_id: Ty) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst {
            ty: type_id,
            op: Op::Phi(Vec::new()),
        });
        self.blocks[block].phis.push(i);
        V::Inst(i)
    }
    /// The address of element `index` of the array `ptr` points to.
    pub fn element(&mut self, block: usize, pointer: V, index: V) -> V {
        let TypeDef::Ptr(arr, space) = self.types[self.type_of(pointer).0 as usize] else {
            panic!("element of a non-pointer")
        };
        let TypeDef::Array(_, elem) = self.types[arr.0 as usize] else {
            panic!("element of a non-array")
        };
        let type_id = self.ptr_in(elem, space);
        let zero = self.i32(0);
        self.push(block, type_id, Op::Gep(arr, pointer, vec![zero, index]))
    }
    pub fn load(&mut self, block: usize, pointer: V) -> V {
        let TypeDef::Ptr(type_id, _) = self.types[self.type_of(pointer).0 as usize] else {
            panic!("load from a non-pointer")
        };
        self.push(block, type_id, Op::Load(pointer))
    }
    pub fn store(&mut self, block: usize, pointer: V, value: V) {
        let void = self.void();
        self.push(block, void, Op::Store(pointer, value));
    }
    pub fn atomic(&mut self, block: usize, rmw: Rmw, pointer: V, value: V) -> V {
        let type_id = self.type_of(value);
        self.push(block, type_id, Op::AtomicRmw(rmw, pointer, value))
    }
    /// The old value of a compare-exchange.
    pub fn cmpxchg(&mut self, block: usize, pointer: V, expected: V, updated: V) -> V {
        let (i32t, i1) = (self.type_of(updated), self.int(1));
        let pair = self.ty(TypeDef::Struct(None, vec![i32t, i1]));
        let push_result = self.push(block, pair, Op::CmpXchg(pointer, expected, updated));
        self.extract(block, push_result, 0)
    }

    pub fn set_phi(&mut self, phi: V, incoming: Vec<(V, usize)>) {
        let V::Inst(instruction) = phi else { panic!() };
        self.insts[instruction as usize].op = Op::Phi(incoming);
    }
    // Move the outgoing edges along with the suffix, preserving successor phis.
    fn split_tail(&mut self, block: usize, position: usize) -> usize {
        let tail = self.new_block();
        self.blocks[tail].body = self.blocks[block].body.split_off(position);
        self.blocks[tail].term = self.blocks[block].term.take();
        for &item in successors(self.blocks[tail].term).iter() {
            for &identifier in &self.blocks[item].phis {
                if let Op::Phi(inc) = &mut self.insts[identifier as usize].op {
                    for (_, p) in inc {
                        if *p == block {
                            *p = tail;
                        }
                    }
                }
            }
        }
        tail
    }

    pub fn terminate(&mut self, block: usize, this_term: Term) {
        self.blocks[block].term = Some(this_term);
    }

    /// How `block` ends, once it does.
    pub fn term(&self, block: usize) -> Option<Term> {
        self.blocks[block].term
    }

    /// Moves the original entry block (`blocks[0]`) into a fresh block and
    /// clears `blocks[0]` so a pass can prepend a new entry prologue.
    pub(crate) fn split_entry(&mut self) -> usize {
        let content = self.split_tail(0, 0);
        for (b, _, _, _) in &mut self.table_words {
            if *b == 0 {
                *b = content;
            }
        }
        self.whole_quad.clear();
        self.uniform_solutions = Default::default();
        content
    }

    /// Blocks reachable from `start`, in DFS discovery order.
    pub(crate) fn reachable_blocks(&self, begin: usize) -> Vec<usize> {
        let mut visited = vec![false; self.blocks.len()];
        let mut order = Vec::new();
        let mut stack = vec![begin];
        while let Some(b) = stack.pop() {
            if b >= self.blocks.len() || visited[b] {
                continue;
            }
            visited[b] = true;
            order.push(b);
            let succs = successors(self.blocks[b].term);
            for &succ in succs.iter().rev() {
                if succ < self.blocks.len() && !visited[succ] {
                    stack.push(succ);
                }
            }
        }
        order
    }

    /// Body instruction ids of `block`.
    pub(crate) fn block_body(&self, block: usize) -> &[u32] {
        &self.blocks[block].body
    }

    /// Successor block ids of `block` (0, 1, or 2).
    pub(crate) fn block_succs(&self, block: usize) -> Vec<usize> {
        successors(self.blocks[block].term).to_vec()
    }

    /// If instruction `id` is a call, returns `(callee_name, args, result_ty)`.
    pub(crate) fn inst_call(&self, identifier: u32) -> Option<(&str, &[V], Ty)> {
        let instruction = self.insts.get(identifier as usize)?;
        if let Op::Call(f, arguments) = &instruction.op {
            Some((self.func_name(*f), arguments.as_slice(), instruction.ty))
        } else {
            None
        }
    }

    /// Removes instructions matching `pred` from `blocks[block].body`.
    pub(crate) fn remove_body_insts(&mut self, block: usize, predicate: impl Fn(u32) -> bool) {
        self.blocks[block]
            .body
            .retain(|&identifier| !predicate(identifier));
    }

    /// Replaces every use of `old` across all instructions, phis, and terminators.
    pub(crate) fn replace_uses(&mut self, previous: V, updated: V) {
        if previous == updated {
            return;
        }
        for instruction in &mut self.insts {
            map_operands(&mut instruction.op, |v| {
                if *v == previous {
                    *v = updated;
                }
            });
        }
        for block in &mut self.blocks {
            if let Some(Term::CondBr(condition, _, _)) = &mut block.term
                && *condition == previous
            {
                *condition = updated;
            }
        }
        self.uniform_solutions = Default::default();
    }

    /// Clones a closed subgraph (`blocks`, entered at `entry`, whose exit block
    /// `exit_block` has its terminator set to `Br(exit_target)` in the clone).
    /// Values in `subst` are substituted before cloning. Returns
    /// `(cloned_entry, value_map)` where `value_map` maps every instruction
    /// `V::Inst` in `blocks` to its cloned `V::Inst`.
    pub(crate) fn clone_subgraph(
        &mut self,
        blocks: &[usize],
        record: usize,
        exit_block: usize,
        exit_target: usize,
        subst: &FxHashMap<V, V>,
    ) -> (usize, FxHashMap<V, V>) {
        // Stale per-instruction/per-block hint tables would point only at the
        // first copy after cloning; clear them so finish-time passes stay sound.
        self.table_words.clear();
        self.legacy_mul_sites.clear();
        self.legacy_mad_sites.clear();
        self.legacy_mul_guards.clear();
        self.fmad_candidates.clear();
        self.loop_limit_guards.clear();
        self.whole_quad.clear();
        self.uniform_solutions = Default::default();

        let mut block_map: FxHashMap<usize, usize> = FxHashMap::default();
        for &block in blocks {
            block_map.insert(block, self.new_block());
        }
        let mut value_map: FxHashMap<V, V> = subst.clone();

        // Pass 1: clone phis and body instructions to populate `val_map`.
        let mut cloned_instructions: Vec<u32> = Vec::new();
        for &block in blocks {
            let nb = block_map[&block];
            let old_phis = self.blocks[block].phis.clone();
            for old_id in old_phis {
                let instruction = self.insts[old_id as usize].clone();
                let new_id = self.insts.len() as u32;
                self.insts.push(instruction);
                self.blocks[nb].phis.push(new_id);
                value_map.insert(V::Inst(old_id), V::Inst(new_id));
                cloned_instructions.push(new_id);
            }
            let old_body = self.blocks[block].body.clone();
            for old_id in old_body {
                let instruction = self.insts[old_id as usize].clone();
                let new_id = self.insts.len() as u32;
                self.insts.push(instruction);
                self.blocks[nb].body.push(new_id);
                value_map.insert(V::Inst(old_id), V::Inst(new_id));
                cloned_instructions.push(new_id);
            }
        }

        // Pass 2: remap operands, phi incoming blocks, and terminators.
        for new_id in cloned_instructions {
            let operation = &mut self.insts[new_id as usize].op;
            map_operands(operation, |v| {
                if let Some(&mapped) = value_map.get(v) {
                    *v = mapped;
                }
            });
            if let Op::Phi(inc) = operation {
                for (_, predicate_block) in inc {
                    if let Some(&nb) = block_map.get(predicate_block) {
                        *predicate_block = nb;
                    }
                }
            }
        }
        for &block in blocks {
            let nb = block_map[&block];
            let new_term = if block == exit_block {
                Some(Term::Br(exit_target))
            } else {
                self.blocks[block].term.map(|this_term| match this_term {
                    Term::Br(target) => Term::Br(block_map.get(&target).copied().unwrap_or(target)),
                    Term::CondBr(c, t_block, f_block) => Term::CondBr(
                        value_map.get(&c).copied().unwrap_or(c),
                        block_map.get(&t_block).copied().unwrap_or(t_block),
                        block_map.get(&f_block).copied().unwrap_or(f_block),
                    ),
                    Term::Ret => Term::Br(exit_target),
                })
            };
            self.blocks[nb].term = new_term;
        }
        (block_map[&record], value_map)
    }

    pub fn md_str(&mut self, contents: &str) -> Md {
        self.mds.push(MdDef::Str(contents.into()));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn md_value(&mut self, v: V) -> Md {
        let type_id = self.type_of(v);
        self.mds.push(MdDef::Value(type_id, v));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn md_node(&mut self, operations: Vec<Option<Md>>) -> Md {
        self.mds.push(MdDef::Node(operations));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn named_md(&mut self, name: &str, nodes: Vec<Md>) {
        self.named.push((name.into(), nodes));
    }

    /// The module as bitcode.
    /// Which instructions are written: every body instruction, the branch
    /// conditions, and whatever they read, transitively (a phi nothing reads
    /// is dropped). A worklist visits each instruction once, so a long chain
    /// of merges costs one pass, not one pass per merge.
    fn live(&self) -> Vec<bool> {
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
        for block in &self.blocks {
            for &item in &block.body {
                mark(&mut alive, &mut workload, V::Inst(item));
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
        alive
    }

    /// Gives every loop one latch ([`Self::split_shared_latches`],
    /// [`Self::unify_latches`]) and changes nothing else: no value is
    /// rerouted or left undefined. dxil-spirv's structurizer (vkd3d-proton
    /// v3.1-83 and later) converts programs with several returns and loops
    /// of several exits as they are, but never finishes on a header with two
    /// back edges. Its legacy structurizer, in older vkd3d-proton builds, got
    /// loops leaving both to a return and to the code after them wrong, and
    /// the NVIDIA Linux driver crashed compiling what it made of them; the
    /// module is not reshaped for those builds.
    pub fn single_latches(&mut self) {
        let analysis = self.analyze();
        let split = self.split_shared_latches(&analysis.0, &analysis.2);
        if split {
            let analysis = self.analyze();
            self.unify_latches(&analysis.0, &analysis.1, &analysis.2);
        } else {
            self.unify_latches(&analysis.0, &analysis.1, &analysis.2);
        }
    }

    /// A block that branches back to two loop headers (the inner loop's,
    /// and the outer's: "continue the outer loop" from inside the inner one)
    /// gets a latch block of its own for the outer loop, so each loop has
    /// one. dxil-spirv's structurizer never finished on a compute program
    /// with such a block. Returns whether any latch was split.
    fn split_shared_latches(&mut self, rpo: &[usize], idom: &[usize]) -> bool {
        let mut modified = false;
        let dominates = |number: usize, mut this_number: usize| loop {
            if number == this_number {
                return true;
            }
            if this_number == 0 || idom[this_number] == usize::MAX {
                return false;
            }
            this_number = idom[this_number];
        };
        for &item in rpo {
            let Some(Term::CondBr(c, t, f)) = self.blocks[item].term else {
                continue;
            };
            if t == f || !dominates(t, item) || !dominates(f, item) {
                continue;
            }
            // The outer header dominates the inner one.
            let outer_is_t = dominates(t, f);
            let outer = if outer_is_t { t } else { f };
            let latch = self.new_block();
            self.terminate(latch, Term::Br(outer));
            for this_item in self.blocks[outer].phis.clone() {
                if let Op::Phi(inc) = &mut self.insts[this_item as usize].op {
                    for inner_item in inc.iter_mut().filter(|this_inc| this_inc.1 == item) {
                        inner_item.1 = latch;
                    }
                }
            }
            self.blocks[item].term = Some(if outer_is_t {
                Term::CondBr(c, latch, f)
            } else {
                Term::CondBr(c, t, latch)
            });
            modified = true;
        }
        modified
    }

    /// A loop header reached by two or more back edges ("continue" from
    /// two places) gets one latch block they all go through, as DXC's loops
    /// have (LLVM's loop-simplify). dxil-spirv's structurizer never finished
    /// on compute programs with such a header (the title's
    /// irradiance cache shading).
    fn unify_latches(&mut self, rpo: &[usize], predicates: &[Vec<usize>], idom: &[usize]) {
        let dominates = |number: usize, mut this_number: usize| loop {
            if number == this_number {
                return true;
            }
            if this_number == 0 || idom[this_number] == usize::MAX {
                return false;
            }
            this_number = idom[this_number];
        };
        for &item in rpo {
            let mut back: Vec<usize> = predicates[item]
                .iter()
                .copied()
                .filter(|&predicate| dominates(item, predicate))
                .collect();
            back.sort_unstable();
            back.dedup();
            if back.len() < 2 {
                continue;
            }
            let latch = self.new_block();
            self.terminate(latch, Term::Br(item));
            for this_item in self.blocks[item].phis.clone() {
                let type_id = self.insts[this_item as usize].ty;
                let Op::Phi(incoming) = self.insts[this_item as usize].op.clone() else {
                    continue;
                };
                let (round, mut retained): (Vec<_>, Vec<_>) = incoming
                    .into_iter()
                    .partition(|this_incoming| back.contains(&this_incoming.1));
                let Some(&(first, _)) = round.first() else {
                    continue;
                };
                let v = if round.iter().all(|this_round| this_round.0 == first) {
                    first
                } else {
                    let phi_result = self.phi(latch, type_id);
                    self.set_phi(phi_result, round);
                    phi_result
                };
                retained.push((v, latch));
                self.set_phi(V::Inst(this_item), retained);
            }
            let destination = |number: usize| if number == item { latch } else { number };
            for &this_item in &back {
                self.blocks[this_item].term = match self.blocks[this_item].term {
                    Some(Term::Br(t)) => Some(Term::Br(destination(t))),
                    Some(Term::CondBr(c, t, f)) => {
                        Some(Term::CondBr(c, destination(t), destination(f)))
                    }
                    another => another,
                };
            }
        }
    }

    /// Reverse postorder from the entry, predecessors, immediate dominators
    /// (Cooper, Harvey and Kennedy; `usize::MAX` for unreachable blocks).
    fn analyze(&self) -> (Vec<usize>, Vec<Vec<usize>>, Vec<usize>) {
        let block_count = self.blocks.len();
        let succs = |number: usize| successors(self.blocks[number].term);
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
        let rpo = post;
        let mut order = vec![usize::MAX; block_count];
        for (index, &b) in rpo.iter().enumerate() {
            order[b] = index;
        }
        let mut predicates = vec![Vec::new(); block_count];
        for &item in &rpo {
            for &this_item in succs(item).iter() {
                predicates[this_item].push(item);
            }
        }
        let mut idom = vec![usize::MAX; block_count];
        idom[0] = 0;
        let mut modified = true;
        while modified {
            modified = false;
            for &item in rpo.iter().skip(1) {
                let mut maximum = usize::MAX;
                for &this_item in &predicates[item] {
                    if idom[this_item] == usize::MAX {
                        continue;
                    }
                    maximum = if maximum == usize::MAX {
                        this_item
                    } else {
                        let (mut x, mut y) = (this_item, maximum);
                        while x != y {
                            while order[x] > order[y] {
                                x = idom[x];
                            }
                            while order[y] > order[x] {
                                y = idom[y];
                            }
                        }
                        x
                    };
                }
                if maximum != idom[item] {
                    idom[item] = maximum;
                    modified = true;
                }
            }
        }
        (rpo, predicates, idom)
    }

    /// Whether any instruction emitted from reachable blocks uses `half` or `i16`.
    pub fn uses_16bit(&self) -> bool {
        let is_16 = |ty: Ty| matches!(self.types[ty.0 as usize], TypeDef::Half | TypeDef::Int(16));
        if !self
            .types
            .iter()
            .any(|t| matches!(t, TypeDef::Half | TypeDef::Int(16)))
        {
            return false;
        }
        let alive = self.live();
        let mut visited = vec![false; self.blocks.len()];
        let mut stack = vec![0usize];
        if !visited.is_empty() {
            visited[0] = true;
        }
        while let Some(b) = stack.pop() {
            for &item in successors(self.blocks[b].term).iter() {
                if !visited[item] {
                    visited[item] = true;
                    stack.push(item);
                }
            }
        }
        for (index, block) in self.blocks.iter().enumerate() {
            if !visited[index] {
                continue;
            }
            for &item in block
                .phis
                .iter()
                .filter(|&&this_phis| alive[this_phis as usize])
                .chain(&block.body)
            {
                let instruction = &self.insts[item as usize];
                if is_16(instruction.ty) {
                    return true;
                }
                let mut located = false;
                for_each_operand(&instruction.op, |v| {
                    located |= is_16(self.type_of(v));
                });
                if located {
                    return true;
                }
            }
        }
        false
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn write(&self) -> Vec<u8> {
        let has_16 = self
            .types
            .iter()
            .any(|t| matches!(t, TypeDef::Half | TypeDef::Int(16)));
        self.write_with(has_16)
    }

    pub fn write_with(&self, native_16bit_layout: bool) -> Vec<u8> {
        let est_words = self
            .insts
            .len()
            .saturating_mul(4)
            .saturating_add(self.consts.len().saturating_mul(2))
            .saturating_add(self.mds.len().saturating_mul(4))
            .saturating_add(256);
        let mut writer = Writer::with_capacity(est_words);
        // Reusable scratch buffer for variable-length records across all blocks.
        let mut with_capacity_result: Vec<u64> = Vec::with_capacity(16);
        writer.bytes(b"BC\xC0\xDE");
        writer.enter(MODULE_BLOCK, 3);
        writer.record(1, &[1]); // VERSION: relative value ids

        // Attribute groups 1-4 and one list per group.
        writer.enter(PARAMATTR_GROUP_BLOCK, 3);
        for (identifier, kinds) in [
            (1, &[18u64, 20][..]),
            (2, &[18]),
            (3, &[18, 21]),
            (4, &[12, 18]),
        ] {
            with_capacity_result.clear();
            with_capacity_result.extend([identifier, 0xFFFF_FFFF]);
            for &this_kind in kinds {
                with_capacity_result.extend([0, this_kind]);
            }
            writer.record(3, &with_capacity_result);
        }
        writer.exit();
        writer.enter(PARAMATTR_BLOCK, 3);
        for identifier in 1..=4 {
            writer.record(2, &[identifier]);
        }
        writer.exit();

        writer.enter(TYPE_BLOCK, 4);
        writer.record(1, &[self.types.len() as u64]);
        for item in &self.types {
            match item {
                TypeDef::Void => writer.record(2, &[]),
                TypeDef::Float => writer.record(3, &[]),
                TypeDef::Double => writer.record(4, &[]),
                TypeDef::Half => writer.record(10, &[]),
                TypeDef::Int(int) => writer.record(7, &[u64::from(*int)]),
                TypeDef::Ptr(p, space) => writer.record(8, &[u64::from(p.0), u64::from(*space)]),
                TypeDef::Array(n, e) => writer.record(11, &[u64::from(*n), u64::from(e.0)]),
                TypeDef::Vector(n, e) => writer.record(12, &[u64::from(*n), u64::from(e.0)]),
                TypeDef::Struct(name, fields) => {
                    with_capacity_result.clear();
                    with_capacity_result.push(0);
                    with_capacity_result.extend(fields.iter().map(|field| u64::from(field.0)));
                    match name {
                        Some(this_name) => {
                            writer.record_bytes(19, &[], this_name.as_bytes());
                            writer.record(20, &with_capacity_result);
                        }
                        None => writer.record(18, &with_capacity_result),
                    }
                }
                TypeDef::Func(result, parameters) => {
                    with_capacity_result.clear();
                    with_capacity_result.extend([0, u64::from(result.0)]);
                    with_capacity_result
                        .extend(parameters.iter().map(|parameter| u64::from(parameter.0)));
                    writer.record(21, &with_capacity_result);
                }
            }
        }
        writer.exit();

        writer.record_bytes(2, &[], b"dxil-ms-dx");
        let datalayout: &[u8] = if native_16bit_layout {
            b"e-m:e-p:32:32-i1:32-i8:8-i16:16-i32:32-i64:64-f16:16-f32:32-f64:64-n8:16:32:64"
        } else {
            b"e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64"
        };
        writer.record_bytes(3, &[], datalayout);
        let first_const = (self.globals.len() + self.funcs.len()) as u64;
        for global in &self.globals {
            // [type, address space << 2 | explicit type | constant, init id
            // + 1, linkage (external 0, internal 3), log2 alignment + 1,
            // section]
            let (constant, initial, linkage) = match global.init {
                Some(this_initial) => (1, first_const + u64::from(this_initial) + 1, 3),
                None => (0, 0, 0),
            };
            writer.record(
                7,
                &[
                    u64::from(global.ty.0),
                    u64::from(global.space) << 2 | 2 | constant,
                    initial,
                    linkage,
                    3,
                    0,
                ],
            );
        }
        for func in &self.funcs {
            // [type, cc, isproto, linkage, paramattr, align, section,
            // visibility, gc, unnamed_addr, prologue, dllstorage, comdat, prefix]
            let attr = func.attr.map_or(0, |attribute| attribute as u64);
            writer.record(
                8,
                &[
                    u64::from(func.ty.0),
                    0,
                    u64::from(!func.body),
                    0,
                    attr,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
            );
        }

        // Value ids: globals, functions, constants, instructions.
        let globals = self.globals.len() as u32;
        let funcs = globals + self.funcs.len() as u32;
        let const_id = |number: u32| u64::from(funcs + number);
        writer.enter(CONSTANTS_BLOCK, 4);
        let mut current = None;
        for (type_id, c) in &self.consts {
            if current != Some(*type_id) {
                writer.record(1, &[u64::from(type_id.0)]);
                current = Some(*type_id);
            }
            match c {
                Const::Undef => writer.record(3, &[]),
                Const::Int(int) => writer.record(4, &[signed(*int)]),
                Const::Half(bit_pattern) => writer.record(6, &[u64::from(*bit_pattern)]),
                Const::Float(bit_pattern) => writer.record(6, &[u64::from(*bit_pattern)]),
                Const::Aggregate(ids) => {
                    with_capacity_result.clear();
                    with_capacity_result.extend(ids.iter().map(|&this_ids| const_id(this_ids)));
                    writer.record(7, &with_capacity_result);
                }
            }
        }
        writer.exit();

        // Phis nothing reads are left out (one register per phi makes many).
        let alive = self.live();

        // Blocks are laid out in reverse postorder, so every block follows
        // its forward predecessors (drivers take a branch to an earlier
        // block for a loop's back edge).
        let succs = |number: usize| successors(self.blocks[number].term);
        let mut visited = vec![false; self.blocks.len()];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        visited[0] = true;
        while let Some(top) = stack.last_mut() {
            let (second, k) = *top;
            top.1 += 1;
            match succs(second).get(k) {
                Some(&s) if !visited[s] => {
                    visited[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(second);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let mut position = vec![u64::MAX; self.blocks.len()];
        for (this_index, &second) in post.iter().enumerate() {
            position[second] = this_index as u64;
        }
        // An empty latch (only a branch back to its loop header) is folded
        // into its one predecessor, so the exiting block is the latch as in
        // DXC's loops; the AMD driver hangs on divergent loops otherwise.
        let mut predicates = vec![Vec::new(); self.blocks.len()];
        for &item in &post {
            for &this_item in succs(item).iter() {
                predicates[this_item].push(item);
            }
        }
        let mut fold = vec![None; self.blocks.len()];
        for &item in &post {
            let block = &self.blocks[item];
            if let (Some(Term::Br(h)), true, [p]) = (
                block.term,
                block.phis.is_empty() && block.body.is_empty(),
                &predicates[item][..],
            ) && position[h] < position[item]
                && !succs(*p).contains(&h)
                // Not into the latch of another loop: one block would close
                // two loops (see `split_shared_latches`).
                && !succs(*p).iter().any(|&this_item| this_item != item && position[this_item] <= position[*p])
            {
                fold[item] = Some((*p, h));
            }
        }
        let layout: Vec<usize> = post
            .into_iter()
            .filter(|&this_post| fold[this_post].is_none())
            .collect();
        let mut position = vec![u64::MAX; self.blocks.len()];
        for (this_index, &second) in layout.iter().enumerate() {
            position[second] = this_index as u64;
        }
        // Branch targets and phi blocks through folded latches.
        let target = |number: usize| fold[number].map_or(position[number], |(_, h)| position[h]);
        let origin = |number: usize| fold[number].map_or(position[number], |(p, _)| position[p]);

        // Instruction value ids, in layout order.
        let base = funcs + self.consts.len() as u32;
        let mut ids = vec![u32::MAX; self.insts.len()];
        let mut following = base;
        for item in layout.iter().map(|&this_layout| &self.blocks[this_layout]) {
            for &this_item in item
                .phis
                .iter()
                .filter(|&&this_phis| alive[this_phis as usize])
                .chain(&item.body)
            {
                if !self.is_void(self.insts[this_item as usize].ty) {
                    ids[this_item as usize] = following;
                    following += 1;
                }
            }
        }
        let abs = |v: V| -> u32 {
            match v {
                V::Global(global) => global,
                V::Func(function) => globals + function,
                V::Const(i) => funcs + i,
                V::Inst(instruction) => {
                    let identifier = ids[instruction as usize];
                    assert_ne!(identifier, u32::MAX, "use of a void value");
                    identifier
                }
            }
        };

        writer.enter(METADATA_BLOCK, 3);
        for item in &self.mds {
            match item {
                MdDef::Str(contents) => writer.record_bytes(1, &[], contents.as_bytes()),
                MdDef::Value(type_id, v) => {
                    writer.record(2, &[u64::from(type_id.0), u64::from(abs(*v))])
                }
                MdDef::Node(operations) => {
                    with_capacity_result.clear();
                    with_capacity_result.extend(operations.iter().map(|operation| {
                        operation.map_or(0, |this_operation| u64::from(this_operation.0) + 1)
                    }));
                    writer.record(3, &with_capacity_result);
                }
            }
        }
        for (name, nodes) in &self.named {
            writer.record_bytes(4, &[], name.as_bytes());
            with_capacity_result.clear();
            with_capacity_result.extend(nodes.iter().map(|node| u64::from(node.0)));
            writer.record(10, &with_capacity_result);
        }
        writer.exit();
        // The metadata kinds an LLVM 3.7 module declares, as DXC writes them.
        writer.enter(METADATA_BLOCK, 3);
        for (identifier, category) in [
            "dbg",
            "tbaa",
            "prof",
            "fpmath",
            "range",
            "tbaa.struct",
            "invariant.load",
            "alias.scope",
            "noalias",
            "nontemporal",
            "llvm.mem.parallel_loop_access",
            "nonnull",
            "dereferenceable",
            "dereferenceable_or_null",
        ]
        .into_iter()
        .enumerate()
        {
            writer.record_bytes(6, &[identifier as u64], category.as_bytes());
        }
        writer.exit();

        writer.enter(VALUE_SYMTAB_BLOCK, 4);
        let names = self.globals.iter().map(|global| &global.name);
        for (this_index, name) in names
            .chain(self.funcs.iter().map(|func| &func.name))
            .enumerate()
        {
            writer.record_bytes(1, &[this_index as u64], name.as_bytes());
        }
        writer.exit();

        let strict_fp = if self.fast_fp_flags != 0 {
            self.strict_fp_insts()
        } else {
            Vec::new()
        };
        writer.enter(FUNCTION_BLOCK, 4);
        writer.record(1, &[layout.len() as u64]);
        let mut instruction_id = base;
        for item in layout.iter().map(|&this_layout| &self.blocks[this_layout]) {
            for &this_item in item
                .phis
                .iter()
                .filter(|&&this_phis| alive[this_phis as usize])
                .chain(&item.body)
            {
                let inst = &self.insts[this_item as usize];
                let relative = |v: V| {
                    let abs_result = abs(v);
                    assert!(
                        abs_result < instruction_id,
                        "forward reference outside a phi"
                    );
                    u64::from(instruction_id - abs_result)
                };
                match &inst.op {
                    Op::Bin(op, left, right, fmf) => {
                        // Emit fast-math flags on non-strict f32 ops so the host driver can
                        // fuse `FFMA`, while keeping the entire `SV_Position`/`SV_Depth*`/
                        // clip/cull backward cone, `isSpecialFloat`/`ord`/`uno` inputs,
                        // local non-finite producers, and `fsub ±0.0, x` sign-bit negations
                        // strictly IEEE-exact.
                        let is_fneg = *op == Bin::Sub && self.float_k(*left) == Some(0.0);
                        let out_fmf = if self.fast_fp_flags != 0
                            && !strict_fp[this_item as usize]
                            && !is_fneg
                            && matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                            && matches!(op, Bin::Add | Bin::Sub | Bin::Mul | Bin::SDiv)
                        {
                            *fmf | self.fast_fp_flags
                        } else {
                            *fmf
                        };
                        if out_fmf != 0 {
                            writer.record(
                                2,
                                &[
                                    relative(*left),
                                    relative(*right),
                                    *op as u64,
                                    u64::from(out_fmf),
                                ],
                            );
                        } else {
                            writer.record(2, &[relative(*left), relative(*right), *op as u64]);
                        }
                    }
                    Op::Cast(operation, v) => {
                        writer.record(3, &[relative(*v), u64::from(inst.ty.0), *operation as u64])
                    }
                    Op::Cmp(p, left, right) => {
                        writer.record(28, &[relative(*left), relative(*right), u64::from(*p)])
                    }
                    Op::Select(c, t, f) => {
                        writer.record(29, &[relative(*t), relative(*f), relative(*c)])
                    }
                    Op::Extract(a, idx) => {
                        if matches!(self.types[self.type_of(*a).0 as usize], TypeDef::Vector(..)) {
                            let index = self.const_ids
                                [&(self.ty_i32.unwrap(), Const::Int(i64::from(*idx)))];
                            writer.record(6, &[relative(*a), relative(V::Const(index))]);
                        } else {
                            writer.record(26, &[relative(*a), u64::from(*idx)]);
                        }
                    }
                    Op::Call(f, arguments) => {
                        with_capacity_result.clear();
                        with_capacity_result.extend([
                            0,
                            1 << 15,
                            u64::from(self.funcs[*f as usize].ty.0),
                        ]);
                        with_capacity_result.push(relative(V::Func(*f)));
                        with_capacity_result
                            .extend(arguments.iter().map(|&argument| relative(argument)));
                        writer.record(34, &with_capacity_result);
                    }
                    Op::Phi(incoming) => {
                        with_capacity_result.clear();
                        with_capacity_result.push(u64::from(inst.ty.0));
                        for &(inner_item, item) in incoming {
                            with_capacity_result.push(signed(
                                i64::from(instruction_id) - i64::from(abs(inner_item)),
                            ));
                            with_capacity_result.push(origin(item));
                        }
                        writer.record(16, &with_capacity_result);
                    }
                    Op::Gep(type_id, p, idx) => {
                        with_capacity_result.clear();
                        with_capacity_result.extend([0, u64::from(type_id.0), relative(*p)]);
                        with_capacity_result
                            .extend(idx.iter().map(|&this_index| relative(this_index)));
                        writer.record(43, &with_capacity_result);
                    }
                    // Alignment 4 (log2 + 1), not volatile.
                    Op::Load(load) => {
                        writer.record(20, &[relative(*load), u64::from(inst.ty.0), 3, 0])
                    }
                    Op::Store(p, v) => writer.record(44, &[relative(*p), relative(*v), 3, 0]),
                    // Sequentially consistent, across threads.
                    Op::AtomicRmw(operation, p, v) => writer.record(
                        38,
                        &[relative(*p), relative(*v), *operation as u64, 0, 6, 1],
                    ),
                    Op::CmpXchg(p, c, n) => {
                        writer.record(
                            46,
                            &[relative(*p), relative(*c), relative(*n), 0, 6, 1, 6, 0],
                        );
                    }
                }
                if !self.is_void(inst.ty) {
                    instruction_id += 1;
                }
            }
            match item.term.expect("unterminated block") {
                Term::Ret => writer.record(10, &[]),
                Term::Br(t) => writer.record(11, &[target(t)]),
                Term::CondBr(c, t, f) => {
                    let abs_result = abs(c);
                    assert!(abs_result < instruction_id);
                    writer.record(
                        11,
                        &[target(t), target(f), u64::from(instruction_id - abs_result)],
                    );
                }
            }
        }
        writer.exit();
        writer.exit();
        writer.finish()
    }
}

const PROOF_VISITS: u32 = 1 << 14;

const MODULE_BLOCK: u64 = 8;
const PARAMATTR_BLOCK: u64 = 9;
const PARAMATTR_GROUP_BLOCK: u64 = 10;
const CONSTANTS_BLOCK: u64 = 11;
const FUNCTION_BLOCK: u64 = 12;
const VALUE_SYMTAB_BLOCK: u64 = 14;
const METADATA_BLOCK: u64 = 15;
const TYPE_BLOCK: u64 = 17;

/// Calls `f` with every value `op` reads, in operand order.
pub(self) fn for_each_operand(operation: &Op, mut callback: impl FnMut(V)) {
    match operation {
        Op::Bin(_, left, right, _)
        | Op::Cmp(_, left, right)
        | Op::Store(left, right)
        | Op::AtomicRmw(_, left, right) => {
            callback(*left);
            callback(*right);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => callback(*v),
        Op::Select(left, right, c) | Op::CmpXchg(left, right, c) => {
            callback(*left);
            callback(*right);
            callback(*c);
        }
        Op::Call(_, arguments) => arguments.iter().copied().for_each(callback),
        Op::Phi(inc) => inc.iter().for_each(|this_inc| callback(this_inc.0)),
        Op::Gep(_, p, index) => {
            callback(*p);
            index.iter().copied().for_each(callback);
        }
    }
}

fn map_operands(operation: &mut Op, mut callback: impl FnMut(&mut V)) {
    match operation {
        Op::Bin(_, left, right, _)
        | Op::Cmp(_, left, right)
        | Op::Store(left, right)
        | Op::AtomicRmw(_, left, right) => {
            callback(left);
            callback(right);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => callback(v),
        Op::Select(left, right, c) | Op::CmpXchg(left, right, c) => {
            callback(left);
            callback(right);
            callback(c);
        }
        Op::Call(_, arguments) => arguments.iter_mut().for_each(callback),
        Op::Phi(inc) => inc
            .iter_mut()
            .for_each(|this_inc| callback(&mut this_inc.0)),
        Op::Gep(_, p, index) => {
            callback(p);
            index.iter_mut().for_each(callback);
        }
    }
}

/// A block's successors (at most two), without allocating.
struct Succs {
    to: [usize; 2],
    len: usize,
}

impl ops::Deref for Succs {
    type Target = [usize];
    fn deref(&self) -> &[usize] {
        &self.to[..self.len]
    }
}

pub(self) fn successors(term: Option<Term>) -> Succs {
    match term {
        Some(Term::Br(t)) => Succs { to: [t, 0], len: 1 },
        Some(Term::CondBr(_, t, f)) => Succs { to: [t, f], len: 2 },
        _ => Succs { to: [0, 0], len: 0 },
    }
}

/// LLVM's signed VBR operand: magnitude shifted left, sign in bit 0.
fn signed(number: i64) -> u64 {
    if number >= 0 {
        (number as u64) << 1
    } else {
        (number.unsigned_abs() << 1) | 1
    }
}

/// The bitstream: little-endian 32-bit words filled from bit 0.
#[derive(Default)]
struct Writer {
    words: Vec<u32>,
    cur: u64,
    bits: u32,
    /// Per open block: abbreviation width, index of its length word.
    stack: Vec<(u32, usize)>,
}

impl Writer {
    fn with_capacity(data_words: usize) -> Self {
        Self {
            words: Vec::with_capacity(data_words),
            cur: 0,
            bits: 0,
            stack: Vec::with_capacity(4),
        }
    }

    #[inline]
    fn width(&self) -> u32 {
        self.stack.last().map_or(2, |value| value.0)
    }

    #[inline]
    fn emit(&mut self, number: u64, width: u32) {
        debug_assert!(width <= 32 && (width == 64 || number >> width == 0));
        self.cur |= number << self.bits;
        self.bits += width;
        if self.bits >= 32 {
            self.words.push(self.cur as u32);
            self.cur >>= 32;
            self.bits -= 32;
        }
    }

    #[inline]
    fn vbr(&mut self, mut number: u64, width: u32) {
        let high = 1u64 << (width - 1);
        if number < high {
            self.emit(number, width);
            return;
        }
        while number >= high {
            self.emit((number & (high - 1)) | high, width);
            number >>= width - 1;
        }
        self.emit(number, width);
    }

    fn align(&mut self) {
        if self.bits > 0 {
            self.words.push(self.cur as u32);
            self.cur = 0;
            self.bits = 0;
        }
    }

    fn bytes(&mut self, this_bytes: &[u8]) {
        for &this_byte in this_bytes {
            self.emit(u64::from(this_byte), 8);
        }
    }

    fn enter(&mut self, identifier: u64, width: u32) {
        self.emit(1, self.width()); // ENTER_SUBBLOCK
        self.vbr(identifier, 8);
        self.vbr(u64::from(width), 4);
        self.align();
        self.words.push(0);
        self.stack.push((width, self.words.len()));
    }

    fn exit(&mut self) {
        self.emit(0, self.width()); // END_BLOCK
        self.align();
        let (_, begin) = self.stack.pop().expect("open block");
        self.words[begin - 1] = (self.words.len() - begin) as u32;
    }

    /// An unabbreviated record.
    fn record(&mut self, code: u64, operations: &[u64]) {
        self.emit(3, self.width());
        self.vbr(code, 6);
        self.vbr(operations.len() as u64, 6);
        for &operation in operations {
            self.vbr(operation, 6);
        }
    }

    /// An unabbreviated record with `prefix` operands followed by raw bytes
    /// encoded as VBR6 operands (bit-exact with `chars()` without allocating).
    fn record_bytes(&mut self, code: u64, prefix: &[u64], raw_bytes: &[u8]) {
        self.emit(3, self.width());
        self.vbr(code, 6);
        self.vbr((prefix.len() + raw_bytes.len()) as u64, 6);
        for &item in prefix {
            self.vbr(item, 6);
        }
        for &byte in raw_bytes {
            self.vbr(u64::from(byte), 6);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.align();
        let mut output = Vec::with_capacity(self.words.len() * 4);
        for &data_word in &self.words {
            output.extend_from_slice(&data_word.to_le_bytes());
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proven_most_bounds_integer_arithmetic_and_nothing_built_of_floats() {
        let mut module = Module::default();
        let block = module.new_block();
        let (i32t, i8t, f32t) = (module.int(32), module.int(8), module.float());
        let single = module.f32(0x3F80_0000);
        let x = module.cast(block, Cast::Bitcast, single, i32t);
        let [bit_mask, k4, k8, k16, near] =
            [0xFFFF, 4, 8, 16, 0xFFFF_0001].map(|item| module.i32(item));
        let low = module.bin(block, Bin::And, x, bit_mask);
        let shifted = module.bin(block, Bin::Shl, low, k4);
        let past = module.bin(block, Bin::Shl, shifted, k16);
        let wraps = module.bin(block, Bin::Add, low, near);
        let top = module.bin(block, Bin::LShr, x, k8);
        let byte = module.cast(block, Cast::Trunc, x, i8t);
        let widened = module.cast(block, Cast::ZExt, byte, i32t);
        let float = module.cast(block, Cast::Bitcast, low, f32t);
        let running_sum = module.bin(block, Bin::Add, float, float);
        let back = module.cast(block, Cast::Bitcast, running_sum, i32t);
        let bounds =
            [x, low, shifted, past, wraps, top, widened, back].map(|item| module.proven_most(item));
        assert_eq!(
            bounds,
            [
                None,
                Some(0xFFFF),
                Some(0xF_FFF0),
                None,
                None,
                Some(0xFF_FFFF),
                Some(0xFF),
                None
            ]
        );
        let by_unknown = [Bin::LShr, Bin::Shl, Bin::UDiv, Bin::URem]
            .map(|operation| module.bin(block, operation, low, x));
        assert_eq!(
            by_unknown.map(|this_by_unknown| module.proven_most(this_by_unknown)),
            [Some(0xFFFF), None, None, None]
        );
        let by_known = [(Bin::UDiv, low, k8), (Bin::URem, x, k16)]
            .map(|(operation, a, k)| module.bin(block, operation, a, k));
        assert_eq!(
            by_known.map(|this_by_known| module.proven_most(this_by_known)),
            [Some(0x1FFF), Some(15)]
        );
    }

    #[test]
    fn proven_most_gives_up_at_once_on_a_shared_value_added_to_itself_35_times() {
        let mut module = Module::default();
        let block = module.new_block();
        let [single, two, low5, bit_mask] = [1, 2, 31, 0xFFFF].map(|item| module.i32(item));
        let doubled = (0..35).fold(single, |d, _| module.bin(block, Bin::Add, d, d));
        let past = module.bin(block, Bin::Add, doubled, two);
        let by = module.bin(block, Bin::And, past, low5);
        let shifted = module.bin(block, Bin::LShr, bit_mask, by);
        assert_eq!(module.proven_most(shifted), Some(0xFFFF));
        assert_eq!(module.proven_most(doubled), None);
        let few = (0..10).fold(single, |d, _| module.bin(block, Bin::Add, d, d));
        let by_few = module.bin(block, Bin::And, few, low5);
        let few_past = module.bin(block, Bin::Add, by_few, two);
        let exact = module.bin(block, Bin::LShr, bit_mask, few_past);
        assert_eq!(
            [few, exact].map(|item| module.proven_most(item)),
            [Some(1024), Some(0x3FFF)]
        );
    }

    #[test]
    fn writer_record_bytes_and_finish_match_reference() {
        let payloads: &[(&[u64], &[u8])] = &[
            (&[], b""),
            (&[], b"dxil-ms-dx"),
            (&[0], b"dbg"),
            (&[42, 999], b"dx.op.rawBufferLoad.i32"),
            (
                &[],
                b"e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64",
            ),
        ];
        for &(prefix, raw_bytes) in payloads {
            let mut w_new = Writer::with_capacity(16);
            w_new.enter(MODULE_BLOCK, 3);
            w_new.record_bytes(6, prefix, raw_bytes);
            w_new.exit();
            let actual = w_new.finish();

            let mut w_ref = Writer::default();
            w_ref.enter(MODULE_BLOCK, 3);
            let mut operations = prefix.to_vec();
            operations.extend(raw_bytes.iter().map(|&byte| u64::from(byte)));
            w_ref.record(6, &operations);
            w_ref.exit();
            w_ref.align();
            let expected: Vec<u8> = w_ref
                .words
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn primitive_type_cache_preserves_insertion_order_and_single_latches() {
        let mut module = Module::default();
        let float_result = module.float();
        let i32t = module.int(32);
        let i1t = module.int(1);
        let i8t = module.int(8);
        let void = module.void();
        assert_eq!(
            module.types,
            vec![
                TypeDef::Float,
                TypeDef::Int(32),
                TypeDef::Int(1),
                TypeDef::Int(8),
                TypeDef::Void
            ]
        );
        assert_eq!(module.float(), float_result);
        assert_eq!(module.int(32), i32t);
        assert_eq!(module.int(1), i1t);
        assert_eq!(module.int(8), i8t);
        assert_eq!(module.void(), void);

        // Nested loop with shared latch (triggers split_shared_latches + unify_latches).
        let fty = module.func_ty(void, vec![]);
        module.ptr(fty);
        let _main = module.function("main", fty, None, true);
        let record = module.new_block();
        let outer = module.new_block();
        let nested = module.new_block();
        let latch = module.new_block();
        let exit = module.new_block();
        let zero = module.i32(0);
        let single = module.i32(1);
        let p_outer = module.phi(outer, i32t);
        let p_inner = module.phi(nested, i32t);
        let following = module.bin(latch, Bin::Add, p_inner, single);
        let c1 = module.cmp(latch, pred::IULT, following, single);
        let c2 = module.cmp(outer, pred::EQ, p_outer, zero);
        module.terminate(record, Term::Br(outer));
        module.terminate(outer, Term::CondBr(c2, nested, exit));
        module.terminate(nested, Term::Br(latch));
        module.terminate(latch, Term::CondBr(c1, nested, outer));
        module.terminate(exit, Term::Ret);
        module.set_phi(p_outer, vec![(zero, record), (following, latch)]);
        module.set_phi(p_inner, vec![(p_outer, outer), (following, latch)]);

        module.single_latches();
        let raw_bytes = module.write();
        assert!(raw_bytes.starts_with(b"BC\xC0\xDE"));
    }

    fn is_strict(strict: &[bool], value: V) -> bool {
        let V::Inst(instruction) = value else {
            unreachable!()
        };
        strict[instruction as usize]
    }

    #[test]
    fn strict_fp_traces_denominator_through_division() {
        let mut module = Module::default();
        let block = module.new_block();
        let float = module.float();
        let pointer = module.global("in", float, 3);
        let [a, x, y] = std::array::from_fn(|_| module.load(block, pointer));
        let single = module.f32(1.0f32.to_bits());
        let product = module.bin(block, Bin::Mul, a, x);
        let denominator = module.bin(block, Bin::Add, product, y);
        let reciprocal = module.bin(block, Bin::SDiv, single, denominator);
        module.cmp(block, pred::UNO, reciprocal, single);

        let strict = module.strict_fp_insts();
        assert!(is_strict(&strict, reciprocal));
        assert!(is_strict(&strict, denominator));
        assert!(is_strict(&strict, product));
    }

    #[test]
    fn strict_fp_traces_both_inputs_of_guarded_output_consumers() {
        for operation in [Bin::Add, Bin::Sub, Bin::Mul] {
            let mut this_shader = crate::emit::shader::Shader::new(false);
            let this_entry = this_shader.entry;
            let pointer = this_shader.m.global("in", this_shader.t.f32, 3);
            let [x, y] = std::array::from_fn(|_| this_shader.m.load(this_entry, pointer));
            let single = this_shader.m.f32(1.0f32.to_bits());
            let denominator = this_shader.m.bin(this_entry, Bin::Add, x, single);
            let reciprocal = this_shader
                .m
                .bin(this_entry, Bin::SDiv, single, denominator);
            let factor = this_shader.m.bin(this_entry, Bin::Mul, x, y);
            let output = this_shader.m.bin(this_entry, operation, reciprocal, factor);
            let zero = this_shader.m.i32(0);
            let column = this_shader.m.i8(0);
            this_shader.op(
                this_entry,
                "storeOutput.f32",
                Attr::NoUnwind,
                this_shader.t.void,
                5,
                &[zero, zero, column, output],
            );
            this_shader.m.set_strict_outputs(vec![0]);

            let strict = this_shader.m.strict_fp_insts();
            assert!(is_strict(&strict, output));
            assert!(is_strict(&strict, denominator));
            assert!(is_strict(&strict, factor));

            // Ordinary shading keeps the local guards without making their inputs strict.
            this_shader.m.set_strict_outputs(vec![]);
            let local = this_shader.m.strict_fp_insts();
            assert!(is_strict(&local, reciprocal));
            assert!(is_strict(&local, output));
            assert!(!is_strict(&local, denominator));
            assert!(!is_strict(&local, factor));
        }
    }

    #[test]
    fn strict_fp_protects_is_special_float_and_lds_roundtrip() {
        let mut this_shader = crate::emit::shader::Shader::new(false);
        let this_entry = this_shader.entry;
        let pointer = this_shader.m.global("lds", this_shader.t.f32, 3);
        let in_pointer = this_shader.m.global("in", this_shader.t.f32, 3);
        let [x, y, z] = std::array::from_fn(|_| this_shader.m.load(this_entry, in_pointer));
        let stored_value = this_shader.m.bin(this_entry, Bin::Mul, x, y);
        this_shader.m.store(this_entry, pointer, stored_value);
        let loaded = this_shader.m.load(this_entry, pointer);
        this_shader.op(
            this_entry,
            "isSpecialFloat.f32",
            Attr::ReadNone,
            this_shader.t.i1,
            10,
            &[loaded],
        );
        let unrelated = this_shader.m.bin(this_entry, Bin::Mul, y, z);

        let strict = this_shader.m.strict_fp_insts();
        assert!(is_strict(&strict, loaded));
        assert!(is_strict(&strict, stored_value));
        assert!(!is_strict(&strict, unrelated));
    }
}
