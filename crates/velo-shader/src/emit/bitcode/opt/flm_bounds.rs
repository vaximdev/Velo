use super::*;

const ZERO: i16 = -256;
const LEAST: i16 = -150;
const UNBOUNDED: i16 = 128;
const WIDEN_AFTER: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ExpBound {
    pos: i16,
    neg: i16,
    nan: bool,
}

impl ExpBound {
    const TOP: Self = Self {
        pos: UNBOUNDED,
        neg: UNBOUNDED,
        nan: true,
    };

    fn of(amount: f32) -> Self {
        if amount.is_nan() {
            return Self {
                pos: ZERO,
                neg: ZERO,
                nan: true,
            };
        }
        let ceil_exp_result = ceil_exp(amount.abs());
        if amount.is_sign_negative() {
            Self {
                pos: ZERO,
                neg: ceil_exp_result,
                nan: false,
            }
        } else {
            Self {
                pos: ceil_exp_result,
                neg: ZERO,
                nan: false,
            }
        }
    }

    pub(super) fn finite(self) -> bool {
        !self.nan && self.pos < UNBOUNDED && self.neg < UNBOUNDED
    }

    fn infinite(self) -> bool {
        self.pos == UNBOUNDED || self.neg == UNBOUNDED
    }

    fn magnitude(self) -> i16 {
        self.pos.max(self.neg)
    }

    fn join(self, o: Self) -> Self {
        Self {
            pos: self.pos.max(o.pos),
            neg: self.neg.max(o.neg),
            nan: self.nan || o.nan,
        }
    }

    fn negated(self) -> Self {
        Self {
            pos: self.neg,
            neg: self.pos,
            nan: self.nan,
        }
    }

    fn abs(self) -> Self {
        Self {
            pos: self.magnitude(),
            neg: ZERO,
            nan: self.nan,
        }
    }

    fn sides(self, callback: impl Fn(i16) -> i16) -> Self {
        Self {
            pos: callback(self.pos),
            neg: callback(self.neg),
            nan: self.nan,
        }
    }

    fn add(self, o: Self) -> Self {
        let nan = self.nan
            || o.nan
            || (self.pos == UNBOUNDED && o.neg == UNBOUNDED)
            || (self.neg == UNBOUNDED && o.pos == UNBOUNDED);
        Self {
            pos: side_add(self.pos, o.pos),
            neg: side_add(self.neg, o.neg),
            nan,
        }
    }

    fn mul(self, o: Self) -> Self {
        Self {
            pos: side_mul(self.pos, o.pos).max(side_mul(self.neg, o.neg)),
            neg: side_mul(self.pos, o.neg).max(side_mul(self.neg, o.pos)),
            nan: self.nan || o.nan || self.infinite() || o.infinite(),
        }
    }

    fn min(self, o: Self) -> Self {
        let position = match (self.nan, o.nan) {
            (false, false) => self.pos.min(o.pos),
            (true, false) => o.pos,
            (false, true) => self.pos,
            (true, true) => self.pos.max(o.pos),
        };
        Self {
            pos: position,
            neg: self.neg.max(o.neg),
            nan: self.nan && o.nan,
        }
    }

    fn max(self, o: Self) -> Self {
        self.negated().min(o.negated()).negated()
    }

    fn saturated(self) -> Self {
        let position = if self.pos == ZERO {
            ZERO
        } else {
            self.pos.min(0)
        };
        Self {
            pos: position,
            neg: ZERO,
            nan: false,
        }
    }

    fn widened(self, previous: Self) -> Self {
        Self {
            pos: if self.pos > previous.pos {
                UNBOUNDED
            } else {
                self.pos
            },
            neg: if self.neg > previous.neg {
                UNBOUNDED
            } else {
                self.neg
            },
            nan: self.nan,
        }
    }
}

fn clamp_exp(number: i32) -> i16 {
    if number >= i32::from(UNBOUNDED) {
        UNBOUNDED
    } else {
        number.max(i32::from(LEAST)) as i16
    }
}

