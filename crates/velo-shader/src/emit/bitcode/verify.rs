use super::bin_flags::OBO_NSW;
use super::bin_flags::OBO_NUW;
use super::{Bin, Cast, Module, Op, Term, Ty, TypeDef, V, for_each_operand, pred, successors};
use std::fmt;
use std::fmt::Formatter;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fault {
    pub(crate) block: Option<usize>,
    pub(crate) inst: Option<u32>,
    pub(crate) rule: &'static str,
}

impl fmt::Display for Fault {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.rule)?;
        if let Some(this_block) = self.block {
            write!(formatter, " in block {this_block}")?;
        }
        if let Some(instruction) = self.inst {
            write!(formatter, " at %{instruction}")?;
        }
        Ok(())
    }
}

type Checked = Result<(), Fault>;

fn fault(block: Option<usize>, instruction: Option<u32>, rule: &'static str) -> Fault {
    Fault {
        block,
        inst: instruction,
        rule,
    }
}

impl Module {
    pub(crate) fn verify(&self) -> Checked {
        self.verify_ranges()?;
        let (rpo, predicates, idom) = self.analyze();
        let place = self.verify_placement()?;
        let read = self.live();
        let reachable = {
            let mut r = vec![false; self.blocks.len()];
            rpo.iter().for_each(|&this_rpo| r[this_rpo] = true);
            r
        };
        let dominates = |number: usize, mut this_number: usize| loop {
            if number == this_number {
                return true;
            }
            if this_number == 0 || idom[this_number] == usize::MAX {
                return false;
            }
            this_number = idom[this_number];
        };
        let available_at_end = |v: V, number: usize| match v {
            V::Inst(instruction) => place[instruction as usize]
                .is_some_and(|(d, _)| reachable[d] && dominates(d, number)),
            _ => true,
        };
        for &item in &rpo {
            let block = &self.blocks[item];
            for (index, &i) in block.phis.iter().chain(&block.body).enumerate() {
                let location = |rule| fault(Some(item), Some(i), rule);
                let inst = &self.insts[i as usize];
                let is_phi = matches!(inst.op, Op::Phi(_));
                if is_phi != (index < block.phis.len()) {
                    return Err(location("phi placement"));
                }
                if let Op::Phi(inc) = &inst.op
                    && read[i as usize]
                {
                    if predicates[item].is_empty() {
                        return Err(location("live phi in a block without predecessors"));
                    }
                    let mut origin: Vec<usize> = inc.iter().map(|this_inc| this_inc.1).collect();
                    let mut predicate = predicates[item].clone();
                    origin.sort_unstable();
                    predicate.sort_unstable();
                    predicate.dedup();
                    if origin != predicate {
                        return Err(location("phi incoming blocks differ from predecessors"));
                    }
                    if !inc
                        .iter()
                        .all(|&(this_item, inner_item)| available_at_end(this_item, inner_item))
                    {
                        return Err(location(
                            "phi incoming value not available at predecessor end",
                        ));
                    }
                } else if !is_phi {
                    let mut dominated = true;
                    for_each_operand(&inst.op, |v| {
                        dominated &= match v {
                            V::Inst(instruction) => match place[instruction as usize] {
                                Some((d, position)) if d == item => position < index,
                                Some((d, _)) => reachable[d] && dominates(d, item),
                                None => false,
                            },
                            _ => true,
                        };
                    });
                    if !dominated {
                        return Err(location("operand does not dominate use"));
                    }
                }
                self.verify_types(inst.ty, &inst.op).map_err(location)?;
            }
            match block.term {
                None => return Err(fault(Some(item), None, "missing terminator")),
                Some(Term::CondBr(c, ..)) => {
                    if !available_at_end(c, item) {
                        return Err(fault(
                            Some(item),
                            None,
                            "branch condition does not dominate branch",
                        ));
                    }
                    if !self.ty_is_int(self.type_of(c), 1) {
                        return Err(fault(Some(item), None, "branch condition is not i1"));
                    }
                }
                _ => {}
            }
        }
        self.verify_side_tables(&place, &reachable)
    }

