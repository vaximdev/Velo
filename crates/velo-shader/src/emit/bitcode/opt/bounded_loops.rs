//! Provably bounded single-latch natural loop guard elimination (BOUNDED_LOOPS).
//! Ported from Native-Runtime-AMD (xlate/src/emit/bitcode/opt.rs).

use super::*;
use crate::det::{HashMap, HashSet};

pub(super) struct BoundedLoop {
    pub(super) header: usize,
    pub(super) latches: Vec<usize>,
    pub(super) in_loop: Vec<bool>,
    pub(super) size: usize,
}

#[derive(Clone)]
enum VerifiedLatchGuard {
    Masked {
        latch: usize,
        real_cond: V,
        stay_true: bool,
        exit: usize,
        limit: u32,
    },
    Direct {
        latch: usize,
        abort: usize,
        limit: u32,
    },
    Folded {
        guards: Vec<(u32, bool)>,
        limit: u32,
    },
}

impl VerifiedLatchGuard {
    fn limit(&self) -> u32 {
        match *self {
            Self::Masked { limit, .. }
            | Self::Direct { limit, .. }
            | Self::Folded { limit, .. } => limit,
        }
    }
}

/// How `prove_single_latch_bound` inspects a loop latch's own terminator.
#[derive(Clone, Copy)]
enum LatchCond {
    /// Inspect `self.blocks[latch].term` as-is.
    #[allow(dead_code)]
    UseBlockTerm,
    /// Inspect the unmasked real exit condition extracted from `VerifiedLatchGuard::Masked`.
    Override(V, bool),
    /// Skip the latch's own terminator (used by `VerifiedLatchGuard::Direct`, whose `CondBr` is
    /// the synthetic `LOOP_LIMIT` guard being evaluated for removal).
    Skip,
}

fn invert_int_pred(number: u8) -> Option<u8> {
    Some(match number {
        pred::EQ => pred::NE,
        pred::NE => pred::EQ,
        pred::IULT => pred::IUGE,
        pred::IUGE => pred::IULT,
        pred::IULE => pred::IUGT,
        pred::IUGT => pred::IULE,
        pred::SLT => pred::SGE,
        pred::SGE => pred::SLT,
        pred::SLE => pred::SGT,
        pred::SGT => pred::SLE,
        _ => return None,
    })
}

fn swap_int_pred(number: u8) -> Option<u8> {
    Some(match number {
        pred::EQ => pred::EQ,
        pred::NE => pred::NE,
        pred::IULT => pred::IUGT,
        pred::IUGT => pred::IULT,
        pred::IULE => pred::IUGE,
        pred::IUGE => pred::IULE,
        pred::SLT => pred::SGT,
        pred::SGT => pred::SLT,
        pred::SLE => pred::SGE,
        pred::SGE => pred::SLE,
        _ => return None,
    })
}

fn eval_i32_cmp(number: u8, lhs: u32, rhs: u32) -> bool {
    match number {
        pred::EQ => lhs == rhs,
        pred::NE => lhs != rhs,
        pred::IULT => lhs < rhs,
        pred::IULE => lhs <= rhs,
        pred::IUGT => lhs > rhs,
        pred::IUGE => lhs >= rhs,
        pred::SLT => (lhs as i32) < (rhs as i32),
        pred::SLE => (lhs as i32) <= (rhs as i32),
        pred::SGT => (lhs as i32) > (rhs as i32),
        pred::SGE => (lhs as i32) >= (rhs as i32),
        _ => true,
    }
}

fn invert_float_pred(number: u8) -> Option<u8> {
    Some(match number {
        pred::FALSE => pred::TRUE,
        pred::TRUE => pred::FALSE,
        pred::OEQ => pred::UNE,
        pred::UNE => pred::OEQ,
        pred::OGT => pred::ULE,
        pred::ULE => pred::OGT,
        pred::OGE => pred::ULT,
        pred::ULT => pred::OGE,
        pred::OLT => pred::UGE,
        pred::UGE => pred::OLT,
        pred::OLE => pred::UGT,
        pred::UGT => pred::OLE,
        pred::ONE => pred::UEQ,
        pred::UEQ => pred::ONE,
        pred::ORD => pred::UNO,
        pred::UNO => pred::ORD,
        _ => return None,
    })
}

fn swap_float_pred(number: u8) -> Option<u8> {
    Some(match number {
        pred::FALSE => pred::FALSE,
        pred::TRUE => pred::TRUE,
        pred::OEQ => pred::OEQ,
        pred::ONE => pred::ONE,
        pred::ORD => pred::ORD,
        pred::UNO => pred::UNO,
        pred::UEQ => pred::UEQ,
        pred::UNE => pred::UNE,
        pred::OGT => pred::OLT,
        pred::OLT => pred::OGT,
        pred::OGE => pred::OLE,
        pred::OLE => pred::OGE,
        pred::UGT => pred::ULT,
        pred::ULT => pred::UGT,
        pred::UGE => pred::ULE,
        pred::ULE => pred::UGE,
        _ => return None,
    })
}

fn is_normal_or_zero_f32(x: f32) -> bool {
    x.is_finite() && (x == 0.0 || x.abs() >= f32::MIN_POSITIVE)
}

fn eval_f32_cmp_finite(number: u8, lhs: f32, rhs: f32) -> bool {
    match number {
        pred::FALSE | pred::UNO => false,
        pred::TRUE | pred::ORD => true,
        pred::OEQ | pred::UEQ => lhs == rhs,
        pred::ONE | pred::UNE => lhs != rhs,
        pred::OGT | pred::UGT => lhs > rhs,
        pred::OGE | pred::UGE => lhs >= rhs,
        pred::OLT | pred::ULT => lhs < rhs,
        pred::OLE | pred::ULE => lhs <= rhs,
        _ => true,
    }
}

impl Module {
    /// Returns true iff removing all dominator back edges `(u -> v)` (`dominates(idom, v, u)`)
    /// leaves an acyclic graph (Hecht–Ullman reducibility criterion).
    pub(super) fn is_reducible_cfg(&self, tree: &Tree) -> bool {
        let block_count = self.blocks.len();
        let mut color = vec![0u8; block_count]; // 0 = unvisited, 1 = on stack, 2 = done
        let mut stack: Vec<(usize, usize)> = Vec::new();
        for &begin in &tree.order {
            if color[begin] != 0 {
                continue;
            }
            color[begin] = 1;
            stack.push((begin, 0));
            while let Some((b, index)) = stack.last_mut() {
                let u = *b;
                let succs = successors(self.blocks[u].term);
                if *index < succs.len() {
                    let succ = succs[*index];
                    *index += 1;
                    if dominates(&tree.idom, succ, u) {
                        continue; // natural-loop back edge
                    }
                    match color[succ] {
                        0 => {
                            color[succ] = 1;
                            stack.push((succ, 0));
                        }
                        1 => return false, // non-back-edge cycle => irreducible CFG
                        _ => {}
                    }
                } else {
                    color[u] = 2;
                    stack.pop();
                }
            }
        }
        true
    }

    pub(super) fn build_def_block(&self) -> Vec<usize> {
        let mut definition_block = vec![usize::MAX; self.insts.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            for &identifier in block.phis.iter().chain(&block.body) {
                definition_block[identifier as usize] = index;
            }
        }
        definition_block
    }

    pub(super) fn collect_natural_loops(&self, tree: &Tree) -> Vec<BoundedLoop> {
        let mut latches_by_header: HashMap<usize, Vec<usize>> = HashMap::default();
        for &item in &tree.order {
            for &this_item in successors(self.blocks[item].term).iter() {
                if dominates(&tree.idom, this_item, item) {
                    let or_default_result = latches_by_header.entry(this_item).or_default();
                    if !or_default_result.contains(&item) {
                        or_default_result.push(item);
                    }
                }
            }
        }
        let n_blocks = self.blocks.len();
        let mut loops: Vec<BoundedLoop> = Vec::with_capacity(latches_by_header.len());
        let mut headers: Vec<usize> = latches_by_header.keys().copied().collect();
        headers.sort_unstable();
        for header in headers {
            let latches = latches_by_header.remove(&header).unwrap();
            let mut in_loop = vec![false; n_blocks];
            in_loop[header] = true;
            let mut workload = Vec::new();
            for &latch in &latches {
                if !in_loop[latch] {
                    in_loop[latch] = true;
                    workload.push(latch);
                }
            }
            while let Some(b) = workload.pop() {
                for &item in &tree.preds[b] {
                    if !in_loop[item] {
                        in_loop[item] = true;
                        workload.push(item);
                    }
                }
            }
            let size = in_loop.iter().filter(|&&this_in_loop| this_in_loop).count();
            loops.push(BoundedLoop {
                header,
                latches,
                in_loop,
                size,
            });
        }
        loops
    }

