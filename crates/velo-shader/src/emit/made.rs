//! First-lane reads of values made of scalars.
//!
//! The console compiler does a wave's scalar float arithmetic in VGPRs: it moves the scalars
//! in, computes in every lane of EXEC, and takes the result back with `v_readfirstlane` (a
//! light's direction normalised, a reciprocal, the bits of a mask still to walk kept across
//! a loop). Every lane of EXEC holds the same result, a function of the scalars alone.
//!
//! A console wave64 program in two host waves of 32 cannot ask "the first lane of EXEC" of
//! one host wave: the lane may be in the other one, and where EXEC is a guard (the wave took
//! the branch together, [`crate::structure::structure_wide`]) a host wave may have no lane in
//! EXEC at all. The lowering then makes the halves meet twice per read (who has a lane, then
//! its value: four group barriers), and such reads stand inside the loops over lights.
//!
//! None of that is needed for these values. What the lanes of EXEC hold is what the
//! instructions make of the scalars, so every thread can compute it for itself, whether its
//! own lane is in EXEC or not: the same instructions on the thread's scalars, without the
//! guards. [`find`] names the values for which that holds and the reads it serves; the
//! lowering keeps "what the scalars make" beside the register's value for them
//! (`Lower::free`) and gives a read that.
//!
//! What is proved, per value (nothing is taken from the shape of the code):
//!
//! - it is written by a plain vector instruction (no DPP, no SDWA, no lane operation, no
//!   carry) whose operands are scalars that are not lane masks, constants, and such values
//!   again; or by a select (`v_cndmask_b32`) between such operands on the result of a
//!   compare of such operands, which is one answer for the wave; or it joins such values;
//! - a lane that runs the instruction ran the instructions that made its operands (their
//!   guards follow from this one's and from what holds in the block), so in a lane of EXEC
//!   the operands are what the scalars made, not what the register held before;
//! - at the read, a lane of EXEC ran the instruction that made the value, and the console
//!   wave has a lane in EXEC: either the read has no guard (a thread that gets there is such
//!   a lane), or it stands where every lane runs, behind the edge of a wave-wide branch
//!   that is only taken with some lane of that EXEC, or nothing but vector instructions and
//!   buffer and image accesses of lanes of that EXEC see what it gives ([`unseen_when_empty`]:
//!   the step of a march over the lanes still marching). (With EXEC empty the console reads
//!   lane 0's old register; the read is left to the exchange then, unless nothing sees it.)
//!
//! A condition that must still hold later is only compared with one made earlier where the
//! lane bits it is built from cannot have been written again in between: both instructions
//! are dominated by the writers of those bits, and for a value carried around a loop by a
//! join the writers must dominate the join.

use super::lower;
use crate::det::{HashMap, HashSet};
use crate::ir;
use std::cell::Cell;
use std::cell::RefCell;

use crate::gfx10::{Fields, Operand};
use crate::ir::{EXEC, Inst, Program, Reg, VCC, Value};
use crate::structure::{Atom, Bool, LaneExit, Meets, Structured};

/// What [`find`] proved.
#[derive(Debug, Default)]
pub(super) struct Made {
    /// Values for which the lowering keeps what the scalars make beside the register's value.
    pub needed: HashSet<Value>,
    /// Compares (block, instruction) of such values that a select among them reads: lowered
    /// from what the scalars make of their operands, so that every thread has the answer.
    pub compares: HashSet<(usize, usize)>,
    /// The first-lane reads (block, instruction) that are given it.
    pub reads: HashSet<(usize, usize)>,
    pub tests: HashSet<usize>,
}

/// Under what a lane holds what the scalars make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tag {
    /// Every lane that holds the value at all (that got to where it is written).
    Every,
    /// The lanes in which this held when the value was written.
    When(Bool),
}

/// An instruction that can make a value of scalars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A plain vector instruction and the VGPR dword it writes, lane by lane, from its
    /// operands alone.
    Plain(Value),
    /// A compare and (the low dword of) the lane mask it writes.
    Compare(Value),
    /// A select on the lane mask `1`, writing `0`.
    Select(Value, Value),
}

fn kind(instruction: &Inst) -> Option<Kind> {
    let Fields::Valu(v) = &instruction.fields else {
        return None;
    };
    let name = instruction.name();
    if v.dpp.is_some() || v.sdwa.is_some() {
        return None;
    }
    // (EXEC as an operand is a lane mask read as a number)
    if v.src.iter().any(|o| {
        matches!(*o, Operand::Scalar { code, .. } if code == EXEC || code == EXEC + 1)
            || *o == Operand::Const(252)
    }) {
        return None;
    }
    if name.starts_with("v_cmp_") {
        // (not `v_cmpx`: that one writes EXEC)
        let Some(Operand::Scalar { code, .. }) = v.dst else {
            return None;
        };
        return instruction.write(Reg::S(code)).map(Kind::Compare);
    }
    if name.starts_with("v_cmp")
        || name.starts_with("v_mbcnt")
        || name.contains("lane")
        || name.contains("_co_")
        || name.contains("_ci_")
        || !matches!(v.dst, Some(Operand::Vector { .. }))
    {
        return None;
    }
    let &[(Reg::V(_), w)] = instruction.writes.as_slice() else {
        return None;
    };
    // (a result of 16 bits keeps the other half of the register's old value, which a lane
    // outside EXEC does not have as the scalars made it)
    if partial(name) {
        return None;
    }
    if name == "v_cndmask_b32" {
        let Some(&Operand::Scalar { code, .. }) = v.src.get(2) else {
            return None;
        };
        return instruction
            .read(Reg::S(code))
            .map(|this_instruction| Kind::Select(w, this_instruction));
    }
    Some(Kind::Plain(w))
}

