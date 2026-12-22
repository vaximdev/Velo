use super::*;
use crate::emit::by_hash;
use crate::emit::by_hash::raw_sites::*;
use std::mem;

#[derive(Default, Debug, Eq, PartialEq)]
pub(super) struct Sites {
    hash: u64,
    seen: u8,
    keep: u16,
}

impl Sites {
    pub(super) fn current() -> Self {
        let digest = by_hash::current_hash();
        if let Some(raw_value) = scoped_rr_raw(digest) {
            Self {
                hash: digest,
                seen: 0,
                keep: raw_value.keep,
            }
        } else {
            Self::default()
        }
    }

    #[inline]
    fn applies(&self, _inst: &Inst) -> bool {
        #[cfg(test)]
        if RESTORE.get().contains(&_inst.machine.offset) {
            return false;
        }
        self.hash != 0
    }

    pub(super) fn verify(&self) -> Result<(), Stop> {
        #[cfg(test)]
        if !RESTORE.get().is_empty() && self.seen == 0 {
            return Ok(());
        }
        let expected = match self.hash {
            MATERIAL => 0xff,
            OPAQUE => 7,
            WATER | WATER_SSR | CULL => 3,
            _ => 0,
        };
        if self.seen != expected {
            return Err(unsupported(0, "missing raw reflection instruction"));
        }
        Ok(())
    }
}

