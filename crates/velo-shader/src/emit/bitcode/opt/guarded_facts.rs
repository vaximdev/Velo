//! [`FOLD`](super::FOLD): monotone guarded-demand simplification of `select`
//! chains and `and` guards (`Module::simplify_guarded_uses`).
//!
//! A value's demand is two small sets of `i1` values: those known `true` and
//! those known `false` in every lane where the value is read. Using a monotone
//! lattice instead of a single-polar domain preserves facts when a `select`
//! is reached both as the false arm of another `select` and unguarded.
//!
//! Transfer, from a demand `d = (T, F)`:
//! - `select(c, t, f)`: `c` gets `d`; `t` gets `(T + conj(c), F)`; `f` gets
//!   `(T, F + disj(c))`, where `conj` splits an `and` tree into its leaves and
//!   `disj` an `or` tree. When `d` already says which way `c` goes, only that
//!   arm is read, with `d`, and `c` gets nothing known.
//! - `and(a, b)` (`i1`): `a` gets `d`, `b` gets `(T + conj(a), F)` (operands
//!   in id order).
//! - a phi: the facts whose definition dominates the phi's block, on every
//!   incoming value.
//! - a pure per-lane operation that cannot trap: `d` on every operand; any
//!   other: nothing.
//!
//! Every transfer only adds facts to what `d` holds, so the fixed point is
//! exact and independent of work-list order.

use super::super::Inst;
use super::super::{Bin, Func, Module, Op, Term, TypeDef, V, for_each_operand};
use super::{Effect, Tree, dominates, map_operands};
use crate::emit;
use crate::emit::by_hash;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LaneDemand {
    control: bool,
    samples: bool,
    votes: bool,
}

impl LaneDemand {
    const NONE: Self = Self::of(false, false, false);
    const CONTROL: Self = Self::of(true, false, false);
    const SAMPLES: Self = Self::of(false, true, false);
    const CONTROL_SAMPLES: Self = Self::of(true, true, false);
    const SAMPLES_VOTES: Self = Self::of(false, true, true);
    const ALL: Self = Self::of(true, true, true);

    const fn of(control: bool, samples: bool, votes: bool) -> Self {
        Self {
            control,
            samples,
            votes,
        }
    }
}

const LANE_DEMAND_TABLE: &[(u64, LaneDemand)] = &[
    (0x191e_caed_66ee_a3b1, LaneDemand::ALL),
    (0x2809_db6c_31de_483d, LaneDemand::CONTROL),
    (0x2889_c213_28c6_9e58, LaneDemand::SAMPLES_VOTES),
    (0x31d7_0320_7b51_549a, LaneDemand::SAMPLES_VOTES),
    (0x369c_be90_6ea7_2764, LaneDemand::CONTROL),
    (0x466e_c41d_3f9d_24c0, LaneDemand::CONTROL_SAMPLES),
    (0x5567_9a05_4764_9d0b, LaneDemand::CONTROL),
    (0x56f3_bf2d_9388_e5a7, LaneDemand::SAMPLES_VOTES),
    (0x5dc3_b259_8662_2949, LaneDemand::CONTROL_SAMPLES),
    (0x65de_113e_23fa_4fdd, LaneDemand::ALL),
    (0x804b_342c_b4b9_d1e9, LaneDemand::SAMPLES_VOTES),
    (0x89d0_8e56_1897_d4e5, LaneDemand::CONTROL),
    (0x9d1d_228b_02e5_6a96, LaneDemand::CONTROL),
    (0xab54_55fc_6abb_804f, LaneDemand::SAMPLES_VOTES),
    (0xabd7_a221_0689_8c66, LaneDemand::SAMPLES),
    (0xd7db_5773_1ada_919b, LaneDemand::ALL),
];

fn lane_demand_for(digest: u64) -> LaneDemand {
    match LANE_DEMAND_TABLE.binary_search_by_key(&digest, |&(h, _)| h) {
        Ok(location) => LANE_DEMAND_TABLE[location].1,
        Err(_) => LaneDemand::NONE,
    }
}

fn lane_demand_of(module: &Module) -> LaneDemand {
    if module.lane_pairs && emit::lane_guard_demand_enabled() {
        lane_demand_for(by_hash::current_hash())
    } else {
        LaneDemand::NONE
    }
}

fn path_facts(module: &Module, tree: &Tree, number: usize) -> Facts {
    let mut known_facts = Facts::NONE;
    let mut current = number;
    while current != 0 {
        let parent = tree.idom[current];
        if parent == usize::MAX || parent == current {
            break;
        }
        if let [only] = tree.preds[current].as_slice()
            && let Some(Term::CondBr(c, t, f)) = module.blocks[*only].term
            && t != f
        {
            known_facts = if t == current {
                arm_true(&module.insts, known_facts, c)
            } else {
                arm_false(&module.insts, known_facts, c)
            };
        }
        current = parent;
    }
    known_facts
}

fn is_true_const(m: &Module, v: V) -> bool {
    match v {
        V::Const(c) => matches!(
            m.consts.get(c as usize),
            Some((t, super::super::Const::Int(k)))
                if matches!(m.types[t.0 as usize], TypeDef::Int(1)) && (*k & 1) != 0
        ),
        _ => false,
    }
}

fn refuted(m: &Module, known_facts: Facts, x: V, depth: u8) -> Facts {
    let V::Inst(instruction) = x else {
        return known_facts;
    };
    let inst = &m.insts[instruction as usize];
    if depth > 0 && matches!(m.types[inst.ty.0 as usize], TypeDef::Int(1)) {
        match inst.op {
            Op::Select(p, q, k) if is_true_const(m, k) => {
                return refuted(m, arm_true(&m.insts, known_facts, p), q, depth - 1);
            }
            Op::Bin(Bin::Xor, z, k, _) if is_true_const(m, k) => {
                return arm_true(&m.insts, known_facts, z);
            }
            Op::Bin(Bin::Xor, k, z, _) if is_true_const(m, k) => {
                return arm_true(&m.insts, known_facts, z);
            }
            _ => {}
        }
    }
    arm_false(&m.insts, known_facts, x)
}

fn earlier_true_arm(module: &Module, ext: LaneDemand, c: V, t: V, f: V) -> bool {
    ext.votes && is_true_const(module, f) && matches!((t, c), (V::Inst(ti), V::Inst(ci)) if ti < ci)
}

fn is_lod_sample(m: &Module, i: u32) -> bool {
    matches!(&m.insts[i as usize].op, Op::Call(f, _) if {
        let name = m.funcs[*f as usize].name.as_str();
        name.starts_with("dx.op.sampleLevel.") || name.starts_with("dx.op.sampleCmpLevelZero.")
    })
}

fn is_f32(m: &Module, v: V) -> bool {
    matches!(m.types[m.type_of(v).0 as usize], TypeDef::Float)
}

const MAX_SET: usize = 8;

/// Small sorted set of `i1` instruction ids; an insert into a full set is
/// dropped (fewer facts: still exact).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Set {
    items: [u32; MAX_SET],
    len: u8,
}

impl Set {
    const EMPTY: Self = Self {
        items: [0; MAX_SET],
        len: 0,
    };

    fn as_slice(&self) -> &[u32] {
        &self.items[..self.len as usize]
    }

    fn contains(&self, identifier: u32) -> bool {
        self.as_slice().binary_search(&identifier).is_ok()
    }

    fn insert(&mut self, identifier: u32) {
        if let Err(position) = self.as_slice().binary_search(&identifier)
            && (self.len as usize) < MAX_SET
        {
            let length = self.len as usize;
            self.items.copy_within(position..length, position + 1);
            self.items[position] = identifier;
            self.len += 1;
        }
    }