/// Whether `name` writes 16 bits of its destination and keeps the rest.
pub(super) fn partial(name: &str) -> bool {
    if name.starts_with("v_pk_") || name.starts_with("v_cvt_pk") {
        return false;
    }
    if name.contains("mixlo") || name.contains("mixhi") {
        return true;
    }
    // the first type in the name is the result's (`v_cvt_f32_f16`: 32 bits)
    name.split('_')
        .find(|t| {
            t.len() > 1
                && t[1..].chars().all(|character| character.is_ascii_digit())
                && matches!(&t[..1], "f" | "i" | "u" | "b")
        })
        .is_some_and(|value| value.ends_with("16") || value.ends_with('8'))
}

/// The registers an instruction reads as operands ([`crate::ir::operand_reads`]) and, for
/// one that adds into its destination (`v_fmac_f32` and the like), the destination: its old
/// value is an operand there, which the lowering reads as one.
pub(super) fn operands(program: &Program, instruction: &Inst) -> Vec<Reg> {
    let mut registers = ir::operand_reads(program, instruction);
    let name = instruction.name();
    let accumulates = name.contains("mac_") || name.starts_with("v_dot") && name.contains("c_");
    if accumulates
        && let Fields::Valu(valu) = &instruction.fields
        && let Some(Operand::Vector { reg: register, .. }) = valu.dst
    {
        registers.push(Reg::V(register));
    }
    registers
}

/// The registers of the lane mask a select reads (not operands made of scalars: the compare
/// that wrote the mask is asked instead).
fn select_mask(instruction: &Inst) -> Option<u8> {
    match &instruction.fields {
        Fields::Valu(valu) if instruction.name() == "v_cndmask_b32" => match valu.src.get(2) {
            Some(&Operand::Scalar { code, .. }) => Some(code),
            _ => None,
        },
        _ => None,
    }
}

/// Joins [`implied`] takes apart one inside the other, and the steps it takes for one
/// question, before the answer is "not known".
const DEPTH: usize = 6;
const STEPS: usize = 256;

/// The masks a joined mask's bit can be a copy of: `x` is a lane mask joined at a block's
/// entry (EXEC put back after a branch's arms or around a loop: an [`Atom::Phi`]). A lane's
/// bit of it is the bit of the mask that came over the edge the lane arrived by. Where that
/// mask is again a joined mask's bare bit (loops that put EXEC back as they found it hand
/// the same bit round: the inner loop's join, the join behind it, the outer loop's), the
/// lane's bit is in the end a copy of a mask that came in from outside those joins.
///
/// Returns those masks with the blocks their edges leave, or `None` if there is none or the
/// copies cannot be followed. A join is only followed into another whose block lies under
/// `x`'s (dominated by it) and dominates the edge that brings its bit: from the moment the
/// outside mask came in until the lane stands anywhere under `x`'s block, the lane then
/// never left the blocks `x`'s block dominates (it would have had to come back in through
/// that block, by an edge from outside). So an outside mask still says now what it said
/// then if none of its lane bits is written under `x`'s block: the caller's check.
fn copied_from(
    program: &Program,
    structured: &Structured,
    definition: &HashMap<Value, (usize, Option<usize>)>,
    dominates: &dyn Fn(usize, usize) -> bool,
    value: Value,
) -> Option<(usize, Vec<(Bool, usize)>, bool)> {
    let join = |e: Bool| match structured.bools.node(e) {
        Some((Atom::Phi(z), Bool::FALSE, Bool::TRUE)) if structured.masks.get(&z) == Some(&e) => {
            match definition.get(&z) {
                Some(&(block, None)) => Some((z, block)),
                _ => None,
            }
        }
        _ => None,
    };
    let (_, head) = join(*structured.masks.get(&value)?)?;
    let (mut inside, mut workload, mut outside) = (vec![value], vec![value], Vec::new());
    let mut handed_round = false;
    while let Some(y) = workload.pop() {
        let (edges, &(block, _)) = (structured.phi_masks.get(&y)?, definition.get(&y)?);
        let predicates = &program.blocks[block].preds;
        if edges.len() != predicates.len() {
            return None;
        }
        for (&edge, &predicate) in edges.iter().zip(predicates) {
            match join(edge) {
                Some((z, zb))
                    if structured.phi_masks.contains_key(&z)
                        && dominates(head, zb)
                        && dominates(zb, predicate) =>
                {
                    handed_round = true;
                    if !inside.contains(&z) {
                        inside.push(z);
                        workload.push(z);
                    }
                }
                _ => outside.push((edge, predicate)),
            }
        }
    }
    (!outside.is_empty()).then_some((head, outside, handed_round))
}

