#![allow(dead_code)]
use std::collections::BTreeSet;
use std::mem;
use std::ops::Range;

use super::*;

/// Reserve one live-in dword for each register that must be recovered.
/// Only the measured near-cliff windows are eligible. The cap is a
/// scheduling heuristic, never a prediction of the driver allocation.
pub(super) fn cliff_cap(registers: u8, context: &OptContext) -> Option<usize> {
    let target = match registers {
        81..=88 => 80,
        97..=112 => 96,
        129..=152 => 128,
        169..=192 => 168,
        _ => return None,
    };
    // One block must actually fit in the extra warps. Refuse unknown
    // shared-memory partitions instead of assuming the largest carveout.
    if context.total_lds_dwords != 0 || context.host_wave != 32 {
        return None;
    }
    let warps = match context.threads {
        Some([x, y, z]) => x.checked_mul(y)?.checked_mul(z)?.div_ceil(32),
        None if !context.is_compute && !context.is_mesh => 1,
        _ => return None,
    };
    if warps == 0 || warps > 32 {
        return None;
    }
    let resident = |number: u8| (4 * (512 / u32::from(number).next_multiple_of(8))) / warps;
    if resident(target) <= resident(registers) {
        return None;
    }
    Some(32 - usize::from(registers - target))
}

impl Module {
    pub(in crate::emit::bitcode) fn cliff_width(&self, identifier: u32) -> usize {
        weight(self, self.insts[identifier as usize].ty)
            .div_ceil(HALF_REG)
            .max(1)
    }
}

pub(super) const HALF_REG: usize = 2;
pub(super) const HOT_WINDOW: usize = 24 * HALF_REG;

#[derive(Clone, Copy)]
pub(super) struct Use {
    pub block: usize,
    pub instruction: Option<u32>,
}

pub(super) struct Pressure {
    pub tree: Tree,
    pub defs: Vec<usize>,
    pub uses: Vec<Vec<Use>>,
    pub weights: Vec<usize>,
    pub live_in: Vec<BTreeSet<u32>>,
    pub spans: Vec<Vec<(usize, Range<usize>)>>,
    pub points: Vec<Vec<usize>>,
    pub peaks: Vec<usize>,
    pub peak: usize,
}

impl Pressure {
    pub fn new(module: &Module) -> Option<Self> {
        if module.blocks.is_empty() {
            return None;
        }
        let tree = module.dominator_tree();
        let block_count = module.blocks.len();
        let mut definitions = vec![usize::MAX; module.insts.len()];
        let mut uses = vec![Vec::new(); module.insts.len()];
        for &item in &tree.order {
            for &this_item in module.blocks[item]
                .phis
                .iter()
                .chain(&module.blocks[item].body)
            {
                definitions[this_item as usize] = item;
            }
        }

        let mut edge = vec![BTreeSet::new(); block_count];
        let mut local = vec![BTreeSet::new(); block_count];
        for &item in &tree.order {
            let block = &module.blocks[item];
            let mut note = |v, location: usize, instruction| {
                if let V::Inst(this_instruction) = v {
                    uses[this_instruction as usize].push(Use {
                        block: location,
                        instruction,
                    });
                    if definitions[this_instruction as usize] != location {
                        local[location].insert(this_instruction);
                    }
                }
            };
            for &this_item in &block.body {
                for_each_operand(&module.insts[this_item as usize].op, |v| {
                    note(v, item, Some(this_item))
                });
            }
            if let Some(Term::CondBr(v, _, _)) = block.term {
                note(v, item, None);
            }
            for &this_item in &block.phis {
                if let Op::Phi(incoming) = &module.insts[this_item as usize].op {
                    for &(inner_item, predicate) in incoming {
                        if tree.idom[predicate] != usize::MAX {
                            note(inner_item, predicate, None);
                            if let V::Inst(source) = inner_item {
                                edge[predicate].insert(source);
                            }
                        }
                    }
                }
            }
        }
        let mut live_in = local.clone();
        let mut live_out = edge.clone();
        loop {
            let mut modified = false;
            for &item in tree.order.iter().rev() {
                for &this_item in successors(module.blocks[item].term).iter() {
                    live_out[item].extend(&live_in[this_item]);
                }
                for &this_item in &live_out[item] {
                    if definitions[this_item as usize] != item {
                        modified |= live_in[item].insert(this_item);
                    }
                }
            }
            if !modified {
                break;
            }
        }

        let weights: Vec<_> = module
            .insts
            .iter()
            .map(|this_instruction| weight(module, this_instruction.ty))
            .collect();
        let mut spans = vec![Vec::new(); module.insts.len()];
        let mut peaks = vec![0; block_count];
        let mut points = vec![Vec::new(); block_count];
        let mut ends = vec![0; module.insts.len()];
        let mut touched = Vec::new();
        for &item in &tree.order {
            let block = &module.blocks[item];
            let latest = block.body.len() + 1;
            let mut delta = vec![0isize; latest + 1];
            let mut note = |v, finish: usize| {
                if let V::Inst(this_instruction) = v {
                    let i = this_instruction as usize;
                    if ends[i] == 0 {
                        touched.push(i);
                    }
                    ends[i] = finish.max(ends[i]);
                }
            };
            for &this_item in &live_out[item] {
                note(V::Inst(this_item), latest);
            }
            if let Some(Term::CondBr(v, _, _)) = block.term {
                note(v, latest);
            }
            for (index, &i) in block.body.iter().enumerate() {
                for_each_operand(&module.insts[i as usize].op, |v| note(v, index + 1));
            }
            let mut span = |number: usize, begin: usize| {
                let finish = mem::take(&mut ends[number]);
                if begin < finish {
                    let w = weights[number] as isize;
                    delta[begin] += w;
                    delta[finish] -= w;
                    spans[number].push((item, begin..finish));
                }
            };
            for (index, &i) in block.body.iter().enumerate() {
                span(i as usize, index + 1);
            }
            for this_item in touched.drain(..) {
                span(this_item, 0);
            }
            let mut running_sum = 0;
            points[item] = delta[..latest]
                .iter()
                .map(|this_item| {
                    running_sum += this_item;
                    running_sum as usize
                })
                .collect();
            peaks[item] = *points[item].iter().max().unwrap();
        }
        let peak = *peaks.iter().max().unwrap();
        Some(Self {
            tree,
            defs: definitions,
            uses,
            weights,
            live_in,
            spans,
            points,
            peaks,
            peak,
        })
    }
}

