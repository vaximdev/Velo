use super::super::map_operands;
use super::bounded_loops::BoundedLoop;
use super::pressure::{immediate_dominators, reverse_postorder};
use super::*;

#[derive(Clone, Copy)]
struct GuardEdge {
    block: usize,
    cond: V,
    abort: usize,
    stay: usize,
    abort_taken: bool,
}

#[derive(Clone, Copy)]
enum Site {
    Inst(u32),
    Incoming(u32, usize),
    Cond(usize),
}

impl Module {
    /// Redirects every `LOOP_LIMIT` guard branch into a bare `ret` (or `discard; ret`) block to its
    /// loop's post-loop merge, so a tripped guard reconverges the wave instead of leaving the program.
    pub(crate) fn break_loop_guard_aborts(&mut self) -> bool {
        if self.blocks.is_empty() || self.loop_limit_guards.is_empty() {
            return false;
        }
        let guards: HashSet<u32> = self.loop_limit_guards.iter().copied().collect();
        let mut skipped: HashSet<usize> = HashSet::default();
        let mut modified = false;
        for _ in 0..self.blocks.len() {
            let abort: Vec<bool> = (0..self.blocks.len())
                .map(|index| self.is_pure_abort(index))
                .collect();
            if !(0..self.blocks.len())
                .any(|index| self.guard_edge(index, &guards, &abort).is_some())
            {
                break;
            }
            let tree = self.dominator_tree();
            if !self.is_reducible_cfg(&tree) {
                break;
            }
            let mut loops = self.collect_natural_loops(&tree);
            loops.sort_by_key(|lp| (lp.size, lp.header));
            let edges: Vec<GuardEdge> = tree
                .order
                .iter()
                .filter_map(|&this_order| self.guard_edge(this_order, &guards, &abort))
                .collect();
            let cut: HashSet<(usize, usize)> =
                edges.iter().map(|edge| (edge.block, edge.abort)).collect();
            let holder = |this_guard_edge: &GuardEdge| {
                loops.iter().position(|lp| {
                    lp.in_loop[this_guard_edge.block] && lp.in_loop[this_guard_edge.stay]
                })
            };
            let picked = loops
                .iter()
                .enumerate()
                .filter(|(_, lp)| !skipped.contains(&lp.header))
                .find_map(|(index, _)| {
                    let owned: Vec<GuardEdge> = edges
                        .iter()
                        .filter(|edge| holder(edge) == Some(index))
                        .copied()
                        .collect();
                    (!owned.is_empty()).then_some((index, owned))
                });
            let Some((location, owned)) = picked else {
                break;
            };
            if self.break_guarded_loop(&tree, &loops, &loops[location], &owned, &cut, &abort) {
                modified = true;
            } else {
                skipped.insert(loops[location].header);
            }
        }
        modified
    }

    fn is_pure_abort(&self, number: usize) -> bool {
        let blk = &self.blocks[number];
        if !blk.phis.is_empty() || !matches!(blk.term, Some(Term::Ret)) {
            return false;
        }
        match *blk.body.as_slice() {
            [] => true,
            [identifier] => self.call_args(V::Inst(identifier), "dx.op.discard").is_some_and(|args| {
                matches!(args, &[op, kill] if self.int_k(op) == Some((32, 82)) && self.int_k(kill) == Some((1, 1)))
            }),
            _ => false,
        }
    }

    fn guard_edge(
        &self,
        number: usize,
        guards: &HashSet<u32>,
        abort: &[bool],
    ) -> Option<GuardEdge> {
        let Some(Term::CondBr(condition @ V::Inst(cid), t, f)) = self.blocks[number].term else {
            return None;
        };
        if !guards.contains(&cid) {
            return None;
        }
        match (abort[t], abort[f]) {
            (true, false) => Some(GuardEdge {
                block: number,
                cond: condition,
                abort: t,
                stay: f,
                abort_taken: true,
            }),
            (false, true) => Some(GuardEdge {
                block: number,
                cond: condition,
                abort: f,
                stay: t,
                abort_taken: false,
            }),
            _ => None,
        }
    }

