//! Title-neutral D2 lifting passes over DXIL bitcode modules (`emit::bitcode::opt`):
//!
//! - [`super::opt::BARRIER`] (D2-1, bit 256): barrier necessity and uniform-reachability
//!   refinement for compute shaders.
//! - [`super::opt::LDSRANGE`] (D2-2, bit 512): proof-based LDS index range analysis and
//!   redundant bounds-check / clamp elimination.
//! - [`super::opt::WAVESPLIT`] (D2-3, bit 1024): wave64 split-wave uniform operation
//!   specialization and uniform cross-half exchange elimination.
//! - [`super::opt::DESCHOIST`] (D2-4, bit 2048): targeted descriptor/address
//!   materialization hoisting (with occupancy cap), adjacent scalar SRV load merging,
//!   and uniform guarding of `SLOT_SHIFTS` loads for in-heap buffers.
//! - [`super::opt::MEMFENCE`] (D2-5, bit 4096): effect-aware memory-barrier coalescing.
//!
//! Every pass here is 100% title-neutral (zero shader hashes or title constants) and
//! strictly preserves exact shader semantics and DXIL validity.

mod vote_lut;

use super::Inst;
use super::Ty;
use super::opt;
use super::opt::MEGA_LOOP_INSTS;
use crate::det::{HashMap, HashSet};
use crate::emit;
use crate::emit::by_hash::tune_table;
use crate::emit::shader::SLOT_MEMORY;
use std::mem;

use super::opt::{Effect, OptContext, Tree, map_operands, mask, resolve};
use super::uniform_analysis::{Level, Scope, UniformAnalysis};
use super::{Bin, Cast, Const, Module, Op, Term, TypeDef, V, for_each_operand, pred, successors};
use crate::emit::shader::{
    FLAT_TABLE_SPACE, PROMO_CBV_SPACE, ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES,
};

// DXIL barrier mode bits (`dx.op.barrier`, opcode 80).
const BARRIER_SYNC: u32 = 1;
const BARRIER_UAV_GLOBAL: u32 = 2;
const BARRIER_UAV_GROUP: u32 = 4;
const BARRIER_TGSM: u32 = 8;

// DXIL opcodes referenced structurally.
const DXOP_CBUFFER_LOAD_LEGACY: u64 = 59;
const DXOP_GET_DIMENSIONS: u64 = 72;
#[allow(dead_code)]
const DXOP_BARRIER: u64 = 80;
const DXOP_GROUP_ID: u64 = 94;
const DXOP_THREAD_ID_IN_GROUP: u64 = 95;
const DXOP_FLATTENED_TID: u64 = 96;
const DXOP_WAVE_LANE_INDEX: u64 = 111;
const DXOP_WAVE_ANY_TRUE: u64 = 113;
const DXOP_WAVE_ACTIVE_BALLOT: u64 = 116;
const DXOP_WAVE_READ_LANE_AT: u64 = 117;
const DXOP_WAVE_READ_LANE_FIRST: u64 = 118;
const DXOP_WAVE_ACTIVE_OP: u64 = 119;
const DXOP_WAVE_ACTIVE_BIT: u64 = 120;
const DXOP_RAW_BUFFER_LOAD: u64 = 139;
const DXOP_ANNOTATE_HANDLE: u64 = 216;
const DXOP_CREATE_HANDLE_BINDING: u64 = 217;
const DXOP_CREATE_HANDLE_HEAP: u64 = 218;
const DXOP_COUNTBITS: u64 = 31;
const DXOP_UMAX: u64 = 39;
const DXOP_UMIN: u64 = 40;

// Occupancy-protective hoisting caps for D2-4 (`DESCHOIST`).
const MAX_LOOP_LIVE_IN: usize = 48;
const MAX_HOIST_PER_LOOP: usize = 16;

// ---- Structural classification helpers ----

impl Module {
    fn dx_name(&self, number: u32) -> &str {
        let name = self
            .funcs
            .get(number as usize)
            .map_or("", |function| function.name.as_str());
        name.strip_prefix("dx.op.").unwrap_or(name)
    }

    fn call_opcode(&self, arguments: &[V]) -> Option<u64> {
        self.int_k(*arguments.first()?).map(|(_, k)| k)
    }

