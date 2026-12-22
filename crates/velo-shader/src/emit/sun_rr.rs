use super::super::sites::sun_shadows::{self, RR_ON, USER_SUN_RR, USER_SUN_SEED, WordOp, Words};
use super::{Bin, Fields, Inst, Lower, Operand, Reg, RootType, V, Value, pred};
use crate::ir::Program;

const FOUR: u8 = 246;
const ONE: u8 = 242;
const SEVEN: u8 = 135;
const WIDTH_SCALE: u32 = 0x3caa_aaab;
const NOISE_X: u32 = 0x7f;
const NOISE_Y: u32 = 0x3f80;

#[derive(Clone, Copy)]
enum Raw {
    Cap,
    Width,
    Noise(Value, Value),
}

#[cfg(test)]
thread_local! {
    static FOUND: std::cell::RefCell<[std::collections::BTreeSet<usize>; 3]> = std::cell::RefCell::default();
}

struct Emit<'l, 'a>(&'l mut Lower<'a>);

impl Words for Emit<'_, '_> {
    type W = V;

    fn word(&mut self, number: u32) -> V {
        self.0.s.m.i32(number)
    }

    fn op(&mut self, word_operation: WordOp, first: V, second: V) -> V {
        let operation = match word_operation {
            WordOp::Add => Bin::Add,
            WordOp::Mul => Bin::Mul,
            WordOp::Shl => Bin::Shl,
            WordOp::LShr => Bin::LShr,
            WordOp::Or => Bin::Or,
            WordOp::Xor => Bin::Xor,
            WordOp::And => Bin::And,
        };
        let current = self.0.cur;
        self.0.s.m.bin(current, operation, first, second)
    }
}

impl<'a> Lower<'a> {
    pub(super) fn sun_rr_write(&mut self, instruction: &Inst, reg: Reg, x: V) -> V {
        if !matches!(reg, Reg::V(_)) {
            return x;
        }
        let Some(raw_value) = self.sun_raw_site(instruction) else {
            return x;
        };
        let noise = match raw_value {
            Raw::Noise(px, py) => match (self.i32_of(px), self.i32_of(py)) {
                (Ok(px), Ok(py)) => Some((px, py)),
                _ => return x,
            },
            Raw::Cap | Raw::Width => None,
        };
        #[cfg(test)]
        FOUND.with(|n| {
            let category = match raw_value {
                Raw::Cap => 0,
                Raw::Width => 1,
                Raw::Noise(..) => 2,
            };
            n.borrow_mut()[category].insert(instruction.machine.offset);
        });
        let float = self.s.m.type_of(x) == self.s.t.f32;
        let claimed = match (raw_value, noise) {
            (_, Some((px, py))) => {
                let random_seed = self.host_word(RootType::Other(USER_SUN_SEED), 0, 0);
                let index = if float { self.as_int(x) } else { x };
                let drawn = sun_shadows::raw_noise(&mut Emit(self), px, py, random_seed, index);
                if float { self.as_float(drawn) } else { drawn }
            }
            (Raw::Cap, _) if float => self.s.m.f32(1.0f32.to_bits()),
            (Raw::Cap, _) => self.s.m.i32(1.0f32.to_bits()),
            (_, _) if float => self.s.m.f32(0),
            (_, _) => self.s.m.i32(0),
        };
        let data_word = self.host_word(RootType::Other(USER_SUN_RR), 0, 0);
        let enabled = self.s.m.i32(RR_ON);
        let current = self.cur;
        let enabled = self.s.m.cmp(current, pred::EQ, data_word, enabled);
        self.s.m.select(current, enabled, claimed, x)
    }

    fn sun_raw_site(&self, instruction: &Inst) -> Option<Raw> {
        let Fields::Valu(valu) = &instruction.fields else {
            return None;
        };
        match instruction.name() {
            "v_cndmask_b32"
                if valu
                    .src
                    .starts_with(&[Operand::Const(FOUR), Operand::Const(ONE)]) =>
            {
                Some(Raw::Cap)
            }
            "v_mul_legacy_f32" if valu.src.contains(&Operand::Literal(WIDTH_SCALE)) => {
                Some(Raw::Width)
            }
            "v_or3_b32" => self.sun_noise(instruction, valu.dst, &valu.src),
            _ => None,
        }
    }

