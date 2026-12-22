//! Whole-wave sections (decision 0003): code between `s_or_saveexec -1`
//! (or `s_nand_saveexec 0`) and the restore of the saved mask runs in every lane of the console's
//! wave, the inactive ones included, which is how the compiler expands
//! HLSL wave reductions and prefix sums (an identity put into the inactive
//! lanes with `v_cndmask`, then DPP, `v_permlanex16` and `v_readlane`
//! steps). A host lane that is elsewhere cannot run that code, so each
//! section is simulated on the console's lanes with symbolic values, and a
//! value it leaves is lowered by what it turned out to be: the reduction or
//! prefix of one operation over the lanes' (masked) inputs, which DXIL's
//! wave operations compute over the host's active lanes. No instruction
//! sequence is matched; any step the simulation does not model leaves the
//! values it writes unknown.

use crate::det::HashMap;
use crate::resource;

use crate::gfx10::{Dpp, Fields, NULL, Operand};
use crate::ir::{EXEC, Inst, Program, Reg, Value};

/// An associative operation and its identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Op {
    AddU,
    AddF,
    /// A sum of 16-bit floats in the low halves (`v_add_f16`), each addition rounded to 16
    /// bits: not associative, so only the balanced tree over the lanes in their order is
    /// followed (see [`buddies`]), which is how the compiler sums a wave.
    AddH,
    MinU,
    MaxU,
    MinI,
    MaxI,
    MinF,
    MaxF,
    Or,
    And,
    Xor,
}

impl Op {
    fn of(name: &str) -> Option<Op> {
        Some(match name {
            // the low dword of a 64-bit sum (`v_add_co_ci_u32` carries into
            // the high one) is the 32-bit sum of the low dwords
            "v_add_nc_u32" | "v_add_co_u32" => Op::AddU,
            "v_add_f32" => Op::AddF,
            "v_add_f16" => Op::AddH,
            "v_min_u32" => Op::MinU,
            "v_max_u32" => Op::MaxU,
            "v_min_i32" => Op::MinI,
            "v_max_i32" => Op::MaxI,
            "v_min_f32" => Op::MinF,
            "v_max_f32" => Op::MaxF,
            "v_or_b32" => Op::Or,
            "v_and_b32" => Op::And,
            "v_xor_b32" => Op::Xor,
            _ => return None,
        })
    }

    /// Whether `k` leaves the other operand unchanged.
    fn identity(self, number: u32) -> bool {
        match self {
            Op::AddU | Op::AddH | Op::Or | Op::Xor | Op::MaxU => number == 0,
            Op::AddF => number == 0 || number == 0x8000_0000,
            Op::MinU | Op::And => number == u32::MAX,
            Op::MinI => number == 0x7FFF_FFFF,
            Op::MaxI => number == 0x8000_0000,
            Op::MinF => number == 0x7F80_0000,
            Op::MaxF => number == 0xFF80_0000,
        }
    }

    /// Counting a lane twice changes the result.
    fn counts(self) -> bool {
        matches!(self, Op::AddU | Op::AddF | Op::AddH | Op::Xor)
    }
}

/// Whether the lane sets `a` and `b` are the two halves of one aligned run of lanes: lanes
/// 2k and 2k+1, then two such pairs side by side, and so on up to the two halves of the
/// wave. Sums joined only that way form the balanced tree over the lanes in their order,
/// whichever of the two a lane adds to the other (the addition is commutative).
fn buddies(number: u64, this_number: u64) -> bool {
    let count_ones_result = number.count_ones();
    if count_ones_result != this_number.count_ones()
        || !count_ones_result.is_power_of_two()
        || count_ones_result == 64
    {
        return false;
    }
    let run = |inner_number: u64| {
        let first = inner_number.trailing_zeros();
        (first.is_multiple_of(count_ones_result)
            && inner_number >> first == (1u64 << count_ones_result) - 1)
            .then_some(first)
    };
    match (run(number), run(this_number)) {
        (Some(x), Some(y)) => {
            x.min(y) % (2 * count_ones_result) == 0 && x.abs_diff(y) == count_ones_result
        }
        _ => false,
    }
}

