//! Wave ORs that only steer a loop over each lane's own bits.
//!
//! The title's light loops are "scalarised": the lanes' light masks are ORed over the wave and
//! the wave walks the set bits of the result together, each lane working only where its own
//! mask has the bit:
//!
//! ```text
//! merged = WaveActiveBitOr(mask);            // over the lanes that run
//! while (merged != 0) {
//!     bit = firstbitlow(merged);
//!     if (mask & (1 << bit)) { ... }         // the body
//!     merged ^= 1 << bit;
//! }
//! ```
//!
//! A console wave64 program in two host waves of 32 cannot exchange the halves' ORs where not
//! every lane runs (a group barrier must be reached by every thread). It does not have to: as
//! one thread runs it, the loop visits the bits of `merged` in rising order and does something
//! only at the bits of the thread's own mask, so any `merged` that holds the thread's own bits
//! gives that thread the same run. The host wave's own OR is such a value.
//!
//! That holds only if the OR is used for nothing else, and if a round of the loop at a bit the
//! thread does not have leaves nothing behind. [`find`] proves both for each wave OR, with no
//! instruction sequence taken on trust:
//!
//! - the OR and what derives from it as "the bits still to visit" (copies, the loop's join, the
//!   first-lane read of it, the set less the visited bit) are read only by the loop's own
//!   steps: the test for an empty set, the lowest set bit, the removal of that bit, the test
//!   that ends the loop;
//! - the lane's test is its own bit of the very value that was ORed, and "the body" is what a
//!   lane only reaches with that test true in the same round;
//! - outside the body the loop has no side effect and no cross-lane step, writes nothing that
//!   is read after the loop or carried into a later round, and is left only by the test for
//!   "no bits left";
//! - no lane mask that depends on the test is used outside the round that made it.
//!
//! Anything else is refused there as before ("a wave reduction where not every lane runs") and
//! left to the forms of the program in which every lane runs that code (`emit`'s retries: the
//! skips left out, the branches around it taken wave-wide), where the halves do exchange.

use super::lower;
use crate::det::{HashMap, HashSet};
use crate::ir;
use crate::resource;

use super::wave::{self, Op, Shape};
use crate::gfx10::{Fields, NULL, Operand};
use crate::ir::{EXEC, Exit, Inst, Program, Reg, Value};
use crate::structure::{Atom, Bool, LaneExit, Structured};

type Why = &'static str;

const USED: Why = "a wave OR used as data";
const NO_LOOP: Why = "a wave OR that steers no loop over its bits";
const SHAPE: Why = "a loop over a wave OR's bits of another shape";
const TEST: Why = "a loop over a wave OR's bits whose lanes do not test their own bit";
const LEAVES: Why = "a value of a round over a wave OR's bits that outlives the round";
const EFFECT: Why = "an effect in a loop over a wave OR's bits outside the lanes' own bits";
const CROSS: Why = "a cross-lane step in a loop over a wave OR's bits outside the lanes' own bits";
const EXIT: Why = "a loop over a wave OR's bits left another way";
const STALE: Why = "a lane's own-bit test used outside its round";
const MASK: Why = "a wave OR over a mask a running lane may be outside";

