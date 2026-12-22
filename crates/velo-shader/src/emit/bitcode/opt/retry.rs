//! Reroll a guarded retry of a read-only search. The two loops may use
//! different seeds and base offsets. Keep both address calculations on
//! their original paths. Only the loop body is shared.
use super::*;
use std::mem;

fn retry_alu(module: &Module, operation: &Op) -> bool {
    match operation {
        Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
        Op::Call(f, arguments) => module
            .func_name(*f)
            .strip_prefix("dx.op.")
            .is_some_and(|name| module.is_speculatable_pure_call(name, arguments)),
        _ => false,
    }
}

struct Search {
    pre: usize,
    header: usize,
    exit: usize,
    blocks: Vec<usize>,
}

fn incoming(module: &Module, identifier: u32, origin: usize) -> Option<V> {
    let Op::Phi(arguments) = &module.insts[identifier as usize].op else {
        return None;
    };
    arguments
        .iter()
        .find(|argument| argument.1 == origin)
        .map(|argument| argument.0)
}

fn jump(module: &Module, number: usize) -> Option<usize> {
    let Term::Br(destination) = module.term(number)? else {
        return None;
    };
    Some(destination)
}

fn empty(module: &Module, number: usize) -> bool {
    module.blocks[number].phis.is_empty() && module.blocks[number].body.is_empty()
}

impl Search {
    // One preheader, critical edges already split, single result join.
    fn find(module: &Module, tree: &Tree, natural_loop: &NaturalLoop) -> Option<Self> {
        let this_header = natural_loop.header;
        let mut outside = tree.preds[this_header]
            .iter()
            .copied()
            .filter(|&predicate| !natural_loop.in_loop[predicate]);
        let pre = outside.next()?;
        if outside.next().is_some() || jump(module, pre)? != this_header {
            return None;
        }
        let mut blocks = Vec::new();
        let mut tails = Vec::new();
        for &item in &tree.order {
            if !natural_loop.in_loop[item] {
                continue;
            }
            blocks.push(item);
            for &this_item in successors(module.term(item)).iter() {
                if !natural_loop.in_loop[this_item] {
                    if tree.preds[this_item] != [item] || !empty(module, this_item) {
                        return None;
                    }
                    tails.push(this_item);
                }
            }
        }
        let exit = jump(module, *tails.first()?)?;
        if tree.preds[exit].len() != tails.len()
            || !module.blocks[exit].body.is_empty()
            || tails.iter().any(|&tail| jump(module, tail) != Some(exit))
        {
            return None;
        }
        blocks.extend(tails);
        blocks.push(exit);
        Some(Self {
            pre,
            header: this_header,
            exit,
            blocks,
        })
    }