    fn sun_noise(
        &self,
        instruction: &Inst,
        target: Option<Operand>,
        source: &[Operand],
    ) -> Option<Raw> {
        let Some(Operand::Vector { reg: register, .. }) = target else {
            return None;
        };
        let output = instruction.write(Reg::V(register))?;
        if !self
            .readers(output)
            .any(|item| item.name() == "buffer_load_format_x")
        {
            return None;
        }
        let (mut x, mut y) = (None, None);
        for item in source {
            let &Operand::Vector { reg: register, .. } = item else {
                continue;
            };
            let definition = self.writer(register, instruction.read(Reg::V(register))?)?;
            if let Some(px) = masked(definition, NOISE_X) {
                x = Some(definition.read(Reg::V(px))?);
            } else if let Some(shifted) = masked(definition, NOISE_Y) {
                let shift = self.writer(shifted, definition.read(Reg::V(shifted))?)?;
                let Fields::Valu(valu) = &shift.fields else {
                    return None;
                };
                let [Operand::Const(SEVEN), Operand::Vector { reg: py, .. }] = valu.src[..] else {
                    return None;
                };
                if shift.name() != "v_lshlrev_b32" {
                    return None;
                }
                y = Some(shift.read(Reg::V(py))?);
            }
        }
        Some(Raw::Noise(x?, y?))
    }

    fn writer(&self, register: u8, value: Value) -> Option<&'a Inst> {
        let program: &'a Program = self.x.p;
        program
            .blocks
            .iter()
            .flat_map(|block| &block.insts)
            .find(|item| item.write(Reg::V(register)) == Some(value))
    }
}

fn masked(definition: &Inst, bit_mask: u32) -> Option<u8> {
    let Fields::Valu(valu) = &definition.fields else {
        return None;
    };
    match (definition.name(), &valu.src[..]) {
        ("v_and_b32", [Operand::Literal(m), Operand::Vector { reg: register, .. }])
            if *m == bit_mask =>
        {
            Some(*register)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::sites::sun_shadows::{self, Settings};
    use super::FOUND;
    use crate::native::RootType;

    #[test]
    fn every_full_rate_sun_program_takes_its_cap_width_and_noise_raw() {
        let Some(folder) = std::env::var_os("VELO_CORPUS_DXBC_DIR").map(std::path::PathBuf::from)
        else {
            eprintln!(
                "NOTICE: skipping every_full_rate_sun_program_takes_its_cap_width_and_noise_raw (no corpus; set VELO_CORPUS_DXBC_DIR to enforce)"
            );
            return;
        };
        let expected: [(u64, [u32; 3]); 8] = [
            (0x1250_dc06_56b3_c091, [3, 3, 6]),
            (0x43ce_3255_529b_200a, [2, 2, 4]),
            (0x534b_3645_dd34_4ab2, [0, 3, 6]),
            (0x8137_8347_8ebb_80e6, [3, 3, 6]),
            (0x8816_46f6_29ed_5b13, [0, 2, 4]),
            (0xb1e1_f8b5_8b12_a8bb, [2, 2, 4]),
            (0xe9c3_9e7e_fe3c_508d, [0, 2, 4]),
            (0xfb51_5ca9_5d69_4c18, [0, 3, 6]),
        ];
        assert_eq!(
            expected.map(|this_expected| this_expected.0),
            sun_shadows::RR_PROGRAMS
        );
        let host = |host_shader: &crate::emit::HostShader| {
            host_shader.user_data
                .iter()
                .filter(|u| matches!(u.root, RootType::Other(k) if k == sun_shadows::USER_SUN_RR || k == sun_shadows::USER_SUN_SEED))
                .count()
        };
        for (h, counts) in expected {
            let raw_bytes = std::fs::read(folder.join(format!("{h:016x}.dxbc"))).unwrap();
            for rr in [true, false] {
                FOUND.with(|n| n.take());
                let with_settings_result = sun_shadows::with_settings(
                    Settings {
                        rr,
                        ..Settings::DEFAULT
                    },
                    || crate::emit::translate(&raw_bytes).unwrap(),
                );
                let located = FOUND.with(|n| n.borrow().each_ref().map(|item| item.len() as u32));
                assert_eq!(located, if rr { counts } else { [0; 3] }, "{h:016x} {rr}");
                assert_eq!(
                    host(&with_settings_result),
                    if rr { 2 } else { 0 },
                    "{h:016x} {rr}"
                );
            }
        }
    }
}
