//! Exception-source non-finiteness taint analysis (FLM3) and post-guard FMad fusion.
//! Ported from Native-Runtime-AMD (xlate/src/emit/bitcode/opt.rs).

use super::super::super::flm3_fast_enabled;
use super::super::for_each_operand;
use super::flm_bounds::ExpBound;
use super::*;
use crate::det::HashMap;
use std::mem;

/// Condition and polarity known to hold on the active lane for a [`Module::may_produce_nonfinite`]
/// query (`want == true` on the true arm of `Select(cond, t, f)` / EXEC-guarded writes;
/// `want == false` on the false arm). Cleared across every `Phi` and cross-lane wave/quad op.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guard {
    cond: V,
    want: bool,
}

/// Per-query deduplication and work budget for [`Module::may_produce_nonfinite`].
///
/// Key layout (`u64`):
/// - bits `61..63`: domain kind (`0` = float, `1` = `i32` bits, `2` = `f16` low bits, `3` = `f16` high bits)
/// - bits `29..61`: guard tag (`0` = unguarded, `((gi + 1) << 1) | want` for `V::Inst(gi)`)
/// - bits `0..29`: SSA instruction index (`V::Inst(i)`)
/// - bit `63` is always `0`, so `EMPTY = u64::MAX` is disjoint from every valid key.
///
/// Backed by a fixed-size 4096-slot open-addressed linear-probing table with a 2048-entry LIFO
/// `undo` stack (kept in a reusable thread-local scratch buffer so queries allocate 0 bytes on
/// stack or heap) for exact O(1) lookup and O(delta) `rollback(mark)` (LIFO rollback never breaks
/// probe chains of earlier entries inserted before `mark`).
struct NonfiniteVisit {
    slots: Box<[u64; 4096]>,
    undo: Box<[u16; 2048]>,
    len: usize,
    refines: u8,
}

enum VisitEnter {
    /// Already visited in this query — monotone `||` reachability means skipping is exact.
    AlreadySeen,
    /// Newly entered — caller should inspect the instruction's operands.
    Proceed,
    /// Work budget exhausted or instruction index exceeds 29 bits — treat conservatively as tainted.
    Exhausted,
}

impl NonfiniteVisit {
    const MAX_INST: u32 = 1 << 29;
    const MAX_REFINES: u8 = 8;
    const EMPTY: u64 = u64::MAX;
    const MASK: usize = 4095;

    fn new() -> Self {
        Self {
            slots: Box::new([Self::EMPTY; 4096]),
            undo: Box::new([0; 2048]),
            len: 0,
            refines: 0,
        }
    }

    fn with_scratch<R>(callback: impl FnOnce(&mut Self) -> R) -> R {
        thread_local! {
            static SCRATCH: std::cell::RefCell<NonfiniteVisit> =
                std::cell::RefCell::new(NonfiniteVisit::new());
        }
        SCRATCH.with(|cell| {
            let mut this_cell = cell.borrow_mut();
            this_cell.rollback(0);
            this_cell.refines = 0;
            struct Reset<'a>(&'a mut NonfiniteVisit);
            impl Drop for Reset<'_> {
                fn drop(&mut self) {
                    self.0.rollback(0);
                    self.0.refines = 0;
                }
            }
            let lock_guard = Reset(&mut *this_cell);
            callback(lock_guard.0)
        })
    }

    #[inline]
    fn mark(&self) -> usize {
        self.len
    }

    #[inline]
    fn rollback(&mut self, mark: usize) {
        while self.len > mark {
            self.len -= 1;
            let slot = self.undo[self.len] as usize;
            self.slots[slot] = Self::EMPTY;
        }
    }

    #[inline]
    fn hash_slot(lookup_key: u64) -> usize {
        // Fibonacci / splitmix64 avalanche into 9 bits.
        let mut x = lookup_key.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        x ^= x >> 32;
        (x as usize) & Self::MASK
    }

    fn enter(&mut self, category: u32, lock_guard: Option<Guard>, instruction: u32) -> VisitEnter {
        if instruction >= Self::MAX_INST {
            return VisitEnter::Exhausted;
        }
        let guard_tag: u64 = match lock_guard {
            None => 0,
            Some(Guard {
                cond: V::Inst(gi),
                want: expected,
            }) => {
                if gi >= Self::MAX_INST {
                    return VisitEnter::Exhausted;
                }
                (((gi as u64) + 1) << 1) | u64::from(expected)
            }
            Some(Guard { want: expected, .. }) => u64::from(expected) + 1,
        };
        let lookup_key = ((category as u64) << 61) | (guard_tag << 29) | (instruction as u64);
        debug_assert_ne!(lookup_key, Self::EMPTY);
        let mut index = Self::hash_slot(lookup_key);
        loop {
            let slot = self.slots[index];
            if slot == lookup_key {
                return VisitEnter::AlreadySeen;
            }
            if slot == Self::EMPTY {
                break;
            }
            index = (index + 1) & Self::MASK;
        }
        if self.len >= self.undo.len() {
            return VisitEnter::Exhausted;
        }
        self.slots[index] = lookup_key;
        self.undo[self.len] = index as u16;
        self.len += 1;
        VisitEnter::Proceed
    }
}

/// Float domain fact requested from an active lane [`Guard`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum GuardReq {
    /// `x >= 0.0` (safe for `Sqrt`).
    NonNeg,
    /// `x > 0.0` (safe for `Rsqrt`).
    Pos,
    /// `x != 0.0` (safe for `FDiv` denominator and `legacy_mul` nonzero finite factor).
    NonZero,
}

impl Module {
    ///
    /// Returns `(changed, simplified_muls)` where `simplified_muls[mi]` is `true` for every
    /// `Bin::Mul` instruction `mi` exposed by eliminating a tagged `Select` guard.
    pub(super) fn simplify_legacy_mul_guards(
        &mut self,
        sound: bool,
        zero_sign: bool,
    ) -> (bool, Vec<bool>) {
        if self.legacy_mul_guards.is_empty() || self.blocks.is_empty() {
            return (false, Vec::new());
        }
        let mut is_guard = vec![false; self.insts.len()];
        for &legacy_mul_guard in &self.legacy_mul_guards {
            if let Some(slot) = is_guard.get_mut(legacy_mul_guard as usize) {
                *slot = true;
            }
        }
        let fast_flm3 = !sound && !zero_sign && flm3_fast_enabled();
        let mut class_protected = if fast_flm3 {
            Some(self.class_check_cone())
        } else {
            None
        };
        let mut any_changed = false;
        if let Some(ref mut prot) = class_protected {
            if self.clamp_rsqrt_normalize(prot) {
                any_changed = true;
                is_guard.resize(self.insts.len(), false);
            }
        }
        // CFG edges never change inside this loop, so the dominator tree is computed once.
        let tree = self.dominator_tree();
        let mut simplified_muls = vec![false; self.insts.len()];
        for _ in 0..3 {
            let mut replacement: Vec<Option<V>> = vec![None; self.insts.len()];
            let mut modified = false;
            let bounds = sound.then(|| self.exp_bounds());

            fn walk(
                module: &Module,
                tree: &Tree,
                number: usize,
                mut dom_guard: Option<Guard>,
                bounds: Option<&[Option<ExpBound>]>,
                zero_sign: bool,
                class_protected: Option<&[bool]>,
                is_guard: &[bool],
                replacement: &mut [Option<V>],
                simplified_muls: &mut [bool],
                modified: &mut bool,
            ) {
                if tree.preds[number].len() == 1 {
                    let p = tree.preds[number][0];
                    if let Some(Term::CondBr(cond, t, f)) = module.blocks[p].term
                        && t != f
                        && matches!(cond, V::Inst(_))
                    {
                        dom_guard = Some(Guard {
                            cond,
                            want: number == t,
                        });
                    }
                }
                for &item in &module.blocks[number].body {
                    if !is_guard[item as usize] {
                        continue;
                    }
                    let Op::Select(_, zero_v, mul_v) = module.insts[item as usize].op else {
                        continue;
                    };
                    if module.float_k(zero_v) != Some(0.0) {
                        continue;
                    }
                    let V::Inst(instruction) = mul_v else {
                        continue;
                    };
                    let Op::Bin(Bin::Mul, first, b_operation, _) =
                        module.insts[instruction as usize].op
                    else {
                        continue;
                    };
                    let lax = bounds.is_none();
                    let not_zero_k = |x: V| {
                        let float_k_result = module.float_k(x);
                        float_k_result.is_some_and(|value| {
                            value.is_normal() || (lax && value != 0.0 && value.is_finite())
                        })
                    };
                    let finite = |x: V| match bounds {
                        Some(current_state) => module.bounded_finite(x, current_state),
                        None => !module.may_produce_nonfinite_g(x, 64, dom_guard),
                    };
                    let never_zero = |x: V| {
                        not_zero_k(x) || (finite(x) && module.is_nonzero_float_g(x, 6, dom_guard))
                    };
                    let safe = if let Some(prot) = class_protected {
                        if prot[item as usize] {
                            // Strictly preserve exact legacy-mul semantics inside
                            // `isSpecialFloat` / `fcmp ord|uno` cones (`CLASS_CONE_MUL`).
                            false
                        } else if module.same_float_val_g(first, b_operation, dom_guard)
                            || not_zero_k(first)
                            || not_zero_k(b_operation)
                        {
                            true
                        } else {
                            let fa = !module.may_be_non_finite_fast_g(first, 4, dom_guard);
                            let fb = !module.may_be_non_finite_fast_g(b_operation, 4, dom_guard);
                            (fa && fb)
                                || (fa && module.is_nonzero_float_g(first, 6, dom_guard))
                                || (fb && module.is_nonzero_float_g(b_operation, 6, dom_guard))
                        }
                    } else if module.same_float_val_g(first, b_operation, dom_guard) {
                        true
                    } else if zero_sign {
                        never_zero(first) && never_zero(b_operation)
                    } else if not_zero_k(first) || not_zero_k(b_operation) {
                        true
                    } else if let Some(current_state) = bounds {
                        let fa = module.bounded_finite(first, current_state);
                        let fb = module.bounded_finite(b_operation, current_state);
                        (fa && fb)
                            || (fa && module.is_nonzero_float_g(first, 6, dom_guard))
                            || (fb && module.is_nonzero_float_g(b_operation, 6, dom_guard))
                    } else {
                        let fa = !module.may_produce_nonfinite_g(first, 64, dom_guard);
                        let fb = !module.may_produce_nonfinite_g(b_operation, 64, dom_guard);
                        (fa && fb)
                            || (fa && module.is_nonzero_float_g(first, 6, dom_guard))
                            || (fb && module.is_nonzero_float_g(b_operation, 6, dom_guard))
                    };
                    if safe {
                        replacement[item as usize] = Some(mul_v);
                        simplified_muls[instruction as usize] = true;
                        *modified = true;
                    }
                }
                for &child in &tree.children[number] {
                    walk(
                        module,
                        tree,
                        child,
                        dom_guard,
                        bounds,
                        zero_sign,
                        class_protected,
                        is_guard,
                        replacement,
                        simplified_muls,
                        modified,
                    );
                }
            }

            walk(
                self,
                &tree,
                0,
                None,
                bounds.as_deref(),
                zero_sign,
                class_protected.as_deref(),
                &is_guard,
                &mut replacement,
                &mut simplified_muls,
                &mut modified,
            );
            if !modified {
                break;
            }
            any_changed = true;
            for block in &mut self.blocks {
                block
                    .body
                    .retain(|&this_body| replacement[this_body as usize].is_none());
                if let Some(Term::CondBr(c, t, f)) = block.term {
                    block.term = Some(Term::CondBr(resolve(&replacement, c), t, f));
                }
            }
            let (blocks, instructions) = (&self.blocks, &mut self.insts);
            for block in blocks {
                for &item in block.phis.iter().chain(&block.body) {
                    map_operands(&mut instructions[item as usize].op, |v| {
                        resolve(&replacement, v)
                    });
                }
            }
        }
        if let Some(ref prot) = class_protected {
            if self.narrow_single_finite_guards(&is_guard, prot) {
                any_changed = true;
            }
        }
        (any_changed, simplified_muls)
    }

