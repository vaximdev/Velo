//! `W14-MESH-WORKGROUP-FOLD` (`Gitea#5441` / `5a5ba4452d`, cache tag `(8, 65)`):
//! Folds a `32 * passes`-thread (`64`, `96`, or `128` lanes) mesh shader whose lanes
//! never interact (no LDS, no barriers, no quad ops, no cross-lane wave ops other than
//! `waveReadLaneFirst`, no memory writes, constant `setMeshOutputCounts`) into a single
//! 32-lane host warp (`[32, 1, 1]`) executing `passes` iterations (`flat = lane + iter * 32`).

use crate::det::HashSet;
use crate::emit;
use std::iter;
use std::mem;

use super::{
    Attr, Bin, Module, Op, Term, Ty, V, for_each_operand, map_operands, opt, pred, successors,
};

impl Module {
    /// Every reachable return goes through this block and no execution
    /// can revisit it. A watchdog bypass counts as a real return here.
    fn mesh_once(&self, tree: &opt::Tree, block: usize) -> bool {
        let mut saw_return = false;
        for &b in &tree.order {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                saw_return = true;
                if !tree.dominates(block, b) {
                    return false;
                }
            }
        }
        let mut visited = vec![false; self.blocks.len()];
        let mut todo = successors(self.blocks[block].term).to_vec();
        while let Some(b) = todo.pop() {
            if b == block {
                return false;
            }
            if !mem::replace(&mut visited[b], true) {
                todo.extend_from_slice(&successors(self.blocks[b].term));
            }
        }
        saw_return
    }

    fn mesh_calls(&self, tree: &opt::Tree, name: &str) -> Vec<(usize, u32)> {
        let mut calls = Vec::new();
        for &item in &tree.order {
            for &identifier in &self.blocks[item].body {
                if let Op::Call(f, _) = self.insts[identifier as usize].op
                    && self.funcs[f as usize].name == name
                {
                    calls.push((item, identifier));
                }
            }
        }
        calls
    }

    /// Move only the integer suffix of an existing exact all-lane call.
    /// The two broadcasts stay in place. Group agreement follows from
    /// the original call's contract: identical dynamic lanes, identical
    /// SSA values and no new executions, even across divergent work.
    pub(crate) fn early_mesh_counts(&mut self) -> bool {
        let tree = self.dominator_tree();
        let calls = self.mesh_calls(&tree, "dx.op.setMeshOutputCounts");
        let &[(late, call)] = calls.as_slice() else {
            return false;
        };
        let Op::Call(_, arguments) = &self.insts[call as usize].op else {
            return false;
        };
        if arguments.len() != 3 || !self.mesh_once(&tree, late) {
            return false;
        }
        let mut needed = HashSet::from_iter([arguments[1], arguments[2]]);
        let mut moving = vec![call];
        let content = &self.blocks[late].body;
        let pos = content
            .iter()
            .position(|&this_body| this_body == call)
            .unwrap();
        for &identifier in content[..pos].iter().rev() {
            if !needed.remove(&V::Inst(identifier)) {
                continue;
            }
            let op = &self.insts[identifier as usize].op;
            if !matches!(
                op,
                Op::Cmp(32..=41, ..) | Op::Bin(Bin::Or, _, _, 0) | Op::Select(..)
            ) || self.int_bits(self.insts[identifier as usize].ty).is_none()
            {
                return false;
            }
            moving.push(identifier);
            for_each_operand(op, |v| {
                if self.int_k(v).is_none() {
                    needed.insert(v);
                }
            });
        }
        if needed.len() != 2 {
            return false;
        }
        let waves = self.mesh_calls(&tree, "dx.op.waveReadLaneFirst.i32");
        let roots: Vec<_> = waves
            .into_iter()
            .filter(|&(_, identifier)| needed.contains(&V::Inst(identifier)))
            .collect();
        let &[(early, _), (another, _)] = roots.as_slice() else {
            return false;
        };
        if early != another
            || early == late
            || !tree.dominates(early, late)
            || !self.mesh_once(&tree, early)
        {
            return false;
        }
        // The suffix has no side effects. Every use remains dominated
        // because its old definition was in late, dominated by early.
        self.blocks[late]
            .body
            .retain(|identifier| !moving.contains(identifier));
        self.blocks[early].body.extend(moving.into_iter().rev());
        debug_assert!(self.well_formed().is_ok());
        true
    }

    /// Recognize the exact-count preclear and two guest exports to the
    /// same owned slot. All three are guarded by the same SSA predicate.
    /// At the join, only the last writer can contribute nonzero indices.
    #[cfg(test)]
    pub(crate) fn single_mesh_export(&mut self) -> bool {
        let tree = self.dominator_tree();
        let calls = self.mesh_calls(&tree, "dx.op.emitIndices");
        let &[(clear, left), (zero, right), (latest, c)] = calls.as_slice() else {
            return false;
        };
        let Some(Term::Br(join)) = self.blocks[latest].term else {
            return false;
        };
        let [begin] = *tree.preds[clear].as_slice() else {
            return false;
        };
        let Some(Term::CondBr(lock_guard, yes, skip)) = self.blocks[begin].term else {
            return false;
        };
        if clear == zero
            || clear == latest
            || zero == latest
            || yes != clear
            || skip == clear
            || !matches!(self.blocks[clear].term, Some(Term::Br(t)) if t == skip)
            || !tree.dominates(begin, join)
            || !self.mesh_once(&tree, join)
            || !self.mesh_once(&tree, begin)
            || self.blocks[latest].body.last() != Some(&c)
        {
            return false;
        }
        let Op::Call(_, arguments) = &self.insts[c as usize].op else {
            return false;
        };
        let &[_, slot, x, y, z] = arguments.as_slice() else {
            return false;
        };
        let V::Inst(flat) = slot else { return false };
        let Op::Call(f, _) = self.insts[flat as usize].op else {
            return false;
        };
        if self.funcs[f as usize].name != "dx.op.flattenedThreadIdInGroup.i32"
            || !tree.order.iter().any(|&this_order| {
                tree.dominates(this_order, begin) && self.blocks[this_order].body.contains(&flat)
            })
        {
            return false;
        }
        for &(block, identifier) in &calls {
            let [origin] = *tree.preds[block].as_slice() else {
                return false;
            };
            let Some(Term::CondBr(g, t, f)) = self.blocks[origin].term else {
                return false;
            };
            let Op::Call(_, arguments) = &self.insts[identifier as usize].op else {
                return false;
            };
            if g != lock_guard
                || t != block
                || f == block
                || arguments.len() != 5
                || arguments[1] != slot
                || (identifier != c
                    && !arguments[2..]
                        .iter()
                        .all(|&argument| self.int_k(argument) == Some((32, 0))))
            {
                return false;
            }
        }
        // Single-entry, acyclic region with a single exit. Reject barriers,
        // unrelated effects and spare-index programs. The last write jumps
        // directly to the exit, so neither zero can follow it.
        let effects = self.effects();
        let mut visited = vec![false; self.blocks.len()];
        let mut todo = vec![begin];
        while let Some(block) = todo.pop() {
            if block == join || mem::replace(&mut visited[block], true) {
                continue;
            }
            if block != begin
                && self.blocks[block].body.iter().any(|&identifier| {
                    ![left, right, c].contains(&identifier) && self.has_effect(&effects, identifier)
                })
            {
                return false;
            }
            let succs = successors(self.blocks[block].term);
            if succs.is_empty() || succs.iter().any(|&succ| tree.rpo[succ] <= tree.rpo[block]) {
                return false;
            }
            todo.extend_from_slice(&succs);
        }
        if !visited[clear] || !visited[zero] || !visited[latest] {
            return false;
        }
        let mut indices = [x, y, z];
        let nil = self.i32(0);
        for value in &mut indices {
            let phi = self.phi(join, self.type_of(*value));
            self.set_phi(
                phi,
                tree.preds[join]
                    .iter()
                    .map(|&predicate| (if predicate == latest { *value } else { nil }, predicate))
                    .collect(),
            );
            *value = phi;
        }
        for &(block, identifier) in &calls {
            self.blocks[block]
                .body
                .retain(|&this_body| this_body != identifier);
        }
        let write = self.new_block();
        let tail = self.split_tail(join, 0);
        self.terminate(join, Term::CondBr(lock_guard, write, tail));
        let Op::Call(_, arguments) = &mut self.insts[c as usize].op else {
            unreachable!()
        };
        arguments[2..].copy_from_slice(&indices);
        self.blocks[write].body.push(c);
        self.terminate(write, Term::Br(tail));
        debug_assert!(self.well_formed().is_ok());
        true
    }

    fn output_slot(&self, identifier: u32) -> Option<V> {
        let Op::Call(f, arguments) = &self.insts[identifier as usize].op else {
            return None;
        };
        let name = self.funcs[*f as usize].name.as_str();
        (name.starts_with("dx.op.storeVertexOutput")
            || name.starts_with("dx.op.storePrimitiveOutput"))
        .then(|| arguments.get(5).copied())
        .flatten()
    }

    fn store_diamond(&self, tree: &opt::Tree, head: usize) -> Option<(V, usize, usize, V)> {
        let Some(Term::CondBr(lock_guard, arm, join)) = self.blocks[head].term else {
            return None;
        };
        let slot = self.blocks[arm]
            .body
            .iter()
            .find_map(|&identifier| self.output_slot(identifier))?;
        (arm != join
            && tree.preds[arm] == [head]
            && self.blocks[arm].phis.is_empty()
            && matches!(self.blocks[arm].term, Some(Term::Br(to)) if to == join))
        .then_some((lock_guard, arm, join, slot))
    }

    fn escaping_blocks(&self, tree: &opt::Tree) -> Vec<bool> {
        let mut home = vec![usize::MAX; self.insts.len()];
        for &item in &tree.order {
            for &identifier in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                home[identifier as usize] = item;
            }
        }
        let mut escapes = vec![false; self.blocks.len()];
        for &item in &tree.order {
            let mut consumed = |v: V| {
                if let V::Inst(instruction) = v {
                    let origin = home[instruction as usize];
                    if origin != usize::MAX && origin != item {
                        escapes[origin] = true;
                    }
                }
            };
            for &identifier in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                for_each_operand(&self.insts[identifier as usize].op, &mut consumed);
            }
            if let Some(Term::CondBr(c, ..)) = self.blocks[item].term {
                consumed(c);
            }
        }
        escapes
    }

    fn mergeable_arm(
        &self,
        effects: &[opt::Effect],
        escapes: &[bool],
        arm: usize,
        slot: V,
    ) -> bool {
        !escapes[arm]
            && self.blocks[arm]
                .body
                .iter()
                .all(|&identifier| match self.output_slot(identifier) {
                    Some(location) => location == slot,
                    None => self.class(effects, identifier) == opt::Effect::Pure,
                })
    }

    pub(crate) fn merge_mesh_guards(&mut self) -> bool {
        let tree = self.dominator_tree();
        let effects = self.effects();
        let escapes = self.escaping_blocks(&tree);
        let mut bridged = vec![false; self.blocks.len()];
        let mut runs = Vec::new();
        for &head in &tree.order {
            if bridged[head] {
                continue;
            }
            let Some((lock_guard, arm, mut join, slot)) = self.store_diamond(&tree, head) else {
                continue;
            };
            if !self.mergeable_arm(&effects, &escapes, arm, slot) {
                continue;
            }
            let mut arms = vec![arm];
            while let Some((next_guard, following, later, _)) = self.store_diamond(&tree, join)
                && next_guard == lock_guard
                && self.blocks[join].phis.is_empty()
                && self.blocks[join].body.is_empty()
                && tree.preds[join].len() == 2
                && self.mergeable_arm(&effects, &escapes, following, slot)
            {
                bridged[join] = true;
                arms.push(following);
                join = later;
            }
            if arms.len() > 1 {
                runs.push((head, lock_guard, arms, join));
            }
        }
        for (head, lock_guard, arms, exit) in &runs {
            let (first, latest) = (arms[0], arms[arms.len() - 1]);
            let last_bridge = tree.preds[latest][0];
            for &arm in &arms[1..] {
                let content = mem::take(&mut self.blocks[arm].body);
                self.blocks[first].body.extend(content);
                self.blocks[arm].term = None;
                self.blocks[tree.preds[arm][0]].term = None;
            }
            self.blocks[*head].term = Some(Term::CondBr(*lock_guard, first, *exit));
            self.blocks[first].term = Some(Term::Br(*exit));
            for &phi in &self.blocks[*exit].phis {
                if let Op::Phi(incoming) = &mut self.insts[phi as usize].op {
                    for (_, origin) in incoming.iter_mut() {
                        if *origin == latest {
                            *origin = first;
                        } else if *origin == last_bridge {
                            *origin = *head;
                        }
                    }
                }
            }
        }
        debug_assert!(self.well_formed().is_ok());
        !runs.is_empty()
    }

    /// Folds a `32 * passes`-thread mesh shader (`passes in 2..=4`) into a single 32-lane
    /// warp (`[32, 1, 1]`) executing `passes` iterations (`flat = lane + iter * 32`),
    /// hoisting `setMeshOutputCounts`, `lane`, and loop-invariant pure setup/handles out
    /// of the loop into entry block `0`.
    ///
    /// Safety preconditions verified strictly before mutating `self`:
    /// - Zero uninitialized globals (no LDS / TGSM or mutable scratch arrays).
    /// - Entry block `0` has no phis and no reachable predecessors.
    /// - Reachable blocks contain zero `Store` / `AtomicRmw` / `CmpXchg`, zero `dx.op.barrier`,
    ///   zero `discard`, zero UAV stores or atomics, zero non-mesh-output `Effect::Writes`
    ///   intrinsics (strict whitelist: `setMeshOutputCounts`, `emitIndices`,
    ///   `storeVertexOutput*`, `storePrimitiveOutput*`), zero `quad*` ops, zero cross-lane
    ///   `wave*` ops other than `waveReadLaneFirst` (118, already per-32-lane host warp on
    ///   Wave32), zero `threadId` (93), and zero non-x `threadIdInGroup` (95).
    /// - Exactly one `dx.op.setMeshOutputCounts` (168) call, in entry block `0`, with
    ///   integer constant vertex and primitive counts.
    /// - At least one reachable `Term::Ret` and at least one thread-id use (`95(0)` or `96`).
    ///
    /// Returns `true` iff the module was transformed; otherwise leaves `self` untouched.
    /// Folds a `32 * passes`-thread mesh shader (`passes in 2..=4`) into a single 32-lane
    /// warp (`[32, 1, 1]`), returning `Some((preheader, loop_header))` on success.
    /// When `E3-MESH-FOLD-DYN` is active, reconciles `VELO_MESH_EXACT=Live` by splitting
    /// any single-entry acyclic uniform prologue `0..=cut_blk`, hoisting the pure uniform
    /// backward slice of dynamic `setMeshOutputCounts(v, p)` into `cut_blk`, and capping
    /// loop iterations to `trips = (umin(umax(v, p), passes * 32) + 31) >> 5` (0 trips on
    /// culled `(0, 0)` meshlets) whenever all mesh output indices are `tid`-indexed.
    pub(crate) fn fold_mesh_wave32_ex(
        &mut self,
        passes: u32,
        i32t: Ty,
    ) -> Option<(usize, usize, usize)> {
        if emit::mesh_fold_dyn() {
            self.fold_mesh_wave32_dyn(passes, i32t)
        } else if self.fold_mesh_wave32_legacy(passes, i32t) {
            let header = match self.blocks[0].term {
                Some(Term::Br(h)) => h,
                _ => return None,
            };
            let latch = (1..self.blocks.len()).find(|&b| {
                matches!(self.blocks[b].term, Some(Term::CondBr(_, back, _)) if back == header)
            })?;
            Some((0, header, latch))
        } else {
            None
        }
    }

    #[allow(dead_code)]
    pub(crate) fn fold_mesh_wave32(&mut self, passes: u32, i32t: Ty) -> bool {
        self.fold_mesh_wave32_ex(passes, i32t).is_some()
    }

    fn fold_mesh_wave32_dyn(&mut self, passes: u32, i32t: Ty) -> Option<(usize, usize, usize)> {
        use crate::det::HashMap;
        use std::collections::VecDeque;

        if !(2..=4).contains(&passes) || self.blocks.is_empty() {
            return None;
        }
        if self.globals.iter().any(|global| global.init.is_none()) {
            return None;
        }
        if !self.blocks[0].phis.is_empty() {
            return None;
        }
        let old_n = self.blocks.len();
        let reached = self.reached();
        for index in (0..old_n).filter(|&index| reached[index]) {
            if successors(self.blocks[index].term).contains(&0) {
                return None;
            }
        }

        let effects = self.effects();
        let mut counts_details: Option<(usize, u32, V, V)> = None;
        let mut tid_insts: HashSet<u32> = HashSet::default();
        let mut mesh_write_instructions: HashSet<u32> = HashSet::default();
        let mut mesh_write_indices: Vec<V> = Vec::new();
        let mut wave_instructions: HashSet<u32> = HashSet::default();
        let mut holder = vec![usize::MAX; self.insts.len()];
        let mut result_count = 0usize;

        for b in (0..old_n).filter(|&index| reached[index]) {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                result_count += 1;
            }
            for &item in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                holder[item as usize] = b;
                match &self.insts[item as usize].op {
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => return None,
                    Op::Call(f, arguments) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        let short = name.strip_prefix("dx.op.").unwrap_or(name);
                        let code = arguments
                            .first()
                            .and_then(|&argument| self.int_value(argument));
                        if code == Some(80)
                            || short == "barrier"
                            || short == "discard"
                            || short.starts_with("bufferStore")
                            || short.starts_with("rawBufferStore")
                            || short.starts_with("textureStore")
                            || short.starts_with("atomic")
                        {
                            return None;
                        }
                        if short.starts_with("quad")
                            || (short.starts_with("wave") && code != Some(118))
                        {
                            return None;
                        }
                        if code == Some(118) {
                            wave_instructions.insert(item);
                        }
                        if self.class(&effects, item) == opt::Effect::Writes {
                            let allowed_mesh_write = code == Some(168)
                                || code == Some(169)
                                || short.starts_with("storeVertexOutput")
                                || short.starts_with("storePrimitiveOutput");
                            if !allowed_mesh_write {
                                return None;
                            }
                            if code != Some(168) {
                                mesh_write_instructions.insert(item);
                                if code == Some(169) {
                                    if let Some(&index) = arguments.get(1) {
                                        mesh_write_indices.push(index);
                                    } else {
                                        return None;
                                    }
                                } else if short.starts_with("storeVertexOutput")
                                    || short.starts_with("storePrimitiveOutput")
                                {
                                    if let Some(&index) = arguments.get(5) {
                                        mesh_write_indices.push(index);
                                    } else {
                                        return None;
                                    }
                                }
                            }
                        }
                        if code == Some(93) {
                            return None;
                        }
                        if code == Some(95) {
                            let comp = arguments
                                .get(1)
                                .and_then(|&argument| self.int_value(argument));
                            if comp != Some(0) {
                                return None;
                            }
                            tid_insts.insert(item);
                        } else if code == Some(96) {
                            tid_insts.insert(item);
                        } else if code == Some(168) {
                            if counts_details.is_some() || arguments.len() != 3 {
                                return None;
                            }
                            counts_details = Some((b, item, arguments[1], arguments[2]));
                        }
                    }
                    _ => {}
                }
            }
        }

        let (counts_block, counts_instruction, v_argument, p_argument) = counts_details?;
        if result_count == 0 || tid_insts.is_empty() {
            return None;
        }

        // 1. Propagate tid-taint across reachable SSA instructions (data dependence).
        let mut tid_tainted = vec![false; self.insts.len()];
        for &thread_id_instruction in &tid_insts {
            tid_tainted[thread_id_instruction as usize] = true;
        }
        loop {
            let mut modified = false;
            for index in (0..old_n).filter(|&index| reached[index]) {
                for &item in self.blocks[index]
                    .phis
                    .iter()
                    .chain(&self.blocks[index].body)
                {
                    if tid_tainted[item as usize] {
                        continue;
                    }
                    let mut dep_thread_id = false;
                    for_each_operand(&self.insts[item as usize].op, |v| {
                        if let V::Inst(instruction) = v
                            && tid_tainted[instruction as usize]
                        {
                            dep_thread_id = true;
                        }
                    });
                    if dep_thread_id {
                        tid_tainted[item as usize] = true;
                        modified = true;
                    }
                }
            }
            if !modified {
                break;
            }
        }

        // 2. Discover the single-entry, single-exit acyclic uniform prologue U starting from 0.
        let mut u_interior: HashSet<usize> = HashSet::default();
        let mut cut_candidates: HashSet<usize> = HashSet::default();
        let mut visited: HashSet<usize> = HashSet::default();
        let mut bfs: VecDeque<usize> = VecDeque::new();
        bfs.push_back(0);
        while let Some(b) = bfs.pop_front() {
            if !visited.insert(b) {
                continue;
            }
            let has_mesh_write = self.blocks[b]
                .body
                .iter()
                .any(|identifier| mesh_write_instructions.contains(identifier));
            if b == counts_block || has_mesh_write {
                cut_candidates.insert(b);
                continue;
            }
            match self.blocks[b].term {
                Some(Term::Br(target)) => {
                    u_interior.insert(b);
                    bfs.push_back(target);
                }
                Some(Term::CondBr(cond, t, f)) => {
                    let condition_tainted = matches!(cond, V::Inst(ci) if tid_tainted[ci as usize]);
                    if condition_tainted {
                        cut_candidates.insert(b);
                    } else {
                        u_interior.insert(b);
                        bfs.push_back(t);
                        bfs.push_back(f);
                    }
                }
                _ => {
                    cut_candidates.insert(b);
                }
            }
        }
        if cut_candidates.len() != 1 {
            return None;
        }
        let cut_block = *cut_candidates.iter().next().unwrap();
        let mut u_all: HashSet<usize> = u_interior.clone();
        u_all.insert(cut_block);

        // P1 fix: reject any outgoing edge from `cut_blk` that loops back into `U` (including self-loop).
        for &item in successors(self.blocks[cut_block].term).iter() {
            if u_all.contains(&item) {
                return None;
            }
        }

        // Verify acyclicity inside U (edges from u_interior only; cut_blk's outgoing edges exit U).
        {
            let mut indeg: HashMap<usize, usize> =
                u_all.iter().map(|&this_u_all| (this_u_all, 0)).collect();
            for &item in &u_interior {
                for &this_item in successors(self.blocks[item].term).iter() {
                    if let Some(d) = indeg.get_mut(&this_item) {
                        *d += 1;
                    } else {
                        return None;
                    }
                }
            }
            let mut q: VecDeque<usize> = indeg
                .iter()
                .filter_map(|(&b, &d)| (d == 0).then_some(b))
                .collect();
            let mut seen_topo = 0usize;
            while let Some(b) = q.pop_front() {
                seen_topo += 1;
                if u_interior.contains(&b) {
                    for &item in successors(self.blocks[b].term).iter() {
                        if let Some(d) = indeg.get_mut(&item) {
                            *d -= 1;
                            if *d == 0 {
                                q.push_back(item);
                            }
                        }
                    }
                }
            }
            if seen_topo != u_all.len() {
                return None;
            }
        }

        // Verify no reachable edge from outside U enters any block in U (single entry at 0),
        // and no block in U \ {0, cut_blk} defines or uses any tid-tainted value or mesh write.
        for index in (0..old_n).filter(|&index| reached[index]) {
            if !u_all.contains(&index) {
                for &item in successors(self.blocks[index].term).iter() {
                    if u_all.contains(&item) {
                        return None;
                    }
                }
            } else if index != 0 && index != cut_block {
                for &item in self.blocks[index]
                    .phis
                    .iter()
                    .chain(&self.blocks[index].body)
                {
                    if tid_tainted[item as usize] || mesh_write_instructions.contains(&item) {
                        return None;
                    }
                    let mut uses_thread_id = false;
                    for_each_operand(&self.insts[item as usize].op, |v| {
                        if let V::Inst(instruction) = v
                            && tid_tainted[instruction as usize]
                        {
                            uses_thread_id = true;
                        }
                    });
                    if uses_thread_id {
                        return None;
                    }
                }
            }
        }

        // Verify counts_blk is either cut_blk or outside U (in which case cut_blk dominates it).
        if counts_block != cut_block && u_all.contains(&counts_block) {
            return None;
        }
        // Verify no phi in cut_blk is tid-tainted.
        for &item in &self.blocks[cut_block].phis {
            if tid_tainted[item as usize] {
                return None;
            }
        }

        // 3. Collect backward data slice S of (v_arg, p_arg) and verify it is 100% uniform
        //    and every instruction in S \ U is pure, non-phi, non-wave, and hoistable to cut_blk.
        let tree = self.dominator_tree();
        if !tree.dominates(cut_block, counts_block) {
            return None;
        }
        // P1 fix: dominance does not make `SetMeshOutputCounts` inevitable (e.g. early return
        // bypassing the call). Require `counts_blk` to post-dominate `cut_blk` before hoisting.
        if counts_block != cut_block {
            let mut visited = vec![false; old_n];
            let mut workload = VecDeque::from([cut_block]);
            visited[cut_block] = true;
            while let Some(current) = workload.pop_front() {
                if current == counts_block {
                    continue;
                }
                let succs = successors(self.blocks[current].term);
                if succs.is_empty() {
                    // Reached a return/exit from `cut_blk` without executing `counts_blk`.
                    return None;
                }
                for &succ in succs.iter() {
                    if succ < old_n && !visited[succ] {
                        visited[succ] = true;
                        workload.push_back(succ);
                    }
                }
            }
        }
        let mut slice_set: HashSet<u32> = HashSet::default();
        let mut workload: Vec<V> = vec![v_argument, p_argument];
        while let Some(v) = workload.pop() {
            let V::Inst(i) = v else { continue };
            if !slice_set.insert(i) {
                continue;
            }
            if tid_tainted[i as usize] || mesh_write_instructions.contains(&i) {
                return None;
            }
            let ob = holder[i as usize];
            if ob == usize::MAX || !reached[ob] {
                return None;
            }
            if !u_all.contains(&ob) {
                // Must be pure, non-phi, non-wave so hoisting to cut_blk is unconditionally safe.
                if matches!(self.insts[i as usize].op, Op::Phi(_))
                    || wave_instructions.contains(&i)
                    || self.class(&effects, i) != opt::Effect::Pure
                {
                    return None;
                }
            }
            for_each_operand(&self.insts[i as usize].op, |operation_v| {
                workload.push(operation_v);
            });
        }

        // Topologically sort instructions in S \ U so they can be hoisted cleanly into cut_blk.
        let hoist_outside: HashSet<u32> = slice_set
            .iter()
            .copied()
            .filter(|&this_slice_set| !u_all.contains(&holder[this_slice_set as usize]))
            .collect();
        let mut hoist_order: Vec<u32> = Vec::with_capacity(hoist_outside.len());
        {
            let mut visited_h: HashSet<u32> = HashSet::default();
            let mut stack: Vec<(u32, bool)> = hoist_outside
                .iter()
                .map(|&this_hoist_outside| (this_hoist_outside, false))
                .collect();
            stack.sort_unstable();
            while let Some((i, post)) = stack.pop() {
                if post {
                    hoist_order.push(i);
                    continue;
                }
                if !visited_h.insert(i) {
                    continue;
                }
                stack.push((i, true));
                let mut deps = Vec::new();
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(instruction) = v
                        && hoist_outside.contains(&instruction)
                    {
                        deps.push(instruction);
                    }
                });
                deps.sort_unstable();
                for dep in deps {
                    if !visited_h.contains(&dep) {
                        stack.push((dep, false));
                    }
                }
            }
        }
        // Check that every non-hoisted operand of a hoisted inst dominates cut_blk.
        for &item in &hoist_order {
            let mut dom_ok = true;
            for_each_operand(&self.insts[item as usize].op, |v| {
                if let V::Inst(instruction) = v
                    && !hoist_outside.contains(&instruction)
                {
                    let ob = holder[instruction as usize];
                    if ob == usize::MAX || !tree.dominates(ob, cut_block) {
                        dom_ok = false;
                    }
                }
            });
            if !dom_ok {
                return None;
            }
        }

        // 4. Determine whether dynamic trip-count capping is provably sound:
        //    every mesh output write index must be directly a `tid_inst`.
        let dynamic_trips = !mesh_write_indices.is_empty()
            && mesh_write_indices
                .iter()
                .all(|v| matches!(v, V::Inst(id) if tid_insts.contains(id)));

        // 5. Partition block 0 and cut_blk into prologue (`keep_*`) vs loop body (`move_*`).
        //    In block 0 (when cut_blk == 0) we also keep waveReadLaneFirst inside body if
        //    it's not in slice_set, matching legacy V1's `wave_in_b0 == false` invariant.
        let mut move_to_body: Vec<u32> = Vec::new();
        let mut is_moved = vec![false; self.insts.len()];

        if cut_block != 0 {
            let b0 = mem::take(&mut self.blocks[0].body);
            let mut keep_0 = Vec::with_capacity(b0.len());
            for identifier in b0 {
                if identifier == counts_instruction || tid_insts.contains(&identifier) {
                    continue;
                }
                let mut dep_moved = false;
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v
                        && is_moved[instruction as usize]
                    {
                        dep_moved = true;
                    }
                });
                if tid_tainted[identifier as usize]
                    || mesh_write_instructions.contains(&identifier)
                    || dep_moved
                {
                    move_to_body.push(identifier);
                    is_moved[identifier as usize] = true;
                } else {
                    keep_0.push(identifier);
                }
            }
            self.blocks[0].body = keep_0;
        }

        let cut_old_body = mem::take(&mut self.blocks[cut_block].body);
        let cut_old_term = self.blocks[cut_block].term.take();
        let mut keep_cut = Vec::with_capacity(cut_old_body.len() + hoist_order.len() + 8);
        for identifier in cut_old_body {
            if identifier == counts_instruction || tid_insts.contains(&identifier) {
                continue;
            }
            let mut dep_moved = false;
            for_each_operand(&self.insts[identifier as usize].op, |v| {
                if let V::Inst(instruction) = v
                    && is_moved[instruction as usize]
                {
                    dep_moved = true;
                }
            });
            let force_body = tid_tainted[identifier as usize]
                || mesh_write_instructions.contains(&identifier)
                || dep_moved
                || (cut_block == 0
                    && wave_instructions.contains(&identifier)
                    && !slice_set.contains(&identifier));
            if force_body {
                move_to_body.push(identifier);
                is_moved[identifier as usize] = true;
            } else {
                keep_cut.push(identifier);
            }
        }
        // Remove hoisted S \ U instructions and counts_inst from their original blocks outside U.
        if !hoist_outside.is_empty() || counts_block != cut_block {
            for index in (0..old_n).filter(|&index| reached[index] && !u_all.contains(&index)) {
                self.blocks[index].body.retain(|identifier| {
                    *identifier != counts_instruction && !hoist_outside.contains(identifier)
                });
            }
        }
        keep_cut.extend(hoist_order);
        keep_cut.push(counts_instruction);
        self.blocks[cut_block].body = keep_cut;

        // 6. Allocate body_entry, loop_header, loop_latch, exit_block.
        // When `cut_blk` branches conditionally on dynamic `has_work`, allocate a dedicated
        // `taken_preheader` on the non-zero-trip edge so 0-trip culled meshlets skip hoisted reads.
        let body_entry = self.new_block();
        let loop_header = self.new_block();
        let loop_latch = self.new_block();
        let exit_block = self.new_block();

        // Rewrite original phis outside U referencing `cut_blk` -> `body_entry`.
        for index in (0..old_n).filter(|&index| reached[index] && !u_all.contains(&index)) {
            for &pid in &self.blocks[index].phis {
                if let Op::Phi(inc) = &mut self.insts[pid as usize].op {
                    for (_, origin) in inc.iter_mut() {
                        if *origin == cut_block {
                            *origin = body_entry;
                        }
                    }
                }
            }
        }
        self.blocks[body_entry].body = move_to_body;
        self.blocks[body_entry].term = cut_old_term;

        // 7. Emit `lane` and trip count in `cut_blk` (`outer_entry` preheader).
        let fty = self.func_ty(i32t, vec![i32t]);
        self.ptr(fty);
        let flat_fn = self.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            fty,
            Some(Attr::ReadNone),
            false,
        );
        let op96 = self.i32(96);
        let lane = self.call(cut_block, flat_fn, vec![op96]);

        let (trips, preheader) = if dynamic_trips {
            let maximum_lanes = passes * 32;
            if let (Some(vc), Some(pc)) = (self.int_value(v_argument), self.int_value(p_argument)) {
                let m = (vc.max(pc) as u32).min(maximum_lanes);
                let t = (m + 31) >> 5;
                if t == 0 {
                    self.terminate(cut_block, Term::Br(exit_block));
                } else {
                    self.terminate(cut_block, Term::Br(loop_header));
                }
                (self.i32(t), cut_block)
            } else {
                let taken_preheader = self.new_block();
                self.terminate(taken_preheader, Term::Br(loop_header));
                let v_gt_p = self.cmp(cut_block, pred::IUGT, v_argument, p_argument);
                let maximum_vp = self.select(cut_block, v_gt_p, v_argument, p_argument);
                let maximum_l = self.i32(maximum_lanes);
                let in_cap = self.cmp(cut_block, pred::IULT, maximum_vp, maximum_l);
                let clamped = self.select(cut_block, in_cap, maximum_vp, maximum_l);
                let k31 = self.i32(31);
                let plus31 = self.bin(cut_block, Bin::Add, clamped, k31);
                let k5 = self.i32(5);
                let bin_result = self.bin(cut_block, Bin::LShr, plus31, k5);
                let zero = self.i32(0);
                let has_work = self.cmp(cut_block, pred::NE, bin_result, zero);
                self.terminate(
                    cut_block,
                    Term::CondBr(has_work, taken_preheader, exit_block),
                );
                (bin_result, taken_preheader)
            }
        } else {
            self.terminate(cut_block, Term::Br(loop_header));
            (self.i32(passes), cut_block)
        };

        // 8. Build loop_header, loop_latch, exit_block.
        let items = self.phi(loop_header, i32t);
        let five = self.i32(5);
        let base = self.bin(loop_header, Bin::Shl, items, five);
        let flat = self.bin(loop_header, Bin::Add, lane, base);
        self.terminate(loop_header, Term::Br(body_entry));

        let single = self.i32(1);
        let next_items = self.bin(loop_latch, Bin::Add, items, single);
        let cont = self.cmp(loop_latch, pred::IULT, next_items, trips);
        self.terminate(loop_latch, Term::CondBr(cont, loop_header, exit_block));
        self.terminate(exit_block, Term::Ret);

        let zero = self.i32(0);
        self.set_phi(items, vec![(zero, preheader), (next_items, loop_latch)]);

        // 9. Clean unreachable blocks and rewrite tid uses + Ret in body blocks.
        for index in 0..old_n {
            if !reached[index] {
                self.blocks[index].phis.clear();
                self.blocks[index].body.clear();
                self.blocks[index].term = Some(Term::Ret);
                continue;
            }
            if !u_all.contains(&index) {
                self.blocks[index]
                    .body
                    .retain(|identifier| !tid_insts.contains(identifier));
            }
        }
        for b in (0..old_n)
            .filter(|&index| reached[index] && !u_all.contains(&index))
            .chain(iter::once(body_entry))
        {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                self.blocks[b].term = Some(Term::Br(loop_latch));
            }
            if let Some(Term::CondBr(ref mut c, _, _)) = self.blocks[b].term
                && let V::Inst(instruction) = *c
                && tid_insts.contains(&instruction)
            {
                *c = flat;
            }
            let ids: Vec<u32> = self.blocks[b]
                .phis
                .iter()
                .chain(&self.blocks[b].body)
                .copied()
                .collect();
            for identifier in ids {
                map_operands(&mut self.insts[identifier as usize].op, |v| {
                    if let V::Inst(initial) = *v
                        && tid_insts.contains(&initial)
                    {
                        *v = flat;
                    }
                });
            }
        }
        debug_assert!(
            self.well_formed().is_ok(),
            "fold_mesh_wave32_dyn produced malformed SSA: {:?}",
            self.well_formed().err()
        );
        Some((preheader, loop_header, loop_latch))
    }

    fn fold_mesh_wave32_legacy(&mut self, passes: u32, i32t: Ty) -> bool {
        if !(2..=4).contains(&passes) || self.blocks.is_empty() {
            return false;
        }
        if self.globals.iter().any(|global| global.init.is_none()) {
            return false;
        }
        if !self.blocks[0].phis.is_empty() {
            return false;
        }
        let old_n = self.blocks.len();
        let reached = self.reached();
        for index in (0..old_n).filter(|&index| reached[index]) {
            if successors(self.blocks[index].term).contains(&0) {
                return false;
            }
        }

        let effects = self.effects();
        let mut counts_instruction: Option<u32> = None;
        let mut thread_id_instructions: HashSet<u32> = HashSet::default();
        let mut result_count = 0usize;

        for b in (0..old_n).filter(|&index| reached[index]) {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                result_count += 1;
            }
            for &item in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                match &self.insts[item as usize].op {
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => return false,
                    Op::Call(f, arguments) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        let short = name.strip_prefix("dx.op.").unwrap_or(name);
                        let code = arguments
                            .first()
                            .and_then(|&argument| self.int_value(argument));
                        if code == Some(80)
                            || short == "barrier"
                            || short == "discard"
                            || short.starts_with("bufferStore")
                            || short.starts_with("rawBufferStore")
                            || short.starts_with("textureStore")
                            || short.starts_with("atomic")
                        {
                            return false;
                        }
                        if short.starts_with("quad")
                            || (short.starts_with("wave") && code != Some(118))
                        {
                            return false;
                        }
                        if self.class(&effects, item) == opt::Effect::Writes {
                            let allowed_mesh_write = code == Some(168)
                                || code == Some(169)
                                || short.starts_with("storeVertexOutput")
                                || short.starts_with("storePrimitiveOutput");
                            if !allowed_mesh_write {
                                return false;
                            }
                        }
                        if code == Some(93) {
                            return false;
                        }
                        if code == Some(95) {
                            let comp = arguments
                                .get(1)
                                .and_then(|&argument| self.int_value(argument));
                            if comp != Some(0) {
                                return false;
                            }
                            thread_id_instructions.insert(item);
                        } else if code == Some(96) {
                            thread_id_instructions.insert(item);
                        } else if code == Some(168) {
                            if b != 0 || counts_instruction.is_some() || arguments.len() != 3 {
                                return false;
                            }
                            let v_const = arguments
                                .get(1)
                                .and_then(|&argument| self.int_value(argument))
                                .is_some();
                            let p_const = arguments
                                .get(2)
                                .and_then(|&argument| self.int_value(argument))
                                .is_some();
                            if !v_const || !p_const {
                                return false;
                            }
                            counts_instruction = Some(item);
                        }
                    }
                    _ => {}
                }
            }
        }

        let Some(counts_instruction) = counts_instruction else {
            return false;
        };
        if result_count == 0 || thread_id_instructions.is_empty() {
            return false;
        }

        // 1. Move original block 0's body/term out and allocate `old_entry`.
        let old_body = mem::take(&mut self.blocks[0].body);
        let old_term = self.blocks[0].term.take();
        let old_entry = self.new_block();

        // 2. Rewrite original phis referencing predecessor block 0 to `old_entry`
        //    before creating `loop_header`'s `iter` phi that references block 0.
        for index in (1..old_n).filter(|&index| reached[index]) {
            for &pid in &self.blocks[index].phis {
                if let Op::Phi(inc) = &mut self.insts[pid as usize].op {
                    for (_, origin) in inc.iter_mut() {
                        if *origin == 0 {
                            *origin = old_entry;
                        }
                    }
                }
            }
        }

        // 3. Populate block 0 (`outer_entry`): `setMeshOutputCounts`, single `lane` read,
        //    and hoisted loop-invariant pure setup instructions from original block 0.
        self.blocks[0].body.push(counts_instruction);
        let fty = self.func_ty(i32t, vec![i32t]);
        self.ptr(fty);
        let flat_fn = self.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            fty,
            Some(Attr::ReadNone),
            false,
        );
        let op96 = self.i32(96);
        let lane = self.call(0, flat_fn, vec![op96]);

        let mut hoisted: HashSet<u32> = HashSet::default();
        let mut old_entry_body: Vec<u32> = Vec::with_capacity(old_body.len());
        for inst_id in old_body {
            if inst_id == counts_instruction || thread_id_instructions.contains(&inst_id) {
                continue;
            }
            let is_wave_call = matches!(
                &self.insts[inst_id as usize].op,
                Op::Call(f, _) if self.funcs[*f as usize]
                    .name
                    .strip_prefix("dx.op.")
                    .unwrap_or(&self.funcs[*f as usize].name)
                    .starts_with("wave")
            );
            let mut deps_ok = !is_wave_call && self.class(&effects, inst_id) == opt::Effect::Pure;
            if deps_ok {
                for_each_operand(&self.insts[inst_id as usize].op, |v| {
                    if let V::Inst(dep) = v
                        && (thread_id_instructions.contains(&dep) || !hoisted.contains(&dep))
                    {
                        deps_ok = false;
                    }
                });
            }
            if deps_ok {
                self.blocks[0].body.push(inst_id);
                hoisted.insert(inst_id);
            } else {
                old_entry_body.push(inst_id);
            }
        }
        self.blocks[old_entry].body = old_entry_body;
        self.blocks[old_entry].term = old_term;

        // 4. Create outer single-warp loop:
        //    outer_entry(0) -> loop_header -> old_entry -> ... -> loop_latch -> exit_block.
        let loop_header = self.new_block();
        let loop_latch = self.new_block();
        let exit_block = self.new_block();

        self.terminate(0, Term::Br(loop_header));

        let items = self.phi(loop_header, i32t);
        let five = self.i32(5);
        let base = self.bin(loop_header, Bin::Shl, items, five);
        let flat = self.bin(loop_header, Bin::Add, lane, base);
        self.terminate(loop_header, Term::Br(old_entry));

        let single = self.i32(1);
        let next_items = self.bin(loop_latch, Bin::Add, items, single);
        let limit = self.i32(passes);
        let cont = self.cmp(loop_latch, pred::IULT, next_items, limit);
        self.terminate(loop_latch, Term::CondBr(cont, loop_header, exit_block));

        self.terminate(exit_block, Term::Ret);

        let zero = self.i32(0);
        self.set_phi(items, vec![(zero, 0), (next_items, loop_latch)]);

        // 5. Remove original tid calls from body blocks, rewrite all uses to `flat`,
        //    redirect all original `Term::Ret` to `Term::Br(loop_latch)`, and clean
        //    unreachable legacy blocks.
        for index in 1..old_n {
            if !reached[index] {
                self.blocks[index].phis.clear();
                self.blocks[index].body.clear();
                self.blocks[index].term = Some(Term::Ret);
                continue;
            }
            self.blocks[index]
                .body
                .retain(|identifier| !thread_id_instructions.contains(identifier));
        }
        for b in (1..old_n)
            .filter(|&index| reached[index])
            .chain(iter::once(old_entry))
        {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                self.blocks[b].term = Some(Term::Br(loop_latch));
            }
            if let Some(Term::CondBr(ref mut c, _, _)) = self.blocks[b].term
                && let V::Inst(instruction) = *c
                && thread_id_instructions.contains(&instruction)
            {
                *c = flat;
            }
            let ids: Vec<u32> = self.blocks[b]
                .phis
                .iter()
                .chain(&self.blocks[b].body)
                .copied()
                .collect();
            for identifier in ids {
                map_operands(&mut self.insts[identifier as usize].op, |v| {
                    if let V::Inst(initial) = *v
                        && thread_id_instructions.contains(&initial)
                    {
                        *v = flat;
                    }
                });
            }
        }
        debug_assert!(
            self.well_formed().is_ok(),
            "fold_mesh_wave32 produced malformed SSA"
        );
        true
    }

    #[cfg(test)]
    pub(crate) fn mesh_fold_summary(&self) -> (usize, usize, usize, usize, bool) {
        let reached = self.reached();
        let mut counts_b0 = 0;
        let mut counts_all = 0;
        let mut flat_calls = 0;
        let mut n_reached = 0;
        let mut wave_in_b0 = false;
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            n_reached += 1;
            for &item in &block.body {
                if let Op::Call(f, arguments) = &self.insts[item as usize].op {
                    let short = self.funcs[*f as usize]
                        .name
                        .strip_prefix("dx.op.")
                        .unwrap_or(&self.funcs[*f as usize].name);
                    if index == 0 && short.starts_with("wave") {
                        wave_in_b0 = true;
                    }
                    match arguments
                        .first()
                        .and_then(|&argument| self.int_value(argument))
                    {
                        Some(168) => {
                            counts_all += 1;
                            if index == 0 {
                                counts_b0 += 1;
                            }
                        }
                        Some(96) => flat_calls += 1,
                        _ => {}
                    }
                }
            }
        }
        (counts_b0, counts_all, flat_calls, n_reached, wave_in_b0)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Term};
    use crate::emit::bitcode::opt::FOLD;
    use crate::emit::container::SigElement;
    use crate::emit::shader::{Mesh, Shader};
    use crate::emit::with_w14_mesh_workgroup_fold;

    #[test]
    fn count_motion_keeps_wave_calls_and_refuses_bypass_or_reentry() {
        use super::pred;
        for category in 0..3 {
            let mut shader = Shader::new(false);
            let this_entry = shader.entry;
            let workload = shader.m.new_block();
            let late = shader.m.new_block();
            let exit = shader.m.new_block();
            let z = shader.m.i32(0);
            let i32_result = shader.m.i32(8);
            let operation_result = shader.op(
                this_entry,
                "waveReadLaneFirst.i32",
                Attr::NoUnwind,
                shader.t.i32,
                118,
                &[i32_result],
            );
            let result = shader.op(
                this_entry,
                "waveReadLaneFirst.i32",
                Attr::NoUnwind,
                shader.t.i32,
                118,
                &[z],
            );
            let condition = shader.m.cmp(this_entry, pred::EQ, result, z);
            shader
                .m
                .terminate(this_entry, Term::CondBr(condition, workload, late));
            shader
                .m
                .terminate(workload, Term::Br([late, exit, this_entry][category]));
            let local = shader.m.cmp(late, pred::EQ, result, z);
            let select_result = shader.m.select(late, local, operation_result, result);
            shader.op(
                late,
                "setMeshOutputCounts",
                Attr::NoUnwind,
                shader.t.void,
                168,
                &[select_result, result],
            );
            shader.m.terminate(late, Term::Br(exit));
            shader.m.terminate(exit, Term::Ret);
            assert_eq!(shader.m.early_mesh_counts(), category == 0);
            let tree = shader.m.dominator_tree();
            assert_eq!(
                shader.m.mesh_calls(&tree, "dx.op.setMeshOutputCounts")[0].0,
                if category == 0 { this_entry } else { late }
            );
            assert!(
                shader
                    .m
                    .mesh_calls(&tree, "dx.op.waveReadLaneFirst.i32")
                    .iter()
                    .all(|item| item.0 == this_entry)
            );
        }
    }

    #[test]
    fn primitive_merge_requires_same_slot_guard_and_common_exit() {
        use super::pred;
        for category in 0..4 {
            let mut shader = Shader::new(false);
            let this_entry = shader.entry;
            let z = shader.m.i32(0);
            let i32_result = shader.m.i32(8);
            let flat = shader.op(
                this_entry,
                "flattenedThreadIdInGroup.i32",
                Attr::ReadNone,
                shader.t.i32,
                96,
                &[],
            );
            shader.op(
                this_entry,
                "setMeshOutputCounts",
                Attr::NoUnwind,
                shader.t.void,
                168,
                &[i32_result, i32_result],
            );
            let inside = shader.m.cmp(this_entry, pred::IULT, flat, i32_result);
            let another = shader.m.cmp(this_entry, pred::EQ, flat, z);
            let mut origin = this_entry;
            let exit = shader.m.new_block();
            for index in 0..3 {
                let content = shader.m.new_block();
                let following = shader.m.new_block();
                let lock_guard = if category == 1 && index == 2 {
                    another
                } else {
                    inside
                };
                let slot = if category == 2 && index == 1 { z } else { flat };
                shader
                    .m
                    .terminate(origin, Term::CondBr(lock_guard, content, following));
                let v = if index == 2 { flat } else { z };
                shader.op(
                    content,
                    "emitIndices",
                    Attr::NoUnwind,
                    shader.t.void,
                    169,
                    &[slot, v, z, z],
                );
                shader.m.terminate(
                    content,
                    Term::Br(if category == 3 && index == 1 {
                        exit
                    } else {
                        following
                    }),
                );
                origin = following;
            }
            shader.m.terminate(origin, Term::Br(exit));
            shader.m.terminate(exit, Term::Ret);
            assert_eq!(shader.m.single_mesh_export(), category == 0);
            assert_eq!(
                shader
                    .m
                    .mesh_calls(&shader.m.dominator_tree(), "dx.op.emitIndices")
                    .len(),
                if category == 0 { 1 } else { 3 }
            );
            assert!(shader.m.well_formed().is_ok());
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Fault {
        Clean,
        Guard,
        Slot,
        BridgePhi,
        BridgeBody,
        Competitor,
        Escape,
        Wave,
        Barrier,
    }

    fn guarded_rows(table_rows: u32, fault: Fault) -> (Shader, usize) {
        use super::super::{Bin, Cast};
        use super::pred;
        let mut shader = Shader::new(false);
        let (e, void, i1, i32t, f32t) = (
            shader.entry,
            shader.t.void,
            shader.t.i1,
            shader.t.i32,
            shader.t.f32,
        );
        let flat = shader.op(
            e,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            i32t,
            96,
            &[],
        );
        let (z, k) = (shader.m.i32(0), shader.m.i32(8));
        let lock_guard = shader.m.cmp(e, pred::IULT, flat, k);
        let another = shader.m.cmp(e, pred::EQ, flat, z);
        let begin = shader.m.new_block();
        let exit = shader.m.new_block();
        let (mut head, mut first_bridge) = (begin, exit);
        for table_row in 0..table_rows {
            let arm = shader.m.new_block();
            let join = if table_row + 1 == table_rows {
                exit
            } else {
                shader.m.new_block()
            };
            let g = if fault == Fault::Guard && table_row == 1 {
                another
            } else {
                lock_guard
            };
            shader.m.terminate(head, Term::CondBr(g, arm, join));
            let x = shader.m.cast(arm, Cast::Bitcast, flat, f32t);
            let slot = if fault == Fault::Slot && table_row == 1 {
                z
            } else {
                flat
            };
            let (identifier, column) = (shader.m.i32(table_row), shader.m.i8(0));
            shader.op(
                arm,
                "storeVertexOutput.f32",
                Attr::NoUnwind,
                void,
                171,
                &[identifier, z, column, x, slot],
            );
            if fault == Fault::Wave && table_row == 1 {
                shader.op(
                    arm,
                    "waveActiveAllEqual.i32",
                    Attr::NoUnwind,
                    i1,
                    115,
                    &[flat],
                );
            }
            if fault == Fault::Barrier && table_row == 1 {
                let chosen_mode = shader.m.i32(9);
                shader.op(arm, "barrier", Attr::NoDuplicate, void, 80, &[chosen_mode]);
            }
            if fault == Fault::Escape && table_row + 1 == table_rows {
                let retained = shader.m.bin(arm, Bin::Add, flat, k);
                let phi = shader.m.phi(exit, i32t);
                shader.m.set_phi(phi, vec![(z, head), (retained, arm)]);
            }
            shader.m.terminate(arm, Term::Br(join));
            if table_row == 0 && table_row + 1 < table_rows {
                first_bridge = join;
                if fault == Fault::BridgePhi {
                    let phi = shader.m.phi(join, i32t);
                    shader.m.set_phi(phi, vec![(z, head), (k, arm)]);
                }
                if fault == Fault::BridgeBody {
                    shader.m.bin(join, Bin::Add, flat, k);
                }
            }
            head = join;
        }
        let into = if fault == Fault::Competitor {
            Term::CondBr(another, begin, first_bridge)
        } else {
            Term::Br(begin)
        };
        shader.m.terminate(e, into);
        shader.m.terminate(exit, Term::Ret);
        (shader, begin)
    }

    fn store_blocks(shader: &Shader) -> Vec<Vec<u32>> {
        let tree = shader.m.dominator_tree();
        tree.order
            .iter()
            .map(|&this_order| {
                shader.m.blocks[this_order]
                    .body
                    .iter()
                    .copied()
                    .filter(|&identifier| shader.m.output_slot(identifier).is_some())
                    .collect::<Vec<_>>()
            })
            .filter(|stores| !stores.is_empty())
            .collect()
    }

    #[test]
    fn a_run_of_guarded_rows_becomes_one_store_block() {
        let (mut s, begin) = guarded_rows(4, Fault::Clean);
        let earlier: Vec<u32> = store_blocks(&s).concat();
        assert_eq!(store_blocks(&s).len(), 4);
        assert!(s.m.merge_mesh_guards());
        assert_eq!(store_blocks(&s), vec![earlier]);
        let Some(Term::CondBr(_, arm, exit)) = s.m.blocks[begin].term else {
            panic!("no guard")
        };
        assert!(matches!(s.m.blocks[arm].term, Some(Term::Br(to)) if to == exit));
        assert!(matches!(s.m.blocks[exit].term, Some(Term::Ret)));
        assert!(s.m.verify().is_ok());
        s.m.optimise_cleanup(FOLD | crate::emit::bitcode::opt::DEAD);
        assert!(s.m.verify().is_ok());
        assert_eq!(store_blocks(&s).len(), 1);
    }

    #[test]
    fn a_merged_run_moves_the_exit_phi_onto_the_merged_edges() {
        use super::super::{Op, V};
        let (mut s, begin) = guarded_rows(3, Fault::Clean);
        let tree = s.m.dominator_tree();
        let exit = tree
            .order
            .iter()
            .copied()
            .find(|&b| matches!(s.m.blocks[b].term, Some(Term::Ret)))
            .expect("exit");
        let skip = tree.preds[exit]
            .iter()
            .copied()
            .find(|&b| matches!(s.m.blocks[b].term, Some(Term::CondBr(..))))
            .expect("skip");
        let latest = tree.preds[exit]
            .iter()
            .copied()
            .find(|&predicate| predicate != skip)
            .expect("last arm");
        let (claimed, skipped) = (s.m.i32(1), s.m.i32(2));
        let i32t = s.t.i32;
        let phi = s.m.phi(exit, i32t);
        s.m.set_phi(phi, vec![(claimed, latest), (skipped, skip)]);
        assert!(s.m.merge_mesh_guards());
        let Some(Term::CondBr(_, arm, _)) = s.m.blocks[begin].term else {
            panic!("no guard")
        };
        let V::Inst(instruction) = phi else {
            panic!("no phi")
        };
        let Op::Phi(incoming) = &s.m.insts[instruction as usize].op else {
            panic!("no phi")
        };
        assert_eq!(incoming, &vec![(claimed, arm), (skipped, begin)]);
        assert!(s.m.verify().is_ok());
    }

    fn refused(fault: Fault) {
        let (mut s, _) = guarded_rows(2, fault);
        let earlier = store_blocks(&s);
        assert!(!s.m.merge_mesh_guards());
        assert_eq!(store_blocks(&s), earlier);
    }

    #[test]
    fn guard_merge_refuses_a_different_guard() {
        refused(Fault::Guard);
    }

    #[test]
    fn guard_merge_refuses_a_different_slot() {
        refused(Fault::Slot);
    }

    #[test]
    fn guard_merge_refuses_a_phi_in_the_bridge() {
        refused(Fault::BridgePhi);
    }

    #[test]
    fn guard_merge_refuses_code_in_the_bridge() {
        refused(Fault::BridgeBody);
    }

    #[test]
    fn guard_merge_refuses_a_competing_predecessor() {
        refused(Fault::Competitor);
    }

    #[test]
    fn guard_merge_refuses_an_arm_value_used_outside_it() {
        refused(Fault::Escape);
    }

    #[test]
    fn guard_merge_refuses_a_wave_op_or_barrier_in_an_arm() {
        refused(Fault::Wave);
        refused(Fault::Barrier);
    }

    fn make_mesh(
        threads: u32,
        out_rows: u32,
        with_lds: bool,
        with_barrier: bool,
        with_quad: bool,
        with_uav_store: bool,
        dynamic_counts: bool,
    ) -> Shader {
        let mut shader = Shader::new(false);
        shader.threads = Some([threads, 1, 1]);
        shader.mesh = Some(Mesh {
            max_vertices: threads,
            max_primitives: threads,
            topology: 2,
        });
        for table_row in 0..out_rows {
            shader.outputs.push(SigElement {
                name: if table_row == 0 {
                    "SV_Position".into()
                } else {
                    "TEXCOORD".into()
                },
                index: if table_row == 0 { 0 } else { table_row - 1 },
                kind: if table_row == 0 { 3 } else { 0 },
                comp: 9,
                interp: 0,
                row: Some(table_row),
                col: 0,
                cols: 4,
                usage: 0xF,
                half: false,
            });
        }
        if with_lds {
            shader.lds_dwords = 16;
            let _ = shader.lds();
        }
        let this_entry = shader.entry;
        let void = shader.t.void;
        let i32t = shader.t.i32;
        let thread_id = shader.op(
            this_entry,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            i32t,
            96,
            &[],
        );
        let c_count = if dynamic_counts {
            thread_id
        } else {
            shader.m.i32(threads)
        };
        shader.op(
            this_entry,
            "setMeshOutputCounts",
            Attr::NoUnwind,
            void,
            168,
            &[c_count, c_count],
        );
        if with_barrier {
            let m9 = shader.m.i32(9);
            shader.op(this_entry, "barrier", Attr::NoDuplicate, void, 80, &[m9]);
        }
        if with_quad {
            let lane0 = shader.m.i32(0);
            let _ = shader.op(
                this_entry,
                "quadReadLaneAt.i32",
                Attr::NoUnwind,
                i32t,
                122,
                &[thread_id, lane0],
            );
        }
        if with_uav_store {
            let uav = shader.root_uav_handle(0);
            let zero = shader.m.i32(0);
            let undef = shader.m.undef(i32t);
            let bit_mask = shader.m.i8(1);
            let alignment = shader.m.i32(4);
            shader.op(
                this_entry,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                void,
                140,
                &[
                    uav, zero, undef, thread_id, undef, undef, undef, bit_mask, alignment,
                ],
            );
        }
        let z = shader.m.i32(0);
        shader.op(
            this_entry,
            "emitIndices",
            Attr::NoUnwind,
            void,
            169,
            &[thread_id, z, z, z],
        );
        shader.m.terminate(this_entry, Term::Ret);
        shader
    }

    #[test]
    fn w14_mesh_fold_gating_conflicts_and_safety_preconditions() {
        use crate::emit::lower::TEST_HOST_WAVE32;
        struct ResetWave(Option<bool>);
        impl Drop for ResetWave {
            fn drop(&mut self) {
                TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _guard = ResetWave(TEST_HOST_WAVE32.replace(Some(true)));

        // Default OFF leaves threads untouched.
        let mut s_off = make_mesh(128, 1, false, false, false, false, false);
        assert!(!with_w14_mesh_workgroup_fold(false, || s_off.try_fold_mesh_wave32(FOLD)));
        assert_eq!(s_off.threads, Some([128, 1, 1]));

        // OPT=0 leaves threads untouched even when toggle is ON.
        let mut s_opt0 = make_mesh(128, 1, false, false, false, false, false);
        assert!(!with_w14_mesh_workgroup_fold(true, || s_opt0.try_fold_mesh_wave32(0)));
        assert_eq!(s_opt0.threads, Some([128, 1, 1]));

        // Wave64 host leaves threads untouched.
        TEST_HOST_WAVE32.set(Some(false));
        let mut s_w64 = make_mesh(128, 1, false, false, false, false, false);
        assert!(!with_w14_mesh_workgroup_fold(true, || s_w64.try_fold_mesh_wave32(FOLD)));
        assert_eq!(s_w64.threads, Some([128, 1, 1]));
        TEST_HOST_WAVE32.set(Some(true));

        // Non-wave32/conflict guards verified below.

        // Valid 64 / 96 / 128 thread mesh shaders fold cleanly to [32, 1, 1] with well-formed SSA.
        for threads in [64, 96, 128] {
            let mut mesh = make_mesh(threads, 4, false, false, false, false, false);
            assert!(
                with_w14_mesh_workgroup_fold(true, || mesh.try_fold_mesh_wave32(FOLD)),
                "threads={threads}"
            );
            assert_eq!(mesh.threads, Some([32, 1, 1]));
            assert!(mesh.m.well_formed().is_ok());
            let (cb0, call, flat, reached, wave_b0) = mesh.m.mesh_fold_summary();
            assert_eq!((cb0, call, flat, wave_b0), (1, 1, 1, false));
            assert!(reached >= 4);
            assert!(!mesh.finish().is_empty());
        }

        // waveReadLaneFirst (118) is allowed and never hoisted into block 0.
        let mut s_wrlf = make_mesh(128, 1, false, false, false, false, false);
        {
            let this_entry = s_wrlf.entry;
            let i32t = s_wrlf.t.i32;
            let i32_result = s_wrlf.m.i32(7);
            let _ = s_wrlf.op(
                this_entry,
                "waveReadLaneFirst.i32",
                Attr::NoUnwind,
                i32t,
                118,
                &[i32_result],
            );
        }
        assert!(crate::emit::with_w14_mesh_workgroup_fold_v2(false, || {
            with_w14_mesh_workgroup_fold(true, || s_wrlf.try_fold_mesh_wave32(FOLD))
        }));
        assert!(s_wrlf.m.well_formed().is_ok());
        assert!(
            !s_wrlf.m.mesh_fold_summary().4,
            "waveReadLaneFirst must not be hoisted to block 0"
        );

        // Unsafe mesh shaders MUST be rejected.
        let mut bad_rayquery = make_mesh(128, 1, false, false, false, false, false);
        {
            let this_entry = bad_rayquery.entry;
            let i32t = bad_rayquery.t.i32;
            let zero = bad_rayquery.m.i32(0);
            let _ = bad_rayquery.op(
                this_entry,
                "allocateRayQuery",
                Attr::NoUnwind,
                i32t,
                178,
                &[zero],
            );
        }
        let mut bad_wave_sum = make_mesh(128, 1, false, false, false, false, false);
        {
            let this_entry = bad_wave_sum.entry;
            let i32t = bad_wave_sum.t.i32;
            let zero = bad_wave_sum.m.i32(0);
            let _ = bad_wave_sum.op(
                this_entry,
                "waveActiveOp.i32",
                Attr::NoUnwind,
                i32t,
                119,
                &[zero, zero, zero],
            );
        }
        let mut bad_wave64 = make_mesh(128, 1, false, false, false, false, false);
        bad_wave64.wave_size = Some(64);

        for (label, mut bad) in [
            ("lds", make_mesh(128, 1, true, false, false, false, false)),
            (
                "barrier",
                make_mesh(128, 1, false, true, false, false, false),
            ),
            ("quad", make_mesh(128, 1, false, false, true, false, false)),
            (
                "uav_store",
                make_mesh(128, 1, false, false, false, true, false),
            ),
            (
                "dynamic_counts",
                make_mesh(128, 1, false, false, false, false, true),
            ),
            ("allocateRayQuery", bad_rayquery),
            ("waveActiveOp", bad_wave_sum),
            ("wave_size_64", bad_wave64),
        ] {
            assert!(
                !with_w14_mesh_workgroup_fold(true, || bad.try_fold_mesh_wave32(FOLD)),
                "{label} must never fold"
            );
            assert_eq!(bad.threads, Some([128, 1, 1]), "{label}");
        }
    }

    #[test]
    fn e3_mesh_fold_dyn_uniform_prologue_and_zero_cull() {
        use crate::emit::bitcode::pred;
        use crate::emit::lower::TEST_HOST_WAVE32;
        use crate::emit::with_e3_mesh_fold_dyn;
        struct ResetWave(Option<bool>);
        impl Drop for ResetWave {
            fn drop(&mut self) {
                TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _guard = ResetWave(TEST_HOST_WAVE32.replace(Some(true)));

        // Build a 128-thread mesh shader with a diamond uniform prologue (0 -> b1|b2 -> cut),
        // followed by a tid-dependent branch (cut -> work|skip -> counts_blk), and dynamic
        // setMeshOutputCounts(v, p) in counts_blk (matching VELO_MESH_EXACT=Live!).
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
        let i32t = shader.t.i32;
        let void = shader.t.void;
        let b0 = shader.entry;
        let thread_id = shader.op(
            b0,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            i32t,
            96,
            &[],
        );
        let z = shader.m.i32(0);
        let gid = shader.op(b0, "groupId.i32", Attr::ReadNone, i32t, 94, &[z]);
        let u_condition = shader.m.cmp(b0, pred::EQ, gid, z);
        let block = shader.m.new_block();
        let b2 = shader.m.new_block();
        let cut = shader.m.new_block();
        let workload = shader.m.new_block();
        let counts_block = shader.m.new_block();
        shader.m.terminate(b0, Term::CondBr(u_condition, block, b2));
        let c32 = shader.m.i32(32);
        let v1 = shader.m.bin(block, super::super::Bin::Add, gid, c32);
        shader.m.terminate(block, Term::Br(cut));
        let c64 = shader.m.i32(64);
        let v2 = shader.m.bin(b2, super::super::Bin::Add, gid, c64);
        shader.m.terminate(b2, Term::Br(cut));
        let raw_v = shader.m.phi(cut, i32t);
        shader.m.set_phi(raw_v, vec![(v1, block), (v2, b2)]);
        let in_v = shader.m.cmp(cut, pred::IULT, thread_id, raw_v);
        shader
            .m
            .terminate(cut, Term::CondBr(in_v, workload, counts_block));
        let c1 = shader.m.i32(1);
        let t_x = shader
            .m
            .bin(workload, super::super::Bin::Add, thread_id, c1);
        shader.m.terminate(workload, Term::Br(counts_block));
        let _phi_w = {
            let phi_result = shader.m.phi(counts_block, i32t);
            shader
                .m
                .set_phi(phi_result, vec![(z, cut), (t_x, workload)]);
            phi_result
        };
        // Dynamic clamped counts in counts_blk (outside U): pure ops on raw_v!
        let c128 = shader.m.i32(128);
        let v_lt = shader.m.cmp(counts_block, pred::IULT, raw_v, c128);
        let v_clamped = shader.m.select(counts_block, v_lt, raw_v, c128);
        shader.op(
            counts_block,
            "setMeshOutputCounts",
            Attr::NoUnwind,
            void,
            168,
            &[v_clamped, v_clamped],
        );
        shader.op(
            counts_block,
            "emitIndices",
            Attr::NoUnwind,
            void,
            169,
            &[thread_id, z, z, z],
        );
        shader.m.terminate(counts_block, Term::Ret);

        // Legacy mode (e3_mesh_fold_dyn=false) refuses dynamic counts outside block 0.
        assert!(!with_e3_mesh_fold_dyn(false, || {
            with_w14_mesh_workgroup_fold(true, || shader.try_fold_mesh_wave32(FOLD))
        }));
        assert_eq!(shader.threads, Some([128, 1, 1]));

        // E3 dynamic mode folds cleanly to [32, 1, 1] with well-formed SSA and dynamic trips!
        assert!(with_e3_mesh_fold_dyn(
            true,
            || with_w14_mesh_workgroup_fold(true, || shader.try_fold_mesh_wave32(FOLD))
        ));
        assert_eq!(shader.threads, Some([32, 1, 1]));
        assert!(
            shader.m.well_formed().is_ok(),
            "{:?}",
            shader.m.well_formed().err()
        );

        // Lane-dependent setMeshOutputCounts(tid, tid) must STILL be rejected in E3 mode!
        let mut bad_thread_id = make_mesh(128, 1, false, false, false, false, true);
        assert!(!with_e3_mesh_fold_dyn(true, || {
            with_w14_mesh_workgroup_fold(true, || bad_thread_id.try_fold_mesh_wave32(FOLD))
        }));
        assert_eq!(bad_thread_id.threads, Some([128, 1, 1]));
    }
}
