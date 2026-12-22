#![cfg_attr(not(test), allow(dead_code))]

use super::pass;
use crate::emit;
use std::cell::RefCell;
use std::cmp::Reverse;
use std::mem;
use std::sync::Arc;

use crate::det::HashMap;

use super::opt::{OptContext, Tree, resolve};
use super::{Const, Module, Op, Term, TypeDef, V, for_each_operand, successors};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Level {
    Group,
    Wave,
    Divergent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Scope {
    pub(super) host_tables: bool,
    pub(super) wave_is_group: bool,
}

impl Scope {
    pub(super) fn plain() -> Self {
        Self {
            host_tables: emit::e3_uniform_viewid_enabled(),
            wave_is_group: false,
        }
    }

    pub(super) fn tables() -> Self {
        Self {
            host_tables: true,
            wave_is_group: false,
        }
    }

    pub(super) fn of_context(context: &OptContext) -> Self {
        let threads = context
            .threads
            .map(|thread| {
                thread[0]
                    .saturating_mul(thread[1])
                    .saturating_mul(thread[2])
            })
            .unwrap_or(0);
        let wave = context
            .wave_size
            .unwrap_or(32)
            .min(context.host_wave.max(32));
        Self {
            host_tables: true,
            wave_is_group: context.is_compute && threads > 0 && threads <= wave,
        }
    }
}

#[derive(Default)]
pub(super) struct UniformityCache(RefCell<Solutions>);

#[derive(Default)]
struct Solutions {
    image: Vec<u64>,
    probe: Vec<u64>,
    solved: Vec<Solved>,
}

struct Solved {
    scope: Scope,
    analysis: Arc<UniformAnalysis>,
    wave: Option<Vec<bool>>,
}

impl Solutions {
    fn sync(&mut self, module: &Module) {
        let mut probe = mem::take(&mut self.probe);
        module.image(&mut probe);
        if probe != self.image {
            self.solved.clear();
            mem::swap(&mut self.image, &mut probe);
        }
        self.probe = probe;
    }
}

fn value_word(v: V) -> u64 {
    match v {
        V::Global(global) => u64::from(global),
        V::Func(function) => 1 << 32 | u64::from(function),
        V::Const(i) => 2 << 32 | u64::from(i),
        V::Inst(instruction) => 3 << 32 | u64::from(instruction),
    }
}

fn push_text(output: &mut Vec<u64>, contents: &str) {
    output.push(contents.len() as u64);
    for chunk in contents.as_bytes().chunks(8) {
        let mut data_word = [0u8; 8];
        data_word[..chunk.len()].copy_from_slice(chunk);
        output.push(u64::from_le_bytes(data_word));
    }
}

fn push_values(output: &mut Vec<u64>, values: &[V]) {
    output.push(values.len() as u64);
    output.extend(values.iter().map(|&value| value_word(value)));
}

impl Module {
    fn image(&self, output: &mut Vec<u64>) {
        output.clear();
        output.push(self.types.len() as u64);
        for definition in &self.types {
            match definition {
                TypeDef::Void => output.push(0),
                TypeDef::Int(bit_pattern) => output.extend([1, u64::from(*bit_pattern)]),
                TypeDef::Float => output.push(2),
                TypeDef::Double => output.push(3),
                TypeDef::Half => output.push(4),
                TypeDef::Ptr(destination, space) => {
                    output.extend([5, u64::from(destination.0), u64::from(*space)])
                }
                TypeDef::Struct(name, fields) => {
                    output.push(6);
                    match name {
                        Some(name) => {
                            output.push(1);
                            push_text(output, name);
                        }
                        None => output.push(0),
                    }
                    output.push(fields.len() as u64);
                    output.extend(fields.iter().map(|this_field| u64::from(this_field.0)));
                }
                TypeDef::Array(length, of) => {
                    output.extend([7, u64::from(*length), u64::from(of.0)])
                }
                TypeDef::Vector(length, of) => {
                    output.extend([9, u64::from(*length), u64::from(of.0)])
                }
                TypeDef::Func(result, parameters) => {
                    output.extend([8, u64::from(result.0), parameters.len() as u64]);
                    output.extend(parameters.iter().map(|parameter| u64::from(parameter.0)));
                }
            }
        }
        output.push(self.consts.len() as u64);
        for (type_id, value) in &self.consts {
            output.push(u64::from(type_id.0));
            match value {
                Const::Int(int) => output.extend([0, *int as u64]),
                Const::Half(half) => output.extend([1, u64::from(*half)]),
                Const::Float(float) => output.extend([2, u64::from(*float)]),
                Const::Undef => output.push(3),
                Const::Aggregate(pieces) => {
                    output.extend([4, pieces.len() as u64]);
                    output.extend(pieces.iter().map(|&piece| u64::from(piece)));
                }
            }
        }
        output.push(self.globals.len() as u64);
        for global in &self.globals {
            push_text(output, &global.name);
            output.extend([
                u64::from(global.ty.0),
                u64::from(global.ptr.0),
                u64::from(global.space),
                global.init.map_or(0, |initial| u64::from(initial) + 1),
            ]);
        }
        output.push(self.funcs.len() as u64);
        for function in &self.funcs {
            push_text(output, &function.name);
            output.extend([
                u64::from(function.ty.0),
                function.attr.map_or(0, |attribute| attribute as u64),
                u64::from(function.body),
            ]);
        }
        output.push(self.insts.len() as u64);
        for instruction in &self.insts {
            output.push(u64::from(instruction.ty.0));
            match &instruction.op {
                Op::Bin(operation, left, right, flag_bits) => {
                    output.extend([
                        *operation as u64 | u64::from(*flag_bits) << 8,
                        value_word(*left),
                        value_word(*right),
                    ]);
                }
                Op::Cast(operation, v) => {
                    output.extend([1 << 32 | *operation as u64, value_word(*v)])
                }
                Op::Cmp(predicate, left, right) => {
                    output.extend([
                        2 << 32 | u64::from(*predicate),
                        value_word(*left),
                        value_word(*right),
                    ]);
                }
                Op::Select(c, t, f) => {
                    output.extend([3 << 32, value_word(*c), value_word(*t), value_word(*f)]);
                }
                Op::Extract(v, field) => {
                    output.extend([4 << 32 | u64::from(*field), value_word(*v)])
                }
                Op::Call(f, arguments) => {
                    output.push(5 << 32 | u64::from(*f));
                    push_values(output, arguments);
                }
                Op::Phi(incoming) => {
                    output.extend([6 << 32, incoming.len() as u64]);
                    for &(item, origin) in incoming {
                        output.extend([value_word(item), origin as u64]);
                    }
                }
                Op::Gep(type_id, base, indices) => {
                    output.extend([7 << 32 | u64::from(type_id.0), value_word(*base)]);
                    push_values(output, indices);
                }
                Op::Load(load) => output.extend([8 << 32, value_word(*load)]),
                Op::Store(p, v) => output.extend([9 << 32, value_word(*p), value_word(*v)]),
                Op::AtomicRmw(operation, p, v) => {
                    output.extend([10 << 32 | *operation as u64, value_word(*p), value_word(*v)]);
                }
                Op::CmpXchg(p, previous, updated) => {
                    output.extend([
                        11 << 32,
                        value_word(*p),
                        value_word(*previous),
                        value_word(*updated),
                    ]);
                }
            }
        }
        output.push(self.blocks.len() as u64);
        for block in &self.blocks {
            output.push(block.phis.len() as u64);
            output.extend(block.phis.iter().map(|&this_phis| u64::from(this_phis)));
            output.push(block.body.len() as u64);
            output.extend(block.body.iter().map(|&this_body| u64::from(this_body)));
            match block.term {
                None => output.push(0),
                Some(Term::Br(destination)) => output.extend([1, destination as u64]),
                Some(Term::CondBr(c, t, f)) => {
                    output.extend([2, value_word(c), t as u64, f as u64])
                }
                Some(Term::Ret) => output.push(3),
            }
        }
    }

    pub(super) fn uniform_analysis(&self, scope: Scope) -> Arc<UniformAnalysis> {
        let mut solutions = self.uniform_solutions.0.borrow_mut();
        solutions.sync(self);
        if let Some(hit) = solutions
            .solved
            .iter()
            .find(|this_solved| this_solved.scope == scope)
        {
            let analysis = Arc::clone(&hit.analysis);
            drop(solutions);
            if pass::verifying() {
                assert!(
                    *analysis == UniformAnalysis::new(self, scope),
                    "stale uniformity analysis"
                );
            }
            return analysis;
        }
        drop(solutions);
        let analysis = Arc::new(UniformAnalysis::new(self, scope));
        self.uniform_solutions.0.borrow_mut().solved.push(Solved {
            scope,
            analysis: Arc::clone(&analysis),
            wave: None,
        });
        analysis
    }

    pub(super) fn wave_uniformity(
        &self,
        scope: Scope,
        derive: impl Fn(&Self, &UniformAnalysis) -> Vec<bool>,
    ) -> (Arc<UniformAnalysis>, Vec<bool>) {
        let analysis = self.uniform_analysis(scope);
        let known = self
            .uniform_solutions
            .0
            .borrow()
            .solved
            .iter()
            .find(|this_solved| this_solved.scope == scope)
            .and_then(|this_solved| this_solved.wave.clone());
        if let Some(wave) = known {
            if pass::verifying() {
                assert!(wave == derive(self, &analysis), "stale wave-uniform set");
            }
            return (analysis, wave);
        }
        let wave = derive(self, &analysis);
        if let Some(record) = self
            .uniform_solutions
            .0
            .borrow_mut()
            .solved
            .iter_mut()
            .find(|this_solved| this_solved.scope == scope)
        {
            record.wave = Some(wave.clone());
        }
        (analysis, wave)
    }
}

#[derive(PartialEq)]
struct Cycle {
    header: usize,
    parent: Option<usize>,
    depth: u32,
    member: Vec<bool>,
    latches: Vec<usize>,
    exits: Vec<(usize, usize)>,
    rets: Vec<usize>,
}

#[derive(Default, PartialEq)]
struct Spread {
    joins: Vec<usize>,
    cycles: Vec<usize>,
    headers: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Fork {
    Branch(usize),
    Exit(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Pure,
    Uniform,
    Ballot,
    Copy,
    LaneAt,
    Reduce,
    Bits,
    RawLoad,
    Varying,
}

fn classify(module: &Module, number: u32, arguments: &[V]) -> Class {
    let name = module.funcs[number as usize].name.as_str();
    let Some(short) = name.strip_prefix("dx.op.") else {
        return Class::Varying;
    };
    let family = short.split('.').next().unwrap_or(short);
    let derivative = arguments
        .first()
        .and_then(|&argument| module.int_k(argument))
        .is_some_and(|(_, code)| matches!(code, 83..=86));
    match family {
        "groupId" | "waveGetLaneCount" => Class::Uniform,
        "waveActiveBallot" => Class::Ballot,
        "waveReadLaneFirst" | "waveAnyTrue" | "waveAllTrue" | "waveActiveAllEqual" => Class::Copy,
        "waveReadLaneAt" => Class::LaneAt,
        "waveActiveOp" => Class::Reduce,
        "waveActiveBit" => Class::Bits,
        "rawBufferLoad" => Class::RawLoad,
        "unary" if derivative => Class::Varying,
        "unary"
        | "unaryBits"
        | "binary"
        | "binaryWithTwoOuts"
        | "binaryWithCarryOrBorrow"
        | "tertiary"
        | "quaternary"
        | "makeDouble"
        | "splitDouble"
        | "isSpecialFloat"
        | "cbufferLoadLegacy"
        | "cbufferLoad"
        | "getDimensions"
        | "createHandle"
        | "createHandleFromBinding"
        | "createHandleFromHeap"
        | "annotateHandle" => Class::Pure,
        _ if family.starts_with("dot") || family.starts_with("legacyF") => Class::Pure,
        _ => Class::Varying,
    }
}

fn table_handle(module: &Module, arguments: &[V]) -> bool {
    arguments.get(1).is_some_and(|&argument| {
        module.is_host_table_handle(argument) || module.is_uniform_slot_table_handle(argument)
    })
}

fn lane_op(module: &Module, arguments: &[V]) -> Option<u64> {
    arguments
        .get(2)
        .and_then(|&argument| module.int_k(argument))
        .map(|(_, x)| x)
}

fn rlf_source(module: &Module, v: V) -> Option<V> {
    let V::Inst(instruction) = v else { return None };
    let Op::Call(f, arguments) = &module.insts[instruction as usize].op else {
        return None;
    };
    if module.funcs[*f as usize]
        .name
        .starts_with("dx.op.waveReadLaneFirst.")
    {
        arguments.get(1).copied()
    } else {
        None
    }
}

fn find_cycles(module: &Module, tree: &Tree) -> (Vec<Cycle>, Vec<Option<usize>>) {
    let block_count = module.blocks.len();
    let mut cycles: Vec<Cycle> = Vec::new();
    let mut innermost = vec![None; block_count];
    for &item in &tree.order {
        let mut latches: Vec<usize> = tree.preds[item]
            .iter()
            .copied()
            .filter(|&predicate| tree.dominates(item, predicate))
            .collect();
        latches.sort_unstable();
        latches.dedup();
        if latches.is_empty() {
            continue;
        }
        let mut member = vec![false; block_count];
        member[item] = true;
        let mut stack = latches.clone();
        while let Some(b) = stack.pop() {
            if !member[b] {
                member[b] = true;
                stack.extend(tree.preds[b].iter().copied());
            }
        }
        let cycle_count = cycles.len();
        let parent = innermost[item];
        let depth = parent.map_or(1, |this_parent: usize| cycles[this_parent].depth + 1);
        let mut exits = Vec::new();
        let mut rets = Vec::new();
        for &this_item in &tree.order {
            if !member[this_item] {
                continue;
            }
            innermost[this_item] = Some(cycle_count);
            match module.blocks[this_item].term {
                Some(Term::Ret) => rets.push(this_item),
                term => {
                    for &inner_item in successors(term).iter() {
                        if !member[inner_item] && !exits.contains(&(this_item, inner_item)) {
                            exits.push((this_item, inner_item));
                        }
                    }
                }
            }
        }
        cycles.push(Cycle {
            header: item,
            parent,
            depth,
            member,
            latches,
            exits,
            rets,
        });
    }
    (cycles, innermost)
}

#[derive(PartialEq)]
pub(super) struct UniformAnalysis {
    scope: Scope,
    store_free: bool,
    reducible: bool,
    order: Vec<usize>,
    rank: Vec<usize>,
    preds: Vec<Vec<usize>>,
    owner: Vec<usize>,
    def: Vec<Level>,
    uses: Vec<Level>,
    vary: Vec<Option<usize>>,
    cycles: Vec<Cycle>,
    innermost: Vec<Option<usize>>,
    exit_level: Vec<Level>,
    join_level: Vec<Level>,
    spreads: HashMap<Fork, Spread>,
}

impl UniformAnalysis {
    pub(super) fn new(module: &Module, scope: Scope) -> Self {
        let blocks = module.blocks.len();
        let instructions = module.insts.len();
        let mut ua = Self {
            scope,
            store_free: !module.has_any_buffer_stores(),
            reducible: true,
            order: Vec::new(),
            rank: vec![usize::MAX; blocks],
            preds: vec![Vec::new(); blocks],
            owner: vec![usize::MAX; instructions],
            def: vec![Level::Group; instructions],
            uses: vec![Level::Group; instructions],
            vary: vec![None; instructions],
            cycles: Vec::new(),
            innermost: vec![None; blocks],
            exit_level: Vec::new(),
            join_level: vec![Level::Group; blocks],
            spreads: HashMap::default(),
        };
        if blocks == 0 {
            return ua;
        }
        let tree = module.dominator_tree();
        for (index, &b) in tree.order.iter().enumerate() {
            ua.rank[b] = index;
            for &item in module.blocks[b].phis.iter().chain(&module.blocks[b].body) {
                ua.owner[item as usize] = b;
            }
        }
        for &item in &tree.order {
            for &this_item in successors(module.blocks[item].term).iter() {
                if ua.rank[this_item] <= ua.rank[item] && !tree.dominates(this_item, item) {
                    ua.reducible = false;
                }
            }
        }
        if ua.reducible {
            (ua.cycles, ua.innermost) = find_cycles(module, &tree);
        }
        ua.exit_level = vec![Level::Group; ua.cycles.len()];
        ua.order = tree.order;
        ua.preds = tree.preds;
        ua.find_vary(module);
        ua.solve(module);
        ua.collect_uses(module);
        ua
    }

    fn depth(&self, cycle: Option<usize>) -> u32 {
        cycle.map_or(0, |this_cycle| self.cycles[this_cycle].depth)
    }

    fn lift(&self, mut cycle: Option<usize>, block: usize) -> Option<usize> {
        while let Some(this_cycle) = cycle {
            if self.cycles[this_cycle].member[block] {
                return Some(this_cycle);
            }
            cycle = self.cycles[this_cycle].parent;
        }
        None
    }

    fn table_load(&self, module: &Module, arguments: &[V]) -> bool {
        self.scope.host_tables && table_handle(module, arguments)
    }

    fn steady(&self, m: &Module, number: u32, this_number: usize) -> bool {
        match &m.insts[number as usize].op {
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => true,
            Op::Load(load) => m.is_const_global_ptr(*load),
            Op::Call(f, args) => match classify(m, *f, args) {
                Class::Pure | Class::Uniform => true,
                Class::RawLoad => self.store_free || table_handle(m, args),
                Class::Copy | Class::LaneAt => self.passes_through(args, this_number),
                Class::Reduce => {
                    matches!(lane_op(m, args), Some(2 | 3))
                        && self.passes_through(args, this_number)
                }
                Class::Bits => {
                    matches!(lane_op(m, args), Some(0 | 1))
                        && self.passes_through(args, this_number)
                }
                _ => false,
            },
            _ => false,
        }
    }

    fn passes_through(&self, arguments: &[V], number: usize) -> bool {
        arguments
            .get(1)
            .is_some_and(|&argument| self.at_raw(argument, number) <= Level::Wave)
    }

    fn find_vary(&mut self, module: &Module) {
        for index in 0..self.order.len() {
            let b = self.order[index];
            for &item in &module.blocks[b].phis {
                self.vary[item as usize] = self.innermost[b];
            }
            for &item in &module.blocks[b].body {
                let vary = if self.steady(module, item, b) {
                    let mut deepest = None;
                    for_each_operand(&module.insts[item as usize].op, |v| {
                        if let V::Inst(instruction) = v {
                            let o = instruction as usize;
                            let c = if self.owner[o] == usize::MAX {
                                self.innermost[b]
                            } else {
                                self.lift(self.vary[o], b)
                            };
                            if self.depth(c) > self.depth(deepest) {
                                deepest = c;
                            }
                        }
                    });
                    deepest
                } else {
                    self.innermost[b]
                };
                self.vary[item as usize] = vary;
            }
        }
    }

    fn at_raw(&self, v: V, block: usize) -> Level {
        let V::Inst(instruction) = v else {
            return Level::Group;
        };
        let k = instruction as usize;
        let home = self.owner[k];
        if home == usize::MAX {
            return Level::Divergent;
        }
        let mut level = self.def[k];
        if level == Level::Divergent || home == block {
            return level;
        }
        let Some(varies) = self.vary[k] else {
            return level;
        };
        let limit = self.cycles[varies].depth;
        let mut cycle = self.innermost[home];
        while let Some(this_cycle) = cycle {
            let cy = &self.cycles[this_cycle];
            if cy.member[block] {
                break;
            }
            if cy.depth <= limit {
                level = level.max(self.exit_level[this_cycle]);
            }
            cycle = cy.parent;
        }
        level
    }

    fn solve(&mut self, module: &Module) {
        loop {
            self.propagate(module);
            let (joins, exits) = self.forks(module);
            let vary = self.vary.clone();
            self.find_vary(module);
            if joins == self.join_level && exits == self.exit_level && vary == self.vary {
                break;
            }
            self.join_level = joins;
            self.exit_level = exits;
        }
    }

    fn propagate(&mut self, module: &Module) {
        loop {
            let mut modified = false;
            for index in 0..self.order.len() {
                let b = self.order[index];
                let block = &module.blocks[b];
                for &item in block.phis.iter().chain(&block.body) {
                    let level = self.define(module, item, b);
                    if level > self.def[item as usize] {
                        self.def[item as usize] = level;
                        modified = true;
                    }
                }
            }
            if !modified {
                break;
            }
        }
    }

    fn define(&self, m: &Module, number: u32, this_number: usize) -> Level {
        let op = &m.insts[number as usize].op;
        if !self.reducible && (matches!(op, Op::Phi(_)) || !self.steady(m, number, this_number)) {
            return Level::Divergent;
        }
        let location = |v: V| self.at_raw(v, this_number);
        match op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) | Op::Gep(..) => {
                let mut level = Level::Group;
                for_each_operand(op, |v| level = level.max(location(v)));
                level
            }
            Op::Select(c, t, f) => {
                if t == f {
                    location(*t)
                } else if rlf_source(m, *t) == Some(*f) || rlf_source(m, *f) == Some(*t) {
                    location(*t).max(location(*f))
                } else {
                    location(*c).max(location(*t)).max(location(*f))
                }
            }
            Op::Load(p) => {
                if m.is_const_global_ptr(*p) {
                    location(*p)
                } else if matches!(m.types[m.type_of(*p).0 as usize], TypeDef::Ptr(_, 3)) {
                    location(*p).max(Level::Wave)
                } else {
                    Level::Divergent
                }
            }
            Op::Phi(incoming) => self.merge(incoming, this_number),
            Op::Call(f, arguments) => self.call(m, *f, arguments, this_number),
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => Level::Divergent,
        }
    }

    fn merge(&self, incoming: &[(V, usize)], number: usize) -> Level {
        let mut level = Level::Group;
        let mut first = None;
        let mut same = true;
        for &(item, this_item) in incoming {
            if this_item >= self.rank.len() || self.rank[this_item] == usize::MAX {
                continue;
            }
            match first {
                None => first = Some(item),
                Some(this_first) => same &= this_first == item,
            }
            level = level.max(self.at_raw(item, number));
        }
        if same {
            level
        } else {
            level.max(self.join_level[number])
        }
    }

    fn call(&self, m: &Module, number: u32, args: &[V], this_number: usize) -> Level {
        let arg = |inner_number: usize| {
            args.get(inner_number)
                .map_or(Level::Divergent, |&argument| {
                    self.at_raw(argument, this_number)
                })
        };
        match classify(m, number, args) {
            Class::Pure => args
                .iter()
                .fold(Level::Group, |l, &v| l.max(self.at_raw(v, this_number))),
            Class::Uniform => Level::Group,
            Class::Ballot => Level::Wave,
            Class::Copy => arg(1).min(Level::Wave),
            Class::LaneAt => {
                let value = arg(1);
                if value <= Level::Wave {
                    value
                } else if arg(2) <= Level::Wave {
                    Level::Wave
                } else {
                    Level::Divergent
                }
            }
            Class::Reduce if matches!(lane_op(m, args), Some(2 | 3)) => arg(1).min(Level::Wave),
            Class::Bits if matches!(lane_op(m, args), Some(0 | 1)) => arg(1).min(Level::Wave),
            Class::Reduce | Class::Bits => Level::Wave,
            Class::RawLoad => {
                let Some(&raw_handle) = args.get(1) else {
                    return Level::Divergent;
                };
                let address = args
                    .iter()
                    .skip(1)
                    .fold(Level::Group, |l, &v| l.max(self.at_raw(v, this_number)));
                if self.store_free || self.table_load(m, args) {
                    address
                } else if m.is_uav_handle(raw_handle) {
                    Level::Divergent
                } else {
                    address.max(Level::Wave)
                }
            }
            Class::Varying => Level::Divergent,
        }
    }

    fn forks(&mut self, module: &Module) -> (Vec<Level>, Vec<Level>) {
        let mut joins = self.join_level.clone();
        let mut exits = self.exit_level.clone();
        if !self.reducible {
            return (joins, exits);
        }
        for index in 0..self.order.len() {
            let d = self.order[index];
            let Some(Term::CondBr(c, t, f)) = module.blocks[d].term else {
                continue;
            };
            if t == f {
                continue;
            }
            let level = self.at_raw(c, d);
            if level == Level::Group {
                continue;
            }
            let spread = self.spread_of(module, Fork::Branch(d));
            raise(spread, level, &mut joins, &mut exits);
        }
        let mut deepest_first: Vec<usize> = (0..self.cycles.len()).collect();
        deepest_first
            .sort_by_key(|&this_deepest_first| Reverse(self.cycles[this_deepest_first].depth));
        for item in deepest_first {
            let level = exits[item];
            if level == Level::Group {
                continue;
            }
            let spread = self.spread_of(module, Fork::Exit(item));
            raise(spread, level, &mut joins, &mut exits);
        }
        (joins, exits)
    }

    fn spread_of(&mut self, module: &Module, fork: Fork) -> &Spread {
        if !self.spreads.contains_key(&fork) {
            let spread = self.spread(module, fork);
            self.spreads.insert(fork, spread);
        }
        &self.spreads[&fork]
    }

    fn spread(&self, module: &Module, fork: Fork) -> Spread {
        let block_count = module.blocks.len();
        let (starts, mut option) = match fork {
            Fork::Branch(branch) => {
                let Some(Term::CondBr(_, t, f)) = module.blocks[branch].term else {
                    return Spread::default();
                };
                (vec![(branch, t), (branch, f)], self.innermost[branch])
            }
            Fork::Exit(exit) => (self.cycles[exit].exits.clone(), self.cycles[exit].parent),
        };
        let none = u32::MAX;
        let mut label = vec![none; block_count];
        let mut into: HashMap<usize, Vec<u32>> = HashMap::default();
        let mut low = usize::MAX;
        for (index, &(s, x)) in starts.iter().enumerate() {
            low = low.min(self.rank[s]);
            if self.rank[x] > self.rank[s] {
                into.entry(x)
                    .or_default()
                    .push((block_count + index) as u32);
            }
        }
        let mut output = Spread::default();
        if low == usize::MAX {
            return output;
        }
        for &item in &self.order[low + 1..] {
            let mut first = none;
            let mut multi = false;
            let mut see = |number: u32| {
                if first == none {
                    first = number;
                } else if first != number {
                    multi = true;
                }
            };
            if let Some(labels) = into.get(&item) {
                labels.iter().for_each(|&this_label| see(this_label));
            }
            for &this_item in &self.preds[item] {
                if self.rank[this_item] < self.rank[item] && label[this_item] != none {
                    see(label[this_item]);
                }
            }
            if multi {
                label[item] = item as u32;
                output.joins.push(item);
            } else {
                label[item] = first;
            }
        }
        while let Some(this_candidate) = option {
            let cycle = &self.cycles[this_candidate];
            let mut stay: Vec<u32> = cycle
                .latches
                .iter()
                .map(|&latch| label[latch])
                .filter(|&item| item != none)
                .collect();
            let mut leave: Vec<u32> = cycle
                .exits
                .iter()
                .map(|&(item, _)| label[item])
                .chain(cycle.rets.iter().map(|&result| label[result]))
                .filter(|&item| item != none)
                .collect();
            for (index, &(s, x)) in starts.iter().enumerate() {
                if !cycle.member[s] {
                    continue;
                }
                if x == cycle.header {
                    stay.push((block_count + index) as u32);
                } else if !cycle.member[x] {
                    leave.push((block_count + index) as u32);
                }
            }
            stay.sort_unstable();
            stay.dedup();
            leave.sort_unstable();
            leave.dedup();
            let mut everything = stay.clone();
            everything.extend_from_slice(&leave);
            everything.sort_unstable();
            everything.dedup();
            if !stay.is_empty() && !leave.is_empty() && everything.len() >= 2 {
                output.cycles.push(this_candidate);
            }
            if stay.len() >= 2 {
                output.headers.push(cycle.header);
            }
            option = cycle.parent;
        }
        output
    }

    fn collect_uses(&mut self, module: &Module) {
        let mut uses = self.def.clone();
        for &item in &self.order {
            let block = &module.blocks[item];
            let mut note = |v: V| {
                if let V::Inst(instruction) = v {
                    let level = self.at_raw(v, item);
                    let slot = &mut uses[instruction as usize];
                    *slot = (*slot).max(level);
                }
            };
            for &this_item in block.phis.iter().chain(&block.body) {
                for_each_operand(&module.insts[this_item as usize].op, &mut note);
            }
            if let Some(Term::CondBr(c, ..)) = block.term {
                note(c);
            }
        }
        self.uses = uses;
    }

    fn map(&self, level: Level) -> Level {
        if self.scope.wave_is_group && level == Level::Wave {
            Level::Group
        } else {
            level
        }
    }

    pub(super) fn reducible(&self) -> bool {
        self.reducible
    }

    pub(super) fn reached(&self, v: V) -> bool {
        match v {
            V::Inst(instruction) => self
                .owner
                .get(instruction as usize)
                .is_some_and(|&value| value != usize::MAX),
            _ => true,
        }
    }

    pub(super) fn defined_level(&self, v: V) -> Level {
        match v {
            V::Inst(_) if !self.reached(v) => Level::Divergent,
            V::Inst(instruction) => self.map(self.def[instruction as usize]),
            _ => Level::Group,
        }
    }

    pub(super) fn at(&self, v: V, block: usize) -> Level {
        if block >= self.rank.len() {
            return Level::Divergent;
        }
        self.map(self.at_raw(v, block))
    }

    pub(super) fn level(&self, v: V) -> Level {
        match v {
            V::Inst(_) if !self.reached(v) => Level::Divergent,
            V::Inst(instruction) => self.map(self.uses[instruction as usize]),
            _ => Level::Group,
        }
    }

    pub(super) fn is_group(&self, v: V) -> bool {
        self.level(v) == Level::Group
    }

    pub(super) fn is_wave(&self, v: V) -> bool {
        self.level(v) <= Level::Wave
    }

    pub(super) fn is_group_at(&self, v: V, block: usize) -> bool {
        self.at(v, block) == Level::Group
    }

    pub(super) fn is_wave_at(&self, v: V, block: usize) -> bool {
        self.at(v, block) <= Level::Wave
    }

    fn holds_at(&self, value: V, block: usize, level: Level) -> bool {
        !matches!(value, V::Inst(_)) || (self.reached(value) && self.at(value, block) <= level)
    }

    pub(super) fn resolves_at(
        &self,
        replacement: &[Option<V>],
        v: V,
        block: usize,
        level: Level,
    ) -> bool {
        let value = resolve(replacement, v);
        let mut link = v;
        while let V::Inst(instruction) = link
            && let Some(following) = replacement[instruction as usize]
        {
            let home = self.owner[instruction as usize];
            if home != usize::MAX && !self.holds_at(value, home, Level::Wave) {
                return false;
            }
            link = following;
        }
        self.holds_at(value, block, level)
    }

    pub(super) fn keep_uniform_substitutions(
        &self,
        replacement: &mut [Option<V>],
        substituted: &[u32],
    ) {
        loop {
            let mut discarded = false;
            for &identifier in substituted {
                let home = self.owner[identifier as usize];
                if replacement[identifier as usize].is_none() || home == usize::MAX {
                    continue;
                }
                let value = resolve(replacement, V::Inst(identifier));
                if !self.holds_at(value, home, Level::Wave) {
                    replacement[identifier as usize] = None;
                    discarded = true;
                }
            }
            if !discarded {
                break;
            }
        }
    }

    fn header_exit(&self, block: usize) -> Option<Level> {
        let flatten_result = self.innermost.get(block).copied().flatten()?;
        (self.cycles[flatten_result].header == block).then(|| self.exit_level[flatten_result])
    }
}

fn raise(spread: &Spread, level: Level, joins: &mut [Level], exits: &mut [Level]) {
    for &item in spread.joins.iter().chain(&spread.headers) {
        joins[item] = joins[item].max(level);
    }
    for &cycle in &spread.cycles {
        exits[cycle] = exits[cycle].max(level);
    }
}

#[cfg(test)]
pub(super) mod oracle {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::fmt::Write;

    use super::super::uniformity::uniform;
    use super::super::{Const, Module, Op, TypeDef, V, for_each_operand};
    use super::{Level, Scope, UniformAnalysis, rlf_source};

    const LEGACY_EXAMPLES: usize = 200;
    const FAMILY_EXAMPLES: usize = 12;

    #[derive(Default, Clone, Debug)]
    pub(crate) struct Row {
        pub(crate) level: Option<Level>,
        pub(crate) evaluations: u64,
        pub(crate) shaders: u64,
        pub(crate) compared: u64,
        pub(crate) both: u64,
        pub(crate) neither: u64,
        pub(crate) legacy_only: u64,
        pub(crate) legacy_only_roots: u64,
        pub(crate) legacy_only_causes: BTreeMap<String, u64>,
        pub(crate) legacy_cause_examples: BTreeMap<String, Vec<String>>,
        pub(crate) temporal: u64,
        pub(crate) new_only: u64,
        pub(crate) new_only_everywhere: u64,
        pub(crate) new_only_propagated: u64,
        pub(crate) new_only_roots: BTreeMap<String, u64>,
        pub(crate) unreached_claims: u64,
        pub(crate) legacy_examples: Vec<String>,
        pub(crate) legacy_all: Vec<String>,
        pub(crate) temporal_examples: Vec<String>,
        pub(crate) new_examples: BTreeMap<String, Vec<String>>,
        seen_in: Option<String>,
    }

    #[derive(Default, Debug)]
    pub(crate) struct Tally {
        pub(crate) shader: String,
        pub(crate) rows: BTreeMap<String, Row>,
        pub(crate) analyses: u64,
        pub(crate) irreducible: u64,
        pub(crate) levels: [u64; 3],
    }

    thread_local! {
        static SINK: RefCell<Option<Tally>> = const { RefCell::new(None) };
    }

    pub(crate) fn arm(shader: &str) {
        SINK.with(|s| {
            *s.borrow_mut() = Some(Tally {
                shader: shader.to_string(),
                ..Tally::default()
            })
        });
    }

    pub(crate) fn take() -> Option<Tally> {
        SINK.with(|s| s.borrow_mut().take())
    }

    pub(in crate::emit::bitcode) fn armed() -> bool {
        SINK.with(|s| s.borrow().is_some())
    }

    fn push_unique(texts: &mut Vec<String>, limit: usize, contents: String) {
        if texts.len() < limit && !texts.contains(&contents) {
            texts.push(contents);
        }
    }

    impl Tally {
        pub(crate) fn merge(&mut self, tally: Tally) {
            self.analyses += tally.analyses;
            self.irreducible += tally.irreducible;
            for (left, right) in self.levels.iter_mut().zip(tally.levels) {
                *left += right;
            }
            for (name, table_row) in tally.rows {
                let mine = self.rows.entry(name).or_default();
                mine.level = mine.level.or(table_row.level);
                mine.evaluations += table_row.evaluations;
                mine.shaders += table_row.shaders;
                mine.compared += table_row.compared;
                mine.both += table_row.both;
                mine.neither += table_row.neither;
                mine.legacy_only += table_row.legacy_only;
                mine.legacy_only_roots += table_row.legacy_only_roots;
                mine.temporal += table_row.temporal;
                mine.new_only += table_row.new_only;
                mine.new_only_everywhere += table_row.new_only_everywhere;
                mine.new_only_propagated += table_row.new_only_propagated;
                mine.unreached_claims += table_row.unreached_claims;
                for (family, total) in table_row.new_only_roots {
                    *mine.new_only_roots.entry(family).or_default() += total;
                }
                for (cause, total) in table_row.legacy_only_causes {
                    *mine.legacy_only_causes.entry(cause).or_default() += total;
                }
                for (cause, list) in table_row.legacy_cause_examples {
                    let target = mine.legacy_cause_examples.entry(cause).or_default();
                    for item in list {
                        push_unique(target, FAMILY_EXAMPLES, item);
                    }
                }
                for legacy_example in table_row.legacy_examples {
                    push_unique(&mut mine.legacy_examples, LEGACY_EXAMPLES, legacy_example);
                }
                mine.legacy_all.extend(table_row.legacy_all);
                for temporal_example in table_row.temporal_examples {
                    push_unique(
                        &mut mine.temporal_examples,
                        LEGACY_EXAMPLES,
                        temporal_example,
                    );
                }
                for (family, list) in table_row.new_examples {
                    let target = mine.new_examples.entry(family).or_default();
                    for item in list {
                        push_unique(target, FAMILY_EXAMPLES, item);
                    }
                }
            }
        }

        pub(crate) fn legacy_table(&self) -> String {
            let mut output =
                String::from("routine\tshader\tblock\tvalue\tkind\trole\tcause\tinstruction\n");
            for (name, r) in &self.rows {
                let mut everything = r.legacy_all.clone();
                everything.sort();
                for item in everything {
                    let _ = writeln!(output, "{name}\t{item}");
                }
            }
            output
        }

        pub(crate) fn render(&self) -> String {
            let mut output = String::new();
            let _ = writeln!(
                output,
                "analyses={} irreducible={} levels(group/wave/divergent)={:?}",
                self.analyses, self.irreducible, self.levels
            );
            let _ = writeln!(
                output,
                "| routine | claim | shaders | evaluations | compared | both | neither | legacy-only (roots) | temporal | new-only (roots/propagated) | new-only at every use |"
            );
            let _ = writeln!(output, "|---|---|---|---|---|---|---|---|---|---|---|");
            for (name, r) in &self.rows {
                let roots: u64 = r.new_only_roots.values().sum();
                let _ = writeln!(
                    output,
                    "| {name} | {:?} | {} | {} | {} | {} | {} | {} ({}) | {} | {} ({}/{}) | {} |",
                    r.level.unwrap_or(Level::Group),
                    r.shaders,
                    r.evaluations,
                    r.compared,
                    r.both,
                    r.neither,
                    r.legacy_only,
                    r.legacy_only_roots,
                    r.temporal,
                    r.new_only,
                    roots,
                    r.new_only_propagated,
                    r.new_only_everywhere
                );
            }
            for (name, r) in &self.rows {
                let _ = writeln!(output, "\n## {name}");
                let _ = writeln!(output, "new-only root families: {:?}", r.new_only_roots);
                let _ = writeln!(
                    output,
                    "legacy-only root causes: {:?}",
                    r.legacy_only_causes
                );
                for (cause, list) in &r.legacy_cause_examples {
                    for item in list {
                        let _ = writeln!(output, "LEGACY-ROOT [{cause}] {item}");
                    }
                }
                if r.unreached_claims > 0 {
                    let _ = writeln!(
                        output,
                        "claims on unreached values (excluded): {}",
                        r.unreached_claims
                    );
                }
                for legacy_example in &r.legacy_examples {
                    let _ = writeln!(output, "LEGACY-ONLY {legacy_example}");
                }
                for temporal_example in r.temporal_examples.iter().take(50) {
                    let _ = writeln!(output, "TEMPORAL {temporal_example}");
                }
                let mut picked = 0;
                let mut round = 0;
                while picked < 50 {
                    let mut any = false;
                    for (family, list) in &r.new_examples {
                        if let Some(e) = list.get(round) {
                            any = true;
                            if picked < 50 {
                                let _ = writeln!(output, "NEW-ONLY [{family}] {e}");
                                picked += 1;
                            }
                        }
                    }
                    if !any {
                        break;
                    }
                    round += 1;
                }
            }
            output
        }
    }

    fn valued(m: &Module, i: usize) -> bool {
        !matches!(m.types[m.insts[i].ty.0 as usize], TypeDef::Void)
            && !matches!(m.insts[i].op, Op::Store(..))
    }

    fn operands(module: &Module, number: usize) -> Vec<usize> {
        let mut output = Vec::new();
        for_each_operand(&module.insts[number].op, |v| {
            if let V::Inst(instruction) = v {
                output.push(instruction as usize);
            }
        });
        output
    }

    fn describe(module: &Module, number: usize) -> String {
        match &module.insts[number].op {
            Op::Call(f, arguments) => format!(
                "%{number} = call {}{:?}",
                module.funcs[*f as usize].name, arguments
            ),
            operation => format!("%{number} = {operation:?}"),
        }
    }

    fn family(m: &Module, uniform_analysis: &UniformAnalysis, number: usize) -> String {
        let operation = &m.insts[number].op;
        let mut name = match operation {
            Op::Phi(incoming) => {
                let b = uniform_analysis.owner[number];
                let first = incoming.first().map(|item| item.0);
                if incoming
                    .iter()
                    .all(|this_incoming| Some(this_incoming.0) == first)
                {
                    "phi.same".to_string()
                } else {
                    match uniform_analysis.header_exit(b) {
                        Some(Level::Group) => "phi.header".to_string(),
                        Some(_) => "phi.header.divergent-exit".to_string(),
                        None => "phi.join".to_string(),
                    }
                }
            }
            Op::Call(f, arguments) => {
                let full = m.funcs[*f as usize].name.as_str();
                let short = full.strip_prefix("dx.op.").unwrap_or(full);
                let fam = short.split('.').next().unwrap_or(short);
                if fam == "rawBufferLoad" {
                    let category = if uniform_analysis.table_load(m, arguments) {
                        "table"
                    } else if uniform_analysis.store_free {
                        "store-free"
                    } else if arguments
                        .get(1)
                        .is_some_and(|&argument| m.is_uav_handle(argument))
                    {
                        "uav"
                    } else {
                        "srv"
                    };
                    format!("rawBufferLoad.{category}")
                } else {
                    fam.to_string()
                }
            }
            Op::Load(load) if m.is_const_global_ptr(*load) => "load.const".to_string(),
            Op::Load(_) => "load.lds".to_string(),
            Op::Select(_, t, f) if t == f => "select.same".to_string(),
            Op::Select(_, t, f)
                if rlf_source(m, *t) == Some(*f) || rlf_source(m, *f) == Some(*t) =>
            {
                "select.rlf".to_string()
            }
            Op::Select(..) => "select".to_string(),
            Op::Bin(..) => "bin".to_string(),
            Op::Cast(..) => "cast".to_string(),
            Op::Cmp(..) => "cmp".to_string(),
            Op::Extract(..) => "extract".to_string(),
            Op::Gep(..) => "gep".to_string(),
            _ => "other".to_string(),
        };
        let mut undef = false;
        let mut global = false;
        for_each_operand(operation, |v| match v {
            V::Const(c) if matches!(m.consts[c as usize].1, Const::Undef) => undef = true,
            V::Global(_) => global = true,
            _ => {}
        });
        if undef {
            name.push_str("+undef");
        }
        if global {
            name.push_str("+global");
        }
        name
    }

    fn cause(
        module: &Module,
        uniform_analysis: &UniformAnalysis,
        number: usize,
        level: Level,
        claims: &[bool],
    ) -> (String, String) {
        let b = uniform_analysis.owner[number];
        let op = &module.insts[number].op;
        let mut temporal = None;
        for_each_operand(op, |v| {
            if temporal.is_none()
                && uniform_analysis.defined_level(v) <= level
                && uniform_analysis.at(v, b) > level
            {
                temporal = Some(v);
            }
        });
        if let Some(V::Inst(instruction)) = temporal {
            let k = instruction as usize;
            let source = vary_source(module, uniform_analysis, k);
            let mut category = format!(
                "{}:{}",
                if matches!(op, Op::Phi(_)) {
                    "phi.temporal-incoming"
                } else {
                    "temporal-operand"
                },
                family(module, uniform_analysis, source)
            );
            if let Op::Call(..) = &module.insts[source].op
                && category.contains("rawBufferLoad")
            {
                let home = uniform_analysis.owner[source];
                let mut varies = false;
                for_each_operand(&module.insts[source].op, |v| {
                    if let V::Inst(this_instruction) = v
                        && uniform_analysis.owner[this_instruction as usize] != usize::MAX
                        && uniform_analysis
                            .lift(uniform_analysis.vary[this_instruction as usize], home)
                            .is_some_and(|value| !uniform_analysis.cycles[value].member[b])
                    {
                        varies = true;
                    }
                });
                category.push_str(if varies {
                    ":address-varies"
                } else {
                    ":address-steady"
                });
            }
            let mut via = format!(
                " [via %{k} in b{} def {:?} at use {:?}: {}",
                uniform_analysis.owner[k],
                uniform_analysis.defined_level(V::Inst(k as u32)),
                uniform_analysis.at(V::Inst(k as u32), b),
                describe(module, k)
            );
            for_each_operand(&module.insts[k].op, |v| {
                if let V::Inst(this_instruction) = v {
                    let o = this_instruction as usize;
                    let _ = write!(
                        via,
                        " | %{o} b{} {:?}: {}",
                        uniform_analysis.owner[o],
                        uniform_analysis.defined_level(v),
                        describe(module, o)
                    );
                }
            });
            let mut cycle = uniform_analysis.innermost[uniform_analysis.owner[k]];
            while let Some(this_cycle) = cycle {
                let cy = &uniform_analysis.cycles[this_cycle];
                if cy.member[b] {
                    break;
                }
                let _ = write!(
                    via,
                    " | loop b{} depth {} exit {:?}",
                    cy.header,
                    cy.depth,
                    uniform_analysis.map(uniform_analysis.exit_level[this_cycle])
                );
                cycle = cy.parent;
            }
            let _ = write!(via, " | varies at %{source}: {}", describe(module, source));
            via.push(']');
            return (category, via);
        }
        if matches!(op, Op::Phi(_)) && uniform_analysis.map(uniform_analysis.join_level[b]) > level
        {
            let mut category = match uniform_analysis.header_exit(b) {
                Some(_) => "phi.header-join",
                None => "phi.join",
            }
            .to_string();
            let mut via = format!(
                " [join {:?}",
                uniform_analysis.map(uniform_analysis.join_level[b])
            );
            let mut on_claim = false;
            for &item in &uniform_analysis.order {
                let Some(super::super::Term::CondBr(c, t, f)) = module.blocks[item].term else {
                    continue;
                };
                if t == f || uniform_analysis.at(c, item) <= level {
                    continue;
                }
                if uniform_analysis
                    .spread(module, super::Fork::Branch(item))
                    .joins
                    .contains(&b)
                {
                    let legacy = match c {
                        V::Inst(instruction) => {
                            claims.get(instruction as usize).copied().unwrap_or(false)
                        }
                        _ => true,
                    };
                    let contents = match c {
                        V::Inst(instruction) => describe(module, instruction as usize),
                        another => format!("{another:?}"),
                    };
                    on_claim |= legacy;
                    let _ = write!(
                        via,
                        " | fork b{item} cond {:?} legacy {legacy}: {contents}",
                        uniform_analysis.at(c, item)
                    );
                }
            }
            for (index, cy) in uniform_analysis.cycles.iter().enumerate() {
                if uniform_analysis.map(uniform_analysis.exit_level[index]) > level
                    && uniform_analysis
                        .spread(module, super::Fork::Exit(index))
                        .joins
                        .contains(&b)
                {
                    let _ = write!(
                        via,
                        " | exits of loop b{} {:?}",
                        cy.header,
                        uniform_analysis.map(uniform_analysis.exit_level[index])
                    );
                }
            }
            if on_claim {
                category.push_str(":fork-on-legacy-claim");
            }
            via.push(']');
            return (category, via);
        }
        let mut visited = Vec::new();
        for_each_operand(op, |v| {
            if let V::Inst(instruction) = v {
                visited.push(format!(
                    "%{instruction}:{:?}",
                    uniform_analysis.defined_level(v)
                ));
            }
        });
        (
            format!("rule:{}", family(module, uniform_analysis, number)),
            format!(
                " [new {:?}; operands {}]",
                uniform_analysis.defined_level(V::Inst(number as u32)),
                visited.join(" ")
            ),
        )
    }

    fn vary_source(
        module: &Module,
        uniform_analysis: &UniformAnalysis,
        mut number: usize,
    ) -> usize {
        loop {
            let b = uniform_analysis.owner[number];
            if b == usize::MAX || !uniform_analysis.steady(module, number as u32, b) {
                return number;
            }
            let Some(target) = uniform_analysis.vary[number] else {
                return number;
            };
            let mut following = None;
            for_each_operand(&module.insts[number].op, |v| {
                if let V::Inst(instruction) = v
                    && following.is_none()
                    && uniform_analysis.owner[instruction as usize] != usize::MAX
                    && uniform_analysis.lift(uniform_analysis.vary[instruction as usize], b)
                        == Some(target)
                {
                    following = Some(instruction as usize);
                }
            });
            match following {
                Some(this_following) => number = this_following,
                None => return number,
            }
        }
    }

    fn with_tally(callback: impl FnOnce(&mut Tally)) {
        SINK.with(|s| {
            if let Some(t) = s.borrow_mut().as_mut() {
                callback(t);
            }
        });
    }

    fn row_of<'a>(tally: &'a mut Tally, name: &str, level: Level) -> &'a mut Row {
        let shader = tally.shader.clone();
        let table_row = tally.rows.entry(name.to_string()).or_default();
        table_row.level = Some(level);
        table_row.evaluations += 1;
        if table_row.seen_in.as_deref() != Some(shader.as_str()) {
            table_row.seen_in = Some(shader);
            table_row.shaders += 1;
        }
        table_row
    }

    fn note_analysis(tally: &mut Tally, module: &Module, uniform_analysis: &UniformAnalysis) {
        tally.analyses += 1;
        if !uniform_analysis.reducible() {
            tally.irreducible += 1;
        }
        for index in 0..module.insts.len() {
            if valued(module, index) && uniform_analysis.reached(V::Inst(index as u32)) {
                tally.levels[uniform_analysis.defined_level(V::Inst(index as u32)) as usize] += 1;
            }
        }
    }

    pub(in crate::emit::bitcode) fn values(
        module: &Module,
        scope: Scope,
        table_rows: &[(&str, Level, &[bool])],
    ) {
        if !armed() {
            return;
        }
        let uniform_analysis = UniformAnalysis::new(module, scope);
        with_tally(|t| {
            note_analysis(t, module, &uniform_analysis);
            let shader = t.shader.clone();
            for &(name, level, claims) in table_rows {
                let table_row = row_of(t, name, level);
                let instruction_count = module.insts.len();
                let mut legacy_only = vec![false; instruction_count];
                let mut new_only = vec![false; instruction_count];
                for index in 0..instruction_count {
                    if !valued(module, index) {
                        continue;
                    }
                    let v = V::Inst(index as u32);
                    let legacy = claims.get(index).copied().unwrap_or(false);
                    if !uniform_analysis.reached(v) {
                        table_row.unreached_claims += u64::from(legacy);
                        continue;
                    }
                    let updated = uniform_analysis.defined_level(v) <= level;
                    table_row.compared += 1;
                    match (legacy, updated) {
                        (true, true) => table_row.both += 1,
                        (false, false) => table_row.neither += 1,
                        (true, false) => {
                            table_row.legacy_only += 1;
                            legacy_only[index] = true;
                        }
                        (false, true) => {
                            table_row.new_only += 1;
                            table_row.new_only_everywhere +=
                                u64::from(uniform_analysis.level(v) <= level);
                            new_only[index] = true;
                        }
                    }
                    if legacy && updated && uniform_analysis.level(v) > level {
                        table_row.temporal += 1;
                        let e = format!(
                            "{shader} b{} {} [def {:?}, all-uses {:?}]",
                            uniform_analysis.owner[index],
                            describe(module, index),
                            uniform_analysis.defined_level(v),
                            uniform_analysis.level(v)
                        );
                        push_unique(&mut table_row.temporal_examples, LEGACY_EXAMPLES, e);
                    }
                }
                for index in 0..instruction_count {
                    if legacy_only[index] {
                        let root = !operands(module, index)
                            .iter()
                            .any(|&item| legacy_only[item]);
                        table_row.legacy_only_roots += u64::from(root);
                        let mut reason = String::from("-");
                        if root {
                            let (w, via) = cause(module, &uniform_analysis, index, level, claims);
                            reason = w.clone();
                            *table_row.legacy_only_causes.entry(w.clone()).or_default() += 1;
                            let e = format!(
                                "{shader} b{} {}{via}",
                                uniform_analysis.owner[index],
                                describe(module, index)
                            );
                            push_unique(
                                table_row.legacy_cause_examples.entry(w).or_default(),
                                FAMILY_EXAMPLES,
                                e,
                            );
                        }
                        table_row.legacy_all.push(format!(
                            "{shader}\tb{}\t%{index}\t{}\t{}\t{reason}\t{}",
                            uniform_analysis.owner[index],
                            family(module, &uniform_analysis, index),
                            if root { "root" } else { "propagated" },
                            describe(module, index)
                        ));
                        let e = format!(
                            "{shader} b{} {} [{} new {:?}]",
                            uniform_analysis.owner[index],
                            describe(module, index),
                            if root { "root" } else { "propagated" },
                            uniform_analysis.defined_level(V::Inst(index as u32))
                        );
                        push_unique(&mut table_row.legacy_examples, LEGACY_EXAMPLES, e);
                    }
                    if new_only[index] {
                        if operands(module, index).iter().any(|&item| new_only[item]) {
                            table_row.new_only_propagated += 1;
                            continue;
                        }
                        let fam = family(module, &uniform_analysis, index);
                        *table_row.new_only_roots.entry(fam.clone()).or_default() += 1;
                        let e = format!(
                            "{shader} b{} {} [new {:?}]",
                            uniform_analysis.owner[index],
                            describe(module, index),
                            uniform_analysis.defined_level(V::Inst(index as u32))
                        );
                        push_unique(
                            table_row.new_examples.entry(fam).or_default(),
                            FAMILY_EXAMPLES,
                            e,
                        );
                    }
                }
            }
        });
    }

    pub(in crate::emit::bitcode) fn sites(
        module: &Module,
        scope: Scope,
        name: &str,
        level: Level,
        sites: &[(V, usize, bool)],
    ) {
        if !armed() {
            return;
        }
        let uniform_analysis = UniformAnalysis::new(module, scope);
        with_tally(|t| {
            let shader = t.shader.clone();
            let table_row = row_of(t, name, level);
            for &(item, this_item, legacy) in sites {
                if !uniform_analysis.reached(item)
                    || uniform_analysis
                        .rank
                        .get(this_item)
                        .is_none_or(|&value| value == usize::MAX)
                {
                    table_row.unreached_claims += u64::from(legacy);
                    continue;
                }
                let updated = uniform_analysis.at(item, this_item) <= level;
                table_row.compared += 1;
                let contents = match item {
                    V::Inst(instruction) => describe(module, instruction as usize),
                    another => format!("{another:?}"),
                };
                match (legacy, updated) {
                    (true, true) => table_row.both += 1,
                    (false, false) => table_row.neither += 1,
                    (true, false) => {
                        table_row.legacy_only += 1;
                        table_row.legacy_only_roots += 1;
                        let e = format!(
                            "{shader} use b{this_item} {contents} [new {:?}]",
                            uniform_analysis.at(item, this_item)
                        );
                        push_unique(&mut table_row.legacy_examples, LEGACY_EXAMPLES, e);
                        table_row.legacy_all.push(format!(
                            "{shader}\tuse b{this_item}\t{item:?}\tsite\troot\t-\t{contents}"
                        ));
                    }
                    (false, true) => {
                        table_row.new_only += 1;
                        table_row.new_only_everywhere += 1;
                        let fam = match item {
                            V::Inst(instruction) => {
                                family(module, &uniform_analysis, instruction as usize)
                            }
                            _ => "constant".to_string(),
                        };
                        *table_row.new_only_roots.entry(fam.clone()).or_default() += 1;
                        let e = format!(
                            "{shader} use b{this_item} {contents} [new {:?}]",
                            uniform_analysis.at(item, this_item)
                        );
                        push_unique(
                            table_row.new_examples.entry(fam).or_default(),
                            FAMILY_EXAMPLES,
                            e,
                        );
                    }
                }
            }
        });
    }

    pub(in crate::emit::bitcode) fn static_uniform(
        module: &Module,
        name: &str,
        depth: u32,
        random_seed: &[Option<bool>],
    ) {
        if !armed() {
            return;
        }
        let mut memo = random_seed.to_vec();
        memo.resize(module.insts.len(), None);
        let reached = module.reached();
        let mut claims = vec![false; module.insts.len()];
        for (index, block) in module.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &item in block.phis.iter().chain(&block.body) {
                claims[item as usize] = uniform(module, V::Inst(item), &mut memo, depth);
            }
        }
        values(
            module,
            Scope::plain(),
            &[(name, Level::Group, claims.as_slice())],
        );
    }

    pub(in crate::emit::bitcode) fn fold(module: &Module, uni: &[bool], local: &[u32]) {
        if !armed() {
            return;
        }
        let mut claims = uni.to_vec();
        claims.resize(module.insts.len(), false);
        for &item in local {
            claims[item as usize] = true;
        }
        values(
            module,
            Scope::plain(),
            &[("fold_uniform_wave_reads", Level::Wave, claims.as_slice())],
        );
    }

    pub(in crate::emit::bitcode) fn d2(
        module: &Module,
        context: &super::OptContext,
        group: &[bool],
        wave: &[bool],
    ) {
        values(
            module,
            Scope::of_context(context),
            &[
                ("d2.uniformity.group", Level::Group, group),
                ("d2.uniformity.wave", Level::Wave, wave),
            ],
        );
    }

    pub(in crate::emit::bitcode) fn lds_preload(module: &Module, claims: &[bool]) {
        values(
            module,
            Scope::tables(),
            &[("lds_preload", Level::Group, claims)],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Bin, Ty, pred};
    use super::*;

    fn module() -> Module {
        let mut this_module = Module::default();
        let void = this_module.void();
        let fty = this_module.func_ty(void, vec![]);
        this_module.ptr(fty);
        this_module.function("main", fty, None, true);
        this_module
    }

    fn dx(
        module: &mut Module,
        number: usize,
        name: &str,
        result: Ty,
        opcode: u32,
        arguments: &[V],
    ) -> V {
        let i32t = module.int(32);
        let mut parameters = vec![i32t];
        parameters.extend(arguments.iter().map(|&argument| module.type_of(argument)));
        let fty = module.func_ty(result, parameters);
        let function_result = module.function(name, fty, Some(Attr::ReadNone), false);
        let mut everything = vec![module.i32(opcode)];
        everything.extend_from_slice(arguments);
        module.call(number, function_result, everything)
    }

    fn thread(module: &mut Module, number: usize) -> V {
        let i32t = module.int(32);
        let zero = module.i32(0);
        dx(module, number, "dx.op.threadId.i32", i32t, 93, &[zero])
    }

    fn group(module: &mut Module, number: usize) -> V {
        let i32t = module.int(32);
        let zero = module.i32(0);
        dx(module, number, "dx.op.groupId.i32", i32t, 94, &[zero])
    }

    fn first_lane(module: &mut Module, number: usize, v: V) -> V {
        let i32t = module.int(32);
        dx(
            module,
            number,
            "dx.op.waveReadLaneFirst.i32",
            i32t,
            118,
            &[v],
        )
    }

    fn analyse(module: &Module) -> UniformAnalysis {
        UniformAnalysis::new(module, Scope::tables())
    }

    struct Counted {
        m: Module,
        counter: V,
        exit: usize,
        latch: usize,
        bound: V,
    }

    fn counted_loop(divergent_exit: bool, divergent_step: bool) -> Counted {
        let mut module_result = module();
        let i32t = module_result.int(32);
        let record = module_result.new_block();
        let header = module_result.new_block();
        let latch = module_result.new_block();
        let exit = module_result.new_block();
        let group_result = group(&mut module_result, record);
        let thread_id = thread(&mut module_result, record);
        module_result.terminate(record, Term::Br(header));
        let counter = module_result.phi(header, i32t);
        let bound = if divergent_exit {
            thread_id
        } else {
            group_result
        };
        let cmp_result = module_result.cmp(header, pred::IULT, counter, bound);
        module_result.terminate(header, Term::CondBr(cmp_result, latch, exit));
        let step = if divergent_step {
            thread_id
        } else {
            module_result.i32(1)
        };
        let following = module_result.bin(latch, Bin::Add, counter, step);
        module_result.terminate(latch, Term::Br(header));
        module_result.terminate(exit, Term::Ret);
        let zero = module_result.i32(0);
        module_result.set_phi(counter, vec![(zero, record), (following, latch)]);
        Counted {
            m: module_result,
            counter,
            exit,
            latch,
            bound,
        }
    }

    #[test]
    fn loop_carried_uniform_counter() {
        let uniform = counted_loop(false, false);
        let ua = analyse(&uniform.m);
        assert_eq!(ua.defined_level(uniform.counter), Level::Group);
        assert_eq!(ua.level(uniform.counter), Level::Group);
        assert_eq!(ua.level(uniform.bound), Level::Group);
        assert!(ua.is_group(uniform.counter));

        let divergent_exit = counted_loop(true, false);
        let ua = analyse(&divergent_exit.m);
        assert_eq!(ua.defined_level(divergent_exit.counter), Level::Group);
        assert_eq!(
            ua.at(divergent_exit.counter, divergent_exit.latch),
            Level::Group
        );

        let stepped = counted_loop(false, true);
        let ua = analyse(&stepped.m);
        assert_eq!(ua.defined_level(stepped.counter), Level::Divergent);
    }

    fn diamond(condition: impl FnOnce(&mut Module, usize) -> V) -> (Module, V, V, V) {
        let mut module_result = module();
        let i32t = module_result.int(32);
        let record = module_result.new_block();
        let left = module_result.new_block();
        let right = module_result.new_block();
        let join = module_result.new_block();
        let group_result = group(&mut module_result, record);
        let condition_result = condition(&mut module_result, record);
        module_result.terminate(record, Term::CondBr(condition_result, left, right));
        module_result.terminate(left, Term::Br(join));
        module_result.terminate(right, Term::Br(join));
        let picked = module_result.phi(join, i32t);
        let same = module_result.phi(join, i32t);
        let single = module_result.i32(1);
        let two = module_result.i32(2);
        module_result.set_phi(picked, vec![(single, left), (two, right)]);
        module_result.set_phi(same, vec![(group_result, left), (group_result, right)]);
        module_result.terminate(join, Term::Ret);
        (module_result, picked, same, condition_result)
    }

    #[test]
    fn divergent_branch_phi() {
        let (m, picked, same, _) = diamond(|m, b| {
            let thread_id = thread(m, b);
            let zero = m.i32(0);
            m.cmp(b, pred::EQ, thread_id, zero)
        });
        let ua = analyse(&m);
        assert_eq!(ua.defined_level(picked), Level::Divergent);
        assert_eq!(ua.defined_level(same), Level::Group);

        let (m, picked, _, c) = diamond(|m, b| {
            let thread_id = thread(m, b);
            let first = first_lane(m, b, thread_id);
            let zero = m.i32(0);
            m.cmp(b, pred::EQ, first, zero)
        });
        let ua = analyse(&m);
        assert_eq!(ua.defined_level(c), Level::Wave);
        assert_eq!(ua.defined_level(picked), Level::Wave);

        let (m, picked, same, _) = diamond(|m, b| {
            let group_result = group(m, b);
            let zero = m.i32(0);
            m.cmp(b, pred::EQ, group_result, zero)
        });
        let ua = analyse(&m);
        assert_eq!(ua.defined_level(picked), Level::Group);
        assert_eq!(ua.defined_level(same), Level::Group);
    }

    #[test]
    fn temporal_divergence_at_loop_exit() {
        for divergent in [true, false] {
            let Counted {
                mut m,
                counter,
                exit,
                ..
            } = counted_loop(divergent, false);
            let i32t = m.int(32);
            let header = 1;
            let group_result = group(&mut m, header);
            let five = m.i32(5);
            let fixed = m.bin(header, Bin::Add, group_result, five);
            let lcssa = m.phi(exit, i32t);
            m.set_phi(lcssa, vec![(counter, header)]);
            let later = m.bin(exit, Bin::Add, counter, five);
            let retained = m.bin(exit, Bin::Add, fixed, five);
            let ua = analyse(&m);
            let outside = if divergent {
                Level::Divergent
            } else {
                Level::Group
            };
            assert_eq!(ua.defined_level(counter), Level::Group);
            assert_eq!(ua.at(counter, header), Level::Group);
            assert!(ua.is_group_at(counter, header));
            assert_eq!(ua.at(counter, exit), outside);
            assert_eq!(ua.level(counter), outside);
            assert_eq!(ua.defined_level(lcssa), outside);
            assert_eq!(ua.defined_level(later), outside);
            assert_eq!(ua.defined_level(retained), Level::Group);
            assert_eq!(ua.level(fixed), Level::Group);
        }
    }

    #[test]
    fn wave_op_inside_loop_versus_after_it() {
        for divergent in [true, false] {
            let Counted {
                mut m,
                counter,
                exit,
                latch,
                ..
            } = counted_loop(divergent, false);
            let header = 1;
            let thread_id = thread(&mut m, header);
            let inside = first_lane(&mut m, header, thread_id);
            let group_result = group(&mut m, 0);
            let invariant = first_lane(&mut m, header, group_result);
            let carried = first_lane(&mut m, header, counter);
            let single = m.i32(1);
            let consumed = m.bin(latch, Bin::Add, inside, single);
            let later = first_lane(&mut m, exit, thread_id);
            let mixed = m.bin(exit, Bin::Add, inside, later);
            let ua = analyse(&m);
            let outside = if divergent {
                Level::Divergent
            } else {
                Level::Wave
            };
            assert_eq!(ua.defined_level(inside), Level::Wave);
            assert_eq!(ua.at(inside, latch), Level::Wave);
            assert_eq!(ua.defined_level(consumed), Level::Wave);
            assert_eq!(ua.at(inside, exit), outside);
            assert_eq!(ua.defined_level(later), Level::Wave);
            assert_eq!(ua.defined_level(mixed), outside);
            assert_eq!(ua.level(inside), outside);
            assert!(ua.is_wave_at(inside, latch));
            assert_eq!(ua.is_wave(inside), !divergent);
            assert_eq!(ua.defined_level(invariant), Level::Group);
            assert_eq!(ua.at(invariant, exit), Level::Group);
            assert_eq!(ua.defined_level(carried), Level::Group);
            let carried_outside = if divergent {
                Level::Divergent
            } else {
                Level::Group
            };
            assert_eq!(ua.at(carried, exit), carried_outside);
        }
    }

    fn bind_table(module: &mut Module, number: usize, register: u32) -> V {
        use crate::emit::shader::ROOT_CBV_SPACE;
        let i32t = module.int(32);
        let i8t = module.int(8);
        let handle_ty = module.named_struct("dx.types.Handle", vec![]);
        let bind_ty = module.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = module.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let lower = module.i32(register);
        let space = module.i32(ROOT_CBV_SPACE);
        let class = module.i8(0);
        let bind = module.aggregate(bind_ty, &[lower, lower, space, class]);
        let zero = module.i32(0);
        let no = module.bool(false);
        let raw_value = dx(
            module,
            number,
            "dx.op.createHandleFromBinding",
            handle_ty,
            217,
            &[bind, zero, no],
        );
        let category = module.i32(11);
        let props = module.aggregate(props_ty, &[category, zero]);
        dx(
            module,
            number,
            "dx.op.annotateHandle",
            handle_ty,
            216,
            &[raw_value, props],
        )
    }

    fn raw_load(module: &mut Module, number: usize, raw_handle: V, index: V) -> V {
        let i32t = module.int(32);
        let undef = module.undef(i32t);
        let bit_mask = module.i8(1);
        let alignment = module.i32(4);
        let result = module.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        dx(
            module,
            number,
            "dx.op.rawBufferLoad.i32",
            result,
            139,
            &[raw_handle, index, undef, bit_mask, alignment],
        )
    }

    fn raw_store(module: &mut Module, number: usize, raw_handle: V, index: V, load: V) {
        let i32t = module.int(32);
        let void = module.void();
        let undef = module.undef(i32t);
        let data_word = module.extract(number, load, 0);
        dx(
            module,
            number,
            "dx.op.rawBufferStore.i32",
            void,
            140,
            &[raw_handle, index, undef, data_word],
        );
    }

    fn table_module(register: u32) -> (Module, V) {
        let mut module_result = module();
        let block = module_result.new_block();
        let raw_handle = bind_table(&mut module_result, block, register);
        let index = group(&mut module_result, block);
        let load = raw_load(&mut module_result, block, raw_handle, index);
        raw_store(&mut module_result, block, raw_handle, index, load);
        module_result.terminate(block, Term::Ret);
        (module_result, load)
    }

    #[test]
    fn slot_table_load_gated_by_its_flag() {
        use crate::emit::shader::SLOT_TABLES;
        use crate::emit::with_e3_uniform_viewid;
        let (m, load) = table_module(SLOT_TABLES as u32);
        let legacy = |enabled: bool| {
            with_e3_uniform_viewid(enabled, || {
                let mut memo = vec![None; m.insts.len()];
                super::super::uniformity::uniform(&m, load, &mut memo, 16)
            })
        };
        let plain = |enabled: bool| {
            with_e3_uniform_viewid(enabled, || {
                UniformAnalysis::new(&m, Scope::plain()).defined_level(load)
            })
        };
        assert!(!legacy(false));
        assert!(legacy(true));
        assert_eq!(plain(false), Level::Wave);
        assert_eq!(plain(true), Level::Group);
        assert_eq!(analyse(&m).defined_level(load), Level::Group);

        let (m, load) = table_module(SLOT_TABLES as u32 + 7);
        for enabled in [false, true] {
            assert_eq!(
                with_e3_uniform_viewid(enabled, || UniformAnalysis::new(&m, Scope::plain())
                    .defined_level(load)),
                Level::Wave
            );
        }
    }

    #[test]
    fn table_load_stays_steady_across_a_divergent_exit_with_its_flag_off() {
        use crate::emit::shader::SLOT_TABLES;
        use crate::emit::with_e3_uniform_viewid;
        for (register, outside) in [
            (SLOT_TABLES as u32, Level::Wave),
            (SLOT_TABLES as u32 + 7, Level::Divergent),
        ] {
            let Counted { mut m, exit, .. } = counted_loop(true, false);
            let header = 1;
            let raw_handle = bind_table(&mut m, 0, register);
            let index = group(&mut m, 0);
            let load = raw_load(&mut m, header, raw_handle, index);
            raw_store(&mut m, exit, raw_handle, index, load);
            let ua = with_e3_uniform_viewid(false, || UniformAnalysis::new(&m, Scope::plain()));
            assert_eq!(ua.defined_level(load), Level::Wave);
            assert_eq!(ua.at(load, exit), outside);
        }
    }

    #[test]
    fn single_wave_group_maps_wave_to_group() {
        let mut module_result = module();
        let block = module_result.new_block();
        let thread_id = thread(&mut module_result, block);
        let first = first_lane(&mut module_result, block, thread_id);
        module_result.terminate(block, Term::Ret);
        let narrow = Scope {
            host_tables: true,
            wave_is_group: true,
        };
        assert_eq!(
            UniformAnalysis::new(&module_result, narrow).level(first),
            Level::Group
        );
        assert_eq!(analyse(&module_result).level(first), Level::Wave);
        assert_eq!(
            UniformAnalysis::new(&module_result, narrow).level(thread_id),
            Level::Divergent
        );
    }

    #[test]
    fn select_between_value_and_its_first_lane() {
        let mut module_result = module();
        let block = module_result.new_block();
        let thread_id = thread(&mut module_result, block);
        let group_result = group(&mut module_result, block);
        let zero = module_result.i32(0);
        let cmp_result = module_result.cmp(block, pred::EQ, thread_id, zero);
        let g_first = first_lane(&mut module_result, block, group_result);
        let retained = module_result.select(block, cmp_result, group_result, g_first);
        let t_first = first_lane(&mut module_result, block, thread_id);
        let mixed = module_result.select(block, cmp_result, thread_id, t_first);
        let plain = module_result.select(block, cmp_result, group_result, zero);
        module_result.terminate(block, Term::Ret);
        let ua = analyse(&module_result);
        assert_eq!(ua.level(retained), Level::Group);
        assert_eq!(ua.level(mixed), Level::Divergent);
        assert_eq!(ua.level(plain), Level::Divergent);
    }

    #[test]
    fn irreducible_cycles_fall_back_to_divergent_phis() {
        let mut module_result = module();
        let i32t = module_result.int(32);
        let record = module_result.new_block();
        let block = module_result.new_block();
        let this_block = module_result.new_block();
        let exit = module_result.new_block();
        let group_result = group(&mut module_result, record);
        let zero = module_result.i32(0);
        let cmp_result = module_result.cmp(record, pred::EQ, group_result, zero);
        module_result.terminate(record, Term::CondBr(cmp_result, block, this_block));
        let phi_result = module_result.phi(block, i32t);
        module_result.terminate(block, Term::CondBr(cmp_result, this_block, exit));
        module_result.terminate(this_block, Term::Br(block));
        module_result.set_phi(phi_result, vec![(zero, record), (group_result, this_block)]);
        let running_sum = module_result.bin(exit, Bin::Add, group_result, group_result);
        module_result.terminate(exit, Term::Ret);
        let ua = analyse(&module_result);
        assert!(!ua.reducible());
        assert_eq!(ua.level(phi_result), Level::Divergent);
        assert_eq!(ua.level(running_sum), Level::Group);
    }

    #[test]
    #[ignore]
    fn corpus_oracle() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        use std::path::PathBuf;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let Ok(folder) = std::env::var("VELO_UNIFORM_ORACLE_CORPUS") else {
            return;
        };
        let path_buffer = PathBuf::from(
            std::env::var("VELO_UNIFORM_ORACLE_OUT").expect("VELO_UNIFORM_ORACLE_OUT"),
        );
        let threads: usize = std::env::var("VELO_UNIFORM_ORACLE_THREADS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(8);
        crate::emit::set_host_max_wave(32);
        crate::emit::set_host_nvidia(true);
        crate::emit::set_host_blackwell(true);
        let mut files: Vec<PathBuf> = std::fs::read_dir(&folder)
            .unwrap()
            .filter_map(|this_folder| this_folder.ok().map(|item| item.path()))
            .filter(|item| item.extension().and_then(|value| value.to_str()) == Some("dxbc"))
            .collect();
        files.sort();
        let following = AtomicUsize::new(0);
        let total = Mutex::new(oracle::Tally::default());
        let lines = Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..threads {
                std::thread::Builder::new()
                    .stack_size(256 << 20)
                    .spawn_scoped(s, || {
                        loop {
                            let add = following.fetch_add(1, Ordering::Relaxed);
                            let Some(file_path) = files.get(add) else {
                                break;
                            };
                            let stem = file_path
                                .file_stem()
                                .unwrap()
                                .to_string_lossy()
                                .into_owned();
                            let raw_bytes = std::fs::read(file_path).unwrap();
                            oracle::arm(&stem);
                            let result = catch_unwind(AssertUnwindSafe(|| {
                                crate::emit::translate(&raw_bytes)
                            }));
                            let tally = oracle::take().unwrap_or_default();
                            let text_line = match result {
                                Ok(Ok(this_result)) => format!(
                                    "{stem}\tOK\t{}\t{}",
                                    this_result.dxil.len(),
                                    blake3::hash(&this_result.dxil).to_hex()
                                ),
                                Ok(Err(error)) => format!("{stem}\tERR\t0\t{error}"),
                                Err(_) => format!("{stem}\tPANIC\t0\t-"),
                            };
                            total.lock().unwrap().merge(tally);
                            lines.lock().unwrap().push(text_line);
                        }
                    })
                    .unwrap();
            }
        });
        let mut lines = lines.into_inner().unwrap();
        lines.sort();
        std::fs::create_dir_all(&path_buffer).unwrap();
        std::fs::write(path_buffer.join("hashes.tsv"), lines.join("\n") + "\n").unwrap();
        let total = total.into_inner().unwrap();
        std::fs::write(path_buffer.join("oracle.md"), total.render()).unwrap();
        std::fs::write(path_buffer.join("legacy-only.tsv"), total.legacy_table()).unwrap();
        eprintln!("ORACLE shaders={} analyses={}", lines.len(), total.analyses);
    }
}
