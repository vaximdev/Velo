//! What every lane of a console wave holds alike, and where the whole wave stands together.
//!
//! A console wave64 compute program run as two host waves of 32 is exact only if the two
//! halves agree on everything the console has once per wave: its scalar registers, and the way
//! it goes at every branch it takes as one. The halves can only give each other values where
//! both stand (a group barrier must be reached by every thread), so the lowering has to know
//!
//! - which blocks every lane of the console wave runs together ([`Alike::all`]): no branch at
//!   which lanes may part lies between the entry and the block;
//! - which values are the same in every lane of the console wave ([`Alike::holds`]): a scalar
//!   made of such values, a VGPR written lane by lane from them, a load at such an address, a
//!   join of them where the lanes arrive together, a value the halves exchange. The compiler
//!   keeps wave-uniform data in VGPRs and fetches it with `v_readfirstlane`; of such a value
//!   each lane's own copy is the first lane's, and nothing needs exchanging.
//!
//! The two depend on each other (a branch on values alike in every lane is taken by the whole
//! wave; a join is alike only where the lanes arrive together), so they are found together as
//! the greatest fixed point: everything is taken to be alike and the wave to stay together,
//! and whatever a rule does not carry is struck until nothing changes. That is sound because
//! each rule only relies on what happened earlier in the wave's run: the first instruction to
//! make two lanes differ, or the first branch at which lanes part, would have to be one whose
//! rule holds, with everything before it alike.
//!
//! Scalars count too. Structurisation gives every lane its own copy of the scalar registers,
//! and trusts a branch on SCC to go one way for the whole wave. That is not so for a scalar
//! joined behind a branch lanes take differently, or carried out of a loop lanes leave at
//! different rounds, or taken from one host wave only (a wave OR that steers a loop over own
//! bits): a branch on such a scalar counts as one at which lanes may part, so no barrier is
//! put behind it.
//!
//! Only used for the programs `by_hash` names (`by_hash::ALIKE`).

use super::lower;
use crate::det::{HashMap, HashSet};
use crate::ir;

use super::wave::{self, Shape};
use crate::gfx10::{Fields, Operand};
use crate::ir::{EXEC, Inst, Program, Reg, VCC, Value};
use crate::structure::{Atom, Bool, LaneExit, Structured};

/// A natural loop: its blocks, and its blocks that end in a branch with a way out.
struct Loop {
    header: usize,
    blocks: Vec<bool>,
    exits: Vec<usize>,
}

pub(super) struct Alike {
    /// Values (scalars, SCC, VGPR dwords) alike in every lane of the console wave where they
    /// are written.
    same: HashSet<Value>,
    /// Block writing each value (none: a program input).
    def: HashMap<Value, usize>,
    loops: Vec<Loop>,
    /// Per block: the loops it lies in.
    inside: Vec<Vec<usize>>,
    /// Per loop: every branch out of it is taken by the whole wave.
    left_together: Vec<bool>,
    /// Per block closed by a branch: the whole wave goes one way.
    pub together: Vec<bool>,
    /// Per branch block: the blocks only reached one way from it (its region).
    regions: Vec<(usize, Vec<bool>)>,
    /// Per block: every lane of the console wave that has not ended runs it together.
    pub all: Vec<bool>,
    /// The `v_readfirstlane` results that are the lane's own value (`find`'s `own_reads`).
    own: Vec<Value>,
}

impl Alike {
    /// Whether `v` is the same in every lane of the console wave that reads it in block `at`.
    pub(super) fn holds(&self, value: Value, location: usize) -> bool {
        self.same.contains(&value) && self.one_round(value, location)
    }

    /// Whether the lanes in block `at` all hold `v` from the same round of every loop around
    /// its writer: `at` is in the loop, or the wave leaves the loop together.
    fn one_round(&self, value: Value, location: usize) -> bool {
        match self.def.get(&value) {
            None => true,
            Some(&d) => self.inside[d]
                .iter()
                .all(|&item| self.loops[item].blocks[location] || self.left_together[item]),
        }
    }

    /// The branches on lane masks (by block) to take by the whole wave next: those at which
    /// lanes may part whose regions hold a block of `needs`, and those whose regions hold a
    /// place where a scalar that such a region's branch goes by is made ([`Alike::makers`]).
    ///
    /// A branch on a scalar the lanes do not hold alike is not one the halves can vote on. It
    /// may only be so because the wave does not stand together where the scalar is made (a
    /// first-lane read behind a branch on a lane mask, a wave OR that steers the loop the
    /// branch closes): the branches on lane masks around those places are taken by the wave
    /// first, and the branch is looked at again.
    pub(super) fn branches_around(
        &self,
        program: &Program,
        structured: &Structured,
        needs: &[usize],
    ) -> Option<Vec<usize>> {
        let wave_any = |number: usize| structured.wave_any.get(number).copied().flatten().is_some();
        let mut output = Vec::new();
        let mut created = vec![false; program.blocks.len()];
        let mut visited = HashSet::default();
        for (d, region) in &self.regions {
            if self.together[*d]
                || !needs
                    .iter()
                    .any(|&need| region.get(need).copied().unwrap_or(false))
            {
                continue;
            }
            if wave_any(*d) {
                output.push(*d);
            } else if let LaneExit::Branch { when, .. } = structured.exits[*d] {
                for atom in structured.bools.support(when) {
                    if let Atom::Uniform(v) | Atom::Lane(v) = atom
                        && !self.holds(v, *d)
                    {
                        self.makers(program, structured, v, &mut created, &mut visited);
                    }
                }
            }
        }
        for (d, region) in &self.regions {
            if !self.together[*d]
                && wave_any(*d)
                && !output.contains(d)
                && region.iter().zip(&created).any(|(&inside, &m)| inside && m)
            {
                output.push(*d);
            }
        }
        Some(output)
    }