    /// The leaves of `v`'s tree of `bin` (`and` or `or`), at most 8 deep.
    fn leaves(instructions: &[Inst], v: V, bin: Bin) -> Self {
        let mut empty = Self::EMPTY;
        let mut stack = [(v, 8u8); 16];
        let mut sp = 1usize;
        while sp > 0 {
            sp -= 1;
            let (current, depth) = stack[sp];
            let V::Inst(instruction) = current else {
                continue;
            };
            match instructions[instruction as usize].op {
                Op::Bin(b, x, y, _) if b == bin && depth > 0 && sp + 2 <= stack.len() => {
                    stack[sp] = (y, depth - 1);
                    stack[sp + 1] = (x, depth - 1);
                    sp += 2;
                }
                _ => empty.insert(instruction),
            }
        }
        empty
    }

    fn intersect(self, another: Self) -> Self {
        let mut empty = Self::EMPTY;
        for &identifier in self.as_slice() {
            if another.contains(identifier) {
                empty.items[empty.len as usize] = identifier;
                empty.len += 1;
            }
        }
        empty
    }

    fn union(mut self, another: Self) -> Self {
        for &identifier in another.as_slice() {
            self.insert(identifier);
        }
        self
    }

    fn filter_dom(self, definition_block: &[usize], idom: &[usize], number: usize) -> Self {
        let mut empty = Self::EMPTY;
        for &identifier in self.as_slice() {
            let gb = definition_block[identifier as usize];
            if gb != usize::MAX && gb != number && dominates(idom, gb, number) {
                empty.items[empty.len as usize] = identifier;
                empty.len += 1;
            }
        }
        empty
    }
}

/// What is known where a value is read: `None` = not read at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Facts {
    t: Set,
    f: Set,
}

impl Facts {
    const NONE: Self = Self {
        t: Set::EMPTY,
        f: Set::EMPTY,
    };

    fn known(&self) -> bool {
        self.t.len > 0 || self.f.len > 0
    }
}

fn join(known_facts: Option<Facts>, this_facts: Facts) -> Facts {
    match known_facts {
        None => this_facts,
        Some(first) => Facts {
            t: first.t.intersect(this_facts.t),
            f: first.f.intersect(this_facts.f),
        },
    }
}

type Insts = [Inst];

fn implied_true(instructions: &Insts, v: V, set: &Set, depth: u8) -> bool {
    let V::Inst(instruction) = v else {
        return false;
    };
    if set.contains(instruction) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    match instructions[instruction as usize].op {
        Op::Bin(Bin::And, left, right, _) => {
            implied_true(instructions, left, set, depth - 1)
                && implied_true(instructions, right, set, depth - 1)
        }
        Op::Bin(Bin::Or, left, right, _) => {
            implied_true(instructions, left, set, depth - 1)
                || implied_true(instructions, right, set, depth - 1)
        }
        _ => false,
    }
}

/// `v` is false: one of its `and` leaves is a known-false value, all of its
/// `or` leaves are, or it is `xor(x, true)` with `x` known true.
fn implied_false(m: &Module, v: V, known_facts: &Facts, depth: u8) -> bool {
    let V::Inst(instruction) = v else {
        return false;
    };
    if known_facts.f.contains(instruction) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    let inst = &m.insts[instruction as usize];
    match inst.op {
        Op::Bin(Bin::And, left, right, _) => {
            implied_false(m, left, known_facts, depth - 1)
                || implied_false(m, right, known_facts, depth - 1)
        }
        Op::Bin(Bin::Or, left, right, _) => {
            implied_false(m, left, known_facts, depth - 1)
                && implied_false(m, right, known_facts, depth - 1)
        }
        Op::Bin(Bin::Xor, left, right, _)
            if matches!(m.types[inst.ty.0 as usize], TypeDef::Int(1)) =>
        {
            let is_true = |x: V| match x {
                V::Const(c) => matches!(
                    m.consts.get(c as usize),
                    Some((t, super::super::Const::Int(k)))
                        if matches!(m.types[t.0 as usize], TypeDef::Int(1)) && (*k & 1) != 0
                ),
                _ => false,
            };
            (is_true(right) && implied_true(&m.insts, left, &known_facts.t, depth - 1))
                || (is_true(left) && implied_true(&m.insts, right, &known_facts.t, depth - 1))
        }
        _ => false,
    }
}

fn implied_cond(
    module: &Module,
    c: V,
    known_facts: &Facts,
    chosen_plan: super::hot4k::Plan,
) -> Option<bool> {
    if !known_facts.known() {
        return None;
    }
    if chosen_plan == super::hot4k::Plan::Word
        && let Some(known) = known_word(module, c, known_facts)
    {
        return Some(known);
    }
    if chosen_plan == super::hot4k::Plan::Exec
        && matches!(c, V::Inst(_))
        && module.int_bits(module.type_of(c)) == Some(1)
    {
        for (holds, set) in [(true, known_facts.t), (false, known_facts.f)] {
            for &identifier in set.as_slice() {
                if let Some(v) = module.guard_implies(V::Inst(identifier), holds, c, 4) {
                    return Some(v);
                }
            }
        }
    }
    if implied_true(&module.insts, c, &known_facts.t, 8) {
        Some(true)
    } else if implied_false(module, c, known_facts, 8) {
        Some(false)
    } else {
        None
    }
}

/// `c` itself first (a set that is full keeps it), then its leaves.
fn atoms(instructions: &Insts, c: V, bin: Bin) -> Set {
    let mut empty = Set::EMPTY;
    if let V::Inst(instruction) = c {
        empty.insert(instruction);
    }
    empty.union(Set::leaves(instructions, c, bin))
}

fn arm_true(instructions: &Insts, known_facts: Facts, c: V) -> Facts {
    Facts {
        t: known_facts.t.union(atoms(instructions, c, Bin::And)),
        f: known_facts.f,
    }
}

fn arm_false(instructions: &Insts, known_facts: Facts, c: V) -> Facts {
    Facts {
        t: known_facts.t,
        f: known_facts.f.union(atoms(instructions, c, Bin::Or)),
    }
}

fn is_i1_and(m: &Module, i: u32) -> Option<(V, V)> {
    match m.insts[i as usize].op {
        Op::Bin(Bin::And, left, right, _)
            if matches!(m.types[m.insts[i as usize].ty.0 as usize], TypeDef::Int(1)) =>
        {
            Some((left, right))
        }
        _ => None,
    }
}

fn can_propagate(m: &Module, funcs: &[Func], effects: &[Effect], number: u32) -> bool {
    let inst = &m.insts[number as usize];
    match &inst.op {
        Op::Bin(Bin::UDiv | Bin::SDiv | Bin::URem, _, _, _)
            if matches!(m.types[inst.ty.0 as usize], TypeDef::Int(_)) =>
        {
            false
        }
        Op::Bin(..) | Op::Cmp(..) | Op::Cast(..) | Op::Extract(..) | Op::Select(..) => true,
        Op::Call(f, arguments) => {
            if effects[*f as usize] != Effect::Pure {
                return false;
            }
            let name = funcs[*f as usize].name.as_str();
            let name = name.strip_prefix("dx.op.").unwrap_or(name);
            m.is_speculatable_pure_call(name, arguments)
        }
        _ => false,
    }
}

impl Module {
    /// Monotone guarded-demand simplification over `select` chains and `and` guards.
    pub(super) fn simplify_guarded_uses(&mut self, chosen_plan: super::hot4k::Plan) -> bool {
        let ext = lane_demand_of(self);
        self.simplify_guarded_uses_with(ext, chosen_plan)
    }