/// Whether `t` holds in every lane that is in block `at` with all of `facts` holding.
///
/// Where that does not follow from the conditions as they stand, a joined lane mask is
/// taken apart ([`copied_from`]), up to `depth` of them one inside the other:
/// - `t` itself a joined mask's bit holds if every mask it can be a copy of does;
/// - with a joined mask's bit among the facts, `t` follows if it does with the bit clear
///   and with the bit set together with each mask it can be a copy of.
///
/// That needs the lane to have come through the join's block (it dominates `at`; for a join
/// found on an edge of another, the block that edge leaves), and the masks to be built from
/// lane bits that are not written again between the join and where the facts are taken:
/// none whose writer is dominated by the join's block or by one of `through`, the blocks of
/// the joins already taken apart (a bit written in a loop the join heads would be the last
/// round's on the edge and this round's in `facts`).
#[allow(clippy::too_many_arguments)]
fn implied(
    program: &Program,
    structured: &Structured,
    definition: &HashMap<Value, (usize, Option<usize>)>,
    dominates: &dyn Fn(usize, usize) -> bool,
    (visited, steps): (&RefCell<Meets>, &Cell<usize>),
    (known_facts, location, through): (&[(Bool, bool)], usize, &[usize]),
    t: Bool,
    depth: usize,
) -> bool {
    // (a question that takes too many steps is answered "not known")
    if steps.get() == 0 {
        return false;
    }
    steps.set(steps.get() - 1);
    let mut everything: Vec<(Bool, bool)> = known_facts.to_vec();
    everything.push((t, false));
    if !structured
        .bools
        .meet_seen(&everything, &mut visited.borrow_mut())
    {
        return true;
    }
    if depth == 0 {
        return false;
    }
    // whether a lane bit `e` is built from may have been written again under one of `blocks`
    let stale = |e: Bool, blocks: &[usize]| {
        structured.bools.support(e).iter().any(|item| {
            item.values().any(|this_item| {
                definition
                    .get(&this_item)
                    .is_some_and(|&(value, _)| blocks.iter().any(|&block| dominates(block, value)))
            })
        })
    };
    if let Some((Atom::Phi(x), Bool::FALSE, Bool::TRUE)) = structured.bools.node(t)
        && structured.masks.get(&x) == Some(&t)
        && let Some((head, outside, _)) = copied_from(program, structured, definition, dominates, x)
        && dominates(head, location)
    {
        let mut through = through.to_vec();
        through.push(head);
        if outside.iter().all(|&(item, _)| {
            !stale(item, &through)
                && implied(
                    program,
                    structured,
                    definition,
                    dominates,
                    (visited, steps),
                    (known_facts, location, &through),
                    item,
                    depth - 1,
                )
        }) {
            return true;
        }
    }
    let joins: Vec<Value> = known_facts
        .iter()
        .flat_map(|fact| structured.bools.support(fact.0))
        .filter_map(|item| match item {
            Atom::Phi(phi) => Some(phi),
            _ => None,
        })
        .collect();
    joins.into_iter().any(|join| {
        let Some(&bit) = structured.masks.get(&join) else {
            return false;
        };
        let Some((head, outside, handed_round)) =
            copied_from(program, structured, definition, dominates, join)
        else {
            return false;
        };
        if !dominates(head, location) {
            return false;
        }
        let mut through = through.to_vec();
        through.push(head);
        // (handed round a loop, the bit is as old as the loop's start: `t` must not be
        // built from bits written in the loop either)
        if outside.iter().any(|&(item, _)| stale(item, &through))
            || handed_round && stale(t, &through)
        {
            return false;
        }
        let with = |more: &[(Bool, bool)], location: usize| {
            let mut this_facts = known_facts.to_vec();
            this_facts.extend_from_slice(more);
            implied(
                program,
                structured,
                definition,
                dominates,
                (visited, steps),
                (&this_facts, location, &through),
                t,
                depth - 1,
            )
        };
        // (with the bit clear nothing new is known: only what already followed)
        with(&[(bit, false)], location)
            && outside
                .iter()
                .all(|&(item, this_item)| with(&[(bit, true), (item, true)], this_item))
    })
}

