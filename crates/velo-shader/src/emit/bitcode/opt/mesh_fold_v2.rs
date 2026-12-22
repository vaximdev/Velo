use crate::det::{HashMap, HashSet};
use crate::emit;
use std::mem;

use super::pressure::{HALF_REG, post_dominators};
use super::trial::Fit;
use super::*;

const REG_STEP: usize = 8;
const FREE_REGS: usize = 64;
const SPILL_REGS: usize = 168;

const STEADY_READS: [&str; 7] = [
    "rawBufferLoad",
    "bufferLoad",
    "cbufferLoadLegacy",
    "createHandleFromHeap",
    "createHandleFromBinding",
    "annotateHandle",
    "waveReadLaneFirst",
];

type Hoist = Vec<(usize, u32)>;

fn keeps_occupancy(earlier: usize, later: usize) -> bool {
    let (earlier, later) = (earlier.div_ceil(HALF_REG), later.div_ceil(HALF_REG));
    if earlier >= SPILL_REGS {
        return later <= earlier;
    }
    later <= FREE_REGS || later.div_ceil(REG_STEP) <= earlier.div_ceil(REG_STEP)
}

impl Module {
    pub(super) fn hoist_fitting(&mut self, hoists: &[Hoist]) -> usize {
        if hoists.is_empty() {
            return 0;
        }
        let earlier = self.register_peak();
        let (claimed, _) = self.apply_fitting(
            hoists.len(),
            Fit::Prefix,
            |later| keeps_occupancy(earlier, later),
            |m, take| {
                take.iter()
                    .for_each(|&this_take| m.hoist_to_entry(&hoists[this_take]))
            },
        );
        claimed.len()
    }

    fn hoist_to_entry(&mut self, hoist: &Hoist) {
        for &(item, this_item) in hoist {
            self.blocks[item]
                .body
                .retain(|&this_body| this_body != this_item);
            self.blocks[0].body.push(this_item);
        }
    }

    pub(super) fn always_run_blocks(
        &self,
        origin: usize,
        until: Option<usize>,
    ) -> Option<Vec<usize>> {
        let tree = self.dominator_tree();
        let pd = post_dominators(self, &tree);
        let mut blocks = Vec::new();
        let mut this_origin = origin;
        loop {
            this_origin = *pd.get(this_origin)?;
            if Some(this_origin) == until || this_origin == self.blocks.len() {
                return Some(blocks);
            }
            if this_origin > self.blocks.len() || blocks.len() >= self.blocks.len() {
                return None;
            }
            if !self.cycles_back(this_origin, until) {
                blocks.push(this_origin);
            }
        }
    }

    fn cycles_back(&self, origin: usize, avoid: Option<usize>) -> bool {
        let mut visited = vec![false; self.blocks.len()];
        let mut workload: Vec<usize> = successors(self.blocks[origin].term).to_vec();
        while let Some(b) = workload.pop() {
            if b == origin {
                return true;
            }
            if Some(b) == avoid || mem::replace(&mut visited[b], true) {
                continue;
            }
            workload.extend(successors(self.blocks[b].term).iter().copied());
        }
        false
    }

    pub(super) fn steady_read_hoists(&self, chain: &[usize]) -> Vec<Hoist> {
        let effects = self.effects();
        let mut steady = HashSet::default();
        for &item in &self.blocks[0].body {
            if !self.lane_dependent_call(item) && self.operands_within(item, &steady) {
                steady.insert(item);
            }
        }
        let mut arithmetic: HashMap<u32, (usize, usize)> = HashMap::default();
        let mut hoists = Vec::new();
        let mut rank = 0;
        for &item in chain {
            for &this_item in &self.blocks[item].body {
                rank += 1;
                let mut invariant = true;
                for_each_operand(&self.insts[this_item as usize].op, |v| {
                    if let V::Inst(instruction) = v
                        && !steady.contains(&instruction)
                        && !arithmetic.contains_key(&instruction)
                    {
                        invariant = false;
                    }
                });
                if !invariant {
                    continue;
                }
                if self.call_named(this_item, &STEADY_READS) {
                    let mut needed = Vec::new();
                    self.gather_arithmetic(this_item, &arithmetic, &mut needed);
                    needed.sort_unstable();
                    let mut hoist: Hoist = needed.into_iter().map(|(_, b, d)| (b, d)).collect();
                    hoist.push((item, this_item));
                    for &(_, inner_item) in &hoist {
                        arithmetic.remove(&inner_item);
                        steady.insert(inner_item);
                    }
                    hoists.push(hoist);
                } else if self.class(&effects, this_item) == Effect::Pure
                    && !self.lane_dependent_call(this_item)
                {
                    arithmetic.insert(this_item, (rank, item));
                }
            }
        }
        hoists
    }