    /// Returns `(kind, components)` from `dx.op.annotateHandle`, if `h` is one.
    pub(super) fn handle_annotation(&self, h: V) -> Option<(i64, i64)> {
        let V::Inst(instruction) = h else { return None };
        let Op::Call(f, arguments) = &self.insts[instruction as usize].op else {
            return None;
        };
        if self
            .funcs
            .get(*f as usize)
            .is_none_or(|function| function.name != "dx.op.annotateHandle")
        {
            return None;
        }
        let V::Const(props) = *arguments.get(2)? else {
            return None;
        };
        let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
            return None;
        };
        match (
            &self.consts[*fields.first()? as usize].1,
            &self.consts[*fields.get(1)? as usize].1,
        ) {
            (Const::Int(category), Const::Int(components)) => Some((*category, *components)),
            _ => None,
        }
    }

    fn is_slot_memory_handle(&self, h: V) -> bool {
        let V::Inst(a_id) = h else {
            return false;
        };
        let Op::Call(fa, a_arguments) = &self.insts[a_id as usize].op else {
            return false;
        };
        if self
            .funcs
            .get(*fa as usize)
            .is_none_or(|function| function.name != "dx.op.annotateHandle")
        {
            return false;
        }
        let Some(&V::Inst(b_id)) = a_arguments.get(1) else {
            return false;
        };
        let Op::Call(fb, b_arguments) = &self.insts[b_id as usize].op else {
            return false;
        };
        if self
            .funcs
            .get(*fb as usize)
            .is_none_or(|function| function.name != "dx.op.createHandleFromBinding")
        {
            return false;
        }
        let Some(&V::Const(bind)) = b_arguments.get(1) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
            return false;
        };
        let field = |number: usize| match self.consts.get(*fields.get(number)? as usize)?.1 {
            Const::Int(int) => Some(int as u64 & 0xffff_ffff),
            _ => None,
        };
        let memory = u64::from(SLOT_MEMORY);
        field(2) == Some(u64::from(ROOT_CBV_SPACE))
            && field(3) == Some(0)
            && field(0).is_some_and(|low| low <= memory)
            && field(1).is_some_and(|high| memory <= high)
    }

    pub(super) fn is_uav_handle(&self, h: V) -> bool {
        // Conservative: if annotation is missing, assume it could be a UAV.
        self.handle_annotation(h)
            .is_none_or(|(category, _)| category & 0x1000 != 0)
    }

    fn is_rov_handle(&self, h: V) -> bool {
        self.handle_annotation(h)
            .is_some_and(|(category, _)| category & 0x2000 != 0)
    }

    fn base_global(&self, mut pointer: V) -> Option<u32> {
        for _ in 0..8 {
            match pointer {
                V::Global(global) => return Some(global),
                V::Inst(instruction) => match &self.insts[instruction as usize].op {
                    Op::Gep(_, base, _) => pointer = *base,
                    _ => return None,
                },
                _ => return None,
            }
        }
        None
    }

    pub(super) fn is_lds_ptr(&self, pointer: V) -> bool {
        self.base_global(pointer).is_some_and(|value| {
            let global = &self.globals[value as usize];
            global.space == 3 && global.init.is_none()
        })
    }

    pub(super) fn is_const_global_ptr(&self, pointer: V) -> bool {
        self.base_global(pointer)
            .is_some_and(|value| self.globals[value as usize].init.is_some())
    }

    fn set_barrier_mode(&mut self, number: u32, new_mode: u32) {
        let i32_result = self.i32(new_mode);
        if let Op::Call(_, arguments) = &mut self.insts[number as usize].op
            && arguments.len() == 2
        {
            arguments[1] = i32_result;
        }
    }

    fn mem_summary(&self, reached: &[bool], effects: &[Effect]) -> MemSummary {
        let mut memory_summary = MemSummary::default();
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &item in &block.body {
                let effective = self.inst_mem_effect(item, effects);
                memory_summary.has_lds_read |= effective.lds_read;
                memory_summary.has_lds_write |= effective.lds_write;
                memory_summary.has_uav_read |= effective.uav_read;
                memory_summary.has_uav_write |= effective.uav_write;
                memory_summary.has_rovs |= effective.rov;
                memory_summary.has_atomics |= effective.lds_atomic || effective.uav_atomic;
                memory_summary.has_other_writes |= effective.other_write;
            }
        }
        memory_summary
    }

    fn inst_mem_effect(&self, number: u32, effects: &[Effect]) -> InstMemEffect {
        let mut this_inst_mem_effect = InstMemEffect::default();
        match &self.insts[number as usize].op {
            Op::Load(load) => {
                if self.is_lds_ptr(*load) {
                    this_inst_mem_effect.lds_read = true;
                } else if !self.is_const_global_ptr(*load) {
                    this_inst_mem_effect.uav_read = true;
                }
            }
            Op::Store(p, _) => {
                if self.is_lds_ptr(*p) {
                    this_inst_mem_effect.lds_write = true;
                } else {
                    this_inst_mem_effect.uav_write = true;
                }
            }
            Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, _, _) => {
                if self.is_lds_ptr(*p) {
                    this_inst_mem_effect.lds_atomic = true;
                    this_inst_mem_effect.lds_read = true;
                    this_inst_mem_effect.lds_write = true;
                } else {
                    this_inst_mem_effect.uav_atomic = true;
                    this_inst_mem_effect.uav_read = true;
                    this_inst_mem_effect.uav_write = true;
                }
            }
            Op::Call(f, arguments) => {
                let name = self.dx_name(*f);
                if name == "barrier" {
                    return this_inst_mem_effect;
                }
                if name.starts_with("atomic") {
                    this_inst_mem_effect.uav_atomic = true;
                    this_inst_mem_effect.uav_read = true;
                    this_inst_mem_effect.uav_write = true;
                    if arguments
                        .get(1)
                        .is_some_and(|&argument| self.is_rov_handle(argument))
                    {
                        this_inst_mem_effect.rov = true;
                    }
                    return this_inst_mem_effect;
                }
                if name.starts_with("rawBufferStore")
                    || name.starts_with("bufferStore")
                    || name.starts_with("textureStore")
                {
                    this_inst_mem_effect.uav_write = true;
                    if arguments
                        .get(1)
                        .is_some_and(|&argument| self.is_rov_handle(argument))
                    {
                        this_inst_mem_effect.rov = true;
                    }
                    return this_inst_mem_effect;
                }
                if name.starts_with("rawBufferLoad")
                    || name.starts_with("bufferLoad")
                    || name.starts_with("textureLoad")
                    || name.starts_with("sample")
                    || name.starts_with("textureGather")
                {
                    if let Some(&argument) = arguments.get(1) {
                        if self.is_rov_handle(argument) {
                            this_inst_mem_effect.rov = true;
                            this_inst_mem_effect.uav_read = true;
                        } else if self.is_uav_handle(argument) {
                            this_inst_mem_effect.uav_read = true;
                        }
                    } else {
                        this_inst_mem_effect.uav_read = true;
                    }
                    return this_inst_mem_effect;
                }
                if name.starts_with("storeOutput")
                    || name.starts_with("emit")
                    || name.starts_with("cut")
                    || name == "discard"
                    || name == "setMeshOutputCounts"
                {
                    this_inst_mem_effect.other_write = true;
                    return this_inst_mem_effect;
                }
                if effects[*f as usize] == Effect::Writes {
                    // Conservative for any unrecognized writing call.
                    this_inst_mem_effect.uav_write = true;
                    this_inst_mem_effect.other_write = true;
                }
            }
            _ => {}
        }
        this_inst_mem_effect
    }

    /// Computes immediate post-dominators on reachable blocks using a virtual
    /// exit node at index `n = self.blocks.len()`.
    /// Blocks that cannot reach any `Ret` (e.g. infinite loops) get `ipdom = n`.
    fn post_dominators(&self, reached: &[bool]) -> Vec<usize> {
        let block_count = self.blocks.len();
        let vexit = block_count;
        // Reverse adjacency: edges from `s` -> `b` (and `vexit` -> `b` for Ret blocks).
        let mut rsuccs: Vec<Vec<usize>> = vec![Vec::new(); block_count + 1];
        let mut rpreds: Vec<Vec<usize>> = vec![Vec::new(); block_count + 1];
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            match block.term {
                Some(Term::Ret) | None => {
                    rsuccs[vexit].push(index);
                    rpreds[index].push(vexit);
                }
                Some(Term::Br(t)) => {
                    rsuccs[t].push(index);
                    rpreds[index].push(t);
                }
                Some(Term::CondBr(_, t, f)) => {
                    rsuccs[t].push(index);
                    rpreds[index].push(t);
                    if f != t {
                        rsuccs[f].push(index);
                        rpreds[index].push(f);
                    }
                }
            }
        }
        // Reverse postorder on the reverse CFG starting from `vexit`.
        let mut visited = vec![false; block_count + 1];
        let mut post = Vec::new();
        let mut stack = vec![(vexit, 0usize)];
        visited[vexit] = true;
        while let Some(top) = stack.last_mut() {
            let (u, k) = *top;
            top.1 += 1;
            match rsuccs[u].get(k) {
                Some(&v) if !visited[v] => {
                    visited[v] = true;
                    stack.push((v, 0));
                }
                Some(_) => {}
                None => {
                    post.push(u);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let mut rpo = vec![usize::MAX; block_count + 1];
        for (index, &u) in post.iter().enumerate() {
            rpo[u] = index;
        }
        let mut ipdom = vec![usize::MAX; block_count + 1];
        ipdom[vexit] = vexit;
        let mut modified = true;
        while modified {
            modified = false;
            for &item in &post[1..] {
                let mut maximum = usize::MAX;
                for &this_item in &rpreds[item] {
                    if ipdom[this_item] == usize::MAX {
                        continue;
                    }
                    if maximum == usize::MAX {
                        maximum = this_item;
                        continue;
                    }
                    let (mut x, mut y) = (this_item, maximum);
                    while x != y {
                        while rpo[x] > rpo[y] {
                            x = ipdom[x];
                        }
                        while rpo[y] > rpo[x] {
                            y = ipdom[y];
                        }
                    }
                    maximum = x;
                }
                if ipdom[item] != maximum {
                    ipdom[item] = maximum;
                    modified = true;
                }
            }
        }
        for index in 0..block_count {
            if ipdom[index] == usize::MAX {
                ipdom[index] = vexit;
            }
        }
        ipdom
    }

    /// Finds natural loops from back-edges `latch -> header` where `header`
    /// dominates `latch`.
    fn d2_natural_loops(&self, tree: &Tree) -> Vec<NaturalLoop> {
        let mut by_header: HashMap<usize, Vec<usize>> = HashMap::default();
        for &item in &tree.order {
            for &this_item in successors(self.blocks[item].term).iter() {
                if tree.dominates(this_item, item) {
                    by_header.entry(this_item).or_default().push(item);
                }
            }
        }
        let mut headers: Vec<usize> = by_header.keys().copied().collect();
        headers.sort_by_key(|&this_header| tree.rpo[this_header]);
        let mut loops = Vec::with_capacity(headers.len());
        for header in headers {
            let latches = by_header.remove(&header).unwrap_or_default();
            let mut content = HashSet::default();
            content.insert(header);
            let mut workload = Vec::new();
            for &latch in &latches {
                if content.insert(latch) {
                    workload.push(latch);
                }
            }
            while let Some(u) = workload.pop() {
                for &item in &tree.preds[u] {
                    if content.insert(item) {
                        workload.push(item);
                    }
                }
            }
            let outside_predicates: Vec<usize> = tree.preds[header]
                .iter()
                .copied()
                .filter(|predicate| !content.contains(predicate))
                .collect();
            let preheader = match outside_predicates.as_slice() {
                [pre]
                    if tree.dominates(*pre, header)
                        && matches!(self.blocks[*pre].term, Some(Term::Br(h)) if h == header) =>
                {
                    Some(*pre)
                }
                _ => None,
            };
            loops.push(NaturalLoop {
                header,
                latches,
                body: content,
                preheader,
            });
        }
        loops
    }

    /// Conservative uniformity analysis for SSA values and basic blocks.
    fn uniformity(&self, tree: &Tree, context: &OptContext) -> Uniformity {
        self.uniformity_from(
            tree,
            context,
            &self.uniform_analysis(Scope::of_context(context)),
        )
    }

    fn uniformity_from(
        &self,
        tree: &Tree,
        context: &OptContext,
        unified: &UniformAnalysis,
    ) -> Uniformity {
        let n_blocks = self.blocks.len();
        let n_instructions = self.insts.len();
        let reached = self.reached();
        let ipdom = self.post_dominators(&reached);
        let loops = self.d2_natural_loops(tree);
        let vexit = n_blocks;

        // Single-wave thread groups make WaveUniform identical to GroupUniform.
        let threads_total = context
            .threads
            .map(|thread| {
                thread[0]
                    .saturating_mul(thread[1])
                    .saturating_mul(thread[2])
            })
            .unwrap_or(0);
        let guaranteed_wave = context
            .wave_size
            .unwrap_or(32)
            .min(context.host_wave.max(32));
        let single_wave_group =
            context.is_compute && threads_total > 0 && threads_total <= guaranteed_wave;

        let proven = |number: u32, level: Level| {
            !unified.reached(V::Inst(number)) || unified.level(V::Inst(number)) <= level
        };
        let mut value_group = vec![false; n_instructions];
        let mut value_wave = vec![false; n_instructions];
        let mut block_div_group = vec![false; n_blocks];
        let mut block_div_wave = vec![false; n_blocks];
        let mut block_ever_div_group = vec![false; n_blocks];
        let mut block_ever_div_wave = vec![false; n_blocks];

        let is_g = |value_group: &[bool], v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(instruction) => value_group[instruction as usize],
        };
        let is_w = |value_wave: &[bool], v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(instruction) => value_wave[instruction as usize],
        };

        // Fixed-point: start optimistic for blocks (`div = false`), refine values,
        // then mark blocks affected by non-uniform branches. Monotone: once a
        // block becomes divergent it stays divergent, and values are recomputed
        // conservatively from scratch each round.
        let mut settled = false;
        for _ in 0..8 {
            let mut next_g = vec![false; n_instructions];
            let mut next_w = vec![false; n_instructions];

            // Propagate value uniformity in RPO (up to 4 inner rounds for loops).
            for _ in 0..4 {
                let mut value_changed = false;
                for &item in &tree.order {
                    for &this_item in &self.blocks[item].phis {
                        let Op::Phi(inc) = &self.insts[this_item as usize].op else {
                            continue;
                        };
                        let g = !inc.is_empty()
                            && !block_div_group[item]
                            && inc.iter().all(|&(inner_item, origin)| {
                                !block_div_group[origin] && is_g(&next_g, inner_item)
                            });
                        let w = g
                            || (!inc.is_empty()
                                && !block_div_wave[item]
                                && inc.iter().all(|&(inner_item, origin)| {
                                    !block_div_wave[origin] && is_w(&next_w, inner_item)
                                }));
                        let g = (g || (single_wave_group && w)) && proven(this_item, Level::Group);
                        let w = w && proven(this_item, Level::Wave);
                        if next_g[this_item as usize] != g {
                            next_g[this_item as usize] = g;
                            value_changed = true;
                        }
                        if next_w[this_item as usize] != w {
                            next_w[this_item as usize] = w;
                            value_changed = true;
                        }
                    }
                    for &this_item in &self.blocks[item].body {
                        let (g, w) =
                            self.inst_uniformity(this_item, &next_g, &next_w, single_wave_group);
                        let (g, w) = (
                            g && proven(this_item, Level::Group),
                            w && proven(this_item, Level::Wave),
                        );
                        if next_g[this_item as usize] != g {
                            next_g[this_item as usize] = g;
                            value_changed = true;
                        }
                        if next_w[this_item as usize] != w {
                            next_w[this_item as usize] = w;
                            value_changed = true;
                        }
                    }
                }
                if !value_changed {
                    break;
                }
            }

            // Recompute divergent blocks from non-uniform branches.
            let mut next_div_g = vec![false; n_blocks];
            let mut next_div_w = vec![false; n_blocks];
            let mut next_ever_g = vec![false; n_blocks];
            let mut next_ever_w = vec![false; n_blocks];

            let mark_region = |div: &mut [bool], ever: &mut [bool], number: usize, stop: usize| {
                let mut stack: Vec<usize> = successors(self.blocks[number].term).to_vec();
                let mut seen_r = vec![false; n_blocks];
                while let Some(u) = stack.pop() {
                    if u == stop || seen_r[u] {
                        continue;
                    }
                    seen_r[u] = true;
                    div[u] = true;
                    for &item in successors(self.blocks[u].term).iter() {
                        if !seen_r[item] {
                            stack.push(item);
                        }
                    }
                }
                // `ever`: every block reachable from `d` after taking the divergent branch.
                let mut stack_e: Vec<usize> = successors(self.blocks[number].term).to_vec();
                while let Some(u) = stack_e.pop() {
                    if ever[u] {
                        continue;
                    }
                    ever[u] = true;
                    for &item in successors(self.blocks[u].term).iter() {
                        if !ever[item] {
                            stack_e.push(item);
                        }
                    }
                }
            };

            for &item in &tree.order {
                let Some(Term::CondBr(c, t, f)) = self.blocks[item].term else {
                    continue;
                };
                if t == f {
                    continue;
                }
                let stop = ipdom[item];
                if !is_g(&next_g, c) {
                    mark_region(&mut next_div_g, &mut next_ever_g, item, stop);
                }
                if !is_w(&next_w, c) {
                    mark_region(&mut next_div_w, &mut next_ever_w, item, stop);
                }
            }

            // Loops with any non-uniform latch or exiting branch mark the entire
            // loop body divergent (conservative against per-lane loop exits).
            for lp in &loops {
                let mut loop_div_g = false;
                let mut loop_div_w = false;
                for &item in &lp.body {
                    let Some(Term::CondBr(c, t, f)) = self.blocks[item].term else {
                        continue;
                    };
                    let exits_or_latches = !lp.body.contains(&t)
                        || !lp.body.contains(&f)
                        || lp.latches.contains(&item);
                    if exits_or_latches {
                        if !is_g(&next_g, c) || next_div_g[item] {
                            loop_div_g = true;
                        }
                        if !is_w(&next_w, c) || next_div_w[item] {
                            loop_div_w = true;
                        }
                    }
                }
                if loop_div_g {
                    for &item in &lp.body {
                        next_div_g[item] = true;
                        next_ever_g[item] = true;
                    }
                }
                if loop_div_w {
                    for &item in &lp.body {
                        next_div_w[item] = true;
                        next_ever_w[item] = true;
                    }
                }
            }
            let _ = vexit;

            let same = next_div_g == block_div_group
                && next_div_w == block_div_wave
                && next_g == value_group
                && next_w == value_wave;
            value_group = next_g;
            value_wave = next_w;
            block_div_group = next_div_g;
            block_div_wave = next_div_w;
            block_ever_div_group = next_ever_g;
            block_ever_div_wave = next_ever_w;
            if same {
                settled = true;
                break;
            }
        }
        if !settled {
            value_group.fill(false);
            value_wave.fill(false);
            for div in [
                &mut block_div_group,
                &mut block_div_wave,
                &mut block_ever_div_group,
                &mut block_ever_div_wave,
            ] {
                div.fill(true);
            }
        }

        #[cfg(test)]
        super::uniform_analysis::oracle::d2(self, context, &value_group, &value_wave);
        Uniformity {
            val_group: value_group,
            val_wave: value_wave,
            block_div_group,
            block_div_wave,
            block_ever_div_group,
            block_ever_div_wave,
        }
    }

    pub(super) fn is_host_table_handle(&self, h: V) -> bool {
        let V::Inst(instruction) = h else {
            return false;
        };
        let Op::Call(fa, a_arguments) = &self.insts[instruction as usize].op else {
            return false;
        };
        if self
            .funcs
            .get(*fa as usize)
            .is_none_or(|function| function.name != "dx.op.annotateHandle")
        {
            return false;
        }
        let Some(&V::Inst(this_instruction)) = a_arguments.get(1) else {
            return false;
        };
        let Op::Call(fb, b_arguments) = &self.insts[this_instruction as usize].op else {
            return false;
        };
        if self
            .funcs
            .get(*fb as usize)
            .is_none_or(|function| function.name != "dx.op.createHandleFromBinding")
        {
            return false;
        }
        let Some(&V::Const(bind)) = b_arguments.get(1) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
            return false;
        };
        let field = |number: usize| match self.consts[*fields.get(number)? as usize].1 {
            Const::Int(int) => Some(int as u64 & 0xffff_ffff),
            _ => None,
        };
        let tables = [SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES].map(u64::from);
        let is_root_table = field(0).is_some_and(|value| tables.contains(&value))
            && field(2) == Some(u64::from(ROOT_CBV_SPACE))
            && field(3) == Some(0);
        let is_uldc_cbv = matches!(
            field(2),
            Some(s) if s == u64::from(FLAT_TABLE_SPACE) || s == u64::from(PROMO_CBV_SPACE)
        ) && field(3) == Some(2);
        is_root_table || is_uldc_cbv
    }

    fn inst_uniformity(
        &self,
        number: u32,
        g: &[bool],
        w: &[bool],
        single_wave_group: bool,
    ) -> (bool, bool) {
        let is_g = |v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(instruction) => g[instruction as usize],
        };
        let is_w = |v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(instruction) => w[instruction as usize],
        };
        let all_g = |operation: &Op| {
            let mut succeeded = true;
            for_each_operand(operation, |v| succeeded &= is_g(v));
            succeeded
        };
        let all_w = |operation: &Op| {
            let mut succeeded = true;
            for_each_operand(operation, |v| succeeded &= is_w(v));
            succeeded
        };
        let operation = &self.insts[number as usize].op;
        let (ug, uw) = match operation {
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => (all_g(operation), all_w(operation)),
            Op::Load(load) if self.is_const_global_ptr(*load) => (is_g(*load), is_w(*load)),
            Op::Call(f, arguments) => {
                let name = self.dx_name(*f);
                let opcode = self.call_opcode(arguments);
                if (name.starts_with("groupId") && opcode == Some(DXOP_GROUP_ID))
                    || name == "waveGetLaneCount"
                {
                    (true, true)
                } else if (name.starts_with("cbufferLoadLegacy")
                    && arguments.len() == 3
                    && opcode == Some(DXOP_CBUFFER_LOAD_LEGACY))
                    || (name == "getDimensions" && opcode == Some(DXOP_GET_DIMENSIONS))
                    || (name == "createHandleFromBinding"
                        && opcode == Some(DXOP_CREATE_HANDLE_BINDING))
                    || (name == "createHandleFromHeap" && opcode == Some(DXOP_CREATE_HANDLE_HEAP))
                    || (name == "annotateHandle" && opcode == Some(DXOP_ANNOTATE_HANDLE))
                    || ((name.starts_with("unary")
                        || name.starts_with("binary")
                        || name.starts_with("tertiary")
                        || name.starts_with("quaternary")
                        || name.starts_with("legacyF")
                        || name.starts_with("dot")
                        || name == "makeDouble.f64"
                        || name == "splitDouble.f64"
                        || name.starts_with("isSpecialFloat"))
                        && self
                            .funcs
                            .get(*f as usize)
                            .is_some_and(|function| function.attr == Some(super::Attr::ReadNone)))
                {
                    (all_g(operation), all_w(operation))
                } else if name.starts_with("rawBufferLoad")
                    && arguments.len() >= 3
                    && opcode == Some(DXOP_RAW_BUFFER_LOAD)
                    && !self.is_uav_handle(arguments[1])
                    && !self.is_slot_memory_handle(arguments[1])
                {
                    // Read-only SRV load (`!is_uav_handle`) at a group-uniform handle and address
                    // is immutable across the entire dispatch and therefore group-uniform.
                    let g_ok = is_g(arguments[1]) && is_g(arguments[2]);
                    let w_ok = is_w(arguments[1]) && is_w(arguments[2]);
                    (g_ok, w_ok)
                } else if (name.starts_with("waveReadLaneFirst")
                    && arguments.len() == 2
                    && opcode == Some(DXOP_WAVE_READ_LANE_FIRST))
                    || (name == "waveActiveBallot" && opcode == Some(DXOP_WAVE_ACTIVE_BALLOT))
                    || (name == "waveAnyTrue" && opcode == Some(DXOP_WAVE_ANY_TRUE))
                    || (name.starts_with("waveActiveOp") && opcode == Some(DXOP_WAVE_ACTIVE_OP))
                    || (name.starts_with("waveActiveBit") && opcode == Some(DXOP_WAVE_ACTIVE_BIT))
                {
                    // Same across all active lanes of a wave (not necessarily across waves).
                    (false, true)
                } else if name.starts_with("waveReadLaneAt")
                    && arguments.len() == 3
                    && opcode == Some(DXOP_WAVE_READ_LANE_AT)
                {
                    (false, is_w(arguments[2]))
                } else {
                    (false, false)
                }
            }
            _ => (false, false),
        };
        (ug || (single_wave_group && uw), uw || ug)
    }

    /// Removes instructions flagged in `removed` or replaced in `repl`, and
    /// rewrites all remaining operands and branch conditions.
    fn apply_rewrites(&mut self, replacement: &[Option<V>], removed: &[bool]) {
        for block in &mut self.blocks {
            block.phis.retain(|&this_phis| {
                replacement[this_phis as usize].is_none() && !removed[this_phis as usize]
            });
            block.body.retain(|&this_body| {
                replacement[this_body as usize].is_none() && !removed[this_body as usize]
            });
            if let Some(Term::CondBr(c, t, f)) = block.term {
                block.term = Some(Term::CondBr(resolve(replacement, c), t, f));
            }
        }
        let (blocks, instructions) = (&self.blocks, &mut self.insts);
        for block in blocks {
            for &item in block.phis.iter().chain(&block.body) {
                map_operands(&mut instructions[item as usize].op, |v| {
                    resolve(replacement, v)
                });
            }
        }
    }

    // =========================================================================
    // Pass D2-1: BARRIER (bit 128)
    // =========================================================================
    pub(super) fn pass_barrier(&mut self, context: &OptContext) -> bool {
        if (!context.is_compute && !context.is_mesh) || self.blocks.is_empty() {
            return false;
        }
        let has_barrier = self.blocks.iter().any(|block| {
            block
                .body
                .iter()
                .any(|&this_body| self.barrier_mode(this_body).is_some())
        });
        if !has_barrier {
            return false;
        }
        let effects = self.effects();
        let tree = self.dominator_tree();
        let reached = self.reached();
        let summary = self.mem_summary(&reached, &effects);
        let unif = self.uniformity(&tree, context);

        let threads_total = context
            .threads
            .map(|thread| {
                thread[0]
                    .saturating_mul(thread[1])
                    .saturating_mul(thread[2])
            })
            .unwrap_or(0);
        let guaranteed_wave = context
            .wave_size
            .unwrap_or(32)
            .min(context.host_wave.max(32));
        let single_wave_group = threads_total > 0 && threads_total <= guaranteed_wave;

        let mut removed = vec![false; self.insts.len()];
        let mut modified = false;

        // Helper: true iff a UAV read `inst_idx` in block `b` is strictly
        // consumed by block `b`'s conditional branch terminator via strictly
        // data-dependent ALU/extract/cast/cmp ops inside `b`. Such a load must
        // retire (scoreboard wait) before any thread can leave block `b`, and
        // cannot be sunk past `b`'s terminator, so it cannot race WAR with a
        // UAV write after a barrier in a later block.
        let retired_by_block_condbr = |number: usize, instruction_index: u32| -> bool {
            let Some(Term::CondBr(V::Inst(condition), _, _)) = self.blocks[number].term else {
                return false;
            };
            let mut in_block = HashSet::default();
            for &bi in &self.blocks[number].body {
                in_block.insert(bi);
            }
            let mut workload = vec![condition];
            let mut visited = HashSet::default();
            visited.insert(condition);
            while let Some(current) = workload.pop() {
                if current == instruction_index {
                    return true;
                }
                if !in_block.contains(&current) {
                    continue;
                }
                let mut push_v = |v: V| {
                    if let V::Inst(instruction) = v
                        && visited.insert(instruction)
                    {
                        workload.push(instruction);
                    }
                };
                match &self.insts[current as usize].op {
                    Op::Extract(v, _) | Op::Cast(_, v) => push_v(*v),
                    Op::Cmp(_, first, b_operation) => {
                        push_v(*first);
                        push_v(*b_operation);
                    }
                    Op::Bin(op, first, b_operation, _)
                        if matches!(
                            op,
                            Bin::Add | Bin::Sub | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr
                        ) =>
                    {
                        push_v(*first);
                        push_v(*b_operation);
                    }
                    _ => {}
                }
            }
            false
        };

        // Forward-union reachability over the CFG: whether any UAV write (or
        // UAV atomic/ROV — NOT addrspace(3) LDS atomic!), LDS write, or
        // unretired UAV read can execute on ANY path from entry before reaching
        // each block/instruction.
        let n_blocks = self.blocks.len();
        let mut uav_in = vec![false; n_blocks];
        let mut uav_out = vec![false; n_blocks];
        let mut lds_in = vec![false; n_blocks];
        let mut lds_out = vec![false; n_blocks];
        let mut unret_read_in = vec![false; n_blocks];
        let mut unret_read_out = vec![false; n_blocks];
        let mut settled = false;
        for _ in 0..32 {
            let mut df_changed = false;
            for &item in &tree.order {
                let new_uav_in = tree.preds[item].iter().any(|&predicate| uav_out[predicate]);
                let new_lds_in = tree.preds[item].iter().any(|&predicate| lds_out[predicate]);
                let new_unret_in = tree.preds[item]
                    .iter()
                    .any(|&predicate| unret_read_out[predicate]);
                let mut current_uav = new_uav_in;
                let mut current_lds = new_lds_in;
                let mut current_unret = new_unret_in;
                for &this_item in &self.blocks[item].body {
                    let effective = self.inst_mem_effect(this_item, &effects);
                    current_uav |= effective.uav_write || effective.uav_atomic || effective.rov;
                    current_lds |= effective.lds_write;
                    if effective.uav_read && !retired_by_block_condbr(item, this_item) {
                        current_unret = true;
                    }
                }
                if new_uav_in != uav_in[item]
                    || current_uav != uav_out[item]
                    || new_lds_in != lds_in[item]
                    || current_lds != lds_out[item]
                    || new_unret_in != unret_read_in[item]
                    || current_unret != unret_read_out[item]
                {
                    uav_in[item] = new_uav_in;
                    uav_out[item] = current_uav;
                    lds_in[item] = new_lds_in;
                    lds_out[item] = current_lds;
                    unret_read_in[item] = new_unret_in;
                    unret_read_out[item] = current_unret;
                    df_changed = true;
                }
            }
            if !df_changed {
                settled = true;
                break;
            }
        }
        if !settled {
            uav_in.fill(true);
            lds_in.fill(true);
            unret_read_in.fill(true);
        }

        // Backward-union reachability over the CFG: whether any UAV read
        // (acquire fence) or UAV write (WAR fence) can execute on ANY path
        // strictly after a barrier to exit.
        let mut uav_rd_after_in = vec![false; n_blocks];
        let mut uav_rd_after_out = vec![false; n_blocks];
        let mut uav_wr_after_in = vec![false; n_blocks];
        let mut uav_wr_after_out = vec![false; n_blocks];
        let mut bwd_settled = false;
        for _ in 0..32 {
            let mut df_changed = false;
            for &item in tree.order.iter().rev() {
                let succs = successors(self.blocks[item].term);
                let new_rd_out = succs.into_iter().any(|&succ| uav_rd_after_in[succ]);
                let new_wr_out = succs.into_iter().any(|&succ| uav_wr_after_in[succ]);
                let mut current_rd = new_rd_out;
                let mut current_wr = new_wr_out;
                for &this_item in self.blocks[item].body.iter().rev() {
                    let effective = self.inst_mem_effect(this_item, &effects);
                    current_rd |= effective.uav_read || effective.uav_atomic || effective.rov;
                    current_wr |= effective.uav_write || effective.uav_atomic || effective.rov;
                }
                if new_rd_out != uav_rd_after_out[item]
                    || current_rd != uav_rd_after_in[item]
                    || new_wr_out != uav_wr_after_out[item]
                    || current_wr != uav_wr_after_in[item]
                {
                    uav_rd_after_out[item] = new_rd_out;
                    uav_rd_after_in[item] = current_rd;
                    uav_wr_after_out[item] = new_wr_out;
                    uav_wr_after_in[item] = current_wr;
                    df_changed = true;
                }
            }
            if !df_changed {
                bwd_settled = true;
                break;
            }
        }
        if !bwd_settled {
            uav_rd_after_out.fill(true);
            uav_wr_after_out.fill(true);
        }

        // Step 1: Classify individual barriers by resource-class necessity and
        // single-wave lockstep guarantee.
        for &item in &tree.order {
            let content = self.blocks[item].body.clone();
            // Precompute per-instruction suffix flags (strictly after `pos`).
            let mut rd_after = vec![false; content.len()];
            let mut wr_after = vec![false; content.len()];
            let mut suf_rd = uav_rd_after_out[item];
            let mut suf_wr = uav_wr_after_out[item];
            for position in (0..content.len()).rev() {
                rd_after[position] = suf_rd;
                wr_after[position] = suf_wr;
                let effective = self.inst_mem_effect(content[position], &effects);
                suf_rd |= effective.uav_read || effective.uav_atomic || effective.rov;
                suf_wr |= effective.uav_write || effective.uav_atomic || effective.rov;
            }
            let mut current_uav = uav_in[item];
            let mut current_lds = lds_in[item];
            // Inside the same block `b`, any UAV read before a barrier is not
            // yet retired by `b`'s terminator, so track it conservatively here.
            let mut current_unret = unret_read_in[item];
            for (position, i) in content.into_iter().enumerate() {
                let Some(mut chosen_mode) = self.barrier_mode(i) else {
                    let effective = self.inst_mem_effect(i, &effects);
                    current_uav |= effective.uav_write || effective.uav_atomic || effective.rov;
                    current_lds |= effective.lds_write;
                    current_unret |= effective.uav_read;
                    continue;
                };
                let initial = chosen_mode;
                // Strip fence bits for resource classes proven never written
                // on any path reaching this barrier.
                if !summary.has_lds_write || !current_lds {
                    chosen_mode &= !BARRIER_TGSM;
                }
                if !summary.has_rovs
                    && (!summary.has_uav_write || !current_uav)
                    && !rd_after[position]
                    && !(current_unret && wr_after[position])
                {
                    chosen_mode &= !(BARRIER_UAV_GLOBAL | BARRIER_UAV_GROUP);
                }
                // A pure compute shader with zero LDS writes, zero UAV writes, zero
                // ROVs, and zero other writes has no inter-thread data flow to sync.
                // (On mesh shaders, keep BARRIER_SYNC intact to preserve ordering
                // around `setMeshOutputCounts` while still stripping unused UAV/TGSM
                // memory fences and redundant adjacent/dominated barriers.)
                if context.is_compute
                    && !summary.has_lds_write
                    && !summary.has_uav_write
                    && !summary.has_rovs
                    && !summary.has_other_writes
                    && !unif.block_div_group[item]
                {
                    chosen_mode &= !BARRIER_SYNC;
                }
                // Single-wave group with zero prior divergence: host wave width
                // guarantees execution scope without a full group sync when no
                // cross-group UAV fence is requested.
                if context.is_compute
                    && single_wave_group
                    && !unif.block_ever_div_group[item]
                    && (chosen_mode & BARRIER_SYNC != 0)
                    && (chosen_mode & (BARRIER_UAV_GLOBAL | BARRIER_UAV_GROUP) == 0)
                    && !summary.has_rovs
                {
                    if threads_total == 1 {
                        chosen_mode &= !BARRIER_TGSM;
                    }
                    if chosen_mode & BARRIER_TGSM == 0 {
                        chosen_mode &= !BARRIER_SYNC;
                    }
                }

                // DXIL forbids `dx.op.barrier(80, BARRIER_SYNC)` with zero
                // memory-fence bits (`_g` or `_u`): if execution sync must
                // remain, keep the original memory-fence bits intact.
                if chosen_mode == BARRIER_SYNC {
                    chosen_mode = initial;
                }

                if chosen_mode == 0 {
                    removed[i as usize] = true;
                    modified = true;
                } else if chosen_mode != initial {
                    self.set_barrier_mode(i, chosen_mode);
                    modified = true;
                }
            }
        }

        // Step 2: Merge strictly adjacent barriers within the same block (with
        // zero intervening memory/effect/wave ops).
        for &item in &tree.order {
            let content = self.blocks[item].body.clone();
            let mut previous_bar: Option<(u32, u32)> = None;
            for this_item in content {
                if removed[this_item as usize] {
                    continue;
                }
                if let Some(chosen_mode) = self.barrier_mode(this_item) {
                    if let Some((previous_i, previous_mode)) = previous_bar {
                        let combined = previous_mode | chosen_mode;
                        if combined != previous_mode {
                            self.set_barrier_mode(previous_i, combined);
                        }
                        removed[this_item as usize] = true;
                        previous_bar = Some((previous_i, combined));
                        modified = true;
                    } else {
                        previous_bar = Some((this_item, chosen_mode));
                    }
                    continue;
                }
                // Any non-pure instruction breaks strict barrier adjacency.
                let is_pure = match &self.insts[this_item as usize].op {
                    Op::Bin(..)
                    | Op::Cast(..)
                    | Op::Cmp(..)
                    | Op::Select(..)
                    | Op::Extract(..)
                    | Op::Gep(..) => true,
                    Op::Load(load) => self.is_const_global_ptr(*load),
                    Op::Call(f, _) => effects[*f as usize] == Effect::Pure,
                    _ => false,
                };
                if !is_pure {
                    previous_bar = None;
                }
            }
        }

        // Step 3: Forward intersection dataflow over the CFG to eliminate
        // barriers dominated on ALL incoming paths by another barrier with no
        // intervening LDS/UAV/atomic/effect dependency. Loop-carried barriers
        // stay conservative because the loop back-edge kills available bits.
        let n_blocks = self.blocks.len();
        let all_bits = BARRIER_SYNC | BARRIER_UAV_GLOBAL | BARRIER_UAV_GROUP | BARRIER_TGSM;
        let mut avail_in = vec![0u32; n_blocks];
        let mut avail_out = vec![all_bits; n_blocks];
        avail_out[0] = 0;

        let step_instruction = |avail: u32, number: u32, removed: &[bool]| -> u32 {
            if removed[number as usize] {
                return avail;
            }
            if let Some(chosen_mode) = self.barrier_mode(number) {
                return avail | chosen_mode;
            }
            let effective = self.inst_mem_effect(number, &effects);
            if effective.lds_atomic
                || effective.uav_atomic
                || effective.rov
                || effective.other_write
            {
                return 0;
            }
            let mut following = avail;
            if effective.lds_read || effective.lds_write {
                following &= !(BARRIER_SYNC | BARRIER_TGSM);
            }
            if effective.uav_read || effective.uav_write {
                following &= !(BARRIER_SYNC | BARRIER_UAV_GLOBAL | BARRIER_UAV_GROUP);
            }
            following
        };

        let mut settled = false;
        for _ in 0..16 {
            let mut df_changed = false;
            for &item in &tree.order {
                let new_in = if item == 0 || tree.preds[item].is_empty() {
                    0
                } else {
                    tree.preds[item]
                        .iter()
                        .fold(all_bits, |accumulated, &p| accumulated & avail_out[p])
                };
                let mut current = new_in;
                for &this_item in &self.blocks[item].body {
                    current = step_instruction(current, this_item, &removed);
                }
                if new_in != avail_in[item] || current != avail_out[item] {
                    avail_in[item] = new_in;
                    avail_out[item] = current;
                    df_changed = true;
                }
            }
            if !df_changed {
                settled = true;
                break;
            }
        }
        if !settled {
            avail_in.fill(0);
        }

        for &item in &tree.order {
            // Keep divergent blocks conservative.
            if unif.block_div_group[item] {
                continue;
            }
            let mut current = avail_in[item];
            let content = self.blocks[item].body.clone();
            for this_item in content {
                if removed[this_item as usize] {
                    continue;
                }
                if let Some(chosen_mode) = self.barrier_mode(this_item) {
                    let needed = chosen_mode & !current;
                    if needed == 0 {
                        removed[this_item as usize] = true;
                        modified = true;
                        continue;
                    }
                    current |= chosen_mode;
                } else {
                    current = step_instruction(current, this_item, &removed);
                }
            }
        }

        if modified {
            let replacement = vec![None; self.insts.len()];
            self.apply_rewrites(&replacement, &removed);
        }
        modified
    }

    // =========================================================================
    // Pass D2-2: LDSRANGE (bit 256)
    // =========================================================================
    pub(super) fn pass_ldsrange(&mut self, context: &OptContext) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let n_instructions = self.insts.len();
        let mut replacement: Vec<Option<V>> = vec![None; n_instructions];
        let mut modified = false;

        let threads = context.threads;
        let maximum_wave = context
            .wave_size
            .unwrap_or(context.host_wave.max(32))
            .max(32) as u64;

        // Scoped ranges for SSA instructions during dominator-tree walk.
        let mut spans: HashMap<V, URange> = HashMap::default();
        let yes = self.bool(true);
        let no = self.bool(false);

        enum Step {
            Enter(usize),
            Leave(Vec<(V, Option<URange>)>),
        }
        let mut steps = vec![Step::Enter(0)];

        while let Some(step) = steps.pop() {
            let second = match step {
                Step::Enter(enter) => enter,
                Step::Leave(undo) => {
                    for (v, previous) in undo.into_iter().rev() {
                        match previous {
                            Some(this_previous) => {
                                spans.insert(v, this_previous);
                            }
                            None => {
                                spans.remove(&v);
                            }
                        }
                    }
                    continue;
                }
            };

            let mut undo: Vec<(V, Option<URange>)> = Vec::new();

            // Dominator branch-condition refinement: single predecessor with CondBr.
            if let [p] = tree.preds[second][..]
                && let Some(Term::CondBr(c, t, f)) = self.blocks[p].term
                && t != f
            {
                self.refine_from_cond(c, second == t, &mut spans, &mut undo, 4);
            }

            let mut set_range = |spans: &mut HashMap<V, URange>, v: V, u_range: URange| {
                let previous = spans.insert(v, u_range);
                undo.push((v, previous));
            };

            // Phis: union incoming ranges when all incoming values already have
            // known ranges (acyclic joins); loop phis stay full-width unless
            // refined by a dominating guard.
            let phis = self.blocks[second].phis.clone();
            for item in phis {
                let Some(bit_pattern) = self.int_bits(self.insts[item as usize].ty) else {
                    continue;
                };
                let Op::Phi(inc) = &self.insts[item as usize].op else {
                    continue;
                };
                let mut accumulated: Option<URange> = None;
                let mut all_known = !inc.is_empty();
                for &(this_item, _) in inc {
                    let resolve_result = resolve(&replacement, this_item);
                    if let Some(r) = self.range_of(resolve_result, &spans) {
                        accumulated = Some(match accumulated {
                            None => r,
                            Some(this_acc) => this_acc.union(r),
                        });
                    } else {
                        all_known = false;
                        break;
                    }
                }
                let r = if all_known {
                    accumulated.unwrap_or_else(|| URange::full(bit_pattern))
                } else {
                    self.counted_range(item, second, bit_pattern)
                        .unwrap_or_else(|| URange::full(bit_pattern))
                };
                set_range(&mut spans, V::Inst(item), r);
            }

            let content = self.blocks[second].body.clone();
            for item in content {
                let instruction_ty = self.insts[item as usize].ty;
                let operation = self.insts[item as usize].op.clone();
                match operation {
                    Op::Cmp(p, first, b_value) if (pred::EQ..=pred::IULE).contains(&p) => {
                        let (first, b_value) =
                            (resolve(&replacement, first), resolve(&replacement, b_value));
                        if let (Some(ra), Some(rb)) =
                            (self.range_of(first, &spans), self.range_of(b_value, &spans))
                            && let Some(holds) = eval_ucmp_range(p, ra, rb)
                        {
                            replacement[item as usize] = Some(if holds { yes } else { no });
                            modified = true;
                            continue;
                        }
                    }
                    Op::Call(f, ref arguments)
                        if self.dx_name(f) == "binary.i32" && arguments.len() == 3 =>
                    {
                        let opcode = self.call_opcode(arguments);
                        let resolve_result = resolve(&replacement, arguments[1]);
                        let b_value = resolve(&replacement, arguments[2]);
                        if let (Some(ra), Some(rb)) = (
                            self.range_of(resolve_result, &spans),
                            self.range_of(b_value, &spans),
                        ) {
                            if opcode == Some(DXOP_UMIN) {
                                if ra.hi <= rb.lo {
                                    replacement[item as usize] = Some(resolve_result);
                                    modified = true;
                                    continue;
                                }
                                if rb.hi <= ra.lo {
                                    replacement[item as usize] = Some(b_value);
                                    modified = true;
                                    continue;
                                }
                            } else if opcode == Some(DXOP_UMAX) {
                                if ra.lo >= rb.hi {
                                    replacement[item as usize] = Some(resolve_result);
                                    modified = true;
                                    continue;
                                }
                                if rb.lo >= ra.hi {
                                    replacement[item as usize] = Some(b_value);
                                    modified = true;
                                    continue;
                                }
                            }
                        }
                    }
                    _ => {}
                }

                if let Some(bit_pattern) = self.int_bits(instruction_ty) {
                    let call_result = self.compute_inst_range(
                        item,
                        bit_pattern,
                        &replacement,
                        &spans,
                        threads,
                        maximum_wave,
                    );
                    set_range(&mut spans, V::Inst(item), call_result);
                }
            }

            steps.push(Step::Leave(undo));
            for &item in tree.children[second].iter().rev() {
                steps.push(Step::Enter(item));
            }
        }

        if modified {
            let removed = vec![false; n_instructions];
            self.apply_rewrites(&replacement, &removed);
        }
        modified
    }

    fn counted_range(&self, number: u32, header: usize, bit_pattern: u32) -> Option<URange> {
        let Op::Phi(inc) = &self.insts[number as usize].op else {
            return None;
        };
        let &[x, y] = &inc[..] else {
            return None;
        };
        [(x, y), (y, x)]
            .into_iter()
            .find_map(|((begin, _), (following, latch))| {
                let (_, first) = self.int_k(begin)?;
                let V::Inst(instruction) = following else {
                    return None;
                };
                let Op::Bin(Bin::Add, a, k, _) = self.insts[instruction as usize].op else {
                    return None;
                };
                let step = if a == V::Inst(number) {
                    self.int_k(k)?.1
                } else if k == V::Inst(number) {
                    self.int_k(a)?.1
                } else {
                    return None;
                };
                let Some(Term::CondBr(V::Inst(c), claimed, not_taken)) = self.blocks[latch].term
                else {
                    return None;
                };
                let Op::Cmp(pr, l, r) = self.insts[c as usize].op else {
                    return None;
                };
                let (_, finish) = self.int_k(r)?;
                let leaves_when = match pr {
                    pred::EQ => true,
                    pred::NE => false,
                    _ => return None,
                };
                let (leaves, stays) = if leaves_when {
                    (claimed, not_taken)
                } else {
                    (not_taken, claimed)
                };
                let counts = l == following
                    && stays == header
                    && leaves != header
                    && step > 0
                    && finish > first
                    && (finish - first).is_multiple_of(step);
                counts.then(|| URange::interval(bit_pattern, first, finish - step))
            })
    }

    fn range_of(&self, v: V, spans: &HashMap<V, URange>) -> Option<URange> {
        if let Some((bit_pattern, k)) = self.int_k(v) {
            return Some(URange::constant(bit_pattern, k));
        }
        spans.get(&v).copied()
    }

    fn refine_from_cond(
        &self,
        condition: V,
        holds: bool,
        spans: &mut HashMap<V, URange>,
        undo: &mut Vec<(V, Option<URange>)>,
        depth: u32,
    ) {
        if depth == 0 {
            return;
        }
        let V::Inst(instruction) = condition else {
            return;
        };
        match self.insts[instruction as usize].op {
            Op::Bin(Bin::And, left, right, _) if holds => {
                self.refine_from_cond(left, true, spans, undo, depth - 1);
                self.refine_from_cond(right, true, spans, undo, depth - 1);
            }
            Op::Bin(Bin::Or, left, right, _) if !holds => {
                self.refine_from_cond(left, false, spans, undo, depth - 1);
                self.refine_from_cond(right, false, spans, undo, depth - 1);
            }
            Op::Cmp(p, left, right) if (pred::EQ..=pred::IULE).contains(&p) => {
                let effective_p = if holds { p } else { invert_ucmp(p) };
                let (variable, k_bits, k, predicate_effective) =
                    match (self.int_k(left), self.int_k(right)) {
                        (None, Some((bit_pattern, k))) => (left, bit_pattern, k, effective_p),
                        (Some((bit_pattern, k)), None) => {
                            (right, bit_pattern, k, swap_ucmp(effective_p))
                        }
                        _ => return,
                    };
                let current = self
                    .range_of(variable, spans)
                    .unwrap_or_else(|| URange::full(k_bits));
                let refined = match predicate_effective {
                    pred::IULT if k > 0 => current.intersect(URange::interval(k_bits, 0, k - 1)),
                    pred::IULE => current.intersect(URange::interval(k_bits, 0, k)),
                    pred::IUGE => current.intersect(URange::interval(k_bits, k, mask(k_bits))),
                    pred::IUGT if k < mask(k_bits) => {
                        current.intersect(URange::interval(k_bits, k + 1, mask(k_bits)))
                    }
                    pred::EQ => current.intersect(URange::constant(k_bits, k)),
                    _ => None,
                };
                if let Some(nr) = refined
                    && nr != current
                {
                    let previous = spans.insert(variable, nr);
                    undo.push((variable, previous));
                }
            }
            _ => {}
        }
    }

    fn compute_inst_range(
        &self,
        number: u32,
        bit_pattern: u32,
        replacement: &[Option<V>],
        spans: &HashMap<V, URange>,
        threads: Option<[u32; 3]>,
        maximum_wave: u64,
    ) -> URange {
        let full = URange::full(bit_pattern);
        let get = |v: V| -> URange {
            let resolve_result = resolve(replacement, v);
            self.range_of(resolve_result, spans).unwrap_or_else(|| {
                URange::full(
                    self.int_bits(self.type_of(resolve_result))
                        .unwrap_or(bit_pattern),
                )
            })
        };
        let mask_result = mask(bit_pattern);
        match &self.insts[number as usize].op {
            Op::Bin(operation, left, right, _) => {
                let (ra, rb) = (get(*left), get(*right));
                match operation {
                    Bin::Add => {
                        if u128::from(ra.hi) + u128::from(rb.hi) <= u128::from(mask_result) {
                            URange::interval(bit_pattern, ra.lo + rb.lo, ra.hi + rb.hi)
                        } else {
                            full
                        }
                    }
                    Bin::Sub => {
                        if ra.lo >= rb.hi {
                            URange::interval(bit_pattern, ra.lo - rb.hi, ra.hi - rb.lo)
                        } else {
                            full
                        }
                    }
                    Bin::Mul => {
                        if u128::from(ra.hi) * u128::from(rb.hi) <= u128::from(mask_result) {
                            URange::interval(bit_pattern, ra.lo * rb.lo, ra.hi * rb.hi)
                        } else {
                            full
                        }
                    }
                    Bin::And => {
                        let kz = (ra.known_zeros | rb.known_zeros) & mask_result;
                        let ko = ra.known_ones & rb.known_ones & mask_result;
                        let maximum_by_bits = mask_result & !kz;
                        let high = ra.hi.min(rb.hi).min(maximum_by_bits);
                        let low = ko.min(high);
                        URange {
                            bits: bit_pattern,
                            lo: low,
                            hi: high,
                            known_zeros: kz | known_zeros_from_hi(bit_pattern, high),
                            known_ones: ko,
                        }
                    }
                    Bin::Or => {
                        let position_a = mask_result & !ra.known_zeros;
                        let position_b = mask_result & !rb.known_zeros;
                        if (position_a & position_b) == 0 {
                            // Disjoint bits: exact sum!
                            URange {
                                bits: bit_pattern,
                                lo: ra.lo + rb.lo,
                                hi: (ra.hi + rb.hi).min(mask_result),
                                known_zeros: (ra.known_zeros & rb.known_zeros) & mask_result,
                                known_ones: (ra.known_ones | rb.known_ones) & mask_result,
                            }
                        } else {
                            let kz = (ra.known_zeros & rb.known_zeros) & mask_result;
                            let ko = (ra.known_ones | rb.known_ones) & mask_result;
                            let high = (mask_result & !kz).min(mask_result);
                            let low = ra.lo.max(rb.lo).max(ko).min(high);
                            URange {
                                bits: bit_pattern,
                                lo: low,
                                hi: high,
                                known_zeros: kz,
                                known_ones: ko,
                            }
                        }
                    }
                    Bin::Shl => {
                        if rb.lo == rb.hi && rb.lo < u64::from(bit_pattern) {
                            let s = rb.lo as u32;
                            if (u128::from(ra.hi) << s) <= u128::from(mask_result) {
                                let low = ra.lo << s;
                                let high = ra.hi << s;
                                let low_zeros = if s == 0 { 0 } else { (1u64 << s) - 1 };
                                URange {
                                    bits: bit_pattern,
                                    lo: low,
                                    hi: high,
                                    known_zeros: ((ra.known_zeros << s)
                                        | low_zeros
                                        | known_zeros_from_hi(bit_pattern, high))
                                        & mask_result,
                                    known_ones: (ra.known_ones << s) & mask_result,
                                }
                            } else {
                                let low_zeros = if s == 0 { 0 } else { (1u64 << s) - 1 };
                                URange {
                                    bits: bit_pattern,
                                    lo: 0,
                                    hi: mask_result & !low_zeros,
                                    known_zeros: ((ra.known_zeros << s) | low_zeros) & mask_result,
                                    known_ones: (ra.known_ones << s) & mask_result,
                                }
                            }
                        } else {
                            full
                        }
                    }
                    Bin::LShr => {
                        if rb.lo == rb.hi && rb.lo < u64::from(bit_pattern) {
                            let s = rb.lo as u32;
                            let low = ra.lo >> s;
                            let high = ra.hi >> s;
                            let high_zeros = mask_result & !(mask_result >> s);
                            URange {
                                bits: bit_pattern,
                                lo: low,
                                hi: high,
                                known_zeros: ((ra.known_zeros >> s)
                                    | high_zeros
                                    | known_zeros_from_hi(bit_pattern, high))
                                    & mask_result,
                                known_ones: (ra.known_ones >> s) & mask_result,
                            }
                        } else {
                            URange::interval(bit_pattern, 0, ra.hi)
                        }
                    }
                    Bin::UDiv if rb.lo >= 1 => {
                        URange::interval(bit_pattern, ra.lo / rb.hi, ra.hi / rb.lo)
                    }
                    Bin::URem if rb.lo >= 1 => {
                        URange::interval(bit_pattern, 0, ra.hi.min(rb.hi.saturating_sub(1)))
                    }
                    _ => full,
                }
            }
            Op::Cast(Cast::ZExt, x) => {
                let rx = get(*x);
                URange::interval(bit_pattern, rx.lo, rx.hi)
            }
            Op::Cast(Cast::Trunc, x) => {
                let rx = get(*x);
                if rx.hi <= mask_result {
                    URange::interval(bit_pattern, rx.lo, rx.hi)
                } else {
                    full
                }
            }
            Op::Select(c, t, f) => {
                let mut rt = get(*t);
                let mut rf = get(*f);
                // Recognize inline bounds-clamp select: `select (x < K), x, fallback`.
                let resolve_result = resolve(replacement, *c);
                let (t_r, f_r) = (resolve(replacement, *t), resolve(replacement, *f));
                if let V::Inst(instruction) = resolve_result
                    && let Op::Cmp(p, ca, cb) = self.insts[instruction as usize].op
                    && (pred::IUGT..=pred::IULE).contains(&p)
                    && let Some((_, k)) = self.int_k(cb)
                {
                    if ca == t_r {
                        if p == pred::IULT && k > 0 {
                            rt.hi = rt.hi.min(k - 1);
                            rt.lo = rt.lo.min(rt.hi);
                        } else if p == pred::IULE {
                            rt.hi = rt.hi.min(k);
                            rt.lo = rt.lo.min(rt.hi);
                        }
                    }
                    if ca == f_r {
                        if p == pred::IUGE && k > 0 {
                            rf.hi = rf.hi.min(k - 1);
                            rf.lo = rf.lo.min(rf.hi);
                        } else if p == pred::IUGT {
                            rf.hi = rf.hi.min(k);
                            rf.lo = rf.lo.min(rf.hi);
                        }
                    }
                }
                rt.union(rf)
            }
            Op::Call(f, arguments) => {
                let name = self.dx_name(*f);
                let opcode = self.call_opcode(arguments);
                if name == "flattenedThreadIdInGroup.i32" && opcode == Some(DXOP_FLATTENED_TID) {
                    if let Some(this_threads) = threads {
                        let total = u64::from(this_threads[0])
                            * u64::from(this_threads[1])
                            * u64::from(this_threads[2]);
                        if total >= 1 {
                            return URange::interval(bit_pattern, 0, (total - 1).min(mask_result));
                        }
                    }
                } else if name == "threadIdInGroup.i32"
                    && opcode == Some(DXOP_THREAD_ID_IN_GROUP)
                    && let Some(this_threads) = threads
                    && let Some((_, comp)) =
                        arguments.get(1).and_then(|&argument| self.int_k(argument))
                    && (comp as usize) < 3
                {
                    let dimension = u64::from(this_threads[comp as usize]);
                    if dimension >= 1 {
                        return URange::interval(bit_pattern, 0, (dimension - 1).min(mask_result));
                    }
                } else if name == "waveGetLaneIndex" && opcode == Some(DXOP_WAVE_LANE_INDEX) {
                    return URange::interval(
                        bit_pattern,
                        0,
                        maximum_wave.saturating_sub(1).min(mask_result),
                    );
                } else if name == "binary.i32" && arguments.len() == 3 {
                    let ra = get(arguments[1]);
                    let rb = get(arguments[2]);
                    if opcode == Some(DXOP_UMIN) {
                        return URange::interval(bit_pattern, ra.lo.min(rb.lo), ra.hi.min(rb.hi));
                    }
                    if opcode == Some(DXOP_UMAX) {
                        return URange::interval(bit_pattern, ra.lo.max(rb.lo), ra.hi.max(rb.hi));
                    }
                } else if name == "unaryBits.i32"
                    && arguments.len() == 2
                    && opcode == Some(DXOP_COUNTBITS)
                {
                    return URange::interval(bit_pattern, 0, 32);
                }
                full
            }
            _ => full,
        }
    }

    // =========================================================================
    // Pass D2-3: WAVESPLIT (bit 512)
    // =========================================================================
    pub(super) fn pass_wavesplit(&mut self, context: &OptContext) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let unified = self.uniform_analysis(Scope::of_context(context));
        let unif = self.uniformity_from(&tree, context, &unified);
        let n_instructions = self.insts.len();
        let mut replacement: Vec<Option<V>> = vec![None; n_instructions];
        let mut substituted: Vec<u32> = Vec::new();
        let mut removed = vec![false; n_instructions];
        let mut modified = false;

        let threads_total = context
            .threads
            .map(|thread| {
                thread[0]
                    .saturating_mul(thread[1])
                    .saturating_mul(thread[2])
            })
            .unwrap_or(0);
        // Exact known full-wave mask when every lane in the wave is active:
        // only when host wave size is unambiguously known and divides group size.
        let full_wave_dwords: Option<(u32, u32)> = if context.is_compute && threads_total > 0 {
            if (context.wave_size == Some(32)
                || (context.wave_size.is_none() && context.host_wave == 32))
                && threads_total.is_multiple_of(32)
            {
                Some((u32::MAX, 0))
            } else if context.wave_size == Some(64)
                && context.host_wave >= 64
                && threads_total.is_multiple_of(64)
            {
                Some((u32::MAX, u32::MAX))
            } else {
                None
            }
        } else {
            None
        };

        let is_wave_unif = |v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(instruction) => unif.val_wave[instruction as usize],
        };
        let is_group_unif = |v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(instruction) => unif.val_group[instruction as usize],
        };

        // Step 1: Specialize wave intrinsics on proven WaveUniform operands.
        // Track uniform ballot folds (ballot_inst -> (pred, d0, d1)) so downstream
        // `Extract(ballot, k)` instructions fold without creating invalid aggregates.
        let mut ballot_zero: HashSet<u32> = HashSet::default();
        let mut ballot_full: HashMap<u32, (V, u32, u32)> = HashMap::default();
        let mut ballot_from_live: HashMap<u32, (V, V)> = HashMap::default();

        for &item in &tree.order {
            let mut live_true_ballot: Option<V> = None;
            let content = self.blocks[item].body.clone();
            for this_item in content {
                let operation = self.insts[this_item as usize].op.clone();
                match operation {
                    Op::Call(f, args) => {
                        let name = self.dx_name(f);
                        let opcode = self.call_opcode(&args);
                        // Specialize uniform wave intrinsics:
                        // readfirstlane / readLaneAt / waveAnyTrue / AND|OR / MIN|MAX of uniform -> uniform.
                        if (name.starts_with("waveReadLaneFirst")
                            && args.len() == 2
                            && opcode == Some(DXOP_WAVE_READ_LANE_FIRST))
                            || (name.starts_with("waveReadLaneAt")
                                && args.len() == 3
                                && opcode == Some(DXOP_WAVE_READ_LANE_AT))
                            || (name == "waveAnyTrue"
                                && args.len() == 2
                                && opcode == Some(DXOP_WAVE_ANY_TRUE))
                            || (name.starts_with("waveActiveBit")
                                && args.len() == 3
                                && opcode == Some(DXOP_WAVE_ACTIVE_BIT)
                                && matches!(self.int_k(args[2]), Some((_, 0 | 1))))
                            || (name.starts_with("waveActiveOp")
                                && args.len() == 4
                                && opcode == Some(DXOP_WAVE_ACTIVE_OP)
                                && matches!(self.int_k(args[2]), Some((_, 2 | 3))))
                        {
                            let x = resolve(&replacement, args[1]);
                            if is_wave_unif(x) {
                                replacement[this_item as usize] = Some(x);
                                substituted.push(this_item);
                                modified = true;
                            }
                        }
                        // waveActiveBallot(pred) specialization
                        else if name == "waveActiveBallot"
                            && args.len() == 2
                            && opcode == Some(DXOP_WAVE_ACTIVE_BALLOT)
                        {
                            let resolve_result = resolve(&replacement, args[1]);
                            if self.int_k(resolve_result).is_some_and(|(_, k)| k == 0) {
                                ballot_zero.insert(this_item);
                            } else if is_wave_unif(resolve_result)
                                && unified.resolves_at(&replacement, args[1], item, Level::Wave)
                            {
                                if !unif.block_ever_div_wave[item]
                                    && let Some((d0, d1)) = full_wave_dwords
                                {
                                    ballot_full.insert(this_item, (resolve_result, d0, d1));
                                } else if self.int_k(resolve_result).is_some_and(|(_, k)| k != 0) {
                                    live_true_ballot = Some(V::Inst(this_item));
                                } else if let Some(live_b) = live_true_ballot {
                                    ballot_from_live.insert(this_item, (resolve_result, live_b));
                                }
                            }
                        }
                    }
                    Op::Extract(agg, lane) => {
                        let agg = resolve(&replacement, agg);
                        if let V::Inst(instruction) = agg {
                            if ballot_zero.contains(&instruction) {
                                let z = self.i32(0);
                                replacement[this_item as usize] = Some(z);
                                modified = true;
                            } else if let Some(&(p, d0, d1)) = ballot_full.get(&instruction) {
                                let mask_word = match lane {
                                    0 => d0,
                                    1 => d1,
                                    _ => 0,
                                };
                                if mask_word == 0 {
                                    let z = self.i32(0);
                                    replacement[this_item as usize] = Some(z);
                                    modified = true;
                                } else if self.int_k(p).is_some_and(|(_, k)| k != 0) {
                                    let i32_result = self.i32(mask_word);
                                    replacement[this_item as usize] = Some(i32_result);
                                    modified = true;
                                } else {
                                    let i32_result = self.i32(mask_word);
                                    let z = self.i32(0);
                                    self.insts[this_item as usize].op =
                                        Op::Select(p, i32_result, z);
                                    modified = true;
                                }
                            } else if let Some(&(p, live_b)) = ballot_from_live.get(&instruction) {
                                // Replace `Extract(ballot(u), lane)` in place using `live_b`:
                                // materialize `Extract(live_b, lane)` right before `i` via
                                // a new instruction inserted at `i`? Even simpler: keep `i`
                                // only if we can insert cleanly; do that in a block rewrite pass.
                                let _ = (p, live_b);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        // Handle `ballot_from_live` extractions by inserting `Extract(live_b, lane)` +
        // `Select(p, extracted, 0)` cleanly at the exact position of the original Extract.
        if !ballot_from_live.is_empty() {
            for &item in &tree.order {
                let old_body = mem::take(&mut self.blocks[item].body);
                let mut new_body = Vec::with_capacity(old_body.len());
                for this_item in old_body {
                    if let Op::Extract(agg, lane) = self.insts[this_item as usize].op
                        && let V::Inst(instruction) = resolve(&replacement, agg)
                        && let Some(&(p, live_b)) = ballot_from_live.get(&instruction)
                    {
                        let type_id = self.insts[this_item as usize].ty;
                        let ext_id = self.insts.len() as u32;
                        self.insts.push(Inst {
                            ty: type_id,
                            op: Op::Extract(live_b, lane),
                        });
                        replacement.push(None);
                        removed.push(false);
                        let z = self.i32(0);
                        self.insts[this_item as usize].op = Op::Select(p, V::Inst(ext_id), z);
                        new_body.push(ext_id);
                        new_body.push(this_item);
                        modified = true;
                        continue;
                    }
                    new_body.push(this_item);
                }
                self.blocks[item].body = new_body;
            }
        }

        // Step 2: Eliminate wave64 split-wave LDS cross-half exchange sequences
        // (`exchange_halves`) when the exchanged value `mine` is proven
        // `GroupUniform` and the block is group-uniformly reached (`!div_group`).
        //
        // Exact pattern emitted by `lower.rs::exchange_halves`:
        //   store(lds[pair + half], mine)        where pair is internal exchange slot (>= title_lds_dwords)
        //   barrier(SYNC | TGSM)                 (mode == 9)
        //   lo = load(lds[pair])
        //   hi = load(lds[pair + 1])
        //   barrier(SYNC | TGSM)                 (mode == 9)
        if context.is_compute && context.total_lds_dwords > context.title_lds_dwords {
            for &item in &tree.order {
                if unif.block_div_group[item] {
                    continue;
                }
                let content = self.blocks[item].body.clone();
                let mut position = 0usize;
                while position < content.len() {
                    let st_i = content[position];
                    let Op::Store(st_pointer, mine_raw) = self.insts[st_i as usize].op else {
                        position += 1;
                        continue;
                    };
                    let mine = resolve(&replacement, mine_raw);
                    if !self.is_lds_ptr(st_pointer)
                        || !is_group_unif(mine)
                        || !unified.resolves_at(&replacement, mine_raw, item, Level::Group)
                    {
                        position += 1;
                        continue;
                    }
                    let Some(pair_value) =
                        self.exchange_store_pair(st_pointer, context.title_lds_dwords)
                    else {
                        position += 1;
                        continue;
                    };
                    // Scan forward within the same block for:
                    //   bar1 (mode 9), load lo (pair_val), load hi (pair_val + 1), bar2 (mode 9)
                    // with only pure GEPs / Adds / Constants in between.
                    let mut k = position + 1;
                    let mut bar1 = None;
                    let mut low_load = None;
                    let mut high_load = None;
                    let mut bar2 = None;
                    let mut aborted = false;
                    while k < content.len() && k <= position + 16 {
                        let cur = content[k];
                        if removed[cur as usize] {
                            k += 1;
                            continue;
                        }
                        if let Some(m) = self.barrier_mode(cur) {
                            if m == (BARRIER_SYNC | BARRIER_TGSM) {
                                if bar1.is_none() {
                                    bar1 = Some(cur);
                                } else if low_load.is_some() && high_load.is_some() {
                                    bar2 = Some(cur);
                                    break;
                                } else {
                                    aborted = true;
                                    break;
                                }
                            } else {
                                aborted = true;
                                break;
                            }
                        } else if let Op::Load(load) = self.insts[cur as usize].op {
                            if bar1.is_some() && self.is_lds_ptr(load) {
                                if low_load.is_none()
                                    && self.lds_gep_index(load) == Some(pair_value)
                                {
                                    low_load = Some(cur);
                                } else if high_load.is_none()
                                    && self.is_index_plus_one(self.lds_gep_index(load), pair_value)
                                {
                                    high_load = Some(cur);
                                } else {
                                    aborted = true;
                                    break;
                                }
                            } else {
                                aborted = true;
                                break;
                            }
                        } else if matches!(
                            self.insts[cur as usize].op,
                            Op::Gep(..) | Op::Bin(Bin::Add, ..)
                        ) {
                            // Pure address math for the exchange loads.
                        } else {
                            aborted = true;
                            break;
                        }
                        k += 1;
                    }
                    if !aborted
                        && let (Some(b1), Some(low), Some(high), Some(b2)) =
                            (bar1, low_load, high_load, bar2)
                    {
                        replacement[low as usize] = Some(mine);
                        replacement[high as usize] = Some(mine);
                        removed[st_i as usize] = true;
                        removed[b1 as usize] = true;
                        removed[b2 as usize] = true;
                        modified = true;
                        position = k + 1;
                        continue;
                    }
                    position += 1;
                }
            }
        }

        if modified {
            unified.keep_uniform_substitutions(&mut replacement, &substituted);
            self.apply_rewrites(&replacement, &removed);
        }
        modified
    }

    pub(super) fn lds_gep_index(&self, pointer: V) -> Option<V> {
        let V::Inst(instruction) = pointer else {
            return None;
        };
        let Op::Gep(_, base, index) = &self.insts[instruction as usize].op else {
            return None;
        };
        if !self.is_lds_ptr(*base) || index.len() != 2 {
            return None;
        }
        Some(index[1])
    }

    /// Checks whether `st_ptr` is `gep(lds, 0, add(pair, half))` where `pair`
    /// is derived from a constant slot `>= title_lds_dwords`.
    fn exchange_store_pair(&self, st_pointer: V, title_lds_dwords: u32) -> Option<V> {
        let index = self.lds_gep_index(st_pointer)?;
        let V::Inst(add_i) = index else { return None };
        let Op::Bin(Bin::Add, left, right, _) = self.insts[add_i as usize].op else {
            return None;
        };
        let is_internal_pair = |p: V| -> bool {
            let V::Inst(instruction) = p else {
                return false;
            };
            if let Op::Bin(Bin::Add, x, y, _) = self.insts[instruction as usize].op {
                self.int_k(x)
                    .is_some_and(|(_, k)| k >= u64::from(title_lds_dwords))
                    || self
                        .int_k(y)
                        .is_some_and(|(_, k)| k >= u64::from(title_lds_dwords))
            } else {
                false
            }
        };
        if is_internal_pair(left) {
            Some(left)
        } else if is_internal_pair(right) {
            Some(right)
        } else {
            None
        }
    }

    fn is_index_plus_one(&self, index: Option<V>, base: V) -> bool {
        let Some(V::Inst(instruction)) = index else {
            return false;
        };
        if let Op::Bin(Bin::Add, left, right, _) = self.insts[instruction as usize].op {
            if (left == base && self.int_k(right).is_some_and(|(_, k)| k == 1))
                || (right == base && self.int_k(left).is_some_and(|(_, k)| k == 1))
            {
                return true;
            }
            // Match constant-folded `(x + k) + 1 -> x + (k + 1)`.
            let split_const = |x: V, y: V| -> Option<(V, u64)> {
                if let Some((_, k)) = self.int_k(y) {
                    Some((x, k))
                } else if let Some((_, k)) = self.int_k(x) {
                    Some((y, k))
                } else {
                    None
                }
            };
            if let V::Inst(bi) = base
                && let Op::Bin(Bin::Add, ba, bb, _) = self.insts[bi as usize].op
                && let (Some((iv, ik)), Some((bv, bk))) =
                    (split_const(left, right), split_const(ba, bb))
            {
                return iv == bv && ik == bk.wrapping_add(1);
            }
        }
        false
    }

    // =========================================================================
    // Pass D2-4: DESCHOIST (bit 2048)
    // =========================================================================
    pub(super) fn pass_deschoist(&mut self, context: &OptContext, pressure_v2: bool) -> bool {
        use crate::emit::by_hash::tune_table::D2DeschoistMode;
        if self.blocks.is_empty() {
            return false;
        }
        if matches!(
            crate::emit::by_hash::tune_table::current_tune().and_then(|tv| tv.d2_deschoist),
            Some(D2DeschoistMode::Off)
        ) {
            return false;
        }
        let mut modified = false;
        modified |= self.deschoist_loops(context, pressure_v2);
        modified |= self.deschoist_merge_srv_loads(context);
        if emit::e3_load_vec_wide_enabled() {
            modified |= self.pass_guard_in_heap_shifts(context);
        }
        modified
    }

    /// Guards unconditional `SLOT_SHIFTS` (`t253`) global loads behind a
    /// wave-uniform `!in_heap` branch when the loaded shift is only consumed by
    /// `select(in_heap, in_heap_offset, shift)`. Runs after CSE/LICM/load-merging
    /// so deduplicated and hoisted shift loads skip VRAM/L2 traffic for every
    /// `BYTES_IN_HEAP` buffer.
    #[allow(dead_code)]
    pub(super) fn pass_guard_in_heap_shifts(&mut self, context: &OptContext) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let mut modified = false;
        for _ in 0..64 {
            if !self.guard_one_in_heap_shift(context) {
                break;
            }
            modified = true;
        }
        modified
    }

    #[allow(dead_code)]
    fn is_slot_shifts_handle(&self, h: V) -> bool {
        let V::Inst(instruction) = h else {
            return false;
        };
        let Op::Call(fa, a_arguments) = &self.insts[instruction as usize].op else {
            return false;
        };
        if self
            .funcs
            .get(*fa as usize)
            .is_none_or(|function| function.name != "dx.op.annotateHandle")
        {
            return false;
        }
        let Some(&V::Inst(this_instruction)) = a_arguments.get(1) else {
            return false;
        };
        let Op::Call(fb, b_arguments) = &self.insts[this_instruction as usize].op else {
            return false;
        };
        if self
            .funcs
            .get(*fb as usize)
            .is_none_or(|function| function.name != "dx.op.createHandleFromBinding")
        {
            return false;
        }
        let Some(&V::Const(bind)) = b_arguments.get(1) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
            return false;
        };
        let field = |number: usize| match self.consts[*fields.get(number)? as usize].1 {
            Const::Int(int) => Some(int as u64 & 0xffff_ffff),
            _ => None,
        };
        field(0) == Some(u64::from(SLOT_SHIFTS))
            && field(2) == Some(u64::from(ROOT_CBV_SPACE))
            && field(3) == Some(0)
    }

    #[allow(dead_code)]
    fn guard_one_in_heap_shift(&mut self, context: &OptContext) -> bool {
        let tree = self.dominator_tree();
        let unif = self.uniformity(&tree, context);
        let n_instructions = self.insts.len();
        let mut use_count = vec![0u32; n_instructions];
        let mut definition_block = vec![usize::MAX; n_instructions];
        let mut definition_position = vec![usize::MAX; n_instructions];
        for &item in &tree.order {
            for &this_item in &self.blocks[item].phis {
                definition_block[this_item as usize] = item;
                for_each_operand(&self.insts[this_item as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        use_count[instruction as usize] =
                            use_count[instruction as usize].saturating_add(1);
                    }
                });
            }
            for (position, &i) in self.blocks[item].body.iter().enumerate() {
                definition_block[i as usize] = item;
                definition_position[i as usize] = position;
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        use_count[instruction as usize] =
                            use_count[instruction as usize].saturating_add(1);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), ..)) = self.blocks[item].term {
                use_count[u as usize] = use_count[u as usize].saturating_add(1);
            }
        }

        for &item in &tree.order {
            let content = &self.blocks[item].body;
            for (sel_position, &sel_i) in content.iter().enumerate() {
                let Op::Select(condition, offset_v, shift_v) = self.insts[sel_i as usize].op else {
                    continue;
                };
                let condition_unif = match condition {
                    V::Inst(instruction) => unif.val_wave[instruction as usize],
                    _ => false,
                };
                if !condition_unif {
                    continue;
                }
                // P2 fix: `shift_at` can emit either `Bitcast(Extract(ld, 0))` (f32 load) or
                // direct `Extract(ld, 0)` (i32 load). Match both with identical single-use checks.
                let V::Inst(top_i) = shift_v else { continue };
                if definition_block[top_i as usize] != item || use_count[top_i as usize] != 1 {
                    continue;
                }
                let (ext_i, maybe_bc) = match self.insts[top_i as usize].op {
                    Op::Cast(Cast::Bitcast, V::Inst(ei)) => {
                        if definition_block[ei as usize] != item || use_count[ei as usize] != 1 {
                            continue;
                        }
                        (ei, Some(top_i))
                    }
                    Op::Extract(_, 0) => (top_i, None),
                    _ => continue,
                };
                let Op::Extract(V::Inst(ld_i), 0) = self.insts[ext_i as usize].op else {
                    continue;
                };
                if definition_block[ld_i as usize] != item || use_count[ld_i as usize] != 1 {
                    continue;
                }
                let Op::Call(f, arguments) = &self.insts[ld_i as usize].op else {
                    continue;
                };
                if !self.dx_name(*f).starts_with("rawBufferLoad")
                    || arguments.len() < 3
                    || !self.is_slot_shifts_handle(arguments[1])
                {
                    continue;
                }
                // Collect `ld_i`, `ext_i`, optional `bc_i` plus any single-use pure address
                // math in `b` that feeds only this `t253` load chain.
                let mut move_set: HashSet<u32> = HashSet::from_iter([ld_i, ext_i]);
                if let Some(bc_i) = maybe_bc {
                    move_set.insert(bc_i);
                }
                let mut workload = vec![ld_i];
                while let Some(current) = workload.pop() {
                    let mut operations = Vec::new();
                    for_each_operand(&self.insts[current as usize].op, |v| {
                        if let V::Inst(instruction) = v {
                            operations.push(instruction);
                        }
                    });
                    for operation in operations {
                        if definition_block[operation as usize] != item
                            || definition_position[operation as usize] >= sel_position
                            || use_count[operation as usize] != 1
                            || move_set.contains(&operation)
                        {
                            continue;
                        }
                        let pure_address = match &self.insts[operation as usize].op {
                            Op::Bin(..) | Op::Cast(..) => true,
                            Op::Call(cf, cargs) => {
                                self.dx_name(*cf) == "binary.i32"
                                    && self.call_opcode(cargs) == Some(DXOP_UMIN)
                            }
                            _ => false,
                        };
                        if pure_address {
                            move_set.insert(operation);
                            workload.push(operation);
                        }
                    }
                }
                // Split block `b`:
                //   head (`b`): instructions before `sel_pos` not in `move_set`, CondBr(cond, join, slow)
                //   `slow`:     instructions in `move_set` (in original order), Br(join)
                //   `join`:     phi [ offset_v, b ], [ shift_v, slow ] replacing `sel_i`,
                //               instructions after `sel_pos`, original terminator of `b`.
                let orig_body = mem::take(&mut self.blocks[item].body);
                let orig_term = self.blocks[item].term.take();
                let slow = self.new_block();
                let join = self.new_block();

                let mut head_body = Vec::with_capacity(sel_position);
                let mut slow_body = Vec::with_capacity(move_set.len());
                for &instruction in &orig_body[..sel_position] {
                    if move_set.contains(&instruction) {
                        slow_body.push(instruction);
                    } else {
                        head_body.push(instruction);
                    }
                }
                let tail_body = orig_body[sel_position + 1..].to_vec();

                self.blocks[item].body = head_body;
                self.terminate(item, Term::CondBr(condition, join, slow));

                self.blocks[slow].body = slow_body;
                self.terminate(slow, Term::Br(join));

                let type_id = self.insts[sel_i as usize].ty;
                let phi = self.phi(join, type_id);
                self.set_phi(phi, vec![(offset_v, item), (shift_v, slow)]);
                self.blocks[join].body = tail_body;
                self.blocks[join].term = orig_term;

                // Update incoming edges of original successors from `b` -> `join`.
                for &succ in successors(orig_term).iter() {
                    let phis = self.blocks[succ].phis.clone();
                    for this_item in phis {
                        if let Op::Phi(inc) = &mut self.insts[this_item as usize].op {
                            for (_, origin) in inc.iter_mut() {
                                if *origin == item {
                                    *origin = join;
                                }
                            }
                        }
                    }
                }
                // Replace all uses of `sel_i` with `phi`.
                let mut replacement = vec![None; self.insts.len()];
                replacement[sel_i as usize] = Some(phi);
                let removed = vec![false; self.insts.len()];
                self.apply_rewrites(&replacement, &removed);
                return true;
            }
        }
        false
    }

    fn deschoist_loops(&mut self, context: &OptContext, pressure_v2: bool) -> bool {
        let tree = self.dominator_tree();
        let loops = self.d2_natural_loops(&tree);
        if loops.is_empty() {
            return false;
        }
        let effects = self.effects();
        let unif = self.uniformity(&tree, context);

        // Map each instruction to its defining block.
        let mut definition_block = vec![usize::MAX; self.insts.len()];
        for &item in &tree.order {
            for &this_item in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                definition_block[this_item as usize] = item;
            }
        }

        let mut modified = false;
        for lp in &loops {
            let Some(pre) = lp.preheader else {
                continue;
            };
            // Occupancy check: count distinct SSA values defined outside the loop
            // and used inside it. Skip hoisting if register pressure is already high.
            let mut live_in: HashSet<u32> = HashSet::default();
            for &item in &lp.body {
                for &this_item in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                    for_each_operand(&self.insts[this_item as usize].op, |v| {
                        if let V::Inst(instruction) = v
                            && definition_block[instruction as usize] != usize::MAX
                            && !lp.body.contains(&definition_block[instruction as usize])
                        {
                            live_in.insert(instruction);
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(u), ..)) = self.blocks[item].term
                    && definition_block[u as usize] != usize::MAX
                    && !lp.body.contains(&definition_block[u as usize])
                {
                    live_in.insert(u);
                }
            }
            let cliff = self.cliff_cap.is_some();
            // Precedence: explicit sm_120 cliff cap > per-hash `pressure_hoist` > global switch.
            let tune_ph = tune_table::current_tune().and_then(|tv| tv.pressure_hoist);
            let pressure_hoist = opt::resolve_pressure_hoist(
                cliff,
                tune_ph,
                emit::w32_pressure_hoist_enabled(),
                false,
            );
            let v2 = pressure_v2 && pressure_hoist && !cliff;
            let mut live_cost = 0;
            if let Some(limit) = self.cliff_cap {
                live_cost = live_in
                    .iter()
                    .map(|&this_live_in| self.cliff_width(this_live_in))
                    .sum();
                if live_cost >= limit {
                    continue;
                }
            }
            if live_in.len() > MAX_LOOP_LIVE_IN {
                continue;
            }
            let loop_instructions: usize = if pressure_hoist {
                lp.body
                    .iter()
                    .map(|&this_body| self.blocks[this_body].body.len())
                    .sum()
            } else {
                0
            };
            let short_of_mega = v2 && loop_instructions < MEGA_LOOP_INSTS;
            if pressure_hoist && !short_of_mega && loop_instructions >= 400 && live_in.len() >= 28 {
                continue;
            }
            // Blackwell sm_120 UR0..UR62 headroom cap: never push loop uniform live-ins past 44 URs.
            const MAX_BLACKWELL_UR: usize = 44;
            let ur_width = |m: &Self, u: u32| -> usize {
                match m.types.get(m.insts[u as usize].ty.0 as usize) {
                    Some(TypeDef::Struct(_, fields)) => fields.len().clamp(1, 4),
                    Some(TypeDef::Int(64)) | Some(TypeDef::Double) => 2,
                    _ => 1,
                }
            };
            let ur_live_in: usize = live_in
                .iter()
                .filter(|&&this_live_in| {
                    unif.val_group[this_live_in as usize] || unif.val_wave[this_live_in as usize]
                })
                .map(|&this_live_in| ur_width(self, this_live_in))
                .sum();
            let enforce_ur_budget =
                cliff || emit::e3_gfx_uldc_s3_enabled() || emit::e3_load_vec_wide_enabled();
            let mut ur_budget_used = ur_live_in;
            if enforce_ur_budget && ur_budget_used >= MAX_BLACKWELL_UR {
                continue;
            }
            let maximum_hoist = MAX_HOIST_PER_LOOP;

            // Compute loop exit blocks (blocks inside the loop that have a successor outside).
            let exit_blocks: Vec<usize> = lp
                .body
                .iter()
                .copied()
                .filter(|&this_body| {
                    successors(self.blocks[this_body].term)
                        .iter()
                        .any(|item| !lp.body.contains(item))
                })
                .collect();

            // Blocks in RPO order belonging to this loop.
            let loop_blocks: Vec<usize> = tree
                .order
                .iter()
                .copied()
                .filter(|this_order| lp.body.contains(this_order))
                .collect();

            let mut hoisted_count = 0usize;
            let mut hoisted_set: HashSet<u32> = HashSet::default();
            let mut hoisted_order: Vec<u32> = Vec::new();
            let simulate = pressure_hoist && !short_of_mega;
            let mut sim_definition_block = if simulate {
                Some(definition_block.clone())
            } else {
                None
            };

            // Iteratively hoist invariant descriptor handles, resource-size queries,
            // cbuffer loads, and uniform pure address arithmetic feeding them.
            for _ in 0..4 {
                if hoisted_count >= maximum_hoist {
                    break;
                }
                let mut round_hoisted = false;
                for &loop_block in &loop_blocks {
                    if hoisted_count >= maximum_hoist {
                        break;
                    }
                    let guaranteed_exec = loop_block == lp.header
                        || exit_blocks
                            .iter()
                            .all(|&exit_block| tree.dominates(loop_block, exit_block));
                    if let Some(ref mut sim_definition) = sim_definition_block {
                        let body_snapshot = self.blocks[loop_block].body.clone();
                        for i in body_snapshot {
                            if hoisted_set.contains(&i) || hoisted_order.len() >= 64 {
                                continue;
                            }
                            let is_anchor = matches!(
                                &self.insts[i as usize].op,
                                Op::Call(..) | Op::Extract(..)
                            );
                            let instruction_ur_cost = if enforce_ur_budget
                                && (is_anchor || cliff)
                                && (unif.val_group[i as usize] || unif.val_wave[i as usize])
                            {
                                ur_width(self, i)
                            } else {
                                0
                            };
                            if self.cliff_cap.is_none_or(|limit| {
                                guaranteed_exec && live_cost + self.cliff_width(i) <= limit
                            }) && (!is_anchor || hoisted_count < maximum_hoist)
                                && (!enforce_ur_budget
                                    || ur_budget_used + instruction_ur_cost <= MAX_BLACKWELL_UR)
                                && self.can_hoist_inst(
                                    i,
                                    guaranteed_exec,
                                    pre,
                                    &lp.body,
                                    sim_definition,
                                    &tree,
                                    &effects,
                                    &unif,
                                )
                            {
                                if cliff {
                                    live_cost += self.cliff_width(i);
                                }
                                sim_definition[i as usize] = pre;
                                hoisted_set.insert(i);
                                hoisted_order.push(i);
                                if is_anchor {
                                    hoisted_count += 1;
                                }
                                ur_budget_used += instruction_ur_cost;
                                round_hoisted = true;
                            }
                        }
                    } else {
                        let old_body = mem::take(&mut self.blocks[loop_block].body);
                        let mut retained = Vec::with_capacity(old_body.len());
                        for item in old_body {
                            let instruction_ur_cost = if enforce_ur_budget
                                && (unif.val_group[item as usize] || unif.val_wave[item as usize])
                            {
                                ur_width(self, item)
                            } else {
                                0
                            };
                            if hoisted_count < maximum_hoist
                                && (!enforce_ur_budget
                                    || ur_budget_used + instruction_ur_cost <= MAX_BLACKWELL_UR)
                                && self.can_hoist_inst(
                                    item,
                                    guaranteed_exec,
                                    pre,
                                    &lp.body,
                                    &definition_block,
                                    &tree,
                                    &effects,
                                    &unif,
                                )
                            {
                                self.blocks[pre].body.push(item);
                                definition_block[item as usize] = pre;
                                hoisted_set.insert(item);
                                hoisted_count += 1;
                                ur_budget_used += instruction_ur_cost;
                                round_hoisted = true;
                                modified = true;
                            } else {
                                retained.push(item);
                            }
                        }
                        self.blocks[loop_block].body = retained;
                    }
                }
                if !round_hoisted {
                    break;
                }
            }
            if simulate && !hoisted_order.is_empty() {
                // Prune orphan pure integer arithmetic hoists (`add %base, const`, `lshr`, `shl`)
                // that do NOT transitively feed any hoisted handle, getDimensions, or CBV load.
                let mut useful: HashSet<u32> = HashSet::default();
                let mut workload: Vec<u32> = Vec::new();
                for &i in &hoisted_order {
                    let is_anchor =
                        matches!(&self.insts[i as usize].op, Op::Call(..) | Op::Extract(..));
                    if is_anchor && useful.insert(i) {
                        workload.push(i);
                    }
                }
                while let Some(u) = workload.pop() {
                    for_each_operand(&self.insts[u as usize].op, |v| {
                        if let V::Inst(operation_id) = v
                            && hoisted_set.contains(&operation_id)
                            && useful.insert(operation_id)
                        {
                            workload.push(operation_id);
                        }
                    });
                }
                if !useful.is_empty() {
                    for &loop_block in &loop_blocks {
                        self.blocks[loop_block]
                            .body
                            .retain(|this_body| !useful.contains(this_body));
                    }
                    for item in hoisted_order {
                        if useful.contains(&item) {
                            self.blocks[pre].body.push(item);
                            definition_block[item as usize] = pre;
                            modified = true;
                        }
                    }
                }
            }
        }
        modified
    }

    #[allow(clippy::too_many_arguments)]
    fn can_hoist_inst(
        &self,
        number: u32,
        guaranteed_exec: bool,
        pre: usize,
        loop_body: &HashSet<usize>,
        def_block: &[usize],
        tree: &Tree,
        effects: &[Effect],
        unif: &Uniformity,
    ) -> bool {
        let instruction = &self.insts[number as usize];
        // Never hoist void instructions.
        if self.types[instruction.ty.0 as usize] == TypeDef::Void {
            return false;
        }
        // Categorize whether this instruction is a targeted descriptor/address/size op.
        let eligible = match &instruction.op {
            Op::Call(f, arguments) => {
                if effects[*f as usize] != Effect::Pure {
                    return false;
                }
                let name = self.dx_name(*f);
                let opcode = self.call_opcode(arguments);
                if name == "createHandleFromBinding" && opcode == Some(DXOP_CREATE_HANDLE_BINDING) {
                    true
                } else if (name == "createHandleFromHeap"
                    && opcode == Some(DXOP_CREATE_HANDLE_HEAP))
                    || (name == "annotateHandle" && opcode == Some(DXOP_ANNOTATE_HANDLE))
                {
                    guaranteed_exec
                } else if (name == "getDimensions" && opcode == Some(DXOP_GET_DIMENSIONS))
                    || (name.starts_with("cbufferLoadLegacy")
                        && arguments.len() == 3
                        && opcode == Some(DXOP_CBUFFER_LOAD_LEGACY))
                {
                    let handles_only = matches!(
                        crate::emit::by_hash::tune_table::current_tune()
                            .and_then(|tv| tv.d2_deschoist),
                        Some(crate::emit::by_hash::tune_table::D2DeschoistMode::HandlesOnly)
                    );
                    guaranteed_exec && !handles_only
                } else {
                    false
                }
            }
            Op::Extract(agg, _) => {
                // Only hoist extracts of hoisted/invariant cbuffer or getDimensions calls.
                matches!(
                    *agg,
                    V::Inst(a) if !loop_body.contains(&def_block[a as usize])
                ) && unif.val_wave[number as usize]
            }
            Op::Bin(op, ..) => {
                // Non-trapping uniform integer address/index arithmetic.
                let safe_operation = matches!(
                    op,
                    Bin::Add
                        | Bin::Sub
                        | Bin::Mul
                        | Bin::And
                        | Bin::Or
                        | Bin::Xor
                        | Bin::Shl
                        | Bin::LShr
                        | Bin::AShr
                );
                safe_operation
                    && self.int_bits(instruction.ty).is_some()
                    && unif.val_wave[number as usize]
            }
            Op::Cast(Cast::Bitcast | Cast::ZExt | Cast::SExt | Cast::Trunc, _) => {
                unif.val_wave[number as usize]
            }
            Op::Gep(..) => unif.val_wave[number as usize],
            _ => false,
        };
        if !eligible {
            return false;
        }
        // Every SSA operand must be defined outside the loop and dominate `pre`.
        let mut all_inv = true;
        for_each_operand(&instruction.op, |v| {
            if let V::Inst(u) = v {
                let db = def_block[u as usize];
                if db == usize::MAX || loop_body.contains(&db) || !tree.dominates(db, pre) {
                    all_inv = false;
                }
            }
        });
        all_inv
    }

    /// Merges adjacent scalar `dx.op.rawBufferLoad.*(139, handle, off, undef, 1, 4)`
    /// loads from the same read-only SRV handle within a straight-line basic block
    /// when alignment and non-wrapping semantics are exact.
    fn deschoist_merge_srv_loads(&mut self, _ctx: &OptContext) -> bool {
        let effects = self.effects();
        let tree = self.dominator_tree();

        // Identify any `rawBufferLoad` whose tiled-status field (index 4) is extracted:
        // those must never be merged.
        let mut has_status_extract: HashSet<u32> = HashSet::default();
        for &item in &tree.order {
            for &this_item in &self.blocks[item].body {
                if let Op::Extract(V::Inst(source), 4) = self.insts[this_item as usize].op {
                    has_status_extract.insert(source);
                }
            }
        }

        let mut modified = false;
        let mut replacement_extract: HashMap<u32, (V, u32)> = HashMap::default();
        let mut removed_loads: HashSet<u32> = HashSet::default();
        // Loom C65B: `(load_inst, anchor_inst)` pairs where `load_inst` must be
        // hoisted immediately before `anchor_inst` in its block to preserve SSA
        // dominance when merging out-of-order adjacent SRV loads (`off+4` before `off+0`).
        let mut hoist_before: Vec<(usize, u32, u32)> = Vec::new();

        #[derive(Clone)]
        struct ScalarLoad {
            inst: u32,
            func: u32,
            handle: V,
            base: Option<V>,
            shift: Option<V>,
            offset: u32,
            width: u8,
            clamped: bool,
            pos: usize,
        }

        for &item in &tree.order {
            let content = self.blocks[item].body.clone();
            let mut instruction_position: HashMap<u32, usize> =
                HashMap::with_capacity_and_hasher(content.len(), Default::default());
            for (pos, &instruction) in content.iter().enumerate() {
                instruction_position.insert(instruction, pos);
            }
            // Partition the block at any call with `Effect::Writes` (barrier/UAV store/atomic).
            // Loom C65B: `Op::Store`/`Op::AtomicRmw`/`Op::CmpXchg` in DXIL only touch local
            // `alloca` or LDS (`addrspace(3)`), never read-only SRV buffers, so they do not
            // break SRV load coalescing.
            let mut segment: Vec<ScalarLoad> = Vec::new();
            let flush = |module: &mut Module,
                         seg: &mut Vec<ScalarLoad>,
                         instruction_position: &HashMap<u32, usize>,
                         replacement_extract: &mut HashMap<u32, (V, u32)>,
                         removed_loads: &mut HashSet<u32>,
                         hoist_before: &mut Vec<(usize, u32, u32)>,
                         modified: &mut bool| {
                // Sort candidate order by `(offset, pos)` so ascending runs start at the
                // lowest byte offset even when the shader emitted `off+4` before `off+0`.
                let mut order: Vec<usize> = (0..seg.len()).collect();
                order.sort_by_key(|&this_order| (seg[this_order].offset, seg[this_order].pos));
                let mut consumed = vec![false; seg.len()];
                for &index in &order {
                    if consumed[index] {
                        continue;
                    }
                    let first = seg[index].clone();
                    // Check alignment and non-wrapping guarantee:
                    // - Unclamped constant offset (`base == None, shift == None`):
                    //   non-wrapping if `off + 12 <= 0x7fff_ffbc`.
                    // - Unclamped dynamic base (`shift == None`): only merge within the
                    //   same 16-byte aligned window when `bv` is proven 16-byte aligned.
                    let maximum_n: usize = if first.clamped {
                        let shift_maximum = match first.shift {
                            None => Some(0),
                            Some(this_shift) if module.is_slot_shifts_val(this_shift) => Some(12),
                            Some(this_shift) => module.u32_max_bound(this_shift, 8).map(u64::from),
                        };
                        match shift_maximum {
                            Some(sm) if first.offset.is_multiple_of(4) => (1..=4u32)
                                .rev()
                                .find(|&this_index| {
                                    module.raw_run_in_range(
                                        first.base,
                                        first.offset,
                                        4 * (this_index - 1),
                                        sm,
                                    )
                                })
                                .map_or(1, |value| value as usize),
                            _ => 1,
                        }
                    } else if first.shift.is_none() {
                        match first.base {
                            None if first.offset <= 0x7fff_ffb0 => 4,
                            Some(bv)
                                if module.is_16byte_aligned(bv, 0)
                                    && first.offset.is_multiple_of(4) =>
                            {
                                let rem = 16 - (first.offset % 16);
                                (rem / 4) as usize
                            }
                            _ => 1,
                        }
                    } else {
                        1
                    };
                    if maximum_n <= usize::from(first.width) {
                        continue;
                    }
                    // Precompute the earliest position in block `b` to which `first.inst`
                    // can legally be hoisted without violating SSA dominance of its operands.
                    let mut minimum_hoist_position = 0usize;
                    for_each_operand(&module.insts[first.inst as usize].op, |v| {
                        if let V::Inst(operation_i) = v
                            && let Some(&operation_position) =
                                instruction_position.get(&operation_i)
                        {
                            minimum_hoist_position =
                                minimum_hoist_position.max(operation_position + 1);
                        }
                    });
                    // Loom C64/C65B: merge adjacent scalar/vec2/vec3 SRV loads (`x1+x1`,
                    // `x2+x2 -> x4`, `x2+x1 -> x3`, `x1+x2 -> x3`, `x3+x1 -> x4`),
                    // including out-of-order adjacent loads when `first.inst` can hoist
                    // before the earliest merged load.
                    let mut group: Vec<(usize, u32)> = vec![(index, 0)];
                    let mut current_dwords = usize::from(first.width);
                    let mut earliest_position = first.pos;
                    let mut earliest_instruction = first.inst;
                    while current_dwords < maximum_n {
                        let Some(want_off) = first.offset.checked_add((current_dwords * 4) as u32)
                        else {
                            break;
                        };
                        let rem_dwords = maximum_n - current_dwords;
                        let located = order.iter().copied().find(|&this_order| {
                            !consumed[this_order]
                                && this_order != index
                                && seg[this_order].func == first.func
                                && seg[this_order].handle == first.handle
                                && seg[this_order].base == first.base
                                && seg[this_order].shift == first.shift
                                && seg[this_order].clamped == first.clamped
                                && seg[this_order].offset == want_off
                                && usize::from(seg[this_order].width) <= rem_dwords
                                && (seg[this_order].pos > first.pos
                                    || seg[this_order].pos >= minimum_hoist_position)
                        });
                        if let Some(this_located) = located {
                            if seg[this_located].pos < earliest_position {
                                earliest_position = seg[this_located].pos;
                                earliest_instruction = seg[this_located].inst;
                            }
                            group.push((this_located, current_dwords as u32));
                            current_dwords += usize::from(seg[this_located].width);
                        } else {
                            break;
                        }
                    }
                    if group.len() >= 2 {
                        let width = current_dwords as u8;
                        let new_mask = module.i8((1u8 << width) - 1);
                        if let Op::Call(_, arguments) = &mut module.insts[first.inst as usize].op {
                            arguments[4] = new_mask;
                        }
                        if earliest_position < first.pos {
                            hoist_before.push((item, first.inst, earliest_instruction));
                        }
                        consumed[index] = true;
                        for &(g_index, base_lane) in group.iter().skip(1) {
                            consumed[g_index] = true;
                            let dead_load = seg[g_index].inst;
                            replacement_extract.insert(dead_load, (V::Inst(first.inst), base_lane));
                            removed_loads.insert(dead_load);
                        }
                        *modified = true;
                    }
                }
                seg.clear();
            };

            for (pos, &i) in content.iter().enumerate() {
                if let Op::Call(f, args) = &self.insts[i as usize].op {
                    if effects[*f as usize] == Effect::Writes {
                        flush(
                            self,
                            &mut segment,
                            &instruction_position,
                            &mut replacement_extract,
                            &mut removed_loads,
                            &mut hoist_before,
                            &mut modified,
                        );
                        continue;
                    }
                    let name = self.dx_name(*f);
                    if name.starts_with("rawBufferLoad")
                        && args.len() == 6
                        && self.call_opcode(args) == Some(DXOP_RAW_BUFFER_LOAD)
                        && !has_status_extract.contains(&i)
                        && !self.is_uav_handle(args[1])
                        && matches!(args[3], V::Const(c) if matches!(self.consts[c as usize].1, Const::Undef))
                        && let Some(width) = self.int_k(args[4]).and_then(|(_, k)| match k {
                            1 => Some(1u8),
                            3 => Some(2u8),
                            7 => Some(3u8),
                            _ => None,
                        })
                        && self
                            .int_k(args[5])
                            .is_some_and(|(_, k)| matches!(k, 4 | 8 | 16))
                    {
                        let off_v = args[2];
                        let (base, shift, displacement, clamped) =
                            self.decompose_byte_offset(off_v);
                        segment.push(ScalarLoad {
                            inst: i,
                            func: *f,
                            handle: args[1],
                            base,
                            shift,
                            offset: displacement,
                            width,
                            clamped,
                            pos,
                        });
                    }
                }
            }
            flush(
                self,
                &mut segment,
                &instruction_position,
                &mut replacement_extract,
                &mut removed_loads,
                &mut hoist_before,
                &mut modified,
            );
        }

        if modified {
            // Loom C65B: apply out-of-order load hoists before rewriting/dropping
            // merged loads so every `Extract` remains dominated by the wide load.
            for (b, load_instruction, anchor_instruction) in hoist_before {
                let content = &mut self.blocks[b].body;
                if let Some(old_position) = content
                    .iter()
                    .position(|&this_body| this_body == load_instruction)
                {
                    content.remove(old_position);
                    if let Some(anchor_position) = content
                        .iter()
                        .position(|&this_body| this_body == anchor_instruction)
                    {
                        content.insert(anchor_position, load_instruction);
                    } else {
                        content.insert(old_position, load_instruction);
                    }
                }
            }
            // Rewrite every `Extract(old_load, lane)` -> `Extract(wide_load, base_lane + lane)`.
            for instruction in &mut self.insts {
                if let Op::Extract(V::Inst(source), lane) = instruction.op
                    && lane < 4
                    && let Some(&(new_source, base_lane)) = replacement_extract.get(&source)
                {
                    instruction.op = Op::Extract(new_source, base_lane + lane);
                }
            }
            // Drop merged loads that no instruction references anymore.
            let mut still_used: HashSet<u32> = HashSet::default();
            for block in &self.blocks {
                for &item in block.phis.iter().chain(&block.body) {
                    if removed_loads.contains(&item) {
                        continue;
                    }
                    for_each_operand(&self.insts[item as usize].op, |v| {
                        if let V::Inst(instruction) = v {
                            still_used.insert(instruction);
                        }
                    });
                }
            }
            for block in &mut self.blocks {
                block.body.retain(|&this_body| {
                    !removed_loads.contains(&this_body) || still_used.contains(&this_body)
                });
            }
        }
        modified
    }

    fn decompose_byte_offset(&self, mut v: V) -> (Option<V>, Option<V>, u32, bool) {
        let mut clamped = false;
        let mut shift = None;
        // 1. Peel `UMin(off, 0x7fff_ffc0)` clamp that `Shader::op` adds to every raw buffer offset.
        if let V::Inst(instruction) = v
            && let Op::Call(f, arguments) = &self.insts[instruction as usize].op
            && self.dx_name(*f) == "binary.i32"
            && self.call_opcode(arguments) == Some(DXOP_UMIN)
            && arguments.len() == 3
            && self
                .int_k(arguments[2])
                .is_some_and(|(_, k)| k == 0x7fff_ffc0)
        {
            clamped = true;
            v = arguments[1];
        }
        // 2. Peel overflow-guarded view-shift add:
        //    `sum = add(addr, s); ovf = icmp ult(sum, s); select(ovf, addr, sum)`
        if let V::Inst(instruction) = v
            && let Op::Select(V::Inst(ci), a_orig, V::Inst(sum_i)) =
                self.insts[instruction as usize].op
            && let Op::Bin(Bin::Add, x, y, _) = self.insts[sum_i as usize].op
            && let Op::Cmp(pred::IULT, V::Inst(sum_c), rhs) = self.insts[ci as usize].op
            && sum_c == sum_i
        {
            let matched_shift = if x == a_orig && (rhs == y || rhs == a_orig) {
                Some(y)
            } else if y == a_orig && (rhs == x || rhs == a_orig) {
                Some(x)
            } else {
                None
            };
            if let Some(this_matched_shift) = matched_shift {
                shift = Some(this_matched_shift);
                v = a_orig;
            }
        }
        // 3. Peel small positive constant offsets (`add(base, k)` or `or(aligned_base, k)`).
        let mut displacement = 0u32;
        for _ in 0..4 {
            if let Some((_, k)) = self.int_k(v) {
                if k <= 0x1000_0000
                    && let Some(total) = displacement.checked_add(k as u32)
                {
                    return (None, shift, total, clamped);
                }
                break;
            }
            let V::Inst(instruction) = v else { break };
            match self.insts[instruction as usize].op {
                Op::Bin(Bin::Add, left, right, _) => {
                    if let Some((_, k)) = self.int_k(right)
                        && k <= 0x1000_0000
                        && let Some(total) = displacement.checked_add(k as u32)
                    {
                        displacement = total;
                        v = left;
                        continue;
                    }
                    if let Some((_, k)) = self.int_k(left)
                        && k <= 0x1000_0000
                        && let Some(total) = displacement.checked_add(k as u32)
                    {
                        displacement = total;
                        v = right;
                        continue;
                    }
                    break;
                }
                Op::Bin(Bin::Or, left, right, _) => {
                    if let Some((_, k)) = self.int_k(right)
                        && k < 16
                        && self.is_16byte_aligned(left, 0)
                        && let Some(total) = displacement.checked_add(k as u32)
                    {
                        displacement = total;
                        v = left;
                        continue;
                    }
                    if let Some((_, k)) = self.int_k(left)
                        && k < 16
                        && self.is_16byte_aligned(right, 0)
                        && let Some(total) = displacement.checked_add(k as u32)
                    {
                        displacement = total;
                        v = right;
                        continue;
                    }
                    break;
                }
                _ => break,
            }
        }
        (Some(v), shift, displacement, clamped)
    }

    fn is_16byte_aligned(&self, v: V, depth: u8) -> bool {
        if depth >= 6 {
            return false;
        }
        if let Some((_, k)) = self.int_k(v) {
            return k % 16 == 0;
        }
        let V::Inst(instruction) = v else {
            return false;
        };
        match self.insts[instruction as usize].op {
            Op::Bin(Bin::Shl, _, s, _) => self.int_k(s).is_some_and(|(_, k)| k >= 4),
            Op::Bin(Bin::And, left, right, _) => {
                self.int_k(left).is_some_and(|(_, k)| k & 15 == 0)
                    || self.int_k(right).is_some_and(|(_, k)| k & 15 == 0)
            }
            Op::Bin(Bin::Mul, left, right, _) => {
                self.int_k(left).is_some_and(|(_, k)| k % 16 == 0)
                    || self.int_k(right).is_some_and(|(_, k)| k % 16 == 0)
            }
            Op::Bin(Bin::Add | Bin::Sub | Bin::Or, left, right, _) => {
                self.is_16byte_aligned(left, depth + 1) && self.is_16byte_aligned(right, depth + 1)
            }
            Op::Select(_, t, f) => {
                self.is_16byte_aligned(t, depth + 1) && self.is_16byte_aligned(f, depth + 1)
            }
            _ => false,
        }
    }

    // =========================================================================
    // Pass D2-5: MEMFENCE (bit 2048)
    // =========================================================================

    /// Pure-native Compare-Cascade-to-Constant-LUT pass:
    /// Collapses dense small-domain (`0..N`, `N <= 64`, `cases >= 6`) compare cascades — both
    /// CFG `phi i32` chains (e.g. `f0c91b4d`, `940c2635` 27-way `MAT_FLAGS` switches) and
    /// linearized `select i32` chains — into a deduplicated `constant_global`
    /// `[N x i32]` lookup table with bounds-clamped `gep`+`load`+`select`.
    /// Proven bit-exact over all `2^32` keys via exhaustive symbolic evaluation over `0..N` plus
    /// out-of-range sentinel `N`.
    pub(super) fn pass_compare_cascade_lut(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let mut modified = false;
        let mut lut_cache: HashMap<Vec<u32>, V> = HashMap::default();
        let mut lut_sequence: u32 = 0;

        modified |= self.fold_cfg_compare_cascades(&mut lut_cache, &mut lut_sequence);
        modified |= self.fold_select_compare_cascades(&mut lut_cache, &mut lut_sequence);
        modified
    }

    fn get_or_make_lut(
        &mut self,
        table: &[u32],
        cache: &mut HashMap<Vec<u32>, V>,
        sequence: &mut u32,
    ) -> V {
        if let Some(&gv) = cache.get(table) {
            return gv;
        }
        let i32t = self.int(32);
        let elements: Vec<V> = table
            .iter()
            .map(|&this_table| self.i32(this_table))
            .collect();
        let arr = self.array(table.len() as u32, i32t);
        let initial = self.aggregate(arr, &elements);
        let mut name = format!("lut.{}", *sequence);
        while self.globals.iter().any(|global| global.name == name) {
            *sequence += 1;
            name = format!("lut.{}", *sequence);
        }
        *sequence += 1;
        let gv = self.constant_global(&name, initial);
        cache.insert(table.to_vec(), gv);
        gv
    }

    /// Replace all uses of instruction `old_id` across blocks/phis/terminators with `new_v`.
    fn replace_inst_uses(&mut self, old_id: u32, new_v: V) {
        let old_v = V::Inst(old_id);
        let sub = |x: &mut V| {
            if *x == old_v {
                *x = new_v;
            }
        };
        for instruction in &mut self.insts {
            match &mut instruction.op {
                Op::Bin(_, left, right, _)
                | Op::Cmp(_, left, right)
                | Op::Store(left, right)
                | Op::AtomicRmw(_, left, right) => {
                    sub(left);
                    sub(right);
                }
                Op::Cast(_, first) | Op::Extract(first, _) | Op::Load(first) => sub(first),
                Op::Select(left, right, c) | Op::CmpXchg(left, right, c) => {
                    sub(left);
                    sub(right);
                    sub(c);
                }
                Op::Call(_, arguments) => {
                    for argument in arguments {
                        sub(argument);
                    }
                }
                Op::Phi(inc) => {
                    for (first, _) in inc {
                        sub(first);
                    }
                }
                Op::Gep(_, base, idxs) => {
                    sub(base);
                    for index in idxs {
                        sub(index);
                    }
                }
            }
        }
        for block in &mut self.blocks {
            if let Some(Term::CondBr(c, _, _)) = &mut block.term {
                sub(c);
            }
        }
    }

    fn is_i32_ty(&self, ty: Ty) -> bool {
        matches!(self.types.get(ty.0 as usize), Some(TypeDef::Int(32)))
    }

    fn is_i1_ty(&self, ty: Ty) -> bool {
        matches!(self.types.get(ty.0 as usize), Some(TypeDef::Int(1)))
    }

    fn cmp_key_eq_ne(&self, v: V) -> Option<(V, u32, bool)> {
        let V::Inst(instruction) = v else { return None };
        let Op::Cmp(p, left, right) = self.insts[instruction as usize].op else {
            return None;
        };
        let is_eq = match p {
            pred::EQ => true,
            pred::NE => false,
            _ => return None,
        };
        if !self.is_i32_ty(self.type_of(left)) {
            return None;
        }
        if let Some(k) = self.int_value(left)
            && (0..64).contains(&k)
        {
            Some((right, k as u32, is_eq))
        } else if let Some(k) = self.int_value(right)
            && (0..64).contains(&k)
        {
            Some((left, k as u32, is_eq))
        } else {
            None
        }
    }

    /// Evaluate a pure `i1`/`i32` expression built from `Cmp(EQ|NE, key, K)`, `Bin(And|Or|Xor)`,
    /// `Select`, and constants inside `allowed_blocks` (or any defining pure inst in same block).
    /// Returns `Some(val)` for a concrete `k_val` (where `k_val == u32::MAX` means "any key != all K").
    fn eval_pure_key_expr(
        &self,
        v: V,
        lookup_key: V,
        k_value: u32,
        ext_bools: &[V],
        b_mask: u32,
        fallback_v: Option<V>,
        memo: &mut HashMap<u32, Option<u64>>,
        depth: u16,
    ) -> Option<u64> {
        // Return encoding: for i1 -> 0/1; for i32 -> low 32 bits; sentinel `u64::MAX` -> `fallback_v`.
        if let Some(c) = self.int_value(v) {
            return Some((c as u32) as u64);
        }
        if fallback_v == Some(v) {
            return Some(u64::MAX);
        }
        if let Some(pos) = ext_bools.iter().position(|&ext_bool| ext_bool == v) {
            return Some(((b_mask >> pos) & 1) as u64);
        }
        if depth == 0 {
            return None;
        }
        let V::Inst(instruction) = v else { return None };
        if let Some(&cached) = memo.get(&instruction) {
            return cached;
        }
        let resource = match self.insts[instruction as usize].op {
            Op::Cmp(p, left, right) => {
                let (ek, ck, is_eq) = self.cmp_key_eq_ne(v)?;
                let _ = (p, left, right);
                if ek != lookup_key {
                    None
                } else {
                    let eq = k_value == ck;
                    Some(u64::from(if is_eq { eq } else { !eq }))
                }
            }
            Op::Bin(operation, left, right, _)
                if self.is_i1_ty(self.insts[instruction as usize].ty) =>
            {
                let va = self.eval_pure_key_expr(
                    left,
                    lookup_key,
                    k_value,
                    ext_bools,
                    b_mask,
                    fallback_v,
                    memo,
                    depth - 1,
                )?;
                let vb = self.eval_pure_key_expr(
                    right,
                    lookup_key,
                    k_value,
                    ext_bools,
                    b_mask,
                    fallback_v,
                    memo,
                    depth - 1,
                )?;
                let (ba, bb) = (va != 0, vb != 0);
                let output = match operation {
                    Bin::And => ba && bb,
                    Bin::Or => ba || bb,
                    Bin::Xor => ba ^ bb,
                    _ => return None,
                };
                Some(u64::from(output))
            }
            Op::Select(c, t, f) => {
                let vc = self.eval_pure_key_expr(
                    c,
                    lookup_key,
                    k_value,
                    ext_bools,
                    b_mask,
                    fallback_v,
                    memo,
                    depth - 1,
                )?;
                if vc != 0 {
                    self.eval_pure_key_expr(
                        t,
                        lookup_key,
                        k_value,
                        ext_bools,
                        b_mask,
                        fallback_v,
                        memo,
                        depth - 1,
                    )
                } else {
                    self.eval_pure_key_expr(
                        f,
                        lookup_key,
                        k_value,
                        ext_bools,
                        b_mask,
                        fallback_v,
                        memo,
                        depth - 1,
                    )
                }
            }
            _ => None,
        };
        memo.insert(instruction, resource);
        resource
    }

    /// Collect all `Cmp(EQ|NE, key, K)` keys referenced in pure expression `v`.
    fn collect_expr_keys(
        &self,
        v: V,
        lookup_key: V,
        output: &mut Vec<u32>,
        visited: &mut HashSet<u32>,
        depth: u8,
    ) -> bool {
        if self.int_value(v).is_some() {
            return true;
        }
        if depth == 0 {
            return false;
        }
        let V::Inst(instruction) = v else {
            return false;
        };
        if !visited.insert(instruction) {
            return true;
        }
        match self.insts[instruction as usize].op {
            Op::Cmp(..) => {
                if let Some((ek, ck, _)) = self.cmp_key_eq_ne(v)
                    && ek == lookup_key
                {
                    output.push(ck);
                    true
                } else {
                    false
                }
            }
            Op::Bin(Bin::And | Bin::Or | Bin::Xor, left, right, _)
                if self.is_i1_ty(self.insts[instruction as usize].ty) =>
            {
                self.collect_expr_keys(left, lookup_key, output, visited, depth - 1)
                    && self.collect_expr_keys(right, lookup_key, output, visited, depth - 1)
            }
            Op::Select(c, t, f) => {
                self.collect_expr_keys(c, lookup_key, output, visited, depth - 1)
                    && self.collect_expr_keys(t, lookup_key, output, visited, depth - 1)
                    && self.collect_expr_keys(f, lookup_key, output, visited, depth - 1)
            }
            _ => false,
        }
    }

    fn fold_cfg_compare_cascades(
        &mut self,
        lut_cache: &mut HashMap<Vec<u32>, V>,
        lut_sequence: &mut u32,
    ) -> bool {
        let block_count = self.blocks.len();
        let mut predicates: Vec<Vec<usize>> = vec![Vec::new(); block_count];
        for (index, block) in self.blocks.iter().enumerate() {
            match block.term {
                Some(Term::Br(t)) => predicates[t].push(index),
                Some(Term::CondBr(_, t, f)) => {
                    predicates[t].push(index);
                    if f != t {
                        predicates[f].push(index);
                    }
                }
                _ => {}
            }
        }
        // Build inst -> owning block map and inst use-counts to guarantee zero escaping values
        // from intermediate blocks we bypass.
        let mut inst_block: Vec<Option<usize>> = vec![None; self.insts.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            for &identifier in &block.phis {
                inst_block[identifier as usize] = Some(index);
            }
            for &identifier in &block.body {
                inst_block[identifier as usize] = Some(index);
            }
        }
        let mut modified = false;
        let mut visited_heads: HashSet<usize> = HashSet::default();

        for head in 0..block_count {
            if visited_heads.contains(&head) {
                continue;
            }
            let Some(Term::CondBr(c0, t0, f0)) = self.blocks[head].term else {
                continue;
            };
            let Some((lookup_key, k0, eq0)) = self.cmp_key_eq_ne(c0) else {
                continue;
            };

            // Determine join block from the first matched arm.
            let (m0, n0) = if eq0 { (t0, f0) } else { (f0, t0) };
            let is_empty_tramp = |number: usize| -> Option<usize> {
                let block = &self.blocks[number];
                if block.phis.is_empty() && block.body.is_empty() && predicates[number].len() == 1 {
                    if let Some(Term::Br(target)) = block.term {
                        return Some(target);
                    }
                }
                None
            };
            let (join, first_predicate) = if let Some(target) = is_empty_tramp(m0) {
                (target, m0)
            } else {
                (m0, head)
            };
            if self.blocks[join].phis.len() != 1 {
                continue;
            }
            let phi_id = self.blocks[join].phis[0];
            if !self.is_i32_ty(self.insts[phi_id as usize].ty) {
                continue;
            }
            let Op::Phi(ref inc_vec) = self.insts[phi_id as usize].op else {
                continue;
            };
            if inc_vec.len() < 6 {
                continue;
            }
            let inc_map: HashMap<usize, V> = inc_vec
                .iter()
                .map(|&(item, this_item)| (this_item, item))
                .collect();
            let Some(&first_value) = inc_map.get(&first_predicate) else {
                continue;
            };
            let Some(first_c) = self.int_value(first_value) else {
                continue;
            };

            // Walk the chain from `n0`.
            let mut cases: Vec<(u32, u32)> = vec![(k0, first_c as u32)];
            let mut chain_exit_predicates: HashSet<usize> = HashSet::default();
            chain_exit_predicates.insert(first_predicate);
            let mut bypass_blocks: HashSet<usize> = HashSet::default();
            if first_predicate != head {
                bypass_blocks.insert(first_predicate);
            }

            let mut current = n0;
            let mut tail_value: Option<V> = None;
            let mut succeeded = true;
            let mut steps = 0usize;
            while steps < 64 {
                steps += 1;
                if current == join {
                    succeeded = false;
                    break;
                }
                if predicates[current].len() != 1 || !self.blocks[current].phis.is_empty() {
                    succeeded = false;
                    break;
                }
                bypass_blocks.insert(current);
                match self.blocks[current].term {
                    Some(Term::Br(target)) if target == join => {
                        if let Some(&tv) = inc_map.get(&current) {
                            chain_exit_predicates.insert(current);
                            tail_value = Some(tv);
                        } else {
                            succeeded = false;
                        }
                        break;
                    }
                    Some(Term::CondBr(ci, ti, fi)) => {
                        if let Some((ki_v, ki, eqi)) = self.cmp_key_eq_ne(ci)
                            && ki_v == lookup_key
                            && self.blocks[current].body.len() == 1
                            && V::Inst(self.blocks[current].body[0]) == ci
                        {
                            let (mi, ni) = if eqi { (ti, fi) } else { (fi, ti) };
                            let predicate_for_join = if mi == join {
                                current
                            } else if is_empty_tramp(mi) == Some(join) {
                                bypass_blocks.insert(mi);
                                mi
                            } else {
                                succeeded = false;
                                break;
                            };
                            let Some(&mv) = inc_map.get(&predicate_for_join) else {
                                succeeded = false;
                                break;
                            };
                            let Some(mc) = self.int_value(mv) else {
                                succeeded = false;
                                break;
                            };
                            cases.push((ki, mc as u32));
                            chain_exit_predicates.insert(predicate_for_join);
                            current = ni;
                        } else {
                            succeeded = false;
                            break;
                        }
                    }
                    _ => {
                        succeeded = false;
                        break;
                    }
                }
            }
            if !succeeded || tail_value.is_none() || cases.len() < 6 {
                continue;
            }
            let tail_v = tail_value.unwrap();

            // Verify tail block has zero side effects and zero values escaping outside `bypass_blocks` + `phi_id`.
            let mut tail_keys: Vec<u32> = Vec::new();
            let mut key_seen: HashSet<u32> = HashSet::default();
            if !self.collect_expr_keys(tail_v, lookup_key, &mut tail_keys, &mut key_seen, 32) {
                continue;
            }
            let mut pure_bypass = true;
            for &bypass_block in &bypass_blocks {
                for &id in &self.blocks[bypass_block].body {
                    if !matches!(
                        self.insts[id as usize].op,
                        Op::Cmp(..) | Op::Bin(..) | Op::Select(..)
                    ) {
                        pure_bypass = false;
                        break;
                    }
                }
                if !pure_bypass {
                    break;
                }
            }
            if !pure_bypass {
                continue;
            }
            // Check no instruction outside `bypass_blocks` (except `phi_id`) uses any inst defined in `bypass_blocks`.
            let mut escapes = false;
            for (index, block) in self.blocks.iter().enumerate() {
                if bypass_blocks.contains(&index) {
                    continue;
                }
                for &identifier in block.phis.iter().chain(block.body.iter()) {
                    if identifier == phi_id {
                        continue;
                    }
                    let uses_bypass = |v: V| matches!(v, V::Inst(u) if inst_block.get(u as usize).copied().flatten().is_some_and(|ub| bypass_blocks.contains(&ub)));
                    let hit = match &self.insts[identifier as usize].op {
                        Op::Bin(_, x, y, _)
                        | Op::Cmp(_, x, y)
                        | Op::Store(x, y)
                        | Op::AtomicRmw(_, x, y) => uses_bypass(*x) || uses_bypass(*y),
                        Op::Cast(_, x) | Op::Extract(x, _) | Op::Load(x) => uses_bypass(*x),
                        Op::Select(x, y, z) | Op::CmpXchg(x, y, z) => {
                            uses_bypass(*x) || uses_bypass(*y) || uses_bypass(*z)
                        }
                        Op::Call(_, arguments) => {
                            arguments.iter().any(|&argument| uses_bypass(argument))
                        }
                        Op::Phi(inc) => inc.iter().any(|&(item, _)| uses_bypass(item)),
                        Op::Gep(_, base, idxs) => {
                            uses_bypass(*base) || idxs.iter().any(|&idx| uses_bypass(idx))
                        }
                    };
                    if hit {
                        escapes = true;
                        break;
                    }
                }
                if let Some(Term::CondBr(c, _, _)) = block.term {
                    if matches!(c, V::Inst(u) if inst_block.get(u as usize).copied().flatten().is_some_and(|ub| bypass_blocks.contains(&ub)))
                    {
                        escapes = true;
                    }
                }
                if escapes {
                    break;
                }
            }
            if escapes {
                continue;
            }

            // Compute table domain [0..=max_k] with max_k < 64.
            let maximum_k = cases
                .iter()
                .map(|&(item, _)| item)
                .chain(tail_keys.iter().copied())
                .max()
                .unwrap_or(0);
            if maximum_k >= 64 {
                continue;
            }
            let n_entries = (maximum_k + 1) as usize;
            let mut eval_memo = HashMap::default();
            let Some(definition_raw) = self.eval_pure_key_expr(
                tail_v,
                lookup_key,
                u32::MAX,
                &[],
                0,
                None,
                &mut eval_memo,
                32,
            ) else {
                continue;
            };
            if definition_raw == u64::MAX {
                continue;
            }
            let default_value = definition_raw as u32;
            let mut table = vec![default_value; n_entries];
            let mut table_ok = true;
            for index in 0..n_entries as u32 {
                // First matching case in chain order wins; otherwise tail_v evaluated at k!
                if let Some(&(_, cv)) = cases.iter().find(|&&(ck, _)| ck == index) {
                    table[index as usize] = cv;
                } else {
                    eval_memo.clear();
                    if let Some(tv) = self.eval_pure_key_expr(
                        tail_v,
                        lookup_key,
                        index,
                        &[],
                        0,
                        None,
                        &mut eval_memo,
                        32,
                    ) && tv != u64::MAX
                    {
                        table[index as usize] = tv as u32;
                    } else {
                        table_ok = false;
                        break;
                    }
                }
            }
            if !table_ok {
                continue;
            }

            // Emit LUT lookup at the end of `head` and redirect `head -> join`!
            let or_make_lut = self.get_or_make_lut(&table, lut_cache, lut_sequence);
            let n_const = self.i32(n_entries as u32);
            let zero = self.i32(0);
            let definition_c = self.i32(default_value);
            let in_range = self.cmp(head, pred::IULT, lookup_key, n_const);
            let index = self.select(head, in_range, lookup_key, zero);
            let pointer = self.element(head, or_make_lut, index);
            let loaded = self.load(head, pointer);
            let resource = self.select(head, in_range, loaded, definition_c);
            self.blocks[head].term = Some(Term::Br(join));

            // Update `phi_id` in `join`.
            let remaining: Vec<(V, usize)> = if let Op::Phi(inc) = &self.insts[phi_id as usize].op {
                inc.iter()
                    .copied()
                    .filter(|&(_, pb)| !chain_exit_predicates.contains(&pb))
                    .collect()
            } else {
                unreachable!()
            };
            if remaining.is_empty() {
                self.blocks[join].phis.clear();
                self.replace_inst_uses(phi_id, resource);
            } else {
                let mut new_inc = remaining;
                new_inc.push((resource, head));
                self.insts[phi_id as usize].op = Op::Phi(new_inc);
            }
            visited_heads.insert(head);
            for &bypass_block in &bypass_blocks {
                visited_heads.insert(bypass_block);
                self.blocks[bypass_block].body.clear();
                self.blocks[bypass_block].term = None;
            }
            modified = true;
        }
        modified
    }

    fn fold_select_compare_cascades(
        &mut self,
        lut_cache: &mut HashMap<Vec<u32>, V>,
        lut_sequence: &mut u32,
    ) -> bool {
        let mut modified = false;
        let block_count = self.blocks.len();
        for index in 0..block_count {
            // Find maximal chains of `Select` i32 instructions inside block `b`.
            let content = self.blocks[index].body.clone();
            let in_block: HashSet<u32> = content.iter().copied().collect();
            // Track instructions already subsumed into a folded cascade so we always fold
            // maximal cascades without letting unrelated downstream selects hide a cascade root!
            let mut folded_instructions: HashSet<u32> = HashSet::default();
            for &root_id in content.iter().rev() {
                if folded_instructions.contains(&root_id)
                    || !self.is_i32_ty(self.insts[root_id as usize].ty)
                {
                    continue;
                }
                if !matches!(self.insts[root_id as usize].op, Op::Select(..)) {
                    continue;
                }
                // Count chain length of nested i32 selects in `b` first (cheap prefilter >= 6).
                let mut sel_count = 0usize;
                let mut stack = vec![root_id];
                let mut seen_sel = HashSet::default();
                let mut lookup_key: Option<V> = None;
                let mut keys: Vec<u32> = Vec::new();
                let mut ext_bools: Vec<V> = Vec::new();
                let mut fallback_v: Option<V> = None;
                let mut valid = true;

                while let Some(current_id) = stack.pop() {
                    if !seen_sel.insert(current_id) {
                        continue;
                    }
                    if seen_sel.len() > 1024 {
                        valid = false;
                        break;
                    }
                    match self.insts[current_id as usize].op {
                        Op::Select(c, t, f)
                            if self.is_i32_ty(self.insts[current_id as usize].ty) =>
                        {
                            sel_count += 1;
                            if let V::Inst(instruction) = c
                                && in_block.contains(&instruction)
                            {
                                stack.push(instruction);
                            } else if self.int_value(c).is_none() {
                                if !ext_bools.contains(&c) {
                                    ext_bools.push(c);
                                }
                            }
                            for arm in [t, f] {
                                if self.int_value(arm).is_some() {
                                    continue;
                                }
                                if let V::Inst(ai) = arm
                                    && in_block.contains(&ai)
                                    && matches!(self.insts[ai as usize].op, Op::Select(..))
                                {
                                    stack.push(ai);
                                } else if fallback_v.is_none() || fallback_v == Some(arm) {
                                    fallback_v = Some(arm);
                                } else {
                                    valid = false;
                                }
                            }
                        }
                        Op::Select(c, t, f)
                            if self.is_i1_ty(self.insts[current_id as usize].ty) =>
                        {
                            for operation_v in [c, t, f] {
                                if self.int_value(operation_v).is_some() {
                                    continue;
                                }
                                if let V::Inst(oi) = operation_v
                                    && in_block.contains(&oi)
                                    && matches!(
                                        self.insts[oi as usize].op,
                                        Op::Cmp(..)
                                            | Op::Bin(Bin::And | Bin::Or | Bin::Xor, _, _, _)
                                            | Op::Select(..)
                                    )
                                {
                                    stack.push(oi);
                                } else if !ext_bools.contains(&operation_v) {
                                    ext_bools.push(operation_v);
                                }
                            }
                        }
                        Op::Bin(Bin::And | Bin::Or | Bin::Xor, a, bb, _)
                            if self.is_i1_ty(self.insts[current_id as usize].ty) =>
                        {
                            for operation_v in [a, bb] {
                                if self.int_value(operation_v).is_some() {
                                    continue;
                                }
                                if let V::Inst(oi) = operation_v
                                    && in_block.contains(&oi)
                                    && matches!(
                                        self.insts[oi as usize].op,
                                        Op::Cmp(..)
                                            | Op::Bin(Bin::And | Bin::Or | Bin::Xor, _, _, _)
                                            | Op::Select(..)
                                    )
                                {
                                    stack.push(oi);
                                } else if !ext_bools.contains(&operation_v) {
                                    ext_bools.push(operation_v);
                                }
                            }
                        }
                        Op::Cmp(..) => {
                            if let Some((ek, ck, _)) = self.cmp_key_eq_ne(V::Inst(current_id)) {
                                match lookup_key {
                                    None => lookup_key = Some(ek),
                                    Some(k0) if k0 == ek => {}
                                    _ => {
                                        if !ext_bools.contains(&V::Inst(current_id)) {
                                            ext_bools.push(V::Inst(current_id));
                                        }
                                        continue;
                                    }
                                }
                                keys.push(ck);
                            } else if !ext_bools.contains(&V::Inst(current_id)) {
                                ext_bools.push(V::Inst(current_id));
                            }
                        }
                        _ => {
                            valid = false;
                            break;
                        }
                    }
                    if ext_bools.len() > 3 || !valid {
                        valid = false;
                        break;
                    }
                }
                if !valid || sel_count < 6 || keys.len() < 6 {
                    continue;
                }
                let Some(key_v) = lookup_key else { continue };
                let maximum_k = keys.iter().copied().max().unwrap_or(0);
                if maximum_k >= 64 {
                    continue;
                }
                let n_entries = (maximum_k + 1) as usize;
                let n_rows = 1usize << ext_bools.len();
                let mut active_rows: Vec<usize> = Vec::new();
                let mut active_table: Option<(Vec<u64>, u64)> = None;
                let mut inactive_value: Option<u64> = None;
                let mut eval_ok = true;
                let mut memo = HashMap::default();

                for table_row in 0..n_rows {
                    let mut row_tbl = Vec::with_capacity(n_entries);
                    for this_index in 0..n_entries as u32 {
                        memo.clear();
                        let Some(value) = self.eval_pure_key_expr(
                            V::Inst(root_id),
                            key_v,
                            this_index,
                            &ext_bools,
                            table_row as u32,
                            fallback_v,
                            &mut memo,
                            512,
                        ) else {
                            eval_ok = false;
                            break;
                        };
                        row_tbl.push(value);
                    }
                    if !eval_ok {
                        break;
                    }
                    memo.clear();
                    let Some(other_value) = self.eval_pure_key_expr(
                        V::Inst(root_id),
                        key_v,
                        u32::MAX,
                        &ext_bools,
                        table_row as u32,
                        fallback_v,
                        &mut memo,
                        64,
                    ) else {
                        eval_ok = false;
                        break;
                    };
                    let all_same = row_tbl
                        .iter()
                        .all(|&this_row_tbl| this_row_tbl == other_value);
                    if all_same {
                        match inactive_value {
                            None => inactive_value = Some(other_value),
                            Some(iv) if iv == other_value => {}
                            _ => {
                                eval_ok = false;
                                break;
                            }
                        }
                    } else {
                        active_rows.push(table_row);
                        match &active_table {
                            None => active_table = Some((row_tbl, other_value)),
                            Some((t0, o0)) if *t0 == row_tbl && *o0 == other_value => {}
                            _ => {
                                eval_ok = false;
                                break;
                            }
                        }
                    }
                }
                if !eval_ok || active_rows.is_empty() {
                    continue;
                }
                let (tbl_raw, other_raw) = active_table.unwrap();
                // Every entry of the LUT itself must be a concrete u32 constant (not symbolic fallback_v).
                if tbl_raw.iter().any(|&this_tbl_raw| this_tbl_raw == u64::MAX) {
                    continue;
                }
                let table_u32: Vec<u32> = tbl_raw
                    .iter()
                    .map(|&this_tbl_raw| this_tbl_raw as u32)
                    .collect();
                let or_make_lut = self.get_or_make_lut(&table_u32, lut_cache, lut_sequence);

                // Find exact insertion point (at `root_id` in `self.blocks[b].body`) so `key_v`,
                // `ext_bools`, and `fallback_v` all dominate the LUT lookup.
                let Some(root_position) = self.blocks[index]
                    .body
                    .iter()
                    .position(|&identifier| identifier == root_id)
                else {
                    continue;
                };
                let pre_length = self.blocks[index].body.len();
                let n_const = self.i32(n_entries as u32);
                let zero = self.i32(0);
                let in_range = self.cmp(index, pred::IULT, key_v, n_const);
                let idx = self.select(index, in_range, key_v, zero);
                let pointer = self.element(index, or_make_lut, idx);
                let loaded = self.load(index, pointer);
                let other_v = if other_raw == u64::MAX {
                    fallback_v.unwrap()
                } else {
                    self.i32(other_raw as u32)
                };
                let lut_resource = self.select(index, in_range, loaded, other_v);

                let final_resource = if active_rows.len() == n_rows {
                    lut_resource
                } else {
                    // Build exact boolean formula for `active_rows` over `ext_bools` (len <= 2).
                    let t_bool = self.bool(true);
                    let mut condition: Option<V> = None;
                    for &table_row in &active_rows {
                        let mut term: Option<V> = None;
                        for (bit_i, &ext_bool) in ext_bools.iter().enumerate() {
                            let lit = if (table_row >> bit_i) & 1 != 0 {
                                ext_bool
                            } else {
                                self.bin(index, Bin::Xor, ext_bool, t_bool)
                            };
                            term = Some(match term {
                                None => lit,
                                Some(previous) => self.bin(index, Bin::And, previous, lit),
                            });
                        }
                        let term = term.unwrap();
                        condition = Some(match condition {
                            None => term,
                            Some(previous) => self.bin(index, Bin::Or, previous, term),
                        });
                    }
                    let inact_v = match inactive_value.unwrap() {
                        u64::MAX => fallback_v.unwrap(),
                        this_inactive_value => self.i32(this_inactive_value as u32),
                    };
                    self.select(index, condition.unwrap(), lut_resource, inact_v)
                };

                // Splice newly appended instructions right before `root_pos`!
                let added: Vec<u32> = self.blocks[index].body.drain(pre_length..).collect();
                self.blocks[index]
                    .body
                    .splice(root_position..root_position, added);
                self.replace_inst_uses(root_id, final_resource);
                folded_instructions.extend(seen_sel.iter().copied());
                modified = true;
            }
        }
        modified
    }

    pub(super) fn pass_memfence(&mut self, _ctx: &OptContext) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let effects = self.effects();
        let tree = self.dominator_tree();
        let reached = self.reached();
        let summary = self.mem_summary(&reached, &effects);
        let mut removed = vec![false; self.insts.len()];
        let mut modified = false;

        // Step 1: Strip read-only resource-class bits from memory-only barriers
        // (mode & BARRIER_SYNC == 0). Never modify execution syncs here.
        if !summary.has_rovs {
            for &item in &tree.order {
                let content = self.blocks[item].body.clone();
                for this_item in content {
                    let Some(mut chosen_mode) = self.barrier_mode(this_item) else {
                        continue;
                    };
                    if chosen_mode & BARRIER_SYNC != 0 {
                        continue;
                    }
                    let initial = chosen_mode;
                    if !summary.has_lds_write {
                        chosen_mode &= !BARRIER_TGSM;
                    }
                    if !summary.has_uav_write && !summary.has_uav_read {
                        chosen_mode &= !(BARRIER_UAV_GLOBAL | BARRIER_UAV_GROUP);
                    }
                    if chosen_mode == 0 {
                        removed[this_item as usize] = true;
                        modified = true;
                    } else if chosen_mode != initial {
                        self.set_barrier_mode(this_item, chosen_mode);
                        modified = true;
                    }
                }
            }
        }

        // Step 2: Within straight-line basic blocks, coalesce adjacent
        // memory-only barriers with no intervening memory ops of their classes.
        // Never cross atomics, outputs, discard, ROVs, or external sync.
        for &item in &tree.order {
            let content = self.blocks[item].body.clone();
            // `(inst, mode, is_mem_only)`
            let mut previous: Option<(u32, u32, bool)> = None;
            let mut dirty_mask: u32 = 0;

            for this_item in content {
                if removed[this_item as usize] {
                    continue;
                }
                if let Some(chosen_mode) = self.barrier_mode(this_item) {
                    let is_memory_only = (chosen_mode & BARRIER_SYNC) == 0;
                    if is_memory_only {
                        if let Some((previous_i, previous_mode, previous_memory_only)) = previous {
                            let previous_fence = previous_mode & !BARRIER_SYNC;
                            if previous_memory_only
                                && (chosen_mode & dirty_mask) == 0
                                && (previous_fence & dirty_mask) == 0
                            {
                                // Neither barrier's memory class was touched between them:
                                // coalesce into `prev_i`.
                                let combined = previous_fence | chosen_mode;
                                if combined != previous_fence {
                                    self.set_barrier_mode(previous_i, combined);
                                }
                                removed[this_item as usize] = true;
                                previous = Some((previous_i, combined, true));
                                modified = true;
                                continue;
                            }
                            if (chosen_mode & !previous_fence) == 0
                                && (chosen_mode & dirty_mask) == 0
                            {
                                // `prev` already fenced all of `mode`'s classes and none
                                // of those classes were accessed since `prev`.
                                removed[this_item as usize] = true;
                                modified = true;
                                continue;
                            }
                        }
                        previous = Some((this_item, chosen_mode, true));
                        dirty_mask = 0;
                    } else {
                        // Execution sync barrier: never modify/coalesce it, but record
                        // its fence bits so an immediately following redundant
                        // memory-only barrier can be dropped.
                        previous = Some((this_item, chosen_mode, false));
                        dirty_mask = 0;
                    }
                    continue;
                }

                let effective = self.inst_mem_effect(this_item, &effects);
                if effective.lds_atomic
                    || effective.uav_atomic
                    || effective.rov
                    || effective.other_write
                {
                    // Hard fence boundary: NEVER coalesce across atomics, ROVs,
                    // outputs, or discard.
                    previous = None;
                    dirty_mask = 0;
                    continue;
                }
                if effective.lds_read || effective.lds_write {
                    dirty_mask |= BARRIER_TGSM;
                }
                if effective.uav_read || effective.uav_write {
                    dirty_mask |= BARRIER_UAV_GLOBAL | BARRIER_UAV_GROUP;
                }
            }
        }

        if modified {
            let replacement = vec![None; self.insts.len()];
            self.apply_rewrites(&replacement, &removed);
        }
        modified
    }
}

