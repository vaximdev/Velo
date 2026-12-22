use super::pressure::post_dominators;
use super::wavec_barriers::{LdsRegion, TidVal};
use super::*;
use crate::emit::bitcode::{LdsState, Rmw};

const MAX_SLOTS: usize = 16;
const SYNC_AND_TGSM: u32 = 9;

#[derive(Clone, Copy)]
enum Access {
    Read(u32),
    Write(u32),
    Update(u32),
}

impl Access {
    fn read(self) -> Option<u32> {
        match self {
            Self::Read(k) | Self::Update(k) => Some(k),
            Self::Write(_) => None,
        }
    }

    fn write(self) -> Option<u32> {
        match self {
            Self::Write(k) | Self::Update(k) => Some(k),
            Self::Read(_) => None,
        }
    }
}

struct DynamicWrite {
    block: Option<usize>,
    region: LdsRegion,
    conditional: bool,
}

impl DynamicWrite {
    fn may_cover(&self, tree: &Tree, read: usize, slot: u32) -> bool {
        let Some(block) = self.block else {
            return false;
        };
        // The first visit to a dominator necessarily precedes the write, even in a loop.
        if !matches!(self.region, LdsRegion::Top) && read != block && tree.dominates(read, block) {
            return false;
        }
        region_holds(&self.region, slot) && (!self.conditional || tree.dominates(block, read))
    }
}

struct Accesses {
    by_block: Vec<Vec<Access>>,
    dynamic: Vec<DynamicWrite>,
    minima: HashMap<u32, u32>,
}

struct Slots(Vec<u32>);

impl Slots {
    fn bit(&self, number: u32) -> Option<usize> {
        self.0.binary_search(&number).ok()
    }

    fn set(&self, current_state: &mut [u64], number: u32) {
        if let Some(i) = self.bit(number) {
            current_state[i / 64] |= 1 << (i % 64);
        }
    }

    fn has(&self, current_state: &[u64], number: u32) -> bool {
        self.bit(number)
            .is_some_and(|value| current_state[value / 64] & (1 << (value % 64)) != 0)
    }
}

fn region_holds(region: &LdsRegion, number: u32) -> bool {
    match region {
        LdsRegion::Exact(bit_pattern) => bit_pattern
            .get(number as usize / 64)
            .is_some_and(|bit| bit & (1 << (number % 64)) != 0),
        LdsRegion::Interval(low, high) => (*low..=*high).contains(&number),
        LdsRegion::Top => true,
    }
}

fn postdominates(ipdom: &[usize], number: usize, mut this_number: usize) -> bool {
    loop {
        if this_number == number {
            return true;
        }
        match ipdom.get(this_number) {
            Some(&following) if following != this_number && following != usize::MAX => {
                this_number = following
            }
            _ => return false,
        }
    }
}

impl Module {
    pub(super) fn pass_lds_init(&mut self, context: &OptContext) -> bool {
        if !context.is_compute || self.blocks.is_empty() {
            return false;
        }
        let LdsState::Valid { global, dwords } = self.resolve_lds_state() else {
            return false;
        };
        let tree = self.dominator_tree();
        let group = match context.threads {
            // Pairing already halves NumThreads and spells lane B as lane A + 32.
            Some(this_threads)
                if context.host_wave == 32 && (!self.lane_pairs || this_threads == [32, 1, 1]) =>
            {
                this_threads.iter().product()
            }
            _ => 0,
        };
        let Some(accesses) = self.lds_slot_accesses(&tree, global, dwords, group) else {
            return false;
        };
        let slots = self.unwritten_lds_reads(context, &tree, &accesses, group);
        if slots.is_empty() || slots.len() > MAX_SLOTS {
            return false;
        }
        let shared = slots.iter().any(|&slot| {
            accesses
                .by_block
                .iter()
                .flatten()
                .any(|item| item.write() == Some(slot))
                || accesses
                    .dynamic
                    .iter()
                    .any(|this_dynamic| region_holds(&this_dynamic.region, slot))
        });
        self.init_lds_slots_at_entry(global, &slots, shared, &accesses.minima);
        true
    }

    // Guarded DS instructions keep the inactive address in the other select arm.
    fn lds_index_range(
        &self,
        index: V,
        lock_guard: Option<V>,
        group: u32,
        depth: u8,
        selected: &mut bool,
    ) -> (u32, u32) {
        const UNKNOWN: (u32, u32) = (0, u32::MAX);
        if let Some((32, n)) = self.int_k(index) {
            return (n as u32, n as u32);
        }
        let V::Inst(instruction) = index else {
            return UNKNOWN;
        };
        if depth == 0 {
            return UNKNOWN;
        }
        let mut bounds = |v| self.lds_index_range(v, lock_guard, group, depth - 1, selected);
        match self.insts[instruction as usize].op {
            Op::Select(c, yes, _)
                if lock_guard
                    .is_some_and(|this_lock_guard| self.wc_implies(this_lock_guard, c)) =>
            {
                let span = bounds(yes);
                *selected = true;
                span
            }
            Op::Bin(Bin::Add, left, right, _) => {
                let (al, ah) = bounds(left);
                let (bl, bh) = bounds(right);
                ah.checked_add(bh).map_or(UNKNOWN, |high| (al + bl, high))
            }
            Op::Bin(Bin::Or, left, right, _) => (bounds(left).0.max(bounds(right).0), u32::MAX),
            Op::Bin(Bin::LShr, left, right, _) => {
                let Some((32, n @ 0..32)) = self.int_k(right) else {
                    return UNKNOWN;
                };
                let (low, high) = bounds(left);
                (low >> n, high >> n)
            }
            _ => self.wc_u32_interval(index, group, depth).unwrap_or(UNKNOWN),
        }
    }

