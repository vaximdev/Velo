use super::Inst;
use super::LdsState;
use super::for_each_operand;
use crate::det::HashMap;
use std::collections::BTreeMap;
use std::mem;

use crate::det::HashSet;

use super::{Attr, Bin, Cast, Const, Module, Op, Term, Ty, TypeDef, V, pred, successors};
use crate::emit::shader::{
    ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_STRIDES_COUNT, SLOT_TABLES,
};

const SM120_MAX_SMEM_CARVEOUT_BYTES: u32 = 100 * 1024;
const SM120_DRIVER_RESERVED_BYTES_PER_CTA: u32 = 1024;
const SM120_SHARED_ALLOC_GRANULARITY: u32 = 128;
const SM120_MAX_WARPS_PER_SM: u32 = 48;
const SM120_MAX_CTAS_PER_SM: u32 = 32;
const D3D12_MAX_LDS_BYTES: u32 = 32 * 1024;
const HARD_MAX_TOTAL_LDS_BYTES: u32 = 16_384;
const _: () = assert!(HARD_MAX_TOTAL_LDS_BYTES <= D3D12_MAX_LDS_BYTES);

/// 64-byte guard band between guest declared LDS and preload slots so
/// unclamped guest OOB `ds_write` cannot corrupt preloaded uniform dwords.
const PRELOAD_GUARD_DWORDS: u32 = 16;