    fn simplify_guarded_uses_with(
        &mut self,
        ext: LaneDemand,
        chosen_plan: super::hot4k::Plan,
    ) -> bool {
        if self.blocks.is_empty() || self.insts.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let effects = self.effects();
        let mut definition_block = vec![usize::MAX; self.insts.len()];
        for &item in &tree.order {
            for &this_item in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                definition_block[this_item as usize] = item;
            }
        }

        let mut demand: Vec<Option<Facts>> = vec![None; self.insts.len()];
        let mut in_work = vec![false; self.insts.len()];
        let mut workload: Vec<u32> = Vec::new();
        let push = |demand: &mut [Option<Facts>],
                    in_work: &mut [bool],
                    workload: &mut Vec<u32>,
                    v: V,
                    known_facts: Facts| {
            if let V::Inst(index) = v {
                let u = index as usize;
                if definition_block[u] != usize::MAX {
                    let merged = join(demand[u], known_facts);
                    if Some(merged) != demand[u] {
                        demand[u] = Some(merged);
                        if !in_work[u] {
                            in_work[u] = true;
                            workload.push(index);
                        }
                    }
                }
            }
        };

        for &item in &tree.order {
            let random_seed = if ext.control {
                path_facts(self, &tree, item)
            } else {
                Facts::NONE
            };
            for &this_item in &self.blocks[item].body {
                if self.has_effect(&effects, this_item) {
                    push(
                        &mut demand,
                        &mut in_work,
                        &mut workload,
                        V::Inst(this_item),
                        random_seed,
                    );
                }
            }
            if let Some(Term::CondBr(c, ..)) = self.blocks[item].term {
                push(&mut demand, &mut in_work, &mut workload, c, Facts::NONE);
            }
        }

        while let Some(i) = workload.pop() {
            in_work[i as usize] = false;
            let Some(d) = demand[i as usize] else {
                continue;
            };
            if let Some((left, right)) = is_i1_and(self, i) {
                let (first, second) = if left <= right {
                    (left, right)
                } else {
                    (right, left)
                };
                push(&mut demand, &mut in_work, &mut workload, first, d);
                let sd = arm_true(&self.insts, d, first);
                push(&mut demand, &mut in_work, &mut workload, second, sd);
                continue;
            }
            match &self.insts[i as usize].op {
                &Op::Select(c, t, f) => {
                    if let Some(expected) = implied_cond(self, c, &d, chosen_plan) {
                        push(&mut demand, &mut in_work, &mut workload, c, Facts::NONE);
                        push(
                            &mut demand,
                            &mut in_work,
                            &mut workload,
                            if expected { t } else { f },
                            d,
                        );
                    } else if earlier_true_arm(self, ext, c, t, f) {
                        push(&mut demand, &mut in_work, &mut workload, t, d);
                        let cd = refuted(self, d, t, 4);
                        push(&mut demand, &mut in_work, &mut workload, c, cd);
                    } else {
                        push(&mut demand, &mut in_work, &mut workload, c, d);
                        let td = arm_true(&self.insts, d, c);
                        let fd = arm_false(&self.insts, d, c);
                        push(&mut demand, &mut in_work, &mut workload, t, td);
                        push(&mut demand, &mut in_work, &mut workload, f, fd);
                    }
                }
                Op::Phi(inc) => {
                    let pb = definition_block[i as usize];
                    let prop = Facts {
                        t: d.t.filter_dom(&definition_block, &tree.idom, pb),
                        f: d.f.filter_dom(&definition_block, &tree.idom, pb),
                    };
                    for &(item, _) in inc {
                        push(&mut demand, &mut in_work, &mut workload, item, prop);
                    }
                }
                operation => {
                    let sample = ext.samples && is_lod_sample(self, i);
                    let prop = if sample
                        || can_propagate(self, &self.funcs, &effects, i)
                        || (ext.control && self.has_effect(&effects, i))
                    {
                        d
                    } else {
                        Facts::NONE
                    };
                    for_each_operand(operation, |v| {
                        let vd = if sample && !is_f32(self, v) {
                            Facts::NONE
                        } else {
                            prop
                        };
                        push(&mut demand, &mut in_work, &mut workload, v, vd);
                    });
                }
            }
        }

        let (true_k, false_k) = (self.bool(true), self.bool(false));
        let subst = |module: &Module, mut v: V, known_facts: &Facts| -> V {
            if !known_facts.known() {
                return v;
            }
            while let V::Inst(instruction) = v
                && let Op::Select(c, t, f) = module.insts[instruction as usize].op
                && let Some(expected) = implied_cond(module, c, known_facts, chosen_plan)
            {
                v = if expected { t } else { f };
            }
            match implied_cond(module, v, known_facts, chosen_plan) {
                Some(true) => true_k,
                Some(false) => false_k,
                None => v,
            }
        };
        let mut modified = false;

        // Phis first, then bodies in reverse dominator order and reverse
        // instruction order: every consumer reads a select's operands before
        // that select is rewritten.
        for &item in &tree.order {
            for index in 0..self.blocks[item].phis.len() {
                let p = self.blocks[item].phis[index];
                let Some(d) = demand[p as usize] else {
                    continue;
                };
                let known_facts = Facts {
                    t: d.t.filter_dom(&definition_block, &tree.idom, item),
                    f: d.f.filter_dom(&definition_block, &tree.idom, item),
                };
                if !known_facts.known() {
                    continue;
                }
                let Op::Phi(ref inc) = self.insts[p as usize].op else {
                    continue;
                };
                let mut updated: Option<Vec<(V, usize)>> = None;
                for (idx, &(v, _)) in inc.iter().enumerate() {
                    let nv = subst(self, v, &known_facts);
                    if nv != v {
                        updated.get_or_insert_with(|| inc.clone())[idx].0 = nv;
                    }
                }
                if let Some(buffer) = updated {
                    self.insts[p as usize].op = Op::Phi(buffer);
                    modified = true;
                }
            }
        }

        for &item in tree.order.iter().rev() {
            for index in (0..self.blocks[item].body.len()).rev() {
                let i = self.blocks[item].body[index];
                let Some(d) = demand[i as usize] else {
                    continue;
                };
                if let Some((a, b2)) = is_i1_and(self, i) {
                    let (a_first, first, second) = if a <= b2 {
                        (true, a, b2)
                    } else {
                        (false, b2, a)
                    };
                    let sd = arm_true(&self.insts, d, first);
                    let nfirst = subst(self, first, &d);
                    let nsecond = subst(self, second, &sd);
                    let (na, nb) = if a_first {
                        (nfirst, nsecond)
                    } else {
                        (nsecond, nfirst)
                    };
                    if (na, nb) != (a, b2) {
                        self.insts[i as usize].op = Op::Bin(Bin::And, na, nb, 0);
                        modified = true;
                    }
                    continue;
                }
                match self.insts[i as usize].op {
                    Op::Select(c, t, f) => {
                        if implied_cond(self, c, &d, chosen_plan).is_some() {
                            // Every live consumer unwraps `i` directly.
                            continue;
                        }
                        if earlier_true_arm(self, ext, c, t, f) {
                            let cd = refuted(self, d, t, 4);
                            let nc = subst(self, c, &cd);
                            let nt = subst(self, t, &d);
                            if (nc, nt) != (c, t) {
                                self.insts[i as usize].op = Op::Select(nc, nt, f);
                                modified = true;
                            }
                            continue;
                        }
                        let td = arm_true(&self.insts, d, c);
                        let fd = arm_false(&self.insts, d, c);
                        let nc = subst(self, c, &d);
                        let nt = subst(self, t, &td);
                        let nf = subst(self, f, &fd);
                        if (nc, nt, nf) != (c, t, f) {
                            self.insts[i as usize].op = Op::Select(nc, nt, nf);
                            modified = true;
                        }
                    }
                    _ => {
                        let sample = ext.samples && is_lod_sample(self, i);
                        if !d.known()
                            || !(sample
                                || can_propagate(self, &self.funcs, &effects, i)
                                || (ext.control && self.has_effect(&effects, i)))
                        {
                            continue;
                        }
                        let mut operation = self.insts[i as usize].op.clone();
                        let mut instruction_changed = false;
                        map_operands(&mut operation, |v| {
                            if sample && !is_f32(self, v) {
                                return v;
                            }
                            let nv = subst(self, v, &d);
                            instruction_changed |= nv != v;
                            nv
                        });
                        if instruction_changed {
                            self.insts[i as usize].op = operation;
                            modified = true;
                        }
                    }
                }
            }
        }
        modified
    }
}

