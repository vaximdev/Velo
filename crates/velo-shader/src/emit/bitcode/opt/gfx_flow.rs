#![allow(dead_code)]
use super::pressure;
use std::cell::RefCell;
use std::mem;

use super::pressure::{Use, natural_loops, post_dominators, pure_alu, weight};
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Fetch {
    Texture,
    Buffer,
    Constant,
}

pub(super) struct Flow {
    pub tree: Tree,
    pub defs: Vec<usize>,
    pub keys: Vec<Option<u64>>,
    span: Vec<(u32, u32)>,
    onward: RefCell<Vec<Option<Vec<bool>>>>,
    pub pd: Vec<usize>,
    pub loops: Vec<Vec<bool>>,
    pub loops_of: Vec<Vec<usize>>,
    pub writes: Vec<bool>,
    pub every: bool,
    fixed: FixedFuncs,
}

impl Flow {
    pub fn new(m: &Module) -> Option<Self> {
        if m.blocks.is_empty() {
            return None;
        }
        let tree = m.dominator_tree();
        let mut definitions = vec![usize::MAX; m.insts.len()];
        for &item in &tree.order {
            for &this_item in m.blocks[item].phis.iter().chain(&m.blocks[item].body) {
                definitions[this_item as usize] = item;
            }
        }
        let loops = natural_loops(&tree);
        let loops_of = (0..m.blocks.len())
            .map(|index| {
                (0..loops.len())
                    .filter(|&this_index| loops[this_index][index])
                    .collect()
            })
            .collect();
        let effects = m.effects();
        let writes: Vec<_> = m
            .blocks
            .iter()
            .map(|block| {
                block.body.iter().any(|&i| {
                    m.class(&effects, i) == Effect::Writes
                        && matches!(
                            m.write_domain(i),
                            WriteDomain::Res | WriteDomain::LdsAndRes | WriteDomain::All
                        )
                })
            })
            .collect();
        Some(Self {
            pd: post_dominators(m, &tree),
            every: !tree.order.iter().any(|&this_order| writes[this_order]),
            fixed: m.fixed_funcs(),
            span: dominator_spans(&tree),
            onward: RefCell::new(vec![None; m.blocks.len()]),
            keys: Vec::new(),
            defs: definitions,
            tree,
            loops,
            loops_of,
            writes,
        })
    }

    pub fn dom(&self, number: usize, this_number: usize) -> bool {
        if number == this_number {
            return number != usize::MAX;
        }
        if number == usize::MAX || this_number == usize::MAX {
            return false;
        }
        let ((origin, destination), (location, _)) = (self.span[number], self.span[this_number]);
        origin < location && location < destination
    }

    pub fn pdom(&self, number: usize, this_number: usize) -> bool {
        pressure::dominates(&self.pd, number, this_number)
    }

    pub fn lca(&self, number: usize, mut this_number: usize) -> usize {
        while !self.dom(this_number, number) {
            this_number = self.tree.idom[this_number];
        }
        this_number
    }

    pub fn unchanging(&self, module: &Module, number: u32) -> bool {
        self.every || module.fixed_read(number, false)
    }

    pub fn clean_corridor(&self, origin: usize, destination: usize) -> bool {
        let mut visited = vec![false; self.writes.len()];
        let mut workload = vec![destination];
        let mut clean = !self.writes[origin];
        while let Some(b) = workload.pop() {
            if b == origin || mem::replace(&mut visited[b], true) {
                continue;
            }
            clean &= !self.writes[b];
            workload.extend(&self.tree.preds[b]);
        }
        clean
    }

    pub fn anticipated(&self, module: &Module, origin: usize, location: &[usize]) -> bool {
        let mut met = vec![false; module.blocks.len()];
        for &item in location {
            met[item] = true;
        }
        let mut visited = vec![false; module.blocks.len()];
        let mut workload = vec![origin];
        let mut first = true;
        while let Some(b) = workload.pop() {
            if !first && met[b] || mem::replace(&mut visited[b], true) {
                continue;
            }
            first = false;
            let following = successors(module.blocks[b].term);
            if following.is_empty() {
                return false;
            }
            workload.extend(following.iter().copied());
        }
        true
    }