    // The same predicate selects both the active byte address and the load result.
    fn masked_lds_read(&self, number: usize, load: u32, index: V) -> Option<u32> {
        let op = |v| match v {
            V::Inst(instruction) => Some(&self.insts[instruction as usize].op),
            _ => None,
        };
        let Op::Select(valid, raw_value, _) = *op(index)? else {
            return None;
        };
        let Op::Bin(Bin::LShr, raw_bytes, shift, _) = *op(raw_value)? else {
            return None;
        };
        let Op::Select(active, address, _) = *op(raw_bytes)? else {
            return None;
        };
        let (32, displacement) = self.int_k(address)? else {
            return None;
        };
        if self.int_k(shift) != Some((32, 2)) {
            return None;
        }
        self.blocks[number].body.iter().any(|&id| {
            matches!(self.insts[id as usize].op, Op::Select(c, value, _) if c == active
                && matches!(op(value), Some(Op::Select(g, V::Inst(i), _)) if *g == valid && *i == load))
        }).then_some((displacement >> 2) as u32)
    }

    fn lds_slot_accesses(
        &self,
        tree: &Tree,
        global: V,
        dwords: u32,
        group: u32,
    ) -> Option<Accesses> {
        let mut by_block = vec![Vec::new(); self.blocks.len()];
        let mut dynamic = Vec::new();
        let mut minima = HashMap::default();
        let mut literals = HashMap::default();
        let mut uses = None;
        for &item in &tree.order {
            let lock_guard = match tree.preds[item].as_slice() {
                &[p] => match self.blocks[p].term {
                    Some(Term::CondBr(c, t, f)) if t == item && f != item => Some(c),
                    _ => None,
                },
                _ => None,
            };
            for &id in &self.blocks[item].body {
                let (pointer, access, writes): (V, fn(u32) -> Access, bool) =
                    match self.insts[id as usize].op {
                        Op::Load(load) => (load, Access::Read, false),
                        Op::Store(p, _) => (p, Access::Write, true),
                        Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, _, _) => (p, Access::Update, true),
                        _ => continue,
                    };
                if !self.wc_is_lds_ptr(pointer) {
                    continue;
                }
                let index = self.wc_lds_gep(pointer, global)?;
                if matches!(self.insts[id as usize].op, Op::AtomicRmw(Rmw::Add, ..))
                    && uses.get_or_insert_with(|| self.operand_use_counts())[id as usize] == 0
                {
                    // A discarded fetch-add is neither an observed value nor an initializer.
                    let region = match self.int_k(index) {
                        Some((32, k)) if k < u64::from(dwords) => {
                            LdsRegion::Interval(k as u32, k as u32)
                        }
                        Some(_) => return None,
                        None => self.wc_lds_store_region(index, None, None, group),
                    };
                    dynamic.push(DynamicWrite {
                        block: None,
                        region,
                        conditional: false,
                    });
                    continue;
                }
                match self.int_k(index) {
                    Some((32, k)) if k < u64::from(dwords) => {
                        let slot = k as u32;
                        by_block[item].push(access(slot));
                        if let Op::Store(_, v) = self.insts[id as usize].op
                            && let Some((32, value)) = self.int_k(v)
                        {
                            literals.entry(slot).or_insert(value as u32);
                        }
                    }
                    Some(_) => return None,
                    None if writes => {
                        let mut selected = false;
                        let (low, high) =
                            self.lds_index_range(index, lock_guard, group, 10, &mut selected);
                        let structural = lock_guard.is_some_and(|this_lock_guard| {
                            let mut memo = HashMap::default();
                            if low == high
                                && matches!(self.insts[id as usize].op, Op::Store(..))
                                && let V::Inst(instruction) = this_lock_guard
                                && let Op::Bin(Bin::And, x, y, _) =
                                    self.insts[instruction as usize].op
                            {
                                return [x, y].iter().any(|&this_item| {
                                    self.thread_structural(this_item, 32, &mut memo)
                                });
                            }
                            self.thread_structural(this_lock_guard, 32, &mut memo)
                        });
                        if low == high && low < dwords && !structural {
                            by_block[item].push(access(low));
                            if matches!(self.insts[id as usize].op, Op::AtomicRmw(Rmw::UMin, ..)) {
                                minima.insert(low, literals.get(&low).copied().unwrap_or(u32::MAX));
                            }
                            continue;
                        }
                        // Paired conditional scatters can involve distinct active masks for A and B.
                        let region = if self.lane_pairs && lock_guard.is_some() && low != high {
                            LdsRegion::Top
                        } else {
                            match self.wc_lds_store_region(index, None, None, group) {
                                LdsRegion::Top => LdsRegion::Interval(low, high),
                                r => r,
                            }
                        };
                        let conditional = selected && !structural && !self.lane_pairs;
                        dynamic.push(DynamicWrite {
                            block: Some(item),
                            region,
                            conditional,
                        });
                    }
                    None => {
                        if let Some(slot) = self.masked_lds_read(item, id, index)
                            && slot < dwords
                        {
                            by_block[item].push(Access::Read(slot));
                        }
                    }
                }
            }
        }
        Some(Accesses {
            by_block,
            dynamic,
            minima,
        })
    }

    fn unwritten_lds_reads(
        &self,
        context: &OptContext,
        tree: &Tree,
        accesses: &Accesses,
        group: u32,
    ) -> Vec<u32> {
        let mut candidates: Vec<u32> = accesses
            .by_block
            .iter()
            .flatten()
            .filter_map(|item| item.read())
            .collect();
        candidates.sort_unstable();
        candidates.dedup();
        if candidates.is_empty() {
            return candidates;
        }
        let uniform = UniformAnalysis::new(self, Scope::of_context(context));
        if !uniform.reducible() {
            return Vec::new();
        }
        let slots = Slots(candidates);
        let ipdom = post_dominators(self, tree);
        let full = self.full_blocks(tree, &ipdom, &uniform);
        let mut joined = vec![Vec::new(); self.blocks.len()];
        for &item in &tree.order {
            let stored: Vec<u32> = accesses.by_block[item]
                .iter()
                .filter_map(|this_item| this_item.write())
                .filter(|&this_item| slots.bit(this_item).is_some())
                .collect();
            if !stored.is_empty()
                && let Some(j) = self.write_join(tree, &ipdom, &full, item, group)
            {
                joined[j].extend(stored);
            }
        }
        let data_words = slots.0.len().div_ceil(64);
        let mut output: Vec<Option<Vec<u64>>> = vec![None; self.blocks.len()];
        let entry_state = |number: usize, output: &[Option<Vec<u64>>]| -> Option<Vec<u64>> {
            let mut current_state = if number == 0 {
                vec![0; data_words]
            } else {
                let mut met: Option<Vec<u64>> = None;
                for item in tree.preds[number]
                    .iter()
                    .filter_map(|&predicate| output[predicate].as_ref())
                {
                    met = Some(match met {
                        None => item.clone(),
                        Some(this_met) => this_met
                            .iter()
                            .zip(item)
                            .map(|(left, right)| left & right)
                            .collect(),
                    });
                }
                met?
            };
            for &item in &joined[number] {
                slots.set(&mut current_state, item);
            }
            Some(current_state)
        };
        let mut modified = true;
        while modified {
            modified = false;
            for &item in &tree.order {
                let Some(mut current_state) = entry_state(item, &output) else {
                    continue;
                };
                for inner_item in accesses.by_block[item]
                    .iter()
                    .filter_map(|this_item| this_item.write())
                {
                    slots.set(&mut current_state, inner_item);
                }
                if output[item].as_ref() != Some(&current_state) {
                    output[item] = Some(current_state);
                    modified = true;
                }
            }
        }
        let mut unwritten = Vec::new();
        for &item in &tree.order {
            let Some(mut current_state) = entry_state(item, &output) else {
                continue;
            };
            for &this_item in &accesses.by_block[item] {
                if let Some(this_this_item) = this_item.read()
                    && !slots.has(&current_state, this_this_item)
                    && !accesses
                        .dynamic
                        .iter()
                        .any(|this_dynamic| this_dynamic.may_cover(tree, item, this_this_item))
                {
                    unwritten.push(this_this_item);
                }
                if let Some(this_this_item) = this_item.write() {
                    slots.set(&mut current_state, this_this_item);
                }
            }
        }
        unwritten.sort_unstable();
        unwritten.dedup();
        unwritten
    }

    fn full_blocks(&self, tree: &Tree, ipdom: &[usize], uniform: &UniformAnalysis) -> Vec<bool> {
        let mut full = vec![false; self.blocks.len()];
        let mut memo = HashMap::default();
        full[0] = true;
        for &item in &tree.order[1..] {
            let d = tree.idom[item];
            full[item] = (full[d] && postdominates(ipdom, item, d))
                || match *tree.preds[item].as_slice() {
                    [p] => {
                        full[p]
                            && match self.blocks[p].term {
                                Some(Term::Br(_)) => true,
                                Some(Term::CondBr(c, _, _)) => {
                                    uniform.is_group_at(c, p)
                                        || self.read_only_uniform(c, 32, &mut memo)
                                }
                                _ => false,
                            }
                    }
                    _ => false,
                };
        }
        full
    }

    fn write_join(
        &self,
        tree: &Tree,
        ipdom: &[usize],
        full: &[bool],
        w: usize,
        group: u32,
    ) -> Option<usize> {
        let mut conds = Vec::new();
        let mut memo = HashMap::default();
        let mut a = w;
        while a != 0 {
            let d = tree.idom[a];
            if postdominates(ipdom, a, d) {
                a = d;
                continue;
            }
            let [p] = *tree.preds[a].as_slice() else {
                break;
            };
            let Some(Term::CondBr(c, t, f)) = self.blocks[p].term else {
                break;
            };
            // A lane witnessing !arg also witnesses the false edge of a single-wave vote.
            let c = match self.dx_family(c) {
                Some(("waveAllTrue", [_, argument])) if group == 32 && f == a => *argument,
                _ => c,
            };
            if t == f || !self.thread_structural(c, 16, &mut memo) {
                break;
            }
            conds.push((c, t == a));
            a = p;
        }
        if conds.is_empty() || !full[a] || !self.some_thread_takes(&conds, group) {
            return None;
        }
        let mut j = ipdom[a];
        while j < self.blocks.len() {
            if postdominates(ipdom, j, w) && tree.rpo[j] > tree.rpo[w] && tree.dominates(a, j) {
                return Some(j);
            }
            j = ipdom[j];
        }
        None
    }

    fn some_thread_takes(&self, conds: &[(V, bool)], group: u32) -> bool {
        group == 0
            || (0..group).any(|index| {
                conds.iter().all(
                    |&(item, sense)| match self.wc_eval_tid_expr(item, index, 24) {
                        Some(TidVal::I1(claimed)) => claimed == sense,
                        _ => true,
                    },
                )
            })
    }

    fn thread_structural(&self, v: V, depth: u8, memo: &mut HashMap<V, bool>) -> bool {
        let V::Inst(instruction) = v else {
            return matches!(v, V::Const(_));
        };
        if let Some(&known) = memo.get(&v) {
            return known;
        }
        let structural = depth > 0
            && match &self.insts[instruction as usize].op {
                Op::Bin(Bin::Add, left, right, _)
                    if self.dispatch_offset(*left, *right)
                        || self.dispatch_offset(*right, *left) =>
                {
                    true
                }
                Op::Bin(_, left, right, _) | Op::Cmp(_, left, right) => {
                    self.thread_structural(*left, depth - 1, memo)
                        && self.thread_structural(*right, depth - 1, memo)
                }
                Op::Select(c, left, right) => [*c, *left, *right]
                    .iter()
                    .all(|&item| self.thread_structural(item, depth - 1, memo)),
                Op::Cast(_, first) => self.thread_structural(*first, depth - 1, memo),
                Op::Call(f, arguments) => {
                    let name = self.wc_dx_name(*f);
                    match name.split('.').next().unwrap_or(name) {
                        "flattenedThreadIdInGroup"
                        | "threadIdInGroup"
                        | "threadId"
                        | "groupId"
                        | "waveGetLaneIndex" => true,
                        "waveReadLaneFirst" | "unary" | "unaryBits" | "binary" | "tertiary"
                        | "quaternary" => arguments
                            .iter()
                            .all(|&argument| self.thread_structural(argument, depth - 1, memo)),
                        _ => false,
                    }
                }
                _ => false,
            };
        memo.insert(v, structural);
        structural
    }

    fn dx_family(&self, v: V) -> Option<(&str, &[V])> {
        let V::Inst(instruction) = v else { return None };
        let Op::Call(f, arguments) = &self.insts[instruction as usize].op else {
            return None;
        };
        let name = self.wc_dx_name(*f);
        Some((name.split('.').next().unwrap_or(name), arguments))
    }

    fn dispatch_offset(&self, group: V, displacement: V) -> bool {
        let V::Inst(i) = displacement else {
            return false;
        };
        matches!(self.dx_family(group), Some(("groupId", _)))
            && matches!(self.insts[i as usize].op, Op::Extract(row, _)
                if matches!(self.dx_family(row), Some(("cbufferLoadLegacy", args))
                    if args.get(2).is_some_and(|&r| self.int_k(r).is_some())))
    }

    fn read_only_uniform(&self, v: V, depth: u8, memo: &mut HashMap<V, bool>) -> bool {
        let V::Inst(instruction) = v else {
            return matches!(v, V::Const(_));
        };
        if let Some(&known) = memo.get(&v) {
            return known;
        }
        let uniform = depth > 0
            && match &self.insts[instruction as usize].op {
                Op::Bin(_, left, right, _) | Op::Cmp(_, left, right) => {
                    self.read_only_uniform(*left, depth - 1, memo)
                        && self.read_only_uniform(*right, depth - 1, memo)
                }
                Op::Select(c, left, right) => [*c, *left, *right]
                    .iter()
                    .all(|&item| self.read_only_uniform(item, depth - 1, memo)),
                Op::Cast(_, first) | Op::Extract(first, _) => {
                    self.read_only_uniform(*first, depth - 1, memo)
                }
                Op::Call(..) => match self.dx_family(v) {
                    Some(("groupId", _)) => true,
                    Some((
                        "cbufferLoadLegacy"
                        | "annotateHandle"
                        | "createHandleFromBinding"
                        | "createHandleFromHeap"
                        | "unary"
                        | "unaryBits"
                        | "binary"
                        | "tertiary"
                        | "quaternary",
                        arguments,
                    )) => arguments
                        .iter()
                        .all(|&argument| self.read_only_uniform(argument, depth - 1, memo)),
                    Some(("rawBufferLoad" | "bufferLoad", arguments)) => {
                        arguments
                            .get(1)
                            .is_some_and(|&argument| !self.is_uav_handle(argument))
                            && arguments
                                .iter()
                                .all(|&argument| self.read_only_uniform(argument, depth - 1, memo))
                    }
                    _ => false,
                },
                _ => false,
            };
        memo.insert(v, uniform);
        uniform
    }

    fn init_lds_slots_at_entry(
        &mut self,
        global: V,
        slots: &[u32],
        shared: bool,
        minima: &HashMap<u32, u32>,
    ) {
        let begin = self.blocks[0].body.len();
        for &slot in slots {
            let index = self.i32(slot);
            let pointer = self.element(0, global, index);
            let initial = self.i32(minima.get(&slot).copied().unwrap_or(0));
            self.store(0, pointer, initial);
        }
        if shared && !self.entry_barrier_leads(begin) {
            let (void, i32t) = (self.void(), self.int(32));
            let type_id = self.func_ty(void, vec![i32t, i32t]);
            let barrier = self.function("dx.op.barrier", type_id, Some(Attr::NoDuplicate), false);
            let (operation, chosen_mode) = (self.i32(80), self.i32(SYNC_AND_TGSM));
            self.call(0, barrier, vec![operation, chosen_mode]);
        }
        let renewed: Vec<u32> = self.blocks[0].body.drain(begin..).collect();
        self.blocks[0].body.splice(0..0, renewed);
    }

    fn entry_barrier_leads(&self, finish: usize) -> bool {
        for &identifier in &self.blocks[0].body[..finish] {
            if let Some(chosen_mode) = self.barrier_mode(identifier) {
                return chosen_mode & SYNC_AND_TGSM == SYNC_AND_TGSM;
            }
            if let Op::Load(p) | Op::Store(p, _) | Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, _, _) =
                self.insts[identifier as usize].op
                && self.wc_is_lds_ptr(p)
            {
                return false;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Kit {
        m: Module,
        entry: usize,
        lds: V,
        sink: V,
    }

    fn kit() -> Kit {
        let mut module = Module::default();
        let (void, i32t) = (module.void(), module.int(32));
        let main_ty = module.func_ty(void, vec![]);
        module.ptr(main_ty);
        module.function("main", main_ty, None, true);
        let record = module.new_block();
        let arr = module.array(64, i32t);
        let lds = module.global("lds", arr, 3);
        let sink_ty = module.func_ty(void, vec![i32t, i32t]);
        let sink = module.function(
            "dx.op.bufferStore.i32",
            sink_ty,
            Some(Attr::NoUnwind),
            false,
        );
        Kit {
            m: module,
            entry: record,
            lds,
            sink,
        }
    }

    fn ctx() -> OptContext {
        OptContext {
            is_compute: true,
            threads: Some([64, 1, 1]),
            wave_size: Some(32),
            host_wave: 32,
            total_lds_dwords: 64,
            ..OptContext::default()
        }
    }

    fn dx(module: &mut Module, number: usize, name: &str, attribute: Attr, arguments: &[u32]) -> V {
        let i32t = module.int(32);
        let type_id = module.func_ty(i32t, vec![i32t; arguments.len()]);
        let function_result =
            module.function(&format!("dx.op.{name}"), type_id, Some(attribute), false);
        let arguments = arguments
            .iter()
            .map(|&argument| module.i32(argument))
            .collect();
        module.call(number, function_result, arguments)
    }

    fn tid(module: &mut Module, number: usize) -> V {
        dx(
            module,
            number,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            &[96],
        )
    }

    fn data(module: &mut Module, number: usize) -> V {
        let thread_id_result = tid(module, number);
        let i32t = module.int(32);
        let type_id = module.func_ty(i32t, vec![i32t, i32t]);
        let function_result =
            module.function("dx.op.bufferLoad.i32", type_id, Some(Attr::ReadOnly), false);
        let operation = module.i32(68);
        module.call(number, function_result, vec![operation, thread_id_result])
    }

    fn barrier(module: &mut Module, number: usize) {
        let (void, i32t) = (module.void(), module.int(32));
        let type_id = module.func_ty(void, vec![i32t, i32t]);
        let function_result =
            module.function("dx.op.barrier", type_id, Some(Attr::NoDuplicate), false);
        let (operation, chosen_mode) = (module.i32(80), module.i32(SYNC_AND_TGSM));
        module.call(number, function_result, vec![operation, chosen_mode]);
    }

    fn store(kit: &mut Kit, number: usize, slot: u32, value: u32) {
        let (index, value) = (kit.m.i32(slot), kit.m.i32(value));
        let pointer = kit.m.element(number, kit.lds, index);
        kit.m.store(number, pointer, value);
    }

    fn read_out(kit: &mut Kit, number: usize, slot: u32) {
        let index = kit.m.i32(slot);
        let pointer = kit.m.element(number, kit.lds, index);
        let value = kit.m.load(number, pointer);
        let zero = kit.m.i32(0);
        kit.m.call(number, kit.sink, vec![zero, value]);
    }

    fn guarded_write(kit: &mut Kit, condition: V, slot: u32) -> usize {
        let (write, join) = (kit.m.new_block(), kit.m.new_block());
        kit.m
            .terminate(kit.entry, Term::CondBr(condition, write, join));
        store(kit, write, slot, 7);
        kit.m.terminate(write, Term::Br(join));
        join
    }

    fn entry_zero_slots(module: &Module) -> Vec<u32> {
        let LdsState::Valid { global, .. } = module.resolve_lds_state() else {
            return Vec::new();
        };
        module.blocks[0]
            .body
            .iter()
            .filter_map(|&identifier| match module.insts[identifier as usize].op {
                Op::Store(p, v) if module.int_k(v) == Some((32, 0)) => module
                    .wc_lds_gep(p, global)
                    .and_then(|value| module.int_k(value))
                    .map(|(_, k)| k as u32),
                _ => None,
            })
            .collect()
    }

    fn barrier_blocks(module: &Module) -> Vec<usize> {
        (0..module.blocks.len())
            .flat_map(|index| {
                module.blocks[index]
                    .body
                    .iter()
                    .filter(|&&identifier| module.barrier_mode(identifier).is_some())
                    .map(move |_| index)
            })
            .collect()
    }

    fn thread_zero_init_behind(kit: &mut Kit, lock_guard: impl FnOnce(&mut Module, usize) -> V) {
        let record = kit.entry;
        let (exit, content) = (kit.m.new_block(), kit.m.new_block());
        let missing = lock_guard(&mut kit.m, record);
        kit.m
            .terminate(record, Term::CondBr(missing, exit, content));
        kit.m.terminate(exit, Term::Ret);
        let thread_id_result = tid(&mut kit.m, content);
        let zero = kit.m.i32(0);
        let first = kit.m.cmp(content, pred::EQ, thread_id_result, zero);
        let (write, join) = (kit.m.new_block(), kit.m.new_block());
        kit.m.terminate(content, Term::CondBr(first, write, join));
        store(kit, write, 0, 7);
        kit.m.terminate(write, Term::Br(join));
        barrier(&mut kit.m, join);
        read_out(kit, join, 0);
        kit.m.terminate(join, Term::Ret);
    }

    fn srv_word(module: &mut Module, number: usize, index: V) -> V {
        let i32t = module.int(32);
        let props_ty = module.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let (raw_value, none) = (module.i32(11), module.i32(0));
        let props = module.aggregate(props_ty, &[raw_value, none]);
        let heap = dx(
            module,
            number,
            "createHandleFromHeap",
            Attr::ReadNone,
            &[218, 3, 0, 0],
        );
        let annotate_ty = module.func_ty(i32t, vec![i32t, i32t, props_ty]);
        let annotate = module.function(
            "dx.op.annotateHandle",
            annotate_ty,
            Some(Attr::ReadNone),
            false,
        );
        let operation = module.i32(216);
        let srv = module.call(number, annotate, vec![operation, heap, props]);
        let load_ty = module.func_ty(i32t, vec![i32t; 4]);
        let load = module.function(
            "dx.op.rawBufferLoad.i32",
            load_ty,
            Some(Attr::ReadOnly),
            false,
        );
        let operation = module.i32(139);
        module.call(number, load, vec![operation, srv, index, none])
    }

    fn cbuffer_word(module: &mut Module, number: usize) -> V {
        let i32t = module.int(32);
        let row_ty = module.named_struct("dx.types.CBufRet.i32", vec![i32t; 4]);
        let type_id = module.func_ty(row_ty, vec![i32t; 3]);
        let function_result = module.function(
            "dx.op.cbufferLoadLegacy.i32",
            type_id,
            Some(Attr::ReadOnly),
            false,
        );
        let arguments = [59, 0, 1].iter().map(|&item| module.i32(item)).collect();
        let table_row = module.call(number, function_result, arguments);
        module.extract(number, table_row, 0)
    }

    #[test]
    fn unwritten_const_lds_read_zero_initialized_at_entry_without_barrier() {
        let mut k = kit();
        let record = k.entry;
        tid(&mut k.m, record);
        read_out(&mut k, record, 15);
        k.m.terminate(record, Term::Ret);
        assert!(k.m.pass_lds_init(&ctx()));
        assert_eq!(entry_zero_slots(&k.m), [15]);
        assert!(
            barrier_blocks(&k.m).is_empty(),
            "every thread reads back only its own zero"
        );
        let zeroed = k.m.blocks[0]
            .body
            .iter()
            .position(|&id| matches!(k.m.insts[id as usize].op, Op::Store(..)));
        let read = k.m.blocks[0]
            .body
            .iter()
            .position(|&id| matches!(k.m.insts[id as usize].op, Op::Load(_)));
        assert!(zeroed.unwrap() < read.unwrap());
    }

    #[test]
    fn cond_written_const_lds_read_zero_initialized_at_entry() {
        let mut kit_result = kit();
        let record = kit_result.entry;
        barrier(&mut kit_result.m, record);
        let x = data(&mut kit_result.m, record);
        let zero = kit_result.m.i32(0);
        let condition = kit_result.m.cmp(record, pred::NE, x, zero);
        let join = guarded_write(&mut kit_result, condition, 2);
        barrier(&mut kit_result.m, join);
        read_out(&mut kit_result, join, 2);
        kit_result.m.terminate(join, Term::Ret);
        assert!(kit_result.m.pass_lds_init(&ctx()));
        assert_eq!(entry_zero_slots(&kit_result.m), [2]);
        assert_eq!(
            barrier_blocks(&kit_result.m),
            [0, join],
            "the entry barrier is reused"
        );
    }

    #[test]
    fn thread_zero_init_after_divergent_early_out_zero_initialized_at_entry() {
        let mut kit_result = kit();
        thread_zero_init_behind(&mut kit_result, |m, b| {
            let x = data(m, b);
            let zero = m.i32(0);
            m.cmp(b, pred::EQ, x, zero)
        });
        let join = kit_result.m.blocks.len() - 1;
        assert!(kit_result.m.pass_lds_init(&ctx()));
        assert_eq!(entry_zero_slots(&kit_result.m), [0]);
        assert_eq!(barrier_blocks(&kit_result.m), [0, join]);
    }

    #[test]
    fn thread_zero_init_after_read_only_uniform_early_out_gets_no_extra_init() {
        let mut kit_result = kit();
        thread_zero_init_behind(&mut kit_result, |m, b| {
            let index = m.i32(136);
            let flag_bits = srv_word(m, b, index);
            let single = m.i32(1);
            let bit = m.bin(b, Bin::And, flag_bits, single);
            m.cmp(b, pred::EQ, bit, single)
        });
        assert!(!kit_result.m.pass_lds_init(&ctx()));
    }

    #[test]
    fn thread_zero_init_after_per_thread_srv_early_out_zero_initialized_at_entry() {
        let mut kit_result = kit();
        thread_zero_init_behind(&mut kit_result, |m, b| {
            let thread_id_result = tid(m, b);
            let flag_bits = srv_word(m, b, thread_id_result);
            let zero = m.i32(0);
            m.cmp(b, pred::EQ, flag_bits, zero)
        });
        assert!(kit_result.m.pass_lds_init(&ctx()));
        assert_eq!(entry_zero_slots(&kit_result.m), [0]);
    }

    #[test]
    fn already_initialized_lds_gets_no_extra_init() {
        let mut kit_result = kit();
        let record = kit_result.entry;
        let thread_id_result = tid(&mut kit_result.m, record);
        let zero = kit_result.m.i32(0);
        let first = kit_result.m.cmp(record, pred::EQ, thread_id_result, zero);
        let join = guarded_write(&mut kit_result, first, 0);
        barrier(&mut kit_result.m, join);
        read_out(&mut kit_result, join, 0);
        kit_result.m.terminate(join, Term::Ret);
        let earlier = kit_result.m.insts.len();
        assert!(!kit_result.m.pass_lds_init(&ctx()));
        assert_eq!(kit_result.m.insts.len(), earlier);
    }

    #[test]
    fn dispatch_thread_zero_init_gets_no_extra_init() {
        let mut kit_result = kit();
        let record = kit_result.entry;
        let thread_id_result = tid(&mut kit_result.m, record);
        let dx_result = dx(
            &mut kit_result.m,
            record,
            "groupId.i32",
            Attr::ReadNone,
            &[94, 0],
        );
        let (six, zero) = (kit_result.m.i32(6), kit_result.m.i32(0));
        let base = kit_result.m.bin(record, Bin::Shl, dx_result, six);
        let dispatch = kit_result.m.bin(record, Bin::Add, base, thread_id_result);
        let first = kit_result.m.cmp(record, pred::EQ, dispatch, zero);
        let join = guarded_write(&mut kit_result, first, 1);
        barrier(&mut kit_result.m, join);
        read_out(&mut kit_result, join, 1);
        kit_result.m.terminate(join, Term::Ret);
        assert!(!kit_result.m.pass_lds_init(&ctx()));
    }

    #[test]
    fn cbuffer_offset_dispatch_thread_zero_init_gets_no_extra_init() {
        let mut kit_result = kit();
        let record = kit_result.entry;
        let thread_id_result = tid(&mut kit_result.m, record);
        let dx_result = dx(
            &mut kit_result.m,
            record,
            "groupId.i32",
            Attr::ReadNone,
            &[94, 0],
        );
        let displacement = cbuffer_word(&mut kit_result.m, record);
        let (six, zero) = (kit_result.m.i32(6), kit_result.m.i32(0));
        let group = kit_result.m.bin(record, Bin::Add, dx_result, displacement);
        let base = kit_result.m.bin(record, Bin::Shl, group, six);
        let dispatch = kit_result.m.bin(record, Bin::Add, base, thread_id_result);
        let first = kit_result.m.cmp(record, pred::EQ, zero, dispatch);
        let join = guarded_write(&mut kit_result, first, 1);
        barrier(&mut kit_result.m, join);
        read_out(&mut kit_result, join, 1);
        kit_result.m.terminate(join, Term::Ret);
        assert!(!kit_result.m.pass_lds_init(&ctx()));
    }

    #[test]
    fn cbuffer_flag_skipping_thread_zero_init_zero_initialized_at_entry() {
        let mut kit_result = kit();
        let record = kit_result.entry;
        let thread_id_result = tid(&mut kit_result.m, record);
        let flag = cbuffer_word(&mut kit_result.m, record);
        let zero = kit_result.m.i32(0);
        let enabled = kit_result.m.cmp(record, pred::NE, flag, zero);
        let first = kit_result.m.cmp(record, pred::EQ, thread_id_result, zero);
        let both = kit_result.m.bin(record, Bin::And, enabled, first);
        let join = guarded_write(&mut kit_result, both, 1);
        barrier(&mut kit_result.m, join);
        read_out(&mut kit_result, join, 1);
        kit_result.m.terminate(join, Term::Ret);
        assert!(kit_result.m.pass_lds_init(&ctx()));
        assert_eq!(entry_zero_slots(&kit_result.m), [1]);
    }

    #[test]
    fn slot_a_thread_indexed_write_may_cover_gets_no_extra_init() {
        let mut kit_result = kit();
        let record = kit_result.entry;
        let thread_id_result = tid(&mut kit_result.m, record);
        let x = data(&mut kit_result.m, record);
        let zero = kit_result.m.i32(0);
        let condition = kit_result.m.cmp(record, pred::NE, x, zero);
        let (write, join) = (kit_result.m.new_block(), kit_result.m.new_block());
        kit_result
            .m
            .terminate(record, Term::CondBr(condition, write, join));
        let pointer = kit_result
            .m
            .element(write, kit_result.lds, thread_id_result);
        let single = kit_result.m.i32(1);
        kit_result.m.store(write, pointer, single);
        kit_result.m.terminate(write, Term::Br(join));
        barrier(&mut kit_result.m, join);
        read_out(&mut kit_result, join, 3);
        kit_result.m.terminate(join, Term::Ret);
        assert!(!kit_result.m.pass_lds_init(&ctx()));
    }

    #[test]
    fn dynamic_write_keeps_wrapping_add_but_excludes_disjoint_slots() {
        for (operation, masked, initial) in [
            (Bin::Add, false, false),
            (Bin::Add, true, true),
            (Bin::Or, false, true),
        ] {
            let mut kit_result = kit();
            let this_entry = kit_result.entry;
            let x = data(&mut kit_result.m, this_entry);
            let bit_mask = kit_result.m.i32(7);
            let displacement = if masked {
                kit_result.m.bin(this_entry, Bin::And, x, bit_mask)
            } else {
                x
            };
            let eight = kit_result.m.i32(8);
            let index = kit_result.m.bin(this_entry, operation, eight, displacement);
            let pointer = kit_result.m.element(this_entry, kit_result.lds, index);
            kit_result.m.store(this_entry, pointer, x);
            read_out(&mut kit_result, this_entry, 3);
            kit_result.m.terminate(this_entry, Term::Ret);
            assert_eq!(kit_result.m.pass_lds_init(&ctx()), initial);
            assert!(barrier_blocks(&kit_result.m).is_empty());
        }
    }

    #[test]
    fn a_later_dynamic_write_cannot_cover_the_first_read() {
        let mut kit_result = kit();
        let this_entry = kit_result.entry;
        let thread_id_result = tid(&mut kit_result.m, this_entry);
        read_out(&mut kit_result, this_entry, 3);
        let later = kit_result.m.new_block();
        kit_result.m.terminate(this_entry, Term::Br(later));
        barrier(&mut kit_result.m, later);
        let pointer = kit_result
            .m
            .element(later, kit_result.lds, thread_id_result);
        kit_result.m.store(later, pointer, thread_id_result);
        kit_result.m.terminate(later, Term::Ret);
        assert!(kit_result.m.pass_lds_init(&ctx()));
        assert_eq!(entry_zero_slots(&kit_result.m), [3]);
        assert_eq!(barrier_blocks(&kit_result.m), [this_entry, later]);
    }

    #[test]
    fn paired_lane_b_writes_do_not_cover_lane_a() {
        let mut kit_result = kit();
        kit_result.m.lane_pairs = true;
        let this_entry = kit_result.entry;
        let lane = dx(
            &mut kit_result.m,
            this_entry,
            "waveGetLaneIndex",
            Attr::ReadOnly,
            &[111],
        );
        let half = kit_result.m.i32(32);
        let high = kit_result.m.bin(this_entry, Bin::Add, lane, half);
        let pointer = kit_result.m.element(this_entry, kit_result.lds, high);
        kit_result.m.store(this_entry, pointer, lane);
        barrier(&mut kit_result.m, this_entry);
        read_out(&mut kit_result, this_entry, 2);
        read_out(&mut kit_result, this_entry, 34);
        kit_result.m.terminate(this_entry, Term::Ret);
        assert!(kit_result.m.pass_lds_init(&OptContext {
            threads: Some([32, 1, 1]),
            ..ctx()
        }));
        assert_eq!(entry_zero_slots(&kit_result.m), [2]);
    }

    #[test]
    fn guarded_byte_address_resolves_on_its_executing_edge() {
        let mut k = kit();
        let this_entry = k.entry;
        let x = data(&mut k.m, this_entry);
        let (zero, two, four) = (k.m.i32(0), k.m.i32(2), k.m.i32(4));
        let cmp_result = k.m.cmp(this_entry, pred::NE, x, zero);
        let address = k.m.select(this_entry, cmp_result, zero, x);
        let raw_bytes = k.m.bin(this_entry, Bin::Add, address, four);
        let slot = k.m.bin(this_entry, Bin::LShr, raw_bytes, two);
        let (write, join) = (k.m.new_block(), k.m.new_block());
        k.m.terminate(this_entry, Term::CondBr(cmp_result, write, join));
        let pointer = k.m.element(write, k.lds, slot);
        k.m.atomic(write, Rmw::UMin, pointer, x);
        k.m.terminate(write, Term::Br(join));
        barrier(&mut k.m, join);
        read_out(&mut k, join, 1);
        k.m.terminate(join, Term::Ret);
        assert!(k.m.pass_lds_init(&ctx()));
        assert_eq!(barrier_blocks(&k.m), [this_entry, join]);
        assert!(k.m.blocks[this_entry].body.iter().any(|&id| matches!(
            k.m.insts[id as usize].op,
            Op::Store(_, v) if k.m.int_k(v) == Some((32, u64::from(u32::MAX)))
        )));
    }

    #[test]
    fn masked_counter_read_requires_the_active_address_and_result_to_agree() {
        for same in [false, true] {
            let mut kit_result = kit();
            let this_entry = kit_result.entry;
            let x = data(&mut kit_result.m, this_entry);
            let (zero, two, four, limit) = (
                kit_result.m.i32(0),
                kit_result.m.i32(2),
                kit_result.m.i32(4),
                kit_result.m.i32(64),
            );
            let active = kit_result.m.cmp(this_entry, pred::NE, x, zero);
            let another = kit_result.m.cmp(this_entry, pred::EQ, x, zero);
            let raw_bytes = kit_result.m.select(this_entry, active, four, x);
            let raw_value = kit_result.m.bin(this_entry, Bin::LShr, raw_bytes, two);
            let valid = kit_result.m.cmp(this_entry, pred::IULT, raw_value, limit);
            let slot = kit_result.m.select(this_entry, valid, raw_value, zero);
            let pointer = kit_result.m.element(this_entry, kit_result.lds, slot);
            let loaded = kit_result.m.load(this_entry, pointer);
            let safe = kit_result.m.select(this_entry, valid, loaded, zero);
            let value =
                kit_result
                    .m
                    .select(this_entry, if same { active } else { another }, safe, x);
            kit_result
                .m
                .call(this_entry, kit_result.sink, vec![zero, value]);
            kit_result.m.terminate(this_entry, Term::Ret);
            assert_eq!(kit_result.m.pass_lds_init(&ctx()), same);
            if same {
                assert_eq!(entry_zero_slots(&kit_result.m), [1]);
            }
        }
    }

    #[test]
    fn lane_zero_init_in_a_single_wave_cannot_be_bypassed_by_all_lanes_being_nonzero() {
        let mut kit_result = kit();
        let this_entry = kit_result.entry;
        let lane = dx(
            &mut kit_result.m,
            this_entry,
            "waveGetLaneIndex",
            Attr::ReadOnly,
            &[111],
        );
        let zero = kit_result.m.i32(0);
        let first = kit_result.m.cmp(this_entry, pred::EQ, lane, zero);
        let others = kit_result.m.cmp(this_entry, pred::NE, lane, zero);
        let (i1t, i32t) = (kit_result.m.int(1), kit_result.m.int(32));
        let type_id = kit_result.m.func_ty(i1t, vec![i32t, i1t]);
        let vote = kit_result
            .m
            .function("dx.op.waveAllTrue", type_id, Some(Attr::NoUnwind), false);
        let code = kit_result.m.i32(114);
        let skip = kit_result.m.call(this_entry, vote, vec![code, others]);
        let (test, write, join) = (
            kit_result.m.new_block(),
            kit_result.m.new_block(),
            kit_result.m.new_block(),
        );
        kit_result
            .m
            .terminate(this_entry, Term::CondBr(skip, join, test));
        kit_result
            .m
            .terminate(test, Term::CondBr(first, write, join));
        store(&mut kit_result, write, 3, 17);
        kit_result.m.terminate(write, Term::Br(join));
        barrier(&mut kit_result.m, join);
        read_out(&mut kit_result, join, 3);
        kit_result.m.terminate(join, Term::Ret);
        assert!(!kit_result.m.pass_lds_init(&OptContext {
            threads: Some([32, 1, 1]),
            ..ctx()
        }));
    }

    #[test]
    fn entry_zero_init_survives_the_full_pipeline() {
        let mut k = kit();
        let record = k.entry;
        let x = data(&mut k.m, record);
        let zero = k.m.i32(0);
        let condition = k.m.cmp(record, pred::NE, x, zero);
        let join = guarded_write(&mut k, condition, 2);
        barrier(&mut k.m, join);
        read_out(&mut k, join, 2);
        k.m.terminate(join, Term::Ret);
        k.m.optimise_with(ALL | D2, &ctx());
        assert_eq!(entry_zero_slots(&k.m), [2]);
        let entry_barrier = k.m.blocks[0]
            .body
            .iter()
            .position(|&identifier| k.m.barrier_mode(identifier).is_some());
        let zeroed = k.m.blocks[0]
            .body
            .iter()
            .position(|&id| matches!(k.m.insts[id as usize].op, Op::Store(..)));
        assert!(zeroed.unwrap() < entry_barrier.unwrap());
        assert!(k.m.blocks.iter().skip(1).all(|block| {
            block.body.iter().all(|&id| {
            !matches!(k.m.insts[id as usize].op, Op::Store(_, v) if k.m.int_k(v) == Some((32, 0)))
        })
        }));
    }
}
