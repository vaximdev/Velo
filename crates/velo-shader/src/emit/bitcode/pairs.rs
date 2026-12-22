//! Lane pairs: a module written for waves of 64 lanes, rewritten so that every thread carries
//! two of those lanes, for a host whose waves have 32.
//!
//! A console wave of 64 lanes then is one host wave: host lane `n` holds console lanes `n`
//! (the thread's first lane, "A") and `n + 32` (its second, "B"). Nothing has to cross from
//! one host wave to another, so the form needs no group barrier and no group memory for the
//! wave-wide values (a ballot is the first lanes' ballot with the second lanes' above it, a
//! reduction is the two reductions combined, a lane read picks the half). A thread group of
//! `g` console threads is declared with `g / 2` host threads.
//!
//! What the module must be: the program as the console runs it, every branch on a lane mask
//! taken by the whole wave ([`crate::structure::structure_wide`] with every such branch), so
//! that the only branches a single lane takes are the ones around a guarded instruction (a
//! store under EXEC). The rewrite then is mechanical:
//! - A value is *uniform* when every lane of the wave computes the same: constants, what is
//!   computed from uniform values alone, and the results of the wave's reductions. Everything
//!   else is *varying* and is computed twice, once per lane of the thread, as is every
//!   instruction with an effect (each lane stores for itself).
//! - A branch on a uniform condition stays: all 64 lanes go the same way. A branch on a
//!   varying condition must close a region with one way in and one join (the guarded
//!   instruction's `if`); the region is run twice in a row, once under each lane's condition,
//!   and the values joined after it are joined once per lane.
//! - The wave operations are the 64-lane wave's: see [`Pairing::wave_op`].
//!
//! Anything else (a wave operation inside a per-lane region, a lane ending the program inside
//! one, group memory, a barrier) is refused with its reason, and the program keeps its other
//! forms.

use super::opt;
use super::opt::Effect;
use crate::det::{HashMap, HashSet};
use std::collections::BTreeSet;
use std::mem;

use super::{
    Attr, Bin, Inst, Module, Op, Rmw, Term, Ty, TypeDef, V, for_each_operand, map_operands, pred,
    successors,
};

type Why = &'static str;

// `dx.op` codes.
const BARRIER: i64 = 80;
const THREAD_ID: i64 = 93;
const THREAD_ID_IN_GROUP: i64 = 95;
const FLAT_THREAD_ID: i64 = 96;
const WAVE_IS_FIRST_LANE: i64 = 110;
const WAVE_LANE_INDEX: i64 = 111;
const WAVE_LANE_COUNT: i64 = 112;
const WAVE_ANY: i64 = 113;
const WAVE_ALL: i64 = 114;
const WAVE_ALL_EQUAL: i64 = 115;
const WAVE_BALLOT: i64 = 116;
const WAVE_READ_AT: i64 = 117;
const WAVE_READ_FIRST: i64 = 118;
const WAVE_ACTIVE_OP: i64 = 119;
const WAVE_ACTIVE_BIT: i64 = 120;
const WAVE_PREFIX_OP: i64 = 121;
const QUAD_READ_AT: i64 = 122;
const QUAD_OP: i64 = 123;
const WAVE_ALL_BIT_COUNT: i64 = 135;
const WAVE_PREFIX_BIT_COUNT: i64 = 136;

const NOT_KNOWN: Why = "lane pairs: a wave or thread operation the pairing does not know";
const IN_REGION: Why = "lane pairs: a wave operation inside a per-lane branch";
const LEAVES: Why = "lane pairs: a lane leaving the program inside a per-lane branch";
const ENTERED: Why = "lane pairs: a per-lane branch entered from elsewhere";
const JOINED: Why = "lane pairs: a per-lane branch joining other paths";
const LOOPS: Why = "lane pairs: a per-lane loop";
const MEMORY: Why = "lane pairs: stack or non-shared memory write";
const BARRIER_IN_REGION: Why = "lane pairs: a barrier inside a per-lane branch";
const SHARED_IN_REGION: Why =
    "lane pairs: shared memory read and written, or written twice, inside a per-lane branch";
const GROUP_SHARED: u32 = 3;
const BALLOT_USE: Why = "lane pairs: a ballot read other than by its dwords";
const REDUCTION: Why = "lane pairs: a wave reduction the pairing does not combine";
const MALFORMED: Why = "lane pairs: the paired module is not well formed";

struct SharedSplit {
    head: usize,
    region: usize,
    join: usize,
    cuts: Vec<usize>,
    carried: Vec<u32>,
}

fn rematerialized(op: &Op) -> bool {
    matches!(
        op,
        Op::Bin(..) | Op::Cmp(..) | Op::Cast(..) | Op::Select(..) | Op::Gep(..)
    )
}

/// Immediate dominators of the graph `succ` from `root` (Cooper, Harvey and Kennedy;
/// `usize::MAX` for nodes not reached).
fn idoms(succ: &[Vec<usize>], root: usize) -> Vec<usize> {
    let n = succ.len();
    let mut visited = vec![false; n];
    let mut post = Vec::new();
    let mut stack = vec![(root, 0usize)];
    visited[root] = true;
    while let Some(top) = stack.last_mut() {
        let (b, k) = *top;
        top.1 += 1;
        match succ[b].get(k) {
            Some(&s) if !visited[s] => {
                visited[s] = true;
                stack.push((s, 0));
            }
            Some(_) => {}
            None => {
                post.push(b);
                stack.pop();
            }
        }
    }
    post.reverse();
    let rpo = post;
    let mut order = vec![usize::MAX; n];
    for (index, &b) in rpo.iter().enumerate() {
        order[b] = index;
    }
    let mut predicates = vec![Vec::new(); n];
    for &item in &rpo {
        for &this_item in &succ[item] {
            predicates[this_item].push(item);
        }
    }
    let mut idom = vec![usize::MAX; n];
    idom[root] = root;
    let mut modified = true;
    while modified {
        modified = false;
        for &item in rpo.iter().skip(1) {
            let mut maximum = usize::MAX;
            for &this_item in &predicates[item] {
                if idom[this_item] == usize::MAX {
                    continue;
                }
                maximum = if maximum == usize::MAX {
                    this_item
                } else {
                    let (mut x, mut y) = (this_item, maximum);
                    while x != y {
                        while order[x] > order[y] {
                            x = idom[x];
                        }
                        while order[y] > order[x] {
                            y = idom[y];
                        }
                    }
                    x
                };
            }
            if maximum != idom[item] {
                idom[item] = maximum;
                modified = true;
            }
        }
    }
    idom
}

struct Pairing<'m> {
    m: &'m mut Module,
    /// Per instruction of the module as it came: whether its value differs between lanes.
    var: Vec<bool>,
    /// Per block: the block whose per-lane branch opens the region holding it.
    head: Vec<Option<usize>>,
    /// Per such opening block: where its region joins.
    join: HashMap<usize, usize>,
    /// The joins.
    joins: HashSet<usize>,
    /// The two lanes' values of an instruction, where they are not the instruction itself.
    map: HashMap<u32, [V; 2]>,
    /// The ballots of the first and of the second lanes, by the 64-lane ballot.
    ballots: HashMap<u32, [V; 2]>,
    /// Phis whose operands are named when every block is done: (phi, lane).
    later: Vec<(u32, usize)>,
    /// The console lane and the console thread index of the thread's two lanes.
    lane: [V; 2],
    flat: [V; 2],
}

impl Module {
    /// The `dx.op` code of instruction `i`, if it is such a call.
    pub(super) fn dx_code(&self, number: u32) -> Option<i64> {
        match &self.insts[number as usize].op {
            Op::Call(f, arguments) if self.funcs[*f as usize].name.starts_with("dx.op.") => {
                arguments
                    .first()
                    .and_then(|&argument| self.int_value(argument))
            }
            _ => None,
        }
    }

