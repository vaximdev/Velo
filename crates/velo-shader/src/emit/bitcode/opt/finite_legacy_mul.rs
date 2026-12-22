//! `W14-FINITE-LEGACY-MUL` (`LEGACY_MUL=data` + `deccb2f` guard + hardened `f16` & `-0.0` safety,
//! cache tag `(8, 66)`):
//! Eliminates or narrows `v_mul_legacy_f32` / `v_mac_legacy_f32` / `v_mad_legacy_f32` zero-guards
//! (`select(a == 0 || b == 0, +0.0, a * b)`) using a finite-data fixpoint with `deccb2f`
//! integer exponent-mask guards, hardened `f16` exponent/overflow guards, and a backward
//! `-0.0f` sign-insensitivity proof so bit-exact `0`-ULP (`bv_eq_f32`) holds for all finite data.

use super::*;
use crate::emit;

/// Exponent bits of an IEEE-754 `f32` (`bits 30..23`).
const F32_EXP_MASK: u64 = 0x7F80_0000;
/// Exponent bits of an IEEE-754 `f16` in the low 16 bits (`bits 14..10`).
const F16_EXP_MASK: u64 = 0x7C00;

/// Monotone power-of-two exponent upper bound lattice (`-127..=127`, `128 = Unbounded`).
const EXP_BOT: i16 = -128;
const EXP_MIN: i16 = -127;
const EXP_MAX_FINITE: i16 = 127;
const EXP_UNBOUNDED: i16 = 128;

/// Exact integer power-of-two ceiling `e` such that `|k| <= 2^e` (`128` if non-finite or `> 2^127`).
fn exact_pow2_ceil_i16(amount: f32) -> i16 {
    if !amount.is_finite() {
        return EXP_UNBOUNDED;
    }
    let abs_bits = amount.to_bits() & 0x7FFF_FFFF;
    if abs_bits == 0 {
        return EXP_MIN;
    }
    let exp = ((abs_bits >> 23) as i32) - 127;
    if exp < -126 {
        return -126;
    }
    let mant = abs_bits & 0x007F_FFFF;
    let ce = exp + i32::from(mant != 0);
    if ce > i32::from(EXP_MAX_FINITE) {
        EXP_UNBOUNDED
    } else {
        ce as i16
    }
}

/// Whether `dx.op` `code` reads finite data from constant buffers, buffers, or textures.
fn reads_data(code: u64) -> bool {
    matches!(code, 59 | 60..=66 | 68 | 73 | 74 | 139)
}

#[derive(Clone, Copy)]
struct FiniteState {
    /// `true` if the value may be `NaN` or `±Inf` as an `f32` (`(bits & 0x7F80_0000) == 0x7F80_0000`).
    nf_f32: bool,
    /// `true` if the value's low 16 bits may be `NaN` or `±Inf` as an `f16` (`(bits & 0x7C00) == 0x7C00`).
    nf_f16: bool,
}

impl FiniteState {
    const BOTH_FINITE: Self = Self {
        nf_f32: false,
        nf_f16: false,
    };
    const BOTH_BAD: Self = Self {
        nf_f32: true,
        nf_f16: true,
    };
}

/// Exact power-of-two ceiling exponent `e` such that `|k| <= 2^e` for finite `f32` `k`,
/// avoiding `f32::log2()` rounding error at exact powers of two.
fn exact_pow2_ceil(amount: f32) -> f32 {
    let abs_bits = amount.to_bits() & 0x7FFF_FFFF;
    if abs_bits == 0 {
        return -126.0;
    }
    let exp = ((abs_bits >> 23) as i32) - 127;
    if exp < -126 {
        return -126.0;
    }
    let mant = abs_bits & 0x007F_FFFF;
    (exp + i32::from(mant != 0)) as f32
}

/// Exact power-of-two floor exponent `e` such that `|k| >= 2^e` for normal finite `f32` `k`
/// (`|k| >= f32::MIN_POSITIVE`).
fn exact_pow2_floor(amount: f32) -> f32 {
    let abs_bits = amount.to_bits() & 0x7FFF_FFFF;
    (((abs_bits >> 23) as i32) - 127) as f32
}

impl Module {
    fn flm_is_float_ty(&self, ty: Ty) -> bool {
        matches!(self.types.get(ty.0 as usize), Some(TypeDef::Float))
    }

    fn flm_is_half_ty(&self, ty: Ty) -> bool {
        matches!(self.types.get(ty.0 as usize), Some(TypeDef::Half))
    }

    fn flm_float_bits_k(&self, v: V) -> Option<u32> {
        let mut current = v;
        for _ in 0..4 {
            match current {
                V::Const(i) => {
                    let (cty, cval) = self.consts.get(i as usize)?;
                    return match (self.types.get(cty.0 as usize), cval) {
                        (Some(TypeDef::Float), Const::Float(bit_pattern)) => Some(*bit_pattern),
                        (Some(TypeDef::Int(32)), Const::Int(bit_pattern)) => {
                            Some(*bit_pattern as u32)
                        }
                        _ => None,
                    };
                }
                V::Inst(instruction) => match self.insts[instruction as usize].op {
                    Op::Cast(Cast::Bitcast, nested) => current = nested,
                    _ => return None,
                },
                _ => return None,
            }
        }
        None
    }

    fn flm_float_k(&self, v: V) -> Option<f32> {
        self.flm_float_bits_k(v).map(f32::from_bits)
    }

    fn flm_const_finite_f32(&self, v: V) -> bool {
        if let V::Const(i) = v
            && self
                .consts
                .get(i as usize)
                .is_some_and(|(type_id, _)| self.flm_is_half_ty(*type_id))
        {
            return false;
        }
        if let Some(bit_pattern) = self.flm_float_bits_k(v) {
            return (bit_pattern as u64 & F32_EXP_MASK) != F32_EXP_MASK;
        }
        self.int_k(v)
            .is_some_and(|(bit_pattern, x)| bit_pattern != 32 || (x & F32_EXP_MASK) != F32_EXP_MASK)
    }

    fn flm_const_finite_f16(&self, v: V) -> bool {
        if let V::Const(i) = v
            && self
                .consts
                .get(i as usize)
                .is_some_and(|(type_id, _)| self.flm_is_half_ty(*type_id))
        {
            return false;
        }
        if let Some((_, x)) = self.int_k(v) {
            return (x & F16_EXP_MASK) != F16_EXP_MASK;
        }
        if let Some(bit_pattern) = self.flm_float_bits_k(v) {
            return (bit_pattern as u64 & F16_EXP_MASK) != F16_EXP_MASK;
        }
        false
    }

    fn flm_finite_f32(&self, v: V, finite_states: &[FiniteState]) -> bool {
        match v {
            V::Inst(instruction) => !finite_states
                .get(instruction as usize)
                .is_none_or(|finite_state| finite_state.nf_f32),
            V::Const(_) => self.flm_const_finite_f32(v),
            _ => false,
        }
    }

    fn flm_finite_f16(&self, v: V, finite_states: &[FiniteState]) -> bool {
        match v {
            V::Inst(instruction) => !finite_states
                .get(instruction as usize)
                .is_none_or(|finite_state| finite_state.nf_f16),
            V::Const(_) => self.flm_const_finite_f16(v),
            _ => false,
        }
    }

