//! Recover structured fast-skip branches around expensive private lighting,
//! shadow, and material dependency cones feeding one or more `Select` ops.
//!
//! Adapted from @frizzynero (nerofrizzy/Whiskey v0.1.1) and vodka-upstream.
//!
//! Supports:
//! - Statically wave-uniform predicates (`CondBr(cond, ...)`), merging via
//!   direct `Phi([(taken, arm), (bypass, pre)])`.
//! - Spatially coherent per-lane predicates (`VELO_WAVE_FAST_SKIP`, default on
//!   for compute on NVIDIA/non-AMD; `VELO_PIXEL_WAVE_SKIP=1` opt-in for
//!   uniform-only pixel regions): emits `dx.op.waveAnyTrue(113, pred)` so an
//!   entire Wave32 skips heavy texture/buffer/ALU evaluation when no active
//!   lane needs it, while preserving exact per-lane `Select(cond, t, f)`
//!   inside `arm` when mixed lanes are active.
//! - Natural-loop interior blocks (`VELO_LOOP_LIGHTING_GATES`, default on on
//!   NVIDIA/non-AMD), preserving loop headers, backedges, and self-loop PHIs.
//!
//! Safety invariants:
//! - Only pure ALU/math intrinsics and explicit-LOD read-only resource loads
//!   move into the gated arm.
//! - Implicit-LOD `Sample`/`SampleBias`/`SampleCmp`/`SampleGrad`/`CalculateLOD`,
//!   derivatives (`DerivCoarseX/Y`, `DerivFineX/Y`), quad ops, wave ops,
//!   UAV/memory stores, atomics, barriers, and `discard` are never moved and
//!   act as hard collection fences.
//! - Pixel stages NEVER emit dynamic `waveAnyTrue` fast-skip branches because
//!   `waveAnyTrue` excludes helper lanes that downstream derivatives may read.

use crate::det::HashMap;
use crate::emit;
use std::mem;

use super::Scope;
use super::{Attr, Bin, Effect, Inst, Module, Op, Term, TypeDef, V, for_each_operand, successors};

/// Weighted cost thresholds for hoisting a private dependency cone into a branch.
const UNIFORM_MIN_COST: u32 = 16;
const UNIFORM_MIN_PURE_INSTS: usize = 10;
const WAVE_SKIP_MIN_COST: u32 = 24;
const WAVE_SKIP_MIN_PURE_INSTS: usize = 18;
const MAX_GROUP_SELECTS: usize = 16;
const MAX_SCAN_BACK: usize = 192;
const MAX_GATES_PER_SHADER: usize = 16;
const MAX_BLOCKS_FOR_GATING: usize = 2048;

struct Gate {
    condition: V,
    take_true: bool,
    /// True when `condition` is per-lane and requires `dx.op.waveAnyTrue` + in-arm `Select`.
    dynamic_uniform: bool,
    start: usize,
    end: usize,
    moved: Vec<u32>,
}

#[derive(Clone, Copy)]
struct ConeStats {
    cost: u32,
    tex_ops: u32,
    mem_ops: u32,
    insts: usize,
}

impl Module {
    pub(crate) fn guard_material_work(&mut self) -> usize {
        if !emit::lighting_gates_enabled()
            || self.blocks.is_empty()
            || self.blocks.len() > MAX_BLOCKS_FOR_GATING
        {
            return 0;
        }
        if self.pixel && !emit::pixel_wave_skip_enabled() {
            return 0;
        }
        // `dx.op.waveAnyTrue` excludes pixel helper lanes, which can corrupt
        // downstream screen-space derivatives or quad ops; disallow dynamic
        // wave skipping in pixel stages unconditionally.
        let allow_wave_skip = emit::wave_fast_skip_enabled() && !self.pixel;
        let allow_loops = emit::loop_lighting_gates_enabled();
        let allow_uniform = emit::host_nvidia();
        if !allow_uniform && !allow_wave_skip {
            return 0;
        }
        self.guard_material_work_with(allow_uniform, allow_wave_skip, allow_loops)
    }

    pub(crate) fn guard_material_work_with(
        &mut self,
        allow_uniform: bool,
        allow_wave_skip: bool,
        allow_loops: bool,
    ) -> usize {
        // Hard quad-lane safety invariant: pixel stages never use dynamic `waveAnyTrue`.
        let allow_wave_skip = allow_wave_skip && !self.pixel;
        if (!allow_uniform && !allow_wave_skip)
            || self.blocks.is_empty()
            || self.blocks.len() > MAX_BLOCKS_FOR_GATING
        {
            return 0;
        }
        let ua = self.uniform_analysis(Scope::plain());
        let allow_uniform = allow_uniform && ua.reducible();
        if !allow_uniform && !allow_wave_skip {
            return 0;
        }
        let in_loop = if allow_loops {
            Vec::new()
        } else {
            self.natural_loop_blocks()
        };
        let effects = self.effects();
        let mut uses = vec![0usize; self.insts.len()];
        for block in &self.blocks {
            for &identifier in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        uses[instruction as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(i), ..)) = block.term {
                uses[i as usize] += 1;
            }
        }

