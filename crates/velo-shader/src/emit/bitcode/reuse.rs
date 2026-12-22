//! Cross-block reuse of uniform heap descriptors and raw SRV loads.

use super::Inst;
use super::for_each_operand;
use super::successors;
use crate::det::HashMap;
use std::collections::VecDeque;
use std::mem;

use super::opt::{Effect, map_operands};
use super::uniformity::{Control, uniform};
use super::{Bin, Const, Module, Op, V};

/// A descriptor index made of group-uniform values. Keep the leaves as SSA
/// values, so different reads or different dynamic definitions never match.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Index {
    Value(V),
    Binary(Bin, Box<[Index; 2]>),
    Minimum(u32, V, Box<[Index; 2]>),
}

impl Index {
    fn parse(module: &Module, v: V, depth: u32) -> Self {
        if depth != 0
            && let V::Inst(instruction) = v
        {
            match &module.insts[instruction as usize].op {
                Op::Bin(
                    operation @ (Bin::Add | Bin::And | Bin::Or | Bin::Shl | Bin::LShr),
                    left,
                    right,
                    _,
                ) if module.int_bits(module.type_of(v)) == Some(32) => {
                    return Self::Binary(
                        *operation,
                        Box::new([*left, *right].map(|item| Self::parse(module, item, depth - 1))),
                    );
                }
                Op::Call(f, arguments) if module.funcs[*f as usize].name == "dx.op.binary.i32" => {
                    if let [code, left, right] = arguments[..]
                        && module.int_k(code) == Some((32, 40))
                    {
                        return Self::Minimum(
                            *f,
                            code,
                            Box::new(
                                [left, right].map(|item| Self::parse(module, item, depth - 1)),
                            ),
                        );
                    }
                }
                _ => {}
            }
        }
        Self::Value(v)
    }

    fn available(&self, dominates: &impl Fn(V) -> bool) -> bool {
        match self {
            Self::Value(value) => dominates(*value),
            Self::Binary(_, arguments) | Self::Minimum(_, _, arguments) => arguments
                .iter()
                .all(|argument| argument.available(dominates)),
        }
    }

    fn emit(&self, module: &mut Module, number: usize) -> V {
        match self {
            Self::Value(value) => *value,
            Self::Binary(operation, arguments) => {
                let [first, c] = arguments
                    .each_ref()
                    .map(|argument| argument.emit(module, number));
                module.bin(number, *operation, first, c)
            }
            Self::Minimum(f, code, arguments) => {
                let [first, c] = arguments
                    .each_ref()
                    .map(|argument| argument.emit(module, number));
                module.call(number, V::Func(*f), vec![*code, first, c])
            }
        }
    }
}

fn substitute(module: &mut Module, replacements: &HashMap<V, V>) {
    if replacements.is_empty() {
        return;
    }
    for block in &mut module.blocks {
        if let Some(super::Term::CondBr(c, t, f)) = block.term
            && let Some(&replacement) = replacements.get(&c)
        {
            block.term = Some(super::Term::CondBr(replacement, t, f));
        }
        for &item in block.body.iter().chain(&block.phis) {
            map_operands(&mut module.insts[item as usize].op, |v| {
                replacements.get(&v).copied().unwrap_or(v)
            });
        }
    }
}

#[derive(PartialEq, Eq, Hash)]
struct Descriptor {
    annotate: u32,
    create: u32,
    code: V,
    annotation_code: V,
    sampler: V,
    nonuniform: V,
    properties: V,
    index: Index,
}