    /// Verifies directly in the live DXIL `Module` that `lp` has a `Tag::Counter` phi initialized
    /// to `0` on every entry edge, incremented by `+1` in every latch, and checked (`next <u limit`)
    /// on every back edge into `lp.header`. Returns the verified per-latch guards and max `limit`.
    fn verify_tag_counter_guard(
        &self,
        lp: &BoundedLoop,
        reached: &[bool],
        tree: &Tree,
        definition_block: &[usize],
    ) -> Option<(u32, Vec<VerifiedLatchGuard>, Vec<u32>)> {
        let header = lp.header;
        for &phi_id in &self.blocks[header].phis {
            if self.int_bits(self.insts[phi_id as usize].ty) != Some(32) {
                continue;
            }
            let Op::Phi(incoming) = &self.insts[phi_id as usize].op else {
                continue;
            };
            let mut latch_next: HashMap<usize, u32> = HashMap::default();
            let mut ok_phi = true;
            for &(value, predicate) in incoming {
                if !reached[predicate] {
                    continue;
                }
                if lp.in_loop[predicate] {
                    if !lp.latches.contains(&predicate) {
                        ok_phi = false;
                        break;
                    }
                    let V::Inst(next_id) = value else {
                        ok_phi = false;
                        break;
                    };
                    let nb = definition_block[next_id as usize];
                    if nb == usize::MAX || !lp.in_loop[nb] || !dominates(&tree.idom, nb, predicate)
                    {
                        ok_phi = false;
                        break;
                    }
                    let is_inc = match self.insts[next_id as usize].op {
                        Op::Bin(Bin::Add, left, right, _) => {
                            (left == V::Inst(phi_id) && self.int_k(right) == Some((32, 1)))
                                || (right == V::Inst(phi_id) && self.int_k(left) == Some((32, 1)))
                        }
                        _ => false,
                    };
                    if !is_inc || latch_next.insert(predicate, next_id).is_some() {
                        ok_phi = false;
                        break;
                    }
                } else if self.int_k(value) != Some((32, 0)) {
                    ok_phi = false;
                    break;
                }
            }
            if !ok_phi || latch_next.len() != lp.latches.len() {
                continue;
            }
            if lp.latches.len() == 1
                && matches!(self.blocks[lp.latches[0]].term, Some(Term::Br(h)) if h == header)
                && let Some(located) = self.verify_folded_counter_guard(
                    lp,
                    phi_id,
                    latch_next[&lp.latches[0]],
                    reached,
                    tree,
                    definition_block,
                )
            {
                return Some(located);
            }
            let mut guards = Vec::with_capacity(lp.latches.len());
            let mut tag_ids = vec![phi_id];
            let mut maximum_limit = 0u32;
            let mut all_guarded = true;
            for &latch in &lp.latches {
                let next_id = latch_next[&latch];
                tag_ids.push(next_id);
                let Some(Term::CondBr(br_condition, t, f)) = self.blocks[latch].term else {
                    all_guarded = false;
                    break;
                };
                if t == f || (t == header) == (f == header) {
                    all_guarded = false;
                    break;
                }
                let stay_true = t == header;
                let other_succ = if stay_true { f } else { t };
                if lp.in_loop[other_succ] {
                    all_guarded = false;
                    break;
                }
                let match_cmp = |v: V| -> Option<(u32, u32)> {
                    let V::Inst(cid) = v else { return None };
                    if !self.loop_limit_guards.contains(&cid) {
                        return None;
                    }
                    let Op::Cmp(p, left, right) = self.insts[cid as usize].op else {
                        return None;
                    };
                    let lim = if stay_true {
                        if p == pred::IULT && left == V::Inst(next_id) {
                            self.int_k(right).and_then(|(bit_pattern, k)| {
                                (bit_pattern == 32).then_some(k as u32)
                            })
                        } else if p == pred::IUGT && right == V::Inst(next_id) {
                            self.int_k(left).and_then(|(bit_pattern, k)| {
                                (bit_pattern == 32).then_some(k as u32)
                            })
                        } else {
                            None
                        }
                    } else if p == pred::IUGE && left == V::Inst(next_id) {
                        self.int_k(right)
                            .and_then(|(bit_pattern, k)| (bit_pattern == 32).then_some(k as u32))
                    } else if p == pred::IULE && right == V::Inst(next_id) {
                        self.int_k(left)
                            .and_then(|(bit_pattern, k)| (bit_pattern == 32).then_some(k as u32))
                    } else {
                        None
                    };
                    lim.filter(|&this_lim| this_lim > 0)
                        .map(|this_lim| (this_lim, cid))
                };
                let parsed = if let Some((lim, cid)) = match_cmp(br_condition) {
                    tag_ids.push(cid);
                    Some(VerifiedLatchGuard::Direct {
                        latch,
                        abort: other_succ,
                        limit: lim,
                    })
                } else if let V::Inst(comb_id) = br_condition {
                    match self.insts[comb_id as usize].op {
                        Op::Bin(Bin::And, left, right, _) if stay_true => match_cmp(right)
                            .map(|(lim, cid)| (left, lim, cid))
                            .or_else(|| match_cmp(left).map(|(lim, cid)| (right, lim, cid)))
                            .map(|(real_condition, lim, cid)| {
                                tag_ids.push(cid);
                                VerifiedLatchGuard::Masked {
                                    latch,
                                    real_cond: real_condition,
                                    stay_true: true,
                                    exit: other_succ,
                                    limit: lim,
                                }
                            }),
                        Op::Bin(Bin::Or, left, right, _) if !stay_true => match_cmp(right)
                            .map(|(lim, cid)| (left, lim, cid))
                            .or_else(|| match_cmp(left).map(|(lim, cid)| (right, lim, cid)))
                            .map(|(real_condition, lim, cid)| {
                                tag_ids.push(cid);
                                VerifiedLatchGuard::Masked {
                                    latch,
                                    real_cond: real_condition,
                                    stay_true: false,
                                    exit: other_succ,
                                    limit: lim,
                                }
                            }),
                        _ => None,
                    }
                } else {
                    None
                };
                let Some(this_parsed) = parsed else {
                    all_guarded = false;
                    break;
                };
                maximum_limit = maximum_limit.max(this_parsed.limit());
                guards.push(this_parsed);
            }
            if all_guarded && maximum_limit > 0 {
                return Some((maximum_limit, guards, tag_ids));
            }
        }
        None
    }