    // Compare corresponding blocks after renaming B's SSA values into A.
    // The order of independent ALU instructions can differ. There is at most
    // one read, and it must be a raw SRV read in the same block on both arms.
    fn equivalent(
        &self,
        module: &Module,
        another: &Self,
        a_base: V,
        b_base: V,
    ) -> Option<HashMap<V, V>> {
        let first = self;
        let this_other = another;
        if first.blocks.len() != this_other.blocks.len()
            || first
                .blocks
                .iter()
                .any(|block| this_other.blocks.contains(block))
        {
            return None;
        }
        let blocks: HashMap<_, _> = this_other
            .blocks
            .iter()
            .copied()
            .zip(first.blocks.iter().copied())
            .collect();
        let mut values = HashMap::default();
        values.insert(b_base, a_base);
        let mut loads = 0;
        for (&block, &y) in first.blocks.iter().zip(&this_other.blocks) {
            let (l, r) = (&module.blocks[block], &module.blocks[y]);
            if (l.phis.len() != r.phis.len() && block != first.exit)
                || l.phis.len() < r.phis.len()
                || l.body.len() != r.body.len()
            {
                return None;
            }
            for (&i, &j) in l.phis.iter().zip(&r.phis) {
                if module.insts[i as usize].ty != module.insts[j as usize].ty {
                    return None;
                }
                values.insert(V::Inst(j), V::Inst(i));
            }
            let mut unused = l.body.clone();
            for &item in &r.body {
                let instruction = &module.insts[item as usize];
                let mut operation = instruction.op.clone();
                match &operation {
                    _ if retry_alu(module, &operation) => {}
                    Op::Call(f, _)
                        if module.func_name(*f).starts_with("dx.op.rawBufferLoad.")
                            && module.raw_srv_load(item).is_some() =>
                    {
                        loads += 1;
                        if loads > 1 {
                            return None;
                        }
                    }
                    _ => return None,
                }
                map_operands(&mut operation, |v| values.get(&v).copied().unwrap_or(v));
                let pos = unused.iter().position(|&this_unused| {
                    let target = &module.insts[this_unused as usize];
                    target.ty == instruction.ty && target.op == operation
                })?;
                values.insert(V::Inst(item), V::Inst(unused.swap_remove(pos)));
            }
            if matches!(r.term,Some(Term::CondBr(v,_,_)) if v==b_base) {
                return None;
            }
            if block != first.exit {
                match (l.term?, r.term?) {
                    (Term::Br(u), Term::Br(v)) if u == *blocks.get(&v)? => {}
                    (Term::CondBr(c, u, v), Term::CondBr(d, s, t))
                        if c == values.get(&d).copied().unwrap_or(d)
                            && u == *blocks.get(&s)?
                            && v == *blocks.get(&t)? => {}
                    _ => return None,
                }
            }
        }
        // Back edges can refer to values defined after the phi.
        for (&block, &y) in first.blocks.iter().zip(&this_other.blocks) {
            for (&i, &j) in module.blocks[block].phis.iter().zip(&module.blocks[y].phis) {
                let Op::Phi(arguments) = &module.insts[j as usize].op else {
                    return None;
                };
                for &(item, origin) in arguments {
                    if y == this_other.header && origin == this_other.pre {
                        continue;
                    }
                    if item == b_base
                        || incoming(module, i, *blocks.get(&origin)?)?
                            != values.get(&item).copied().unwrap_or(item)
                    {
                        return None;
                    }
                }
            }
        }
        Some(values)
    }
}

// A skipped first search must also skip its retry, and both skip edges
// must forward the same results. On failure the second search receives
// exactly its original seeds, including any explicitly reset accumulators.
struct Retry {
    join: usize,
    done: usize,
    out: usize,
    cmp: [V; 2],
    bases: [V; 2],
    seeds: Vec<(u32, V, V)>,
}