    pub fn reaches(&self, module: &Module, origin: usize, destination: usize) -> bool {
        self.onward.borrow_mut()[origin].get_or_insert_with(|| {
            let mut visited = vec![false; module.blocks.len()];
            let mut workload = vec![origin];
            while let Some(b) = workload.pop() {
                for &item in successors(module.blocks[b].term).iter() {
                    if !mem::replace(&mut visited[item], true) {
                        workload.push(item);
                    }
                }
            }
            visited
        })[destination]
    }
}

fn dominator_spans(tree: &Tree) -> Vec<(u32, u32)> {
    let mut span = vec![(0, 0); tree.idom.len()];
    let mut clock = 1;
    let mut workload = vec![(0, false)];
    while let Some((b, finished)) = workload.pop() {
        if finished {
            span[b].1 = clock;
        } else {
            span[b].0 = clock;
            workload.push((b, true));
            workload.extend(tree.children[b].iter().map(|&item| (item, false)));
        }
        clock += 1;
    }
    span
}

struct LiveOut {
    words: usize,
    bits: Vec<u64>,
    weight_of: Vec<isize>,
    place: Vec<u32>,
}

impl LiveOut {
    fn holds(&self, block: usize, value: u32) -> bool {
        let location = self.place[value as usize] as usize;
        location != u32::MAX as usize
            && self.bits[block * self.words + location / 64] >> (location % 64) & 1 == 1
    }

    fn weight(&self, block: usize) -> isize {
        self.bits[block * self.words..][..self.words]
            .iter()
            .zip(&self.weight_of)
            .map(|(bit_pattern, w)| bit_pattern.count_ones() as isize * w)
            .sum()
    }
}

impl Flow {
    fn live_out(&self, module: &Module, weights: &[isize]) -> LiveOut {
        let tree = &self.tree;
        let block_count = module.blocks.len();
        let mut place = vec![u32::MAX; module.insts.len()];
        let mut crossing = Vec::new();
        let mut arrive = vec![Vec::new(); block_count];
        let mut depart = vec![Vec::new(); block_count];
        for &item in &tree.order {
            let block = &module.blocks[item];
            let mut note = |v, location: usize, leaves: bool| {
                if let V::Inst(instruction) = v
                    && (leaves || self.defs[instruction as usize] != location)
                {
                    if mem::replace(&mut place[instruction as usize], 0) == u32::MAX {
                        crossing.push(instruction);
                    }
                    let side = if leaves { &mut depart } else { &mut arrive };
                    side[location].push(instruction);
                }
            };
            for &this_item in &block.body {
                for_each_operand(&module.insts[this_item as usize].op, |v| {
                    note(v, item, false)
                });
            }
            if let Some(Term::CondBr(v, _, _)) = block.term {
                note(v, item, false);
            }
            for &this_item in &block.phis {
                if let Op::Phi(incoming) = &module.insts[this_item as usize].op {
                    for &(inner_item, predicate) in incoming {
                        if tree.idom[predicate] != usize::MAX {
                            note(inner_item, predicate, true);
                        }
                    }
                }
            }
        }
        let weight_at = |number: u32| weights[module.insts[number as usize].ty.0 as usize];
        crossing.sort_unstable_by_key(|&this_crossing| (weight_at(this_crossing), this_crossing));
        let mut weight_of = Vec::new();
        let mut following = 0;
        let mut created = vec![Vec::new(); block_count];
        for &item in &crossing {
            if following % 64 == 0 || weight_of.last() != Some(&weight_at(item)) {
                following = 64 * weight_of.len();
                weight_of.push(weight_at(item));
            }
            place[item as usize] = following as u32;
            following += 1;
            if let Some(created) = created.get_mut(self.defs[item as usize]) {
                created.push(item);
            }
        }
        let data_words = weight_of.len();
        let mut bit_pattern = vec![0u64; block_count * data_words];
        let spot = |number: u32| {
            (
                place[number as usize] as usize / 64,
                1 << (place[number as usize] % 64),
            )
        };
        for &item in &tree.order {
            for &this_item in &depart[item] {
                let (data_word, bit) = spot(this_item);
                bit_pattern[item * data_words + data_word] |= bit;
            }
        }
        let mut waiting = vec![false; block_count];
        for &item in &tree.order {
            waiting[item] = true;
        }
        let mut entering = vec![0u64; data_words];
        while waiting.contains(&true) {
            for &item in tree.order.iter().rev() {
                if !mem::take(&mut waiting[item]) {
                    continue;
                }
                entering.copy_from_slice(&bit_pattern[item * data_words..][..data_words]);
                for &this_item in &created[item] {
                    let (data_word, bit) = spot(this_item);
                    entering[data_word] &= !bit;
                }
                for &this_item in &arrive[item] {
                    let (data_word, bit) = spot(this_item);
                    entering[data_word] |= bit;
                }
                for &this_item in &tree.preds[item] {
                    let mut grew = 0;
                    for (output, &updated) in bit_pattern[this_item * data_words..][..data_words]
                        .iter_mut()
                        .zip(&entering)
                    {
                        grew |= updated & !*output;
                        *output |= updated;
                    }
                    waiting[this_item] |= grew != 0;
                }
            }
        }
        LiveOut {
            words: data_words,
            bits: bit_pattern,
            weight_of,
            place,
        }
    }

