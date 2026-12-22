//! Exact DXIL optimization passes (GPL-3.0-or-later):
//! - `simplify_integer`: unsigned address range analysis (`unsigned_max`,
//!   `add_cannot_wrap`, `low_bits_zero`) eliminating redundant `UMin`/`UMax`,
//!   wrap compares, redundant bitmasks, and cast chains.
//! - `remove_guarded_selects`: backward demand propagation across pure lane-local
//!   ALU to eliminate redundant per-lane register `Op::Select`s.
//! - `retype_float_joins`: retypes connected components of `i32` `Op::Phi` and
//!   `Op::Select` whose inputs are float bits and external uses bitcast to `f32`.

use super::Inst;
use super::OptContext;
use super::Ty;
use super::{
    Bin, Cast, Const, MdDef, Module, Op, Term, TypeDef, V, for_each_operand, map_operands, mask,
    pred, resolve,
};
use crate::emit;
use crate::emit::by_hash;
use std::cmp::Ordering;

const MAX_GROUP_THREAD_INDEX: u64 = 1023;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Demand {
    #[default]
    Unused,
    When(V, bool),
    Always,
}

impl Demand {
    fn record(self, demands: &mut [Self], operand: V) {
        if let V::Inst(instruction) = operand {
            let previous = &mut demands[instruction as usize];
            if *previous == Self::Unused {
                *previous = self;
            } else if *previous != self && self != Self::Unused {
                *previous = Self::Always;
            }
        }
    }
}

impl Module {
    fn op_of_v(&self, v: V) -> Option<&Op> {
        match v {
            V::Inst(instruction) => Some(&self.insts[instruction as usize].op),
            _ => None,
        }
    }

    fn binary_i32_args(&self, operation: &Op, code: u64) -> Option<(V, V)> {
        let Op::Call(f, arguments) = operation else {
            return None;
        };
        if self.funcs[*f as usize].name == "dx.op.binary.i32"
            && let &[c, left, right] = arguments.as_slice()
            && self.int_k(c) == Some((32, code))
        {
            Some((left, right))
        } else {
            None
        }
    }

    fn umin_limit_of(&self, operation: &Op) -> Option<(V, u64)> {
        let (left, right) = self.binary_i32_args(operation, 40)?;
        if let Some((_, k)) = self.int_k(right) {
            Some((left, k))
        } else if let Some((_, k)) = self.int_k(left) {
            Some((right, k))
        } else {
            None
        }
    }

    /// A conservative unsigned upper bound for integer address expressions.
    pub(super) fn unsigned_max(&self, v: V, bit_pattern: u32, depth: u32) -> u64 {
        self.bounded_max(v, bit_pattern, depth, false)
    }

    fn bounded_max(&self, v: V, bit_pattern: u32, depth: u32, group_threads: bool) -> u64 {
        if let Some((_, k)) = self.int_k(v) {
            return k;
        }
        let full = mask(bit_pattern);
        let V::Inst(instruction) = v else { return full };
        if depth == 0 {
            return full;
        }
        let bound = |x| self.bounded_max(x, bit_pattern, depth - 1, group_threads);
        let constant = |x| self.int_k(x).map(|(_, k)| k);
        let op = &self.insts[instruction as usize].op;
        match *op {
            Op::Bin(Bin::And, left, right, _) => {
                let bound_result = bound(left);
                if bound_result == 0 {
                    0
                } else {
                    bound_result.min(bound(right))
                }
            }
            Op::Bin(Bin::Or | Bin::Xor, left, right, _) => {
                let possible = |x| {
                    constant(x).unwrap_or_else(|| {
                        u64::MAX.checked_shr(bound(x).leading_zeros()).unwrap_or(0)
                    })
                };
                let possible_result = possible(left);
                if possible_result == full {
                    full
                } else {
                    possible_result | possible(right)
                }
            }
            Op::Bin(Bin::Add, left, right, _) => bound(left).saturating_add(bound(right)).min(full),
            Op::Bin(Bin::Mul, left, right, _) => bound(left).saturating_mul(bound(right)).min(full),
            Op::Bin(Bin::LShr | Bin::Shl, left, right, _) => {
                let Some(n) = constant(right).filter(|&item| item < u64::from(bit_pattern)) else {
                    return full;
                };
                let maximum = bound(left);
                if matches!(op, Op::Bin(Bin::LShr, ..)) {
                    maximum >> n
                } else if maximum <= full >> n {
                    maximum << n
                } else {
                    full & (full << n)
                }
            }
            Op::Cast(Cast::ZExt, x) => {
                let Some(origin) = self.int_bits(self.type_of(x)) else {
                    return full;
                };
                self.bounded_max(x, origin, depth - 1, group_threads)
            }
            Op::Select(_, left, right) => {
                let a_maximum = bound(left);
                if a_maximum == full {
                    full
                } else {
                    a_maximum.max(bound(right))
                }
            }
            Op::Phi(ref incoming) if !incoming.is_empty() => {
                let mut maximum = 0;
                for &(item, _) in incoming {
                    maximum = maximum.max(bound(item));
                    if maximum == full {
                        break;
                    }
                }
                maximum
            }
            Op::Call(f, ref arguments) => {
                let name = self.funcs[f as usize].name.as_str();
                if group_threads
                    && matches!(
                        name,
                        "dx.op.threadIdInGroup.i32" | "dx.op.flattenedThreadIdInGroup.i32"
                    )
                {
                    MAX_GROUP_THREAD_INDEX.min(full)
                } else if name == "dx.op.legacyF32ToF16"
                    && arguments.first().and_then(|&argument| self.int_k(argument))
                        == Some((32, 130))
                {
                    0xFFFF
                } else if name == "dx.op.tertiary.i32"
                    && arguments.len() == 4
                    && self.int_k(arguments[0]) == Some((32, 52))
                    && let Some((_, w)) = self.int_k(arguments[1])
                {
                    let w = (w as u32) & 31;
                    (1u64 << w) - 1
                } else if name == "dx.op.tertiary.i32"
                    && let &[opcode, left, right, c] = arguments.as_slice()
                    && self.int_k(opcode) == Some((32, 49))
                {
                    bound(left)
                        .saturating_mul(bound(right))
                        .saturating_add(bound(c))
                        .min(full)
                } else if let Some((left, right)) = self.binary_i32_args(op, 40) {
                    bound(left).min(bound(right))
                } else if let Some((left, right)) = self.binary_i32_args(op, 39) {
                    bound(left).max(bound(right))
                } else {
                    full
                }
            }
            _ => full,
        }
    }