    /// Marks in `made` the blocks not every lane runs where the wave would have to stand
    /// together for `v` to be alike, by the rules [`find`] judges values with: a value a
    /// whole-wave section leaves by its shape (a reduction over the wave: the section's
    /// block), any other by [`rule`]: a first-lane or lane read (the halves give it where both
    /// stand), a mask operation whose SCC or number is read as data, the writer of a lane mask
    /// a ballot reads, and the blocks a join is reached from. Through the values not alike that
    /// `v` is made of: operands, not EXEC (it only masks); for a lane mask as an operand, the
    /// lane bits it stands for. What `rule` takes as alike nowhere ([`alike_nowhere`], and a
    /// lane's own first-lane read: a waterfall loop's) marks nothing and is not followed.
    fn makers(
        &self,
        program: &Program,
        structured: &Structured,
        this_value: Value,
        created: &mut [bool],
        visited: &mut HashSet<Value>,
    ) {
        let is_mask =
            |x: Value| structured.masks.contains_key(&x) || structured.highs.contains_key(&x);
        let exec = |r: Reg| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1);
        let mut mark = |number: usize| {
            if !self.all[number] {
                created[number] = true;
            }
        };
        let mut sections: HashMap<usize, HashMap<usize, wave::Section>> = HashMap::default();
        let mut workload = vec![this_value];
        while let Some(v) = workload.pop() {
            // (a value once: SSA values have one writer, and a loop's joins lead back to
            // values already followed)
            if !visited.insert(v) {
                continue;
            }
            let Some(&d) = self.def.get(&v) else { continue };
            let block = &program.blocks[d];
            if let Some(phi) = block.phis.iter().find(|ph| ph.value == v) {
                for (&predicate, &argument) in block.preds.iter().zip(&phi.args) {
                    mark(predicate);
                    if !self.holds(argument, predicate) {
                        workload.push(argument);
                    }
                }
                continue;
            }
            let Some(i) = block
                .insts
                .iter()
                .position(|instruction| instruction.writes.iter().any(|write| write.1 == v))
            else {
                continue;
            };
            let instruction = &block.insts[i];
            let mut origin = Vec::new();
            // inside a whole-wave section: by what the simulation found the value to be, as
            // `find` judges it (before any rule)
            let in_block = sections
                .entry(d)
                .or_insert_with(|| wave::sections(program, d));
            if let Some((_, sec)) = in_block.iter().find(|(s, sec)| i > **s && i < sec.end) {
                match sec.shapes.get(&v) {
                    Some(&Shape::Value(x)) => origin.push(x),
                    // a reduction over the wave: the halves exchange it where both stand
                    Some(Shape::Active(..) | Shape::ActiveF64(..)) => mark(d),
                    // a constant is alike, any other shape alike nowhere
                    _ => {}
                }
                workload.extend(
                    origin
                        .into_iter()
                        .filter(|&this_origin| !self.holds(this_origin, d)),
                );
                continue;
            }
            if alike_nowhere(instruction) {
                continue;
            }
            match (&instruction.fields, instruction.name()) {
                (Fields::Valu(_), "v_readfirstlane_b32") => {
                    if !self.own.contains(&v) {
                        mark(d);
                    }
                    continue;
                }
                (Fields::Valu(_), "v_readlane_b32") => {
                    mark(d);
                    continue;
                }
                (Fields::Sop { .. }, _)
                    if instruction
                        .writes
                        .iter()
                        .any(|&(r, item)| matches!(r, Reg::S(_)) && (is_mask(item) || exec(r))) =>
                {
                    mark(d);
                    continue;
                }
                (Fields::Sop { .. }, _) if lower::reads_mask_as_data(structured, instruction) => {
                    for &(item, this_item) in &instruction.reads {
                        if exec(item) || is_mask(this_item) {
                            let high = structured
                                .highs
                                .get(&this_item)
                                .copied()
                                .unwrap_or(this_item);
                            if let Some(&w) = self.def.get(&high) {
                                mark(w);
                            }
                        } else {
                            origin.push(this_item);
                        }
                    }
                }
                _ => {
                    for &(r, item) in instruction.reads.iter().filter(|read| !exec(read.0)) {
                        let high = structured.highs.get(&item).copied().unwrap_or(item);
                        match structured.masks.get(&high) {
                            Some(&bit_mask) if matches!(r, Reg::S(_)) && is_mask(item) => {
                                origin.extend(
                                    structured.bools.support(bit_mask).into_iter().filter_map(
                                        |this_item| match this_item {
                                            Atom::Uniform(u) | Atom::Lane(u) => Some(u),
                                            _ => None,
                                        },
                                    ),
                                );
                            }
                            _ => origin.push(item),
                        }
                    }
                }
            }
            workload.extend(
                origin
                    .into_iter()
                    .filter(|&this_origin| !self.holds(this_origin, d)),
            );
        }
    }
}