pub(super) fn weight(module: &Module, type_id: Ty) -> usize {
    match &module.types[type_id.0 as usize] {
        TypeDef::Void | TypeDef::Int(1) | TypeDef::Func(..) => 0,
        TypeDef::Half | TypeDef::Int(2..=16) => 1,
        TypeDef::Double | TypeDef::Int(33..) | TypeDef::Ptr(..) => 4,
        TypeDef::Float | TypeDef::Int(..) => HALF_REG,
        TypeDef::Struct(Some(name), _) if name == "dx.types.Handle" => HALF_REG,
        TypeDef::Struct(_, fields) => fields.iter().map(|&field| weight(module, field)).sum(),
        TypeDef::Array(n, element) | TypeDef::Vector(n, element) => {
            *n as usize * weight(module, *element)
        }
    }
}

pub(super) fn dominates(idom: &[usize], number: usize, mut this_number: usize) -> bool {
    while this_number != usize::MAX {
        if number == this_number {
            return true;
        }
        if idom[this_number] == this_number {
            break;
        }
        this_number = idom[this_number];
    }
    false
}

pub(super) fn natural_loops(tree: &Tree) -> Vec<Vec<bool>> {
    let mut loops = Vec::new();
    for &header in &tree.order {
        let mut workload: Vec<_> = tree.preds[header]
            .iter()
            .copied()
            .filter(|&predicate| dominates(&tree.idom, header, predicate))
            .collect();
        if workload.is_empty() {
            continue;
        }
        let mut content = vec![false; tree.preds.len()];
        content[header] = true;
        while let Some(b) = workload.pop() {
            if !mem::replace(&mut content[b], true) {
                workload.extend(&tree.preds[b]);
            }
        }
        loops.push(content);
    }
    loops
}

pub(super) fn post_dominators(module: &Module, tree: &Tree) -> Vec<usize> {
    let exit = module.blocks.len();
    let mut reverse = tree.preds.clone();
    reverse.push(Vec::new());
    for &item in &tree.order {
        if successors(module.blocks[item].term).is_empty() {
            reverse[exit].push(item);
        }
    }
    let mut visited = vec![false; exit + 1];
    let mut order = reverse_postorder(&reverse, exit, &mut visited);
    reverse[exit].extend(
        tree.order
            .iter()
            .copied()
            .filter(|&this_order| !visited[this_order]),
    );
    if order.len() <= tree.order.len() {
        visited.fill(false);
        order = reverse_postorder(&reverse, exit, &mut visited);
    }
    let mut predicates: Vec<Vec<_>> = module
        .blocks
        .iter()
        .map(|block| successors(block.term).iter().copied().collect())
        .collect();
    predicates.push(Vec::new());
    for &item in &reverse[exit] {
        predicates[item].push(exit);
    }
    immediate_dominators(&order, &predicates)
}