impl Lower<'_> {
    fn raw_read(&mut self, location: usize, register: Reg) -> Result<V, Why> {
        let value = self
            .x
            .p
            .blocks
            .iter()
            .flat_map(|block| &block.insts)
            .find(|item| item.machine.offset == location)
            .and_then(|this_value| this_value.read(register))
            .ok_or("raw reflection operand")?;
        self.i32_of(value)
    }

    fn raw_constant(&mut self, location: usize, byte: i32) -> Result<V, Why> {
        let (b, i, mut load) = self
            .x
            .p
            .blocks
            .iter()
            .enumerate()
            .find_map(|(index, block)| {
                let position_result = block
                    .insts
                    .iter()
                    .position(|instruction| instruction.machine.offset == location)?;
                Some((index, position_result, block.insts[position_result].clone()))
            })
            .ok_or("raw reflection constants")?;
        let Fields::Smem {
            offset: displacement,
            ..
        } = &mut load.fields
        else {
            return Err("raw reflection scalar load");
        };
        *displacement = byte;
        let earlier = self.capture.replace(Vec::new());
        let result = self.smem_lowered(&load, (b, i));
        let claimed = mem::replace(&mut self.capture, earlier).unwrap_or_default();
        result?;
        match claimed[..] {
            [data_word] => Ok(data_word),
            _ => Err("raw reflection constant size"),
        }
    }

    pub(super) fn raw_cycle(&mut self, instruction: &Inst, r: V) -> Result<V, Why> {
        if !self.raw.applies(instruction) {
            return Ok(r);
        }
        if self.raw.hash != OPAQUE
            || instruction.machine.offset != 0x1930
            || instruction.name() != "v_and_or_b32"
        {
            return Ok(r);
        }
        let frame = self.raw_read(0x19dc, Reg::S(56))?;
        self.raw.seen |= 4;
        let current = self.cur;
        let m = &mut self.s.m;
        let (three, seven, bit_mask) = (m.i32(3), m.i32(7), m.i32(127));
        let phase = m.bin(current, Bin::LShr, frame, three);
        let phase = m.bin(current, Bin::And, phase, seven);
        let [sx, sy] = [37, 89].map(|step| m.i32(step));
        let ox = m.bin(current, Bin::Mul, phase, sx);
        let oy = m.bin(current, Bin::Mul, phase, sy);
        let x = m.bin(current, Bin::Add, r, ox);
        let x = m.bin(current, Bin::And, x, bit_mask);
        let y = m.bin(current, Bin::LShr, r, seven);
        let y = m.bin(current, Bin::Add, y, oy);
        let y = m.bin(current, Bin::And, y, bit_mask);
        let y = m.bin(current, Bin::Shl, y, seven);
        Ok(m.bin(current, Bin::Or, y, x))
    }

    fn raw_water_xy(&mut self, instruction: &Inst, table: usize) -> Result<(V, V), Why> {
        let load = self
            .x
            .p
            .blocks
            .iter()
            .flat_map(|block| &block.insts)
            .find(|item| item.machine.offset == table && item.name() == "buffer_load_format_x")
            .ok_or("water ray table")?;
        let data_word = instruction
            .reads
            .iter()
            .find(|r| matches!(r.0, Reg::V(_)))
            .filter(|read| load.writes.contains(read))
            .ok_or("water ray word")?
            .1;
        let index = load
            .reads
            .iter()
            .find(|r| matches!(r.0, Reg::V(_)))
            .ok_or("water ray index")?
            .1;
        let (data_word, index) = (self.i32_of(data_word)?, self.i32_of(index)?);
        let Val::I32(group) = self.compute_id("groupId.i32", 94, 0) else {
            return Err("water ray group");
        };
        let thread = self.s.op(
            self.s.entry,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            self.s.t.i32,
            96,
            &[],
        );
        let current = self.cur;
        let m = &mut self.s.m;
        let (golden, eight) = (m.i32(0x9e37_79b9), m.i32(8));
        let x = m.bin(current, Bin::Mul, data_word, golden);
        let x = m.bin(current, Bin::Add, x, index);
        let y = m.bin(current, Bin::Shl, group, eight);
        let y = m.bin(current, Bin::Add, y, thread);
        Ok((x, y))
    }

    pub(super) fn raw_ray(&mut self, instruction: &Inst, r: V) -> Result<V, Why> {
        if !self.raw.applies(instruction) {
            return Ok(r);
        }
        let Some(pass) = prepass(self.raw.hash) else {
            return Ok(r);
        };
        let Some(channel) = pass
            .cvt
            .iter()
            .position(|&location| location == instruction.machine.offset)
        else {
            return Ok(r);
        };
        if instruction.name() != ["v_cvt_f32_ubyte0", "v_cvt_f32_ubyte1"][channel] {
            return Err("raw reflection byte conversion");
        }
        let (x, y) = if self.raw.hash == OPAQUE {
            let x = self.raw_read(0x328, Reg::V(10))?;
            let y = self.raw_read(0x328, Reg::V(11))?;
            let attempt = self.raw_read(0x1a90, Reg::S(15))?;
            let current = self.cur;
            let sixteen = self.s.m.i32(16);
            let attempt = self.s.m.bin(current, Bin::Shl, attempt, sixteen);
            (self.s.m.bin(current, Bin::Xor, x, attempt), y)
        } else {
            self.raw_water_xy(instruction, pass.table)?
        };
        let frame = self.raw_read(pass.frame.0, Reg::S(pass.frame.1))?;
        let render = self.raw_constant(pass.constants, 0x308)?;
        let current = self.cur;
        self.raw.seen |= 1 << channel;
        let f32t = self.s.t.f32;
        let m = &mut self.s.m;
        let sixteen = m.i32(16);
        let frame = m.bin(current, Bin::Shl, frame, sixteen);
        let z = m.bin(current, Bin::Xor, render, frame);
        let (mul, add) = (m.i32(1_664_525), m.i32(1_013_904_223));
        let mut map_result = [x, y, z].map(|item| {
            let bin_result = m.bin(current, Bin::Mul, item, mul);
            m.bin(current, Bin::Add, bin_result, add)
        });
        for round in 0..2 {
            for (i, j, k) in [(0, 1, 2), (1, 2, 0), (2, 0, 1)] {
                let bin_result = m.bin(current, Bin::Mul, map_result[j], map_result[k]);
                map_result[i] = m.bin(current, Bin::Add, map_result[i], bin_result);
            }
            if round == 0 {
                map_result = map_result.map(|item| {
                    let bin_result = m.bin(current, Bin::LShr, item, sixteen);
                    m.bin(current, Bin::Xor, item, bin_result)
                });
            }
        }
        let eight = m.i32(8);
        let bit_pattern = m.bin(current, Bin::LShr, map_result[channel], eight);
        let u = m.cast(current, Cast::UiToFp, bit_pattern, f32t);
        let factor = m.f32((256.0f32 / 16_777_216.0).to_bits());
        let half = m.f32((-0.5f32).to_bits());
        let u = m.bin(current, Bin::Mul, u, factor);
        Ok(m.bin(current, Bin::Add, u, half))
    }

    pub(super) fn raw_compare(&mut self, instruction: &Inst, r: V) -> Result<V, Why> {
        if !self.raw.applies(instruction) {
            return Ok(r);
        }
        if self.raw.hash == CULL
            && instruction.machine.offset == 0xa4c
            && instruction.name() == "v_cmpx_ne_u32"
        {
            return self.raw_cull(r);
        }
        if self.raw.hash == MATERIAL
            && instruction.name() == "v_cmp_gt_f32"
            && let Some(site) = DITHER
                .iter()
                .position(|&dither| instruction.machine.offset == dither)
        {
            let term = self.fsrc(instruction, 0)?;
            let single = self.s.m.f32(1.0f32.to_bits());
            self.raw.seen |= 1 << site;
            return Ok(self.s.m.cmp(self.cur, pred::OGE, term, single));
        }
        Ok(r)
    }

    fn raw_count(&mut self) -> Result<V, Why> {
        let layer = self.raw_read(0x38, Reg::S(6))?;
        let current = self.cur;
        let m = &mut self.s.m;
        let bit_mask = m.i32(u32::from(self.raw.keep));
        let (zero, two, three, seven) = (m.i32(0), m.i32(2), m.i32(3), m.i32(7));
        let valid = m.cmp(current, pred::IULT, layer, three);
        let index = m.bin(current, Bin::And, layer, three);
        let shift = m.bin(current, Bin::Shl, index, two);
        let code = m.bin(current, Bin::LShr, bit_mask, shift);
        let code = m.bin(current, Bin::And, code, seven);
        Ok(m.select(current, valid, code, zero))
    }

    pub(super) fn raw_tag(&mut self, instruction: &Inst, r: V) -> Result<V, Why> {
        if !self.raw.applies(instruction) {
            return Ok(r);
        }
        if self.raw.hash != CULL
            || instruction.machine.offset != 0xb94
            || instruction.name() != "v_cndmask_b32"
        {
            return Ok(r);
        }
        self.raw.seen |= 2;
        if [0, 4, 8]
            .iter()
            .all(|shift| (self.raw.keep >> shift) & 7 <= 4)
        {
            return Ok(r);
        }
        let total = self.raw_count()?;
        let v21 = self.raw_read(0xa3c, Reg::V(21))?;
        let current = self.cur;
        let m = &mut self.s.m;
        let [single, two, three, four, five, six] = [1, 2, 3, 4, 5, 6].map(|item| m.i32(item));
        let adaptive = m.cmp(current, pred::IUGT, total, four);
        let low = m.cmp(current, pred::EQ, total, five);
        let medium = m.cmp(current, pred::EQ, total, six);
        let tier = m.bin(current, Bin::Sub, v21, single);
        let tier = m.bin(current, Bin::And, tier, three);
        let limit = m.cmp(current, pred::IUGT, tier, two);
        let capped = m.select(current, limit, two, tier);
        let plus = m.bin(current, Bin::Add, capped, single);
        let marker = m.select(current, low, capped, tier);
        let marker = m.select(current, medium, plus, marker);
        let clear = m.i32(!0x0300_0000);
        let shift = m.i32(24);
        let base = m.bin(current, Bin::And, r, clear);
        let marker = m.bin(current, Bin::Shl, marker, shift);
        let tagged = m.bin(current, Bin::Or, base, marker);
        Ok(m.select(current, adaptive, tagged, r))
    }

    fn raw_cull(&mut self, r: V) -> Result<V, Why> {
        let total = self.raw_count()?;
        self.raw.seen |= 1;
        let current = self.cur;
        let zero = self.s.m.i32(0);
        let override_active = self.s.m.cmp(current, pred::NE, total, zero);
        if [0, 4, 8]
            .iter()
            .all(|shift| matches!((self.raw.keep >> shift) & 7, 0 | 4))
        {
            let yes = self.s.m.bool(true);
            return Ok(self.s.m.select(current, override_active, yes, r));
        }
        let px = self.raw_read(0x19c, Reg::V(2))?;
        let py = self.raw_read(0x1a0, Reg::V(3))?;
        let v21 = self.raw_read(0xa3c, Reg::V(21))?;
        let frame = self.raw_constant(0x9a8, 0x308)?;
        let current = self.cur;
        let m = &mut self.s.m;
        let [single, two, three, four, five, six, seven, fifteen, sixteen] =
            [1, 2, 3, 4, 5, 6, 7, 15, 16].map(|item| m.i32(item));
        let is_adapt_low = m.cmp(current, pred::EQ, total, five);
        let is_adapt_med = m.cmp(current, pred::EQ, total, six);
        let is_adapt_high = m.cmp(current, pred::EQ, total, seven);
        let is_adapt_sub = m.bin(current, Bin::Or, is_adapt_low, is_adapt_med);
        let bx = m.bin(current, Bin::LShr, px, single);
        let by = m.bin(current, Bin::LShr, py, single);
        let cyc4 = m.bin(current, Bin::LShr, frame, two);
        let cyc16 = m.bin(current, Bin::LShr, frame, four);
        let cycle = m.select(current, is_adapt_sub, cyc16, cyc4);
        let bx_high = m.bin(current, Bin::Shl, bx, sixteen);
        let coordinate = m.bin(current, Bin::Or, bx_high, by);
        let k_golden = m.i32(0x9e37_79b9);
        let k_tag = m.i32(0x424c_4b53);
        let k_super_tag = m.i32(0x5355_5052);
        let k_mul1 = m.i32(0x21f0_aaad);
        let k_mul2 = m.i32(0xf35a_2d97);
        let mask16 = m.i32(0xffff);
        let seventeen = m.i32(17);
        let eighteen = m.i32(18);
        let lx = m.bin(current, Bin::And, px, single);
        let ly = m.bin(current, Bin::And, py, single);
        let sbx = m.bin(current, Bin::LShr, bx, single);
        let sby = m.bin(current, Bin::LShr, by, single);
        let sbx_high = m.bin(current, Bin::Shl, sbx, sixteen);
        let scoord = m.bin(current, Bin::Or, sbx_high, sby);
        let slx = m.bin(current, Bin::And, bx, single);
        let sly = m.bin(current, Bin::And, by, single);
        let mut s4_perm = |coordinate: V, cyc: V, marker: V, lx: V, ly: V| {
            let mut random = m.bin(current, Bin::Xor, coordinate, k_golden);
            for mix in [cyc, marker] {
                let l6 = m.bin(current, Bin::Shl, random, six);
                let r2 = m.bin(current, Bin::LShr, random, two);
                let running_sum = m.bin(current, Bin::Add, mix, l6);
                let running_sum = m.bin(current, Bin::Add, running_sum, r2);
                random = m.bin(current, Bin::Xor, random, running_sum);
            }
            let s1 = m.bin(current, Bin::LShr, random, sixteen);
            random = m.bin(current, Bin::Xor, random, s1);
            random = m.bin(current, Bin::Mul, random, k_mul1);
            let s2 = m.bin(current, Bin::LShr, random, fifteen);
            random = m.bin(current, Bin::Xor, random, s2);
            random = m.bin(current, Bin::Mul, random, k_mul2);
            let s3 = m.bin(current, Bin::LShr, random, fifteen);
            let bin_result = m.bin(current, Bin::Xor, random, s3);
            let h_low = m.bin(current, Bin::And, bin_result, mask16);
            let h_x3 = m.bin(current, Bin::Mul, h_low, three);
            let pairing = m.bin(current, Bin::LShr, h_x3, sixteen);
            let p_is_0 = m.cmp(current, pred::EQ, pairing, zero);
            let p_is_1 = m.cmp(current, pred::EQ, pairing, single);
            let diagnostics = m.bin(current, Bin::Xor, lx, ly);
            let high_raw = m.select(current, p_is_1, lx, diagnostics);
            let high_raw = m.select(current, p_is_0, ly, high_raw);
            let low_raw = m.select(current, p_is_0, lx, ly);
            let b16 = m.bin(current, Bin::LShr, bin_result, sixteen);
            let b16 = m.bin(current, Bin::And, b16, single);
            let high = m.bin(current, Bin::Xor, high_raw, b16);
            let high_is_0 = m.cmp(current, pred::EQ, high, zero);
            let b17 = m.bin(current, Bin::LShr, bin_result, seventeen);
            let b18 = m.bin(current, Bin::LShr, bin_result, eighteen);
            let flip_low = m.select(current, high_is_0, b17, b18);
            let flip_low = m.bin(current, Bin::And, flip_low, single);
            let low = m.bin(current, Bin::Xor, low_raw, flip_low);
            let high_shl = m.bin(current, Bin::Shl, high, single);
            m.bin(current, Bin::Or, high_shl, low)
        };
        let quarter = s4_perm(coordinate, cycle, k_tag, lx, ly);
        let super_q = s4_perm(scoord, cycle, k_super_tag, slx, sly);
        let tier_raw = m.bin(current, Bin::Sub, v21, single);
        let adapt_tier = m.bin(current, Bin::And, tier_raw, three);
        let high_count = m.bin(current, Bin::Add, adapt_tier, single);
        let effective_c4 = m.select(current, is_adapt_high, high_count, total);
        let f_step = m.bin(current, Bin::Mul, frame, effective_c4);
        let slot_raw = m.bin(current, Bin::Sub, quarter, f_step);
        let slot = m.bin(current, Bin::And, slot_raw, three);
        let sub4 = m.cmp(current, pred::IULT, slot, effective_c4);
        let f_par = m.bin(current, Bin::And, frame, single);
        let f_par2 = m.bin(current, Bin::Shl, f_par, single);
        let s8_raw = m.bin(current, Bin::Sub, super_q, f_par2);
        let s8 = m.bin(current, Bin::And, s8_raw, three);
        let s8_ok = m.cmp(current, pred::IULT, s8, two);
        let f_half = m.bin(current, Bin::LShr, frame, single);
        let q8_raw = m.bin(current, Bin::Sub, quarter, f_half);
        let q8 = m.bin(current, Bin::And, q8_raw, three);
        let q8_ok = m.cmp(current, pred::EQ, q8, zero);
        let sub8 = m.bin(current, Bin::And, s8_ok, q8_ok);
        let s16_raw = m.bin(current, Bin::Sub, super_q, frame);
        let s16 = m.bin(current, Bin::And, s16_raw, three);
        let s16_ok = m.cmp(current, pred::EQ, s16, zero);
        let q16_raw = m.bin(current, Bin::Sub, quarter, cyc4);
        let q16 = m.bin(current, Bin::And, q16_raw, three);
        let q16_ok = m.cmp(current, pred::EQ, q16, zero);
        let sub16 = m.bin(current, Bin::And, s16_ok, q16_ok);
        let q4_raw = m.bin(current, Bin::Sub, quarter, frame);
        let q4 = m.bin(current, Bin::And, q4_raw, three);
        let sub_q = m.cmp(current, pred::EQ, q4, zero);
        let f_dbl = m.bin(current, Bin::Shl, frame, single);
        let h4_raw = m.bin(current, Bin::Sub, quarter, f_dbl);
        let h4 = m.bin(current, Bin::And, h4_raw, three);
        let sub_h = m.cmp(current, pred::IULT, h4, two);
        let cap_low = m.cmp(current, pred::IUGT, adapt_tier, two);
        let tag_low = m.select(current, cap_low, two, adapt_tier);
        let cap_med = m.cmp(current, pred::IUGT, high_count, three);
        let tag_med = m.select(current, cap_med, three, high_count);
        let marker = m.select(current, is_adapt_med, tag_med, tag_low);
        let tag_is_1 = m.cmp(current, pred::EQ, marker, single);
        let tag_is_2 = m.cmp(current, pred::EQ, marker, two);
        let tag_is_3 = m.cmp(current, pred::EQ, marker, three);
        let sub_adapt = m.select(current, tag_is_1, sub8, sub16);
        let sub_adapt = m.select(current, tag_is_2, sub_q, sub_adapt);
        let sub_adapt = m.select(current, tag_is_3, sub_h, sub_adapt);
        let traced = m.select(current, is_adapt_sub, sub_adapt, sub4);
        Ok(m.select(current, override_active, traced, r))
    }
}