impl Module {
    fn retry_plan(&self, tree: &Tree, a: &Search, search: &Search) -> Option<Retry> {
        let m = self;
        let j = jump(m, a.exit)?;
        let output = jump(m, search.exit)?;
        let Term::CondBr(c, check, finished) = m.term(j)? else {
            return None;
        };
        let Term::CondBr(skip, bypass, q) = m.term(check)? else {
            return None;
        };
        let [first] = tree.preds[a.pre][..] else {
            return None;
        };
        let Term::CondBr(skip_a, initial, p) = m.term(first)? else {
            return None;
        };
        if p != a.pre
            || q != search.pre
            || skip_a != skip
            || tree.preds[q] != [check]
            || tree.preds[check] != [j]
            || !empty(m, check)
            || !empty(m, initial)
            || jump(m, initial)? != j
            || !empty(m, finished)
            || !empty(m, bypass)
            || jump(m, finished)? != output
            || jump(m, bypass)? != output
            || tree.preds[initial] != [first]
            || tree.preds[bypass] != [check]
            || tree.preds[finished] != [j]
            || tree.preds[j].len() != 2
            || !m.blocks[q].phis.is_empty()
        {
            return None;
        }
        let V::Inst(test) = c else { return None };
        if m.blocks[j].body != [test] {
            return None;
        }
        let Op::Cmp(pred::OEQ, x, y) = *m.op_of(c)? else {
            return None;
        };
        let base = |number: usize| Some(V::Inst(*m.blocks[number].body.last()?));
        let bases = [base(p)?, base(q)?];
        if m.int_bits(m.type_of(bases[0])) != Some(32) || m.type_of(bases[1]) != m.type_of(bases[0])
        {
            return None;
        }
        // Keep this a closed region. The only observable live-outs must
        // be the result phis, with matching values on both skip edges.
        let mut region: HashSet<_> = a.blocks.iter().chain(&search.blocks).copied().collect();
        for item in [p, q, j, check, initial, finished, bypass] {
            if !region.insert(item) {
                return None;
            }
        }
        if region.contains(&first) || region.contains(&output) {
            return None;
        }
        let local: HashSet<V> = region
            .iter()
            .flat_map(|&this_region| {
                let block = &m.blocks[this_region];
                block.phis.iter().chain(&block.body).copied().map(V::Inst)
            })
            .collect();
        for &item in &tree.order {
            if region.contains(&item) {
                continue;
            }
            let blk = &m.blocks[item];
            if matches!(blk.term,Some(Term::CondBr(v,_,_)) if local.contains(&v)) {
                return None;
            }
            for &identifier in blk.phis.iter().chain(&blk.body) {
                let operation = &m.insts[identifier as usize].op;
                if item == output
                    && let Op::Phi(arguments) = operation
                {
                    if arguments.iter().any(|&(this_item, origin)| {
                        local.contains(&this_item)
                            && ![finished, bypass, search.exit].contains(&origin)
                    }) {
                        return None;
                    }
                } else {
                    let mut escapes = false;
                    for_each_operand(operation, |v| escapes |= local.contains(&v));
                    if escapes {
                        return None;
                    }
                }
            }
        }
        // The second address calculation must stay lane-local and must
        // not depend on the join we bypass on a retry.
        for &identifier in &m.blocks[q].body {
            let operation = &m.insts[identifier as usize].op;
            if !retry_alu(m, operation) {
                return None;
            }
            let mut escaped = false;
            for_each_operand(operation, |v| {
                escaped |=
                    local.contains(&v) && !matches!(v,V::Inst(i) if m.blocks[q].body.contains(&i))
            });
            if escaped {
                return None;
            }
        }
        let mapping = a.equivalent(m, search, bases[0], bases[1])?;
        let forward = |v| match v {
            V::Inst(instruction) if m.blocks[j].phis.contains(&instruction) => {
                incoming(m, instruction, a.exit)
            }
            _ => Some(v),
        };
        for &identifier in &m.blocks[output].phis {
            let v = incoming(m, identifier, finished)?;
            if !matches!(v,V::Inst(i) if m.blocks[j].phis.contains(&i))
                || incoming(m, identifier, bypass)? != v
                || *mapping.get(&incoming(m, identifier, search.exit)?)? != forward(v)?
            {
                return None;
            }
        }
        if ![x, y]
            .iter()
            .any(|v| matches!(*v,V::Inst(i) if m.blocks[j].phis.contains(&i)))
        {
            return None;
        }
        let mut seeds = vec![];
        for (&i, &k) in m.blocks[a.header]
            .phis
            .iter()
            .zip(&m.blocks[search.header].phis)
        {
            let incoming_result = incoming(m, i, p)?;
            let r = forward(incoming(m, k, q)?)?;
            if !m.is_scalar_ty(m.type_of(incoming_result))
                || (local.contains(&r)
                    && !matches!(r,V::Inst(i) if m.blocks[a.exit].phis.contains(&i)))
            {
                return None;
            }
            seeds.push((i, incoming_result, r));
        }
        Some(Retry {
            join: j,
            done: finished,
            out: output,
            cmp: [forward(x)?, forward(y)?],
            bases,
            seeds,
        })
    }