/// The analysis of `p` as `st` structures it. `own_reads`: `v_readfirstlane` results that are
/// the lane's own value by another rule (a waterfall loop's descriptor dwords), which differ
/// from lane to lane. `None` with an indirect exit.
pub(super) fn find(program: &Program, st: &Structured, own_reads: &[Value]) -> Option<Alike> {
    let block_count = program.blocks.len();
    let regions = lower::branch_regions(st, true)?;
    let order = ir::reverse_postorder(&program.blocks);
    let mut index = vec![usize::MAX; block_count];
    for (this_index, &second) in order.iter().enumerate() {
        index[second] = this_index;
    }
    let idom = ir::idoms(&program.blocks, &order, &index);
    let dominates = |number: usize, mut this_number: usize| loop {
        if number == this_number {
            break true;
        }
        let get_result = idom.get(this_number).copied().unwrap_or(usize::MAX);
        if get_result == this_number || get_result == usize::MAX {
            break false;
        }
        this_number = get_result;
    };
    let succ = |number: usize| -> Vec<usize> {
        match st.exits[number] {
            LaneExit::Jump(jump) => vec![jump],
            LaneExit::Branch {
                taken: claimed,
                not_taken,
                ..
            } => vec![claimed, not_taken],
            LaneExit::End | LaneExit::Indirect => Vec::new(),
        }
    };
    let reached = |number: usize| index[number] != usize::MAX;
    // ---- loops ----
    let mut loops: Vec<Loop> = Vec::new();
    for &item in &order {
        let mut workload: Vec<usize> = program.blocks[item]
            .preds
            .iter()
            .copied()
            .filter(|&predicate| reached(predicate) && dominates(item, predicate))
            .collect();
        if workload.is_empty() {
            continue;
        }
        let mut blocks = vec![false; block_count];
        blocks[item] = true;
        while let Some(second) = workload.pop() {
            if !blocks[second] {
                blocks[second] = true;
                workload.extend(
                    program.blocks[second]
                        .preds
                        .iter()
                        .copied()
                        .filter(|&predicate| reached(predicate)),
                );
            }
        }
        let exits = (0..block_count)
            .filter(|&b| {
                blocks[b]
                    && matches!(st.exits[b], LaneExit::Branch { .. })
                    && succ(b).iter().any(|&this_item| !blocks[this_item])
            })
            .collect();
        loops.push(Loop {
            header: item,
            blocks,
            exits,
        });
    }
    let inside: Vec<Vec<usize>> = (0..block_count)
        .map(|this_index| {
            (0..loops.len())
                .filter(|&item| loops[item].blocks[this_index])
                .collect()
        })
        .collect();
    // ---- the blocks between a join and its dominator ----
    // (from the dominator on without passing the join, and from which the join is reached
    // without passing the dominator: where the lanes arriving at the join may have parted)
    let between = |number: usize| -> Vec<usize> {
        let d = idom[number];
        if d == usize::MAX || d == number {
            return Vec::new();
        }
        let mut forward = vec![false; block_count];
        let mut workload = vec![d];
        while let Some(x) = workload.pop() {
            if forward[x] || x == number {
                continue;
            }
            forward[x] = true;
            workload.extend(succ(x));
        }
        let mut back = vec![false; block_count];
        let mut workload: Vec<usize> = program.blocks[number].preds.clone();
        while let Some(x) = workload.pop() {
            if back[x] || !reached(x) {
                continue;
            }
            back[x] = true;
            if x != d {
                workload.extend(program.blocks[x].preds.iter().copied());
            }
        }
        (0..block_count)
            .filter(|&this_index| forward[this_index] && back[this_index])
            .collect()
    };
    let joins: HashMap<usize, Vec<usize>> = (0..block_count)
        .filter(|&this_index| reached(this_index) && !program.blocks[this_index].phis.is_empty())
        .map(|this_index| (this_index, between(this_index)))
        .collect();
    // ---- everything alike until a rule says otherwise ----
    let is_mask = |this_value: Value| {
        st.masks.contains_key(&this_value) || st.highs.contains_key(&this_value)
    };
    let mut definition: HashMap<Value, usize> = HashMap::default();
    let mut same: HashSet<Value> = HashSet::default();
    for &(reg, item) in &program.inputs {
        // (the wave's scalars on entry; not the lanes' thread ids)
        if matches!(reg, Reg::S(c) if c != EXEC && c != EXEC + 1) {
            same.insert(item);
        }
    }
    let sections: Vec<HashMap<usize, wave::Section>> = (0..block_count)
        .map(|this_index| wave::sections(program, this_index))
        .collect();
    for (this_index, block) in program.blocks.iter().enumerate() {
        for phi in &block.phis {
            definition.insert(phi.value, this_index);
            if reached(this_index)
                && !matches!(phi.reg, Reg::S(c) if c == EXEC || c == EXEC + 1)
                && !is_mask(phi.value)
            {
                same.insert(phi.value);
            }
        }
        for inst in &block.insts {
            for &(reg, item) in &inst.writes {
                definition.insert(item, this_index);
                // A lane mask is no number. One a compare wrote stands for the lanes' own bits
                // of the compare (`Atom::Lane`), alike when what it compares is.
                let compare = matches!(inst.fields, Fields::Valu(_))
                    && matches!(reg, Reg::S(_))
                    && is_mask(item);
                if reached(this_index)
                    && (compare || !is_mask(item))
                    && !matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1)
                {
                    same.insert(item);
                }
            }
        }
    }
    let mut alike = Alike {
        same,
        def: definition,
        left_together: vec![true; loops.len()],
        loops,
        inside,
        together: vec![true; block_count],
        regions,
        all: vec![true; block_count],
        own: own_reads.to_vec(),
    };
    loop {
        // the branches the whole wave takes one way, and where it stands together
        let bool_alike = |alike: &Alike, second: Bool, location: usize| {
            st.bools.support(second).iter().all(|atom| match *atom {
                Atom::Uniform(v) | Atom::Lane(v) => alike.holds(v, location),
                _ => false,
            })
        };
        let together: Vec<bool> = (0..block_count)
            .map(|this_index| match st.exits[this_index] {
                LaneExit::Branch { when, .. } => {
                    st.wide.contains(&this_index) || bool_alike(&alike, when, this_index)
                }
                _ => true,
            })
            .collect();
        alike.together = together;
        alike.left_together = alike
            .loops
            .iter()
            .map(|this_loops| this_loops.exits.iter().all(|&exit| alike.together[exit]))
            .collect();
        let mut everything = vec![true; block_count];
        for (d, region) in &alike.regions {
            if !alike.together[*d] {
                for this_index in (0..block_count).filter(|&this_index| region[this_index]) {
                    everything[this_index] = false;
                }
            }
        }
        alike.all = everything;
        let mut struck: Vec<Value> = Vec::new();
        for &item in &order {
            let block = &program.blocks[item];
            // joins: every lane arrives by the same edge, with a value alike on it
            if !block.phis.is_empty() {
                let lp = alike
                    .loops
                    .iter()
                    .position(|this_loops| this_loops.header == item);
                let latches = block
                    .preds
                    .iter()
                    .filter(|&&predicate| reached(predicate) && dominates(item, predicate))
                    .count();
                let arrive = match lp {
                    Some(l) => {
                        let low = &alike.loops[l];
                        let entries = block
                            .preds
                            .iter()
                            .filter(|&&predicate| reached(predicate))
                            .count()
                            - latches;
                        let nested = latches <= 1
                            || (0..block_count).all(|this_index| {
                                !low.blocks[this_index] || alike.together[this_index]
                            });
                        let outer = entries <= 1
                            || joins[&item]
                                .iter()
                                .all(|&join| low.blocks[join] || alike.together[join]);
                        nested && outer
                    }
                    None => joins[&item].iter().all(|&join| alike.together[join]),
                };
                for phi in &block.phis {
                    if !alike.same.contains(&phi.value) {
                        continue;
                    }
                    let succeeded = arrive
                        && block
                            .preds
                            .iter()
                            .zip(&phi.args)
                            .all(|(&predicate, &argument)| {
                                !reached(predicate) || alike.holds(argument, predicate)
                            });
                    if !succeeded {
                        struck.push(phi.value);
                    }
                }
            }
            for (this_index, inst) in block.insts.iter().enumerate() {
                if !inst
                    .writes
                    .iter()
                    .any(|write| alike.same.contains(&write.1))
                {
                    continue;
                }
                // inside a whole-wave section: by what the simulation found the value to be
                if let Some((_, sec)) = sections[item]
                    .iter()
                    .find(|(s, sec)| this_index > **s && this_index < sec.end)
                {
                    for &(_, this_item) in &inst.writes {
                        let succeeded = match sec.shapes.get(&this_item) {
                            Some(&Shape::K(_)) => true,
                            Some(&Shape::Value(this_value)) => alike.holds(this_value, item),
                            // a reduction over the wave: the halves exchange it where both stand
                            Some(&Shape::Active(..) | &Shape::ActiveF64(..)) => alike.all[item],
                            _ => false,
                        };
                        if !succeeded && alike.same.contains(&this_item) {
                            struck.push(this_item);
                        }
                    }
                    continue;
                }
                let (numbers, bit_pattern) = rule(
                    program,
                    st,
                    &alike,
                    item,
                    this_index,
                    inst,
                    own_reads,
                    &bool_alike,
                );
                for &(reg, this_item) in &inst.writes {
                    let compare = matches!(inst.fields, Fields::Valu(_))
                        && matches!(reg, Reg::S(_))
                        && is_mask(this_item);
                    let succeeded = if compare { bit_pattern } else { numbers };
                    if !succeeded && alike.same.contains(&this_item) {
                        struck.push(this_item);
                    }
                }
            }
        }
        if struck.is_empty() {
            return Some(alike);
        }
        for item in struck {
            alike.same.remove(&item);
        }
    }
}