    fn verify_folded_counter_guard(
        &self,
        bounded_loop: &BoundedLoop,
        phi_id: u32,
        next_id: u32,
        reached: &[bool],
        tree: &Tree,
        definition_block: &[usize],
    ) -> Option<(u32, Vec<VerifiedLatchGuard>, Vec<u32>)> {
        let mut cmp_guards: Vec<(u32, bool, u32)> = Vec::new();
        let mut seen_cmp: HashSet<u32> = HashSet::default();
        for &cid in &self.loop_limit_guards {
            if !seen_cmp.insert(cid) {
                continue;
            }
            let cb = *definition_block.get(cid as usize)?;
            if cb == usize::MAX || !reached[cb] || !bounded_loop.in_loop[cb] {
                continue;
            }
            let Op::Cmp(p, left, right) = self.insts[cid as usize].op else {
                continue;
            };
            let matched = if p == pred::IULT && left == V::Inst(next_id) {
                self.int_k(right).and_then(|(bit_pattern, k)| {
                    (bit_pattern == 32 && k > 0).then_some((true, k as u32))
                })
            } else if p == pred::IUGT && right == V::Inst(next_id) {
                self.int_k(left).and_then(|(bit_pattern, k)| {
                    (bit_pattern == 32 && k > 0).then_some((true, k as u32))
                })
            } else if p == pred::IUGE && left == V::Inst(next_id) {
                self.int_k(right).and_then(|(bit_pattern, k)| {
                    (bit_pattern == 32 && k > 0).then_some((false, k as u32))
                })
            } else if p == pred::IULE && right == V::Inst(next_id) {
                self.int_k(left).and_then(|(bit_pattern, k)| {
                    (bit_pattern == 32 && k > 0).then_some((false, k as u32))
                })
            } else {
                None
            };
            if let Some((is_lt, lim)) = matched {
                cmp_guards.push((cid, is_lt, lim));
            }
        }
        if cmp_guards.is_empty() {
            return None;
        }
        let cmp_ids: HashSet<u32> = cmp_guards.iter().map(|&(cid, _, _)| cid).collect();
        let mut i1_instruction_uses: HashMap<u32, Vec<(u32, usize)>> = HashMap::default();
        let mut i1_term_uses: HashMap<u32, Vec<usize>> = HashMap::default();
        for &item in &tree.order {
            let block = &self.blocks[item];
            for &identifier in block.phis.iter().chain(&block.body) {
                let mut invalid = false;
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    let V::Inst(instruction) = v else { return };
                    if instruction == phi_id && identifier != next_id {
                        invalid = true;
                    } else if instruction == next_id
                        && identifier != phi_id
                        && !cmp_ids.contains(&identifier)
                    {
                        invalid = true;
                    } else if self.int_bits(self.insts[instruction as usize].ty) == Some(1) {
                        let ob = definition_block[instruction as usize];
                        if ob != usize::MAX && bounded_loop.in_loop[ob] {
                            i1_instruction_uses
                                .entry(instruction)
                                .or_default()
                                .push((identifier, item));
                        }
                    }
                });
                if invalid {
                    return None;
                }
            }
            if let Some(Term::CondBr(V::Inst(operation), _, _)) = block.term {
                if operation == phi_id || operation == next_id {
                    return None;
                }
                if self.int_bits(self.insts[operation as usize].ty) == Some(1) {
                    let ob = definition_block[operation as usize];
                    if ob != usize::MAX && bounded_loop.in_loop[ob] {
                        i1_term_uses.entry(operation).or_default().push(item);
                    }
                }
            }
        }
        let mut guards_out = Vec::with_capacity(cmp_guards.len());
        let mut tag_ids = vec![phi_id, next_id];
        let mut minimum_limit = u32::MAX;
        for &(cid, is_lt, lim) in &cmp_guards {
            let want_bin = if is_lt { Bin::And } else { Bin::Or };
            let mut workload = vec![cid];
            let mut visited: HashSet<u32> = HashSet::default();
            visited.insert(cid);
            let mut saw_condition_br = false;
            while let Some(current) = workload.pop() {
                if let Some(uses) = i1_instruction_uses.get(&current) {
                    for &(uid, ub) in uses {
                        if !bounded_loop.in_loop[ub] {
                            return None;
                        }
                        if !matches!(self.insts[uid as usize].op, Op::Bin(bin, _, _, _) if bin == want_bin)
                        {
                            return None;
                        }
                        if visited.insert(uid) {
                            if visited.len() > 16 {
                                return None;
                            }
                            workload.push(uid);
                        }
                    }
                }
                if let Some(tblocks) = i1_term_uses.get(&current) {
                    for &tblock in tblocks {
                        if !bounded_loop.in_loop[tblock] {
                            return None;
                        }
                        let Some(Term::CondBr(_, t, f)) = self.blocks[tblock].term else {
                            return None;
                        };
                        let ok_arm = if is_lt {
                            bounded_loop.in_loop[t] && !bounded_loop.in_loop[f]
                        } else {
                            bounded_loop.in_loop[f] && !bounded_loop.in_loop[t]
                        };
                        if !ok_arm {
                            return None;
                        }
                        saw_condition_br = true;
                    }
                }
            }
            if !saw_condition_br {
                return None;
            }
            minimum_limit = minimum_limit.min(lim);
            guards_out.push((cid, is_lt));
            tag_ids.push(cid);
        }
        Some((
            minimum_limit,
            vec![VerifiedLatchGuard::Folded {
                guards: guards_out,
                limit: minimum_limit,
            }],
            tag_ids,
        ))
    }

    /// True if `v` is loop-invariant with respect to natural loop `lp` (either a constant/global
    /// or defined in a block outside `lp` that dominates `lp.header`).
    fn is_loop_invariant(
        &self,
        v: V,
        bounded_loop: &BoundedLoop,
        tree: &Tree,
        definition_block: &[usize],
    ) -> bool {
        match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(instruction) => {
                let db = definition_block[instruction as usize];
                db != usize::MAX
                    && !bounded_loop.in_loop[db]
                    && dominates(&tree.idom, db, bounded_loop.header)
            }
        }
    }

    /// Checks whether `v_next` is a monotone 32-bit bitmask-draining update of `phi` that maps
    /// `0 -> 0` and strictly reduces the mask on every non-zero value. Returns the maximum number
    /// of iterations before reaching `0` (always `<= 32`).
    fn bitmask_drain_max_iters(&self, v_next: V, phi: V, allow_firstbitlow: bool) -> Option<u32> {
        let V::Inst(nid) = v_next else { return None };
        match self.insts[nid as usize].op {
            // m & (m - 1) or m & (m + -1) (Brian Kernighan bit-clear): <= 32 iterations.
            Op::Bin(Bin::And, left, right, _) => {
                let check_pair = |x: V, y: V| -> Option<u32> {
                    if x != phi {
                        return None;
                    }
                    let V::Inst(yid) = y else { return None };
                    match self.insts[yid as usize].op {
                        Op::Bin(Bin::Sub, p, single, _)
                            if p == phi && self.int_k(single) == Some((32, 1)) =>
                        {
                            Some(32)
                        }
                        Op::Bin(Bin::Add, p, neg1, _)
                            if (p == phi && self.int_k(neg1) == Some((32, 0xFFFF_FFFF)))
                                || (neg1 == phi && self.int_k(p) == Some((32, 0xFFFF_FFFF))) =>
                        {
                            Some(32)
                        }
                        // m & ~(1 << firstbitlow(m)): maps 0 -> 0 and clears lowest set bit.
                        // Disallowed under `waveAnyTrue` because `firstbitlow(0) == -1` makes
                        // `1 << -1` poison when a finished lane keeps iterating with the wave.
                        Op::Bin(Bin::Xor, p, all1, _) if allow_firstbitlow => {
                            let bit = if self.int_k(all1) == Some((32, 0xFFFF_FFFF)) {
                                p
                            } else if self.int_k(p) == Some((32, 0xFFFF_FFFF)) {
                                all1
                            } else {
                                return None;
                            };
                            let V::Inst(sh_id) = bit else { return None };
                            let Op::Bin(Bin::Shl, single, index, _) = self.insts[sh_id as usize].op
                            else {
                                return None;
                            };
                            if self.int_k(single) != Some((32, 1)) {
                                return None;
                            }
                            let V::Inst(fb_id) = index else { return None };
                            let Op::Call(f, ref arguments) = self.insts[fb_id as usize].op else {
                                return None;
                            };
                            if self.funcs[f as usize].name == "dx.op.unaryBits.i32"
                                && arguments.len() == 2
                                && self.int_k(arguments[0]) == Some((32, 32))
                                && arguments[1] == phi
                            {
                                Some(32)
                            } else {
                                None
                            }
                        }
                        _ => None,
                    }
                };
                check_pair(left, right).or_else(|| check_pair(right, left))
            }
            // Logical shift by constant 1..=31: zero-fills and terminates in <= ceil(32 / s).
            Op::Bin(Bin::LShr | Bin::Shl, x, sh, _) if x == phi => {
                let (32, s) = self.int_k(sh)? else {
                    return None;
                };
                let s = s as u32;
                (1..=31).contains(&s).then(|| 32u32.div_ceil(s))
            }
            _ => None,
        }
    }

    /// Attempts to match `v` as either a header `i32` `Phi` or its unconditional back-edge update
    /// from `latch` (`(phi_id, back_edge_val, is_post_step)`).
    fn match_header_phi_i32(
        &self,
        v: V,
        bounded_loop: &BoundedLoop,
        latch: usize,
        reached: &[bool],
    ) -> Option<(u32, V, bool)> {
        let V::Inst(vid) = v else { return None };
        if self.int_bits(self.insts[vid as usize].ty) != Some(32) {
            return None;
        }
        // Direct hit: `v` is a `Phi` in `lp.header`.
        for &pid in &self.blocks[bounded_loop.header].phis {
            let Op::Phi(incoming) = &self.insts[pid as usize].op else {
                continue;
            };
            if self.int_bits(self.insts[pid as usize].ty) != Some(32) {
                continue;
            }
            let mut back_value = None;
            let mut bad = false;
            for &(iv, predicate) in incoming {
                if !reached[predicate] {
                    continue;
                }
                if bounded_loop.in_loop[predicate] {
                    if predicate != latch || back_value.replace(iv).is_some() {
                        bad = true;
                        break;
                    }
                }
            }
            if bad {
                continue;
            }
            let Some(bv) = back_value else { continue };
            if vid == pid {
                return Some((pid, bv, false));
            }
            if bv == v {
                return Some((pid, bv, true));
            }
        }
        None
    }

    fn is_undef_val(&self, v: V) -> bool {
        matches!(v, V::Const(i) if matches!(self.consts[i as usize].1, Const::Undef))
    }

    // The nonzero *edge* must dominate entry. Dominance of the comparison
    // alone is insufficient when the zero arm can rejoin before the header.
    fn byte_loop_bound(&self, bounded_loop: &BoundedLoop, tree: &Tree, n: V) -> Option<u32> {
        let (_, high) = self.unsigned_range_i32(n, 6);
        if bounded_loop.latches.len() != 1 || !(1..=255).contains(&high) {
            return None;
        }
        let mut this_header = bounded_loop.header;
        loop {
            let parent = *tree.idom.get(this_header)?;
            if parent == this_header || parent == usize::MAX {
                break;
            }
            this_header = parent;
            let Some(Term::CondBr(V::Inst(identifier), t, f)) = self.blocks[this_header].term
            else {
                continue;
            };
            let Op::Cmp(p, x, y) = self.insts[identifier as usize].op else {
                continue;
            };
            if !((x == n && self.int_k(y) == Some((32, 0)))
                || (y == n && self.int_k(x) == Some((32, 0))))
            {
                continue;
            }
            let alive = match p {
                pred::EQ => f,
                pred::NE => t,
                _ => continue,
            };
            if tree.preds[alive] == [this_header] && tree.dominates(alive, bounded_loop.header) {
                // On iteration k the compare sees k+1. Equality at n
                // terminates after n-1 back edges, before counter wrap.
                return Some(high - 1);
            }
        }
        None
    }

    /// Proves an exact upper bound `< limit_cap` on back edges taken while `lhs <p> rhs` holds.
    /// When `under_wave_any` is true, the condition is wrapped in `dx.op.waveAnyTrue`, so the
    /// bound must guarantee that every lane is simultaneously false at iteration `max_be + 1`
    /// (preventing a lane that already crossed its exit from wrapping back to true while other
    /// lanes keep the wave in the loop, and forbidding `WaveReadLaneFirst` waterfalls).
    fn prove_cmp_bound(
        &self,
        bounded_loop: &BoundedLoop,
        latch: usize,
        reached: &[bool],
        tree: &Tree,
        definition_block: &[usize],
        raw_predicate: u8,
        raw_lhs: V,
        raw_rhs: V,
        stay_on_true: bool,
        limit_cap: u32,
        under_wave_any: bool,
    ) -> Option<u32> {
        let p = if stay_on_true {
            raw_predicate
        } else {
            invert_int_pred(raw_predicate)?
        };
        let p_swapped = swap_int_pred(p)?;
        for (pred_cur, lhs, rhs) in [(p, raw_lhs, raw_rhs), (p_swapped, raw_rhs, raw_lhs)] {
            // Family 4: Non-pixel convergent waterfall loop (`WaveReadLaneFirst(x) == x` exits).
            // Pixel shaders are excluded (`!self.pixel`) because helper lanes are not covered by
            // host `WaveReadLaneFirst`. `WaveAnyTrue(WaveReadLaneFirst(x) != x)` is also excluded
            // (`!under_wave_any`) because any disagreeing lane keeps the lowest lane in the loop,
            // preventing progress and causing an infinite loop on divergent waves.
            if !self.pixel
                && !under_wave_any
                && pred_cur == pred::NE
                && !self.is_undef_val(rhs)
                && self.is_loop_invariant(rhs, bounded_loop, tree, definition_block)
                && let V::Inst(wid) = lhs
                && definition_block[wid as usize] == bounded_loop.header
                && let Op::Call(f, ref arguments) = self.insts[wid as usize].op
                && self.funcs[f as usize].name == "dx.op.waveReadLaneFirst.i32"
                && arguments.len() == 2
                && self.int_k(arguments[0]) == Some((32, 118))
                && arguments[1] == rhs
                && 127 < limit_cap
            {
                return Some(127);
            }

            // Family 5: Unsigned ceil-halving loop (`next_n = n - (n >> 1)` while `(n >> 1) != 0`,
            // `n >u 1`, or `n >=u 2`, as emitted by `rt_entry`'s binary search). For any u32 `n`,
            // `ceil(n/2)` reaches `<= 1` in at most 32 back edges (`u32::MAX -> 2^31 -> ... -> 1`),
            // and `0`/`1` are absorbing fixed points (`0 - 0 = 0`, `1 - 0 = 1`), so this bound is
            // also sound under `waveAnyTrue`.
            if true {
                let halving_candidate = if self.int_k(rhs) == Some((32, 0))
                    && matches!(pred_cur, pred::NE | pred::IUGT)
                    && let V::Inst(lid) = lhs
                    && let Op::Bin(Bin::LShr, nested, sh, _) = self.insts[lid as usize].op
                    && self.int_k(sh) == Some((32, 1))
                {
                    Some((nested, Some(lhs)))
                } else if (pred_cur == pred::IUGT && self.int_k(rhs) == Some((32, 1)))
                    || (pred_cur == pred::IUGE && self.int_k(rhs) == Some((32, 2)))
                {
                    Some((lhs, None))
                } else {
                    None
                };
                if let Some((cand_v, half_opt)) = halving_candidate
                    && let Some((phi_id, back_value, is_post_step)) =
                        self.match_header_phi_i32(cand_v, bounded_loop, latch, reached)
                    && let V::Inst(bid) = back_value
                    && let Op::Bin(Bin::Sub, left, b, _) = self.insts[bid as usize].op
                    && left == V::Inst(phi_id)
                    && (half_opt == Some(b)
                        || matches!(
                            b,
                            V::Inst(sid)
                                if matches!(
                                    self.insts[sid as usize].op,
                                    Op::Bin(Bin::LShr, x, sh, _)
                                        if x == V::Inst(phi_id) && self.int_k(sh) == Some((32, 1))
                                )
                        ))
                {
                    let maximum_be = if is_post_step { 31u32 } else { 32u32 };
                    if maximum_be < limit_cap {
                        return Some(maximum_be);
                    }
                }
            }

            let Some((phi_id, back_value, is_post_step)) =
                self.match_header_phi_i32(lhs, bounded_loop, latch, reached)
            else {
                continue;
            };
            let phi_v = V::Inst(phi_id);

            // Family 2: Monotone 32-bit bitmask-draining loop (`m != 0` or `m >u 0`).
            // `0` is an absorbing fixed point for `m & (m - 1)` and constant shifts `1..=31`,
            // so once any lane reaches 0 it stays 0 under `waveAnyTrue`.
            if self.int_k(rhs) == Some((32, 0))
                && matches!(pred_cur, pred::NE | pred::IUGT)
                && let Some(maximum_iters) =
                    self.bitmask_drain_max_iters(back_value, phi_v, !under_wave_any)
            {
                let maximum_be = if is_post_step {
                    maximum_iters.saturating_sub(1)
                } else {
                    maximum_iters
                };
                if maximum_be < limit_cap {
                    return Some(maximum_be);
                }
            }

            // Family 1: Affine i32 induction variable (`back_val = phi + step` or `phi - step`).
            let step: i32 = match back_value {
                V::Inst(bid) => match self.insts[bid as usize].op {
                    Op::Bin(Bin::Add, left, right, _) => {
                        if left == phi_v {
                            match self.int_k(right) {
                                Some((32, k)) => k as u32 as i32,
                                _ => continue,
                            }
                        } else if right == phi_v {
                            match self.int_k(left) {
                                Some((32, k)) => k as u32 as i32,
                                _ => continue,
                            }
                        } else {
                            continue;
                        }
                    }
                    Op::Bin(Bin::Sub, left, right, _) if left == phi_v => match self.int_k(right) {
                        Some((32, k)) => (0u32.wrapping_sub(k as u32)) as i32,
                        _ => continue,
                    },
                    _ => continue,
                },
                _ => continue,
            };
            if step == 0 || !self.is_loop_invariant(rhs, bounded_loop, tree, definition_block) {
                continue;
            }
            let Op::Phi(incoming) = &self.insts[phi_id as usize].op else {
                continue;
            };
            let mut initial_values: Vec<V> = Vec::new();
            for &(iv, predicate) in incoming {
                if reached[predicate] && !bounded_loop.in_loop[predicate] {
                    initial_values.push(iv);
                }
            }
            if initial_values.is_empty() {
                continue;
            }
            let const_inits: Option<Vec<u32>> = initial_values
                .iter()
                .map(|&initial_value| {
                    self.int_k(initial_value)
                        .and_then(|(bit_pattern, k)| (bit_pattern == 32).then_some(k as u32))
                })
                .collect();

            // Subcase 1A: Constant initial values + constant bound -> exact 32-bit simulation.
            if let (Some(inits), Some((32, rhs_k))) = (&const_inits, self.int_k(rhs)) {
                let bound = rhs_k as u32;
                let limit = limit_cap.min(4096);
                let step_u = step as u32;
                if under_wave_any {
                    // Under `waveAnyTrue`, all lanes step together until there is a step `k`
                    // where every possible initial value simultaneously evaluates to false.
                    for index in 1..=limit {
                        let steps = if is_post_step { index } else { index - 1 };
                        let delta = step_u.wrapping_mul(steps);
                        if inits.iter().all(|&initial| {
                            !eval_i32_cmp(pred_cur, initial.wrapping_add(delta), bound)
                        }) {
                            let maximum_be = index - 1;
                            if maximum_be < limit_cap {
                                return Some(maximum_be);
                            }
                            break;
                        }
                    }
                } else {
                    let mut maximum_be = 0u32;
                    let mut all_ok = true;
                    for &initial in inits {
                        let mut located = None;
                        for index in 1..=limit {
                            let steps = if is_post_step { index } else { index - 1 };
                            let v_k = initial.wrapping_add(step_u.wrapping_mul(steps));
                            if !eval_i32_cmp(pred_cur, v_k, bound) {
                                located = Some(index - 1);
                                break;
                            }
                        }
                        if let Some(be) = located {
                            maximum_be = maximum_be.max(be);
                        } else {
                            all_ok = false;
                            break;
                        }
                    }
                    if all_ok && maximum_be < limit_cap {
                        return Some(maximum_be);
                    }
                }
            }

            // Lane-local only. An early finisher can miss equality under
            // waveAnyTrue when another lane has a different bound.
            if pred_cur == pred::NE
                && is_post_step
                && step == 1
                && !under_wave_any
                && limit_cap == 256
                && matches!(rhs, V::Inst(_))
                && const_inits.as_ref().is_some_and(|this_const_inits| {
                    this_const_inits
                        .iter()
                        .all(|&this_const_init| this_const_init == 0)
                })
                && self.allow_byte_loop
                && let Some(bound) = self.byte_loop_bound(bounded_loop, tree, rhs)
            {
                return Some(bound);
            }

            // Subcase 1B: Constant initial values + loop-invariant bounded upper limit.
            if let Some(inits) = &const_inits {
                if step > 0 && matches!(pred_cur, pred::IULT | pred::IULE) {
                    let (_, u_high) = self.unsigned_range_i32(rhs, 6);
                    if u_high < u32::MAX {
                        let su = step as u32;
                        let mut maximum_be = 0u32;
                        let mut all_ok = true;
                        for &initial in inits {
                            let Some(v1) = (if is_post_step {
                                initial.checked_add(su)
                            } else {
                                Some(initial)
                            }) else {
                                all_ok = false;
                                break;
                            };
                            let be = if (pred_cur == pred::IULT && v1 >= u_high)
                                || (pred_cur == pred::IULE && v1 > u_high)
                            {
                                0
                            } else {
                                let span = if pred_cur == pred::IULT {
                                    u64::from(u_high - v1)
                                } else {
                                    u64::from(u_high - v1) + 1
                                };
                                let needed = span.div_ceil(u64::from(su));
                                // Guarantee no u32 wrap before `v` strictly passes `u_hi`.
                                if u64::from(v1)
                                    .saturating_add(needed.saturating_mul(u64::from(su)))
                                    > u64::from(u32::MAX)
                                {
                                    all_ok = false;
                                    break;
                                }
                                let Ok(second) = u32::try_from(needed) else {
                                    all_ok = false;
                                    break;
                                };
                                second
                            };
                            maximum_be = maximum_be.max(be);
                        }
                        if all_ok && under_wave_any {
                            // Under `waveAnyTrue`, no init may wrap around `u32::MAX` while other
                            // lanes continue up to `max_be` back edges.
                            let total_step = u64::from(maximum_be).saturating_mul(u64::from(su));
                            all_ok = inits.iter().all(|&initial| {
                                let v1 = if is_post_step {
                                    u64::from(initial) + u64::from(su)
                                } else {
                                    u64::from(initial)
                                };
                                v1.saturating_add(total_step) <= u64::from(u32::MAX)
                            });
                        }
                        if all_ok && maximum_be < limit_cap {
                            return Some(maximum_be);
                        }
                    }
                } else if step > 0 && matches!(pred_cur, pred::SLT | pred::SLE) {
                    let (_, s_high) = self.signed_range_i32(rhs, 6);
                    if s_high < i32::MAX {
                        let mut maximum_be = 0u32;
                        let mut all_ok = true;
                        for &initial in inits {
                            let v1 = i64::from(initial as i32)
                                + if is_post_step { i64::from(step) } else { 0 };
                            if v1 > i64::from(i32::MAX) {
                                all_ok = false;
                                break;
                            }
                            let hi64 = i64::from(s_high);
                            let be = if (pred_cur == pred::SLT && v1 >= hi64)
                                || (pred_cur == pred::SLE && v1 > hi64)
                            {
                                0
                            } else {
                                let span = (hi64 - v1) as u64 + u64::from(pred_cur == pred::SLE);
                                let needed = span.div_ceil(step as u64);
                                if v1
                                    .saturating_add((needed as i64).saturating_mul(i64::from(step)))
                                    > i64::from(i32::MAX)
                                {
                                    all_ok = false;
                                    break;
                                }
                                let Ok(second) = u32::try_from(needed) else {
                                    all_ok = false;
                                    break;
                                };
                                second
                            };
                            maximum_be = maximum_be.max(be);
                        }
                        if all_ok && under_wave_any {
                            let total_step = i64::from(maximum_be).saturating_mul(i64::from(step));
                            all_ok = inits.iter().all(|&initial| {
                                let v1 = i64::from(initial as i32)
                                    + if is_post_step { i64::from(step) } else { 0 };
                                v1.saturating_add(total_step) <= i64::from(i32::MAX)
                            });
                        }
                        if all_ok && maximum_be < limit_cap {
                            return Some(maximum_be);
                        }
                    }
                }
            }

            // Subcase 1C: Dynamic bounded loop-invariant countdown (`step < 0`, `rhs == 0`).
            if step < 0
                && self.int_k(rhs) == Some((32, 0))
                && initial_values.iter().all(|&initial_value| {
                    self.is_loop_invariant(initial_value, bounded_loop, tree, definition_block)
                })
            {
                let sd = step.unsigned_abs();
                let mut u_low = u32::MAX;
                let mut u_high = 0u32;
                for &initial_value in &initial_values {
                    let (low, high) = self.unsigned_range_i32(initial_value, 6);
                    u_low = u_low.min(low);
                    u_high = u_high.max(high);
                }
                let half_i32 = (i32::MAX as u32) / 2;
                let wave_no_underflow = |be: u32| -> bool {
                    !under_wave_any
                        || u64::from(be)
                            .saturating_add(u64::from(is_post_step))
                            .saturating_mul(u64::from(sd))
                            <= u64::from(i32::MAX as u32)
                };
                let proven = if pred_cur == pred::SGT && u_high <= half_i32 && sd <= half_i32 {
                    let be = if is_post_step {
                        if u_high == 0 { 0 } else { (u_high - 1) / sd }
                    } else {
                        u_high.div_ceil(sd)
                    };
                    wave_no_underflow(be).then_some(be)
                } else if pred_cur == pred::SGE && u_high <= half_i32 && sd <= half_i32 {
                    let be = if is_post_step {
                        u_high / sd
                    } else {
                        (u_high / sd).saturating_add(1)
                    };
                    wave_no_underflow(be).then_some(be)
                } else if !under_wave_any
                    && pred_cur == pred::NE
                    && sd == 1
                    && u_low >= 1
                    && u_high < u32::MAX
                {
                    // Strictly positive init (`u_lo >= 1`) guarantees `init - 1` cannot wrap at 0.
                    // Disallowed under `waveAnyTrue` because a lane that finishes early wraps
                    // `0 -> -1 != 0` while another lane with a larger init keeps the wave looping.
                    let be = if is_post_step { u_high - 1 } else { u_high };
                    Some(be)
                } else {
                    None
                };
                if let Some(be) = proven
                    && be < limit_cap
                {
                    return Some(be);
                }
            }
        }
        None
    }

    fn prove_cond_bound(
        &self,
        bounded_loop: &BoundedLoop,
        latch: usize,
        reached: &[bool],
        tree: &Tree,
        definition_block: &[usize],
        condition: V,
        stay_on_true: bool,
        limit_cap: u32,
        depth: u32,
        allow_loop_limit_guards: bool,
        under_wave_any: bool,
    ) -> Option<u32> {
        if depth == 0 {
            return None;
        }
        if let Some((1, k)) = self.int_k(condition) {
            return ((k != 0) != stay_on_true).then_some(0);
        }
        let V::Inst(cid) = condition else { return None };
        // Never allow a synthetic `LOOP_LIMIT` compare to prove a bound while deciding whether
        // to strip `LOOP_LIMIT` guards (defense-in-depth against self-proving deletion).
        if !allow_loop_limit_guards && self.loop_limit_guards.contains(&cid) {
            return None;
        }
        match &self.insts[cid as usize].op {
            Op::Bin(Bin::And, left, right, _) if stay_on_true => {
                let ba = self.prove_cond_bound(
                    bounded_loop,
                    latch,
                    reached,
                    tree,
                    definition_block,
                    *left,
                    true,
                    limit_cap,
                    depth - 1,
                    allow_loop_limit_guards,
                    under_wave_any,
                );
                let bb = self.prove_cond_bound(
                    bounded_loop,
                    latch,
                    reached,
                    tree,
                    definition_block,
                    *right,
                    true,
                    limit_cap,
                    depth - 1,
                    allow_loop_limit_guards,
                    under_wave_any,
                );
                match (ba, bb) {
                    (Some(x), Some(y)) => Some(x.min(y)),
                    (x, y) => x.or(y),
                }
            }
            Op::Bin(Bin::Or, left, right, _) if !stay_on_true => {
                let ba = self.prove_cond_bound(
                    bounded_loop,
                    latch,
                    reached,
                    tree,
                    definition_block,
                    *left,
                    false,
                    limit_cap,
                    depth - 1,
                    allow_loop_limit_guards,
                    under_wave_any,
                );
                let bb = self.prove_cond_bound(
                    bounded_loop,
                    latch,
                    reached,
                    tree,
                    definition_block,
                    *right,
                    false,
                    limit_cap,
                    depth - 1,
                    allow_loop_limit_guards,
                    under_wave_any,
                );
                match (ba, bb) {
                    (Some(x), Some(y)) => Some(x.min(y)),
                    (x, y) => x.or(y),
                }
            }
            Op::Bin(Bin::Xor, left, right, _) => {
                if self.int_k(*right) == Some((1, 1)) {
                    self.prove_cond_bound(
                        bounded_loop,
                        latch,
                        reached,
                        tree,
                        definition_block,
                        *left,
                        !stay_on_true,
                        limit_cap,
                        depth - 1,
                        allow_loop_limit_guards,
                        under_wave_any,
                    )
                } else if self.int_k(*left) == Some((1, 1)) {
                    self.prove_cond_bound(
                        bounded_loop,
                        latch,
                        reached,
                        tree,
                        definition_block,
                        *right,
                        !stay_on_true,
                        limit_cap,
                        depth - 1,
                        allow_loop_limit_guards,
                        under_wave_any,
                    )
                } else {
                    None
                }
            }
            Op::Call(f, arguments)
                if stay_on_true
                    && self.funcs[*f as usize].name == "dx.op.waveAnyTrue"
                    && arguments.len() == 2 =>
            {
                self.prove_cond_bound(
                    bounded_loop,
                    latch,
                    reached,
                    tree,
                    definition_block,
                    arguments[1],
                    true,
                    limit_cap,
                    depth - 1,
                    allow_loop_limit_guards,
                    true,
                )
            }
            Op::Cmp(p, lhs, rhs) if self.int_bits(self.type_of(*lhs)) == Some(32) => self
                .prove_cmp_bound(
                    bounded_loop,
                    latch,
                    reached,
                    tree,
                    definition_block,
                    *p,
                    *lhs,
                    *rhs,
                    stay_on_true,
                    limit_cap,
                    under_wave_any,
                ),
            Op::Cmp(p, lhs, rhs) if self.types[self.type_of(*lhs).0 as usize] == TypeDef::Float => {
                self.prove_fcmp_bound(
                    bounded_loop,
                    latch,
                    reached,
                    *p,
                    *lhs,
                    *rhs,
                    stay_on_true,
                    limit_cap,
                    under_wave_any,
                )
            }
            _ => None,
        }
    }

    /// Family 3: Proves an exact upper bound `< limit_cap` for constant-init, constant-step `f32`
    /// loop counters (`phi float` or `phi i32` bitcast to `float`, updated by `fadd`/`fsub` with a
    /// finite constant step and tested by `fcmp` against a finite constant bound). Requires every
    /// simulated value to be normal/zero and exact in `f32` (`f64::from(next) == exact64`) so
    /// subnormal FTZ and rounding differences across GPUs cannot change the trip count.
    fn prove_fcmp_bound(
        &self,
        bounded_loop: &BoundedLoop,
        latch: usize,
        reached: &[bool],
        raw_predicate: u8,
        raw_lhs: V,
        raw_rhs: V,
        stay_on_true: bool,
        limit_cap: u32,
        under_wave_any: bool,
    ) -> Option<u32> {
        let p = if stay_on_true {
            raw_predicate
        } else {
            invert_float_pred(raw_predicate)?
        };
        let p_swapped = swap_float_pred(p)?;
        for (predicate_current, lhs, rhs) in [(p, raw_lhs, raw_rhs), (p_swapped, raw_rhs, raw_lhs)]
        {
            let Some(bound) = self.float_k(rhs) else {
                continue;
            };
            if !is_normal_or_zero_f32(bound) {
                continue;
            }
            let V::Inst(lhs_id) = lhs else {
                continue;
            };
            for &pid in &self.blocks[bounded_loop.header].phis {
                let phi_ty = &self.types[self.insts[pid as usize].ty.0 as usize];
                let phi_is_i32 = *phi_ty == TypeDef::Int(32);
                let phi_is_f32 = *phi_ty == TypeDef::Float;
                if !phi_is_i32 && !phi_is_f32 {
                    continue;
                }
                let Op::Phi(incoming) = &self.insts[pid as usize].op else {
                    continue;
                };
                let mut back_value = None;
                let mut initial_f32s = Vec::new();
                let mut succeeded = true;
                for &(iv, predicate) in incoming {
                    if !reached[predicate] {
                        continue;
                    }
                    if bounded_loop.in_loop[predicate] {
                        if predicate != latch || back_value.replace(iv).is_some() {
                            succeeded = false;
                            break;
                        }
                    } else {
                        let initial_f = if phi_is_f32 {
                            self.float_k(iv)
                        } else {
                            self.int_k(iv).and_then(|(bit_pattern, k)| {
                                (bit_pattern == 32).then_some(f32::from_bits(k as u32))
                            })
                        };
                        match initial_f {
                            Some(this_initial_f) if is_normal_or_zero_f32(this_initial_f) => {
                                initial_f32s.push(this_initial_f)
                            }
                            _ => {
                                succeeded = false;
                                break;
                            }
                        }
                    }
                }
                if !succeeded || initial_f32s.is_empty() {
                    continue;
                }
                let Some(bv) = back_value else { continue };
                // Unwrap `bitcast float -> i32` for untyped i32-register phis.
                let step_v = if phi_is_i32 {
                    let V::Inst(bid) = bv else { continue };
                    let Op::Cast(Cast::Bitcast, nested) = self.insts[bid as usize].op else {
                        continue;
                    };
                    if self.types[self.type_of(nested).0 as usize] != TypeDef::Float {
                        continue;
                    }
                    nested
                } else {
                    bv
                };
                // Check whether `lhs` is the pre-step phi (possibly bitcast) or post-step `step_v`.
                let is_phi_as_f32 = |v: V| -> bool {
                    if phi_is_f32 {
                        v == V::Inst(pid)
                    } else {
                        matches!(
                            v,
                            V::Inst(cid) if matches!(
                                self.insts[cid as usize].op,
                                Op::Cast(Cast::Bitcast, V::Inst(p0)) if p0 == pid
                            )
                        )
                    }
                };
                let is_post_step = if V::Inst(lhs_id) == step_v {
                    true
                } else if is_phi_as_f32(V::Inst(lhs_id)) {
                    false
                } else {
                    continue;
                };
                let V::Inst(sid) = step_v else { continue };
                let (step, is_sub) = match self.insts[sid as usize].op {
                    Op::Bin(Bin::Add, left, right, _) => {
                        if is_phi_as_f32(left) {
                            match self.float_k(right) {
                                Some(k) => (k, false),
                                None => continue,
                            }
                        } else if is_phi_as_f32(right) {
                            match self.float_k(left) {
                                Some(k) => (k, false),
                                None => continue,
                            }
                        } else {
                            continue;
                        }
                    }
                    Op::Bin(Bin::Sub, left, right, _) if is_phi_as_f32(left) => {
                        match self.float_k(right) {
                            Some(k) => (k, true),
                            None => continue,
                        }
                    }
                    _ => continue,
                };
                if !is_normal_or_zero_f32(step) || step == 0.0 {
                    continue;
                }
                let limit = limit_cap.min(4096);
                if under_wave_any {
                    let mut curs = initial_f32s.clone();
                    for index in 1..=limit {
                        let mut step_ok = true;
                        let mut all_false = true;
                        for current in &mut curs {
                            let following = if is_sub {
                                *current - step
                            } else {
                                *current + step
                            };
                            let exact64 = if is_sub {
                                f64::from(*current) - f64::from(step)
                            } else {
                                f64::from(*current) + f64::from(step)
                            };
                            if !is_normal_or_zero_f32(following)
                                || f64::from(following) != exact64
                                || following.to_bits() == current.to_bits()
                            {
                                step_ok = false;
                                break;
                            }
                            let v_k = if is_post_step { following } else { *current };
                            if eval_f32_cmp_finite(predicate_current, v_k, bound) {
                                all_false = false;
                            }
                            *current = following;
                        }
                        if !step_ok {
                            break;
                        }
                        if all_false {
                            let maximum_be = index - 1;
                            if maximum_be < limit_cap {
                                return Some(maximum_be);
                            }
                            break;
                        }
                    }
                } else {
                    let mut maximum_be = 0u32;
                    let mut all_ok = true;
                    for &initial in &initial_f32s {
                        let mut current = initial;
                        let mut located = None;
                        for index in 1..=limit {
                            let following = if is_sub {
                                current - step
                            } else {
                                current + step
                            };
                            let exact64 = if is_sub {
                                f64::from(current) - f64::from(step)
                            } else {
                                f64::from(current) + f64::from(step)
                            };
                            if !is_normal_or_zero_f32(following)
                                || f64::from(following) != exact64
                                || following.to_bits() == current.to_bits()
                            {
                                break;
                            }
                            let v_k = if is_post_step { following } else { current };
                            if !eval_f32_cmp_finite(predicate_current, v_k, bound) {
                                located = Some(index - 1);
                                break;
                            }
                            current = following;
                        }
                        if let Some(be) = located {
                            maximum_be = maximum_be.max(be);
                        } else {
                            all_ok = false;
                            break;
                        }
                    }
                    if all_ok && maximum_be < limit_cap {
                        return Some(maximum_be);
                    }
                }
            }
        }
        None
    }

    /// Proves an upper bound `< limit_cap` on the number of back edges a single-latch natural loop
    /// `lp` can take per entry by examining every dominating loop-exiting branch from `latch` up
    /// to `lp.header`.
    fn prove_single_latch_bound(
        &self,
        bounded_loop: &BoundedLoop,
        reached: &[bool],
        tree: &Tree,
        definition_block: &[usize],
        latch_condition: LatchCond,
        allow_loop_limit_guards: bool,
        limit_cap: u32,
    ) -> Option<u32> {
        if bounded_loop.latches.len() != 1 {
            return None;
        }
        let latch = bounded_loop.latches[0];
        let mut best: Option<u32> = None;
        let mut current = latch;
        loop {
            let condition_stay = if current == latch {
                match latch_condition {
                    LatchCond::Override(c, stay) => Some((c, stay)),
                    LatchCond::Skip => None,
                    LatchCond::UseBlockTerm => {
                        if let Some(Term::CondBr(c, t, f)) = self.blocks[current].term {
                            if t == bounded_loop.header && !bounded_loop.in_loop[f] {
                                Some((c, true))
                            } else if f == bounded_loop.header && !bounded_loop.in_loop[t] {
                                Some((c, false))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                }
            } else if let Some(Term::CondBr(c, t, f)) = self.blocks[current].term {
                if bounded_loop.in_loop[t] && !bounded_loop.in_loop[f] {
                    Some((c, true))
                } else if bounded_loop.in_loop[f] && !bounded_loop.in_loop[t] {
                    Some((c, false))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((condition, stay_true)) = condition_stay
                && let Some(bound) = self.prove_cond_bound(
                    bounded_loop,
                    latch,
                    reached,
                    tree,
                    definition_block,
                    condition,
                    stay_true,
                    limit_cap,
                    4,
                    allow_loop_limit_guards,
                    false,
                )
            {
                best = Some(best.map_or(bound, |this_best| this_best.min(bound)));
            }
            if current == bounded_loop.header {
                break;
            }
            let p = tree.idom[current];
            if p == current || p == usize::MAX || !bounded_loop.in_loop[p] {
                break;
            }
            current = p;
        }
        best
    }

    /// Removes synthetic per-loop `Tag::Counter` guards (`LOOP_LIMIT`) from single-latch natural
    /// loops whose real exit condition provably takes strictly fewer back edges than `limit`.
    /// Subsequent `run_opt_fixpoint` + `drop_dead` removes the dead counter phi/add/cmp/abort.
    pub(super) fn strip_bounded_loop_guards(&mut self) -> bool {
        if self.blocks.is_empty() || self.loop_limit_guards.is_empty() {
            return false;
        }
        let reached = self.reached();
        let tree = self.dominator_tree();
        if !self.is_reducible_cfg(&tree) {
            return false;
        }
        let loops = self.collect_natural_loops(&tree);
        if loops.is_empty() {
            return false;
        }
        let definition_block = self.build_def_block();
        enum BoundRewrite {
            SetTerm {
                latch: usize,
                new_term: Term,
                removed_succ: Option<usize>,
                tag_ids: Vec<u32>,
            },
            ReplaceGuards {
                guards: Vec<(u32, bool)>,
                tag_ids: Vec<u32>,
            },
        }
        let mut rewrites: Vec<BoundRewrite> = Vec::new();
        for lp in &loops {
            if lp.latches.len() != 1 {
                continue;
            }
            let Some((limit, mut guards, tag_ids)) =
                self.verify_tag_counter_guard(lp, &reached, &tree, &definition_block)
            else {
                continue;
            };
            let lock_guard = guards.swap_remove(0);
            let latch_condition = match &lock_guard {
                VerifiedLatchGuard::Masked {
                    real_cond: real_condition,
                    stay_true,
                    ..
                } => LatchCond::Override(*real_condition, *stay_true),
                VerifiedLatchGuard::Direct { .. } | VerifiedLatchGuard::Folded { .. } => {
                    LatchCond::Skip
                }
            };
            if let Some(maximum_be) = self.prove_single_latch_bound(
                lp,
                &reached,
                &tree,
                &definition_block,
                latch_condition,
                false,
                limit,
            ) && maximum_be < limit
            {
                match lock_guard {
                    VerifiedLatchGuard::Masked {
                        latch,
                        real_cond: real_condition,
                        stay_true,
                        exit,
                        ..
                    } => {
                        let term = if stay_true {
                            Term::CondBr(real_condition, lp.header, exit)
                        } else {
                            Term::CondBr(real_condition, exit, lp.header)
                        };
                        rewrites.push(BoundRewrite::SetTerm {
                            latch,
                            new_term: term,
                            removed_succ: None,
                            tag_ids,
                        });
                    }
                    VerifiedLatchGuard::Direct { latch, abort, .. } => {
                        rewrites.push(BoundRewrite::SetTerm {
                            latch,
                            new_term: Term::Br(lp.header),
                            removed_succ: Some(abort),
                            tag_ids,
                        });
                    }
                    VerifiedLatchGuard::Folded { guards, .. } => {
                        rewrites.push(BoundRewrite::ReplaceGuards { guards, tag_ids });
                    }
                }
            }
        }
        if rewrites.is_empty() {
            return false;
        }
        for rewrite in rewrites {
            match rewrite {
                BoundRewrite::SetTerm {
                    latch,
                    new_term,
                    removed_succ,
                    tag_ids,
                } => {
                    self.blocks[latch].term = Some(new_term);
                    if let Some(dead_succ) = removed_succ {
                        for &pid in &self.blocks[dead_succ].phis {
                            if let Op::Phi(incoming) = &mut self.insts[pid as usize].op {
                                incoming.retain(|&(_, origin)| origin != latch);
                            }
                        }
                    }
                    for tag_id in tag_ids {
                        self.loop_limit_guards
                            .retain(|&loop_limit_guard| loop_limit_guard != tag_id);
                    }
                }
                BoundRewrite::ReplaceGuards { guards, tag_ids } => {
                    for (cid, is_lt) in guards {
                        let bool_result = self.bool(is_lt);
                        self.replace_uses(V::Inst(cid), bool_result);
                    }
                    for tag_id in tag_ids {
                        self.loop_limit_guards
                            .retain(|&loop_limit_guard| loop_limit_guard != tag_id);
                    }
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::array;

    fn strip(bit_mask: u32, enter: u8, again: u8, extra: bool, step: u32, limit: u32) -> bool {
        let mut module = Module::default();
        module.allow_byte_loop = true;
        let [record, pre, head, latch, finished, abort] = array::from_fn(|_| module.new_block());
        let type_id = module.int(32);
        let z = module.i32(0);
        let single = module.i32(1);
        let maximum = module.i32(bit_mask);
        let step = module.i32(step);
        let cap = module.i32(limit);
        let bin_result = module.bin(record, Bin::And, maximum, maximum);
        let condition = module.cmp(record, enter, bin_result, z);
        module.terminate(record, Term::CondBr(condition, pre, finished));
        module.terminate(pre, Term::Br(head));
        let watchdog = module.phi(head, type_id);
        let total = module.phi(head, type_id);
        let following = module.bin(head, Bin::Add, total, step);
        let more = module.cmp(head, again, following, bin_result);
        let finish = if extra { module.new_block() } else { finished };
        module.terminate(head, Term::CondBr(more, latch, finish));
        let tick = module.bin(latch, Bin::Add, watchdog, single);
        let safe = module.cmp(latch, pred::IULT, tick, cap);
        module.mark_loop_limit_guard(safe);
        module.terminate(latch, Term::CondBr(safe, head, abort));
        let mut iv = vec![(z, pre), (following, latch)];
        let mut tags = vec![(z, pre), (tick, latch)];
        if extra {
            module.terminate(finish, Term::CondBr(condition, head, finished));
            iv.push((following, finish));
            tags.push((watchdog, finish));
        }
        module.set_phi(total, iv);
        module.set_phi(watchdog, tags);
        module.terminate(finished, Term::Ret);
        module.terminate(abort, Term::Ret);
        module.strip_bounded_loop_guards()
    }

    #[test]
    fn byte_loop_requires_a_dominating_nonzero_edge_and_one_unit_latch() {
        assert!(strip(255, pred::NE, pred::NE, false, 1, 256));
        assert!(!strip(0, pred::EQ, pred::NE, false, 1, 256));
        assert!(!strip(255, pred::EQ, pred::NE, false, 1, 256));
        assert!(!strip(256, pred::NE, pred::NE, false, 1, 256));
        assert!(!strip(255, pred::NE, pred::EQ, false, 1, 256));
        assert!(!strip(255, pred::NE, pred::NE, true, 1, 256));
        assert!(!strip(255, pred::NE, pred::NE, false, 2, 256));
        assert!(!strip(255, pred::NE, pred::NE, false, 1, 128));
    }

    #[test]
    fn strips_folded_exit_guard_on_bounded_single_latch_loop() {
        for leave_taken in [false, true] {
            let mut m = Module::default();
            let [record, head, latch, finished] = array::from_fn(|_| m.new_block());
            let type_id = m.int(32);
            let z = m.i32(0);
            let single = m.i32(1);
            let bound = m.i32(8);
            let limit = m.i32(128);
            m.terminate(record, Term::Br(head));
            let watchdog = m.phi(head, type_id);
            let iv = m.phi(head, type_id);
            let tick = m.bin(head, Bin::Add, watchdog, single);
            let next_iv = m.bin(head, Bin::Add, iv, single);
            let real = m.cmp(
                head,
                if leave_taken { pred::IUGE } else { pred::IULT },
                iv,
                bound,
            );
            let lock_guard = m.cmp(
                head,
                if leave_taken { pred::IUGE } else { pred::IULT },
                tick,
                limit,
            );
            m.mark_loop_limit_guard(lock_guard);
            let comb = m.bin(
                head,
                if leave_taken { Bin::Or } else { Bin::And },
                real,
                lock_guard,
            );
            if leave_taken {
                m.terminate(head, Term::CondBr(comb, finished, latch));
            } else {
                m.terminate(head, Term::CondBr(comb, latch, finished));
            }
            m.terminate(latch, Term::Br(head));
            m.set_phi(watchdog, vec![(z, record), (tick, latch)]);
            m.set_phi(iv, vec![(z, record), (next_iv, latch)]);
            m.terminate(finished, Term::Ret);

            assert!(m.strip_bounded_loop_guards());
            assert!(m.loop_limit_guards.is_empty());
            m.merge(FOLD | DEAD, &mut None);
            m.drop_dead_insts();
            m.verify().expect("valid after folded strip");
            assert_eq!(m.blocks[head].phis.len(), 1);
            let arms = if leave_taken {
                (finished, latch)
            } else {
                (latch, finished)
            };
            assert!(
                matches!(m.blocks[head].term, Some(Term::CondBr(c, t, f)) if c == real && (t, f) == arms)
            );
        }

        let mut m = Module::default();
        let [record, outer_h, inner_h, inner_body, inner_l, outer_l, done] =
            array::from_fn(|_| m.new_block());
        let type_id = m.int(32);
        let z = m.i32(0);
        let single = m.i32(1);
        let bound4 = m.i32(4);
        let limit = m.i32(128);
        m.terminate(record, Term::Br(outer_h));
        let outer_w = m.phi(outer_h, type_id);
        let outer_i = m.phi(outer_h, type_id);
        let outer_tick = m.bin(outer_h, Bin::Add, outer_w, single);
        let outer_next = m.bin(outer_h, Bin::Add, outer_i, single);
        let outer_real = m.cmp(outer_h, pred::IULT, outer_i, bound4);
        m.terminate(outer_h, Term::CondBr(outer_real, inner_h, done));

        let inner_w = m.phi(inner_h, type_id);
        let inner_i = m.phi(inner_h, type_id);
        let inner_tick = m.bin(inner_h, Bin::Add, inner_w, single);
        let inner_next = m.bin(inner_h, Bin::Add, inner_i, single);
        let inner_real = m.cmp(inner_h, pred::IULT, inner_i, bound4);
        let inner_g = m.cmp(inner_h, pred::IULT, inner_tick, limit);
        let outer_g = m.cmp(inner_h, pred::IULT, outer_tick, limit);
        m.mark_loop_limit_guard(inner_g);
        m.mark_loop_limit_guard(outer_g);
        let c1 = m.bin(inner_h, Bin::And, inner_real, inner_g);
        let c2 = m.bin(inner_h, Bin::And, c1, outer_g);
        m.terminate(inner_h, Term::CondBr(c2, inner_body, done));

        let stay_inner = m.cmp(inner_body, pred::IULT, inner_next, bound4);
        m.terminate(inner_body, Term::CondBr(stay_inner, inner_l, outer_l));
        m.terminate(inner_l, Term::Br(inner_h));
        m.terminate(outer_l, Term::Br(outer_h));
        m.set_phi(outer_w, vec![(z, record), (outer_tick, outer_l)]);
        m.set_phi(outer_i, vec![(z, record), (outer_next, outer_l)]);
        m.set_phi(inner_w, vec![(z, outer_h), (inner_tick, inner_l)]);
        m.set_phi(inner_i, vec![(z, outer_h), (inner_next, inner_l)]);
        m.terminate(done, Term::Ret);

        assert!(m.strip_bounded_loop_guards());
        assert!(m.loop_limit_guards.is_empty());
        m.merge(FOLD | DEAD, &mut None);
        m.drop_dead_insts();
        m.verify().expect("valid after stacked nested folded strip");
        assert_eq!(m.blocks[outer_h].phis.len(), 1);
        assert_eq!(m.blocks[inner_h].phis.len(), 1);
        assert!(
            matches!(m.blocks[inner_h].term, Some(Term::CondBr(c, t, f)) if c == inner_real && t == inner_body && f == done)
        );
    }
}
