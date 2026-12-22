//! Typed buffer accesses that move 16-bit halves.
//!
//! On the console a typed buffer access converts by its view's format, and
//! `_d16` only packs two 16-bit results a register: through a 16-bit
//! integer view (the title keeps the face network's tensors in
//! `R16G16B16A16_UINT` and `R16_UINT` buffers) each channel's 16 bits move
//! as they are, and the code reads them as halves. A format load of whole
//! dwords whose result the code reads only as one half float likewise
//! reads a 16-bit integer view (the head program's reads of the network's
//! output): through a float view it would get a converted float, which the
//! code does not take apart. Such accesses are lowered as unsigned integer
//! accesses through an unsigned handle, and the place their descriptor is
//! loaded from is named for the host ([`super::super::HostShader::half_views`]),
//! which shows a 16-bit float or signed view there as its unsigned twin.

use crate::det::HashSet;
use crate::ir;
use std::collections::BTreeSet;

use super::{Fields, Inst, Lower, Operand, Readers, Reg, Role, RootType, Source};
use crate::ir::{Program, Value};

pub(super) fn read_only_as_halves_with(program: &Program, readers: &Readers, value: Value) -> bool {
    let mut consumed = false;
    let mut visited = HashSet::from_iter([value]);
    let mut todo = vec![value];
    while let Some(value) = todo.pop() {
        if let Some(phis) = readers.phis.get(&value) {
            for &phi_value in phis {
                if visited.insert(phi_value) {
                    todo.push(phi_value);
                }
            }
        }
        if let Some(sites) = readers.insts.get(&value) {
            let mut previous = None;
            for &(item, index) in sites {
                if previous == Some((item, index)) {
                    continue;
                }
                previous = Some((item, index));
                let i = &program.blocks[item].insts[index];
                let operands = ir::operand_reads(program, i);
                if !i
                    .reads
                    .iter()
                    .any(|read| read.1 == value && operands.contains(&read.0))
                {
                    continue;
                }
                consumed = true;
                let Fields::Valu(valu) = &i.fields else {
                    return false;
                };
                match i.name() {
                    "v_cvt_f32_f16" => {}
                    "v_fma_mix_f32" | "v_fma_mixlo_f16" | "v_fma_mixhi_f16" => {
                        let entire = valu.src.iter().enumerate().any(|(this_index, op)| {
                            matches!(*op, Operand::Vector { reg, .. }
                                if i.reads.iter().any(|r| r.1 == value && r.0 == Reg::V(reg) && operands.contains(&r.0)))
                                && valu.opsel_hi >> this_index & 1 == 0
                        });
                        if entire {
                            return false;
                        }
                    }
                    _ => return false,
                }
            }
        }
    }
    consumed
}

impl<'a> Lower<'a> {
    /// The table descriptor `src` is, as (root parameter, dword in the
    /// table), when the code loads it from a fixed place in a table: the
    /// load's own place (the traced offset plus the first dword read), not
    /// the start of the range its used-resource entry describes. `None` for
    /// a descriptor picked at run time, built in the code, or chosen by
    /// control flow.
    pub(super) fn table_place(&self, source: &Source) -> Option<(u8, u32)> {
        let Source::Loaded { load, first } = source else {
            return None;
        };
        let get_result = self.scalar.get(load)?;
        let rp = self.x.native.layout.get(get_result.param)?;
        (rp.root == RootType::Table && get_result.dynamic.is_none())
            .then(|| (rp.slot, get_result.offset / 4 + u32::from(*first)))
    }

    /// Whether every use of `value`, a typed buffer load's result, reads
    /// one 16-bit half of it as a half float: a `v_cvt_f32_f16` source, or
    /// a `v_fma_mix*` source whose `op_sel_hi` bit is set. A use is a read
    /// as an operand ([`crate::ir::operand_reads`]: a later write of the
    /// register under EXEC reads the old value only to keep it in the lanes
    /// it leaves alone); a phi carries the value on, and its own uses
    /// count. False without a use.
    pub(super) fn read_only_as_halves(&self, value: Value) -> bool {
        read_only_as_halves_with(self.x.p, self.readers, value)
    }

    /// Whether `inst` is a format load of whole dwords (not d16) whose
    /// every channel is read only as halves ([`Self::read_only_as_halves`]).
    /// Not a `tbuffer` load: its format is the instruction's, not the
    /// view's, and it is lowered as a raw read with that format's
    /// conversion.
    pub(super) fn format_load_read_as_halves(&self, instruction: &Inst) -> bool {
        let Fields::Buffer {
            data: Some(Operand::Vector { reg: register, .. }),
            ..
        } = instruction.fields
        else {
            return false;
        };
        let total = match instruction.name().strip_prefix("buffer_load_format_") {
            Some("x") => 1,
            Some("xy") => 2,
            Some("xyz") => 3,
            Some("xyzw") => 4,
            _ => return false,
        };
        (0..total).all(|index| {
            instruction
                .write(Reg::V(register + index))
                .is_some_and(|this_instruction| self.read_only_as_halves(this_instruction))
        })
    }

