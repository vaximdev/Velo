use super::super::by_hash;
use super::super::shader;
use super::super::sites::{self, sun_shadows};
use super::{
    Attr, Bin, Cast, Fields, Inst, Lower, Operand, Reg, Site, Source, V, Value, Why, pred,
};
use crate::ir::Program;
use sun_shadows::{
    KIND_BITS, LEAF_KIND, NO_TEST_KINDS, SEE_THROUGH_NEVER, THRESHOLD_AT, TWO_SIDED,
};

const ZERO: u8 = 128;
const SEVEN: u8 = 135;
const THREE: u8 = 131;
const SLOT_BITS: u32 = 0x07ff_ffff;
const BYTE_CAP: u32 = 2_147_483_584;

pub(super) struct Anchor {
    pub(super) query: u32,
    sampler: (Site, [u32; 4]),
}

#[cfg(test)]
thread_local! {
    static ANCHORED: std::cell::RefCell<std::collections::BTreeSet<u32>> = const { std::cell::RefCell::new(std::collections::BTreeSet::new()) };
}

impl<'a> Lower<'a> {
    pub(super) fn sun_leaf_anchor(&self, instruction: &Inst) -> Option<Anchor> {
        if !sun_shadows::leaf_alpha(by_hash::current_hash())
            || instruction.name() != "buffer_load_dword"
        {
            return None;
        }
        let &Fields::Buffer {
            data: Some(Operand::Vector { reg: register, .. }),
            soffset: Operand::Const(ZERO),
            idxen: true,
            offen: false,
            offset: 0,
            ..
        } = &instruction.fields
        else {
            return None;
        };
        let location = instruction.machine.offset;
        let first = sites::first_synthetic(self.x.p)?;
        let (base, list) = sites::program_of(first)?;
        let (k, content) = list.iter().enumerate().find_map(|(index, s)| {
            s.body
                .as_ref()
                .filter(|this_body| (this_body.c..this_body.j).contains(&location))
                .map(|this_body| (index, this_body))
        })?;
        let loaded = instruction.write(Reg::V(register))?;
        let and = self.only_reader(loaded)?;
        let Fields::Valu(valu) = &and.fields else {
            return None;
        };
        if and.name() != "v_and_b32" || !valu.src.contains(&Operand::Const(SEVEN)) {
            return None;
        }
        let Some(Operand::Vector { reg: category, .. }) = valu.dst else {
            return None;
        };
        let category = and.write(Reg::V(category))?;
        let tested = self.readers(category).any(|i| {
            i.name() == "v_cmp_eq_u32"
                && matches!(&i.fields, Fields::Valu(c) if c.src.contains(&Operand::Const(THREE)))
        });
        let sampler = self.body_sampler(content.c, content.j)?;
        tested.then_some(Anchor {
            query: base + k as u32,
            sampler,
        })
    }

    pub(super) fn readers(&self, value: Value) -> impl Iterator<Item = &'a Inst> + '_ {
        let program: &'a Program = self.x.p;
        program
            .blocks
            .iter()
            .flat_map(|block| &block.insts)
            .filter(move |item| item.reads.iter().any(|read| read.1 == value))
    }

