//! Conservative uniformity proofs for values and loop recurrences.

use super::map_operands;
use super::opt;
use crate::det::HashSet;
use crate::emit;

use super::opt::Tree;
use super::{Const, Module, Op, Term, V};

/// Whether `v` is provably uniform across every active lane of the group.
pub(super) fn uniform(module: &Module, v: V, memo: &mut [Option<bool>], depth: u32) -> bool {
    match v {
        V::Const(i) => match &module.consts[i as usize].1 {
            Const::Undef => false,
            Const::Aggregate(fields) => fields
                .iter()
                .all(|&field| uniform(module, V::Const(field), memo, depth)),
            _ => true,
        },
        V::Inst(instruction) if depth != 0 => {
            let i = instruction as usize;
            if let Some(value) = memo[i] {
                return value;
            }
            let mut same = |v| uniform(module, v, memo, depth - 1);
            let value = match &module.insts[i].op {
                Op::Bin(_, left, right, _) | Op::Cmp(_, left, right) => same(*left) && same(*right),
                Op::Cast(_, v) | Op::Extract(v, _) => same(*v),
                Op::Select(c, left, right) => same(*c) && same(*left) && same(*right),
                Op::Call(f, arguments) => {
                    let name = module.funcs[*f as usize].name.as_str();
                    let pure_unary = name.starts_with("dx.op.unary.")
                        && !arguments
                            .first()
                            .and_then(|&argument| module.int_k(argument))
                            .is_some_and(|(_, code)| matches!(code, 83..=86));
                    // Note: wave ops are uniform only within the same dynamic loop iteration
                    // (see `uniform_at` below); context-free `uniform()` only admits shader-global
                    // read-only slot-table loads (`SLOT_TABLES`/`SLOT_SHIFTS`/`SLOT_STRIDES`).
                    let slot_table_load = emit::e3_uniform_viewid_enabled()
                        && name.starts_with("dx.op.rawBufferLoad.")
                        && arguments.len() >= 3
                        && module.is_uniform_slot_table_handle(arguments[1])
                        && same(arguments[1])
                        && same(arguments[2]);
                    if slot_table_load {
                        true
                    } else {
                        (matches!(
                            name,
                            "dx.op.groupId.i32"
                                | "dx.op.createHandleFromBinding"
                                | "dx.op.createHandle"
                                | "dx.op.createHandleFromHeap"
                                | "dx.op.annotateHandle"
                                | "dx.op.binaryWithTwoOuts.i32"
                        ) || name.starts_with("dx.op.cbufferLoadLegacy.")
                            || name.starts_with("dx.op.getDimensions.")
                            || name.starts_with("dx.op.binary.")
                            || pure_unary
                            || name.starts_with("dx.op.tertiary."))
                            && arguments.iter().copied().all(same)
                    }
                }
                _ => false,
            };
            memo[i] = Some(value);
            value
        }
        _ => false,
    }
}

/// Natural loop with a single outside entry (`entry -> header`) and reducible body.
pub(super) struct Loop {
    pub(super) header: usize,
    pub(super) entry: usize,
    pub(super) body: HashSet<usize>,
}

/// Dominance, loop nesting, and SSA definition placement for a [`Module`].
pub(super) struct Control {
    pub(super) tree: Tree,
    pub(super) owner: Vec<usize>,
    pub(super) loops: Vec<Loop>,
    spans: Vec<(usize, usize)>,
    #[allow(dead_code)]
    containing: Vec<Vec<usize>>,
    #[allow(dead_code)]
    reducible: bool,
}

impl Control {
    /// Analyzes dominance intervals and natural loops of `m`.
    pub(super) fn new(module: &Module) -> Self {
        let tree = module.dominator_tree();
        let mut spans = vec![(0, 0); module.blocks.len()];
        let mut sequence = 0;
        let mut workload = vec![(0, false)];
        while let Some((b, exit)) = workload.pop() {
            if exit {
                spans[b].1 = sequence;
            } else {
                spans[b].0 = sequence;
                sequence += 1;
                workload.push((b, true));
                workload.extend(tree.children[b].iter().rev().map(|&child| (child, false)));
            }
        }
        let mut holder = vec![usize::MAX; module.insts.len()];
        for &item in &tree.order {
            for &this_item in module.blocks[item]
                .body
                .iter()
                .chain(&module.blocks[item].phis)
            {
                holder[this_item as usize] = item;
            }
        }
        let mut rank = vec![0; module.blocks.len()];
        for (index, &b) in tree.order.iter().enumerate() {
            rank[b] = index;
        }
        let mut control = Self {
            tree,
            owner: holder,
            loops: Vec::new(),
            spans,
            containing: vec![Vec::new(); module.blocks.len()],
            reducible: true,
        };
        for &header in &control.tree.order {
            let (mut waiting, entries): (Vec<_>, Vec<_>) = control.tree.preds[header]
                .iter()
                .copied()
                .partition(|&predicate| control.dominates(header, predicate));
            control.reducible &= entries
                .iter()
                .all(|&this_entry| rank[this_entry] < rank[header]);
            if waiting.is_empty() {
                continue;
            }
            let mut content = HashSet::from_iter([header]);
            while let Some(b) = waiting.pop() {
                if content.insert(b) {
                    waiting.extend(control.tree.preds[b].iter().copied());
                }
            }
            for &item in &content {
                control.containing[item].push(header);
            }
            if let [record] = entries[..]
                && content
                    .iter()
                    .all(|&this_body| control.dominates(header, this_body))
            {
                control.loops.push(Loop {
                    header,
                    entry: record,
                    body: content,
                });
            }
        }
        control
    }