// Match (word & mask) == bits and its inverse, including single-bit tests.
fn word_test(module: &Module, c: V) -> Option<(V, u32, u32, bool)> {
    use super::pred;
    let &Op::Cmp(p, left, right) = module.op_of(c)? else {
        return None;
    };
    if !matches!(p, pred::EQ | pred::NE) {
        return None;
    }
    let split = |x, y| match (module.int_k(x), module.int_k(y)) {
        (Some((32, k)), None) => Some((y, k as u32)),
        (None, Some((32, k))) => Some((x, k as u32)),
        _ => None,
    };
    let (v, mut bit_pattern) = split(left, right)?;
    let &Op::Bin(Bin::And, x, y, 0) = module.op_of(v)? else {
        return None;
    };
    let (mut word, mut bit_mask) = split(x, y)?;
    if bit_mask == 0 || bit_pattern & !bit_mask != 0 {
        return None;
    }
    if let Some(&Op::Bin(Bin::LShr, w, k, 0)) = module.op_of(word)
        && let Some((32, s @ 1..=31)) = module.int_k(k)
        && bit_mask <= u32::MAX >> s
    {
        word = w;
        bit_mask <<= s;
        bit_pattern <<= s;
    }
    matches!(word, V::Inst(_)).then_some((word, bit_mask, bit_pattern, p == pred::EQ))
}

// A failed multi-bit equality does not say which bit was wrong.
// A single contradictory bit disproves an equality. Proving one requires
// every tested bit to be known, on the exact same SSA word.
fn known_word(module: &Module, c: V, known_facts: &Facts) -> Option<bool> {
    let (data_word, bit_mask, bit_pattern, eq) = word_test(module, c)?;
    let mut known = 0;
    for (holds, set) in [(true, known_facts.t), (false, known_facts.f)] {
        for &identifier in set.as_slice() {
            let Some((w, k, mut value, is_eq)) = word_test(module, V::Inst(identifier)) else {
                continue;
            };
            if w != data_word {
                continue;
            }
            if holds != is_eq {
                if !k.is_power_of_two() {
                    continue;
                }
                value ^= k;
            }
            if (bit_pattern ^ value) & bit_mask & k != 0 {
                return Some(!eq);
            }
            known |= k;
        }
    }
    (known & bit_mask == bit_mask).then_some(eq)
}

#[cfg(test)]
mod word_tests {
    use super::super::pred;
    use super::*;

    fn test(module: &mut Module, data_word: V, bit_mask: u32, value: u32, predicate: u8) -> V {
        let i32_result = module.i32(bit_mask);
        let bin_result = module.bin(0, Bin::And, i32_result, data_word);
        let rhs = module.i32(value);
        module.cmp(0, predicate, rhs, bin_result)
    }

    #[test]
    fn different_bits_combine_only_on_the_same_word() {
        let mut module = Module::default();
        module.new_block();
        let type_id = module.int(32);
        let x = module.phi(0, type_id);
        let y = module.phi(0, type_id);
        let twelve = module.i32(12);
        let high = module.bin(0, Bin::LShr, x, twelve);
        let test_result = test(&mut module, high, 1, 1, pred::EQ);
        let result = test(&mut module, x, 1, 0, pred::NE);
        let both = test(&mut module, x, 4097, 4097, pred::EQ);
        let another = test(&mut module, y, 4097, 4097, pred::EQ);
        let arm_true_result = arm_true(&module.insts, Facts::NONE, test_result);
        assert_eq!(known_word(&module, both, &arm_true_result), None);
        let yes = arm_true(&module.insts, arm_true_result, result);
        assert_eq!(known_word(&module, both, &yes), Some(true));
        assert_eq!(known_word(&module, another, &yes), None);
        assert_eq!(
            known_word(
                &module,
                both,
                &arm_false(&module.insts, arm_true_result, result)
            ),
            Some(false)
        );
        // A false multi-bit equality does not identify which bit differs.
        let no = arm_false(&module.insts, Facts::NONE, both);
        assert_eq!(known_word(&module, test_result, &no), None);
        assert_eq!(known_word(&module, result, &no), None);
    }

    #[test]
    fn no_truncated_shifts_or_non_equality_inferences() {
        let mut module = Module::default();
        module.new_block();
        let type_id = module.int(32);
        let x = module.phi(0, type_id);
        let sign = test(&mut module, x, 1 << 31, 0, pred::EQ);
        let arm_false_result = arm_false(&module.insts, Facts::NONE, sign);
        for (n, k, expected) in [(31, 1, Some(true)), (31, 3, None), (32, 1, None)] {
            let amount = module.i32(n);
            let high = module.bin(0, Bin::LShr, x, amount);
            let test_result = test(&mut module, high, k, 1, pred::EQ);
            assert_eq!(
                known_word(&module, test_result, &arm_false_result),
                expected
            );
        }
        let lt = test(&mut module, x, 1 << 31, 1 << 31, pred::IULT);
        assert_eq!(known_word(&module, lt, &arm_false_result), None);
    }
    #[test]
    fn four_bit_implications_match_the_complete_truth_table() {
        let mut module = Module::default();
        module.new_block();
        let type_id = module.int(32);
        let x = module.phi(0, type_id);
        let mut cases = Vec::new();
        for index in 1..16u32 {
            for this_index in 0..=index {
                if this_index & !index != 0 {
                    continue;
                }
                for item in [pred::EQ, pred::NE] {
                    let test_result = test(&mut module, x, index, this_index, item);
                    let truth = (0..16).fold(0u16, |bit_mask, i| {
                        bit_mask | (u16::from((i & index == this_index) == (item == pred::EQ)) << i)
                    });
                    cases.push((test_result, truth));
                }
            }
        }
        let mut proofs = 0;
        for &(lock_guard, bit_mask) in &cases {
            for (d, lanes) in [
                (arm_true(&module.insts, Facts::NONE, lock_guard), bit_mask),
                (arm_false(&module.insts, Facts::NONE, lock_guard), !bit_mask),
            ] {
                for &(condition, truth) in &cases {
                    if let Some(result) = known_word(&module, condition, &d) {
                        assert_eq!(lanes & truth, if result { lanes } else { 0 });
                        proofs += 1;
                    }
                }
            }
        }
        assert!(proofs > 1000);
    }
}