    fn verify_ranges(&self) -> Checked {
        let block_count = self.blocks.len();
        if block_count == 0 {
            return Err(fault(None, None, "no entry block"));
        }
        let value_in_range = |v: V| match v {
            V::Global(global) => (global as usize) < self.globals.len(),
            V::Func(function) => (function as usize) < self.funcs.len(),
            V::Const(i) => (i as usize) < self.consts.len(),
            V::Inst(instruction) => (instruction as usize) < self.insts.len(),
        };
        let ty_in_range = |t: Ty| (t.0 as usize) < self.types.len();
        for (index, block) in self.blocks.iter().enumerate() {
            if successors(block.term)
                .iter()
                .any(|&item| item >= block_count)
            {
                return Err(fault(Some(index), None, "branch target out of range"));
            }
            if let Some(Term::CondBr(c, ..)) = block.term
                && !value_in_range(c)
            {
                return Err(fault(Some(index), None, "branch condition out of range"));
            }
            for &item in block.phis.iter().chain(&block.body) {
                let location = |rule| fault(Some(index), Some(item), rule);
                let Some(instruction) = self.insts.get(item as usize) else {
                    return Err(location("instruction id out of range"));
                };
                if !ty_in_range(instruction.ty) {
                    return Err(location("result type out of range"));
                }
                let mut succeeded = true;
                for_each_operand(&instruction.op, |v| succeeded &= value_in_range(v));
                if !succeeded {
                    return Err(location("operand out of range"));
                }
                match &instruction.op {
                    Op::Phi(inc) if inc.iter().any(|&(_, this_item)| this_item >= block_count) => {
                        return Err(location("phi incoming block out of range"));
                    }
                    Op::Call(f, _) if *f as usize >= self.funcs.len() => {
                        return Err(location("callee out of range"));
                    }
                    Op::Gep(t, ..) if !ty_in_range(*t) => {
                        return Err(location("gep type out of range"));
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn verify_placement(&self) -> Result<Vec<Option<(usize, usize)>>, Fault> {
        let mut place: Vec<Option<(usize, usize)>> = vec![None; self.insts.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            for (this_index, &i) in block.phis.iter().chain(&block.body).enumerate() {
                if place[i as usize].replace((index, this_index)).is_some() {
                    return Err(fault(Some(index), Some(i), "instruction placed twice"));
                }
            }
        }
        Ok(place)
    }

    fn ty_def(&self, t: Ty) -> &TypeDef {
        &self.types[t.0 as usize]
    }

    fn ty_is_int(&self, t: Ty, bit_pattern: u32) -> bool {
        *self.ty_def(t) == TypeDef::Int(bit_pattern)
    }

    fn ty_int_bits(&self, t: Ty) -> Option<u32> {
        match self.ty_def(t) {
            TypeDef::Int(int) => Some(*int),
            _ => None,
        }
    }

    fn ty_float_bits(&self, t: Ty) -> Option<u32> {
        match self.ty_def(t) {
            TypeDef::Half => Some(16),
            TypeDef::Float => Some(32),
            TypeDef::Double => Some(64),
            _ => None,
        }
    }

    fn ty_scalar_bits(&self, t: Ty) -> Option<u32> {
        self.ty_int_bits(t).or_else(|| self.ty_float_bits(t))
    }

    fn ty_pointee(&self, t: Ty) -> Option<Ty> {
        match self.ty_def(t) {
            TypeDef::Ptr(p, _) => Some(*p),
            _ => None,
        }
    }

    fn verify_types(&self, ty: Ty, operation: &Op) -> Result<(), &'static str> {
        let of = |v: V| self.type_of(v);
        let need = |succeeded: bool, rule: &'static str| if succeeded { Ok(()) } else { Err(rule) };
        match operation {
            Op::Bin(bin, left, right, flag_bits) => {
                need(
                    of(*left) == ty && of(*right) == ty,
                    "binary operand types differ from result",
                )?;
                if self.ty_float_bits(ty).is_some() {
                    need(
                        matches!(bin, Bin::Add | Bin::Sub | Bin::Mul | Bin::SDiv),
                        "binary opcode has no float form",
                    )
                } else {
                    need(
                        self.ty_int_bits(ty).is_some(),
                        "binary result is not a scalar",
                    )?;
                    need(
                        *flag_bits & !(OBO_NUW | OBO_NSW) == 0,
                        "integer binary carries float flags",
                    )
                }
            }
            Op::Cast(cast, v) => self.verify_cast(*cast, of(*v), ty),
            Op::Cmp(p, left, right) => {
                need(of(*left) == of(*right), "compare operand types differ")?;
                need(self.ty_is_int(ty, 1), "compare result is not i1")?;
                if self.ty_float_bits(of(*left)).is_some() {
                    need(
                        (pred::FALSE..=pred::TRUE).contains(p),
                        "integer predicate on floats",
                    )
                } else {
                    need(
                        self.ty_int_bits(of(*left)).is_some(),
                        "compare of a non-scalar",
                    )?;
                    need(
                        (pred::EQ..=pred::SLE).contains(p),
                        "float predicate on integers",
                    )
                }
            }
            Op::Select(c, t, f) => {
                need(self.ty_is_int(of(*c), 1), "select condition is not i1")?;
                need(
                    of(*t) == ty && of(*f) == ty,
                    "select arm types differ from result",
                )
            }
            Op::Extract(first, index) => {
                let field = match self.ty_def(of(*first)) {
                    TypeDef::Struct(_, fields) => fields.get(*index as usize).copied(),
                    TypeDef::Array(n, t) | TypeDef::Vector(n, t) if index < n => Some(*t),
                    _ => None,
                };
                need(field == Some(ty), "extract index or type mismatch")
            }
            Op::Call(f, arguments) => {
                let TypeDef::Func(ret, parameters) = self.ty_def(self.funcs[*f as usize].ty) else {
                    return Err("callee is not a function");
                };
                need(*ret == ty, "call result type differs from callee return")?;
                need(
                    parameters.len() == arguments.len(),
                    "call argument count differs from callee",
                )?;
                need(
                    parameters
                        .iter()
                        .zip(arguments)
                        .all(|(&parameter, &argument)| of(argument) == parameter),
                    "call argument type differs from callee",
                )
            }
            Op::Phi(inc) => need(
                inc.iter().all(|&(item, _)| of(item) == ty),
                "phi incoming type differs from result",
            ),
            Op::Gep(t, p, index) => {
                need(
                    self.ty_pointee(of(*p)) == Some(*t),
                    "gep source pointee differs",
                )?;
                need(self.ty_pointee(ty).is_some(), "gep result is not a pointer")?;
                need(
                    index
                        .iter()
                        .all(|&this_index| self.ty_int_bits(of(this_index)).is_some()),
                    "gep index is not an integer",
                )?;
                let TypeDef::Ptr(_, space) = *self.ty_def(of(*p)) else {
                    return Err("gep source is not a pointer");
                };
                let indexed = self.gep_indexed(*t, index.get(1..).unwrap_or_default())?;
                need(
                    *self.ty_def(ty) == TypeDef::Ptr(indexed, space),
                    "gep result differs from the indexed pointer",
                )
            }
            Op::Load(load) => need(
                self.ty_pointee(of(*load)) == Some(ty),
                "load type differs from pointee",
            ),
            Op::Store(p, v) => {
                need(
                    self.ty_pointee(of(*p)) == Some(of(*v)),
                    "store value differs from pointee",
                )?;
                need(self.is_void(ty), "store has a result")
            }
            Op::AtomicRmw(_, p, v) => {
                need(
                    self.ty_pointee(of(*p)) == Some(of(*v)),
                    "atomic value differs from pointee",
                )?;
                need(of(*v) == ty, "atomic result differs from value")
            }
            Op::CmpXchg(p, e, n) => {
                need(
                    self.ty_pointee(of(*p)) == Some(of(*n)) && of(*e) == of(*n),
                    "cmpxchg operand types differ",
                )?;
                let pair_ok = matches!(self.ty_def(ty), TypeDef::Struct(None, f) if f.len() == 2 && f[0] == of(*n) && self.ty_is_int(f[1], 1));
                need(pair_ok, "cmpxchg result is not {value, i1}")
            }
        }
    }

    fn gep_indexed(&self, mut t: Ty, steps: &[V]) -> Result<Ty, &'static str> {
        for &step in steps {
            t = match self.ty_def(t) {
                TypeDef::Array(_, element) => *element,
                TypeDef::Struct(_, fields) => {
                    let field = self.int_k(step).and_then(|(_, k)| usize::try_from(k).ok());
                    *field
                        .and_then(|this_field| fields.get(this_field))
                        .ok_or("gep struct index is not a constant field")?
                }
                _ => return Err("gep indexes into a scalar"),
            };
        }
        Ok(t)
    }

    fn verify_cast(&self, cast: Cast, origin: Ty, destination: Ty) -> Result<(), &'static str> {
        let (fi, ti) = (self.ty_int_bits(origin), self.ty_int_bits(destination));
        let (ff, tf) = (self.ty_float_bits(origin), self.ty_float_bits(destination));
        let succeeded = match cast {
            Cast::Trunc => matches!((fi, ti), (Some(a), Some(b)) if a > b),
            Cast::ZExt | Cast::SExt => matches!((fi, ti), (Some(a), Some(b)) if a < b),
            Cast::FpToUi | Cast::FpToSi => ff.is_some() && ti.is_some(),
            Cast::UiToFp | Cast::SiToFp => fi.is_some() && tf.is_some(),
            Cast::FpTrunc => matches!((ff, tf), (Some(a), Some(b)) if a > b),
            Cast::FpExt => matches!((ff, tf), (Some(a), Some(b)) if a < b),
            Cast::Bitcast => match (
                self.ty_scalar_bits(origin),
                self.ty_scalar_bits(destination),
            ) {
                (Some(left), Some(right)) => left == right,
                _ => self.ty_pointee(origin).is_some() && self.ty_pointee(destination).is_some(),
            },
        };
        if succeeded {
            Ok(())
        } else {
            Err("cast between incompatible types")
        }
    }

    fn verify_side_tables(&self, place: &[Option<(usize, usize)>], reachable: &[bool]) -> Checked {
        let alive = |number: u32| {
            place
                .get(number as usize)
                .copied()
                .flatten()
                .is_some_and(|(b, _)| reachable[b])
        };
        let operation_of = |number: u32| &self.insts[number as usize].op;
        let record = |number: u32, table: &'static str, category: fn(&Op) -> bool| {
            if number as usize >= self.insts.len() {
                return Err(fault(None, Some(number), table));
            }
            if alive(number) && !category(operation_of(number)) {
                return Err(fault(
                    place[number as usize].map(|item| item.0),
                    Some(number),
                    table,
                ));
            }
            Ok(())
        };
        let is_select = |op: &Op| matches!(op, Op::Select(..));
        let is_add = |op: &Op| matches!(op, Op::Bin(Bin::Add, ..));
        let is_product = |op: &Op| matches!(op, Op::Bin(Bin::Mul, ..));
        let is_cmp = |op: &Op| matches!(op, Op::Cmp(..));
        let mut sites: Vec<u32> = self.legacy_mul_sites.iter().copied().collect();
        sites.sort_unstable();
        for site in sites {
            record(site, "stale legacy_mul_sites entry", is_select)?;
        }
        for &legacy_mul_guard in &self.legacy_mul_guards {
            record(legacy_mul_guard, "stale legacy_mul_guards entry", is_select)?;
        }
        for &(add, prod) in &self.legacy_mad_sites {
            record(add, "stale legacy_mad_sites add", is_add)?;
            record(prod, "stale legacy_mad_sites product", is_product)?;
        }
        for &fmad_candidate in &self.fmad_candidates {
            record(fmad_candidate, "stale fmad_candidates entry", is_add)?;
        }
        for &loop_limit_guard in &self.loop_limit_guards {
            record(loop_limit_guard, "stale loop_limit_guards entry", is_cmp)?;
        }
        let block_count = self.blocks.len();
        let mut quads: Vec<usize> = self.whole_quad.iter().copied().collect();
        quads.sort_unstable();
        if let Some(&this_quads) = quads.iter().find(|&&quad| quad >= block_count) {
            return Err(fault(
                Some(this_quads),
                None,
                "whole_quad block out of range",
            ));
        }
        for &(item, base, _, data_word) in &self.table_words {
            let in_range = |v: V| !matches!(v, V::Inst(i) if i as usize >= self.insts.len());
            if item >= block_count || !in_range(base) || !in_range(data_word) {
                return Err(fault(Some(item), None, "table_words entry out of range"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Bin, Cast, Module, Op, Term, V, pred};

    fn shell() -> (Module, usize, usize) {
        let mut module = Module::default();
        let void = module.void();
        let fty = module.func_ty(void, vec![]);
        module.ptr(fty);
        module.function("main", fty, None, true);
        let record = module.new_block();
        let exit = module.new_block();
        (module, record, exit)
    }

    fn diamond() -> (Module, [usize; 4], V, V) {
        let (mut m, record, join) = shell();
        let left = m.new_block();
        let right = m.new_block();
        let i32t = m.int(32);
        let single = m.i32(1);
        let zero = m.i32(0);
        let cmp_result = m.cmp(record, pred::EQ, single, zero);
        let bin_result = m.bin(left, Bin::Add, single, single);
        let phi = m.phi(join, i32t);
        m.set_phi(phi, vec![(bin_result, left), (zero, right)]);
        m.bin(join, Bin::Add, phi, single);
        m.terminate(record, Term::CondBr(cmp_result, left, right));
        m.terminate(left, Term::Br(join));
        m.terminate(right, Term::Br(join));
        m.terminate(join, Term::Ret);
        (m, [record, left, right, join], bin_result, phi)
    }

    fn rule(module: &Module) -> &'static str {
        module
            .verify()
            .expect_err("verify accepted a malformed module")
            .rule
    }

    fn inst(v: V) -> u32 {
        let V::Inst(instruction) = v else {
            panic!("not an instruction")
        };
        instruction
    }

    #[test]
    fn verify_accepts_well_formed_diamond() {
        let (m, ..) = diamond();
        assert_eq!(m.verify(), Ok(()));
    }

    #[test]
    fn verify_rejects_missing_terminator() {
        let (mut m, [_, _, _, join], ..) = diamond();
        m.blocks[join].term = None;
        assert_eq!(rule(&m), "missing terminator");
    }

    #[test]
    fn verify_rejects_branch_target_out_of_range() {
        let (mut m, [_, left, ..], ..) = diamond();
        m.blocks[left].term = Some(Term::Br(99));
        assert_eq!(rule(&m), "branch target out of range");
    }

    #[test]
    fn verify_rejects_use_not_dominated_by_def() {
        let (mut m, [_, _, right, _], l, _) = diamond();
        let single = m.i32(1);
        m.bin(right, Bin::Add, l, single);
        assert_eq!(rule(&m), "operand does not dominate use");
    }

    #[test]
    fn verify_rejects_use_before_def_in_one_block() {
        let (mut m, [_, left, ..], l, _) = diamond();
        let single = m.i32(1);
        let later = m.bin(left, Bin::Add, l, single);
        let content = &mut m.blocks[left].body;
        content.swap(0, 1);
        assert_eq!(inst(later), content[0]);
        assert_eq!(rule(&m), "operand does not dominate use");
    }

    #[test]
    fn verify_rejects_phi_missing_predecessor() {
        let (mut m, [_, left, ..], l, phi) = diamond();
        m.set_phi(phi, vec![(l, left)]);
        assert_eq!(rule(&m), "phi incoming blocks differ from predecessors");
    }

    #[test]
    fn verify_tolerates_unread_phi_missing_a_predecessor() {
        let (mut m, [_, left, _, join], l, phi) = diamond();
        m.set_phi(phi, vec![(l, left)]);
        m.blocks[join].body.clear();
        assert_eq!(m.verify(), Ok(()));
    }

    #[test]
    fn verify_rejects_unread_phi_with_wrong_type() {
        let (mut m, [_, left, right, join], _, phi) = diamond();
        let f32_result = m.f32(0);
        m.set_phi(phi, vec![(f32_result, left), (f32_result, right)]);
        m.blocks[join].body.clear();
        assert_eq!(rule(&m), "phi incoming type differs from result");
    }

    #[test]
    fn verify_rejects_phi_value_unavailable_on_edge() {
        let (mut m, [_, left, right, _], l, phi) = diamond();
        let zero = m.i32(0);
        m.set_phi(phi, vec![(zero, left), (l, right)]);
        assert_eq!(
            rule(&m),
            "phi incoming value not available at predecessor end"
        );
    }

    #[test]
    fn verify_rejects_phi_after_body() {
        let (mut m, [_, _, _, join], ..) = diamond();
        let block = &mut m.blocks[join];
        let pop_result = block.phis.pop().unwrap();
        block.body.insert(0, pop_result);
        assert_eq!(rule(&m), "phi placement");
    }

    #[test]
    fn verify_rejects_instruction_placed_twice() {
        let (mut m, [_, _, right, _], l, _) = diamond();
        m.blocks[right].body.push(inst(l));
        assert_eq!(rule(&m), "instruction placed twice");
    }

    #[test]
    fn verify_rejects_binary_type_mismatch() {
        let (mut m, [_, left, ..], ..) = diamond();
        let single = m.i32(1);
        let f32_result = m.f32(0x3f80_0000);
        m.bin(left, Bin::Add, single, f32_result);
        assert_eq!(rule(&m), "binary operand types differ from result");
    }

    #[test]
    fn verify_rejects_integer_only_opcode_on_floats() {
        let (mut m, [_, left, ..], ..) = diamond();
        let f32_result = m.f32(0x3f80_0000);
        m.bin(left, Bin::Shl, f32_result, f32_result);
        assert_eq!(rule(&m), "binary opcode has no float form");
    }

    #[test]
    fn verify_rejects_non_i1_branch_condition() {
        let (mut m, [record, left, right, _], ..) = diamond();
        let single = m.i32(1);
        m.blocks[record].term = Some(Term::CondBr(single, left, right));
        assert_eq!(rule(&m), "branch condition is not i1");
    }

    #[test]
    fn verify_rejects_non_i1_select_condition() {
        let (mut m, [_, left, ..], l, _) = diamond();
        let single = m.i32(1);
        m.select(left, single, l, single);
        assert_eq!(rule(&m), "select condition is not i1");
    }

    #[test]
    fn verify_rejects_widening_trunc() {
        let (mut m, [_, left, ..], l, _) = diamond();
        let i64t = m.int(64);
        m.cast(left, Cast::Trunc, l, i64t);
        assert_eq!(rule(&m), "cast between incompatible types");
    }

    #[test]
    fn verify_rejects_float_predicate_on_integers() {
        let (mut m, [_, left, ..], l, _) = diamond();
        let single = m.i32(1);
        m.cmp(left, pred::OLT, l, single);
        assert_eq!(rule(&m), "float predicate on integers");
    }

    #[test]
    fn verify_rejects_call_argument_mismatch() {
        let (mut m, [_, left, ..], ..) = diamond();
        let i32t = m.int(32);
        let fty = m.func_ty(i32t, vec![i32t]);
        let function_result = m.function("dx.op.probe", fty, None, false);
        let fl = m.f32(0);
        m.call(left, function_result, vec![fl]);
        assert_eq!(rule(&m), "call argument type differs from callee");
    }

    #[test]
    fn verify_rejects_stale_side_table_kind() {
        let (mut m, _, l, _) = diamond();
        m.mark_legacy_mul_guard(l);
        assert_eq!(rule(&m), "stale legacy_mul_guards entry");
    }

    #[test]
    fn verify_accepts_side_table_entry_whose_instruction_was_removed() {
        let (mut m, [_, left, right, _], l, phi) = diamond();
        let zero = m.i32(0);
        m.set_phi(phi, vec![(zero, left), (zero, right)]);
        m.blocks[left].body.clear();
        m.mark_legacy_mul_guard(l);
        assert_eq!(m.verify(), Ok(()));
    }

    #[test]
    fn verify_rejects_side_table_id_out_of_range() {
        let (mut m, ..) = diamond();
        m.loop_limit_guards.push(10_000);
        assert_eq!(rule(&m), "stale loop_limit_guards entry");
    }

    #[test]
    fn forgetting_a_rewritten_instruction_drops_every_hint_that_names_it() {
        let mut module = Module::default();
        module.legacy_mul_sites.extend([1, 2]);
        module.legacy_mul_guards.extend([1, 2]);
        module.legacy_mad_sites.extend([(1, 3), (3, 1), (2, 3)]);
        module.fmad_candidates.extend([1, 2]);
        module.loop_limit_guards.extend([1, 2]);

        module.forget_hints(|identifier| identifier == 1);
        assert_eq!(
            module.legacy_mul_sites.iter().copied().collect::<Vec<_>>(),
            [2]
        );
        assert_eq!(module.legacy_mul_guards, [2]);
        assert_eq!(module.legacy_mad_sites, [(2, 3)]);
        assert_eq!(module.fmad_candidates, [2]);
        assert_eq!(module.loop_limit_guards, [2]);
    }

    #[test]
    fn verify_rejects_whole_quad_block_out_of_range() {
        let (mut m, ..) = diamond();
        m.mark_whole_quad(42);
        assert_eq!(rule(&m), "whole_quad block out of range");
    }

    fn with_unreachable_block() -> (Module, usize, usize, V) {
        let (mut m, record, exit) = shell();
        let dead = m.new_block();
        let single = m.i32(1);
        let x = m.bin(dead, Bin::Add, single, single);
        m.terminate(record, Term::Br(exit));
        m.terminate(exit, Term::Ret);
        m.terminate(dead, Term::Br(exit));
        (m, exit, dead, x)
    }

    #[test]
    fn verify_rejects_reachable_use_of_unreachable_def() {
        let (mut m, exit, _, x) = with_unreachable_block();
        let single = m.i32(1);
        m.bin(exit, Bin::Add, x, single);
        assert_eq!(rule(&m), "operand does not dominate use");
    }

    #[test]
    fn verify_skips_dominance_inside_unreachable_blocks() {
        let (mut m, _, dead, x) = with_unreachable_block();
        let single = m.i32(1);
        let y = m.bin(dead, Bin::Add, x, single);
        m.blocks[dead].body.swap(0, 1);
        assert!(matches!(m.insts[inst(y) as usize].op, Op::Bin(..)));
        assert_eq!(m.verify(), Ok(()));
    }

    #[test]
    fn verify_rejects_live_phi_in_the_entry_block() {
        let (mut m, record, exit) = shell();
        let i32t = m.int(32);
        let single = m.i32(1);
        let phi = m.phi(record, i32t);
        m.bin(record, Bin::Add, phi, single);
        m.terminate(record, Term::Br(exit));
        m.terminate(exit, Term::Ret);
        assert_eq!(rule(&m), "live phi in a block without predecessors");
    }

    #[test]
    fn verify_accepts_an_unread_phi_in_the_entry_block() {
        let (mut m, record, exit) = shell();
        let i32t = m.int(32);
        m.phi(record, i32t);
        m.terminate(record, Term::Br(exit));
        m.terminate(exit, Term::Ret);
        assert_eq!(m.verify(), Ok(()));
    }

    fn lds_element() -> (Module, u32) {
        let (mut m, record, exit) = shell();
        let i32t = m.int(32);
        let arr = m.array(16, i32t);
        let lds = m.global("lds", arr, 3);
        let two = m.i32(2);
        let element_result = m.element(record, lds, two);
        m.load(record, element_result);
        m.terminate(record, Term::Br(exit));
        m.terminate(exit, Term::Ret);
        (m, inst(element_result))
    }

    #[test]
    fn verify_accepts_a_gep_to_the_indexed_element() {
        let (m, _) = lds_element();
        assert_eq!(m.verify(), Ok(()));
    }

    #[test]
    fn verify_rejects_a_gep_result_in_another_address_space() {
        let (mut m, p) = lds_element();
        let i32t = m.int(32);
        m.insts[p as usize].ty = m.ptr_in(i32t, 0);
        assert_eq!(rule(&m), "gep result differs from the indexed pointer");
    }

    #[test]
    fn verify_rejects_a_gep_result_with_another_pointee() {
        let (mut m, p) = lds_element();
        let f32t = m.float();
        m.insts[p as usize].ty = m.ptr_in(f32t, 3);
        assert_eq!(rule(&m), "gep result differs from the indexed pointer");
    }
}