// ---- Data structures ----

#[derive(Default, Clone, Copy)]
struct MemSummary {
    has_lds_read: bool,
    has_lds_write: bool,
    has_uav_read: bool,
    has_uav_write: bool,
    has_rovs: bool,
    has_atomics: bool,
    has_other_writes: bool,
}

#[derive(Default, Clone, Copy)]
struct InstMemEffect {
    lds_read: bool,
    lds_write: bool,
    lds_atomic: bool,
    uav_read: bool,
    uav_write: bool,
    uav_atomic: bool,
    rov: bool,
    other_write: bool,
}

struct NaturalLoop {
    header: usize,
    latches: Vec<usize>,
    body: HashSet<usize>,
    preheader: Option<usize>,
}

struct Uniformity {
    val_group: Vec<bool>,
    val_wave: Vec<bool>,
    block_div_group: Vec<bool>,
    #[allow(dead_code)]
    block_div_wave: Vec<bool>,
    block_ever_div_group: Vec<bool>,
    block_ever_div_wave: Vec<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct URange {
    bits: u32,
    lo: u64,
    hi: u64,
    known_zeros: u64,
    known_ones: u64,
}

impl URange {
    fn full(bit_pattern: u32) -> Self {
        let mask_result = mask(bit_pattern);
        Self {
            bits: bit_pattern,
            lo: 0,
            hi: mask_result,
            known_zeros: 0,
            known_ones: 0,
        }
    }