    fn roll_pair(&mut self, search: &Search, this_search: &Search, this_retry: Retry) {
        // The outer phi makes at most two visits. The inner loop counters,
        // latch conditions and all result phis retain their original values.
        let block = self.new_block();
        let select_seed = |module: &mut Module, l: V, v: V| {
            if l == v {
                return l;
            }
            let phi_result = module.phi(block, module.type_of(l));
            module.set_phi(phi_result, vec![(l, search.pre), (v, this_search.pre)]);
            phi_result
        };
        let yes = self.bool(true);
        let no = self.bool(false);
        let first = select_seed(self, yes, no);
        let address = select_seed(self, this_retry.bases[0], this_retry.bases[1]);
        for (identifier, l, v) in this_retry.seeds {
            let input = select_seed(self, l, v);
            if let Op::Phi(arguments) = &mut self.insts[identifier as usize].op {
                for edge in arguments.iter_mut().filter(|edge| edge.1 == search.pre) {
                    *edge = (input, block);
                }
            }
        }
        for &this_block in &search.blocks {
            for &identifier in &self.blocks[this_block].body {
                map_operands(&mut self.insts[identifier as usize].op, |v| {
                    if v == this_retry.bases[0] { address } else { v }
                });
            }
        }
        self.blocks[search.pre].term = Some(Term::Br(block));
        self.blocks[this_search.pre].term = Some(Term::Br(block));
        self.blocks[block].term = Some(Term::Br(search.header));
        let retry = self.cmp(search.exit, pred::OEQ, this_retry.cmp[0], this_retry.cmp[1]);
        let again = self.bin(search.exit, Bin::And, retry, first);
        self.blocks[search.exit].term = Some(Term::CondBr(again, this_search.pre, this_retry.join));
        self.blocks[this_retry.join].term = Some(Term::Br(this_retry.done));
        let reached = self.reached();
        for &item in &self.blocks[this_retry.out].phis {
            if let Op::Phi(arguments) = &mut self.insts[item as usize].op {
                arguments.retain(|&(_, this_item)| reached[this_item]);
            }
        }
        self.drop_dead();
    }

    pub(super) fn roll_retry(&mut self) -> bool {
        let dominator_tree_result = self.dominator_tree();
        let mut ls: Vec<_> = self
            .natural_loops(&dominator_tree_result)
            .iter()
            .filter_map(|item| Search::find(self, &dominator_tree_result, item))
            .collect();
        ls.sort_by_key(|item| dominator_tree_result.rpo[item.header]);
        for pair in ls.windows(2) {
            let (left, right) = (&pair[0], &pair[1]);
            if let Some(chosen_plan) = self.retry_plan(&dominator_tree_result, left, right) {
                return self.checked_rewrite(|m| {
                    m.roll_pair(left, right, chosen_plan);
                    true
                });
            }
        }
        false
    }
}
// FMin ignores a single NaN. Both NaNs give NaN, which fails OEQ.
// Thus min(abs(a),abs(b)) == 0 iff either operand compares equal to
// zero. This uses the same f32 zero comparison (including denorm mode)
// and keeps the original select, +0 arm, product and all FP flags.
impl Module {
    fn min_abs_zero(&self, identifier: u32) -> Option<([V; 2], V)> {
        let Op::Cmp(pred::OEQ, x, y) = self.insts[identifier as usize].op else {
            return None;
        };
        let (v, z) = if self.float_k(x) == Some(0.) {
            (y, x)
        } else {
            (x, y)
        };
        if self.float_k(z) != Some(0.) {
            return None;
        }
        let &[code, left, right] = self.call_args(v, "dx.op.binary.f32")? else {
            return None;
        };
        if self.int_value(code) != Some(36) {
            return None;
        }
        let abs = |x| self.unary_arg(x, "dx.op.unary.f32", 6);
        Some(([abs(left)?, abs(right)?], z))
    }