    /// Rewrites the module (one written for waves of 64 lanes, see the module notes) for
    /// host waves of 32 whose threads each run console lanes `n` and `n + 32`.
    ///
    /// `counter`: a dword of group memory (the array and the index) from which the host waves
    /// of a group take their console wave's number, with the mode of the group barrier that
    /// orders it; none for a group of one console wave. A GPU need not give a host wave
    /// consecutive thread indices, so the waves count themselves: every thread zeroes the
    /// dword, the group meets, each wave's first lane adds 64 and the wave takes what it
    /// found. In the entry block, which every thread runs.
    pub fn pair_lanes(&mut self, counter: Option<(V, u32, u32)>) -> Result<(), Why> {
        // (no group memory but the counter's)
        let owned = counter.map(|this_counter| this_counter.0);
        if (0..self.globals.len()).any(|index| {
            self.globals[index].init.is_none()
                && self.globals[index].space != GROUP_SHARED
                && owned != Some(V::Global(index as u32))
        }) {
            return Err(MEMORY);
        }
        let (rpo, predicates, _) = self.analyze();
        let block_count = self.blocks.len();
        let total = self.insts.len();
        // post-dominators: the reversed graph from an exit node behind every return
        let mut back: Vec<Vec<usize>> = vec![Vec::new(); block_count + 1];
        for &item in &rpo {
            let successors_result = successors(self.blocks[item].term);
            if successors_result.is_empty() {
                back[block_count].push(item);
            }
            for &this_item in successors_result.iter() {
                back[this_item].push(item);
            }
        }
        let ipdom = idoms(&back, block_count);

        // What varies between lanes, and the per-lane regions, to a fixpoint: a region's
        // values and the values joined behind it vary, which can make more branches per-lane.
        let mut var = vec![false; total];
        let mut head: Vec<Option<usize>> = vec![None; block_count];
        let mut join: HashMap<usize, usize> = HashMap::default();
        loop {
            let mut modified = false;
            // values
            loop {
                let mut more = false;
                let joins: HashSet<usize> = join.values().copied().collect();
                for &item in &rpo {
                    let regional = head[item].is_some();
                    let joined = joins.contains(&item);
                    for (index, &i) in self.blocks[item]
                        .phis
                        .iter()
                        .chain(&self.blocks[item].body)
                        .enumerate()
                    {
                        if var[i as usize] {
                            continue;
                        }
                        let is_variable = |v: V| matches!(v, V::Inst(x) if var[x as usize]);
                        let instruction = &self.insts[i as usize];
                        let v = regional
                            || joined && index < self.blocks[item].phis.len()
                            || match (self.dx_code(i), &instruction.op) {
                                (Some(WAVE_LANE_INDEX | FLAT_THREAD_ID | WAVE_PREFIX_OP), _) => {
                                    true
                                }
                                (
                                    Some(
                                        BARRIER | WAVE_ANY | WAVE_ALL | WAVE_BALLOT
                                        | WAVE_READ_FIRST | WAVE_ACTIVE_OP | WAVE_ACTIVE_BIT,
                                    ),
                                    _,
                                ) => false,
                                (Some(WAVE_READ_AT), Op::Call(_, arguments)) => arguments
                                    .get(2)
                                    .is_some_and(|&argument| is_variable(argument)),
                                _ => {
                                    let mut any = self.effect(i);
                                    for_each_operand(&instruction.op, |v| any |= is_variable(v));
                                    any
                                }
                            };
                        if v {
                            var[i as usize] = true;
                            more = true;
                        }
                    }
                }
                modified |= more;
                if !more {
                    break;
                }
            }
            // regions, anew: outermost first (a region holds the per-lane branches inside it)
            let was = join.clone();
            head.fill(None);
            join.clear();
            for &item in &rpo {
                if head[item].is_some() {
                    continue;
                }
                let Some(Term::CondBr(c, t, f)) = self.blocks[item].term else {
                    continue;
                };
                if t == f || !matches!(c, V::Inst(x) if var[x as usize]) {
                    continue;
                }
                let j = ipdom[item];
                if j >= block_count {
                    return Err(LEAVES);
                }
                let mut region = Vec::new();
                let mut stack = vec![t, f];
                while let Some(x) = stack.pop() {
                    if x == j || head[x] == Some(item) {
                        continue;
                    }
                    if x == item {
                        return Err(LOOPS);
                    }
                    if head[x].is_some() {
                        return Err(ENTERED);
                    }
                    head[x] = Some(item);
                    region.push(x);
                    stack.extend(successors(self.blocks[x].term).iter().copied());
                }
                let inside = |number: usize| number == item || head[number] == Some(item);
                if region.iter().any(|&this_region| {
                    !predicates[this_region]
                        .iter()
                        .all(|&predicate| inside(predicate))
                }) {
                    return Err(ENTERED);
                }
                if !predicates[j].iter().all(|&predicate| inside(predicate)) {
                    return Err(JOINED);
                }
                join.insert(item, j);
            }
            if !modified && was == join {
                break;
            }
        }

        // what the rewrite cannot carry
        let mut ballots: HashSet<u32> = HashSet::default();
        for &item in &rpo {
            for &this_item in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                let inst = &self.insts[this_item as usize];
                let Some(code) = self.dx_code(this_item) else {
                    continue;
                };
                // (whatever else asks which lanes run it)
                if let Op::Call(f, _) = &inst.op
                    && opt::effect(&self.funcs[*f as usize]) == Effect::Lanes
                    && !matches!(
                        code,
                        WAVE_LANE_INDEX | WAVE_ANY | WAVE_ALL | WAVE_BALLOT..=WAVE_PREFIX_OP
                    )
                {
                    return Err(NOT_KNOWN);
                }
                match code {
                    BARRIER if head[item].is_some() => return Err(BARRIER_IN_REGION),
                    BARRIER => {}
                    THREAD_ID
                    | THREAD_ID_IN_GROUP
                    | WAVE_IS_FIRST_LANE
                    | WAVE_LANE_COUNT
                    | WAVE_ALL_EQUAL
                    | QUAD_READ_AT
                    | QUAD_OP
                    | WAVE_ALL_BIT_COUNT
                    | WAVE_PREFIX_BIT_COUNT => return Err(NOT_KNOWN),
                    WAVE_ANY | WAVE_ALL | WAVE_BALLOT | WAVE_READ_AT | WAVE_READ_FIRST
                    | WAVE_ACTIVE_OP | WAVE_ACTIVE_BIT | WAVE_PREFIX_OP
                        if head[item].is_some() =>
                    {
                        return Err(IN_REGION);
                    }
                    WAVE_BALLOT => {
                        ballots.insert(this_item);
                    }
                    WAVE_ACTIVE_OP | WAVE_PREFIX_OP => {
                        let Op::Call(_, arguments) = &inst.op else {
                            unreachable!()
                        };
                        let operation = arguments
                            .get(2)
                            .and_then(|&argument| self.int_value(argument));
                        let plain = matches!(
                            self.types[inst.ty.0 as usize],
                            TypeDef::Int(32) | TypeDef::Float | TypeDef::Double
                        );
                        let double = self.types[inst.ty.0 as usize] == TypeDef::Double;
                        let succeeded = match (code, operation) {
                            (_, Some(0)) => plain,
                            (WAVE_ACTIVE_OP, Some(2 | 3)) => plain && !double,
                            _ => false,
                        };
                        if !succeeded {
                            return Err(REDUCTION);
                        }
                    }
                    WAVE_ACTIVE_BIT => {
                        let Op::Call(_, args) = &inst.op else {
                            unreachable!()
                        };
                        if !matches!(args.get(2).and_then(|&a| self.int_value(a)), Some(0..=2)) {
                            return Err(REDUCTION);
                        }
                    }
                    _ => {}
                }
            }
        }
        for &item in &rpo {
            for &this_item in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                let inst = &self.insts[this_item as usize];
                let mut bad = false;
                for_each_operand(&inst.op, |v| {
                    bad |= matches!(v, V::Inst(x) if ballots.contains(&x))
                        && !matches!(inst.op, Op::Extract(_, 0 | 1));
                });
                if bad {
                    return Err(BALLOT_USE);
                }
            }
        }
        let unordered = self.memory_checked(&rpo, &head)?;
        if !unordered.is_empty() {
            let splits: Option<Vec<SharedSplit>> = unordered
                .iter()
                .map(|&this_unordered| {
                    self.straight_shared_region(this_unordered, join[&this_unordered], &head)
                })
                .collect();
            let Some(splits) = splits else {
                return Err(SHARED_IN_REGION);
            };
            for split in splits {
                self.split_at_shared_accesses(split);
            }
            return self.pair_lanes(counter);
        }

        // The thread's two lanes and their console thread indices, at the top of the entry
        // block.
        let i32t = self.int(32);
        let mut pro: Vec<u32> = Vec::new();
        let lane_a = {
            let dx_function_result = self.dx_func("waveGetLaneIndex", Attr::ReadOnly, i32t, &[]);
            let code = self.i32(WAVE_LANE_INDEX as u32);
            self.make(&mut pro, i32t, Op::Call(dx_function_result, vec![code]))
        };
        let k32 = self.i32(32);
        let lane_b = self.make(&mut pro, i32t, Op::Bin(Bin::Add, lane_a, k32, 0));
        let base = match counter {
            None => self.i32(0),
            Some((lds, slot, chosen_mode)) => {
                let TypeDef::Ptr(arr, space) = self.types[self.type_of(lds).0 as usize] else {
                    return Err(MEMORY);
                };
                let TypeDef::Array(_, element) = self.types[arr.0 as usize] else {
                    return Err(MEMORY);
                };
                let pty = self.ptr_in(element, space);
                let (zero, slot) = (self.i32(0), self.i32(slot));
                let void = self.void();
                let pointer = self.make(&mut pro, pty, Op::Gep(arr, lds, vec![zero, slot]));
                self.make(&mut pro, void, Op::Store(pointer, zero));
                let dx_function_result = self.dx_func("barrier", Attr::NoDuplicate, void, &[i32t]);
                let (code, chosen_mode) = (self.i32(BARRIER as u32), self.i32(chosen_mode));
                self.make(
                    &mut pro,
                    void,
                    Op::Call(dx_function_result, vec![code, chosen_mode]),
                );
                let first = {
                    let i1t = self.int(1);
                    self.make(&mut pro, i1t, Op::Cmp(pred::EQ, lane_a, zero))
                };
                let k64 = self.i32(64);
                let add = self.make(&mut pro, i32t, Op::Select(first, k64, zero));
                let pointer = self.make(&mut pro, pty, Op::Gep(arr, lds, vec![zero, slot]));
                let previous = self.make(&mut pro, i32t, Op::AtomicRmw(Rmw::Add, pointer, add));
                let dx_function_result =
                    self.dx_func("waveReadLaneFirst.i32", Attr::NoUnwind, i32t, &[i32t]);
                let code = self.i32(WAVE_READ_FIRST as u32);
                self.make(
                    &mut pro,
                    i32t,
                    Op::Call(dx_function_result, vec![code, previous]),
                )
            }
        };
        let flat_a = self.make(&mut pro, i32t, Op::Bin(Bin::Add, base, lane_a, 0));
        let flat_b = self.make(&mut pro, i32t, Op::Bin(Bin::Add, flat_a, k32, 0));

        let joins = join.values().copied().collect();
        let mut pairing = Pairing {
            m: self,
            var,
            head,
            join,
            joins,
            map: HashMap::default(),
            ballots: HashMap::default(),
            later: Vec::new(),
            lane: [lane_a, lane_b],
            flat: [flat_a, flat_b],
        };
        // (every lane's own number and thread index, wherever they are asked for)
        for &item in &rpo {
            for &this_item in &pairing.m.blocks[item].body {
                match pairing.m.dx_code(this_item) {
                    Some(WAVE_LANE_INDEX) => {
                        pairing.map.insert(this_item, pairing.lane);
                    }
                    Some(FLAT_THREAD_ID) => {
                        pairing.map.insert(this_item, pairing.flat);
                    }
                    _ => {}
                }
            }
        }
        for &item in &rpo {
            if pairing.head[item].is_some() {
                continue; // with its region
            }
            pairing.block(
                item,
                if item == 0 {
                    mem::take(&mut pro)
                } else {
                    Vec::new()
                },
            )?;
        }
        for (i, lane) in mem::take(&mut pairing.later) {
            let mut operation = pairing.m.insts[i as usize].op.clone();
            map_operands(&mut operation, |v| *v = pairing.at(*v, lane));
            pairing.m.insts[i as usize].op = operation;
        }
        self.well_formed()
    }

    /// The declaration of `dx.op.<name>` returning `ret` for `params` after the code.
    fn dx_func(&mut self, name: &str, attribute: Attr, result: Ty, parameters: &[Ty]) -> u32 {
        let i32t = self.int(32);
        let mut everything = vec![i32t];
        everything.extend_from_slice(parameters);
        let fty = self.func_ty(result, everything);
        self.ptr(fty);
        let V::Func(this_function) =
            self.function(&format!("dx.op.{name}"), fty, Some(attribute), false)
        else {
            unreachable!()
        };
        this_function
    }

    /// A new instruction at the end of `out`.
    fn make(&mut self, output: &mut Vec<u32>, type_id: Ty, operation: Op) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst {
            ty: type_id,
            op: operation,
        });
        output.push(i);
        V::Inst(i)
    }

    /// Whether instruction `i` does something beyond giving its value (a store, an atomic, a
    /// call that writes): every lane then does it for itself.
    fn effect(&self, number: u32) -> bool {
        if self.dx_code(number) == Some(BARRIER) {
            return false;
        }
        match &self.insts[number as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
            Op::Call(f, _) => opt::effect(&self.funcs[*f as usize]) == Effect::Writes,
            _ => false,
        }
    }

    /// Checks memory accesses through pointers across `rpo` (`ravana` LDS-capable lane pairing):
    /// allows `GROUP_SHARED` (addrspace 3) reads/writes/atomics outside per-lane regions, and
    /// inside per-lane regions allows reads-only, single-write, disjoint constant-place writes,
    /// or commutative no-live-reader atomic updates.
    fn memory_checked(&self, rpo: &[usize], head: &[Option<usize>]) -> Result<Vec<usize>, Why> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Access {
            Read,
            Write,
            Update(Rmw),
            Both,
        }
        type Place = (V, Vec<i64>);
        #[derive(Default)]
        struct Tally {
            accesses: usize,
            looping: bool,
            reads: usize,
            writes: Vec<Option<Place>>,
            updates: Vec<(Rmw, Option<Place>)>,
        }
        impl Tally {
            fn add(&mut self, access: Access, place: Option<Place>) {
                self.accesses += 1;
                match access {
                    Access::Read => self.reads += 1,
                    Access::Write => self.writes.push(place),
                    Access::Update(category) => self.updates.push((category, place)),
                    Access::Both => {
                        self.reads += 1;
                        self.writes.push(place);
                    }
                }
            }
            fn updates_commute(&self) -> bool {
                self.updates
                    .iter()
                    .enumerate()
                    .all(|(index, (category, place))| {
                        self.updates[index + 1..].iter().all(|(another, location)| {
                            another == category
                                || place.is_some() && location.is_some() && place != location
                        })
                    })
            }
            fn in_order(&self) -> bool {
                if self.accesses == 1 && !self.looping {
                    return true;
                }
                match (self.reads, self.writes.len(), self.updates.len()) {
                    (_, 0, 0) => true,
                    (0, 0, _) => self.updates_commute(),
                    (0, 1, 0) => !self.looping,
                    (0, _, 0) if !self.looping => {
                        let mut claimed = BTreeSet::new();
                        self.writes
                            .iter()
                            .all(|write| write.as_ref().is_some_and(|place| claimed.insert(place)))
                    }
                    _ => false,
                }
            }
        }

        // Backward liveness to find instruction results read by live ops or terminators.
        let mut alive = vec![false; self.insts.len()];
        let mut workload = Vec::new();
        let mut read = HashSet::default();
        for &item in rpo {
            for &this_item in &self.blocks[item].body {
                if self.effect(this_item) || self.dx_code(this_item) == Some(BARRIER) {
                    if !alive[this_item as usize] {
                        alive[this_item as usize] = true;
                        workload.push(this_item);
                    }
                }
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = self.blocks[item].term {
                read.insert(c);
                if !alive[c as usize] {
                    alive[c as usize] = true;
                    workload.push(c);
                }
            }
        }
        while let Some(i) = workload.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                if let V::Inst(instruction) = v {
                    read.insert(instruction);
                    if !alive[instruction as usize] {
                        alive[instruction as usize] = true;
                        workload.push(instruction);
                    }
                }
            });
        }

        let (_, predicates, idom) = self.analyze();
        let dominated = |mut number: usize, by: usize| loop {
            if number == by {
                return true;
            }
            if number == 0 || idom[number] == usize::MAX {
                return false;
            }
            number = idom[number];
        };
        let known = |number: usize| -> Option<(V, bool)> {
            let h = head[number]?;
            let Some(Term::CondBr(c, t, f)) = self.blocks[h].term else {
                return None;
            };
            let side = |this_number: usize| {
                head[this_number] == Some(h)
                    && predicates[this_number] == [h]
                    && dominated(number, this_number)
            };
            if side(t) {
                Some((c, true))
            } else if side(f) {
                Some((c, false))
            } else {
                None
            }
        };
        let place_of = |pointer: V, number: usize| -> Option<Place> {
            let V::Inst(instruction) = pointer else {
                return None;
            };
            let Op::Gep(_, base, indices) = &self.insts[instruction as usize].op else {
                return None;
            };
            let idxs = indices
                .iter()
                .map(|&index| self.folded_int(index, known(number), 8))
                .collect::<Option<Vec<_>>>()?;
            Some((*base, idxs))
        };

        let mut order = vec![usize::MAX; self.blocks.len()];
        for (index, &b) in rpo.iter().enumerate() {
            order[b] = index;
        }
        let mut tallies: HashMap<usize, Tally> = HashMap::default();
        for &item in rpo {
            if let Some(opener) = head[item]
                && successors(self.blocks[item].term).iter().any(|&this_item| {
                    head[this_item] == Some(opener) && order[this_item] <= order[item]
                })
            {
                tallies.entry(opener).or_default().looping = true;
            }
        }
        for &item in rpo {
            for &this_item in &self.blocks[item].body {
                let (ptr, access) = match self.insts[this_item as usize].op {
                    Op::Load(load) => (load, Access::Read),
                    Op::Store(p, _) => (p, Access::Write),
                    Op::AtomicRmw(category, p, _)
                        if category != Rmw::Xchg && !read.contains(&this_item) =>
                    {
                        (p, Access::Update(category))
                    }
                    Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, ..) => (p, Access::Both),
                    _ => continue,
                };
                let shared = matches!(
                    self.types[self.type_of(ptr).0 as usize],
                    TypeDef::Ptr(_, GROUP_SHARED)
                );
                if !shared {
                    if access != Access::Read {
                        return Err(MEMORY);
                    }
                    continue;
                }
                if let Some(opener) = head[item] {
                    tallies
                        .entry(opener)
                        .or_default()
                        .add(access, place_of(ptr, item));
                }
            }
        }
        let mut unordered: Vec<usize> = tallies
            .iter()
            .filter(|(_, t)| !t.in_order())
            .map(|(&h, _)| h)
            .collect();
        unordered.sort_unstable();
        Ok(unordered)
    }

    fn shared_access(&self, number: u32) -> bool {
        let ptr = match self.insts[number as usize].op {
            Op::Load(p) | Op::Store(p, _) | Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, ..) => p,
            _ => return false,
        };
        matches!(
            self.types[self.type_of(ptr).0 as usize],
            TypeDef::Ptr(_, GROUP_SHARED)
        )
    }

    fn straight_shared_region(
        &self,
        number: usize,
        j: usize,
        head: &[Option<usize>],
    ) -> Option<SharedSplit> {
        let Some(Term::CondBr(_, t, f)) = self.blocks[number].term else {
            return None;
        };
        let x = match (t == j, f == j) {
            (true, false) => f,
            (false, true) => t,
            _ => return None,
        };
        let block = &self.blocks[x];
        let alone = head
            .iter()
            .filter(|&&this_head| this_head == Some(number))
            .count()
            == 1;
        let straight = matches!(block.term, Some(Term::Br(to)) if to == j) && block.phis.is_empty();
        if !alone || head[x] != Some(number) || !straight {
            return None;
        }
        let mut cuts = Vec::new();
        let mut segment: HashMap<u32, usize> = HashMap::default();
        let mut opened = false;
        for (index, &i) in block.body.iter().enumerate() {
            if self.shared_access(i) {
                if opened {
                    cuts.push(index);
                }
                opened = true;
            }
            segment.insert(i, cuts.len());
        }
        if cuts.is_empty() {
            return None;
        }
        let earlier = |v: V, this_number: usize| match v {
            V::Inst(instruction)
                if segment
                    .get(&instruction)
                    .is_some_and(|&location| location < this_number) =>
            {
                Some(instruction)
            }
            _ => None,
        };
        let mut workload = Vec::new();
        for &item in &block.body {
            for_each_operand(&self.insts[item as usize].op, |v| {
                workload.extend(earlier(v, segment[&item]))
            });
        }
        for &item in &self.blocks[j].phis {
            if let Op::Phi(incoming) = &self.insts[item as usize].op {
                workload.extend(
                    incoming
                        .iter()
                        .filter(|&&(_, origin)| origin == x)
                        .filter_map(|&(this_item, _)| earlier(this_item, cuts.len())),
                );
            }
        }
        let mut needed: HashSet<u32> = HashSet::default();
        while let Some(d) = workload.pop() {
            if !needed.insert(d) {
                continue;
            }
            let inst = &self.insts[d as usize];
            if rematerialized(&inst.op) {
                for_each_operand(&inst.op, |v| workload.extend(earlier(v, segment[&d] + 1)));
            } else if matches!(
                self.types[inst.ty.0 as usize],
                TypeDef::Ptr(..) | TypeDef::Struct(..) | TypeDef::Array(..) | TypeDef::Void
            ) {
                return None;
            }
        }
        let carried = block
            .body
            .iter()
            .copied()
            .filter(|this_body| needed.contains(this_body))
            .collect();
        Some(SharedSplit {
            head: number,
            region: x,
            join: j,
            cuts,
            carried,
        })
    }

    fn split_at_shared_accesses(&mut self, split: SharedSplit) {
        let SharedSplit {
            head: this_head,
            region: x,
            join: this_join,
            cuts,
            carried,
        } = split;
        let Some(Term::CondBr(c, t, _)) = self.blocks[this_head].term else {
            unreachable!()
        };
        let branch = |enabled: usize, off: usize| {
            if t == x {
                Term::CondBr(c, enabled, off)
            } else {
                Term::CondBr(c, off, enabled)
            }
        };
        let mut pieces = vec![x];
        for &cut in cuts.iter().rev() {
            let remainder = self.split_tail(x, cut);
            self.blocks[x].term = Some(Term::Br(remainder));
            pieces.insert(1, remainder);
        }
        let segment: HashMap<u32, usize> = pieces
            .iter()
            .enumerate()
            .flat_map(|(index, &piece)| {
                self.blocks[piece]
                    .body
                    .iter()
                    .map(move |&this_body| (this_body, index))
            })
            .collect();
        let latest = pieces.len() - 1;
        let tail = pieces[latest];
        let mut moved: HashMap<u32, V> = HashMap::default();
        let mut skipped_from = this_head;
        for (index, &piece) in pieces[..latest].iter().enumerate() {
            let merge = self.new_block();
            self.blocks[piece].term = Some(Term::Br(merge));
            self.blocks[skipped_from].term = Some(branch(piece, merge));
            for &item in carried
                .iter()
                .filter(|this_carried| segment[this_carried] == index)
            {
                let type_id = self.insts[item as usize].ty;
                let value = if rematerialized(&self.insts[item as usize].op) {
                    let mut operation = self.insts[item as usize].op.clone();
                    map_operands(&mut operation, |v| {
                        if let V::Inst(instruction) = *v
                            && let Some(&m) = moved.get(&instruction)
                        {
                            *v = m;
                        }
                    });
                    self.push(merge, type_id, operation)
                } else {
                    let undef = self.undef(type_id);
                    let phi = self.phi(merge, type_id);
                    self.set_phi(phi, vec![(V::Inst(item), piece), (undef, skipped_from)]);
                    phi
                };
                moved.insert(item, value);
            }
            skipped_from = merge;
        }
        let from_before = |v: &mut V, number: usize| {
            if let V::Inst(instruction) = *v
                && segment
                    .get(&instruction)
                    .is_some_and(|&location| location < number)
            {
                *v = moved[&instruction];
            }
        };
        for (index, &piece) in pieces.iter().enumerate().skip(1) {
            for &item in &self.blocks[piece].body {
                map_operands(&mut self.insts[item as usize].op, |v| from_before(v, index));
            }
        }
        self.blocks[skipped_from].term = Some(branch(tail, this_join));
        for &identifier in &self.blocks[this_join].phis {
            if let Op::Phi(incoming) = &mut self.insts[identifier as usize].op {
                for (v, origin) in incoming.iter_mut() {
                    if *origin == tail {
                        from_before(v, latest);
                    } else if *origin == this_head {
                        *origin = skipped_from;
                    }
                }
            }
        }
    }

    fn folded_int(&self, v: V, known: Option<(V, bool)>, depth: u32) -> Option<i64> {
        if let Some(k) = self.int_value(v) {
            return Some(k);
        }
        let V::Inst(instruction) = v else { return None };
        if depth == 0
            || self.types[self.insts[instruction as usize].ty.0 as usize] != TypeDef::Int(32)
        {
            return None;
        }
        let data_word = |x: V| self.folded_int(x, known, depth - 1).map(|item| item as u32);
        let value = match self.insts[instruction as usize].op {
            Op::Select(c, left, right) => match known {
                Some((k, holds)) if k == c => data_word(if holds { left } else { right })?,
                _ => {
                    let word_result = data_word(left)?;
                    (word_result == data_word(right)?).then_some(word_result)?
                }
            },
            Op::Bin(operation, left, right, _) => {
                let (left, right) = (data_word(left)?, data_word(right)?);
                match operation {
                    Bin::Add => left.wrapping_add(right),
                    Bin::Sub => left.wrapping_sub(right),
                    Bin::Mul => left.wrapping_mul(right),
                    Bin::Shl if right < 32 => left << right,
                    Bin::LShr if right < 32 => left >> right,
                    Bin::And => left & right,
                    Bin::Or => left | right,
                    Bin::Xor => left ^ right,
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some(i64::from(value as i32))
    }

    /// Whether every value read is defined where it is read (in a block dominating the
    /// reader, or its predecessor for a phi), every phi names each predecessor once, and every
    /// instruction stands in one block. The rewrite's own check: a module that fails it is
    /// not written.
    pub(super) fn well_formed(&self) -> Result<(), Why> {
        let (rpo, predicates, idom) = self.analyze();
        let mut place: Vec<Option<(usize, usize)>> = vec![None; self.insts.len()];
        for &item in &rpo {
            let block = &self.blocks[item];
            for (index, &i) in block.phis.iter().chain(&block.body).enumerate() {
                if place[i as usize].replace((item, index)).is_some() {
                    return Err(MALFORMED);
                }
            }
        }
        let dominates = |number: usize, mut this_number: usize| loop {
            if number == this_number {
                return true;
            }
            if this_number == 0 || idom[this_number] == usize::MAX {
                return false;
            }
            this_number = idom[this_number];
        };
        // `v` is there at the end of block `b`
        let at_end = |v: V, number: usize| match v {
            V::Inst(instruction) => {
                place[instruction as usize].is_some_and(|(d, _)| dominates(d, number))
            }
            _ => true,
        };
        for &item in &rpo {
            let block = &self.blocks[item];
            for (index, &i) in block.phis.iter().chain(&block.body).enumerate() {
                let instruction = &self.insts[i as usize];
                if let Op::Phi(inc) = &instruction.op {
                    if index >= block.phis.len() {
                        return Err(MALFORMED);
                    }
                    let mut origin: Vec<usize> = inc.iter().map(|this_inc| this_inc.1).collect();
                    let mut predicate = predicates[item].clone();
                    origin.sort_unstable();
                    predicate.sort_unstable();
                    predicate.dedup();
                    if origin != predicate
                        || !inc.iter().all(|&(this_item, inner_item)| {
                            at_end(this_item, inner_item)
                                && self.type_of(this_item) == instruction.ty
                        })
                    {
                        return Err(MALFORMED);
                    }
                    continue;
                }
                let mut succeeded = index >= block.phis.len();
                for_each_operand(&instruction.op, |v| {
                    succeeded &= match v {
                        V::Inst(x) => match place[x as usize] {
                            Some((d, location)) if d == item => location < index,
                            Some((d, _)) => dominates(d, item),
                            None => false,
                        },
                        _ => true,
                    };
                });
                if !succeeded {
                    return Err(MALFORMED);
                }
            }
            match block.term {
                Some(Term::CondBr(c, ..)) if !at_end(c, item) => return Err(MALFORMED),
                None => return Err(MALFORMED),
                _ => {}
            }
        }
        Ok(())
    }
}

impl Pairing<'_> {
    /// `v` in the thread's lane `lane` (0: the first, 1: the second).
    fn at(&self, v: V, lane: usize) -> V {
        match v {
            V::Inst(instruction) => self.map.get(&instruction).map_or(v, |x| x[lane]),
            _ => v,
        }
    }

    /// One block all 64 lanes run together, starting with `out`; and, when its branch is one
    /// each lane takes for itself, the region behind it.
    fn block(&mut self, number: usize, mut output: Vec<u32>) -> Result<(), Why> {
        if !self.joins.contains(&number) {
            // (a join's phis were made per lane with its region)
            let mut phis = Vec::new();
            for item in mem::take(&mut self.m.blocks[number].phis) {
                phis.push(item);
                self.later.push((item, 0));
                if self.var[item as usize] {
                    let instruction = self.m.insts[item as usize].clone();
                    let V::Inst(second) = self.m.make(&mut phis, instruction.ty, instruction.op)
                    else {
                        unreachable!()
                    };
                    self.later.push((second, 1));
                    self.map.insert(item, [V::Inst(item), V::Inst(second)]);
                }
            }
            self.m.blocks[number].phis = phis;
        }
        for item in mem::take(&mut self.m.blocks[number].body) {
            self.inst(item, &mut output)?;
        }
        self.m.blocks[number].body = output;
        if let Some(Term::CondBr(c, t, f)) = self.m.blocks[number].term {
            match self.join.get(&number).copied() {
                Some(j) => self.region(number, j, c, t, f),
                None => self.m.blocks[number].term = Some(Term::CondBr(self.at(c, 0), t, f)),
            }
        }
        Ok(())
    }

    /// The region between the per-lane branch closing `h` and its join `j`, twice: the
    /// blocks as they are for the first lane, joined in a new block that branches for the
    /// second lane into a copy of them, which joins in `j`.
    fn region(&mut self, number: usize, this_number: usize, c: V, inner_number: usize, f: usize) {
        let region: Vec<usize> = (0..self.head.len())
            .filter(|&index| self.head[index] == Some(number))
            .collect();
        let owned =
            |m: &Module, i: u32| matches!(m.dx_code(i), Some(WAVE_LANE_INDEX | FLAT_THREAD_ID));
        let first_join = self.m.new_block();
        // the second lane's copy, from the instructions as they came
        let duplicate: HashMap<usize, usize> = region
            .iter()
            .map(|&this_region| (this_region, self.m.new_block()))
            .collect();
        let mut local: HashMap<u32, V> = HashMap::default();
        for &item in &region {
            let cx = duplicate[&item];
            for this_item in self.m.blocks[item].phis.clone() {
                let instruction = self.m.insts[this_item as usize].clone();
                let mut phis = mem::take(&mut self.m.blocks[cx].phis);
                local.insert(
                    this_item,
                    self.m.make(&mut phis, instruction.ty, instruction.op),
                );
                self.m.blocks[cx].phis = phis;
            }
            for this_item in self.m.blocks[item].body.clone() {
                if owned(self.m, this_item) {
                    continue;
                }
                let instruction = self.m.insts[this_item as usize].clone();
                let mut content = mem::take(&mut self.m.blocks[cx].body);
                local.insert(
                    this_item,
                    self.m.make(&mut content, instruction.ty, instruction.op),
                );
                self.m.blocks[cx].body = content;
            }
        }
        let second = |p: &Self, v: V| match v {
            V::Inst(instruction) => local
                .get(&instruction)
                .copied()
                .unwrap_or_else(|| p.at(v, 1)),
            _ => v,
        };
        let to_copy = |x: usize| duplicate.get(&x).copied().unwrap_or(x);
        for &item in &region {
            let cx = duplicate[&item];
            for this_item in self.m.blocks[cx]
                .phis
                .iter()
                .chain(&self.m.blocks[cx].body)
                .copied()
                .collect::<Vec<_>>()
            {
                let mut operation = self.m.insts[this_item as usize].op.clone();
                map_operands(&mut operation, |v| *v = second(self, *v));
                if let Op::Phi(inc) = &mut operation {
                    for inner_item in inc.iter_mut() {
                        inner_item.1 = if inner_item.1 == number {
                            first_join
                        } else {
                            to_copy(inner_item.1)
                        };
                    }
                }
                self.m.insts[this_item as usize].op = operation;
            }
            self.m.blocks[cx].term = match self.m.blocks[item].term {
                Some(Term::Br(a)) => Some(Term::Br(to_copy(a))),
                Some(Term::CondBr(k, a, e)) => {
                    Some(Term::CondBr(second(self, k), to_copy(a), to_copy(e)))
                }
                another => another,
            };
        }
        // the first lane's: the region itself, joining in the new block
        let to_first = |x: usize| if x == this_number { first_join } else { x };
        for &item in &region {
            let content: Vec<u32> = self.m.blocks[item]
                .body
                .iter()
                .copied()
                .filter(|&this_body| !owned(self.m, this_body))
                .collect();
            for &this_item in self.m.blocks[item].phis.iter().chain(&content) {
                let mut operation = self.m.insts[this_item as usize].op.clone();
                map_operands(&mut operation, |v| *v = self.at(*v, 0));
                self.m.insts[this_item as usize].op = operation;
            }
            self.m.blocks[item].body = content;
            self.m.blocks[item].term = match self.m.blocks[item].term {
                Some(Term::Br(a)) => Some(Term::Br(to_first(a))),
                Some(Term::CondBr(k, a, e)) => {
                    Some(Term::CondBr(self.at(k, 0), to_first(a), to_first(e)))
                }
                another => another,
            };
        }
        self.m.blocks[number].term = Some(Term::CondBr(
            self.at(c, 0),
            to_first(inner_number),
            to_first(f),
        ));
        self.m.blocks[first_join].term = Some(Term::CondBr(
            self.at(c, 1),
            to_copy(inner_number),
            to_copy(f),
        ));
        // what the region joins, once per lane
        for item in self.m.blocks[this_number].phis.clone() {
            let instruction = self.m.insts[item as usize].clone();
            let Op::Phi(inc) = instruction.op else {
                unreachable!()
            };
            let a: Vec<(V, usize)> = inc
                .iter()
                .map(|&(this_item, inner_item)| (self.at(this_item, 0), inner_item))
                .collect();
            let b: Vec<(V, usize)> = inc
                .iter()
                .map(|&(this_item, inner_item)| {
                    (
                        second(self, this_item),
                        if inner_item == number {
                            first_join
                        } else {
                            to_copy(inner_item)
                        },
                    )
                })
                .collect();
            let mut phis = mem::take(&mut self.m.blocks[first_join].phis);
            let first = self.m.make(&mut phis, instruction.ty, Op::Phi(a));
            self.m.blocks[first_join].phis = phis;
            self.m.insts[item as usize].op = Op::Phi(b);
            self.map.insert(item, [first, V::Inst(item)]);
        }
    }

    /// One instruction where all 64 lanes are: once if it is uniform and has no effect, else
    /// once per lane of the thread; a wave operation as the 64-lane wave's.
    fn inst(&mut self, number: u32, output: &mut Vec<u32>) -> Result<(), Why> {
        let instruction = self.m.insts[number as usize].clone();
        let code = self.m.dx_code(number);
        if let (Some(WAVE_LANE_INDEX | FLAT_THREAD_ID), _) = (code, &instruction.op) {
            return Ok(()); // named before (`map`)
        }
        if code == Some(BARRIER) {
            output.push(number);
            return Ok(());
        }
        if let Op::Extract(V::Inst(agg), k) = instruction.op
            && let Some(&halves) = self.ballots.get(&agg)
        {
            // dword 0 is the first lanes' ballot, dword 1 the second lanes'
            self.m.insts[number as usize].op = Op::Extract(halves[k as usize], 0);
            output.push(number);
            return Ok(());
        }
        if let (Some(code @ WAVE_IS_FIRST_LANE..=WAVE_PREFIX_OP), Op::Call(f, arguments)) =
            (code, &instruction.op)
        {
            return self.wave_op(number, code, *f, arguments, instruction.ty, output);
        }
        let (mut left, mut right) = (instruction.op.clone(), instruction.op);
        map_operands(&mut left, |v| *v = self.at(*v, 0));
        map_operands(&mut right, |v| *v = self.at(*v, 1));
        let twice = self.m.effect(number) || {
            let mut differ = false;
            let mut second = Vec::new();
            for_each_operand(&right, |v| second.push(v));
            let mut k = 0;
            for_each_operand(&left, |v| {
                differ |= second[k] != v;
                k += 1;
            });
            differ
        };
        self.m.insts[number as usize].op = left;
        output.push(number);
        if twice {
            let second = self.m.make(output, instruction.ty, right);
            self.map.insert(number, [V::Inst(number), second]);
        }
        Ok(())
    }

    /// A wave operation of the 64-lane wave, where all its lanes are (so all 32 host lanes
    /// are, each with both its lanes):
    /// - a ballot: the first lanes' ballot (dword 0) and the second lanes' (dword 1);
    /// - "some lane" / "every lane": of the thread's two lanes joined;
    /// - the first lane's value: host lane 0's first lane's;
    /// - the value at a lane: read in the half that holds the lane;
    /// - a reduction: the first lanes' and the second lanes' combined by its operation;
    /// - a prefix sum: the first lanes' prefix; for a second lane, all the first lanes'
    ///   total and the second lanes' prefix.
    fn wave_op(
        &mut self,
        number: u32,
        code: i64,
        this_number: u32,
        arguments: &[V],
        type_id: Ty,
        output: &mut Vec<u32>,
    ) -> Result<(), Why> {
        let x = arguments.get(1).copied().ok_or(NOT_KNOWN)?;
        let (xa, xb) = (self.at(x, 0), self.at(x, 1));
        // the operation with another operand in place of `x`
        let with = |x: V| {
            let mut everything = arguments.to_vec();
            everything[1] = x;
            Op::Call(this_number, everything)
        };
        match code {
            WAVE_BALLOT => {
                self.m.insts[number as usize].op = with(xa);
                output.push(number);
                let second = if xa == xb {
                    V::Inst(number)
                } else {
                    self.m.make(output, type_id, with(xb))
                };
                self.ballots.insert(number, [V::Inst(number), second]);
            }
            WAVE_ANY | WAVE_ALL => {
                let both = if xa == xb {
                    xa
                } else {
                    let i1t = self.m.int(1);
                    let join = if code == WAVE_ANY { Bin::Or } else { Bin::And };
                    self.m.make(output, i1t, Op::Bin(join, xa, xb, 0))
                };
                self.m.insts[number as usize].op = with(both);
                output.push(number);
            }
            WAVE_READ_FIRST => {
                self.m.insts[number as usize].op = with(xa);
                output.push(number);
            }
            WAVE_READ_AT => {
                let lane = arguments.get(2).copied().ok_or(NOT_KNOWN)?;
                if xa == xb {
                    // every lane holds it
                    self.map.insert(number, [xa, xa]);
                    return Ok(());
                }
                let (i1t, i32t) = (self.m.int(1), self.m.int(32));
                let (k31, k32) = (self.m.i32(31), self.m.i32(32));
                let mut read = |p: &mut Self, lane: V| {
                    let within = p.m.make(output, i32t, Op::Bin(Bin::And, lane, k31, 0));
                    let make_result = p.m.make(
                        output,
                        type_id,
                        Op::Call(this_number, vec![arguments[0], xa, within]),
                    );
                    let result = p.m.make(
                        output,
                        type_id,
                        Op::Call(this_number, vec![arguments[0], xb, within]),
                    );
                    let low = p.m.make(output, i1t, Op::Cmp(pred::IULT, lane, k32));
                    p.m.make(output, type_id, Op::Select(low, make_result, result))
                };
                let (la, lb) = (self.at(lane, 0), self.at(lane, 1));
                let read_result = read(self, la);
                let b = if la == lb {
                    read_result
                } else {
                    read(self, lb)
                };
                self.map.insert(number, [read_result, b]);
            }
            WAVE_ACTIVE_OP | WAVE_ACTIVE_BIT => {
                self.m.insts[number as usize].op = with(xa);
                output.push(number);
                let first = V::Inst(number);
                let b = if xa == xb {
                    first
                } else {
                    self.m.make(output, type_id, with(xb))
                };
                let operation = arguments
                    .get(2)
                    .and_then(|&argument| self.m.int_value(argument))
                    .ok_or(REDUCTION)?;
                let both = match (code, operation) {
                    (WAVE_ACTIVE_OP, 0) => {
                        self.m.make(output, type_id, Op::Bin(Bin::Add, first, b, 0))
                    }
                    (WAVE_ACTIVE_OP, 2 | 3) => {
                        let float = self.m.types[type_id.0 as usize] == TypeDef::Float;
                        let unsigned = arguments
                            .get(3)
                            .and_then(|&argument| self.m.int_value(argument))
                            == Some(1);
                        // FMax 35, FMin 36, IMax 37, IMin 38, UMax 39, UMin 40
                        let binary = match (float, unsigned, operation == 3) {
                            (true, _, true) => 35,
                            (true, _, false) => 36,
                            (false, false, true) => 37,
                            (false, false, false) => 38,
                            (false, true, true) => 39,
                            (false, true, false) => 40,
                        };
                        let dx_function_result = self.m.dx_func(
                            if float { "binary.f32" } else { "binary.i32" },
                            Attr::ReadNone,
                            type_id,
                            &[type_id, type_id],
                        );
                        let i32_result = self.m.i32(binary);
                        self.m.make(
                            output,
                            type_id,
                            Op::Call(dx_function_result, vec![i32_result, first, b]),
                        )
                    }
                    (WAVE_ACTIVE_BIT, 0) => {
                        self.m.make(output, type_id, Op::Bin(Bin::And, first, b, 0))
                    }
                    (WAVE_ACTIVE_BIT, 1) => {
                        self.m.make(output, type_id, Op::Bin(Bin::Or, first, b, 0))
                    }
                    (WAVE_ACTIVE_BIT, 2) => {
                        self.m.make(output, type_id, Op::Bin(Bin::Xor, first, b, 0))
                    }
                    _ => return Err(REDUCTION),
                };
                self.map.insert(number, [both, both]);
            }
            WAVE_PREFIX_OP => {
                self.m.insts[number as usize].op = with(xa);
                output.push(number);
                let sfx = match self.m.types[type_id.0 as usize] {
                    TypeDef::Int(32) => "i32",
                    TypeDef::Float => "f32",
                    TypeDef::Double => "f64",
                    _ => return Err(REDUCTION),
                };
                let i8t = self.m.int(8);
                let dx_function_result = self.m.dx_func(
                    &format!("waveActiveOp.{sfx}"),
                    Attr::NoUnwind,
                    type_id,
                    &[type_id, i8t, i8t],
                );
                let (k, running_sum) = (self.m.i32(WAVE_ACTIVE_OP as u32), self.m.i8(0));
                let sign = arguments.get(3).copied().ok_or(NOT_KNOWN)?;
                let total = self.m.make(
                    output,
                    type_id,
                    Op::Call(dx_function_result, vec![k, xa, running_sum, sign]),
                );
                let below = self.m.make(output, type_id, with(xb));
                let second = self
                    .m
                    .make(output, type_id, Op::Bin(Bin::Add, total, below, 0));
                self.map.insert(number, [V::Inst(number), second]);
            }
            _ => return Err(NOT_KNOWN),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Built {
        m: Module,
        lds: V,
        lane: V,
    }

    fn console_wave() -> Built {
        let mut module = Module::default();
        let record = module.new_block();
        let i32t = module.int(32);
        let arr = module.array(16, i32t);
        let lds = module.global("lds", arr, GROUP_SHARED);
        let dx_function_result = module.dx_func("waveGetLaneIndex", Attr::ReadOnly, i32t, &[]);
        let code = module.i32(WAVE_LANE_INDEX as u32);
        let lane = module.call(record, V::Func(dx_function_result), vec![code]);
        Built {
            m: module,
            lds,
            lane,
        }
    }

    fn guarded_counter(
        assembled: &mut Built,
        origin: usize,
        dword: u32,
        extra: bool,
        both_halves: bool,
    ) -> (usize, V) {
        let m = &mut assembled.m;
        let (region, join) = (m.new_block(), m.new_block());
        let some = if both_halves {
            let (single, zero) = (m.i32(1), m.i32(0));
            let odd = m.bin(origin, Bin::And, assembled.lane, single);
            m.cmp(origin, pred::EQ, odd, zero)
        } else {
            let k16 = m.i32(16);
            m.cmp(origin, pred::IULT, assembled.lane, k16)
        };
        m.terminate(origin, Term::CondBr(some, region, join));
        let (single, zero) = (m.i32(1), m.i32(0));
        let location = m.i32(dword);
        let pointer = m.element(region, assembled.lds, location);
        let previous = m.atomic(region, Rmw::Add, pointer, single);
        if extra {
            m.atomic(region, Rmw::Add, pointer, previous);
        }
        m.terminate(region, Term::Br(join));
        let i32t = m.int(32);
        let visited = m.phi(join, i32t);
        m.set_phi(visited, vec![(previous, region), (zero, origin)]);
        let k8 = m.i32(8);
        let slot = m.bin(join, Bin::Add, assembled.lane, k8);
        let output = m.element(join, assembled.lds, slot);
        m.store(join, output, visited);
        (join, previous)
    }

    fn in_order(module: &Module, subject: fn(&Op) -> bool) -> Vec<(u32, usize)> {
        let (rpo, _, _) = module.analyze();
        rpo.iter()
            .flat_map(|&this_rpo| {
                module.blocks[this_rpo]
                    .body
                    .iter()
                    .map(move |&this_body| (this_body, this_rpo))
            })
            .filter(|&(item, _)| subject(&module.insts[item as usize].op))
            .collect()
    }

    fn reads(module: &Module, of: V, origin: V) -> bool {
        let V::Inst(instruction) = of else {
            return false;
        };
        let mut hit = false;
        for_each_operand(&module.insts[instruction as usize].op, |v| {
            hit |= v == origin
        });
        hit
    }

    #[test]
    fn returning_lds_atomics_in_per_lane_branches_pair_in_lane_order() {
        let mut console_wave_result = console_wave();
        let (mid, first) = guarded_counter(&mut console_wave_result, 0, 2, false, false);
        let (finish, second) = guarded_counter(&mut console_wave_result, mid, 3, false, false);
        console_wave_result.m.terminate(finish, Term::Ret);

        console_wave_result
            .m
            .pair_lanes(None)
            .expect("lone returning atomics in per-lane branches pair");

        let atomics = in_order(&console_wave_result.m, |op| matches!(op, Op::AtomicRmw(..)));
        assert_eq!(
            atomics.len(),
            4,
            "each console atomic runs once per lane of the thread"
        );
        let ids: Vec<V> = atomics.iter().map(|&(item, _)| V::Inst(item)).collect();
        assert_eq!(
            ids[0], first,
            "the first lanes take the first counter before the second lanes"
        );
        assert_eq!(
            ids[2], second,
            "the second counter comes after both lanes took the first"
        );
        for (a, another) in [(0, 1), (2, 3)] {
            assert_ne!(
                atomics[a].1, atomics[another].1,
                "the second lanes count in their own copy of the branch"
            );
            let (Op::AtomicRmw(_, pa, _), Op::AtomicRmw(_, pb, _)) = (
                &console_wave_result.m.insts[atomics[a].0 as usize].op,
                &console_wave_result.m.insts[atomics[another].0 as usize].op,
            ) else {
                unreachable!()
            };
            let place = |p: &V| match p {
                V::Inst(instruction) => {
                    match &console_wave_result.m.insts[*instruction as usize].op {
                        Op::Gep(_, base, location) => Some((*base, location.clone())),
                        _ => None,
                    }
                }
                _ => None,
            };
            assert!(place(pa).is_some());
            assert_eq!(place(pa), place(pb), "both lanes count on the same dword");
        }
        let stores = in_order(&console_wave_result.m, |op| matches!(op, Op::Store(..)));
        assert_eq!(
            stores.len(),
            4,
            "every lane stores what its own counter gave it"
        );
        for (index, &(store, _)) in stores.iter().enumerate() {
            let Op::Store(_, value) = console_wave_result.m.insts[store as usize].op else {
                unreachable!()
            };
            assert!(
                reads(&console_wave_result.m, value, ids[index]),
                "store {index} reads the counter of its own lane"
            );
            for (another, &identifier) in ids
                .iter()
                .enumerate()
                .filter(|&(another, _)| another != index)
            {
                assert!(
                    !reads(&console_wave_result.m, value, identifier),
                    "store {index} does not read the counter of atomic {another}"
                );
            }
        }
    }

    fn at_lane(module: &Module, v: V, lane: i64) -> Option<i64> {
        if let Some(k) = module.int_value(v) {
            return Some(k);
        }
        let V::Inst(instruction) = v else { return None };
        if module.dx_code(instruction) == Some(WAVE_LANE_INDEX) {
            return Some(lane);
        }
        match module.insts[instruction as usize].op {
            Op::Bin(operation, left, right, _) => {
                let (left, right) = (at_lane(module, left, lane)?, at_lane(module, right, lane)?);
                match operation {
                    Bin::Add => Some(left + right),
                    Bin::And => Some(left & right),
                    _ => None,
                }
            }
            Op::Cmp(p, left, right) if p == pred::EQ => Some(i64::from(
                at_lane(module, left, lane)? == at_lane(module, right, lane)?,
            )),
            Op::Cmp(p, left, right) if p == pred::IULT => Some(i64::from(
                at_lane(module, left, lane)? < at_lane(module, right, lane)?,
            )),
            _ => None,
        }
    }

    fn entered_at(module: &Module, block: usize, lane: i64) -> Option<bool> {
        let (_, predicates, _) = module.analyze();
        let &[origin] = predicates[block].as_slice() else {
            return None;
        };
        let Some(Term::CondBr(c, t, f)) = module.blocks[origin].term else {
            return None;
        };
        let holds = at_lane(module, c, lane)? != 0;
        (t != f).then_some(holds == (t == block))
    }

    #[test]
    fn a_returning_lds_atomic_both_halves_take_runs_once_in_each_lane_in_lane_order() {
        let mut console_wave_result = console_wave();
        let (finish, first) = guarded_counter(&mut console_wave_result, 0, 2, false, true);
        console_wave_result.m.terminate(finish, Term::Ret);

        console_wave_result
            .m
            .pair_lanes(None)
            .expect("a lone returning atomic in a per-lane branch pairs");

        let atomics = in_order(&console_wave_result.m, |op| matches!(op, Op::AtomicRmw(..)));
        assert_eq!(
            atomics.len(),
            2,
            "one copy of the atomic per lane of the thread"
        );
        assert_eq!(
            V::Inst(atomics[0].0),
            first,
            "the first lane takes the counter first"
        );
        for lane in 0..32 {
            let even = lane % 2 == 0;
            assert_eq!(
                entered_at(&console_wave_result.m, atomics[0].1, lane),
                Some(even),
                "console lane {lane}"
            );
            assert_eq!(
                entered_at(&console_wave_result.m, atomics[1].1, lane),
                Some(even),
                "console lane {}",
                lane + 32
            );
        }
        let stores = in_order(&console_wave_result.m, |op| matches!(op, Op::Store(..)));
        assert_eq!(
            stores.len(),
            2,
            "each lane stores what its own atomic returned"
        );
        for (index, &(store, _)) in stores.iter().enumerate() {
            let Op::Store(_, value) = console_wave_result.m.insts[store as usize].op else {
                unreachable!()
            };
            assert!(
                reads(&console_wave_result.m, value, V::Inst(atomics[index].0)),
                "store {index} reads its own lane's atomic"
            );
            assert!(
                !reads(&console_wave_result.m, value, V::Inst(atomics[1 - index].0)),
                "store {index} does not read the other lane's"
            );
        }
    }

    fn returning_lds_atomic_in_a_per_lane_branch(looped: bool) -> Result<(), Why> {
        let mut console_wave_result = console_wave();
        let m = &mut console_wave_result.m;
        let (content, join) = (m.new_block(), m.new_block());
        let k16 = m.i32(16);
        let some = m.cmp(0, pred::IULT, console_wave_result.lane, k16);
        m.terminate(0, Term::CondBr(some, content, join));
        let (single, zero, location) = (m.i32(1), m.i32(0), m.i32(2));
        let pointer = m.element(content, console_wave_result.lds, location);
        let previous = m.atomic(content, Rmw::Add, pointer, single);
        if looped {
            let k3 = m.i32(3);
            let again = m.cmp(content, pred::IULT, previous, k3);
            m.terminate(content, Term::CondBr(again, content, join));
        } else {
            m.terminate(content, Term::Br(join));
        }
        let i32t = m.int(32);
        let visited = m.phi(join, i32t);
        m.set_phi(visited, vec![(previous, content), (zero, 0)]);
        let k8 = m.i32(8);
        let slot = m.bin(join, Bin::Add, console_wave_result.lane, k8);
        let output = m.element(join, console_wave_result.lds, slot);
        m.store(join, output, visited);
        m.terminate(join, Term::Ret);
        console_wave_result.m.pair_lanes(None)
    }

    #[test]
    fn a_returning_lds_atomic_in_a_loop_inside_a_per_lane_branch_stays_refused() {
        assert_eq!(returning_lds_atomic_in_a_per_lane_branch(false), Ok(()));
        assert_eq!(
            returning_lds_atomic_in_a_per_lane_branch(true),
            Err(SHARED_IN_REGION)
        );
    }

    fn dead_lds_updates_in_a_per_lane_branch(second: Rmw, dword: u32) -> Result<(), Why> {
        let mut console_wave_result = console_wave();
        let m = &mut console_wave_result.m;
        let (region, join) = (m.new_block(), m.new_block());
        let k16 = m.i32(16);
        let some = m.cmp(0, pred::IULT, console_wave_result.lane, k16);
        m.terminate(0, Term::CondBr(some, region, join));
        let (single, ten, first, another) = (m.i32(1), m.i32(10), m.i32(2), m.i32(dword));
        let pointer = m.element(region, console_wave_result.lds, first);
        m.atomic(region, Rmw::Add, pointer, single);
        let pointer = m.element(region, console_wave_result.lds, another);
        m.atomic(region, second, pointer, ten);
        m.terminate(region, Term::Br(join));
        m.terminate(join, Term::Ret);
        console_wave_result.m.pair_lanes(None)
    }

    #[test]
    fn dead_lds_updates_of_different_kinds_on_one_dword_pair_one_update_at_a_time() {
        assert_eq!(dead_lds_updates_in_a_per_lane_branch(Rmw::UMax, 2), Ok(()));
        assert_eq!(
            dead_lds_updates_in_a_per_lane_branch(Rmw::Add, 2),
            Ok(()),
            "updates of one kind commute"
        );
        assert_eq!(
            dead_lds_updates_in_a_per_lane_branch(Rmw::UMax, 3),
            Ok(()),
            "updates on distinct dwords"
        );
    }

    #[test]
    fn two_returning_lds_atomics_in_one_per_lane_branch_pair_one_atomic_at_a_time() {
        let mut console_wave_result = console_wave();
        let (finish, first) = guarded_counter(&mut console_wave_result, 0, 2, true, false);
        console_wave_result.m.terminate(finish, Term::Ret);

        console_wave_result
            .m
            .pair_lanes(None)
            .expect("a straight per-lane branch of two returning atomics pairs");

        let atomics = in_order(&console_wave_result.m, |op| matches!(op, Op::AtomicRmw(..)));
        assert_eq!(
            atomics.len(),
            4,
            "each console atomic runs once per lane of the thread"
        );
        assert_eq!(
            V::Inst(atomics[0].0),
            first,
            "the first lanes take the first atomic before anything else"
        );
        let blocks: HashSet<usize> = atomics.iter().map(|&(_, block)| block).collect();
        assert_eq!(
            blocks.len(),
            4,
            "every lane runs every atomic under its own branch"
        );
        for (k, lane_a) in [(0, true), (1, false), (2, true), (3, false)] {
            assert_eq!(
                entered_at(&console_wave_result.m, atomics[k].1, 0),
                Some(lane_a),
                "atomic {k} belongs to the lane in its turn"
            );
        }
        for (second, owned, another) in [(2, 0, 1), (3, 1, 0)] {
            let Op::AtomicRmw(_, _, value) =
                console_wave_result.m.insts[atomics[second].0 as usize].op
            else {
                unreachable!()
            };
            let owned = V::Inst(atomics[owned].0);
            assert!(
                value == owned || reads(&console_wave_result.m, value, owned),
                "atomic {second} adds what its own lane's first atomic gave"
            );
            assert!(
                !reads(&console_wave_result.m, value, V::Inst(atomics[another].0)),
                "atomic {second} does not add the other lane's"
            );
        }
    }

    #[test]
    fn two_stores_in_a_branching_per_lane_region_stay_refused() {
        let mut console_wave_result = console_wave();
        let m = &mut console_wave_result.m;
        let (outer, nested, join) = (m.new_block(), m.new_block(), m.new_block());
        let (zero, k16, k8) = (m.i32(0), m.i32(16), m.i32(8));
        let some = m.cmp(0, pred::IULT, console_wave_result.lane, k16);
        m.terminate(0, Term::CondBr(some, outer, join));
        let pointer = m.element(outer, console_wave_result.lds, console_wave_result.lane);
        m.store(outer, pointer, zero);
        let fewer = m.cmp(outer, pred::IULT, console_wave_result.lane, k8);
        m.terminate(outer, Term::CondBr(fewer, nested, join));
        let location = m.bin(nested, Bin::Add, console_wave_result.lane, k8);
        let pointer = m.element(nested, console_wave_result.lds, location);
        m.store(nested, pointer, zero);
        m.terminate(nested, Term::Br(join));
        m.terminate(join, Term::Ret);
        assert_eq!(
            console_wave_result.m.pair_lanes(None),
            Err(SHARED_IN_REGION)
        );
    }

    #[test]
    fn non_shared_memory_without_initializer_stays_refused() {
        let mut console_wave_result = console_wave();
        let i32t = console_wave_result.m.int(32);
        let arr = console_wave_result.m.array(4, i32t);
        console_wave_result.m.global("private", arr, 0);
        console_wave_result.m.terminate(0, Term::Ret);
        assert_eq!(console_wave_result.m.pair_lanes(None), Err(MEMORY));
    }

    fn two_stores_behind_first_lane(byte_in_branch: bool) -> Result<(), Why> {
        let mut console_wave_result = console_wave();
        let m = &mut console_wave_result.m;
        let (region, join) = (m.new_block(), m.new_block());
        let zero = m.i32(0);
        let first = m.cmp(0, pred::EQ, console_wave_result.lane, zero);
        let byte = if byte_in_branch {
            m.select(0, first, zero, console_wave_result.lane)
        } else {
            m.select(0, first, console_wave_result.lane, zero)
        };
        m.terminate(0, Term::CondBr(first, region, join));
        let k2 = m.i32(2);
        for displacement in [16, 20] {
            let displacement = m.i32(displacement);
            let location = m.bin(region, Bin::Add, byte, displacement);
            let dword = m.bin(region, Bin::LShr, location, k2);
            let pointer = m.element(region, console_wave_result.lds, dword);
            m.store(region, pointer, zero);
        }
        m.terminate(region, Term::Br(join));
        m.terminate(join, Term::Ret);
        console_wave_result.m.pair_lanes(None)
    }

    #[test]
    fn stores_at_places_the_branch_condition_fixes_pair() {
        assert_eq!(two_stores_behind_first_lane(true), Ok(()));
    }

    #[test]
    fn stores_at_places_the_branch_condition_leaves_open_pair_one_store_at_a_time() {
        let mut console_wave_result = console_wave();
        let m = &mut console_wave_result.m;
        let (region, join) = (m.new_block(), m.new_block());
        let (zero, k2) = (m.i32(0), m.i32(2));
        let first = m.cmp(0, pred::EQ, console_wave_result.lane, zero);
        let byte = m.select(0, first, console_wave_result.lane, zero);
        m.terminate(0, Term::CondBr(first, region, join));
        let mut console = Vec::new();
        for displacement in [16, 20] {
            let displacement = m.i32(displacement);
            let location = m.bin(region, Bin::Add, byte, displacement);
            let dword = m.bin(region, Bin::LShr, location, k2);
            let pointer = m.element(region, console_wave_result.lds, dword);
            m.store(region, pointer, zero);
            console.push(*m.blocks[region].body.last().unwrap());
        }
        m.terminate(region, Term::Br(join));
        m.terminate(join, Term::Ret);

        console_wave_result
            .m
            .pair_lanes(None)
            .expect("two stores at open places in a straight per-lane branch pair");

        let stores = in_order(&console_wave_result.m, |op| matches!(op, Op::Store(..)));
        assert_eq!(
            stores.len(),
            4,
            "each console store runs once per lane of the thread"
        );
        assert_eq!(
            [stores[0].0, stores[2].0],
            [console[0], console[1]],
            "the first lanes store in console order"
        );
        let blocks: HashSet<usize> = stores.iter().map(|&(_, block)| block).collect();
        assert_eq!(
            blocks.len(),
            4,
            "every lane runs every store under its own branch"
        );
        for (k, lane_a) in [(0, true), (1, false), (2, true), (3, false)] {
            assert_eq!(
                entered_at(&console_wave_result.m, stores[k].1, 0),
                Some(lane_a),
                "store {k} belongs to the lane in its turn"
            );
        }
    }

    #[test]
    fn a_place_made_before_the_first_access_is_made_again_for_the_next_one_not_joined() {
        let mut b = console_wave();
        let m = &mut b.m;
        let (region, join) = (m.new_block(), m.new_block());
        let (single, k16) = (m.i32(1), m.i32(16));
        let some = m.cmp(0, pred::IULT, b.lane, k16);
        m.terminate(0, Term::CondBr(some, region, join));
        let first = m.element(region, b.lds, b.lane);
        let second = m.element(region, b.lds, k16);
        let previous = m.atomic(region, Rmw::Add, first, single);
        m.store(region, second, previous);
        m.terminate(region, Term::Br(join));
        m.terminate(join, Term::Ret);

        b.m.pair_lanes(None)
            .expect("a straight per-lane branch of an atomic and a store pairs");

        let pointer_phis = in_order(&b.m, |op| matches!(op, Op::Phi(..)))
            .into_iter()
            .filter(|&(i, _)| {
                matches!(
                    b.m.types[b.m.insts[i as usize].ty.0 as usize],
                    TypeDef::Ptr(..)
                )
            });
        assert_eq!(
            pointer_phis.count(),
            0,
            "a group memory place is never joined from a lane that skipped it"
        );
        let stores = in_order(&b.m, |op| matches!(op, Op::Store(..)));
        assert_eq!(
            stores.len(),
            2,
            "each lane stores what its own atomic returned"
        );
        let atomics = in_order(&b.m, |op| matches!(op, Op::AtomicRmw(..)));
        for (index, &(store, _)) in stores.iter().enumerate() {
            let Op::Store(_, value) = b.m.insts[store as usize].op else {
                unreachable!()
            };
            assert!(
                reads(&b.m, value, V::Inst(atomics[index].0)),
                "store {index} writes its own lane's count"
            );
        }
        let accesses: Vec<bool> =
            in_order(&b.m, |op| matches!(op, Op::AtomicRmw(..) | Op::Store(..)))
                .iter()
                .map(|&(i, _)| matches!(b.m.insts[i as usize].op, Op::Store(..)))
                .collect();
        assert_eq!(
            accesses,
            [false, false, true, true],
            "both lanes count before either stores, as the console wave does"
        );
    }
}