fn side_add(number: i16, this_number: i16) -> i16 {
    if number == ZERO {
        return this_number;
    }
    if this_number == ZERO {
        return number;
    }
    if number == UNBOUNDED || this_number == UNBOUNDED {
        return UNBOUNDED;
    }
    clamp_exp(i32::from(number.max(this_number)) + 1)
}

fn side_mul(number: i16, this_number: i16) -> i16 {
    if number == ZERO || this_number == ZERO {
        return ZERO;
    }
    if number == UNBOUNDED || this_number == UNBOUNDED {
        return UNBOUNDED;
    }
    clamp_exp(i32::from(number) + i32::from(this_number))
}

fn side_shift(number: i16, by: i32) -> i16 {
    match number {
        ZERO | UNBOUNDED => number,
        _ => clamp_exp(i32::from(number) + by),
    }
}

fn ceil_exp(amount: f32) -> i16 {
    if amount == 0.0 {
        return ZERO;
    }
    if !amount.is_finite() {
        return UNBOUNDED;
    }
    let bit_pattern = amount.to_bits();
    let field = (bit_pattern >> 23) as i32;
    if field == 0 {
        return -126;
    }
    clamp_exp(field - 127 + i32::from(bit_pattern & 0x007f_ffff != 0))
}

fn floor_exp(amount: f32) -> Option<i32> {
    amount
        .is_normal()
        .then(|| ((amount.abs().to_bits() >> 23) as i32) - 127)
}

fn ceil_log2(number: i16) -> i16 {
    let e = i32::from(number.max(1));
    (32 - (e - 1).leading_zeros()) as i16
}

impl Module {
    fn const_bound(&self, v: V) -> ExpBound {
        if let Some(k) = self.float_k(v) {
            return ExpBound::of(k);
        }
        match self.int_k(v) {
            Some((32, x)) => ExpBound::of(f32::from_bits(x as u32)),
            _ => ExpBound::TOP,
        }
    }

    fn bound_of(&self, v: V, exp_bounds: &[Option<ExpBound>]) -> Option<ExpBound> {
        match v {
            V::Inst(instruction) => exp_bounds[instruction as usize],
            V::Const(_) => Some(self.const_bound(v)),
            _ => Some(ExpBound::TOP),
        }
    }

    pub(super) fn bounded_finite(&self, v: V, exp_bounds: &[Option<ExpBound>]) -> bool {
        match v {
            V::Inst(instruction) => exp_bounds[instruction as usize].is_some_and(ExpBound::finite),
            V::Const(_) => self.const_bound(v).finite(),
            _ => false,
        }
    }

    fn bits_bound(&self, number: usize, exp_bounds: &[Option<ExpBound>]) -> Option<ExpBound> {
        let get = |v: V| self.bound_of(v, exp_bounds);
        let callback = |v: V| self.int_k(v).map(|(_, x)| x);
        Some(match &self.insts[number].op {
            Op::Cast(Cast::Bitcast, x) if self.is_f32(self.type_of(*x)) => get(*x)?,
            Op::Bin(Bin::And, left, right, _) if callback(*right) == Some(0x7fff_ffff) => {
                get(*left)?.abs()
            }
            Op::Bin(Bin::And, left, right, _) if callback(*left) == Some(0x7fff_ffff) => {
                get(*right)?.abs()
            }
            Op::Bin(Bin::Xor, left, right, _) if callback(*right) == Some(0x8000_0000) => {
                get(*left)?.negated()
            }
            Op::Bin(Bin::Xor, left, right, _) if callback(*left) == Some(0x8000_0000) => {
                get(*right)?.negated()
            }
            Op::Bin(Bin::Or, left, right, _) if callback(*right) == Some(0x8000_0000) => {
                get(*left)?.abs().negated()
            }
            Op::Bin(Bin::Or, left, right, _) if callback(*left) == Some(0x8000_0000) => {
                get(*right)?.abs().negated()
            }
            Op::Bin(Bin::Xor | Bin::Or, left, right, _) if callback(*right) == Some(0) => {
                get(*left)?
            }
            Op::Bin(Bin::Xor | Bin::Or, left, right, _) if callback(*left) == Some(0) => {
                get(*right)?
            }
            Op::Call(_, arguments) => match (
                arguments.first().and_then(|&argument| callback(argument)),
                &arguments[1..],
            ) {
                (Some(117 | 118 | 122 | 123), [x, ..])
                    if self.int_bits(self.type_of(*x)) == Some(32) =>
                {
                    get(*x)?
                }
                _ => ExpBound::TOP,
            },
            _ => ExpBound::TOP,
        })
    }

