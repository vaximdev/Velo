use super::{MdDef, Module, Op, Term, Tree, V, pressure};
use std::mem;

impl Module {
    pub(super) fn fold_phi_forwarders(&mut self) -> bool {
        let block_count = self.blocks.len();
        if block_count < 3 {
            return false;
        }
        let mut modified = false;
        loop {
            let tree = self.dominator_tree();
            let loops = pressure::natural_loops(&tree);
            let mut uses = self.operand_use_counts();
            for md in &self.mds {
                if let MdDef::Value(_, V::Inst(identifier)) = md {
                    uses[*identifier as usize] += 1;
                }
            }
            let mut stale = vec![false; block_count];
            let mut folded = false;
            for &forwarder in &tree.order {
                let Some(join) = self.phi_forwarder_join(forwarder, &tree, &loops, &uses) else {
                    continue;
                };
                let predicates = &tree.preds[forwarder];
                if stale[forwarder]
                    || stale[join]
                    || predicates.iter().any(|&predicate| stale[predicate])
                {
                    continue;
                }
                self.fold_phi_forwarder(forwarder, join, predicates);
                for &item in predicates.iter().chain(&[forwarder, join]) {
                    stale[item] = true;
                }
                folded = true;
            }
            if !folded {
                return modified;
            }
            modified = true;
        }
    }

    fn phi_forwarder_join(
        &self,
        forwarder: usize,
        tree: &Tree,
        loops: &[Vec<bool>],
        uses: &[u32],
    ) -> Option<usize> {
        let block = &self.blocks[forwarder];
        let Some(Term::Br(join)) = block.term else {
            return None;
        };
        let predicates = &tree.preds[forwarder];
        if forwarder == 0
            || join == 0
            || join == forwarder
            || block.phis.is_empty()
            || !block.body.is_empty()
            || predicates.is_empty()
        {
            return None;
        }
        let repeated = predicates
            .iter()
            .enumerate()
            .any(|(index, predicate)| predicates[..index].contains(predicate));
        let shared = predicates
            .iter()
            .any(|predicate| tree.preds[join].contains(predicate));
        let reshapes_loop = loops.iter().any(|content| {
            content[join] != content[forwarder]
                || predicates
                    .iter()
                    .any(|&predicate| content[predicate] != content[forwarder])
        });
        if repeated || shared || reshapes_loop || tree.dominates(join, forwarder) {
            return None;
        }
        let joins = &self.blocks[join].phis;
        let operands_before = block.phis.len() * predicates.len() + joins.len();
        let operands_after = joins.len() * predicates.len();
        if operands_after > operands_before {
            return None;
        }
        let mut forwarded = vec![0u32; block.phis.len()];
        for &this_join in joins {
            let Op::Phi(incoming) = &self.insts[this_join as usize].op else {
                return None;
            };
            let mut through = incoming.iter().filter(|&&(_, origin)| origin == forwarder);
            let (Some(&(v, _)), None) = (through.next(), through.next()) else {
                return None;
            };
            if let V::Inst(instruction) = v
                && let Some(k) = block
                    .phis
                    .iter()
                    .position(|&this_phis| this_phis == instruction)
            {
                forwarded[k] += 1;
            }
        }
        let foldable = block.phis.iter().zip(&forwarded).all(|(&x, &total)| {
            let Op::Phi(incoming) = &self.insts[x as usize].op else {
                return false;
            };
            uses[x as usize] == total
                && incoming.len() == predicates.len()
                && predicates
                    .iter()
                    .all(|predicate| incoming.iter().any(|(_, origin)| origin == predicate))
                && !incoming
                    .iter()
                    .any(|&(v, _)| matches!(v, V::Inst(id) if block.phis.contains(&id)))
        });
        foldable.then_some(join)
    }

