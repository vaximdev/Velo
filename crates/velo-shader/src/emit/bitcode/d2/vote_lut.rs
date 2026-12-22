//! Fold uniform early exits in paired-lane integer switches. A true
//! WaveAllTrue implies its argument for *this* lane. A false result says
//! nothing about this lane, so the final path must always be correct.
use super::*;

struct Cascade {
    head: usize,
    // Predecessor of the join and the local condition required to exit.
    exits: Vec<(usize, Option<V>)>,
    keys: Vec<V>,
}

impl Module {
    fn vote_cascade(&self, tree: &Tree, join: usize) -> Option<Cascade> {
        let head = tree.idom[join];
        if head >= self.blocks.len() || head == join {
            return None;
        }
        let mut current = head;
        let mut exits = Vec::new();
        let mut keys = Vec::new();
        let mut region = HashSet::default();
        loop {
            if !region.insert(current) || current == join || exits.len() > 64 {
                return None;
            }
            let block = &self.blocks[current];
            if current != head && !block.phis.is_empty() {
                return None;
            }
            for &item in &block.body {
                if let Some((lookup_key, _, _)) = self.cmp_key_eq_ne(V::Inst(item))
                    && let V::Inst(k) = lookup_key
                    && matches!(self.insts[k as usize].op, Op::Select(..))
                    && self.blocks[head].body.contains(&k)
                    && !keys.contains(&lookup_key)
                {
                    keys.push(lookup_key);
                }
                if current != head {
                    match &self.insts[item as usize].op {
                        Op::Cmp(..)
                        | Op::Select(..)
                        | Op::Bin(Bin::And | Bin::Or | Bin::Xor, ..) => {}
                        Op::Call(f, first)
                            if self.dx_name(*f) == "waveAllTrue"
                                && self.call_opcode(first) == Some(114) => {}
                        _ => return None,
                    }
                }
            }
            match block.term? {
                Term::Br(destination) if destination == join => {
                    exits.push((current, None));
                    break;
                }
                Term::CondBr(V::Inst(v), exit, following) => {
                    let Op::Call(f, arguments) = &self.insts[v as usize].op else {
                        return None;
                    };
                    let &[_, local] = arguments.as_slice() else {
                        return None;
                    };
                    if self.dx_name(*f) != "waveAllTrue"
                        || self.call_opcode(arguments) != Some(114)
                        || !block.body.contains(&v)
                        || tree.preds[following] != [current]
                    {
                        return None;
                    }
                    let predicate = if exit == join {
                        current
                    } else {
                        let e = &self.blocks[exit];
                        if !e.body.is_empty()
                            || !e.phis.is_empty()
                            || tree.preds[exit] != [current]
                            || !matches!(e.term, Some(Term::Br(to)) if to == join)
                            || !region.insert(exit)
                        {
                            return None;
                        }
                        exit
                    };
                    exits.push((predicate, Some(local)));
                    current = following;
                }
                _ => return None,
            }
        }
        if keys.is_empty() || keys.len() > 4 || exits.len() != tree.preds[join].len() {
            return None;
        }
        // No definitions can escape except through the checked join phis.
        let removed: HashSet<_> = region
            .iter()
            .filter(|&&this_region| this_region != head)
            .flat_map(|&this_region| self.blocks[this_region].body.iter().copied())
            .collect();
        let escapes = |v| matches!(v, V::Inst(i) if removed.contains(&i));
        for &item in &tree.order {
            if region.contains(&item) {
                continue;
            }
            let blk = &self.blocks[item];
            let mut consumed = matches!(blk.term, Some(Term::CondBr(v,..)) if escapes(v));
            for &this_item in blk
                .body
                .iter()
                .chain(blk.phis.iter().filter(|_| item != join))
            {
                for_each_operand(&self.insts[this_item as usize].op, |v| {
                    consumed |= escapes(v)
                });
            }
            if consumed {
                return None;
            }
        }
        Some(Cascade { head, exits, keys })
    }

    // Unknown values (including the other half of the pair) never justify
    // skipping an exit. Zero annihilates AND even with an unknown operand.
    fn vote_value(&self, v: V, memo: &mut HashMap<V, Option<u32>>, depth: u8) -> Option<u32> {
        if let Some(&value) = memo.get(&v) {
            return value;
        }
        if let Some((1 | 32, k)) = self.int_k(v) {
            return Some(k as u32);
        }
        let V::Inst(instruction) = v else { return None };
        let following = depth.checked_sub(1)?;
        let mut eval = |x| self.vote_value(x, memo, following);
        let value = match self.insts[instruction as usize].op {
            Op::Cmp(p @ (pred::NE | pred::EQ), left, right) => eval(left)
                .zip(eval(right))
                .map(|(x, y)| u32::from((x == y) == (p == pred::EQ))),
            Op::Select(c, t, f) => match eval(c) {
                Some(1) => eval(t),
                Some(0) => eval(f),
                _ => None,
            },
            Op::Bin(Bin::And, left, right, _) => match (eval(left), eval(right)) {
                (Some(0), _) | (_, Some(0)) => Some(0),
                (Some(x), Some(y)) => Some(x & y),
                _ => None,
            },
            Op::Bin(Bin::Xor, left, right, _) => eval(left).zip(eval(right)).map(|(x, y)| x ^ y),
            _ => None,
        };
        memo.insert(v, value);
        value
    }