    /// Whether `inst` moves 16-bit halves through its view: a d16 typed
    /// buffer access, or a format load read only as halves.
    pub(super) fn moves_halves(&self, instruction: &Inst) -> bool {
        let name = instruction.name();
        (name.starts_with("buffer_") && name.contains("_format_d16_"))
            || self.format_load_read_as_halves(instruction)
    }

    /// The table places ([`Self::table_place`]) every access through which
    /// moves halves ([`Self::moves_halves`]). A place the program reaches
    /// otherwise too is left out (a format load of numbers beside one of
    /// halves, a raw or scalar load, a descriptor chosen by control flow),
    /// and so is every place of a table the program also picks from at run
    /// time: what the program makes of such a view is not halves alone.
    pub(super) fn places_read_as_halves(&self) -> BTreeSet<(u8, u32)> {
        let mut halves = BTreeSet::new();
        let mut another = BTreeSet::new();
        let mut picked = HashSet::default();
        for d in &self.x.res.descriptors {
            if d.role == Role::Sampler {
                continue;
            }
            let instruction = self
                .x
                .p
                .blocks
                .get(d.site.0)
                .and_then(|block| block.insts.get(d.site.1));
            let half = matches!(d.source, Source::Loaded { .. })
                && instruction.is_some_and(|this_instruction| self.moves_halves(this_instruction));
            for leaf in d.source.leaves() {
                let Source::Loaded { load, .. } = leaf else {
                    continue;
                };
                let Some(a) = self.scalar.get(load) else {
                    continue;
                };
                if a.dynamic.is_some() {
                    if let Some(rp) = self.x.native.layout.get(a.param)
                        && rp.root == RootType::Table
                    {
                        picked.insert(rp.slot);
                    }
                } else if let Some(place) = self.table_place(leaf) {
                    if half {
                        halves.insert(place);
                    } else {
                        another.insert(place);
                    }
                }
            }
        }
        halves.retain(|halve| !another.contains(halve) && !picked.contains(&halve.0));
        halves
    }

    /// The place `src`, read by `inst`, moves halves through, if it is one
    /// of [`Self::places_read_as_halves`] and `inst` moves halves.
    pub(super) fn half_place(&self, source: &Source, instruction: &Inst) -> Option<(u8, u32)> {
        self.table_place(source)
            .filter(|item| self.halves_only.contains(item) && self.moves_halves(instruction))
    }
}

#[cfg(test)]
mod tests {
    use super::super::computed_with_readers;
    use super::*;
    use crate::ir;

    fn old_read_only_as_halves(program: &Program, value: Value) -> bool {
        let (mut consumed, mut visited, mut todo) =
            (false, HashSet::from_iter([value]), vec![value]);
        while let Some(value) = todo.pop() {
            for block in &program.blocks {
                for phi in block.phis.iter().filter(|phi| phi.args.contains(&value)) {
                    if visited.insert(phi.value) {
                        todo.push(phi.value);
                    }
                }
                for instruction in &block.insts {
                    if !instruction.reads.iter().any(|read| read.1 == value) {
                        continue;
                    }
                    let operations = ir::operand_reads(program, instruction);
                    let regs: Vec<Reg> = instruction
                        .reads
                        .iter()
                        .filter(|read| read.1 == value && operations.contains(&read.0))
                        .map(|read| read.0)
                        .collect();
                    if regs.is_empty() {
                        continue;
                    }
                    consumed = true;
                    let Fields::Valu(valu) = &instruction.fields else {
                        return false;
                    };
                    match instruction.name() {
                        "v_cvt_f32_f16" => {}
                        "v_fma_mix_f32" | "v_fma_mixlo_f16" | "v_fma_mixhi_f16" => {
                            if valu.src.iter().enumerate().any(|(index, op)| {
                                matches!(*op, Operand::Vector { reg, .. } if regs.contains(&Reg::V(reg))) && valu.opsel_hi >> index & 1 == 0
                            }) { return false; }
                        }
                        _ => return false,
                    }
                }
            }
        }
        consumed
    }

    fn old_computed_with(program: &Program, value: Value, depth: u32) -> bool {
        program
            .blocks
            .iter()
            .flat_map(|block| &block.insts)
            .any(|item| {
                if !item.reads.iter().any(|read| read.1 == value) {
                    return false;
                }
                let name = item.name();
                let moves = matches!(
                    name,
                    "s_mov_b32"
                        | "s_mov_b64"
                        | "v_mov_b32"
                        | "v_readfirstlane_b32"
                        | "v_readlane_b32"
                        | "v_writelane_b32"
                        | "v_cndmask_b32"
                );
                match &item.fields {
                    Fields::Sop { .. } | Fields::Valu(_) if moves => {
                        depth > 0
                            && item
                                .writes
                                .iter()
                                .any(|write| old_computed_with(program, write.1, depth - 1))
                    }
                    Fields::Sop { .. } | Fields::Valu(_) => {
                        !(name.starts_with("v_cmp") || name.starts_with("s_cmp"))
                    }
                    _ => false,
                }
            })
    }