pub(super) fn reverse_postorder(
    succ: &[Vec<usize>],
    root: usize,
    visited: &mut [bool],
) -> Vec<usize> {
    let mut stack = vec![(root, 0)];
    let mut order = Vec::new();
    visited[root] = true;
    while let Some((b, following)) = stack.last_mut() {
        if let Some(&s) = succ[*b].get(*following) {
            *following += 1;
            if !mem::replace(&mut visited[s], true) {
                stack.push((s, 0));
            }
        } else {
            order.push(*b);
            stack.pop();
        }
    }
    order.reverse();
    order
}

pub(super) fn immediate_dominators(order: &[usize], predicates: &[Vec<usize>]) -> Vec<usize> {
    let mut number = vec![usize::MAX; predicates.len()];
    for (rank, &b) in order.iter().enumerate() {
        number[b] = rank;
    }
    let mut idom = vec![usize::MAX; predicates.len()];
    idom[order[0]] = order[0];
    loop {
        let mut modified = false;
        for &item in &order[1..] {
            let mut predecessors = predicates[item]
                .iter()
                .copied()
                .filter(|&predicate| idom[predicate] != usize::MAX);
            let mut common = predecessors.next().unwrap();
            for mut predecessor in predecessors {
                while common != predecessor {
                    if number[common] > number[predecessor] {
                        common = idom[common];
                    } else {
                        predecessor = idom[predecessor];
                    }
                }
            }
            modified |= mem::replace(&mut idom[item], common) != common;
        }
        if !modified {
            return idom;
        }
    }
}

pub(super) fn binding_space(module: &Module, mut raw_handle: V) -> Option<u32> {
    while let V::Inst(instruction) = raw_handle {
        let Op::Call(f, arguments) = &module.insts[instruction as usize].op else {
            return None;
        };
        match module.funcs[*f as usize].name.as_str() {
            "dx.op.annotateHandle" => raw_handle = *arguments.get(1)?,
            "dx.op.createHandleFromBinding" => {
                let V::Const(c) = *arguments.get(1)? else {
                    return None;
                };
                let Const::Aggregate(fields) = &module.consts[c as usize].1 else {
                    return None;
                };
                let (_, class) = module.int_k(V::Const(*fields.get(3)?))?;
                if class != 2 {
                    return None;
                }
                return module
                    .int_k(V::Const(*fields.get(2)?))
                    .map(|(_, space)| space as u32);
            }
            _ => return None,
        }
    }
    None
}

pub(super) fn pure_alu(module: &Module, operation: &Op) -> bool {
    match operation {
        Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) => true,
        Op::Call(f, _) => {
            let function = &module.funcs[*f as usize];
            function.attr == Some(Attr::ReadNone)
                && [
                    "unary.",
                    "unaryBits.",
                    "binary.",
                    "tertiary.",
                    "isSpecialFloat.",
                    "dot",
                ]
                .iter()
                .any(|prefix| {
                    function
                        .name
                        .strip_prefix("dx.op.")
                        .is_some_and(|value| value.starts_with(prefix))
                })
        }
        _ => false,
    }
}

#[test]
fn blackwell_only_budgets_cliffs_that_fit_more_groups() {
    let mut context = OptContext {
        host_wave: 32,
        ..OptContext::default()
    };
    for item in [80, 89, 96, 113, 128, 153, 168, 193, 248, 255] {
        assert_eq!(cliff_cap(item, &context), None);
    }
    for item in [81, 88, 97, 112, 129, 152, 169, 192] {
        assert!(cliff_cap(item, &context).is_some());
    }
    context.is_compute = true;
    context.threads = Some([16, 16, 1]);
    assert_eq!(cliff_cap(169, &context), None);
    assert_eq!(cliff_cap(97, &context), None);
    assert_eq!(cliff_cap(129, &context), Some(31));
    context.total_lds_dwords = 1;
    assert_eq!(cliff_cap(129, &context), None);
    context.total_lds_dwords = 0;
    context.host_wave = 64;
    assert_eq!(cliff_cap(129, &context), None);
}
