use super::{Bin, Cast, Const, Inst, Module, Op, Ty, TypeDef, V, for_each_operand};

const LANE_DEPTH: u8 = 8;
const LANE_USE_DEPTH: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    Half(V),
    Bits(u16),
    Undef,
    Join(u32, u8),
}

struct LaneSink {
    trunc: u32,
    join: u32,
    lane: u8,
}

struct LanePair {
    join: u32,
    lane: u8,
    inputs: Vec<Option<Lane>>,
    blocked: bool,
}

impl Module {
    fn lane_of(&self, v: V, lane: u8, is_join: &[bool], depth: u8) -> Option<Lane> {
        if let V::Const(c) = v {
            if matches!(self.consts[c as usize].1, Const::Undef) {
                return Some(Lane::Undef);
            }
            let Some((32, k)) = self.int_k(v) else {
                return None;
            };
            return Some(Lane::Bits((k >> (16 * u32::from(lane))) as u16));
        }
        let V::Inst(instruction) = v else { return None };
        if self.int_bits(self.insts[instruction as usize].ty) != Some(32) {
            return None;
        }
        if is_join[instruction as usize] {
            return Some(Lane::Join(instruction, lane));
        }
        let depth = depth.checked_sub(1)?;
        match self.insts[instruction as usize].op {
            Op::Cast(Cast::ZExt, x) if self.int_bits(self.type_of(x)) == Some(16) => {
                if lane == 1 {
                    Some(Lane::Bits(0))
                } else {
                    self.word_of(x, is_join, depth)
                }
            }
            Op::Bin(Bin::And, left, right, _) => {
                let (x, k) = match (self.int_k(left), self.int_k(right)) {
                    (_, Some((32, k))) => (left, k),
                    (Some((32, k)), _) => (right, k),
                    _ => return None,
                };
                match (k >> (16 * u32::from(lane))) & 0xFFFF {
                    0 => Some(Lane::Bits(0)),
                    0xFFFF => self.lane_of(x, lane, is_join, depth),
                    _ => None,
                }
            }
            Op::Bin(Bin::Or | Bin::Xor, left, right, _) => {
                self.lane_beside_zero(left, right, lane, is_join, depth)
            }
            Op::Bin(Bin::Add, left, right, _) => {
                let carry_free = lane == 0
                    || [left, right]
                        .into_iter()
                        .any(|item| self.lane_of(item, 0, is_join, depth) == Some(Lane::Bits(0)));
                if carry_free {
                    self.lane_beside_zero(left, right, lane, is_join, depth)
                } else {
                    None
                }
            }
            Op::Bin(Bin::Shl, x, s, _) if self.int_k(s) == Some((32, 16)) => {
                if lane == 0 {
                    Some(Lane::Bits(0))
                } else {
                    self.lane_of(x, 0, is_join, depth)
                }
            }
            Op::Bin(Bin::LShr, x, s, _) if self.int_k(s) == Some((32, 16)) => {
                if lane == 1 {
                    Some(Lane::Bits(0))
                } else {
                    self.lane_of(x, 1, is_join, depth)
                }
            }
            _ => None,
        }
    }

    fn word_of(&self, x: V, is_join: &[bool], depth: u8) -> Option<Lane> {
        if let Some((16, k)) = self.int_k(x) {
            return Some(Lane::Bits(k as u16));
        }
        let V::Inst(instruction) = x else { return None };
        match self.insts[instruction as usize].op {
            Op::Cast(Cast::Bitcast, h)
                if matches!(self.types[self.type_of(h).0 as usize], TypeDef::Half) =>
            {
                Some(Lane::Half(h))
            }
            Op::Cast(Cast::Trunc, y) => self.lane_of(y, 0, is_join, depth),
            _ => None,
        }
    }

    fn lane_beside_zero(
        &self,
        first: V,
        second: V,
        lane: u8,
        is_join: &[bool],
        depth: u8,
    ) -> Option<Lane> {
        let zero = Some(Lane::Bits(0));
        let la = self.lane_of(first, lane, is_join, depth);
        if la == zero {
            return self.lane_of(second, lane, is_join, depth);
        }
        if self.lane_of(second, lane, is_join, depth) == zero {
            la
        } else {
            None
        }
    }

    fn join_inputs(&self, join: u32) -> Vec<V> {
        match &self.insts[join as usize].op {
            Op::Phi(incoming) => incoming.iter().map(|&(item, _)| item).collect(),
            &Op::Select(_, t, f) => vec![t, f],
            _ => unreachable!(),
        }
    }