    pub fn peak(&self, module: &Module) -> usize {
        let weights: Vec<_> = (0..module.types.len())
            .map(|index| weight(module, Ty(index as _)) as isize)
            .collect();
        let alive = self.live_out(module, &weights);
        let mut ends = vec![0; module.insts.len()];
        let mut touched = Vec::new();
        let mut delta = Vec::new();
        let mut peak = 0;
        for &item in &self.tree.order {
            let block = &module.blocks[item];
            let latest = block.body.len() + 1;
            delta.clear();
            delta.resize(latest + 1, 0isize);
            let mut note = |v, finish: usize| {
                if let V::Inst(instruction) = v
                    && !alive.holds(item, instruction)
                {
                    if ends[instruction as usize] == 0 {
                        touched.push(instruction);
                    }
                    ends[instruction as usize] = finish.max(ends[instruction as usize]);
                }
            };
            if let Some(Term::CondBr(v, _, _)) = block.term {
                note(v, latest);
            }
            for (index, &i) in block.body.iter().enumerate() {
                for_each_operand(&module.insts[i as usize].op, |v| note(v, index + 1));
            }
            let weight_at = |number: u32| weights[module.insts[number as usize].ty.0 as usize];
            let mut running_sum = alive.weight(item);
            for (index, &i) in block.body.iter().enumerate() {
                let finish = mem::take(&mut ends[i as usize]);
                if alive.holds(item, i) {
                    running_sum -= weight_at(i);
                    delta[index + 1] += weight_at(i);
                } else if index + 1 < finish {
                    delta[index + 1] += weight_at(i);
                    delta[finish] -= weight_at(i);
                }
            }
            for this_item in touched.drain(..) {
                let finish = mem::take(&mut ends[this_item as usize]);
                running_sum += weight_at(this_item) * isize::from(finish != 0);
                delta[finish] -= weight_at(this_item) * isize::from(finish != 0);
            }
            for this_item in &delta[..latest] {
                running_sum += this_item;
                peak = peak.max(running_sum as usize);
            }
        }
        peak
    }
}

impl Module {
    pub(super) fn uses_of(&self, flow: &Flow) -> Vec<Vec<Use>> {
        let mut uses = vec![Vec::new(); self.insts.len()];
        for &item in &flow.tree.order {
            let block = &self.blocks[item];
            let mut note = |v, block, instruction| {
                if let V::Inst(this_instruction) = v {
                    uses[this_instruction as usize].push(Use { block, instruction });
                }
            };
            for &this_item in &block.body {
                for_each_operand(&self.insts[this_item as usize].op, |v| {
                    note(v, item, Some(this_item))
                });
            }
            if let Some(Term::CondBr(v, _, _)) = block.term {
                note(v, item, None);
            }
            for &this_item in &block.phis {
                if let Op::Phi(incoming) = &self.insts[this_item as usize].op {
                    for &(inner_item, predicate) in incoming {
                        if flow.tree.idom[predicate] != usize::MAX {
                            note(inner_item, predicate, None);
                        }
                    }
                }
            }
        }
        uses
    }