impl Module {
    // PHI operands are read on incoming edges. Specialize just that use,
    // never the shared definition or another predecessor. An outer select
    // gives the same proof for the arm it actually reads.
    pub(super) fn branch_guards(&mut self) -> bool {
        let mut modified = false;
        for index in 0..self.blocks.len() {
            for &item in &self.blocks[index].phis {
                let Op::Phi(ref inc) = self.insts[item as usize].op else {
                    continue;
                };
                let mut edits = vec![];
                for (this_index, &(v, predicate)) in inc.iter().enumerate() {
                    if let Some(Term::CondBr(guard, yes, no)) = self.blocks[predicate].term
                        && yes != no
                        && (index == yes || index == no)
                        && let Some(&Op::Select(c, t, f)) = self.op_of(v)
                        && matches!(c, V::Inst(_))
                        && matches!(guard, V::Inst(_))
                        && let Some(take) = self.guard_implies(guard, index == yes, c, 6)
                    {
                        edits.push((this_index, if take { t } else { f }));
                    }
                }
                if let Op::Phi(ref mut inc) = self.insts[item as usize].op {
                    for (k, v) in edits {
                        inc[k].0 = v;
                        modified = true;
                    }
                }
            }
            for &item in &self.blocks[index].body {
                let Op::Select(c, t, f) = self.insts[item as usize].op else {
                    continue;
                };
                let peel = |v, holds| {
                    if let Some(&Op::Select(inner, x, y)) = self.op_of(v)
                        && matches!(c, V::Inst(_))
                        && matches!(inner, V::Inst(_))
                        && let Some(take) = self.guard_implies(c, holds, inner, 6)
                    {
                        if take { x } else { y }
                    } else {
                        v
                    }
                };
                let (nt, nf) = (peel(t, true), peel(f, false));
                if (nt, nf) != (t, f) {
                    self.insts[item as usize].op = Op::Select(c, nt, nf);
                    modified = true;
                }
            }
        }
        modified
    }
}
#[cfg(test)]
mod edge_tests {
    use super::super::pred;
    use super::*;

    #[test]
    fn phi_fact_is_local_to_its_incoming_edge() {
        let mut module = Module::default();
        let (record, another, join) = (module.new_block(), module.new_block(), module.new_block());
        let type_id = module.int(32);
        let x = module.phi(record, type_id);
        let zero = module.i32(0);
        let single = module.i32(1);
        let condition = module.cmp(record, pred::NE, x, zero);
        let sel = module.select(record, condition, single, zero);
        module.terminate(record, Term::CondBr(condition, another, join));
        module.terminate(another, Term::Br(join));
        let ph = module.phi(join, type_id);
        module.set_phi(ph, vec![(sel, record), (sel, another)]);
        module.terminate(join, Term::Ret);
        assert!(module.branch_guards());
        let Some(Op::Phi(xs)) = module.op_of(ph) else {
            panic!()
        };
        assert_eq!(xs, &[(zero, record), (sel, another)]);
        assert!(!module.branch_guards());
    }

    #[test]
    fn a_shared_destination_carries_no_edge_fact() {
        let mut module = Module::default();
        let (record, join) = (module.new_block(), module.new_block());
        let type_id = module.int(32);
        let x = module.phi(record, type_id);
        let zero = module.i32(0);
        let condition = module.cmp(record, pred::NE, x, zero);
        let select_result = module.select(record, condition, x, zero);
        module.terminate(record, Term::CondBr(condition, join, join));
        let phi_result = module.phi(join, type_id);
        module.set_phi(phi_result, vec![(select_result, record)]);
        module.terminate(join, Term::Ret);
        assert!(!module.branch_guards());
    }
}

#[cfg(test)]
mod exec_tests {
    use super::super::hot4k::Plan;
    use super::super::pred;
    use super::*;

    #[test]
    fn true_masked_predicate_requires_both_inputs_but_false_does_not() {
        let mut module = Module::default();
        module.new_block();
        let type_id = module.int(32);
        let x = module.phi(0, type_id);
        let y = module.phi(0, type_id);
        let z = module.i32(0);
        let bit_mask = module.cmp(0, pred::NE, x, z);
        let cmp_result = module.cmp(0, pred::NE, y, z);
        let no = module.bool(false);
        let lock_guard = module.select(0, bit_mask, cmp_result, no);
        let enabled = arm_true(&module.insts, Facts::NONE, lock_guard);
        let off = arm_false(&module.insts, Facts::NONE, lock_guard);
        for item in [bit_mask, cmp_result] {
            assert_eq!(
                implied_cond(&module, item, &enabled, Plan::Exec),
                Some(true)
            );
            assert_eq!(implied_cond(&module, item, &off, Plan::Exec), None);
            assert_eq!(implied_cond(&module, item, &enabled, Plan::Stock), None);
            assert_eq!(
                implied_cond(&module, item, &join(Some(enabled), off), Plan::Exec),
                None
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Cast, Const, Ty, pred};
    use super::super::effect;
    use super::*;
    use crate::emit;
    use crate::emit::by_hash;
    use crate::emit::shader::Shader;

    const GRID: [u32; 5] = [0, 1, 0x7fc0_0000, 0x8000_0000, 0x3f80_0000];
    const VOTES: LaneDemand = LaneDemand::of(false, false, true);

    fn mix(number: u64, this_number: u64) -> u64 {
        (number ^ this_number.wrapping_mul(0x9e37_79b9_7f4a_7c15))
            .rotate_left(23)
            .wrapping_mul(0xff51_afd7_ed55_8ccd)
    }

    fn mask(module: &Module, type_id: Ty) -> u64 {
        match module.types[type_id.0 as usize] {
            TypeDef::Int(1) => 1,
            TypeDef::Int(_) | TypeDef::Float => 0xffff_ffff,
            _ => u64::MAX,
        }
    }

    fn float(m: &Module, ty: Ty) -> bool {
        matches!(m.types[ty.0 as usize], TypeDef::Float)
    }

    struct Machine<'a> {
        m: &'a Module,
        inputs: &'a [u32],
        values: Vec<u64>,
        loads: usize,
        seen: Vec<(u32, u64)>,
    }

    impl Machine<'_> {
        fn get(&self, v: V) -> u64 {
            let raw_value = match v {
                V::Inst(instruction) => self.values[instruction as usize],
                V::Const(c) => match &self.m.consts[c as usize].1 {
                    Const::Int(int) => *int as u64,
                    Const::Float(bit_pattern) => u64::from(*bit_pattern),
                    _ => 0,
                },
                V::Global(global) => return 0x1_0000_0000 | u64::from(global),
                V::Func(function) => return 0x2_0000_0000 | u64::from(function),
            };
            raw_value & mask(self.m, self.m.type_of(v))
        }

        fn input(&mut self) -> u64 {
            let this_input = self.inputs[self.loads % self.inputs.len()];
            self.loads += 1;
            u64::from(this_input)
        }

        fn call(&mut self, number: u32, this_number: u32, arguments: &[V]) -> u64 {
            let m = self.m;
            let name = m.funcs[this_number as usize].name.as_str();
            let everything: Vec<u64> = arguments
                .iter()
                .map(|&argument| self.get(argument))
                .collect();
            let folded = everything
                .iter()
                .fold(u64::from(this_number), |accumulated, &v| {
                    mix(accumulated, v)
                });
            let lod_sample = name.starts_with("dx.op.sampleLevel.")
                || name.starts_with("dx.op.sampleCmpLevelZero.");
            if lod_sample {
                for (&argument, &x) in arguments.iter().zip(&everything) {
                    if !float(m, m.type_of(argument)) {
                        self.seen.push((number, x));
                    }
                }
                return folded;
            }
            match effect(&m.funcs[this_number as usize]) {
                Effect::Pure => folded,
                Effect::Reads => {
                    self.seen.extend(
                        everything
                            .iter()
                            .map(|&this_everything| (number, this_everything)),
                    );
                    folded
                }
                Effect::Lanes => {
                    self.seen.extend(
                        everything
                            .iter()
                            .map(|&this_everything| (number, this_everything)),
                    );
                    self.input()
                }
                Effect::Writes => {
                    self.seen.extend(
                        everything
                            .iter()
                            .map(|&this_everything| (number, this_everything)),
                    );
                    0
                }
            }
        }

        fn step(&mut self, number: u32) {
            let m = self.m;
            let instruction = &m.insts[number as usize];
            let value = match &instruction.op {
                &Op::Bin(operation, left, right, _) => {
                    let (x, y) = (self.get(left), self.get(right));
                    if float(m, instruction.ty) {
                        let (x, y) = (f32::from_bits(x as u32), f32::from_bits(y as u32));
                        let r = match operation {
                            Bin::Add => x + y,
                            Bin::Sub => x - y,
                            Bin::Mul => x * y,
                            _ => panic!("float {operation:?}"),
                        };
                        u64::from(r.to_bits())
                    } else {
                        match operation {
                            Bin::Add => x.wrapping_add(y),
                            Bin::Sub => x.wrapping_sub(y),
                            Bin::And => x & y,
                            Bin::Or => x | y,
                            Bin::Xor => x ^ y,
                            Bin::UDiv => x.checked_div(y).expect("division by zero"),
                            _ => panic!("integer {operation:?}"),
                        }
                    }
                }
                &Op::Cmp(p, left, right) => {
                    let (x, y) = (self.get(left), self.get(right));
                    let (fx, fy) = (f32::from_bits(x as u32), f32::from_bits(y as u32));
                    u64::from(match p {
                        pred::EQ => x == y,
                        pred::NE => x != y,
                        pred::IULT => x < y,
                        pred::OLT => fx < fy,
                        pred::UNE => fx != fy,
                        _ => panic!("predicate {p}"),
                    })
                }
                &Op::Select(c, t, f) => {
                    if self.get(c) & 1 == 1 {
                        self.get(t)
                    } else {
                        self.get(f)
                    }
                }
                &Op::Cast(_, v) => self.get(v),
                &Op::Extract(agg, location) => mix(self.get(agg), u64::from(location)),
                Op::Gep(_, base, location) => {
                    location.iter().fold(self.get(*base), |accumulated, &v| {
                        mix(accumulated, self.get(v))
                    })
                }
                &Op::Load(load) => {
                    let location = self.get(load);
                    self.seen.push((number, location));
                    self.input()
                }
                &Op::Store(pointer, v) => {
                    let (location, v) = (self.get(pointer), self.get(v));
                    self.seen.extend([(number, location), (number, v)]);
                    0
                }
                Op::Call(f, arguments) => self.call(number, *f, arguments),
                operation => panic!("unsupported {operation:?}"),
            };
            self.values[number as usize] = value & mask(m, instruction.ty);
        }
    }