    fn break_guarded_loop(
        &mut self,
        tree: &Tree,
        loops: &[BoundedLoop],
        bounded_loop: &BoundedLoop,
        owned: &[GuardEdge],
        cut: &HashSet<(usize, usize)>,
        abort: &[bool],
    ) -> bool {
        let mut exits: Vec<usize> = Vec::new();
        for &item in tree
            .order
            .iter()
            .filter(|&&this_order| bounded_loop.in_loop[this_order])
        {
            for &this_item in successors(self.blocks[item].term).iter() {
                if !bounded_loop.in_loop[this_item]
                    && !cut.contains(&(item, this_item))
                    && !exits.contains(&this_item)
                {
                    exits.push(this_item);
                }
            }
        }
        exits.sort_by_key(|&exit| tree.rpo[exit]);
        let Some(&first) = exits.first() else {
            return false;
        };
        let target = if exits.len() == 1 {
            first
        } else {
            let ipdom = self.post_dominators_without(tree, cut);
            common_post_dominator(&ipdom, &exits)
                .filter(|&item| !bounded_loop.in_loop[item] && !abort[item])
                .or_else(|| exits.iter().copied().find(|&exit| !abort[exit]))
                .unwrap_or(first)
        };
        if owned.iter().any(|this_owned| this_owned.abort == target)
            || tree.dominates(target, bounded_loop.header)
            || loops.iter().any(|this_loops| {
                this_loops.in_loop[target]
                    && target != this_loops.header
                    && !this_loops.in_loop[bounded_loop.header]
            })
        {
            return false;
        }

        let stored: Vec<(usize, Option<Term>)> = owned
            .iter()
            .map(|this_owned| (this_owned.block, self.blocks[this_owned.block].term))
            .collect();
        let t_break = self.new_block();
        self.terminate(t_break, Term::Br(target));
        for item in owned {
            let term = if item.abort_taken {
                Term::CondBr(item.cond, t_break, item.stay)
            } else {
                Term::CondBr(item.cond, item.stay, t_break)
            };
            self.blocks[item.block].term = Some(term);
        }
        let later = self.dominator_tree();
        let definition_block = self.build_def_block();
        let broken = self.broken_uses(tree, &later, &definition_block);
        let fallbacks: Vec<(u32, Option<V>)> = self.blocks[target]
            .phis
            .iter()
            .map(|&pid| {
                (
                    pid,
                    self.exit_fallback(
                        pid,
                        bounded_loop,
                        &exits,
                        &later,
                        &definition_block,
                        t_break,
                    ),
                )
            })
            .collect();
        let repairable = broken.iter().all(|&(item, site)| {
            later.dominates(target, self.site_block(site, &definition_block))
                && self.zero_kind(self.insts[item as usize].ty)
        });
        let phis_ok = fallbacks
            .iter()
            .all(|&(pid, item)| item.is_some() || self.zero_kind(self.insts[pid as usize].ty));
        if !repairable || !phis_ok {
            for (b, term) in stored {
                self.blocks[b].term = term;
            }
            self.blocks.pop();
            return false;
        }

        for (pid, fallback) in fallbacks {
            let this_fallback =
                fallback.unwrap_or_else(|| self.zero_of(self.insts[pid as usize].ty));
            if let Op::Phi(incoming) = &mut self.insts[pid as usize].op {
                incoming.push((this_fallback, t_break));
            }
        }
        let mut definitions: Vec<u32> = broken.iter().map(|&(item, _)| item).collect();
        definitions.sort_unstable();
        definitions.dedup();
        for definition in definitions {
            let type_id = self.insts[definition as usize].ty;
            let zero = self.zero_of(type_id);
            let repair = self.phi(target, type_id);
            let db = definition_block[definition as usize];
            let incoming = later.preds[target]
                .iter()
                .map(|&predicate| {
                    let v = if predicate != t_break && later.dominates(db, predicate) {
                        V::Inst(definition)
                    } else if predicate != t_break && later.dominates(target, predicate) {
                        repair
                    } else {
                        zero
                    };
                    (v, predicate)
                })
                .collect();
            self.set_phi(repair, incoming);
            for &(_, site) in broken.iter().filter(|&&(bd, _)| bd == definition) {
                self.rewrite_use(site, V::Inst(definition), repair);
            }
        }
        true
    }