    fn is_lane_plumbing(&self, number: u32) -> bool {
        let inst = &self.insts[number as usize];
        self.int_bits(inst.ty) == Some(32)
            && matches!(
                inst.op,
                Op::Bin(
                    Bin::And | Bin::Or | Bin::Xor | Bin::Add | Bin::Shl | Bin::LShr,
                    ..
                )
            )
    }

    fn is_word_trunc(&self, number: u32, i16t: Ty) -> bool {
        let inst = &self.insts[number as usize];
        inst.ty == i16t && matches!(inst.op, Op::Cast(Cast::Trunc, _))
    }

    fn join_dies(&self, join: u32, users: &[Vec<u32>], folded: &[bool], i16t: Ty) -> bool {
        users[join as usize].iter().all(|&user| {
            if folded[user as usize] || self.is_word_trunc(user, i16t) {
                return true;
            }
            if let Op::Bin(Bin::LShr, V::Inst(x), s, _) = self.insts[user as usize].op
                && x == join
                && self.int_k(s) == Some((32, 16))
                && users[user as usize]
                    .iter()
                    .all(|&this_user| self.is_word_trunc(this_user, i16t))
            {
                return true;
            }
            self.plumbing_dies(user, users, folded, LANE_USE_DEPTH)
        })
    }

    fn plumbing_dies(&self, number: u32, users: &[Vec<u32>], folded: &[bool], depth: u8) -> bool {
        let Some(depth) = depth.checked_sub(1) else {
            return false;
        };
        self.is_lane_plumbing(number)
            && users[number as usize].iter().all(|&user| {
                folded[user as usize] || self.plumbing_dies(user, users, folded, depth)
            })
    }

    fn feeds_half(&self, trunc: u32, users: &[Vec<u32>], half: Ty) -> bool {
        users[trunc as usize].iter().any(|&user| {
            let inst = &self.insts[user as usize];
            inst.ty == half && matches!(inst.op, Op::Cast(Cast::Bitcast, _))
        })
    }