/// The values made of scalars and the first-lane reads they serve. `all`: per block, whether
/// every lane runs it (`lower::all_lane_blocks`).
pub(super) fn find(program: &Program, structured: &Structured, everything: &[bool]) -> Made {
    let order = ir::reverse_postorder(&program.blocks);
    let mut index = vec![usize::MAX; program.blocks.len()];
    for (this_index, &b) in order.iter().enumerate() {
        index[b] = this_index;
    }
    let idom = ir::idoms(&program.blocks, &order, &index);
    let dominates = |a: usize, mut b: usize| loop {
        if a == b {
            return true;
        }
        let get_result = idom.get(b).copied().unwrap_or(usize::MAX);
        if get_result == b || get_result == usize::MAX {
            return false;
        }
        b = get_result;
    };
    let is_mask = |this_value: Value| {
        structured.masks.contains_key(&this_value) || structured.highs.contains_key(&this_value)
    };
    // where each value is written (program inputs: nowhere, before everything)
    let mut definition: HashMap<Value, (usize, Option<usize>)> = HashMap::default();
    // the VGPR values made of scalars, and the compares' answers (by the mask's low dword)
    let mut tags: HashMap<Value, Tag> = HashMap::default();
    let mut answers: HashMap<Value, Tag> = HashMap::default();
    for &b in &order {
        let block = &program.blocks[b];
        for phi in &block.phis {
            definition.insert(phi.value, (b, None));
            if matches!(phi.reg, Reg::V(_)) {
                tags.insert(phi.value, Tag::Every);
            }
        }
        for (this_index, instruction) in block.insts.iter().enumerate() {
            for &(_, item) in &instruction.writes {
                definition.insert(item, (b, Some(this_index)));
            }
            let marker = structured.guards[b][this_index].map_or(Tag::Every, Tag::When);
            match kind(instruction) {
                Some(Kind::Plain(w) | Kind::Select(w, _)) => {
                    tags.insert(w, marker);
                }
                Some(Kind::Compare(this_compare)) => {
                    answers.insert(this_compare, marker);
                }
                None => {}
            }
        }
    }
    let visited = RefCell::new(Meets::default());
    // whether the lane bits `t` is built from are all written before block `b` is entered,
    // every time it is (their writers dominate it)
    let settled = |t: Bool, b: usize| {
        structured.bools.support(t).iter().all(|a| {
            a.values().all(|item| {
                definition
                    .get(&item)
                    .is_none_or(|&(this_value, _)| this_value != b && dominates(this_value, b))
            })
        })
    };
    // whether `t` holds in every lane that is in block `at` with all of `facts` holding
    // (asked again and again while the set settles: each question is answered once)
    let requested: RefCell<HashMap<(Vec<(Bool, bool)>, usize, Bool), bool>> = Default::default();
    let implies = |known_facts: &[(Bool, bool)], location: usize, t: Bool| {
        let lookup_key = (known_facts.to_vec(), location, t);
        if let Some(&known) = requested.borrow().get(&lookup_key) {
            return known;
        }
        let steps = Cell::new(STEPS);
        let r = implied(
            program,
            structured,
            &definition,
            &dominates,
            (&visited, &steps),
            (known_facts, location, &[]),
            t,
            DEPTH,
        );
        requested.borrow_mut().insert(lookup_key, r);
        r
    };
    let retained = |known_facts: &[(Bool, bool)], location: usize, marker: Option<Tag>| match marker
    {
        None => false,
        Some(Tag::Every) => true,
        Some(Tag::When(this_when)) => implies(known_facts, location, this_when),
    };
    // The largest set that keeps itself: start from every candidate and take out what
    // fails, until nothing does. (A value carried around a loop is made of scalars if what
    // enters the loop is and what the loop makes of it is.)
    loop {
        let mut modified = false;
        for &b in &order {
            let block = &program.blocks[b];
            for phi in &block.phis {
                let Some(&previous) = tags.get(&phi.value) else {
                    continue;
                };
                // The lanes that hold it over every edge: all of them, or those of one
                // condition the edges' own follow from (EXEC inside a loop and the wider
                // EXEC the loop was entered with).
                let arguments: Option<Vec<(Tag, usize)>> = phi
                    .args
                    .iter()
                    .enumerate()
                    .map(|(this_index, argument)| {
                        Some((
                            tags.get(argument).copied()?,
                            block.preds.get(this_index).copied()?,
                        ))
                    })
                    .collect();
                let marker = arguments.and_then(|arguments| {
                    // (`c`: what is known of a lane on each edge beyond what holds in the
                    // block the edge leaves)
                    let over = |callback: &dyn Fn(usize) -> Option<Bool>| {
                        arguments.iter().enumerate().all(|(this_index, &(t, q))| {
                            let mut known_facts = vec![(structured.reach[q], true)];
                            known_facts.extend(callback(this_index).map(|item| (item, true)));
                            retained(&known_facts, q, Some(t))
                        })
                    };
                    if over(&|_| None) {
                        return Some(Tag::Every);
                    }
                    if let Some(this_map) = arguments.iter().find_map(|&(item, _)| match item {
                        Tag::When(this_when)
                            if settled(this_when, b) && over(&|_| Some(this_when)) =>
                        {
                            Some(this_when)
                        }
                        _ => None,
                    }) {
                        return Some(Tag::When(this_map));
                    }
                    // The lanes of EXEC as it is joined at this very block (a loop that
                    // narrows EXEC once it is entered): on each edge that is the mask the
                    // edge brings, and the join is written together with this one.
                    let exec = block
                        .phis
                        .iter()
                        .find(|this_phis| this_phis.reg == Reg::S(EXEC))?
                        .value;
                    let (&bit, edges) = (
                        structured.masks.get(&exec)?,
                        structured.phi_masks.get(&exec)?,
                    );
                    (structured.bools.node(bit) == Some((Atom::Phi(exec), Bool::FALSE, Bool::TRUE))
                        && edges.len() == arguments.len()
                        && over(&|k| Some(edges[k])))
                    .then_some(Tag::When(bit))
                });
                if marker != Some(previous) {
                    modified = true;
                    match marker {
                        Some(this_tag) => tags.insert(phi.value, this_tag),
                        None => tags.remove(&phi.value),
                    };
                }
            }
            for (this_index, instruction) in block.insts.iter().enumerate() {
                let Some(k) = kind(instruction) else { continue };
                let there = match k {
                    Kind::Plain(w) | Kind::Select(w, _) => tags.contains_key(&w),
                    Kind::Compare(this_compare) => answers.contains_key(&this_compare),
                };
                if !there {
                    continue;
                }
                let mut known_facts = vec![(structured.reach[b], true)];
                known_facts.extend(structured.guards[b][this_index].map(|g| (g, true)));
                let bit_mask = select_mask(instruction);
                let mut succeeded =
                    operands(program, instruction)
                        .into_iter()
                        .all(|register| match register {
                            // (every vector instruction reads EXEC; [`kind`] takes none that names it)
                            Reg::S(c) if c == EXEC || c == EXEC + 1 => true,
                            Reg::S(c)
                                if bit_mask.is_some_and(|this_bit_mask| {
                                    c == this_bit_mask || c == this_bit_mask + 1
                                }) =>
                            {
                                true
                            }
                            Reg::S(_) => instruction.read(register).is_none_or(|x| !is_mask(x)),
                            Reg::V(_) => retained(
                                &known_facts,
                                b,
                                instruction
                                    .read(register)
                                    .and_then(|x| tags.get(&x).copied()),
                            ),
                            _ => false,
                        });
                // a select: the lanes that run it ran the compare, whose answer is one for
                // the wave
                if let Kind::Select(_, m) = k {
                    succeeded = succeeded && retained(&known_facts, b, answers.get(&m).copied());
                }
                if !succeeded {
                    match k {
                        Kind::Plain(w) | Kind::Select(w, _) => tags.remove(&w),
                        Kind::Compare(this_compare) => answers.remove(&this_compare),
                    };
                    modified = true;
                }
            }
        }
        if !modified {
            break;
        }
    }
    // where each value is read: (block, instruction); a join's argument as `usize::MAX`
    let mut uses: HashMap<Value, Vec<(usize, usize)>> = HashMap::default();
    for (b, block) in program.blocks.iter().enumerate() {
        for phi in &block.phis {
            for &argument in &phi.args {
                uses.entry(argument).or_default().push((b, usize::MAX));
            }
        }
        for (this_index, instruction) in block.insts.iter().enumerate() {
            for &(_, item) in &instruction.reads {
                uses.entry(item).or_default().push((b, this_index));
            }
        }
    }
    // The reads.
    let mut created = Made::default();
    let Some(regions) = lower::lane_regions(structured) else {
        return created;
    };
    let has_lane = |b: usize, g: Bool| {
        everything.get(b).copied().unwrap_or(false)
            && (0..structured.exits.len())
                .filter(|this_index| structured.wide.contains(this_index))
                .any(|this_index| {
                    let LaneExit::Branch {
                        when,
                        taken: claimed,
                        not_taken,
                    } = structured.exits[this_index]
                    else {
                        return false;
                    };
                    let Some(any) = structured.wave_any.get(this_index).copied().flatten() else {
                        return false;
                    };
                    // the edge the wave only takes with some lane for it (`when` holding
                    // in one, or failing in one)
                    let s = if any { claimed } else { not_taken };
                    claimed != not_taken
                        && program.blocks[s].preds.as_slice() == [this_index]
                        && dominates(s, b)
                        && implies(&[(when, any), (structured.reach[b], true)], b, g)
                })
    };
    for &b in &order {
        let Some(last) = program.blocks[b].insts.last() else {
            continue;
        };
        if !matches!(last.name(), "s_cbranch_vccz" | "s_cbranch_vccnz") {
            continue;
        }
        let Some(this_last) = last.read(Reg::S(VCC)) else {
            continue;
        };
        let Some(&(cb, Some(ci))) = definition.get(&this_last) else {
            continue;
        };
        let compare = &program.blocks[cb].insts[ci];
        let scalars = kind(compare) == Some(Kind::Compare(this_last))
            && operands(program, compare)
                .into_iter()
                .all(|register| match register {
                    Reg::S(c) if c == EXEC || c == EXEC + 1 => true,
                    Reg::S(_) => compare.read(register).is_none_or(|x| !is_mask(x)),
                    _ => false,
                });
        if scalars && structured.guards[cb][ci].is_none_or(|g| has_lane(cb, g)) {
            created.tests.insert(b);
        }
    }
    for &b in &order {
        for (this_index, instruction) in program.blocks[b].insts.iter().enumerate() {
            if instruction.name() != "v_readfirstlane_b32" {
                continue;
            }
            let Fields::Valu(valu) = &instruction.fields else {
                continue;
            };
            let Some(&Operand::Vector { reg: register, .. }) = valu.src.first() else {
                continue;
            };
            let Some(w) = instruction.read(Reg::V(register)) else {
                continue;
            };
            let lock_guard = structured.guards[b][this_index];
            let mut known_facts = vec![(structured.reach[b], true)];
            known_facts.extend(lock_guard.map(|g| (g, true)));
            // a lane of EXEC here ran the instruction that made the value
            if !retained(&known_facts, b, tags.get(&w).copied()) {
                continue;
            }
            // and there is one
            if let Some(g) = lock_guard
                && !has_lane(b, g)
                && !unseen_when_empty(program, structured, &uses, &implies, (b, this_index), g)
            {
                continue;
            }
            // What the read is made of, and whether every lane of the console wave that
            // holds it holds the same: see [`alike`].
            match alike(program, &definition, &regions, w, b) {
                Ok((needed, compares)) => {
                    created.reads.insert((b, this_index));
                    created.needed.extend(needed);
                    created.compares.extend(compares);
                }
                Err(_) => {}
            }
        }
    }
    created
}