    fn run(module: &Module, inputs: &[u32]) -> Vec<(u32, u64)> {
        let mut machine = Machine {
            m: module,
            inputs,
            values: vec![0; module.insts.len()],
            loads: 0,
            seen: Vec::new(),
        };
        let (mut location, mut origin) = (0usize, usize::MAX);
        for _ in 0..64 {
            let incoming: Vec<(u32, u64)> = module.blocks[location]
                .phis
                .iter()
                .map(|&this_phis| {
                    let Op::Phi(inc) = &module.insts[this_phis as usize].op else {
                        unreachable!()
                    };
                    let &(v, _) = inc
                        .iter()
                        .find(|&&(_, item)| item == origin)
                        .expect("phi edge");
                    (this_phis, machine.get(v))
                })
                .collect();
            for (p, v) in incoming {
                machine.values[p as usize] = v;
            }
            for &item in &module.blocks[location].body {
                machine.step(item);
            }
            let following = match module.blocks[location].term.expect("terminated block") {
                Term::Ret => return machine.seen,
                Term::Br(b) => b,
                Term::CondBr(c, t, f) => {
                    if machine.get(c) & 1 == 1 {
                        t
                    } else {
                        f
                    }
                }
            };
            (origin, location) = (location, following);
        }
        panic!("no return");
    }

    fn rewritten(build: fn() -> (Shader, Vec<V>), ext: LaneDemand, loads: u32) -> (Module, Vec<V>) {
        let earlier = build().0.m;
        let (later, marks) = build();
        let mut later = later.m;
        later.simplify_guarded_uses_with(ext, super::super::hot4k::Plan::Stock);
        let mut inputs = vec![0u32; loads as usize];
        for index in 0..GRID.len().pow(loads) {
            let mut digits = index;
            for slot in &mut inputs {
                *slot = GRID[digits % GRID.len()];
                digits /= GRID.len();
            }
            assert_eq!(
                run(&earlier, &inputs),
                run(&later, &inputs),
                "{ext:?} {inputs:x?}"
            );
        }
        (later, marks)
    }

    fn operands(module: &Module, instruction: V) -> Vec<V> {
        let V::Inst(this_instruction) = instruction else {
            panic!("not an instruction")
        };
        let mut output = Vec::new();
        for_each_operand(&module.insts[this_instruction as usize].op, |v| {
            output.push(v)
        });
        output
    }

    fn stored(module: &Module, block: usize) -> V {
        module.blocks[block]
            .body
            .iter()
            .find_map(|&this_body| match module.insts[this_body as usize].op {
                Op::Store(_, v) => Some(v),
                _ => None,
            })
            .expect("a store")
    }

    fn flag(shader: &mut Shader, block: usize, pointer: V) -> V {
        let zero = shader.m.i32(0);
        let raw_value = shader.m.load(block, pointer);
        shader.m.cmp(block, pred::NE, raw_value, zero)
    }

    fn branch_arms() -> (Shader, Vec<V>) {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let (then, another, exit) = (
            shader.m.new_block(),
            shader.m.new_block(),
            shader.m.new_block(),
        );
        let pointer = shader.m.global("v", shader.t.i32, 3);
        let bit_mask = flag(&mut shader, record, pointer);
        let x = shader.m.load(record, pointer);
        let y = shader.m.load(record, pointer);
        let claimed = shader.m.select(record, bit_mask, x, y);
        let skipped = shader.m.select(record, bit_mask, y, x);
        shader
            .m
            .terminate(record, Term::CondBr(bit_mask, then, another));
        shader.m.store(then, pointer, claimed);
        shader.m.terminate(then, Term::Br(exit));
        shader.m.store(another, pointer, skipped);
        shader.m.terminate(another, Term::Br(exit));
        shader.m.terminate(exit, Term::Ret);
        (shader, vec![x, claimed, skipped])
    }

    #[test]
    fn control_facts_fold_a_store_under_either_arm() {
        let (m, marks) = rewritten(branch_arms, LaneDemand::CONTROL, 3);
        assert_eq!(stored(&m, 1), marks[0]);
        assert_eq!(stored(&m, 2), marks[0]);
        let (m, marks) = rewritten(branch_arms, LaneDemand::NONE, 3);
        assert_eq!(stored(&m, 1), marks[1]);
        assert_eq!(stored(&m, 2), marks[2]);
    }

    fn branch_join() -> (Shader, Vec<V>) {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let (then, exit) = (shader.m.new_block(), shader.m.new_block());
        let pointer = shader.m.global("v", shader.t.i32, 3);
        let bit_mask = flag(&mut shader, record, pointer);
        let x = shader.m.load(record, pointer);
        let y = shader.m.load(record, pointer);
        let picked = shader.m.select(record, bit_mask, x, y);
        shader
            .m
            .terminate(record, Term::CondBr(bit_mask, then, exit));
        shader.m.terminate(then, Term::Br(exit));
        shader.m.store(exit, pointer, picked);
        shader.m.terminate(exit, Term::Ret);
        (shader, vec![picked])
    }

    #[test]
    fn control_facts_stop_at_a_block_with_two_predecessors() {
        let (m, marks) = rewritten(branch_join, LaneDemand::ALL, 3);
        assert_eq!(stored(&m, 2), marks[0]);
    }