    fn post_dominators_without(&self, tree: &Tree, cut: &HashSet<(usize, usize)>) -> Vec<usize> {
        let exit = self.blocks.len();
        let mut reverse = vec![Vec::new(); exit + 1];
        let mut forward = vec![Vec::new(); exit + 1];
        for &item in &tree.order {
            for &this_item in successors(self.blocks[item].term)
                .iter()
                .filter(|&&this_item| !cut.contains(&(item, this_item)))
            {
                reverse[this_item].push(item);
                forward[item].push(this_item);
            }
            if forward[item].is_empty() {
                reverse[exit].push(item);
                forward[item].push(exit);
            }
        }
        let mut visited = vec![false; exit + 1];
        let mut order = reverse_postorder(&reverse, exit, &mut visited);
        let stuck: Vec<usize> = tree
            .order
            .iter()
            .copied()
            .filter(|&this_order| !visited[this_order])
            .collect();
        if !stuck.is_empty() {
            for item in stuck {
                reverse[exit].push(item);
                forward[item].push(exit);
            }
            visited.fill(false);
            order = reverse_postorder(&reverse, exit, &mut visited);
        }
        immediate_dominators(&order, &forward)
    }

    fn broken_uses(
        &self,
        earlier: &Tree,
        later: &Tree,
        definition_block: &[usize],
    ) -> Vec<(u32, Site)> {
        let mut broken = Vec::new();
        let mut check = |v: V, location: usize, site: Site| {
            let V::Inst(instruction) = v else { return };
            let db = definition_block[instruction as usize];
            if db != usize::MAX && earlier.dominates(db, location) && !later.dominates(db, location)
            {
                broken.push((instruction, site));
            }
        };
        for &item in &later.order {
            let block = &self.blocks[item];
            for &identifier in &block.phis {
                if let Op::Phi(incoming) = &self.insts[identifier as usize].op {
                    for &(this_item, inner_item) in incoming {
                        check(
                            this_item,
                            inner_item,
                            Site::Incoming(identifier, inner_item),
                        );
                    }
                }
            }
            for &identifier in &block.body {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    check(v, item, Site::Inst(identifier))
                });
            }
            if let Some(Term::CondBr(c, _, _)) = block.term {
                check(c, item, Site::Cond(item));
            }
        }
        broken
    }

    fn site_block(&self, site: Site, definition_block: &[usize]) -> usize {
        match site {
            Site::Inst(instruction) => definition_block[instruction as usize],
            Site::Incoming(_, q) | Site::Cond(q) => q,
        }
    }

    fn rewrite_use(&mut self, site: Site, previous: V, updated: V) {
        match site {
            Site::Inst(instruction) => {
                map_operands(&mut self.insts[instruction as usize].op, |v| {
                    if *v == previous {
                        *v = updated;
                    }
                })
            }
            Site::Incoming(phi, q) => {
                if let Op::Phi(incoming) = &mut self.insts[phi as usize].op {
                    for (v, origin) in incoming.iter_mut() {
                        if *origin == q && *v == previous {
                            *v = updated;
                        }
                    }
                }
            }
            Site::Cond(condition) => {
                if let Some(Term::CondBr(c, _, _)) = &mut self.blocks[condition].term
                    && *c == previous
                {
                    *c = updated;
                }
            }
        }
    }

    fn exit_fallback(
        &self,
        pid: u32,
        bounded_loop: &BoundedLoop,
        exits: &[usize],
        later: &Tree,
        definition_block: &[usize],
        t_break: usize,
    ) -> Option<V> {
        let Op::Phi(incoming) = &self.insts[pid as usize].op else {
            return None;
        };
        let usable = |v: V| match v {
            V::Inst(instruction) => {
                let db = definition_block[instruction as usize];
                db != usize::MAX && later.dominates(db, t_break)
            }
            V::Const(i) => !matches!(self.consts[i as usize].1, Const::Undef),
            _ => true,
        };
        let from_loop = |number: usize| bounded_loop.in_loop[number] || exits.contains(&number);
        incoming
            .iter()
            .find(|&&(item, this_item)| from_loop(this_item) && usable(item))
            .or_else(|| incoming.iter().find(|&&(item, _)| usable(item)))
            .map(|&(item, _)| item)
    }

    fn zero_kind(&self, ty: Ty) -> bool {
        matches!(
            self.types[ty.0 as usize],
            TypeDef::Int(_) | TypeDef::Float | TypeDef::Half
        )
    }

    fn zero_of(&mut self, type_id: Ty) -> V {
        let zero = match self.types[type_id.0 as usize] {
            TypeDef::Float => Const::Float(0),
            TypeDef::Half => Const::Half(0),
            _ => Const::Int(0),
        };
        self.constant(type_id, zero)
    }
}