/// What [`find`] proved.
#[derive(Debug, Default)]
pub(super) struct OwnBits {
    /// Wave ORs (the values their sections leave) a host wave may take over its own lanes.
    pub totals: HashSet<Value>,
    /// VGPR values of those loops that every lane of a host wave holds alike (the bits still
    /// to visit): a first-lane read of one is the lane's own value.
    pub alike: HashSet<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum User {
    Inst(usize, usize),
    Phi(usize, usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arg {
    Val(Value),
    K(u32),
    Other,
}

struct Ctx<'a> {
    p: &'a Program,
    st: &'a Structured,
    users: HashMap<Value, Vec<User>>,
    /// The instruction writing each value.
    def: HashMap<Value, (usize, usize)>,
    /// Values an instruction reads, directly or through joins.
    live: HashSet<Value>,
    idom: Vec<usize>,
    sections: Vec<HashMap<usize, wave::Section>>,
}

/// The values instruction `i` of block `b` uses: what its operands read, without EXEC (lane
/// masks are followed as booleans) and without the old value of a VGPR it writes, which only
/// lanes outside a guard keep.
fn used(
    program: &Program,
    structured: &Structured,
    number: usize,
    this_number: usize,
) -> Vec<Value> {
    let instruction = &program.blocks[number].insts[this_number];
    let operations = ir::operand_reads(program, instruction);
    let guarded = structured.guards[number][this_number].is_some();
    instruction
        .reads
        .iter()
        .filter(|&&(item, _)| match item {
            Reg::S(c) if c == EXEC || c == EXEC + 1 => false,
            Reg::V(_) => operations.contains(&item) || guarded,
            _ => true,
        })
        .map(|read| read.1)
        .collect()
}

fn value(instruction: &Inst, operand: &Operand) -> Option<Value> {
    match *operand {
        Operand::Scalar { code, .. } if code != NULL => instruction.read(Reg::S(code)),
        Operand::Vector { reg: register, .. } => instruction.read(Reg::V(register)),
        _ => None,
    }
}

/// The sources of a scalar or unmodified vector operation.
fn args(instruction: &Inst) -> Vec<Arg> {
    let source: &[Operand] = match &instruction.fields {
        Fields::Sop { src: source, .. } => source,
        Fields::Valu(valu)
            if valu.dpp.is_none()
                && valu.sdwa.is_none()
                && valu.abs == 0
                && valu.neg == 0
                && !valu.clamp
                && valu.omod == 0 =>
        {
            &valu.src
        }
        _ => &[],
    };
    source
        .iter()
        .map(
            |this_source| match (value(instruction, this_source), this_source) {
                (Some(v), _) => Arg::Val(v),
                (None, &Operand::Const(c)) => resource::inline(c).map_or(Arg::Other, Arg::K),
                (None, &Operand::Literal(x)) => Arg::K(x),
                _ => Arg::Other,
            },
        )
        .collect()
}

/// The other source of a two-source operation that reads `a`.
fn other(instruction: &Inst, value: Value) -> Option<Arg> {
    match args(instruction)[..] {
        [Arg::Val(x), o] if x == value => Some(o),
        [o, Arg::Val(x)] if x == value => Some(o),
        _ => None,
    }
}

/// The scalar (not SCC) or vector dword an instruction writes, if it writes one.
fn result(instruction: &Inst) -> Option<Value> {
    let mut w = instruction
        .writes
        .iter()
        .filter(|write| write.0 != Reg::Scc);
    match (w.next(), w.next()) {
        (Some(&(_, v)), None) => Some(v),
        _ => None,
    }
}

/// The same test as `wave_local`'s and `Lower::inst`'s `effect`, and the messages a program
/// sends.
fn effect(inst: &Inst) -> bool {
    let name = inst.name();
    matches!(inst.fields, Fields::Exp { .. })
        || matches!(inst.fields, Fields::Flat { .. }) && !name.starts_with("global_load_")
        || name.contains("store")
        || name.contains("atomic")
        || matches!(inst.fields, Fields::Ds { .. })
            && !(name.starts_with("ds_read")
                || name.starts_with("ds_swizzle")
                || name.contains("permute"))
        || matches!(name, "s_barrier" | "s_sendmsg" | "s_sendmsghalt")
}

impl Ctx<'_> {
    fn new<'a>(program: &'a Program, structured: &'a Structured) -> Ctx<'a> {
        let mut users: HashMap<Value, Vec<User>> = HashMap::default();
        let mut definition = HashMap::default();
        let mut alive: HashSet<Value> = HashSet::default();
        for (this_index, block) in program.blocks.iter().enumerate() {
            for (k, phi) in block.phis.iter().enumerate() {
                for &argument in &phi.args {
                    users
                        .entry(argument)
                        .or_default()
                        .push(User::Phi(this_index, k));
                }
            }
            for (i, instruction) in block.insts.iter().enumerate() {
                for item in used(program, structured, this_index, i) {
                    users
                        .entry(item)
                        .or_default()
                        .push(User::Inst(this_index, i));
                    alive.insert(item);
                }
                for &(_, item) in &instruction.writes {
                    definition.insert(item, (this_index, i));
                }
            }
        }
        // through joins
        let mut modified = true;
        while modified {
            modified = false;
            for block in &program.blocks {
                for phi in &block.phis {
                    if alive.contains(&phi.value) {
                        for &argument in &phi.args {
                            modified |= alive.insert(argument);
                        }
                    }
                }
            }
        }
        let order = ir::reverse_postorder(&program.blocks);
        let mut index = vec![usize::MAX; program.blocks.len()];
        for (this_index, &second) in order.iter().enumerate() {
            index[second] = this_index;
        }
        let idom = ir::idoms(&program.blocks, &order, &index);
        let sections = (0..program.blocks.len())
            .map(|this_index| wave::sections(program, this_index))
            .collect();
        Ctx {
            p: program,
            st: structured,
            users,
            def: definition,
            live: alive,
            idom,
            sections,
        }
    }

    fn inst(&self, u: (usize, usize)) -> &Inst {
        &self.p.blocks[u.0].insts[u.1]
    }

    fn at(&self, u: (usize, usize)) -> usize {
        self.inst(u).machine.offset
    }

    /// Whether block `a` dominates block `b`.
    fn dominates(&self, number: usize, mut this_number: usize) -> bool {
        loop {
            if number == this_number {
                return true;
            }
            let get_result = self.idom.get(this_number).copied().unwrap_or(usize::MAX);
            if get_result == this_number || get_result == usize::MAX {
                return false;
            }
            this_number = get_result;
        }
    }

    fn readers(&self, value: Value) -> Vec<(usize, usize)> {
        let mut output: Vec<(usize, usize)> = self
            .users
            .get(&value)
            .into_iter()
            .flatten()
            .filter_map(|item| match *item {
                User::Inst(b, i) => Some((b, i)),
                User::Phi(..) => None,
            })
            .collect();
        output.sort_unstable();
        output.dedup();
        output
    }

    /// The joins reading `v` whose value something reads.
    fn joins(&self, this_value: Value) -> Vec<(usize, usize)> {
        let mut output: Vec<(usize, usize)> = self
            .users
            .get(&this_value)
            .into_iter()
            .flatten()
            .filter_map(|item| match *item {
                User::Phi(b, k) if self.live.contains(&self.p.blocks[b].phis[k].value) => {
                    Some((b, k))
                }
                _ => None,
            })
            .collect();
        output.sort_unstable();
        output.dedup();
        output
    }

    /// The loop of header `h`: the blocks that reach one of its back edges without passing it.
    fn natural_loop(&self, number: usize) -> Vec<bool> {
        let mut inside = vec![false; self.p.blocks.len()];
        let mut workload: Vec<usize> = self.p.blocks[number]
            .preds
            .iter()
            .copied()
            .filter(|&predicate| self.dominates(number, predicate))
            .collect();
        if workload.is_empty() {
            return inside;
        }
        inside[number] = true;
        while let Some(b) = workload.pop() {
            if inside[b] {
                continue;
            }
            inside[b] = true;
            workload.extend(self.p.blocks[b].preds.iter().copied());
        }
        inside
    }

    /// Whether `b` holds only in lanes where `a` does.
    fn implied(&self, b: Bool, atom: Atom, memo: &mut HashMap<Bool, bool>) -> bool {
        if b == Bool::FALSE {
            return true;
        }
        if let Some(&r) = memo.get(&b) {
            return r;
        }
        let r = match self.st.bools.node(b) {
            None => false,
            Some((x, low, _)) if x == atom => low == Bool::FALSE,
            Some((_, low, high)) => self.implied(low, atom, memo) && self.implied(high, atom, memo),
        };
        memo.insert(b, r);
        r
    }

    /// The conditional branch reading `scc`, as (its place, the block it goes to when SCC is
    /// set, the other one).
    fn branch(&self, scc: Value) -> Option<((usize, usize), usize, usize)> {
        let [u] = self.readers(scc)[..] else {
            return None;
        };
        let Exit::Branch {
            taken: claimed,
            not_taken,
        } = self.p.blocks[u.0].exit
        else {
            return None;
        };
        if u.1 + 1 != self.p.blocks[u.0].insts.len() {
            return None;
        }
        match self.inst(u).name() {
            "s_cbranch_scc1" => Some((u, claimed, not_taken)),
            "s_cbranch_scc0" => Some((u, not_taken, claimed)),
            _ => None,
        }
    }

    /// One wave OR `t` of `x` over the lanes of `mask`, left by a section of block `sb`: the
    /// VGPR values its loop keeps alike, or where and why it is not such a loop.
    fn site(
        &self,
        sb: usize,
        this_value: Value,
        x: Value,
        bit_mask: Value,
    ) -> Result<Vec<Value>, (usize, Why)> {
        let p = self.p;
        let st = self.st;
        let block_count = p.blocks.len();
        let here = p.blocks[sb].offset;
        let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
        // every lane that runs the section is one of the lanes ORed
        let &megabytes = st.masks.get(&bit_mask).ok_or((here, MASK))?;
        if st.bools.meet(&[(st.reach[sb], true), (megabytes, false)]) {
            return Err((here, MASK));
        }
        // ---- the bits still to visit, and the loop's own steps ----
        let mut rem: HashSet<Value> = HashSet::from_iter([this_value]);
        let mut pattern: HashSet<(usize, usize)> = HashSet::default();
        let mut alike: Vec<Value> = Vec::new();
        // an unguarded copy
        let duplicate = |u: (usize, usize)| -> Option<Value> {
            let i = self.inst(u);
            (matches!(i.name(), "v_mov_b32" | "s_mov_b32")
                && args(i).len() == 1
                && st.guards[u.0][u.1].is_none())
            .then(|| result(i))
            .flatten()
        };
        let mut initial = vec![this_value];
        // (SCC, whether it is set when the OR is empty)
        let mut zero: Option<(Value, bool)> = None;
        for item in self.readers(this_value) {
            let i = self.inst(item);
            let name = i.name();
            if matches!(
                name,
                "s_cmp_eq_u32" | "s_cmp_lg_u32" | "s_cmp_eq_i32" | "s_cmp_lg_i32"
            ) && other(i, this_value) == Some(Arg::K(0))
                && zero.is_none()
                && let Some(scc) = i.write(Reg::Scc)
            {
                zero = Some((scc, name.contains("_eq_")));
                rem.insert(scc);
            } else if let Some(w) = duplicate(item) {
                initial.push(w);
                rem.insert(w);
                if matches!(i.writes[0].0, Reg::V(_)) {
                    alike.push(w);
                }
            } else {
                return Err((self.at(item), USED));
            }
            pattern.insert(item);
        }
        // the loop's join of them
        let mut join: Option<(usize, usize)> = None;
        for &item in &initial {
            if item != this_value
                && let Some(&u) = self.readers(item).first()
            {
                return Err((self.at(u), USED));
            }
            for this_item in self.joins(item) {
                if join.is_some_and(|this_join| this_join != this_item) {
                    return Err((p.blocks[this_item.0].offset, USED));
                }
                join = Some(this_item);
            }
        }
        let (h, k) = join.ok_or((here, NO_LOOP))?;
        let phi = &p.blocks[h].phis[k];
        let r = phi.value;
        rem.insert(r);
        let head = p.blocks[h].offset;
        let lp = self.natural_loop(h);
        if !lp[h] || lp[sb] {
            return Err((head, NO_LOOP));
        }
        // the set as a scalar: the first lane's copy of it
        let current = if matches!(phi.reg, Reg::V(_)) {
            alike.push(r);
            let [u] = self.readers(r)[..] else {
                return Err((head, USED));
            };
            let instruction_result = self.inst(u);
            if instruction_result.name() != "v_readfirstlane_b32"
                || args(instruction_result).len() != 1
                || !lp[u.0]
            {
                return Err((self.at(u), USED));
            }
            pattern.insert(u);
            let ok_or_result = result(instruction_result).ok_or((self.at(u), SHAPE))?;
            if !self.joins(r).is_empty() {
                return Err((head, USED));
            }
            ok_or_result
        } else {
            r
        };
        rem.insert(current);
        // its lowest bit, the set without it, the tests for "that was the last"
        let mut index: Option<Value> = None;
        let mut following: Option<(Value, Value)> = None;
        // (SCC, whether it is set while bits remain)
        let mut more: Vec<(Value, bool)> = Vec::new();
        let mut bit_pattern: Vec<Value> = Vec::new();
        for item in self.readers(current) {
            let instruction_result = self.inst(item);
            let name = instruction_result.name();
            if !lp[item.0] {
                return Err((self.at(item), USED));
            }
            match (name, &args(instruction_result)[..]) {
                ("s_ff1_i32_b32", [Arg::Val(_)]) if index.is_none() => {
                    index = result(instruction_result)
                }
                ("s_xor_b32", _) | ("s_andn2_b32", [Arg::Val(_), Arg::Val(_)])
                    if following.is_none() =>
                {
                    let bit = match (name, &args(instruction_result)[..]) {
                        ("s_andn2_b32", [Arg::Val(c), Arg::Val(b)])
                            if *c == current && *b != current =>
                        {
                            *b
                        }
                        ("s_xor_b32", _) => match other(instruction_result, current) {
                            Some(Arg::Val(b)) if b != current => b,
                            _ => return Err((self.at(item), USED)),
                        },
                        _ => return Err((self.at(item), USED)),
                    };
                    let w = result(instruction_result).ok_or((self.at(item), SHAPE))?;
                    following = Some((w, bit));
                    bit_pattern.push(bit);
                    if let Some(scc) = instruction_result.write(Reg::Scc) {
                        more.push((scc, true));
                        rem.insert(scc);
                    }
                }
                ("s_cmp_eq_u32" | "s_cmp_lg_u32" | "s_cmp_eq_i32" | "s_cmp_lg_i32", _) => {
                    let (Some(Arg::Val(b)), Some(scc)) = (
                        other(instruction_result, current),
                        instruction_result.write(Reg::Scc),
                    ) else {
                        return Err((self.at(item), USED));
                    };
                    bit_pattern.push(b);
                    more.push((scc, name.contains("_lg_")));
                    rem.insert(scc);
                }
                _ => return Err((self.at(item), USED)),
            }
            pattern.insert(item);
        }
        if current != r && !self.joins(current).is_empty() {
            return Err((head, USED));
        }
        let (Some(index), Some((nx, bit))) = (index, following) else {
            return Err((head, SHAPE));
        };
        if bit_pattern.iter().any(|&b| b != bit) {
            return Err((head, SHAPE));
        }
        // the bit: 1 shifted by the lowest set bit's number (a shift takes five bits of it)
        let created = |v: Value| self.def.get(&v).map(|&item| (item, self.inst(item)));
        let shifted = match created(bit) {
            Some((u, i)) if i.name() == "s_lshl_b32" && lp[u.0] => match args(i)[..] {
                [Arg::K(1), Arg::Val(sh)] => Some(sh),
                _ => None,
            },
            _ => None,
        };
        let by_index = shifted.is_some_and(|sh| {
            sh == index
                || created(sh).is_some_and(|(_, i)| {
                    i.name() == "s_and_b32" && other(i, index) == Some(Arg::K(31))
                })
        });
        if !by_index {
            return Err((head, SHAPE));
        }
        // the set less the bit: back into the join, or tested for empty
        rem.insert(nx);
        let mut nexts = vec![nx];
        for item in self.readers(nx) {
            let i = self.inst(item);
            let name = i.name();
            if matches!(
                name,
                "s_cmp_eq_u32" | "s_cmp_lg_u32" | "s_cmp_eq_i32" | "s_cmp_lg_i32"
            ) && other(i, nx) == Some(Arg::K(0))
                && let Some(scc) = i.write(Reg::Scc)
            {
                more.push((scc, name.contains("_lg_")));
                rem.insert(scc);
            } else if let Some(w) = duplicate(item) {
                nexts.push(w);
                rem.insert(w);
                if matches!(i.writes[0].0, Reg::V(_)) {
                    alike.push(w);
                }
            } else {
                return Err((self.at(item), USED));
            }
            pattern.insert(item);
        }
        for &next in &nexts {
            if next != nx
                && let Some(&u) = self.readers(next).first()
            {
                return Err((self.at(u), USED));
            }
            if self.joins(next).iter().any(|&item| item != (h, k)) {
                return Err((head, USED));
            }
        }
        for (predicate, argument) in p.blocks[h].preds.iter().zip(&phi.args) {
            let succeeded = if lp[*predicate] {
                nexts.contains(argument)
            } else {
                initial.contains(argument)
            };
            if !succeeded {
                return Err((head, SHAPE));
            }
        }
        // the loop goes on while bits remain and is left when none does
        let mut leaves: HashSet<usize> = HashSet::default();
        for &(scc, set_while_more) in &more {
            if !self.joins(scc).is_empty() {
                return Err((head, USED));
            }
            if self.readers(scc).is_empty() {
                continue;
            }
            let (u, set, clear) = self.branch(scc).ok_or((head, USED))?;
            let (enabled, output) = if set_while_more {
                (set, clear)
            } else {
                (clear, set)
            };
            if !lp[u.0] || !lp[enabled] || lp[output] {
                return Err((self.at(u), SHAPE));
            }
            leaves.insert(u.0);
            pattern.insert(u);
        }
        if leaves.is_empty() {
            return Err((head, SHAPE));
        }
        // "no bit at all" skips the loop; what lies between that test and the loop runs only
        // when there is one
        let mut pre = vec![false; block_count];
        if let Some((scc, set_when_empty)) = zero {
            if !self.joins(scc).is_empty() {
                return Err((here, USED));
            }
            if !self.readers(scc).is_empty() {
                let (u, set, clear) = self.branch(scc).ok_or((here, USED))?;
                let (none, some) = if set_when_empty {
                    (set, clear)
                } else {
                    (clear, set)
                };
                if none == some || lp[u.0] {
                    return Err((self.at(u), SHAPE));
                }
                if some != h {
                    if p.blocks[some].preds[..] != [u.0] || !self.dominates(some, h) {
                        return Err((self.at(u), SHAPE));
                    }
                    for b in 0..block_count {
                        pre[b] = self.dominates(some, b) && !self.dominates(h, b);
                    }
                    for b in (0..block_count).filter(|&b| pre[b]) {
                        let inside = match p.blocks[b].exit {
                            Exit::End | Exit::Indirect => false,
                            ref this_exit => this_exit
                                .successors()
                                .iter()
                                .all(|&item| pre[item] || item == h),
                        };
                        if !inside {
                            return Err((p.blocks[b].offset, SHAPE));
                        }
                    }
                }
                pattern.insert(u);
            }
        }
        // ---- the lane's test of its own bit ----
        // (the atom of the compare, its block, its index)
        let mut tests: Vec<(Atom, usize, usize)> = Vec::new();
        for item in self.readers(bit) {
            let instruction_result = self.inst(item);
            if instruction_result.name() != "v_and_b32"
                || other(instruction_result, bit) != Some(Arg::Val(x))
                || st.guards[item.0][item.1].is_some()
            {
                continue;
            }
            let Some(y) = result(instruction_result) else {
                continue;
            };
            for this_item in self.readers(y) {
                let ci = self.inst(this_item);
                if matches!(
                    ci.name(),
                    "v_cmp_ne_u32"
                        | "v_cmpx_ne_u32"
                        | "v_cmp_lg_u32"
                        | "v_cmpx_lg_u32"
                        | "v_cmp_ne_i32"
                        | "v_cmpx_ne_i32"
                        | "v_cmp_lg_i32"
                        | "v_cmpx_lg_i32"
                ) && other(ci, y) == Some(Arg::K(0))
                    && lp[this_item.0]
                {
                    tests.extend(
                        ci.writes
                            .iter()
                            .map(|this_write| (Atom::Lane(this_write.1), this_item.0, this_item.1)),
                    );
                }
            }
        }
        if tests.is_empty() {
            return Err((head, TEST));
        }
        let mut memo: Vec<HashMap<Bool, bool>> = vec![HashMap::default(); tests.len()];
        // what a lane only reaches with its own bit set, in the round of that test
        let mut body_block = vec![false; block_count];
        for b in (0..block_count).filter(|&b| lp[b]) {
            body_block[b] = tests.iter().enumerate().any(|(this_index, &(a, tb, _))| {
                b != tb
                    && self.dominates(tb, b)
                    && self.implied(st.reach[b], a, &mut memo[this_index])
            });
        }
        let body_instruction = |b: usize, number: usize, memo: &mut Vec<HashMap<Bool, bool>>| {
            body_block[b]
                || lp[b]
                    && st.guards[b][number].is_some_and(|g| {
                        tests.iter().enumerate().any(|(this_index, &(a, tb, ti))| {
                            (b == tb && number > ti || b != tb && self.dominates(tb, b))
                                && self.implied(g, a, &mut memo[this_index])
                        })
                    })
        };
        // ---- a round outside the body leaves nothing behind ----
        for b in (0..block_count).filter(|&b| lp[b] || pre[b]) {
            for (this_index, inst) in p.blocks[b].insts.iter().enumerate() {
                if lp[b] && body_instruction(b, this_index, &mut memo) {
                    continue;
                }
                let u = (b, this_index);
                for &(reg, item) in &inst.writes {
                    if rem.contains(&item)
                        || is_mask(item)
                        || matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1)
                    {
                        continue;
                    }
                    for user in self.users.get(&item).into_iter().flatten() {
                        let stays = match *user {
                            User::Inst(b2, _) => lp[b2] || pre[b2],
                            User::Phi(b2, k2) => {
                                body_block[b2] || !self.live.contains(&p.blocks[b2].phis[k2].value)
                            }
                        };
                        if !stays {
                            return Err((self.at(u), LEAVES));
                        }
                    }
                }
                if pattern.contains(&u) {
                    continue;
                }
                if effect(inst) {
                    return Err((self.at(u), EFFECT));
                }
                let name = inst.name();
                let cross = name.starts_with("ds_swizzle")
                    || name.contains("permute")
                    || name.starts_with("v_mbcnt")
                    || name.contains("lane")
                    || matches!(&inst.fields, Fields::Valu(v) if v.dpp.is_some())
                    || lower::reads_mask_as_data(st, inst)
                    || self.sections[b]
                        .iter()
                        .any(|(&s, sec)| this_index >= s && this_index <= sec.end);
                if cross {
                    return Err((self.at(u), CROSS));
                }
                if used(p, st, b, this_index)
                    .iter()
                    .any(|item| rem.contains(item))
                {
                    return Err((self.at(u), USED));
                }
            }
            // left only by "no bits left"; the body may leave it as it likes
            if lp[b] && !body_block[b] {
                let succeeded = match p.blocks[b].exit {
                    Exit::End | Exit::Indirect => false,
                    ref this_exit => {
                        leaves.contains(&b) || this_exit.successors().iter().all(|&item| lp[item])
                    }
                };
                if !succeeded {
                    return Err((p.blocks[b].offset, EXIT));
                }
            }
        }
        // ---- no mask that depends on the test outlives its round ----
        let mut dep: HashSet<Atom> = tests.iter().map(|test| test.0).collect();
        let mut modified = true;
        while modified {
            modified = false;
            for (&identifier, edges) in &st.phi_masks {
                if !dep.contains(&Atom::Phi(identifier))
                    && edges
                        .iter()
                        .any(|&edge| st.bools.support(edge).iter().any(|a| dep.contains(a)))
                {
                    dep.insert(Atom::Phi(identifier));
                    modified = true;
                }
            }
        }
        let mut visited: HashMap<Bool, bool> = HashMap::default();
        let mut tainted = |b: Bool| -> bool {
            *visited
                .entry(b)
                .or_insert_with(|| st.bools.support(b).iter().any(|a| dep.contains(a)))
        };
        for b in 0..block_count {
            if lp[b] && tests.iter().any(|&(_, tb, _)| self.dominates(tb, b)) {
                continue;
            }
            let stale = st.guards[b].iter().flatten().any(|&g| tainted(g))
                || matches!(st.exits[b], LaneExit::Branch { when, .. } if tainted(when));
            if stale {
                return Err((p.blocks[b].offset, STALE));
            }
        }
        for (&v, &m) in &st.masks {
            if !tainted(m) {
                continue;
            }
            for user in self.users.get(&v).into_iter().flatten() {
                let outside = match *user {
                    User::Inst(b2, _) => !lp[b2],
                    User::Phi(b2, k2) => {
                        !lp[b2] && self.live.contains(&p.blocks[b2].phis[k2].value)
                    }
                };
                if outside {
                    return Err((head, STALE));
                }
            }
        }
        Ok(alike)
    }
}