    fn synthetic_program(groups: usize) -> Program {
        let mut data_words = Vec::with_capacity(groups * 6 + 1);
        for index in 0..groups {
            let r = ((index * 3) % 28) as u32;
            let vr = 256 + r;
            // Group of 6 insts: (mov -> cvt_f32_f16 [half=true]), (mov -> add_f32 [comp=true]), (mov -> cmp_eq_u32 [comp=false])
            data_words.push((0x3F << 25) | (r << 17) | (0x01 << 9)); // v_mov_b32 v[r], s0
            data_words.push((0x3F << 25) | ((r + 1) << 17) | (0x0B << 9) | vr); // v_cvt_f32_f16 v[r+1], v[r]
            data_words.push((0x3F << 25) | (r << 17) | (0x01 << 9) | 1); // v_mov_b32 v[r], s1
            data_words.push((0x03 << 25) | ((r + 2) << 17) | (r << 9) | vr); // v_add_f32 v[r+2], v[r], v[r]
            data_words.push((0x3F << 25) | (r << 17) | (0x01 << 9) | 2); // v_mov_b32 v[r], s2
            data_words.push((0x3E << 25) | (0x82 << 17) | (r << 9) | vr); // v_cmp_eq_u32 v[r], v[r]
        }
        data_words.push(0xBF81_0000);
        let code: Vec<u8> = data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect();
        ir::build(&code, false, 64).expect("build synthetic IR")
    }

    #[test]
    fn readers_indexed_halves_and_computed_with_match_full_scan() {
        let synthetic_program_result = synthetic_program(24);
        let readers = Readers::from_program(&synthetic_program_result);
        let (mut ht, mut hf, mut ct, mut cf) = (false, false, false, false);
        for instruction in synthetic_program_result
            .blocks
            .iter()
            .flat_map(|block| &block.insts)
        {
            for &(_, item) in &instruction.writes {
                let (oh, nh) = (
                    old_read_only_as_halves(&synthetic_program_result, item),
                    read_only_as_halves_with(&synthetic_program_result, &readers, item),
                );
                assert_eq!(nh, oh);
                ht |= nh;
                hf |= !nh;
                let (oc, nc) = (
                    old_computed_with(&synthetic_program_result, item, 6),
                    computed_with_readers(&synthetic_program_result, &readers, item, 6),
                );
                assert_eq!(nc, oc);
                ct |= nc;
                cf |= !nc;
            }
        }
        assert!(ht && hf && ct && cf);
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_readers_indexed_halves_and_computed_with() {
        use std::time::Instant;
        let synthetic_program_result = synthetic_program(340); // 2,040 instructions
        let readers = Readers::from_program(&synthetic_program_result);
        let values: Vec<Value> = synthetic_program_result.blocks[0]
            .insts
            .iter()
            .filter_map(|instruction| instruction.writes.first().map(|write| write.1))
            .take(256)
            .collect();
        let (t0, mut c0) = (Instant::now(), 0usize);
        for &value in &values {
            c0 += usize::from(old_read_only_as_halves(&synthetic_program_result, value));
        }
        let old_h = t0.elapsed();
        let (t1, mut c1) = (Instant::now(), 0usize);
        for &value in &values {
            c1 += usize::from(read_only_as_halves_with(
                &synthetic_program_result,
                &readers,
                value,
            ));
        }
        let new_h = t1.elapsed();
        assert_eq!(c0, c1);
        let (t2, mut d0) = (Instant::now(), 0usize);
        for &value in &values {
            d0 += usize::from(old_computed_with(&synthetic_program_result, value, 6));
        }
        let old_c = t2.elapsed();
        let (t3, mut d1) = (Instant::now(), 0usize);
        for &value in &values {
            d1 += usize::from(computed_with_readers(
                &synthetic_program_result,
                &readers,
                value,
                6,
            ));
        }
        let new_c = t3.elapsed();
        assert_eq!(d0, d1);
        eprintln!(
            "read_only_as_halves (2040 insts x {}): old={:.2} ms -> new={:.2} ms ({:.1}x)\n\
             computed_with d=6 (2040 insts x {}): old={:.2} ms -> new={:.2} ms ({:.1}x)",
            values.len(),
            old_h.as_secs_f64() * 1e3,
            new_h.as_secs_f64() * 1e3,
            old_h.as_secs_f64() / new_h.as_secs_f64(),
            values.len(),
            old_c.as_secs_f64() * 1e3,
            new_c.as_secs_f64() * 1e3,
            old_c.as_secs_f64() / new_c.as_secs_f64(),
        );
    }
}