fn common_post_dominator(ipdom: &[usize], blocks: &[usize]) -> Option<usize> {
    let exit = ipdom.len() - 1;
    let climb = |mut x: usize, enabled: &[bool]| -> Option<usize> {
        loop {
            if enabled[x] {
                return Some(x);
            }
            let up = ipdom[x];
            if up == usize::MAX || up == x {
                return None;
            }
            x = up;
        }
    };
    let mut common = *blocks.first()?;
    for &item in &blocks[1..] {
        let mut enabled = vec![false; ipdom.len()];
        let mut x = common;
        loop {
            enabled[x] = true;
            let up = ipdom[x];
            if up == usize::MAX || up == x {
                break;
            }
            x = up;
        }
        common = climb(item, &enabled)?;
    }
    (common != exit).then_some(common)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::shader::Shader;

    fn guard(module: &mut Module, block: usize, total: V, limit: u32) -> V {
        let single = module.i32(1);
        let following = module.bin(block, Bin::Add, total, single);
        let cap = module.i32(limit);
        let succeeded = module.cmp(block, pred::IULT, following, cap);
        module.mark_loop_limit_guard(succeeded);
        following
    }

    fn guard_cond(module: &Module, block: usize) -> V {
        let Some(Term::CondBr(c, _, _)) = module.blocks[block].term else {
            panic!("guard latch")
        };
        c
    }

    fn other_arm(module: &Module, block: usize, stay: usize) -> usize {
        let Some(Term::CondBr(_, t, f)) = module.blocks[block].term else {
            panic!("conditional")
        };
        assert!(t == stay || f == stay);
        if t == stay { f } else { t }
    }

    fn discard_abort(shader: &mut Shader) -> usize {
        let abort = shader.m.new_block();
        let kill = shader.m.bool(true);
        shader.op(abort, "discard", Attr::NoUnwind, shader.t.void, 82, &[kill]);
        shader.m.terminate(abort, Term::Ret);
        abort
    }

    fn reached(module: &Module, number: usize) -> bool {
        module.dominator_tree().order.contains(&number)
    }

    #[test]
    fn breaks_unfoldable_single_exit_ps_discard_abort_to_merge() {
        let mut shader = Shader::new(true);
        shader.m.set_pixel(true);
        let record = shader.entry;
        let abort = discard_abort(&mut shader);
        let m = &mut shader.m;
        let [head, split, l1, l2, merge] = std::array::from_fn(|_| m.new_block());
        let type_id = m.int(32);
        let z = m.i32(0);
        let seven = m.i32(7);
        let three = m.i32(3);
        m.terminate(record, Term::Br(head));
        let w = m.phi(head, type_id);
        let finished = m.cmp(head, pred::IUGE, w, seven);
        m.terminate(head, Term::CondBr(finished, merge, split));
        let choice = m.cmp(split, pred::EQ, w, three);
        m.terminate(split, Term::CondBr(choice, l1, l2));
        let t1 = guard(m, l1, w, 128);
        let ok1 = V::Inst(m.loop_limit_guards[0]);
        m.terminate(l1, Term::CondBr(ok1, head, abort));
        let t2 = guard(m, l2, w, 128);
        let ok2 = V::Inst(m.loop_limit_guards[1]);
        m.terminate(l2, Term::CondBr(ok2, head, abort));
        m.set_phi(w, vec![(z, record), (t1, l1), (t2, l2)]);
        m.terminate(merge, Term::Ret);
        m.verify().expect("valid before");

        assert!(m.break_loop_guard_aborts());
        m.verify().expect("valid after");
        let t_break = other_arm(m, l1, head);
        assert_eq!(other_arm(m, l2, head), t_break);
        assert!(matches!(m.blocks[t_break].term, Some(Term::Br(to)) if to == merge));
        assert!(!reached(m, abort));
        assert_eq!(m.loop_limit_guards.len(), 2);
        assert!(!m.break_loop_guard_aborts());
    }

    #[test]
    fn breaks_multi_exit_unfoldable_loop_to_cpdom_and_updates_phi() {
        let mut m = Module::default();
        let [record, head, content, latch, x1, x2, join, abort] =
            std::array::from_fn(|_| m.new_block());
        let type_id = m.int(32);
        let z = m.i32(0);
        let [four, five, seven, nine] = [4, 5, 7, 9].map(|item| m.i32(item));
        m.terminate(record, Term::Br(head));
        let w = m.phi(head, type_id);
        let hv = m.bin(head, Bin::Add, w, five);
        let c1 = m.cmp(head, pred::IUGE, w, nine);
        m.terminate(head, Term::CondBr(c1, x1, content));
        let c2 = m.cmp(content, pred::EQ, w, four);
        m.terminate(content, Term::CondBr(c2, x2, latch));
        let guard_result = guard(&mut m, latch, w, 4096);
        let succeeded = V::Inst(m.loop_limit_guards[0]);
        m.terminate(latch, Term::CondBr(succeeded, head, abort));
        m.set_phi(w, vec![(z, record), (guard_result, latch)]);
        m.terminate(x1, Term::Br(join));
        let v2 = m.bin(x2, Bin::Add, w, seven);
        m.terminate(x2, Term::Br(join));
        let phi_result = m.phi(join, type_id);
        m.set_phi(phi_result, vec![(v2, x2), (hv, x1)]);
        m.terminate(join, Term::Ret);
        m.terminate(abort, Term::Ret);
        m.verify().expect("valid before");

        assert!(m.break_loop_guard_aborts());
        m.verify().expect("valid after");
        let t_break = other_arm(&m, latch, head);
        assert!(matches!(m.blocks[t_break].term, Some(Term::Br(to)) if to == join));
        let V::Inst(pid) = phi_result else {
            unreachable!()
        };
        let Op::Phi(incoming) = &m.insts[pid as usize].op else {
            panic!("phi")
        };
        assert!(incoming.contains(&(hv, t_break)), "{incoming:?}");
        assert!(!reached(&m, abort));
    }

    #[test]
    fn repairs_non_dominating_ssa_def_used_after_loop_exit() {
        let mut m = Module::default();
        let [record, head, test, l1, l2, output, abort] = std::array::from_fn(|_| m.new_block());
        let type_id = m.int(32);
        let z = m.i32(0);
        let [two, eleven, twenty] = [2, 11, 20].map(|item| m.i32(item));
        m.terminate(record, Term::Br(head));
        let w = m.phi(head, type_id);
        let side = m.cmp(head, pred::EQ, w, two);
        m.terminate(head, Term::CondBr(side, l2, test));
        let bin_result = m.bin(test, Bin::Add, w, eleven);
        let cmp_result = m.cmp(test, pred::IUGE, bin_result, twenty);
        m.terminate(test, Term::CondBr(cmp_result, output, l1));
        let t1 = guard(&mut m, l1, w, 4096);
        let ok1 = V::Inst(m.loop_limit_guards[0]);
        m.terminate(l1, Term::CondBr(ok1, head, abort));
        let t2 = guard(&mut m, l2, w, 4096);
        let ok2 = V::Inst(m.loop_limit_guards[1]);
        m.terminate(l2, Term::CondBr(ok2, head, abort));
        m.set_phi(w, vec![(z, record), (t1, l1), (t2, l2)]);
        let result = m.bin(output, Bin::Mul, bin_result, bin_result);
        m.terminate(output, Term::Ret);
        m.terminate(abort, Term::Ret);
        m.verify().expect("valid before");

        assert!(m.break_loop_guard_aborts());
        m.verify().expect("valid after");
        let t_break = other_arm(&m, l2, head);
        assert_eq!(other_arm(&m, l1, head), t_break);
        assert_eq!(m.blocks[output].phis.len(), 1);
        let repair = V::Inst(m.blocks[output].phis[0]);
        let Op::Phi(incoming) = &m.insts[m.blocks[output].phis[0] as usize].op else {
            panic!("phi")
        };
        assert!(
            incoming.contains(&(bin_result, test)) && incoming.contains(&(z, t_break)),
            "{incoming:?}"
        );
        let V::Inst(rid) = result else { unreachable!() };
        assert!(
            matches!(m.insts[rid as usize].op, Op::Bin(Bin::Mul, a, b, _) if a == repair && b == repair)
        );
    }

    #[test]
    fn nested_unfoldable_loops_break_inner_to_outer_and_outer_to_post() {
        let mut m = Module::default();
        let [record, oh, ih, il, after_inner, ol, post, abort] =
            std::array::from_fn(|_| m.new_block());
        let type_id = m.int(32);
        let z = m.i32(0);
        let [five, six] = [5, 6].map(|item| m.i32(item));
        m.terminate(record, Term::Br(oh));
        let ow = m.phi(oh, type_id);
        let oc = m.cmp(oh, pred::IUGE, ow, five);
        m.terminate(oh, Term::CondBr(oc, post, ih));
        let iw = m.phi(ih, type_id);
        let ic = m.cmp(ih, pred::IUGE, iw, six);
        m.terminate(ih, Term::CondBr(ic, after_inner, il));
        let it = guard(&mut m, il, iw, 4096);
        let iok = V::Inst(m.loop_limit_guards[0]);
        m.terminate(il, Term::CondBr(iok, ih, abort));
        m.set_phi(iw, vec![(z, oh), (it, il)]);
        m.terminate(after_inner, Term::Br(ol));
        let ot = guard(&mut m, ol, ow, 4096);
        let ook = V::Inst(m.loop_limit_guards[1]);
        m.terminate(ol, Term::CondBr(ook, oh, abort));
        m.set_phi(ow, vec![(z, record), (ot, ol)]);
        m.terminate(post, Term::Ret);
        m.terminate(abort, Term::Ret);
        m.verify().expect("valid before");

        assert!(m.break_loop_guard_aborts());
        m.verify().expect("valid after");
        let inner_break = other_arm(&m, il, ih);
        let outer_break = other_arm(&m, ol, oh);
        assert!(matches!(m.blocks[inner_break].term, Some(Term::Br(to)) if to == after_inner));
        assert!(matches!(m.blocks[outer_break].term, Some(Term::Br(to)) if to == post));
        assert!(!reached(&m, abort));
    }

    #[test]
    fn preserves_real_shader_discard_sharing_abort_block() {
        let mut shader = Shader::new(true);
        shader.m.set_pixel(true);
        let record = shader.entry;
        let abort = discard_abort(&mut shader);
        let m = &mut shader.m;
        let [head, test, latch, merge] = std::array::from_fn(|_| m.new_block());
        let type_id = m.int(32);
        let z = m.i32(0);
        let [three, nine] = [3, 9].map(|item| m.i32(item));
        m.terminate(record, Term::Br(head));
        let w = m.phi(head, type_id);
        let kill = m.cmp(head, pred::EQ, w, three);
        m.terminate(head, Term::CondBr(kill, abort, test));
        let cmp_result = m.cmp(test, pred::IUGE, w, nine);
        m.terminate(test, Term::CondBr(cmp_result, merge, latch));
        let guard_result = guard(m, latch, w, 128);
        let succeeded = V::Inst(m.loop_limit_guards[0]);
        m.terminate(latch, Term::CondBr(succeeded, head, abort));
        m.set_phi(w, vec![(z, record), (guard_result, latch)]);
        m.terminate(merge, Term::Ret);
        m.verify().expect("valid before");

        assert!(m.break_loop_guard_aborts());
        m.verify().expect("valid after");
        assert!(
            matches!(m.blocks[head].term, Some(Term::CondBr(k, a, b)) if k == kill && a == abort && b == test)
        );
        let t_break = other_arm(m, latch, head);
        assert_ne!(t_break, abort);
        assert!(matches!(m.blocks[t_break].term, Some(Term::Br(to)) if to == merge));
        assert!(reached(m, abort));
        assert_eq!(guard_cond(m, latch), succeeded);
    }

    #[test]
    fn infinite_loop_with_zero_natural_exits_fails_closed() {
        let mut m = Module::default();
        let [record, head, abort] = std::array::from_fn(|_| m.new_block());
        let type_id = m.int(32);
        let z = m.i32(0);
        m.terminate(record, Term::Br(head));
        let w = m.phi(head, type_id);
        let guard_result = guard(&mut m, head, w, 4096);
        let ok = V::Inst(m.loop_limit_guards[0]);
        m.terminate(head, Term::CondBr(ok, head, abort));
        m.set_phi(w, vec![(z, record), (guard_result, head)]);
        m.terminate(abort, Term::Ret);
        m.verify().expect("valid before");
        let blocks = m.blocks.len();

        assert!(!m.break_loop_guard_aborts());
        m.verify().expect("valid after");
        assert_eq!(m.blocks.len(), blocks);
        assert!(
            matches!(m.blocks[head].term, Some(Term::CondBr(c, s, a)) if c == ok && s == head && a == abort)
        );
    }
}
