//! Jump threading for uniform diamonds. One arm can set a flag that fixes
//! the join's next branch. Registers recycled on that arm then never reach
//! the other successor, even if an ordinary SSA phi joins their values.
use crate::det::HashMap;
use crate::gfx10::{Fields, Operand, Valu};
use crate::ir::{Exit, Program, Reg, Value};
use crate::resource;
use crate::structure::{Atom, Bool, LaneExit, Structured};

fn plain(valu: &Valu) -> bool {
    valu.abs == 0
        && valu.neg == 0
        && valu.opsel == 0
        && !valu.clamp
        && valu.omod == 0
        && valu.sdwa.is_none()
        && valu.dpp.is_none()
}

fn immediate(operand: Operand) -> Option<u32> {
    match operand {
        Operand::Const(c) => resource::inline(c),
        Operand::Literal(literal) => Some(literal),
        _ => None,
    }
}

pub(super) fn constant_edges(
    program: &Program,
    structured: &Structured,
) -> Vec<(usize, usize, usize)> {
    let mut constants = HashMap::default();
    for (index, block) in program.blocks.iter().enumerate() {
        for (this_index, instruction) in block.insts.iter().enumerate() {
            if instruction.name() == "v_mov_b32"
                && structured.guards[index][this_index].is_none()
                && let Fields::Valu(valu) = &instruction.fields
                && plain(valu)
                && let [source] = valu.src.as_slice()
                && let Some(data_word) = immediate(*source)
                && let [(_, target)] = instruction.writes.as_slice()
            {
                constants.insert(*target, data_word);
            }
        }
    }
    let mut edges = Vec::new();
    for (join, block) in program.blocks.iter().enumerate() {
        let LaneExit::Branch {
            when,
            taken: claimed,
            not_taken,
        } = structured.exits[join]
        else {
            continue;
        };
        if when == Bool::TRUE || when == Bool::FALSE {
            continue;
        }
        // Keep memory accesses and wave operations at their original
        // reconvergence point. Only duplicate scalar ALU and comparisons.
        if !block
            .insts
            .iter()
            .all(|instruction| match &instruction.fields {
                Fields::Sop { .. } => true,
                Fields::Sopp { .. } => instruction.name().starts_with("s_cbranch_"),
                Fields::Valu(_) => instruction.name().starts_with("v_cmp_"),
                _ => false,
            })
        {
            continue;
        }
        let [a, b] = block.preds.as_slice() else {
            continue;
        };
        // A triangle has a direct edge from the fork to the join. A full
        // diamond has an unconditional jump at the end of each arm.
        let arm_from = |arm: usize| match program.blocks[arm].preds.as_slice() {
            &[fork] if program.blocks[arm].exit == Exit::Jump(join) => Some(fork),
            _ => None,
        };
        let fork = match (arm_from(*a), arm_from(*b)) {
            (Some(f), Some(g)) if f == g => f,
            (_, Some(f)) if f == *a => f,
            (Some(f), _) if f == *b => f,
            _ => continue,
        };
        if fork == join || a == b {
            continue;
        }
        let LaneExit::Branch { when: record, .. } = structured.exits[fork] else {
            continue;
        };
        if !structured
            .bools
            .support(record)
            .iter()
            .all(|a| matches!(a, Atom::Uniform(_)))
        {
            continue;
        }
        for (edge, &predicate) in block.preds.iter().enumerate() {
            let value = |this_value: Value| {
                let input = block
                    .phis
                    .iter()
                    .find(|this_phis| this_phis.value == this_value)
                    .map_or(this_value, |this_phis| this_phis.args[edge]);
                constants.get(&input).copied()
            };
            // Restrict the branch's decision diagram to known comparisons.
            // Unknown tests stop the proof. Keep the original join for the
            // other arm, which may still go either way.
            let mut condition = when;
            while let Some((Atom::Lane(identifier), low, high)) = structured.bools.node(condition) {
                let Some(inst) = block.insts.iter().find(|instruction| {
                    instruction
                        .writes
                        .iter()
                        .any(|&(_, item)| item == identifier)
                }) else {
                    break;
                };
                let Fields::Valu(valu) = &inst.fields else {
                    break;
                };
                let [left, right] = valu.src.as_slice() else {
                    break;
                };
                let operand = |operation| match operation {
                    Operand::Vector {
                        reg: register,
                        dwords: 1,
                    } => value(inst.read(Reg::V(register))?),
                    _ => immediate(operation),
                };
                let (Some(x), Some(y)) = (operand(*left), operand(*right)) else {
                    break;
                };
                if !plain(valu) {
                    break;
                }
                let yes = match inst.name() {
                    "v_cmp_eq_u32" | "v_cmp_eq_i32" => x == y,
                    "v_cmp_ne_u32" | "v_cmp_ne_i32" => x != y,
                    _ => break,
                };
                condition = if yes { high } else { low };
            }
            if condition == Bool::TRUE || condition == Bool::FALSE {
                edges.push((
                    predicate,
                    join,
                    if condition == Bool::TRUE {
                        claimed
                    } else {
                        not_taken
                    },
                ));
                break;
            }
        }
    }
    edges
}