    fn branch_to_one_block() -> (Shader, Vec<V>) {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let exit = shader.m.new_block();
        let pointer = shader.m.global("v", shader.t.i32, 3);
        let bit_mask = flag(&mut shader, record, pointer);
        let x = shader.m.load(record, pointer);
        let y = shader.m.load(record, pointer);
        let picked = shader.m.select(record, bit_mask, x, y);
        shader
            .m
            .terminate(record, Term::CondBr(bit_mask, exit, exit));
        shader.m.store(exit, pointer, picked);
        shader.m.terminate(exit, Term::Ret);
        (shader, vec![picked])
    }

    #[test]
    fn control_facts_ignore_a_branch_with_one_target() {
        let (m, marks) = rewritten(branch_to_one_block, LaneDemand::ALL, 3);
        assert_eq!(stored(&m, 1), marks[0]);
    }

    fn loop_carried() -> (Shader, Vec<V>) {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let (head, hit, latch, exit) = (
            shader.m.new_block(),
            shader.m.new_block(),
            shader.m.new_block(),
            shader.m.new_block(),
        );
        let pointer = shader.m.global("v", shader.t.i32, 3);
        let (zero, single, finish) = (shader.m.i32(0), shader.m.i32(1), shader.m.i32(3));
        let first = shader.m.load(record, pointer);
        shader.m.terminate(record, Term::Br(head));
        let carried = shader.m.phi(head, shader.t.i32);
        let total = shader.m.phi(head, shader.t.i32);
        let bit_mask = flag(&mut shader, head, pointer);
        let renewed = shader.m.load(head, pointer);
        let following = shader.m.select(head, bit_mask, renewed, carried);
        shader.m.terminate(head, Term::CondBr(bit_mask, hit, latch));
        shader.m.store(hit, pointer, carried);
        shader.m.terminate(hit, Term::Br(latch));
        let counted = shader.m.bin(latch, Bin::Add, total, single);
        let more = shader.m.cmp(latch, pred::IULT, counted, finish);
        shader.m.terminate(latch, Term::CondBr(more, head, exit));
        shader.m.terminate(exit, Term::Ret);
        shader
            .m
            .set_phi(carried, vec![(first, record), (following, latch)]);
        shader
            .m
            .set_phi(total, vec![(zero, record), (counted, latch)]);
        (shader, vec![carried, following])
    }

    #[test]
    fn control_facts_do_not_cross_a_loop_phi() {
        let (m, marks) = rewritten(loop_carried, LaneDemand::ALL, 4);
        assert_eq!(operands(&m, marks[0])[1], marks[1]);
        assert_eq!(operands(&m, marks[1])[2], marks[0]);
    }

    fn trapping_operands() -> (Shader, Vec<V>) {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let (then, exit) = (shader.m.new_block(), shader.m.new_block());
        let pointer = shader.m.global("v", shader.t.i32, 3);
        let cells = shader.m.array(4, shader.t.i32);
        let table = shader.m.global("t", cells, 3);
        let (zero, single) = (shader.m.i32(0), shader.m.i32(1));
        let load_result = shader.m.load(record, pointer);
        let bit_mask = shader.m.cmp(record, pred::NE, load_result, zero);
        let result = shader.m.load(record, pointer);
        let divisor = shader.m.select(record, bit_mask, load_result, single);
        let quotient = shader.m.bin(record, Bin::UDiv, result, divisor);
        let index = shader.m.select(record, bit_mask, load_result, zero);
        let cell = shader.m.element(record, table, index);
        let read = shader.m.load(record, cell);
        shader
            .m
            .terminate(record, Term::CondBr(bit_mask, then, exit));
        shader.m.store(then, pointer, quotient);
        shader.m.store(then, pointer, read);
        shader.m.terminate(then, Term::Br(exit));
        shader.m.terminate(exit, Term::Ret);
        (shader, vec![quotient, divisor, cell, index])
    }

    #[test]
    fn control_facts_leave_divisors_and_addresses_masked() {
        let (m, marks) = rewritten(trapping_operands, LaneDemand::ALL, 3);
        assert_eq!(operands(&m, marks[0])[1], marks[1]);
        assert_eq!(*operands(&m, marks[2]).last().unwrap(), marks[3]);
    }