    pub(super) fn dominates(&self, number: usize, this_number: usize) -> bool {
        self.spans[number].0 <= self.spans[this_number].0
            && self.spans[this_number].0 < self.spans[number].1
    }

    pub(super) fn available(&self, v: V, block: usize) -> bool {
        match v {
            V::Inst(instruction) => {
                let holder = self.owner[instruction as usize];
                holder != usize::MAX && self.dominates(holder, block)
            }
            _ => true,
        }
    }

    // A wave value defined in a loop may come from a different iteration in
    // each lane after the exit reconverges. Within that loop, a dominated
    // use can only see the defining dynamic iteration.
    #[allow(dead_code)]
    pub(super) fn same_iteration(&self, origin: usize, destination: usize) -> bool {
        origin == destination
            || (self.reducible
                && self.dominates(origin, destination)
                && self.containing[origin]
                    .iter()
                    .all(|header| self.containing[destination].contains(header)))
    }

    pub(super) fn uniform_phis(&self, module: &Module) -> Vec<Option<bool>> {
        let mut proven = vec![None; module.insts.len()];
        for lp in &self.loops {
            let mut phis = module.blocks[lp.header].phis.clone();
            while !phis.is_empty() {
                let mut assumed = proven.clone();
                for &item in &phis {
                    assumed[item as usize] = Some(true);
                }
                let mut same = |v| uniform(module, v, &mut assumed, 48);
                let total = phis.len();
                phis.retain(|&this_phis| {
                    let Op::Phi(incoming) = &module.insts[this_phis as usize].op else {
                        unreachable!()
                    };
                    incoming.iter().all(|&(item, _)| same(item))
                });
                if phis.len() != total {
                    continue;
                }
                // A varying exit or backedge can desynchronize otherwise
                // identical recurrences.
                let mut content: Vec<usize> = lp.body.iter().copied().collect();
                content.sort_unstable();
                if content
                    .into_iter()
                    .all(|this_body| match module.blocks[this_body].term {
                        Some(Term::CondBr(c, t, f)) if t != f => same(c),
                        _ => true,
                    })
                {
                    for item in phis {
                        proven[item as usize] = Some(true);
                    }
                }
                break;
            }
        }
        proven
    }
}