    fn fold_phi_forwarder(&mut self, forwarder: usize, join: usize, predicates: &[usize]) {
        let folded = mem::take(&mut self.blocks[forwarder]);
        for index in 0..self.blocks[join].phis.len() {
            let q = self.blocks[join].phis[index] as usize;
            let Op::Phi(incoming) = &self.insts[q].op else {
                unreachable!("phi_forwarder_join checked the join's phis")
            };
            let location = incoming
                .iter()
                .position(|&(_, origin)| origin == forwarder)
                .expect("phi_forwarder_join checked the edge");
            let arriving = match incoming[location].0 {
                V::Inst(instruction) if folded.phis.contains(&instruction) => {
                    match &self.insts[instruction as usize].op {
                        Op::Phi(through) => through.clone(),
                        _ => unreachable!("phi_forwarder_join checked the forwarder's phis"),
                    }
                }
                v => predicates.iter().map(|&predicate| (v, predicate)).collect(),
            };
            if let Op::Phi(incoming) = &mut self.insts[q].op {
                incoming.splice(location..=location, arriving);
            }
        }
        let retarget = |number: usize| if number == forwarder { join } else { number };
        for &predicate in predicates {
            self.blocks[predicate].term = match self.blocks[predicate].term {
                Some(Term::Br(second)) => Some(Term::Br(retarget(second))),
                Some(Term::CondBr(c, left, right)) => {
                    Some(Term::CondBr(c, retarget(left), retarget(right)))
                }
                another => another,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::run;
    use super::super::{ALL, Attr, Bin, pred};
    use super::*;
    use std::array;

    struct Lab {
        m: Module,
        entry: usize,
        input: V,
        store: V,
    }

    fn lab() -> Lab {
        let mut module = Module::default();
        let i32t = module.int(32);
        let void = module.void();
        let fty = module.func_ty(i32t, vec![i32t, i32t]);
        module.ptr(fty);
        let input = module.function("dx.op.loadInput.i32", fty, Some(Attr::ReadNone), false);
        let store = module.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = module.func_ty(void, vec![]);
        module.ptr(main_ty);
        module.function("main", main_ty, None, true);
        let record = module.new_block();
        Lab {
            m: module,
            entry: record,
            input,
            store,
        }
    }

    impl Lab {
        fn read(&mut self, block: usize, slot: u32) -> V {
            let (slot, zero) = (self.m.i32(slot), self.m.i32(0));
            self.m.call(block, self.input, vec![slot, zero])
        }

        fn emit(&mut self, block: usize, slot: u32, v: V) {
            let slot = self.m.i32(slot);
            self.m.call(block, self.store, vec![slot, v]);
        }

        fn plus(&mut self, block: usize, v: V, number: u32) -> V {
            let i32_result = self.m.i32(number);
            self.m.bin(block, Bin::Add, v, i32_result)
        }

        fn bit(&mut self, block: usize, v: V, bit: u32) -> V {
            let (bit_mask, zero) = (self.m.i32(1 << bit), self.m.i32(0));
            let masked = self.m.bin(block, Bin::And, v, bit_mask);
            self.m.cmp(block, pred::NE, masked, zero)
        }

        fn below(&mut self, block: usize, v: V, limit: u32) -> V {
            let limit = self.m.i32(limit);
            self.m.cmp(block, pred::IULT, v, limit)
        }

        fn join(&mut self, block: usize, incoming: Vec<(V, usize)>) -> V {
            let i32t = self.m.int(32);
            let phi = self.m.phi(block, i32t);
            self.m.set_phi(phi, incoming);
            phi
        }
    }

    fn cases() -> Vec<Vec<u32>> {
        (0..16u32)
            .map(|index| vec![index, index.rotate_left(3) ^ 5, 7 * index + 1, index ^ 0xA5])
            .collect()
    }

    fn traces(module: &Module) -> Vec<Vec<(String, Vec<u64>)>> {
        cases().iter().map(|inputs| run(module, inputs)).collect()
    }

    fn incoming(module: &Module, phi: V) -> Vec<(V, usize)> {
        let V::Inst(instruction) = phi else {
            panic!("a phi")
        };
        let Op::Phi(incoming) = &module.insts[instruction as usize].op else {
            panic!("a phi")
        };
        let mut incoming = incoming.clone();
        incoming.sort_by_key(|&(_, origin)| origin);
        incoming
    }

    fn phi_operands(module: &Module) -> (usize, usize) {
        let phis = module.blocks.iter().flat_map(|block| &block.phis);
        phis.fold((0, 0), |(total, operands), &p| {
            match &module.insts[p as usize].op {
                Op::Phi(incoming) => (total + 1, operands + incoming.len()),
                _ => (total, operands),
            }
        })
    }

    struct Diamond {
        lab: Lab,
        a: V,
        left: usize,
        right: usize,
        side: usize,
        forwarder: usize,
        join: usize,
        l: V,
        r: V,
        s: V,
        e: V,
    }

    fn diamond_behind_a_forwarder() -> Diamond {
        let mut lab = lab();
        let record = lab.entry;
        let [split, left, right, forwarder, side, join] = array::from_fn(|_| lab.m.new_block());
        let this_lab = lab.read(record, 0);
        let c = lab.read(record, 2);
        let take_split = lab.bit(record, this_lab, 0);
        lab.m
            .terminate(record, Term::CondBr(take_split, split, side));
        let take_left = lab.bit(split, this_lab, 1);
        lab.m.terminate(split, Term::CondBr(take_left, left, right));
        let plus_result = lab.plus(left, this_lab, 1);
        lab.emit(left, 5, plus_result);
        lab.m.terminate(left, Term::Br(forwarder));
        let result = lab.plus(right, this_lab, 2);
        lab.emit(right, 6, result);
        lab.m.terminate(right, Term::Br(forwarder));
        let join_result = lab.join(forwarder, vec![(plus_result, left), (result, right)]);
        lab.m.terminate(forwarder, Term::Br(join));
        let outcome = lab.plus(side, c, 3);
        lab.emit(side, 7, outcome);
        lab.m.terminate(side, Term::Br(join));
        Diamond {
            lab,
            a: this_lab,
            left,
            right,
            side,
            forwarder,
            join,
            l: plus_result,
            r: result,
            s: outcome,
            e: join_result,
        }
    }

    #[test]
    fn a_forwarder_folds_into_the_join_it_feeds() {
        let Diamond {
            mut lab,
            left,
            right,
            side,
            forwarder,
            join,
            l,
            r,
            s,
            e,
            ..
        } = diamond_behind_a_forwarder();
        let join_result = lab.join(join, vec![(e, forwarder), (s, side)]);
        lab.emit(join, 0, join_result);
        lab.m.terminate(join, Term::Ret);
        let expected = traces(&lab.m);

        assert!(lab.m.fold_phi_forwarders());
        assert_eq!(
            incoming(&lab.m, join_result),
            vec![(l, left), (r, right), (s, side)]
        );
        for leaf in [left, right] {
            assert!(matches!(lab.m.blocks[leaf].term, Some(Term::Br(to)) if to == join));
        }
        assert!(lab.m.blocks[forwarder].term.is_none() && lab.m.blocks[forwarder].phis.is_empty());
        assert_eq!(phi_operands(&lab.m), (1, 3));
        assert_eq!(traces(&lab.m), expected);
        lab.m.verify().expect("valid after the fold");
        assert!(!lab.m.fold_phi_forwarders());
    }

    #[test]
    fn values_that_only_pass_the_forwarder_reach_every_edge() {
        let Diamond {
            mut lab,
            a,
            left,
            right,
            side,
            forwarder,
            join,
            l,
            r,
            s,
            e,
        } = diamond_behind_a_forwarder();
        let seven = lab.m.i32(7);
        let join_result = lab.join(join, vec![(e, forwarder), (s, side)]);
        let passed = lab.join(join, vec![(a, forwarder), (seven, side)]);
        lab.emit(join, 0, join_result);
        lab.emit(join, 1, passed);
        lab.m.terminate(join, Term::Ret);
        let expected = traces(&lab.m);
        let earlier = phi_operands(&lab.m);

        assert!(lab.m.fold_phi_forwarders());
        assert_eq!(
            incoming(&lab.m, join_result),
            vec![(l, left), (r, right), (s, side)]
        );
        assert_eq!(
            incoming(&lab.m, passed),
            vec![(a, left), (a, right), (seven, side)]
        );
        assert_eq!(traces(&lab.m), expected);
        let later = phi_operands(&lab.m);
        assert!(
            later.0 < earlier.0 && later.1 <= earlier.1,
            "{earlier:?} -> {later:?}"
        );
        lab.m.verify().expect("valid after the fold");
    }

    #[test]
    fn a_fold_that_would_add_phi_operands_is_left_alone() {
        let Diamond {
            mut lab,
            a,
            side,
            forwarder,
            join,
            s,
            e,
            ..
        } = diamond_behind_a_forwarder();
        let (seven, nine) = (lab.m.i32(7), lab.m.i32(9));
        let join_result = lab.join(join, vec![(e, forwarder), (s, side)]);
        let first = lab.join(join, vec![(a, forwarder), (seven, side)]);
        let second = lab.join(join, vec![(seven, forwarder), (nine, side)]);
        for (slot, v) in [join_result, first, second].into_iter().enumerate() {
            lab.emit(join, slot as u32, v);
        }
        lab.m.terminate(join, Term::Ret);

        assert!(!lab.m.fold_phi_forwarders());
        assert!(matches!(lab.m.blocks[forwarder].term, Some(Term::Br(to)) if to == join));
    }

    #[test]
    fn a_forwarder_read_outside_its_join_stays() {
        let Diamond {
            mut lab,
            side,
            forwarder,
            join,
            s,
            e,
            ..
        } = diamond_behind_a_forwarder();
        let join_result = lab.join(join, vec![(e, forwarder), (s, side)]);
        lab.emit(join, 0, join_result);
        lab.emit(join, 1, e);
        lab.m.terminate(join, Term::Ret);

        assert!(!lab.m.fold_phi_forwarders());
        assert_eq!(
            incoming(&lab.m, join_result),
            vec![(e, forwarder), (s, side)]
        );
    }

    #[test]
    fn a_predecessor_that_already_reaches_the_join_blocks_the_fold() {
        let Diamond {
            mut lab,
            a,
            left,
            side,
            forwarder,
            join,
            l,
            s,
            e,
            ..
        } = diamond_behind_a_forwarder();
        let skip = lab.bit(left, a, 2);
        lab.m.terminate(left, Term::CondBr(skip, join, forwarder));
        let join_result = lab.join(join, vec![(e, forwarder), (s, side), (l, left)]);
        lab.emit(join, 0, join_result);
        lab.m.terminate(join, Term::Ret);
        let expected = traces(&lab.m);

        assert!(!lab.m.fold_phi_forwarders());
        assert_eq!(traces(&lab.m), expected);
    }

    #[test]
    fn forwarders_in_a_chain_fold_one_after_another() {
        let mut lab = lab();
        let record = lab.entry;
        let [second, third, left, right, c, d, nested, outer, join] =
            array::from_fn(|_| lab.m.new_block());
        let x = lab.read(record, 0);
        let first_bit = lab.bit(record, x, 0);
        lab.m
            .terminate(record, Term::CondBr(first_bit, left, second));
        let second_bit = lab.bit(second, x, 1);
        lab.m
            .terminate(second, Term::CondBr(second_bit, right, third));
        let third_bit = lab.bit(third, x, 2);
        lab.m.terminate(third, Term::CondBr(third_bit, c, d));
        let leaves = [(left, nested), (right, nested), (c, outer), (d, join)];
        let values: Vec<V> = leaves
            .iter()
            .enumerate()
            .map(|(index, &(leaf, destination))| {
                let plus_result = lab.plus(leaf, x, 10 * (index as u32 + 1));
                lab.emit(leaf, 4 + index as u32, plus_result);
                lab.m.terminate(leaf, Term::Br(destination));
                plus_result
            })
            .collect();
        let e1 = lab.join(nested, vec![(values[0], left), (values[1], right)]);
        lab.m.terminate(nested, Term::Br(outer));
        let e2 = lab.join(outer, vec![(e1, nested), (values[2], c)]);
        lab.m.terminate(outer, Term::Br(join));
        let join_result = lab.join(join, vec![(e2, outer), (values[3], d)]);
        lab.emit(join, 0, join_result);
        lab.m.terminate(join, Term::Ret);
        let expected = traces(&lab.m);

        assert!(lab.m.fold_phi_forwarders());
        assert_eq!(
            incoming(&lab.m, join_result),
            vec![
                (values[0], left),
                (values[1], right),
                (values[2], c),
                (values[3], d)
            ]
        );
        assert_eq!(phi_operands(&lab.m), (1, 4));
        assert_eq!(traces(&lab.m), expected);
        lab.m.verify().expect("valid after the folds");
    }

    #[test]
    fn latches_exits_and_preheaders_keep_their_blocks() {
        let mut lab = lab();
        let record = lab.entry;
        let [
            pre_l,
            pre_r,
            pre,
            head,
            odd,
            even,
            latch,
            output,
            bypass,
            join,
        ] = array::from_fn(|_| lab.m.new_block());
        let this_lab = lab.read(record, 0);
        let second = lab.read(record, 1);
        let enter = lab.bit(record, this_lab, 0);
        let choice = lab.bit(record, second, 0);
        let fork = lab.m.new_block();
        lab.m.terminate(record, Term::CondBr(enter, fork, bypass));
        lab.m.terminate(fork, Term::CondBr(choice, pre_l, pre_r));
        let x = lab.plus(pre_l, this_lab, 1);
        lab.emit(pre_l, 8, x);
        lab.m.terminate(pre_l, Term::Br(pre));
        let y = lab.plus(pre_r, this_lab, 2);
        lab.emit(pre_r, 9, y);
        lab.m.terminate(pre_r, Term::Br(pre));
        let begin = lab.join(pre, vec![(x, pre_l), (y, pre_r)]);
        lab.m.terminate(pre, Term::Br(head));
        let join_result = lab.join(head, Vec::new());
        lab.emit(head, 0, join_result);
        let is_odd = lab.bit(head, join_result, 0);
        lab.m.terminate(head, Term::CondBr(is_odd, odd, even));
        let plus_result = lab.plus(odd, join_result, 3);
        let odd_again = lab.below(odd, plus_result, 40);
        lab.m.terminate(odd, Term::CondBr(odd_again, latch, output));
        let result = lab.plus(even, join_result, 1);
        let even_again = lab.below(even, result, 40);
        lab.m
            .terminate(even, Term::CondBr(even_again, latch, output));
        let following = lab.join(latch, vec![(plus_result, odd), (result, even)]);
        lab.m.terminate(latch, Term::Br(head));
        lab.m
            .set_phi(join_result, vec![(begin, pre), (following, latch)]);
        let latest = lab.join(output, vec![(plus_result, odd), (result, even)]);
        lab.m.terminate(output, Term::Br(join));
        let w = lab.plus(bypass, this_lab, 9);
        lab.emit(bypass, 10, w);
        lab.m.terminate(bypass, Term::Br(join));
        let outcome = lab.join(join, vec![(latest, output), (w, bypass)]);
        lab.emit(join, 1, outcome);
        lab.m.terminate(join, Term::Ret);
        let expected = traces(&lab.m);

        assert!(!lab.m.fold_phi_forwarders());
        for retained in [pre, latch, output] {
            assert!(lab.m.blocks[retained].term.is_some());
        }
        assert_eq!(traces(&lab.m), expected);
    }

    #[test]
    fn a_forwarder_inside_a_loop_keeps_values_that_swap_each_round() {
        let mut lab = lab();
        let record = lab.entry;
        let [head, split, left, right, forwarder, side, join, exit] =
            array::from_fn(|_| lab.m.new_block());
        let a0 = lab.read(record, 1);
        let b0 = lab.read(record, 2);
        let zero = lab.m.i32(0);
        lab.m.terminate(record, Term::Br(head));
        let join_result = lab.join(head, Vec::new());
        let result = lab.join(head, Vec::new());
        let outcome = lab.join(head, Vec::new());
        let mixes = lab.bit(head, join_result, 0);
        lab.m.terminate(head, Term::CondBr(mixes, split, side));
        let swaps = lab.bit(split, join_result, 1);
        lab.m.terminate(split, Term::CondBr(swaps, left, right));
        lab.emit(left, 8, join_result);
        lab.m.terminate(left, Term::Br(forwarder));
        lab.emit(right, 9, join_result);
        lab.m.terminate(right, Term::Br(forwarder));
        let e1 = lab.join(forwarder, vec![(outcome, left), (result, right)]);
        let e2 = lab.join(forwarder, vec![(result, left), (outcome, right)]);
        lab.m.terminate(forwarder, Term::Br(join));
        let bin_result = lab.m.bin(side, Bin::Add, result, outcome);
        lab.emit(side, 10, bin_result);
        lab.m.terminate(side, Term::Br(join));
        let q1 = lab.join(join, vec![(e1, forwarder), (bin_result, side)]);
        let q2 = lab.join(join, vec![(e2, forwarder), (result, side)]);
        let following = lab.plus(join, join_result, 1);
        lab.emit(join, 0, q1);
        lab.emit(join, 1, q2);
        let again = lab.below(join, following, 9);
        lab.m.terminate(join, Term::CondBr(again, head, exit));
        lab.m
            .set_phi(join_result, vec![(zero, record), (following, join)]);
        lab.m.set_phi(result, vec![(a0, record), (q1, join)]);
        lab.m.set_phi(outcome, vec![(b0, record), (q2, join)]);
        lab.m.terminate(exit, Term::Ret);
        let expected = traces(&lab.m);

        assert!(lab.m.fold_phi_forwarders());
        assert_eq!(
            incoming(&lab.m, q1),
            vec![(outcome, left), (result, right), (bin_result, side)]
        );
        assert_eq!(
            incoming(&lab.m, q2),
            vec![(result, left), (outcome, right), (result, side)]
        );
        assert_eq!(traces(&lab.m), expected);
        lab.m.verify().expect("valid after the fold");
    }

    struct Stream {
        block: usize,
        values: Vec<V>,
    }

    fn random_merges(random_seed: u64) -> Module {
        let mut random = random_seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut draw = move |below: u64| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            (random >> 11) % below
        };
        let mut lab = lab();
        let record = lab.entry;
        let inputs: Vec<V> = (0..4).map(|slot| lab.read(record, slot)).collect();
        let width = 1 + draw(3) as usize;
        let leaves = 3 + draw(5) as usize;
        let mut streams = Vec::new();
        let mut decide = record;
        for leaf in 0..leaves {
            let block = lab.m.new_block();
            if leaf + 1 == leaves {
                lab.m.terminate(decide, Term::Br(block));
            } else {
                let following = lab.m.new_block();
                let claimed = lab.bit(decide, inputs[draw(4) as usize], draw(4) as u32);
                lab.m
                    .terminate(decide, Term::CondBr(claimed, block, following));
                decide = following;
            }
            let values: Vec<V> = (0..width)
                .map(|_| lab.plus(block, inputs[draw(4) as usize], draw(100) as u32))
                .collect();
            lab.emit(block, 8 + leaf as u32, values[0]);
            streams.push(Stream { block, values });
        }
        while streams.len() > 1 {
            let merged = 2 + draw(streams.len().min(3) as u64 - 1) as usize;
            let arriving: Vec<Stream> = (0..merged)
                .map(|_| streams.remove(draw(streams.len() as u64) as usize))
                .collect();
            let block = lab.m.new_block();
            let mut values = Vec::new();
            for _ in 0..width {
                let incoming = arriving
                    .iter()
                    .map(|stream| {
                        let v = match draw(6) {
                            0 => lab.m.i32(draw(50) as u32),
                            1 => inputs[draw(4) as usize],
                            _ => stream.values[draw(width as u64) as usize],
                        };
                        (v, stream.block)
                    })
                    .collect();
                values.push(lab.join(block, incoming));
            }
            if draw(3) == 0 {
                values[0] = lab.plus(block, values[0], 1);
            }
            for stream in &arriving {
                lab.m.terminate(stream.block, Term::Br(block));
            }
            streams.insert(
                draw(streams.len() as u64 + 1) as usize,
                Stream { block, values },
            );
        }
        let latest = streams.pop().expect("one stream left");
        for (slot, &value) in latest.values.iter().enumerate() {
            lab.emit(latest.block, slot as u32, value);
        }
        lab.m.terminate(latest.block, Term::Ret);
        lab.m
    }

    #[test]
    fn random_merge_trees_store_the_same_after_folding() {
        let mut folded = 0;
        for random_seed in 1..=600u64 {
            let mut random_merges_result = random_merges(random_seed);
            let expected = traces(&random_merges_result);
            let earlier = phi_operands(&random_merges_result);
            let modified = random_merges_result.fold_phi_forwarders();
            let later = phi_operands(&random_merges_result);
            assert_eq!(
                traces(&random_merges_result),
                expected,
                "seed {random_seed}"
            );
            random_merges_result
                .verify()
                .unwrap_or_else(|fault| panic!("seed {random_seed}: {fault}"));
            assert!(
                later.0 <= earlier.0 && later.1 <= earlier.1,
                "seed {random_seed}: {earlier:?} -> {later:?}"
            );
            assert_eq!(modified, later.0 < earlier.0, "seed {random_seed}");
            assert!(
                !random_merges_result.fold_phi_forwarders(),
                "seed {random_seed}"
            );
            folded += earlier.0 - later.0;
        }
        assert!(folded > 300, "{folded} phis folded");
    }

    #[test]
    fn the_pipeline_folds_forwarders_unless_switched_off() {
        let build = || {
            let Diamond {
                mut lab,
                side,
                forwarder,
                join,
                s,
                e,
                ..
            } = diamond_behind_a_forwarder();
            let join_result = lab.join(join, vec![(e, forwarder), (s, side)]);
            lab.emit(join, 0, join_result);
            lab.m.terminate(join, Term::Ret);
            (lab.m, forwarder)
        };
        let (plain, _) = build();
        let expected = traces(&plain);
        for enabled in [true, false] {
            let (mut m, forwarder) = build();
            crate::emit::with_wavec_opt(enabled, || m.optimise(ALL));
            assert_eq!(m.blocks[forwarder].term.is_none(), enabled);
            assert_eq!(traces(&m), expected);
            m.write();
        }
    }
}