const MIN_LOOP_UNIFORM_LOAD_SITES: usize = 16;
const MIN_UNIQUE_PRELOAD_DWORDS: u32 = 8;
const PRELOAD_WARP_LANES: u32 = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct ExprId(u32);

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum SourceKey {
    Binding {
        bind: [i32; 4],
        index: ExprId,
        props: (i32, i32),
    },
    Heap {
        slot: ExprId,
        props: (i32, i32),
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum SourceGroup {
    Binding {
        bind: [i32; 4],
        index: ExprId,
        props: (i32, i32),
        load_mask: u8,
    },
    Heap {
        props: (i32, i32),
        load_mask: u8,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ExprDef {
    Const(V),
    GroupId(u32),
    CBufLoad {
        bind: [i32; 4],
        bind_index: ExprId,
        props: (i32, i32),
        reg_index: ExprId,
        ret_ty: Ty,
        is_f32: bool,
    },
    Bin {
        ty: Ty,
        op: u8,
        a: ExprId,
        b: ExprId,
    },
    Cast {
        ty: Ty,
        op: u8,
        v: ExprId,
    },
    Cmp {
        pred: u8,
        a: ExprId,
        b: ExprId,
    },
    Select {
        ty: Ty,
        cond: ExprId,
        t: ExprId,
        f: ExprId,
    },
    Extract {
        ty: Ty,
        agg: ExprId,
        comp: u32,
    },
    DxPure {
        func: u32,
        ret_ty: Ty,
        args: Vec<ExprId>,
    },
    PreloadDword {
        cand_id: u32,
        comp: u8,
        ty: Ty,
    },
}

struct ExprTable {
    defs: Vec<ExprDef>,
    ids: HashMap<ExprDef, ExprId>,
    stages: Vec<u8>,
    entry_vals: Vec<Option<V>>,
}

impl ExprTable {
    fn new() -> Self {
        Self {
            defs: Vec::new(),
            ids: HashMap::default(),
            stages: Vec::new(),
            entry_vals: Vec::new(),
        }
    }

    fn intern(&mut self, definition: ExprDef, stage: u8, entry_value: Option<V>) -> ExprId {
        if let Some(&identifier) = self.ids.get(&definition) {
            if entry_value.is_some() && self.entry_vals[identifier.0 as usize].is_none() {
                self.entry_vals[identifier.0 as usize] = entry_value;
            }
            return identifier;
        }
        let identifier = ExprId(self.defs.len() as u32);
        self.ids.insert(definition.clone(), identifier);
        self.defs.push(definition);
        self.stages.push(stage);
        self.entry_vals.push(entry_value);
        identifier
    }

    fn stage(&self, expression_id: ExprId) -> u8 {
        self.stages[expression_id.0 as usize]
    }
}

#[derive(Clone)]
struct LoadCandidate {
    source: SourceKey,
    offset: ExprId,
    stage: u8,
    insts: Vec<u32>,
    min_align: u32,
    max_orig_mask: u8,
    pdom_orig_mask: u8,
}

pub(crate) fn sm120_lds_bytes_for_ctas(target_ctas: u32) -> usize {
    if target_ctas == 0 {
        return 0;
    }
    let maximum_billed_per_cta = SM120_MAX_SMEM_CARVEOUT_BYTES / target_ctas;
    if maximum_billed_per_cta <= SM120_DRIVER_RESERVED_BYTES_PER_CTA {
        return 0;
    }
    let user_ceiling = (maximum_billed_per_cta - SM120_DRIVER_RESERVED_BYTES_PER_CTA)
        & !(SM120_SHARED_ALLOC_GRANULARITY - 1);
    user_ceiling.min(HARD_MAX_TOTAL_LDS_BYTES) as usize
}

impl Module {
    fn sm120_lds_byte_ceiling(cta_threads: u32, existing_lds_dwords: u32) -> u32 {
        if cta_threads == 0 || cta_threads > 1024 {
            return 0;
        }
        let warps_per_cta = cta_threads.div_ceil(32).max(1);
        let maximum_ctas_threads = (SM120_MAX_WARPS_PER_SM / warps_per_cta)
            .min(SM120_MAX_CTAS_PER_SM)
            .max(1);
        let existing_bytes = existing_lds_dwords.saturating_mul(4);
        if existing_bytes >= HARD_MAX_TOTAL_LDS_BYTES {
            return 0;
        }
        let billed_existing = existing_bytes
            .next_multiple_of(SM120_SHARED_ALLOC_GRANULARITY)
            .saturating_add(SM120_DRIVER_RESERVED_BYTES_PER_CTA);
        let target_ctas = (SM120_MAX_SMEM_CARVEOUT_BYTES / billed_existing)
            .min(maximum_ctas_threads)
            .max(1);
        sm120_lds_bytes_for_ctas(target_ctas) as u32
    }

    pub(crate) fn blocks_postdominating_entry(
        &self,
        rpo: &[usize],
        predicates: &[Vec<usize>],
    ) -> Option<Vec<bool>> {
        let block_count = self.blocks.len();
        let mut reaches_result = vec![false; block_count];
        let mut workload = Vec::new();
        for &b in rpo {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                reaches_result[b] = true;
                workload.push(b);
            }
        }
        while let Some(u) = workload.pop() {
            for &item in &predicates[u] {
                if !reaches_result[item] {
                    reaches_result[item] = true;
                    workload.push(item);
                }
            }
        }
        if !reaches_result[0] {
            return None;
        }
        let is_sink: Vec<bool> = (0..block_count)
            .map(|b| {
                matches!(self.blocks[b].term, Some(Term::Ret) | None)
                    || successors(self.blocks[b].term).is_empty()
                    || !reaches_result[b]
            })
            .collect();

        let mut pdom = vec![false; block_count];
        pdom[0] = true;
        let mut visited = vec![false; block_count];
        let mut stack = Vec::new();
        for &cand in rpo {
            if cand == 0 {
                continue;
            }
            visited.fill(false);
            visited[0] = true;
            visited[cand] = true;
            stack.clear();
            stack.push(0);
            let mut bypassed = false;
            while let Some(u) = stack.pop() {
                if is_sink[u] {
                    bypassed = true;
                    break;
                }
                for &item in successors(self.blocks[u].term).iter() {
                    if !visited[item] {
                        visited[item] = true;
                        stack.push(item);
                    }
                }
            }
            pdom[cand] = !bypassed;
        }
        Some(pdom)
    }

    fn expr_byte_align(&self, expression_id: ExprId, exprs: &ExprTable) -> u32 {
        fn rec(
            m: &Module,
            expression_id: ExprId,
            exprs: &ExprTable,
            memo: &mut HashMap<ExprId, u32>,
        ) -> u32 {
            if let Some(&first) = memo.get(&expression_id) {
                return first;
            }
            let align_u32 = |number: u32| -> u32 {
                if number == 0 {
                    16
                } else {
                    1u32 << number.trailing_zeros().min(4)
                }
            };
            let resource = match &exprs.defs[expression_id.0 as usize] {
                ExprDef::Const(v) => m
                    .int_value(*v)
                    .map(|item| align_u32(item as u32))
                    .unwrap_or(1),
                ExprDef::Bin {
                    op: operation,
                    a: left,
                    b: right,
                    ..
                } => {
                    let aa = rec(m, *left, exprs, memo);
                    let ab = rec(m, *right, exprs, memo);
                    match *operation {
                        x if x == Bin::Add as u8
                            || x == Bin::Sub as u8
                            || x == Bin::Or as u8
                            || x == Bin::Xor as u8 =>
                        {
                            aa.min(ab)
                        }
                        x if x == Bin::Mul as u8 => aa.saturating_mul(ab).min(16),
                        x if x == Bin::Shl as u8 => {
                            if let ExprDef::Const(cv) = exprs.defs[right.0 as usize]
                                && let Some(sh) = m.int_value(cv)
                                && (0..32).contains(&sh)
                            {
                                (aa.saturating_mul(1u32 << (sh as u32).min(4))).min(16)
                            } else {
                                1
                            }
                        }
                        x if x == Bin::And as u8 => aa.max(ab),
                        _ => 1,
                    }
                }
                ExprDef::Select { t, f, .. } => {
                    rec(m, *t, exprs, memo).min(rec(m, *f, exprs, memo))
                }
                ExprDef::DxPure {
                    func: function,
                    args: arguments,
                    ..
                } => {
                    let fname = m.funcs[*function as usize].name.as_str();
                    if fname == "dx.op.binary.i32"
                        && arguments.len() == 3
                        && let ExprDef::Const(op_v) = exprs.defs[arguments[0].0 as usize]
                        && matches!(m.int_value(op_v), Some(39 | 40))
                    {
                        rec(m, arguments[1], exprs, memo).min(rec(m, arguments[2], exprs, memo))
                    } else {
                        1
                    }
                }
                _ => 1,
            };
            memo.insert(expression_id, resource);
            resource
        }
        let mut memo = HashMap::default();
        rec(self, expression_id, exprs, &mut memo)
    }

    fn expr_u32_max(&self, expression_id: ExprId, exprs: &ExprTable) -> u64 {
        fn rec(
            module: &Module,
            expression_id: ExprId,
            exprs: &ExprTable,
            memo: &mut HashMap<ExprId, u64>,
        ) -> u64 {
            if let Some(&high) = memo.get(&expression_id) {
                return high;
            }
            let u32_maximum = u32::MAX as u64;
            let resource = match &exprs.defs[expression_id.0 as usize] {
                ExprDef::Const(v) => module
                    .int_value(*v)
                    .map(|item| (item as u32) as u64)
                    .unwrap_or(u32_maximum),
                ExprDef::Bin {
                    op: operation,
                    a: left,
                    b: right,
                    ..
                } => {
                    let ha = rec(module, *left, exprs, memo);
                    let hb = rec(module, *right, exprs, memo);
                    match *operation {
                        x if x == Bin::And as u8 => ha.min(hb),
                        x if x == Bin::LShr as u8 => {
                            if let ExprDef::Const(cv) = exprs.defs[right.0 as usize]
                                && let Some(sh) = module.int_value(cv)
                                && (0..32).contains(&sh)
                            {
                                ha >> (sh as u32)
                            } else {
                                u32_maximum
                            }
                        }
                        x if x == Bin::Shl as u8 => {
                            if let ExprDef::Const(cv) = exprs.defs[right.0 as usize]
                                && let Some(sh) = module.int_value(cv)
                                && (0..32).contains(&sh)
                                && (ha << (sh as u32)) <= u32_maximum
                            {
                                ha << (sh as u32)
                            } else {
                                u32_maximum
                            }
                        }
                        x if x == Bin::Add as u8 => {
                            if ha + hb <= u32_maximum {
                                ha + hb
                            } else {
                                u32_maximum
                            }
                        }
                        _ => u32_maximum,
                    }
                }
                ExprDef::Select { t, f, .. } => {
                    rec(module, *t, exprs, memo).max(rec(module, *f, exprs, memo))
                }
                ExprDef::DxPure {
                    func: function,
                    args: arguments,
                    ..
                } => {
                    let fname = module.funcs[*function as usize].name.as_str();
                    if fname == "dx.op.binary.i32"
                        && arguments.len() == 3
                        && let ExprDef::Const(operation_v) = exprs.defs[arguments[0].0 as usize]
                        && module.int_value(operation_v) == Some(40)
                    {
                        rec(module, arguments[1], exprs, memo).min(rec(
                            module,
                            arguments[2],
                            exprs,
                            memo,
                        ))
                    } else {
                        u32_maximum
                    }
                }
                _ => u32_maximum,
            };
            memo.insert(expression_id, resource);
            resource
        }
        let mut memo = HashMap::default();
        rec(self, expression_id, exprs, &mut memo)
    }

    fn dx_call(
        &mut self,
        block: usize,
        name: &str,
        attribute: Attr,
        result: Ty,
        opcode: u32,
        arguments: &[V],
    ) -> V {
        let i32t = self.int(32);
        let mut parameters = vec![i32t];
        parameters.extend(arguments.iter().map(|&argument| self.type_of(argument)));
        let fty = self.func_ty(result, parameters);
        self.ptr(fty);
        let full = if name.starts_with("dx.op.") {
            name.to_owned()
        } else {
            format!("dx.op.{name}")
        };
        let function_result = self.function(&full, fty, Some(attribute), false);
        let mut everything = Vec::with_capacity(arguments.len() + 1);
        everything.push(self.i32(opcode));
        everything.extend_from_slice(arguments);
        self.call(block, function_result, everything)
    }

    fn decode_const_i32_fields(&self, v: V, length: usize) -> Option<Vec<i32>> {
        let V::Const(cid) = v else { return None };
        let Const::Aggregate(fields) = &self.consts[cid as usize].1 else {
            return None;
        };
        if fields.len() != length {
            return None;
        }
        let mut output = Vec::with_capacity(length);
        for &fid in fields {
            match self.consts[fid as usize].1 {
                Const::Int(int) => output.push(int as i32),
                _ => return None,
            }
        }
        Some(output)
    }

    fn is_scalar_val_ty(&self, ty: Ty) -> bool {
        matches!(
            self.types[ty.0 as usize],
            TypeDef::Int(_) | TypeDef::Float | TypeDef::Half | TypeDef::Double
        )
    }

    pub(crate) fn preload_loop_uniform_lds(
        &mut self,
        threads: [u32; 3],
        lds_slot_global: &mut Option<V>,
        lds_dwords: &mut u32,
    ) -> bool {
        let cta_threads = threads[0]
            .saturating_mul(threads[1])
            .saturating_mul(threads[2]);
        if cta_threads <= PRELOAD_WARP_LANES {
            return false;
        }
        if matches!(*lds_slot_global, Some(v) if !matches!(v, V::Global(_))) {
            return false;
        }
        let existing_dwords = match self.resolve_lds_state() {
            LdsState::Valid { global, dwords } => {
                *lds_slot_global = Some(global);
                dwords.max(*lds_dwords)
            }
            LdsState::Absent => {
                if lds_slot_global.take().is_some() {
                    *lds_dwords = 0;
                }
                0
            }
            LdsState::Unsupported => return false,
        };
        let maximum_lds_bytes =
            Self::sm120_lds_byte_ceiling(cta_threads, existing_dwords).min(D3D12_MAX_LDS_BYTES);
        let guard_dwords = if existing_dwords > 0 {
            PRELOAD_GUARD_DWORDS
        } else {
            0
        };
        let preload_base_dwords = existing_dwords.saturating_add(guard_dwords);
        let preload_base_bytes = preload_base_dwords.saturating_mul(4);
        if maximum_lds_bytes <= preload_base_bytes {
            return false;
        }
        let budget_dwords = (maximum_lds_bytes - preload_base_bytes) / 4;
        if budget_dwords < MIN_UNIQUE_PRELOAD_DWORDS {
            return false;
        }

        let (rpo, predicates, idom) = self.analyze();
        if rpo.is_empty() || !predicates[0].is_empty() || self.blocks[0].term.is_none() {
            return false;
        }
        let Some(entry_pdom) = self.blocks_postdominating_entry(&rpo, &predicates) else {
            return false;
        };
        let dominates = |number: usize, mut this_number: usize| -> bool {
            loop {
                if number == this_number {
                    return true;
                }
                if this_number == 0 || idom[this_number] == usize::MAX {
                    return false;
                }
                this_number = idom[this_number];
            }
        };

        let n_blocks = self.blocks.len();
        let mut in_loop = vec![false; n_blocks];
        let mut loop_depth = vec![0u32; n_blocks];
        for &item in &rpo {
            let back: Vec<usize> = predicates[item]
                .iter()
                .copied()
                .filter(|&predicate| dominates(item, predicate))
                .collect();
            if back.is_empty() {
                continue;
            }
            let mut content = vec![false; n_blocks];
            content[item] = true;
            let mut stack = back;
            while let Some(u) = stack.pop() {
                if idom[u] == usize::MAX || content[u] {
                    continue;
                }
                content[u] = true;
                for &this_item in &predicates[u] {
                    if !content[this_item] {
                        stack.push(this_item);
                    }
                }
            }
            for this_index in 0..n_blocks {
                if content[this_index] {
                    in_loop[this_index] = true;
                    loop_depth[this_index] = loop_depth[this_index].saturating_add(1);
                }
            }
        }
        if !in_loop.iter().any(|&this_in_loop| this_in_loop) {
            return false;
        }

        let n_instructions = self.insts.len();
        let mut instruction_block: Vec<Option<usize>> = vec![None; n_instructions];
        for &item in &rpo {
            for &this_item in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                instruction_block[this_item as usize] = Some(item);
            }
        }
        let mut non_extract_use = vec![false; n_instructions];
        let mut extract_users: Vec<Vec<(usize, u32, u8)>> = vec![Vec::new(); n_instructions];
        for &item in &rpo {
            let block = &self.blocks[item];
            for &this_item in &block.phis {
                for_each_operand(&self.insts[this_item as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        non_extract_use[instruction as usize] = true;
                    }
                });
            }
            for &this_item in &block.body {
                match &self.insts[this_item as usize].op {
                    Op::Extract(V::Inst(src), comp) if *comp < 4 => {
                        extract_users[*src as usize].push((item, this_item, *comp as u8));
                    }
                    operation => for_each_operand(operation, |v| {
                        if let V::Inst(instruction) = v {
                            non_extract_use[instruction as usize] = true;
                        }
                    }),
                }
            }
            if let Some(Term::CondBr(V::Inst(k), ..)) = block.term {
                non_extract_use[k as usize] = true;
            }
        }

        let any_buffer_stores = self.has_any_buffer_stores();

        let mut exprs = ExprTable::new();
        let mut instruction_expression: Vec<Option<ExprId>> = vec![None; n_instructions];
        let mut instruction_cand: Vec<Option<u32>> = vec![None; n_instructions];
        let mut cands: Vec<LoadCandidate> = Vec::new();
        let mut cand_ids: HashMap<(SourceKey, ExprId), u32> = HashMap::default();
        let mut pdom_cbuf: HashSet<ExprId> = HashSet::default();
        let mut pdom_sources: HashSet<SourceKey> = HashSet::default();

        let value_expression = |v: V,
                                exprs: &mut ExprTable,
                                instruction_expression: &[Option<ExprId>]|
         -> Option<ExprId> {
            match v {
                V::Const(_) => Some(exprs.intern(ExprDef::Const(v), 0, Some(v))),
                V::Inst(instruction) => instruction_expression[instruction as usize],
                _ => None,
            }
        };

        for _pass in 0..4 {
            let mut modified = false;
            for &item in &rpo {
                for idx in 0..self.blocks[item].body.len() {
                    let i = self.blocks[item].body[idx];
                    let iu = i as usize;
                    if instruction_expression[iu].is_some() || instruction_cand[iu].is_some() {
                        continue;
                    }
                    let ty = self.insts[iu].ty;
                    let entry_v: Option<V> = None;

                    match &self.insts[iu].op {
                        Op::Bin(op, first, b_operation, _) => {
                            if !self.is_scalar_val_ty(ty) {
                                continue;
                            }
                            if matches!(op, Bin::UDiv | Bin::SDiv | Bin::URem)
                                && !self.int_value(*b_operation).is_some_and(|value| value != 0)
                            {
                                continue;
                            }
                            let (Some(ea), Some(eb)) = (
                                value_expression(*first, &mut exprs, &instruction_expression),
                                value_expression(*b_operation, &mut exprs, &instruction_expression),
                            ) else {
                                continue;
                            };
                            let (lhs, rhs) = if matches!(
                                op,
                                Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor
                            ) && matches!(
                                self.types[ty.0 as usize],
                                TypeDef::Int(_)
                            ) && eb < ea
                            {
                                (eb, ea)
                            } else {
                                (ea, eb)
                            };
                            let current_state = exprs.stage(lhs).max(exprs.stage(rhs));
                            let identifier = exprs.intern(
                                ExprDef::Bin {
                                    ty,
                                    op: *op as u8,
                                    a: lhs,
                                    b: rhs,
                                },
                                current_state,
                                entry_v,
                            );
                            instruction_expression[iu] = Some(identifier);
                            modified = true;
                        }
                        Op::Cast(operation, first) => {
                            if !self.is_scalar_val_ty(ty)
                                || !self.is_scalar_val_ty(self.type_of(*first))
                            {
                                continue;
                            }
                            let Some(ea) =
                                value_expression(*first, &mut exprs, &instruction_expression)
                            else {
                                continue;
                            };
                            let current_state = exprs.stage(ea);
                            let identifier = exprs.intern(
                                ExprDef::Cast {
                                    ty,
                                    op: *operation as u8,
                                    v: ea,
                                },
                                current_state,
                                entry_v,
                            );
                            instruction_expression[iu] = Some(identifier);
                            modified = true;
                        }
                        Op::Cmp(p, first, b_operation) => {
                            if !self.is_scalar_val_ty(self.type_of(*first)) {
                                continue;
                            }
                            let (Some(ea), Some(eb)) = (
                                value_expression(*first, &mut exprs, &instruction_expression),
                                value_expression(*b_operation, &mut exprs, &instruction_expression),
                            ) else {
                                continue;
                            };
                            let current_state = exprs.stage(ea).max(exprs.stage(eb));
                            let identifier = exprs.intern(
                                ExprDef::Cmp {
                                    pred: *p,
                                    a: ea,
                                    b: eb,
                                },
                                current_state,
                                entry_v,
                            );
                            instruction_expression[iu] = Some(identifier);
                            modified = true;
                        }
                        Op::Select(c, t, f) => {
                            if !self.is_scalar_val_ty(ty) {
                                continue;
                            }
                            let (Some(ec), Some(et), Some(ef)) = (
                                value_expression(*c, &mut exprs, &instruction_expression),
                                value_expression(*t, &mut exprs, &instruction_expression),
                                value_expression(*f, &mut exprs, &instruction_expression),
                            ) else {
                                continue;
                            };
                            let current_state =
                                exprs.stage(ec).max(exprs.stage(et)).max(exprs.stage(ef));
                            let identifier = exprs.intern(
                                ExprDef::Select {
                                    ty,
                                    cond: ec,
                                    t: et,
                                    f: ef,
                                },
                                current_state,
                                entry_v,
                            );
                            instruction_expression[iu] = Some(identifier);
                            modified = true;
                        }
                        Op::Extract(agg, comp) => {
                            let comp_value = *comp;
                            let agg_value = *agg;
                            if let V::Inst(source_i) = agg_value {
                                if let Some(cid) = instruction_cand[source_i as usize] {
                                    let load_st = cands[cid as usize].stage;
                                    if load_st <= 2 && comp_value < 4 {
                                        let identifier = exprs.intern(
                                            ExprDef::PreloadDword {
                                                cand_id: cid,
                                                comp: comp_value as u8,
                                                ty,
                                            },
                                            load_st + 1,
                                            None,
                                        );
                                        instruction_expression[iu] = Some(identifier);
                                        modified = true;
                                        continue;
                                    }
                                }
                            }
                            if let Some(e_agg) =
                                value_expression(agg_value, &mut exprs, &instruction_expression)
                            {
                                let current_state = exprs.stage(e_agg);
                                let identifier = exprs.intern(
                                    ExprDef::Extract {
                                        ty,
                                        agg: e_agg,
                                        comp: comp_value,
                                    },
                                    current_state,
                                    entry_v,
                                );
                                instruction_expression[iu] = Some(identifier);
                                modified = true;
                            }
                        }
                        Op::Call(f, arguments) => {
                            let fname = self.funcs[*f as usize].name.clone();
                            let arguments_clone = arguments.clone();
                            let f_id = *f;
                            if fname == "dx.op.groupId.i32" && arguments_clone.len() == 2 {
                                if let Some(comp) = self.int_value(arguments_clone[1]) {
                                    let identifier =
                                        exprs.intern(ExprDef::GroupId(comp as u32), 0, entry_v);
                                    instruction_expression[iu] = Some(identifier);
                                    modified = true;
                                }
                            } else if (fname == "dx.op.cbufferLoadLegacy.i32"
                                || fname == "dx.op.cbufferLoadLegacy.f32")
                                && arguments_clone.len() == 3
                            {
                                if let Some((
                                    bind,
                                    bind_idx,
                                    props,
                                    register_index,
                                    current_state,
                                )) = self.classify_uniform_cbuf_load(
                                    &arguments_clone,
                                    &mut exprs,
                                    &instruction_expression,
                                ) {
                                    let definition = ExprDef::CBufLoad {
                                        bind,
                                        bind_index: bind_idx,
                                        props,
                                        reg_index: register_index,
                                        ret_ty: ty,
                                        is_f32: fname.ends_with(".f32"),
                                    };
                                    if entry_pdom[item] {
                                        let identifier =
                                            exprs.intern(definition, current_state, entry_v);
                                        pdom_cbuf.insert(identifier);
                                        instruction_expression[iu] = Some(identifier);
                                        modified = true;
                                    } else if let Some(&existing_id) = exprs.ids.get(&definition)
                                        && pdom_cbuf.contains(&existing_id)
                                    {
                                        instruction_expression[iu] = Some(existing_id);
                                        modified = true;
                                    }
                                }
                            } else if matches!(
                                fname.as_str(),
                                "dx.op.unary.i32"
                                    | "dx.op.unary.f32"
                                    | "dx.op.binary.i32"
                                    | "dx.op.binary.f32"
                                    | "dx.op.tertiary.i32"
                                    | "dx.op.tertiary.f32"
                                    | "dx.op.unaryBits.i32"
                            ) && !arguments_clone.is_empty()
                                && self.is_scalar_val_ty(ty)
                            {
                                let mut ear = Vec::with_capacity(arguments_clone.len());
                                let mut current_state = 0u8;
                                let mut succeeded = true;
                                for &av in &arguments_clone {
                                    if let Some(ev) =
                                        value_expression(av, &mut exprs, &instruction_expression)
                                    {
                                        current_state = current_state.max(exprs.stage(ev));
                                        ear.push(ev);
                                    } else {
                                        succeeded = false;
                                        break;
                                    }
                                }
                                if succeeded {
                                    let identifier = exprs.intern(
                                        ExprDef::DxPure {
                                            func: f_id,
                                            ret_ty: ty,
                                            args: ear,
                                        },
                                        current_state,
                                        entry_v,
                                    );
                                    instruction_expression[iu] = Some(identifier);
                                    modified = true;
                                }
                            } else if (fname == "dx.op.rawBufferLoad.f32"
                                || fname == "dx.op.rawBufferLoad.i32")
                                && arguments_clone.len() == 6
                            {
                                if let Some((
                                    source,
                                    off_expression,
                                    current_state,
                                    alignment,
                                    orig_mask,
                                )) = self.classify_uniform_raw_load(
                                    &arguments_clone,
                                    any_buffer_stores,
                                    &mut exprs,
                                    &instruction_expression,
                                ) {
                                    if entry_pdom[item] {
                                        pdom_sources.insert(source.clone());
                                    }
                                    if current_state <= 2
                                        && !non_extract_use[iu]
                                        && !extract_users[iu].is_empty()
                                    {
                                        let pdom_mask =
                                            if entry_pdom[item] { orig_mask } else { 0 };
                                        let lookup_key = (source.clone(), off_expression);
                                        let cid = if let Some(&existing) = cand_ids.get(&lookup_key)
                                        {
                                            let this_cand = &mut cands[existing as usize];
                                            this_cand.insts.push(i);
                                            this_cand.min_align =
                                                this_cand.min_align.min(alignment);
                                            this_cand.max_orig_mask =
                                                this_cand.max_orig_mask.max(orig_mask);
                                            this_cand.pdom_orig_mask =
                                                this_cand.pdom_orig_mask.max(pdom_mask);
                                            existing
                                        } else {
                                            let identifier = cands.len() as u32;
                                            cands.push(LoadCandidate {
                                                source,
                                                offset: off_expression,
                                                stage: current_state,
                                                insts: vec![i],
                                                min_align: alignment,
                                                max_orig_mask: orig_mask,
                                                pdom_orig_mask: pdom_mask,
                                            });
                                            cand_ids.insert(lookup_key, identifier);
                                            identifier
                                        };
                                        instruction_cand[iu] = Some(cid);
                                        modified = true;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            if !modified {
                break;
            }
        }
        #[cfg(test)]
        super::uniform_analysis::oracle::lds_preload(
            self,
            &instruction_expression
                .iter()
                .zip(&instruction_cand)
                .map(|(e, c)| e.is_some() || c.is_some())
                .collect::<Vec<bool>>(),
        );

        if cands.is_empty() {
            return false;
        }

        let n_cands = cands.len();
        let mut loop_sites = vec![0usize; n_cands];
        let mut loop_weight = vec![0u64; n_cands];
        let mut needed_mask = vec![0u8; n_cands];
        for (cid, cand) in cands.iter().enumerate() {
            for &instruction_i in &cand.insts {
                let b_load = instruction_block[instruction_i as usize].unwrap_or(0);
                let mut used_in_loop = in_loop[b_load];
                for &(b_use, _, comp) in &extract_users[instruction_i as usize] {
                    needed_mask[cid] |= 1u8 << comp;
                    if in_loop[b_use] {
                        used_in_loop = true;
                    }
                }
                if used_in_loop {
                    loop_sites[cid] += 1;
                    let d = loop_depth[b_load].max(1).min(6);
                    loop_weight[cid] += 1u64 << d;
                }
            }
        }

        let collect_deps =
            |root_cid: usize, exprs: &ExprTable, cands: &[LoadCandidate]| -> Vec<(usize, u8)> {
                let mut request_cands: HashMap<usize, u8> = HashMap::default();
                let mut expression_stack: Vec<ExprId> = Vec::new();
                let push_cand_inputs = |load_candidate: &LoadCandidate, stack: &mut Vec<ExprId>| {
                    stack.push(load_candidate.offset);
                    match &load_candidate.source {
                        SourceKey::Binding { index, .. } => stack.push(*index),
                        SourceKey::Heap { slot, .. } => stack.push(*slot),
                    }
                };
                push_cand_inputs(&cands[root_cid], &mut expression_stack);
                let mut seen_expression = HashSet::default();
                while let Some(eid) = expression_stack.pop() {
                    if !seen_expression.insert(eid) {
                        continue;
                    }
                    match &exprs.defs[eid.0 as usize] {
                        ExprDef::Const(_) | ExprDef::GroupId(_) => {}
                        ExprDef::CBufLoad {
                            bind_index,
                            reg_index: register_index,
                            ..
                        } => {
                            expression_stack.push(*bind_index);
                            expression_stack.push(*register_index);
                        }
                        ExprDef::Bin {
                            a: left, b: right, ..
                        }
                        | ExprDef::Cmp {
                            a: left, b: right, ..
                        } => {
                            expression_stack.push(*left);
                            expression_stack.push(*right);
                        }
                        ExprDef::Cast { v, .. } | ExprDef::Extract { agg: v, .. } => {
                            expression_stack.push(*v);
                        }
                        ExprDef::Select {
                            cond: condition,
                            t,
                            f,
                            ..
                        } => {
                            expression_stack.push(*condition);
                            expression_stack.push(*t);
                            expression_stack.push(*f);
                        }
                        ExprDef::DxPure {
                            args: arguments, ..
                        } => {
                            expression_stack.extend(arguments.iter().copied());
                        }
                        ExprDef::PreloadDword { cand_id, comp, .. } => {
                            let dep = *cand_id as usize;
                            let previous = request_cands.entry(dep).or_insert(0);
                            let old = *previous;
                            *previous |= 1u8 << *comp;
                            if old == 0 {
                                push_cand_inputs(&cands[dep], &mut expression_stack);
                            }
                        }
                    }
                }
                request_cands.into_iter().collect()
            };

        let mut order: Vec<usize> = (0..n_cands)
            .filter(|&cid| loop_sites[cid] > 0 && needed_mask[cid] != 0)
            .collect();
        order.sort_by(|&first, &second| {
            loop_weight[second]
                .cmp(&loop_weight[first])
                .then_with(|| first.cmp(&second))
        });

        let mut selected = vec![false; n_cands];
        let mut sel_mask = needed_mask.clone();
        let dwords_for_mask = |number: u8| -> u32 {
            if number == 0 {
                0
            } else {
                8 - number.leading_zeros()
            }
        };
        let mut used_dwords = 0u32;
        let mut selected_loop_sites = 0usize;

        let mut effective_align: Vec<u32> =
            cands.iter().map(|this_cand| this_cand.min_align).collect();
        let cand_execution_safe =
            |identifier: usize, request_mask: u8, cands: &[LoadCandidate]| -> Option<u32> {
                let request_comps = dwords_for_mask(request_mask);
                if request_comps == 0 || request_comps > 4 {
                    return None;
                }
                let request_load_mask = ((1u32 << request_comps) - 1) as u8;
                let this_cand = &cands[identifier];
                if request_load_mask > this_cand.max_orig_mask {
                    return None;
                }
                if request_load_mask <= this_cand.pdom_orig_mask {
                    return Some(this_cand.min_align);
                }
                if !pdom_sources.contains(&this_cand.source) {
                    return None;
                }
                let proven_align = self.expr_byte_align(this_cand.offset, &exprs);
                if proven_align < 4 {
                    return None;
                }
                let safe_align = this_cand.min_align.min(proven_align).clamp(4, 16);
                match &this_cand.source {
                    SourceKey::Heap { props: (11, 0), .. } => Some(safe_align),
                    SourceKey::Binding {
                        bind,
                        props: (11, 0),
                        ..
                    } if bind[2] == ROOT_CBV_SPACE as i32
                        && bind[0] == SLOT_TABLES as i32
                        && bind[0] == bind[1] =>
                    {
                        Some(safe_align)
                    }
                    SourceKey::Binding {
                        bind,
                        props: (11, 0),
                        ..
                    } if bind[2] == ROOT_CBV_SPACE as i32
                        && (bind[0] == SLOT_SHIFTS as i32 || bind[0] == SLOT_STRIDES as i32)
                        && bind[0] == bind[1] =>
                    {
                        let maximum_off = self.expr_u32_max(this_cand.offset, &exprs);
                        let limit_bytes = u64::from(SLOT_STRIDES_COUNT) * 4;
                        if maximum_off.saturating_add(u64::from(request_comps) * 4) <= limit_bytes {
                            Some(safe_align)
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            };

        for cid in order {
            let deps = collect_deps(cid, &exprs, &cands);
            let mut trial_masks: Vec<(usize, u8)> = Vec::with_capacity(deps.len() + 1);
            trial_masks.push((cid, sel_mask[cid]));
            for &(dep_id, dep_m) in &deps {
                let merged = sel_mask[dep_id] | dep_m;
                trial_masks.push((dep_id, merged));
            }
            let mut trial_aligns: Vec<(usize, u32)> = Vec::with_capacity(trial_masks.len());
            let mut all_safe = true;
            for &(identifier, new_m) in &trial_masks {
                if let Some(sa) = cand_execution_safe(identifier, new_m, &cands) {
                    trial_aligns.push((identifier, sa));
                } else {
                    all_safe = false;
                    break;
                }
            }
            if !all_safe {
                continue;
            }
            let mut delta_dwords = 0u32;
            for &(identifier, new_m) in &trial_masks {
                let old_d = if selected[identifier] {
                    dwords_for_mask(sel_mask[identifier])
                } else {
                    0
                };
                let new_d = dwords_for_mask(new_m);
                if new_d > old_d {
                    delta_dwords += new_d - old_d;
                }
            }
            if used_dwords + delta_dwords <= budget_dwords {
                for ((identifier, new_m), (_, sa)) in trial_masks.into_iter().zip(trial_aligns) {
                    if !selected[identifier] {
                        selected[identifier] = true;
                        selected_loop_sites += loop_sites[identifier];
                    }
                    sel_mask[identifier] = new_m;
                    effective_align[identifier] = effective_align[identifier].min(sa);
                }
                used_dwords += delta_dwords;
            }
        }

        if selected_loop_sites < MIN_LOOP_UNIFORM_LOAD_SITES
            || used_dwords < MIN_UNIQUE_PRELOAD_DWORDS
        {
            return false;
        }

        let lane_width = PRELOAD_WARP_LANES as usize;
        struct Batch {
            group: SourceGroup,
            cands: Vec<usize>,
            num_comps: u32,
            min_align: u32,
            lds_base: u32,
        }
        let mut stage_batches: [Vec<Batch>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        let mut cand_lds_slot: Vec<[u32; 4]> = vec![[u32::MAX; 4]; n_cands];
        let mut next_lds_slot = preload_base_dwords;

        for current_state in 0..3u8 {
            let mut grouped: BTreeMap<usize, (SourceGroup, Vec<usize>)> = BTreeMap::new();
            let mut group_index: HashMap<SourceGroup, usize> = HashMap::default();
            for cid in 0..n_cands {
                if !selected[cid] || cands[cid].stage != current_state {
                    continue;
                }
                let n_comps = dwords_for_mask(sel_mask[cid]);
                if n_comps == 0 || n_comps > 4 {
                    continue;
                }
                let load_mask = ((1u32 << n_comps) - 1) as u8;
                debug_assert!(load_mask <= cands[cid].max_orig_mask);
                let grp = match &cands[cid].source {
                    SourceKey::Binding { bind, index, props } => SourceGroup::Binding {
                        bind: *bind,
                        index: *index,
                        props: *props,
                        load_mask,
                    },
                    SourceKey::Heap { props, .. } => SourceGroup::Heap {
                        props: *props,
                        load_mask,
                    },
                };
                let gidx = match group_index.get(&grp) {
                    Some(&idx) => idx,
                    None => {
                        let idx = grouped.len();
                        group_index.insert(grp.clone(), idx);
                        grouped.insert(idx, (grp, Vec::new()));
                        idx
                    }
                };
                grouped.get_mut(&gidx).unwrap().1.push(cid);
            }

            for (_, (grp, list)) in grouped {
                let load_mask = match &grp {
                    SourceGroup::Binding { load_mask, .. }
                    | SourceGroup::Heap { load_mask, .. } => *load_mask,
                };
                let number_comps = dwords_for_mask(load_mask);
                for chunk in list.chunks(lane_width) {
                    let b_length = chunk.len() as u32;
                    let base = next_lds_slot;
                    next_lds_slot += b_length * number_comps;
                    let mut minimum_align = 16u32;
                    for (lane_k, &cid) in chunk.iter().enumerate() {
                        minimum_align = minimum_align.min(effective_align[cid]);
                        for this_index in 0..number_comps {
                            cand_lds_slot[cid][this_index as usize] =
                                base + this_index * b_length + lane_k as u32;
                        }
                    }
                    stage_batches[current_state as usize].push(Batch {
                        group: grp.clone(),
                        cands: chunk.to_vec(),
                        num_comps: number_comps,
                        min_align: minimum_align,
                        lds_base: base,
                    });
                }
            }
        }

        let total_lds_dwords = next_lds_slot;
        debug_assert_eq!(total_lds_dwords - preload_base_dwords, used_dwords);
        debug_assert!(total_lds_dwords.saturating_mul(4) <= D3D12_MAX_LDS_BYTES);

        let i32t = self.int(32);
        let f32t = self.float();
        let void_ty = self.void();
        let new_arr_ty = self.array(total_lds_dwords, i32t);
        let lds_global = match *lds_slot_global {
            Some(V::Global(this_global)) => {
                let old_arr_ty = self.globals[this_global as usize].ty;
                let new_pointer_ty = self.ptr_in(new_arr_ty, 3);
                self.globals[this_global as usize].ty = new_arr_ty;
                self.globals[this_global as usize].ptr = new_pointer_ty;
                for instruction in &mut self.insts {
                    if let Op::Gep(type_id, pointer, _) = &mut instruction.op
                        && *pointer == V::Global(this_global)
                        && *type_id == old_arr_ty
                    {
                        *type_id = new_arr_ty;
                    }
                }
                V::Global(this_global)
            }
            Some(_) => unreachable!(),
            None => {
                let global_result = self.global("lds", new_arr_ty, 3);
                *lds_slot_global = Some(global_result);
                global_result
            }
        };
        *lds_dwords = total_lds_dwords;

        let zero = self.i32(0);
        let single = self.i32(1);
        let mut extract_rewrites: HashMap<u32, u32> = HashMap::default();
        for cid in 0..n_cands {
            if !selected[cid] {
                continue;
            }
            for &load_i in &cands[cid].insts {
                for &(_, ext_i, comp) in &extract_users[load_i as usize] {
                    let slot = cand_lds_slot[cid][comp as usize];
                    debug_assert_ne!(slot, u32::MAX);
                    extract_rewrites.insert(ext_i, slot);
                }
            }
        }

        let pointer_i32_lds = self.ptr_in(i32t, 3);
        for this_index in 0..n_blocks {
            if self.blocks[this_index]
                .body
                .iter()
                .all(|this_body| !extract_rewrites.contains_key(this_body))
            {
                continue;
            }
            let old_body = mem::take(&mut self.blocks[this_index].body);
            let mut new_body = Vec::with_capacity(old_body.len() + 8);
            for instruction_i in old_body {
                if let Some(&slot) = extract_rewrites.get(&instruction_i) {
                    let slot_v = self.i32(slot);
                    let gep_id = self.insts.len() as u32;
                    self.insts.push(Inst {
                        ty: pointer_i32_lds,
                        op: Op::Gep(new_arr_ty, lds_global, vec![zero, slot_v]),
                    });
                    new_body.push(gep_id);

                    let ext_ty = self.insts[instruction_i as usize].ty;
                    if ext_ty == f32t {
                        let ld_id = self.insts.len() as u32;
                        self.insts.push(Inst {
                            ty: i32t,
                            op: Op::Load(V::Inst(gep_id)),
                        });
                        new_body.push(ld_id);
                        self.insts[instruction_i as usize].op =
                            Op::Cast(Cast::Bitcast, V::Inst(ld_id));
                        new_body.push(instruction_i);
                    } else {
                        debug_assert_eq!(ext_ty, i32t);
                        self.insts[instruction_i as usize].op = Op::Load(V::Inst(gep_id));
                        new_body.push(instruction_i);
                    }
                } else {
                    new_body.push(instruction_i);
                }
            }
            self.blocks[this_index].body = new_body;
        }

        let orig_entry_body = mem::take(&mut self.blocks[0].body);
        let orig_entry_term = self.blocks[0].term.take().expect("entry term");
        let thread_id = self.dx_call(
            0,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            i32t,
            96,
            &[],
        );
        let mut thread_id_bits = [zero; 5];
        for this_index in 0..5u32 {
            let shifted = if this_index == 0 {
                thread_id
            } else {
                let sh = self.i32(this_index);
                self.bin(0, Bin::LShr, thread_id, sh)
            };
            let bit = self.bin(0, Bin::And, shifted, single);
            thread_id_bits[this_index as usize] = self.cmp(0, pred::NE, bit, zero);
        }

        let i8t = self.int(8);
        let i8p = self.ptr(i8t);
        let handle_ty = self.named_struct("dx.types.Handle", vec![i8p]);
        let props_ty = self.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let bind_ty = self.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let resource_result_i32 =
            self.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

        let mut current_block = 0usize;
        for current_state in 0..3usize {
            if stage_batches[current_state].is_empty() {
                continue;
            }
            let mut run_block = self.new_block();
            let sync_block = self.new_block();
            let w_const = self.i32(PRELOAD_WARP_LANES);
            let in_warp0 = self.cmp(current_block, pred::IULT, thread_id, w_const);
            self.terminate(current_block, Term::CondBr(in_warp0, run_block, sync_block));

            for batch in &stage_batches[current_state] {
                let mut memo: HashMap<ExprId, V> = HashMap::default();
                let b_length = batch.cands.len();
                let mut off_values = Vec::with_capacity(b_length);
                let mut slot_values = Vec::with_capacity(b_length);
                for &cid in &batch.cands {
                    let off_v = self.emit_preload_expr(
                        cands[cid].offset,
                        run_block,
                        lds_global,
                        &exprs,
                        &cand_lds_slot,
                        handle_ty,
                        props_ty,
                        bind_ty,
                        &mut memo,
                    );
                    off_values.push(off_v);
                    if let SourceKey::Heap { slot, .. } = &cands[cid].source {
                        let sl_v = self.emit_preload_expr(
                            *slot,
                            run_block,
                            lds_global,
                            &exprs,
                            &cand_lds_slot,
                            handle_ty,
                            props_ty,
                            bind_ty,
                            &mut memo,
                        );
                        slot_values.push(sl_v);
                    }
                }

                let lane_off = self.emit_lane_select_tree(run_block, &off_values, &thread_id_bits);
                let lane_slot = if !slot_values.is_empty() {
                    Some(self.emit_lane_select_tree(run_block, &slot_values, &thread_id_bits))
                } else {
                    None
                };

                let bind_index_value = if let SourceGroup::Binding { index, .. } = &batch.group {
                    Some(self.emit_preload_expr(
                        *index,
                        run_block,
                        lds_global,
                        &exprs,
                        &cand_lds_slot,
                        handle_ty,
                        props_ty,
                        bind_ty,
                        &mut memo,
                    ))
                } else {
                    None
                };

                let (io_block, after_block) = if b_length < lane_width {
                    let body_b = self.new_block();
                    let join_b = self.new_block();
                    let lim = self.i32(b_length as u32);
                    let active_lane = self.cmp(run_block, pred::IULT, thread_id, lim);
                    self.terminate(run_block, Term::CondBr(active_lane, body_b, join_b));
                    (body_b, Some(join_b))
                } else {
                    (run_block, None)
                };

                let (handle_v, load_mask) = match &batch.group {
                    SourceGroup::Binding {
                        bind,
                        index: _,
                        props,
                        load_mask,
                    } => {
                        let index_v = bind_index_value.expect("binding index");
                        let bind_fields = [
                            self.i32(bind[0] as u32),
                            self.i32(bind[1] as u32),
                            self.i32(bind[2] as u32),
                            self.i8(bind[3] as u8),
                        ];
                        let bind_agg = self.aggregate(bind_ty, &bind_fields);
                        let non_unif = self.bool(false);
                        let h0 = self.dx_call(
                            io_block,
                            "createHandleFromBinding",
                            Attr::ReadNone,
                            handle_ty,
                            217,
                            &[bind_agg, index_v, non_unif],
                        );
                        let prop_fields = [self.i32(props.0 as u32), self.i32(props.1 as u32)];
                        let prop_agg = self.aggregate(props_ty, &prop_fields);
                        let dx_call_result = self.dx_call(
                            io_block,
                            "annotateHandle",
                            Attr::ReadNone,
                            handle_ty,
                            216,
                            &[h0, prop_agg],
                        );
                        (dx_call_result, *load_mask)
                    }
                    SourceGroup::Heap { props, load_mask } => {
                        let sl_v = lane_slot.expect("heap slot");
                        let samp = self.bool(false);
                        let non_unif = self.bool(b_length > 1);
                        let h0 = self.dx_call(
                            io_block,
                            "createHandleFromHeap",
                            Attr::ReadNone,
                            handle_ty,
                            218,
                            &[sl_v, samp, non_unif],
                        );
                        let prop_fields = [self.i32(props.0 as u32), self.i32(props.1 as u32)];
                        let prop_agg = self.aggregate(props_ty, &prop_fields);
                        let dx_call_result = self.dx_call(
                            io_block,
                            "annotateHandle",
                            Attr::ReadNone,
                            handle_ty,
                            216,
                            &[h0, prop_agg],
                        );
                        (dx_call_result, *load_mask)
                    }
                };

                let undef_i32 = self.undef(i32t);
                let mask_v = self.i8(load_mask);
                let align_v = self.i32(batch.min_align);
                let resource = self.dx_call(
                    io_block,
                    "rawBufferLoad.i32",
                    Attr::ReadOnly,
                    resource_result_i32,
                    139,
                    &[handle_v, lane_off, undef_i32, mask_v, align_v],
                );
                for this_index in 0..batch.num_comps {
                    let iv = self.extract(io_block, resource, this_index);
                    let base_c = self.i32(batch.lds_base + this_index * b_length as u32);
                    let target_index = if b_length == 1 {
                        base_c
                    } else {
                        self.bin(io_block, Bin::Add, base_c, thread_id)
                    };
                    let pointer = self.element(io_block, lds_global, target_index);
                    self.store(io_block, pointer, iv);
                }

                if let Some(join_b) = after_block {
                    self.terminate(io_block, Term::Br(join_b));
                    run_block = join_b;
                }
            }

            self.terminate(run_block, Term::Br(sync_block));
            current_block = sync_block;

            let mode_tgsm_sync = self.i32(9);
            self.dx_call(
                current_block,
                "barrier",
                Attr::NoDuplicate,
                void_ty,
                80,
                &[mode_tgsm_sync],
            );
        }

        self.blocks[current_block].body.extend(orig_entry_body);
        self.terminate(current_block, orig_entry_term);
        if current_block != 0 {
            for &succ_b in successors(Some(orig_entry_term)).iter() {
                for pi in 0..self.blocks[succ_b].phis.len() {
                    let p = self.blocks[succ_b].phis[pi];
                    if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                        for &mut (_, ref mut origin) in incoming.iter_mut() {
                            if *origin == 0 {
                                *origin = current_block;
                            }
                        }
                    }
                }
            }
        }

        self.drop_dead();
        true
    }

    fn emit_lane_select_tree(&mut self, block: usize, values: &[V], thread_id_bits: &[V; 5]) -> V {
        debug_assert!(!values.is_empty() && values.len() <= 32);
        if values.len() == 1 || values.iter().all(|&value| value == values[0]) {
            return values[0];
        }
        let pow2 = values.len().next_power_of_two();
        let mut layer: Vec<V> = Vec::with_capacity(pow2);
        layer.extend_from_slice(values);
        layer.resize(pow2, values[0]);
        let mut bit = 0usize;
        while layer.len() > 1 {
            let condition = thread_id_bits[bit];
            let mut following = Vec::with_capacity(layer.len() / 2);
            for pair in layer.chunks_exact(2) {
                if pair[0] == pair[1] {
                    following.push(pair[0]);
                } else {
                    following.push(self.select(block, condition, pair[1], pair[0]));
                }
            }
            layer = following;
            bit += 1;
        }
        layer[0]
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_preload_expr(
        &mut self,
        expression_id: ExprId,
        block: usize,
        lds_global: V,
        exprs: &ExprTable,
        cand_lds_slot: &[[u32; 4]],
        handle_ty: Ty,
        props_ty: Ty,
        bind_ty: Ty,
        memo: &mut HashMap<ExprId, V>,
    ) -> V {
        if let Some(entry_value) = exprs.entry_vals[expression_id.0 as usize] {
            return entry_value;
        }
        if let Some(&v) = memo.get(&expression_id) {
            return v;
        }
        let v = match &exprs.defs[expression_id.0 as usize] {
            ExprDef::Const(v) => *v,
            ExprDef::GroupId(comp) => {
                let i32t = self.int(32);
                let i32_result = self.i32(*comp);
                self.dx_call(
                    block,
                    "groupId.i32",
                    Attr::ReadNone,
                    i32t,
                    94,
                    &[i32_result],
                )
            }
            ExprDef::CBufLoad {
                bind,
                bind_index,
                props,
                reg_index: register_index,
                ret_ty: result_ty,
                is_f32,
            } => {
                let index_v = self.emit_preload_expr(
                    *bind_index,
                    block,
                    lds_global,
                    exprs,
                    cand_lds_slot,
                    handle_ty,
                    props_ty,
                    bind_ty,
                    memo,
                );
                let register_v = self.emit_preload_expr(
                    *register_index,
                    block,
                    lds_global,
                    exprs,
                    cand_lds_slot,
                    handle_ty,
                    props_ty,
                    bind_ty,
                    memo,
                );
                let bind_fields = [
                    self.i32(bind[0] as u32),
                    self.i32(bind[1] as u32),
                    self.i32(bind[2] as u32),
                    self.i8(bind[3] as u8),
                ];
                let bind_agg = self.aggregate(bind_ty, &bind_fields);
                let non_unif = self.bool(false);
                let h0 = self.dx_call(
                    block,
                    "createHandleFromBinding",
                    Attr::ReadNone,
                    handle_ty,
                    217,
                    &[bind_agg, index_v, non_unif],
                );
                let prop_fields = [self.i32(props.0 as u32), self.i32(props.1 as u32)];
                let prop_agg = self.aggregate(props_ty, &prop_fields);
                let dx_call_result = self.dx_call(
                    block,
                    "annotateHandle",
                    Attr::ReadNone,
                    handle_ty,
                    216,
                    &[h0, prop_agg],
                );
                let operation_name = if *is_f32 {
                    "cbufferLoadLegacy.f32"
                } else {
                    "cbufferLoadLegacy.i32"
                };
                self.dx_call(
                    block,
                    operation_name,
                    Attr::ReadOnly,
                    *result_ty,
                    59,
                    &[dx_call_result, register_v],
                )
            }
            ExprDef::Bin {
                op: operation,
                a: left,
                b: right,
                ..
            } => {
                let va = self.emit_preload_expr(
                    *left,
                    block,
                    lds_global,
                    exprs,
                    cand_lds_slot,
                    handle_ty,
                    props_ty,
                    bind_ty,
                    memo,
                );
                let vb = self.emit_preload_expr(
                    *right,
                    block,
                    lds_global,
                    exprs,
                    cand_lds_slot,
                    handle_ty,
                    props_ty,
                    bind_ty,
                    memo,
                );
                let bin_operation = match *operation {
                    0 => Bin::Add,
                    1 => Bin::Sub,
                    2 => Bin::Mul,
                    3 => Bin::UDiv,
                    4 => Bin::SDiv,
                    5 => Bin::URem,
                    7 => Bin::Shl,
                    8 => Bin::LShr,
                    9 => Bin::AShr,
                    10 => Bin::And,
                    11 => Bin::Or,
                    12 => Bin::Xor,
                    _ => unreachable!(),
                };
                self.bin(block, bin_operation, va, vb)
            }
            ExprDef::Cast {
                ty: type_id,
                op: operation,
                v,
            } => {
                let vv = self.emit_preload_expr(
                    *v,
                    block,
                    lds_global,
                    exprs,
                    cand_lds_slot,
                    handle_ty,
                    props_ty,
                    bind_ty,
                    memo,
                );
                let cast_operation = match *operation {
                    0 => Cast::Trunc,
                    1 => Cast::ZExt,
                    2 => Cast::SExt,
                    3 => Cast::FpToUi,
                    4 => Cast::FpToSi,
                    5 => Cast::UiToFp,
                    6 => Cast::SiToFp,
                    7 => Cast::FpTrunc,
                    8 => Cast::FpExt,
                    11 => Cast::Bitcast,
                    _ => unreachable!(),
                };
                self.cast(block, cast_operation, vv, *type_id)
            }
            ExprDef::Cmp {
                pred: predicate,
                a: left,
                b: right,
            } => {
                let va = self.emit_preload_expr(
                    *left,
                    block,
                    lds_global,
                    exprs,
                    cand_lds_slot,
                    handle_ty,
                    props_ty,
                    bind_ty,
                    memo,
                );
                let vb = self.emit_preload_expr(
                    *right,
                    block,
                    lds_global,
                    exprs,
                    cand_lds_slot,
                    handle_ty,
                    props_ty,
                    bind_ty,
                    memo,
                );
                self.cmp(block, *predicate, va, vb)
            }
            ExprDef::Select {
                cond: condition,
                t,
                f,
                ..
            } => {
                let vc = self.emit_preload_expr(
                    *condition,
                    block,
                    lds_global,
                    exprs,
                    cand_lds_slot,
                    handle_ty,
                    props_ty,
                    bind_ty,
                    memo,
                );
                let vt = self.emit_preload_expr(
                    *t,
                    block,
                    lds_global,
                    exprs,
                    cand_lds_slot,
                    handle_ty,
                    props_ty,
                    bind_ty,
                    memo,
                );
                let vf = self.emit_preload_expr(
                    *f,
                    block,
                    lds_global,
                    exprs,
                    cand_lds_slot,
                    handle_ty,
                    props_ty,
                    bind_ty,
                    memo,
                );
                self.select(block, vc, vt, vf)
            }
            ExprDef::Extract { agg, comp, .. } => {
                let va = self.emit_preload_expr(
                    *agg,
                    block,
                    lds_global,
                    exprs,
                    cand_lds_slot,
                    handle_ty,
                    props_ty,
                    bind_ty,
                    memo,
                );
                self.extract(block, va, *comp)
            }
            ExprDef::DxPure {
                func: function,
                ret_ty: _,
                args: arguments,
            } => {
                let mut vargs = Vec::with_capacity(arguments.len());
                for &argument in arguments {
                    vargs.push(self.emit_preload_expr(
                        argument,
                        block,
                        lds_global,
                        exprs,
                        cand_lds_slot,
                        handle_ty,
                        props_ty,
                        bind_ty,
                        memo,
                    ));
                }
                let fty = self.funcs[*function as usize].ty;
                self.ptr(fty);
                self.call(block, V::Func(*function), vargs)
            }
            ExprDef::PreloadDword {
                cand_id,
                comp,
                ty: type_id,
            } => {
                let slot = cand_lds_slot[*cand_id as usize][*comp as usize];
                debug_assert_ne!(slot, u32::MAX);
                let i32t = self.int(32);
                let index = self.i32(slot);
                let pointer = self.element(block, lds_global, index);
                let ld = self.load(block, pointer);
                let unif = self.dx_call(
                    block,
                    "waveReadLaneFirst.i32",
                    Attr::NoUnwind,
                    i32t,
                    118,
                    &[ld],
                );
                if *type_id == self.float() {
                    self.cast(block, Cast::Bitcast, unif, *type_id)
                } else {
                    unif
                }
            }
        };
        memo.insert(expression_id, v);
        v
    }

    fn classify_uniform_cbuf_load(
        &self,
        arguments: &[V],
        exprs: &mut ExprTable,
        instruction_expression: &[Option<ExprId>],
    ) -> Option<([i32; 4], ExprId, (i32, i32), ExprId, u8)> {
        let register_expression = match arguments[2] {
            V::Const(_) => exprs.intern(ExprDef::Const(arguments[2]), 0, Some(arguments[2])),
            V::Inst(instruction) => instruction_expression[instruction as usize]?,
            _ => return None,
        };
        let V::Inst(ann_i) = arguments[1] else {
            return None;
        };
        let Op::Call(ann_f, ann_arguments) = &self.insts[ann_i as usize].op else {
            return None;
        };
        if self.funcs[*ann_f as usize].name != "dx.op.annotateHandle" || ann_arguments.len() != 3 {
            return None;
        }
        let props_vec = self.decode_const_i32_fields(ann_arguments[2], 2)?;
        let props = (props_vec[0], props_vec[1]);
        let V::Inst(mk_i) = ann_arguments[1] else {
            return None;
        };
        let Op::Call(mk_f, mk_arguments) = &self.insts[mk_i as usize].op else {
            return None;
        };
        if self.funcs[*mk_f as usize].name != "dx.op.createHandleFromBinding"
            || mk_arguments.len() != 4
        {
            return None;
        }
        if self.int_value(mk_arguments[3]) != Some(0) {
            return None;
        }
        let bvec = self.decode_const_i32_fields(mk_arguments[1], 4)?;
        if bvec[3] != 2 {
            return None;
        }
        let index_expression = match mk_arguments[2] {
            V::Const(_) => exprs.intern(ExprDef::Const(mk_arguments[2]), 0, Some(mk_arguments[2])),
            V::Inst(instruction) => instruction_expression[instruction as usize]?,
            _ => return None,
        };
        let current_state = exprs
            .stage(index_expression)
            .max(exprs.stage(register_expression));
        Some((
            [bvec[0], bvec[1], bvec[2], bvec[3]],
            index_expression,
            props,
            register_expression,
            current_state,
        ))
    }

    fn classify_uniform_raw_load(
        &self,
        arguments: &[V],
        any_buffer_stores: bool,
        exprs: &mut ExprTable,
        instruction_expression: &[Option<ExprId>],
    ) -> Option<(SourceKey, ExprId, u8, u32, u8)> {
        if arguments.len() != 6 {
            return None;
        }
        let off_expression = match arguments[2] {
            V::Const(_) => exprs.intern(ExprDef::Const(arguments[2]), 0, Some(arguments[2])),
            V::Inst(instruction) => instruction_expression[instruction as usize]?,
            _ => return None,
        };
        let orig_mask = self.int_value(arguments[4])? as u8;
        if !matches!(orig_mask, 1 | 3 | 7 | 15) {
            return None;
        }
        let alignment = (self.int_value(arguments[5])? as u32).clamp(4, 16);

        let V::Inst(ann_i) = arguments[1] else {
            return None;
        };
        let Op::Call(ann_f, ann_arguments) = &self.insts[ann_i as usize].op else {
            return None;
        };
        if self.funcs[*ann_f as usize].name != "dx.op.annotateHandle" || ann_arguments.len() != 3 {
            return None;
        }
        let props_vec = self.decode_const_i32_fields(ann_arguments[2], 2)?;
        let props = (props_vec[0], props_vec[1]);
        if props != (11, 0) {
            return None;
        }

        let V::Inst(mk_i) = ann_arguments[1] else {
            return None;
        };
        let Op::Call(mk_f, mk_arguments) = &self.insts[mk_i as usize].op else {
            return None;
        };
        let mk_name = self.funcs[*mk_f as usize].name.as_str();
        if mk_name == "dx.op.createHandleFromBinding" && mk_arguments.len() == 4 {
            if self.int_value(mk_arguments[3]) != Some(0) {
                return None;
            }
            let bvec = self.decode_const_i32_fields(mk_arguments[1], 4)?;
            if bvec[3] != 0 {
                return None;
            }
            let is_host_table = bvec[2] == ROOT_CBV_SPACE as i32
                && [SLOT_TABLES as i32, SLOT_SHIFTS as i32, SLOT_STRIDES as i32].contains(&bvec[0])
                && bvec[0] == bvec[1];
            if any_buffer_stores && !is_host_table {
                return None;
            }
            let index_expression = match mk_arguments[2] {
                V::Const(_) => {
                    exprs.intern(ExprDef::Const(mk_arguments[2]), 0, Some(mk_arguments[2]))
                }
                V::Inst(instruction) => instruction_expression[instruction as usize]?,
                _ => return None,
            };
            let current_state = exprs
                .stage(index_expression)
                .max(exprs.stage(off_expression));
            Some((
                SourceKey::Binding {
                    bind: [bvec[0], bvec[1], bvec[2], bvec[3]],
                    index: index_expression,
                    props,
                },
                off_expression,
                current_state,
                alignment,
                orig_mask,
            ))
        } else if mk_name == "dx.op.createHandleFromHeap" && mk_arguments.len() == 4 {
            if any_buffer_stores {
                return None;
            }
            if self.int_value(mk_arguments[2]) != Some(0)
                || self.int_value(mk_arguments[3]) != Some(0)
            {
                return None;
            }
            let slot_expression = match mk_arguments[1] {
                V::Const(_) => {
                    exprs.intern(ExprDef::Const(mk_arguments[1]), 0, Some(mk_arguments[1]))
                }
                V::Inst(instruction) => instruction_expression[instruction as usize]?,
                _ => return None,
            };
            let current_state = exprs
                .stage(slot_expression)
                .max(exprs.stage(off_expression));
            Some((
                SourceKey::Heap {
                    slot: slot_expression,
                    props,
                },
                off_expression,
                current_state,
                alignment,
                orig_mask,
            ))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::shader::{SLOT_SHIFTS, SLOT_TABLES, Shader, flags};
    use std::fs;
    use std::path::Path;

    fn independent_cc120_resident_ctas(cta_threads: u32, user_smem_bytes: u32) -> u32 {
        assert!((1..=1024).contains(&cta_threads));
        if user_smem_bytes > 99 * 1024 {
            return 0;
        }
        let warps_per_cta = (cta_threads + 31) / 32;
        let by_warps = 48 / warps_per_cta;
        let by_threads = 1536 / cta_threads;
        let by_blocks = 32;
        let hw_cap = by_warps.min(by_threads).min(by_blocks);

        let aligned_user = if user_smem_bytes == 0 {
            0
        } else {
            ((user_smem_bytes + 127) / 128) * 128
        };
        let per_block = aligned_user + 1024;
        let carveouts_bytes: [u32; 6] = [0, 8 * 1024, 16 * 1024, 32 * 1024, 64 * 1024, 100 * 1024];
        let mut best = 0;
        for carveouts_byte in carveouts_bytes {
            best = best.max((carveouts_byte / per_block).min(hw_cap));
        }
        best
    }

    #[test]
    fn sm120_occupancy_ceiling_never_regresses_ctas_under_100kb_carveout() {
        assert_eq!(Module::sm120_lds_byte_ceiling(32, 0), 2176);
        assert_eq!(independent_cc120_resident_ctas(32, 2176), 32);
        assert!(independent_cc120_resident_ctas(32, 2176 + 128) < 32);

        assert_eq!(Module::sm120_lds_byte_ceiling(64, 130), 3200);
        assert_eq!(Module::sm120_lds_byte_ceiling(64, 386), 3200);
        assert_eq!(independent_cc120_resident_ctas(64, 3200), 24);
        assert!(independent_cc120_resident_ctas(64, 3200 + 128) < 24);

        for cta_threads in [32, 64, 96, 128, 160, 192, 256, 384, 512, 768, 1024] {
            for existing_dwords in (0..=4096).step_by(32) {
                let ceil = Module::sm120_lds_byte_ceiling(cta_threads, existing_dwords);
                let existing_bytes = existing_dwords * 4;
                if ceil > existing_bytes {
                    let before_ctas = independent_cc120_resident_ctas(cta_threads, existing_bytes);
                    let after_ctas = independent_cc120_resident_ctas(cta_threads, ceil);
                    assert_eq!(
                        after_ctas, before_ctas,
                        "CTA occupancy regressed for threads={cta_threads}, existing_bytes={existing_bytes}, ceil={ceil}"
                    );
                    if ceil < 16_384 {
                        assert!(
                            independent_cc120_resident_ctas(cta_threads, ceil + 128) < before_ctas,
                            "ceiling {ceil} was not tight for threads={cta_threads}, existing_bytes={existing_bytes}"
                        );
                    }
                }
            }
        }
        assert_eq!(Module::sm120_lds_byte_ceiling(256, 4096), 0);
    }

    #[test]
    fn guarded_conditional_heap_and_root_loads_are_not_speculatively_hoisted() {
        {
            let mut shader = Shader::new(false);
            shader.threads = Some([64, 1, 1]);
            shader.wave_size = Some(32);
            shader.user_data = 4;

            let this_entry = shader.entry;
            let i32t = shader.t.i32;
            let f32t = shader.t.f32;
            let ud_h = shader.user_data_handle();
            let zero = shader.m.i32(0);
            let cbuf = shader.op(
                this_entry,
                "cbufferLoadLegacy.i32",
                Attr::ReadOnly,
                shader.t.cbuf_ret,
                59,
                &[ud_h, zero],
            );
            let unproven_slot = shader.m.extract(this_entry, cbuf, 0);
            let trip = shader.m.extract(this_entry, cbuf, 1);

            let loop_header = shader.m.new_block();
            let exit_block = shader.m.new_block();
            let has_work = shader.m.cmp(this_entry, pred::IUGT, trip, zero);
            shader
                .m
                .terminate(this_entry, Term::CondBr(has_work, loop_header, exit_block));

            let iv = shader.m.phi(loop_header, i32t);
            let accumulated = shader.m.phi(loop_header, i32t);
            let mut running_sum = accumulated;
            let heap_srv = shader.heap_handle(loop_header, unproven_slot, false, false, (11, 0));
            let iu = shader.m.undef(i32t);
            let m1 = shader.m.i8(1);
            let a4 = shader.m.i32(4);
            for index in 0..20u32 {
                let off_k = shader.m.i32(index * 4);
                let ld = shader.op(
                    loop_header,
                    "rawBufferLoad.f32",
                    Attr::ReadOnly,
                    shader.t.res_ret,
                    139,
                    &[heap_srv, off_k, iu, m1, a4],
                );
                let fv = shader.m.extract(loop_header, ld, 0);
                let value = shader.m.cast(loop_header, Cast::Bitcast, fv, i32t);
                running_sum = shader.m.bin(loop_header, Bin::Add, running_sum, value);
                let _ = f32t;
            }
            let single = shader.m.i32(1);
            let next_iv = shader.m.bin(loop_header, Bin::Add, iv, single);
            let cont = shader.m.cmp(loop_header, pred::IULT, next_iv, trip);
            shader
                .m
                .set_phi(iv, vec![(zero, this_entry), (next_iv, loop_header)]);
            shader.m.set_phi(
                accumulated,
                vec![(zero, this_entry), (running_sum, loop_header)],
            );
            shader
                .m
                .terminate(loop_header, Term::CondBr(cont, loop_header, exit_block));

            let out_phi = shader.m.phi(exit_block, i32t);
            shader.m.set_phi(
                out_phi,
                vec![(zero, this_entry), (running_sum, loop_header)],
            );
            let uav_texture =
                shader.heap_handle(exit_block, single, false, false, (2 | 0x1000, 1033));
            let fv_out = shader.m.cast(exit_block, Cast::Bitcast, out_phi, f32t);
            let m15 = shader.m.i8(15);
            shader.op(
                exit_block,
                "textureStore.f32",
                Attr::NoUnwind,
                shader.t.void,
                67,
                &[
                    uav_texture,
                    zero,
                    zero,
                    iu,
                    fv_out,
                    fv_out,
                    fv_out,
                    fv_out,
                    m15,
                ],
            );
            shader.m.terminate(exit_block, Term::Ret);

            let mut lds = None;
            let mut lds_dwords = 0;
            let modified = shader
                .m
                .preload_loop_uniform_lds([64, 1, 1], &mut lds, &mut lds_dwords);
            assert!(
                !modified && lds.is_none() && lds_dwords == 0,
                "guarded unproven heap descriptor loads must NOT be speculatively hoisted"
            );
        }

        {
            let mut shader = Shader::new(false);
            shader.threads = Some([64, 1, 1]);
            shader.wave_size = Some(32);
            shader.user_data = 4;

            let this_entry = shader.entry;
            let i32t = shader.t.i32;
            let f32t = shader.t.f32;
            let zero = shader.m.i32(0);
            let single = shader.m.i32(1);
            let iu = shader.m.undef(i32t);
            let m1 = shader.m.i8(1);
            let a4 = shader.m.i32(4);
            let root_srv = shader.root_srv_handle(0);
            let resource_result_i32 = shader
                .m
                .named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
            let header_ld = shader.op(
                this_entry,
                "rawBufferLoad.i32",
                Attr::ReadOnly,
                resource_result_i32,
                139,
                &[root_srv, zero, iu, m1, a4],
            );
            let trip = shader.m.extract(this_entry, header_ld, 0);

            let loop_header = shader.m.new_block();
            let exit_block = shader.m.new_block();
            let has_work = shader.m.cmp(this_entry, pred::IUGT, trip, zero);
            shader
                .m
                .terminate(this_entry, Term::CondBr(has_work, loop_header, exit_block));

            let iv = shader.m.phi(loop_header, i32t);
            let accumulated = shader.m.phi(loop_header, i32t);
            let mut running_sum = accumulated;
            for index in 1..=20u32 {
                let off_k = shader.m.i32(index * 4);
                let ld = shader.op(
                    loop_header,
                    "rawBufferLoad.f32",
                    Attr::ReadOnly,
                    shader.t.res_ret,
                    139,
                    &[root_srv, off_k, iu, m1, a4],
                );
                let fv = shader.m.extract(loop_header, ld, 0);
                let value = shader.m.cast(loop_header, Cast::Bitcast, fv, i32t);
                running_sum = shader.m.bin(loop_header, Bin::Add, running_sum, value);
            }
            let next_iv = shader.m.bin(loop_header, Bin::Add, iv, single);
            let cont = shader.m.cmp(loop_header, pred::IULT, next_iv, trip);
            shader
                .m
                .set_phi(iv, vec![(zero, this_entry), (next_iv, loop_header)]);
            shader.m.set_phi(
                accumulated,
                vec![(zero, this_entry), (running_sum, loop_header)],
            );
            shader
                .m
                .terminate(loop_header, Term::CondBr(cont, loop_header, exit_block));

            let out_phi = shader.m.phi(exit_block, i32t);
            shader.m.set_phi(
                out_phi,
                vec![(zero, this_entry), (running_sum, loop_header)],
            );
            let uav_texture =
                shader.heap_handle(exit_block, single, false, false, (2 | 0x1000, 1033));
            let fv_out = shader.m.cast(exit_block, Cast::Bitcast, out_phi, f32t);
            let m15 = shader.m.i8(15);
            shader.op(
                exit_block,
                "textureStore.f32",
                Attr::NoUnwind,
                shader.t.void,
                67,
                &[
                    uav_texture,
                    zero,
                    zero,
                    iu,
                    fv_out,
                    fv_out,
                    fv_out,
                    fv_out,
                    m15,
                ],
            );
            shader.m.terminate(exit_block, Term::Ret);

            let mut lds = None;
            let mut lds_dwords = 0;
            let modified = shader
                .m
                .preload_loop_uniform_lds([64, 1, 1], &mut lds, &mut lds_dwords);
            assert!(
                !modified && lds.is_none() && lds_dwords == 0,
                "guarded Root SRV offsets must NOT be speculatively hoisted"
            );
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum GateSource {
        Heap,
        SlotShifts,
        TitleRootSrv,
    }

    #[derive(Clone, Copy, Debug)]
    enum GateOffset {
        Const,
        MaskedDwords,
        UnboundedDwords,
        UnalignedMasked,
    }

    fn preload_gate_case(
        source: GateSource,
        entry_load: bool,
        guarded: bool,
        displacement: GateOffset,
    ) -> Option<u32> {
        let mut shader = Shader::new(false);
        shader.threads = Some([64, 1, 1]);
        shader.wave_size = Some(32);
        shader.user_data = 4;

        let this_entry = shader.entry;
        let i32t = shader.t.i32;
        let f32t = shader.t.f32;
        let ud_h = shader.user_data_handle();
        let zero = shader.m.i32(0);
        let single = shader.m.i32(1);
        let iu = shader.m.undef(i32t);
        let m1 = shader.m.i8(1);
        let a4 = shader.m.i32(4);
        let cbuf = shader.op(
            this_entry,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            shader.t.cbuf_ret,
            59,
            &[ud_h, zero],
        );
        let slot = shader.m.extract(this_entry, cbuf, 0);
        let trip = shader.m.extract(this_entry, cbuf, 1);
        let base = shader.m.extract(this_entry, cbuf, 2);

        let source_handle = |shader: &mut Shader, block: usize| match source {
            GateSource::Heap => shader.heap_handle(block, slot, false, false, (11, 0)),
            GateSource::SlotShifts => shader.root_srv_handle(SLOT_SHIFTS),
            GateSource::TitleRootSrv => shader.root_srv_handle(0),
        };
        let mut sum0 = zero;
        if entry_load {
            let source_handle_result = source_handle(&mut shader, this_entry);
            let ld = shader.op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                shader.t.res_ret,
                139,
                &[source_handle_result, zero, iu, m1, a4],
            );
            let fv = shader.m.extract(this_entry, ld, 0);
            sum0 = shader.m.cast(this_entry, Cast::Bitcast, fv, i32t);
        }

        let loop_header = shader.m.new_block();
        let exit_block = shader.m.new_block();
        if guarded {
            let has_work = shader.m.cmp(this_entry, pred::IUGT, trip, zero);
            shader
                .m
                .terminate(this_entry, Term::CondBr(has_work, loop_header, exit_block));
        } else {
            shader.m.terminate(this_entry, Term::Br(loop_header));
        }

        let iv = shader.m.phi(loop_header, i32t);
        let accumulated = shader.m.phi(loop_header, i32t);
        let mut running_sum = accumulated;
        let source_handle_result = source_handle(&mut shader, loop_header);
        let dword_base = match displacement {
            GateOffset::Const => zero,
            GateOffset::MaskedDwords | GateOffset::UnalignedMasked => {
                let bit_mask = shader.m.i32(0xffff);
                shader.m.bin(loop_header, Bin::And, base, bit_mask)
            }
            GateOffset::UnboundedDwords => base,
        };
        let byte_base = match displacement {
            GateOffset::UnalignedMasked => dword_base,
            _ => {
                let two = shader.m.i32(2);
                shader.m.bin(loop_header, Bin::Shl, dword_base, two)
            }
        };
        for index in 1..=20u32 {
            let off_k = shader.m.i32(index * 4);
            let off = shader.m.bin(loop_header, Bin::Add, byte_base, off_k);
            let ld = shader.op(
                loop_header,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                shader.t.res_ret,
                139,
                &[source_handle_result, off, iu, m1, a4],
            );
            let fv = shader.m.extract(loop_header, ld, 0);
            let value = shader.m.cast(loop_header, Cast::Bitcast, fv, i32t);
            running_sum = shader.m.bin(loop_header, Bin::Add, running_sum, value);
        }
        let next_iv = shader.m.bin(loop_header, Bin::Add, iv, single);
        let cont = shader.m.cmp(loop_header, pred::IULT, next_iv, trip);
        shader
            .m
            .set_phi(iv, vec![(zero, this_entry), (next_iv, loop_header)]);
        shader.m.set_phi(
            accumulated,
            vec![(sum0, this_entry), (running_sum, loop_header)],
        );
        shader
            .m
            .terminate(loop_header, Term::CondBr(cont, loop_header, exit_block));

        let out_phi = shader.m.phi(exit_block, i32t);
        if guarded {
            shader.m.set_phi(
                out_phi,
                vec![(sum0, this_entry), (running_sum, loop_header)],
            );
        } else {
            shader.m.set_phi(out_phi, vec![(running_sum, loop_header)]);
        }
        let uav_texture = shader.heap_handle(exit_block, single, false, false, (2 | 0x1000, 1033));
        let fv_out = shader.m.cast(exit_block, Cast::Bitcast, out_phi, f32t);
        let m15 = shader.m.i8(15);
        shader.op(
            exit_block,
            "textureStore.f32",
            Attr::NoUnwind,
            shader.t.void,
            67,
            &[
                uav_texture,
                zero,
                zero,
                iu,
                fv_out,
                fv_out,
                fv_out,
                fv_out,
                m15,
            ],
        );
        shader.m.terminate(exit_block, Term::Ret);

        let mut lds = None;
        let mut lds_dwords = 0;
        let modified = shader
            .m
            .preload_loop_uniform_lds([64, 1, 1], &mut lds, &mut lds_dwords);
        assert_eq!(modified, lds.is_some());
        modified.then_some(lds_dwords)
    }

    #[test]
    fn preload_gate_hoists_only_loads_that_run_or_are_bounds_safe() {
        use GateOffset::*;
        use GateSource::*;
        let cases = [
            (Heap, false, false, Const, Some(20)),
            (Heap, false, true, Const, None),
            (Heap, true, true, Const, Some(20)),
            (Heap, true, true, UnboundedDwords, Some(20)),
            (Heap, true, true, UnalignedMasked, None),
            (TitleRootSrv, false, false, Const, Some(20)),
            (TitleRootSrv, true, false, UnboundedDwords, Some(20)),
            (TitleRootSrv, true, true, Const, None),
            (TitleRootSrv, true, true, MaskedDwords, None),
            (SlotShifts, false, false, UnboundedDwords, Some(20)),
            (SlotShifts, false, true, MaskedDwords, None),
            (SlotShifts, true, true, Const, Some(20)),
            (SlotShifts, true, true, MaskedDwords, Some(20)),
            (SlotShifts, true, true, UnboundedDwords, None),
            (SlotShifts, true, true, UnalignedMasked, None),
        ];
        let wrong: Vec<String> = cases
            .into_iter()
            .filter_map(|(source, entry_load, guarded, displacement, expected)| {
                let actual = preload_gate_case(source, entry_load, guarded, displacement);
                (actual != expected).then(|| {
                    format!("{source:?} entry_load={entry_load} guarded={guarded} {displacement:?}: {actual:?} != {expected:?}")
                })
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn buffer_store_hazard_blocks_heap_srv_but_allows_host_tables() {
        let mut shader = Shader::new(false);
        shader.threads = Some([64, 1, 1]);
        shader.wave_size = Some(32);
        shader.user_data = 4;

        let this_entry = shader.entry;
        let i32t = shader.t.i32;
        let f32t = shader.t.f32;
        let ud_h = shader.user_data_handle();
        let zero = shader.m.i32(0);
        let cbuf = shader.op(
            this_entry,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            shader.t.cbuf_ret,
            59,
            &[ud_h, zero],
        );
        let base_ud = shader.m.extract(this_entry, cbuf, 0);
        let trip = shader.m.extract(this_entry, cbuf, 1);
        let t252_h = shader.root_srv_handle(SLOT_TABLES);
        let uav_h = shader.heap_handle(this_entry, zero, false, false, (11 | 0x1000, 0));

        let loop_header = shader.m.new_block();
        let exit_block = shader.m.new_block();
        shader.m.terminate(this_entry, Term::Br(loop_header));

        let iv = shader.m.phi(loop_header, i32t);
        let accumulated = shader.m.phi(loop_header, i32t);
        let mut running_sum = accumulated;
        let iu = shader.m.undef(i32t);
        let m1 = shader.m.i8(1);
        let a4 = shader.m.i32(4);

        for index in 0..16u32 {
            let off_k = shader.m.i32(index * 4);
            let t_off = shader.m.bin(loop_header, Bin::Add, base_ud, off_k);
            let r_tbl = shader.op(
                loop_header,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                shader.t.res_ret,
                139,
                &[t252_h, t_off, iu, m1, a4],
            );
            let tbl_f = shader.m.extract(loop_header, r_tbl, 0);
            let tbl_i = shader.m.cast(loop_header, Cast::Bitcast, tbl_f, i32t);
            running_sum = shader.m.bin(loop_header, Bin::Add, running_sum, tbl_i);

            let slot_k = shader.m.i32(100 + index);
            let heap_h = shader.heap_handle(loop_header, slot_k, false, false, (11, 0));
            let r_hp = shader.op(
                loop_header,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                shader.t.res_ret,
                139,
                &[heap_h, off_k, iu, m1, a4],
            );
            let hp_f = shader.m.extract(loop_header, r_hp, 0);
            let hp_i = shader.m.cast(loop_header, Cast::Bitcast, hp_f, i32t);
            running_sum = shader.m.bin(loop_header, Bin::Add, running_sum, hp_i);
        }

        let single = shader.m.i32(1);
        let next_iv = shader.m.bin(loop_header, Bin::Add, iv, single);
        shader
            .m
            .set_phi(iv, vec![(zero, this_entry), (next_iv, loop_header)]);
        shader.m.set_phi(
            accumulated,
            vec![(zero, this_entry), (running_sum, loop_header)],
        );
        let condition = shader.m.cmp(loop_header, pred::IULT, next_iv, trip);
        shader.m.terminate(
            loop_header,
            Term::CondBr(condition, loop_header, exit_block),
        );

        let sum_f = shader.m.cast(exit_block, Cast::Bitcast, running_sum, f32t);
        let u_f = shader.m.undef(f32t);
        shader.op(
            exit_block,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            shader.t.void,
            140,
            &[uav_h, zero, iu, sum_f, u_f, u_f, u_f, m1, a4],
        );
        shader.m.terminate(exit_block, Term::Ret);

        assert!(shader.m.stores_to_buffers(&shader.m.analyze().0));
        let mut lds_g = None;
        let mut lds_dw = 0u32;
        let modified = shader
            .m
            .preload_loop_uniform_lds([64, 1, 1], &mut lds_g, &mut lds_dw);
        assert!(modified, "host table t252 loads should still preload");
        assert_eq!(
            lds_dw, 16,
            "only the 16 t252 dwords may preload when buffer stores exist; 16 heap SRV dwords must stay in-loop"
        );
    }

    #[test]
    fn dynamic_division_in_loop_is_not_speculatively_hoisted() {
        let mut shader = Shader::new(false);
        shader.threads = Some([64, 1, 1]);
        shader.wave_size = Some(32);
        shader.user_data = 4;

        let this_entry = shader.entry;
        let i32t = shader.t.i32;
        let ud_h = shader.user_data_handle();
        let zero = shader.m.i32(0);
        let cbuf = shader.op(
            this_entry,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            shader.t.cbuf_ret,
            59,
            &[ud_h, zero],
        );
        let denom = shader.m.extract(this_entry, cbuf, 0);
        let trip = shader.m.extract(this_entry, cbuf, 1);
        let t252_h = shader.root_srv_handle(SLOT_TABLES);

        let loop_header = shader.m.new_block();
        let exit_block = shader.m.new_block();
        shader.m.terminate(this_entry, Term::Br(loop_header));
        let iv = shader.m.phi(loop_header, i32t);
        let accumulated = shader.m.phi(loop_header, i32t);
        let mut running_sum = accumulated;
        let iu = shader.m.undef(i32t);
        let m1 = shader.m.i8(1);
        let a4 = shader.m.i32(4);

        for index in 1..=20u32 {
            let number = shader.m.i32(index * 64);
            let bin_result = shader.m.bin(loop_header, Bin::UDiv, number, denom);
            let r_tbl = shader.op(
                loop_header,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                shader.t.res_ret,
                139,
                &[t252_h, bin_result, iu, m1, a4],
            );
            let extract_result = shader.m.extract(loop_header, r_tbl, 0);
            let cast_result = shader
                .m
                .cast(loop_header, Cast::Bitcast, extract_result, i32t);
            running_sum = shader
                .m
                .bin(loop_header, Bin::Add, running_sum, cast_result);
        }
        let single = shader.m.i32(1);
        let next_iv = shader.m.bin(loop_header, Bin::Add, iv, single);
        shader
            .m
            .set_phi(iv, vec![(zero, this_entry), (next_iv, loop_header)]);
        shader.m.set_phi(
            accumulated,
            vec![(zero, this_entry), (running_sum, loop_header)],
        );
        let condition = shader.m.cmp(loop_header, pred::IULT, next_iv, trip);
        shader.m.terminate(
            loop_header,
            Term::CondBr(condition, loop_header, exit_block),
        );
        shader.m.terminate(exit_block, Term::Ret);

        let mut lds_g = None;
        let mut lds_dw = 0u32;
        assert!(
            !shader
                .m
                .preload_loop_uniform_lds([64, 1, 1], &mut lds_g, &mut lds_dw),
            "dynamic UDiv must not be hoisted unconditionally to entry"
        );
    }

    fn load_vsh2_compute_ll_into_shader(ll_text: &str) -> Shader {
        let mut shader = Shader::new(false);
        shader.threads = Some([32, 1, 1]);
        shader.wave_size = Some(32);
        shader.user_data = 8;
        shader.sampler_registers = (0..8).collect();
        shader.cmp_samplers = 0x80;
        shader.flags = flags::TYPED_UAV_LOADS
            | flags::WAVE_OPS
            | flags::INT64
            | flags::RESOURCE_HEAP
            | flags::RAW_BUFFERS;
        let _ = shader.root_srv_handle(SLOT_TABLES);
        let _ = shader.root_srv_handle(SLOT_SHIFTS);

        let i1t = shader.t.i1;
        let i8t = shader.m.int(8);
        let i16t = shader.m.int(16);
        let i32t = shader.t.i32;
        let i64t = shader.m.int(64);
        let f16t = shader.m.half();
        let f32t = shader.t.f32;
        let void_ty = shader.t.void;
        let handle_ty = shader.t.handle;
        let props_ty = shader.t.props;
        let bind_ty = shader.t.bind;
        let cbuf_result = shader.t.cbuf_ret;
        let resource_result_f32 = shader.t.res_ret;
        let resource_result_i32 = shader
            .m
            .named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

        let mut globals_map: HashMap<String, V> = HashMap::default();
        for text_line in ll_text.lines() {
            let trimmed = text_line.trim();
            if trimmed.starts_with('@')
                && let Some((gname, remainder)) = trimmed.split_once(" = internal constant [")
                && let Some((_, elements_part)) = remainder.split_once("] [")
                && let Some((elements_text, _)) = elements_part.split_once(']')
            {
                let mut values = Vec::new();
                for item in elements_text.split(',') {
                    let number_s = item.trim().strip_prefix("i32 ").unwrap().trim();
                    let parse_result: i32 = number_s.parse().unwrap();
                    values.push(shader.m.i32(parse_result as u32));
                }
                let arr_ty = shader.m.array(values.len() as u32, i32t);
                let initial = shader.m.aggregate(arr_ty, &values);
                let constant_global_result = shader.m.constant_global(&gname[1..], initial);
                globals_map.insert(gname.to_owned(), constant_global_result);
            }
        }

        let mut function_attributes: HashMap<String, Attr> = HashMap::default();
        let mut attribute_groups: HashMap<String, Attr> = HashMap::default();
        for text_line in ll_text.lines() {
            let trim_result = text_line.trim();
            if let Some(remainder) = trim_result.strip_prefix("attributes #")
                && let Some((identifier, content)) = remainder.split_once('=')
            {
                let marker = format!("#{}", identifier.trim());
                let attribute = if content.contains("readnone") {
                    Attr::ReadNone
                } else if content.contains("readonly") {
                    Attr::ReadOnly
                } else if content.contains("noduplicate") {
                    Attr::NoDuplicate
                } else {
                    Attr::NoUnwind
                };
                attribute_groups.insert(marker, attribute);
            }
        }
        for text_line in ll_text.lines() {
            let trim_result = text_line.trim();
            if let Some(remainder) = trim_result.strip_prefix("declare ")
                && let Some(at_position) = remainder.find('@')
            {
                let after_at = &remainder[at_position + 1..];
                let fname = &after_at[..after_at.find('(').unwrap()];
                let attribute_tag = trim_result
                    .rsplit_once(' ')
                    .map(|this_item| this_item.1)
                    .unwrap_or("");
                let attribute = attribute_groups
                    .get(attribute_tag)
                    .copied()
                    .unwrap_or(Attr::NoUnwind);
                function_attributes.insert(fname.to_owned(), attribute);
            }
        }

        let parse_ty = |contents: &str, module: &mut Module| -> Ty {
            match contents.trim() {
                "void" => void_ty,
                "i1" => i1t,
                "i8" => i8t,
                "i16" => i16t,
                "i32" => i32t,
                "i64" => i64t,
                "half" => f16t,
                "float" => f32t,
                "%dx.types.Handle" => handle_ty,
                "%dx.types.ResourceProperties" => props_ty,
                "%dx.types.ResBind" => bind_ty,
                "%dx.types.CBufRet.i32" => cbuf_result,
                "%dx.types.ResRet.f32" => resource_result_f32,
                "%dx.types.ResRet.i32" => resource_result_i32,
                "i32*" => module.ptr(i32t),
                another => panic!("unhandled LL type: {another}"),
            }
        };

        let (_, after_main) = ll_text.split_once("define void @main() {\n").unwrap();
        let (body_text, _) = after_main.split_once("\n}").unwrap();

        let mut label_to_block: HashMap<usize, usize> = HashMap::default();
        label_to_block.insert(0, shader.entry);
        for raw_line in body_text.lines() {
            let text_line = raw_line.trim();
            if let Some(remainder) = text_line.strip_prefix("; <label>:") {
                let number_end = remainder
                    .find(|this_remainder: char| !this_remainder.is_ascii_digit())
                    .unwrap_or(remainder.len());
                let lbl: usize = remainder[..number_end].parse().unwrap();
                let block = shader.m.new_block();
                label_to_block.insert(lbl, block);
            }
        }

        let parse_value = |tok: &str,
                           type_id: Ty,
                           module: &mut Module,
                           values: &HashMap<usize, V>,
                           globals: &HashMap<String, V>|
         -> V {
            let tok = tok.trim();
            if let Some(remainder) = tok.strip_prefix('%') {
                let identifier: usize = remainder.parse().unwrap();
                return *values
                    .get(&identifier)
                    .unwrap_or_else(|| panic!("missing %{identifier}"));
            }
            if tok.starts_with('@') {
                return *globals
                    .get(tok)
                    .unwrap_or_else(|| panic!("missing global {tok}"));
            }
            if tok == "undef" {
                return module.undef(type_id);
            }
            if tok == "true" {
                return module.bool(true);
            }
            if tok == "false" {
                return module.bool(false);
            }
            if let Some(remainder) = tok.strip_prefix("{ ") {
                let nested = remainder.strip_suffix(" }").unwrap();
                let mut fields = Vec::new();
                for piece in nested.split(',') {
                    let (fty_s, fval_s) = piece.trim().split_once(' ').unwrap();
                    let fty = match fty_s.trim() {
                        "i32" => i32t,
                        "i8" => i8t,
                        another => panic!("agg field ty {another}"),
                    };
                    let parse_result: i64 = fval_s.trim().parse().unwrap();
                    fields.push(module.int_const(fty, parse_result));
                }
                return module.aggregate(type_id, &fields);
            }
            if type_id == f32t {
                if let Some(hex) = tok.strip_prefix("0x") {
                    let bits64 = u64::from_str_radix(hex, 16).unwrap();
                    let f = f64::from_bits(bits64) as f32;
                    return module.f32(f.to_bits());
                }
                let parse_result: f32 = tok
                    .parse()
                    .unwrap_or_else(|error| panic!("float `{tok}`: {error}"));
                return module.f32(parse_result.to_bits());
            }
            let parse_result: i64 = tok
                .parse()
                .unwrap_or_else(|error| panic!("int `{tok}`: {error}"));
            module.int_const(type_id, parse_result)
        };

        let mut ssa_values: HashMap<usize, V> = HashMap::default();
        let mut pending_phis: Vec<(V, Ty, String)> = Vec::new();
        let mut current_block = shader.entry;
        for raw_line in body_text.lines() {
            let no_comment = raw_line.split("  ;").next().unwrap().trim();
            if no_comment.is_empty() {
                continue;
            }
            if let Some(remainder) = raw_line.trim().strip_prefix("; <label>:") {
                let number_end = remainder
                    .find(|this_remainder: char| !this_remainder.is_ascii_digit())
                    .unwrap_or(remainder.len());
                let lbl: usize = remainder[..number_end].parse().unwrap();
                current_block = label_to_block[&lbl];
                continue;
            }
            if let Some((lhs, rhs)) = no_comment.split_once(" = ")
                && let Some(phi_rest) = rhs.strip_prefix("phi ")
            {
                let identifier: usize = lhs.strip_prefix('%').unwrap().parse().unwrap();
                let bracket_position = phi_rest.find('[').unwrap();
                let pty = parse_ty(&phi_rest[..bracket_position], &mut shader.m);
                let pv = shader.m.phi(current_block, pty);
                ssa_values.insert(identifier, pv);
                pending_phis.push((pv, pty, phi_rest[bracket_position..].to_owned()));
            }
        }

        current_block = shader.entry;
        for raw_line in body_text.lines() {
            if let Some(remainder) = raw_line.trim().strip_prefix("; <label>:") {
                let number_end = remainder
                    .find(|this_remainder: char| !this_remainder.is_ascii_digit())
                    .unwrap_or(remainder.len());
                let lbl: usize = remainder[..number_end].parse().unwrap();
                current_block = label_to_block[&lbl];
                continue;
            }
            let text_line = raw_line.split("  ;").next().unwrap().trim();
            if text_line.is_empty() {
                continue;
            }
            if text_line == "ret void" {
                shader.m.terminate(current_block, Term::Ret);
                continue;
            }
            if let Some(br_rest) = text_line.strip_prefix("br ") {
                if let Some(lbl_s) = br_rest.strip_prefix("label %") {
                    let parse_result: usize = lbl_s.trim().parse().unwrap();
                    shader
                        .m
                        .terminate(current_block, Term::Br(label_to_block[&parse_result]));
                } else {
                    let pieces: Vec<&str> = br_rest.split(',').collect();
                    let condition_s = pieces[0].trim().strip_prefix("i1 ").unwrap();
                    let condition_v =
                        parse_value(condition_s, i1t, &mut shader.m, &ssa_values, &globals_map);
                    let parse_result: usize = pieces[1]
                        .trim()
                        .strip_prefix("label %")
                        .unwrap()
                        .parse()
                        .unwrap();
                    let result: usize = pieces[2]
                        .trim()
                        .strip_prefix("label %")
                        .unwrap()
                        .parse()
                        .unwrap();
                    shader.m.terminate(
                        current_block,
                        Term::CondBr(
                            condition_v,
                            label_to_block[&parse_result],
                            label_to_block[&result],
                        ),
                    );
                }
                continue;
            }

            let (target_id, rhs) = if let Some((l, r)) = text_line.split_once(" = ") {
                (
                    Some(l.strip_prefix('%').unwrap().parse::<usize>().unwrap()),
                    r.trim(),
                )
            } else {
                (None, text_line)
            };

            if rhs.starts_with("phi ") {
                continue;
            }

            let split_top_commas = |s_in: &str| -> Vec<String> {
                let mut output = Vec::new();
                let mut depth = 0i32;
                let mut begin = 0usize;
                for (i, character) in s_in.char_indices() {
                    match character {
                        '{' | '(' | '[' => depth += 1,
                        '}' | ')' | ']' => depth -= 1,
                        ',' if depth == 0 => {
                            output.push(s_in[begin..i].trim().to_owned());
                            begin = i + 1;
                        }
                        _ => {}
                    }
                }
                let tail = s_in[begin..].trim();
                if !tail.is_empty() {
                    output.push(tail.to_owned());
                }
                output
            };

            if let Some(call_rest) = rhs.strip_prefix("call ") {
                let at_position = call_rest.find('@').unwrap();
                let result_ty = parse_ty(&call_rest[..at_position], &mut shader.m);
                let after_at = &call_rest[at_position + 1..];
                let open_p = after_at.find('(').unwrap();
                let close_p = after_at.rfind(')').unwrap();
                let fname = &after_at[..open_p];
                let arguments_text = &after_at[open_p + 1..close_p];
                let raw_arguments = split_top_commas(arguments_text);
                let mut parameter_tys = Vec::with_capacity(raw_arguments.len());
                let mut argument_values = Vec::with_capacity(raw_arguments.len());
                for raw_argument in &raw_arguments {
                    let (aty_s, aval_s) =
                        if let Some(p) = raw_argument.strip_prefix("%dx.types.ResBind ") {
                            ("%dx.types.ResBind", p)
                        } else if let Some(p) =
                            raw_argument.strip_prefix("%dx.types.ResourceProperties ")
                        {
                            ("%dx.types.ResourceProperties", p)
                        } else {
                            raw_argument.split_once(' ').unwrap()
                        };
                    let aty = parse_ty(aty_s, &mut shader.m);
                    parameter_tys.push(aty);
                    argument_values.push(parse_value(
                        aval_s,
                        aty,
                        &mut shader.m,
                        &ssa_values,
                        &globals_map,
                    ));
                }
                let fty = shader.m.func_ty(result_ty, parameter_tys);
                shader.m.ptr(fty);
                let attribute = function_attributes
                    .get(fname)
                    .copied()
                    .unwrap_or(Attr::NoUnwind);
                let function_result = shader.m.function(fname, fty, Some(attribute), false);
                let resource = shader
                    .m
                    .call(current_block, function_result, argument_values);
                if let Some(identifier) = target_id {
                    ssa_values.insert(identifier, resource);
                }
                continue;
            }

            if let Some(ext_rest) = rhs.strip_prefix("extractvalue ") {
                let pieces = split_top_commas(ext_rest);
                let (aty_s, aval_s) = pieces[0].split_once(' ').unwrap();
                let aty = parse_ty(aty_s, &mut shader.m);
                let value = parse_value(aval_s, aty, &mut shader.m, &ssa_values, &globals_map);
                let index: u32 = pieces[1].parse().unwrap();
                let resource = shader.m.extract(current_block, value, index);
                ssa_values.insert(target_id.unwrap(), resource);
                continue;
            }

            if let Some(sel_rest) = rhs.strip_prefix("select ") {
                let pieces = split_top_commas(sel_rest);
                let value = parse_value(
                    pieces[0].strip_prefix("i1 ").unwrap(),
                    i1t,
                    &mut shader.m,
                    &ssa_values,
                    &globals_map,
                );
                let (tty_s, tval_s) = pieces[1].split_once(' ').unwrap();
                let tty = parse_ty(tty_s, &mut shader.m);
                let tv = parse_value(tval_s, tty, &mut shader.m, &ssa_values, &globals_map);
                let (_, fval_s) = pieces[2].split_once(' ').unwrap();
                let fv = parse_value(fval_s, tty, &mut shader.m, &ssa_values, &globals_map);
                let resource = shader.m.select(current_block, value, tv, fv);
                ssa_values.insert(target_id.unwrap(), resource);
                continue;
            }

            if let Some(gep_rest) = rhs.strip_prefix("getelementptr ") {
                let gep_rest = gep_rest.strip_prefix("inbounds ").unwrap_or(gep_rest);
                let pieces = split_top_commas(gep_rest);
                let (_, pval_s) = pieces[1].rsplit_once(' ').unwrap();
                let pv = *globals_map.get(pval_s).unwrap();
                let (_, index_s) = pieces[3].split_once(' ').unwrap();
                let index_v = parse_value(index_s, i32t, &mut shader.m, &ssa_values, &globals_map);
                let resource = shader.m.element(current_block, pv, index_v);
                ssa_values.insert(target_id.unwrap(), resource);
                continue;
            }

            if let Some(ld_rest) = rhs.strip_prefix("load ") {
                let pieces = split_top_commas(ld_rest);
                let (_, pval_s) = pieces[1].rsplit_once(' ').unwrap();
                let value = parse_value(pval_s, i32t, &mut shader.m, &ssa_values, &globals_map);
                let resource = shader.m.load(current_block, value);
                ssa_values.insert(target_id.unwrap(), resource);
                continue;
            }

            if let Some(cmp_rest) = rhs
                .strip_prefix("icmp ")
                .or_else(|| rhs.strip_prefix("fcmp "))
            {
                let is_fcmp = rhs.starts_with("fcmp ");
                let cmp_rest = cmp_rest.strip_prefix("fast ").unwrap_or(cmp_rest);
                let (predicate_s, rest2) = cmp_rest.split_once(' ').unwrap();
                let p_code = match (is_fcmp, predicate_s) {
                    (false, "eq") => pred::EQ,
                    (false, "ne") => pred::NE,
                    (false, "ugt") => pred::IUGT,
                    (false, "uge") => pred::IUGE,
                    (false, "ult") => pred::IULT,
                    (false, "ule") => pred::IULE,
                    (false, "sgt") => pred::SGT,
                    (false, "sge") => pred::SGE,
                    (false, "slt") => pred::SLT,
                    (false, "sle") => pred::SLE,
                    (true, "oeq") => pred::OEQ,
                    (true, "ogt") => pred::OGT,
                    (true, "oge") => pred::OGE,
                    (true, "olt") => pred::OLT,
                    (true, "ole") => pred::OLE,
                    (true, "ord") => pred::ORD,
                    (true, "uno") => pred::UNO,
                    (true, "ueq") => pred::UEQ,
                    (true, "ugt") => pred::UGT,
                    (true, "uge") => pred::UGE,
                    (true, "ult") => pred::ULT,
                    (true, "ule") => pred::ULE,
                    (true, "une") => pred::UNE,
                    _ => panic!("unhandled cmp pred: {is_fcmp} {predicate_s}"),
                };
                let (operation_ty_s, operations_s) = rest2.split_once(' ').unwrap();
                let operation_ty = parse_ty(operation_ty_s, &mut shader.m);
                let (a_s, b_s) = operations_s.split_once(',').unwrap();
                let value =
                    parse_value(a_s, operation_ty, &mut shader.m, &ssa_values, &globals_map);
                let bv = parse_value(b_s, operation_ty, &mut shader.m, &ssa_values, &globals_map);
                let resource = shader.m.cmp(current_block, p_code, value, bv);
                ssa_values.insert(target_id.unwrap(), resource);
                continue;
            }

            let (operation_tok, rest_tok) = rhs.split_once(' ').unwrap();
            if let Some(cast_operation) = match operation_tok {
                "trunc" => Some(Cast::Trunc),
                "zext" => Some(Cast::ZExt),
                "sext" => Some(Cast::SExt),
                "fptoui" => Some(Cast::FpToUi),
                "fptosi" => Some(Cast::FpToSi),
                "uitofp" => Some(Cast::UiToFp),
                "sitofp" => Some(Cast::SiToFp),
                "fptrunc" => Some(Cast::FpTrunc),
                "fpext" => Some(Cast::FpExt),
                "bitcast" => Some(Cast::Bitcast),
                _ => None,
            } {
                let (source_part, target_ty_s) = rest_tok.split_once(" to ").unwrap();
                let (source_ty_s, source_value_s) = source_part.split_once(' ').unwrap();
                let source_ty = parse_ty(source_ty_s, &mut shader.m);
                let target_ty = parse_ty(target_ty_s, &mut shader.m);
                let value = parse_value(
                    source_value_s,
                    source_ty,
                    &mut shader.m,
                    &ssa_values,
                    &globals_map,
                );
                let resource = shader
                    .m
                    .cast(current_block, cast_operation, value, target_ty);
                ssa_values.insert(target_id.unwrap(), resource);
                continue;
            }

            let bin_operation = match operation_tok {
                "add" | "fadd" => Bin::Add,
                "sub" | "fsub" => Bin::Sub,
                "mul" | "fmul" => Bin::Mul,
                "udiv" => Bin::UDiv,
                "sdiv" | "fdiv" => Bin::SDiv,
                "urem" => Bin::URem,
                "shl" => Bin::Shl,
                "lshr" => Bin::LShr,
                "ashr" => Bin::AShr,
                "and" => Bin::And,
                "or" => Bin::Or,
                "xor" => Bin::Xor,
                another => panic!("unhandled LL op `{another}` in `{text_line}`"),
            };
            let rest_tok = rest_tok.strip_prefix("fast ").unwrap_or(rest_tok);
            let (ty_s, operations_s) = rest_tok.split_once(' ').unwrap();
            let bty = parse_ty(ty_s, &mut shader.m);
            let (a_s, b_s) = operations_s.split_once(',').unwrap();
            let value = parse_value(a_s, bty, &mut shader.m, &ssa_values, &globals_map);
            let bv = parse_value(b_s, bty, &mut shader.m, &ssa_values, &globals_map);
            let resource = shader.m.bin(current_block, bin_operation, value, bv);
            ssa_values.insert(target_id.unwrap(), resource);
        }

        for (pv, pty, inc_text) in pending_phis {
            let mut inc = Vec::new();
            let mut current = inc_text.as_str();
            while let Some(open_b) = current.find('[') {
                let close_b = current[open_b..].find(']').unwrap() + open_b;
                let pair = &current[open_b + 1..close_b];
                let (v_s, b_s) = pair.split_once(',').unwrap();
                let value = parse_value(v_s.trim(), pty, &mut shader.m, &ssa_values, &globals_map);
                let b_lbl: usize = b_s.trim().strip_prefix('%').unwrap().parse().unwrap();
                inc.push((value, label_to_block[&b_lbl]));
                current = &current[close_b + 1..];
            }
            shader.m.set_phi(pv, inc);
        }

        shader
    }

    #[test]
    fn e2_skips_single_warp_037ba4fa_vsh2_and_exports_both_arms() {
        let ll_path = std::env::var_os("VELO_LDS_PRELOAD_FIXTURE").map_or_else(
            || Path::new("fixtures/037ba4fa5aecbf89.compute.ll").to_path_buf(),
            Into::into,
        );
        if ll_path.is_file() {
            let ll_text = fs::read_to_string(&ll_path).unwrap();
            let base_dxil = crate::emit::with_w5_e2_lds_preload(false, || {
                load_vsh2_compute_ll_into_shader(&ll_text).finish()
            });
            let opt_dxil = crate::emit::with_w5_e2_lds_preload(true, || {
                load_vsh2_compute_ll_into_shader(&ll_text).finish()
            });
            assert_eq!(
                base_dxil, opt_dxil,
                "037ba4fa5aecbf89 runs one warp per CTA and must not trigger W5-E2-LDS-PRELOAD"
            );

            if let Some(folder) = std::env::var_os("W5_EXPORT_DIR") {
                let root = std::path::PathBuf::from(folder);
                let b_folder = root.join("vsh2_037ba4fa_before");
                let a_folder = root.join("vsh2_037ba4fa_after");
                fs::create_dir_all(&b_folder).unwrap();
                fs::create_dir_all(&a_folder).unwrap();
                fs::write(b_folder.join("037ba4fa5aecbf89.compute.dxil"), &base_dxil).unwrap();
                fs::write(a_folder.join("037ba4fa5aecbf89.compute.dxil"), &opt_dxil).unwrap();
            }
        }
    }

    fn e2_parity_fixture(guarded: bool) -> Shader {
        let mut shader = Shader::new(false);
        shader.threads = Some([64, 1, 1]);
        shader.wave_size = Some(32);
        shader.user_data = 4;
        shader.flags = flags::RAW_BUFFERS;
        let this_entry = shader.entry;
        let i32t = shader.t.i32;
        let ud_h = shader.user_data_handle();
        let zero = shader.m.i32(0);
        let single = shader.m.i32(1);
        let two = shader.m.i32(2);
        let iu = shader.m.undef(i32t);
        let m1 = shader.m.i8(1);
        let a4 = shader.m.i32(4);
        let load = |shader: &mut Shader, block: usize, h: V, off: V| -> V {
            let operation_result = shader.op(
                block,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                shader.t.res_ret,
                139,
                &[h, off, iu, m1, a4],
            );
            let extract_result = shader.m.extract(block, operation_result, 0);
            shader.m.cast(block, Cast::Bitcast, extract_result, i32t)
        };
        let cbuf = shader.op(
            this_entry,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            shader.t.cbuf_ret,
            59,
            &[ud_h, zero],
        );
        let table_dword = shader.m.extract(this_entry, cbuf, 0);
        let trip = shader.m.extract(this_entry, cbuf, 1);
        let heap_slot = shader.m.extract(this_entry, cbuf, 2);
        let heap_dword = shader.m.extract(this_entry, cbuf, 3);
        let table_byte = shader.m.bin(this_entry, Bin::Shl, table_dword, two);
        let heap_byte = shader.m.bin(this_entry, Bin::Shl, heap_dword, two);
        let thread_id = shader.op(
            this_entry,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            i32t,
            96,
            &[],
        );
        let gid = shader.op(this_entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[zero]);
        let tables = shader.root_srv_handle(SLOT_TABLES);
        let shifts = shader.root_srv_handle(SLOT_SHIFTS);

        let mut initial = thread_id;
        if guarded {
            let heap = shader.heap_handle(this_entry, heap_slot, false, false, (11, 0));
            for (h, off) in [(tables, table_byte), (shifts, zero), (heap, heap_byte)] {
                let load_result = load(&mut shader, this_entry, h, off);
                initial = shader.m.bin(this_entry, Bin::Add, initial, load_result);
            }
        }
        let header = shader.m.new_block();
        let exit = shader.m.new_block();
        if guarded {
            let has_work = shader.m.cmp(this_entry, pred::IUGT, trip, zero);
            shader
                .m
                .terminate(this_entry, Term::CondBr(has_work, header, exit));
        } else {
            shader.m.terminate(this_entry, Term::Br(header));
        }
        let iv = shader.m.phi(header, i32t);
        let accumulated = shader.m.phi(header, i32t);
        let mut current = accumulated;
        let low_byte = shader.m.i32(255);
        for index in 0..E2_FIXTURE_TABLE_LOADS {
            let k_bytes = shader.m.i32(index * 4);
            let off = shader.m.bin(header, Bin::Add, table_byte, k_bytes);
            let load_result = load(&mut shader, header, tables, off);
            let mixed = shader.m.bin(header, Bin::Xor, load_result, iv);
            current = shader.m.bin(header, Bin::Add, current, mixed);
            if index < E2_FIXTURE_CHAINED_LOADS {
                let idx = shader.m.bin(header, Bin::And, load_result, low_byte);
                let chained = shader.m.bin(header, Bin::Shl, idx, two);
                let w = load(&mut shader, header, shifts, chained);
                current = shader.m.bin(header, Bin::Add, current, w);
            }
        }
        let heap = shader.heap_handle(header, heap_slot, false, false, (11, 0));
        for index in 0..E2_FIXTURE_HEAP_LOADS {
            let k_bytes = shader.m.i32(index * 4);
            let off = shader.m.bin(header, Bin::Add, heap_byte, k_bytes);
            let load_result = load(&mut shader, header, heap, off);
            current = shader.m.bin(header, Bin::Add, current, load_result);
        }
        let following = shader.m.bin(header, Bin::Add, iv, single);
        shader
            .m
            .set_phi(iv, vec![(zero, this_entry), (following, header)]);
        shader
            .m
            .set_phi(accumulated, vec![(initial, this_entry), (current, header)]);
        let again = shader.m.cmp(header, pred::IULT, following, trip);
        shader
            .m
            .terminate(header, Term::CondBr(again, header, exit));

        let result = shader.m.phi(exit, i32t);
        if guarded {
            shader
                .m
                .set_phi(result, vec![(initial, this_entry), (current, header)]);
        } else {
            shader.m.set_phi(result, vec![(current, header)]);
        }
        let k64 = shader.m.i32(64);
        let group_first = shader.m.bin(exit, Bin::Mul, gid, k64);
        let column = shader.m.bin(exit, Bin::Add, group_first, thread_id);
        let out_slot = shader.m.i32(E2_FIXTURE_OUT_SLOT);
        let output = shader.heap_handle(exit, out_slot, false, false, (2 | 0x1000, 0x105));
        let everything = shader.m.i8(15);
        shader.op(
            exit,
            "textureStore.i32",
            Attr::NoUnwind,
            shader.t.void,
            67,
            &[
                output, column, zero, iu, result, result, result, result, everything,
            ],
        );
        shader.m.terminate(exit, Term::Ret);
        shader
    }

    const E2_FIXTURE_TABLE_LOADS: u32 = 40;
    const E2_FIXTURE_CHAINED_LOADS: u32 = 16;
    const E2_FIXTURE_HEAP_LOADS: u32 = 12;
    const E2_FIXTURE_OUT_SLOT: u32 = 10;

    #[test]
    fn e2_parity_fixture_preloads_full_and_partial_batches_chained_and_heap_loads() {
        let every_site = E2_FIXTURE_TABLE_LOADS + E2_FIXTURE_CHAINED_LOADS + E2_FIXTURE_HEAP_LOADS;
        for (guarded, name) in [(false, "e2_mix"), (true, "e2_mix_guarded")] {
            let mut e2_parity_fixture_result = e2_parity_fixture(guarded);
            let mut lds = None;
            let mut lds_dwords = 0;
            assert!(
                e2_parity_fixture_result.m.preload_loop_uniform_lds(
                    [64, 1, 1],
                    &mut lds,
                    &mut lds_dwords
                ),
                "{name}"
            );
            assert_eq!(lds_dwords, every_site, "{name}");

            let off =
                crate::emit::with_w5_e2_lds_preload(false, || e2_parity_fixture(guarded).finish());
            let enabled =
                crate::emit::with_w5_e2_lds_preload(true, || e2_parity_fixture(guarded).finish());
            assert_ne!(off, enabled, "{name}");
            if let Some(folder) = std::env::var_os("W5_EXPORT_DIR") {
                let root = std::path::PathBuf::from(folder);
                for (arm, dxil) in [("before", &off), ("after", &enabled)] {
                    let join_result = root.join(arm);
                    fs::create_dir_all(&join_result).unwrap();
                    fs::write(join_result.join(format!("{name}.compute.dxil")), dxil).unwrap();
                }
            }
        }
    }

    #[test]
    fn e2_requires_more_than_one_warp_per_cta() {
        for (threads, expect) in [
            ([32, 1, 1], false),
            ([8, 4, 1], false),
            ([33, 1, 1], true),
            ([64, 1, 1], true),
            ([8, 8, 1], true),
        ] {
            let mut e2_parity_fixture_result = e2_parity_fixture(false);
            let mut lds = None;
            let mut lds_dwords = 0;
            let modified = e2_parity_fixture_result.m.preload_loop_uniform_lds(
                threads,
                &mut lds,
                &mut lds_dwords,
            );
            assert_eq!(modified, expect, "{threads:?}");
            assert_eq!(lds.is_some(), expect, "{threads:?}");
        }
    }

    #[test]
    fn strip_dead_lds_clears_lds_handle_before_e2_preload() {
        let expected_e2_dwords =
            E2_FIXTURE_TABLE_LOADS + E2_FIXTURE_CHAINED_LOADS + E2_FIXTURE_HEAP_LOADS;
        let make = || {
            let mut e2_parity_fixture_result = e2_parity_fixture(false);
            e2_parity_fixture_result.lds_dwords = 512;
            let dead_lds = e2_parity_fixture_result.lds();
            let index = e2_parity_fixture_result.m.i32(17);
            let value = e2_parity_fixture_result.m.i32(0xdead_beefu32);
            let pointer =
                e2_parity_fixture_result
                    .m
                    .element(e2_parity_fixture_result.entry, dead_lds, index);
            e2_parity_fixture_result
                .m
                .store(e2_parity_fixture_result.entry, pointer, value);
            e2_parity_fixture_result
        };

        // Direct module-level check of the strip_dead_lds -> lds = None -> preload handoff.
        let mut make_result = make();
        let mut lds = Some(make_result.lds());
        assert_eq!(lds, Some(V::Global(0)));
        make_result.lds_dwords = make_result.m.strip_dead_lds(make_result.lds_dwords);
        assert_eq!(make_result.lds_dwords, 0);
        assert!(make_result.m.globals.is_empty());
        if make_result.lds_dwords == 0 {
            lds = None;
        }
        assert!(make_result.m.preload_loop_uniform_lds(
            [64, 1, 1],
            &mut lds,
            &mut make_result.lds_dwords
        ));
        assert_eq!(make_result.lds_dwords, expected_e2_dwords);
        assert_eq!(lds, Some(V::Global(0)));
        assert_eq!(make_result.m.globals.len(), 1);
        assert_eq!(
            make_result.m.types[make_result.m.globals[0].ty.0 as usize],
            TypeDef::Array(expected_e2_dwords, make_result.t.i32)
        );

        // End-to-end Shader::finish() check across all 4 (W5-RAYQUERY-DEAD-LDS, W5-E2-LDS-PRELOAD) arms:
        // if Shader::finish() failed to clear `self.lds = None` when `strip_dead_lds` returned 0,
        // `both_on` would panic out-of-bounds indexing `self.globals[0]`.
        let run = |dead: bool, e2: bool| {
            crate::emit::with_write_only_lds_strip(dead, || {
                crate::emit::with_rayquery_dead_lds(dead, || {
                    crate::emit::with_w5_e2_lds_preload(e2, || make().finish())
                })
            })
        };
        let both_off = run(false, false);
        let dead_only = run(true, false);
        let e2_only = run(false, true);
        let both_on = run(true, true);

        assert_ne!(dead_only, both_off);
        assert_ne!(both_on, dead_only);
        assert_ne!(both_on, e2_only);

        for (label, dxil, expect_preloaded) in [
            ("both_off", &both_off, false),
            ("dead_only", &dead_only, false),
            ("e2_only", &e2_only, true),
            ("both_on", &both_on, true),
        ] {
            let parse_result = crate::Container::parse(dxil).expect(label);
            let piece = parse_result.part(crate::FourCC::DXIL).expect(label);
            let prog = crate::DxilProgram::parse(piece.data).expect(label);
            assert!(prog.bitcode.len() > 4, "{label}");
            let sfi0 = u64::from_le_bytes(
                parse_result.part(crate::FourCC::SFI0).expect(label).data[..8]
                    .try_into()
                    .unwrap(),
            );
            // SFI0 feature bits: WaveOps = 0x4000, ResourceDescriptorHeapIndexing = 0x200_0000.
            assert_eq!(
                sfi0 & 0x4000 != 0,
                expect_preloaded,
                "{label}: WaveOps SFI0"
            );
            assert_ne!(
                sfi0 & 0x200_0000,
                0,
                "{label}: ResourceDescriptorHeapIndexing"
            );
        }
    }
    #[test]
    fn sparse_lds_compaction_and_dead_constant_global_renumbering_preserve_lds_identity_into_e2() {
        let expected_e2_dwords =
            E2_FIXTURE_TABLE_LOADS + E2_FIXTURE_CHAINED_LOADS + E2_FIXTURE_HEAP_LOADS;

        // Case (a): Complete dead-LDS removal ([512 x i32] -> 0, globals empty) with stale
        // `Some(V::Global(0))` handle passed directly into `preload_loop_uniform_lds` (must not OOB,
        // and must freshly allocate `[68 x i32]`).
        {
            let mut s_mod = e2_parity_fixture(false);
            s_mod.lds_dwords = 512;
            let stale_lds = s_mod.lds();
            assert_eq!(stale_lds, V::Global(0));
            let em = s_mod.entry;
            let m9 = s_mod.m.i32(9);
            let m55 = s_mod.m.i32(55);
            let dp = s_mod.m.element(em, stale_lds, m9);
            s_mod.m.store(em, dp, m55);
            s_mod.lds_dwords = s_mod.m.strip_dead_lds(s_mod.lds_dwords);
            assert_eq!(s_mod.lds_dwords, 0);
            assert!(s_mod.m.globals.is_empty());
            let mut slot = Some(stale_lds); // intentionally stale Some(Global(0))!
            assert!(
                s_mod
                    .m
                    .preload_loop_uniform_lds([64, 1, 1], &mut slot, &mut s_mod.lds_dwords)
            );
            assert_eq!(slot, Some(V::Global(0)));
            assert_eq!(s_mod.lds_dwords, expected_e2_dwords);
            assert_eq!(
                s_mod.m.types[s_mod.m.globals[0].ty.0 as usize],
                TypeDef::Array(expected_e2_dwords, s_mod.t.i32)
            );
        }

        // Case (b): Sparse nonzero compaction ([512 x i32] with live [100] and [300] -> [2 x i32])
        // followed by E2 extension ([2 x i32] -> [70 x i32]).
        {
            let mut e2_parity_fixture_result = e2_parity_fixture(false);
            e2_parity_fixture_result.lds_dwords = 512;
            let lds = e2_parity_fixture_result.lds();
            let this_entry = e2_parity_fixture_result.entry;
            let c4 = e2_parity_fixture_result.m.i32(4);
            let c99 = e2_parity_fixture_result.m.i32(99);
            let c100 = e2_parity_fixture_result.m.i32(100);
            let c300 = e2_parity_fixture_result.m.i32(300);
            let dead_pointer = e2_parity_fixture_result.m.element(this_entry, lds, c4);
            e2_parity_fixture_result
                .m
                .store(this_entry, dead_pointer, c99);
            let p100 = e2_parity_fixture_result.m.element(this_entry, lds, c100);
            let v100 = e2_parity_fixture_result.m.load(this_entry, p100);
            let p300 = e2_parity_fixture_result.m.element(this_entry, lds, c300);
            let _ =
                e2_parity_fixture_result
                    .m
                    .atomic(this_entry, super::super::Rmw::Add, p300, v100);

            let dxil = crate::emit::with_rayquery_dead_lds(true, || {
                crate::emit::with_w5_e2_lds_preload(true, || e2_parity_fixture_result.finish())
            });
            let parse_result = crate::Container::parse(&dxil).unwrap();
            let prog =
                crate::DxilProgram::parse(parse_result.part(crate::FourCC::DXIL).unwrap().data)
                    .unwrap();
            assert!(prog.bitcode.len() > 4);

            // Also verify direct module state: compacted [2 x i32] extends cleanly to [2 + 68 x i32].
            let mut s_mod = e2_parity_fixture(false);
            s_mod.lds_dwords = 512;
            let lds_m = s_mod.lds();
            let em = s_mod.entry;
            let m4 = s_mod.m.i32(4);
            let m99 = s_mod.m.i32(99);
            let m100 = s_mod.m.i32(100);
            let m300 = s_mod.m.i32(300);
            let dp = s_mod.m.element(em, lds_m, m4);
            s_mod.m.store(em, dp, m99);
            let ep100 = s_mod.m.element(em, lds_m, m100);
            let r100 = s_mod.m.load(em, ep100);
            let ep300 = s_mod.m.element(em, lds_m, m300);
            let _ = s_mod.m.atomic(em, super::super::Rmw::Add, ep300, r100);
            s_mod.lds_dwords = s_mod.m.strip_dead_lds(s_mod.lds_dwords);
            assert_eq!(s_mod.lds_dwords, 2);
            let mut slot = Some(lds_m);
            assert!(
                s_mod
                    .m
                    .preload_loop_uniform_lds([64, 1, 1], &mut slot, &mut s_mod.lds_dwords)
            );
            assert_eq!(
                s_mod.lds_dwords,
                2 + PRELOAD_GUARD_DWORDS + expected_e2_dwords
            );
            assert_eq!(
                s_mod.m.types[s_mod.m.globals[0].ty.0 as usize],
                TypeDef::Array(2 + PRELOAD_GUARD_DWORDS + expected_e2_dwords, s_mod.t.i32)
            );
        }

        // Case (c): Dead constant global (`Global(0)`) BEFORE live `@lds` (`Global(1)`) AND a live
        // constant global (`Global(2)`) AFTER `@lds`!
        {
            let make_renumber_case = || {
                let mut e2_parity_fixture_result = e2_parity_fixture(false);
                let this_entry = e2_parity_fixture_result.entry;
                let arr2 = e2_parity_fixture_result
                    .m
                    .array(2, e2_parity_fixture_result.t.i32);
                let k11 = e2_parity_fixture_result.m.i32(11);
                let k22 = e2_parity_fixture_result.m.i32(22);
                let dead_initial = e2_parity_fixture_result.m.aggregate(arr2, &[k11, k22]);
                let dead_tbl = e2_parity_fixture_result
                    .m
                    .constant_global("dead_tbl", dead_initial);
                assert_eq!(dead_tbl, V::Global(0));

                e2_parity_fixture_result.lds_dwords = 512;
                let lds = e2_parity_fixture_result.lds();
                assert_eq!(lds, V::Global(1));

                let k33 = e2_parity_fixture_result.m.i32(33);
                let k44 = e2_parity_fixture_result.m.i32(44);
                let live_initial = e2_parity_fixture_result.m.aggregate(arr2, &[k33, k44]);
                let live_tbl = e2_parity_fixture_result
                    .m
                    .constant_global("live_tbl", live_initial);
                assert_eq!(live_tbl, V::Global(2));

                let z = e2_parity_fixture_result.m.i32(0);
                let c4 = e2_parity_fixture_result.m.i32(4);
                let c77 = e2_parity_fixture_result.m.i32(77);
                let c100 = e2_parity_fixture_result.m.i32(100);
                let c300 = e2_parity_fixture_result.m.i32(300);

                let dead_gep = e2_parity_fixture_result.m.element(this_entry, dead_tbl, z);
                let _dead_val = e2_parity_fixture_result.m.load(this_entry, dead_gep);
                let live_gep = e2_parity_fixture_result.m.element(this_entry, live_tbl, z);
                let live_value = e2_parity_fixture_result.m.load(this_entry, live_gep);

                let p_dead_lds = e2_parity_fixture_result.m.element(this_entry, lds, c4);
                e2_parity_fixture_result
                    .m
                    .store(this_entry, p_dead_lds, c77);
                let p100 = e2_parity_fixture_result.m.element(this_entry, lds, c100);
                let v100 = e2_parity_fixture_result.m.load(this_entry, p100);
                let combined =
                    e2_parity_fixture_result
                        .m
                        .bin(this_entry, Bin::Add, v100, live_value);
                let p300 = e2_parity_fixture_result.m.element(this_entry, lds, c300);
                let _ = e2_parity_fixture_result.m.atomic(
                    this_entry,
                    super::super::Rmw::Add,
                    p300,
                    combined,
                );
                (e2_parity_fixture_result, lds, arr2)
            };

            let (mut s_mod, stale_lds, arr2) = make_renumber_case();
            s_mod.m.optimise(super::super::opt::DEAD);
            assert_eq!(
                s_mod.m.globals.len(),
                2,
                "dead_tbl must be dropped, leaving @lds and live_tbl"
            );
            assert_eq!(s_mod.m.globals[0].name, "lds");
            assert_eq!(s_mod.m.globals[0].space, 3);
            assert_eq!(s_mod.m.globals[1].name, "live_tbl");
            assert_eq!(s_mod.m.globals[1].space, 0);

            s_mod.lds_dwords = s_mod.m.strip_dead_lds(s_mod.lds_dwords);
            assert_eq!(s_mod.lds_dwords, 2);

            let mut slot = Some(stale_lds);
            assert_eq!(slot, Some(V::Global(1)));
            assert!(
                s_mod
                    .m
                    .preload_loop_uniform_lds([64, 1, 1], &mut slot, &mut s_mod.lds_dwords)
            );
            assert_eq!(
                slot,
                Some(V::Global(0)),
                "slot must re-resolve to @lds at Global(0)"
            );
            assert_eq!(
                s_mod.lds_dwords,
                2 + PRELOAD_GUARD_DWORDS + expected_e2_dwords
            );
            assert_eq!(
                s_mod.m.types[s_mod.m.globals[0].ty.0 as usize],
                TypeDef::Array(2 + PRELOAD_GUARD_DWORDS + expected_e2_dwords, s_mod.t.i32)
            );
            assert_eq!(
                s_mod.m.globals[1].ty, arr2,
                "live_tbl at Global(1) must remain untouched"
            );

            let (s_e2e, _, _) = make_renumber_case();
            let dxil = crate::emit::with_rayquery_dead_lds(true, || {
                crate::emit::with_w5_e2_lds_preload(true, || s_e2e.finish())
            });
            let parse_result = crate::Container::parse(&dxil).unwrap();
            let prog =
                crate::DxilProgram::parse(parse_result.part(crate::FourCC::DXIL).unwrap().data)
                    .unwrap();
            assert!(prog.bitcode.len() > 4);
        }
    }

    #[test]
    fn combined_t253_bypass_and_e2_preload_preserves_valid_cfg_and_phis() {
        let mut e2_parity_fixture_result = e2_parity_fixture(true);
        let this_entry = e2_parity_fixture_result.entry;
        let i32t = e2_parity_fixture_result.t.i32;
        let zero = e2_parity_fixture_result.m.i32(0);
        let two = e2_parity_fixture_result.m.i32(2);
        let c63 = e2_parity_fixture_result.m.i32(63);
        let iu = e2_parity_fixture_result.m.undef(i32t);
        let m1 = e2_parity_fixture_result.m.i8(1);
        let a4 = e2_parity_fixture_result.m.i32(4);
        let ud = e2_parity_fixture_result.user_data_handle();
        let cb = e2_parity_fixture_result.op(
            this_entry,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            e2_parity_fixture_result.t.cbuf_ret,
            59,
            &[ud, zero],
        );
        let raw_entry = e2_parity_fixture_result.m.extract(this_entry, cb, 0);
        let payload = e2_parity_fixture_result.m.extract(this_entry, cb, 3);
        let in_heap = e2_parity_fixture_result
            .m
            .cmp(this_entry, pred::NE, raw_entry, zero);
        let clamped = e2_parity_fixture_result.op(
            this_entry,
            "binary.i32",
            Attr::ReadNone,
            i32t,
            40,
            &[payload, c63],
        );
        let byte_off = e2_parity_fixture_result
            .m
            .bin(this_entry, Bin::Shl, clamped, two);
        let t253 = e2_parity_fixture_result.root_srv_handle(SLOT_SHIFTS);
        let resource_i32 = e2_parity_fixture_result
            .m
            .named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let ld = e2_parity_fixture_result.op(
            this_entry,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            resource_i32,
            139,
            &[t253, byte_off, iu, m1, a4],
        );
        let shift = e2_parity_fixture_result.m.extract(this_entry, ld, 0);
        let chosen = e2_parity_fixture_result
            .m
            .select(this_entry, in_heap, payload, shift);
        let uav = e2_parity_fixture_result.root_uav_handle(0);
        e2_parity_fixture_result.op(
            this_entry,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            e2_parity_fixture_result.t.void,
            140,
            &[uav, zero, iu, chosen, zero, zero, zero, m1, a4],
        );

        crate::emit::with_w5_e2_lds_preload(true, || {
            e2_parity_fixture_result.m.optimise(super::super::opt::ALL);
            let blocks_after_t253 = e2_parity_fixture_result.m.blocks.len();
            let mut lds = None;
            let mut lds_dwords = 0;
            let preloaded = e2_parity_fixture_result.m.preload_loop_uniform_lds(
                [64, 1, 1],
                &mut lds,
                &mut lds_dwords,
            );
            assert!(
                preloaded,
                "E2 preload must still fire after t253 entry diamond"
            );
            let blocks_after_e2 = e2_parity_fixture_result.m.blocks.len();
            assert!(blocks_after_e2 > blocks_after_t253);
            e2_parity_fixture_result
                .m
                .optimise_cleanup(super::super::opt::DEAD | super::super::opt::FOLD);
            assert!(
                e2_parity_fixture_result.m.blocks.len() <= blocks_after_e2,
                "post-E2 optimise_cleanup must NOT re-sink t253 and grow blocks"
            );

            let (rpo, predicates, _) = e2_parity_fixture_result.m.analyze();
            assert!(!rpo.is_empty());
            for &item in &rpo {
                assert!(
                    e2_parity_fixture_result.m.blocks[item].term.is_some(),
                    "block {item} missing terminator"
                );
                for &phi_i in &e2_parity_fixture_result.m.blocks[item].phis {
                    let Op::Phi(incoming) = &e2_parity_fixture_result.m.insts[phi_i as usize].op
                    else {
                        panic!("non-phi in phis list");
                    };
                    let mut phi_blocks: Vec<usize> = incoming
                        .iter()
                        .map(|&(_, predicate_b)| predicate_b)
                        .collect();
                    let mut config_predicates = predicates[item].clone();
                    phi_blocks.sort_unstable();
                    config_predicates.sort_unstable();
                    assert_eq!(
                        phi_blocks, config_predicates,
                        "PHI incoming blocks mismatch at block {item}"
                    );
                }
            }

            let dxil = e2_parity_fixture_result.finish();
            let parse_result = crate::Container::parse(&dxil).unwrap();
            let prog =
                crate::DxilProgram::parse(parse_result.part(crate::FourCC::DXIL).unwrap().data)
                    .unwrap();
            assert!(prog.bitcode.len() > 4);
        })
    }

    #[test]
    fn preload_reserves_64_byte_guard_band_after_guest_lds_and_skips_when_over_budget() {
        // Case 1: guest declares 16 dwords of LDS -> preloaded slots must start at >= 32 (16 + 16).
        let mut e2_parity_fixture_result = e2_parity_fixture(false);
        let this_entry = e2_parity_fixture_result.entry;
        e2_parity_fixture_result.lds_dwords = 16;
        let lds = e2_parity_fixture_result.lds();
        let c0 = e2_parity_fixture_result.m.i32(0);
        let c1 = e2_parity_fixture_result.m.i32(1);
        let element_result = e2_parity_fixture_result.m.element(this_entry, lds, c0);
        e2_parity_fixture_result
            .m
            .store(this_entry, element_result, c1);
        let mut slot = Some(lds);
        assert!(e2_parity_fixture_result.m.preload_loop_uniform_lds(
            [64, 1, 1],
            &mut slot,
            &mut e2_parity_fixture_result.lds_dwords
        ));
        assert!(
            e2_parity_fixture_result.lds_dwords
                >= 16 + PRELOAD_GUARD_DWORDS + MIN_UNIQUE_PRELOAD_DWORDS
        );
        assert!(e2_parity_fixture_result.lds_dwords * 4 <= D3D12_MAX_LDS_BYTES);
        // Every GEP inserted for preload (outside the guest index 0 store) must index >= 32.
        let mut preload_geps = 0usize;
        for instruction in &e2_parity_fixture_result.m.insts {
            if let Op::Gep(_, pointer, idxs) = &instruction.op
                && Some(*pointer) == slot
                && idxs.len() == 2
                && let Some(index) = e2_parity_fixture_result.m.int_value(idxs[1])
                && index > 0
            {
                assert!(
                    index >= (16 + PRELOAD_GUARD_DWORDS) as i64,
                    "preloaded slot {index} entered guest LDS + 64B guard band"
                );
                preload_geps += 1;
            }
        }
        assert!(preload_geps > 0);

        // Case 2: guest LDS leaves >= MIN_UNIQUE_PRELOAD_DWORDS before guard, but < MIN_UNIQUE_PRELOAD_DWORDS
        // once the 16-dword guard band is reserved (for 64 threads, ceiling is 3200 B = 800 dwords:
        // existing = 784 leaves 16 dwords raw, 0 after guard -> must skip!).
        let mut tight = e2_parity_fixture(false);
        let te = tight.entry;
        tight.lds_dwords = 784;
        let tlds = tight.lds();
        let tc0 = tight.m.i32(0);
        let tc1 = tight.m.i32(1);
        let tp = tight.m.element(te, tlds, tc0);
        tight.m.store(te, tp, tc1);
        let mut tslot = Some(tlds);
        assert!(
            !tight
                .m
                .preload_loop_uniform_lds([64, 1, 1], &mut tslot, &mut tight.lds_dwords)
        );
        assert_eq!(tight.lds_dwords, 784);
    }
}