/// A lane's value inside a section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sym {
    Unknown,
    K(u32),
    /// The lane's own value of a VGPR value from before the section.
    Own(Value),
    /// A uniform value from before the section.
    Uni(Value),
    /// `op` over `lanes` of `mask ? src : ident` (`op` none: one lane).
    Red {
        op: Option<Op>,
        src: Value,
        mask: Value,
        ident: u32,
        lanes: u64,
    },
    /// Low (`!high`) or high (`high`) 32 bits of the 64-bit float sum over
    /// `lanes` of `mask ? f64(lo, hi) : 0.0`.
    Red64F {
        lo: Value,
        hi: Value,
        mask: Value,
        lanes: u64,
        high: bool,
    },
}

/// What a value a section leaves holds in every lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shape {
    K(u32),
    Value(Value),
    /// The lane's own `mask ? src : ident`.
    Masked(Value, Value, u32),
    /// `op` over every lane.
    Active(Op, Value, Value, u32),
    /// Low (`!high`) or high (`high`) 32 bits of the 64-bit float sum over every lane.
    ActiveF64(Value, Value, Value, bool),
    /// `op` over the lanes below (`inclusive`: and including) each lane.
    Prefix(Op, Value, Value, u32, bool),
}

/// The section starting at instruction `start` of a block: its restore
/// index and the shapes of the values it writes.
pub(crate) struct Section {
    pub end: usize,
    pub shapes: HashMap<Value, Shape>,
}

/// Every whole-wave section of `block`, by start index.
pub(crate) fn sections(program: &Program, block: usize) -> HashMap<usize, Section> {
    let instructions = &program.blocks[block].insts;
    let wave: u32 = if program.wave64 { 64 } else { 32 };
    let mut output = HashMap::default();
    let mut i = 0;
    while i < instructions.len() {
        let inst = &instructions[i];
        // EXEC becomes every lane: `s_or_saveexec -1` or `s_nand_saveexec 0`.
        let everything = match inst.name() {
            "s_or_saveexec_b64" | "s_or_saveexec_b32" => Some(Operand::Const(193)),
            "s_nand_saveexec_b64" | "s_nand_saveexec_b32" => Some(Operand::Const(128)),
            _ => None,
        };
        let begin = everything.is_some_and(
            |k| matches!(&inst.fields, Fields::Sop { src, .. } if src.first() == Some(&k)),
        );
        let stored = match &inst.fields {
            Fields::Sop {
                dst: Some(Operand::Scalar { code, .. }),
                ..
            } if begin => inst.write(Reg::S(*code)),
            _ => None,
        };
        let Some(stored) = stored else {
            i += 1;
            continue;
        };
        let finish = (i + 1..instructions.len()).find(|&index| {
            instructions[index].write(Reg::S(EXEC)).is_some()
                && instructions[index].read(Reg::S(saved_code(inst))) == Some(stored)
        });
        let Some(finish) = finish else {
            break;
        };
        let shapes = simulate(&instructions[i + 1..finish], wave, stored);
        output.insert(
            i,
            Section {
                end: finish,
                shapes,
            },
        );
        i = finish + 1;
    }
    output
}

fn saved_code(instruction: &Inst) -> u8 {
    match &instruction.fields {
        Fields::Sop {
            dst: Some(Operand::Scalar { code, .. }),
            ..
        } => *code,
        _ => NULL,
    }
}

/// The lane `l` reads with DPP, whether it reads 0 instead, and whether it
/// writes; `None` for patterns not modelled.
fn dpp_lane(dpp: Dpp, number: u32) -> Option<(u32, bool, bool)> {
    match dpp {
        Dpp::Lanes { sel, .. } => {
            Some(((number & !7) | (sel >> (3 * (number & 7)) & 7), false, true))
        }
        Dpp::Row {
            ctrl: control,
            row_mask,
            bank_mask,
            bound_ctrl: bound_control,
            ..
        } => {
            let (table_row, position, n) = (number & !15, number & 15, u32::from(control & 15));
            let enabled =
                row_mask >> (number >> 4 & 3) & 1 != 0 && bank_mask >> (number >> 2 & 3) & 1 != 0;
            let (source, inside) = match control {
                0..=0xFF => (
                    (number & !3) | (u32::from(control) >> (2 * (number & 3)) & 3),
                    true,
                ),
                0x101..=0x10F => (number + n, position + n < 16),
                0x111..=0x11F => (number.wrapping_sub(n), position >= n),
                0x121..=0x12F => (table_row | (position.wrapping_sub(n) & 15), true),
                0x140 => (number ^ 15, true),
                0x141 => (number ^ 7, true),
                0x150..=0x15F => (table_row | n, true),
                0x160..=0x16F => (number ^ n, true),
                _ => return None,
            };
            match (inside, bound_control) {
                (true, _) => Some((source, false, enabled)),
                (false, true) => Some((number, true, enabled)),
                (false, false) => Some((number, false, false)),
            }
        }
    }
}