    fn vote_table(&self, lookup_key: V, phi: u32, region: &Cascade) -> Option<Vec<u32>> {
        let V::Inst(instruction) = lookup_key else {
            return None;
        };
        let Op::Select(V::Inst(active), V::Inst(raw_value), zero) =
            self.insts[instruction as usize].op
        else {
            return None;
        };
        let Op::Bin(Bin::And, a, b, _) = self.insts[active as usize].op else {
            return None;
        };
        let Op::Bin(Bin::And, x, y, _) = self.insts[raw_value as usize].op else {
            return None;
        };
        let (_, bit_mask) = self.int_k(x).or_else(|| self.int_k(y))?;
        if !(7..64).contains(&bit_mask)
            || !(bit_mask + 1).is_power_of_two()
            || self.int_k(zero) != Some((32, 0))
            || a == b
            || !matches!((a, b), (V::Inst(_), V::Inst(_)))
        {
            return None;
        }
        let Op::Phi(ref inc) = self.insts[phi as usize].op else {
            return None;
        };
        let paths = region
            .exits
            .iter()
            .map(|&(item, this_item)| {
                inc.iter()
                    .find(|&&(_, origin)| origin == item)
                    .map(|&(inner_item, _)| (this_item, inner_item))
            })
            .collect::<Option<Vec<_>>>()?;
        let mut table = vec![0; bit_mask as usize + 1];
        let mut memo = HashMap::default();
        // Build the table with both enables set. Each other enable pair
        // selects key zero and must produce its value for every raw index.
        for flag_bits in [3, 0, 1, 2] {
            for index in 0..=bit_mask as u32 {
                memo.clear();
                memo.insert(a, Some(flag_bits & 1));
                memo.insert(b, Some(flag_bits >> 1));
                memo.insert(V::Inst(raw_value), Some(index));
                let slot = if flag_bits == 3 { index as usize } else { 0 };
                let result = self.vote_value(paths.last()?.1, &mut memo, 128)?;
                if flag_bits == 3 {
                    table[slot] = result;
                }
                if result != table[slot] {
                    return None;
                }
                for &(condition, value) in &paths {
                    if condition
                        .and_then(|this_condition| self.vote_value(this_condition, &mut memo, 128))
                        != Some(0)
                        && self.vote_value(value, &mut memo, 128) != Some(result)
                    {
                        return None;
                    }
                }
            }
        }
        Some(table)
    }