    fn gather_arithmetic(
        &self,
        number: u32,
        arithmetic: &HashMap<u32, (usize, usize)>,
        into: &mut Vec<(usize, usize, u32)>,
    ) {
        let mut needed = Vec::new();
        for_each_operand(&self.insts[number as usize].op, |v| {
            if let V::Inst(instruction) = v
                && let Some(&(rank, b)) = arithmetic.get(&instruction)
            {
                needed.push((rank, b, instruction));
            }
        });
        for (rank, b, d) in needed {
            if into.iter().any(|&(_, _, item)| item == d) {
                continue;
            }
            into.push((rank, b, d));
            self.gather_arithmetic(d, arithmetic, into);
        }
    }

    fn operands_within(&self, number: u32, defined: &HashSet<u32>) -> bool {
        let mut within = true;
        for_each_operand(&self.insts[number as usize].op, |v| {
            if let V::Inst(instruction) = v
                && !defined.contains(&instruction)
            {
                within = false;
            }
        });
        within
    }

    fn call_short_name(&self, number: u32) -> Option<&str> {
        let Op::Call(f, _) = &self.insts[number as usize].op else {
            return None;
        };
        let name = self.funcs[*f as usize].name.as_str();
        Some(name.strip_prefix("dx.op.").unwrap_or(name))
    }

    fn call_named(&self, number: u32, prefixes: &[&str]) -> bool {
        self.call_short_name(number)
            .is_some_and(|short| prefixes.iter().any(|prefix| short.starts_with(prefix)))
    }

    fn lane_dependent_call(&self, i: u32) -> bool {
        matches!(self.insts[i as usize].op, Op::Phi(_))
            || self.call_named(i, &["wave", "quad", "threadId", "flattenedThreadId"])
                && !self.call_named(i, &["waveReadLaneFirst"])
    }
}