impl Module {
    pub(super) fn is_uniform_slot_table_handle(&self, h: V) -> bool {
        use crate::emit::shader::{ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES};
        let V::Inst(instruction) = h else {
            return false;
        };
        let Op::Call(fa, a_arguments) = &self.insts[instruction as usize].op else {
            return false;
        };
        if self.funcs[*fa as usize].name != "dx.op.annotateHandle" {
            return false;
        }
        let Some(&V::Inst(this_instruction)) = a_arguments.get(1) else {
            return false;
        };
        let Op::Call(fb, b_arguments) = &self.insts[this_instruction as usize].op else {
            return false;
        };
        if self.funcs[*fb as usize].name != "dx.op.createHandleFromBinding" {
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
        field(0).is_some_and(|value| tables.contains(&value))
            && field(2) == Some(u64::from(ROOT_CBV_SPACE))
            && field(3) == Some(0)
    }

    /// Epoch-3 Lever #10: `ReadLaneElimination` — replaces `dx.op.waveReadLaneFirst(u)`
    /// directly with `u` whenever `u` is provably wave-uniform at the use block (including
    /// requiring `Control::same_iteration` for every wave-derived definition in `u`'s slice).
    pub(super) fn pass_read_lane_elim(&mut self) -> bool {
        if !emit::e3_uniform_viewid_enabled() || self.blocks.is_empty() {
            return false;
        }
        fn uniform_at(
            module: &Module,
            control: &Control,
            use_block: usize,
            v: V,
            base_memo: &mut [Option<bool>],
            depth: u32,
        ) -> bool {
            if uniform(module, v, base_memo, depth) {
                return true;
            }
            let V::Inst(instruction) = v else {
                return false;
            };
            if depth == 0 {
                return false;
            }
            let index = instruction as usize;
            let holder = control.owner[index];
            if holder == usize::MAX {
                return false;
            }
            match &module.insts[index].op {
                Op::Bin(_, left, right, _) | Op::Cmp(_, left, right) => {
                    uniform_at(module, control, use_block, *left, base_memo, depth - 1)
                        && uniform_at(module, control, use_block, *right, base_memo, depth - 1)
                }
                Op::Cast(_, x) | Op::Extract(x, _) => {
                    uniform_at(module, control, use_block, *x, base_memo, depth - 1)
                }
                Op::Select(c, left, right) => {
                    uniform_at(module, control, use_block, *c, base_memo, depth - 1)
                        && uniform_at(module, control, use_block, *left, base_memo, depth - 1)
                        && uniform_at(module, control, use_block, *right, base_memo, depth - 1)
                }
                Op::Call(f, arguments) => {
                    let name = module.funcs[*f as usize].name.as_str();
                    let wave_unif = name.starts_with("dx.op.waveReadLaneFirst.")
                        || name.starts_with("dx.op.waveActiveOp.")
                        || name.starts_with("dx.op.waveActiveBit.")
                        || name.starts_with("dx.op.waveActiveAllEqual.")
                        || matches!(
                            name,
                            "dx.op.waveActiveBallot" | "dx.op.waveAnyTrue" | "dx.op.waveAllTrue"
                        );
                    if wave_unif {
                        // P1 fix: a wave-derived value is only guaranteed uniform across lanes
                        // at `use_blk` if all lanes observe the same dynamic loop iteration.
                        return control.same_iteration(holder, use_block);
                    }
                    let pure_unary = name.starts_with("dx.op.unary.")
                        && !arguments
                            .first()
                            .and_then(|&argument| module.int_k(argument))
                            .is_some_and(|(_, code)| matches!(code, 83..=86));
                    let same_fn = pure_unary
                        || name.starts_with("dx.op.binary.")
                        || name.starts_with("dx.op.tertiary.")
                        || name.starts_with("dx.op.cbufferLoadLegacy.")
                        || (name.starts_with("dx.op.rawBufferLoad.")
                            && arguments.len() >= 3
                            && module.is_uniform_slot_table_handle(arguments[1]));
                    same_fn
                        && arguments.iter().all(|&argument| {
                            uniform_at(module, control, use_block, argument, base_memo, depth - 1)
                        })
                }
                _ => false,
            }
        }
        let instruction_count = self.insts.len();
        let control = Control::new(self);
        let reached = self.reached();
        #[cfg(test)]
        {
            use super::uniform_analysis::{Level, Scope, oracle};
            if oracle::armed() {
                let mut memo = vec![None; instruction_count];
                let mut values = vec![false; instruction_count];
                let mut sites = Vec::new();
                for (index, block) in self.blocks.iter().enumerate() {
                    if !reached[index] {
                        continue;
                    }
                    for &item in block.phis.iter().chain(&block.body) {
                        values[item as usize] =
                            uniform_at(self, &control, index, V::Inst(item), &mut memo, 16);
                    }
                    for &item in &block.body {
                        if let Op::Call(f, arguments) = &self.insts[item as usize].op
                            && self.funcs[*f as usize]
                                .name
                                .starts_with("dx.op.waveReadLaneFirst.")
                            && arguments.len() == 2
                            && self.int_k(arguments[0]) == Some((32, 118))
                        {
                            sites.push((
                                arguments[1],
                                index,
                                uniform_at(self, &control, index, arguments[1], &mut memo, 16),
                            ));
                        }
                    }
                }
                oracle::values(
                    self,
                    Scope::plain(),
                    &[("uniform_at.values", Level::Wave, values.as_slice())],
                );
                oracle::sites(
                    self,
                    Scope::plain(),
                    "uniform_at.rlf_sites",
                    Level::Wave,
                    &sites,
                );
            }
        }
        let mut base_memo = vec![None; instruction_count];
        let mut replacement: Vec<Option<V>> = vec![None; instruction_count];
        let mut any = false;
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &item in &block.body {
                if let Op::Call(f, arguments) = &self.insts[item as usize].op
                    && self.funcs[*f as usize]
                        .name
                        .starts_with("dx.op.waveReadLaneFirst.")
                    && arguments.len() == 2
                    && self.int_k(arguments[0]) == Some((32, 118))
                {
                    let source = arguments[1];
                    if uniform_at(self, &control, index, source, &mut base_memo, 16) {
                        replacement[item as usize] = Some(source);
                        any = true;
                    }
                }
            }
        }
        if !any {
            return false;
        }
        for index in 0..self.blocks.len() {
            for &item in &self.blocks[index].phis {
                map_operands(&mut self.insts[item as usize].op, |v| {
                    *v = opt::resolve(&replacement, *v)
                });
            }
            for &item in &self.blocks[index].body {
                map_operands(&mut self.insts[item as usize].op, |v| {
                    *v = opt::resolve(&replacement, *v)
                });
            }
            if let Some(Term::CondBr(c, t, f)) = self.blocks[index].term {
                self.blocks[index].term = Some(Term::CondBr(opt::resolve(&replacement, c), t, f));
            }
            self.blocks[index]
                .body
                .retain(|&this_body| replacement[this_body as usize].is_none());
        }
        true
    }
}