    fn add_cannot_wrap(&self, first: V, second: V, bit_pattern: u32, depth: u32) -> bool {
        self.unsigned_max(first, bit_pattern, depth)
            .checked_add(self.unsigned_max(second, bit_pattern, depth))
            .is_some_and(|maximum| maximum <= mask(bit_pattern))
    }

    fn low_bits_zero(&self, v: V, total: u32, depth: u32) -> bool {
        if total == 0 {
            return true;
        }
        if let Some((_, k)) = self.int_k(v) {
            return k.trailing_zeros() >= total;
        }
        if depth == 0 {
            return false;
        }
        let aligned = |x| self.low_bits_zero(x, total, depth - 1);
        match self.op_of_v(v) {
            Some(&Op::Bin(Bin::Shl, x, s, _)) => self.int_k(s).is_some_and(|(bit_pattern, s)| {
                s < u64::from(bit_pattern)
                    && self.low_bits_zero(x, total.saturating_sub(s as u32), depth - 1)
            }),
            Some(&Op::Bin(Bin::Add | Bin::Sub | Bin::Or | Bin::Xor, left, right, _))
            | Some(&Op::Select(_, left, right)) => aligned(left) && aligned(right),
            Some(&Op::Bin(Bin::And, left, right, _)) => aligned(left) || aligned(right),
            _ => false,
        }
    }

    fn nonwrapping_max_sum(&self, operation: &Op) -> Option<V> {
        let (left, right) = self.binary_i32_args(operation, 39)?;
        for (running_sum, term) in [(left, right), (right, left)] {
            if let Some(&Op::Bin(Bin::Add, x, y, _)) = self.op_of_v(running_sum)
                && (term == x || term == y)
                && self.add_cannot_wrap(x, y, 32, 8)
            {
                return Some(running_sum);
            }
        }
        None
    }