        let mut inserted = 0usize;
        let mut remaining = MAX_GATES_PER_SHADER;
        let orig_blocks = self.blocks.len();
        for index in 0..orig_blocks {
            if remaining == 0 {
                break;
            }
            if (!allow_loops && in_loop[index]) || self.blocks[index].term.is_none() {
                continue;
            }
            let body = &self.blocks[index].body;
            let mut best: Option<(u32, Gate)> = None;
            let mut begin = 0;
            while begin < body.len() {
                let Op::Select(cond @ V::Inst(_), _, _) = self.insts[body[begin] as usize].op
                else {
                    begin += 1;
                    continue;
                };
                let mut end = begin + 1;
                while end < body.len()
                    && end - begin < MAX_GROUP_SELECTS
                    && matches!(self.insts[body[end] as usize].op, Op::Select(c, ..) if c == cond)
                {
                    end += 1;
                }
                let types_ok = body[begin..end].iter().all(|&id| {
                    matches!(
                        self.types[self.insts[id as usize].ty.0 as usize],
                        TypeDef::Int(32) | TypeDef::Int(1) | TypeDef::Float
                    )
                });
                if types_ok {
                    let is_uniform = allow_uniform && ua.is_wave_at(cond, index);
                    if is_uniform || allow_wave_skip {
                        let dynamic_uniform = !is_uniform;
                        for take_true in [true, false] {
                            if let Some((moved, statistics)) = self.private_material_arm(
                                body,
                                begin,
                                end,
                                cond,
                                take_true,
                                dynamic_uniform,
                                &uses,
                                &effects,
                            ) {
                                if best.as_ref().is_none_or(|(c, _)| statistics.cost > *c) {
                                    best = Some((
                                        statistics.cost,
                                        Gate {
                                            condition: cond,
                                            take_true,
                                            dynamic_uniform,
                                            start: begin,
                                            end,
                                            moved,
                                        },
                                    ));
                                }
                            }
                        }
                    }
                }
                begin = end;
            }
            if let Some((_, gate)) = best {
                self.split_material_arm(index, gate, &mut uses);
                remaining -= 1;
                inserted += 1;
            }
        }
        inserted
    }

    fn natural_loop_blocks(&self) -> Vec<bool> {
        let block_count = self.blocks.len();
        let mut inside = vec![false; block_count];
        let tree = self.dominator_tree();
        let mut workload = Vec::new();
        for &item in &tree.order {
            let tails: Vec<usize> = tree.preds[item]
                .iter()
                .copied()
                .filter(|&predicate| {
                    predicate < block_count && Self::dominates(&tree.idom, item, predicate)
                })
                .collect();
            if tails.is_empty() {
                continue;
            }
            let mut visited = vec![false; block_count];
            visited[item] = true;
            inside[item] = true;
            workload.clear();
            for tail in tails {
                if !visited[tail] {
                    visited[tail] = true;
                    inside[tail] = true;
                    workload.push(tail);
                }
            }
            while let Some(b) = workload.pop() {
                for &this_item in &tree.preds[b] {
                    if this_item < block_count && !visited[this_item] {
                        visited[this_item] = true;
                        inside[this_item] = true;
                        workload.push(this_item);
                    }
                }
            }
        }
        inside
    }

    /// Explicitly identifies any implicit-derivative, quad-neighbour, or
    /// wave-lane operation that must NEVER be hoisted across control flow.
    fn is_implicit_derivative_or_neighbour_op(&self, id: u32, effects: &[Effect]) -> bool {
        if matches!(self.class(effects, id), Effect::Writes | Effect::Lanes) {
            return true;
        }
        let Op::Call(f, arguments) = &self.insts[id as usize].op else {
            return false;
        };
        let name = self.func_name(*f);
        if name.starts_with("dx.op.sample.")
            || name.starts_with("dx.op.sampleBias.")
            || name.starts_with("dx.op.sampleCmp.")
            || name.starts_with("dx.op.sampleGrad.")
            || name.starts_with("dx.op.calculateLOD.")
            || name.starts_with("dx.op.deriv")
            || name.starts_with("dx.op.quad")
            || name.starts_with("dx.op.wave")
        {
            return true;
        }
        if name == "dx.op.unary.f32" {
            let code = arguments
                .first()
                .and_then(|&argument| self.int_k(argument))
                .map(|(_, k)| k);
            // DXIL unary.f32 opcodes 83..=86 are screen-space derivatives
            // (DerivCoarseX/Y, DerivFineX/Y); never hoist across control flow.
            if matches!(code, Some(83..=86)) {
                return true;
            }
        }
        false
    }

    /// Returns `(cost, is_tex, is_mem)` if `id` is a side-effect-free,
    /// derivative-free, wave-independent operation safe to move into a
    /// guarded branch arm. Returns `None` for any disallowed operation.
    fn safe_speculative_op(
        &self,
        identifier: u32,
        effects: &[Effect],
    ) -> Option<(u32, bool, bool)> {
        if self.is_implicit_derivative_or_neighbour_op(identifier, effects) {
            return None;
        }
        match &self.insts[identifier as usize].op {
            Op::Bin(Bin::SDiv | Bin::UDiv | Bin::URem, ..) => Some((2, false, false)),
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) | Op::Select(..) => {
                Some((1, false, false))
            }
            Op::Call(f, arguments) => {
                let name = self.func_name(*f);
                if self.material_read(identifier).is_some()
                    || name.starts_with("dx.op.textureLoad.")
                    || name.starts_with("dx.op.sampleLevel.")
                    || name.starts_with("dx.op.sampleCmpLevelZero.")
                    || name.starts_with("dx.op.textureGather.")
                    || name.starts_with("dx.op.textureGatherCmp.")
                {
                    return Some((10, true, true));
                }
                if name.starts_with("dx.op.rawBufferLoad.") || name.starts_with("dx.op.bufferLoad.")
                {
                    return Some((4, false, true));
                }
                if name.starts_with("dx.op.cbufferLoadLegacy.")
                    || name.starts_with("dx.op.cbufferLoad.")
                {
                    return Some((2, false, true));
                }
                if matches!(
                    name,
                    "dx.op.createHandleFromBinding"
                        | "dx.op.createHandleFromHeap"
                        | "dx.op.annotateHandle"
                        | "dx.op.getDimensions"
                ) {
                    return Some((1, false, false));
                }
                if matches!(
                    name,
                    "dx.op.dot2.f32" | "dx.op.dot3.f32" | "dx.op.dot4.f32" | "dx.op.tertiary.f32"
                ) {
                    return Some((2, false, false));
                }
                if name == "dx.op.unary.f32" {
                    let code = arguments
                        .first()
                        .and_then(|&argument| self.int_k(argument))
                        .map(|(_, k)| k);
                    if matches!(code, Some(83..=86)) {
                        return None;
                    }
                    let cost = if matches!(code, Some(12..=25)) { 2 } else { 1 };
                    return Some((cost, false, false));
                }
                if matches!(
                    name,
                    "dx.op.binary.f32"
                        | "dx.op.unary.i32"
                        | "dx.op.binary.i32"
                        | "dx.op.tertiary.i32"
                        | "dx.op.unaryBits.i32"
                        | "dx.op.isSpecialFloat.f32"
                        | "dx.op.legacyF16ToF32"
                        | "dx.op.legacyF32ToF16"
                        | "dx.op.makeDouble"
                        | "dx.op.splitDouble"
                ) {
                    return Some((1, false, false));
                }
                None
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn private_material_arm(
        &self,
        body: &[u32],
        start: usize,
        end: usize,
        condition: V,
        take_true: bool,
        dynamic_uniform: bool,
        uses: &[usize],
        effects: &[Effect],
    ) -> Option<(Vec<u32>, ConeStats)> {
        let mut needed: HashMap<u32, usize> = HashMap::default();
        for &identifier in &body[start..end] {
            let Op::Select(_, t, f) = self.insts[identifier as usize].op else {
                return None;
            };
            // All results become parallel PHIs at the join. A later select in this
            // group cannot consume an earlier result in the same group.
            if [t, f]
                .iter()
                .any(|v| matches!(v, V::Inst(i) if body[start..end].contains(i)))
            {
                return None;
            }
            let chosen = if take_true { t } else { f };
            if let V::Inst(source) = chosen {
                *needed.entry(source).or_default() += 1;
            }
        }
        if needed.is_empty() {
            return None;
        }
        let mut moved = Vec::new();
        let mut cost = 0u32;
        let mut texture_operations = 0u32;
        let mut memory_operations = 0u32;
        for &identifier in body[..start].iter().rev().take(MAX_SCAN_BACK) {
            let Some((operation_cost, is_texture, is_memory)) =
                self.safe_speculative_op(identifier, effects)
            else {
                // Hard fence: never move loads or expressions across stores,
                // barriers, wave ops, derivatives, or unknown calls.
                break;
            };
            // Condition stays in the pre-block `b` for CondBr / waveAnyTrue.
            if V::Inst(identifier) == condition {
                continue;
            }
            // Only move instructions whose EVERY user in the entire function is
            // already inside this private arm (external uses pin the def in `b`).
            if needed.get(&identifier) != Some(&uses[identifier as usize]) {
                continue;
            }
            moved.push(identifier);
            cost = cost.saturating_add(operation_cost);
            texture_operations += u32::from(is_texture);
            memory_operations += u32::from(is_memory);
            for_each_operand(&self.insts[identifier as usize].op, |v| {
                if let V::Inst(source) = v {
                    *needed.entry(source).or_default() += 1;
                }
            });
        }
        let statistics = ConeStats {
            cost,
            tex_ops: texture_operations,
            mem_ops: memory_operations,
            insts: moved.len(),
        };
        let worthwhile = if dynamic_uniform {
            statistics.cost >= WAVE_SKIP_MIN_COST
                && (statistics.tex_ops >= 1
                    || statistics.mem_ops >= 3
                    || statistics.insts >= WAVE_SKIP_MIN_PURE_INSTS)
        } else {
            statistics.cost >= UNIFORM_MIN_COST
                && (statistics.mem_ops >= 1 || statistics.insts >= UNIFORM_MIN_PURE_INSTS)
        };
        if !worthwhile {
            return None;
        }
        moved.reverse();
        Some((moved, statistics))
    }

    fn split_material_arm(&mut self, number: usize, gate: Gate, uses: &mut [usize]) {
        let arm = self.new_block();
        let join = self.new_block();
        let mut content = mem::take(&mut self.blocks[number].body);
        self.blocks[join].body = content.split_off(gate.end);
        let selects = content.split_off(gate.start);
        let mut moving = gate.moved.iter().copied().peekable();
        content.retain(|identifier| moving.next_if_eq(identifier).is_none());
        self.blocks[number].body = content;
        self.blocks[arm].body = gate.moved;

        // Retarget outgoing edges of `b` (including self-loops `b -> b`) so PHIs
        // in successors receive incoming edges from `join`.
        let term = self.blocks[number].term.take();
        for &succ in successors(term).iter() {
            for &phi in &self.blocks[succ].phis {
                if let Op::Phi(ref mut incoming) = self.insts[phi as usize].op {
                    for (_, predicate) in incoming {
                        if *predicate == number {
                            *predicate = join;
                        }
                    }
                }
            }
        }
        self.blocks[join].term = term;
        self.blocks[arm].term = Some(Term::Br(join));

        if gate.dynamic_uniform {
            // Emit `pred = take_true ? cond : !cond`, `any = waveAnyTrue(pred)`,
            // `CondBr(any, arm, join)`. Inside `arm`, keep exact per-lane
            // `Select(cond, t, f)` so inactive lanes in a mixed wave still
            // produce `bypass` identically.
            let i1_ty = self.int(1);
            let i32_ty = self.int(32);
            let vote_predicate = if gate.take_true {
                gate.condition
            } else {
                let true_v = self.bool(true);
                let not_id = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: i1_ty,
                    op: Op::Bin(Bin::Xor, gate.condition, true_v, 0),
                });
                self.blocks[number].body.push(not_id);
                V::Inst(not_id)
            };
            if let V::Inst(instruction) = gate.condition
                && let Some(u) = uses.get_mut(instruction as usize)
            {
                *u += 1;
            }
            let signature = self.func_ty(i1_ty, vec![i32_ty, i1_ty]);
            self.ptr(signature);
            let V::Func(f_any) =
                self.function("dx.op.waveAnyTrue", signature, Some(Attr::NoUnwind), false)
            else {
                unreachable!()
            };
            let operation_any = self.i32(113);
            let any_id = self.insts.len() as u32;
            self.insts.push(Inst {
                ty: i1_ty,
                op: Op::Call(f_any, vec![operation_any, vote_predicate]),
            });
            self.blocks[number].body.push(any_id);
            self.blocks[number].term = Some(Term::CondBr(V::Inst(any_id), arm, join));

            for &select in &selects {
                let type_id = self.insts[select as usize].ty;
                let Op::Select(cond, t, f) = self.insts[select as usize].op else {
                    unreachable!()
                };
                let bypass = if gate.take_true { f } else { t };
                if let V::Inst(instruction) = bypass
                    && let Some(u) = uses.get_mut(instruction as usize)
                {
                    *u += 1;
                }
                let arm_sel_id = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: type_id,
                    op: Op::Select(cond, t, f),
                });
                self.blocks[arm].body.push(arm_sel_id);
                self.insts[select as usize].op =
                    Op::Phi(vec![(V::Inst(arm_sel_id), arm), (bypass, number)]);
            }
        } else {
            let (yes, no) = if gate.take_true {
                (arm, join)
            } else {
                (join, arm)
            };
            self.blocks[number].term = Some(Term::CondBr(gate.condition, yes, no));
            for &select in &selects {
                let Op::Select(_, t, f) = self.insts[select as usize].op else {
                    unreachable!()
                };
                let (claimed, bypass) = if gate.take_true { (t, f) } else { (f, t) };
                self.insts[select as usize].op = Op::Phi(vec![(claimed, arm), (bypass, number)]);
            }
        }
        self.forget_hints(|identifier| selects.contains(&identifier));
        self.blocks[join].phis = selects;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::pred;
    use crate::emit::shader::Shader;

    #[test]
    fn wave_fast_skip_emits_wave_any_true_and_preserves_mixed_lane_select() {
        let mut s = Shader::new(false);
        let this_entry = s.entry;
        let pointer_c = s.m.global("gc", s.t.i32, 3);
        let pointer_x = s.m.global("gx", s.t.f32, 3);
        let pointer_o0 = s.m.global("go0", s.t.f32, 3);
        let pointer_o1 = s.m.global("go1", s.t.f32, 3);
        let lane = s.op(
            this_entry,
            "waveGetLaneIndex",
            Attr::ReadNone,
            s.t.i32,
            111,
            &[],
        );
        let c_value = s.m.load(this_entry, pointer_c);
        let x = s.m.load(this_entry, pointer_x);
        let sum_lane = s.m.bin(this_entry, Bin::Add, c_value, lane);
        let zero_i = s.m.i32(0);
        let cond = s.m.cmp(this_entry, pred::NE, sum_lane, zero_i);
        // Build an expensive private RGB cone (18 pure ALU + FMad ops) feeding two selects.
        let single = s.m.f32(1.0f32.to_bits());
        let mut accumulated = x;
        for _ in 0..16 {
            accumulated = s.op(
                this_entry,
                "tertiary.f32",
                Attr::ReadNone,
                s.t.f32,
                46,
                &[accumulated, x, single],
            );
        }
        let r0 = s.op(
            this_entry,
            "unary.f32",
            Attr::ReadNone,
            s.t.f32,
            24,
            &[accumulated],
        );
        let r1 = s.m.bin(this_entry, Bin::Mul, accumulated, single);
        let zero_f = s.m.f32(0.0f32.to_bits());
        let sel0 = s.m.select(this_entry, cond, r0, zero_f);
        let sel1 = s.m.select(this_entry, cond, r1, zero_f);
        s.m.store(this_entry, pointer_o0, sel0);
        s.m.store(this_entry, pointer_o1, sel1);
        s.m.terminate(this_entry, Term::Ret);

        let before_blocks = s.m.blocks.len();
        let gates = s.m.guard_material_work_with(false, true, true);
        assert_eq!(gates, 1);
        assert_eq!(
            s.m.blocks.len(),
            before_blocks + 2,
            "expected arm + join blocks"
        );
        let any_calls: usize = s.m.blocks[this_entry]
            .body
            .iter()
            .filter(|&&identifier| {
                s.m.call_args(V::Inst(identifier), "dx.op.waveAnyTrue")
                    .is_some()
            })
            .count();
        assert_eq!(any_calls, 1, "per-lane gate must emit dx.op.waveAnyTrue");
        // Verify arm still executes per-lane Select(cond, t, f) for both results.
        let arm = before_blocks;
        let arm_selects = s.m.blocks[arm]
            .body
            .iter()
            .filter(|&&id| matches!(s.m.insts[id as usize].op, Op::Select(c, _, _) if c == cond))
            .count();
        assert_eq!(
            arm_selects, 2,
            "arm must preserve per-lane selects for mixed waves"
        );
        // Join block has both PHIs merging arm select and bypass zero.
        let join = before_blocks + 1;
        assert_eq!(s.m.blocks[join].phis.len(), 2);
    }

    #[test]
    fn inverted_polarity_wave_fast_skip_emits_xor_and_wave_any_true() {
        let mut s = Shader::new(false);
        let this_entry = s.entry;
        let pointer_x = s.m.global("ix", s.t.f32, 3);
        let pointer_o = s.m.global("io", s.t.f32, 3);
        let lane = s.op(
            this_entry,
            "waveGetLaneIndex",
            Attr::ReadNone,
            s.t.i32,
            111,
            &[],
        );
        let zero_i = s.m.i32(0);
        let cond = s.m.cmp(this_entry, pred::EQ, lane, zero_i);
        let x = s.m.load(this_entry, pointer_x);
        let single = s.m.f32(1.0f32.to_bits());
        let mut accumulated = x;
        for _ in 0..18 {
            accumulated = s.op(
                this_entry,
                "tertiary.f32",
                Attr::ReadNone,
                s.t.f32,
                46,
                &[accumulated, x, single],
            );
        }
        let zero_f = s.m.f32(0.0f32.to_bits());
        // Heavy cone is on the FALSE arm (`take_true == false`).
        let sel = s.m.select(this_entry, cond, zero_f, accumulated);
        s.m.store(this_entry, pointer_o, sel);
        s.m.terminate(this_entry, Term::Ret);

        let earlier = s.m.blocks.len();
        s.m.guard_material_work_with(false, true, true);
        assert_eq!(s.m.blocks.len(), earlier + 2);
        let has_not = s.m.blocks[this_entry].body.iter().any(
            |&id| matches!(s.m.insts[id as usize].op, Op::Bin(Bin::Xor, c, _, _) if c == cond),
        );
        assert!(
            has_not,
            "false-arm wave skip must negate cond before waveAnyTrue"
        );
    }

    #[test]
    fn loop_lighting_gate_retargets_self_loop_phis_cleanly() {
        let mut this_shader = Shader::new(false);
        let record = this_shader.entry;
        let loop_b = this_shader.m.new_block();
        let exit_b = this_shader.m.new_block();
        let pointer_x = this_shader.m.global("lx", this_shader.t.f32, 3);
        let pointer_o = this_shader.m.global("lo", this_shader.t.f32, 3);
        let x = this_shader.m.load(record, pointer_x);
        let zero_i = this_shader.m.i32(0);
        let one_i = this_shader.m.i32(1);
        let four_i = this_shader.m.i32(4);
        this_shader.m.terminate(record, Term::Br(loop_b));

        let iv_id = this_shader.m.insts.len() as u32;
        this_shader.m.insts.push(Inst {
            ty: this_shader.t.i32,
            op: Op::Phi(vec![(zero_i, record)]),
        });
        this_shader.m.blocks[loop_b].phis.push(iv_id);
        let iv = V::Inst(iv_id);
        let lane = this_shader.op(
            loop_b,
            "waveGetLaneIndex",
            Attr::ReadNone,
            this_shader.t.i32,
            111,
            &[],
        );
        let condition = this_shader.m.cmp(loop_b, pred::NE, lane, iv);
        let one_f = this_shader.m.f32(1.0f32.to_bits());
        let mut accumulated = x;
        for _ in 0..18 {
            accumulated = this_shader.op(
                loop_b,
                "tertiary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                46,
                &[accumulated, x, one_f],
            );
        }
        let zero_f = this_shader.m.f32(0.0f32.to_bits());
        let sel = this_shader.m.select(loop_b, condition, accumulated, zero_f);
        this_shader.m.store(loop_b, pointer_o, sel);
        let next_iv = this_shader.m.bin(loop_b, Bin::Add, iv, one_i);
        let keep = this_shader.m.cmp(loop_b, pred::IULT, next_iv, four_i);
        if let Op::Phi(ref mut inc) = this_shader.m.insts[iv_id as usize].op {
            inc.push((next_iv, loop_b));
        }
        this_shader
            .m
            .terminate(loop_b, Term::CondBr(keep, loop_b, exit_b));
        this_shader.m.terminate(exit_b, Term::Ret);

        // With allow_loops=false, loop block must NOT be split.
        let earlier = this_shader.m.blocks.len();
        assert_eq!(
            this_shader.m.guard_material_work_with(false, true, false),
            0
        );
        assert_eq!(this_shader.m.blocks.len(), earlier);

        // With allow_loops=true, loop block splits and retargets backedge PHI cleanly.
        assert_eq!(this_shader.m.guard_material_work_with(false, true, true), 1);
        assert_eq!(
            this_shader.m.blocks.len(),
            earlier + 2,
            "loop block must split when allow_loops=true"
        );
        let join = earlier + 1;
        let Op::Phi(ref inc) = this_shader.m.insts[iv_id as usize].op else {
            unreachable!()
        };
        assert!(inc.contains(&(zero_i, record)));
        assert!(inc.contains(&(next_iv, join)));
        assert!(!inc.iter().any(|&(_, item)| item == loop_b));
    }

    #[test]
    fn side_effect_fence_blocks_moving_across_store() {
        let mut this_shader = Shader::new(false);
        let this_entry = this_shader.entry;
        let pointer_x = this_shader.m.global("fx", this_shader.t.f32, 3);
        let pointer_side = this_shader.m.global("fside", this_shader.t.f32, 3);
        let pointer_o = this_shader.m.global("fo", this_shader.t.f32, 3);
        let lane = this_shader.op(
            this_entry,
            "waveGetLaneIndex",
            Attr::ReadNone,
            this_shader.t.i32,
            111,
            &[],
        );
        let zero_i = this_shader.m.i32(0);
        let condition = this_shader.m.cmp(this_entry, pred::NE, lane, zero_i);
        let x = this_shader.m.load(this_entry, pointer_x);
        let single = this_shader.m.f32(1.0f32.to_bits());
        let mut accumulated = x;
        for _ in 0..18 {
            accumulated = this_shader.op(
                this_entry,
                "tertiary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                46,
                &[accumulated, x, single],
            );
        }
        // Intervening store acts as a hard fence between `acc` and `sel`.
        this_shader.m.store(this_entry, pointer_side, single);
        let zero_f = this_shader.m.f32(0.0f32.to_bits());
        let sel = this_shader
            .m
            .select(this_entry, condition, accumulated, zero_f);
        this_shader.m.store(this_entry, pointer_o, sel);
        this_shader.m.terminate(this_entry, Term::Ret);

        let earlier = this_shader.m.blocks.len();
        this_shader.m.guard_material_work_with(false, true, true);
        assert_eq!(
            this_shader.m.blocks.len(),
            earlier,
            "store fence must block speculative motion"
        );
    }

    #[test]
    fn wave_fast_skip_compute_shader_passes_dxil_validation() {
        let mut this_shader = Shader::new(false);
        this_shader.threads = Some([64, 1, 1]);
        this_shader.lds_dwords = 4;
        let this_entry = this_shader.entry;
        let lds = this_shader.lds();
        let thread_id = this_shader.op(
            this_entry,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            this_shader.t.i32,
            96,
            &[],
        );
        let zero_i = this_shader.m.i32(0);
        let one_i = this_shader.m.i32(1);
        let p0 = this_shader.m.element(this_entry, lds, zero_i);
        let p1 = this_shader.m.element(this_entry, lds, one_i);
        let raw_x = this_shader.m.load(this_entry, p0);
        let x = this_shader.m.cast(
            this_entry,
            super::super::Cast::Bitcast,
            raw_x,
            this_shader.t.f32,
        );
        let condition = this_shader.m.cmp(this_entry, pred::NE, thread_id, zero_i);
        let one_f = this_shader.m.f32(1.0f32.to_bits());
        let mut accumulated = x;
        for _ in 0..18 {
            accumulated = this_shader.op(
                this_entry,
                "tertiary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                46,
                &[accumulated, x, one_f],
            );
        }
        let zero_f = this_shader.m.f32(0.0f32.to_bits());
        let sel = this_shader
            .m
            .select(this_entry, condition, accumulated, zero_f);
        let out_bits = this_shader.m.cast(
            this_entry,
            super::super::Cast::Bitcast,
            sel,
            this_shader.t.i32,
        );
        this_shader.m.store(this_entry, p1, out_bits);
        this_shader.m.terminate(this_entry, Term::Ret);

        // `finish()` runs `optimise`, then `guard_material_work()`, then sets `WAVE_OPS`.
        let mut blob = crate::emit::with_wave_fast_skip(true, || this_shader.finish());
        if let Some(file_path) = crate::emit::validator::Validator::default_path() {
            let mut load_result =
                crate::emit::validator::Validator::load(Some(&file_path)).expect("load dxil.dll");
            load_result
                .validate(&mut blob)
                .expect("DXIL validation of wave-fast-skip guarded compute shader");
        }
    }

    #[test]
    fn pixel_stage_disallows_dynamic_wave_any_true_skip() {
        let mut this_shader = Shader::new(false);
        this_shader.m.set_pixel(true);
        let this_entry = this_shader.entry;
        let pointer_x = this_shader.m.global("px", this_shader.t.f32, 3);
        let pointer_o = this_shader.m.global("po", this_shader.t.f32, 3);
        let lane = this_shader.op(
            this_entry,
            "waveGetLaneIndex",
            Attr::ReadNone,
            this_shader.t.i32,
            111,
            &[],
        );
        let zero_i = this_shader.m.i32(0);
        let condition = this_shader.m.cmp(this_entry, pred::NE, lane, zero_i);
        let x = this_shader.m.load(this_entry, pointer_x);
        let single = this_shader.m.f32(1.0f32.to_bits());
        let mut accumulated = x;
        for _ in 0..18 {
            accumulated = this_shader.op(
                this_entry,
                "tertiary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                46,
                &[accumulated, x, single],
            );
        }
        let zero_f = this_shader.m.f32(0.0f32.to_bits());
        let sel = this_shader
            .m
            .select(this_entry, condition, accumulated, zero_f);
        this_shader.m.store(this_entry, pointer_o, sel);
        this_shader.m.terminate(this_entry, Term::Ret);

        let earlier = this_shader.m.blocks.len();
        this_shader.m.guard_material_work_with(false, true, true);
        assert_eq!(
            this_shader.m.blocks.len(),
            earlier,
            "pixel stage must never emit dynamic waveAnyTrue skip"
        );
    }

    #[test]
    fn derivative_opcode_blocks_hoisting_into_gate() {
        let mut this_shader = Shader::new(false);
        let this_entry = this_shader.entry;
        let pointer_x = this_shader.m.global("dx", this_shader.t.f32, 3);
        let pointer_o = this_shader.m.global("do", this_shader.t.f32, 3);
        let lane = this_shader.op(
            this_entry,
            "waveGetLaneIndex",
            Attr::ReadNone,
            this_shader.t.i32,
            111,
            &[],
        );
        let zero_i = this_shader.m.i32(0);
        let condition = this_shader.m.cmp(this_entry, pred::NE, lane, zero_i);
        let x = this_shader.m.load(this_entry, pointer_x);
        let single = this_shader.m.f32(1.0f32.to_bits());
        let mut accumulated = x;
        for _ in 0..18 {
            accumulated = this_shader.op(
                this_entry,
                "tertiary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                46,
                &[accumulated, x, single],
            );
        }
        // DXIL opcode 83 = DerivCoarseX; must act as a hard non-movable op.
        let ddx = this_shader.op(
            this_entry,
            "unary.f32",
            Attr::ReadNone,
            this_shader.t.f32,
            83,
            &[accumulated],
        );
        let zero_f = this_shader.m.f32(0.0f32.to_bits());
        let sel = this_shader.m.select(this_entry, condition, ddx, zero_f);
        this_shader.m.store(this_entry, pointer_o, sel);
        this_shader.m.terminate(this_entry, Term::Ret);

        let earlier = this_shader.m.blocks.len();
        this_shader.m.guard_material_work_with(false, true, true);
        assert_eq!(
            this_shader.m.blocks.len(),
            earlier,
            "derivative opcodes 83..=86 must never move into a gate"
        );
    }

    #[test]
    fn implicit_sample_and_quad_ops_block_hoisting_into_gate() {
        // 1. Implicit-LOD dx.op.sample.f32 must act as a hard non-movable fence.
        {
            let mut this_shader = Shader::new(false);
            let this_entry = this_shader.entry;
            let pointer_x = this_shader.m.global("sx", this_shader.t.f32, 3);
            let pointer_o = this_shader.m.global("so", this_shader.t.f32, 3);
            let lane = this_shader.op(
                this_entry,
                "waveGetLaneIndex",
                Attr::ReadNone,
                this_shader.t.i32,
                111,
                &[],
            );
            let zero_i = this_shader.m.i32(0);
            let condition = this_shader.m.cmp(this_entry, pred::NE, lane, zero_i);
            let x = this_shader.m.load(this_entry, pointer_x);
            let single = this_shader.m.f32(1.0f32.to_bits());
            let mut accumulated = x;
            for _ in 0..18 {
                accumulated = this_shader.op(
                    this_entry,
                    "tertiary.f32",
                    Attr::ReadNone,
                    this_shader.t.f32,
                    46,
                    &[accumulated, x, single],
                );
            }
            let samp = this_shader.op(
                this_entry,
                "sample.f32",
                Attr::ReadOnly,
                this_shader.t.f32,
                60,
                &[accumulated],
            );
            let zero_f = this_shader.m.f32(0.0f32.to_bits());
            let sel = this_shader.m.select(this_entry, condition, samp, zero_f);
            this_shader.m.store(this_entry, pointer_o, sel);
            this_shader.m.terminate(this_entry, Term::Ret);

            let earlier = this_shader.m.blocks.len();
            assert_eq!(this_shader.m.guard_material_work_with(false, true, true), 0);
            assert_eq!(
                this_shader.m.blocks.len(),
                earlier,
                "implicit dx.op.sample.* must never move into a gate"
            );
        }
        // 2. Quad op dx.op.quadReadLaneAt.i32 must act as a hard non-movable fence.
        {
            let mut this_shader = Shader::new(false);
            let this_entry = this_shader.entry;
            let pointer_x = this_shader.m.global("qx", this_shader.t.f32, 3);
            let pointer_o = this_shader.m.global("qo", this_shader.t.f32, 3);
            let lane = this_shader.op(
                this_entry,
                "waveGetLaneIndex",
                Attr::ReadNone,
                this_shader.t.i32,
                111,
                &[],
            );
            let zero_i = this_shader.m.i32(0);
            let condition = this_shader.m.cmp(this_entry, pred::NE, lane, zero_i);
            let x = this_shader.m.load(this_entry, pointer_x);
            let single = this_shader.m.f32(1.0f32.to_bits());
            let mut accumulated = x;
            for _ in 0..18 {
                accumulated = this_shader.op(
                    this_entry,
                    "tertiary.f32",
                    Attr::ReadNone,
                    this_shader.t.f32,
                    46,
                    &[accumulated, x, single],
                );
            }
            let bit_pattern = this_shader.m.cast(
                this_entry,
                super::super::Cast::Bitcast,
                accumulated,
                this_shader.t.i32,
            );
            let ql = this_shader.op(
                this_entry,
                "quadReadLaneAt.i32",
                Attr::ReadOnly,
                this_shader.t.i32,
                122,
                &[bit_pattern, zero_i],
            );
            let qf = this_shader.m.cast(
                this_entry,
                super::super::Cast::Bitcast,
                ql,
                this_shader.t.f32,
            );
            let zero_f = this_shader.m.f32(0.0f32.to_bits());
            let sel = this_shader.m.select(this_entry, condition, qf, zero_f);
            this_shader.m.store(this_entry, pointer_o, sel);
            this_shader.m.terminate(this_entry, Term::Ret);

            let earlier = this_shader.m.blocks.len();
            assert_eq!(this_shader.m.guard_material_work_with(false, true, true), 0);
            assert_eq!(
                this_shader.m.blocks.len(),
                earlier,
                "quadReadLaneAt must never move into a gate"
            );
        }
    }

    fn gated_legacy_guards(per_lane: bool) -> (Shader, [u32; 2]) {
        let mut this_shader = Shader::new(false);
        let this_entry = this_shader.entry;
        let pointer_c = this_shader.m.global("hc", this_shader.t.i32, 3);
        let pointer_x = this_shader.m.global("hx", this_shader.t.f32, 3);
        let pointer_o0 = this_shader.m.global("ho0", this_shader.t.f32, 3);
        let pointer_o1 = this_shader.m.global("ho1", this_shader.t.f32, 3);
        let mut gate = this_shader.m.load(this_entry, pointer_c);
        if per_lane {
            let lane = this_shader.op(
                this_entry,
                "waveGetLaneIndex",
                Attr::ReadNone,
                this_shader.t.i32,
                111,
                &[],
            );
            gate = this_shader.m.bin(this_entry, Bin::Add, gate, lane);
        }
        let x = this_shader.m.load(this_entry, pointer_x);
        let zero_i = this_shader.m.i32(0);
        let condition = this_shader.m.cmp(this_entry, pred::NE, gate, zero_i);
        let single = this_shader.m.f32(1.0f32.to_bits());
        let mut accumulated = x;
        for _ in 0..16 {
            accumulated = this_shader.op(
                this_entry,
                "tertiary.f32",
                Attr::ReadNone,
                this_shader.t.f32,
                46,
                &[accumulated, x, single],
            );
        }
        let r0 = this_shader.op(
            this_entry,
            "unary.f32",
            Attr::ReadNone,
            this_shader.t.f32,
            24,
            &[accumulated],
        );
        let r1 = this_shader.m.bin(this_entry, Bin::Mul, accumulated, single);
        let zero_f = this_shader.m.f32(0.0f32.to_bits());
        let sel0 = this_shader.m.select(this_entry, condition, r0, zero_f);
        let sel1 = this_shader.m.select(this_entry, condition, r1, zero_f);
        this_shader.m.mark_legacy_mul_guard(sel0);
        this_shader.m.mark_legacy_mul_guard(sel1);
        this_shader.m.store(this_entry, pointer_o0, sel0);
        this_shader.m.store(this_entry, pointer_o1, sel1);
        this_shader.m.terminate(this_entry, Term::Ret);
        let (V::Inst(g0), V::Inst(g1)) = (sel0, sel1) else {
            unreachable!()
        };
        this_shader.m.legacy_mul_sites.insert(g1);
        (this_shader, [g0, g1])
    }

    fn assert_gate_forgets_hints(per_lane: bool) {
        let (mut s, guards) = gated_legacy_guards(per_lane);
        assert_eq!(s.m.verify(), Ok(()));
        assert_eq!(s.m.guard_material_work_with(!per_lane, per_lane, true), 1);
        assert!(
            guards
                .iter()
                .all(|&g| matches!(s.m.insts[g as usize].op, Op::Phi(_)))
        );
        assert!(s.m.legacy_mul_guards.is_empty());
        assert!(s.m.legacy_mul_sites.is_empty());
        assert_eq!(s.m.verify(), Ok(()));
    }

    #[test]
    fn wave_skip_gate_forgets_the_hints_of_selects_it_turns_into_phis() {
        assert_gate_forgets_hints(true);
    }

    #[test]
    fn uniform_gate_forgets_the_hints_of_selects_it_turns_into_phis() {
        assert_gate_forgets_hints(false);
    }
}