    /// Returns a power-of-two exponent `e` (`< 126.0`, so `2^e <= 2^125 < f32::MAX`) such that
    /// `|v| <= 2^e` with zero IEEE-754 overflow possible.
    /// When `st` is `None`, bounds hold unconditionally for arbitrary inputs (including `NaN`/`±Inf`).
    /// When `st` is `Some(st)`, bounds additionally leverage already-proven finite operands
    /// (e.g. `legacyF16ToF32` `<= 2^16`, `FpExt(half)` `<= 2^16`, `cos/sin/frc(finite)` `<= 2^0`,
    /// `sqrt/log/rsqrt` of finite domain-safe inputs), remaining strictly monotone in `st`.
    fn flm_bounded_in(
        &self,
        v: V,
        depth: u32,
        joins: bool,
        finite_states: Option<&[FiniteState]>,
    ) -> Option<f32> {
        if let Some(k) = self.flm_float_k(v) {
            return k.is_finite().then(|| exact_pow2_ceil(k));
        }
        let V::Inst(instruction) = v else { return None };
        let depth = depth.checked_sub(1)?;
        let of = |x: V| self.flm_bounded_in(x, depth, joins, finite_states);
        if joins && !self.flm_is_float_ty(self.type_of(v)) {
            return match &self.insts[instruction as usize].op {
                Op::Phi(inc) if !inc.is_empty() => {
                    let mut most = f32::MIN;
                    for &(item, _) in inc {
                        most = most.max(of(item)?);
                    }
                    Some(most)
                }
                Op::Cast(Cast::Bitcast, x) if self.flm_is_float_ty(self.type_of(*x)) => of(*x),
                Op::Select(_, left, right) => Some(of(*left)?.max(of(*right)?)),
                _ => None,
            };
        }
        if joins {
            match &self.insts[instruction as usize].op {
                Op::Phi(inc) if !inc.is_empty() => {
                    let mut most = f32::MIN;
                    for &(item, _) in inc {
                        most = most.max(of(item)?);
                    }
                    return Some(most);
                }
                Op::Cast(Cast::Bitcast, x) => {
                    if let Some(second) = of(*x) {
                        return Some(second);
                    }
                }
                _ => {}
            }
        }
        let retained = |amount: f32| (amount < 126.0).then_some(amount);
        match &self.insts[instruction as usize].op {
            Op::Cast(Cast::UiToFp | Cast::SiToFp, source) => {
                self.int_bits(self.type_of(*source)).map(|item| item as f32)
            }
            Op::Cast(Cast::FpExt, x)
                if self.flm_is_half_ty(self.type_of(*x))
                    && finite_states.is_some_and(|this_finite_states| {
                        self.flm_finite_f16(*x, this_finite_states)
                    }) =>
            {
                Some(16.0)
            }
            Op::Cast(Cast::Bitcast, x) => match *x {
                V::Inst(this_instruction) => match self.insts[this_instruction as usize].op {
                    Op::Cast(Cast::Bitcast, y) if self.type_of(y) == self.type_of(v) => of(y),
                    _ => None,
                },
                _ => None,
            },
            Op::Bin(Bin::Mul, left, right, _) if self.flm_is_float_ty(self.type_of(v)) => {
                retained(of(*left)? + of(*right)?)
            }
            Op::Bin(Bin::Add | Bin::Sub, left, right, _)
                if self.flm_is_float_ty(self.type_of(v)) =>
            {
                retained(of(*left)?.max(of(*right)?) + 1.0)
            }
            Op::Bin(Bin::SDiv | Bin::UDiv, left, right, _)
                if self.flm_is_float_ty(self.type_of(v)) =>
            {
                let ea = of(*left)?;
                let eb = if let Some(k) = self.flm_float_k(*right) {
                    if k.is_finite() && k.abs() >= f32::MIN_POSITIVE {
                        exact_pow2_floor(k)
                    } else {
                        return None;
                    }
                } else if let Some(this_finite_states) = finite_states
                    && let Some(fl) = self.flm_floor(*right, this_finite_states)
                    && fl >= f32::MIN_POSITIVE
                {
                    exact_pow2_floor(fl)
                } else {
                    return None;
                };
                retained(ea - eb)
            }
            Op::Select(_, left, right) => Some(of(*left)?.max(of(*right)?)),
            Op::Call(_, arguments) => {
                let (_, code) = self.int_k(*arguments.first()?)?;
                match (code, &arguments[1..]) {
                    (7, [_]) => Some(0.0),
                    (6, [x]) => of(*x),
                    (117 | 118 | 122 | 123, [x, ..]) => of(*x),
                    (22 | 12 | 13, [x]) => {
                        if of(*x).is_some()
                            || finite_states.is_some_and(|this_finite_states| {
                                self.flm_finite_f32(*x, this_finite_states)
                            })
                        {
                            Some(0.0)
                        } else {
                            None
                        }
                    }
                    (24, [x]) => {
                        let this_finite_states = finite_states?;
                        if !self.flm_finite_f32(*x, this_finite_states)
                            || !self
                                .flm_floor(*x, this_finite_states)
                                .is_some_and(|value| value >= 0.0)
                        {
                            return None;
                        }
                        Some(of(*x).map_or(64.0, |value| (value * 0.5).ceil().max(0.0)))
                    }
                    (23, [x]) => {
                        let this_finite_states = finite_states?;
                        (self.flm_finite_f32(*x, this_finite_states)
                            && self
                                .flm_floor(*x, this_finite_states)
                                .is_some_and(|value| value >= f32::MIN_POSITIVE))
                        .then_some(7.0)
                    }
                    (25, [x]) => {
                        let this_finite_states = finite_states?;
                        (self.flm_finite_f32(*x, this_finite_states)
                            && self
                                .flm_floor(*x, this_finite_states)
                                .is_some_and(|value| value >= f32::MIN_POSITIVE))
                        .then_some(63.0)
                    }
                    (131, [x]) => finite_states
                        .is_some_and(|this_finite_states| {
                            self.flm_finite_f16(*x, this_finite_states)
                        })
                        .then_some(16.0),
                    // Rounding to integer: for |x| <= 2^e, |round(x)| <= 2^max(e, 0) (never e+1 for e<0!).
                    (26..=29, [x]) => retained(of(*x)?.max(0.0)),
                    (35 | 36, [left, right]) => match (of(*left), of(*right)) {
                        (Some(x), Some(y)) => Some(x.max(y)),
                        _ => {
                            let another = if code == 35 { 36 } else { 35 };
                            let (nested, k) = if self.flm_float_k(*right).is_some() {
                                (*left, *right)
                            } else {
                                (*right, *left)
                            };
                            let kb = self.flm_float_k(k).and_then(|_| of(k))?;
                            let V::Inst(this_instruction) = nested else {
                                return None;
                            };
                            let Op::Call(_, iargs) = &self.insts[this_instruction as usize].op
                            else {
                                return None;
                            };
                            let (_, icode) = self.int_k(*iargs.first()?)?;
                            if icode != another {
                                return None;
                            }
                            let low = iargs[1..]
                                .iter()
                                .find(|iarg| self.flm_float_k(**iarg).is_some())?;
                            Some(kb.max(of(*low)?))
                        }
                    },
                    (46, [left, right, c]) => {
                        retained((of(*left)? + of(*right)?).max(of(*c)?) + 1.0)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn flm_strip(&self, mut v: V) -> V {
        while let V::Inst(instruction) = v {
            match self.insts[instruction as usize].op {
                Op::Cast(Cast::Bitcast, x) => v = x,
                _ => break,
            }
        }
        v
    }

    fn flm_is_loaded_data(&self, v: V) -> bool {
        let V::Inst(instruction) = self.flm_strip(v) else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Extract(source, _) => match *source {
                V::Inst(j) => matches!(
                    &self.insts[j as usize].op,
                    Op::Call(_, args)
                        if args
                            .first()
                            .and_then(|a| self.int_k(*a))
                            .is_some_and(|(_, code)| reads_data(code))
                ),
                _ => false,
            },
            Op::Call(_, arguments) => arguments
                .first()
                .and_then(|argument| self.int_k(*argument))
                .is_some_and(|(_, code)| matches!(code, 4 | 137)),
            _ => false,
        }
    }

    fn flm_floor(&self, v: V, finite_states: &[FiniteState]) -> Option<f32> {
        self.flm_floor_in(v, finite_states, 12)
    }

    fn flm_floor_in(&self, v: V, finite_states: &[FiniteState], depth: u32) -> Option<f32> {
        // Under DXIL SM 6.6 FTZ, subnormal constants and subnormal intermediate sums flush to 0.0.
        let ftz = |x: f32| if x.abs() < f32::MIN_POSITIVE { 0.0 } else { x };
        if let Some(k) = self.flm_float_k(v) {
            return k.is_finite().then(|| ftz(k));
        }
        let depth = depth.checked_sub(1)?;
        let V::Inst(instruction) = v else { return None };
        let fin = |x: V| self.flm_finite_f32(x, finite_states);
        match &self.insts[instruction as usize].op {
            Op::Cast(Cast::Bitcast, x) => self.flm_floor_in(*x, finite_states, depth),
            Op::Bin(Bin::Mul, left, right, _)
                if self.flm_is_float_ty(self.insts[instruction as usize].ty)
                    && self.flm_strip(*left) == self.flm_strip(*right) =>
            {
                fin(*left).then_some(0.0)
            }
            Op::Bin(Bin::Add, left, right, _)
                if self.flm_is_float_ty(self.insts[instruction as usize].ty) =>
            {
                let fa = ftz(self.flm_floor_in(*left, finite_states, depth)?);
                let fb = ftz(self.flm_floor_in(*right, finite_states, depth)?);
                let running_sum = ftz(fa + fb);
                running_sum.is_finite().then_some(running_sum)
            }
            Op::Call(_, arguments) => {
                let (_, code) = self.int_k(*arguments.first()?)?;
                match (code, &arguments[1..]) {
                    (35, [left, right]) => {
                        let (k, x) = match (self.flm_float_k(*left), self.flm_float_k(*right)) {
                            (Some(k), _) => (k, *right),
                            (_, Some(k)) => (k, *left),
                            _ => return None,
                        };
                        (k.is_finite() && fin(x)).then(|| ftz(k))
                    }
                    (6 | 7, [x]) => fin(*x).then_some(0.0),
                    (46, [left, right, c]) if self.flm_strip(*left) == self.flm_strip(*right) => {
                        let fc = ftz(self.flm_floor_in(*c, finite_states, depth)?);
                        (fin(*left) && fc >= 0.0).then_some(fc)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn flm_eval_nonfinite(&self, number: usize, finite_states: &[FiniteState]) -> FiniteState {
        let instruction = &self.insts[number];
        let is_float = self.flm_is_float_ty(instruction.ty);
        let bad32 = |x: V| !self.flm_finite_f32(x, finite_states);
        let bad16 = |x: V| !self.flm_finite_f16(x, finite_states);

        match &instruction.op {
            Op::Cast(Cast::Bitcast, x) => FiniteState {
                nf_f32: bad32(*x),
                nf_f16: bad16(*x),
            },
            Op::Cast(Cast::UiToFp | Cast::SiToFp, _) => FiniteState {
                nf_f32: false,
                nf_f16: true,
            },
            Op::Cast(Cast::FpToUi | Cast::FpToSi, _) => FiniteState::BOTH_BAD,
            Op::Cast(Cast::SExt, x) => {
                // Sign extension of a negative i16 sets bits 31..16 to 0xFFFF (all-1s f32 exp).
                let source_bits = self.int_bits(self.type_of(*x)).unwrap_or(0);
                FiniteState {
                    nf_f32: true,
                    nf_f16: if source_bits >= 16 { bad16(*x) } else { true },
                }
            }
            Op::Cast(Cast::ZExt, x) => {
                let source_bits = self.int_bits(self.type_of(*x)).unwrap_or(0);
                FiniteState {
                    nf_f32: source_bits > 16,
                    nf_f16: if source_bits <= 10 {
                        false
                    } else if source_bits >= 16 {
                        bad16(*x)
                    } else {
                        true
                    },
                }
            }
            Op::Cast(Cast::Trunc, x) => {
                let target_bits = self.int_bits(instruction.ty).unwrap_or(0);
                FiniteState {
                    nf_f32: true,
                    nf_f16: if target_bits >= 16 { bad16(*x) } else { true },
                }
            }
            Op::Cast(Cast::FpTrunc, x) => {
                if self.flm_is_half_ty(instruction.ty) {
                    FiniteState {
                        nf_f32: true,
                        nf_f16: !self
                            .flm_bounded_in(*x, 12, true, Some(finite_states))
                            .is_some_and(|value| value <= 15.0),
                    }
                } else {
                    FiniteState::BOTH_BAD
                }
            }
            Op::Cast(Cast::FpExt, x) => {
                if self.flm_is_half_ty(self.type_of(*x)) {
                    FiniteState {
                        nf_f32: bad16(*x),
                        nf_f16: true,
                    }
                } else {
                    FiniteState::BOTH_BAD
                }
            }
            Op::Bin(Bin::SDiv | Bin::UDiv, left, right, _) if is_float => {
                // Division cannot overflow when |divisor| >= 1.0, or when numerator/divisor
                // exponent difference is proven strictly below f32::MAX (< 2^126).
                let div_ge_one = self
                    .flm_float_k(*right)
                    .is_some_and(|value| value.is_finite() && value.abs() >= 1.0)
                    || self
                        .flm_floor(*right, finite_states)
                        .is_some_and(|value| value >= 1.0);
                let div_nonzero = div_ge_one
                    || self
                        .flm_float_k(*right)
                        .is_some_and(|value| value.is_finite() && value.abs() >= f32::MIN_POSITIVE)
                    || self
                        .flm_floor(*right, finite_states)
                        .is_some_and(|value| value >= f32::MIN_POSITIVE);
                let no_overflow = div_ge_one
                    || (div_nonzero
                        && self
                            .flm_bounded_in(V::Inst(number as u32), 12, true, Some(finite_states))
                            .is_some());
                FiniteState {
                    nf_f32: bad32(*left) || !no_overflow,
                    nf_f16: true,
                }
            }
            Op::Bin(Bin::Add | Bin::Sub, left, right, _) if is_float => {
                let no_overflow = self
                    .flm_bounded_in(V::Inst(number as u32), 12, true, Some(finite_states))
                    .is_some();
                FiniteState {
                    nf_f32: bad32(*left) || bad32(*right) || !no_overflow,
                    nf_f16: true,
                }
            }
            Op::Bin(Bin::Mul, left, right, _) if is_float => {
                // Product cannot overflow when both operands are bounded with sum of exponents
                // < 126, OR when either operand is proven |x| <= 1.0 (2^0) and both are finite.
                let no_overflow = self
                    .flm_bounded_in(V::Inst(number as u32), 12, true, Some(finite_states))
                    .is_some()
                    || self
                        .flm_bounded_in(*left, 12, true, Some(finite_states))
                        .is_some_and(|value| value <= 0.0)
                    || self
                        .flm_bounded_in(*right, 12, true, Some(finite_states))
                        .is_some_and(|value| value <= 0.0);
                FiniteState {
                    nf_f32: bad32(*left) || bad32(*right) || !no_overflow,
                    nf_f16: true,
                }
            }
            Op::Bin(_, _, _, _) if is_float => FiniteState::BOTH_BAD,
            // deccb2f integer bit-mask guard (hardened separately for f32 [30:23] and f16 [14:10]).
            Op::Bin(Bin::And, left, right, _) => {
                let ka = self.int_k(*left);
                let kb = self.int_k(*right);
                let nf_f32 = match (ka, kb) {
                    (_, Some((bit_pattern, k)))
                        if bit_pattern == 32 && (k & F32_EXP_MASK) != F32_EXP_MASK =>
                    {
                        false
                    }
                    (Some((bit_pattern, k)), _)
                        if bit_pattern == 32 && (k & F32_EXP_MASK) != F32_EXP_MASK =>
                    {
                        false
                    }
                    (_, Some(_)) => bad32(*left),
                    (Some(_), _) => bad32(*right),
                    _ => bad32(*left) && bad32(*right),
                };
                let nf_f16 = match (ka, kb) {
                    (_, Some((_, k))) if (k & F16_EXP_MASK) != F16_EXP_MASK => false,
                    (Some((_, k)), _) if (k & F16_EXP_MASK) != F16_EXP_MASK => false,
                    (_, Some(_)) => bad16(*left),
                    (Some(_), _) => bad16(*right),
                    _ => bad16(*left) && bad16(*right),
                };
                FiniteState { nf_f32, nf_f16 }
            }
            Op::Bin(Bin::Or | Bin::Xor, left, right, _) => {
                let ka = self.int_k(*left);
                let kb = self.int_k(*right);
                let nf_f32 = match (ka, kb) {
                    (_, Some((_, k))) if (k & F32_EXP_MASK) == 0 => bad32(*left),
                    (Some((_, k)), _) if (k & F32_EXP_MASK) == 0 => bad32(*right),
                    _ => true,
                };
                let nf_f16 = match (ka, kb) {
                    (_, Some((_, k))) if (k & F16_EXP_MASK) == 0 => bad16(*left),
                    (Some((_, k)), _) if (k & F16_EXP_MASK) == 0 => bad16(*right),
                    _ => true,
                };
                FiniteState { nf_f32, nf_f16 }
            }
            Op::Bin(Bin::LShr, left, right, _) => {
                // High f16 unpacked from a finite packed memory word (`loaded_i32 >> 16`).
                let high_f16_load = self.int_k(*right).is_some_and(|(_, k)| k == 16)
                    && self.flm_is_loaded_data(*left);
                FiniteState {
                    nf_f32: true,
                    nf_f16: !high_f16_load,
                }
            }
            Op::Bin(_, _, _, _) => FiniteState::BOTH_BAD,
            Op::Select(_, left, right) => FiniteState {
                nf_f32: bad32(*left) || bad32(*right),
                nf_f16: bad16(*left) || bad16(*right),
            },
            Op::Phi(inc) => FiniteState {
                nf_f32: inc.is_empty() || inc.iter().any(|&(item, _)| bad32(item)),
                nf_f16: inc.is_empty() || inc.iter().any(|&(item, _)| bad16(item)),
            },
            Op::Extract(source, _) => {
                let is_read = match *source {
                    V::Inst(j) => matches!(
                        &self.insts[j as usize].op,
                        Op::Call(_, args)
                            if args
                                .first()
                                .and_then(|a| self.int_k(*a))
                                .is_some_and(|(_, code)| reads_data(code))
                    ),
                    _ => false,
                };
                if is_read {
                    FiniteState::BOTH_FINITE
                } else {
                    FiniteState::BOTH_BAD
                }
            }
            Op::Call(_, arguments) => {
                let Some((_, code)) = arguments.first().and_then(|argument| self.int_k(*argument))
                else {
                    return FiniteState::BOTH_BAD;
                };
                match (code, &arguments[1..]) {
                    // Inputs and system values.
                    (4 | 137 | 89 | 90 | 91, _) => FiniteState::BOTH_FINITE,
                    // Wave/quad lane reads preserve finiteness of the read value.
                    (117 | 118 | 122 | 123, [x, ..]) => FiniteState {
                        nf_f32: bad32(*x),
                        nf_f16: bad16(*x),
                    },
                    // Saturate always yields a finite float in [0, 1].
                    (7, [_]) => FiniteState {
                        nf_f32: false,
                        nf_f16: true,
                    },
                    // Clamp between two finite constants is unconditionally finite.
                    (35 | 36, [_, _])
                        if self
                            .flm_bounded_in(V::Inst(number as u32), 2, false, None)
                            .is_some() =>
                    {
                        FiniteState {
                            nf_f32: false,
                            nf_f16: true,
                        }
                    }
                    // Abs, frac, roundings, cos, sin preserve finiteness (bounded or magnitude-preserving).
                    (6 | 22 | 26..=29 | 12 | 13, [x]) => FiniteState {
                        nf_f32: bad32(*x),
                        nf_f16: true,
                    },
                    (35 | 36, [left, right]) => FiniteState {
                        nf_f32: bad32(*left) || bad32(*right),
                        nf_f16: true,
                    },
                    // FMad can overflow on unbounded finite inputs -> require overflow-free bound.
                    (46, [left, right, c]) => FiniteState {
                        nf_f32: bad32(*left)
                            || bad32(*right)
                            || bad32(*c)
                            || self
                                .flm_bounded_in(
                                    V::Inst(number as u32),
                                    12,
                                    true,
                                    Some(finite_states),
                                )
                                .is_none(),
                        nf_f16: true,
                    },
                    // sqrt(x) finite iff x finite and x >= 0; log(x)/rsqrt(x) finite iff x finite and x >= MIN_POSITIVE.
                    (24, [x]) => FiniteState {
                        nf_f32: bad32(*x)
                            || !self
                                .flm_floor(*x, finite_states)
                                .is_some_and(|value| value >= 0.0),
                        nf_f16: true,
                    },
                    (23 | 25, [x]) => FiniteState {
                        nf_f32: bad32(*x)
                            || !self
                                .flm_floor(*x, finite_states)
                                .is_some_and(|value| value >= f32::MIN_POSITIVE),
                        nf_f16: true,
                    },
                    // Hardened f32 -> f16: finite f16 ONLY if |x| <= 2^15 = 32768 (< 65504 max f16).
                    (130, [x]) => FiniteState {
                        nf_f32: true,
                        nf_f16: !self
                            .flm_bounded_in(*x, 12, true, Some(finite_states))
                            .is_some_and(|exp| exp <= 15.0),
                    },
                    // Hardened f16 -> f32: finite f32 ONLY if low 16 bits have (bits & 0x7C00) != 0x7C00.
                    (131, [x]) => FiniteState {
                        nf_f32: bad16(*x),
                        nf_f16: true,
                    },
                    _ => FiniteState::BOTH_BAD,
                }
            }
            _ => FiniteState::BOTH_BAD,
        }
    }

    fn exp_hi_of_val(&self, v: V, exp_high: &[i16]) -> i16 {
        if let Some(k) = self.flm_float_k(v) {
            return exact_pow2_ceil_i16(k);
        }
        match v {
            V::Inst(instruction) => exp_high[instruction as usize],
            _ => EXP_UNBOUNDED,
        }
    }

    fn eval_exp_hi_inst(
        &self,
        number: usize,
        exp_high: &[i16],
        finite_states: &[FiniteState],
    ) -> i16 {
        let is_float = self.flm_is_float_ty(self.insts[number].ty);
        let get = |v: V| self.exp_hi_of_val(v, exp_high);
        let join = |this_number: i16, inner_number: i16| -> i16 {
            if this_number == EXP_UNBOUNDED || inner_number == EXP_UNBOUNDED {
                EXP_UNBOUNDED
            } else {
                this_number.max(inner_number)
            }
        };
        let clamp_e = |this_number: i32| -> i16 {
            if this_number > i32::from(EXP_MAX_FINITE) {
                EXP_UNBOUNDED
            } else if this_number < i32::from(EXP_MIN) {
                EXP_MIN
            } else {
                this_number as i16
            }
        };
        match &self.insts[number].op {
            Op::Cast(Cast::UiToFp | Cast::SiToFp, source) => self
                .int_bits(self.type_of(*source))
                .map_or(EXP_UNBOUNDED, |value| (value as i16).min(EXP_MAX_FINITE)),
            Op::Cast(Cast::FpExt, x)
                if self.flm_is_half_ty(self.type_of(*x))
                    && self.flm_finite_f16(*x, finite_states) =>
            {
                16
            }
            Op::Cast(Cast::Bitcast, x) => {
                if self.flm_is_float_ty(self.type_of(*x)) || is_float {
                    get(*x)
                } else {
                    EXP_UNBOUNDED
                }
            }
            Op::Select(_, left, right) => join(get(*left), get(*right)),
            Op::Phi(inc) => {
                if inc.is_empty() {
                    return EXP_UNBOUNDED;
                }
                let mut best = EXP_BOT;
                for &(item, _) in inc {
                    let ex = get(item);
                    if ex == EXP_BOT {
                        continue;
                    }
                    if ex == EXP_UNBOUNDED {
                        return EXP_UNBOUNDED;
                    }
                    best = best.max(ex);
                }
                best
            }
            Op::Bin(Bin::Add | Bin::Sub, left, right, _) if is_float => {
                let (ea, eb) = (get(*left), get(*right));
                if ea == EXP_BOT || eb == EXP_BOT {
                    return EXP_BOT;
                }
                if ea == EXP_UNBOUNDED || eb == EXP_UNBOUNDED {
                    return EXP_UNBOUNDED;
                }
                clamp_e(i32::from(ea.max(eb)) + 1)
            }
            Op::Bin(Bin::Mul, left, right, _) if is_float => {
                let (ea, eb) = (get(*left), get(*right));
                if ea == EXP_BOT || eb == EXP_BOT {
                    return EXP_BOT;
                }
                if ea == EXP_UNBOUNDED || eb == EXP_UNBOUNDED {
                    return EXP_UNBOUNDED;
                }
                clamp_e(i32::from(ea) + i32::from(eb))
            }
            Op::Bin(Bin::SDiv | Bin::UDiv, left, right, _) if is_float => {
                let ea = get(*left);
                if ea == EXP_BOT {
                    return EXP_BOT;
                }
                if ea == EXP_UNBOUNDED {
                    return EXP_UNBOUNDED;
                }
                let eb = if let Some(k) = self.flm_float_k(*right) {
                    if k.is_finite() && k.abs() >= f32::MIN_POSITIVE {
                        exact_pow2_floor(k) as i32
                    } else {
                        return EXP_UNBOUNDED;
                    }
                } else if let Some(fl) = self.flm_floor(*right, finite_states)
                    && fl >= f32::MIN_POSITIVE
                {
                    exact_pow2_floor(fl) as i32
                } else {
                    return EXP_UNBOUNDED;
                };
                clamp_e(i32::from(ea) - eb)
            }
            Op::Call(_, arguments) => {
                let Some((_, code)) = arguments.first().and_then(|argument| self.int_k(*argument))
                else {
                    return EXP_UNBOUNDED;
                };
                match (code, &arguments[1..]) {
                    (7, [_]) => 0,                               // Saturate -> [0, 1] => <= 2^0
                    (6, [x]) => get(*x),                         // FAbs
                    (117 | 118 | 122 | 123, [x, ..]) => get(*x), // Wave/Quad lane read
                    (12 | 13 | 22, [x]) => {
                        // Cos, Sin, Frac -> [-1, 1] when finite
                        let ex = get(*x);
                        if ex == EXP_BOT {
                            EXP_BOT
                        } else if ex < EXP_UNBOUNDED || self.flm_finite_f32(*x, finite_states) {
                            0
                        } else {
                            EXP_UNBOUNDED
                        }
                    }
                    (24, [x]) => {
                        if !self.flm_finite_f32(*x, finite_states)
                            || !self
                                .flm_floor(*x, finite_states)
                                .is_some_and(|value| value >= 0.0)
                        {
                            EXP_UNBOUNDED
                        } else {
                            let ex = get(*x);
                            if ex == EXP_BOT {
                                EXP_BOT
                            } else if ex < EXP_UNBOUNDED {
                                ((i32::from(ex) + 1) >> 1).max(0) as i16
                            } else {
                                64
                            }
                        }
                    }
                    (23, [x]) => {
                        if self.flm_finite_f32(*x, finite_states)
                            && self
                                .flm_floor(*x, finite_states)
                                .is_some_and(|value| value >= f32::MIN_POSITIVE)
                        {
                            7
                        } else {
                            EXP_UNBOUNDED
                        }
                    }
                    (25, [x]) => {
                        if self.flm_finite_f32(*x, finite_states)
                            && self
                                .flm_floor(*x, finite_states)
                                .is_some_and(|value| value >= f32::MIN_POSITIVE)
                        {
                            63
                        } else {
                            EXP_UNBOUNDED
                        }
                    }
                    (131, [x]) => {
                        if self.flm_finite_f16(*x, finite_states) {
                            16
                        } else {
                            EXP_UNBOUNDED
                        }
                    }
                    (26..=29, [x]) => {
                        let ex = get(*x);
                        if ex == EXP_BOT {
                            EXP_BOT
                        } else if ex == EXP_UNBOUNDED {
                            EXP_UNBOUNDED
                        } else {
                            ex.max(0)
                        }
                    }
                    (35 | 36, [left, right]) => {
                        let (ea, eb) = (get(*left), get(*right));
                        if ea < EXP_UNBOUNDED && eb < EXP_UNBOUNDED {
                            join(ea, eb)
                        } else {
                            // Clamp pair FMin(FMax(x, lo), hi) or FMax(FMin(x, hi), lo)
                            let another = if code == 35 { 36 } else { 35 };
                            let (nested, k) = if self.flm_float_k(*right).is_some() {
                                (*left, *right)
                            } else {
                                (*right, *left)
                            };
                            let Some(kf) = self.flm_float_k(k) else {
                                return EXP_UNBOUNDED;
                            };
                            let kb = exact_pow2_ceil_i16(kf);
                            if kb == EXP_UNBOUNDED {
                                return EXP_UNBOUNDED;
                            }
                            let V::Inst(instruction) = nested else {
                                return EXP_UNBOUNDED;
                            };
                            let Op::Call(_, iargs) = &self.insts[instruction as usize].op else {
                                return EXP_UNBOUNDED;
                            };
                            let Some((_, icode)) = iargs.first().and_then(|iarg| self.int_k(*iarg))
                            else {
                                return EXP_UNBOUNDED;
                            };
                            if icode != another {
                                return EXP_UNBOUNDED;
                            }
                            let Some(low) = iargs[1..]
                                .iter()
                                .find(|iarg| self.flm_float_k(**iarg).is_some())
                            else {
                                return EXP_UNBOUNDED;
                            };
                            let Some(lf) = self.flm_float_k(*low) else {
                                return EXP_UNBOUNDED;
                            };
                            let lb = exact_pow2_ceil_i16(lf);
                            join(kb, lb)
                        }
                    }
                    (46, [left, right, c]) => {
                        let (ea, eb, ec) = (get(*left), get(*right), get(*c));
                        if ea == EXP_BOT || eb == EXP_BOT || ec == EXP_BOT {
                            EXP_BOT
                        } else if ea == EXP_UNBOUNDED || eb == EXP_UNBOUNDED || ec == EXP_UNBOUNDED
                        {
                            EXP_UNBOUNDED
                        } else {
                            let prod = i32::from(ea) + i32::from(eb);
                            clamp_e(prod.max(i32::from(ec)) + 1)
                        }
                    }
                    (54 | 55 | 56, dot_arguments)
                        if dot_arguments.len() % 2 == 0 && !dot_arguments.is_empty() =>
                    {
                        let half = dot_arguments.len() / 2;
                        let mut maximum_prod = i32::from(EXP_MIN);
                        for index in 0..half {
                            let (ea, eb) =
                                (get(dot_arguments[index]), get(dot_arguments[index + half]));
                            if ea == EXP_BOT || eb == EXP_BOT {
                                return EXP_BOT;
                            }
                            if ea == EXP_UNBOUNDED || eb == EXP_UNBOUNDED {
                                return EXP_UNBOUNDED;
                            }
                            maximum_prod = maximum_prod.max(i32::from(ea) + i32::from(eb));
                        }
                        clamp_e(maximum_prod + 2)
                    }
                    _ => EXP_UNBOUNDED,
                }
            }
            _ => EXP_UNBOUNDED,
        }
    }

    /// Monotone power-of-two exponent upper-bound fixpoint (`-127..=127`, `128 = Unbounded`)
    /// with loop-PHI widening after 2 increases. Guarantees termination and mathematically
    /// eliminates unbounded loop / `1e15 * 1e15 * 1e15 * 0.0` overflow counterexamples.
    fn compute_exp_hi(&self, finite_states: &[FiniteState]) -> Vec<i16> {
        let instruction_count = self.insts.len();
        let mut exp_high = vec![EXP_BOT; instruction_count];
        let mut phi_bumps = vec![0u8; instruction_count];
        let order = self.dominator_tree().order;
        let number_phis: usize = order
            .iter()
            .map(|&this_order| self.blocks[this_order].phis.len())
            .sum();
        // P1 fix: each PHI increases at most 3 times (BOT -> finite -> finite -> UNBOUNDED),
        // so `num_phis * 4 + 32` sweeps guarantees convergence on arbitrary PHI chains.
        let maximum_iters = (number_phis.saturating_mul(4).saturating_add(32)).max(64);
        let mut converged = false;
        for _iter in 0..maximum_iters {
            let mut modified = false;
            for &item in &order {
                for &this_item in self.blocks[item].phis.iter().chain(&self.blocks[item].body) {
                    let idx = this_item as usize;
                    let current = exp_high[idx];
                    if current == EXP_UNBOUNDED {
                        continue;
                    }
                    let mut following = self.eval_exp_hi_inst(idx, &exp_high, finite_states);
                    if following > current {
                        if matches!(self.insts[idx].op, Op::Phi(_)) && current != EXP_BOT {
                            phi_bumps[idx] = phi_bumps[idx].saturating_add(1);
                            if phi_bumps[idx] > 2 {
                                following = EXP_UNBOUNDED;
                            }
                        }
                        exp_high[idx] = following;
                        modified = true;
                    }
                }
            }
            if !modified {
                converged = true;
                break;
            }
        }
        if !converged {
            exp_high.fill(EXP_UNBOUNDED);
        }
        // Any unreachable or ungrounded self-PHI left at BOT becomes Unbounded.
        for item in &mut exp_high {
            if *item == EXP_BOT {
                *item = EXP_UNBOUNDED;
            }
        }
        exp_high
    }

    fn flm_eval_nonfinite_with_exp(
        &self,
        number: usize,
        finite_states: &[FiniteState],
        exp_high: &[i16],
    ) -> FiniteState {
        let is_float = self.flm_is_float_ty(self.insts[number].ty);
        let bad32 = |v: V| !self.flm_finite_f32(v, finite_states);
        let get_e = |v: V| self.exp_hi_of_val(v, exp_high);
        match &self.insts[number].op {
            Op::Cast(Cast::FpTrunc, x) if self.flm_is_half_ty(self.insts[number].ty) => {
                FiniteState {
                    nf_f32: true,
                    nf_f16: get_e(*x) > 15,
                }
            }
            Op::Bin(Bin::Add | Bin::Sub, left, right, _) if is_float => {
                let no_overflow = exp_high[number] <= EXP_MAX_FINITE;
                FiniteState {
                    nf_f32: bad32(*left) || bad32(*right) || !no_overflow,
                    nf_f16: true,
                }
            }
            Op::Bin(Bin::Mul, left, right, _) if is_float => {
                let ea = get_e(*left);
                let eb = get_e(*right);
                let no_overflow = exp_high[number] <= EXP_MAX_FINITE || ea <= 0 || eb <= 0;
                FiniteState {
                    nf_f32: bad32(*left) || bad32(*right) || !no_overflow,
                    nf_f16: true,
                }
            }
            Op::Bin(Bin::SDiv | Bin::UDiv, left, right, _) if is_float => {
                let div_ge_one = self
                    .flm_float_k(*right)
                    .is_some_and(|value| value.is_finite() && value.abs() >= 1.0)
                    || self
                        .flm_floor(*right, finite_states)
                        .is_some_and(|value| value >= 1.0);
                let div_nonzero = div_ge_one
                    || self
                        .flm_float_k(*right)
                        .is_some_and(|value| value.is_finite() && value.abs() >= f32::MIN_POSITIVE)
                    || self
                        .flm_floor(*right, finite_states)
                        .is_some_and(|value| value >= f32::MIN_POSITIVE);
                let no_overflow = div_ge_one || (div_nonzero && exp_high[number] <= EXP_MAX_FINITE);
                FiniteState {
                    nf_f32: bad32(*left) || !no_overflow,
                    nf_f16: true,
                }
            }
            Op::Call(_, arguments) => {
                if let Some((_, code)) =
                    arguments.first().and_then(|argument| self.int_k(*argument))
                {
                    match (code, &arguments[1..]) {
                        (46, [left, right, c]) => {
                            return FiniteState {
                                nf_f32: bad32(*left)
                                    || bad32(*right)
                                    || bad32(*c)
                                    || exp_high[number] > EXP_MAX_FINITE,
                                nf_f16: true,
                            };
                        }
                        (130, [x]) => {
                            return FiniteState {
                                nf_f32: true,
                                nf_f16: get_e(*x) > 15,
                            };
                        }
                        _ => {}
                    }
                }
                self.flm_eval_nonfinite(number, finite_states)
            }
            _ => self.flm_eval_nonfinite(number, finite_states),
        }
    }

    fn compute_nonfinite_and_exp_hi(&self) -> (Vec<FiniteState>, Vec<i16>) {
        let instruction_count = self.insts.len();
        let mut current_state = vec![FiniteState::BOTH_FINITE; instruction_count];
        let mut exp_high = self.compute_exp_hi(&current_state);
        for _round in 0..8 {
            let mut st_changed = false;
            loop {
                let mut nested = false;
                for index in 0..instruction_count {
                    let following =
                        self.flm_eval_nonfinite_with_exp(index, &current_state, &exp_high);
                    if (!current_state[index].nf_f32 && following.nf_f32)
                        || (!current_state[index].nf_f16 && following.nf_f16)
                    {
                        current_state[index].nf_f32 |= following.nf_f32;
                        current_state[index].nf_f16 |= following.nf_f16;
                        nested = true;
                        st_changed = true;
                    }
                }
                if !nested {
                    break;
                }
            }
            let next_exp = self.compute_exp_hi(&current_state);
            let mut exp_grew = false;
            for index in 0..instruction_count {
                if next_exp[index] > exp_high[index] {
                    exp_high[index] = next_exp[index];
                    exp_grew = true;
                }
            }
            if !exp_grew && !st_changed {
                break;
            }
        }
        (current_state, exp_high)
    }

    fn compute_nonfinite(&self) -> Vec<FiniteState> {
        let mut current_state = vec![FiniteState::BOTH_FINITE; self.insts.len()];
        loop {
            let mut modified = false;
            for index in 0..self.insts.len() {
                let following = self.flm_eval_nonfinite(index, &current_state);
                if (!current_state[index].nf_f32 && following.nf_f32)
                    || (!current_state[index].nf_f16 && following.nf_f16)
                {
                    current_state[index].nf_f32 |= following.nf_f32;
                    current_state[index].nf_f16 |= following.nf_f16;
                    modified = true;
                }
            }
            if !modified {
                return current_state;
            }
        }
    }

    /// Forward fixpoint for `(no_neg_zero, nonneg)` under DXIL SM 6.6 FTZ.
    /// `no_nz[i] == true` guarantees `ftz(val) != -0.0`.
    /// `nonneg[i] == true` guarantees `ftz(val) >= +0.0` (and not `-0.0` or `NaN`).
    fn compute_sign_facts(&self, finite_states: &[FiniteState]) -> (Vec<bool>, Vec<bool>) {
        let instruction_count = self.insts.len();
        let mut no_nz = vec![false; instruction_count];
        let mut nonneg = vec![false; instruction_count];

        let const_facts = |v: V| -> Option<(bool, bool)> {
            let bit_pattern = self.flm_float_bits_k(v)?;
            let x = f32::from_bits(bit_pattern);
            if x.is_nan() {
                return Some((true, false));
            }
            let nz = bit_pattern != 0x8000_0000 && !(x < 0.0 && x > -f32::MIN_POSITIVE);
            let nn = nz && x >= 0.0;
            Some((nz, nn))
        };

        let get_no_nz = |v: V, no_nz: &[bool]| -> bool {
            match v {
                V::Inst(instruction) => no_nz[instruction as usize],
                V::Const(_) => const_facts(v).is_some_and(|(nz, _)| nz),
                _ => false,
            }
        };
        let get_nonneg = |v: V, nonneg: &[bool]| -> bool {
            match v {
                V::Inst(instruction) => nonneg[instruction as usize],
                V::Const(_) => const_facts(v).is_some_and(|(_, nn)| nn),
                _ => false,
            }
        };

        loop {
            let mut modified = false;
            for index in 0..instruction_count {
                let instruction = &self.insts[index];
                let is_float = self.flm_is_float_ty(instruction.ty);
                let (nz, nn) = match &instruction.op {
                    Op::Cast(Cast::UiToFp, _) => (true, true),
                    Op::Cast(Cast::SiToFp, _) => (true, false),
                    Op::Cast(Cast::Bitcast, x) => (get_no_nz(*x, &no_nz), get_nonneg(*x, &nonneg)),
                    Op::Bin(Bin::Add, left, right, _) if is_float => {
                        // Under FTZ, adding opposite-sign tiny normals can cancel to a negative
                        // subnormal and flush to -0.0; require both operands non-negative.
                        let nn = get_nonneg(*left, &nonneg) && get_nonneg(*right, &nonneg);
                        (nn, nn)
                    }
                    Op::Bin(Bin::Mul, left, right, _) if is_float => {
                        if self.flm_strip(*left) == self.flm_strip(*right)
                            && self.flm_finite_f32(*left, finite_states)
                        {
                            (true, true)
                        } else {
                            let nn = get_nonneg(*left, &nonneg)
                                && get_nonneg(*right, &nonneg)
                                && self.flm_finite_f32(*left, finite_states)
                                && self.flm_finite_f32(*right, finite_states);
                            (nn, nn)
                        }
                    }
                    Op::Select(_, left, right) => (
                        get_no_nz(*left, &no_nz) && get_no_nz(*right, &no_nz),
                        get_nonneg(*left, &nonneg) && get_nonneg(*right, &nonneg),
                    ),
                    Op::Call(_, arguments) => {
                        let code = arguments
                            .first()
                            .and_then(|argument| self.int_k(*argument))
                            .map(|item| item.1);
                        match (code, &arguments[1..]) {
                            (Some(7), [_]) => (true, true),
                            (Some(6), [x]) => (true, self.flm_finite_f32(*x, finite_states)),
                            (Some(21), [x]) => {
                                let flm_finite_f32_result = self.flm_finite_f32(*x, finite_states);
                                (flm_finite_f32_result, flm_finite_f32_result)
                            }
                            (Some(35), [left, right]) => {
                                // Portable IEEE-754 FMax: do not assume fmax(-0.0, +0.0) == +0.0.
                                let position_norm = |v: V| {
                                    self.flm_float_k(v).is_some_and(|value| {
                                        value.is_finite() && value >= f32::MIN_POSITIVE
                                    }) || self
                                        .flm_floor(v, finite_states)
                                        .is_some_and(|value| value >= f32::MIN_POSITIVE)
                                };
                                let a_nn = get_nonneg(*left, &nonneg);
                                let b_nn = get_nonneg(*right, &nonneg);
                                let a_nz = get_no_nz(*left, &no_nz);
                                let b_nz = get_no_nz(*right, &no_nz);
                                let position = position_norm(*left) || position_norm(*right);
                                let nz = position || (a_nz && b_nz);
                                let nn =
                                    position || (a_nn && b_nn) || (a_nn && b_nz) || (b_nn && a_nz);
                                (nz, nn)
                            }
                            _ => (false, false),
                        }
                    }
                    _ => (false, false),
                };
                if (nz && !no_nz[index]) || (nn && !nonneg[index]) {
                    no_nz[index] |= nz;
                    nonneg[index] |= nn;
                    modified = true;
                }
            }
            if !modified {
                return (no_nz, nonneg);
            }
        }
    }

    /// Backward fixpoint: `nz_insens[s] == true` guarantees that flipping `s` between
    /// `-0.0` and `+0.0` produces bit-identical final outputs for every reachable consumer.
    fn compute_neg_zero_insensitive(&self, no_nz: &[bool]) -> Vec<bool> {
        let instruction_count = self.insts.len();
        let reached = self.reached();
        let mut has_use = vec![false; instruction_count];
        let mut nz_insens = vec![true; instruction_count];

        let value_no_nz = |v: V| -> bool {
            match v {
                V::Inst(instruction) => no_nz[instruction as usize],
                V::Const(_) => self.flm_float_bits_k(v).is_some_and(|bit_pattern| {
                    let x = f32::from_bits(bit_pattern);
                    bit_pattern != 0x8000_0000 && !(x < 0.0 && x > -f32::MIN_POSITIVE)
                }),
                _ => false,
            }
        };
        let is_nonzero_normal_const = |v: V| -> bool {
            self.flm_float_k(v)
                .is_some_and(|value| value.is_finite() && value.abs() >= f32::MIN_POSITIVE)
        };

        // Mark all values that actually have at least one reachable use, and mark terminator uses sensitive.
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &item in &block.phis {
                for_each_operand(&self.insts[item as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        has_use[instruction as usize] = true;
                    }
                });
            }
            for &item in &block.body {
                for_each_operand(&self.insts[item as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        has_use[instruction as usize] = true;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(s), _, _)) = block.term {
                has_use[s as usize] = true;
                nz_insens[s as usize] = false;
            }
        }
        for index in 0..instruction_count {
            if !has_use[index] {
                nz_insens[index] = false;
            }
        }

        loop {
            let mut modified = false;
            for (index, block) in self.blocks.iter().enumerate() {
                if !reached[index] {
                    continue;
                }
                for &item in &block.phis {
                    if !nz_insens[item as usize] {
                        for_each_operand(&self.insts[item as usize].op, |v| {
                            if let V::Inst(instruction) = v
                                && nz_insens[instruction as usize]
                            {
                                nz_insens[instruction as usize] = false;
                                modified = true;
                            }
                        });
                    }
                }
                for &item in &block.body {
                    let operation = &self.insts[item as usize].op;
                    let j_ty = self.insts[item as usize].ty;
                    let j_insens = nz_insens[item as usize];
                    let is_float = self.flm_is_float_ty(j_ty);

                    let use_insensitive = |target: u32| -> bool {
                        match operation {
                            Op::Cmp(p, _, _) if *p <= pred::TRUE => true,
                            Op::Cast(Cast::FpToSi | Cast::FpToUi, _) => true,
                            Op::Bin(Bin::Add, x, y, _) if is_float => {
                                if j_insens {
                                    return true;
                                }
                                let another = if *x == V::Inst(target) && *y != V::Inst(target) {
                                    Some(*y)
                                } else if *y == V::Inst(target) && *x != V::Inst(target) {
                                    Some(*x)
                                } else {
                                    None
                                };
                                another.is_some_and(value_no_nz)
                            }
                            Op::Bin(Bin::Sub, x, y, _) if is_float => {
                                if j_insens {
                                    return true;
                                }
                                if *x == V::Inst(target) && *y != V::Inst(target) {
                                    is_nonzero_normal_const(*y)
                                } else if *y == V::Inst(target) && *x != V::Inst(target) {
                                    value_no_nz(*x)
                                } else {
                                    false
                                }
                            }
                            Op::Bin(Bin::Mul, _, _, _) if is_float => j_insens,
                            Op::Select(condition, left, right) => {
                                *condition != V::Inst(target)
                                    && (*left == V::Inst(target) || *right == V::Inst(target))
                                    && j_insens
                            }
                            Op::Call(f, arguments) => {
                                let name = self.funcs[*f as usize].name.as_str();
                                let code = arguments
                                    .first()
                                    .and_then(|argument| self.int_k(*argument))
                                    .map(|this_item| this_item.1);
                                match (name, code) {
                                    // FAbs(6), Saturate(7), Cos(12), Exp(21): identical on -0.0 and +0.0.
                                    ("dx.op.unary.f32", Some(6 | 7 | 12 | 21))
                                        if arguments.len() == 2 =>
                                    {
                                        arguments[1] == V::Inst(target)
                                    }
                                    // Sin(13), Sqrt(24), Round_*(26..=29): map ±0.0 -> ±0.0 only.
                                    ("dx.op.unary.f32", Some(13 | 24 | 26..=29))
                                        if arguments.len() == 2 =>
                                    {
                                        arguments[1] == V::Inst(target) && j_insens
                                    }
                                    // FMax(35): portable -0.0 insensitivity requires result insensitive or other >= MIN_POSITIVE.
                                    ("dx.op.binary.f32", Some(35)) if arguments.len() == 3 => {
                                        if j_insens {
                                            return true;
                                        }
                                        let another = if arguments[1] == V::Inst(target)
                                            && arguments[2] != V::Inst(target)
                                        {
                                            Some(arguments[2])
                                        } else if arguments[2] == V::Inst(target)
                                            && arguments[1] != V::Inst(target)
                                        {
                                            Some(arguments[1])
                                        } else {
                                            None
                                        };
                                        another.is_some_and(|this_other| {
                                            self.flm_float_k(this_other).is_some_and(|value| {
                                                value.is_finite() && value >= f32::MIN_POSITIVE
                                            })
                                        })
                                    }
                                    // FMin(36): insensitive if result insensitive or other <= -MIN_POSITIVE.
                                    ("dx.op.binary.f32", Some(36)) if arguments.len() == 3 => {
                                        if j_insens {
                                            return true;
                                        }
                                        let another = if arguments[1] == V::Inst(target)
                                            && arguments[2] != V::Inst(target)
                                        {
                                            Some(arguments[2])
                                        } else if arguments[2] == V::Inst(target)
                                            && arguments[1] != V::Inst(target)
                                        {
                                            Some(arguments[1])
                                        } else {
                                            None
                                        };
                                        another.is_some_and(|this_other| {
                                            self.flm_float_k(this_other).is_some_and(|value| {
                                                value.is_finite() && value <= -f32::MIN_POSITIVE
                                            })
                                        })
                                    }
                                    // FMad(46): maps ±0.0 -> ±0.0 only; if result insensitive or addend is no_nz.
                                    ("dx.op.tertiary.f32", Some(46)) if arguments.len() == 4 => {
                                        if j_insens {
                                            return true;
                                        }
                                        (arguments[1] == V::Inst(target)
                                            || arguments[2] == V::Inst(target))
                                            && arguments[3] != V::Inst(target)
                                            && value_no_nz(arguments[3])
                                    }
                                    _ => false,
                                }
                            }
                            _ => false,
                        }
                    };

                    for_each_operand(operation, |v| {
                        if let V::Inst(instruction) = v
                            && nz_insens[instruction as usize]
                            && !use_insensitive(instruction)
                        {
                            nz_insens[instruction as usize] = false;
                            modified = true;
                        }
                    });
                }
            }
            if !modified {
                return nz_insens;
            }
        }
    }

    /// Runs `W14-FINITE-LEGACY-MUL` over all marked `legacy_mul_sites`.
    /// Returns `true` if any legacy multiply guard was dropped or narrowed.
    pub(super) fn simplify_finite_legacy_mul(&mut self) -> bool {
        if self.blocks.is_empty() || self.legacy_mul_sites.is_empty() {
            return false;
        }

        let use_e3 = emit::e3_fmad_contract_enabled();
        let (current_state, exp_high_opt) = if use_e3 {
            let (s, e) = self.compute_nonfinite_and_exp_hi();
            (s, Some(e))
        } else {
            (self.compute_nonfinite(), None)
        };
        let (no_nz, nonneg) = self.compute_sign_facts(&current_state);
        let nz_insens = self.compute_neg_zero_insensitive(&no_nz);

        let is_zero_f32 = |m: &Self, v: V| -> bool {
            m.flm_float_k(v)
                .is_some_and(|value| value == 0.0 && !value.is_nan())
        };
        let oeq_zero_of = |m: &Self, v: V| -> Option<V> {
            let V::Inst(instruction) = v else { return None };
            let Op::Cmp(p, x, y) = m.insts[instruction as usize].op else {
                return None;
            };
            if p != pred::OEQ {
                return None;
            }
            if is_zero_f32(m, y) {
                Some(x)
            } else if is_zero_f32(m, x) {
                Some(y)
            } else {
                None
            }
        };
        let is_nonzero_normal = |m: &Self, v: V| -> bool {
            m.flm_float_k(v)
                .is_some_and(|value| value.is_finite() && value.abs() >= f32::MIN_POSITIVE)
        };
        let value_no_nz = |m: &Self, v: V| -> bool {
            match v {
                V::Inst(instruction) => no_nz[instruction as usize],
                V::Const(_) => m.flm_float_bits_k(v).is_some_and(|bit_pattern| {
                    let x = f32::from_bits(bit_pattern);
                    bit_pattern != 0x8000_0000 && !(x < 0.0 && x > -f32::MIN_POSITIVE)
                }),
                _ => false,
            }
        };
        let value_nonneg = |m: &Self, v: V| -> bool {
            match v {
                V::Inst(instruction) => nonneg[instruction as usize],
                V::Const(_) => m.flm_float_bits_k(v).is_some_and(|bit_pattern| {
                    let x = f32::from_bits(bit_pattern);
                    bit_pattern != 0x8000_0000 && x >= 0.0
                }),
                _ => false,
            }
        };

        let instruction_count = self.insts.len();
        let mut replacement: Vec<Option<V>> = vec![None; instruction_count];
        let mut modified = false;

        let sites: Vec<u32> = self.legacy_mul_sites.iter().copied().collect();
        for site in sites {
            if (site as usize) >= instruction_count {
                continue;
            }
            let Op::Select(condition, t_v, f_v) = self.insts[site as usize].op else {
                continue;
            };
            if self.flm_float_bits_k(t_v) != Some(0) {
                continue;
            }
            let V::Inst(instruction) = f_v else { continue };
            let Op::Bin(Bin::Mul, a, b_operation, _) = self.insts[instruction as usize].op else {
                continue;
            };

            enum GuardKind {
                Both(V, V),
                SingleA,
                SingleB,
            }
            let lock_guard = if let Some(x) = oeq_zero_of(self, condition) {
                if x == a {
                    Some(GuardKind::SingleA)
                } else if x == b_operation {
                    Some(GuardKind::SingleB)
                } else {
                    None
                }
            } else if let V::Inst(oi) = condition
                && let Op::Bin(Bin::Or, c1, c2, _) = self.insts[oi as usize].op
                && let (Some(x1), Some(x2)) = (oeq_zero_of(self, c1), oeq_zero_of(self, c2))
            {
                if x1 == a && x2 == b_operation {
                    Some(GuardKind::Both(c1, c2))
                } else if x1 == b_operation && x2 == a {
                    Some(GuardKind::Both(c2, c1))
                } else {
                    None
                }
            } else {
                None
            };
            let Some(lock_guard) = lock_guard else {
                continue;
            };

            let fa = exp_high_opt.as_ref().map_or_else(
                || self.flm_bounded_in(a, 12, true, None).is_some(),
                |eh| self.exp_hi_of_val(a, eh) <= EXP_MAX_FINITE,
            ) || self.flm_finite_f32(a, &current_state);
            let fb = exp_high_opt.as_ref().map_or_else(
                || self.flm_bounded_in(b_operation, 12, true, None).is_some(),
                |eh| self.exp_hi_of_val(b_operation, eh) <= EXP_MAX_FINITE,
            ) || self.flm_finite_f32(b_operation, &current_state);

            let nz_ok = nz_insens[site as usize];
            // Safe to drop `a == 0` guard without introducing observable `-0.0`?
            let a_zero_nz_safe = nz_ok
                || is_nonzero_normal(self, a)
                || (value_no_nz(self, a) && value_nonneg(self, b_operation));
            // Safe to drop `b == 0` guard without introducing observable `-0.0`?
            let b_zero_nz_safe = nz_ok
                || is_nonzero_normal(self, b_operation)
                || (value_no_nz(self, b_operation) && value_nonneg(self, a));

            match lock_guard {
                GuardKind::Both(cmp_a, cmp_b) => {
                    let drop_a = fb && a_zero_nz_safe;
                    let drop_b = fa && b_zero_nz_safe;
                    if drop_a && drop_b {
                        replacement[site as usize] = Some(f_v);
                        modified = true;
                        #[cfg(test)]
                        FLM_DROPPED.set(FLM_DROPPED.get() + 1);
                    } else if drop_b {
                        // `a` is finite and `b == 0` cannot produce observable `-0.0`: keep `a == 0`.
                        self.insts[site as usize].op = Op::Select(cmp_a, t_v, f_v);
                        modified = true;
                        #[cfg(test)]
                        FLM_NARROWED.set(FLM_NARROWED.get() + 1);
                    } else if drop_a {
                        // `b` is finite and `a == 0` cannot produce observable `-0.0`: keep `b == 0`.
                        self.insts[site as usize].op = Op::Select(cmp_b, t_v, f_v);
                        modified = true;
                        #[cfg(test)]
                        FLM_NARROWED.set(FLM_NARROWED.get() + 1);
                    }
                }
                GuardKind::SingleA => {
                    if fb && a_zero_nz_safe {
                        replacement[site as usize] = Some(f_v);
                        modified = true;
                        #[cfg(test)]
                        FLM_DROPPED.set(FLM_DROPPED.get() + 1);
                    }
                }
                GuardKind::SingleB => {
                    if fa && b_zero_nz_safe {
                        replacement[site as usize] = Some(f_v);
                        modified = true;
                        #[cfg(test)]
                        FLM_DROPPED.set(FLM_DROPPED.get() + 1);
                    }
                }
            }
        }

        if modified && replacement.iter().any(Option::is_some) {
            self.legacy_mul_sites.retain(|&legacy_mul_site| {
                replacement
                    .get(legacy_mul_site as usize)
                    .is_none_or(Option::is_none)
            });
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
        }
        modified
    }

    /// Epoch-3 Lever #2: Contracts tagged console `v_mad_legacy_f32` / `v_mac_legacy_f32`
    /// `Add(Mul(a, b), c)` sites into `dx.op.tertiary.f32(46)` (`FMad` -> Blackwell `FFMA`)
    /// when `a, b` are provably finite with overflow-free product (`exp_hi(a) + exp_hi(b) < 127`),
    /// `-0.0`-insensitive (`nz_insens`), single-use `Mul`, and not directly feeding an unclamped
    /// negative-domain `sqrt`/`rsq`/`log2` sink.
    pub(super) fn contract_legacy_mads(&mut self) -> bool {
        if !emit::e3_fmad_contract_enabled()
            || self.blocks.is_empty()
            || self.legacy_mad_sites.is_empty()
        {
            return false;
        }
        let (current_state, exp_high) = self.compute_nonfinite_and_exp_hi();
        let (no_nz, _) = self.compute_sign_facts(&current_state);
        let nz_insens = self.compute_neg_zero_insensitive(&no_nz);

        let instruction_count = self.insts.len();
        let reached = self.reached();
        let mut in_body = vec![false; instruction_count];
        let mut uses = vec![0u32; instruction_count];
        let mut feeds_neg_domain_unary = vec![false; instruction_count];
        let mut taint_work: Vec<u32> = Vec::new();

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
                // Guard against skin/cloth NaN black patches (`sqrt(1 - dot(n,n))` -> `sqrt(-eps)`):
                // seed backward taint from every `sqrt(24)`, `rsq(25)`, `log2(23)` call.
                if let Op::Call(_, arguments) = &self.insts[item as usize].op
                    && let Some((_, code)) =
                        arguments.first().and_then(|argument| self.int_k(*argument))
                    && matches!(code, 23 | 24 | 25)
                    && let Some(&V::Inst(source)) = arguments.get(1)
                {
                    if !feeds_neg_domain_unary[source as usize] {
                        feeds_neg_domain_unary[source as usize] = true;
                        taint_work.push(source);
                    }
                }
            }
            if let Some(Term::CondBr(V::Inst(u), _, _)) = block.term {
                uses[u as usize] = uses[u as usize].saturating_add(1);
            }
        }
        // P1 fix: propagate `sqrt`/`rsq`/`log2` domain-sensitivity backwards through PHIs,
        // selects, and unclamped arithmetic (stopping at `saturate(7)`, `fabs(6)`, `fmax(35)`).
        while let Some(current) = taint_work.pop() {
            let propagates = match &self.insts[current as usize].op {
                Op::Phi(_) | Op::Select(_, _, _) => true,
                Op::Bin(Bin::Add | Bin::Sub | Bin::Mul | Bin::SDiv, _, _, _) => true,
                Op::Call(f, arguments) => {
                    let name = self.funcs[*f as usize].name.as_str();
                    let code = arguments
                        .first()
                        .and_then(|argument| self.int_k(*argument))
                        .map(|(_, c)| c);
                    // Stop at non-negative clamping ops: fabs(6), saturate(7), fmax(35).
                    !(matches!(code, Some(6 | 7 | 35))
                        && (name.starts_with("dx.op.unary.") || name.starts_with("dx.op.binary.")))
                        && (name.starts_with("dx.op.tertiary.")
                            || name.starts_with("dx.op.unary.")
                            || name.starts_with("dx.op.binary."))
                }
                _ => false,
            };
            if !propagates {
                continue;
            }
            let operation = self.insts[current as usize].op.clone();
            match operation {
                Op::Select(_, left, right) => {
                    for item in [left, right] {
                        if let V::Inst(instruction) = item
                            && !feeds_neg_domain_unary[instruction as usize]
                        {
                            feeds_neg_domain_unary[instruction as usize] = true;
                            taint_work.push(instruction);
                        }
                    }
                }
                _ => {
                    for_each_operand(&operation, |v| {
                        if let V::Inst(instruction) = v
                            && !feeds_neg_domain_unary[instruction as usize]
                        {
                            feeds_neg_domain_unary[instruction as usize] = true;
                            taint_work.push(instruction);
                        }
                    });
                }
            }
        }

        let mut chosen_plan: Vec<(u32, V, V, V)> = Vec::new();
        let mut planned = vec![false; instruction_count];
        for &(add_i, tagged_mul) in &self.legacy_mad_sites {
            let index = add_i as usize;
            if index >= instruction_count
                || planned[index]
                || !in_body[index]
                || feeds_neg_domain_unary[index]
            {
                continue;
            }
            if !self.flm_is_float_ty(self.insts[index].ty) {
                continue;
            }
            let Op::Bin(Bin::Add, lhs, rhs, _) = self.insts[index].op else {
                continue;
            };
            // P1 fix: contract ONLY the exact tagged console `v_mad_legacy`/`v_mac_legacy` product.
            let (mi, accumulated) = if lhs == V::Inst(tagged_mul) {
                (tagged_mul, rhs)
            } else if rhs == V::Inst(tagged_mul) {
                (tagged_mul, lhs)
            } else {
                continue;
            };
            if mi == add_i || uses[mi as usize] != 1 {
                continue;
            }
            let Op::Bin(Bin::Mul, left, right, _) = self.insts[mi as usize].op else {
                continue;
            };
            if !nz_insens[index] && !nz_insens[mi as usize] {
                continue;
            }
            let ea = self.exp_hi_of_val(left, &exp_high);
            let eb = self.exp_hi_of_val(right, &exp_high);
            let prod_no_overflow = ea < EXP_MAX_FINITE
                && eb < EXP_MAX_FINITE
                && (i32::from(ea) + i32::from(eb)) < i32::from(EXP_MAX_FINITE);
            let unit_scaled = (self.flm_finite_f32(left, &current_state) && eb <= 0)
                || (self.flm_finite_f32(right, &current_state) && ea <= 0);
            if !(prod_no_overflow || unit_scaled) {
                continue;
            }
            planned[index] = true;
            chosen_plan.push((add_i, left, right, accumulated));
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
            return false;
        };
        let op46 = self.i32(46);
        for (add_i, left, right, accumulated) in chosen_plan {
            self.insts[add_i as usize].op = Op::Call(fmad_fn, vec![op46, left, right, accumulated]);
        }
        self.forget_hints(|identifier| planned[identifier as usize]);
        true
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static FLM_DROPPED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    pub(crate) static FLM_NARROWED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::shader::Shader;
    use crate::emit::with_w14_finite_legacy_mul;

    fn emit_legacy(shader: &mut Shader, number: usize, first: V, bb: V) -> V {
        let bin_result = shader.m.bin(number, Bin::Mul, first, bb);
        let z = shader.m.f32(0);
        let az = shader.m.cmp(number, pred::OEQ, first, z);
        let bz = shader.m.cmp(number, pred::OEQ, bb, z);
        let or = shader.m.bin(number, Bin::Or, az, bz);
        let sel = shader.m.select(number, or, z, bin_result);
        if let V::Inst(instruction) = sel {
            shader.m.legacy_mul_sites.insert(instruction);
        }
        sel
    }

    fn load_data_f32(shader: &mut Shader, number: usize, table_row: u32) -> V {
        let data_i32 = load_data_i32(shader, number, table_row);
        let f32t = shader.t.f32;
        shader.m.cast(number, Cast::Bitcast, data_i32, f32t)
    }

    fn load_data_i32(shader: &mut Shader, number: usize, table_row: u32) -> V {
        let root_cbv_handle_result = shader.root_cbv_handle(0);
        let i32_result = shader.m.i32(table_row);
        let ld = shader.op(
            number,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            shader.t.cbuf_ret,
            59,
            &[root_cbv_handle_result, i32_result],
        );
        shader.m.extract(number, ld, 0)
    }

    #[test]
    fn finite_data_drops_guard_for_neg_zero_insensitive_consumer_and_keeps_for_bitcast() {
        // Case 1: two loaded floats -> legacy_mul -> saturate (-0.0 insensitive) -> dropped!
        let mut shader = Shader::new(false);
        let this_entry = shader.entry;
        let data_f32 = load_data_f32(&mut shader, this_entry, 0);
        let bb = load_data_f32(&mut shader, this_entry, 1);
        let prod = emit_legacy(&mut shader, this_entry, data_f32, bb);
        let f32t = shader.t.f32;
        let sat = shader.op(this_entry, "unary.f32", Attr::ReadNone, f32t, 7, &[prod]);
        let uav = shader.root_uav_handle(0);
        let zero = shader.m.i32(0);
        let undef = shader.m.undef(f32t);
        let bit_mask = shader.m.i8(1);
        let alignment = shader.m.i32(4);
        let void = shader.t.void;
        shader.op(
            this_entry,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            void,
            140,
            &[
                uav, zero, undef, sat, undef, undef, undef, bit_mask, alignment,
            ],
        );
        shader.m.terminate(this_entry, Term::Ret);
        FLM_DROPPED.set(0);
        with_w14_finite_legacy_mul(true, || shader.m.optimise(ALL));
        assert_eq!(
            FLM_DROPPED.get(),
            1,
            "finite data feeding saturate must drop guard"
        );

        // Case 2: two loaded floats -> legacy_mul -> bitcast to i32 (-0.0 sensitive) -> KEPT!
        let mut s2 = Shader::new(false);
        let b2 = s2.entry;
        let a2 = load_data_f32(&mut s2, b2, 0);
        let bb2 = load_data_f32(&mut s2, b2, 1);
        let prod2 = emit_legacy(&mut s2, b2, a2, bb2);
        let i32t = s2.t.i32;
        let bit_pattern = s2.m.cast(b2, Cast::Bitcast, prod2, i32t);
        let uav2 = s2.root_uav_handle(0);
        let zero2 = s2.m.i32(0);
        let undef2 = s2.m.undef(i32t);
        let mask2 = s2.m.i8(1);
        let align2 = s2.m.i32(4);
        let void2 = s2.t.void;
        s2.op(
            b2,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void2,
            140,
            &[
                uav2,
                zero2,
                undef2,
                bit_pattern,
                undef2,
                undef2,
                undef2,
                mask2,
                align2,
            ],
        );
        s2.m.terminate(b2, Term::Ret);
        FLM_DROPPED.set(0);
        with_w14_finite_legacy_mul(true, || s2.m.optimise(ALL));
        assert_eq!(
            FLM_DROPPED.get(),
            0,
            "bitcast consumer observes -0.0 and must keep guard"
        );
    }

    #[test]
    fn deccb2f_exponent_mask_and_f16_hardening_reject_constructed_infinities() {
        // 1. x | 0x7F800000 builds +Inf -> NOT finite -> guard kept (narrowed to 1 side only for other finite operand).
        let mut shader = Shader::new(false);
        let this_entry = shader.entry;
        let x_i = load_data_i32(&mut shader, this_entry, 0);
        let inf_mask = shader.m.i32(0x7F80_0000);
        let bad_i = shader.m.bin(this_entry, Bin::Or, x_i, inf_mask);
        let f32t = shader.t.f32;
        let bad_f = shader.m.cast(this_entry, Cast::Bitcast, bad_i, f32t);
        let fin_f = load_data_f32(&mut shader, this_entry, 1);
        let prod = emit_legacy(&mut shader, this_entry, bad_f, fin_f);
        let sat = shader.op(this_entry, "unary.f32", Attr::ReadNone, f32t, 7, &[prod]);
        let uav = shader.root_uav_handle(0);
        let zero = shader.m.i32(0);
        let undef = shader.m.undef(f32t);
        let bit_mask = shader.m.i8(1);
        let alignment = shader.m.i32(4);
        let void = shader.t.void;
        shader.op(
            this_entry,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            void,
            140,
            &[
                uav, zero, undef, sat, undef, undef, undef, bit_mask, alignment,
            ],
        );
        shader.m.terminate(this_entry, Term::Ret);
        FLM_DROPPED.set(0);
        FLM_NARROWED.set(0);
        with_w14_finite_legacy_mul(true, || shader.m.optimise(ALL));
        assert_eq!(
            FLM_DROPPED.get(),
            0,
            "x | 0x7F800000 must never drop both guards"
        );
        assert_eq!(
            FLM_NARROWED.get(),
            1,
            "finite second factor narrows to single zero check"
        );

        // 2. Hardened f16 bug fix: integer constant 0x0000_7C00 widened via legacyF16ToF32 is +Inf!
        let mut s2 = Shader::new(false);
        let b2 = s2.entry;
        let f32t2 = s2.t.f32;
        let h_inf = s2.m.i32(0x0000_7C00);
        let inf_from_f16 = s2.op(b2, "legacyF16ToF32", Attr::ReadNone, f32t2, 131, &[h_inf]);
        let fin_f2 = load_data_f32(&mut s2, b2, 0);
        let prod2 = emit_legacy(&mut s2, b2, inf_from_f16, fin_f2);
        let sat2 = s2.op(b2, "unary.f32", Attr::ReadNone, f32t2, 7, &[prod2]);
        let uav2 = s2.root_uav_handle(0);
        let zero2 = s2.m.i32(0);
        let undef2 = s2.m.undef(f32t2);
        let mask2 = s2.m.i8(1);
        let align2 = s2.m.i32(4);
        let void2 = s2.t.void;
        s2.op(
            b2,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            void2,
            140,
            &[
                uav2, zero2, undef2, sat2, undef2, undef2, undef2, mask2, align2,
            ],
        );
        s2.m.terminate(b2, Term::Ret);
        FLM_DROPPED.set(0);
        with_w14_finite_legacy_mul(true, || s2.m.optimise(ALL));
        assert_eq!(
            FLM_DROPPED.get(),
            0,
            "legacyF16ToF32(0x7C00) is +Inf and must never drop both guards"
        );

        // 3. Hardened f32->f16 overflow fix: loaded finite f32 (could be 100000.0) -> legacyF32ToF16 -> legacyF16ToF32 can be +Inf!
        let mut s3 = Shader::new(false);
        let b3 = s3.entry;
        let f32t3 = s3.t.f32;
        let i32t3 = s3.t.i32;
        let big = load_data_f32(&mut s3, b3, 0);
        let to_h = s3.op(b3, "legacyF32ToF16", Attr::ReadNone, i32t3, 130, &[big]);
        let back_f = s3.op(b3, "legacyF16ToF32", Attr::ReadNone, f32t3, 131, &[to_h]);
        let fin_f3 = load_data_f32(&mut s3, b3, 1);
        let prod3 = emit_legacy(&mut s3, b3, back_f, fin_f3);
        let sat3 = s3.op(b3, "unary.f32", Attr::ReadNone, f32t3, 7, &[prod3]);
        let uav3 = s3.root_uav_handle(0);
        let zero3 = s3.m.i32(0);
        let undef3 = s3.m.undef(f32t3);
        let mask3 = s3.m.i8(1);
        let align3 = s3.m.i32(4);
        let void3 = s3.t.void;
        s3.op(
            b3,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            void3,
            140,
            &[
                uav3, zero3, undef3, sat3, undef3, undef3, undef3, mask3, align3,
            ],
        );
        s3.m.terminate(b3, Term::Ret);
        FLM_DROPPED.set(0);
        with_w14_finite_legacy_mul(true, || s3.m.optimise(ALL));
        assert_eq!(
            FLM_DROPPED.get(),
            0,
            "unbounded f32->f16->f32 can overflow to +Inf and must not drop both guards"
        );
    }

    fn store_f32_out(shader: &mut Shader, number: usize, value: V) {
        let f32t = shader.t.f32;
        let uav = shader.root_uav_handle(0);
        let zero = shader.m.i32(0);
        let undef = shader.m.undef(f32t);
        let bit_mask = shader.m.i8(1);
        let alignment = shader.m.i32(4);
        let void = shader.t.void;
        shader.op(
            number,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            void,
            140,
            &[
                uav, zero, undef, value, undef, undef, undef, bit_mask, alignment,
            ],
        );
    }

    #[test]
    fn overflow_risk_arith_and_phi_loops_never_drop_both_guards() {
        // 1. P0-1 exact counterexample: x = cbufferLoad(0); s = fadd x, x; y = cbufferLoad(1);
        //    r = legacy_mul(s, y); o = fadd r, 1.0 -> rawBufferStore.
        //    For x = 3.0e38 (finite), s = +Inf, so dropping both guards turns 0.0 into NaN!
        {
            let mut shader = Shader::new(false);
            let this_entry = shader.entry;
            let data_f32 = load_data_f32(&mut shader, this_entry, 0);
            let y = load_data_f32(&mut shader, this_entry, 1);
            let running_sum = shader.m.bin(this_entry, Bin::Add, data_f32, data_f32);
            let emit_legacy_result = emit_legacy(&mut shader, this_entry, running_sum, y);
            let single = shader.m.f32(1.0f32.to_bits());
            let bin_result = shader
                .m
                .bin(this_entry, Bin::Add, emit_legacy_result, single);
            store_f32_out(&mut shader, this_entry, bin_result);
            shader.m.terminate(this_entry, Term::Ret);
            FLM_DROPPED.set(0);
            with_w14_finite_legacy_mul(true, || shader.m.optimise(ALL));
            assert_eq!(
                FLM_DROPPED.get(),
                0,
                "unbounded fadd x+x can overflow to +Inf"
            );
        }

        // 2. Unbounded fmul (x*x) and fdiv (x/0.25) can both overflow to +Inf -> FLM_DROPPED == 0.
        for use_div in [false, true] {
            let mut shader = Shader::new(false);
            let this_entry = shader.entry;
            let data_f32 = load_data_f32(&mut shader, this_entry, 0);
            let y = load_data_f32(&mut shader, this_entry, 1);
            let risky = if use_div {
                let f32_result = shader.m.f32(0.25f32.to_bits());
                shader.m.bin(this_entry, Bin::SDiv, data_f32, f32_result)
            } else {
                shader.m.bin(this_entry, Bin::Mul, data_f32, data_f32)
            };
            let emit_legacy_result = emit_legacy(&mut shader, this_entry, risky, y);
            let f32t = shader.t.f32;
            let sat = shader.op(
                this_entry,
                "unary.f32",
                Attr::ReadNone,
                f32t,
                7,
                &[emit_legacy_result],
            );
            store_f32_out(&mut shader, this_entry, sat);
            shader.m.terminate(this_entry, Term::Ret);
            FLM_DROPPED.set(0);
            with_w14_finite_legacy_mul(true, || shader.m.optimise(ALL));
            assert_eq!(
                FLM_DROPPED.get(),
                0,
                "unbounded fmul/fdiv(0.25) can overflow to +Inf (use_div={use_div})"
            );
        }

        // 3. Phi loop `x = phi(data, x * 2.0)` grows unbounded -> must NOT drop both guards!
        {
            let mut shader = Shader::new(false);
            let b0 = shader.entry;
            let data_f32 = load_data_f32(&mut shader, b0, 0);
            let y = load_data_f32(&mut shader, b0, 1);
            let n_iters = load_data_i32(&mut shader, b0, 2);
            let loop_b = shader.m.new_block();
            let exit_b = shader.m.new_block();
            shader.m.terminate(b0, Term::Br(loop_b));

            let f32t = shader.t.f32;
            let i32t = shader.t.i32;
            let x_phi = shader.m.phi(loop_b, f32t);
            let c_phi = shader.m.phi(loop_b, i32t);
            let two = shader.m.f32(2.0f32.to_bits());
            let x_next = shader.m.bin(loop_b, Bin::Mul, x_phi, two);
            let one_i = shader.m.i32(1);
            let c_next = shader.m.bin(loop_b, Bin::Add, c_phi, one_i);
            let cont = shader.m.cmp(loop_b, pred::IULT, c_next, n_iters);
            shader
                .m
                .terminate(loop_b, Term::CondBr(cont, loop_b, exit_b));
            let zero_i = shader.m.i32(0);
            shader
                .m
                .set_phi(x_phi, vec![(data_f32, b0), (x_next, loop_b)]);
            shader
                .m
                .set_phi(c_phi, vec![(zero_i, b0), (c_next, loop_b)]);

            let emit_legacy_result = emit_legacy(&mut shader, exit_b, x_phi, y);
            let sat = shader.op(
                exit_b,
                "unary.f32",
                Attr::ReadNone,
                f32t,
                7,
                &[emit_legacy_result],
            );
            store_f32_out(&mut shader, exit_b, sat);
            shader.m.terminate(exit_b, Term::Ret);
            FLM_DROPPED.set(0);
            with_w14_finite_legacy_mul(true, || shader.m.optimise(ALL));
            assert_eq!(
                FLM_DROPPED.get(),
                0,
                "unbounded phi loop x=phi(data, x*2) can overflow"
            );
        }

        // 4. P1-1: FpTrunc(unbounded_f32 -> half) -> FpExt(half -> f32) can overflow to +Inf.
        {
            let mut shader = Shader::new(false);
            let this_entry = shader.entry;
            let data_f32 = load_data_f32(&mut shader, this_entry, 0);
            let y = load_data_f32(&mut shader, this_entry, 1);
            let f16t = shader.m.ty(TypeDef::Half);
            let f32t = shader.t.f32;
            let cast_result = shader.m.cast(this_entry, Cast::FpTrunc, data_f32, f16t);
            let back = shader.m.cast(this_entry, Cast::FpExt, cast_result, f32t);
            let emit_legacy_result = emit_legacy(&mut shader, this_entry, back, y);
            let sat = shader.op(
                this_entry,
                "unary.f32",
                Attr::ReadNone,
                f32t,
                7,
                &[emit_legacy_result],
            );
            store_f32_out(&mut shader, this_entry, sat);
            shader.m.terminate(this_entry, Term::Ret);
            FLM_DROPPED.set(0);
            with_w14_finite_legacy_mul(true, || shader.m.optimise(ALL));
            assert_eq!(
                FLM_DROPPED.get(),
                0,
                "FpTrunc(unbounded)->FpExt can overflow half to +Inf"
            );
        }

        // 5. P1-2: Portable FMax(r, +0.0) -> bitcast must NOT assume NVIDIA fmax(-0,+0)=+0.
        {
            let mut shader = Shader::new(false);
            let this_entry = shader.entry;
            let data_f32 = load_data_f32(&mut shader, this_entry, 0);
            let y = load_data_f32(&mut shader, this_entry, 1);
            let emit_legacy_result = emit_legacy(&mut shader, this_entry, data_f32, y);
            let pz = shader.m.f32(0);
            let f32t = shader.t.f32;
            let i32t = shader.t.i32;
            let mx = shader.op(
                this_entry,
                "binary.f32",
                Attr::ReadNone,
                f32t,
                35,
                &[emit_legacy_result, pz],
            );
            let bit_pattern = shader.m.cast(this_entry, Cast::Bitcast, mx, i32t);
            let uav = shader.root_uav_handle(0);
            let zero = shader.m.i32(0);
            let undef = shader.m.undef(i32t);
            let bit_mask = shader.m.i8(1);
            let alignment = shader.m.i32(4);
            let void = shader.t.void;
            shader.op(
                this_entry,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                void,
                140,
                &[
                    uav,
                    zero,
                    undef,
                    bit_pattern,
                    undef,
                    undef,
                    undef,
                    bit_mask,
                    alignment,
                ],
            );
            shader.m.terminate(this_entry, Term::Ret);
            FLM_DROPPED.set(0);
            with_w14_finite_legacy_mul(true, || shader.m.optimise(ALL));
            assert_eq!(
                FLM_DROPPED.get(),
                0,
                "FMax(r, +0.0) must not rely on NVIDIA-only ±0 tie"
            );
        }

        // 6. Positive overflow-safe controls: (finite * 0.5) and (sitofp + sitofp) and (finite / 2.0)
        //    are proven overflow-free -> MUST drop both guards when feeding saturate!
        {
            let mut shader = Shader::new(false);
            let this_entry = shader.entry;
            let data_f32 = load_data_f32(&mut shader, this_entry, 0);
            let half = shader.m.f32(0.5f32.to_bits());
            let scaled = shader.m.bin(this_entry, Bin::Mul, data_f32, half);
            let two = shader.m.f32(2.0f32.to_bits());
            let halved = shader.m.bin(this_entry, Bin::SDiv, data_f32, two);
            let emit_legacy_result = emit_legacy(&mut shader, this_entry, scaled, halved);
            let f32t = shader.t.f32;
            let sat = shader.op(
                this_entry,
                "unary.f32",
                Attr::ReadNone,
                f32t,
                7,
                &[emit_legacy_result],
            );
            store_f32_out(&mut shader, this_entry, sat);
            shader.m.terminate(this_entry, Term::Ret);
            FLM_DROPPED.set(0);
            with_w14_finite_legacy_mul(true, || shader.m.optimise(ALL));
            assert_eq!(
                FLM_DROPPED.get(),
                1,
                "overflow-free (x*0.5, x/2.0) must drop both guards"
            );
        }

        // 7. P0-1b exact counterexample A: ceil(saturate(d) * 2^-20) * 70000 -> legacyF32ToF16 -> +Inf!
        {
            let mut shader = Shader::new(false);
            let this_entry = shader.entry;
            let f32t = shader.t.f32;
            let i32t = shader.t.i32;
            let data_f32 = load_data_f32(&mut shader, this_entry, 0);
            let y = load_data_f32(&mut shader, this_entry, 1);
            let sat_d = shader.op(
                this_entry,
                "unary.f32",
                Attr::ReadNone,
                f32t,
                7,
                &[data_f32],
            );
            let tiny = shader.m.f32(0x3580_0000); // 2^-20
            let bin_result = shader.m.bin(this_entry, Bin::Mul, sat_d, tiny);
            let operation_result = shader.op(
                this_entry,
                "unary.f32",
                Attr::ReadNone,
                f32t,
                28,
                &[bin_result],
            ); // Round_pi (ceil)
            let big = shader.m.f32(70000.0f32.to_bits());
            let result = shader.m.bin(this_entry, Bin::Mul, operation_result, big);
            let hh = shader.op(
                this_entry,
                "legacyF32ToF16",
                Attr::ReadNone,
                i32t,
                130,
                &[result],
            );
            let bk = shader.op(
                this_entry,
                "legacyF16ToF32",
                Attr::ReadNone,
                f32t,
                131,
                &[hh],
            );
            let emit_legacy_result = emit_legacy(&mut shader, this_entry, bk, y);
            let single = shader.m.f32(1.0f32.to_bits());
            let outcome = shader
                .m
                .bin(this_entry, Bin::Add, emit_legacy_result, single);
            store_f32_out(&mut shader, this_entry, outcome);
            shader.m.terminate(this_entry, Term::Ret);
            FLM_DROPPED.set(0);
            with_w14_finite_legacy_mul(true, || shader.m.optimise(ALL));
            assert_eq!(
                FLM_DROPPED.get(),
                0,
                "ceil(tiny)*70000->f16 overflows to +Inf (P0-1b)"
            );
        }

        // 8. P1-5 exact counterexample: subnormal literal 2^-127 + 2^-127 flushes to 0.0 under FTZ,
        //    so log(q) = -Inf and must NOT drop both guards!
        {
            let mut shader = Shader::new(false);
            let this_entry = shader.entry;
            let f32t = shader.t.f32;
            let data_f32 = load_data_f32(&mut shader, this_entry, 0);
            let y = load_data_f32(&mut shader, this_entry, 1);
            let sat_d = shader.op(
                this_entry,
                "unary.f32",
                Attr::ReadNone,
                f32t,
                7,
                &[data_f32],
            );
            let subn = shader.m.f32(0x0040_0000); // 2^-127 (subnormal -> flushes to 0.0 under FTZ)
            let bin_result = shader.m.bin(this_entry, Bin::Add, sat_d, subn);
            let result = shader.m.bin(this_entry, Bin::Add, bin_result, subn);
            let lg = shader.op(this_entry, "unary.f32", Attr::ReadNone, f32t, 23, &[result]); // Log
            let emit_legacy_result = emit_legacy(&mut shader, this_entry, lg, y);
            let single = shader.m.f32(1.0f32.to_bits());
            let outcome = shader
                .m
                .bin(this_entry, Bin::Add, emit_legacy_result, single);
            store_f32_out(&mut shader, this_entry, outcome);
            shader.m.terminate(this_entry, Term::Ret);
            FLM_DROPPED.set(0);
            with_w14_finite_legacy_mul(true, || shader.m.optimise(ALL));
            assert_eq!(
                FLM_DROPPED.get(),
                0,
                "FTZ subnormal sum 2^-127+2^-127 flushes to 0 -> log=-Inf (P1-5)"
            );
        }
    }

    #[test]
    fn e3_exp_hi_rejects_1e15_overflow_and_growing_loop_phi_and_contracts_safe_fmad() {
        use crate::emit::with_e3_fmad_contract;
        // 1. 1e15 * 1e15 * 1e15 * 0.0 counterexample: exp_hi(1e15)=50 -> 100 -> 150(Unbounded!)
        //    so the final legacy_mul guard MUST NOT be dropped!
        let mut s = Shader::new(false);
        let this_entry = s.entry;
        let c1e15 = s.m.f32(1e15f32.to_bits());
        let p0 = s.m.f32(0.0f32.to_bits());
        let t1 = s.m.bin(this_entry, Bin::Mul, c1e15, c1e15);
        let t2 = s.m.bin(this_entry, Bin::Mul, t1, c1e15); // overflows to +Inf!
        let prod = s.m.bin(this_entry, Bin::Mul, t2, p0);
        let z2 = s.m.cmp(this_entry, pred::OEQ, t2, p0);
        let z0 = s.m.cmp(this_entry, pred::OEQ, p0, p0);
        let orz = s.m.bin(this_entry, Bin::Or, z2, z0);
        let sel = s.m.select(this_entry, orz, p0, prod);
        if let V::Inst(instruction) = sel {
            s.m.legacy_mul_sites.insert(instruction);
        }
        let add0 = s.m.bin(this_entry, Bin::Add, sel, p0);
        let root_uav_handle_result = s.root_uav_handle(0);
        let u = s.m.undef(s.t.i32);
        let (zero, bit_mask, alignment) = (s.m.i32(0), s.m.i8(1), s.m.i32(4));
        s.op(
            this_entry,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[
                root_uav_handle_result,
                zero,
                u,
                add0,
                u,
                u,
                u,
                bit_mask,
                alignment,
            ],
        );
        s.m.terminate(this_entry, Term::Ret);
        with_e3_fmad_contract(true, || {
            let _ = s.m.simplify_finite_legacy_mul();
        });
        // `t2` is NOT finite (overflowed to Inf), so the `p0 == 0` guard cannot be dropped!
        let V::Inst(si) = sel else { unreachable!() };
        assert!(
            matches!(s.m.insts[si as usize].op, Op::Select(..)),
            "1e15^3 * 0.0 guard must NOT be dropped!"
        );

        // 2. Safe bounded console legacy MAD (saturate(x) * 2.0 + c) contracts into dx.op.tertiary.f32(46)!
        let mut s2 = Shader::new(false);
        let b2 = s2.entry;
        let f32t = s2.t.f32;
        let (lz, lc, lu) = (s2.m.i32(0), s2.m.i8(0), s2.m.undef(s2.t.i32));
        let in_v = s2.op(
            b2,
            "loadInput.f32",
            Attr::ReadNone,
            f32t,
            4,
            &[lz, lz, lc, lu],
        );
        let sat = s2.op(b2, "unary.f32", Attr::ReadNone, f32t, 7, &[in_v]);
        let two = s2.m.f32(2.0f32.to_bits());
        let p0_2 = s2.m.f32(0.0f32.to_bits());
        let mul = s2.m.bin(b2, Bin::Mul, sat, two);
        let add = s2.m.bin(b2, Bin::Add, mul, in_v);
        s2.m.mark_legacy_mad_site(add, mul);
        let add_obs = s2.m.bin(b2, Bin::Add, add, p0_2); // nz_insens
        let h2 = s2.root_uav_handle(0);
        let u2 = s2.m.undef(s2.t.i32);
        let (z_2, m_2, a_2) = (s2.m.i32(0), s2.m.i8(1), s2.m.i32(4));
        s2.op(
            b2,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s2.t.void,
            140,
            &[h2, z_2, u2, add_obs, u2, u2, u2, m_2, a_2],
        );
        s2.m.terminate(b2, Term::Ret);
        let contracted = with_e3_fmad_contract(true, || s2.m.contract_legacy_mads());
        assert!(contracted, "bounded legacy MAD must contract to FMad(46)");
        let V::Inst(ai) = add else { unreachable!() };
        assert!(
            matches!(s2.m.insts[ai as usize].op, Op::Call(_, ref args) if args.first().and_then(|x| s2.m.int_value(*x)) == Some(46)),
            "contracted inst must be dx.op.tertiary.f32(46)"
        );
    }

    #[test]
    fn contract_legacy_mads_forgets_the_hint_of_a_contracted_add() {
        use crate::emit::with_e3_fmad_contract;
        let mut shader = Shader::new(false);
        let this_entry = shader.entry;
        let f32t = shader.t.f32;
        let (zero, column, undef) = (
            shader.m.i32(0),
            shader.m.i8(0),
            shader.m.undef(shader.t.i32),
        );
        let input = shader.op(
            this_entry,
            "loadInput.f32",
            Attr::ReadNone,
            f32t,
            4,
            &[zero, zero, column, undef],
        );
        let unit = shader.op(this_entry, "unary.f32", Attr::ReadNone, f32t, 7, &[input]);
        let two = shader.m.f32(2.0f32.to_bits());
        let no_bias = shader.m.f32(0.0f32.to_bits());
        let prod = shader.m.bin(this_entry, Bin::Mul, unit, two);
        let running_sum = shader.m.bin(this_entry, Bin::Add, prod, input);
        shader.m.mark_legacy_mad_site(running_sum, prod);
        let observed = shader.m.bin(this_entry, Bin::Add, running_sum, no_bias);
        let raw_handle = shader.root_uav_handle(0);
        let (bit_mask, alignment) = (shader.m.i8(1), shader.m.i32(4));
        shader.op(
            this_entry,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            shader.t.void,
            140,
            &[
                raw_handle, zero, undef, observed, undef, undef, undef, bit_mask, alignment,
            ],
        );
        shader.m.terminate(this_entry, Term::Ret);
        assert_eq!(shader.m.verify(), Ok(()));

        assert!(with_e3_fmad_contract(true, || shader
            .m
            .contract_legacy_mads()));
        assert!(shader.m.legacy_mad_sites.is_empty());
        assert_eq!(shader.m.verify(), Ok(()));
    }
}