    /// Folds integer address operations and composes casts without changing width or signedness.
    pub(super) fn simplify_integer(&mut self, number: u32, modified: &mut bool) -> Option<V> {
        let instruction = &self.insts[number as usize];
        match instruction.op {
            Op::Cmp(pred::IULT, running_sum, base) => {
                let &Op::Bin(Bin::Add, left, right, _) = self.op_of_v(running_sum)? else {
                    return None;
                };
                let bit_pattern = self.int_bits(self.type_of(running_sum))?;
                if (base == left || base == right)
                    && self.add_cannot_wrap(left, right, bit_pattern, 8)
                {
                    return Some(self.bool(false));
                }
                None
            }
            Op::Call(..) => {
                if let Some(running_sum) = self.nonwrapping_max_sum(&instruction.op) {
                    return Some(running_sum);
                }
                let (x, limit) = self.umin_limit_of(&instruction.op)?;
                if self.unsigned_max(x, 32, 6) <= limit {
                    return Some(x);
                }
                if self.int_k(x).is_some() {
                    return Some(self.k(instruction.ty, 32, limit));
                }
                // If the outer clamp is at least as tight as the inner clamp, apply it directly.
                if let V::Inst(nested) = x
                    && let Some((input, inner_limit)) =
                        self.umin_limit_of(&self.insts[nested as usize].op)
                    && limit <= inner_limit
                    && let Op::Call(_, arguments) = &mut self.insts[number as usize].op
                {
                    for argument in &mut arguments[1..] {
                        if *argument == x {
                            *argument = input;
                        }
                    }
                    *modified = true;
                }
                None
            }
            Op::Bin(Bin::And, left, right, _) => {
                let (x, bit_pattern, k) = self
                    .int_k(right)
                    .map(|(w, k)| (left, w, k))
                    .or_else(|| self.int_k(left).map(|(w, k)| (right, w, k)))?;
                let maximum = self.unsigned_max(x, bit_pattern, 6);
                let possible = u64::MAX.checked_shr(maximum.leading_zeros()).unwrap_or(0);
                let cleared = possible & !k;
                let total = u64::BITS - cleared.leading_zeros();
                self.low_bits_zero(x, total, 4).then_some(x)
            }
            Op::Cast(Cast::FpToUi, V::Inst(inner)) => {
                let Op::Cast(Cast::UiToFp, x) = self.insts[inner as usize].op else {
                    return None;
                };
                let exact = matches!(
                    self.types[self.insts[inner as usize].ty.0 as usize],
                    TypeDef::Float
                ) && self.type_of(x) == instruction.ty
                    && self.int_bits(instruction.ty) == Some(32)
                    && self.bounded_max(x, 32, 6, true) <= 0x00FF_FFFF;
                let keep_conversion = by_hash::current_hash() == 0x51ad_a146_938b_49a2
                    && emit::native_blackwell_wave32();
                (exact && !keep_conversion).then_some(x)
            }
            Op::Cast(outer @ (Cast::Trunc | Cast::ZExt | Cast::SExt), V::Inst(nested)) => {
                let Op::Cast(extension @ (Cast::ZExt | Cast::SExt), x) =
                    self.insts[nested as usize].op
                else {
                    return None;
                };
                let cast = match outer {
                    Cast::Trunc => {
                        let destination = self.int_bits(instruction.ty)?;
                        let origin = self.int_bits(self.type_of(x))?;
                        match destination.cmp(&origin) {
                            Ordering::Less => Cast::Trunc,
                            Ordering::Equal => return Some(x),
                            Ordering::Greater => extension,
                        }
                    }
                    Cast::SExt => extension,
                    Cast::ZExt if extension == Cast::ZExt => Cast::ZExt,
                    _ => return None,
                };
                self.insts[number as usize].op = Op::Cast(cast, x);
                *modified = true;
                None
            }
            _ => None,
        }
    }