fn combine(operation: Op, sym: Sym, this_sym: Sym) -> Sym {
    match (sym, this_sym) {
        (Sym::K(k), x) | (x, Sym::K(k)) if operation.identity(k) => x,
        (
            Sym::Red {
                op: oa,
                src: source,
                mask: bit_mask,
                ident,
                lanes: la,
            },
            Sym::Red {
                op: ob,
                src: sb,
                mask: megabytes,
                ident: ib,
                lanes: lb,
            },
        ) if (source, bit_mask, ident) == (sb, megabytes, ib)
            && operation.identity(ident)
            && oa.is_none_or(|value| value == operation)
            && ob.is_none_or(|value| value == operation)
            && (!operation.counts() || la & lb == 0)
            && (operation != Op::AddH || buddies(la, lb)) =>
        {
            Sym::Red {
                op: Some(operation),
                src: source,
                mask: bit_mask,
                ident,
                lanes: la | lb,
            }
        }
        _ => Sym::Unknown,
    }
}

fn simulate(instructions: &[Inst], wave: u32, stored: Value) -> HashMap<Value, Shape> {
    let everything = if wave == 64 {
        u64::MAX
    } else {
        u64::from(u32::MAX)
    };
    let mut exec = everything;
    let mut vec: HashMap<Value, Vec<Sym>> = HashMap::default();
    let mut uni: HashMap<Value, Sym> = HashMap::default();
    // Masks the section derives from the saved EXEC (`s_and` with it).
    let mut masked = vec![stored];
    for inst in instructions {
        let name = inst.name();
        if inst.write(Reg::S(EXEC)).is_some() {
            // Constant lane sets (prefix sums); anything else ends what
            // the simulation can follow.
            let low = name
                .starts_with("s_mov_b")
                .then(|| constant(inst))
                .flatten();
            let Some(this_low) = low else {
                return shapes(vec, uni, wave);
            };
            exec = (if name == "s_mov_b64" {
                this_low
            } else {
                (exec & !0xFFFF_FFFF) | (this_low & 0xFFFF_FFFF)
            }) & everything;
            continue;
        }
        if inst.write(Reg::S(EXEC + 1)).is_some() {
            let Some(k) = name
                .starts_with("s_mov_b")
                .then(|| constant(inst))
                .flatten()
            else {
                return shapes(vec, uni, wave);
            };
            exec = ((exec & 0xFFFF_FFFF) | ((k & 0xFFFF_FFFF) << 32)) & everything;
            continue;
        }
        if let Fields::Sop {
            dst: target,
            src: source,
            ..
        } = &inst.fields
        {
            if name.starts_with("s_and_b")
                && source.iter().any(|o| matches!(*o, Operand::Scalar { code, .. } if inst.read(Reg::S(code)).is_some_and(|v| masked.contains(&v))))
                && let Some(&(_, w)) = inst.writes.iter().find(|w| matches!(w.0, Reg::S(_)))
            {
                masked.push(w);
            }
            if name == "s_mov_b32"
                && let (Some(Operand::Scalar { code: dc, .. }), Some(s0)) = (target, source.first())
                && *dc != NULL
                && let Some(instruction) = inst.write(Reg::S(*dc))
            {
                let sym = match *s0 {
                    Operand::Scalar { code, .. } if code != NULL => {
                        inst.read(Reg::S(code)).map_or(Sym::Unknown, |x| {
                            uni.get(&x).copied().unwrap_or(Sym::Uni(x))
                        })
                    }
                    Operand::Const(c) => resource::inline(c).map_or(Sym::Unknown, Sym::K),
                    Operand::Literal(literal) => Sym::K(literal),
                    _ => Sym::Unknown,
                };
                uni.insert(instruction, sym);
            }
            for &(_, item) in &inst.writes {
                uni.entry(item).or_insert(Sym::Unknown);
            }
            continue;
        }
        let Fields::Valu(valu) = &inst.fields else {
            for &(_, item) in &inst.writes {
                vec.insert(item, vec![Sym::Unknown; wave as usize]);
            }
            continue;
        };
        let lanes = |operand: &Operand,
                     vec: &HashMap<Value, Vec<Sym>>,
                     uni: &HashMap<Value, Sym>|
         -> Vec<Sym> {
            let single = |this_sym: Sym| vec![this_sym; wave as usize];
            match *operand {
                Operand::Vector { reg: register, .. } => match inst.read(Reg::V(register)) {
                    Some(instruction) => vec
                        .get(&instruction)
                        .cloned()
                        .unwrap_or_else(|| (0..wave).map(|_| Sym::Own(instruction)).collect()),
                    None => single(Sym::Unknown),
                },
                Operand::Scalar { code, .. } if code != NULL => match inst.read(Reg::S(code)) {
                    Some(instruction) => single(
                        uni.get(&instruction)
                            .copied()
                            .unwrap_or(Sym::Uni(instruction)),
                    ),
                    None => single(Sym::Unknown),
                },
                Operand::Const(c) => single(resource::inline(c).map_or(Sym::Unknown, Sym::K)),
                Operand::Literal(literal) => single(Sym::K(literal)),
                _ => single(Sym::Unknown),
            }
        };
        let modifiers =
            valu.abs != 0 || valu.neg != 0 || valu.clamp || valu.omod != 0 || valu.sdwa.is_some();
        if name == "v_readlane_b32" {
            let (Some(Operand::Scalar { code, .. }), Some(source), Some(lane)) =
                (valu.dst, valu.src.first(), valu.src.get(1))
            else {
                continue;
            };
            let l = match *lane {
                Operand::Const(c) => resource::inline(c),
                Operand::Literal(literal) => Some(literal),
                _ => None,
            };
            let x = lanes(source, &vec, &uni);
            if let Some(instruction) = inst.write(Reg::S(code)) {
                let and_then_result = l
                    .and_then(|value| x.get(value as usize).copied())
                    .unwrap_or(Sym::Unknown);
                uni.insert(instruction, and_then_result);
            }
            continue;
        }
        if name == "v_add_f64"
            && !modifiers
            && valu.dpp.is_none()
            && let Some(Operand::Vector { reg: dreg, .. }) = valu.dst
            && let (Some(target_low), Some(target_high)) =
                (inst.write(Reg::V(dreg)), inst.write(Reg::V(dreg + 1)))
        {
            let pair_lanes = |operand: Option<&Operand>| -> Option<(Vec<Sym>, Vec<Sym>)> {
                match *operand? {
                    Operand::Vector { reg: register, .. } => Some((
                        lanes(
                            &Operand::Vector {
                                reg: register,
                                dwords: 1,
                            },
                            &vec,
                            &uni,
                        ),
                        lanes(
                            &Operand::Vector {
                                reg: register + 1,
                                dwords: 1,
                            },
                            &vec,
                            &uni,
                        ),
                    )),
                    Operand::Scalar { code, .. } if code != NULL => Some((
                        lanes(&Operand::Scalar { code, dwords: 1 }, &vec, &uni),
                        lanes(
                            &Operand::Scalar {
                                code: code + 1,
                                dwords: 1,
                            },
                            &vec,
                            &uni,
                        ),
                    )),
                    _ => None,
                }
            };
            let old_low = lanes(
                &Operand::Vector {
                    reg: dreg,
                    dwords: 1,
                },
                &vec,
                &uni,
            );
            let old_high = lanes(
                &Operand::Vector {
                    reg: dreg + 1,
                    dwords: 1,
                },
                &vec,
                &uni,
            );
            let f64_term = |low_s: Sym, high_s: Sym| -> Option<(Value, Value, Value, u64)> {
                match (low_s, high_s) {
                    (
                        Sym::Red {
                            op: None,
                            src: low,
                            mask: ml,
                            ident: 0,
                            lanes: ll,
                        },
                        Sym::Red {
                            op: None,
                            src: hi,
                            mask: mh,
                            ident: 0,
                            lanes: lh,
                        },
                    ) if ml == mh && ll == lh => Some((low, hi, ml, ll)),
                    (
                        Sym::Red64F {
                            lo: lo1,
                            hi: hi1,
                            mask: m1,
                            lanes: l1,
                            high: false,
                        },
                        Sym::Red64F {
                            lo: lo2,
                            hi: hi2,
                            mask: m2,
                            lanes: l2,
                            high: true,
                        },
                    ) if (lo1, hi1, m1, l1) == (lo2, hi2, m2, l2) => Some((lo1, hi1, m1, l1)),
                    _ => None,
                }
            };
            let mut out_low = vec![Sym::Unknown; wave as usize];
            let mut out_high = vec![Sym::Unknown; wave as usize];
            if let (Some((alo, ahi)), Some((blo, bhi))) =
                (pair_lanes(valu.src.first()), pair_lanes(valu.src.get(1)))
            {
                for index in 0..wave as usize {
                    let (rl, rh) = match (
                        f64_term(alo[index], ahi[index]),
                        f64_term(blo[index], bhi[index]),
                    ) {
                        (Some((lo1, hi1, m1, la)), Some((lo2, hi2, m2, lb)))
                            if (lo1, hi1, m1) == (lo2, hi2, m2) && la & lb == 0 =>
                        {
                            (
                                Sym::Red64F {
                                    lo: lo1,
                                    hi: hi1,
                                    mask: m1,
                                    lanes: la | lb,
                                    high: false,
                                },
                                Sym::Red64F {
                                    lo: lo1,
                                    hi: hi1,
                                    mask: m1,
                                    lanes: la | lb,
                                    high: true,
                                },
                            )
                        }
                        _ => (Sym::Unknown, Sym::Unknown),
                    };
                    out_low[index] = if exec >> index & 1 != 0 {
                        rl
                    } else {
                        old_low[index]
                    };
                    out_high[index] = if exec >> index & 1 != 0 {
                        rh
                    } else {
                        old_high[index]
                    };
                }
            }
            vec.insert(target_low, out_low);
            vec.insert(target_high, out_high);
            continue;
        }
        let Some(Operand::Vector { reg: dreg, .. }) = valu.dst else {
            for &(_, item) in &inst.writes {
                uni.insert(item, Sym::Unknown);
            }
            continue;
        };
        let Some(target) = inst.write(Reg::V(dreg)) else {
            continue;
        };
        let previous = lanes(
            &Operand::Vector {
                reg: dreg,
                dwords: 1,
            },
            &vec,
            &uni,
        );
        // src0 as each lane fetches it (DPP), with the lanes that write.
        let src0 = valu.src.first().map(|item| lanes(item, &vec, &uni));
        let mut writes = exec;
        let fetched: Option<Vec<Sym>> = match (valu.dpp, &src0) {
            (Some(d), Some(s)) => {
                if exec != everything {
                    vec.insert(target, vec![Sym::Unknown; wave as usize]);
                    continue;
                }
                let mut with_capacity_result = Vec::with_capacity(wave as usize);
                let mut succeeded = true;
                for index in 0..wave {
                    match dpp_lane(d, index) {
                        Some((source, zero, enabled)) if source < wave => {
                            with_capacity_result.push(if zero {
                                Sym::K(0)
                            } else {
                                s[source as usize]
                            });
                            if !enabled {
                                writes &= !(1u64 << index);
                            }
                        }
                        _ => succeeded = false,
                    }
                }
                succeeded.then_some(with_capacity_result)
            }
            (None, Some(s)) => Some(s.clone()),
            _ => None,
        };
        let source = |number: usize| valu.src.get(number).map(|item| lanes(item, &vec, &uni));
        let result: Vec<Sym> = match (name, fetched) {
            _ if modifiers => vec![Sym::Unknown; wave as usize],
            ("v_mov_b32", Some(a)) => a,
            ("v_bfrev_b32", Some(a)) => a
                .into_iter()
                .map(|item| match item {
                    Sym::K(k) => Sym::K(k.reverse_bits()),
                    _ => Sym::Unknown,
                })
                .collect(),
            ("v_cndmask_b32", Some(a)) => {
                let bit_mask = match valu.src.get(2) {
                    Some(&Operand::Scalar { code, .. }) => inst.read(Reg::S(code)),
                    _ => None,
                };
                let source_result = source(1).unwrap_or_default();
                (0..wave as usize)
                    .map(
                        |index| match (a[index], source_result.get(index).copied(), bit_mask) {
                            (Sym::K(ident), Some(Sym::Own(x)), Some(m)) if masked.contains(&m) => {
                                Sym::Red {
                                    op: None,
                                    src: x,
                                    mask: m,
                                    ident,
                                    lanes: 1 << index,
                                }
                            }
                            _ => Sym::Unknown,
                        },
                    )
                    .collect()
            }
            ("v_permlanex16_b32", Some(a)) => {
                // Lanes of each row read the other row of their half; lane
                // i's pick is nibble i of {src2, src1}.
                let sel = |number: usize| match valu.src.get(number) {
                    Some(&Operand::Const(c)) => resource::inline(c),
                    Some(&Operand::Literal(literal)) => Some(literal),
                    _ => None,
                };
                match (sel(1), sel(2)) {
                    (Some(s1), Some(s2)) => {
                        let s = u64::from(s1) | u64::from(s2) << 32;
                        (0..wave)
                            .map(|index| {
                                let another = (index & !31) | ((index & 16) ^ 16);
                                let choice = (s >> (4 * (index & 15)) & 15) as u32;
                                a[(another | choice) as usize]
                            })
                            .collect()
                    }
                    _ => vec![Sym::Unknown; wave as usize],
                }
            }
            ("v_sub_nc_u32", Some(a)) => {
                // A prefix sum less the lane's own term: the exclusive one.
                let source_result = source(1).unwrap_or_default();
                (0..wave as usize)
                    .map(
                        |index| match (a[index], source_result.get(index).copied()) {
                            (
                                Sym::Red {
                                    op: None | Some(Op::AddU),
                                    src: source,
                                    mask: bit_mask,
                                    ident: 0,
                                    lanes,
                                },
                                Some(Sym::Red {
                                    op: None | Some(Op::AddU),
                                    src: s2,
                                    mask: m2,
                                    ident: 0,
                                    lanes: l2,
                                }),
                            ) if (source, bit_mask) == (s2, m2) && lanes & l2 == l2 => {
                                let remainder = lanes & !l2;
                                if remainder == 0 {
                                    Sym::K(0)
                                } else {
                                    Sym::Red {
                                        op: Some(Op::AddU),
                                        src: source,
                                        mask: bit_mask,
                                        ident: 0,
                                        lanes: remainder,
                                    }
                                }
                            }
                            _ => Sym::Unknown,
                        },
                    )
                    .collect()
            }
            (n, Some(a)) => match (Op::of(n), source(1)) {
                (Some(operation), Some(second)) => (0..wave as usize)
                    .map(|index| combine(operation, a[index], second[index]))
                    .collect(),
                _ => vec![Sym::Unknown; wave as usize],
            },
            _ => vec![Sym::Unknown; wave as usize],
        };
        let merged = (0..wave as usize)
            .map(|index| {
                if writes >> index & 1 != 0 {
                    result[index]
                } else {
                    previous[index]
                }
            })
            .collect();
        vec.insert(target, merged);
    }
    shapes(vec, uni, wave)
}