    fn float_bound(&self, number: usize, exp_bounds: &[Option<ExpBound>]) -> Option<ExpBound> {
        let get = |v: V| self.bound_of(v, exp_bounds);
        Some(match &self.insts[number].op {
            Op::Bin(Bin::Add, left, right, _) => get(*left)?.add(get(*right)?),
            Op::Bin(Bin::Sub, left, right, _) => get(*left)?.add(get(*right)?.negated()),
            Op::Bin(Bin::Mul, left, right, _) => get(*left)?.mul(get(*right)?),
            Op::Bin(Bin::SDiv, left, right, _) => match self.float_k(*right).and_then(floor_exp) {
                Some(f) => {
                    let sides_result = get(*left)?.sides(|s| side_shift(s, -f));
                    if self.float_k(*right).is_some_and(|value| value < 0.0) {
                        sides_result.negated()
                    } else {
                        sides_result
                    }
                }
                None => ExpBound::TOP,
            },
            Op::Cast(Cast::Bitcast, x) if self.int_bits(self.type_of(*x)) == Some(32) => get(*x)?,
            Op::Cast(Cast::UiToFp, x) => match self.int_bits(self.type_of(*x)) {
                Some(w) => ExpBound {
                    pos: clamp_exp(w as i32),
                    neg: ZERO,
                    nan: false,
                },
                None => ExpBound::TOP,
            },
            Op::Cast(Cast::SiToFp, x) => match self.int_bits(self.type_of(*x)) {
                Some(w) => {
                    let clamp_exp_result = clamp_exp(w as i32 - 1);
                    ExpBound {
                        pos: clamp_exp_result,
                        neg: clamp_exp_result,
                        nan: false,
                    }
                }
                None => ExpBound::TOP,
            },
            Op::Call(_, arguments) => {
                let Some((_, code)) = arguments.first().and_then(|&argument| self.int_k(argument))
                else {
                    return Some(ExpBound::TOP);
                };
                match (code, &arguments[1..]) {
                    (6, [x]) => get(*x)?.abs(),
                    (7, [x]) => get(*x)?.saturated(),
                    (12 | 13, [x]) => {
                        let x = get(*x)?;
                        ExpBound {
                            pos: 1,
                            neg: 1,
                            nan: x.nan || x.infinite(),
                        }
                    }
                    (22, [x]) => {
                        let x = get(*x)?;
                        ExpBound {
                            pos: 1,
                            neg: ZERO,
                            nan: x.nan || x.infinite(),
                        }
                    }
                    (26..=29, [x]) => get(*x)?.sides(|s| if s == ZERO { ZERO } else { s.max(0) }),
                    (21, [x]) => {
                        let x = get(*x)?;
                        let pos = match x.pos {
                            ZERO => 1,
                            position if position < 0 => 2,
                            position if position <= 6 => (1 << position) + 1,
                            _ => UNBOUNDED,
                        };
                        ExpBound {
                            pos,
                            neg: ZERO,
                            nan: x.nan,
                        }
                    }
                    (23, [x]) => {
                        let x = get(*x)?;
                        let position = if x.pos == UNBOUNDED {
                            UNBOUNDED
                        } else {
                            ceil_log2(x.pos) + 1
                        };
                        ExpBound {
                            pos: position,
                            neg: UNBOUNDED,
                            nan: x.nan || x.neg != ZERO,
                        }
                    }
                    (24, [x]) => {
                        let x = get(*x)?;
                        let pos = match x.pos {
                            ZERO | UNBOUNDED => x.pos,
                            position => clamp_exp(i32::from(position).div_euclid(2) + 2),
                        };
                        ExpBound {
                            pos,
                            neg: ZERO,
                            nan: x.nan || x.neg != ZERO,
                        }
                    }
                    (25, [x]) => {
                        let x = get(*x)?;
                        ExpBound {
                            pos: UNBOUNDED,
                            neg: ZERO,
                            nan: x.nan || x.neg != ZERO,
                        }
                    }
                    (35, [left, right]) => get(*left)?.max(get(*right)?),
                    (36, [left, right]) => get(*left)?.min(get(*right)?),
                    (46, [left, right, c]) => get(*left)?.mul(get(*right)?).add(get(*c)?),
                    (83..=86, [x, ..]) => {
                        let x = get(*x)?;
                        x.add(x.negated())
                    }
                    (117 | 118 | 122 | 123, [x, ..]) => get(*x)?,
                    _ => ExpBound::TOP,
                }
            }
            Op::Extract(..) => ExpBound::TOP,
            _ => ExpBound::TOP,
        })
    }