    pub(super) fn split_f16x2_joins(&mut self) -> bool {
        let find = |type_definition: TypeDef| {
            self.types
                .iter()
                .position(|this_types| *this_types == type_definition)
                .map(|item| Ty(item as u32))
        };
        let (Some(half), Some(i16t), Some(i32t)) = (
            find(TypeDef::Half),
            find(TypeDef::Int(16)),
            find(TypeDef::Int(32)),
        ) else {
            return false;
        };
        let instruction_count = self.insts.len();
        let mut home = vec![None; instruction_count];
        for (index, block) in self.blocks.iter().enumerate() {
            for &item in block.phis.iter().chain(&block.body) {
                home[item as usize] = Some(index);
            }
        }
        if !(0..instruction_count)
            .any(|index| home[index].is_some() && self.insts[index].ty == half)
        {
            return false;
        }
        let is_join: Vec<bool> = (0..instruction_count)
            .map(|i| {
                home[i].is_some()
                    && self.insts[i].ty == i32t
                    && matches!(self.insts[i].op, Op::Phi(_) | Op::Select(..))
            })
            .collect();
        let mut users = vec![Vec::new(); instruction_count];
        for block in &self.blocks {
            for &item in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[item as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        users[instruction as usize].push(item);
                    }
                });
            }
        }
        let mut extracts = Vec::new();
        for block in &self.blocks {
            for &item in &block.body {
                if !self.is_word_trunc(item, i16t) {
                    continue;
                }
                let Op::Cast(Cast::Trunc, V::Inst(x)) = self.insts[item as usize].op else {
                    continue;
                };
                if is_join[x as usize] {
                    extracts.push(LaneSink {
                        trunc: item,
                        join: x,
                        lane: 0,
                    });
                } else if let Op::Bin(Bin::LShr, V::Inst(j), s, _) = self.insts[x as usize].op
                    && self.int_k(s) == Some((32, 16))
                    && is_join[j as usize]
                {
                    extracts.push(LaneSink {
                        trunc: item,
                        join: j,
                        lane: 1,
                    });
                }
            }
        }
        let mut slot = vec![[None::<usize>; 2]; instruction_count];
        let mut pairs: Vec<LanePair> = Vec::new();
        let mut stack: Vec<(u32, u8)> = extracts
            .iter()
            .filter(|extract| self.feeds_half(extract.trunc, &users, half))
            .map(|extract| (extract.join, extract.lane))
            .collect();
        while !stack.is_empty() {
            while let Some((join, lane)) = stack.pop() {
                if slot[join as usize][usize::from(lane)].is_some() {
                    continue;
                }
                let inputs: Vec<Option<Lane>> = self
                    .join_inputs(join)
                    .into_iter()
                    .map(|item| self.lane_of(item, lane, &is_join, LANE_DEPTH))
                    .collect();
                for item in inputs.iter().flatten() {
                    if let Lane::Join(q, ql) = *item
                        && slot[q as usize][usize::from(ql)].is_none()
                    {
                        stack.push((q, ql));
                    }
                }
                let blocked = inputs.iter().any(Option::is_none);
                slot[join as usize][usize::from(lane)] = Some(pairs.len());
                pairs.push(LanePair {
                    join,
                    lane,
                    inputs,
                    blocked,
                });
            }
            stack = extracts
                .iter()
                .filter(|extract| {
                    let lanes = slot[extract.join as usize];
                    lanes.iter().any(Option::is_some) && lanes[usize::from(extract.lane)].is_none()
                })
                .map(|extract| (extract.join, extract.lane))
                .collect();
        }
        if pairs.is_empty() {
            return false;
        }
        let mut folded = vec![false; instruction_count];
        loop {
            let mut modified = false;
            for index in 0..pairs.len() {
                if pairs[index].blocked {
                    continue;
                }
                let needs_blocked = pairs[index]
                    .inputs
                    .iter()
                    .flatten()
                    .any(|item| match *item {
                        Lane::Join(q, ql) => slot[q as usize][usize::from(ql)]
                            .is_some_and(|value| pairs[value].blocked),
                        _ => false,
                    });
                let sibling_blocked = slot[pairs[index].join as usize]
                    .iter()
                    .flatten()
                    .any(|&item| pairs[item].blocked);
                if needs_blocked || sibling_blocked {
                    pairs[index].blocked = true;
                    modified = true;
                }
            }
            for (index, f) in folded.iter_mut().enumerate() {
                *f = slot[index].iter().any(Option::is_some)
                    && slot[index]
                        .iter()
                        .flatten()
                        .all(|&item| !pairs[item].blocked);
            }
            for index in 0..instruction_count {
                if folded[index] && !self.join_dies(index as u32, &users, &folded, i16t) {
                    for item in slot[index].into_iter().flatten() {
                        pairs[item].blocked = true;
                    }
                    modified = true;
                }
            }
            if !modified {
                break;
            }
        }
        if !extracts.iter().any(|extract| folded[extract.join as usize]) {
            return false;
        }
        let mut twin = vec![[None::<u32>; 2]; instruction_count];
        for pair in pairs.iter().filter(|pair| folded[pair.join as usize]) {
            let identifier = self.insts.len() as u32;
            let b = home[pair.join as usize].expect("a placed join");
            let (operation, list) = match self.insts[pair.join as usize].op {
                Op::Phi(_) => (Op::Phi(Vec::new()), &mut self.blocks[b].phis),
                Op::Select(c, ..) => (
                    Op::Select(c, V::Inst(identifier), V::Inst(identifier)),
                    &mut self.blocks[b].body,
                ),
                _ => unreachable!(),
            };
            let location = list
                .iter()
                .position(|&this_list| this_list == pair.join)
                .expect("a join in its block");
            list.insert(location + 1, identifier);
            self.insts.push(Inst {
                ty: half,
                op: operation,
            });
            twin[pair.join as usize][usize::from(pair.lane)] = Some(identifier);
        }
        for pair in pairs.iter().filter(|pair| folded[pair.join as usize]) {
            let lanes: Vec<V> = pair
                .inputs
                .iter()
                .map(|input| match input.expect("an unblocked lane") {
                    Lane::Half(this_half) => this_half,
                    Lane::Bits(bit_pattern) => self.f16(bit_pattern),
                    Lane::Undef => self.undef(half),
                    Lane::Join(q, ql) => {
                        V::Inst(twin[q as usize][usize::from(ql)].expect("a folded twin"))
                    }
                })
                .collect();
            let operation = match &self.insts[pair.join as usize].op {
                Op::Phi(incoming) => Op::Phi(
                    incoming
                        .iter()
                        .zip(&lanes)
                        .map(|(&(_, b), &this_lane)| (this_lane, b))
                        .collect(),
                ),
                &Op::Select(c, ..) => Op::Select(c, lanes[0], lanes[1]),
                _ => unreachable!(),
            };
            let identifier =
                twin[pair.join as usize][usize::from(pair.lane)].expect("a folded twin");
            self.insts[identifier as usize].op = operation;
        }
        for extract in extracts
            .iter()
            .filter(|extract| folded[extract.join as usize])
        {
            let identifier =
                twin[extract.join as usize][usize::from(extract.lane)].expect("a folded twin");
            self.insts[extract.trunc as usize].op = Op::Cast(Cast::Bitcast, V::Inst(identifier));
        }
        true
    }
}