    fn only_reader(&self, value: Value) -> Option<&'a Inst> {
        let program: &'a Program = self.x.p;
        if program
            .blocks
            .iter()
            .flat_map(|block| &block.phis)
            .any(|phi| phi.args.contains(&value))
        {
            return None;
        }
        let mut readers = self.readers(value);
        let reader = readers.next()?;
        readers.next().is_none().then_some(reader)
    }

    fn body_sampler(&self, number: usize, this_number: usize) -> Option<(Site, [u32; 4])> {
        let mut located = None;
        for (index, block) in self.x.p.blocks.iter().enumerate() {
            for (this_index, instruction) in block.insts.iter().enumerate() {
                if !(number..this_number).contains(&instruction.machine.offset)
                    || !instruction.name().starts_with("image_sample")
                {
                    continue;
                }
                let Some(Source::Constant(data_words)) =
                    self.descriptors.get(&((index, this_index), true))
                else {
                    return None;
                };
                let data_words: [u32; 4] = data_words.get(..4)?.try_into().ok()?;
                if located.is_some_and(|(_, w)| w != data_words) {
                    return None;
                }
                located = Some(
                    located.map_or(((index, this_index), data_words), |(location, _)| {
                        (location, data_words)
                    }),
                );
            }
        }
        located
    }

    pub(super) fn sun_leaf_kinds(
        &mut self,
        anchor: &Anchor,
        h: V,
        record: V,
        kinds: V,
        lock_guard: Option<V>,
    ) -> Result<V, Why> {
        #[cfg(test)]
        ANCHORED.with(|n| n.borrow_mut().insert(anchor.query));
        let rq = self
            .ray_queries
            .get(&anchor.query)
            .ok_or("a sun body before its trace")?
            .rq;
        let i1 = self.s.t.i1;
        let current = self.cur;
        let seven = self.s.m.i32(KIND_BITS);
        let category = self.s.m.bin(current, Bin::And, kinds, seven);
        let three = self.s.m.i32(LEAF_KIND);
        let entire = self.s.m.cmp(current, pred::EQ, category, three);
        let threshold_at = self.sun_add(record, THRESHOLD_AT);
        let threshold = self.sun_raw(h, threshold_at, 1)[0];
        let threshold = self.as_float(threshold);
        let current = self.cur;
        let zero = self.s.m.i32(0);
        let fzero = self.s.m.f32(0);
        let untested = self.bits_set(kinds, NO_TEST_KINDS);
        let above = self.s.m.cmp(current, pred::OGT, threshold, fzero);
        let no_mask = self.s.m.cmp(current, pred::EQ, untested, zero);
        let tested = self.s.m.bin(current, Bin::And, no_mask, above);
        let front = self.s.op(
            current,
            "rayQuery_StateScalar.i1",
            Attr::NoUnwind,
            i1,
            191,
            &[rq],
        );
        let never = self.bits_set(kinds, SEE_THROUGH_NEVER);
        let never = self.s.m.cmp(current, pred::NE, never, zero);
        let two_sided = self.bits_set(kinds, TWO_SIDED);
        let one_sided = self.s.m.cmp(current, pred::EQ, two_sided, zero);
        let yes = self.s.m.bool(true);
        let back = self.s.m.bin(current, Bin::Xor, front, yes);
        let hidden = self.s.m.bin(current, Bin::And, back, one_sided);
        let unseen = self.s.m.bin(current, Bin::Or, never, hidden);
        let another = self.s.m.bin(current, Bin::Xor, entire, yes);
        let rejected = self.s.m.bin(current, Bin::And, another, unseen);
        let retained = self.s.m.bin(current, Bin::Xor, rejected, yes);
        let mut alpha = self.s.m.bin(current, Bin::And, tested, retained);
        if let Some(this_lock_guard) = lock_guard {
            alpha = self.s.m.bin(current, Bin::And, alpha, this_lock_guard);
        }
        let no = self.s.m.bool(false);
        let gate = self.begin_guarded(Some(alpha));
        let passes = self.sun_leaf_alpha(anchor, rq, h, record, threshold)?;
        let passes = self.end_guarded(gate, &[(passes, no)])[0];
        let current = self.cur;
        let commit = self.s.m.select(current, tested, passes, entire);
        let keep = self.s.m.select(current, entire, zero, category);
        let decided = self.s.m.select(current, commit, three, keep);
        let remainder = self.s.m.i32(!KIND_BITS);
        let remainder = self.s.m.bin(current, Bin::And, kinds, remainder);
        Ok(self.s.m.bin(current, Bin::Or, remainder, decided))
    }

    fn bits_set(&mut self, x: V, bit_pattern: u32) -> V {
        let i32_result = self.s.m.i32(bit_pattern);
        self.s.m.bin(self.cur, Bin::And, x, i32_result)
    }

    fn sun_raw(&mut self, h: V, location: V, number: u8) -> Vec<V> {
        let current = self.cur;
        let (u, alignment) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
        let bit_mask = self.s.m.i8((1u8 << number) - 1);
        let operation_result = self.s.op(
            current,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            self.s.t.res_ret,
            139,
            &[h, location, u, bit_mask, alignment],
        );
        (0..u32::from(number))
            .map(|index| {
                let x = self.s.m.extract(current, operation_result, index);
                self.as_int(x)
            })
            .collect()
    }

    fn sun_slot(&mut self, data_word: V) -> (V, bool) {
        let current = self.cur;
        let bit_pattern = self.s.m.i32(SLOT_BITS);
        let slot = self.s.m.bin(current, Bin::And, data_word, bit_pattern);
        match shader::view_title_limit() {
            0 => (slot, false),
            limit => {
                let finish = self.s.m.i32(limit);
                (
                    self.s.op(
                        current,
                        "binary.i32",
                        Attr::ReadNone,
                        self.s.t.i32,
                        40,
                        &[slot, finish],
                    ),
                    true,
                )
            }
        }
    }

    fn sun_view(&mut self, data_word: V) -> (V, V) {
        let (slot, bounded) = self.sun_slot(data_word);
        let heap_handle_result = self.heap_handle(self.cur, slot, false, true, (11, 0), bounded);
        (heap_handle_result, self.shift_at(slot))
    }

    fn sun_add(&mut self, a: V, number: u32) -> V {
        let i32_result = self.s.m.i32(number);
        self.s.m.bin(self.cur, Bin::Add, a, i32_result)
    }

    fn sun_capped(&mut self, shift: V, location: V) -> V {
        let current = self.cur;
        let limit = self.s.m.i32(BYTE_CAP);
        let location = self.s.op(
            current,
            "binary.i32",
            Attr::ReadNone,
            self.s.t.i32,
            40,
            &[location, limit],
        );
        self.s.m.bin(current, Bin::Add, shift, location)
    }

    fn sun_and(&mut self, a: V, number: u32) -> V {
        let i32_result = self.s.m.i32(number);
        self.s.m.bin(self.cur, Bin::And, a, i32_result)
    }

    fn sun_shift(&mut self, a: V, right: bool, number: u32) -> V {
        let i32_result = self.s.m.i32(number);
        self.s.m.bin(
            self.cur,
            if right { Bin::LShr } else { Bin::Shl },
            a,
            i32_result,
        )
    }

    fn sun_vertex(&mut self, geometry: V, shift: V, location: V) -> V {
        let aligned = self.sun_and(location, 0x7fff_fffc);
        let byte = self.sun_capped(shift, aligned);
        let w = self.sun_raw(geometry, byte, 1)[0];
        let half = self.sun_shift(location, true, 1);
        let half = self.sun_and(half, 1);
        let current = self.cur;
        let single = self.s.m.i32(1);
        let high = self.s.m.cmp(current, pred::EQ, half, single);
        let hi = self.sun_shift(w, true, 16);
        let low = self.sun_and(w, 0xffff);
        self.s.m.select(self.cur, high, hi, low)
    }

    fn sun_uv(&mut self, uvs: V, location: V, floats: V, factor: V) -> [V; 2] {
        let pair = self.sun_raw(uvs, location, 2);
        let packed = pair[0];
        let current = self.cur;
        let mut output = [pair[0], pair[1]];
        for (index, o) in output.iter_mut().enumerate() {
            let w = if index == 0 {
                self.sun_shift(packed, false, 16)
            } else {
                self.sun_and(packed, 0xffff_0000)
            };
            let k16 = self.s.m.i32(16);
            let bin_result = self.s.m.bin(current, Bin::AShr, w, k16);
            let cast_result = self
                .s
                .m
                .cast(current, Cast::SiToFp, bin_result, self.s.t.f32);
            let f32_result = self.s.m.f32(32767.0f32.to_bits());
            let result = self.s.m.bin(current, Bin::SDiv, cast_result, f32_result);
            let lowest = self.s.m.f32((-1.0f32).to_bits());
            let binary_result = self.binary(35, result, lowest);
            let result = self.s.m.bin(current, Bin::Mul, factor, binary_result);
            let as_float = self.as_float(*o);
            *o = self.s.m.select(current, floats, as_float, result);
        }
        output
    }

    fn sun_leaf_alpha(
        &mut self,
        anchor: &Anchor,
        rq: V,
        material: V,
        record: V,
        threshold: V,
    ) -> Result<V, Why> {
        let (i32t, f32t) = (self.s.t.i32, self.s.t.f32);
        let current = self.cur;
        let primitive = self.s.op(
            current,
            "rayQuery_StateScalar.i32",
            Attr::NoUnwind,
            i32t,
            204,
            &[rq],
        );
        let operation_result = self.s.op(
            current,
            "rayQuery_StateScalar.f32",
            Attr::NoUnwind,
            f32t,
            199,
            &[rq],
        );
        let (i, j) = (self.s.m.i8(0), self.s.m.i8(1));
        let bi = self.s.op(
            current,
            "rayQuery_StateVector.f32",
            Attr::NoUnwind,
            f32t,
            193,
            &[rq, i],
        );
        let bj = self.s.op(
            current,
            "rayQuery_StateVector.f32",
            Attr::NoUnwind,
            f32t,
            193,
            &[rq, j],
        );
        let at4 = self.sun_add(record, 4);
        let flag_bits = self.sun_raw(material, at4, 1)[0];
        let at12 = self.sun_add(record, 12);
        let streams = self.sun_raw(material, at12, 2);
        let (geometry, gshift) = self.sun_view(streams[0]);
        let head = self.sun_raw(geometry, gshift, 2);
        let data_words = self.sun_shift(head[0], false, 4);
        let data_words = self.sun_and(data_words, 2_097_136);
        let twelve = self.s.m.i32(12);
        let data_words = self.s.m.bin(self.cur, Bin::Or, data_words, twelve);
        let prim4 = self.sun_shift(primitive, false, 2);
        let pat = self.s.m.bin(self.cur, Bin::Add, prim4, data_words);
        let pat = self.sun_capped(gshift, pat);
        let p = self.sun_raw(geometry, pat, 1)[0];
        let cluster = self.sun_shift(p, true, 17);
        let cluster = self.sun_and(cluster, 32752);
        let cluster = self.sun_add(cluster, 12);
        let cat = self.s.m.bin(self.cur, Bin::Add, gshift, cluster);
        let pair = self.sun_raw(geometry, cat, 2);
        let h4 = self.sun_shift(head[1], false, 2);
        let list = self.s.m.bin(self.cur, Bin::Add, data_words, h4);
        let x4 = self.sun_shift(pair[0], false, 2);
        let x4 = self.sun_and(x4, 65536);
        let y = self.sun_and(pair[1], 65535);
        let xy = self.s.m.bin(self.cur, Bin::Or, x4, y);
        let xy = self.sun_shift(xy, false, 1);
        let list = self.s.m.bin(self.cur, Bin::Add, list, xy);
        let mut corners = Vec::with_capacity(3);
        for (right, k) in [(false, 1), (true, 6), (true, 13)] {
            let sun_shift_result = self.sun_shift(p, right, k);
            let sun_and_result = self.sun_and(sun_shift_result, 254);
            let location = self.s.m.bin(self.cur, Bin::Add, list, sun_and_result);
            corners.push(self.sun_vertex(geometry, gshift, location));
        }
        let swapped = self.sun_shift(flag_bits, true, 6);
        let swapped = self.sun_and(swapped, 1);
        let single = self.s.m.i32(1);
        let swapped = self.s.m.cmp(self.cur, pred::EQ, swapped, single);
        let (uvs, ushift) = self.sun_view(streams[1]);
        let sat = self.sun_add(ushift, 12);
        let stream = self.sun_raw(uvs, sat, 1)[0];
        let category = self.sun_and(stream, 15);
        let two = self.s.m.i32(2);
        let floats = self.s.m.cmp(self.cur, pred::EQ, category, two);
        let stride = self.sun_shift(stream, true, 3);
        let stride = self.sun_and(stride, 60);
        let first = self.sun_shift(stream, true, 7);
        let first = self.sun_and(first, 33_554_428);
        let first = self.s.m.bin(self.cur, Bin::Add, ushift, first);
        let scale_at = self.sun_add(ushift, 124);
        let factor = self.sun_raw(uvs, scale_at, 1)[0];
        let factor = self.as_float(factor);
        let fzero = self.s.m.f32(0);
        let factor = self.s.m.select(self.cur, floats, fzero, factor);
        let c0 = self.s.m.select(self.cur, swapped, corners[2], corners[0]);
        let c2 = self.s.m.select(self.cur, swapped, corners[0], corners[2]);
        let mut uv = Vec::with_capacity(3);
        for corner in [c0, corners[1], c2] {
            let location = self.s.m.bin(self.cur, Bin::Mul, corner, stride);
            let location = self.s.m.bin(self.cur, Bin::Add, location, first);
            uv.push(self.sun_uv(uvs, location, floats, factor));
        }
        let current = self.cur;
        let fone = self.s.m.f32(1.0f32.to_bits());
        let w1 = self.s.m.bin(current, Bin::Sub, fone, bi);
        let w0 = self.s.m.bin(current, Bin::Sub, w1, bj);
        let fit_at = self.sun_add(record, 68);
        let fit = self.sun_raw(material, fit_at, 4);
        let fit: Vec<V> = fit
            .into_iter()
            .map(|this_fit| self.as_float(this_fit))
            .collect();
        let current = self.cur;
        let mut texel = [fzero; 2];
        for (index, output) in texel.iter_mut().enumerate() {
            let a0 = self.s.m.bin(current, Bin::Mul, w0, uv[0][index]);
            let a1 = self.s.m.bin(current, Bin::Mul, bi, uv[1][index]);
            let s01 = self.s.m.bin(current, Bin::Add, a0, a1);
            let a2 = self.s.m.bin(current, Bin::Mul, bj, uv[2][index]);
            let bin_result = self.s.m.bin(current, Bin::Add, a2, s01);
            let bin_result = self.s.m.bin(current, Bin::Mul, fit[index], bin_result);
            let bin_result = self.s.m.bin(current, Bin::Add, bin_result, fit[index + 2]);
            let floor = self.unary(27, bin_result);
            *output = self.s.m.bin(self.cur, Bin::Sub, bin_result, floor);
        }
        let image_at = self.sun_add(record, 52);
        let picture = self.sun_raw(material, image_at, 1)[0];
        let (slot, bounded) = self.sun_slot(picture);
        let texture = self.heap_handle(self.cur, slot, false, true, (2, 0x409), bounded);
        let level = if sun_shadows::settings().leaf_mip0 {
            fzero
        } else {
            self.sun_leaf_level(texture, operation_result)
        };
        let sampler = self.handle(
            anchor.sampler.0,
            &Source::Constant(anchor.sampler.1.to_vec()),
            true,
            (14, 0),
        )?;
        let current = self.cur;
        let (fu, iu, izero) = (self.s.m.undef(f32t), self.s.m.undef(i32t), self.s.m.i32(0));
        let arguments = [
            texture, sampler, texel[0], texel[1], fu, fu, izero, izero, iu, level,
        ];
        let result = self.s.op(
            current,
            "sampleLevel.f32",
            Attr::ReadOnly,
            self.s.t.res_ret,
            62,
            &arguments,
        );
        let alpha = self.s.m.extract(current, result, 3);
        Ok(self.s.m.cmp(current, pred::OGE, alpha, threshold))
    }

    fn sun_leaf_level(&mut self, texture: V, t: V) -> V {
        let current = self.cur;
        let (i32t, f32t) = (self.s.t.i32, self.s.t.f32);
        let dimensions = self.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
        let zero = self.s.m.i32(0);
        let operation_result = self.s.op(
            current,
            "getDimensions",
            Attr::ReadOnly,
            dimensions,
            72,
            &[texture, zero],
        );
        let (w, h) = (
            self.s.m.extract(current, operation_result, 0),
            self.s.m.extract(current, operation_result, 1),
        );
        let side = self
            .s
            .op(current, "binary.i32", Attr::ReadNone, i32t, 40, &[w, h]);
        let side = self.s.m.cast(current, Cast::UiToFp, side, f32t);
        let fzero = self.s.m.f32(0);
        let six = self.s.m.f32(6.0f32.to_bits());
        let coarsest = self.unary(23, side);
        let coarsest = self.s.m.bin(self.cur, Bin::Sub, coarsest, six);
        let coarsest = self.binary(35, coarsest, fzero);
        let twice = self
            .s
            .m
            .f32((2.0 * sun_shadows::settings().leaf_lod_scale).to_bits());
        let footprint = self.s.m.bin(self.cur, Bin::Mul, twice, t);
        let far = self.unary(23, footprint);
        let seven = self.s.m.f32(7.0f32.to_bits());
        let far = self.s.m.bin(self.cur, Bin::Add, far, seven);
        let far = self.binary(35, far, fzero);
        self.binary(36, far, coarsest)
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::sites::sun_shadows::{self, Settings};
    use super::ANCHORED;

    #[test]
    fn every_sun_body_anchors_its_leaf_kinds_load() {
        let Some(folder) = std::env::var_os("VELO_CORPUS_DXBC_DIR").map(std::path::PathBuf::from)
        else {
            eprintln!(
                "NOTICE: skipping every_sun_body_anchors_its_leaf_kinds_load (no corpus; set VELO_CORPUS_DXBC_DIR to enforce)"
            );
            return;
        };
        let mut total = 0;
        for program in sun_shadows::PROGRAMS {
            let raw_bytes = std::fs::read(folder.join(format!("{program:016x}.dxbc"))).unwrap();
            ANCHORED.with(|n| n.borrow_mut().clear());
            let settings = Settings {
                leaf_alpha: true,
                ..Settings::DEFAULT
            };
            sun_shadows::with_settings(settings, || crate::emit::translate(&raw_bytes).unwrap());
            let anchored = ANCHORED.with(|n| n.take());
            let bodies = sun_shadows::body_ordinals(program);
            assert_eq!(anchored, bodies, "{program:016x}");
            total += bodies.len();
            let off = Settings {
                leaf_alpha: false,
                ..Settings::DEFAULT
            };
            sun_shadows::with_settings(off, || crate::emit::translate(&raw_bytes).unwrap());
            assert!(ANCHORED.with(|n| n.borrow().is_empty()), "{program:016x}");
        }
        assert_eq!(total, 256);
    }
}