impl Module {
    /// Moves into block `0` each read that every iteration of the folded mesh loop runs at an
    /// address defined before the loop and independent of the lane, while the register peak keeps
    /// the warp's occupancy. Returns how many reads moved.
    /// Epoch-3 Lever #1 uniform-budgeted hoisting: hoists strictly wave-uniform
    /// (`UR*`-eligible) reads into `preheader` capped at `MAX_UNIFORM_SCALARS` (`24`)
    /// scalars with `0` varying loads — replacing the forbidden IR `register_peak()` check.
    pub(crate) fn hoist_folded_mesh_reads_at(
        &mut self,
        preheader: usize,
        header: usize,
        latch: usize,
    ) -> usize {
        if !emit::mesh_fold_dyn() {
            return if preheader == 0 {
                self.hoist_folded_mesh_reads()
            } else {
                0
            };
        }
        const MAX_UNIFORM_SCALARS: usize = 24;
        if latch >= self.blocks.len() || latch == preheader {
            return 0;
        }
        let Some(chain) = self.always_run_blocks(header, Some(latch)) else {
            return 0;
        };
        let scalar_width = |m: &Self, identifier: u32| -> usize {
            match m.types.get(m.insts[identifier as usize].ty.0 as usize) {
                Some(TypeDef::Struct(_, fields)) => fields.len().clamp(1, 4),
                Some(TypeDef::Int(64)) | Some(TypeDef::Double) => 2,
                _ => 1,
            }
        };
        // Precompute total uses per instruction inside blocks outside the prologue (loop body).
        let tree_all = self.dominator_tree();
        let mut loop_uses = vec![0u32; self.insts.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            if tree_all.dominates(index, preheader) {
                continue;
            }
            for &identifier in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        loop_uses[instruction as usize] =
                            loop_uses[instruction as usize].saturating_add(1);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), _, _)) = block.term {
                loop_uses[u as usize] = loop_uses[u as usize].saturating_add(1);
            }
        }
        let tree = self.dominator_tree();
        // Seed `steady` with all non-lane-dependent values defined in blocks dominating `preheader`.
        let mut steady = HashSet::default();
        for &item in &tree.order {
            if !tree.dominates(item, preheader) {
                continue;
            }
            for &this_item in &self.blocks[item].phis {
                // Prologue PHIs in blocks strictly dominating or equal to preheader are uniform
                // (verified by fold_mesh_wave32_dyn).
                steady.insert(this_item);
            }
            for &this_item in &self.blocks[item].body {
                if !self.lane_dependent_call(this_item) && self.operands_within(this_item, &steady)
                {
                    steady.insert(this_item);
                }
            }
        }
        let effects = self.effects();
        let mut arithmetic: HashMap<u32, (usize, usize)> = HashMap::default();
        let mut hoists: Vec<(Hoist, usize)> = Vec::new();
        let mut rank = 0usize;
        for &item in &chain {
            for &this_item in &self.blocks[item].body {
                rank += 1;
                let mut invariant = true;
                for_each_operand(&self.insts[this_item as usize].op, |v| {
                    if let V::Inst(instruction) = v
                        && !steady.contains(&instruction)
                        && !arithmetic.contains_key(&instruction)
                    {
                        invariant = false;
                    }
                });
                if !invariant {
                    continue;
                }
                if self.call_named(this_item, &STEADY_READS) {
                    // Never hoist varying loads: all operands are already proven in steady/arithmetic.
                    let mut needed = Vec::new();
                    self.gather_arithmetic(this_item, &arithmetic, &mut needed);
                    needed.sort_unstable();
                    let mut hoist: Hoist = needed.into_iter().map(|(_, bb, d)| (bb, d)).collect();
                    hoist.push((item, this_item));
                    // P2 fix: charge scalar width for BOTH the hoisted load and any hoisted
                    // dependencies that remain live in the loop outside this hoist group.
                    let mut internal_uses: HashMap<u32, u32> = HashMap::default();
                    for &(_, inner_item) in &hoist {
                        for_each_operand(&self.insts[inner_item as usize].op, |v| {
                            if let V::Inst(instruction) = v {
                                *internal_uses.entry(instruction).or_insert(0) += 1;
                            }
                        });
                    }
                    let mut scalar_cost = 0usize;
                    for &(_, inner_item) in &hoist {
                        let internal_use = internal_uses.get(&inner_item).copied().unwrap_or(0);
                        if inner_item == this_item || loop_uses[inner_item as usize] > internal_use
                        {
                            scalar_cost += scalar_width(self, inner_item);
                        }
                        arithmetic.remove(&inner_item);
                        steady.insert(inner_item);
                    }
                    hoists.push((hoist, scalar_cost));
                } else if self.class(&effects, this_item) == Effect::Pure
                    && !self.lane_dependent_call(this_item)
                {
                    arithmetic.insert(this_item, (rank, item));
                }
            }
        }
        let mut budget_used = 0usize;
        let mut moved = 0usize;
        for (hoist, cost) in hoists {
            if budget_used + cost > MAX_UNIFORM_SCALARS {
                break;
            }
            for (b, i) in hoist {
                self.blocks[b].body.retain(|&this_body| this_body != i);
                self.blocks[preheader].body.push(i);
            }
            budget_used += cost;
            moved += 1;
        }
        moved
    }

    pub(crate) fn hoist_folded_mesh_reads(&mut self) -> usize {
        let Some(Term::Br(header)) = self.blocks.first().and_then(|block| block.term) else {
            return 0;
        };
        let Some(latch) = (1..self.blocks.len()).find(
            |&b| matches!(self.blocks[b].term, Some(Term::CondBr(_, back, _)) if back == header),
        ) else {
            return 0;
        };
        let Some(chain) = self.always_run_blocks(header, Some(latch)) else {
            return 0;
        };
        let hoists = self.steady_read_hoists(&chain);
        self.hoist_fitting(&hoists)
    }
}