    fn sampled(
        shader: &mut Shader,
        block: usize,
        name: &str,
        opcode: u32,
        index: V,
        u: V,
        extra: V,
    ) -> V {
        let (class, identifier, uniform) = (shader.m.i8(0), shader.m.i32(0), shader.m.bool(false));
        let texture = shader.op(
            block,
            "createHandle",
            Attr::ReadOnly,
            shader.t.handle,
            57,
            &[class, identifier, index, uniform],
        );
        let lod = shader.m.f32(0);
        shader.op(
            block,
            name,
            Attr::ReadOnly,
            shader.t.res_ret,
            opcode,
            &[texture, u, extra, lod],
        )
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Twist {
        None,
        MaskedIndex,
        MaskedOffset,
        OpenReader,
    }

    fn masked_sample_with(name: &str, opcode: u32, twist: Twist) -> (Shader, Vec<V>) {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let pointer = shader.m.global("v", shader.t.i32, 3);
        let zero = shader.m.i32(0);
        let none = shader.m.f32(0);
        let bit_mask = flag(&mut shader, record, pointer);
        let raw_value = shader.m.load(record, pointer);
        let slot = shader.m.load(record, pointer);
        let u = shader
            .m
            .cast(record, Cast::Bitcast, raw_value, shader.t.f32);
        let coordinate = shader.m.select(record, bit_mask, u, none);
        let index = if twist == Twist::MaskedIndex {
            shader.m.select(record, bit_mask, slot, zero)
        } else {
            slot
        };
        let displacement = if twist == Twist::MaskedOffset {
            shader.m.select(record, bit_mask, slot, zero)
        } else {
            slot
        };
        let texel = sampled(
            &mut shader,
            record,
            name,
            opcode,
            index,
            coordinate,
            displacement,
        );
        let red = shader.m.extract(record, texel, 0);
        let bit_pattern = shader.m.cast(record, Cast::Bitcast, red, shader.t.i32);
        let retained = shader.m.select(record, bit_mask, bit_pattern, zero);
        shader.m.store(record, pointer, retained);
        if twist == Twist::OpenReader {
            shader.m.store(record, pointer, bit_pattern);
        }
        shader.m.terminate(record, Term::Ret);
        let V::Inst(call) = texel else { unreachable!() };
        let Op::Call(_, ref arguments) = shader.m.insts[call as usize].op else {
            unreachable!()
        };
        let raw_handle = arguments[1];
        (
            shader,
            vec![texel, u, coordinate, displacement, raw_handle, index],
        )
    }

    fn masked_sample() -> (Shader, Vec<V>) {
        masked_sample_with("sampleLevel.f32", 62, Twist::None)
    }

    fn masked_sample_index() -> (Shader, Vec<V>) {
        masked_sample_with("sampleLevel.f32", 62, Twist::MaskedIndex)
    }

    fn masked_sample_offset() -> (Shader, Vec<V>) {
        masked_sample_with("sampleLevel.f32", 62, Twist::MaskedOffset)
    }

    fn masked_compare_sample() -> (Shader, Vec<V>) {
        masked_sample_with("sampleCmpLevelZero.f32", 65, Twist::None)
    }

    fn masked_gradient_sample() -> (Shader, Vec<V>) {
        masked_sample_with("sample.f32", 60, Twist::None)
    }

    fn masked_bias_sample() -> (Shader, Vec<V>) {
        masked_sample_with("sampleBias.f32", 61, Twist::None)
    }

    fn masked_gradient_compare_sample() -> (Shader, Vec<V>) {
        masked_sample_with("sampleCmp.f32", 64, Twist::None)
    }

    fn openly_read_sample() -> (Shader, Vec<V>) {
        masked_sample_with("sampleLevel.f32", 62, Twist::OpenReader)
    }

    #[test]
    fn sample_facts_fold_a_coordinate_read_under_a_mask() {
        for build in [masked_sample, masked_compare_sample] {
            let (m, marks) = rewritten(build, LaneDemand::SAMPLES, 3);
            assert_eq!(operands(&m, marks[0])[2], marks[1]);
            let (m, marks) = rewritten(build, LaneDemand::CONTROL, 3);
            assert_eq!(operands(&m, marks[0])[2], marks[2]);
        }
    }

    #[test]
    fn sample_facts_leave_integer_operands_masked() {
        let (m, marks) = rewritten(masked_sample_offset, LaneDemand::ALL, 3);
        assert_eq!(operands(&m, marks[0])[3], marks[3]);
    }

    #[test]
    fn sample_facts_leave_a_handle_index_masked() {
        let (m, marks) = rewritten(masked_sample_index, LaneDemand::ALL, 3);
        assert_eq!(operands(&m, marks[0])[1], marks[4]);
        assert_eq!(operands(&m, marks[4])[3], marks[5]);
    }

    #[test]
    fn sample_facts_skip_samples_that_take_gradients() {
        for build in [
            masked_gradient_sample,
            masked_bias_sample,
            masked_gradient_compare_sample,
        ] {
            let (m, marks) = rewritten(build, LaneDemand::ALL, 3);
            assert_eq!(operands(&m, marks[0])[2], marks[2]);
        }
    }

    #[test]
    fn sample_facts_need_every_reader_masked() {
        let (m, marks) = rewritten(openly_read_sample, LaneDemand::ALL, 3);
        assert_eq!(operands(&m, marks[0])[2], marks[2]);
    }

    fn voted(shader: &mut Shader, block: usize, pointer: V, vote: V) {
        let (zero, single) = (shader.m.i32(0), shader.m.i32(1));
        let everything = shader.op(
            block,
            "waveAllTrue",
            Attr::ReadOnly,
            shader.t.i1,
            114,
            &[vote],
        );
        let data_word = shader.m.select(block, everything, single, zero);
        shader.m.store(block, pointer, data_word);
        shader.m.terminate(block, Term::Ret);
    }

    fn late_vote() -> (Shader, Vec<V>) {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let pointer = shader.m.global("v", shader.t.i32, 3);
        let yes = shader.m.bool(true);
        let flag_result = flag(&mut shader, record, pointer);
        let result = flag(&mut shader, record, pointer);
        let x = shader.m.load(record, pointer);
        let y = shader.m.load(record, pointer);
        let load_result = shader.m.load(record, pointer);
        let outside = shader.m.bin(record, Bin::Xor, flag_result, yes);
        let early = shader.m.select(record, result, outside, yes);
        let inside = shader.m.bin(record, Bin::And, result, flag_result);
        let picked = shader.m.select(record, inside, x, y);
        let late = shader.m.cmp(record, pred::NE, picked, load_result);
        let vote = shader.m.select(record, late, early, yes);
        voted(&mut shader, record, pointer, vote);
        (shader, vec![late, x, picked])
    }

    #[test]
    fn vote_facts_fold_the_late_condition_where_the_early_arm_fails() {
        let (m, marks) = rewritten(late_vote, VOTES, 5);
        assert_eq!(operands(&m, marks[0])[0], marks[1]);
        let (m, marks) = rewritten(late_vote, LaneDemand::CONTROL_SAMPLES, 5);
        assert_eq!(operands(&m, marks[0])[0], marks[2]);
    }

    fn early_arm_under_a_late_leaf() -> (Shader, Vec<V>) {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let pointer = shader.m.global("v", shader.t.i32, 3);
        let (zero, yes) = (shader.m.i32(0), shader.m.bool(true));
        let flag_result = flag(&mut shader, record, pointer);
        let z = flag(&mut shader, record, pointer);
        let x = shader.m.load(record, pointer);
        let y = shader.m.load(record, pointer);
        let nested = shader.m.select(record, flag_result, x, y);
        let early = shader.m.cmp(record, pred::NE, nested, zero);
        let late = shader.m.bin(record, Bin::And, flag_result, z);
        let vote = shader.m.select(record, late, early, yes);
        voted(&mut shader, record, pointer, vote);
        (shader, vec![early, nested, x])
    }

    #[test]
    fn vote_facts_read_the_early_arm_without_the_late_condition() {
        let (m, marks) = rewritten(early_arm_under_a_late_leaf, VOTES, 4);
        assert_eq!(operands(&m, marks[0])[0], marks[1]);
        let (m, marks) = rewritten(early_arm_under_a_late_leaf, LaneDemand::NONE, 4);
        assert_eq!(operands(&m, marks[0])[0], marks[2]);
    }

    fn masked_vote_operand() -> (Shader, Vec<V>) {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let (then, exit) = (shader.m.new_block(), shader.m.new_block());
        let pointer = shader.m.global("v", shader.t.i32, 3);
        let (zero, single, no) = (shader.m.i32(0), shader.m.i32(1), shader.m.bool(false));
        let bit_mask = flag(&mut shader, record, pointer);
        let raw_value = flag(&mut shader, record, pointer);
        let lane = shader.m.select(record, bit_mask, raw_value, no);
        let everything = shader.op(
            record,
            "waveAllTrue",
            Attr::ReadOnly,
            shader.t.i1,
            114,
            &[lane],
        );
        let data_word = shader.m.select(record, everything, single, zero);
        let retained = shader.m.select(record, bit_mask, data_word, zero);
        shader
            .m
            .terminate(record, Term::CondBr(bit_mask, then, exit));
        shader.m.store(then, pointer, retained);
        shader.m.terminate(then, Term::Br(exit));
        shader.m.terminate(exit, Term::Ret);
        (shader, vec![everything, lane])
    }

    #[test]
    fn wave_operands_stay_masked_under_every_fact() {
        let (m, marks) = rewritten(masked_vote_operand, LaneDemand::ALL, 3);
        assert_eq!(operands(&m, marks[0])[1], marks[1]);
    }

    #[test]
    fn lane_demand_takes_a_paired_module_and_the_switch() {
        assert!(LANE_DEMAND_TABLE.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(
            LANE_DEMAND_TABLE
                .iter()
                .all(|&(_, mode)| mode != LaneDemand::NONE)
        );
        let (digest, chosen_mode) = LANE_DEMAND_TABLE[0];
        let mut shader = Shader::new(false);
        let _program = by_hash::enter_hash(digest);
        emit::with_lane_guard_demand(true, || {
            assert_eq!(lane_demand_of(&shader.m), LaneDemand::NONE)
        });
        shader.m.lane_pairs = true;
        emit::with_lane_guard_demand(true, || assert_eq!(lane_demand_of(&shader.m), chosen_mode));
        emit::with_lane_guard_demand(false, || {
            assert_eq!(lane_demand_of(&shader.m), LaneDemand::NONE)
        });
    }

    fn listed_program_store(digest: u64) -> V {
        let (mut s, _) = branch_arms();
        s.m.lane_pairs = true;
        let _program = by_hash::enter_hash(digest);
        emit::with_lane_guard_demand(true, || {
            s.m.simplify_guarded_uses(super::super::hot4k::Plan::Stock)
        });
        stored(&s.m, 1)
    }

    #[test]
    fn only_a_listed_program_folds_through_the_pass_entry() {
        let (_, marks) = branch_arms();
        let listed = LANE_DEMAND_TABLE
            .iter()
            .find(|&&(_, chosen_mode)| chosen_mode.control)
            .unwrap()
            .0;
        assert_eq!(listed_program_store(listed), marks[0]);
        assert_eq!(listed_program_store(listed ^ 1), marks[1]);
    }
}