fn constant(instruction: &Inst) -> Option<u64> {
    let Fields::Sop { src: source, .. } = &instruction.fields else {
        return None;
    };
    let wide = instruction.name() == "s_mov_b64";
    match *source.first()? {
        Operand::Scalar { code: NULL, .. } => Some(0),
        Operand::Const(c @ 128..=208) => {
            let x = resource::inline(c)?;
            Some(if wide {
                i64::from(x as i32) as u64
            } else {
                u64::from(x)
            })
        }
        Operand::Const(c) if !wide => resource::inline(c).map(u64::from),
        Operand::Literal(literal) => Some(u64::from(literal)),
        _ => None,
    }
}

/// The shape of each value, where every lane agrees on one.
fn shapes(
    vec: HashMap<Value, Vec<Sym>>,
    uni: HashMap<Value, Sym>,
    wave: u32,
) -> HashMap<Value, Shape> {
    let everything = if wave == 64 {
        u64::MAX
    } else {
        u64::from(u32::MAX)
    };
    let mut output = HashMap::default();
    let single = |sym: Sym| match sym {
        Sym::K(k) => Some(Shape::K(k)),
        Sym::Own(x) | Sym::Uni(x) => Some(Shape::Value(x)),
        Sym::Red {
            op: Some(operation),
            src: source,
            mask: bit_mask,
            ident,
            lanes,
        } if lanes == everything => Some(Shape::Active(operation, source, bit_mask, ident)),
        Sym::Red64F {
            lo: low,
            hi,
            mask: bit_mask,
            lanes,
            high,
        } if lanes == everything => Some(Shape::ActiveF64(low, hi, bit_mask, high)),
        _ => None,
    };
    for (v, s) in uni {
        if let Some(sh) = single(s) {
            output.insert(v, sh);
        }
    }
    for (v, lanes) in vec {
        if let Some(sh) = per_lane(&lanes, everything) {
            output.insert(v, sh);
        }
    }
    output
}