    pub(super) fn share_zero_tests(&mut self, minimum_uses: usize) {
        for index in 0..self.blocks.len() {
            let mut counts = HashMap::default();
            for &identifier in &self.blocks[index].body {
                if let Some((arguments, _)) = self.min_abs_zero(identifier) {
                    for argument in arguments {
                        *counts.entry(argument).or_insert(0usize) += 1;
                    }
                }
            }
            if counts.values().all(|&total| total < minimum_uses) {
                continue;
            }
            let mut tests = HashMap::default();
            let content = mem::take(&mut self.blocks[index].body);
            for identifier in content {
                if let Some((arguments, z)) = self.min_abs_zero(identifier)
                    && arguments
                        .iter()
                        .any(|argument| counts[argument] >= minimum_uses)
                {
                    let [l, r] = arguments.map(|argument| {
                        *tests
                            .entry(argument)
                            .or_insert_with(|| self.cmp(index, pred::OEQ, argument, z))
                    });
                    self.insts[identifier as usize].op = Op::Bin(Bin::Or, l, r, 0);
                }
                self.blocks[index].body.push(identifier);
            }
        }
        self.drop_dead();
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    // A failed first search enters the second one with the first
    // result as its seed. Each loop has a distinct base calculation.
    fn retry() -> Module {
        let mut module = Module::default();
        for _ in 0..17 {
            module.new_block();
        }
        let int_result = module.int(32);
        let float_result = module.float();
        let zero = module.f32(0);
        let single = module.i32(1);
        let two = module.i32(2);
        let skip = module.bool(false);
        module.terminate(0, Term::CondBr(skip, 5, 1));
        let joined = module.phi(6, float_result);
        let mut results = Vec::new();
        for (p, following, initial, displacement) in [(1, 6, zero, single), (10, 14, joined, two)] {
            let h = p + 1;
            let address = module.bin(p, Bin::Add, displacement, single);
            module.terminate(p, Term::Br(h));
            let random_seed = module.phi(h, float_result);
            let bit_pattern = module.cast(h, Cast::Bitcast, random_seed, int_result);
            let running_sum = module.bin(h, Bin::Add, bit_pattern, address);
            let result = module.cast(h, Cast::Bitcast, running_sum, float_result);
            module.set_phi(random_seed, vec![(initial, p), (result, h)]);
            let finish = module.cmp(h, pred::IUGE, running_sum, two);
            module.terminate(h, Term::CondBr(finish, h + 1, h));
            module.terminate(h + 1, Term::Br(h + 2));
            let exit = module.phi(h + 2, float_result);
            module.set_phi(exit, vec![(result, h + 1)]);
            module.terminate(h + 2, Term::Br(following));
            results.push(exit);
        }
        module.terminate(5, Term::Br(6));
        module.set_phi(joined, vec![(zero, 5), (results[0], 4)]);
        let failed = module.cmp(6, pred::OEQ, zero, joined);
        module.terminate(6, Term::CondBr(failed, 7, 8));
        module.terminate(7, Term::CondBr(skip, 9, 10));
        module.terminate(8, Term::Br(14));
        module.terminate(9, Term::Br(14));
        let output = module.phi(14, float_result);
        module.set_phi(output, vec![(joined, 8), (joined, 9), (results[1], 13)]);
        let good = module.cmp(14, pred::OGT, output, zero);
        module.terminate(14, Term::CondBr(good, 15, 16));
        module.terminate(15, Term::Ret);
        module.terminate(16, Term::Ret);
        module
    }

    #[test]
    fn rolls_only_an_equivalent_retry() {
        let mut retry_result = retry();
        assert!(retry_result.well_formed().is_ok());
        assert!(retry_result.roll_retry());
        assert!(retry_result.well_formed().is_ok());
        assert!(!retry_result.reached()[11]);
        let Some(Term::CondBr(again, 10, 6)) = retry_result.term(4) else {
            panic!("missing retry edge")
        };
        let Some(Op::Bin(Bin::And, _, first, _)) = retry_result.op_of(again) else {
            panic!("missing trip limit")
        };
        let Some(Op::Phi(arms)) = retry_result.op_of(*first) else {
            panic!("missing phase")
        };
        assert_eq!(
            arms.iter()
                .map(|&(item, this_item)| (retry_result.int_k(item), this_item))
                .collect::<Vec<_>>(),
            [(Some((1, 1)), 1), (Some((1, 0)), 10)]
        );
        assert!(!retry_result.roll_retry());
    }

    #[test]
    fn rejects_changed_arithmetic_edges_and_side_effects() {
        let mut retry_result = retry();
        let i = retry_result.blocks[11].body[1];
        let Op::Bin(operation, ..) = &mut retry_result.insts[i as usize].op else {
            panic!()
        };
        *operation = Bin::Sub;
        assert!(!retry_result.roll_retry());
        let mut retry_result = retry();
        let yes = retry_result.bool(true);
        retry_result.blocks[7].term = Some(Term::CondBr(yes, 9, 10));
        assert!(!retry_result.roll_retry());
        let mut retry_result = retry();
        let z = retry_result.f32(0);
        let identifier = retry_result.blocks[14].phis[0];
        let Op::Phi(arguments) = &mut retry_result.insts[identifier as usize].op else {
            panic!()
        };
        arguments[1].0 = z;
        assert!(!retry_result.roll_retry());
        let mut retry_result = retry();
        let type_id = retry_result.int(32);
        let ft = retry_result.func_ty(type_id, vec![type_id]);
        let wave = retry_result.function("dx.op.waveGetLaneIndex", ft, Some(Attr::ReadNone), false);
        let code = retry_result.i32(111);
        for item in [2, 11] {
            retry_result.call(item, wave, vec![code]);
        }
        assert!(!retry_result.roll_retry());
        let mut retry_result = retry();
        let identifier = retry_result.blocks[6].phis[0];
        let zero = retry_result.f32(0);
        retry_result.cmp(14, pred::OEQ, V::Inst(identifier), zero);
        assert!(!retry_result.roll_retry());
    }

    fn guards(operation: u32) -> (Module, V, V) {
        let mut module = Module::default();
        let block = module.new_block();
        module.new_block();
        module.new_block();
        let float = module.float();
        let int = module.int(32);
        let type_id = module.func_ty(float, vec![int, float]);
        let unary = module.function("dx.op.unary.f32", type_id, Some(Attr::ReadNone), false);
        let type_id = module.func_ty(float, vec![int, float, float]);
        let binary = module.function("dx.op.binary.f32", type_id, Some(Attr::ReadNone), false);
        let abs = module.i32(6);
        let code = module.i32(operation);
        let z = module.f32(0);
        let [a, b1, c] = [1., 2., 3.].map(|item: f32| {
            let value = module.f32(item.to_bits());
            module.call(block, unary, vec![abs, value])
        });
        let x = module.call(block, binary, vec![code, a, b1]);
        let y = module.call(block, binary, vec![code, a, c]);
        let cmp_result = module.cmp(block, pred::OEQ, x, z);
        let result = module.cmp(block, pred::OEQ, z, y);
        let either = module.bin(block, Bin::Or, cmp_result, result);
        module.terminate(block, Term::CondBr(either, 1, 2));
        module.terminate(1, Term::Ret);
        module.terminate(2, Term::Ret);
        (module, cmp_result, result)
    }

    #[test]
    fn splits_only_min_abs_and_reuses_the_same_test_in_block() {
        let (mut m, l, r) = guards(36);
        m.share_zero_tests(3);
        assert!(matches!(m.op_of(l), Some(Op::Cmp(..))));
        m.share_zero_tests(2);
        assert!(matches!((m.op_of(l),m.op_of(r)),
            (Some(Op::Bin(Bin::Or,a,_,_)),Some(Op::Bin(Bin::Or,b,_,_))) if a==b));
        assert!(m.well_formed().is_ok());
        let (mut m, l, _) = guards(35);
        m.share_zero_tests(1);
        assert!(matches!(m.op_of(l), Some(Op::Cmp(..))));
    }

    #[test]
    fn min_abs_zero_includes_signed_zero_and_single_nan() {
        for flush in [false, true] {
            let values = [
                0.,
                -0.,
                f32::NAN,
                f32::from_bits(0x7f800001),
                -f32::INFINITY,
                f32::INFINITY,
                f32::MIN_POSITIVE,
                f32::from_bits(1),
                -f32::from_bits(1),
                1.,
                -1.,
            ];
            let zero = |x: f32| x == 0. || (flush && x.is_subnormal());
            for value in values {
                for this_value in values {
                    assert_eq!(
                        zero(value.abs().min(this_value.abs())),
                        zero(value) || zero(this_value)
                    );
                }
            }
        }
    }
}