/// Whether instruction `i` of block `b` writes numbers alike in every lane of the console
/// wave, and (a compare, a carry) lane bits alike in every lane, given what is alike so far.
#[allow(clippy::too_many_arguments)]
fn rule(
    program: &Program,
    structured: &Structured,
    a: &Alike,
    b: usize,
    number: usize,
    inst: &Inst,
    own_reads: &[Value],
    bool_alike: &dyn Fn(&Alike, Bool, usize) -> bool,
) -> (bool, bool) {
    let name = inst.name();
    let is_mask = |value: Value| {
        structured.masks.contains_key(&value) || structured.highs.contains_key(&value)
    };
    let exec = |r: Reg| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1);
    // a lane mask as an operand: every lane's bit of it alike
    let mask_alike = |value: Value| {
        let high = structured.highs.get(&value).copied().unwrap_or(value);
        structured
            .masks
            .get(&high)
            .is_some_and(|&bit_mask| bool_alike(a, bit_mask, b))
    };
    // every register the instruction reads as an operand (not EXEC, which masks it, nor the
    // old value of a VGPR it writes, which only lanes outside EXEC keep)
    let operands = || {
        let registers = ir::operand_reads(program, inst);
        inst.reads
            .iter()
            .filter(|r| registers.contains(&r.0) && !exec(r.0))
            .all(|&(register, item)| match register {
                Reg::S(_) if is_mask(item) => mask_alike(item),
                _ => a.holds(item, b),
            })
    };
    // lanes outside EXEC keep the old value: alike only if every lane is outside or none is,
    // and the old value is alike too
    let lock_guard = || match structured.guards[b][number] {
        None => true,
        Some(g) => {
            bool_alike(a, g, b)
                && inst
                    .writes
                    .iter()
                    .filter(|w| matches!(w.0, Reg::V(_)))
                    .all(|write| {
                        inst.read(write.0)
                            .is_none_or(|instruction| a.holds(instruction, b))
                    })
        }
    };
    match &inst.fields {
        Fields::Sop { .. } => {
            let masky = inst
                .writes
                .iter()
                .any(|&(r, item)| matches!(r, Reg::S(_)) && (is_mask(item) || exec(r)));
            if masky {
                // SCC of a mask operation as data is "some lane of the wave has it": the halves
                // exchange it where both stand
                (a.all[b], false)
            } else if lower::reads_mask_as_data(structured, inst) {
                // a ballot: the halves exchange it where the mask is written, if both stand
                // there
                let succeeded = inst.reads.iter().all(|&(register, item)| {
                    if exec(register) || is_mask(item) {
                        let high = structured.highs.get(&item).copied().unwrap_or(item);
                        a.def.get(&high).is_none_or(|&this_value| a.all[this_value])
                    } else {
                        a.holds(item, b)
                    }
                });
                (succeeded, false)
            } else {
                (inst.reads.iter().all(|&(_, item)| a.holds(item, b)), false)
            }
        }
        Fields::Smem { .. } => (inst.reads.iter().all(|&(_, item)| a.holds(item, b)), false),
        Fields::Valu(v) => {
            match name {
                "v_readfirstlane_b32" if v.dpp.is_none() && v.sdwa.is_none() => {
                    if inst.writes.iter().any(|write| own_reads.contains(&write.1)) {
                        return (false, false);
                    }
                    // of a value alike in every lane, the lane's own; else the halves
                    // exchange the first lane's where both stand
                    let source = match v.src.first() {
                        Some(&Operand::Vector { reg: register, .. }) => inst.read(Reg::V(register)),
                        _ => None,
                    };
                    return (source.is_some_and(|x| a.holds(x, b)) || a.all[b], false);
                }
                // the lane that holds it gives it to both halves where both stand
                "v_readlane_b32" if v.dpp.is_none() && v.sdwa.is_none() => {
                    return (a.all[b], false);
                }
                _ => {}
            }
            if alike_nowhere(inst) {
                return (false, false);
            }
            let old_target_ok = if ir::keeps_dst_bits(name) {
                matches!(v.dst, Some(Operand::Vector { reg, .. })
                    if inst.read(Reg::V(reg)).is_some_and(|x| a.holds(x, b)))
            } else {
                true
            };
            let lane_bit = if name == "v_cndmask_b32" || name.contains("_co_ci_") {
                matches!(v.src.get(2), Some(Operand::Scalar { code, .. })
                    if inst.read(Reg::S(*code)).is_some_and(mask_alike))
            } else if name.starts_with("v_div_fmas_") {
                inst.read(Reg::S(VCC)).is_some_and(mask_alike)
            } else {
                true
            };
            let operations = old_target_ok && lane_bit && operands();
            (operations && lock_guard(), operations)
        }
        // a load at an address alike in every lane reads one value
        Fields::Buffer { .. } | Fields::Image { .. } if !alike_nowhere(inst) => {
            let partial_target_ok = if name.ends_with("_d16") || name.ends_with("_d16_hi") {
                inst.writes
                    .iter()
                    .filter(|w| matches!(w.0, Reg::V(_)))
                    .all(|write| {
                        inst.read(write.0)
                            .is_some_and(|instruction| a.holds(instruction, b))
                    })
            } else {
                true
            };
            (partial_target_ok && operands() && lock_guard(), false)
        }
        _ => (false, false),
    }
}