fn per_lane(lanes: &[Sym], everything: u64) -> Option<Shape> {
    let first = lanes[0];
    let owned = |number: usize, sym: Sym| match sym {
        Sym::Red {
            op: None,
            src: source,
            mask: bit_mask,
            ident,
            lanes,
        } if lanes == 1 << number => Some((source, bit_mask, ident)),
        _ => None,
    };
    if let Some(m) = owned(0, first)
        && lanes
            .iter()
            .enumerate()
            .all(|(index, &lane)| owned(index, lane) == Some(m))
    {
        return Some(Shape::Masked(m.0, m.1, m.2));
    }
    if lanes.iter().all(|&lane| lane == first) {
        return match first {
            Sym::K(k) => Some(Shape::K(k)),
            Sym::Uni(x) | Sym::Own(x) => Some(Shape::Value(x)),
            Sym::Red {
                op: Some(operation),
                src: source,
                mask: bit_mask,
                ident,
                lanes,
            } if lanes == everything => Some(Shape::Active(operation, source, bit_mask, ident)),
            Sym::Red64F {
                lo: low,
                hi,
                mask: bit_mask,
                lanes,
                high,
            } if lanes == everything => Some(Shape::ActiveF64(low, hi, bit_mask, high)),
            _ => None,
        };
    }
    // Prefixes: lane l holds lanes 0..l (exclusive) or 0..=l (inclusive).
    let mut metadata: Option<(Value, Value, u32, bool)> = None;
    let mut operation_found: Option<Op> = None;
    for (index, &lane) in lanes.iter().enumerate() {
        let below = (1u64 << index) - 1;
        let (operation, source, bit_mask, ident, set) = match lane {
            Sym::Red {
                op: operation,
                src: source,
                mask: bit_mask,
                ident,
                lanes,
            } => (operation, source, bit_mask, ident, lanes),
            // Lane 0 of an exclusive prefix holds the identity.
            Sym::K(_) if index == 0 => continue,
            _ => return None,
        };
        let inclusive = set == below | (1u64 << index);
        if !inclusive && set != below {
            return None;
        }
        if index == 0 && !inclusive {
            return None;
        }
        if operation.is_none() && set.count_ones() != 1 {
            return None;
        }
        let lane_metadata = (source, bit_mask, ident, inclusive);
        match metadata {
            None => metadata = Some(lane_metadata),
            Some(previous) if previous == lane_metadata => {}
            _ => return None,
        }
        if let Some(this_operation) = operation {
            match operation_found {
                None => operation_found = Some(this_operation),
                Some(previous) if previous == this_operation => {}
                _ => return None,
            }
        }
    }
    let (source, bit_mask, ident, inclusive) = metadata?;
    let operation = operation_found?;
    if !operation.identity(ident) {
        return None;
    }
    match lanes[0] {
        Sym::K(k) if !inclusive && k == ident => {}
        Sym::Red { .. } if inclusive => {}
        _ => return None,
    }
    Some(Shape::Prefix(operation, source, bit_mask, ident, inclusive))
}