/// Reuse structurally identical handle pairs on disjoint paths. At the new
/// point every path must encounter the same pair, so an untaken path never
/// starts accessing a descriptor it did not name. The index must also be
/// uniform before the split and all its leaves available there.
pub(super) fn descriptors(m: &mut Module) -> bool {
    if m.blocks.is_empty() {
        return false;
    }
    let control = Control::new(m);
    let tree = &control.tree;
    let mut groups = HashMap::<Descriptor, Vec<(usize, u32)>>::default();
    let mut invariant = control.uniform_phis(m);
    #[cfg(test)]
    super::uniform_analysis::oracle::static_uniform(m, "uniform.reuse", 48, &invariant);
    let mut blocked = vec![false; m.blocks.len()];
    for &item in &tree.order {
        for &i in &m.blocks[item].body {
            // Stores don't change bound descriptors. A discard can
            // change whether the indexing instruction ever executes.
            blocked[item] |= matches!(
                &m.insts[i as usize].op,
                Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.discard"
            );
            if blocked[item] {
                continue;
            }
            let Op::Call(annotate, arguments) = &m.insts[i as usize].op else {
                continue;
            };
            if m.funcs[*annotate as usize].name != "dx.op.annotateHandle" {
                continue;
            }
            let [annotation_code, V::Inst(h), properties] = arguments[..] else {
                continue;
            };
            if control.owner[h as usize] != item {
                continue;
            }
            let Op::Call(create, arguments) = &m.insts[h as usize].op else {
                continue;
            };
            let [code, index, sampler, nonuniform] = arguments[..] else {
                continue;
            };
            if m.funcs[*create as usize].name != "dx.op.createHandleFromHeap"
                || m.int_k(nonuniform) != Some((1, 0))
                || !uniform(m, index, &mut invariant, 48)
            {
                continue;
            }
            let lookup_key = Descriptor {
                annotate: *annotate,
                create: *create,
                code,
                annotation_code,
                sampler,
                nonuniform,
                properties,
                index: Index::parse(m, index, 8),
            };
            groups.entry(lookup_key).or_default().push((item, i));
        }
    }

    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by_key(|(_, occurrences)| occurrences[0].1);
    if groups.is_empty() {
        return false;
    }
    let dominates = |first, second| control.dominates(first, second);
    let mut replacements = HashMap::default();
    let mut shared_index = false;
    let mut preheaders = vec![Vec::new(); m.blocks.len()];
    for lp in &control.loops {
        if !matches!(m.blocks[lp.entry].term, Some(super::Term::Br(b)) if b == lp.header) {
            continue;
        }
        let mut this_header = lp.header;
        while lp.body.contains(&this_header) {
            preheaders[this_header].push(lp.entry);
            if blocked[this_header] {
                break;
            }
            // A conditional body may run zero times. Stay in the prefix
            // every iteration enters before any branch or side effect.
            let Some(super::Term::Br(following)) = m.blocks[this_header].term else {
                break;
            };
            if following == this_header
                || following == lp.header
                || !control.dominates(this_header, following)
            {
                break;
            }
            this_header = following;
        }
    }
    for (key, group) in groups {
        let available = |second| {
            key.index.available(&|v| control.available(v, second))
                && [
                    key.code,
                    key.annotation_code,
                    key.sampler,
                    key.nonuniform,
                    key.properties,
                ]
                .into_iter()
                .all(|item| control.available(item, second))
        };
        let emit_pair = |module: &mut Module, second| {
            let index = key.index.emit(module, second);
            let raw_handle = module.call(
                second,
                V::Func(key.create),
                vec![key.code, index, key.sampler, key.nonuniform],
            );
            module.call(
                second,
                V::Func(key.annotate),
                vec![key.annotation_code, raw_handle, key.properties],
            )
        };
        let mut hoisted = HashMap::default();
        for &(block, instruction) in &group {
            if let Some(preheader) = preheaders[block]
                .iter()
                .copied()
                .find(|&this_preheader| available(this_preheader))
            {
                let value = *hoisted
                    .entry(preheader)
                    .or_insert_with(|| emit_pair(m, preheader));
                replacements.insert(V::Inst(instruction), value);
            }
        }
        if group.len() < 2 {
            continue;
        }
        let mut anticipated = vec![false; m.blocks.len()];
        let mut queue = VecDeque::new();
        let mut in_group = vec![false; m.blocks.len()];
        for &(item, _) in &group {
            anticipated[item] = true;
            in_group[item] = true;
            queue.push_back(item);
        }
        // Least fixed point. A loop with an exit or cycle avoiding the
        // descriptor does not become anticipated from that cycle alone.
        while let Some(second) = queue.pop_front() {
            for &item in &tree.preds[second] {
                if !anticipated[item]
                    && !blocked[item]
                    && successors(m.blocks[item].term)
                        .iter()
                        .all(|&this_item| anticipated[this_item])
                {
                    anticipated[item] = true;
                    queue.push_back(item);
                }
            }
        }
        for &item in &tree.order {
            if !anticipated[item] || in_group[item] || !available(item) {
                continue;
            }
            let covered: Vec<_> = group
                .iter()
                .filter(|&&(this_item, inner_item)| {
                    dominates(item, this_item) && !replacements.contains_key(&V::Inst(inner_item))
                })
                .collect();
            if covered.len() < 2 {
                continue;
            }
            let annotated = emit_pair(m, item);
            for &&(_, this_item) in &covered {
                replacements.insert(V::Inst(this_item), annotated);
            }
        }
        // These paths may skip the descriptor itself. Share only the
        // bounded index math of frequently repeated pairs. The actual
        // heap access stays in its original block.
        if matches!(key.index, Index::Value(_)) {
            continue;
        }
        let remaining: Vec<_> = group
            .iter()
            .copied()
            .filter(|&(_, item)| !replacements.contains_key(&V::Inst(item)))
            .collect();
        if remaining.len() < 3 {
            continue;
        }
        let Some(&common) = tree.order.iter().rev().find(|&&this_order| {
            !in_group[this_order]
                && available(this_order)
                && remaining
                    .iter()
                    .all(|&(item, _)| dominates(this_order, item))
        }) else {
            continue;
        };
        let index = key.index.emit(m, common);
        for (_, i) in remaining {
            let Op::Call(_, arguments) = &m.insts[i as usize].op else {
                unreachable!()
            };
            let V::Inst(this_instruction) = arguments[1] else {
                unreachable!()
            };
            let Op::Call(_, arguments) = &mut m.insts[this_instruction as usize].op else {
                unreachable!()
            };
            arguments[1] = index;
        }
        shared_index = true;
    }
    substitute(m, &replacements);
    shared_index || !replacements.is_empty()
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum RawBase {
    Const,
    Value(V),
}

struct RawLoadCand {
    inst: u32,
    pos: usize,
    delta: u64,
    width: u64,
    offset: V,
}

fn add_const_parts(module: &Module, v: V) -> Option<(V, u64)> {
    let V::Inst(instruction) = v else { return None };
    let Op::Bin(Bin::Add, left, right, _) = module.insts[instruction as usize].op else {
        return None;
    };
    if let Some((32, k)) = module.int_k(right) {
        Some((left, k))
    } else if let Some((32, k)) = module.int_k(left) {
        Some((right, k))
    } else {
        None
    }
}

fn is_biased_raw_base(module: &Module, v: V) -> bool {
    let V::Inst(instruction) = v else {
        return false;
    };
    let Op::Bin(Bin::Add, left, right, _) = module.insts[instruction as usize].op else {
        return false;
    };
    let succeeded = |aligned: V, bias: V| {
        module.even_low_bits(aligned, 8) >= 4
            && module
                .u32_max_bound(bias, 8)
                .is_some_and(|maximum_b| maximum_b <= 12)
    };
    succeeded(left, right) || succeeded(right, left)
}

fn decompose_raw_offset(module: &Module, mut displacement: V) -> Option<(RawBase, u64)> {
    for _ in 0..8 {
        if let Some((nested, 0)) = add_const_parts(module, displacement) {
            displacement = nested;
        } else {
            break;
        }
    }
    if let Some((32, k)) = module.int_k(displacement) {
        return Some((RawBase::Const, k));
    }
    if module.even_low_bits(displacement, 8) >= 4 {
        return Some((RawBase::Value(displacement), 0));
    }
    let mut current = displacement;
    let mut delta = 0u64;
    for _ in 0..8 {
        let Some((nested, k)) = add_const_parts(module, current) else {
            break;
        };
        delta = delta.checked_add(k)?;
        if module.even_low_bits(nested, 8) >= 4 {
            return Some((RawBase::Value(nested), delta));
        }
        if is_biased_raw_base(module, nested) && add_const_parts(module, nested).is_none() {
            return Some((RawBase::Value(nested), delta));
        }
        current = nested;
    }
    if is_biased_raw_base(module, displacement) {
        return Some((RawBase::Value(displacement), 0));
    }
    None
}

fn flush_raw_loads(
    module: &mut Module,
    content: &[u32],
    group_order: &mut Vec<(u32, V, RawBase)>,
    groups: &mut HashMap<(u32, V, RawBase), Vec<RawLoadCand>>,
    moved: &mut HashMap<u32, (u32, u32)>,
    inserts: &mut Vec<(usize, u32)>,
) {
    for lookup_key in group_order.drain(..) {
        let Some(mut cands) = groups.remove(&lookup_key) else {
            continue;
        };
        if cands.len() < 2 {
            continue;
        }
        let maximum_end = match lookup_key.2 {
            RawBase::Const => 1u64 << 32,
            RawBase::Value(_) => raw_base_bound(module, lookup_key.2).min(16),
        };
        cands.retain(|cand| cand.delta + cand.width <= maximum_end);
        if cands.len() < 2 {
            continue;
        }
        cands.sort_by_key(|cand| (cand.delta, cand.pos));
        let mut run_start_index = 0usize;
        while run_start_index < cands.len() {
            let run_start = cands[run_start_index].delta;
            let mut run_end = run_start + cands[run_start_index].width;
            let mut run_end_index = run_start_index + 1;
            while run_end_index < cands.len() {
                let following = &cands[run_end_index];
                let next_end = following.delta + following.width;
                let merged_end = run_end.max(next_end);
                if following.delta <= run_end
                    && merged_end - run_start <= 16
                    && merged_end <= maximum_end
                {
                    run_end = merged_end;
                    run_end_index += 1;
                } else {
                    break;
                }
            }
            let run = &cands[run_start_index..run_end_index];
            if run.len() >= 2 {
                let mut target = &run[0];
                for item in &run[1..] {
                    if item.pos < target.pos {
                        target = item;
                    }
                }
                let width_dwords = ((run_end - run_start) / 4) as u8;
                let new_offset = match lookup_key.2 {
                    RawBase::Const => module.i32(run_start as u32),
                    RawBase::Value(base_v) if run_start == 0 => base_v,
                    RawBase::Value(base_v) => {
                        let reusable = match run[0].offset {
                            V::Inst(instruction) => !content[target.pos..].contains(&instruction),
                            _ => true,
                        };
                        if reusable {
                            run[0].offset
                        } else {
                            let i32_result = module.i32(run_start as u32);
                            let type_id = module.type_of(base_v);
                            let new_id = module.insts.len() as u32;
                            module.insts.push(Inst {
                                ty: type_id,
                                op: Op::Bin(Bin::Add, base_v, i32_result, 0),
                            });
                            inserts.push((target.pos, new_id));
                            V::Inst(new_id)
                        }
                    }
                };
                let new_mask = module.i8((1u8 << width_dwords) - 1);
                let Op::Call(_, target_arguments) = &mut module.insts[target.inst as usize].op
                else {
                    unreachable!()
                };
                target_arguments[2] = new_offset;
                target_arguments[4] = new_mask;
                for item in run {
                    let shift = ((item.delta - run_start) / 4) as u32;
                    if item.inst != target.inst || shift != 0 {
                        moved.insert(item.inst, (target.inst, shift));
                    }
                }
            }
            run_start_index = run_end_index;
        }
    }
}

fn raw_base_bound(module: &Module, raw_base: RawBase) -> u64 {
    match raw_base {
        RawBase::Const => 1u64 << 32,
        RawBase::Value(value) => {
            let alignment = module.even_low_bits(value, 8);
            if alignment >= 4 {
                return 1u64 << alignment.min(31);
            }
            if let V::Inst(instruction) = value
                && let Op::Bin(Bin::Add, left, right, _) = module.insts[instruction as usize].op
            {
                let headroom = |aligned: V, bias: V| {
                    let al = module.even_low_bits(aligned, 8);
                    if al >= 4
                        && let Some(maximum_b) = module.u32_max_bound(bias, 8)
                        && maximum_b <= 12
                    {
                        (1u64 << al.min(31)).saturating_sub(u64::from(maximum_b))
                    } else {
                        0
                    }
                };
                return headroom(left, right).max(headroom(right, left));
            }
            0
        }
    }
}

fn raw_load_components(module: &Module) -> Vec<Option<u32>> {
    let mut components = vec![Some(0u32); module.insts.len()];
    for block in &module.blocks {
        for &item in block.phis.iter().chain(&block.body) {
            match &module.insts[item as usize].op {
                Op::Extract(V::Inst(load), component) if *component < 4 => {
                    if let Some(bit_mask) = &mut components[*load as usize] {
                        *bit_mask |= 1 << component;
                    }
                }
                operation => for_each_operand(operation, |v| {
                    if let V::Inst(instruction) = v {
                        components[instruction as usize] = None;
                    }
                }),
            }
        }
    }
    components
}

fn splice_inserts(content: Vec<u32>, mut inserts: Vec<(usize, u32)>) -> Vec<u32> {
    if inserts.is_empty() {
        return content;
    }
    inserts.sort_by_key(|&(position, identifier)| (position, identifier));
    let mut new_body = Vec::with_capacity(content.len() + inserts.len());
    let mut next_instruction = 0;
    for (position, &instruction_id) in content.iter().enumerate() {
        while next_instruction < inserts.len() && inserts[next_instruction].0 == position {
            new_body.push(inserts[next_instruction].1);
            next_instruction += 1;
        }
        new_body.push(instruction_id);
    }
    new_body
}

/// Narrow `dx.op.rawBufferLoad.f32` masks to cover only extracted lanes:
/// trailing dead lanes shrink unconditionally for all SRV/UAV raw and structured
/// views; leading dead lanes advance the byte/element offset and remap extracts
/// only when non-wrapping is proven.
fn narrow_raw_loads(m: &mut Module) {
    let components = raw_load_components(m);
    let mut shift_extract = HashMap::<u32, u32>::default();
    for index in 0..m.blocks.len() {
        let mut inserts = Vec::new();
        let content = mem::take(&mut m.blocks[index].body);
        for (position, &i) in content.iter().enumerate() {
            let Op::Call(f, arguments) = &m.insts[i as usize].op else {
                continue;
            };
            if !matches!(
                m.funcs[*f as usize].name.as_str(),
                "dx.op.rawBufferLoad.f32" | "dx.op.rawBufferLoad.i32"
            ) {
                continue;
            }
            let [_, _, displacement, element, bit_mask, alignment] = arguments[..] else {
                continue;
            };
            let Some((8, old_mask)) = m.int_k(bit_mask) else {
                continue;
            };
            if !matches!(old_mask, 1 | 3 | 7 | 15) {
                continue;
            }
            let Some(consumed) = components[i as usize] else {
                continue;
            };
            if consumed == 0 || (u64::from(consumed) & !old_mask) != 0 {
                continue;
            }
            let low = consumed.trailing_zeros();
            let high = 31 - consumed.leading_zeros();
            if low > 0 {
                let shift_bytes = low * 4;
                let new_count = high - low + 1;
                let new_mask = (1u8 << new_count) - 1;
                let is_raw = matches!(
                    element,
                    V::Const(c) if matches!(m.consts[c as usize].1, Const::Undef)
                );
                if is_raw {
                    if m.int_k(alignment) == Some((32, 4))
                        && let Some((base, delta)) = decompose_raw_offset(m, displacement)
                    {
                        let new_width = u64::from(new_count) * 4;
                        let bound = raw_base_bound(m, base);
                        if delta.saturating_add(u64::from(shift_bytes) + new_width) <= bound {
                            let new_offset = match base {
                                RawBase::Const => m.i32((delta + u64::from(shift_bytes)) as u32),
                                RawBase::Value(_) => {
                                    let type_id = m.type_of(displacement);
                                    let operation = if let Some((nested, k)) =
                                        add_const_parts(m, displacement)
                                        && let Ok(k32) = u32::try_from(k)
                                        && let Some(running_sum) = k32.checked_add(shift_bytes)
                                    {
                                        let k_value = m.i32(running_sum);
                                        Op::Bin(Bin::Add, nested, k_value, 0)
                                    } else {
                                        let k_value = m.i32(shift_bytes);
                                        Op::Bin(Bin::Add, displacement, k_value, 0)
                                    };
                                    let new_id = m.insts.len() as u32;
                                    m.insts.push(Inst {
                                        ty: type_id,
                                        op: operation,
                                    });
                                    inserts.push((position, new_id));
                                    V::Inst(new_id)
                                }
                            };
                            let new_mask_v = m.i8(new_mask);
                            let Op::Call(_, arguments) = &mut m.insts[i as usize].op else {
                                unreachable!()
                            };
                            arguments[2] = new_offset;
                            arguments[4] = new_mask_v;
                            shift_extract.insert(i, low);
                            continue;
                        }
                    }
                } else if let Some((32, e)) = m.int_k(element)
                    && let Ok(e32) = u32::try_from(e)
                    && let Some(new_e) = e32.checked_add(shift_bytes)
                {
                    let new_align = m.int_k(alignment).and_then(|(bit_pattern, al)| {
                        (bit_pattern == 32 && al > 4 && !u64::from(shift_bytes).is_multiple_of(al))
                            .then_some(4u32)
                    });
                    let new_element_v = m.i32(new_e);
                    let new_mask_v = m.i8(new_mask);
                    let new_align_v = new_align.map(|this_new_align| m.i32(this_new_align));
                    let Op::Call(_, arguments) = &mut m.insts[i as usize].op else {
                        unreachable!()
                    };
                    arguments[3] = new_element_v;
                    arguments[4] = new_mask_v;
                    if let Some(this_new_align_v) = new_align_v {
                        arguments[5] = this_new_align_v;
                    }
                    shift_extract.insert(i, low);
                    continue;
                }
            }
            let trailing_mask = (1u8 << (high + 1)) - 1;
            if u64::from(trailing_mask) < old_mask {
                let new_mask_v = m.i8(trailing_mask);
                let Op::Call(_, arguments) = &mut m.insts[i as usize].op else {
                    unreachable!()
                };
                arguments[4] = new_mask_v;
            }
        }
        m.blocks[index].body = splice_inserts(content, inserts);
    }
    if !shift_extract.is_empty() {
        for block in &m.blocks {
            for &item in &block.body {
                if let Op::Extract(V::Inst(load), component) = &mut m.insts[item as usize].op
                    && let Some(&shift) = shift_extract.get(load)
                {
                    *component -= shift;
                }
            }
        }
    }
}

/// Join adjacent constant-offset or aligned-base raw SRV reads of the same
/// view within one block and between writes/barriers, sorting contiguous runs
/// into `mask = 3/7/15` loads. A raw view bounds each dword individually.
/// Residency/status and structured reads have different rules.
pub(super) fn raw_loads(m: &mut Module) {
    narrow_raw_loads(m);
    let effects = m.effects();
    let components = raw_load_components(m);
    let mut moved = HashMap::default();
    for index in 0..m.blocks.len() {
        let mut group_order = Vec::new();
        let mut groups = HashMap::<(u32, V, RawBase), Vec<RawLoadCand>>::default();
        let mut inserts = Vec::new();
        let content = mem::take(&mut m.blocks[index].body);
        for (position, &i) in content.iter().enumerate() {
            if m.class(&effects, i) == Effect::Writes {
                flush_raw_loads(
                    m,
                    &content,
                    &mut group_order,
                    &mut groups,
                    &mut moved,
                    &mut inserts,
                );
                continue;
            }
            let Op::Call(f, arguments) = &m.insts[i as usize].op else {
                continue;
            };
            if !matches!(
                m.funcs[*f as usize].name.as_str(),
                "dx.op.rawBufferLoad.f32" | "dx.op.rawBufferLoad.i32"
            ) {
                continue;
            }
            let [
                _,
                raw_handle,
                displacement,
                V::Const(element),
                mask,
                alignment,
            ] = arguments[..]
            else {
                continue;
            };
            let (Some((8, mask)), Some((32, 4))) = (m.int_k(mask), m.int_k(alignment)) else {
                continue;
            };
            if !is_srv(m, raw_handle)
                || !matches!(m.consts[element as usize].1, Const::Undef)
                || !matches!(mask, 1 | 3 | 7 | 15)
                || !components[i as usize]
                    .is_some_and(|consumed| consumed != 0 && u64::from(consumed) & !mask == 0)
            {
                continue;
            }
            let Some((base, delta)) = decompose_raw_offset(m, displacement) else {
                continue;
            };
            if !delta.is_multiple_of(4) {
                continue;
            }
            let width = u64::from(mask.count_ones()) * 4;
            let lookup_key = (*f, raw_handle, base);
            let list = groups.entry(lookup_key).or_insert_with(|| {
                group_order.push(lookup_key);
                Vec::new()
            });
            list.push(RawLoadCand {
                inst: i,
                pos: position,
                delta,
                width,
                offset: displacement,
            });
        }
        flush_raw_loads(
            m,
            &content,
            &mut group_order,
            &mut groups,
            &mut moved,
            &mut inserts,
        );
        m.blocks[index].body = splice_inserts(content, inserts);
    }
    for block in &m.blocks {
        for &item in &block.body {
            if let Op::Extract(V::Inst(load), component) = &mut m.insts[item as usize].op
                && let Some(&(base, shift)) = moved.get(load)
            {
                *load = base;
                *component += shift;
            }
        }
    }
}

fn is_srv(m: &Module, raw_handle: V) -> bool {
    let V::Inst(instruction) = raw_handle else {
        return false;
    };
    let Op::Call(f, arguments) = &m.insts[instruction as usize].op else {
        return false;
    };
    if m.funcs[*f as usize].name != "dx.op.annotateHandle" {
        return false;
    }
    let [_, _, V::Const(props)] = arguments[..] else {
        return false;
    };
    let Const::Aggregate(pieces) = &m.consts[props as usize].1 else {
        return false;
    };
    pieces
        .first()
        .is_some_and(|&kind| matches!(m.int_k(V::Const(kind)), Some((32, 10..=12))))
}

#[cfg(test)]
mod tests {
    use super::super::Ty;
    use super::*;
    use crate::emit::bitcode::{Attr, Term};

    fn function(module: &mut Module, name: &str, arguments: Vec<Ty>, opaque: bool) -> V {
        let int_result = module.int(32);
        let signature = module.func_ty(int_result, arguments);
        module.ptr(signature);
        module.function(
            name,
            signature,
            if opaque { None } else { Some(Attr::ReadNone) },
            false,
        )
    }

    #[test]
    fn descriptor_pair_moves_only_to_a_point_that_must_use_it() {
        for skip in [false, true] {
            let mut module = Module::default();
            let i32t = module.int(32);
            let i1t = module.int(1);
            let group = function(&mut module, "dx.op.groupId.i32", vec![i32t; 2], false);
            let create = function(
                &mut module,
                "dx.op.createHandleFromHeap",
                vec![i32t, i32t, i1t, i1t],
                false,
            );
            let annotate = function(&mut module, "dx.op.annotateHandle", vec![i32t; 3], false);
            let sink = function(&mut module, "sink", vec![i32t], true);
            let record = module.new_block();
            let left = module.new_block();
            let right = module.new_block();
            let right_use = module.new_block();
            let finish = module.new_block();
            let i32_result = module.i32(0);
            let displacement = module.i32(32);
            let yes = module.bool(false);
            let condition = module.undef(i1t);
            let base = module.call(record, group, vec![i32_result, i32_result]);
            module.terminate(record, Term::CondBr(condition, left, right));
            for item in [left, right_use] {
                let index = module.bin(item, Bin::Add, base, displacement);
                let call_result = module.call(item, create, vec![i32_result, index, yes, yes]);
                let call_result =
                    module.call(item, annotate, vec![i32_result, call_result, i32_result]);
                module.call(item, sink, vec![call_result]);
                module.terminate(item, Term::Br(finish));
            }
            let following = if skip {
                Term::CondBr(condition, right_use, finish)
            } else {
                Term::Br(right_use)
            };
            module.terminate(right, following);
            module.terminate(finish, Term::Ret);
            assert_eq!(descriptors(&mut module), !skip);
            assert_eq!(module.blocks[record].body.len(), if skip { 1 } else { 4 });
        }
    }

    #[test]
    fn loop_handle_moves_to_entry_only_if_the_first_iteration_uses_it() {
        for may_skip in [false, true] {
            let mut module = Module::default();
            let i32t = module.int(32);
            let i1t = module.int(1);
            let create = function(
                &mut module,
                "dx.op.createHandleFromHeap",
                vec![i32t, i32t, i1t, i1t],
                false,
            );
            let annotate = function(&mut module, "dx.op.annotateHandle", vec![i32t; 3], false);
            let sink = function(&mut module, "sink", vec![i32t], true);
            let record = module.new_block();
            let head = module.new_block();
            let content = module.new_block();
            let exit = module.new_block();
            let code = module.i32(0);
            let slot = module.i32(15);
            let flag = module.bool(false);
            let condition = module.undef(i1t);
            module.terminate(record, Term::Br(head));
            module.terminate(
                head,
                if may_skip {
                    Term::CondBr(condition, content, exit)
                } else {
                    Term::Br(content)
                },
            );
            let raw_handle = module.call(content, create, vec![code, slot, flag, flag]);
            let annotated = module.call(content, annotate, vec![code, raw_handle, code]);
            module.call(content, sink, vec![annotated]);
            module.terminate(content, Term::CondBr(condition, head, exit));
            module.terminate(exit, Term::Ret);
            assert_eq!(descriptors(&mut module), !may_skip);
            assert_eq!(
                module.blocks[record].body.len(),
                if may_skip { 0 } else { 2 }
            );
        }
    }

    #[test]
    fn raw_components_coalesce_up_to_but_not_across_a_write() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let result = m.named_struct("test.load", vec![f32t; 4]);
        let signature = m.func_ty(result, vec![i32t, i32t, i32t, i32t, i8t, i32t]);
        m.ptr(signature);
        let raw_value = m.function(
            "dx.op.rawBufferLoad.f32",
            signature,
            Some(Attr::ReadOnly),
            false,
        );
        let fence = function(&mut m, "fence", vec![], true);
        let sink = function(&mut m, "sink", vec![f32t; 3], true);
        let block = m.new_block();
        let i32_result = m.i32(0);
        let u = m.undef(i32t);
        let bit_mask = m.i8(1);
        let alignment = m.i32(4);
        let second = m.i32(4);
        let third = m.i32(8);
        let property_type = m.named_struct("test.properties", vec![i32t; 2]);
        let category = m.i32(11);
        let props = m.aggregate(property_type, &[category, i32_result]);
        let annotate = function(
            &mut m,
            "dx.op.annotateHandle",
            vec![i32t, i32t, property_type],
            false,
        );
        let opcode = m.i32(216);
        let raw_handle = m.call(block, annotate, vec![opcode, i32_result, props]);
        let a = m.call(
            block,
            raw_value,
            vec![i32_result, raw_handle, i32_result, u, bit_mask, alignment],
        );
        let x = m.extract(block, a, 0);
        let call_result = m.call(
            block,
            raw_value,
            vec![i32_result, raw_handle, second, u, bit_mask, alignment],
        );
        let y = m.extract(block, call_result, 0);
        m.call(block, fence, vec![]);
        let d = m.call(
            block,
            raw_value,
            vec![i32_result, raw_handle, third, u, bit_mask, alignment],
        );
        let z = m.extract(block, d, 0);
        m.call(block, sink, vec![x, y, z]);
        m.terminate(block, Term::Ret);
        raw_loads(&mut m);
        let V::Inst(y) = y else { panic!() };
        let V::Inst(z) = z else { panic!() };
        assert!(matches!(m.insts[y as usize].op, Op::Extract(base, 1) if base == a));
        assert!(matches!(m.insts[z as usize].op, Op::Extract(base, 0) if base == d));
    }

    #[test]
    fn raw_loads_sort_and_coalesce_aligned_and_biased_dynamic_offsets() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let result = m.named_struct("test.load", vec![f32t; 4]);
        let signature = m.func_ty(result, vec![i32t, i32t, i32t, i32t, i8t, i32t]);
        m.ptr(signature);
        let raw_value = m.function(
            "dx.op.rawBufferLoad.f32",
            signature,
            Some(Attr::ReadOnly),
            false,
        );
        let input = function(&mut m, "input", vec![], false);
        let fence = function(&mut m, "fence", vec![], true);
        let sink = function(&mut m, "sink", vec![f32t; 4], true);
        let block = m.new_block();
        let (k0, k4, k8, k12, k28, k216) = (
            m.i32(0),
            m.i32(4),
            m.i32(8),
            m.i32(12),
            m.i32(28),
            m.i32(216),
        );
        let u = m.undef(i32t);
        let mask1 = m.i8(1);
        let alignment = m.i32(4);
        let property_type = m.named_struct("test.properties", vec![i32t; 2]);
        let category = m.i32(11);
        let props = m.aggregate(property_type, &[category, k0]);
        let annotate = function(
            &mut m,
            "dx.op.annotateHandle",
            vec![i32t, i32t, property_type],
            false,
        );
        let raw_handle = m.call(block, annotate, vec![k216, k0, props]);

        // 1. Out-of-order 16-byte aligned base loads (delta 8, 0, 12, 4 via Add(4, aligned) defined late).
        let index = m.call(block, input, vec![]);
        let aligned = m.bin(block, Bin::Shl, index, k4);
        let off8 = m.bin(block, Bin::Add, aligned, k8);
        let l8 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, off8, u, mask1, alignment],
        );
        let e8 = m.extract(block, l8, 0);
        let l0 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, aligned, u, mask1, alignment],
        );
        let e0 = m.extract(block, l0, 0);
        let off12 = m.bin(block, Bin::Add, aligned, k12);
        let l12 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, off12, u, mask1, alignment],
        );
        let e12 = m.extract(block, l12, 0);
        let off4 = m.bin(block, Bin::Add, k4, aligned);
        let l4 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, off4, u, mask1, alignment],
        );
        let e4 = m.extract(block, l4, 0);
        m.call(block, sink, vec![e0, e4, e8, e12]);

        // 2. Biased base = Add(aligned32, bias) with dynamic bias <= 12 (headroom = 32 - 12 = 20 >= 16):
        //    delta 4 + delta 0 + delta 8 coalesce, while 16-byte aligned + bias <= 12 (headroom = 4)
        //    must NOT coalesce (+4/+8 may wrap 32-bit).
        let k5 = m.i32(5);
        let aligned32 = m.bin(block, Bin::Shl, index, k5);
        let raw_bias = m.call(block, input, vec![]);
        let bias = m.bin(block, Bin::And, raw_bias, k12);
        let biased = m.bin(block, Bin::Add, aligned32, bias);
        let b_off8 = m.bin(block, Bin::Add, biased, k8);
        let bl8 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, b_off8, u, mask1, alignment],
        );
        let be8 = m.extract(block, bl8, 0);
        let bl0 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, biased, u, mask1, alignment],
        );
        let be0 = m.extract(block, bl0, 0);
        let b_off4 = m.bin(block, Bin::Add, k4, biased);
        let bl4 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, b_off4, u, mask1, alignment],
        );
        let be4 = m.extract(block, bl4, 0);
        m.call(block, sink, vec![be0, be4, be8, be0]);

        let wrap_biased = m.bin(block, Bin::Add, aligned, bias);
        let wb_off4 = m.bin(block, Bin::Add, wrap_biased, k4);
        let wbl0 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, wrap_biased, u, mask1, alignment],
        );
        let wbe0 = m.extract(block, wbl0, 0);
        let wbl4 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, wb_off4, u, mask1, alignment],
        );
        let wbe4 = m.extract(block, wbl4, 0);
        m.call(block, sink, vec![wbe0, wbe4, wbe0, wbe4]);

        // 3. Unaligned base or bias > 12 must NOT coalesce.
        let unaligned_off = m.bin(block, Bin::Add, index, k4);
        let ul0 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, index, u, mask1, alignment],
        );
        let ue0 = m.extract(block, ul0, 0);
        let ul4 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, unaligned_off, u, mask1, alignment],
        );
        let ue4 = m.extract(block, ul4, 0);
        let wide_bias = m.bin(block, Bin::And, raw_bias, k28);
        let over_biased = m.bin(block, Bin::Add, aligned, wide_bias);
        let ob4 = m.bin(block, Bin::Add, over_biased, k4);
        let ol0 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, over_biased, u, mask1, alignment],
        );
        let oe0 = m.extract(block, ol0, 0);
        let ol4 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, ob4, u, mask1, alignment],
        );
        let oe4 = m.extract(block, ol4, 0);
        m.call(block, sink, vec![ue0, ue4, oe0, oe4]);

        // 4. Across a fence/write, late-defined delta 4 after delta 8 materializes Add(aligned, 4) before target.
        m.call(block, fence, vec![]);
        let f_off8 = m.bin(block, Bin::Add, aligned, k8);
        let fl8 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, f_off8, u, mask1, alignment],
        );
        let fe8 = m.extract(block, fl8, 0);
        let f_off4 = m.bin(block, Bin::Add, aligned, k4);
        let fl4 = m.call(
            block,
            raw_value,
            vec![k0, raw_handle, f_off4, u, mask1, alignment],
        );
        let fe4 = m.extract(block, fl4, 0);
        m.call(block, sink, vec![fe4, fe8, fe4, fe8]);
        m.terminate(block, Term::Ret);

        raw_loads(&mut m);

        let V::Inst(l8_i) = l8 else { panic!() };
        let V::Inst(bl8_i) = bl8 else { panic!() };
        let V::Inst(wbl4_i) = wbl4 else { panic!() };
        let V::Inst(ul4_i) = ul4 else { panic!() };
        let V::Inst(ol4_i) = ol4 else { panic!() };
        let V::Inst(fl8_i) = fl8 else { panic!() };
        assert!(matches!(
            &m.insts[l8_i as usize].op,
            Op::Call(_, args) if args[2] == aligned && m.int_k(args[4]) == Some((8, 15))
        ));
        assert!(matches!(
            &m.insts[bl8_i as usize].op,
            Op::Call(_, args) if args[2] == biased && m.int_k(args[4]) == Some((8, 7))
        ));
        assert!(matches!(
            &m.insts[fl8_i as usize].op,
            Op::Call(_, args) if m.int_k(args[4]) == Some((8, 3)) && args[2] != f_off4
        ));
        for (ext, expect_base, expect_comp) in [
            (e0, l8_i, 0),
            (e4, l8_i, 1),
            (e8, l8_i, 2),
            (e12, l8_i, 3),
            (be0, bl8_i, 0),
            (be4, bl8_i, 1),
            (be8, bl8_i, 2),
            (wbe4, wbl4_i, 0),
            (ue4, ul4_i, 0),
            (oe4, ol4_i, 0),
            (fe4, fl8_i, 0),
            (fe8, fl8_i, 1),
        ] {
            let V::Inst(ei) = ext else { panic!() };
            assert!(
                matches!(m.insts[ei as usize].op, Op::Extract(V::Inst(base), comp) if base == expect_base && comp == expect_comp),
                "unexpected extract for {ext:?}: {:?}",
                m.insts[ei as usize].op
            );
        }
        m.write();
    }

    #[test]
    fn raw_and_structured_loads_narrow_dead_lanes_and_refuse_wraps() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let result = m.named_struct("test.load", vec![f32t, f32t, f32t, f32t, i32t]);
        let signature = m.func_ty(result, vec![i32t, i32t, i32t, i32t, i8t, i32t]);
        m.ptr(signature);
        let raw_value = m.function(
            "dx.op.rawBufferLoad.f32",
            signature,
            Some(Attr::ReadOnly),
            false,
        );
        let input = function(&mut m, "input", vec![], false);
        let sink_f = function(&mut m, "sink_f", vec![f32t, f32t], true);
        let sink_i = function(&mut m, "sink_i", vec![f32t, i32t], true);
        let prop_ty = m.named_struct("test.properties", vec![i32t; 2]);
        let ann_ty = m.func_ty(i32t, vec![i32t, i32t, prop_ty]);
        m.ptr(ann_ty);
        let annotate = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);

        let block = m.new_block();
        let (k0, k4, k8, k12, k16, k24, k216) = (
            m.i32(0),
            m.i32(4),
            m.i32(8),
            m.i32(12),
            m.i32(16),
            m.i32(24),
            m.i32(216),
        );
        let k_wrap = m.i32(u32::MAX - 7); // 0xFFFF_FFF8
        let (mask15, alignment, u) = (m.i8(15), m.i32(4), m.undef(i32t));

        let k_srv = m.i32(11);
        let k_uav = m.i32(11 | 0x1000);
        let k_struct = m.i32(12 | 0x1000);
        let p_srv = m.aggregate(prop_ty, &[k_srv, k0]);
        let p_uav = m.aggregate(prop_ty, &[k_uav, k0]);
        let p_struct = m.aggregate(prop_ty, &[k_struct, k16]);
        let h_srv = m.call(block, annotate, vec![k216, k0, p_srv]);
        let h_uav = m.call(block, annotate, vec![k216, k0, p_uav]);
        let h_struct = m.call(block, annotate, vec![k216, k0, p_struct]);

        let index = m.call(block, input, vec![]);
        let aligned = m.bin(block, Bin::Shl, index, k4);
        let raw_bias = m.call(block, input, vec![]);
        let bias12 = m.bin(block, Bin::And, raw_bias, k12);
        let biased = m.bin(block, Bin::Add, aligned, bias12);

        // 1. Trailing dead lanes (15 -> 3) unconditionally on raw UAV with unaligned offset.
        let l_trail = m.call(
            block,
            raw_value,
            vec![k0, h_uav, index, u, mask15, alignment],
        );
        let t0 = m.extract(block, l_trail, 0);
        let t1 = m.extract(block, l_trail, 1);
        m.call(block, sink_f, vec![t0, t1]);

        // 2. Leading dead lanes (used = 0b1100 -> mask 3) on constant non-wrapping raw SRV.
        let l_const = m.call(block, raw_value, vec![k0, h_srv, k16, u, mask15, alignment]);
        let c2 = m.extract(block, l_const, 2);
        let c3 = m.extract(block, l_const, 3);
        m.call(block, sink_f, vec![c2, c3]);

        // 3. Leading dead lanes (used = 0b1100 -> mask 3) on 16-byte aligned dynamic raw UAV.
        let l_dyn = m.call(
            block,
            raw_value,
            vec![k0, h_uav, aligned, u, mask15, alignment],
        );
        let d2 = m.extract(block, l_dyn, 2);
        let d3 = m.extract(block, l_dyn, 3);
        m.call(block, sink_f, vec![d2, d3]);

        // 4. Leading dead lanes (used = 0b1100 -> mask 3) on structured view (elemOffset 16 -> 24).
        let l_st = m.call(
            block,
            raw_value,
            vec![k0, h_struct, index, k16, mask15, alignment],
        );
        let s2 = m.extract(block, l_st, 2);
        let s3 = m.extract(block, l_st, 3);
        m.call(block, sink_f, vec![s2, s3]);

        // 5. Safety refusal on wrapping constant raw offset (0xFFFF_FFF8 + 8 wraps u32).
        let l_wrap = m.call(
            block,
            raw_value,
            vec![k0, h_srv, k_wrap, u, mask15, alignment],
        );
        let w2 = m.extract(block, l_wrap, 2);
        let w3 = m.extract(block, l_wrap, 3);
        m.call(block, sink_f, vec![w2, w3]);

        // 6. Wrapping leading refused, but trailing dead lane still narrows (15 -> 7).
        let l_wrap_trail = m.call(
            block,
            raw_value,
            vec![k0, h_srv, k_wrap, u, mask15, alignment],
        );
        let wt2 = m.extract(block, l_wrap_trail, 2);
        m.call(block, sink_f, vec![wt2, wt2]);

        // 7. Unaligned dynamic offset refuses leading advance (stays mask 15).
        let l_unaligned = m.call(
            block,
            raw_value,
            vec![k0, h_srv, index, u, mask15, alignment],
        );
        let u2 = m.extract(block, l_unaligned, 2);
        let u3 = m.extract(block, l_unaligned, 3);
        m.call(block, sink_f, vec![u2, u3]);

        // 8. Biased base (aligned + bias <= 12) refuses leading advance (+4 may wrap) -> trailing (15 -> 3).
        let l_biased = m.call(
            block,
            raw_value,
            vec![k0, h_srv, biased, u, mask15, alignment],
        );
        let b1 = m.extract(block, l_biased, 1);
        m.call(block, sink_f, vec![b1, b1]);

        // 9. Status lane 4 present -> untouched (mask stays 15).
        let l_status = m.call(block, raw_value, vec![k0, h_srv, k8, u, mask15, alignment]);
        let st0 = m.extract(block, l_status, 0);
        let st4 = m.extract(block, l_status, 4);
        m.call(block, sink_i, vec![st0, st4]);

        m.terminate(block, Term::Ret);
        raw_loads(&mut m);

        fn args_of(module: &Module, v: V) -> &[V] {
            let V::Inst(instruction) = v else { panic!() };
            let Op::Call(_, arguments) = &module.insts[instruction as usize].op else {
                panic!()
            };
            arguments.as_slice()
        }
        fn ext_comp(module: &Module, v: V) -> (V, u32) {
            let V::Inst(instruction) = v else { panic!() };
            let Op::Extract(base, comp) = module.insts[instruction as usize].op else {
                panic!()
            };
            (base, comp)
        }

        assert_eq!(m.int_k(args_of(&m, l_trail)[4]), Some((8, 3)));
        assert_eq!(args_of(&m, l_const)[2], k24);
        assert_eq!(m.int_k(args_of(&m, l_const)[4]), Some((8, 3)));
        assert_eq!(ext_comp(&m, c2), (l_const, 0));
        assert_eq!(ext_comp(&m, c3), (l_const, 1));

        let V::Inst(dyn_off_id) = args_of(&m, l_dyn)[2] else {
            panic!()
        };
        assert!(
            matches!(m.insts[dyn_off_id as usize].op, Op::Bin(Bin::Add, base, k, _) if base == aligned && k == k8)
        );
        assert_eq!(m.int_k(args_of(&m, l_dyn)[4]), Some((8, 3)));
        assert_eq!(ext_comp(&m, d2), (l_dyn, 0));
        assert_eq!(ext_comp(&m, d3), (l_dyn, 1));

        assert_eq!(args_of(&m, l_st)[3], k24);
        assert_eq!(m.int_k(args_of(&m, l_st)[4]), Some((8, 3)));
        assert_eq!(ext_comp(&m, s2), (l_st, 0));
        assert_eq!(ext_comp(&m, s3), (l_st, 1));

        assert_eq!(args_of(&m, l_wrap)[2], k_wrap);
        assert_eq!(m.int_k(args_of(&m, l_wrap)[4]), Some((8, 15)));
        assert_eq!(ext_comp(&m, w2), (l_wrap, 2));
        assert_eq!(ext_comp(&m, w3), (l_wrap, 3));

        assert_eq!(args_of(&m, l_wrap_trail)[2], k_wrap);
        assert_eq!(m.int_k(args_of(&m, l_wrap_trail)[4]), Some((8, 7)));
        assert_eq!(ext_comp(&m, wt2), (l_wrap_trail, 2));

        assert_eq!(args_of(&m, l_unaligned)[2], index);
        assert_eq!(m.int_k(args_of(&m, l_unaligned)[4]), Some((8, 15)));
        assert_eq!(ext_comp(&m, u2), (l_unaligned, 2));

        assert_eq!(args_of(&m, l_biased)[2], biased);
        assert_eq!(m.int_k(args_of(&m, l_biased)[4]), Some((8, 3)));
        assert_eq!(ext_comp(&m, b1), (l_biased, 1));

        assert_eq!(m.int_k(args_of(&m, l_status)[4]), Some((8, 15)));
        m.write();
    }
}