/// Whether [`rule`] takes what `inst` writes as alike nowhere, whatever else is alike and
/// wherever the wave stands. [`Alike::makers`] neither marks nor follows such a value.
fn alike_nowhere(instruction: &Inst) -> bool {
    let name = instruction.name();
    match &instruction.fields {
        Fields::Sop { .. } | Fields::Smem { .. } => false,
        Fields::Valu(valu) => {
            let reads_lane_state = valu.src.iter().any(|source| match *source {
                Operand::Scalar { code, .. } => code == EXEC || code == EXEC + 1,
                Operand::Const(251 | 252 | 254) => true,
                _ => false,
            });
            valu.dpp.is_some()
                || valu.sdwa.is_some()
                || !matches!(name, "v_readfirstlane_b32" | "v_readlane_b32")
                    && (name.starts_with("v_mbcnt")
                        || name.starts_with("v_cmpx")
                        || name.starts_with("v_interp")
                        || name.starts_with("v_movrel")
                        || matches!(name, "v_swap_b32" | "v_swaprel_b32")
                        || name.contains("lane")
                        || reads_lane_state)
        }
        Fields::Buffer { .. } => !name.starts_with("buffer_load_"),
        Fields::Image { .. } => !matches!(
            name,
            "image_load"
                | "image_load_mip"
                | "image_sample_lz"
                | "image_sample_lz_o"
                | "image_sample_l"
                | "image_sample_c_lz"
                | "image_sample_d"
                | "image_sample_d_cl"
                | "image_gather4_lz"
                | "image_gather4_lz_o"
                | "image_gather4_l"
                | "image_gather4_l_o"
        ),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx10;
    use crate::ir;
    use crate::structure;

    // Synthetic GFX10 words (SOP1, SOP2, SOPC, SOPP, VOP1, VOPC). Scalar operand codes: s0-s105,
    // vcc 106, exec 126, the integers 0-64 from 128; a VGPR as a VALU source from 256.
    const fn sop1(operation: u32, sdst: u32, ssrc0: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | operation << 8 | ssrc0
    }
    const fn sop2(operation: u32, sdst: u32, ssrc0: u32, ssrc1: u32) -> u32 {
        0x8000_0000 | operation << 23 | sdst << 16 | ssrc1 << 8 | ssrc0
    }
    const fn sopc(operation: u32, ssrc0: u32, ssrc1: u32) -> u32 {
        0xBF00_0000 | operation << 16 | ssrc1 << 8 | ssrc0
    }
    /// A branch from `at` to `to` (byte offsets).
    const fn sopp_branch(operation: u32, location: u32, destination: u32) -> u32 {
        0xBF80_0000 | operation << 16 | ((destination - location - 4) / 4)
    }
    const fn vop1(operation: u32, vdst: u32, src0: u32) -> u32 {
        0x7E00_0000 | vdst << 17 | operation << 9 | src0
    }
    const fn vopc(operation: u32, src0: u32, vsrc1: u32) -> u32 {
        0x7C00_0000 | operation << 17 | vsrc1 << 9 | src0
    }
    const VCC: u32 = 106;
    const EXEC_LO: u32 = 126;
    /// src0 of a VOP1 word followed by a DPP word.
    const DPP: u32 = 0xFA;
    const fn int(number: u32) -> u32 {
        128 + number
    }
    const fn v(number: u32) -> u32 {
        256 + number
    }
    const S_MOV_B32: u32 = 0x03;
    const S_BCNT1_I32_B64: u32 = 0x10;
    const S_AND_SAVEEXEC_B64: u32 = 0x24;
    const S_AND_B64: u32 = 0x0f;
    const S_OR_B64: u32 = 0x11;
    const S_CMP_EQ_U32: u32 = 0x06;
    const S_ENDPGM: u32 = 0xBF81_0000;
    const S_CBRANCH_SCC1: u32 = 0x05;
    const S_CBRANCH_EXECZ: u32 = 0x08;
    const V_MOV_B32: u32 = 0x01;
    const V_READFIRSTLANE_B32: u32 = 0x02;
    const V_CMP_EQ_U32: u32 = 0xc2;
    const V_CMP_GT_U32: u32 = 0xc4;

    /// `words` (checked to decode as `listing`) as a wave64 program, structured and analysed.
    fn analysed(
        data_words: &[u32],
        listing: &[&str],
        owned: impl Fn(&Program) -> Vec<Value>,
    ) -> (Program, Structured, Alike) {
        let code: Vec<u8> = data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect();
        let contents: Vec<String> = gfx10::decode(&code)
            .unwrap()
            .iter()
            .map(|item| item.text(true))
            .collect();
        assert_eq!(contents, listing);
        let build_result = ir::build(&code, true, 8).unwrap();
        let current_state = structure::structure(&build_result).unwrap();
        let find_result = find(&build_result, &current_state, &owned(&build_result)).unwrap();
        (build_result, current_state, find_result)
    }

    fn block_at(program: &Program, displacement: usize) -> usize {
        program
            .blocks
            .iter()
            .position(|block| block.offset == displacement)
            .unwrap()
    }

    /// The value the instruction at `offset` writes to `reg`.
    fn written(program: &Program, displacement: usize, register: Reg) -> Value {
        program
            .blocks
            .iter()
            .flat_map(|block| &block.insts)
            .find(|item| item.machine.offset == displacement)
            .and_then(|value| value.write(register))
            .unwrap()
    }

    /// A first-lane read behind a branch on a lane mask makes the scalar that a later branch
    /// (around a block where the halves must meet) goes by: the halves cannot vote on that
    /// scalar branch, so the lane-mask branch around the read is the one to take by the whole
    /// wave. Where every lane runs the read, the scalar branch is the wave's already.
    #[test]
    fn branches_around_widen_the_lane_branch_around_a_scalar_branch_maker() {
        let behind = [
            sop1(S_MOV_B32, 4, int(0)),
            vopc(V_CMP_GT_U32, int(4), 0),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x0c, 0x14),
            vop1(V_READFIRSTLANE_B32, 4, v(0)),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            sopc(S_CMP_EQ_U32, 4, int(0)),
            sopp_branch(S_CBRANCH_SCC1, 0x1c, 0x24),
            vop1(V_MOV_B32, 1, int(0)),
            S_ENDPGM,
        ];
        let (p, current_state, a) = analysed(
            &behind,
            &[
                "s_mov_b32 s4, 0",
                "v_cmp_gt_u32 vcc, 4, v0",
                "s_and_saveexec_b64 s[0:1], vcc",
                "s_cbranch_execz label_0014",
                "v_readfirstlane_b32 s4, v0",
                "s_or_b64 exec, exec, s[0:1]",
                "s_cmp_eq_u32 s4, 0",
                "s_cbranch_scc1 label_0024",
                "v_mov_b32 v1, 0",
                "s_endpgm",
            ],
            |_| Vec::new(),
        );
        let (lanes, read, scalar, need) = (
            block_at(&p, 0),
            block_at(&p, 0x10),
            block_at(&p, 0x14),
            block_at(&p, 0x20),
        );
        // (the shape the test is about: a lane-mask branch around the read, and a branch on a
        // scalar the lanes do not hold alike around the block of `needs`)
        assert!(current_state.wave_any[lanes].is_some() && !a.together[lanes] && !a.all[read]);
        assert!(current_state.wave_any[scalar].is_none() && !a.together[scalar]);
        assert!(!a.holds(written(&p, 0x10, Reg::S(4)), read));
        assert_eq!(
            a.branches_around(&p, &current_state, &[need]),
            Some(vec![lanes])
        );

        let together = [
            vop1(V_READFIRSTLANE_B32, 4, v(0)),
            vopc(V_CMP_GT_U32, int(4), 0),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x0c, 0x14),
            vop1(V_MOV_B32, 2, int(1)),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            sopc(S_CMP_EQ_U32, 4, int(0)),
            sopp_branch(S_CBRANCH_SCC1, 0x1c, 0x24),
            vop1(V_MOV_B32, 1, int(0)),
            S_ENDPGM,
        ];
        let (p, current_state, a) = analysed(
            &together,
            &[
                "v_readfirstlane_b32 s4, v0",
                "v_cmp_gt_u32 vcc, 4, v0",
                "s_and_saveexec_b64 s[0:1], vcc",
                "s_cbranch_execz label_0014",
                "v_mov_b32 v2, 1",
                "s_or_b64 exec, exec, s[0:1]",
                "s_cmp_eq_u32 s4, 0",
                "s_cbranch_scc1 label_0024",
                "v_mov_b32 v1, 0",
                "s_endpgm",
            ],
            |_| Vec::new(),
        );
        assert!(a.together[block_at(&p, 0x14)]);
        assert_eq!(
            a.branches_around(&p, &current_state, &[block_at(&p, 0x20)]),
            Some(vec![])
        );
    }

    /// The other values [`rule`] takes as alike only where every lane stands: a ballot (at the
    /// writer of the mask it counts) and the SCC of a mask operation; a first-lane read
    /// followed through a plain VALU operation of it, but not through a DPP one, which (as a
    /// lane's own first-lane read) is alike nowhere and marks nothing.
    #[test]
    fn makers_are_where_rule_needs_the_wave_together() {
        let data_words = [
            vopc(V_CMP_GT_U32, int(4), 0),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x08, 0x28),
            vopc(V_CMP_EQ_U32, int(0), 1),
            sop1(S_BCNT1_I32_B64, 4, VCC),
            sop2(S_AND_B64, 6, VCC, EXEC_LO),
            vop1(V_READFIRSTLANE_B32, 5, v(0)),
            vop1(V_MOV_B32, 3, 5),
            // (DPP: row_shr:1 of v3, every row and bank)
            vop1(V_MOV_B32, 2, DPP),
            0xFF01_1103,
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            S_ENDPGM,
        ];
        let listing = [
            "v_cmp_gt_u32 vcc, 4, v0",
            "s_and_saveexec_b64 s[0:1], vcc",
            "s_cbranch_execz label_0028",
            "v_cmp_eq_u32 vcc, 0, v1",
            "s_bcnt1_i32_b64 s4, vcc",
            "s_and_b64 s[6:7], vcc, exec",
            "v_readfirstlane_b32 s5, v0",
            "v_mov_b32 v3, s5",
            "v_mov_b32 v2, v3 row_shr:1",
            "s_or_b64 exec, exec, s[0:1]",
            "s_endpgm",
        ];
        let makers = |program: &Program,
                      structured: &Structured,
                      alike: &Alike,
                      value: Value|
         -> Vec<usize> {
            let mut created = vec![false; program.blocks.len()];
            alike.makers(
                program,
                structured,
                value,
                &mut created,
                &mut HashSet::default(),
            );
            (0..created.len()).filter(|&index| created[index]).collect()
        };
        let (p, current_state, a) = analysed(&data_words, &listing, |_| Vec::new());
        let inside = block_at(&p, 0x0c);
        assert!(!a.all[inside]);
        let total = written(&p, 0x10, Reg::S(4));
        let scc = written(&p, 0x14, Reg::Scc);
        let first = written(&p, 0x18, Reg::S(5));
        let duplicate = written(&p, 0x1c, Reg::V(3));
        for item in [total, scc, first, duplicate] {
            assert!(!a.holds(item, inside));
            assert_eq!(makers(&p, &current_state, &a, item), vec![inside]);
        }
        let shifted = written(&p, 0x20, Reg::V(2));
        assert!(!a.holds(shifted, inside));
        assert_eq!(makers(&p, &current_state, &a, shifted), Vec::<usize>::new());
        let (p, current_state, a) =
            analysed(&data_words, &listing, |p| vec![written(p, 0x18, Reg::S(5))]);
        assert_eq!(
            makers(&p, &current_state, &a, written(&p, 0x18, Reg::S(5))),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn scalar_math_propagates_through_vgprs_without_marking_lane_inputs_uniform() {
        let code: Vec<_> = [
            0xD504_0089u32,
            0x0000_160F, // v_sub_f32 v137, s15, s11
            0xD504_008A,
            0x0000_1789, // v_sub_f32 v138, v137, s11
            0x7E18_058A, // v_readfirstlane_b32 s12, v138
            0xD504_008B,
            0x0000_1700, // v_sub_f32 v139, v0, s11
            0xD52B_008B,
            0x0000_160F, // v_fmac_f32 v139, s15, s11
            0x7E1A_058B, // v_readfirstlane_b32 s13, v139
            0xBF81_0000, // s_endpgm
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
        let program = ir::build(&code, false, 140).unwrap();
        let structured = structure::structure(&program).unwrap();
        let alike = find(&program, &structured, &[]).unwrap();
        let instructions = &program.blocks[0].insts;
        assert!(alike.holds(instructions[2].read(Reg::V(138)).unwrap(), 0));
        assert!(!alike.holds(instructions[5].read(Reg::V(139)).unwrap(), 0));
    }

    #[test]
    fn accumulator_ops_with_divergent_dst_are_not_uniform() {
        let vop3_vop2 = |vop2_operation: u32, vdst: u32| -> [u32; 2] {
            [
                0xD400_0000 | ((0x100 + vop2_operation) << 16) | vdst,
                1 << 9,
            ]
        };
        let operations: &[(u32, &str)] = &[
            (0x2B, "v_fmac_f32"),
            (0x1F, "v_mac_f32"),
            (0x06, "v_mac_legacy_f32"),
            (0x36, "v_fmac_f16"),
            (0x3C, "v_pk_fmac_f16"),
            (0x02, "v_dot2c_f32_f16"),
            (0x0D, "v_dot4c_i32_i8"),
        ];
        for &(operation, name) in operations {
            let mut data_words = vec![
                vop1(V_MOV_B32, 1, v(0)), // v1 = divergent v0
                vop1(V_MOV_B32, 2, 0),    // v2 = uniform s0
            ];
            data_words.extend_from_slice(&vop3_vop2(operation, 1));
            data_words.extend_from_slice(&vop3_vop2(operation, 2));
            data_words.push(S_ENDPGM);
            let code: Vec<u8> = data_words
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect();
            let build_result = ir::build(&code, false, 8).unwrap();
            let current_state = structure::structure(&build_result).unwrap();
            let find_result = find(&build_result, &current_state, &[]).unwrap();
            let instructions = &build_result.blocks[0].insts;
            assert_eq!(instructions[2].name(), name);
            assert_eq!(instructions[3].name(), name);
            assert!(
                !find_result.holds(instructions[2].write(Reg::V(1)).unwrap(), 0),
                "{name} with divergent accumulator must not be uniform"
            );
            assert!(
                find_result.holds(instructions[3].write(Reg::V(2)).unwrap(), 0),
                "{name} with uniform accumulator and uniform sources should stay uniform"
            );
        }
    }

    #[test]
    fn cndmask_carry_in_and_div_fmas_require_uniform_lane_masks() {
        let data_words = [
            // Uniform compare mask in s[4:5], divergent compare mask in vcc, raw scalar mask in s[6:7].
            vop1(V_MOV_B32, 1, 0), // v1 = s0 (uniform)
            0xD4C2_0004,
            0x0002_0201,                   // v_cmp_eq_u32 s[4:5], s1, v1 (uniform mask)
            vopc(V_CMP_EQ_U32, int(0), 0), // v_cmp_eq_u32 vcc, 0, v0 (divergent mask)
            sop1(S_MOV_B32, 6, int(1)),    // s6 = 1 (scalar bitmask, not in st.masks)
            sop1(S_MOV_B32, 7, int(0)),    // s7 = 0
            // v_cndmask_b32 with uniform compare mask -> uniform
            0xD501_0002,
            (1 << 9) | (4 << 18), // v_cndmask_b32 v2, s0, s1, s[4:5]
            // v_cndmask_b32 with divergent vcc -> NOT uniform
            0xD501_0003,
            (1 << 9) | (VCC << 18), // v_cndmask_b32 v3, s0, s1, vcc
            // v_cndmask_b32 with raw scalar constant bitmask s[6:7] -> NOT uniform
            0xD501_0004,
            (1 << 9) | (6 << 18), // v_cndmask_b32 v4, s0, s1, s[6:7]
            // v_add_co_ci_u32 with divergent vcc -> NOT uniform
            0xD528_0805,
            (1 << 9) | (VCC << 18), // v_add_co_ci_u32 v5, s[8:9], s0, s1, vcc
            // v_div_fmas_f32 reading implicit divergent vcc -> NOT uniform
            0xD56F_0006,
            (1 << 9) | (2 << 18), // v_div_fmas_f32 v6, s0, s1, s2
            S_ENDPGM,
        ];
        let code: Vec<u8> = data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect();
        let build_result = ir::build(&code, true, 16).unwrap();
        let current_state = structure::structure(&build_result).unwrap();
        let find_result = find(&build_result, &current_state, &[]).unwrap();
        let instructions = &build_result.blocks[0].insts;
        assert_eq!(instructions[5].name(), "v_cndmask_b32");
        assert!(find_result.holds(instructions[5].write(Reg::V(2)).unwrap(), 0));
        assert_eq!(instructions[6].name(), "v_cndmask_b32");
        assert!(!find_result.holds(instructions[6].write(Reg::V(3)).unwrap(), 0));
        assert_eq!(instructions[7].name(), "v_cndmask_b32");
        assert!(!find_result.holds(instructions[7].write(Reg::V(4)).unwrap(), 0));
        assert_eq!(instructions[8].name(), "v_add_co_ci_u32");
        assert!(!find_result.holds(instructions[8].write(Reg::V(5)).unwrap(), 0));
        assert_eq!(instructions[9].name(), "v_div_fmas_f32");
        assert!(!find_result.holds(instructions[9].write(Reg::V(6)).unwrap(), 0));
    }

    #[test]
    fn dpp_sdwa_readfirstlane_lane_state_and_implicit_image_sample_are_not_uniform() {
        const SDWA: u32 = 0xF9;
        let data_words = [
            vop1(V_MOV_B32, 3, 0),  // v3 = s0 (uniform)
            vop1(V_MOV_B32, 10, 0), // v10 = s0 (uniform)
            vop1(V_MOV_B32, 11, 1), // v11 = s1 (uniform)
            // v_readfirstlane_b32 with DPP on uniform v3 -> NOT uniform
            vop1(V_READFIRSTLANE_B32, 4, DPP),
            0xFF01_1103,
            // v_readfirstlane_b32 with SDWA on uniform v3 -> NOT uniform
            vop1(V_READFIRSTLANE_B32, 5, SDWA),
            0x0006_0603,
            // v_swap_b32 v10, v11 (even with both uniform) -> NOT uniform
            vop1(0x65, 10, v(11)),
            // v_movrels_b32 v4, v3 -> NOT uniform
            vop1(0x43, 4, v(3)),
            // Const(251 | 252 | 254): vccz, execz, lds_direct -> NOT uniform
            vop1(V_MOV_B32, 5, 251),
            vop1(V_MOV_B32, 6, 252),
            vop1(V_MOV_B32, 7, 254),
            // Implicit-LOD image_sample (quad derivatives) with uniform coords v3 -> NOT uniform
            0xF080_0100,
            0x0082_0803, // image_sample v8, v3, s[8:15], s[16:19] dmask:0x1 dim:1D
            // Explicit-LOD image_sample_lz with uniform coords v3 -> uniform
            0xF09C_0100,
            0x0082_0903, // image_sample_lz v9, v3, s[8:15], s[16:19] dmask:0x1 dim:1D
            S_ENDPGM,
        ];
        let code: Vec<u8> = data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect();
        let build_result = ir::build(&code, true, 16).unwrap();
        let current_state = structure::structure(&build_result).unwrap();
        let find_result = find(&build_result, &current_state, &[]).unwrap();
        let instructions = &build_result.blocks[0].insts;
        assert_eq!(instructions[3].name(), "v_readfirstlane_b32");
        assert!(!find_result.holds(instructions[3].write(Reg::S(4)).unwrap(), 0));
        assert_eq!(instructions[4].name(), "v_readfirstlane_b32");
        assert!(!find_result.holds(instructions[4].write(Reg::S(5)).unwrap(), 0));
        assert_eq!(instructions[5].name(), "v_swap_b32");
        assert!(!find_result.holds(instructions[5].write(Reg::V(10)).unwrap(), 0));
        assert!(!find_result.holds(instructions[5].write(Reg::V(11)).unwrap(), 0));
        assert_eq!(instructions[6].name(), "v_movrels_b32");
        assert!(!find_result.holds(instructions[6].write(Reg::V(4)).unwrap(), 0));
        assert!(!find_result.holds(instructions[7].write(Reg::V(5)).unwrap(), 0));
        assert!(!find_result.holds(instructions[8].write(Reg::V(6)).unwrap(), 0));
        assert!(!find_result.holds(instructions[9].write(Reg::V(7)).unwrap(), 0));
        assert_eq!(instructions[10].name(), "image_sample");
        assert!(!find_result.holds(instructions[10].write(Reg::V(8)).unwrap(), 0));
        assert_eq!(instructions[11].name(), "image_sample_lz");
        assert!(find_result.holds(instructions[11].write(Reg::V(9)).unwrap(), 0));
    }

    #[test]
    fn partial_16bit_dst_writes_require_uniform_old_dst() {
        let data_words = [
            vop1(V_MOV_B32, 2, 0), // v2 = s0 (uniform)
            vop1(V_MOV_B32, 3, 0), // v3 = s0 (uniform)
            vop1(V_MOV_B32, 4, 0), // v4 = s0 (uniform)
            // v_cvt_f16_f32 into divergent v0 -> NOT uniform (high half kept)
            vop1(0x00A, 0, 0),
            // v_cvt_f16_f32 into uniform v2 -> uniform
            vop1(0x00A, 2, 0),
            // v_add_f16 into divergent v1 (v1 is entry VGPR) -> NOT uniform
            0xD532_0001,
            1 << 9, // v_add_f16 v1, s0, s1
            // v_add_f16 into uniform v3 -> uniform
            0xD532_0003,
            1 << 9, // v_add_f16 v3, s0, s1
            // v_fma_mixlo_f16 into divergent v5 (entry VGPR) -> NOT uniform
            0xCC21_0005,
            (1 << 9) | (2 << 18), // v_fma_mixlo_f16 v5, s0, s1, s2
            // v_fma_mixlo_f16 into uniform v4 -> uniform
            0xCC21_0004,
            (1 << 9) | (2 << 18), // v_fma_mixlo_f16 v4, s0, s1, s2
            S_ENDPGM,
        ];
        let code: Vec<u8> = data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect();
        let build_result = ir::build(&code, true, 16).unwrap();
        let current_state = structure::structure(&build_result).unwrap();
        let find_result = find(&build_result, &current_state, &[]).unwrap();
        let instructions = &build_result.blocks[0].insts;
        assert_eq!(instructions[3].name(), "v_cvt_f16_f32");
        assert!(!find_result.holds(instructions[3].write(Reg::V(0)).unwrap(), 0));
        assert_eq!(instructions[4].name(), "v_cvt_f16_f32");
        assert!(find_result.holds(instructions[4].write(Reg::V(2)).unwrap(), 0));
        assert_eq!(instructions[5].name(), "v_add_f16");
        assert!(!find_result.holds(instructions[5].write(Reg::V(1)).unwrap(), 0));
        assert_eq!(instructions[6].name(), "v_add_f16");
        assert!(find_result.holds(instructions[6].write(Reg::V(3)).unwrap(), 0));
        assert_eq!(instructions[7].name(), "v_fma_mixlo_f16");
        assert!(!find_result.holds(instructions[7].write(Reg::V(5)).unwrap(), 0));
        assert_eq!(instructions[8].name(), "v_fma_mixlo_f16");
        assert!(find_result.holds(instructions[8].write(Reg::V(4)).unwrap(), 0));
    }
}