#[cfg(test)]
mod tests {
    use crate::emit::bitcode::opt::FOLD;
    use crate::emit::bitcode::{Attr, Bin, Term, V, pred};
    use crate::emit::container::SigElement;
    use crate::emit::shader::{Mesh, SLOT_SHIFTS, Shader};
    use crate::emit::{with_w14_mesh_workgroup_fold, with_w14_mesh_workgroup_fold_v2};

    struct Folded {
        s: Shader,
        shared: u32,
        guarded: u32,
        per_lane: u32,
        lane_read: u32,
    }

    fn row_read(shader: &mut Shader, number: usize, location: V) -> V {
        let raw_handle = shader.root_srv_handle(SLOT_SHIFTS);
        let (none, bit_mask, alignment) = (
            shader.m.undef(shader.t.i32),
            shader.m.i8(1),
            shader.m.i32(4),
        );
        let resource_result = shader.t.res_ret;
        shader.op(
            number,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            resource_result,
            139,
            &[raw_handle, location, none, bit_mask, alignment],
        )
    }

    fn inst_of(v: V) -> u32 {
        match v {
            V::Inst(instruction) => instruction,
            _ => panic!("not an instruction"),
        }
    }

    fn mesh_shell() -> Shader {
        let mut shader = Shader::new(false);
        shader.threads = Some([128, 1, 1]);
        shader.mesh = Some(Mesh {
            max_vertices: 128,
            max_primitives: 128,
            topology: 2,
        });
        shader.outputs.push(SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 0xF,
            half: false,
        });
        shader
    }

    fn early_out_mesh() -> (Shader, u32) {
        let mut mesh_shell_result = mesh_shell();
        let this_entry = mesh_shell_result.entry;
        let (void, i32t) = (mesh_shell_result.t.void, mesh_shell_result.t.i32);
        let thread_id = mesh_shell_result.op(
            this_entry,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            i32t,
            96,
            &[],
        );
        let total = mesh_shell_result.m.i32(128);
        mesh_shell_result.op(
            this_entry,
            "setMeshOutputCounts",
            Attr::NoUnwind,
            void,
            168,
            &[total, total],
        );
        let limit = mesh_shell_result.m.i32(100);
        let inside = mesh_shell_result
            .m
            .cmp(this_entry, pred::IULT, thread_id, limit);
        let cont = mesh_shell_result.m.new_block();
        let finished = mesh_shell_result.m.new_block();
        mesh_shell_result
            .m
            .terminate(this_entry, Term::CondBr(inside, cont, finished));
        mesh_shell_result.m.terminate(finished, Term::Ret);
        let sixteen = mesh_shell_result.m.i32(16);
        let four = mesh_shell_result.m.i32(4);
        let displacement = mesh_shell_result.m.bin(cont, Bin::Shl, sixteen, four);
        let shared = row_read(&mut mesh_shell_result, cont, displacement);
        let _ = mesh_shell_result.m.extract(cont, shared, 0);
        let z = mesh_shell_result.m.i32(0);
        mesh_shell_result.op(
            cont,
            "emitIndices",
            Attr::NoUnwind,
            void,
            169,
            &[thread_id, z, z, z],
        );
        mesh_shell_result.m.terminate(cont, Term::Ret);
        (mesh_shell_result, inst_of(shared))
    }

    fn folded_mesh() -> Folded {
        let mut mesh_shell_result = mesh_shell();
        let this_entry = mesh_shell_result.entry;
        let (void, i32t) = (mesh_shell_result.t.void, mesh_shell_result.t.i32);
        let thread_id = mesh_shell_result.op(
            this_entry,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            i32t,
            96,
            &[],
        );
        let total = mesh_shell_result.m.i32(128);
        mesh_shell_result.op(
            this_entry,
            "setMeshOutputCounts",
            Attr::NoUnwind,
            void,
            168,
            &[total, total],
        );
        let five = mesh_shell_result.m.i32(5);
        let near = mesh_shell_result
            .m
            .cmp(this_entry, pred::IULT, thread_id, five);
        let side = mesh_shell_result.m.new_block();
        let join = mesh_shell_result.m.new_block();
        mesh_shell_result
            .m
            .terminate(this_entry, Term::CondBr(near, side, join));
        let at_side = mesh_shell_result.m.i32(32);
        let guarded = row_read(&mut mesh_shell_result, side, at_side);
        mesh_shell_result.m.terminate(side, Term::Br(join));
        let sixteen = mesh_shell_result.m.i32(16);
        let four = mesh_shell_result.m.i32(4);
        let displacement = mesh_shell_result.m.bin(join, Bin::Shl, sixteen, four);
        let shared = row_read(&mut mesh_shell_result, join, displacement);
        let per_lane = row_read(&mut mesh_shell_result, join, thread_id);
        let i32_result = mesh_shell_result.m.i32(7);
        let lane_read = mesh_shell_result.op(
            join,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            i32t,
            118,
            &[i32_result],
        );
        let z = mesh_shell_result.m.i32(0);
        let x = mesh_shell_result.m.extract(join, shared, 0);
        let y = mesh_shell_result.m.extract(join, per_lane, 0);
        let _ = mesh_shell_result.m.extract(side, guarded, 0);
        let _ = mesh_shell_result.m.bin(join, Bin::Add, x, y);
        mesh_shell_result.op(
            join,
            "emitIndices",
            Attr::NoUnwind,
            void,
            169,
            &[thread_id, z, z, z],
        );
        mesh_shell_result.m.terminate(join, Term::Ret);
        Folded {
            s: mesh_shell_result,
            shared: inst_of(shared),
            guarded: inst_of(guarded),
            per_lane: inst_of(per_lane),
            lane_read: inst_of(lane_read),
        }
    }

    fn in_entry(shader: &Shader, number: u32) -> bool {
        shader.m.blocks[0].body.contains(&number)
    }

    #[test]
    fn w14_mesh_fold_v2_hoists_only_every_iteration_lane_free_reads() {
        use crate::emit::lower::TEST_HOST_WAVE32;
        struct ResetWave(Option<bool>);
        impl Drop for ResetWave {
            fn drop(&mut self) {
                TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _guard = ResetWave(TEST_HOST_WAVE32.replace(Some(true)));

        let mut v1 = folded_mesh();
        assert!(with_w14_mesh_workgroup_fold(true, || {
            with_w14_mesh_workgroup_fold_v2(false, || v1.s.try_fold_mesh_wave32(FOLD))
        }));
        for item in [v1.shared, v1.guarded, v1.per_lane, v1.lane_read] {
            assert!(!in_entry(&v1.s, item), "v1 keeps reads in the loop");
        }

        let mut v2_alone = folded_mesh();
        assert!(!with_w14_mesh_workgroup_fold(false, || {
            with_w14_mesh_workgroup_fold_v2(true, || v2_alone.s.try_fold_mesh_wave32(FOLD))
        }));
        assert_eq!(v2_alone.s.threads, Some([128, 1, 1]));

        let mut v2 = folded_mesh();
        assert!(with_w14_mesh_workgroup_fold(true, || {
            with_w14_mesh_workgroup_fold_v2(true, || v2.s.try_fold_mesh_wave32(FOLD))
        }));
        assert_eq!(v2.s.threads, Some([32, 1, 1]));
        assert!(v2.s.m.well_formed().is_ok());
        assert!(
            in_entry(&v2.s, v2.shared),
            "every-iteration constant-address read moves"
        );
        assert!(
            in_entry(&v2.s, v2.lane_read),
            "lane-free waveReadLaneFirst moves"
        );
        assert!(
            !in_entry(&v2.s, v2.guarded),
            "a read behind a lane guard stays"
        );
        assert!(!in_entry(&v2.s, v2.per_lane), "a per-lane read stays");
        assert!(!v2.s.finish().is_empty());
    }

    #[test]
    fn w14_mesh_fold_v2_never_lifts_a_read_above_an_early_out() {
        use crate::emit::lower::TEST_HOST_WAVE32;
        struct ResetWave(Option<bool>);
        impl Drop for ResetWave {
            fn drop(&mut self) {
                TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _guard = ResetWave(TEST_HOST_WAVE32.replace(Some(true)));

        let (mut s, shared) = early_out_mesh();
        assert!(with_w14_mesh_workgroup_fold(true, || {
            with_w14_mesh_workgroup_fold_v2(true, || s.try_fold_mesh_wave32(FOLD))
        }));
        assert!(s.m.well_formed().is_ok());
        assert!(
            !in_entry(&s, shared),
            "a read below an early out stays inside the loop"
        );
    }
}