    pub(in crate::emit::bitcode) fn fold_vote_lut(&mut self) -> bool {
        if !self.blocks.iter().any(|block| {
            block
                .phis
                .iter()
                .any(|&i| matches!(&self.insts[i as usize].op, Op::Phi(v) if v.len() >= 7))
        }) {
            return false;
        }
        let tree = self.dominator_tree();
        for &join in &tree.order {
            let phis = &self.blocks[join].phis;
            if !(7..=65).contains(&tree.preds[join].len())
                || !(1..=8).contains(&phis.len())
                || !phis
                    .iter()
                    .all(|&this_phis| self.is_i32_ty(self.insts[this_phis as usize].ty))
            {
                continue;
            }
            let Some(region) = self.vote_cascade(&tree, join) else {
                continue;
            };
            let Some(plans) = phis
                .iter()
                .map(|&phi| {
                    region.keys.iter().find_map(|&lookup_key| {
                        self.vote_table(lookup_key, phi, &region)
                            .map(|table| (phi, lookup_key, table))
                    })
                })
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            let (mut cache, mut sequence) = (HashMap::default(), 0);
            let this_head = region.head;
            for (phi, lookup_key, table) in plans {
                let mut nonzero = table.iter().enumerate().filter(|&(_, item)| *item != 0);
                let result = match (nonzero.next(), nonzero.next()) {
                    (None, _) => self.i32(0),
                    (Some((index, &value)), None) => {
                        let (index, value, zero) =
                            (self.i32(index as u32), self.i32(value), self.i32(0));
                        let cmp = self.cmp(this_head, pred::EQ, lookup_key, index);
                        self.select(this_head, cmp, value, zero)
                    }
                    _ => {
                        let or_make_lut = self.get_or_make_lut(&table, &mut cache, &mut sequence);
                        let pointer = self.element(this_head, or_make_lut, lookup_key);
                        self.load(this_head, pointer)
                    }
                };
                self.replace_inst_uses(phi, result);
            }
            self.blocks[join].phis.clear();
            self.blocks[this_head].term = Some(Term::Br(join));
            self.drop_dead();
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::Attr;
    use super::*;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Form {
        Valid,
        WrongExit,
        AnyVote,
        Write,
        Unbounded,
        DifferentKey,
        Inactive,
    }

    fn cascade(form: Form) -> Module {
        let mut module = Module::default();
        let (i1, i32t) = (module.int(1), module.int(32));
        let void = module.void();
        let main = module.func_ty(void, vec![]);
        module.ptr(main);
        module.function("main", main, None, true);
        let head = module.new_block();
        let join = module.new_block();
        let input_ty = module.func_ty(i32t, vec![i32t]);
        module.ptr(input_ty);
        let function_result = module.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            input_ty,
            Some(Attr::ReadNone),
            false,
        );
        let operation = module.i32(96);
        let x = module.call(head, function_result, vec![operation]);
        let vt = module.func_ty(i1, vec![i32t, i1]);
        module.ptr(vt);
        let any = form == Form::AnyVote;
        let vote = module.function(
            if any {
                "dx.op.waveAnyTrue"
            } else {
                "dx.op.waveAllTrue"
            },
            vt,
            Some(Attr::NoUnwind),
            false,
        );
        let code = module.i32(if any { 113 } else { 114 });
        let z = module.i32(0);
        let bit_mask = module.i32(if form == Form::Unbounded { 127 } else { 7 });
        let raw_value = module.bin(head, Bin::And, x, bit_mask);
        let cmp_result = module.cmp(head, pred::NE, x, z);
        let result = module.cmp(head, pred::NE, x, bit_mask);
        let active = module.bin(head, Bin::And, cmp_result, result);
        let lookup_key = module.select(head, active, raw_value, z);
        let array = module.array(1, i32t);
        let lds = module.global("output", array, 3);
        let pointer = module.element(head, lds, z);
        let mut current = head;
        let mut pairs = Vec::new();
        let mut value = z;
        let mut matched = module.bool(false);
        for this_index in 1..=7 {
            let ck = module.i32(this_index);
            let bit_pattern = module.i32(0x8000_0000 + this_index);
            let index = if form == Form::DifferentKey && this_index == 5 {
                x
            } else if form == Form::Inactive {
                raw_value
            } else {
                lookup_key
            };
            let eq = module.cmp(current, pred::EQ, index, ck);
            value = module.select(current, eq, bit_pattern, value);
            if form == Form::Write && this_index == 3 {
                module.store(current, pointer, value);
            }
            if this_index == 7 {
                break;
            }
            let yes = module.bool(true);
            matched = module.select(current, eq, yes, matched);
            let call_result = module.call(current, vote, vec![code, matched]);
            let exit = module.new_block();
            let following = module.new_block();
            module.terminate(current, Term::CondBr(call_result, exit, following));
            module.terminate(exit, Term::Br(join));
            pairs.push((
                if this_index == 3 && form == Form::WrongExit {
                    z
                } else {
                    value
                },
                exit,
            ));
            current = following;
        }
        pairs.push((value, current));
        module.terminate(current, Term::Br(join));
        let phi = module.phi(join, i32t);
        module.set_phi(phi, pairs);
        module.store(join, pointer, phi);
        module.terminate(join, Term::Ret);
        module
    }

    #[test]
    fn vote_lut_checks_every_early_exit_and_the_continuation() {
        let mut cascade_result = cascade(Form::Valid);
        assert!(cascade_result.fold_vote_lut());
        let initial = cascade_result
            .globals
            .iter()
            .find_map(|global| global.init)
            .unwrap();
        let Const::Aggregate(elements) = &cascade_result.consts[initial as usize].1 else {
            panic!()
        };
        let values: Vec<_> = elements
            .iter()
            .map(|&element| cascade_result.int_k(V::Const(element)).unwrap().1)
            .collect();
        assert_eq!(
            values,
            [
                0, 0x80000001, 0x80000002, 0x80000003, 0x80000004, 0x80000005, 0x80000006,
                0x80000007
            ]
        );
        assert_eq!(
            cascade_result
                .reached()
                .into_iter()
                .filter(|&item| item)
                .count(),
            2
        );
        cascade_result.write();
    }

    #[test]
    fn vote_lut_rejects_unproved_masks_votes_and_side_effects() {
        for form in [
            Form::WrongExit,
            Form::AnyVote,
            Form::Write,
            Form::Unbounded,
            Form::DifferentKey,
            Form::Inactive,
        ] {
            let mut cascade_result = cascade(form);
            assert!(!cascade_result.fold_vote_lut());
            assert!(
                cascade_result
                    .globals
                    .iter()
                    .all(|global| global.init.is_none())
            );
        }
    }
}