/// Whether the result of the first-lane read `at` (block, instruction), under the guard `g`,
/// is seen only where a lane of that EXEC is: what the console reads with no lane in EXEC
/// (lane 0's old register) then changes nothing, and the number the scalars make is as good.
///
/// Followed through scalar arithmetic (SOP instructions that write no lane mask, EXEC
/// included, and SCC): every other reader must be a vector instruction that is not a lane
/// operation (a lane outside EXEC keeps its own result whatever the operands) or a buffer or
/// image access (masked by EXEC), whose lanes, wherever it stands, are lanes for which `g`
/// held at the read. Any other reader, a join, a branch or a scalar load, says no.
fn unseen_when_empty(
    program: &Program,
    structured: &Structured,
    uses: &HashMap<Value, Vec<(usize, usize)>>,
    implies: &dyn Fn(&[(Bool, bool)], usize, Bool) -> bool,
    location: (usize, usize),
    g: Bool,
) -> bool {
    let is_mask = |value: Value| {
        structured.masks.contains_key(&value) || structured.highs.contains_key(&value)
    };
    let Some(&(_, w)) = program.blocks[location.0].insts[location.1].writes.first() else {
        return false;
    };
    let (mut workload, mut visited) = (vec![w], HashSet::default());
    while let Some(v) = workload.pop() {
        if !visited.insert(v) {
            continue;
        }
        if visited.len() > 64 {
            return false;
        }
        for &(b, item) in uses.get(&v).map_or(&[][..], Vec::as_slice) {
            let Some(instruction) = program.blocks[b].insts.get(item) else {
                return false;
            };
            let name = instruction.name();
            match &instruction.fields {
                Fields::Sop { .. } => {
                    let plain = !name.starts_with("s_cbranch")
                        && !name.contains("saveexec")
                        && !name.starts_with("s_setreg");
                    let writes = instruction.writes.iter().all(|&(r, this_item)| match r {
                        Reg::S(c) => c != EXEC && c != EXEC + 1 && !is_mask(this_item),
                        Reg::Scc => true,
                        _ => false,
                    });
                    if !plain || !writes {
                        return false;
                    }
                    workload.extend(instruction.writes.iter().map(|write| write.1));
                }
                Fields::Valu(_) | Fields::Buffer { .. } | Fields::Image { .. }
                    if !name.contains("lane") =>
                {
                    let mut known_facts = vec![(structured.reach[b], true)];
                    known_facts
                        .extend(structured.guards[b][item].map(|this_item| (this_item, true)));
                    if !implies(&known_facts, b, g)
                        || !implies(&known_facts, b, structured.reach[location.0])
                    {
                        return false;
                    }
                }
                _ => return false,
            }
        }
    }
    true
}