    fn constant(bit_pattern: u32, number: u64) -> Self {
        let mask_result = mask(bit_pattern);
        let k = number & mask_result;
        Self {
            bits: bit_pattern,
            lo: k,
            hi: k,
            known_zeros: mask_result & !k,
            known_ones: k,
        }
    }

    fn interval(bit_pattern: u32, low: u64, high: u64) -> Self {
        let mask_result = mask(bit_pattern);
        let low = low.min(mask_result);
        let high = high.min(mask_result).max(low);
        Self {
            bits: bit_pattern,
            lo: low,
            hi: high,
            known_zeros: known_zeros_from_hi(bit_pattern, high),
            known_ones: if low == high { low } else { 0 },
        }
    }

    fn union(self, another: Self) -> Self {
        let low = self.lo.min(another.lo);
        let high = self.hi.max(another.hi);
        Self {
            bits: self.bits,
            lo: low,
            hi: high,
            known_zeros: (self.known_zeros & another.known_zeros)
                | known_zeros_from_hi(self.bits, high),
            known_ones: self.known_ones & another.known_ones,
        }
    }

    fn intersect(self, another: Self) -> Option<Self> {
        let low = self.lo.max(another.lo);
        let high = self.hi.min(another.hi);
        if low > high {
            return None;
        }
        Some(Self {
            bits: self.bits,
            lo: low,
            hi: high,
            known_zeros: (self.known_zeros
                | another.known_zeros
                | known_zeros_from_hi(self.bits, high))
                & mask(self.bits),
            known_ones: (self.known_ones | another.known_ones) & mask(self.bits),
        })
    }
}

fn known_zeros_from_hi(bit_pattern: u32, high: u64) -> u64 {
    let mask_result = mask(bit_pattern);
    if high == 0 {
        return mask_result;
    }
    let lead = high.leading_zeros();
    let keep = if lead == 0 {
        u64::MAX
    } else {
        u64::MAX >> lead
    };
    mask_result & !keep
}

fn invert_ucmp(number: u8) -> u8 {
    match number {
        pred::EQ => pred::NE,
        pred::NE => pred::EQ,
        pred::IUGT => pred::IULE,
        pred::IULE => pred::IUGT,
        pred::IUGE => pred::IULT,
        pred::IULT => pred::IUGE,
        _ => number,
    }
}

fn swap_ucmp(number: u8) -> u8 {
    match number {
        pred::IUGT => pred::IULT,
        pred::IULT => pred::IUGT,
        pred::IUGE => pred::IULE,
        pred::IULE => pred::IUGE,
        _ => number,
    }
}

fn eval_ucmp_range(number: u8, u_range: URange, this_u_range: URange) -> Option<bool> {
    match number {
        pred::IULT => {
            if u_range.hi < this_u_range.lo {
                Some(true)
            } else if u_range.lo >= this_u_range.hi {
                Some(false)
            } else {
                None
            }
        }
        pred::IULE => {
            if u_range.hi <= this_u_range.lo {
                Some(true)
            } else if u_range.lo > this_u_range.hi {
                Some(false)
            } else {
                None
            }
        }
        pred::IUGT => {
            if u_range.lo > this_u_range.hi {
                Some(true)
            } else if u_range.hi <= this_u_range.lo {
                Some(false)
            } else {
                None
            }
        }
        pred::IUGE => {
            if u_range.lo >= this_u_range.hi {
                Some(true)
            } else if u_range.hi < this_u_range.lo {
                Some(false)
            } else {
                None
            }
        }
        pred::EQ => {
            if u_range.hi < this_u_range.lo || this_u_range.hi < u_range.lo {
                Some(false)
            } else if u_range.lo == u_range.hi
                && this_u_range.lo == this_u_range.hi
                && u_range.lo == this_u_range.lo
            {
                Some(true)
            } else {
                None
            }
        }
        pred::NE => eval_ucmp_range(pred::EQ, u_range, this_u_range).map(|item| !item),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit;
    use crate::emit::bitcode::opt::FACTS;
    use crate::emit::bitcode::opt::FIRST;
    use crate::emit::bitcode::opt::LOADS;
    use crate::emit::bitcode::opt::REUSE;
    use crate::emit::bitcode::opt::{
        BARRIER, DEAD, DESCHOIST, FOLD, LDSRANGE, MEMFENCE, WAVESPLIT,
    };
    use crate::emit::bitcode::{Attr, Rmw};

    const BASE_OPTS: u32 = DEAD | FOLD | REUSE | FACTS | LOADS | FIRST;

    fn module_with_a_call_dropped_by_dead_code_elimination() -> (crate::emit::shader::Shader, u32) {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(false);
        let record = s.entry;
        let header = s.m.new_block();
        let exit = s.m.new_block();
        let zero = s.m.i32(0);
        let single = s.m.i32(1);
        let finish = s.m.i32(4);
        let V::Inst(dead) = s.op(
            record,
            "unaryBits.i32",
            Attr::ReadNone,
            s.t.i32,
            31,
            &[single],
        ) else {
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
        assert!(!s.m.blocks[record].body.contains(&dead));
        assert!(
            matches!(s.m.insts[dead as usize].op, Op::Call(f, _) if f as usize >= s.m.funcs.len())
        );
        (s, dead)
    }

    #[test]
    fn deschoist_ignores_calls_removed_by_dead_code_elimination() {
        let (mut s, _) = module_with_a_call_dropped_by_dead_code_elimination();
        let context = compute_ctx([64, 1, 1], Some(32), 32);
        s.m.deschoist_loops(&context, false);
        assert!(s.m.well_formed().is_ok());
    }

    #[test]
    fn handle_helpers_read_calls_dropped_by_dead_code_elimination_as_unknown() {
        let (s, dead) = module_with_a_call_dropped_by_dead_code_elimination();
        let Op::Call(f, _) = s.m.insts[dead as usize].op else {
            unreachable!()
        };
        assert_eq!(s.m.dx_name(f), "");
        assert_eq!(s.m.handle_annotation(V::Inst(dead)), None);
        assert!(!s.m.is_host_table_handle(V::Inst(dead)));
        assert!(!s.m.is_slot_shifts_handle(V::Inst(dead)));
        let instruction_count = s.m.insts.len();
        assert_eq!(
            s.m.inst_uniformity(
                dead,
                &vec![true; instruction_count],
                &vec![true; instruction_count],
                false
            ),
            (false, false)
        );
    }

    fn module_with_a_dead_call_and_a_live_call(
        alive: &str,
        live_opcode: u32,
    ) -> (crate::emit::shader::Shader, u32, u32) {
        use crate::emit::shader::Shader;
        let mut this_shader = Shader::new(false);
        let record = this_shader.entry;
        let header = this_shader.m.new_block();
        let exit = this_shader.m.new_block();
        let zero = this_shader.m.i32(0);
        let single = this_shader.m.i32(1);
        let V::Inst(dead) = this_shader.op(
            record,
            "unaryBits.i32",
            Attr::ReadNone,
            this_shader.t.i32,
            31,
            &[single],
        ) else {
            unreachable!()
        };
        let live_arguments: &[V] = if live_opcode == 31 { &[single] } else { &[] };
        let finish = this_shader.op(
            record,
            alive,
            Attr::ReadNone,
            this_shader.t.i32,
            live_opcode,
            live_arguments,
        );
        this_shader.m.terminate(record, Term::Br(header));
        let iv = this_shader.m.phi(header, this_shader.t.i32);
        let following = this_shader.m.bin(header, Bin::Add, iv, single);
        this_shader
            .m
            .set_phi(iv, vec![(zero, record), (following, header)]);
        let more = this_shader.m.cmp(header, pred::IULT, following, finish);
        this_shader
            .m
            .terminate(header, Term::CondBr(more, header, exit));
        this_shader.m.terminate(exit, Term::Ret);
        this_shader.m.drop_dead();
        assert!(!this_shader.m.placed()[dead as usize]);
        assert!(this_shader.m.well_formed().is_ok());
        let V::Inst(alive) = finish else {
            unreachable!()
        };
        (this_shader, dead, alive)
    }

    fn reads_as_unknown(this_shader: &crate::emit::shader::Shader, dead: u32) -> bool {
        let Op::Call(f, _) = this_shader.m.insts[dead as usize].op else {
            unreachable!()
        };
        let instruction_count = this_shader.m.insts.len();
        this_shader.m.dx_name(f).is_empty()
            && this_shader.m.inst_uniformity(
                dead,
                &vec![true; instruction_count],
                &vec![true; instruction_count],
                false,
            ) == (false, false)
    }

    #[test]
    fn dead_call_reads_as_unknown_when_its_old_id_now_names_a_live_function() {
        let (s, dead, alive) = module_with_a_dead_call_and_a_live_call("waveGetLaneCount", 112);
        let Op::Call(f, _) = s.m.insts[alive as usize].op else {
            unreachable!()
        };
        assert_eq!(s.m.dx_name(f), "waveGetLaneCount");
        assert!(reads_as_unknown(&s, dead));
    }

    #[test]
    fn dead_call_reads_as_unknown_when_no_function_is_dropped() {
        let (s, dead, alive) = module_with_a_dead_call_and_a_live_call("unaryBits.i32", 31);
        let Op::Call(f, _) = s.m.insts[alive as usize].op else {
            unreachable!()
        };
        assert_eq!(s.m.dx_name(f), "unaryBits.i32");
        assert!(reads_as_unknown(&s, dead));
    }

    fn compute_ctx(threads: [u32; 3], wave_size: Option<u32>, host_wave: u32) -> OptContext {
        OptContext {
            is_compute: true,
            is_mesh: false,
            threads: Some(threads),
            wave_size,
            host_wave,
            title_lds_dwords: 64,
            total_lds_dwords: 128,
        }
    }

    fn base_module() -> (Module, usize) {
        let mut module = Module::default();
        let void = module.void();
        let main_ty = module.func_ty(void, vec![]);
        module.ptr(main_ty);
        module.function("main", main_ty, None, true);
        let block = module.new_block();
        (module, block)
    }

    fn count_barriers(module: &Module) -> usize {
        module
            .blocks
            .iter()
            .flat_map(|block| &block.body)
            .filter(|&&item| module.barrier_mode(item).is_some())
            .count()
    }

    #[test]
    fn d2_1_barrier_removes_redundant_and_preserves_lds_dataflow() {
        let (mut m, b) = base_module();
        let i32t = m.int(32);
        let void = m.void();
        let arr = m.array(64, i32t);
        let lds = m.global("lds", arr, 3);
        let bty = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(bty);
        let bar = m.function("dx.op.barrier", bty, Some(Attr::NoDuplicate), false);

        let (op80, m_sync, zero, single) = (m.i32(80), m.i32(1 | 8), m.i32(0), m.i32(1));
        let p0 = m.element(b, lds, zero);
        m.store(b, p0, single);
        // Two consecutive barriers with nothing between them -> second is redundant!
        m.call(b, bar, vec![op80, m_sync]);
        m.call(b, bar, vec![op80, m_sync]);
        let load_result = m.load(b, p0);
        // Barrier after LDS read and before next write must stay!
        m.call(b, bar, vec![op80, m_sync]);
        m.store(b, p0, load_result);
        m.terminate(b, Term::Ret);

        let context = compute_ctx([64, 1, 1], Some(32), 32);
        m.optimise_with(BASE_OPTS | BARRIER, &context);
        assert_eq!(
            count_barriers(&m),
            2,
            "redundant barrier gone; dataflow barriers kept"
        );
        m.write();
    }

    fn single_wave_barrier_modes(threads: [u32; 3]) -> Vec<u32> {
        let (mut m, b) = base_module();
        let i32t = m.int(32);
        let void = m.void();
        let arr = m.array(64, i32t);
        let lds = m.global("lds", arr, 3);
        let bty = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(bty);
        let bar = m.function("dx.op.barrier", bty, Some(Attr::NoDuplicate), false);

        let (op80, m_sync, zero, single) = (m.i32(80), m.i32(1 | 8), m.i32(0), m.i32(1));
        let p0 = m.element(b, lds, zero);
        m.store(b, p0, single);
        m.call(b, bar, vec![op80, m_sync]);
        let load_result = m.load(b, p0);
        m.store(b, p0, load_result);
        m.terminate(b, Term::Ret);

        let context = compute_ctx(threads, Some(32), 32);
        m.optimise_with(BASE_OPTS | BARRIER, &context);
        let modes = m.blocks[b]
            .body
            .iter()
            .filter_map(|&this_body| m.barrier_mode(this_body))
            .collect();
        m.write();
        modes
    }

    #[test]
    fn d2_1_barrier_single_wave_keeps_sync_beside_an_lds_fence() {
        assert_eq!(
            single_wave_barrier_modes([32, 1, 1]),
            [BARRIER_SYNC | BARRIER_TGSM]
        );
    }

    #[test]
    fn d2_1_barrier_single_thread_group_drops_the_lds_barrier() {
        assert_eq!(single_wave_barrier_modes([1, 1, 1]), Vec::<u32>::new());
    }

    fn barrier_modes_before_uav_read(chosen_mode: u32, passes: u32) -> Vec<u32> {
        let (mut m, b) = base_module();
        let i32t = m.int(32);
        let void = m.void();
        let arr = m.array(64, i32t);
        let lds = m.global("lds", arr, 3);
        let bty = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(bty);
        let bar = m.function("dx.op.barrier", bty, Some(Attr::NoDuplicate), false);
        let rty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(rty);
        let uav_load = m.function("dx.op.bufferLoad.i32", rty, Some(Attr::ReadOnly), false);

        let (op80, fence, zero, single) = (m.i32(80), m.i32(chosen_mode), m.i32(0), m.i32(1));
        let p0 = m.element(b, lds, zero);
        m.store(b, p0, single);
        m.call(b, bar, vec![op80, fence]);
        let visited = m.call(b, uav_load, vec![zero, zero]);
        let p1 = m.element(b, lds, single);
        m.store(b, p1, visited);
        m.terminate(b, Term::Ret);

        let context = compute_ctx([64, 1, 1], Some(32), 32);
        m.optimise_with(BASE_OPTS | passes, &context);
        let modes = m.blocks[b]
            .body
            .iter()
            .filter_map(|&this_body| m.barrier_mode(this_body))
            .collect();
        m.write();
        modes
    }

    #[test]
    fn d2_1_barrier_keeps_uav_fence_before_uav_reads_without_uav_writes() {
        let chosen_mode = BARRIER_SYNC | BARRIER_TGSM | BARRIER_UAV_GLOBAL;
        assert_eq!(
            barrier_modes_before_uav_read(chosen_mode, BARRIER),
            [chosen_mode]
        );
    }

    #[test]
    fn memory_only_uav_fence_before_uav_reads_survives_without_uav_writes() {
        for passes in [BARRIER, MEMFENCE, BARRIER | MEMFENCE] {
            assert_eq!(
                barrier_modes_before_uav_read(BARRIER_UAV_GLOBAL, passes),
                [BARRIER_UAV_GLOBAL]
            );
        }
    }

    #[test]
    fn d2_2_ldsrange_eliminates_proven_bounds_check_and_keeps_dynamic() {
        let (mut m, b) = base_module();
        let i32t = m.int(32);
        let arr = m.array(64, i32t);
        let lds = m.global("lds", arr, 3);
        let fty = m.func_ty(i32t, vec![i32t]);
        m.ptr(fty);
        let flat = m.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            fty,
            Some(Attr::ReadNone),
            false,
        );
        let rty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(rty);
        let dyn_load = m.function("dx.op.bufferLoad.i32", rty, Some(Attr::ReadOnly), false);

        // Proven in-bounds: tid in [0, 63] -> (tid << 2) >> 2 in [0, 63] < 64.
        let op96 = m.i32(96);
        let thread_id = m.call(b, flat, vec![op96]);
        let two = m.i32(2);
        let byte_off = m.bin(b, Bin::Shl, thread_id, two);
        let index = m.bin(b, Bin::LShr, byte_off, two);
        let limit = m.i32(64);
        let latest = m.i32(63);
        let inside = m.cmp(b, pred::IULT, index, limit);
        let clamped = m.select(b, inside, index, latest);
        let element_result = m.element(b, lds, clamped);
        let loaded = m.load(b, element_result);
        let zero = m.i32(0);
        let guarded_read = m.select(b, inside, loaded, zero);

        // Unproven dynamic index: MUST keep clamp!
        let dyn_index = m.call(b, dyn_load, vec![zero, zero]);
        let dyn_in = m.cmp(b, pred::IULT, dyn_index, limit);
        let dyn_clamped = m.select(b, dyn_in, dyn_index, latest);
        let p2 = m.element(b, lds, dyn_clamped);
        m.store(b, p2, guarded_read);
        m.terminate(b, Term::Ret);

        let context = compute_ctx([64, 1, 1], Some(32), 32);
        m.optimise_with(BASE_OPTS | LDSRANGE, &context);

        let cmps = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Cmp(..)))
            .count();
        let selects = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(..)))
            .count();
        assert_eq!(
            cmps, 1,
            "proven LDS bounds check removed; dynamic check preserved"
        );
        assert_eq!(
            selects, 1,
            "proven clamp & zero-select removed; dynamic clamp preserved"
        );
        m.write();
    }

    fn clamps_left_in_a_counted_loop(finish: u32) -> usize {
        let (mut m, pre) = base_module();
        let i32t = m.int(32);
        let arr = m.array(64, i32t);
        let lds = m.global("lds", arr, 3);
        let fty = m.func_ty(i32t, vec![i32t]);
        m.ptr(fty);
        let flat = m.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            fty,
            Some(Attr::ReadNone),
            false,
        );
        let op96 = m.i32(96);
        let thread_id = m.call(pre, flat, vec![op96]);
        let seven = m.i32(7);
        let low = m.bin(pre, Bin::And, thread_id, seven);
        let head = m.new_block();
        let exit = m.new_block();
        m.terminate(pre, Term::Br(head));
        let iv = m.phi(head, i32t);
        let (zero, two, three) = (m.i32(0), m.i32(2), m.i32(3));
        let table_row = m.bin(head, Bin::Shl, iv, three);
        let index = m.bin(head, Bin::Add, table_row, low);
        let limit = m.i32(64);
        let inside = m.cmp(head, pred::IULT, index, limit);
        let clamped = m.select(head, inside, index, zero);
        let element_result = m.element(head, lds, clamped);
        m.store(head, element_result, zero);
        let following = m.bin(head, Bin::Add, iv, two);
        m.set_phi(iv, vec![(zero, pre), (following, head)]);
        let finish = m.i32(finish);
        let finished = m.cmp(head, pred::EQ, following, finish);
        m.terminate(head, Term::CondBr(finished, exit, head));
        m.terminate(exit, Term::Ret);
        let context = compute_ctx([64, 1, 1], Some(32), 32);
        m.optimise_with(BASE_OPTS | LDSRANGE, &context);
        m.write();
        m.insts
            .iter()
            .enumerate()
            .filter(|(this_index, inst)| {
                matches!(inst.op, Op::Select(..))
                    && m.blocks
                        .iter()
                        .any(|block| block.body.contains(&(*this_index as u32)))
            })
            .count()
    }

    #[test]
    fn ldsrange_drops_a_clamp_whose_index_a_counted_loop_keeps_inside() {
        assert_eq!(clamps_left_in_a_counted_loop(8), 0);
    }

    #[test]
    fn ldsrange_keeps_a_clamp_when_the_loop_count_can_pass_its_end_or_the_array() {
        assert_eq!(clamps_left_in_a_counted_loop(7), 1);
        assert_eq!(clamps_left_in_a_counted_loop(10), 1);
    }

    fn query_calls_left(drop: bool) -> Vec<String> {
        let (mut m, b) = base_module();
        let (i32t, i1t, void) = (m.int(32), m.int(1), m.void());
        let arr = m.array(4, i32t);
        let lds = m.global("lds", arr, 3);
        let state_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(state_ty);
        let current_state = m.function(
            "dx.op.rayQuery_StateScalar.i32",
            state_ty,
            Some(Attr::NoUnwind),
            false,
        );
        let proceed_ty = m.func_ty(i1t, vec![i32t, i32t]);
        m.ptr(proceed_ty);
        let proceed = m.function(
            "dx.op.rayQuery_Proceed.i1",
            proceed_ty,
            Some(Attr::NoUnwind),
            false,
        );
        let abort_ty = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(abort_ty);
        let abort = m.function(
            "dx.op.rayQuery_Abort",
            abort_ty,
            Some(Attr::NoUnwind),
            false,
        );
        let (rq, zero) = (m.i32(7), m.i32(0));
        let (operation_proceed, operation_abort, operation_read, operation_unread) =
            (m.i32(180), m.i32(181), m.i32(209), m.i32(210));
        m.call(b, proceed, vec![operation_proceed, rq]);
        let read = m.call(b, current_state, vec![operation_read, rq]);
        m.call(b, current_state, vec![operation_unread, rq]);
        m.call(b, abort, vec![operation_abort, rq]);
        let element_result = m.element(b, lds, zero);
        m.store(b, element_result, read);
        m.terminate(b, Term::Ret);
        emit::with_unread_query_state_drop(drop, || m.drop_dead());
        m.write();
        m.blocks[b]
            .body
            .iter()
            .filter_map(|&this_body| match &m.insts[this_body as usize].op {
                Op::Call(f, arguments) => {
                    Some(format!("{} {:?}", m.dx_name(*f), m.call_opcode(arguments)))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_ray_query_state_read_nothing_uses_is_dropped_and_the_rest_of_the_query_stays() {
        let retained = [
            "rayQuery_Proceed.i1 Some(180)",
            "rayQuery_StateScalar.i32 Some(209)",
            "rayQuery_Abort Some(181)",
        ];
        assert_eq!(query_calls_left(true), retained);
        let mut entire = retained.to_vec();
        entire.insert(2, "rayQuery_StateScalar.i32 Some(210)");
        assert_eq!(query_calls_left(false), entire);
    }

    fn two_guarded_stores(same_test: bool, read_between: bool) -> (Module, [usize; 4]) {
        let (mut m, b) = base_module();
        let i32t = m.int(32);
        let arr = m.array(8, i32t);
        let lds = m.global("lds", arr, 3);
        let gid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(gid_ty);
        let gid_fn = m.function("dx.op.groupId.i32", gid_ty, Some(Attr::ReadNone), false);
        let (operation, zero, single, two) = (m.i32(94), m.i32(0), m.i32(1), m.i32(2));
        let gid = m.call(b, gid_fn, vec![operation, zero]);
        let first = m.cmp(b, pred::IULT, gid, single);
        let another = m.cmp(b, pred::IULT, gid, two);
        let (arm, join, next_arm, finish) =
            (m.new_block(), m.new_block(), m.new_block(), m.new_block());
        m.terminate(b, Term::CondBr(first, arm, join));
        let element_result = m.element(arm, lds, single);
        m.store(arm, element_result, zero);
        m.terminate(arm, Term::Br(join));
        let result = m.element(join, lds, two);
        let x = if read_between {
            m.load(join, element_result)
        } else {
            m.bin(join, Bin::Add, gid, two)
        };
        m.terminate(
            join,
            Term::CondBr(if same_test { first } else { another }, next_arm, finish),
        );
        m.store(next_arm, result, x);
        m.terminate(next_arm, Term::Br(finish));
        m.terminate(finish, Term::Ret);
        (m, [b, arm, join, next_arm])
    }

    fn stores_in(m: &Module, block: usize) -> usize {
        m.blocks[block]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Store(..)))
            .count()
    }

    #[test]
    fn stores_under_one_test_gather_in_the_last_arm_when_nothing_between_them_reads_memory() {
        let (mut m, [b, arm, join, next_arm]) = two_guarded_stores(true, false);
        assert!(m.gather_guarded_stores());
        assert!(matches!(m.blocks[b].term, Some(Term::Br(to)) if to == join));
        assert_eq!((stores_in(&m, arm), stores_in(&m, next_arm)), (0, 2));
        let Op::Store(_, first_stored) = m.insts[m.blocks[next_arm].body[1] as usize].op else {
            unreachable!()
        };
        assert_eq!(m.int_k(first_stored).map(|(_, k)| k), Some(0));
        for (same_test, read_between) in [(false, false), (true, true)] {
            let (mut m, [b, arm, _, next_arm]) = two_guarded_stores(same_test, read_between);
            assert!(!m.gather_guarded_stores());
            assert!(matches!(m.blocks[b].term, Some(Term::CondBr(..))));
            assert_eq!((stores_in(&m, arm), stores_in(&m, next_arm)), (1, 1));
        }
    }

    #[test]
    fn a_value_set_under_a_test_is_fixed_where_that_test_holds_and_nowhere_else() {
        let (mut m, b) = base_module();
        let i32t = m.int(32);
        let gid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(gid_ty);
        let gid_fn = m.function("dx.op.groupId.i32", gid_ty, Some(Attr::ReadNone), false);
        let (operation, zero, single, base, step) =
            (m.i32(94), m.i32(0), m.i32(1), m.i32(2048), m.i32(64));
        let gid = m.call(b, gid_fn, vec![operation, zero]);
        let (p, q) = (
            m.cmp(b, pred::IULT, gid, single),
            m.cmp(b, pred::IULT, gid, base),
        );
        let set_under = m.bin(b, Bin::And, p, q);
        let asked_under = m.bin(b, Bin::And, p, q);
        let elsewhere = m.bin(b, Bin::And, q, q);
        let location = m.select(b, set_under, base, gid);
        let by = m.select(b, set_under, step, gid);
        let running_sum = m.bin(b, Bin::Add, location, by);
        let moved = m.select(b, asked_under, running_sum, gid);
        assert_eq!(m.fixed_when(asked_under, location), Some(2048));
        assert_eq!(m.fixed_when(asked_under, moved), Some(2112));
        assert_eq!(m.fixed_when(elsewhere, location), None);
        assert_eq!(m.fixed_when(asked_under, gid), None);
        let loose = m.bin(b, Bin::Add, location, gid);
        assert_eq!(m.fixed_when(asked_under, loose), None);
    }

    #[test]
    fn wavesplit_matches_wave_any_by_name_and_opcode() {
        for (name, code, fold) in [
            ("dx.op.waveAnyTrue", 113, true),
            ("dx.op.waveAnyTrue", 114, false),
            ("dx.op.waveAllTrue", 114, false),
        ] {
            let (mut m, second) = base_module();
            let (i32t, i1t) = (m.int(32), m.int(1));
            let type_id = m.func_ty(i1t, vec![i32t, i1t]);
            m.ptr(type_id);
            let vote = m.function(name, type_id, Some(Attr::NoUnwind), false);
            let (operation, yes) = (m.i32(code), m.bool(true));
            let call_result = m.call(second, vote, vec![operation, yes]);
            let (first, z) = (m.new_block(), m.new_block());
            m.terminate(second, Term::CondBr(call_result, first, z));
            m.terminate(first, Term::Ret);
            m.terminate(z, Term::Ret);
            let context = compute_ctx([64, 1, 1], Some(32), 32);
            m.optimise_with(WAVESPLIT, &context);
            let Some(Term::CondBr(result, ..)) = m.blocks[second].term else {
                unreachable!()
            };
            assert_eq!(
                result,
                if fold { yes } else { call_result },
                "{name} {code}"
            );
        }
    }

    #[test]
    fn d2_3_wavesplit_folds_uniform_readfirstlane_and_preserves_nonuniform() {
        let (mut m, b) = base_module();
        let i32t = m.int(32);
        let arr = m.array(64, i32t);
        let lds = m.global("lds", arr, 3);
        let gid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(gid_ty);
        let gid_fn = m.function("dx.op.groupId.i32", gid_ty, Some(Attr::ReadNone), false);
        let rfl_fn = m.function(
            "dx.op.waveReadLaneFirst.i32",
            gid_ty,
            Some(Attr::NoUnwind),
            false,
        );
        let thread_id_ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(thread_id_ty);
        let thread_id_fn = m.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            thread_id_ty,
            Some(Attr::ReadNone),
            false,
        );

        let (op94, op96, op118, zero, single) =
            (m.i32(94), m.i32(96), m.i32(118), m.i32(0), m.i32(1));
        let gid = m.call(b, gid_fn, vec![op94, zero]);
        let uniform_expression = m.bin(b, Bin::Add, gid, single);
        let rfl_uniform = m.call(b, rfl_fn, vec![op118, uniform_expression]);

        let thread_id = m.call(b, thread_id_fn, vec![op96]);
        let rfl_nonuniform = m.call(b, rfl_fn, vec![op118, thread_id]);

        let p0 = m.element(b, lds, zero);
        let p1 = m.element(b, lds, single);
        m.store(b, p0, rfl_uniform);
        m.store(b, p1, rfl_nonuniform);
        m.terminate(b, Term::Ret);

        let context = compute_ctx([64, 1, 1], Some(32), 32);
        m.optimise_with(BASE_OPTS | WAVESPLIT, &context);

        let rfl_left = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| {
                matches!(m.insts[i as usize].op, Op::Call(f, _) if m.dx_name(f).starts_with("waveReadLaneFirst"))
            })
            .count();
        assert_eq!(
            rfl_left, 1,
            "uniform readfirstlane folded; non-uniform kept"
        );
        m.write();
    }

    #[test]
    fn d2_3_wavesplit_eliminates_uniform_split_exchange() {
        let (mut m, b) = base_module();
        let i32t = m.int(32);
        let void = m.void();
        let arr = m.array(128, i32t);
        let lds = m.global("lds", arr, 3);
        let bty = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(bty);
        let bar = m.function("dx.op.barrier", bty, Some(Attr::NoDuplicate), false);
        let gid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(gid_ty);
        let gid_fn = m.function("dx.op.groupId.i32", gid_ty, Some(Attr::ReadNone), false);
        let thread_id_ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(thread_id_ty);
        let thread_id_fn = m.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            thread_id_ty,
            Some(Attr::ReadNone),
            false,
        );

        let (op80, m9, op94, op96) = (m.i32(80), m.i32(9), m.i32(94), m.i32(96));
        let (zero, single, five, six, slot) = (m.i32(0), m.i32(1), m.i32(5), m.i32(6), m.i32(64));
        let thread_id = m.call(b, thread_id_fn, vec![op96]);
        let wave = m.bin(b, Bin::LShr, thread_id, six);
        let twice = m.bin(b, Bin::Shl, wave, single);
        let pair = m.bin(b, Bin::Add, slot, twice);
        let half = m.bin(b, Bin::LShr, thread_id, five);
        let index = m.bin(b, Bin::Add, pair, half);
        let mine = m.call(b, gid_fn, vec![op94, zero]);
        let p_st = m.element(b, lds, index);
        m.store(b, p_st, mine);
        m.call(b, bar, vec![op80, m9]);
        let k1 = m.bin(b, Bin::Add, pair, single);
        let p0 = m.element(b, lds, pair);
        let p1 = m.element(b, lds, k1);
        let low = m.load(b, p0);
        let high = m.load(b, p1);
        m.call(b, bar, vec![op80, m9]);
        let running_sum = m.bin(b, Bin::Add, low, high);
        let out_p = m.element(b, lds, zero);
        m.store(b, out_p, running_sum);
        m.terminate(b, Term::Ret);

        let context = compute_ctx([64, 1, 1], Some(32), 32);
        m.optimise_with(BASE_OPTS | WAVESPLIT, &context);
        assert_eq!(
            count_barriers(&m),
            0,
            "uniform exchange barriers eliminated"
        );
        m.write();
    }

    #[test]
    fn d2_3_wavesplit_keeps_an_exchange_of_a_first_lane_read_that_left_a_divergent_loop() {
        let (mut m, record) = base_module();
        let i32t = m.int(32);
        let void = m.void();
        let arr = m.array(128, i32t);
        let lds = m.global("lds", arr, 3);
        let bty = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(bty);
        let bar = m.function("dx.op.barrier", bty, Some(Attr::NoDuplicate), false);
        let rfl_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(rfl_ty);
        let rfl_fn = m.function(
            "dx.op.waveReadLaneFirst.i32",
            rfl_ty,
            Some(Attr::NoUnwind),
            false,
        );
        let thread_id_ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(thread_id_ty);
        let thread_id_fn = m.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            thread_id_ty,
            Some(Attr::ReadNone),
            false,
        );

        let (op80, m9, op96, op118) = (m.i32(80), m.i32(9), m.i32(96), m.i32(118));
        let (zero, single, five, six, slot) = (m.i32(0), m.i32(1), m.i32(5), m.i32(6), m.i32(64));
        let thread_id = m.call(record, thread_id_fn, vec![op96]);
        let content = m.new_block();
        let exit = m.new_block();
        m.terminate(record, Term::Br(content));
        let phi_result = m.phi(content, i32t);
        let first = m.call(content, rfl_fn, vec![op118, thread_id]);
        let mine = m.call(content, rfl_fn, vec![op118, first]);
        let following = m.bin(content, Bin::Add, phi_result, single);
        let more = m.cmp(content, pred::IULT, phi_result, thread_id);
        m.terminate(content, Term::CondBr(more, content, exit));
        m.set_phi(phi_result, vec![(zero, record), (following, content)]);
        let wave = m.bin(exit, Bin::LShr, thread_id, six);
        let twice = m.bin(exit, Bin::Shl, wave, single);
        let pair = m.bin(exit, Bin::Add, slot, twice);
        let half = m.bin(exit, Bin::LShr, thread_id, five);
        let index = m.bin(exit, Bin::Add, pair, half);
        let p_st = m.element(exit, lds, index);
        m.store(exit, p_st, mine);
        m.call(exit, bar, vec![op80, m9]);
        let k1 = m.bin(exit, Bin::Add, pair, single);
        let p0 = m.element(exit, lds, pair);
        let p1 = m.element(exit, lds, k1);
        let low = m.load(exit, p0);
        let high = m.load(exit, p1);
        m.call(exit, bar, vec![op80, m9]);
        let running_sum = m.bin(exit, Bin::Add, low, high);
        let out_p = m.element(exit, lds, zero);
        m.store(exit, out_p, running_sum);
        m.terminate(exit, Term::Ret);

        let context = compute_ctx([32, 1, 1], Some(32), 32);
        m.pass_wavesplit(&context);
        assert_eq!(count_barriers(&m), 2);
        m.write();
    }

    fn deschoisted(padding: usize, pressure: bool, v2: bool) -> [bool; 4] {
        let (mut m, pre) = base_module();
        let i32t = m.int(32);
        let i1t = m.int(1);
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let pure = m.function("dx.op.pure.i32", fty, Some(Attr::ReadNone), false);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
        m.ptr(heap_ty);
        let heap = m.function(
            "dx.op.createHandleFromHeap",
            heap_ty,
            Some(Attr::ReadNone),
            false,
        );
        let gid_fn = m.function("dx.op.groupId.i32", fty, Some(Attr::ReadNone), false);
        let (zero, single, three, limit, op218, no) = (
            m.i32(0),
            m.i32(1),
            m.i32(3),
            m.i32(4),
            m.i32(218),
            m.bool(false),
        );
        let yes = m.bool(true);
        let op94 = m.i32(DXOP_GROUP_ID as u32);
        let gid = m.call(pre, gid_fn, vec![op94, zero]);
        let alive: Vec<V> = (0..30)
            .map(|index| {
                let i32_result = m.i32(index);
                m.call(pre, reads, vec![gid, i32_result])
            })
            .collect();
        let head = m.new_block();
        let exit = m.new_block();
        m.terminate(pre, Term::Br(head));
        let iv = m.phi(head, i32t);
        let accumulated = m.phi(head, i32t);
        let constant = m.call(head, heap, vec![op218, zero, no, no]);
        let slot = m.bin(head, Bin::Add, gid, three);
        let computed = m.call(head, heap, vec![op218, slot, no, no]);
        let divergent = m.call(head, heap, vec![op218, alive[0], no, yes]);
        let mut call_result = m.call(head, pure, vec![accumulated, constant]);
        for item in alive.iter().copied().chain([computed, divergent]) {
            call_result = m.call(head, pure, vec![call_result, item]);
        }
        let orphan = m.bin(head, Bin::Shl, gid, single);
        call_result = m.bin(head, Bin::Xor, call_result, orphan);
        for _ in 0..padding {
            call_result = m.bin(head, Bin::Xor, call_result, iv);
        }
        let following = m.bin(head, Bin::Add, iv, single);
        m.set_phi(iv, vec![(zero, pre), (following, head)]);
        m.set_phi(accumulated, vec![(zero, pre), (call_result, head)]);
        let cont = m.cmp(head, pred::IULT, following, limit);
        m.terminate(head, Term::CondBr(cont, head, exit));
        m.terminate(exit, Term::Ret);
        let context = compute_ctx([64, 1, 1], Some(32), 32);
        emit::with_w32_pressure_hoist(pressure, || m.deschoist_loops(&context, v2));
        [constant, computed, divergent, orphan]
            .map(|v| matches!(v, V::Inst(u) if m.blocks[pre].body.contains(&u)))
    }

    #[test]
    fn deschoist_v1_restraint_skips_every_handle_of_a_crowded_loop() {
        assert_eq!(deschoisted(600, false, false), [true; 4]);
        assert_eq!(deschoisted(600, true, false), [false; 4]);
        assert_eq!(
            deschoisted(crate::emit::bitcode::opt::MEGA_LOOP_INSTS, true, false),
            [false; 4]
        );
    }

    #[test]
    fn deschoist_v2_leaves_loops_short_of_mega_to_the_plain_hoist() {
        assert_eq!(deschoisted(600, true, true), deschoisted(600, false, false));
    }

    #[test]
    fn deschoist_v1_prunes_orphan_arithmetic_that_v2_short_loops_keep() {
        assert_eq!(deschoisted(0, true, false), [true, true, true, false]);
        assert_eq!(deschoisted(0, false, false), [true; 4]);
        assert_eq!(deschoisted(0, true, true), [true; 4]);
    }

    #[test]
    fn deschoist_v2_keeps_the_v1_restraint_on_a_crowded_mega_loop() {
        let mega = crate::emit::bitcode::opt::MEGA_LOOP_INSTS;
        assert_eq!(
            deschoisted(mega, true, true),
            deschoisted(mega, true, false)
        );
    }

    #[test]
    fn d2_4_deschoist_hoists_loop_invariant_handle_and_merges_srv_loads() {
        let (mut m, pre) = base_module();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let i1t = m.int(1);
        let i8p = m.ptr(i8t);
        let handle_ty = m.named_struct("dx.types.Handle", vec![i8p]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let resource_result =
            m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);

        let ch_ty = m.func_ty(handle_ty, vec![i32t, i32t, i1t, i1t]);
        m.ptr(ch_ty);
        let ch_fn = m.function(
            "dx.op.createHandleFromHeap",
            ch_ty,
            Some(Attr::ReadNone),
            false,
        );
        let ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        m.ptr(ann_ty);
        let ann_fn = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
        let load_ty = m.func_ty(
            resource_result,
            vec![i32t, handle_ty, i32t, i32t, i8t, i32t],
        );
        m.ptr(load_ty);
        let load_fn = m.function(
            "dx.op.rawBufferLoad.f32",
            load_ty,
            Some(Attr::ReadOnly),
            false,
        );
        let arr = m.array(64, f32t);
        let lds = m.global("lds", arr, 3);

        let head = m.new_block();
        let exit = m.new_block();
        let (zero, single, four, eight) = (m.i32(0), m.i32(1), m.i32(4), m.i32(8));
        m.terminate(pre, Term::Br(head));

        let iv = m.phi(head, i32t);
        // Loop-invariant heap handle + annotation inside the loop header.
        let op218 = m.i32(218);
        let no = m.bool(false);
        let h_raw = m.call(head, ch_fn, vec![op218, zero, no, no]);
        let op216 = m.i32(216);
        let k11 = m.i32(11);
        let props = m.aggregate(props_ty, &[k11, zero]);
        let call_result = m.call(head, ann_fn, vec![op216, h_raw, props]);
        // Two adjacent scalar SRV loads at constant byte offsets 0 and 4.
        let op139 = m.i32(139);
        let undef = m.undef(i32t);
        let mask1 = m.i8(1);
        let l0 = m.call(
            head,
            load_fn,
            vec![op139, call_result, zero, undef, mask1, four],
        );
        let l1 = m.call(
            head,
            load_fn,
            vec![op139, call_result, four, undef, mask1, four],
        );
        let x0 = m.extract(head, l0, 0);
        let x1 = m.extract(head, l1, 0);
        let running_sum = m.bin(head, Bin::Add, x0, x1);
        let pointer = m.element(head, lds, iv);
        m.store(head, pointer, running_sum);
        let following = m.bin(head, Bin::Add, iv, single);
        let cont = m.cmp(head, pred::IULT, following, eight);
        m.terminate(head, Term::CondBr(cont, head, exit));
        m.set_phi(iv, vec![(zero, pre), (following, head)]);
        m.terminate(exit, Term::Ret);

        let context = compute_ctx([64, 1, 1], Some(32), 32);
        m.optimise_with(BASE_OPTS | DESCHOIST, &context);

        // Handle + annotation should now live in `pre`, not `head`.
        let pre_handles = m.blocks[pre]
            .body
            .iter()
            .filter(|&&i| {
                matches!(m.insts[i as usize].op, Op::Call(f, _) if m.dx_name(f) == "createHandleFromHeap" || m.dx_name(f) == "annotateHandle")
            })
            .count();
        assert_eq!(
            pre_handles, 2,
            "invariant handle + annotation hoisted to preheader"
        );

        let head_loads = m.blocks[head]
            .body
            .iter()
            .filter(|&&i| {
                matches!(m.insts[i as usize].op, Op::Call(f, _) if m.dx_name(f) == "rawBufferLoad.f32")
            })
            .count();
        assert_eq!(
            head_loads, 1,
            "two adjacent scalar SRV loads merged into one"
        );
        m.write();
    }

    #[test]
    fn d2_5_memfence_coalesces_adjacent_and_never_crosses_atomics() {
        let (mut m, b) = base_module();
        let i32t = m.int(32);
        let void = m.void();
        let arr = m.array(64, i32t);
        let lds = m.global("lds", arr, 3);
        let bty = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(bty);
        let bar = m.function("dx.op.barrier", bty, Some(Attr::NoDuplicate), false);

        let (op80, m_tgsm, m_uav, zero, single) =
            (m.i32(80), m.i32(8), m.i32(2), m.i32(0), m.i32(1));
        let p0 = m.element(b, lds, zero);
        m.store(b, p0, single);
        // Adjacent memory-only barriers: UAV fence stripped (no UAV writes in shader),
        // and duplicate TGSM fences coalesce into one!
        m.call(b, bar, vec![op80, m_uav]);
        m.call(b, bar, vec![op80, m_tgsm]);
        m.call(b, bar, vec![op80, m_tgsm]);
        // Atomic boundary: fence after atomic MUST NOT coalesce with fence before atomic!
        let _ = m.atomic(b, Rmw::Add, p0, single);
        m.call(b, bar, vec![op80, m_tgsm]);
        m.terminate(b, Term::Ret);

        let context = compute_ctx([64, 1, 1], Some(32), 32);
        m.optimise_with(FOLD | DEAD | MEMFENCE, &context);
        assert_eq!(
            count_barriers(&m),
            2,
            "UAV fence removed, duplicate TGSM coalesced, post-atomic fence kept"
        );
        m.write();
    }

    #[test]
    fn d2_4_guard_in_heap_shifts_sinks_t253_load_behind_branch() {
        let (mut m, b) = base_module();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let i1t = m.int(1);
        let i8p = m.ptr(i8t);
        let handle_ty = m.named_struct("dx.types.Handle", vec![i8p]);
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let resource_result =
            m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);

        let cb_ty = m.func_ty(handle_ty, vec![i32t, bind_ty, i32t, i1t]);
        m.ptr(cb_ty);
        let cb_fn = m.function(
            "dx.op.createHandleFromBinding",
            cb_ty,
            Some(Attr::ReadNone),
            false,
        );
        let ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        m.ptr(ann_ty);
        let ann_fn = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
        let load_ty = m.func_ty(
            resource_result,
            vec![i32t, handle_ty, i32t, i32t, i8t, i32t],
        );
        m.ptr(load_ty);
        let load_fn = m.function(
            "dx.op.rawBufferLoad.f32",
            load_ty,
            Some(Attr::ReadOnly),
            false,
        );
        let gid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(gid_ty);
        let gid_fn = m.function("dx.op.groupId.i32", gid_ty, Some(Attr::ReadNone), false);
        let arr = m.array(4, i32t);
        let lds = m.global("lds", arr, 3);

        let (zero, single, four, k11, k253, k94, k139, k216, k217) = (
            m.i32(0),
            m.i32(1),
            m.i32(4),
            m.i32(11),
            m.i32(u32::from(SLOT_SHIFTS)),
            m.i32(94),
            m.i32(139),
            m.i32(216),
            m.i32(217),
        );
        let (zero8, mask1, no, undef) = (m.i8(0), m.i8(1), m.bool(false), m.undef(i32t));
        let k31 = m.i32(31);
        let k2 = m.i32(2);
        let record = m.call(b, gid_fn, vec![k94, zero]);
        let flag = m.bin(b, Bin::LShr, record, k31);
        let in_heap = m.cmp(b, pred::NE, flag, zero);
        let displacement = m.bin(b, Bin::Shl, record, four);

        let bind = m.aggregate(bind_ty, &[k253, k253, single, zero8]);
        let h_raw = m.call(b, cb_fn, vec![k217, bind, k253, no]);
        let props = m.aggregate(props_ty, &[k11, zero]);
        let call_result = m.call(b, ann_fn, vec![k216, h_raw, props]);
        let byte = m.bin(b, Bin::Shl, record, k2);
        let result = m.call(
            b,
            load_fn,
            vec![k139, call_result, byte, undef, mask1, four],
        );
        let f = m.extract(b, result, 0);
        let shift = m.cast(b, Cast::Bitcast, f, i32t);
        let chosen = m.select(b, in_heap, displacement, shift);
        let p0 = m.element(b, lds, zero);
        m.store(b, p0, chosen);
        m.terminate(b, Term::Ret);

        let context = compute_ctx([64, 1, 1], Some(32), 32);
        assert!(m.pass_guard_in_heap_shifts(&context));
        assert!(
            matches!(m.blocks[b].term, Some(Term::CondBr(..))),
            "entry block split with wave-uniform CondBr"
        );
        let entry_loads = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Call(f, _) if m.dx_name(f) == "rawBufferLoad.f32"))
            .count();
        assert_eq!(entry_loads, 0, "t253 load sunk out of the fast path");
        m.write();
    }

    #[test]
    fn d2_1_strips_uav_fence_on_barrier_before_exit_only_uav_store() {
        let (mut m, record) = base_module();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let i8p = m.ptr(i8t);
        let voidt = m.void();
        let handle_ty = m.named_struct("dx.types.Handle", vec![i8p]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let bar_ty = m.func_ty(voidt, vec![i32t, i32t]);
        m.ptr(bar_ty);
        let bar_fn = m.function("dx.op.barrier", bar_ty, Some(Attr::NoDuplicate), false);
        let ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        m.ptr(ann_ty);
        let ann_fn = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
        let st_ty = m.func_ty(
            voidt,
            vec![
                i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t,
            ],
        );
        m.ptr(st_ty);
        let st_fn = m.function("dx.op.rawBufferStore.i32", st_ty, None, false);

        let arr = m.array(4, i32t);
        let lds = m.global("lds", arr, 3);
        let (zero, four, k11, k80, k140, k216) = (
            m.i32(0),
            m.i32(4),
            m.i32(11),
            m.i32(80),
            m.i32(140),
            m.i32(216),
        );
        let (k_uav_kind, mask1, undef_h, undef_i) =
            (m.i32(0x100b), m.i8(1), m.undef(handle_ty), m.undef(i32t));
        let p0 = m.element(record, lds, zero);
        m.store(record, p0, zero);
        let bar = m.call(record, bar_fn, vec![k80, k11]);
        let _ld = m.load(record, p0);
        // Exit-only UAV store AFTER the barrier.
        let props = m.aggregate(props_ty, &[k_uav_kind, zero]);
        let call_result = m.call(record, ann_fn, vec![k216, undef_h, props]);
        m.call(
            record,
            st_fn,
            vec![
                k140,
                call_result,
                zero,
                undef_i,
                zero,
                undef_i,
                undef_i,
                undef_i,
                mask1,
                four,
            ],
        );
        m.terminate(record, Term::Ret);

        let context = compute_ctx([256, 1, 1], Some(32), 32);
        assert!(m.pass_barrier(&context));
        let V::Inst(instruction) = bar else {
            unreachable!()
        };
        assert_eq!(
            m.barrier_mode(instruction),
            Some(BARRIER_SYNC | BARRIER_TGSM)
        );
        m.write();
    }

    fn shifted_clamped_scalar_srv_loads(bounded: bool) -> Vec<Option<(u32, u64)>> {
        let (mut m, b) = base_module();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let i8p = m.ptr(i8t);
        let handle_ty = m.named_struct("dx.types.Handle", vec![i8p]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let resource_result =
            m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        m.ptr(ann_ty);
        let ann_fn = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
        let load_ty = m.func_ty(
            resource_result,
            vec![i32t, handle_ty, i32t, i32t, i8t, i32t],
        );
        m.ptr(load_ty);
        let load_fn = m.function(
            "dx.op.rawBufferLoad.f32",
            load_ty,
            Some(Attr::ReadOnly),
            false,
        );
        let umin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(umin_ty);
        let umin_fn = m.function("dx.op.binary.i32", umin_ty, Some(Attr::ReadNone), false);
        let gid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(gid_ty);
        let gid_fn = m.function("dx.op.groupId.i32", gid_ty, Some(Attr::ReadNone), false);

        let (zero, single, four, eight, k11, k40, k94, k139, k216, clamp) = (
            m.i32(0),
            m.i32(1),
            m.i32(4),
            m.i32(8),
            m.i32(11),
            m.i32(40),
            m.i32(94),
            m.i32(139),
            m.i32(216),
            m.i32(0x7fff_ffc0),
        );
        let (mask1, undef_i, undef_h) = (m.i8(1), m.undef(i32t), m.undef(handle_ty));
        let props = m.aggregate(props_ty, &[k11, zero]);
        let call_result = m.call(b, ann_fn, vec![k216, undef_h, props]);
        let mut base = m.call(b, gid_fn, vec![k94, zero]);
        let mut shift = m.call(b, gid_fn, vec![k94, single]);
        if bounded {
            let (low, twelve) = (m.i32(0xFFFF), m.i32(12));
            base = m.bin(b, Bin::And, base, low);
            shift = m.bin(b, Bin::And, shift, twelve);
        }
        let emit_shifted = |module: &mut Module, address: V| {
            let running_sum = module.bin(b, Bin::Add, address, shift);
            let ovf = module.cmp(b, pred::IULT, running_sum, shift);
            let grd = module.select(b, ovf, address, running_sum);
            let clm = module.call(b, umin_fn, vec![k40, grd, clamp]);
            let result = module.call(
                b,
                load_fn,
                vec![k139, call_result, clm, undef_i, mask1, four],
            );
            module.extract(b, result, 0)
        };
        let a4 = m.bin(b, Bin::Add, base, four);
        let a8 = m.bin(b, Bin::Add, base, eight);
        let _x0 = emit_shifted(&mut m, base);
        let _x1 = emit_shifted(&mut m, a4);
        let _x2 = emit_shifted(&mut m, a8);
        m.terminate(b, Term::Ret);

        let context = compute_ctx([64, 1, 1], Some(32), 32);
        m.deschoist_merge_srv_loads(&context);
        m.write();
        m.blocks[b]
            .body
            .iter()
            .filter_map(|&this_body| match &m.insts[this_body as usize].op {
                Op::Call(f, arguments) if m.dx_name(*f) == "rawBufferLoad.f32" => {
                    Some(m.int_k(arguments[4]))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn d2_4_merges_shifted_clamped_scalar_srv_loads_proven_in_range() {
        assert_eq!(shifted_clamped_scalar_srv_loads(true), vec![Some((8, 7))]);
    }

    #[test]
    fn d2_4_keeps_shifted_clamped_scalar_srv_loads_that_may_saturate() {
        assert_eq!(
            shifted_clamped_scalar_srv_loads(false),
            vec![Some((8, 1)); 3]
        );
    }

    #[test]
    fn d2_4_c65b_merges_out_of_order_srv_loads_across_lds_store() {
        let (mut m, b) = base_module();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let i8p = m.ptr(i8t);
        let handle_ty = m.named_struct("dx.types.Handle", vec![i8p]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let resource_result =
            m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        m.ptr(ann_ty);
        let ann_fn = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
        let load_ty = m.func_ty(
            resource_result,
            vec![i32t, handle_ty, i32t, i32t, i8t, i32t],
        );
        m.ptr(load_ty);
        let load_fn = m.function(
            "dx.op.rawBufferLoad.f32",
            load_ty,
            Some(Attr::ReadOnly),
            false,
        );
        let lds_arr = m.array(64, f32t);
        let lds = m.global("lds", lds_arr, 3);

        let (zero, four, k11, k139, k216) = (m.i32(0), m.i32(4), m.i32(11), m.i32(139), m.i32(216));
        let (mask1, undef_i, undef_h) = (m.i8(1), m.undef(i32t), m.undef(handle_ty));
        let props = m.aggregate(props_ty, &[k11, zero]);
        let call_result = m.call(b, ann_fn, vec![k216, undef_h, props]);

        // Emit `off = 4` FIRST, then an LDS `Op::Store`, then `off = 0`.
        let r1 = m.call(
            b,
            load_fn,
            vec![k139, call_result, four, undef_i, mask1, four],
        );
        let x1 = m.extract(b, r1, 0);
        let slot = m.element(b, lds, zero);
        m.store(b, slot, x1);
        let r0 = m.call(
            b,
            load_fn,
            vec![k139, call_result, zero, undef_i, mask1, four],
        );
        let _x0 = m.extract(b, r0, 0);
        m.terminate(b, Term::Ret);

        let context = compute_ctx([64, 1, 1], Some(32), 32);
        assert!(m.deschoist_merge_srv_loads(&context));
        let loads: Vec<u32> = m.blocks[b]
            .body
            .iter()
            .copied()
            .filter(|&i| matches!(m.insts[i as usize].op, Op::Call(f, _) if m.dx_name(f) == "rawBufferLoad.f32"))
            .collect();
        assert_eq!(
            loads.len(),
            1,
            "out-of-order loads across LDS store merged into one vec2 load"
        );
        if let Op::Call(_, arguments) = &m.insts[loads[0] as usize].op {
            assert_eq!(m.int_k(arguments[4]), Some((8, 3)));
            assert_eq!(arguments[2], zero);
        }
        // Verify SSA dominance: wide load precedes `x1 = extract(wide_load, 1)`.
        let V::Inst(x1_i) = x1 else { unreachable!() };
        let load_position = m.blocks[b]
            .body
            .iter()
            .position(|&this_body| this_body == loads[0])
            .unwrap();
        let x1_position = m.blocks[b]
            .body
            .iter()
            .position(|&this_body| this_body == x1_i)
            .unwrap();
        assert!(
            load_position < x1_position,
            "hoisted wide load must dominate its earlier extract"
        );
        assert!(
            matches!(m.insts[x1_i as usize].op, Op::Extract(V::Inst(src), 1) if src == loads[0])
        );
        m.write();
    }

    #[test]
    fn compare_cascade_lut_collapses_cfg_phi_chain_and_deduplicates() {
        // Build a 7-case CFG `icmp ne K, key` -> `phi i32` cascade with a 2-case tail select
        // (`K in 0..=8`, out-of-range -> 99), and verify exact LUT entries + block collapse.
        let (mut m, head) = base_module();
        let i32t = m.int(32);
        let rty = m.func_ty(i32t, vec![i32t]);
        m.ptr(rty);
        let thread_id_fn = m.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            rty,
            Some(Attr::ReadNone),
            false,
        );
        let op96 = m.i32(96);
        let lookup_key = m.call(head, thread_id_fn, vec![op96]);

        let expected: [(u32, u32); 7] = [
            (0, 10),
            (1, 20),
            (2, 40),
            (3, 80),
            (4, 160),
            (5, 320),
            (6, 640),
        ];
        let join = m.new_block();
        let mut inc: Vec<(V, usize)> = Vec::new();
        let mut current = head;
        for &(item, value) in &expected {
            let ck = m.i32(item);
            let ne = m.cmp(current, pred::NE, ck, lookup_key);
            let hit = m.new_block();
            let following = m.new_block();
            m.terminate(current, Term::CondBr(ne, following, hit));
            m.terminate(hit, Term::Br(join));
            let cv = m.i32(value);
            inc.push((cv, hit));
            current = following;
        }
        // Tail block handles k == 7 -> 777, k == 8 -> 888, else 99.
        let c7 = m.i32(7);
        let c8 = m.i32(8);
        let v7 = m.i32(777);
        let v8 = m.i32(888);
        let vdef = m.i32(99);
        let eq7 = m.cmp(current, pred::EQ, lookup_key, c7);
        let eq8 = m.cmp(current, pred::EQ, lookup_key, c8);
        let s8 = m.select(current, eq8, v8, vdef);
        let s7 = m.select(current, eq7, v7, s8);
        m.terminate(current, Term::Br(join));
        inc.push((s7, current));

        let phi = m.phi(join, i32t);
        m.set_phi(phi, inc);
        // Sink phi to an LDS store so DCE keeps the LUT lookup alive.
        let arr = m.array(4, i32t);
        let lds = m.global("lds", arr, 3);
        let z = m.i32(0);
        let pointer = m.element(join, lds, z);
        m.store(join, pointer, phi);
        m.terminate(join, Term::Ret);

        assert!(
            m.pass_compare_cascade_lut(),
            "CFG compare cascade should fold to LUT"
        );
        // Verify constant global [9 x i32] was created with exact values.
        let lut_g = m
            .globals
            .iter()
            .find(|this_global| this_global.name == "lut.0")
            .expect("lut.0 created");
        let initial_index = lut_g.init.expect("lut.0 has initializer");
        let Const::Aggregate(elements) = &m.consts[initial_index as usize].1 else {
            panic!("expected aggregate constant for lut.0");
        };
        let actual: Vec<u32> = elements
            .iter()
            .map(|&this_element| m.int_value(V::Const(this_element)).expect("const elem") as u32)
            .collect();
        assert_eq!(actual, vec![10, 20, 40, 80, 160, 320, 640, 777, 888]);
        assert!(
            m.blocks[join].phis.is_empty(),
            "join phi should be replaced"
        );
        m.write();
    }

    #[test]
    fn compare_cascade_lut_collapses_guarded_select_chain_bit_exact() {
        // Build a guarded 7-case linearized `select i32` chain over `key` with external guard `g`.
        let (mut m, b) = base_module();
        let i32t = m.int(32);
        let rty = m.func_ty(i32t, vec![i32t]);
        m.ptr(rty);
        let thread_id_fn = m.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            rty,
            Some(Attr::ReadNone),
            false,
        );
        let op96 = m.i32(96);
        let thread_id = m.call(b, thread_id_fn, vec![op96]);
        let seven = m.i32(7);
        let lookup_key = m.bin(b, Bin::And, thread_id, seven);
        let c32 = m.i32(32);
        let cmp_result = m.cmp(b, pred::IULT, thread_id, c32);
        let z = m.i32(0);
        let mut accumulated = z;
        let values = [11u32, 22, 33, 44, 55, 66, 77];
        for (index, &value) in values.iter().enumerate() {
            let ck = m.i32(index as u32);
            let eq = m.cmp(b, pred::EQ, lookup_key, ck);
            let condition = m.bin(b, Bin::And, eq, cmp_result);
            let cv = m.i32(value);
            accumulated = m.select(b, condition, cv, accumulated);
        }
        let arr = m.array(4, i32t);
        let lds = m.global("lds", arr, 3);
        let pointer = m.element(b, lds, z);
        m.store(b, pointer, accumulated);
        m.terminate(b, Term::Ret);

        assert!(
            m.pass_compare_cascade_lut(),
            "linearized select cascade should fold to LUT"
        );
        let lut_g = m
            .globals
            .iter()
            .find(|this_global| this_global.name == "lut.0")
            .expect("lut.0 created");
        let initial_index = lut_g.init.expect("lut.0 has initializer");
        let Const::Aggregate(elements) = &m.consts[initial_index as usize].1 else {
            panic!("expected aggregate constant for lut.0");
        };
        let actual: Vec<u32> = elements
            .iter()
            .map(|&this_element| m.int_value(V::Const(this_element)).expect("const elem") as u32)
            .collect();
        assert_eq!(actual, vec![11, 22, 33, 44, 55, 66, 77]);
        m.write();
    }

    #[test]
    fn d2_1_lds_atomic_narrows_barrier_11_to_9_while_uav_atomic_keeps_11() {
        // Case A: addrspace(3) LDS atomicrmw + barrier(11) + exit UAV store -> narrows to barrier(9).
        {
            let (mut m, record) = base_module();
            let i32t = m.int(32);
            let i8t = m.int(8);
            let i8p = m.ptr(i8t);
            let voidt = m.void();
            let handle_ty = m.named_struct("dx.types.Handle", vec![i8p]);
            let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let bar_ty = m.func_ty(voidt, vec![i32t, i32t]);
            m.ptr(bar_ty);
            let bar_fn = m.function("dx.op.barrier", bar_ty, Some(Attr::NoDuplicate), false);
            let ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
            m.ptr(ann_ty);
            let ann_fn = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
            let st_ty = m.func_ty(
                voidt,
                vec![
                    i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t,
                ],
            );
            m.ptr(st_ty);
            let st_fn = m.function("dx.op.rawBufferStore.i32", st_ty, None, false);

            let arr = m.array(64, i32t);
            let lds = m.global("lds", arr, 3);
            let (zero, single, four, k11, k80, k140, k216) = (
                m.i32(0),
                m.i32(1),
                m.i32(4),
                m.i32(11),
                m.i32(80),
                m.i32(140),
                m.i32(216),
            );
            let (k_uav_kind, mask1, undef_h, undef_i) =
                (m.i32(0x100b), m.i8(1), m.undef(handle_ty), m.undef(i32t));
            let p0 = m.element(record, lds, zero);
            let _ = m.atomic(record, Rmw::Add, p0, single);
            let bar = m.call(record, bar_fn, vec![k80, k11]);
            let _ld = m.load(record, p0);
            let props = m.aggregate(props_ty, &[k_uav_kind, zero]);
            let call_result = m.call(record, ann_fn, vec![k216, undef_h, props]);
            m.call(
                record,
                st_fn,
                vec![
                    k140,
                    call_result,
                    zero,
                    undef_i,
                    zero,
                    undef_i,
                    undef_i,
                    undef_i,
                    mask1,
                    four,
                ],
            );
            m.terminate(record, Term::Ret);

            let context = compute_ctx([256, 1, 1], Some(32), 32);
            assert!(m.pass_barrier(&context));
            let V::Inst(instruction) = bar else {
                unreachable!()
            };
            assert_eq!(
                m.barrier_mode(instruction),
                Some(BARRIER_SYNC | BARRIER_TGSM)
            );
            m.write();
        }

        // Case B: addrspace(1) global/non-LDS atomicrmw + barrier(11) -> strictly keeps barrier(11).
        {
            let (mut m, record) = base_module();
            let i32t = m.int(32);
            let voidt = m.void();
            let bar_ty = m.func_ty(voidt, vec![i32t, i32t]);
            m.ptr(bar_ty);
            let bar_fn = m.function("dx.op.barrier", bar_ty, Some(Attr::NoDuplicate), false);

            let arr = m.array(64, i32t);
            let g1 = m.global("uav_mem", arr, 1);
            let lds = m.global("lds", arr, 3);
            let (zero, single, k11, k80) = (m.i32(0), m.i32(1), m.i32(11), m.i32(80));
            let p_lds = m.element(record, lds, zero);
            m.store(record, p_lds, single);
            let p_uav = m.element(record, g1, zero);
            let _ = m.atomic(record, Rmw::Add, p_uav, single);
            let bar = m.call(record, bar_fn, vec![k80, k11]);
            let _ = m.load(record, p_lds);
            m.terminate(record, Term::Ret);

            let context = compute_ctx([256, 1, 1], Some(32), 32);
            m.pass_barrier(&context);
            let V::Inst(instruction) = bar else {
                unreachable!()
            };
            assert_eq!(
                m.barrier_mode(instruction),
                Some(BARRIER_SYNC | BARRIER_UAV_GLOBAL | BARRIER_TGSM)
            );
            m.write();
        }

        // Case C: dx.op.atomicBinOp (UAV atomic) + barrier(11) -> strictly keeps barrier(11).
        {
            let (mut m, record) = base_module();
            let i32t = m.int(32);
            let i8t = m.int(8);
            let i8p = m.ptr(i8t);
            let voidt = m.void();
            let handle_ty = m.named_struct("dx.types.Handle", vec![i8p]);
            let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let bar_ty = m.func_ty(voidt, vec![i32t, i32t]);
            m.ptr(bar_ty);
            let bar_fn = m.function("dx.op.barrier", bar_ty, Some(Attr::NoDuplicate), false);
            let ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
            m.ptr(ann_ty);
            let ann_fn = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
            let atm_ty = m.func_ty(i32t, vec![i32t, handle_ty, i32t, i32t, i32t, i32t, i32t]);
            m.ptr(atm_ty);
            let atm_fn = m.function("dx.op.atomicBinOp.i32", atm_ty, None, false);

            let arr = m.array(64, i32t);
            let lds = m.global("lds", arr, 3);
            let (zero, single, k11, k78, k80, k216) = (
                m.i32(0),
                m.i32(1),
                m.i32(11),
                m.i32(78),
                m.i32(80),
                m.i32(216),
            );
            let (k_uav_kind, undef_h, undef_i) = (m.i32(0x100b), m.undef(handle_ty), m.undef(i32t));
            let p_lds = m.element(record, lds, zero);
            m.store(record, p_lds, single);
            let props = m.aggregate(props_ty, &[k_uav_kind, zero]);
            let call_result = m.call(record, ann_fn, vec![k216, undef_h, props]);
            let _ = m.call(
                record,
                atm_fn,
                vec![k78, call_result, zero, zero, undef_i, undef_i, single],
            );
            let bar = m.call(record, bar_fn, vec![k80, k11]);
            let _ = m.load(record, p_lds);
            m.terminate(record, Term::Ret);

            let context = compute_ctx([256, 1, 1], Some(32), 32);
            m.pass_barrier(&context);
            let V::Inst(instruction) = bar else {
                unreachable!()
            };
            assert_eq!(
                m.barrier_mode(instruction),
                Some(BARRIER_SYNC | BARRIER_UAV_GLOBAL | BARRIER_TGSM)
            );
            m.write();
        }
    }

    #[test]
    fn d2_1_barrier_war_uav_read_retired_by_branch_vs_unretired() {
        let build = |retire_before_bar: bool| -> Option<u32> {
            let (mut m, b0) = base_module();
            let block = m.new_block();
            let b2 = m.new_block();
            let i32t = m.int(32);
            let i8t = m.int(8);
            let i8p = m.ptr(i8t);
            let voidt = m.void();
            let handle_ty = m.named_struct("dx.types.Handle", vec![i8p]);
            let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let resource_ty =
                m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
            let bar_ty = m.func_ty(voidt, vec![i32t, i32t]);
            m.ptr(bar_ty);
            let bar_fn = m.function("dx.op.barrier", bar_ty, Some(Attr::NoDuplicate), false);
            let ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
            m.ptr(ann_ty);
            let ann_fn = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
            let ld_ty = m.func_ty(resource_ty, vec![i32t, handle_ty, i32t, i32t]);
            m.ptr(ld_ty);
            let ld_fn = m.function("dx.op.bufferLoad.i32", ld_ty, Some(Attr::ReadOnly), false);
            let st_ty = m.func_ty(
                voidt,
                vec![i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t],
            );
            m.ptr(st_ty);
            let st_fn = m.function("dx.op.bufferStore.i32", st_ty, None, false);

            let arr = m.array(64, i32t);
            let lds = m.global("lds", arr, 3);
            let (zero, single, k11, k68, k69, k80, k216) = (
                m.i32(0),
                m.i32(1),
                m.i32(11),
                m.i32(68),
                m.i32(69),
                m.i32(80),
                m.i32(216),
            );
            let (k_uav_kind, mask1, undef_h, undef_i) =
                (m.i32(0x100a), m.i8(1), m.undef(handle_ty), m.undef(i32t));
            let props = m.aggregate(props_ty, &[k_uav_kind, zero]);
            let call_result = m.call(b0, ann_fn, vec![k216, undef_h, props]);
            let result = m.call(b0, ld_fn, vec![k68, call_result, zero, undef_i]);
            let extract_result = m.extract(b0, result, 0);
            if retire_before_bar {
                let cmp_result = m.cmp(b0, pred::IUGT, extract_result, zero);
                m.terminate(b0, Term::CondBr(cmp_result, block, b2));
            } else {
                m.terminate(b0, Term::Br(block));
            }
            let p0 = m.element(block, lds, zero);
            let _ = m.atomic(block, Rmw::Add, p0, single);
            let bar = m.call(block, bar_fn, vec![k80, k11]);
            let _ = m.load(block, p0);
            m.call(
                block,
                st_fn,
                vec![
                    k69,
                    call_result,
                    zero,
                    undef_i,
                    extract_result,
                    extract_result,
                    extract_result,
                    extract_result,
                    mask1,
                ],
            );
            m.terminate(block, Term::Ret);
            m.terminate(b2, Term::Ret);

            let context = compute_ctx([256, 1, 1], Some(32), 32);
            m.pass_barrier(&context);
            let V::Inst(instruction) = bar else {
                unreachable!()
            };
            let chosen_mode = m.barrier_mode(instruction);
            m.write();
            chosen_mode
        };

        assert_eq!(
            build(true),
            Some(BARRIER_SYNC | BARRIER_TGSM),
            "retired UAV load before LDS atomic + barrier narrows to 9"
        );
        assert_eq!(
            build(false),
            Some(BARRIER_SYNC | BARRIER_UAV_GLOBAL | BARRIER_TGSM),
            "unretired UAV load before UAV store keeps 11 (WAR guard)"
        );
    }
}