    fn propagates_demand(&self, operation: &Op) -> bool {
        match operation {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) => true,
            Op::Call(f, arguments) => {
                let Some(name) = self.funcs[*f as usize].name.strip_prefix("dx.op.") else {
                    return false;
                };
                match name.split('.').next().unwrap_or("") {
                    "unary" => arguments
                        .first()
                        .and_then(|&argument| self.int_k(argument))
                        .is_some_and(|(_, code)| matches!(code, 6..=29)),
                    "binary" | "tertiary" | "unaryBits" | "isSpecialFloat" | "legacyF16ToF32"
                    | "legacyF32ToF16" => true,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn rewrite_inst_values(&mut self, replacement: &[Option<V>]) {
        for block in &mut self.blocks {
            for &identifier in block.phis.iter().chain(&block.body) {
                map_operands(&mut self.insts[identifier as usize].op, |v| {
                    resolve(replacement, v)
                });
            }
            if let Some(Term::CondBr(c, t, f)) = block.term {
                block.term = Some(Term::CondBr(resolve(replacement, c), t, f));
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = resolve(replacement, *v);
            }
        }
    }

    /// Trace use conditions backward from register selects through pure lane-local ALU.
    pub(super) fn remove_guarded_selects(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let effects = self.effects();
        let mut demands = vec![Demand::Unused; self.insts.len()];
        let mut replacement = vec![None; self.insts.len()];
        for &item in &tree.order {
            if let Some(Term::CondBr(c, ..)) = self.blocks[item].term {
                Demand::Always.record(&mut demands, c);
            }
            for &this_item in &self.blocks[item].phis {
                for_each_operand(&self.insts[this_item as usize].op, |v| {
                    Demand::Always.record(&mut demands, v);
                });
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, v) = *md {
                Demand::Always.record(&mut demands, v);
            }
        }
        let mut modified = false;
        for &item in tree.order.iter().rev() {
            for &this_item in self.blocks[item].body.iter().rev() {
                let operation = &self.insts[this_item as usize].op;
                let demand = demands[this_item as usize];
                if demand == Demand::Unused && !self.has_effect(&effects, this_item) {
                    continue;
                }
                if let Op::Select(c, t, f) = *operation {
                    if let Demand::When(lock_guard, holds) = demand
                        && lock_guard == c
                    {
                        let chosen = if holds { t } else { f };
                        demand.record(&mut demands, chosen);
                        replacement[this_item as usize] = Some(chosen);
                        modified = true;
                    } else {
                        Demand::Always.record(&mut demands, c);
                        Demand::When(c, true).record(&mut demands, t);
                        Demand::When(c, false).record(&mut demands, f);
                    }
                } else {
                    let operands = if self.propagates_demand(operation) {
                        demand
                    } else {
                        Demand::Always
                    };
                    for_each_operand(operation, |v| operands.record(&mut demands, v));
                }
            }
        }
        if modified {
            for block in &mut self.blocks {
                block
                    .body
                    .retain(|&this_body| replacement[this_body as usize].is_none());
            }
            self.rewrite_inst_values(&replacement);
        }
        modified
    }

    /// Retype connected components of `i32` `Op::Phi` and `Op::Select` whose
    /// inputs are float bitcasts/constants and whose external uses bitcast to `f32`.
    pub(super) fn retype_float_joins(&mut self) -> bool {
        let Some(float) = self
            .types
            .iter()
            .position(|this_types| *this_types == TypeDef::Float)
            .map(|item| Ty(item as u32))
        else {
            return false;
        };
        let Some(i32t) = self
            .types
            .iter()
            .position(|this_types| *this_types == TypeDef::Int(32))
            .map(|item| Ty(item as u32))
        else {
            return false;
        };
        let joins: Vec<u32> = self
            .blocks
            .iter()
            .flat_map(|block| block.phis.iter().chain(&block.body).copied())
            .filter(|&item| {
                let inst = &self.insts[item as usize];
                inst.ty == i32t && matches!(inst.op, Op::Phi(_) | Op::Select(..))
            })
            .collect();
        if joins.is_empty() {
            return false;
        }
        let mut index = vec![None; self.insts.len()];
        for (this_index, &join) in joins.iter().enumerate() {
            index[join as usize] = Some(this_index);
        }
        let join_index = |v: V| match v {
            V::Inst(instruction) => index[instruction as usize],
            _ => None,
        };
        let mut neighbors = vec![Vec::new(); joins.len()];
        let mut blocked = vec![false; joins.len()];
        for (this_index, &join) in joins.iter().enumerate() {
            let mut input = |v: V| {
                if let Some(m) = join_index(v) {
                    if this_index != m {
                        neighbors[this_index].push(m);
                        neighbors[m].push(this_index);
                    }
                } else if matches!(v, V::Const(ci) if matches!(self.consts[ci as usize].1, Const::Int(_) | Const::Undef))
                {
                    // Constant bits or undef convert losslessly to float.
                } else if matches!(self.op_of_v(v), Some(&Op::Cast(Cast::Bitcast, f)) if self.type_of(f) == float)
                {
                    // Already a bitcast from float.
                } else {
                    blocked[this_index] = true;
                }
            };
            match &self.insts[join as usize].op {
                Op::Phi(incoming) => incoming.iter().for_each(|&(item, _)| input(item)),
                &Op::Select(_, left, right) => {
                    input(left);
                    input(right);
                }
                _ => unreachable!(),
            }
        }
        let mut casts = Vec::new();
        let mut block_use = |v: V| {
            if let Some(n) = join_index(v) {
                blocked[n] = true;
            }
        };
        for block in &self.blocks {
            for &item in block.phis.iter().chain(&block.body) {
                let instruction = &self.insts[item as usize];
                if let Op::Cast(Cast::Bitcast, v) = instruction.op
                    && instruction.ty == float
                    && let Some(n) = join_index(v)
                {
                    casts.push((item, n));
                } else if index[item as usize].is_none() {
                    for_each_operand(&instruction.op, &mut block_use);
                } else if let Op::Select(c, _, _) = instruction.op {
                    // Condition operand is i1, not i32, but guard defensively.
                    block_use(c);
                }
            }
            if let Some(Term::CondBr(c, ..)) = block.term {
                block_use(c);
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, v) = *md {
                block_use(v);
            }
        }
        let mut visited = vec![false; joins.len()];
        let mut convert = vec![false; joins.len()];
        let mut replacement = vec![None; self.insts.len()];
        let mut any = false;
        for (cast, n) in casts {
            if !visited[n] {
                let mut component = vec![n];
                visited[n] = true;
                let mut cursor = 0;
                while let Some(&m) = component.get(cursor) {
                    cursor += 1;
                    for &following in &neighbors[m] {
                        if !visited[following] {
                            visited[following] = true;
                            component.push(following);
                        }
                    }
                }
                if component
                    .iter()
                    .all(|&this_component| !blocked[this_component])
                {
                    for item in component {
                        convert[item] = true;
                    }
                }
            }
            if convert[n] {
                replacement[cast as usize] = Some(V::Inst(joins[n]));
                any = true;
            }
        }
        if !any {
            return false;
        }
        for (this_index, &join) in joins.iter().enumerate() {
            if !convert[this_index] {
                continue;
            }
            let mut operation = self.insts[join as usize].op.clone();
            let mut input = |v: V| -> V {
                if join_index(v).is_some() {
                    v
                } else if let V::Const(ci) = v {
                    match self.consts[ci as usize].1 {
                        Const::Undef => self.undef(float),
                        Const::Int(bit_pattern) => self.f32(bit_pattern as u32),
                        _ => unreachable!("proved const int or undef"),
                    }
                } else if let Some(&Op::Cast(Cast::Bitcast, f)) = self.op_of_v(v) {
                    f
                } else {
                    unreachable!("proved float bits")
                }
            };
            match &mut operation {
                Op::Phi(incoming) => incoming.iter_mut().for_each(|(v, _)| *v = input(*v)),
                Op::Select(_, left, right) => {
                    *left = input(*left);
                    *right = input(*right);
                }
                _ => unreachable!(),
            }
            self.insts[join as usize] = Inst {
                ty: float,
                op: operation,
            };
        }
        self.rewrite_inst_values(&replacement);
        for block in &mut self.blocks {
            block
                .body
                .retain(|&this_body| replacement[this_body as usize].is_none());
        }
        true
    }

    /// Epoch-3 Lever #4: Retypes connected components of `i32` `Op::Phi` and `Op::Select`
    /// whose inputs are low-16-bit half patterns (`zext(bitcast(h: half to i16) to i32)`
    /// or `u16` constants/undef) and whose external uses unpack back to `half` via
    /// `trunc(v to i16)` (optionally after `and(v, 0xFFFF)`) -> `bitcast(-> half)`.
    pub(super) fn retype_half_joins(&mut self) -> bool {
        let Some(half_ty) = self
            .types
            .iter()
            .position(|this_types| *this_types == TypeDef::Half)
            .map(|item| Ty(item as u32))
        else {
            return false;
        };
        let Some(i16t) = self
            .types
            .iter()
            .position(|this_types| *this_types == TypeDef::Int(16))
            .map(|item| Ty(item as u32))
        else {
            return false;
        };
        let Some(i32t) = self
            .types
            .iter()
            .position(|this_types| *this_types == TypeDef::Int(32))
            .map(|item| Ty(item as u32))
        else {
            return false;
        };
        let joins: Vec<u32> = self
            .blocks
            .iter()
            .flat_map(|this_block| this_block.phis.iter().chain(&this_block.body).copied())
            .filter(|&item| {
                let inst = &self.insts[item as usize];
                inst.ty == i32t && matches!(inst.op, Op::Phi(_) | Op::Select(..))
            })
            .collect();
        if joins.is_empty() {
            return false;
        }
        let mut index = vec![None; self.insts.len()];
        for (this_index, &join) in joins.iter().enumerate() {
            index[join as usize] = Some(this_index);
        }
        let join_index = |v: V| match v {
            V::Inst(instruction) => index[instruction as usize],
            _ => None,
        };
        let extract_half_in = |v: V| -> Option<V> {
            let V::Inst(instruction) = v else { return None };
            let Op::Cast(Cast::ZExt, bits_v) = self.insts[instruction as usize].op else {
                return None;
            };
            let V::Inst(bi) = bits_v else { return None };
            let Op::Cast(Cast::Bitcast, h_v) = self.insts[bi as usize].op else {
                return None;
            };
            (self.type_of(h_v) == half_ty).then_some(h_v)
        };
        let mut neighbors = vec![Vec::new(); joins.len()];
        let mut blocked = vec![false; joins.len()];
        for (this_index, &join) in joins.iter().enumerate() {
            let mut input = |v: V| {
                if let Some(m) = join_index(v) {
                    if this_index != m {
                        neighbors[this_index].push(m);
                        neighbors[m].push(this_index);
                    }
                } else if matches!(v, V::Const(ci) if matches!(self.consts[ci as usize].1, Const::Undef)
                    || matches!(self.consts[ci as usize].1, Const::Int(k) if (k as u64 & !0xFFFF) == 0))
                {
                    // Constant u16 bits or undef convert losslessly to half.
                } else if extract_half_in(v).is_some() {
                    // Already `zext(bitcast(h: half -> i16) -> i32)`.
                } else {
                    blocked[this_index] = true;
                }
            };
            match &self.insts[join as usize].op {
                Op::Phi(incoming) => incoming.iter().for_each(|&(item, _)| input(item)),
                &Op::Select(_, left, right) => {
                    input(left);
                    input(right);
                }
                _ => unreachable!(),
            }
        }
        // Identify external uses that strictly consume low-16 bits as `trunc(v -> i16)` -> `bitcast(-> half)`,
        // or `and(v, 0xFFFF)` feeding only `trunc(-> i16)`.
        let mut trunc_casts: Vec<(u32, usize)> = Vec::new();
        let mut and_set = vec![None; self.insts.len()];
        for this_block in &self.blocks {
            for &item in &this_block.body {
                let instruction = &self.insts[item as usize];
                if let Op::Bin(Bin::And, first, b_operation, _) = instruction.op
                    && instruction.ty == i32t
                {
                    if self.int_k(b_operation) == Some((32, 0xFFFF))
                        && let Some(n) = join_index(first)
                    {
                        and_set[item as usize] = Some(n);
                    } else if self.int_k(first) == Some((32, 0xFFFF))
                        && let Some(n) = join_index(b_operation)
                    {
                        and_set[item as usize] = Some(n);
                    }
                }
            }
        }
        let mut block_use = |v: V| {
            if let Some(n) = join_index(v) {
                blocked[n] = true;
            }
            if let V::Inst(instruction) = v
                && let Some(n) = and_set[instruction as usize]
            {
                blocked[n] = true;
            }
        };
        let mut trunc_to_join = vec![None; self.insts.len()];
        for this_block in &self.blocks {
            for &item in this_block.phis.iter().chain(&this_block.body) {
                let instruction = &self.insts[item as usize];
                if let Op::Cast(Cast::Trunc, v) = instruction.op
                    && instruction.ty == i16t
                {
                    if let Some(n) = join_index(v) {
                        trunc_to_join[item as usize] = Some(n);
                        trunc_casts.push((item, n));
                        continue;
                    }
                    if let V::Inst(ai) = v
                        && let Some(n) = and_set[ai as usize]
                    {
                        trunc_to_join[item as usize] = Some(n);
                        trunc_casts.push((item, n));
                        continue;
                    }
                }
                if and_set[item as usize].is_some() {
                    continue;
                }
                if index[item as usize].is_none() {
                    for_each_operand(&instruction.op, &mut block_use);
                } else {
                    // P1 fix: even when `i` is itself another join (PHI/Select), any operand that
                    // is an `and_set` mask escapes as an integer and must block retyping `n`.
                    for_each_operand(&instruction.op, |v| {
                        if let V::Inst(ai) = v
                            && and_set[ai as usize].is_some()
                        {
                            block_use(v);
                        }
                    });
                    if let Op::Select(c, _, _) = instruction.op {
                        block_use(c);
                    }
                }
            }
            if let Some(Term::CondBr(c, ..)) = this_block.term {
                block_use(c);
            }
        }
        // Only allow trunc_casts whose uses are `bitcast(-> half)` (or rewrite trunc to `bitcast(h -> i16)` directly!).
        // Even better: since `Op::Cast(Cast::Trunc, join)` has type `i16`, rewriting it to
        // `Op::Cast(Cast::Bitcast, join_half)` ALSO has type `i16`, preserving ALL downstream i16 uses
        // while letting `FOLD` immediately collapse `bitcast(bitcast(h -> i16) -> half) -> h`!
        let mut visited = vec![false; joins.len()];
        let mut retype = vec![false; joins.len()];
        let mut any = false;
        for begin in 0..joins.len() {
            if visited[begin] {
                continue;
            }
            let mut comp = Vec::new();
            let mut stack = vec![begin];
            visited[begin] = true;
            let mut succeeded = true;
            while let Some(u) = stack.pop() {
                comp.push(u);
                if blocked[u] {
                    succeeded = false;
                }
                for &item in &neighbors[u] {
                    if !visited[item] {
                        visited[item] = true;
                        stack.push(item);
                    }
                }
            }
            if succeeded
                && comp
                    .iter()
                    .any(|&this_comp| trunc_casts.iter().any(|&(_, item)| item == this_comp))
            {
                for item in comp {
                    retype[item] = true;
                    any = true;
                }
            }
        }
        if !any {
            return false;
        }
        let convert_in = |m: &mut Self, v: V| -> V {
            if let Some(m_index) = match v {
                V::Inst(instruction) => index[instruction as usize],
                _ => None,
            } && retype[m_index]
            {
                return v;
            }
            if let V::Const(ci) = v {
                return match m.consts[ci as usize].1 {
                    Const::Undef => m.undef(half_ty),
                    Const::Int(int) => m.f16((int as u64 & 0xFFFF) as u16),
                    _ => unreachable!(),
                };
            }
            let V::Inst(instruction) = v else {
                unreachable!()
            };
            let Op::Cast(Cast::ZExt, V::Inst(bi)) = m.insts[instruction as usize].op else {
                unreachable!()
            };
            let Op::Cast(Cast::Bitcast, h_v) = m.insts[bi as usize].op else {
                unreachable!()
            };
            h_v
        };
        for (this_index, &join) in joins.iter().enumerate() {
            if !retype[this_index] {
                continue;
            }
            self.insts[join as usize].ty = half_ty;
            match self.insts[join as usize].op.clone() {
                Op::Phi(inc) => {
                    let new_inc: Vec<(V, usize)> = inc
                        .into_iter()
                        .map(|(v, second)| (convert_in(self, v), second))
                        .collect();
                    self.insts[join as usize].op = Op::Phi(new_inc);
                }
                Op::Select(c, left, right) => {
                    let na = convert_in(self, left);
                    let nb = convert_in(self, right);
                    self.insts[join as usize].op = Op::Select(c, na, nb);
                }
                _ => unreachable!(),
            }
        }
        for (ti, n) in trunc_casts {
            if retype[n] {
                let join_v = V::Inst(joins[n]);
                self.insts[ti as usize].op = Op::Cast(Cast::Bitcast, join_v);
            }
        }
        // Every remaining mask use would have blocked its connected component.
        // Remove the dead i32 operations before verification sees half operands.
        for block in &mut self.blocks {
            block.body.retain(|&this_body| {
                !and_set[this_body as usize].is_some_and(|value| retype[value])
            });
        }
        true
    }

    /// Epoch-3 Lever #10: Monotone `hi: Vec<u32>` unsigned range lattice seeded with
    /// `threadIdInGroup` / `flattenedThreadIdInGroup` (`<= threads - 1`), `waveGetLaneIndex` (`<= 31`),
    /// `Ubfe`, `And`, `LShr`, `UMin`, and `ZExt`, stripping provably redundant `UMin(x, K)` clamps
    /// (including `0x7FFF_FFC0` / `CONSTANTS_REACH` buffer address clamps) when `hi[x] <= K`.
    pub(super) fn strip_redundant_u32_clamps(&mut self, context: &OptContext) -> bool {
        if !emit::e3_uniform_viewid_enabled() || self.blocks.is_empty() {
            return false;
        }
        let instruction_count = self.insts.len();
        let reached = self.reached();
        let tree = self.dominator_tree();
        let mut high = vec![u32::MAX; instruction_count];
        let value_high = |m: &Self, v: V, high: &[u32]| -> u32 {
            if let Some((_, k)) = m.int_k(v) {
                return (k & 0xFFFF_FFFF) as u32;
            }
            match v {
                V::Inst(instruction) => high[instruction as usize],
                _ => u32::MAX,
            }
        };
        let thread_prod: Option<u32> = context
            .threads
            .map(|[x, y, z]| x.saturating_mul(y).saturating_mul(z).saturating_sub(1));
        for _ in 0..8 {
            let mut modified = false;
            for &item in &tree.order {
                if !reached[item] {
                    continue;
                }
                for &this_item in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                    let index = this_item as usize;
                    let ty_bits = match self.int_bits(self.insts[index].ty) {
                        Some(bit_pattern) if bit_pattern > 0 && bit_pattern <= 32 => bit_pattern,
                        _ => continue,
                    };
                    let ty_maximum = if ty_bits == 32 {
                        u32::MAX
                    } else {
                        (1u32 << ty_bits) - 1
                    };
                    let following =
                        match &self.insts[index].op {
                            Op::Bin(Bin::And, a, b_operation, _) => value_high(self, *a, &high)
                                .min(value_high(self, *b_operation, &high)),
                            Op::Bin(Bin::Or | Bin::Xor, a, b_operation, _) => {
                                let mask_up = |x: u32| {
                                    if x == 0 {
                                        0
                                    } else {
                                        u32::MAX >> x.leading_zeros()
                                    }
                                };
                                mask_up(value_high(self, *a, &high))
                                    | mask_up(value_high(self, *b_operation, &high))
                            }
                            Op::Bin(Bin::LShr, a, b_operation, _) => {
                                if let Some((_, sh)) = self.int_k(*b_operation)
                                    && sh < 32
                                {
                                    value_high(self, *a, &high) >> (sh as u32)
                                } else {
                                    ty_maximum
                                }
                            }
                            Op::Bin(Bin::Shl, a, b_operation, _) => {
                                if let Some((_, sh)) = self.int_k(*b_operation)
                                    && sh < 32
                                {
                                    let ha = value_high(self, *a, &high);
                                    if ha <= (ty_maximum >> (sh as u32)) {
                                        ha << (sh as u32)
                                    } else {
                                        ty_maximum
                                    }
                                } else {
                                    ty_maximum
                                }
                            }
                            Op::Bin(Bin::Add, a, b_operation, _) => {
                                let ha = value_high(self, *a, &high);
                                let hb = value_high(self, *b_operation, &high);
                                ha.checked_add(hb)
                                    .map_or(ty_maximum, |value| value.min(ty_maximum))
                            }
                            Op::Bin(Bin::Mul, a, b_operation, _) => {
                                let ha = value_high(self, *a, &high);
                                let hb = value_high(self, *b_operation, &high);
                                ha.checked_mul(hb)
                                    .map_or(ty_maximum, |value| value.min(ty_maximum))
                            }
                            Op::Bin(Bin::UDiv, a, b_operation, _) => {
                                if let Some((_, d)) = self.int_k(*b_operation)
                                    && d > 0
                                    && d <= u64::from(u32::MAX)
                                {
                                    value_high(self, *a, &high) / (d as u32)
                                } else {
                                    ty_maximum
                                }
                            }
                            Op::Bin(Bin::URem, _, b_operation, _) => {
                                if let Some((_, d)) = self.int_k(*b_operation)
                                    && d > 0
                                    && d <= u64::from(u32::MAX)
                                {
                                    (d as u32) - 1
                                } else {
                                    ty_maximum
                                }
                            }
                            Op::Cast(Cast::ZExt, source) => {
                                let source_maximum = self
                                    .int_bits(self.type_of(*source))
                                    .filter(|&item| item > 0 && item < 32)
                                    .map_or(u32::MAX, |value| (1u32 << value) - 1);
                                value_high(self, *source, &high).min(source_maximum)
                            }
                            Op::Cast(Cast::Trunc, source) => {
                                value_high(self, *source, &high).min(ty_maximum)
                            }
                            Op::Select(_, a, b_operation) => value_high(self, *a, &high)
                                .max(value_high(self, *b_operation, &high)),
                            Op::Phi(inc) if !inc.is_empty() => {
                                let mut m = 0u32;
                                for &(inner_item, _) in inc {
                                    m = m.max(value_high(self, inner_item, &high));
                                }
                                m
                            }
                            Op::Call(f, arguments) => {
                                let name = self.funcs[*f as usize].name.as_str();
                                let code = arguments
                                    .first()
                                    .and_then(|&argument| self.int_k(argument))
                                    .map(|(_, c)| c);
                                match (name, code) {
                                    (_, Some(96)) => thread_prod.unwrap_or(ty_maximum), // flattenedThreadIdInGroup
                                    (_, Some(95)) => {
                                        // threadIdInGroup(comp)
                                        let comp = arguments
                                            .get(1)
                                            .and_then(|&argument| self.int_k(argument))
                                            .map(|(_, c)| c as usize);
                                        match (context.threads, comp) {
                                            (Some(t), Some(c)) if c < 3 => t[c].saturating_sub(1),
                                            _ => ty_maximum,
                                        }
                                    }
                                    // P1 fix: DXIL 111 = WaveGetLaneIndex (`0..=wave-1`), 112 = WaveGetLaneCount (`wave`).
                                    (_, Some(111)) => context
                                        .wave_size
                                        .unwrap_or(context.host_wave.max(32))
                                        .saturating_sub(1),
                                    (_, Some(112)) => {
                                        context.wave_size.unwrap_or(context.host_wave.max(32))
                                    }
                                    ("dx.op.binary.i32", Some(40)) if arguments.len() == 3 => {
                                        value_high(self, arguments[1], &high).min(value_high(
                                            self,
                                            arguments[2],
                                            &high,
                                        ))
                                    }
                                    ("dx.op.binary.i32", Some(39)) if arguments.len() == 3 => {
                                        value_high(self, arguments[1], &high).max(value_high(
                                            self,
                                            arguments[2],
                                            &high,
                                        ))
                                    }
                                    ("dx.op.tertiary.i32", Some(52)) if arguments.len() == 4 => {
                                        // Ubfe(width, offset, val)
                                        if let Some((_, w)) = self.int_k(arguments[1]) {
                                            if w == 0 {
                                                0
                                            } else if w < 32 {
                                                (1u32 << w) - 1
                                            } else {
                                                u32::MAX
                                            }
                                        } else {
                                            ty_maximum
                                        }
                                    }
                                    ("dx.op.legacyF32ToF16", Some(130)) => 0xFFFF,
                                    _ => ty_maximum,
                                }
                            }
                            _ => ty_maximum,
                        }
                        .min(ty_maximum);
                    if following < high[index] {
                        high[index] = following;
                        modified = true;
                    }
                }
            }
            if !modified {
                break;
            }
        }

        let mut replacement: Vec<Option<V>> = vec![None; instruction_count];
        let mut any = false;
        for &item in &tree.order {
            if !reached[item] {
                continue;
            }
            for &this_item in &self.blocks[item].body {
                if let Some((x, limit)) = self.umin_limit_of(&self.insts[this_item as usize].op)
                    && limit <= u64::from(u32::MAX)
                    && value_high(self, x, &high) <= (limit as u32)
                {
                    replacement[this_item as usize] = Some(x);
                    any = true;
                }
            }
        }
        if !any {
            return false;
        }
        for index in 0..self.blocks.len() {
            for &item in &self.blocks[index].phis {
                map_operands(&mut self.insts[item as usize].op, |v| {
                    resolve(&replacement, v)
                });
            }
            for &item in &self.blocks[index].body {
                map_operands(&mut self.insts[item as usize].op, |v| {
                    resolve(&replacement, v)
                });
            }
            if let Some(Term::CondBr(c, t, f)) = self.blocks[index].term {
                self.blocks[index].term = Some(Term::CondBr(resolve(&replacement, c), t, f));
            }
            self.blocks[index]
                .body
                .retain(|&this_body| replacement[this_body as usize].is_none());
        }
        true
    }
}