    /// Under `VELO_FLM3_FAST`, narrows remaining 2-factor `FMin(FAbs(a), FAbs(b)) == 0.0`
    /// legacy-mul guards outside `class_protected` to a single `OEQ(finite_op, 0.0)` check
    /// whenever exactly one operand is finite (eliminating 2 `FAbs` + 1 `FMin` per guard).
    fn narrow_single_finite_guards(&mut self, is_guard: &[bool], protected: &[bool]) -> bool {
        let reached = self.reached();
        let mut updates: Vec<(u32, V)> = Vec::new();
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &item in &block.body {
                if (item as usize) >= is_guard.len()
                    || !is_guard[item as usize]
                    || protected.get(item as usize).copied().unwrap_or(false)
                {
                    continue;
                }
                let Op::Select(condition, zero_v, mul_v) = self.insts[item as usize].op else {
                    continue;
                };
                if self.float_k(zero_v) != Some(0.0) {
                    continue;
                }
                let V::Inst(instruction) = mul_v else {
                    continue;
                };
                let Op::Bin(Bin::Mul, a, b_operation, _) = self.insts[instruction as usize].op
                else {
                    continue;
                };
                let V::Inst(ci) = condition else { continue };
                let Op::Cmp(pred::OEQ, lhs, rhs) = self.insts[ci as usize].op else {
                    continue;
                };
                let requested = if self.float_k(rhs) == Some(0.0) {
                    lhs
                } else if self.float_k(lhs) == Some(0.0) {
                    rhs
                } else {
                    continue;
                };
                // Only rewrite if `asked` is a 2-factor `FMin(FAbs(..), FAbs(..))` (not already single-factor).
                let V::Inst(ai) = requested else { continue };
                let Op::Call(_, ref cargs) = self.insts[ai as usize].op else {
                    continue;
                };
                if cargs.first().and_then(|&carg| self.int_k(carg)) != Some((32, 36)) {
                    continue;
                }
                let fa = !self.may_be_non_finite_fast_g(a, 4, None);
                let fb = !self.may_be_non_finite_fast_g(b_operation, 4, None);
                if fa != fb {
                    let finite_operation = if fa { a } else { b_operation };
                    updates.push((ci, finite_operation));
                }
            }
        }
        if updates.is_empty() {
            return false;
        }
        let zero = self.f32(0);
        for (ci, finite_operation) in updates {
            self.insts[ci as usize].op = Op::Cmp(pred::OEQ, finite_operation, zero);
        }
        true
    }

    /// Vodka-aligned `normalize(v)` clamp (`v * rsqrt(dot(v, v))` -> `v * rsqrt(max(dot, FLT_MIN))`):
    /// when `Rsqrt(dot)` over a sum of finite squares is consumed only by `Mul(r, c)` where `c == 0`
    /// whenever all square terms are zero (plus legacy-mul `FAbs`/`OEQ` guards on `r`), clamping
    /// `dot` to `f32::MIN_POSITIVE` keeps `0 * rsqrt(FLT_MIN) == 0` while proving `Rsqrt` finite,
    /// eliminating all 3 `legacy_mul` guards per `normalize(vec3)`.
    fn clamp_rsqrt_normalize(&mut self, protected: &mut Vec<bool>) -> bool {
        let reached = self.reached();
        let instruction_count = self.insts.len();
        let mut users_of: Vec<Vec<u32>> = vec![Vec::new(); instruction_count];
        let mut condition_used = vec![false; instruction_count];
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &identifier in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        users_of[instruction as usize].push(identifier);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), _, _)) = block.term {
                condition_used[u as usize] = true;
            }
        }
        let mut clamp_sites: Vec<(usize, u32, V)> = Vec::new();
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &r_id in &block.body {
                if protected.get(r_id as usize).copied().unwrap_or(false)
                    || condition_used[r_id as usize]
                {
                    continue;
                }
                let Op::Call(f, ref arguments) = self.insts[r_id as usize].op else {
                    continue;
                };
                if self.func_name(f) != "dx.op.unary.f32"
                    || arguments.len() != 2
                    || self.int_k(arguments[0]) != Some((32, 25))
                {
                    continue;
                }
                let dot = arguments[1];
                if self.is_lower_bounded_ge_g(dot, f32::MIN_POSITIVE, 6, None) {
                    continue;
                }
                let mut terms: Vec<V> = Vec::new();
                if !self.collect_finite_square_terms(dot, &mut terms, 6) || terms.is_empty() {
                    continue;
                }
                let r_users = &users_of[r_id as usize];
                if r_users.is_empty() {
                    continue;
                }
                let mut has_mul = false;
                let all_safe = r_users.iter().all(|&uid| {
                    if protected.get(uid as usize).copied().unwrap_or(false) {
                        return false;
                    }
                    match &self.insts[uid as usize].op {
                        Op::Bin(Bin::Mul, ma, megabytes, _) => {
                            let another = if *ma == V::Inst(r_id) {
                                *megabytes
                            } else if *megabytes == V::Inst(r_id) {
                                *ma
                            } else {
                                return false;
                            };
                            has_mul = true;
                            self.zero_when_terms_zero(another, dot, &terms, 3)
                        }
                        Op::Cmp(pred::OEQ, ca, cb) => {
                            (*ca == V::Inst(r_id) && self.float_k(*cb) == Some(0.0))
                                || (*cb == V::Inst(r_id) && self.float_k(*ca) == Some(0.0))
                        }
                        // Allow `FAbs(r)` used solely by `FMin(FAbs(r), _)` -> `OEQ(_, 0.0)` legacy-mul guard.
                        Op::Call(uf, uargs)
                            if self.func_name(*uf) == "dx.op.unary.f32"
                                && uargs.len() == 2
                                && self.int_k(uargs[0]) == Some((32, 6)) =>
                        {
                            !users_of[uid as usize].is_empty()
                                && users_of[uid as usize].iter().all(|&mid| {
                                    matches!(
                                        &self.insts[mid as usize].op,
                                        Op::Call(mf, margs)
                                            if self.func_name(*mf) == "dx.op.binary.f32"
                                                && margs.first().and_then(|&x| self.int_k(x)) == Some((32, 36))
                                    )
                                        && users_of[mid as usize].iter().all(|&cid| {
                                            matches!(
                                                self.insts[cid as usize].op,
                                                Op::Cmp(pred::OEQ, x, y)
                                                    if self.float_k(x) == Some(0.0)
                                                        || self.float_k(y) == Some(0.0)
                                            )
                                        })
                                })
                        }
                        _ => false,
                    }
                });
                if has_mul && all_safe {
                    clamp_sites.push((index, r_id, dot));
                }
            }
        }
        if clamp_sites.is_empty() {
            return false;
        }
        let f32t = self.float();
        let i32t = self.int(32);
        let signature = self.func_ty(f32t, vec![i32t, f32t, f32t]);
        let V::Func(f_bin) =
            self.function("dx.op.binary.f32", signature, Some(Attr::ReadNone), false)
        else {
            unreachable!()
        };
        let operation_fmax = self.i32(35);
        let flt_minimum = self.f32(f32::MIN_POSITIVE.to_bits());
        let mut by_block: HashMap<usize, Vec<(u32, u32)>> = HashMap::default();
        for (b, r_id, dot) in clamp_sites {
            let clamp_id = self.insts.len() as u32;
            self.insts.push(Inst {
                ty: f32t,
                op: Op::Call(f_bin, vec![operation_fmax, dot, flt_minimum]),
            });
            protected.push(false);
            if let Op::Call(_, ref mut arguments) = self.insts[r_id as usize].op {
                arguments[1] = V::Inst(clamp_id);
            }
            by_block.entry(b).or_default().push((r_id, clamp_id));
        }
        for (b, pairs) in by_block {
            let mut new_body = Vec::with_capacity(self.blocks[b].body.len() + pairs.len());
            for &identifier in &self.blocks[b].body {
                for &(r_id, clamp_id) in &pairs {
                    if r_id == identifier {
                        new_body.push(clamp_id);
                    }
                }
                new_body.push(identifier);
            }
            self.blocks[b].body = new_body;
        }
        true
    }

    fn collect_finite_square_terms(&self, v: V, terms: &mut Vec<V>, depth: u32) -> bool {
        if depth == 0 {
            return false;
        }
        if let Some(k) = self.float_k(v) {
            return k == 0.0;
        }
        let V::Inst(idx) = v else { return false };
        match &self.insts[idx as usize].op {
            Op::Bin(Bin::Mul, left, right, _)
                if *left == *right
                    && matches!(
                        self.types[self.insts[idx as usize].ty.0 as usize],
                        TypeDef::Float
                    )
                    && !self.may_be_non_finite_fast_g(*left, 4, None) =>
            {
                if !terms.contains(left) {
                    terms.push(*left);
                }
                true
            }
            Op::Bin(Bin::Add, left, right, _)
                if matches!(
                    self.types[self.insts[idx as usize].ty.0 as usize],
                    TypeDef::Float
                ) =>
            {
                self.collect_finite_square_terms(*left, terms, depth - 1)
                    && self.collect_finite_square_terms(*right, terms, depth - 1)
            }
            Op::Call(f, arguments)
                if self.func_name(*f) == "dx.op.tertiary.f32"
                    && arguments.first().and_then(|&argument| self.int_k(argument))
                        == Some((32, 46)) =>
            {
                let [_, left, right, c] = arguments.as_slice() else {
                    return false;
                };
                if left == right && !self.may_be_non_finite_fast_g(*left, 4, None) {
                    if !terms.contains(left) {
                        terms.push(*left);
                    }
                    self.collect_finite_square_terms(*c, terms, depth - 1)
                } else {
                    false
                }
            }
            Op::Call(f, arguments)
                if matches!(
                    self.func_name(*f),
                    "dx.op.dot2.f32" | "dx.op.dot3.f32" | "dx.op.dot4.f32"
                ) =>
            {
                let n = (arguments.len().saturating_sub(1)) / 2;
                if n >= 2 && arguments.len() == 1 + 2 * n {
                    let mut succeeded = true;
                    for index in 0..n {
                        let argument = arguments[1 + index];
                        let this_argument = arguments[1 + n + index];
                        if argument != this_argument
                            || self.may_be_non_finite_fast_g(argument, 4, None)
                        {
                            succeeded = false;
                            break;
                        }
                        if !terms.contains(&argument) {
                            terms.push(argument);
                        }
                    }
                    succeeded
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn zero_when_terms_zero(&self, v: V, dot: V, terms: &[V], depth: u32) -> bool {
        if v == dot || terms.contains(&v) {
            return true;
        }
        if depth == 0 {
            return false;
        }
        let V::Inst(idx) = v else { return false };
        match &self.insts[idx as usize].op {
            Op::Bin(Bin::Sub, left, right, _)
                if matches!(
                    self.types[self.insts[idx as usize].ty.0 as usize],
                    TypeDef::Float
                ) && self.float_k(*left) == Some(0.0) =>
            {
                self.zero_when_terms_zero(*right, dot, terms, depth - 1)
            }
            Op::Bin(Bin::Mul, left, right, _)
                if matches!(
                    self.types[self.insts[idx as usize].ty.0 as usize],
                    TypeDef::Float
                ) =>
            {
                (self.float_k(*left).is_some_and(f32::is_finite)
                    && self.zero_when_terms_zero(*right, dot, terms, depth - 1))
                    || (self.float_k(*right).is_some_and(f32::is_finite)
                        && self.zero_when_terms_zero(*left, dot, terms, depth - 1))
            }
            Op::Call(f, arguments)
                if self.func_name(*f) == "dx.op.unary.f32"
                    && arguments.first().and_then(|&argument| self.int_k(argument))
                        == Some((32, 6)) =>
            {
                arguments.get(1).is_some_and(|&argument| {
                    self.zero_when_terms_zero(argument, dot, terms, depth - 1)
                })
            }
            _ => false,
        }
    }

    /// Fuses tagged `v_mad_legacy_f32`/`v_mac_legacy_f32` `Bin::Add` candidates whose `legacy_mul`
    /// guard was eliminated into a single-use `Bin::Mul(a, b)` by `simplify_legacy_mul_guards`.
    /// Replaces `Add(Mul(a, b), acc)` in-place with DXIL `FMad` (`dx.op.tertiary.f32(46)`).
    pub(super) fn fuse_fmad_candidates(&mut self, simplified_muls: &[bool]) -> bool {
        if self.fmad_candidates.is_empty() || simplified_muls.is_empty() || self.blocks.is_empty() {
            return false;
        }
        let instruction_count = self.insts.len();
        let reached = self.reached();
        let mut in_body = vec![false; instruction_count];
        let mut uses = vec![0u32; instruction_count];
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &item in &block.phis {
                for_each_operand(&self.insts[item as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        uses[instruction as usize] = uses[instruction as usize].saturating_add(1);
                    }
                });
            }
            for &item in &block.body {
                in_body[item as usize] = true;
                for_each_operand(&self.insts[item as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        uses[instruction as usize] = uses[instruction as usize].saturating_add(1);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), _, _)) = block.term {
                uses[u as usize] = uses[u as usize].saturating_add(1);
            }
        }
        let mut chosen_plan: Vec<(u32, V, V, V)> = Vec::new();
        let mut planned_add = vec![false; instruction_count];
        for &add_i in &self.fmad_candidates {
            let idx = add_i as usize;
            if idx >= instruction_count || planned_add[idx] || !in_body[idx] {
                continue;
            }
            if !matches!(self.types[self.insts[idx].ty.0 as usize], TypeDef::Float) {
                continue;
            }
            let Op::Bin(Bin::Add, lhs, rhs, _) = self.insts[idx].op else {
                continue;
            };
            let choice = |cand: V, accumulated: V| -> Option<(V, V, V)> {
                let V::Inst(instruction) = cand else {
                    return None;
                };
                if instruction == add_i
                    || (instruction as usize) >= simplified_muls.len()
                    || !simplified_muls[instruction as usize]
                    || uses[instruction as usize] != 1
                {
                    return None;
                }
                let Op::Bin(Bin::Mul, left, right, _) = self.insts[instruction as usize].op else {
                    return None;
                };
                Some((left, right, accumulated))
            };
            if let Some((left, right, accumulated)) = choice(lhs, rhs) {
                planned_add[idx] = true;
                chosen_plan.push((add_i, left, right, accumulated));
            }
        }
        if chosen_plan.is_empty() {
            return false;
        }
        let f32t = self.float();
        let i32t = self.int(32);
        let fty = self.func_ty(f32t, vec![i32t, f32t, f32t, f32t]);
        let V::Func(fmad_fn) =
            self.function("dx.op.tertiary.f32", fty, Some(Attr::ReadNone), false)
        else {
            unreachable!()
        };
        let op46 = self.i32(46);
        for (add_i, left, right, accumulated) in chosen_plan {
            self.insts[add_i as usize].op = Op::Call(fmad_fn, vec![op46, left, right, accumulated]);
        }
        self.forget_hints(|identifier| planned_add[identifier as usize]);
        true
    }

    /// Unwraps same-guard `i32` `Select`s matching `guard`.
    fn peel_guarded_bits(&self, mut v: V, lock_guard: Option<Guard>) -> V {
        let Some(this_lock_guard) = lock_guard else {
            return v;
        };
        for _ in 0..4 {
            let V::Inst(instruction) = v else { break };
            if let Op::Select(c, left, right) = &self.insts[instruction as usize].op
                && *c == this_lock_guard.cond
            {
                v = if this_lock_guard.want { *left } else { *right };
                continue;
            }
            break;
        }
        v
    }

    /// Unwraps `Bitcast(Bitcast(f, i32), f32)` round-trips, same-guard float `Select`s, and
    /// `Bitcast(Select(g, Bitcast(f), ...))` when `guard` pins `g`. Sound only while `guard` has
    /// not crossed any `Phi` or cross-lane wave/quad op.
    fn peel_guarded_float(&self, mut v: V, lock_guard: Option<Guard>) -> V {
        let tight = true;
        for _ in 0..8 {
            let V::Inst(instruction) = v else { break };
            match &self.insts[instruction as usize].op {
                Op::Select(c, left, right)
                    if lock_guard
                        == Some(Guard {
                            cond: *c,
                            want: true,
                        }) =>
                {
                    v = *left
                }
                Op::Select(c, left, right)
                    if lock_guard
                        == Some(Guard {
                            cond: *c,
                            want: false,
                        }) =>
                {
                    v = *right
                }
                Op::Cast(Cast::Bitcast, x) => {
                    let bx = self.peel_guarded_bits(*x, lock_guard);
                    if (tight || bx != *x)
                        && let V::Inst(bi) = bx
                        && let Op::Cast(Cast::Bitcast, nested) = &self.insts[bi as usize].op
                        && self.type_of(*nested) == self.type_of(v)
                    {
                        v = *nested;
                        continue;
                    }
                    break;
                }
                _ => break,
            }
        }
        v
    }

    /// Whether `a` and `b` denote the same float value (unwrapping duplicate `Bitcast`s created by
    /// repeated `float_of` calls on the same `i32` register and same-guard `Select`s).
    pub(crate) fn same_float_val(&self, first: V, second: V, lock_guard: Option<V>) -> bool {
        self.same_float_val_g(
            first,
            second,
            lock_guard.map(|condition| Guard {
                cond: condition,
                want: true,
            }),
        )
    }

    fn same_float_val_g(&self, first: V, second: V, lock_guard: Option<Guard>) -> bool {
        let call_result = self.peel_guarded_float(first, lock_guard);
        let result = self.peel_guarded_float(second, lock_guard);
        if call_result == result {
            return true;
        }
        let unwrap_bc = |v: V| match v {
            V::Inst(instruction) => match self.insts[instruction as usize].op {
                Op::Cast(Cast::Bitcast, x) => Some((self.type_of(v), x)),
                _ => None,
            },
            _ => None,
        };
        unwrap_bc(call_result).is_some() && unwrap_bc(call_result) == unwrap_bc(result)
    }

    /// Walks boolean combinations in `g` (`Xor(_, true)`, `And`, `Or`, `Select` with const `i1`
    /// arms) to test whether `g.cond == g.want` implies a leaf `Op::Cmp` satisfying `check`.
    fn guard_implies_cmp(
        &self,
        lock_guard: Guard,
        depth: u32,
        check: &impl Fn(u8, V, V, bool) -> bool,
    ) -> bool {
        let Some(following) = depth.checked_sub(1) else {
            return false;
        };
        let V::Inst(instruction) = lock_guard.cond else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Cmp(p, lhs, rhs) => check(*p, *lhs, *rhs, lock_guard.want),
            Op::Bin(Bin::Xor, left, right, _) => {
                let (x, k) = match (self.int_k(*left), self.int_k(*right)) {
                    (None, Some((1, k))) => (*left, k),
                    (Some((1, k)), None) => (*right, k),
                    _ => return false,
                };
                self.guard_implies_cmp(
                    Guard {
                        cond: x,
                        want: lock_guard.want != (k != 0),
                    },
                    following,
                    check,
                )
            }
            Op::Bin(Bin::And, left, right, _) => {
                if lock_guard.want {
                    self.guard_implies_cmp(
                        Guard {
                            cond: *left,
                            want: true,
                        },
                        following,
                        check,
                    ) || self.guard_implies_cmp(
                        Guard {
                            cond: *right,
                            want: true,
                        },
                        following,
                        check,
                    )
                } else {
                    self.guard_implies_cmp(
                        Guard {
                            cond: *left,
                            want: false,
                        },
                        following,
                        check,
                    ) && self.guard_implies_cmp(
                        Guard {
                            cond: *right,
                            want: false,
                        },
                        following,
                        check,
                    )
                }
            }
            Op::Bin(Bin::Or, left, right, _) => {
                if lock_guard.want {
                    self.guard_implies_cmp(
                        Guard {
                            cond: *left,
                            want: true,
                        },
                        following,
                        check,
                    ) && self.guard_implies_cmp(
                        Guard {
                            cond: *right,
                            want: true,
                        },
                        following,
                        check,
                    )
                } else {
                    self.guard_implies_cmp(
                        Guard {
                            cond: *left,
                            want: false,
                        },
                        following,
                        check,
                    ) || self.guard_implies_cmp(
                        Guard {
                            cond: *right,
                            want: false,
                        },
                        following,
                        check,
                    )
                }
            }
            Op::Select(c, t, f) => {
                if lock_guard.want {
                    if self.int_k(*t) == Some((1, 0)) {
                        // `select(c, false, f) == true` iff `!c && f`.
                        return self.guard_implies_cmp(
                            Guard {
                                cond: *c,
                                want: false,
                            },
                            following,
                            check,
                        ) || self.guard_implies_cmp(
                            Guard {
                                cond: *f,
                                want: true,
                            },
                            following,
                            check,
                        );
                    }
                    if self.int_k(*f) == Some((1, 0)) {
                        // `select(c, t, false) == true` iff `c && t`.
                        return self.guard_implies_cmp(
                            Guard {
                                cond: *c,
                                want: true,
                            },
                            following,
                            check,
                        ) || self.guard_implies_cmp(
                            Guard {
                                cond: *t,
                                want: true,
                            },
                            following,
                            check,
                        );
                    }
                } else {
                    if self.int_k(*t) == Some((1, 1)) {
                        // `select(c, true, f) == false` iff `!c && !f`.
                        return self.guard_implies_cmp(
                            Guard {
                                cond: *c,
                                want: false,
                            },
                            following,
                            check,
                        ) || self.guard_implies_cmp(
                            Guard {
                                cond: *f,
                                want: false,
                            },
                            following,
                            check,
                        );
                    }
                    if self.int_k(*f) == Some((1, 1)) {
                        // `select(c, t, true) == false` iff `c && !t`.
                        return self.guard_implies_cmp(
                            Guard {
                                cond: *c,
                                want: true,
                            },
                            following,
                            check,
                        ) || self.guard_implies_cmp(
                            Guard {
                                cond: *t,
                                want: false,
                            },
                            following,
                            check,
                        );
                    }
                }
                false
            }
            _ => false,
        }
    }

    /// Whether `guard` implies `req` (`x >= 0`, `x > 0`, or `x != 0`) assuming `x` is finite.
    fn guard_implies_rel(&self, lock_guard: Option<Guard>, x: V, request: GuardReq) -> bool {
        let Some(this_lock_guard) = lock_guard else {
            return false;
        };
        let px = self.peel_guarded_float(x, lock_guard);
        let check_target = |target: V| -> bool {
            self.guard_implies_cmp(this_lock_guard, 8, &|p, lhs, rhs, expected| {
                let (mut lt, mut eq, mut gt) = match p {
                    pred::OEQ | pred::UEQ => (false, true, false),
                    pred::ONE | pred::UNE => (true, false, true),
                    pred::OGT | pred::UGT => (false, false, true),
                    pred::OGE | pred::UGE => (false, true, true),
                    pred::OLT | pred::ULT => (true, false, false),
                    pred::OLE | pred::ULE => (true, true, false),
                    _ => return false,
                };
                let unwrap_abs = |u: V| -> (V, bool) {
                    let pu = self.peel_guarded_float(u, lock_guard);
                    if let V::Inst(instruction) = pu
                        && let Op::Call(_, first) = &self.insts[instruction as usize].op
                        && first.len() == 2
                        && self.int_k(first[0]).is_some_and(|(_, c)| c == 6)
                    {
                        (first[1], true)
                    } else {
                        (u, false)
                    }
                };
                let (value, is_abs, k) =
                    if let Some(k) = self.float_k(rhs).filter(|item| item.is_finite()) {
                        let (v, is_abs) = unwrap_abs(lhs);
                        (v, is_abs, k)
                    } else if let Some(k) = self.float_k(lhs).filter(|item| item.is_finite()) {
                        mem::swap(&mut lt, &mut gt);
                        let (v, is_abs) = unwrap_abs(rhs);
                        (v, is_abs, k)
                    } else {
                        return false;
                    };
                if !self.same_float_val_g(value, target, lock_guard) {
                    return false;
                }
                if !expected {
                    lt = !lt;
                    eq = !eq;
                    gt = !gt;
                }
                match request {
                    GuardReq::NonNeg => !is_abs && k >= 0.0 && !lt,
                    GuardReq::Pos => !is_abs && !lt && (k > 0.0 || (k == 0.0 && !eq)),
                    GuardReq::NonZero => {
                        if is_abs {
                            (k == 0.0 && !eq) || (k > 0.0 && !lt)
                        } else {
                            (k == 0.0 && !eq) || (k > 0.0 && !lt) || (k < 0.0 && !gt)
                        }
                    }
                }
            })
        };
        if check_target(px) {
            return true;
        }
        // Handle simple non-underflowing multiples (`y + y`, `k * y` with `|k| >= 1`, `-y`).
        let V::Inst(instruction) = px else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Bin(Bin::Add, left, right, _)
                if self.same_float_val_g(*left, *right, lock_guard) =>
            {
                check_target(*left)
            }
            Op::Bin(Bin::Sub, z, y, _)
                if request == GuardReq::NonZero && self.float_k(*z) == Some(0.0) =>
            {
                check_target(*y)
            }
            Op::Bin(Bin::Mul, left, right, _) => {
                let check_scale = |amount: f32, y: V| {
                    if !amount.is_finite() {
                        return false;
                    }
                    match request {
                        GuardReq::NonNeg | GuardReq::Pos => amount >= 1.0 && check_target(y),
                        GuardReq::NonZero => amount.abs() >= 1.0 && check_target(y),
                    }
                };
                self.float_k(*left)
                    .is_some_and(|this_value| check_scale(this_value, *right))
                    || self
                        .float_k(*right)
                        .is_some_and(|this_value| check_scale(this_value, *left))
            }
            _ => false,
        }
    }

    /// Recognizes `copysign(k, x)` lowered as `select(x >= 0, +k, -k)` (float `Select` or
    /// `Bitcast(i32 Select)`) with `k_pos >= min_abs` and `k_neg <= -min_abs`, returning `Some(x)`.
    fn extract_sign_select(&self, v: V, minimum_abs: f32, lock_guard: Option<Guard>) -> Option<V> {
        let pv = self.peel_guarded_float(v, lock_guard);
        let V::Inst(instruction) = pv else {
            return None;
        };
        let (condition, kt, kf) = match &self.insts[instruction as usize].op {
            Op::Select(c, t, f) => (*c, self.float_k(*t)?, self.float_k(*f)?),
            Op::Cast(Cast::Bitcast, bi) => {
                let V::Inst(bi_i) = self.peel_guarded_bits(*bi, lock_guard) else {
                    return None;
                };
                let Op::Select(c, ti, fi) = &self.insts[bi_i as usize].op else {
                    return None;
                };
                let (wt, tbits) = self.int_k(*ti)?;
                let (wf, fbits) = self.int_k(*fi)?;
                if wt != 32 || wf != 32 {
                    return None;
                }
                (
                    *c,
                    f32::from_bits(tbits as u32),
                    f32::from_bits(fbits as u32),
                )
            }
            _ => return None,
        };
        if !kt.is_finite() || !kf.is_finite() {
            return None;
        }
        let V::Inst(ci) = condition else { return None };
        let Op::Cmp(p, lhs, rhs) = &self.insts[ci as usize].op else {
            return None;
        };
        let (x, true_nonneg) = if self.float_k(*rhs) == Some(0.0) {
            match *p {
                pred::OGE | pred::OGT | pred::UGE | pred::UGT => (*lhs, true),
                pred::OLE | pred::OLT | pred::ULE | pred::ULT => (*lhs, false),
                _ => return None,
            }
        } else if self.float_k(*lhs) == Some(0.0) {
            match *p {
                pred::OLE | pred::OLT | pred::ULE | pred::ULT => (*rhs, true),
                pred::OGE | pred::OGT | pred::UGE | pred::UGT => (*rhs, false),
                _ => return None,
            }
        } else {
            return None;
        };
        let succeeded = if true_nonneg {
            kt >= minimum_abs && kf <= -minimum_abs
        } else {
            kt <= -minimum_abs && kf >= minimum_abs
        };
        succeeded.then_some(x)
    }

    /// Whether `|v| >= min_abs` (assuming finite), catching strictly-positive, strictly-negative,
    /// and sign-aligned sums `copysign(k, x) + x` (e.g. orthonormal basis `sign(n.z) + n.z`).
    fn is_abs_lower_bounded_ge(&self, v: V, minimum_abs: f32, lock_guard: Option<Guard>) -> bool {
        if self.is_lower_bounded_ge_g(v, minimum_abs, 6, lock_guard)
            || self.is_upper_bounded_le_g(v, -minimum_abs, 6, lock_guard)
        {
            return true;
        }
        let pv = self.peel_guarded_float(v, lock_guard);
        let V::Inst(instruction) = pv else {
            return false;
        };
        if let Op::Bin(Bin::Add, left, right, _) = &self.insts[instruction as usize].op {
            if let Some(x) = self.extract_sign_select(*left, minimum_abs, lock_guard)
                && self.same_float_val_g(*right, x, lock_guard)
            {
                return true;
            }
            if let Some(x) = self.extract_sign_select(*right, minimum_abs, lock_guard)
                && self.same_float_val_g(*left, x, lock_guard)
            {
                return true;
            }
        }
        false
    }

    /// Whether float value `v` is provably non-zero (`v != ±0.0`, assuming finite).
    pub(crate) fn is_nonzero_float(&self, v: V, depth: u32, lock_guard: Option<V>) -> bool {
        self.is_nonzero_float_g(
            v,
            depth,
            lock_guard.map(|condition| Guard {
                cond: condition,
                want: true,
            }),
        )
    }

    fn is_nonzero_float_g(&self, v: V, depth: u32, lock_guard: Option<Guard>) -> bool {
        let call_result = self.peel_guarded_float(v, lock_guard);
        if let Some(k) = self.float_k(call_result) {
            return k.is_finite() && k.abs() >= 1e-18;
        }
        if self.is_abs_lower_bounded_ge(call_result, 1e-18, lock_guard)
            || self.guard_implies_rel(lock_guard, call_result, GuardReq::NonZero)
        {
            return true;
        }
        let Some(following) = depth.checked_sub(1) else {
            return false;
        };
        let V::Inst(instruction) = call_result else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Select(c, left, right) => {
                if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: true,
                    })
                {
                    self.is_nonzero_float_g(*left, following, lock_guard)
                } else if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: false,
                    })
                {
                    self.is_nonzero_float_g(*right, following, lock_guard)
                } else {
                    let guard = Some(Guard {
                        cond: *c,
                        want: true,
                    });
                    let gb = Some(Guard {
                        cond: *c,
                        want: false,
                    });
                    (self.is_nonzero_float_g(*left, following, lock_guard)
                        || self.is_nonzero_float_g(*left, following, guard))
                        && (self.is_nonzero_float_g(*right, following, lock_guard)
                            || self.is_nonzero_float_g(*right, following, gb))
                }
            }
            Op::Cast(Cast::Bitcast, x) => {
                self.is_nonzero_float_bits(*x, self.type_of(call_result), following, lock_guard)
            }
            Op::Bin(Bin::Sub, z, y, _) if self.float_k(*z) == Some(0.0) => {
                self.is_nonzero_float_g(*y, following, lock_guard)
            }
            Op::Call(_, arguments)
                if arguments.len() == 2
                    && self.int_k(arguments[0]).is_some_and(|(_, c)| c == 6) =>
            {
                self.is_nonzero_float_g(arguments[1], following, lock_guard)
            }
            _ => false,
        }
    }

    fn is_nonzero_float_bits(
        &self,
        bit_pattern: V,
        float_ty: Ty,
        depth: u32,
        lock_guard: Option<Guard>,
    ) -> bool {
        if let Some((w, k)) = self.int_k(bit_pattern) {
            if w != 32 {
                return false;
            }
            let from_bits_result = f32::from_bits(k as u32);
            return from_bits_result.is_finite() && from_bits_result.abs() >= 1e-18;
        }
        let Some(following) = depth.checked_sub(1) else {
            return false;
        };
        let V::Inst(instruction) = bit_pattern else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Cast(Cast::Bitcast, y) if self.type_of(*y) == float_ty => {
                self.is_nonzero_float_g(*y, following, lock_guard)
            }
            Op::Select(c, left, right) => {
                if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: true,
                    })
                {
                    self.is_nonzero_float_bits(*left, float_ty, following, lock_guard)
                } else if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: false,
                    })
                {
                    self.is_nonzero_float_bits(*right, float_ty, following, lock_guard)
                } else {
                    let guard = Some(Guard {
                        cond: *c,
                        want: true,
                    });
                    let gb = Some(Guard {
                        cond: *c,
                        want: false,
                    });
                    (self.is_nonzero_float_bits(*left, float_ty, following, lock_guard)
                        || self.is_nonzero_float_bits(*left, float_ty, following, guard))
                        && (self.is_nonzero_float_bits(*right, float_ty, following, lock_guard)
                            || self.is_nonzero_float_bits(*right, float_ty, following, gb))
                }
            }
            Op::Bin(Bin::Xor | Bin::Or, left, right, _) => {
                let sign_only = |u: V| {
                    self.int_k(u)
                        .is_some_and(|(_, k)| k == 0 || k == 0x8000_0000)
                };
                if sign_only(*left) {
                    self.is_nonzero_float_bits(*right, float_ty, following, lock_guard)
                } else if sign_only(*right) {
                    self.is_nonzero_float_bits(*left, float_ty, following, lock_guard)
                } else {
                    false
                }
            }
            Op::Bin(Bin::And, left, right, _) => {
                let abs_mask = |u: V| self.int_k(u).is_some_and(|(_, k)| k == 0x7fff_ffff);
                if abs_mask(*left) {
                    self.is_nonzero_float_bits(*right, float_ty, following, lock_guard)
                } else if abs_mask(*right) {
                    self.is_nonzero_float_bits(*left, float_ty, following, lock_guard)
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// Whether `neg` is the arithmetic negation `-mag` (`Sub(±0.0, mag)`).
    fn is_negation_of(&self, neg: V, mag: V, guard: Option<Guard>) -> bool {
        let pn = self.peel_guarded_float(neg, guard);
        let V::Inst(ni) = pn else { return false };
        matches!(
            &self.insts[ni as usize].op,
            Op::Bin(Bin::Sub, z, y, _) if self.float_k(*z) == Some(0.0) && self.same_float_val_g(*y, mag, guard)
        )
    }

    /// Exact downward-rounded square root `r` of `diff = kc - min_val >= 0` in `f32` so that
    /// `|x| <= r` guarantees `kc - x * x >= min_val` without ULP rounding inversions.
    fn safe_neg_sq_radius(kc: f32, minimum_value: f32) -> Option<f32> {
        let difference = (kc as f64) - (minimum_value as f64);
        if !difference.is_finite() || difference < 0.0 {
            return None;
        }
        let mut r = difference.sqrt() as f32;
        if !r.is_finite() {
            return None;
        }
        while r > 0.0 && (r as f64) * (r as f64) > difference {
            r = f32::from_bits(r.to_bits() - 1);
        }
        Some(r)
    }

    /// Unwraps `FAbs(u)` (DXIL unary 6) or `Bitcast(And(Bitcast(u), 0x7fff_ffff))`.
    fn unwrap_fabs(&self, v: V, lock_guard: Option<Guard>) -> Option<V> {
        let pv = self.peel_guarded_float(v, lock_guard);
        let V::Inst(instruction) = pv else {
            return None;
        };
        match &self.insts[instruction as usize].op {
            Op::Call(_, arguments)
                if arguments.len() == 2
                    && self.int_k(arguments[0]).is_some_and(|(_, c)| c == 6) =>
            {
                Some(arguments[1])
            }
            Op::Cast(Cast::Bitcast, x) => {
                let V::Inst(xi) = self.peel_guarded_bits(*x, lock_guard) else {
                    return None;
                };
                let Op::Bin(Bin::And, left, right, _) = &self.insts[xi as usize].op else {
                    return None;
                };
                let another = if self.int_k(*left).is_some_and(|(_, k)| k == 0x7fff_ffff) {
                    *right
                } else if self.int_k(*right).is_some_and(|(_, k)| k == 0x7fff_ffff) {
                    *left
                } else {
                    return None;
                };
                let V::Inst(oi) = self.peel_guarded_bits(another, lock_guard) else {
                    return None;
                };
                if let Op::Cast(Cast::Bitcast, nested) = &self.insts[oi as usize].op
                    && self.type_of(*nested) == self.type_of(pv)
                {
                    Some(*nested)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Collects squared terms `u` from a sum-of-squares expression `dot = sum(u_k^2) + nonneg`.
    fn collect_squared_terms(
        &self,
        v: V,
        depth: u32,
        lock_guard: Option<Guard>,
        output: &mut Vec<V>,
    ) {
        if output.len() >= 8 {
            return;
        }
        let pv = self.peel_guarded_float(v, lock_guard);
        let Some(following) = depth.checked_sub(1) else {
            return;
        };
        let V::Inst(instruction) = pv else { return };
        match &self.insts[instruction as usize].op {
            Op::Bin(Bin::Mul, left, right, _)
                if self.same_float_val_g(*left, *right, lock_guard) =>
            {
                output.push(*left)
            }
            Op::Bin(Bin::Add, left, right, _) => {
                if self.is_nonneg_float_g(*left, following, lock_guard)
                    && self.is_nonneg_float_g(*right, following, lock_guard)
                {
                    self.collect_squared_terms(*left, following, lock_guard, output);
                    self.collect_squared_terms(*right, following, lock_guard, output);
                }
            }
            Op::Call(_, arguments) => {
                let Some((_, code)) = arguments.first().and_then(|&argument| self.int_k(argument))
                else {
                    return;
                };
                if code == 46
                    && arguments.len() == 4
                    && self.same_float_val_g(arguments[1], arguments[2], lock_guard)
                    && self.is_nonneg_float_g(arguments[3], following, lock_guard)
                {
                    output.push(arguments[1]);
                    self.collect_squared_terms(arguments[3], following, lock_guard, output);
                }
            }
            _ => {}
        }
    }

    /// Unwraps a float `Select(c, t, f)` or `Bitcast(Select(c, Bitcast(t), Bitcast(f)))` (as emitted
    /// by `v_cndmask_b32` before `opt::FOLD`), peeling same-guard `i32` `Select`s.
    fn unwrap_float_select(&self, v: V, lock_guard: Option<Guard>) -> Option<(V, V, V)> {
        let pv = self.peel_guarded_float(v, lock_guard);
        let V::Inst(instruction) = pv else {
            return None;
        };
        match &self.insts[instruction as usize].op {
            Op::Select(c, t, f) => Some((*c, *t, *f)),
            Op::Cast(Cast::Bitcast, bi) => {
                let V::Inst(bi_i) = self.peel_guarded_bits(*bi, lock_guard) else {
                    return None;
                };
                let Op::Select(c, ti, fi) = &self.insts[bi_i as usize].op else {
                    return None;
                };
                let to_float = |u: V| -> Option<V> {
                    let pu = self.peel_guarded_bits(u, lock_guard);
                    if let V::Inst(ui) = pu
                        && let Op::Cast(Cast::Bitcast, nested) = &self.insts[ui as usize].op
                        && self.type_of(*nested) == self.type_of(pv)
                    {
                        Some(*nested)
                    } else {
                        None
                    }
                };
                Some((*c, to_float(*ti)?, to_float(*fi)?))
            }
            _ => None,
        }
    }

    /// Recognizes octahedron-encoded normal decode squared length `dot = x'^2 + y'^2 + z^2`:
    /// - `z = 1.0 - |a| - |b|`
    /// - `t = saturate(-z)` (or `max(0, -z)`)
    /// - `x' = a + (a >= 0 ? -t : t)`, `y' = b + (b >= 0 ? -t : t)`
    ///
    /// For EVERY finite pair `(a, b) in R^2` (with no range precondition on `a, b`):
    /// - `z >= 0` => `|x'| + |y'| + |z| = 1` => `dot >= 1/3` by Cauchy-Schwarz;
    /// - `-1 <= z < 0` => `|x'| >= |a| - t`, `|y'| >= |b| - t`, `|z| = t` => `|x'| + |y'| + |z| >= 1`
    ///   => `dot >= 1/3`;
    /// - `z < -1` => `z^2 > 1 > 1/3`.
    fn is_octahedron_dot(&self, dot: V, lock_guard: Option<Guard>) -> bool {
        let mut terms = Vec::with_capacity(6);
        self.collect_squared_terms(dot, 8, lock_guard, &mut terms);
        if terms.len() < 3 {
            return false;
        }
        let unwrap_oct_z = |zv: V| -> Option<(V, V)> {
            let pz = self.peel_guarded_float(zv, lock_guard);
            let V::Inst(instruction) = pz else {
                return None;
            };
            let Op::Bin(Bin::Sub, lhs, rhs, _) = &self.insts[instruction as usize].op else {
                return None;
            };
            // Form 1: `(1.0 - |a|) - |b|`.
            if let Some(second) = self.unwrap_fabs(*rhs, lock_guard)
                && let V::Inst(li) = self.peel_guarded_float(*lhs, lock_guard)
                && let Op::Bin(Bin::Sub, k1, fa, _) = &self.insts[li as usize].op
                && self.float_k(*k1) == Some(1.0)
                && let Some(a) = self.unwrap_fabs(*fa, lock_guard)
            {
                return Some((a, second));
            }
            // Form 2: `1.0 - (|a| + |b|)`.
            if self.float_k(*lhs) == Some(1.0)
                && let V::Inst(ri) = self.peel_guarded_float(*rhs, lock_guard)
                && let Op::Bin(Bin::Add, fa, fb, _) = &self.insts[ri as usize].op
                && let Some(a) = self.unwrap_fabs(*fa, lock_guard)
                && let Some(second) = self.unwrap_fabs(*fb, lock_guard)
            {
                return Some((a, second));
            }
            None
        };
        let is_oct_t = |tv: V, z: V| -> bool {
            let mut current = self.peel_guarded_float(tv, lock_guard);
            for _ in 0..4 {
                if self.is_negation_of(current, z, lock_guard) {
                    return true;
                }
                let V::Inst(instruction) = current else {
                    return false;
                };
                match &self.insts[instruction as usize].op {
                    // Saturate(u) or FMax(u, u) or FMax(0.0, u) or FMax(u, 0.0) or FMin(1.0, u).
                    Op::Call(_, arguments) => {
                        let Some((_, code)) =
                            arguments.first().and_then(|&argument| self.int_k(argument))
                        else {
                            return false;
                        };
                        match (code, &arguments[1..]) {
                            (7, [u]) => current = self.peel_guarded_float(*u, lock_guard),
                            (35, [u, v])
                                if self.same_float_val_g(*u, *v, lock_guard)
                                    || (self.is_negation_of(*u, z, lock_guard)
                                        && self.is_negation_of(*v, z, lock_guard)) =>
                            {
                                current = self.peel_guarded_float(*u, lock_guard);
                            }
                            (35, [u, v]) if self.float_k(*u) == Some(0.0) => {
                                current = self.peel_guarded_float(*v, lock_guard);
                            }
                            (35, [u, v]) if self.float_k(*v) == Some(0.0) => {
                                current = self.peel_guarded_float(*u, lock_guard);
                            }
                            (36, [u, v]) if self.float_k(*u) == Some(1.0) => {
                                current = self.peel_guarded_float(*v, lock_guard);
                            }
                            (36, [u, v]) if self.float_k(*v) == Some(1.0) => {
                                current = self.peel_guarded_float(*u, lock_guard);
                            }
                            _ => return false,
                        }
                    }
                    _ => return false,
                }
            }
            false
        };
        let matches_fold = |coordinate: V, initial: V, z: V| -> bool {
            let pc = self.peel_guarded_float(coordinate, lock_guard);
            let V::Inst(instruction) = pc else {
                return false;
            };
            let Op::Bin(Bin::Add, x, y, _) = &self.insts[instruction as usize].op else {
                return false;
            };
            let sel = if self.same_float_val_g(*x, initial, lock_guard) {
                *y
            } else if self.same_float_val_g(*y, initial, lock_guard) {
                *x
            } else {
                return false;
            };
            let Some((condition, t_arm, f_arm)) = self.unwrap_float_select(sel, lock_guard) else {
                return false;
            };
            let V::Inst(condition_i) = condition else {
                return false;
            };
            let Op::Cmp(p, lhs, rhs) = &self.insts[condition_i as usize].op else {
                return false;
            };
            let true_nonneg = if self.float_k(*lhs) == Some(0.0)
                && self.same_float_val_g(*rhs, initial, lock_guard)
            {
                match *p {
                    pred::OLE | pred::OLT | pred::ULE | pred::ULT => true,
                    pred::OGE | pred::OGT | pred::UGE | pred::UGT => false,
                    _ => return false,
                }
            } else if self.float_k(*rhs) == Some(0.0)
                && self.same_float_val_g(*lhs, initial, lock_guard)
            {
                match *p {
                    pred::OGE | pred::OGT | pred::UGE | pred::UGT => true,
                    pred::OLE | pred::OLT | pred::ULE | pred::ULT => false,
                    _ => return false,
                }
            } else {
                return false;
            };
            let (neg_t, position_t) = if true_nonneg {
                (t_arm, f_arm)
            } else {
                (f_arm, t_arm)
            };
            self.is_negation_of(neg_t, position_t, lock_guard) && is_oct_t(position_t, z)
        };
        for (index, &term) in terms.iter().enumerate() {
            let Some((left, right)) = unwrap_oct_z(term) else {
                continue;
            };
            let mut has_a = false;
            let mut has_b = false;
            for (ti, &this_term) in terms.iter().enumerate() {
                if ti == index {
                    continue;
                }
                if !has_a && matches_fold(this_term, left, term) {
                    has_a = true;
                } else if !has_b && matches_fold(this_term, right, term) {
                    has_b = true;
                }
            }
            if has_a && has_b {
                return true;
            }
        }
        false
    }

    /// Whether float value `v` is provably non-negative (`>= 0.0`, assuming finite).
    fn is_nonneg_float_g(&self, v: V, depth: u32, lock_guard: Option<Guard>) -> bool {
        let call_result = self.peel_guarded_float(v, lock_guard);
        if let Some(k) = self.float_k(call_result) {
            return k.is_finite() && k >= 0.0;
        }
        let tight = true;
        if tight && self.guard_implies_rel(lock_guard, call_result, GuardReq::NonNeg) {
            return true;
        }
        let Some(following) = depth.checked_sub(1) else {
            return false;
        };
        let V::Inst(instruction) = call_result else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Cast(Cast::UiToFp, _) => true,
            // Bitcast of `x & 0x7fff_ffff` (hardware sign-bit clear = `fabs`).
            Op::Cast(Cast::Bitcast, x) if tight => {
                let V::Inst(xi) = *x else { return false };
                match &self.insts[xi as usize].op {
                    Op::Bin(Bin::And, left, right, _) => {
                        self.int_k(*left)
                            .is_some_and(|(_, k)| (k & 0x8000_0000) == 0)
                            || self
                                .int_k(*right)
                                .is_some_and(|(_, k)| (k & 0x8000_0000) == 0)
                    }
                    _ => false,
                }
            }
            Op::Bin(Bin::Mul, left, right, _) => {
                self.same_float_val_g(*left, *right, lock_guard)
                    || (tight
                        && ((self.is_nonneg_float_g(*left, following, lock_guard)
                            && self.is_nonneg_float_g(*right, following, lock_guard))
                            || (self.is_upper_bounded_le_g(*left, 0.0, following, lock_guard)
                                && self.is_upper_bounded_le_g(*right, 0.0, following, lock_guard))))
            }
            Op::Bin(Bin::Add, left, right, _) => {
                self.is_nonneg_float_g(*left, following, lock_guard)
                    && self.is_nonneg_float_g(*right, following, lock_guard)
            }
            Op::Bin(Bin::Sub, left, right, _) if tight => {
                if let Some(k) = self.float_k(*left).filter(|item| item.is_finite()) {
                    if self.is_upper_bounded_le_g(*right, k, following, lock_guard) {
                        return true;
                    }
                    if k >= 0.0
                        && let V::Inst(bi) = self.peel_guarded_float(*right, lock_guard)
                        && let Op::Bin(Bin::Mul, x, y, _) = &self.insts[bi as usize].op
                        && self.same_float_val_g(*x, *y, lock_guard)
                        && let Some(r) = Self::safe_neg_sq_radius(k, 0.0)
                    {
                        return self.is_lower_bounded_ge_g(*x, -r, following, lock_guard)
                            && self.is_upper_bounded_le_g(*x, r, following, lock_guard);
                    }
                    false
                } else {
                    self.is_nonneg_float_g(*left, following, lock_guard)
                        && self.is_upper_bounded_le_g(*right, 0.0, following, lock_guard)
                }
            }
            Op::Bin(Bin::SDiv, left, right, _) if tight => {
                self.is_nonneg_float_g(*left, following, lock_guard)
                    && self.is_lower_bounded_ge_g(*right, 1e-30, following, lock_guard)
            }
            Op::Select(c, left, right) => {
                if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: true,
                    })
                {
                    self.is_nonneg_float_g(*left, following, lock_guard)
                } else if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: false,
                    })
                {
                    self.is_nonneg_float_g(*right, following, lock_guard)
                } else {
                    self.is_nonneg_float_g(*left, following, lock_guard)
                        && self.is_nonneg_float_g(*right, following, lock_guard)
                }
            }
            Op::Call(_, arguments) => {
                let Some((_, code)) = arguments.first().and_then(|&argument| self.int_k(argument))
                else {
                    return false;
                };
                match (code, &arguments[1..]) {
                    // FAbs (6), Saturate (7), Exp (21), Frc (22), Sqrt (24), Rsqrt (25).
                    (6 | 7 | 21 | 22 | 24 | 25, [_]) => true,
                    // FMax(a, b) where either operand is >= 0.
                    (35, [left, right]) => {
                        self.is_nonneg_float_g(*left, following, lock_guard)
                            || self.is_nonneg_float_g(*right, following, lock_guard)
                    }
                    // FMin(a, b) where both operands are >= 0.
                    (36, [left, right]) if tight => {
                        self.is_nonneg_float_g(*left, following, lock_guard)
                            && self.is_nonneg_float_g(*right, following, lock_guard)
                    }
                    // FMad(a, b, c) where a*b >= 0 and c >= 0, or `kc - x*x >= 0` for `|x| <= sqrt(kc)`.
                    (46, [left, right, c]) => {
                        let prod_nonneg = self.same_float_val_g(*left, *right, lock_guard)
                            || (tight
                                && ((self.is_nonneg_float_g(*left, following, lock_guard)
                                    && self.is_nonneg_float_g(*right, following, lock_guard))
                                    || (self.is_upper_bounded_le_g(
                                        *left, 0.0, following, lock_guard,
                                    ) && self.is_upper_bounded_le_g(
                                        *right, 0.0, following, lock_guard,
                                    ))));
                        if prod_nonneg && self.is_nonneg_float_g(*c, following, lock_guard) {
                            return true;
                        }
                        if tight
                            && let Some(kc) = self
                                .float_k(*c)
                                .filter(|item| item.is_finite() && *item >= 0.0)
                            && let Some(r) = Self::safe_neg_sq_radius(kc, 0.0)
                        {
                            let mag = if self.is_negation_of(*left, *right, lock_guard) {
                                Some(*right)
                            } else if self.is_negation_of(*right, *left, lock_guard) {
                                Some(*left)
                            } else {
                                None
                            };
                            if let Some(this_mag) = mag {
                                return self
                                    .is_lower_bounded_ge_g(this_mag, -r, following, lock_guard)
                                    && self
                                        .is_upper_bounded_le_g(this_mag, r, following, lock_guard);
                            }
                        }
                        false
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Whether float value `v` is provably `<= max_val` (assuming all operands are finite).
    fn is_upper_bounded_le_g(
        &self,
        v: V,
        maximum_value: f32,
        depth: u32,
        lock_guard: Option<Guard>,
    ) -> bool {
        let call_result = self.peel_guarded_float(v, lock_guard);
        if let Some(k) = self.float_k(call_result) {
            return k.is_finite() && k <= maximum_value;
        }
        let Some(following) = depth.checked_sub(1) else {
            return false;
        };
        let V::Inst(instruction) = call_result else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Bin(Bin::Sub, left, right, _) => {
                if let Some(kb) = self.float_k(*right).filter(|item| item.is_finite()) {
                    let lim = maximum_value + kb;
                    if lim.is_finite()
                        && self.is_upper_bounded_le_g(*left, lim, following, lock_guard)
                    {
                        return true;
                    }
                }
                if let Some(ka) = self.float_k(*left).filter(|item| item.is_finite()) {
                    let difference = (ka as f64) - (maximum_value as f64);
                    if difference.is_finite() {
                        let mut lim = difference as f32;
                        if lim.is_finite() {
                            if (ka as f64) - (lim as f64) > (maximum_value as f64) {
                                lim = lim.next_up();
                            }
                            if lim.is_finite()
                                && self.is_lower_bounded_ge_g(*right, lim, following, lock_guard)
                            {
                                return true;
                            }
                        }
                    }
                }
                self.is_upper_bounded_le_g(*left, maximum_value, following, lock_guard)
                    && self.is_nonneg_float_g(*right, following, lock_guard)
            }
            Op::Bin(Bin::Add, left, right, _) => {
                if let Some(kb) = self.float_k(*right).filter(|item| item.is_finite()) {
                    let lim = maximum_value - kb;
                    if lim.is_finite()
                        && self.is_upper_bounded_le_g(*left, lim, following, lock_guard)
                    {
                        return true;
                    }
                }
                if let Some(ka) = self.float_k(*left).filter(|item| item.is_finite()) {
                    let lim = maximum_value - ka;
                    if lim.is_finite()
                        && self.is_upper_bounded_le_g(*right, lim, following, lock_guard)
                    {
                        return true;
                    }
                }
                (self.is_upper_bounded_le_g(*left, maximum_value, following, lock_guard)
                    && self.is_upper_bounded_le_g(*right, 0.0, following, lock_guard))
                    || (self.is_upper_bounded_le_g(*right, maximum_value, following, lock_guard)
                        && self.is_upper_bounded_le_g(*left, 0.0, following, lock_guard))
            }
            Op::Bin(Bin::Mul, left, right, _) => {
                if let Some(ka) = self
                    .float_k(*left)
                    .filter(|item| item.is_finite() && *item != 0.0)
                {
                    let lim = maximum_value / ka;
                    if lim.is_finite() {
                        return if ka > 0.0 {
                            self.is_upper_bounded_le_g(*right, lim, following, lock_guard)
                        } else {
                            self.is_lower_bounded_ge_g(*right, lim, following, lock_guard)
                        };
                    }
                }
                if let Some(kb) = self
                    .float_k(*right)
                    .filter(|item| item.is_finite() && *item != 0.0)
                {
                    let lim = maximum_value / kb;
                    if lim.is_finite() {
                        return if kb > 0.0 {
                            self.is_upper_bounded_le_g(*left, lim, following, lock_guard)
                        } else {
                            self.is_lower_bounded_ge_g(*left, lim, following, lock_guard)
                        };
                    }
                }
                if maximum_value >= 0.0 {
                    (self.is_upper_bounded_le_g(*left, 0.0, following, lock_guard)
                        && self.is_nonneg_float_g(*right, following, lock_guard))
                        || (self.is_upper_bounded_le_g(*right, 0.0, following, lock_guard)
                            && self.is_nonneg_float_g(*left, following, lock_guard))
                } else {
                    false
                }
            }
            Op::Select(c, left, right) => {
                if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: true,
                    })
                {
                    self.is_upper_bounded_le_g(*left, maximum_value, following, lock_guard)
                } else if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: false,
                    })
                {
                    self.is_upper_bounded_le_g(*right, maximum_value, following, lock_guard)
                } else {
                    self.is_upper_bounded_le_g(*left, maximum_value, following, lock_guard)
                        && self.is_upper_bounded_le_g(*right, maximum_value, following, lock_guard)
                }
            }
            Op::Call(_, arguments) => {
                let Some((_, code)) = arguments.first().and_then(|&argument| self.int_k(argument))
                else {
                    return false;
                };
                match (code, &arguments[1..]) {
                    // Saturate (7) <= 1.0; Frc (22) < 1.0; Cos (12) / Sin (13) <= 1.0.
                    (7 | 12 | 13 | 22, [_]) => maximum_value >= 1.0,
                    // FMin(a, b) <= max_val if either operand is <= max_val.
                    (36, [left, right]) => {
                        self.is_upper_bounded_le_g(*left, maximum_value, following, lock_guard)
                            || self.is_upper_bounded_le_g(
                                *right,
                                maximum_value,
                                following,
                                lock_guard,
                            )
                    }
                    // FMax(a, b) <= max_val if both operands are <= max_val.
                    (35, [left, right]) => {
                        self.is_upper_bounded_le_g(*left, maximum_value, following, lock_guard)
                            && self.is_upper_bounded_le_g(
                                *right,
                                maximum_value,
                                following,
                                lock_guard,
                            )
                    }
                    // FMad(a, b, c) <= max_val when a*b <= 0 and c <= max_val (or c is const).
                    (46, [left, right, c]) => {
                        let prod_nonpos = (self
                            .is_upper_bounded_le_g(*left, 0.0, following, lock_guard)
                            && self.is_nonneg_float_g(*right, following, lock_guard))
                            || (self.is_upper_bounded_le_g(*right, 0.0, following, lock_guard)
                                && self.is_nonneg_float_g(*left, following, lock_guard));
                        if prod_nonpos
                            && self.is_upper_bounded_le_g(*c, maximum_value, following, lock_guard)
                        {
                            return true;
                        }
                        if let Some(kc) = self.float_k(*c).filter(|item| item.is_finite()) {
                            let rem = maximum_value - kc;
                            if rem.is_finite() {
                                if let Some(ka) = self
                                    .float_k(*left)
                                    .filter(|item| item.is_finite() && *item != 0.0)
                                {
                                    let lim = rem / ka;
                                    if lim.is_finite() {
                                        return if ka > 0.0 {
                                            self.is_upper_bounded_le_g(
                                                *right, lim, following, lock_guard,
                                            )
                                        } else {
                                            self.is_lower_bounded_ge_g(
                                                *right, lim, following, lock_guard,
                                            )
                                        };
                                    }
                                }
                                if let Some(kb) = self
                                    .float_k(*right)
                                    .filter(|item| item.is_finite() && *item != 0.0)
                                {
                                    let lim = rem / kb;
                                    if lim.is_finite() {
                                        return if kb > 0.0 {
                                            self.is_upper_bounded_le_g(
                                                *left, lim, following, lock_guard,
                                            )
                                        } else {
                                            self.is_lower_bounded_ge_g(
                                                *left, lim, following, lock_guard,
                                            )
                                        };
                                    }
                                }
                            }
                        }
                        false
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Whether float value `v` is provably `>= min_val` (assuming all operands are finite).
    /// Handles recursive multi-dimensional dot-product chains `FMad(x, x, FMad(y, y, eps))`,
    /// octahedron normal decode (`>= 1/3`), `Add(nonneg, lower_bounded)`, `FMax(a, b)`, and
    /// `Select` with both arms bounded.
    fn is_lower_bounded_ge_g(
        &self,
        v: V,
        minimum_value: f32,
        depth: u32,
        lock_guard: Option<Guard>,
    ) -> bool {
        let call_result = self.peel_guarded_float(v, lock_guard);
        if let Some(k) = self.float_k(call_result) {
            return k.is_finite() && k >= minimum_value;
        }
        let Some(following) = depth.checked_sub(1) else {
            return false;
        };
        let tight = true;
        if tight
            && minimum_value <= 0.0
            && self.is_nonneg_float_g(call_result, following, lock_guard)
        {
            return true;
        }
        if tight && minimum_value <= 0.33 && self.is_octahedron_dot(call_result, lock_guard) {
            return true;
        }
        let V::Inst(instruction) = call_result else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Bin(Bin::Add, left, right, _) => {
                if tight {
                    if let Some(kb) = self.float_k(*right).filter(|item| item.is_finite()) {
                        let lim = minimum_value - kb;
                        if lim.is_finite()
                            && self.is_lower_bounded_ge_g(*left, lim, following, lock_guard)
                        {
                            return true;
                        }
                    }
                    if let Some(ka) = self.float_k(*left).filter(|item| item.is_finite()) {
                        let lim = minimum_value - ka;
                        if lim.is_finite()
                            && self.is_lower_bounded_ge_g(*right, lim, following, lock_guard)
                        {
                            return true;
                        }
                    }
                }
                (self.is_lower_bounded_ge_g(*left, minimum_value, following, lock_guard)
                    && self.is_nonneg_float_g(*right, following, lock_guard))
                    || (self.is_lower_bounded_ge_g(*right, minimum_value, following, lock_guard)
                        && self.is_nonneg_float_g(*left, following, lock_guard))
            }
            Op::Bin(Bin::Sub, left, right, _) if tight => {
                if let Some(kb) = self.float_k(*right).filter(|item| item.is_finite()) {
                    let lim = minimum_value + kb;
                    if lim.is_finite()
                        && self.is_lower_bounded_ge_g(*left, lim, following, lock_guard)
                    {
                        return true;
                    }
                }
                if let Some(ka) = self.float_k(*left).filter(|item| item.is_finite()) {
                    let difference = (ka as f64) - (minimum_value as f64);
                    if difference.is_finite() {
                        let mut lim = difference as f32;
                        if lim.is_finite() {
                            if (ka as f64) - (lim as f64) < (minimum_value as f64) {
                                lim = lim.next_down();
                            }
                            if lim.is_finite()
                                && self.is_upper_bounded_le_g(*right, lim, following, lock_guard)
                            {
                                return true;
                            }
                        }
                    }
                    if let Some(r) = Self::safe_neg_sq_radius(ka, minimum_value)
                        && let V::Inst(bi) = self.peel_guarded_float(*right, lock_guard)
                        && let Op::Bin(Bin::Mul, x, y, _) = &self.insts[bi as usize].op
                        && self.same_float_val_g(*x, *y, lock_guard)
                        && self.is_lower_bounded_ge_g(*x, -r, following, lock_guard)
                        && self.is_upper_bounded_le_g(*x, r, following, lock_guard)
                    {
                        return true;
                    }
                }
                self.is_lower_bounded_ge_g(*left, minimum_value, following, lock_guard)
                    && self.is_upper_bounded_le_g(*right, 0.0, following, lock_guard)
            }
            Op::Bin(Bin::Mul, left, right, _) if tight => {
                if let Some(ka) = self
                    .float_k(*left)
                    .filter(|item| item.is_finite() && *item != 0.0)
                {
                    let lim = minimum_value / ka;
                    if lim.is_finite() {
                        return if ka > 0.0 {
                            self.is_lower_bounded_ge_g(*right, lim, following, lock_guard)
                        } else {
                            self.is_upper_bounded_le_g(*right, lim, following, lock_guard)
                        };
                    }
                }
                if let Some(kb) = self
                    .float_k(*right)
                    .filter(|item| item.is_finite() && *item != 0.0)
                {
                    let lim = minimum_value / kb;
                    if lim.is_finite() {
                        return if kb > 0.0 {
                            self.is_lower_bounded_ge_g(*left, lim, following, lock_guard)
                        } else {
                            self.is_upper_bounded_le_g(*left, lim, following, lock_guard)
                        };
                    }
                }
                if minimum_value > 0.0 {
                    let root = minimum_value.sqrt();
                    self.is_lower_bounded_ge_g(*left, root, following, lock_guard)
                        && self.is_lower_bounded_ge_g(*right, root, following, lock_guard)
                } else {
                    false
                }
            }
            Op::Bin(Bin::SDiv, left, right, _) if tight && minimum_value > 0.0 => {
                if let Some(ka) = self
                    .float_k(*left)
                    .filter(|item| item.is_finite() && *item > 0.0)
                {
                    let maximum_b = ka / minimum_value;
                    if maximum_b.is_finite()
                        && maximum_b > 0.0
                        && self.is_lower_bounded_ge_g(*right, 1e-30, following, lock_guard)
                        && self.is_upper_bounded_le_g(*right, maximum_b, following, lock_guard)
                    {
                        return true;
                    }
                }
                false
            }
            Op::Select(c, left, right) => {
                if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: true,
                    })
                {
                    self.is_lower_bounded_ge_g(*left, minimum_value, following, lock_guard)
                } else if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: false,
                    })
                {
                    self.is_lower_bounded_ge_g(*right, minimum_value, following, lock_guard)
                } else {
                    self.is_lower_bounded_ge_g(*left, minimum_value, following, lock_guard)
                        && self.is_lower_bounded_ge_g(*right, minimum_value, following, lock_guard)
                }
            }
            Op::Call(_, arguments) => {
                let Some((_, code)) = arguments.first().and_then(|&argument| self.int_k(argument))
                else {
                    return false;
                };
                match (code, &arguments[1..]) {
                    // Cos (12) / Sin (13) >= -1.0.
                    (12 | 13, [_]) if tight => minimum_value <= -1.0,
                    (35, [left, right]) => {
                        self.is_lower_bounded_ge_g(*left, minimum_value, following, lock_guard)
                            || self.is_lower_bounded_ge_g(
                                *right,
                                minimum_value,
                                following,
                                lock_guard,
                            )
                    }
                    (36, [left, right]) if tight => {
                        self.is_lower_bounded_ge_g(*left, minimum_value, following, lock_guard)
                            && self.is_lower_bounded_ge_g(
                                *right,
                                minimum_value,
                                following,
                                lock_guard,
                            )
                    }
                    (24, [x]) if tight && minimum_value > 0.0 => {
                        let sq = minimum_value * minimum_value;
                        sq > 0.0 && self.is_lower_bounded_ge_g(*x, sq, following, lock_guard)
                    }
                    (46, [left, right, c]) => {
                        let prod_nonneg = self.same_float_val_g(*left, *right, lock_guard)
                            || (tight
                                && ((self.is_nonneg_float_g(*left, following, lock_guard)
                                    && self.is_nonneg_float_g(*right, following, lock_guard))
                                    || (self.is_upper_bounded_le_g(
                                        *left, 0.0, following, lock_guard,
                                    ) && self.is_upper_bounded_le_g(
                                        *right, 0.0, following, lock_guard,
                                    ))));
                        if prod_nonneg
                            && self.is_lower_bounded_ge_g(*c, minimum_value, following, lock_guard)
                        {
                            return true;
                        }
                        if tight && let Some(kc) = self.float_k(*c).filter(|item| item.is_finite())
                        {
                            if let Some(r) = Self::safe_neg_sq_radius(kc, minimum_value) {
                                let mag = if self.is_negation_of(*left, *right, lock_guard) {
                                    Some(*right)
                                } else if self.is_negation_of(*right, *left, lock_guard) {
                                    Some(*left)
                                } else {
                                    None
                                };
                                if let Some(this_mag) = mag
                                    && self
                                        .is_lower_bounded_ge_g(this_mag, -r, following, lock_guard)
                                    && self
                                        .is_upper_bounded_le_g(this_mag, r, following, lock_guard)
                                {
                                    return true;
                                }
                            }
                            let rem = minimum_value - kc;
                            if rem.is_finite() {
                                if let Some(ka) = self
                                    .float_k(*left)
                                    .filter(|item| item.is_finite() && *item != 0.0)
                                {
                                    let lim = rem / ka;
                                    if lim.is_finite() {
                                        return if ka > 0.0 {
                                            self.is_lower_bounded_ge_g(
                                                *right, lim, following, lock_guard,
                                            )
                                        } else {
                                            self.is_upper_bounded_le_g(
                                                *right, lim, following, lock_guard,
                                            )
                                        };
                                    }
                                }
                                if let Some(kb) = self
                                    .float_k(*right)
                                    .filter(|item| item.is_finite() && *item != 0.0)
                                {
                                    let lim = rem / kb;
                                    if lim.is_finite() {
                                        return if kb > 0.0 {
                                            self.is_lower_bounded_ge_g(
                                                *left, lim, following, lock_guard,
                                            )
                                        } else {
                                            self.is_upper_bounded_le_g(
                                                *left, lim, following, lock_guard,
                                            )
                                        };
                                    }
                                }
                            }
                        }
                        false
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Whether `dot` is a sum of non-negative float terms containing `comp * comp` (or `(-comp)^2` / `|comp|^2`).
    fn sum_of_squares_contains(
        &self,
        dot: V,
        comp: V,
        depth: u32,
        lock_guard: Option<Guard>,
    ) -> bool {
        let dot = self.peel_guarded_float(dot, lock_guard);
        let Some(following) = depth.checked_sub(1) else {
            return false;
        };
        let same_mag = |x: V| -> bool {
            if self.same_float_val_g(x, comp, lock_guard) {
                return true;
            }
            let px = self.peel_guarded_float(x, lock_guard);
            let V::Inst(instruction) = px else {
                return false;
            };
            match &self.insts[instruction as usize].op {
                Op::Bin(Bin::Sub, z, y, _) if self.float_k(*z) == Some(0.0) => {
                    self.same_float_val_g(*y, comp, lock_guard)
                }
                Op::Call(_, a)
                    if a.first()
                        .and_then(|&value| self.int_k(value))
                        .is_some_and(|(_, c)| c == 6)
                        && a.len() == 2 =>
                {
                    self.same_float_val_g(a[1], comp, lock_guard)
                }
                _ => false,
            }
        };
        let V::Inst(instruction) = dot else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Bin(Bin::Mul, left, right, _) => {
                self.same_float_val_g(*left, *right, lock_guard) && same_mag(*left)
            }
            Op::Bin(Bin::Add, left, right, _) => {
                (self.sum_of_squares_contains(*left, comp, following, lock_guard)
                    && self.is_nonneg_float_g(*right, following, lock_guard))
                    || (self.sum_of_squares_contains(*right, comp, following, lock_guard)
                        && self.is_nonneg_float_g(*left, following, lock_guard))
            }
            Op::Call(_, arguments) => {
                let Some((_, code)) = arguments.first().and_then(|&argument| self.int_k(argument))
                else {
                    return false;
                };
                match (code, &arguments[1..]) {
                    (46, [left, right, c]) if self.same_float_val_g(*left, *right, lock_guard) => {
                        (same_mag(*left) && self.is_nonneg_float_g(*c, following, lock_guard))
                            || self.sum_of_squares_contains(*c, comp, following, lock_guard)
                    }
                    (35, [left, right]) => {
                        (self.sum_of_squares_contains(*left, comp, following, lock_guard)
                            && self.is_nonneg_float_g(*right, following, lock_guard))
                            || (self.sum_of_squares_contains(*right, comp, following, lock_guard)
                                && self.is_nonneg_float_g(*left, following, lock_guard))
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Recognizes a legacy-mul-guarded normalized vector component:
    /// `select(comp == 0 || min(|comp|, |rsq|) == 0, 0.0, comp * rsqrt(dot))` where `dot` is a
    /// sum of non-negative terms containing `comp * comp`, returning `Some((comp, dot))`.
    fn guarded_normalize_parts(
        &self,
        condition: V,
        t_value: V,
        f_value: V,
        lock_guard: Option<Guard>,
    ) -> Option<(V, V)> {
        if self.float_k(t_value) != Some(0.0) {
            return None;
        }
        let pf = self.peel_guarded_float(f_value, lock_guard);
        let V::Inst(instruction) = pf else {
            return None;
        };
        let Op::Bin(Bin::Mul, x, y, _) = &self.insts[instruction as usize].op else {
            return None;
        };
        let rsqrt_argument = |u: V| -> Option<V> {
            let pu = self.peel_guarded_float(u, lock_guard);
            let V::Inst(ui) = pu else { return None };
            let Op::Call(_, arguments) = &self.insts[ui as usize].op else {
                return None;
            };
            if arguments.len() == 2 && self.int_k(arguments[0]).is_some_and(|(_, c)| c == 25) {
                Some(arguments[1])
            } else {
                None
            }
        };
        let (comp, dot) = if let Some(dot) = rsqrt_argument(*y) {
            (*x, dot)
        } else if let Some(dot) = rsqrt_argument(*x) {
            (*y, dot)
        } else {
            return None;
        };
        // Verify `cond` forces 0.0 whenever `comp == 0.0`.
        let V::Inst(ci) = condition else { return None };
        let Op::Cmp(pred::OEQ, lhs, rhs) = &self.insts[ci as usize].op else {
            return None;
        };
        let tested = if self.float_k(*rhs) == Some(0.0) {
            *lhs
        } else if self.float_k(*lhs) == Some(0.0) {
            *rhs
        } else {
            return None;
        };
        let covers_comp = |u: V| -> bool {
            if self.same_float_val_g(u, comp, lock_guard) {
                return true;
            }
            let pu = self.peel_guarded_float(u, lock_guard);
            let V::Inst(ui) = pu else { return false };
            match &self.insts[ui as usize].op {
                Op::Call(_, a) if a.len() == 2 && self.int_k(a[0]).is_some_and(|(_, c)| c == 6) => {
                    self.same_float_val_g(a[1], comp, lock_guard)
                }
                _ => false,
            }
        };
        let condition_ok = if covers_comp(tested) {
            true
        } else if let V::Inst(ti) = self.peel_guarded_float(tested, lock_guard) {
            match &self.insts[ti as usize].op {
                Op::Call(_, a)
                    if a.len() == 3 && self.int_k(a[0]).is_some_and(|(_, c)| c == 36) =>
                {
                    covers_comp(a[1]) || covers_comp(a[2])
                }
                _ => false,
            }
        } else {
            false
        };
        if condition_ok && self.sum_of_squares_contains(dot, comp, 10, lock_guard) {
            Some((comp, dot))
        } else {
            None
        }
    }

    /// True iff `OEQ(asked, 0.0)` holds whenever `target == 0.0`: matches `target`, `|target|`,
    /// or `FMin(p, q)` where one arm covers `target`/`|target|` and the other is provably
    /// non-negative (as emitted by `Lower::legacy_mul`).
    fn zero_guard_covers(&self, requested: V, target: V, guard: Option<Guard>) -> bool {
        let is_target_or_abs = |v: V| -> bool {
            let pv = self.peel_guarded_float(v, guard);
            if self.same_float_val_g(pv, target, guard) {
                return true;
            }
            let V::Inst(vi) = pv else { return false };
            matches!(
                &self.insts[vi as usize].op,
                Op::Call(_, args)
                    if args.len() == 2
                        && self.int_k(args[0]).is_some_and(|(_, c)| c == 6)
                        && self.same_float_val_g(args[1], target, guard)
            )
        };
        if is_target_or_abs(requested) {
            return true;
        }
        let pa = self.peel_guarded_float(requested, guard);
        let V::Inst(instruction) = pa else {
            return false;
        };
        if let Op::Call(_, arguments) = &self.insts[instruction as usize].op
            && arguments.len() == 3
            && self.int_k(arguments[0]).is_some_and(|(_, c)| c == 36)
        {
            return (is_target_or_abs(arguments[1])
                && self.is_nonneg_float_g(arguments[2], 4, guard))
                || (is_target_or_abs(arguments[2])
                    && self.is_nonneg_float_g(arguments[1], 4, guard));
        }
        false
    }

    /// Recognizes finite `pow(u, k)` lowered as `Exp2(Mul(Log2(u), k))` (plain or legacy-mul
    /// guarded) where `u` is clean non-negative and either:
    /// - `u <= 1.0` and `k >= 0` (guarded `0 * -Inf = 0` on `k` or `u`) or `k >= 1e-6` (plain `mul`), OR
    /// - `k` is a finite constant in `(0.0, 0.98]` (e.g. sRGB gamma `1/2.2`, `0.5`, `0.25`) so
    ///   `k * log2(u) <= 125.44 < 128` for every finite non-negative `u`.
    fn is_finite_pow_exp_arg(
        &self,
        x: V,
        depth: u32,
        lock_guard: Option<Guard>,
        visit: &mut NonfiniteVisit,
    ) -> bool {
        let px = self.peel_guarded_float(x, lock_guard);
        let V::Inst(instruction) = px else {
            return false;
        };
        let (mul_v, guarded_variable) = match &self.insts[instruction as usize].op {
            Op::Bin(Bin::Mul, _, _, _) => (px, None),
            Op::Select(condition, t_value, f_value) if self.float_k(*t_value) == Some(0.0) => {
                // `select(eq(asked, 0), 0.0, fmul(a, b))`
                let V::Inst(ci) = *condition else {
                    return false;
                };
                let Op::Cmp(pred::OEQ, lhs, rhs) = &self.insts[ci as usize].op else {
                    return false;
                };
                let requested = if self.float_k(*lhs) == Some(0.0) {
                    *rhs
                } else if self.float_k(*rhs) == Some(0.0) {
                    *lhs
                } else {
                    return false;
                };
                (
                    self.peel_guarded_float(*f_value, lock_guard),
                    Some(requested),
                )
            }
            _ => return false,
        };
        let V::Inst(mi) = mul_v else { return false };
        let Op::Bin(Bin::Mul, left, right, _) = &self.insts[mi as usize].op else {
            return false;
        };
        let log2_argument = |u: V| -> Option<V> {
            let pu = self.peel_guarded_float(u, lock_guard);
            let V::Inst(ui) = pu else { return None };
            let Op::Call(_, arguments) = &self.insts[ui as usize].op else {
                return None;
            };
            if arguments.len() == 2 && self.int_k(arguments[0]).is_some_and(|(_, c)| c == 23) {
                Some(arguments[1])
            } else {
                None
            }
        };
        let (u, k) = if let Some(u) = log2_argument(*left) {
            (u, *right)
        } else if let Some(u) = log2_argument(*right) {
            (u, *left)
        } else {
            return false;
        };
        if !self.is_nonneg_float_g(u, 6, lock_guard) {
            return false;
        }
        let guarded_zero = guarded_variable.is_some_and(|requested| {
            self.zero_guard_covers(requested, k, lock_guard)
                || self.zero_guard_covers(requested, u, lock_guard)
        });
        // Check range predicates before mutating `visit`, and rollback `visit` if speculative
        // operand checks fail so tainted nodes never leak into `visit.seen`.
        let range_ok = (self.is_upper_bounded_le_g(u, 1.0, 6, lock_guard)
            && ((guarded_zero && self.is_nonneg_float_g(k, 6, lock_guard))
                || self.is_lower_bounded_ge_g(k, 1e-6, 6, lock_guard)))
            || self
                .float_k(self.peel_guarded_float(k, lock_guard))
                .is_some_and(|kk| kk > 0.0 && kk <= 0.98);
        if !range_ok {
            return false;
        }
        let mark = visit.mark();
        if self.may_produce_nonfinite_inner(u, depth, lock_guard, visit)
            || self.may_produce_nonfinite_inner(k, depth, lock_guard, visit)
        {
            visit.rollback(mark);
            return false;
        }
        true
    }

    /// Exception-source non-finiteness taint for float value `v` (`VICTORY_FAST_LEGACY_MUL=3`):
    /// returns `true` when `v` may transitively derive from an IEEE exception-producing op
    /// (`fdiv`/`rcp`, `tan` 14, `acos`/`asin`/`atan` 15..=17, `hcos`/`hsin`/`htan` 18..=20,
    /// `exp` 21, `log` 23, `sqrt` 24, `rsq` 25, or a non-finite constant) or hits the search
    /// budget. Safe-domain clamped ops (`Sqrt(>=0)`, `Rsqrt(>=1e-30)`, `Exp(<=126)`,
    /// `FDiv(clean, >=1e-18)`) propagate cleanliness rather than taint. Ordinary shader inputs,
    /// CBVs, textures, and buffers are treated as finite unless combined with a tainted op;
    /// `Saturate` (7), `bounded` values, and integer-to-float casts clear taint.
    ///
    /// When `guard` is `Some(g)` (the consumer writes only lanes where `g` holds), matching
    /// `Select(g, active, _)` nodes skip the dead inactive arm within the same lane and loop
    /// iteration (`guard` is cleared across every `Phi` and cross-lane wave/quad op).
    pub(crate) fn may_produce_nonfinite(&self, v: V, depth: u32, lock_guard: Option<V>) -> bool {
        self.may_produce_nonfinite_g(
            v,
            depth,
            lock_guard.map(|condition| Guard {
                cond: condition,
                want: true,
            }),
        )
    }

    fn may_produce_nonfinite_g(&self, v: V, depth: u32, lock_guard: Option<Guard>) -> bool {
        if let Some(k) = self.float_k(v) {
            return !k.is_finite();
        }
        if !matches!(v, V::Inst(_)) {
            return false;
        }
        NonfiniteVisit::with_scratch(|visit| {
            self.may_produce_nonfinite_inner(v, depth, lock_guard, visit)
        })
    }

    /// Backward dataflow cone of every `dx.op.isSpecialFloat.*` and `fcmp ord` / `uno`
    /// (including through LDS loads/stores). Used by `VELO_FLM3_FAST` (`CLASS_CONE_MUL`)
    /// so zero NaN/Inf class-check cones ever lose exact legacy-mul semantics.
    pub(crate) fn class_check_cone(&self) -> Vec<bool> {
        let mut protected = vec![false; self.insts.len()];
        let mut workload: Vec<u32> = Vec::new();
        let mark = |v: V, protected: &mut [bool], workload: &mut Vec<u32>| {
            if let V::Inst(index) = v
                && !protected[index as usize]
            {
                protected[index as usize] = true;
                workload.push(index);
            }
        };
        let mut has_stores = false;
        for block in &self.blocks {
            for &item in &block.body {
                match &self.insts[item as usize].op {
                    Op::Store(..) => has_stores = true,
                    Op::Cmp(p, left, right) if matches!(*p, pred::ORD | pred::UNO) => {
                        mark(*left, &mut protected, &mut workload);
                        mark(*right, &mut protected, &mut workload);
                    }
                    Op::Call(f, arguments) => {
                        let name = self.func_name(*f);
                        if name.starts_with("dx.op.isSpecialFloat.")
                            && let Some(&argument) = arguments.get(1)
                        {
                            mark(argument, &mut protected, &mut workload);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut seeded_lds = false;
        while let Some(i) = workload.pop() {
            if matches!(self.insts[i as usize].op, Op::Load(..)) && has_stores && !seeded_lds {
                seeded_lds = true;
                for block in &self.blocks {
                    for &item in &block.body {
                        if let Op::Store(_, value) = self.insts[item as usize].op {
                            mark(value, &mut protected, &mut workload);
                        }
                    }
                }
            }
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(v, &mut protected, &mut workload);
            });
        }
        protected
    }

    /// Vodka-aligned shallow non-finite taint check (`may_be_non_finite`, depth 2..4):
    /// taints only direct non-finite producers (`SDiv` without nonzero denom, unbounded
    /// `Exp`/`Log`/`Rsqrt`, non-finite constants), propagating through `FAbs`, `fneg`,
    /// `Select`, `Phi`, and `Bitcast`, while treating plain `Add`/`Sub`/`Mul`/`FMad`/
    /// `FMax`/`FMin`/loads as finite.
    pub(crate) fn may_be_non_finite_fast(&self, v: V, depth: u32, lock_guard: Option<V>) -> bool {
        self.may_be_non_finite_fast_g(
            v,
            depth,
            lock_guard.map(|condition| Guard {
                cond: condition,
                want: true,
            }),
        )
    }

    fn may_be_non_finite_fast_g(&self, v: V, depth: u32, lock_guard: Option<Guard>) -> bool {
        if let Some(k) = self.float_k(v) {
            return !k.is_finite();
        }
        if let Some(bit_pattern) = self.half_bits(v) {
            return bit_pattern & 0x7c00 == 0x7c00;
        }
        if let Some((32, k)) = self.int_k(v) {
            return !f32::from_bits(k as u32).is_finite();
        }
        let V::Inst(index) = v else { return false };
        if self.bounded(v, depth.min(6)).is_some() {
            return false;
        }
        let inst = &self.insts[index as usize];
        match &inst.op {
            Op::Bin(Bin::SDiv, left, right, _) => {
                if !matches!(
                    self.types[inst.ty.0 as usize],
                    TypeDef::Float | TypeDef::Half
                ) {
                    return false;
                }
                !(depth > 0
                    && !self.may_be_non_finite_fast_g(*left, depth - 1, lock_guard)
                    && (self.is_lower_bounded_ge_g(*right, 1e-18, 6, lock_guard)
                        || self.is_nonzero_float_g(*right, 4, lock_guard)))
            }
            Op::Call(f, arguments) => {
                let name = self.func_name(*f);
                if name == "dx.op.unary.f32" || name == "dx.op.unary.f16" {
                    match (
                        arguments.first().and_then(|&argument| self.int_k(argument)),
                        arguments.get(1),
                    ) {
                        // 21 = Exp: exp2(<= 126.0) or exp2(-nonneg) is finite.
                        (Some((_, 21)), Some(&x)) => {
                            !(depth > 0
                                && (self.is_upper_bounded_le_g(x, 126.0, 6, lock_guard)
                                    || self.is_nonpos_float_g(x, 6, lock_guard)))
                        }
                        // 23 = Log: log2(>= FLT_MIN) of a finite value is strictly finite.
                        (Some((_, 23)), Some(&x)) => {
                            !(depth > 0
                                && !self.may_be_non_finite_fast_g(x, depth - 1, lock_guard)
                                && (self.is_lower_bounded_ge_g(
                                    x,
                                    f32::MIN_POSITIVE,
                                    6,
                                    lock_guard,
                                ) || self.guard_implies_rel(lock_guard, x, GuardReq::Pos)))
                        }
                        // 25 = Rsqrt: rsqrt(>= FLT_MIN) is finite.
                        (Some((_, 25)), Some(&x)) => {
                            !(depth > 0
                                && (self.is_lower_bounded_ge_g(
                                    x,
                                    f32::MIN_POSITIVE,
                                    6,
                                    lock_guard,
                                ) || self.guard_implies_rel(lock_guard, x, GuardReq::Pos)))
                        }
                        // 6 = FAbs
                        (Some((_, 6)), Some(&x)) if depth > 0 => {
                            self.may_be_non_finite_fast_g(x, depth - 1, lock_guard)
                        }
                        _ => false,
                    }
                } else {
                    false
                }
            }
            Op::Bin(Bin::Sub, left, right, _)
                if depth > 0
                    && matches!(
                        self.types[inst.ty.0 as usize],
                        TypeDef::Float | TypeDef::Half
                    )
                    && self.float_k(*left) == Some(0.0) =>
            {
                self.may_be_non_finite_fast_g(*right, depth - 1, lock_guard)
            }
            Op::Select(c, t, f) if depth > 0 => {
                if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: true,
                    })
                {
                    self.may_be_non_finite_fast_g(*t, depth, lock_guard)
                } else if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: false,
                    })
                {
                    self.may_be_non_finite_fast_g(*f, depth, lock_guard)
                } else {
                    self.may_be_non_finite_fast_g(*t, depth - 1, lock_guard)
                        || self.may_be_non_finite_fast_g(*f, depth - 1, lock_guard)
                }
            }
            Op::Phi(arms) if depth > 0 => arms.iter().any(|&(item, _)| {
                item != v && self.may_be_non_finite_fast_g(item, depth - 1, None)
            }),
            Op::Cast(Cast::FpTrunc, _) => true,
            Op::Cast(Cast::FpExt, x) if depth > 0 => {
                self.may_be_non_finite_fast_g(*x, depth - 1, lock_guard)
            }
            Op::Cast(Cast::Bitcast, x) if depth > 0 => {
                self.may_be_non_finite_fast_g(*x, depth - 1, lock_guard)
            }
            _ => false,
        }
    }

    /// Helper: checks whether `x` is provably non-positive (and finite-bounded from above by 0.0)
    /// for `Exp2(x)` fast-taint checks (`-nonneg`, `min(y, 0.0)`, or constant `<= 0.0`).
    fn is_nonpos_float_g(&self, x: V, depth: u32, lock_guard: Option<Guard>) -> bool {
        if self.is_upper_bounded_le_g(x, 0.0, depth, lock_guard) {
            return true;
        }
        let px = self.peel_guarded_float(x, lock_guard);
        let V::Inst(instruction) = px else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Bin(Bin::Sub, z, y, _)
                if self.float_k(*z) == Some(0.0)
                    && self.is_nonneg_float_g(*y, depth, lock_guard) =>
            {
                true
            }
            _ => false,
        }
    }

    /// Rollback-safe check of `Select(c, a, b)` arms when `guard` does not already match `c`:
    /// first checks each arm under `guard`; if `tight` and an arm appears tainted, rolls back
    /// `visit` and retries that arm once under `Guard { cond: c, want }` within `MAX_REFINES`.
    fn select_arms_tainted(
        c: V,
        first: V,
        second: V,
        following: u32,
        lock_guard: Option<Guard>,
        tight: bool,
        visit: &mut NonfiniteVisit,
        mut check_arm: impl FnMut(V, u32, Option<Guard>, &mut NonfiniteVisit) -> bool,
    ) -> bool {
        let mut arm_ok = |arm: V, expected: bool| -> bool {
            let mark = visit.mark();
            if !check_arm(arm, following, lock_guard, visit) {
                return true;
            }
            visit.rollback(mark);
            if !tight || !matches!(c, V::Inst(_)) || visit.refines >= NonfiniteVisit::MAX_REFINES {
                return false;
            }
            let refined = Some(Guard {
                cond: c,
                want: expected,
            });
            if refined == lock_guard {
                return false;
            }
            visit.refines += 1;
            let mark2 = visit.mark();
            if !check_arm(arm, following, refined, visit) {
                return true;
            }
            visit.rollback(mark2);
            false
        };
        !(arm_ok(first, true) && arm_ok(second, false))
    }

    fn may_produce_nonfinite_inner(
        &self,
        v: V,
        depth: u32,
        lock_guard: Option<Guard>,
        visit: &mut NonfiniteVisit,
    ) -> bool {
        if let Some(k) = self.float_k(v) {
            return !k.is_finite();
        }
        if let Some(bit_pattern) = self.half_bits(v) {
            return bit_pattern & 0x7c00 == 0x7c00;
        }
        let V::Inst(instruction) = v else {
            return false;
        };
        match visit.enter(0, lock_guard, instruction) {
            VisitEnter::AlreadySeen => return false,
            VisitEnter::Exhausted => return true,
            VisitEnter::Proceed => {}
        }
        let Some(following) = depth.checked_sub(1) else {
            return true;
        };
        if self.bounded(v, following.min(6)).is_some() {
            return false;
        }
        let tight = true;
        match &self.insts[instruction as usize].op {
            Op::Cast(Cast::UiToFp | Cast::SiToFp, _) => false,
            Op::Cast(Cast::FpTrunc, _) => true,
            Op::Cast(Cast::FpExt, x) => {
                self.may_produce_nonfinite_inner(*x, following, lock_guard, visit)
            }
            Op::Cast(Cast::Bitcast, x) => {
                let d = if tight { depth } else { following };
                let ty = self.type_of(v);
                if matches!(self.types[ty.0 as usize], TypeDef::Half) {
                    self.may_produce_nonfinite_f16_bits(*x, d, lock_guard, visit)
                } else {
                    self.may_produce_nonfinite_bits(*x, ty, d, lock_guard, visit)
                }
            }
            Op::Bin(Bin::SDiv, left, right, _) => {
                let safe_denom = self.is_lower_bounded_ge_g(*right, 1e-18, 6, lock_guard)
                    || (tight && self.is_nonzero_float_g(*right, 4, lock_guard));
                if safe_denom {
                    self.may_produce_nonfinite_inner(*left, following, lock_guard, visit)
                        || self.may_produce_nonfinite_inner(*right, following, lock_guard, visit)
                } else {
                    true
                }
            }
            Op::Bin(Bin::UDiv | Bin::URem, _, _, _) => true,
            Op::Bin(Bin::Add | Bin::Sub | Bin::Mul, left, right, _) => {
                self.may_produce_nonfinite_inner(*left, following, lock_guard, visit)
                    || self.may_produce_nonfinite_inner(*right, following, lock_guard, visit)
            }
            Op::Select(c, left, right) => {
                if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: true,
                    })
                {
                    let d = if tight { depth } else { following };
                    self.may_produce_nonfinite_inner(*left, d, lock_guard, visit)
                } else if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: false,
                    })
                {
                    let d = if tight { depth } else { following };
                    self.may_produce_nonfinite_inner(*right, d, lock_guard, visit)
                } else {
                    if tight
                        && let Some((comp, dot)) =
                            self.guarded_normalize_parts(*c, *left, *right, lock_guard)
                    {
                        return self
                            .may_produce_nonfinite_inner(comp, following, lock_guard, visit)
                            || self.may_produce_nonfinite_inner(dot, following, lock_guard, visit);
                    }
                    Self::select_arms_tainted(
                        *c,
                        *left,
                        *right,
                        following,
                        lock_guard,
                        tight,
                        visit,
                        |arm, d, g, vis| self.may_produce_nonfinite_inner(arm, d, g, vis),
                    )
                }
            }
            // Clear `guard` across `Phi`: loop-carried incoming values may come from an earlier
            // iteration where a loop-varying guard condition held a different value.
            Op::Phi(inc) => inc.iter().any(|&(item, _)| {
                item != v && self.may_produce_nonfinite_inner(item, following, None, visit)
            }),
            Op::Call(_, arguments) => {
                let Some((_, code)) = arguments.first().and_then(|&argument| self.int_k(argument))
                else {
                    return false;
                };
                match (code, &arguments[1..]) {
                    // Saturate clamps NaN -> 0 and +/-Inf -> 0/1.
                    (7, [_]) => false,
                    // Sqrt(x) on provably non-negative clean input cannot produce NaN/Inf.
                    (24, [x]) => {
                        if self.is_nonneg_float_g(*x, 6, lock_guard) {
                            self.may_produce_nonfinite_inner(*x, following, lock_guard, visit)
                        } else {
                            true
                        }
                    }
                    // Rsqrt(x) on provably positive clean input cannot produce Inf/NaN.
                    (25, [x]) => {
                        if self.is_lower_bounded_ge_g(*x, 1e-30, 6, lock_guard)
                            || (tight && self.guard_implies_rel(lock_guard, *x, GuardReq::Pos))
                        {
                            self.may_produce_nonfinite_inner(*x, following, lock_guard, visit)
                        } else {
                            true
                        }
                    }
                    // Exp2(x) when x <= 126.0 (or x = -nonneg, or bounded pow(u, k)) cannot overflow.
                    (21, [x]) => {
                        if tight {
                            if self.is_finite_pow_exp_arg(*x, following, lock_guard, visit) {
                                return false;
                            }
                            if self.is_upper_bounded_le_g(*x, 126.0, 6, lock_guard) {
                                return self
                                    .may_produce_nonfinite_inner(*x, following, lock_guard, visit);
                            }
                            return true;
                        }
                        let px = self.peel_guarded_float(*x, lock_guard);
                        let safe = match px {
                            V::Inst(xi) => match &self.insts[xi as usize].op {
                                Op::Bin(Bin::Sub, z, y, _)
                                    if self.float_k(*z) == Some(0.0)
                                        && self.is_nonneg_float_g(*y, 6, lock_guard) =>
                                {
                                    true
                                }
                                Op::Call(_, ca)
                                    if ca
                                        .first()
                                        .and_then(|&value| self.int_k(value))
                                        .is_some_and(|(_, c)| c == 36)
                                        && ca.len() == 3 =>
                                {
                                    self.float_k(ca[2])
                                        .is_some_and(|value| value.is_finite() && value <= 126.0)
                                        || self.float_k(ca[1]).is_some_and(|value| {
                                            value.is_finite() && value <= 126.0
                                        })
                                }
                                _ => false,
                            },
                            _ => false,
                        };
                        if safe {
                            self.may_produce_nonfinite_inner(*x, following, lock_guard, visit)
                        } else {
                            true
                        }
                    }
                    // Log (23) on provably positive finite input cannot produce -Inf/NaN:
                    // log2([2^-149, f32::MAX]) = [-149.0, 128.0], strictly finite.
                    (23, [x]) => {
                        if self.is_lower_bounded_ge_g(*x, 1e-30, 6, lock_guard)
                            || (tight && self.guard_implies_rel(lock_guard, *x, GuardReq::Pos))
                        {
                            self.may_produce_nonfinite_inner(*x, following, lock_guard, visit)
                        } else {
                            true
                        }
                    }
                    // Tan (14), Acos/Asin/Atan (15..=17), Hcos/Hsin/Htan (18..=20).
                    (14..=20, _) => true,
                    // FAbs (6), Cos (12), Sin (13), Frc (22), Round* (26..=29).
                    (6 | 12 | 13 | 22 | 26..=29, [x]) => {
                        self.may_produce_nonfinite_inner(*x, following, lock_guard, visit)
                    }
                    // FMax (35) / FMin (36).
                    (35 | 36, [left, right]) => {
                        self.may_produce_nonfinite_inner(*left, following, lock_guard, visit)
                            || self
                                .may_produce_nonfinite_inner(*right, following, lock_guard, visit)
                    }
                    // FMad (46).
                    (46, [left, right, c]) => {
                        self.may_produce_nonfinite_inner(*left, following, lock_guard, visit)
                            || self
                                .may_produce_nonfinite_inner(*right, following, lock_guard, visit)
                            || self.may_produce_nonfinite_inner(*c, following, lock_guard, visit)
                    }
                    // Cross-lane derivatives (83..=86) and wave/quad ops (117..=119, 121..=123):
                    // clear `guard` because source lanes may not satisfy the consumer's EXEC guard.
                    (83..=86 | 117 | 118 | 119 | 121 | 122 | 123, [x, ..]) => {
                        self.may_produce_nonfinite_inner(*x, following, None, visit)
                    }
                    // LegacyF16ToF32 (131): preserve taint from `FpTrunc` / `LegacyF32ToF16`
                    // overflow or non-finite f16 bit literals while treating clean f16 loads as finite.
                    (131, [x]) => {
                        self.may_produce_nonfinite_f16_bits(*x, following, lock_guard, visit)
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Exception-source non-finiteness taint carried through integer bit-representation ops
    /// (`Bitcast`, `Select` from EXEC-guarded writes / `v_cndmask_b32`, `Phi` across CFG merges,
    /// sign/abs bit masks, non-finite `i32` constants, and wave/quad lane reads).
    fn may_produce_nonfinite_bits(
        &self,
        bit_pattern: V,
        float_ty: Ty,
        depth: u32,
        lock_guard: Option<Guard>,
        visit: &mut NonfiniteVisit,
    ) -> bool {
        if let Some((w, k)) = self.int_k(bit_pattern) {
            return w == 32 && !f32::from_bits(k as u32).is_finite();
        }
        let V::Inst(instruction) = bit_pattern else {
            return false;
        };
        match visit.enter(1, lock_guard, instruction) {
            VisitEnter::AlreadySeen => return false,
            VisitEnter::Exhausted => return true,
            VisitEnter::Proceed => {}
        }
        let Some(following) = depth.checked_sub(1) else {
            return true;
        };
        let tight = true;
        match &self.insts[instruction as usize].op {
            Op::Cast(Cast::Bitcast, y) if self.type_of(*y) == float_ty => {
                let d = if tight { depth } else { following };
                self.may_produce_nonfinite_inner(*y, d, lock_guard, visit)
            }
            Op::Select(c, left, right) => {
                if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: true,
                    })
                {
                    let d = if tight { depth } else { following };
                    self.may_produce_nonfinite_bits(*left, float_ty, d, lock_guard, visit)
                } else if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: false,
                    })
                {
                    let d = if tight { depth } else { following };
                    self.may_produce_nonfinite_bits(*right, float_ty, d, lock_guard, visit)
                } else {
                    Self::select_arms_tainted(
                        *c,
                        *left,
                        *right,
                        following,
                        lock_guard,
                        tight,
                        visit,
                        |arm, d, g, vis| self.may_produce_nonfinite_bits(arm, float_ty, d, g, vis),
                    )
                }
            }
            Op::Phi(inc) => inc.iter().any(|&(item, _)| {
                item != bit_pattern
                    && self.may_produce_nonfinite_bits(item, float_ty, following, None, visit)
            }),
            Op::Bin(Bin::And, left, right, _) => {
                // Clearing bits via a constant mask (e.g. `0x7fff_ffff` abs) cannot synthesize Inf/NaN.
                let check = |u: V, nonfinite_visit: &mut NonfiniteVisit| {
                    self.int_k(u).is_none()
                        && self.may_produce_nonfinite_bits(
                            u,
                            float_ty,
                            following,
                            lock_guard,
                            nonfinite_visit,
                        )
                };
                check(*left, visit) || check(*right, visit)
            }
            Op::Bin(Bin::Xor | Bin::Or, left, right, _) => {
                // Only sign-bit / no-op constant masks (`0` or `0x8000_0000`) cannot synthesize
                // exponent-all-ones (Inf/NaN); propagate taint from the other operand.
                let sign_only = |u: V| {
                    self.int_k(u)
                        .is_some_and(|(_, k)| k == 0 || k == 0x8000_0000)
                };
                if sign_only(*left) {
                    self.may_produce_nonfinite_bits(*right, float_ty, following, lock_guard, visit)
                } else if sign_only(*right) {
                    self.may_produce_nonfinite_bits(*left, float_ty, following, lock_guard, visit)
                } else {
                    true
                }
            }
            Op::Call(_, arguments) => {
                match arguments.first().and_then(|&argument| self.int_k(argument)) {
                    // Cross-lane wave/quad reads (117, 118, 119, 121, 122, 123): clear `guard` so
                    // inactive-lane values cannot be pruned by the consumer's EXEC guard.
                    Some((_, 117 | 118 | 119 | 121 | 122 | 123)) if arguments.len() >= 2 => self
                        .may_produce_nonfinite_bits(arguments[1], float_ty, following, None, visit),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Exception-source non-finiteness taint carried through low-16-bit f16 integer
    /// bit-representations into `dx.op.legacyF16ToF32` (opcode `131`) or native `half` bitcasts,
    /// catching `FpTrunc` (`v_cvt_f16_f32`) / `LegacyF32ToF16` (`130`) overflow (> 65504 -> +Inf),
    /// packed high-half reads (`LShr(_, 16)`), and non-finite f16 bit literals while keeping plain
    /// f16 loads clean. Unknown integer/bit operations default conservatively to tainted (`true`).
    fn may_produce_nonfinite_f16_bits(
        &self,
        bit_pattern: V,
        depth: u32,
        lock_guard: Option<Guard>,
        visit: &mut NonfiniteVisit,
    ) -> bool {
        if let Some((_, k)) = self.int_k(bit_pattern) {
            return ((k as u32) & 0x7c00) == 0x7c00;
        }
        let V::Inst(instruction) = bit_pattern else {
            return false;
        };
        match visit.enter(2, lock_guard, instruction) {
            VisitEnter::AlreadySeen => return false,
            VisitEnter::Exhausted => return true,
            VisitEnter::Proceed => {}
        }
        let Some(following) = depth.checked_sub(1) else {
            return true;
        };
        let tight = true;
        match &self.insts[instruction as usize].op {
            Op::Cast(Cast::Bitcast, y) => match self.types[self.type_of(*y).0 as usize] {
                TypeDef::Half => self.may_produce_nonfinite_inner(*y, following, lock_guard, visit),
                TypeDef::Float => true,
                _ => self.may_produce_nonfinite_f16_bits(*y, following, lock_guard, visit),
            },
            Op::Cast(Cast::Trunc, nested) => {
                self.may_produce_nonfinite_f16_bits(*nested, following, lock_guard, visit)
            }
            Op::Cast(Cast::ZExt, nested) => {
                if self.int_bits(self.type_of(*nested)).is_some_and(|w| w < 15) {
                    false
                } else {
                    self.may_produce_nonfinite_f16_bits(*nested, following, lock_guard, visit)
                }
            }
            Op::Cast(Cast::SExt, nested) => {
                if self.int_bits(self.type_of(*nested)).is_some_and(|w| w < 16) {
                    true
                } else {
                    self.may_produce_nonfinite_f16_bits(*nested, following, lock_guard, visit)
                }
            }
            Op::Select(c, left, right) => {
                if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: true,
                    })
                {
                    let d = if tight { depth } else { following };
                    self.may_produce_nonfinite_f16_bits(*left, d, lock_guard, visit)
                } else if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: false,
                    })
                {
                    let d = if tight { depth } else { following };
                    self.may_produce_nonfinite_f16_bits(*right, d, lock_guard, visit)
                } else {
                    Self::select_arms_tainted(
                        *c,
                        *left,
                        *right,
                        following,
                        lock_guard,
                        tight,
                        visit,
                        |arm, d, g, vis| self.may_produce_nonfinite_f16_bits(arm, d, g, vis),
                    )
                }
            }
            Op::Phi(inc) => inc.iter().any(|&(item, _)| {
                item != bit_pattern
                    && self.may_produce_nonfinite_f16_bits(item, following, None, visit)
            }),
            Op::Bin(Bin::And, left, right, _) => {
                let clears_exp = |u: V| {
                    self.int_k(u)
                        .is_some_and(|(_, k)| ((k as u32) & 0x7c00) != 0x7c00)
                };
                if clears_exp(*left) || clears_exp(*right) {
                    return false;
                }
                let check = |u: V, nonfinite_visit: &mut NonfiniteVisit| {
                    self.int_k(u).is_none()
                        && self.may_produce_nonfinite_f16_bits(
                            u,
                            following,
                            lock_guard,
                            nonfinite_visit,
                        )
                };
                check(*left, visit) || check(*right, visit)
            }
            Op::Bin(Bin::Or, left, right, _) => {
                // `low_half` / `write_half` packs `Or(And(prev, 0xffff_0000), low_f16)` and
                // `Or(low_f16, Shl(hi_f16, 16))`: skip whichever side has provably zero low-16
                // bits, or handle sign-only constant masks; overlapping non-zero halves stay tainted.
                let low_zero = |u: V| (self.known_zero_bits(u, 32, 4) & 0xffff) == 0xffff;
                let sign_only = |u: V| {
                    self.int_k(u)
                        .is_some_and(|(_, k)| matches!((k as u32) & 0xffff, 0 | 0x8000))
                };
                if low_zero(*left) || sign_only(*left) {
                    self.may_produce_nonfinite_f16_bits(*right, following, lock_guard, visit)
                } else if low_zero(*right) || sign_only(*right) {
                    self.may_produce_nonfinite_f16_bits(*left, following, lock_guard, visit)
                } else {
                    true
                }
            }
            Op::Bin(Bin::Xor, left, right, _) => {
                let sign_only = |u: V| {
                    self.int_k(u)
                        .is_some_and(|(_, k)| matches!((k as u32) & 0xffff, 0 | 0x8000))
                };
                if sign_only(*left) {
                    self.may_produce_nonfinite_f16_bits(*right, following, lock_guard, visit)
                } else if sign_only(*right) {
                    self.may_produce_nonfinite_f16_bits(*left, following, lock_guard, visit)
                } else {
                    true
                }
            }
            Op::Bin(Bin::LShr, x, sh, _) => match self.int_k(*sh) {
                Some((_, 16)) => {
                    self.may_produce_nonfinite_f16_high_bits(*x, following, lock_guard, visit)
                }
                Some((_, 0)) => {
                    self.may_produce_nonfinite_f16_bits(*x, following, lock_guard, visit)
                }
                Some((32, s)) if s >= 22 => false,
                _ => true,
            },
            Op::Bin(Bin::Shl, x, sh, _) => match self.int_k(*sh) {
                Some((_, 0)) => {
                    self.may_produce_nonfinite_f16_bits(*x, following, lock_guard, visit)
                }
                Some((_, s)) if s >= 16 => false,
                _ => true,
            },
            Op::Extract(..) | Op::Load(..) | Op::Cmp(..) => false,
            Op::Call(_, arguments) => {
                match arguments.first().and_then(|&argument| self.int_k(argument)) {
                    // LegacyF32ToF16 (130) can overflow > 65504 to +Inf.
                    Some((_, 130)) => true,
                    // Cross-lane wave/quad reads (117, 118, 119, 121, 122, 123): clear `guard`.
                    Some((_, 117 | 118 | 119 | 121 | 122 | 123)) if arguments.len() >= 2 => {
                        self.may_produce_nonfinite_f16_bits(arguments[1], following, None, visit)
                    }
                    _ => false,
                }
            }
            _ => true,
        }
    }

    /// Companion to [`Self::may_produce_nonfinite_f16_bits`] tracking the **high 16 bits**
    /// (`bits 16..32`) of a packed 32-bit integer register (read via `LShr(_, 16)` in `half_src`,
    /// `v_pack_b32_f16`, `v_fmac_f16`, and `d16` image stores; written via `Or(low, Shl(hi, 16))`
    /// in `write_half`, `v_fma_mixhi_f16`, `v_cvt_pkrtz_f16_f32`, and `v_pack_b32_f16`).
    fn may_produce_nonfinite_f16_high_bits(
        &self,
        bit_pattern: V,
        depth: u32,
        lock_guard: Option<Guard>,
        visit: &mut NonfiniteVisit,
    ) -> bool {
        if let Some((_, k)) = self.int_k(bit_pattern) {
            return (((k as u32) >> 16) & 0x7c00) == 0x7c00;
        }
        let V::Inst(instruction) = bit_pattern else {
            return false;
        };
        match visit.enter(3, lock_guard, instruction) {
            VisitEnter::AlreadySeen => return false,
            VisitEnter::Exhausted => return true,
            VisitEnter::Proceed => {}
        }
        let Some(following) = depth.checked_sub(1) else {
            return true;
        };
        let tight = true;
        match &self.insts[instruction as usize].op {
            Op::Bin(Bin::Shl, y, sh, _) => match self.int_k(*sh) {
                Some((_, 16)) => {
                    self.may_produce_nonfinite_f16_bits(*y, following, lock_guard, visit)
                }
                Some((_, 0)) => {
                    self.may_produce_nonfinite_f16_high_bits(*y, following, lock_guard, visit)
                }
                _ => true,
            },
            Op::Bin(Bin::LShr, y, sh, _) => match self.int_k(*sh) {
                Some((_, 0)) => {
                    self.may_produce_nonfinite_f16_high_bits(*y, following, lock_guard, visit)
                }
                Some((32, s)) if s >= 6 => false,
                _ => true,
            },
            Op::Bin(Bin::And, left, right, _) => {
                let clears_exp = |u: V| {
                    self.int_k(u)
                        .is_some_and(|(_, k)| (((k as u32) >> 16) & 0x7c00) != 0x7c00)
                };
                if clears_exp(*left) || clears_exp(*right) {
                    return false;
                }
                let check = |u: V, nonfinite_visit: &mut NonfiniteVisit| {
                    self.int_k(u).is_none()
                        && self.may_produce_nonfinite_f16_high_bits(
                            u,
                            following,
                            lock_guard,
                            nonfinite_visit,
                        )
                };
                check(*left, visit) || check(*right, visit)
            }
            Op::Bin(Bin::Or, left, right, _) => {
                let high_zero =
                    |u: V| (self.known_zero_bits(u, 32, 4) & 0xffff_0000) == 0xffff_0000;
                let sign_only = |u: V| {
                    self.int_k(u)
                        .is_some_and(|(_, k)| matches!((k as u32) >> 16, 0 | 0x8000))
                };
                if high_zero(*left) || sign_only(*left) {
                    self.may_produce_nonfinite_f16_high_bits(*right, following, lock_guard, visit)
                } else if high_zero(*right) || sign_only(*right) {
                    self.may_produce_nonfinite_f16_high_bits(*left, following, lock_guard, visit)
                } else {
                    true
                }
            }
            Op::Bin(Bin::Xor, left, right, _) => {
                let sign_only = |u: V| {
                    self.int_k(u)
                        .is_some_and(|(_, k)| matches!((k as u32) >> 16, 0 | 0x8000))
                };
                if sign_only(*left) {
                    self.may_produce_nonfinite_f16_high_bits(*right, following, lock_guard, visit)
                } else if sign_only(*right) {
                    self.may_produce_nonfinite_f16_high_bits(*left, following, lock_guard, visit)
                } else {
                    true
                }
            }
            Op::Cast(Cast::ZExt, nested) => {
                if self
                    .int_bits(self.type_of(*nested))
                    .is_some_and(|w| w <= 16)
                {
                    false
                } else {
                    self.may_produce_nonfinite_f16_high_bits(*nested, following, lock_guard, visit)
                }
            }
            Op::Cast(Cast::Bitcast, y) => match self.types[self.type_of(*y).0 as usize] {
                TypeDef::Float => true,
                _ => self.may_produce_nonfinite_f16_high_bits(*y, following, lock_guard, visit),
            },
            Op::Select(c, left, right) => {
                if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: true,
                    })
                {
                    let d = if tight { depth } else { following };
                    self.may_produce_nonfinite_f16_high_bits(*left, d, lock_guard, visit)
                } else if lock_guard
                    == Some(Guard {
                        cond: *c,
                        want: false,
                    })
                {
                    let d = if tight { depth } else { following };
                    self.may_produce_nonfinite_f16_high_bits(*right, d, lock_guard, visit)
                } else {
                    Self::select_arms_tainted(
                        *c,
                        *left,
                        *right,
                        following,
                        lock_guard,
                        tight,
                        visit,
                        |arm, d, g, vis| self.may_produce_nonfinite_f16_high_bits(arm, d, g, vis),
                    )
                }
            }
            Op::Phi(inc) => inc.iter().any(|&(item, _)| {
                item != bit_pattern
                    && self.may_produce_nonfinite_f16_high_bits(item, following, None, visit)
            }),
            Op::Extract(..) | Op::Load(..) | Op::Cmp(..) => false,
            Op::Call(_, arguments) => {
                match arguments.first().and_then(|&argument| self.int_k(argument)) {
                    // LegacyF32ToF16 (130) writes only low 16 bits; high 16 bits are zero.
                    Some((_, 130)) => false,
                    // Cross-lane wave/quad reads (117, 118, 119, 121, 122, 123): clear `guard`.
                    Some((_, 117 | 118 | 119 | 121 | 122 | 123)) if arguments.len() >= 2 => self
                        .may_produce_nonfinite_f16_high_bits(arguments[1], following, None, visit),
                    _ => false,
                }
            }
            _ => true,
        }
    }

    /// Bits within `mask(bits)` that are provably zero for integer value `v`.
    fn known_zero_bits(&self, v: V, bit_pattern: u32, depth: u32) -> u64 {
        let everything = mask(bit_pattern);
        if let Some((_, k)) = self.int_k(v) {
            return (!k) & everything;
        }
        let V::Inst(instruction) = v else { return 0 };
        let Some(following) = depth.checked_sub(1) else {
            return 0;
        };
        match self.insts[instruction as usize].op {
            Op::Cast(Cast::ZExt, source) => {
                let Some(sb) = self.int_bits(self.type_of(source)) else {
                    return 0;
                };
                let high_zeros = (!mask(sb)) & everything;
                let low_zeros = self.known_zero_bits(source, sb, following) & mask(sb);
                (high_zeros | low_zeros) & everything
            }
            Op::Bin(Bin::And, x, y, _) => {
                (self.known_zero_bits(x, bit_pattern, following)
                    | self.known_zero_bits(y, bit_pattern, following))
                    & everything
            }
            Op::Bin(Bin::Or, x, y, _) => {
                (self.known_zero_bits(x, bit_pattern, following)
                    & self.known_zero_bits(y, bit_pattern, following))
                    & everything
            }
            Op::Bin(Bin::Shl, x, sh, _) => {
                if let Some((_, s)) = self.int_k(sh)
                    && s < u64::from(bit_pattern)
                {
                    let s = s as u32;
                    let low = if s == 0 { 0 } else { mask(s) };
                    ((self.known_zero_bits(x, bit_pattern, following) << s) | low) & everything
                } else {
                    0
                }
            }
            Op::Bin(Bin::LShr, x, sh, _) => {
                if let Some((_, s)) = self.int_k(sh)
                    && s < u64::from(bit_pattern)
                {
                    let s = s as u32;
                    let high = (!mask(bit_pattern - s)) & everything;
                    ((self.known_zero_bits(x, bit_pattern, following) >> s) | high) & everything
                } else {
                    0
                }
            }
            Op::Select(_, t, f) => {
                (self.known_zero_bits(t, bit_pattern, following)
                    & self.known_zero_bits(f, bit_pattern, following))
                    & everything
            }
            _ => 0,
        }
    }

    /// Sound inclusive `[lo, hi]` unsigned range for an `i32` value `v`.
    pub(super) fn unsigned_range_i32(&self, v: V, depth: u32) -> (u32, u32) {
        if let Some((32, k)) = self.int_k(v) {
            let k = k as u32;
            return (k, k);
        }
        let V::Inst(instruction) = v else {
            return (0, u32::MAX);
        };
        let Some(following) = depth.checked_sub(1) else {
            return (0, u32::MAX);
        };
        match &self.insts[instruction as usize].op {
            Op::Cast(Cast::ZExt, source) => match self.int_bits(self.type_of(*source)) {
                Some(sb) if sb < 32 => (0, mask(sb) as u32),
                _ => (0, u32::MAX),
            },
            Op::Bin(Bin::And, x, y, _) => {
                let (_, hx) = self.unsigned_range_i32(*x, following);
                let (_, hy) = self.unsigned_range_i32(*y, following);
                let kz = self.known_zero_bits(v, 32, following) as u32;
                (0, hx.min(hy).min(!kz))
            }
            Op::Bin(Bin::LShr, x, sh, _) => {
                if let Some((_, s)) = self.int_k(*sh)
                    && s < 32
                {
                    let (lx, hx) = self.unsigned_range_i32(*x, following);
                    (lx >> s, hx >> s)
                } else {
                    (0, u32::MAX)
                }
            }
            Op::Select(_, t, f) => {
                let (lt, ht) = self.unsigned_range_i32(*t, following);
                let (lf, hf) = self.unsigned_range_i32(*f, following);
                (lt.min(lf), ht.max(hf))
            }
            Op::Call(f, arguments)
                if self.func_name(*f) == "dx.op.binary.i32" && arguments.len() == 3 =>
            {
                match self.int_k(arguments[0]).map(|item| item.1) {
                    Some(40) => {
                        let (la, ha) = self.unsigned_range_i32(arguments[1], following);
                        let (lb, hb) = self.unsigned_range_i32(arguments[2], following);
                        (la.min(lb), ha.min(hb))
                    }
                    Some(39) => {
                        let (la, ha) = self.unsigned_range_i32(arguments[1], following);
                        let (lb, hb) = self.unsigned_range_i32(arguments[2], following);
                        (la.max(lb), ha.max(hb))
                    }
                    _ => (0, u32::MAX),
                }
            }
            _ => (0, u32::MAX),
        }
    }

    /// Sound inclusive `[lo, hi]` signed range for an `i32` value `v`.
    pub(super) fn signed_range_i32(&self, v: V, depth: u32) -> (i32, i32) {
        if let Some((32, k)) = self.int_k(v) {
            let k = k as u32 as i32;
            return (k, k);
        }
        let V::Inst(instruction) = v else {
            return (i32::MIN, i32::MAX);
        };
        let Some(following) = depth.checked_sub(1) else {
            return (i32::MIN, i32::MAX);
        };
        match &self.insts[instruction as usize].op {
            Op::Cast(Cast::ZExt, source) => match self.int_bits(self.type_of(*source)) {
                Some(sb) if sb < 31 => (0, mask(sb) as i32),
                _ => (i32::MIN, i32::MAX),
            },
            Op::Cast(Cast::SExt, source) => match self.int_bits(self.type_of(*source)) {
                Some(sb) if sb > 0 && sb < 32 => {
                    let high = ((1i64 << (sb - 1)) - 1) as i32;
                    let low = -(1i64 << (sb - 1)) as i32;
                    (low, high)
                }
                _ => (i32::MIN, i32::MAX),
            },
            Op::Bin(Bin::And, _, _, _) | Op::Bin(Bin::LShr, _, _, _) => {
                let (low, high) = self.unsigned_range_i32(v, following);
                if high <= i32::MAX as u32 {
                    (low as i32, high as i32)
                } else {
                    (i32::MIN, i32::MAX)
                }
            }
            Op::Select(_, t, f) => {
                let (lt, ht) = self.signed_range_i32(*t, following);
                let (lf, hf) = self.signed_range_i32(*f, following);
                (lt.min(lf), ht.max(hf))
            }
            Op::Call(f, arguments)
                if self.func_name(*f) == "dx.op.binary.i32" && arguments.len() == 3 =>
            {
                match self.int_k(arguments[0]).map(|item| item.1) {
                    Some(38) => {
                        let (la, ha) = self.signed_range_i32(arguments[1], following);
                        let (lb, hb) = self.signed_range_i32(arguments[2], following);
                        (la.min(lb), ha.min(hb))
                    }
                    Some(37) => {
                        let (la, ha) = self.signed_range_i32(arguments[1], following);
                        let (lb, hb) = self.signed_range_i32(arguments[2], following);
                        (la.max(lb), ha.max(hb))
                    }
                    _ => (i32::MIN, i32::MAX),
                }
            }
            _ => (i32::MIN, i32::MAX),
        }
    }
}

#[cfg(test)]
mod wavec_flm3_tests {
    use super::*;
    use crate::emit::{FastFpMode, parse_fast_fp_mode, parse_flm3_fast, with_flm3_fast};

    fn make_unary(module: &mut Module, number: usize, operation_code: u32, x: V) -> V {
        let f32t = module.float();
        let i32t = module.int(32);
        let fty = module.func_ty(f32t, vec![i32t, f32t]);
        let function_result = module.function("dx.op.unary.f32", fty, Some(Attr::ReadNone), false);
        let i32_result = module.i32(operation_code);
        module.call(number, function_result, vec![i32_result, x])
    }

    fn make_binary(module: &mut Module, number: usize, operation_code: u32, first: V, bb: V) -> V {
        let f32t = module.float();
        let i32t = module.int(32);
        let fty = module.func_ty(f32t, vec![i32t, f32t, f32t]);
        let function_result = module.function("dx.op.binary.f32", fty, Some(Attr::ReadNone), false);
        let i32_result = module.i32(operation_code);
        module.call(number, function_result, vec![i32_result, first, bb])
    }

    #[test]
    fn sound_log_of_positive_lower_bound_is_proven_finite() {
        let mut module = Module::default();
        let block = module.new_block();
        let f32t = module.float();
        let pointer = module.global("in", f32t, 3);
        let x = module.load(block, pointer);
        let eps = module.f32(1e-6f32.to_bits());
        let clamped = make_binary(&mut module, block, 35, x, eps); // FMax(x, 1e-6)
        let lg_clamped = make_unary(&mut module, block, 23, clamped); // Log(max(x, 1e-6))
        let lg_raw = make_unary(&mut module, block, 23, x); // Log(x) — unbounded, may be -Inf/NaN

        // Always-ON sound taint check proves Log(max(x, 1e-6)) finite, while Log(x) stays tainted.
        assert!(!module.may_produce_nonfinite(lg_clamped, 64, None));
        assert!(module.may_produce_nonfinite(lg_raw, 64, None));
        // Fast taint check agrees.
        assert!(!module.may_be_non_finite_fast(lg_clamped, 3, None));
        assert!(module.may_be_non_finite_fast(lg_raw, 3, None));
    }

    #[test]
    fn class_cone_mul_preserves_legacy_mul_guard_feeding_is_special_float() {
        let mut this_shader = crate::emit::shader::Shader::new(false);
        let this_entry = this_shader.entry;
        let pointer = this_shader.m.global("in", this_shader.t.f32, 3);
        let [first, x, y, z] = std::array::from_fn(|_| this_shader.m.load(this_entry, pointer));
        let zero = this_shader.m.f32(0);

        // Guarded legacy mul #1 feeds dx.op.isSpecialFloat.f32 -> MUST be protected!
        let m1 = this_shader.m.bin(this_entry, Bin::Mul, first, x);
        let c1 = this_shader.m.cmp(this_entry, pred::OEQ, first, zero);
        let g1 = this_shader.m.select(this_entry, c1, zero, m1);
        this_shader.m.mark_legacy_mul_guard(g1);
        let chk = this_shader.op(
            this_entry,
            "isSpecialFloat.f32",
            Attr::ReadNone,
            this_shader.t.i1,
            10,
            &[g1],
        );

        // Guarded legacy mul #2 does NOT feed any class check -> MUST be simplified under fast mode!
        let running_sum = this_shader.m.bin(this_entry, Bin::Add, y, z);
        let m2 = this_shader.m.bin(this_entry, Bin::Mul, running_sum, z);
        let c2 = this_shader.m.cmp(this_entry, pred::OEQ, running_sum, zero);
        let g2 = this_shader.m.select(this_entry, c2, zero, m2);
        this_shader.m.mark_legacy_mul_guard(g2);

        let retained = this_shader.m.select(this_entry, chk, g1, g2);
        let zero_i32 = this_shader.m.i32(0);
        let col0 = this_shader.m.i8(0);
        this_shader.op(
            this_entry,
            "storeOutput.f32",
            Attr::NoUnwind,
            this_shader.t.void,
            5,
            &[zero_i32, zero_i32, col0, retained],
        );
        this_shader.m.terminate(this_entry, Term::Ret);

        let cone = this_shader.m.class_check_cone();
        let V::Inst(instruction) = g1 else {
            unreachable!()
        };
        let V::Inst(i2) = g2 else { unreachable!() };
        assert!(
            cone[instruction as usize],
            "g1 must be inside class_check_cone"
        );
        assert!(!cone[i2 as usize], "g2 must be outside class_check_cone");

        let (modified, simplified) = with_flm3_fast(true, || {
            this_shader.m.simplify_legacy_mul_guards(false, false)
        });
        assert!(modified);
        let V::Inst(mi1) = m1 else { unreachable!() };
        let V::Inst(mi2) = m2 else { unreachable!() };
        assert!(
            !simplified[mi1 as usize],
            "protected class-cone legacy_mul must NOT be stripped"
        );
        assert!(
            simplified[mi2 as usize],
            "unprotected legacy_mul outside cone must be stripped"
        );
    }

    #[test]
    fn fast_fp_and_flm3_fast_policy_defaults_nvidia_on_amd_off() {
        assert_eq!(parse_fast_fp_mode(None, false), FastFpMode::Full);
        assert_eq!(parse_fast_fp_mode(None, true), FastFpMode::Off);
        assert_eq!(parse_fast_fp_mode(Some("0"), false), FastFpMode::Off);
        assert_eq!(parse_fast_fp_mode(Some("off"), false), FastFpMode::Off);
        assert_eq!(parse_fast_fp_mode(Some("safe"), false), FastFpMode::Safe);
        assert_eq!(parse_fast_fp_mode(Some("safe"), true), FastFpMode::Safe);
        assert_eq!(parse_fast_fp_mode(Some("1"), true), FastFpMode::Full);
        assert_eq!(parse_fast_fp_mode(Some("full"), true), FastFpMode::Full);

        assert!(parse_flm3_fast(None, false));
        assert!(!parse_flm3_fast(None, true));
        assert!(!parse_flm3_fast(Some("0"), false));
        assert!(!parse_flm3_fast(Some("off"), false));
        assert!(parse_flm3_fast(Some("1"), true));
        assert!(parse_flm3_fast(Some("on"), true));
    }

    #[test]
    fn fuse_fmad_candidates_forgets_the_hint_of_a_fused_add() {
        let mut this_shader = crate::emit::shader::Shader::new(false);
        let this_entry = this_shader.entry;
        let pointer = this_shader.m.global("in", this_shader.t.f32, 3);
        let [first, x, accumulated] =
            std::array::from_fn(|_| this_shader.m.load(this_entry, pointer));
        let prod = this_shader.m.bin(this_entry, Bin::Mul, first, x);
        let running_sum = this_shader.m.bin(this_entry, Bin::Add, prod, accumulated);
        this_shader.m.mark_fmad_candidate(running_sum);
        let (zero, column) = (this_shader.m.i32(0), this_shader.m.i8(0));
        this_shader.op(
            this_entry,
            "storeOutput.f32",
            Attr::NoUnwind,
            this_shader.t.void,
            5,
            &[zero, zero, column, running_sum],
        );
        this_shader.m.terminate(this_entry, Term::Ret);
        let V::Inst(prod_id) = prod else {
            unreachable!()
        };
        let mut simplified = vec![false; this_shader.m.insts.len()];
        simplified[prod_id as usize] = true;
        assert_eq!(this_shader.m.verify(), Ok(()));

        assert!(this_shader.m.fuse_fmad_candidates(&simplified));
        assert!(this_shader.m.fmad_candidates.is_empty());
        assert_eq!(this_shader.m.verify(), Ok(()));
    }
}