/// The values a first-lane read of `w` (in block `at`) is made of, and the compares among
/// them a select reads, if every lane of the console wave that gets to the read with `w`
/// holds the same value; else the block where that fails.
///
/// What a lane holds is what the scalars made along the lane's own path. That is one value
/// for the wave where every choice of path the values depend on is the whole wave's: no
/// value is made under a per-lane branch (in its region, [`super::lower::lane_regions`]) and
/// used where lanes that did not take that path, or took it another number of times (a
/// per-lane loop left at different rounds), stand too; and no join of them takes its value
/// by an edge that a per-lane branch chose. Each thread of the two host waves then computes
/// the value the console's first lane of EXEC holds, whichever lane that is.
fn alike(
    program: &Program,
    definition: &HashMap<Value, (usize, Option<usize>)>,
    regions: &[(usize, Vec<bool>)],
    w: Value,
    location: usize,
) -> Result<(HashSet<Value>, HashSet<(usize, usize)>), usize> {
    // made in `d`, used in `u`: `d` in a per-lane region that `u` is not in
    let apart = |number: usize, u: usize| regions.iter().any(|(_, r)| r[number] && !r[u]);
    // a join some of whose ways in a per-lane branch chose
    let chosen = |number: usize| {
        regions.iter().any(|(x, r)| {
            !r[number]
                && program.blocks[number]
                    .preds
                    .iter()
                    .any(|&predicate| predicate == *x || r[predicate])
        })
    };
    let vectors = |number: usize, this_number: usize| {
        let instruction = &program.blocks[number].insts[this_number];
        operands(program, instruction)
            .into_iter()
            .filter(|r| matches!(r, Reg::V(_)))
            .filter_map(|item| instruction.read(item))
            .collect::<Vec<Value>>()
    };
    let (mut needed, mut compares) = (HashSet::default(), HashSet::default());
    let mut visited: HashSet<(Value, usize)> = HashSet::default();
    let mut workload = vec![(w, location)];
    while let Some((v, u)) = workload.pop() {
        if !visited.insert((v, u)) {
            continue;
        }
        needed.insert(v);
        let Some(&(second, i)) = definition.get(&v) else {
            continue;
        };
        if apart(second, u) {
            return Err(program.blocks[u].offset);
        }
        match i {
            None => {
                if chosen(second) {
                    return Err(program.blocks[second].offset);
                }
                if let Some(phi) = program.blocks[second]
                    .phis
                    .iter()
                    .find(|phi| phi.value == v)
                {
                    workload.extend(phi.args.iter().map(|&argument| (argument, second)));
                }
            }
            Some(i) => {
                workload.extend(vectors(second, i).into_iter().map(|item| (item, second)));
                if let Some(Kind::Select(_, m)) = kind(&program.blocks[second].insts[i])
                    && let Some(&(cb, Some(ci))) = definition.get(&m)
                {
                    if apart(cb, second) {
                        return Err(program.blocks[second].offset);
                    }
                    compares.insert((cb, ci));
                    workload.extend(vectors(cb, ci).into_iter().map(|item| (item, cb)));
                }
            }
        }
    }
    Ok((needed, compares))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx10;
    use crate::ir;
    use crate::structure;

    // Synthetic GFX10 words. Scalar operand codes: s0-s105, vcc 106, exec 126, the integers
    // 0-64 from 128; a VGPR as a VALU source from 256.
    const fn sop1(operation: u32, sdst: u32, ssrc0: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | operation << 8 | ssrc0
    }
    const fn sopp(operation: u32, location: u32, destination: u32) -> u32 {
        0xBF80_0000
            | operation << 16
            | (((destination as i32 - location as i32 - 4) / 4) as u32 & 0xFFFF)
    }
    const fn vop1(operation: u32, vdst: u32, src0: u32) -> u32 {
        0x7E00_0000 | vdst << 17 | operation << 9 | src0
    }
    const fn vopc(operation: u32, src0: u32, vsrc1: u32) -> u32 {
        0x7C00_0000 | operation << 17 | vsrc1 << 9 | src0
    }
    const VCC: u32 = 106;
    const EXEC: u32 = 126;
    const fn int(number: u32) -> u32 {
        128 + number
    }
    const fn v(number: u32) -> u32 {
        256 + number
    }
    const S_MOV_B32: u32 = 0x03;
    const S_MOV_B64: u32 = 0x04;
    const S_AND_SAVEEXEC_B64: u32 = 0x24;
    const S_CBRANCH_EXECZ: u32 = 0x08;
    const V_MOV_B32: u32 = 0x01;
    const V_READFIRSTLANE_B32: u32 = 0x02;
    const V_CMP_EQ_U32: u32 = 0xc2;
    const V_CMPX_EQ_U32: u32 = 0xd2;
    const S_ENDPGM: u32 = 0xBF81_0000;
    const S_CBRANCH_VCCNZ: u32 = 0x07;
    const fn vop3(operation: u32, target: u32, src0: u32, src1: u32) -> [u32; 2] {
        [0xD400_0000 | operation << 16 | target, src1 << 9 | src0]
    }

    fn program(data_words: &[u32], listing: &[&str]) -> (Program, Structured) {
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
        (build_result, current_state)
    }

    /// A per-lane skip around code that reloads s27, which the compiler keeps in s60 and moves
    /// back before the lanes join (as a multi-copy submerged volume pass does):
    /// every thread holds the same s27 after the join, whether it ran the region or not. Without
    /// the move back, a thread that ran the region holds 7 where one that skipped it holds 5.
    #[test]
    fn a_scalar_moved_back_does_not_escape() {
        let data_words = |back: bool| {
            vec![
                sop1(S_MOV_B32, 27, int(5)),       // 0x00
                vopc(V_CMP_EQ_U32, int(0), 0),     // 0x04
                sop1(S_AND_SAVEEXEC_B64, 0, VCC),  // 0x08
                sopp(S_CBRANCH_EXECZ, 0x0c, 0x20), // 0x0c
                sop1(S_MOV_B32, 60, 27),           // 0x10
                sop1(S_MOV_B32, 27, int(7)),       // 0x14
                vop1(V_MOV_B32, 1, 27),            // 0x18
                if back {
                    sop1(S_MOV_B32, 27, 60)
                } else {
                    0xBF80_0000
                }, // 0x1c
                sop1(S_MOV_B64, EXEC, 0),          // 0x20
                vop1(V_MOV_B32, 2, 27),            // 0x24
                S_ENDPGM,
            ]
        };
        let listing = |back: &'static str| {
            vec![
                "s_mov_b32 s27, 5",
                "v_cmp_eq_u32 vcc, 0, v0",
                "s_and_saveexec_b64 s[0:1], vcc",
                "s_cbranch_execz label_0020",
                "s_mov_b32 s60, s27",
                "s_mov_b32 s27, 7",
                "v_mov_b32 v1, s27",
                back,
                "s_mov_b64 exec, s[0:1]",
                "v_mov_b32 v2, s27",
                "s_endpgm",
            ]
        };
        let (p, current_state) = program(&data_words(true), &listing("s_mov_b32 s27, s60"));
        assert_eq!(
            super::super::lower::scalar_escapes(&p, &current_state),
            Some(vec![])
        );
        let (p, current_state) = program(&data_words(false), &listing("s_nop 0x0000"));
        assert!(
            super::super::lower::scalar_escapes(&p, &current_state)
                .is_some_and(|value| !value.is_empty())
        );
    }

    /// A first-lane read of a value made of scalars under a guard no wave-wide branch shows has
    /// a lane: given what the scalars make where only the guard's lanes read the result, and
    /// left to the exchange where a lane outside the guard reads it too (with no lane in EXEC
    /// the console's read gives lane 0's old register).
    #[test]
    fn a_read_seen_only_under_its_guard_is_made() {
        let data_words = |outside: bool| {
            vec![
                vop1(V_MOV_B32, 1, 2),              // 0x00 v1 = s2
                sop1(S_MOV_B64, 0, EXEC),           // 0x04
                vopc(V_CMPX_EQ_U32, int(0), 0),     // 0x08
                vop1(V_READFIRSTLANE_B32, 3, v(1)), // 0x0c
                vop1(V_MOV_B32, 4, 3),              // 0x10
                sop1(S_MOV_B64, EXEC, 0),           // 0x14
                if outside {
                    vop1(V_MOV_B32, 5, 3)
                } else {
                    0xBF80_0000
                }, // 0x18
                S_ENDPGM,
            ]
        };
        let listing = |latest: &'static str| {
            vec![
                "v_mov_b32 v1, s2",
                "s_mov_b64 s[0:1], exec",
                "v_cmpx_eq_u32 exec, 0, v0",
                "v_readfirstlane_b32 s3, v1",
                "v_mov_b32 v4, s3",
                "s_mov_b64 exec, s[0:1]",
                latest,
                "s_endpgm",
            ]
        };
        let reads = |this_program: &Program, structured: &Structured| {
            let everything = super::super::lower::all_lane_blocks(structured).unwrap();
            let created = find(this_program, structured, &everything);
            created
                .reads
                .iter()
                .map(|&(item, this_item)| this_program.blocks[item].insts[this_item].machine.offset)
                .collect::<Vec<usize>>()
        };
        let (p, current_state) = program(&data_words(false), &listing("s_nop 0x0000"));
        assert_eq!(reads(&p, &current_state), [0x0c]);
        let (p, current_state) = program(&data_words(true), &listing("v_mov_b32 v5, s3"));
        assert_eq!(reads(&p, &current_state), Vec::<usize>::new());
    }

    #[test]
    fn a_branch_on_a_compare_of_scalars_is_one_test_for_the_wave() {
        let tests = |data_words: &[u32], listing: &[&str]| {
            let (p, current_state) = program(data_words, listing);
            let everything = super::super::lower::all_lane_blocks(&current_state).unwrap();
            let mut location: Vec<usize> = find(&p, &current_state, &everything)
                .tests
                .iter()
                .map(|&this_test| p.blocks[this_test].insts.last().unwrap().machine.offset)
                .collect();
            location.sort_unstable();
            location
        };
        let [low, high] = vop3(V_CMP_EQ_U32, VCC, 2, int(0));
        let of_scalars = [
            low,
            high,
            sopp(S_CBRANCH_VCCNZ, 0x08, 0x10),
            vop1(V_MOV_B32, 1, 2),
            S_ENDPGM,
        ];
        assert_eq!(
            tests(
                &of_scalars,
                &[
                    "v_cmp_eq_u32 vcc, s2, 0",
                    "s_cbranch_vccnz label_0010",
                    "v_mov_b32 v1, s2",
                    "s_endpgm"
                ],
            ),
            [0x08]
        );
        let of_a_lane_value = [
            vopc(V_CMP_EQ_U32, int(0), 0),
            sopp(S_CBRANCH_VCCNZ, 0x04, 0x0c),
            vop1(V_MOV_B32, 1, 2),
            S_ENDPGM,
        ];
        assert_eq!(
            tests(
                &of_a_lane_value,
                &[
                    "v_cmp_eq_u32 vcc, 0, v0",
                    "s_cbranch_vccnz label_000C",
                    "v_mov_b32 v1, s2",
                    "s_endpgm"
                ],
            ),
            Vec::<usize>::new()
        );
        let under_an_unproven_guard = [
            sop1(S_MOV_B64, 0, EXEC),
            vopc(V_CMPX_EQ_U32, int(0), 0),
            low,
            high,
            sopp(S_CBRANCH_VCCNZ, 0x10, 0x18),
            vop1(V_MOV_B32, 1, 2),
            sop1(S_MOV_B64, EXEC, 0),
            S_ENDPGM,
        ];
        assert_eq!(
            tests(
                &under_an_unproven_guard,
                &[
                    "s_mov_b64 s[0:1], exec",
                    "v_cmpx_eq_u32 exec, 0, v0",
                    "v_cmp_eq_u32 vcc, s2, 0",
                    "s_cbranch_vccnz label_0018",
                    "v_mov_b32 v1, s2",
                    "s_mov_b64 exec, s[0:1]",
                    "s_endpgm",
                ],
            ),
            Vec::<usize>::new()
        );
    }
}