#[cfg(test)]
thread_local! {
    static RESTORE: std::cell::Cell<&'static [usize]> = const { std::cell::Cell::new(&[]) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::{translate, translate_rr_raw, with_static_view_promo};

    #[test]
    fn rr_raw_sites_are_inert_outside_the_scope() {
        for digest in RR_RAW {
            let _hash = crate::emit::by_hash::enter_hash(digest);
            assert_eq!(Sites::current(), Sites::default(), "{digest:016x}");
            with_rr_raw(RrRaw::default(), || {
                assert_eq!(Sites::current().hash, digest)
            });
            assert_eq!(Sites::current(), Sites::default(), "{digest:016x}");
        }
    }

    #[test]
    fn rr_raw_restoring_only_the_named_sites_reproduces_stock() {
        let folder = std::env::var_os("VELO_CORPUS_DXBC_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| "./shader-corpus".into());
        if !folder.is_dir() {
            assert!(
                std::env::var("VELO_RR_RAW_REQUIRE").as_deref() != Ok("1")
                    && std::env::var_os("VELO_CORPUS_DXBC_DIR").is_none(),
                "missing title corpus at {}",
                folder.display()
            );
            eprintln!("Skipping raw site comparison without the title corpus");
            return;
        }
        if crate::emit::shader_opt() != 0 {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .env("VELO_SHADER_OPT", "0")
                .arg("rr_raw_restoring_only_the_named_sites_reproduces_stock")
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "{}{}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
            return;
        }
        let sites: [(u64, &'static [usize]); 5] = [
            (OPAQUE, &[0x1930, 0x1ab8, 0x1abc]),
            (WATER, &[0x6e8, 0x6ec]),
            (WATER_SSR, &[0x818, 0x81c]),
            (CULL, &[0xa4c, 0xb94]),
            (
                MATERIAL,
                &[
                    0x334c, 0x3408, 0x34b8, 0x3730, 0x37dc, 0x3a68, 0x3b14, 0x3bc4,
                ],
            ),
        ];
        crate::with_translation_setting(&TEST_HOST_WAVE, Some(32), || {
            with_static_view_promo(true, || {
                for (h, offsets) in sites {
                    let raw_bytes = std::fs::read(folder.join(format!("{h:016x}.dxbc"))).unwrap();
                    let stock = translate(&raw_bytes).unwrap();
                    let restored = |list| {
                        crate::with_translation_setting(&RESTORE, list, || {
                            translate_rr_raw(&raw_bytes, RrRaw { keep: 0x744 })
                        })
                    };
                    let same =
                        |host_shader: &crate::emit::HostShader| host_shader.dxil == stock.dxil;
                    assert!(
                        same(&restored(offsets).unwrap()),
                        "unrelated edit in {h:016x}"
                    );
                    assert!(!same(&restored(&[]).unwrap()), "no change in {h:016x}");
                    if h == MATERIAL {
                        let shifted: &'static [usize] = &[
                            0x3350, 0x3408, 0x34b8, 0x3730, 0x37dc, 0x3a68, 0x3b14, 0x3bc4,
                        ];
                        assert!(restored(shifted).is_err(), "missed material compare");
                    }
                }
            })
        });
    }
}