/// The wave ORs of `p` that only steer a loop over each lane's own bits (see the module
/// notes).
pub(super) fn find(program: &Program, structured: &Structured) -> OwnBits {
    let mut own_bits = OwnBits::default();
    let mut context: Option<Ctx> = None;
    for b in 0..program.blocks.len() {
        let sections = wave::sections(program, b);
        let mut starts: Vec<_> = sections.keys().copied().collect();
        starts.sort_unstable();
        for s in starts {
            let sec = &sections[&s];
            let mut left: Vec<_> = sec.shapes.iter().collect();
            left.sort_unstable_by_key(|(v, _)| v.0);
            for (&t, &shape) in left {
                let Shape::Active(Op::Or, x, bit_mask, 0) = shape else {
                    continue;
                };
                let context = context.get_or_insert_with(|| Ctx::new(program, structured));
                // (values only the section itself reads are not results)
                let inside =
                    |u: &User| matches!(*u, User::Inst(b2, i) if b2 == b && i > s && i < sec.end);
                if context
                    .users
                    .get(&t)
                    .is_none_or(|user| user.iter().all(inside))
                {
                    continue;
                }
                if let Ok(alike) = context.site(b, t, x, bit_mask) {
                    own_bits.totals.insert(t);
                    own_bits.alike.extend(alike);
                }
            }
        }
    }
    own_bits
}