    pub(super) fn op_name(&self, number: u32) -> &str {
        match &self.insts[number as usize].op {
            Op::Call(f, _) => {
                let name = self.funcs[*f as usize].name.as_str();
                name.strip_prefix("dx.op.").unwrap_or(name)
            }
            _ => "",
        }
    }

    pub(super) fn explicit_fetch(&self, number: u32) -> Option<Fetch> {
        let name = self.op_name(number);
        let stem = name.split('.').next().unwrap_or(name);
        match stem {
            "sampleLevel" | "sampleGrad" | "sampleCmpLevelZero" | "sampleCmpLevel"
            | "sampleCmpGrad" | "textureLoad" | "textureGather" | "textureGatherCmp"
            | "textureGatherRaw" => Some(Fetch::Texture),
            "rawBufferLoad" | "bufferLoad" => Some(Fetch::Buffer),
            "cbufferLoadLegacy" => Some(Fetch::Constant),
            _ => None,
        }
    }

    pub(super) fn reads_bound_buffer(&self, i: u32) -> bool {
        self.explicit_fetch(i) == Some(Fetch::Buffer)
            && matches!(&self.insts[i as usize].op, Op::Call(_, args)
                if args.get(1).is_some_and(|&h| self.bound_handle(h)))
    }

    pub(super) fn makes_handle(&self, i: u32) -> bool {
        matches!(self.op_name(i), "createHandleFromHeap" | "annotateHandle")
    }

    pub(super) fn needs_neighbours(&self, number: u32) -> bool {
        let name = self.op_name(number);
        let stem = name.split('.').next().unwrap_or(name);
        matches!(
            stem,
            "sample"
                | "sampleBias"
                | "sampleCmp"
                | "sampleCmpBias"
                | "calculateLOD"
                | "waveReadLaneAt"
        ) || stem == "unary" && self.screen_derivative(number)
            || stem.starts_with("deriv")
            || stem.starts_with("quad")
            || stem.starts_with("writeSamplerFeedback")
    }

    fn screen_derivative(&self, i: u32) -> bool {
        matches!(&self.insts[i as usize].op, Op::Call(_, args)
            if args
                .first()
                .and_then(|&v| self.int_k(v))
                .is_some_and(|(_, op)| (83..=86).contains(&op)))
    }

    pub(super) fn relocatable(&self, i: u32) -> bool {
        matches!(self.insts[i as usize].op, Op::Extract(..))
            || pure_alu(self, &self.insts[i as usize].op) && !self.needs_neighbours(i)
            || self.makes_handle(i)
            || self.explicit_fetch(i).is_some()
    }

    pub(super) fn may_trap(&self, number: u32) -> bool {
        let Op::Bin(Bin::UDiv | Bin::SDiv | Bin::URem, _, by, _) = self.insts[number as usize].op
        else {
            return false;
        };
        self.int_bits(self.type_of(by)).is_some()
            && !self
                .int_k(by)
                .is_some_and(|(bit_pattern, k)| (1..mask(bit_pattern)).contains(&k))
    }

    pub(super) fn bound_handle(&self, mut v: V) -> bool {
        while let V::Inst(instruction) = v {
            let Op::Call(_, arguments) = &self.insts[instruction as usize].op else {
                return false;
            };
            match self.op_name(instruction) {
                "createHandleFromBinding" => return true,
                "annotateHandle" => v = arguments[1],
                _ => return false,
            }
        }
        false
    }

    pub(super) fn per_lane_handle(&self, i: u32) -> bool {
        matches!(&self.insts[i as usize].op, Op::Call(_, args)
            if self.op_name(i) == "createHandleFromHeap"
                && args.get(3).is_some_and(|&v| self.int_k(v) == Some((1, 1))))
    }
}