    fn is_f32(&self, ty: Ty) -> bool {
        matches!(self.types[ty.0 as usize], TypeDef::Float)
    }

    fn inst_bound(&self, number: usize, exp_bounds: &[Option<ExpBound>]) -> Option<ExpBound> {
        let type_id = self.insts[number].ty;
        let float = self.is_f32(type_id);
        if !float && self.int_bits(type_id) != Some(32) {
            return Some(ExpBound::TOP);
        }
        match &self.insts[number].op {
            Op::Phi(inc) => inc
                .iter()
                .filter_map(|&(item, _)| self.bound_of(item, exp_bounds))
                .reduce(ExpBound::join),
            Op::Select(_, left, right) => Some(
                self.bound_of(*left, exp_bounds)?
                    .join(self.bound_of(*right, exp_bounds)?),
            ),
            _ if float => self.float_bound(number, exp_bounds),
            _ => self.bits_bound(number, exp_bounds),
        }
    }

    pub(super) fn exp_bounds(&self) -> Vec<Option<ExpBound>> {
        let instruction_count = self.insts.len();
        let mut current_state: Vec<Option<ExpBound>> = vec![None; instruction_count];
        if self.blocks.is_empty() {
            return current_state;
        }
        let order = self.dominator_tree().order;
        let phis: usize = order
            .iter()
            .map(|&this_order| self.blocks[this_order].phis.len())
            .sum();
        let mut bumps = vec![0u8; instruction_count];
        for _ in 0..(64 + 8 * phis) {
            let mut modified = false;
            for &item in &order {
                let block = &self.blocks[item];
                for &this_item in block.phis.iter().chain(&block.body) {
                    let idx = this_item as usize;
                    let Some(updated) = self.inst_bound(idx, &current_state) else {
                        continue;
                    };
                    let following = match current_state[idx] {
                        None => updated,
                        Some(previous) => {
                            let grown = previous.join(updated);
                            if grown != previous && matches!(self.insts[idx].op, Op::Phi(_)) {
                                bumps[idx] = bumps[idx].saturating_add(1);
                                if bumps[idx] > WIDEN_AFTER {
                                    grown.widened(previous)
                                } else {
                                    grown
                                }
                            } else {
                                grown
                            }
                        }
                    };
                    if current_state[idx] == Some(following) {
                        continue;
                    }
                    current_state[idx] = Some(following);
                    modified = true;
                }
            }
            if !modified {
                return current_state;
            }
        }
        vec![Some(ExpBound::TOP); instruction_count]
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::run;
    use super::*;
    use crate::emit;

    struct Shader {
        m: Module,
        b: usize,
        f32t: Ty,
        i32t: Ty,
        input: V,
        bits: V,
        sample: V,
        output: V,
    }

    impl Shader {
        fn new() -> Self {
            let mut module = Module::default();
            let i32t = module.int(32);
            let f32t = module.float();
            let void = module.void();
            let in_ty = module.func_ty(f32t, vec![i32t, i32t]);
            module.ptr(in_ty);
            let input = module.function("dx.op.loadInput.f32", in_ty, Some(Attr::ReadNone), false);
            let bits_ty = module.func_ty(i32t, vec![i32t, i32t]);
            module.ptr(bits_ty);
            let bit_pattern =
                module.function("dx.op.loadInput.i32", bits_ty, Some(Attr::ReadNone), false);
            let texel =
                module.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
            let sample_ty = module.func_ty(texel, vec![i32t, i32t]);
            module.ptr(sample_ty);
            let sample = module.function(
                "dx.op.sampleLevel.f32",
                sample_ty,
                Some(Attr::ReadOnly),
                false,
            );
            let out_ty = module.func_ty(void, vec![i32t, f32t]);
            module.ptr(out_ty);
            let output =
                module.function("dx.op.storeOutput.f32", out_ty, Some(Attr::NoUnwind), false);
            let main_ty = module.func_ty(void, vec![]);
            module.ptr(main_ty);
            module.function("main", main_ty, None, true);
            let block = module.new_block();
            Self {
                m: module,
                b: block,
                f32t,
                i32t,
                input,
                bits: bit_pattern,
                sample,
                output,
            }
        }

        fn k(&mut self, x: f32) -> V {
            self.m.f32(x.to_bits())
        }

        fn input(&mut self, slot: u32) -> V {
            let (code, slot) = (self.m.i32(4), self.m.i32(slot));
            self.m.call(self.b, self.input, vec![code, slot])
        }

        fn input_bits(&mut self, slot: u32) -> V {
            let (code, slot) = (self.m.i32(4), self.m.i32(slot));
            let data_word = self.m.call(self.b, self.bits, vec![code, slot]);
            self.m.cast(self.b, Cast::Bitcast, data_word, self.f32t)
        }

        fn output(&mut self, slot: u32, v: V) {
            let slot = self.m.i32(slot);
            self.m.call(self.b, self.output, vec![slot, v]);
        }

        fn texel(&mut self, slot: u32) -> V {
            let (code, slot) = (self.m.i32(4), self.m.i32(slot));
            let result = self.m.call(self.b, self.sample, vec![code, slot]);
            self.m.extract(self.b, result, 0)
        }

        fn dx(&mut self, suffix: &str, code: u32, arguments: &[V]) -> V {
            self.m
                .emit_dx_op(self.b, suffix, Attr::ReadNone, self.f32t, code, arguments)
        }

        fn saturate(&mut self, x: V) -> V {
            self.dx("unary.f32", 7, &[x])
        }

        fn fmin(&mut self, first: V, second: V) -> V {
            self.dx("binary.f32", 36, &[first, second])
        }

        fn fmax(&mut self, first: V, second: V) -> V {
            self.dx("binary.f32", 35, &[first, second])
        }

        fn bin(&mut self, operation: Bin, first: V, second: V) -> V {
            self.m.bin(self.b, operation, first, second)
        }

        fn legacy_mul(&mut self, first: V, second: V) -> V {
            let product = self.bin(Bin::Mul, first, second);
            let (aa, bb) = (
                self.dx("unary.f32", 6, &[first]),
                self.dx("unary.f32", 6, &[second]),
            );
            let requested = self.fmin(aa, bb);
            let zero = self.k(0.0);
            let is_zero = self.m.cmp(self.b, pred::OEQ, requested, zero);
            let guarded = self.m.select(self.b, is_zero, zero, product);
            self.m.mark_legacy_mul_guard(guarded);
            guarded
        }

        fn store(mut self, v: V) -> Module {
            let slot = self.m.i32(0);
            self.m.call(self.b, self.output, vec![slot, v]);
            self.m.terminate(self.b, Term::Ret);
            self.m
        }
    }

    fn guards(module: &Module) -> usize {
        module
            .blocks
            .iter()
            .flat_map(|block| &block.body)
            .filter(|&&item| match module.insts[item as usize].op {
                Op::Select(_, z, _) => module.float_k(z) == Some(0.0),
                _ => false,
            })
            .count()
    }

    fn optimised(mut module: Module, sound: bool) -> Module {
        emit::with_w14_finite_legacy_mul(false, || {
            emit::with_flm_fmad(sound, || module.optimise(ALL))
        });
        module
    }

    fn stored(module: &Module, inputs: &[f32]) -> Vec<u32> {
        let bit_pattern: Vec<u32> = inputs.iter().map(|input| input.to_bits()).collect();
        run(module, &bit_pattern)
            .into_iter()
            .filter(|(name, _)| name == "dx.op.storeOutput.f32")
            .map(|(_, a)| a[1] as u32)
            .collect()
    }

    fn assert_kept(shape: fn() -> Module, inputs: &[f32]) {
        let legacy = stored(&shape(), inputs);
        assert_eq!(
            legacy,
            vec![0],
            "the legacy product of an overflow and a zero is +0"
        );
        let optimised_result = optimised(shape(), true);
        assert_eq!(guards(&optimised_result), 1, "sound mode keeps the guard");
        assert_eq!(stored(&optimised_result, inputs), legacy);
    }

    fn assert_stripped(shape: fn() -> Module, cases: &[&[f32]]) {
        let optimised_result = optimised(shape(), true);
        assert_eq!(
            guards(&optimised_result),
            0,
            "sound mode strips a guard over finite operands"
        );
        for inputs in cases {
            assert_eq!(
                stored(&optimised_result, inputs),
                stored(&shape(), inputs),
                "inputs {inputs:?}"
            );
        }
    }

    #[test]
    fn half_extension_propagates_overflow_into_the_legacy_zero_guard() {
        for (bit_pattern, tainted) in [(None, true), (Some(0x7c00), true), (Some(0x3c00), false)] {
            let mut shader = Shader::new();
            let x = shader.input(0);
            let y = shader.saturate(x);
            let half = shader.m.half();
            let h = match bit_pattern {
                Some(bit_pattern) => shader.m.f16(bit_pattern),
                None => {
                    let overflow = shader.k(131072.0);
                    shader.m.cast(shader.b, Cast::FpTrunc, overflow, half)
                }
            };
            let back = shader.m.cast(shader.b, Cast::FpExt, h, shader.f32t);
            assert_eq!(shader.m.may_produce_nonfinite(back, 64, None), tainted);
            let product = shader.legacy_mul(y, back);
            let mut store_result = shader.store(product);
            store_result.simplify_legacy_mul_guards(false, false);
            assert_eq!(
                guards(&store_result),
                usize::from(tainted),
                "{bit_pattern:?}"
            );
        }
    }

    fn corona() -> Module {
        let mut shader = Shader::new();
        let (left, right, c) = (shader.input(0), shader.input(1), shader.input(2));
        let legacy_mul_result = shader.legacy_mul(left, right);
        let running_sum = shader.bin(Bin::Add, legacy_mul_result, c);
        shader.output(1, running_sum);
        let limit = shader.k(65000.0);
        let capped = shader.fmin(limit, running_sum);
        shader.store(capped)
    }

    const CORONA_OVERFLOW: [f32; 3] = [f32::INFINITY, 0.0, 0.0];

    fn signed_finite() -> Module {
        let mut shader = Shader::new();
        let (left, right) = (shader.input(0), shader.input(1));
        let neg = shader.k(-3.0);
        let sa = shader.saturate(left);
        let x = shader.bin(Bin::Mul, sa, neg);
        let y = shader.saturate(right);
        let legacy_mul_result = shader.legacy_mul(x, y);
        shader.store(legacy_mul_result)
    }

    const NEGATIVE_TIMES_ZERO: [f32; 2] = [1.0, 0.0];

    #[test]
    fn zero_sign_keeps_plus_zero_for_finite_factors_of_either_sign() {
        assert_eq!(stored(&signed_finite(), &NEGATIVE_TIMES_ZERO), vec![0]);
        for sound in [false, true] {
            let call_result =
                emit::with_legacy_mul_zero_sign(true, || optimised(signed_finite(), sound));
            assert_eq!(guards(&call_result), 1, "sound={sound}");
            assert_eq!(
                stored(&call_result, &NEGATIVE_TIMES_ZERO),
                vec![0],
                "sound={sound}"
            );
        }
    }

    #[test]
    fn without_zero_sign_finite_factors_give_the_plain_product_and_its_sign() {
        for sound in [false, true] {
            let call_result =
                emit::with_legacy_mul_zero_sign(false, || optimised(signed_finite(), sound));
            assert_eq!(guards(&call_result), 0, "sound={sound}");
            assert_eq!(
                stored(&call_result, &NEGATIVE_TIMES_ZERO),
                vec![0x8000_0000],
                "sound={sound}"
            );
        }
    }

    #[test]
    fn sound_mode_keeps_the_guard_under_a_capped_sum_of_inputs() {
        let legacy = stored(&corona(), &CORONA_OVERFLOW);
        assert_eq!(
            legacy,
            vec![0, 0],
            "the legacy sum and its cap are +0, not NaN and 65000"
        );
        let optimised_result = optimised(corona(), true);
        assert_eq!(guards(&optimised_result), 1);
        assert_eq!(stored(&optimised_result, &CORONA_OVERFLOW), legacy);
    }

    fn add_overflow() -> Module {
        let mut shader = Shader::new();
        let (left, right, c) = (shader.input(0), shader.input(1), shader.input(2));
        let big = shader.k(f32::from_bits(0x7f00_0000));
        let (sa, sb) = (shader.saturate(left), shader.saturate(right));
        let (x, y) = (shader.bin(Bin::Mul, sa, big), shader.bin(Bin::Mul, sb, big));
        let running_sum = shader.bin(Bin::Add, x, y);
        let weight = shader.saturate(c);
        let legacy_mul_result = shader.legacy_mul(running_sum, weight);
        shader.store(legacy_mul_result)
    }

    #[test]
    fn a_sum_of_two_halves_of_the_range_may_overflow() {
        assert_kept(add_overflow, &[1.0, 1.0, 0.0]);
    }

    fn mul_overflow() -> Module {
        let mut shader = Shader::new();
        let (a, c) = (shader.input(0), shader.input(1));
        let factor = shader.k(1e15);
        let sa = shader.saturate(a);
        let x = shader.bin(Bin::Mul, sa, factor);
        let x2 = shader.bin(Bin::Mul, x, x);
        let x3 = shader.bin(Bin::Mul, x2, x);
        let weight = shader.saturate(c);
        let legacy_mul_result = shader.legacy_mul(x3, weight);
        shader.store(legacy_mul_result)
    }

    #[test]
    fn a_cube_of_a_bounded_value_may_overflow() {
        assert_kept(mul_overflow, &[1.0, 0.0]);
    }

    fn doubling_loop() -> Module {
        let mut shader = Shader::new();
        let (first, c) = (shader.input(0), shader.input(1));
        let factor = shader.k(1e15);
        let sa = shader.saturate(first);
        let begin = shader.bin(Bin::Mul, sa, factor);
        let (record, content, exit) = (shader.b, shader.m.new_block(), shader.m.new_block());
        shader.m.terminate(record, Term::Br(content));
        shader.b = content;
        let accumulated = shader.m.phi(content, shader.f32t);
        let phi_result = shader.m.phi(content, shader.i32t);
        let half = shader.k(0.5);
        let following = shader.bin(Bin::SDiv, accumulated, half);
        let single = shader.m.i32(1);
        let n1 = shader.bin(Bin::Add, phi_result, single);
        let limit = shader.m.i32(200);
        let more = shader.m.cmp(content, pred::SLT, n1, limit);
        shader
            .m
            .terminate(content, Term::CondBr(more, content, exit));
        let zero = shader.m.i32(0);
        shader
            .m
            .set_phi(accumulated, vec![(begin, record), (following, content)]);
        shader
            .m
            .set_phi(phi_result, vec![(zero, record), (n1, content)]);
        shader.b = exit;
        let weight = shader.saturate(c);
        let legacy_mul_result = shader.legacy_mul(following, weight);
        shader.store(legacy_mul_result)
    }

    #[test]
    fn a_join_that_keeps_growing_is_widened_to_unbounded() {
        assert_kept(doubling_loop, &[1.0, 0.0]);
    }

    fn capped_input() -> Module {
        let mut shader = Shader::new();
        let (a, c) = (shader.input_bits(0), shader.input(1));
        let limit = shader.k(65000.0);
        let capped = shader.fmin(limit, a);
        let weight = shader.saturate(c);
        let legacy_mul_result = shader.legacy_mul(capped, weight);
        shader.store(legacy_mul_result)
    }

    #[test]
    fn a_min_with_a_constant_bounds_only_the_top() {
        assert_kept(capped_input, &[f32::NEG_INFINITY, 0.0]);
    }

    fn texture_read() -> Module {
        let mut shader = Shader::new();
        let (t, c) = (shader.texel(0), shader.input(1));
        let weight = shader.saturate(c);
        let legacy_mul_result = shader.legacy_mul(t, weight);
        shader.store(legacy_mul_result)
    }

    #[test]
    fn a_texel_of_an_unknown_format_is_unbounded() {
        assert_kept(texture_read, &[f32::INFINITY, 0.0]);
    }

    fn clamped_operands() -> Module {
        let mut shader = Shader::new();
        let (left, right) = (shader.input(0), shader.input(1));
        let (four, single, low, high) =
            (shader.k(4.0), shader.k(1.0), shader.k(-8.0), shader.k(8.0));
        let sa = shader.saturate(left);
        let scaled = shader.bin(Bin::Mul, sa, four);
        let x = shader.bin(Bin::Add, scaled, single);
        let floor = shader.fmax(right, low);
        let y = shader.fmin(floor, high);
        let legacy_mul_result = shader.legacy_mul(x, y);
        shader.store(legacy_mul_result)
    }

    #[test]
    fn sound_mode_strips_a_guard_over_clamped_operands() {
        let inf = f32::INFINITY;
        assert_stripped(
            clamped_operands,
            &[
                &[0.5, 3.0],
                &[f32::NAN, inf],
                &[inf, -inf],
                &[2.0, 0.0],
                &[-3.0, f32::NAN],
                &[1e30, -1e30],
            ],
        );
    }

    fn bounded_loop() -> Module {
        let mut shader = Shader::new();
        let (first, c) = (shader.input(0), shader.input(1));
        let begin = shader.saturate(first);
        let (record, content, exit) = (shader.b, shader.m.new_block(), shader.m.new_block());
        shader.m.terminate(record, Term::Br(content));
        shader.b = content;
        let accumulated = shader.m.phi(content, shader.f32t);
        let phi_result = shader.m.phi(content, shader.i32t);
        let (half, quarter) = (shader.k(0.5), shader.k(0.25));
        let decayed = shader.bin(Bin::Mul, accumulated, half);
        let fed = shader.bin(Bin::Add, decayed, quarter);
        let following = shader.saturate(fed);
        let single = shader.m.i32(1);
        let n1 = shader.bin(Bin::Add, phi_result, single);
        let limit = shader.m.i32(20);
        let more = shader.m.cmp(content, pred::SLT, n1, limit);
        shader
            .m
            .terminate(content, Term::CondBr(more, content, exit));
        let zero = shader.m.i32(0);
        shader
            .m
            .set_phi(accumulated, vec![(begin, record), (following, content)]);
        shader
            .m
            .set_phi(phi_result, vec![(zero, record), (n1, content)]);
        shader.b = exit;
        let low = shader.k(-2.0);
        let floor = shader.fmax(c, low);
        let weight = shader.fmin(floor, half);
        let legacy_mul_result = shader.legacy_mul(following, weight);
        shader.store(legacy_mul_result)
    }

    #[test]
    fn sound_mode_strips_a_guard_over_a_join_that_settles() {
        let inf = f32::INFINITY;
        assert_stripped(
            bounded_loop,
            &[&[0.3, 0.4], &[inf, -inf], &[f32::NAN, inf], &[-1.0, 0.0]],
        );
    }
}
