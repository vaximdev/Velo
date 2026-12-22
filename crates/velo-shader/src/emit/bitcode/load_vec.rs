//! `W4-LOAD-VECTORIZE-ALIGN`: proven raw-buffer alignment propagation
//! (`align=8` / `align=16`) and basic-block contiguous `+4` scalar
//! `rawBufferLoad` coalescing (`v2` / `v3` / `v4`).
//!
//! Soundness invariants:
//! 1. **Hardware base alignment (`handle_base_tz`):**
//!    - `dx.op.createHandleFromHeap` (view heap): `descriptor::host::raw_window`
//!      rounds every raw buffer view start down to 16 bytes (`start - start % 16`),
//!      placing `start % 16` into `SLOT_SHIFTS` (`t253`), and whole-heap buffers
//!      are 64 KiB aligned => `base_tz = 4` (16-byte aligned).
//!    - Root UAVs (`createHandleFromBinding` class `1`): host binds at 16-byte
//!      aligned base with `USER_VIEW_BIAS`, and system UAVs are whole buffers
//!      => `base_tz = 4` (16-byte aligned).
//!    - System Root SRVs (`createHandleFromBinding` class `0`, `ROOT_CBV_SPACE`,
//!      register `>= SLOT_TABLES` = `252`): whole D3D12 host buffers => `base_tz = 4`.
//!    - Title Root SRVs (`register < SLOT_TABLES`): bound directly at the title's
//!      4-byte-aligned GPU VA (`!is_spilled`) => `base_tz = 2` (`align = 4` max;
//!      NEVER upgraded above 4).
//! 2. **Byte-offset alignment (`tz32`):**
//!    - Monotone greatest-fixed-point lattice over 32-bit SSA values (`0..=32`
//!      known trailing zero bits). Unaligned or runtime-shifted offsets (such as
//!      `t253` `SLOT_SHIFTS` or `USER_VIEW_BIAS` loads) evaluate to `tz = 0`,
//!      keeping `align = 4`.
//! 3. **Contiguous `+4` scalar load coalescing (`vectorize_raw_loads`):**
//!    - Partitioned strictly into write-free epochs inside each reachable basic
//!      block (every store, atomic, barrier, or other `Effect::Writes` call closes
//!      all open groups — zero reordering across side effects or synchronization).
//!    - Merges `W` (`2..=4`) scalar `mask=1` `rawBufferLoad.f32` calls sharing
//!      `(handle, base, shift, umin_clamp)` at offsets `d0 + 4*k` ONLY when:
//!      (a) every use of each member load is `Extract(_, 0)`,
//!      (b) `shift` (if present) is provably `<= CONSTANTS_REACH` (`0x7fff_0000`)
//!          so `off_k < 0x7fff_ffc0` implies `off_k + shift < 0xffff_ffc0 < 2^32`,
//!      (c) `off_0 + 4*(W - 1)` is provably wrap-free and cannot straddle the
//!          `0x7fff_ffc0` clamp boundary.

use super::uniformity;
use crate::det::HashMap;
use crate::emit;
use crate::emit::by_hash::tune_table;
use crate::emit::shader::STATIC_VIEW_SPACE;
use std::collections::BTreeMap;
use std::mem;

use crate::emit::shader::{ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_TABLES};

use super::opt::{FOLD, LOADS, REUSE};
use super::{Bin, Cast, Const, Inst, Module, Op, Term, Ty, TypeDef, V, for_each_operand, pred};

const RAW_CLAMP_MAX: u32 = 0x7fff_ffc0;
const SHIFT_SAFE_MAX: u32 = 0x7fff_0000;
/// Maximum intra-block instruction span (`pos_max - pos_min`) for coalescing
/// scalar loads, preventing long-range register pressure stretches across large blocks.
const MAX_COALESCE_INST_SPAN: usize = 64;
/// Widened intra-block span for strictly wave-uniform loads (`UR*`-resident, zero per-lane VGPR bloat).
const MAX_UNIFORM_COALESCE_INST_SPAN: usize = 192;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GroupKey {
    load_func: u32,
    handle: V,
    base: Option<V>,
    shift: Option<V>,
    umin_func: Option<u32>,
}

#[derive(Clone, Copy)]
struct LoadCand {
    pos: usize,
    inst: u32,
    func: u32,
    delta: u32,
}

struct CoalescePlan {
    anchor_pos: usize,
    load_func: u32,
    umin_func: Option<u32>,
    handle: V,
    base: Option<V>,
    d0: u32,
    shift: Option<V>,
    members: Vec<u32>,
}

impl Module {
    pub(super) fn optimize_raw_loads_and_alignment(&mut self, passes: u32) {
        if passes & LOADS != 0 {
            let vectorized = self.vectorize_raw_loads();
            if vectorized && passes & (FOLD | REUSE) != 0 {
                self.merge(passes & (FOLD | REUSE), &mut None);
            }
        }
        self.propagate_raw_alignment();
    }

    pub(crate) fn note_table_word(&mut self, block: usize, base: V, number: u32, data_word: V) {
        self.table_words.push((block, base, number, data_word));
    }

    fn table_address_matches(&self, byte: V, base: V, displacement: u32) -> bool {
        // Shader::bound may have wrapped this in UMin with RAW_CLAMP_MAX.
        // Compressed table offsets are strictly below 2^29, so it is a no-op.
        let V::Inst(shl) = self.unpeel_raw_clamp(byte).0 else {
            return false;
        };
        let Op::Bin(Bin::Shl, V::Inst(shr), two, 0) = self.insts[shl as usize].op else {
            return false;
        };
        let Op::Bin(Bin::LShr, V::Inst(add), five, 0) = self.insts[shr as usize].op else {
            return false;
        };
        let Op::Bin(Bin::Add, root, k, 0) = self.insts[add as usize].op else {
            return false;
        };
        root == base
            && self.u32_const(k) == Some(displacement)
            && self.u32_const(two) == Some(2)
            && self.u32_const(five) == Some(5)
    }

    /// Before ordinary CSE loses the guest address expression, group directly
    /// demanded words in a write-free block. Limit extra control flow to one
    /// diamond per block, preferring a full four-word read.
    pub(crate) fn join_table_words(&mut self) -> usize {
        if self.table_words.len() < 2 {
            return 0;
        }
        let effects = self.effects();
        let mut uses = vec![0u8; self.insts.len()];
        let mut total = |v| {
            if let V::Inst(instruction) = v {
                uses[instruction as usize] = uses[instruction as usize].saturating_add(1);
            }
        };
        for block in &self.blocks {
            for &item in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[item as usize].op, &mut total);
            }
            if let Some(Term::CondBr(condition, ..)) = block.term {
                total(condition);
            }
        }
        let mut blocks = BTreeMap::new();
        for (b, base, k, data_word) in mem::take(&mut self.table_words) {
            let V::Inst(instruction) = data_word else {
                continue;
            };
            let Op::Extract(V::Inst(raw_value), 0) = self.insts[instruction as usize].op else {
                continue;
            };
            let Op::Call(f, arguments) = &self.insts[raw_value as usize].op else {
                continue;
            };
            if self.funcs[*f as usize].name == "dx.op.rawBufferLoad.i32"
                && arguments.len() == 6
                && self.i8_const(arguments[4]) == Some(1)
                && self.u32_const(arguments[5]) == Some(4)
                && uses[raw_value as usize] == 1
                && self.table_address_matches(arguments[2], base, k)
                && self.root_binding_info(arguments[1]) == Some((u32::from(SLOT_TABLES), 1, 0))
            {
                blocks.entry(b).or_insert_with(Vec::new).push((
                    base,
                    k,
                    raw_value,
                    instruction,
                    arguments[1],
                ));
            }
        }
        let mut joined = 0;
        for (b, data_words) in blocks {
            if data_words.len() < 2 || self.whole_quad.contains(&b) {
                continue;
            }
            let mut epoch = 0;
            let mut locations = HashMap::default();
            for (position, &identifier) in self.blocks[b].body.iter().enumerate() {
                if self.has_effect(&effects, identifier) {
                    epoch += 1;
                }
                locations.insert(identifier, (epoch, position));
            }
            'width: for width in [4, 2] {
                for &(base, item, raw_value, data_word, raw_handle) in &data_words {
                    let Some(&(version, begin)) = locations.get(&raw_value) else {
                        continue;
                    };
                    if !locations
                        .get(&data_word)
                        .is_some_and(|&(value, position)| value == version && position > begin)
                    {
                        continue;
                    }
                    let mut members = vec![(raw_value, data_word)];
                    for index in 1..width {
                        let Some(&(_, _, identifier, output, _)) = data_words.iter().find(
                            |&&(this_item, off, identifier, output, inner_item)| {
                                base == this_item
                                    && raw_handle == inner_item
                                    && off == item.wrapping_add(32 * index)
                                    && locations.get(&identifier).is_some_and(
                                        |&(value, position)| {
                                            value == version
                                                && position >= begin
                                                && position - begin <= MAX_COALESCE_INST_SPAN
                                        },
                                    )
                                    && locations.get(&output).is_some_and(|&(value, position)| {
                                        value == version && position > begin
                                    })
                            },
                        ) else {
                            break;
                        };
                        members.push((identifier, output));
                    }
                    if members.len() == width as usize {
                        self.emit_table_span(b, begin, &members);
                        joined += 1;
                        break 'width;
                    }
                }
            }
        }
        joined
    }

    // host_table_dword emits one private raw load and its sole channel-zero
    // projection. Keep the original scalar projection IDs as phis, so no
    // consumer can accidentally observe another channel or a status word.
    fn emit_table_span(&mut self, number: usize, begin: usize, members: &[(u32, u32)]) {
        let Op::Call(f, mut arguments) = self.insts[members[0].0 as usize].op.clone() else {
            unreachable!()
        };
        let byte = arguments[2];
        let tail = self.split_tail(number, begin);
        let wide = self.new_block();
        let slow = self.new_block();
        self.blocks[tail].body.retain(|identifier| {
            !members
                .iter()
                .any(|(r, output)| identifier == r || identifier == output)
        });
        // ((guest + 32*n) mod 2^32 >> 5) << 2 equals
        // (byte + 4*n) mod 2^29. Even a wrapped base+k is legal.
        let bit_mask = self.i32((1 << 29) - 1);
        let finish = self.i32((1 << 29) - 4 * members.len() as u32);
        let safe = self.cmp(number, pred::IULE, byte, finish);
        self.terminate(number, Term::CondBr(safe, wide, slow));
        let mut vec_arguments = arguments.clone();
        vec_arguments[4] = self.i8((1 << members.len()) - 1);
        let load = self.call(wide, V::Func(f), vec_arguments);
        for (index, &(_, output)) in members.iter().enumerate() {
            let lane = self.extract(wide, load, index as u32);
            let delta = self.i32(4 * index as u32);
            let location = self.bin(slow, Bin::Add, byte, delta);
            arguments[2] = self.bin(slow, Bin::And, location, bit_mask);
            let single = self.call(slow, V::Func(f), arguments.clone());
            let scalar = self.extract(slow, single, 0);
            self.insts[output as usize].op = Op::Phi(vec![(lane, wide), (scalar, slow)]);
            self.blocks[tail].phis.push(output);
        }
        self.terminate(wide, Term::Br(tail));
        self.terminate(slow, Term::Br(tail));
    }

    fn is_i32(&self, type_id: Ty) -> bool {
        self.types[type_id.0 as usize] == TypeDef::Int(32)
    }

    fn u32_const(&self, v: V) -> Option<u32> {
        let V::Const(c) = v else { return None };
        let (type_id, Const::Int(x)) = &self.consts[c as usize] else {
            return None;
        };
        self.is_i32(*type_id).then_some(*x as u32)
    }

    fn i8_const(&self, v: V) -> Option<u8> {
        let V::Const(c) = v else { return None };
        let (type_id, Const::Int(x)) = &self.consts[c as usize] else {
            return None;
        };
        (self.types[type_id.0 as usize] == TypeDef::Int(8)).then_some(*x as u8)
    }

    fn push_into(&mut self, output: &mut Vec<u32>, type_id: Ty, operation: Op) -> V {
        let identifier = self.insts.len() as u32;
        self.insts.push(Inst {
            ty: type_id,
            op: operation,
        });
        output.push(identifier);
        V::Inst(identifier)
    }

    /// Root binding descriptor `(first, space, class)` when `h` is an annotated
    /// `dx.op.createHandleFromBinding` handle (`class`: `0` SRV, `1` UAV, `2` CBV).
    fn root_binding_info(&self, h: V) -> Option<(u32, u32, u8)> {
        let V::Inst(ann_id) = h else { return None };
        let Op::Call(af, aargs) = &self.insts[ann_id as usize].op else {
            return None;
        };
        if self.funcs[*af as usize].name != "dx.op.annotateHandle" {
            return None;
        }
        let V::Inst(mk_id) = *aargs.get(1)? else {
            return None;
        };
        let Op::Call(mf, margs) = &self.insts[mk_id as usize].op else {
            return None;
        };
        if self.funcs[*mf as usize].name != "dx.op.createHandleFromBinding" {
            return None;
        }
        let V::Const(bind_c) = *margs.get(1)? else {
            return None;
        };
        let Const::Aggregate(fields) = &self.consts[bind_c as usize].1 else {
            return None;
        };
        let field_u32 = |index: usize| match self.consts.get(*fields.get(index)? as usize)?.1 {
            Const::Int(int) => Some(int as u32),
            _ => None,
        };
        Some((field_u32(0)?, field_u32(2)?, field_u32(3)? as u8))
    }

    /// Computes `(handle_tz, tz32, max_u32)` across reachable instructions:
    /// - `handle_tz[i]`: known trailing-zero bits (`2..=4`, i.e., `4B..=16B`)
    ///   of each handle's hardware base address on D3D12.
    /// - `tz32[i]`: known trailing-zero bits (`0..=32`; `v % 2^tz32 == 0`).
    /// - `max_u32[i]`: sound unsigned upper bound (`v <= max_u32[i]`).
    ///
    /// Fails closed to `(handle_tz = 2, tz32 = 0, max_u32 = u32::MAX)` if any
    /// 34-sweep fixed-point loop exits with `changed == true`.
    fn compute_lattices(&self, reached: &[bool]) -> (Vec<u8>, Vec<u8>, Vec<u32>) {
        let instruction_count = self.insts.len();
        let mut handle_tz = vec![2u8; instruction_count];
        let mut tz = vec![0u8; instruction_count];
        let mut high = vec![u32::MAX; instruction_count];

        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &item in block.phis.iter().chain(&block.body) {
                handle_tz[item as usize] = 4;
                if self.is_i32(self.insts[item as usize].ty) {
                    tz[item as usize] = 32;
                    high[item as usize] = 0;
                }
            }
        }

        let value_htz = |htz: &[u8], v: V| -> u8 {
            match v {
                V::Inst(instruction) => htz[instruction as usize],
                _ => 2,
            }
        };
        let tz_of = |raw_bytes: &[u8], v: V| -> u8 {
            match v {
                V::Const(c) => match &self.consts[c as usize] {
                    (type_id, Const::Int(x)) if self.is_i32(*type_id) => {
                        (*x as u32).trailing_zeros() as u8
                    }
                    _ => 0,
                },
                V::Inst(instruction) => raw_bytes[instruction as usize],
                _ => 0,
            }
        };
        let high_of = |high: &[u32], v: V| -> u32 {
            match v {
                V::Const(c) => match &self.consts[c as usize] {
                    (type_id, Const::Int(x)) if self.is_i32(*type_id) => *x as u32,
                    _ => u32::MAX,
                },
                V::Inst(instruction) => high[instruction as usize],
                _ => u32::MAX,
            }
        };

        // 1. Greatest fixed point for `handle_tz` (`2..=4`), 34-sweep cap.
        let mut h_changed = false;
        for _ in 0..34 {
            h_changed = false;
            for (index, block) in self.blocks.iter().enumerate() {
                if !reached[index] {
                    continue;
                }
                for &item in &block.phis {
                    let Op::Phi(inc) = &self.insts[item as usize].op else {
                        continue;
                    };
                    let following = inc
                        .iter()
                        .filter(|(_, origin)| reached[*origin])
                        .map(|&(this_item, _)| value_htz(&handle_tz, this_item))
                        .min()
                        .unwrap_or(2)
                        .clamp(2, 4);
                    if following != handle_tz[item as usize] {
                        handle_tz[item as usize] = following;
                        h_changed = true;
                    }
                }
                for &item in &block.body {
                    let following = match &self.insts[item as usize].op {
                        Op::Call(f, arguments) => match self.funcs[*f as usize].name.as_str() {
                            "dx.op.createHandleFromHeap" => {
                                // `samplerHeap` == false => view heap (16B-aligned base).
                                if arguments
                                    .get(2)
                                    .and_then(|&argument| self.int_value(argument))
                                    == Some(0)
                                {
                                    4
                                } else {
                                    2
                                }
                            }
                            "dx.op.createHandleFromBinding" => {
                                let bind = arguments.get(1).and_then(|&argument| {
                                    let V::Const(c) = argument else { return None };
                                    let Const::Aggregate(fields) = &self.consts[c as usize].1
                                    else {
                                        return None;
                                    };
                                    let callback = |number: usize| match self.consts
                                        [*fields.get(number)? as usize]
                                        .1
                                    {
                                        Const::Int(int) => Some(int as u32),
                                        _ => None,
                                    };
                                    Some((callback(0)?, callback(2)?, callback(3)? as u8))
                                });
                                match bind {
                                    // Root UAVs & promoted space4 UAVs: 16B-aligned on host.
                                    Some((_, _, 1)) => 4,
                                    // Promoted space4 raw SRVs: 16B-aligned on host (same raw_window).
                                    Some((_, space, 0)) if space == STATIC_VIEW_SPACE => 4,
                                    // System Root SRVs (252..=255 in space 1): whole host buffers.
                                    Some((slot, space, 0))
                                        if space == ROOT_CBV_SPACE
                                            && slot >= u32::from(SLOT_TABLES) =>
                                    {
                                        4
                                    }
                                    // Title Root SRVs (< 252): 4B-aligned GPU VA.
                                    _ => 2,
                                }
                            }
                            "dx.op.annotateHandle" => arguments
                                .get(1)
                                .map_or(2, |&argument| value_htz(&handle_tz, argument)),
                            _ => 2,
                        },
                        Op::Select(_, t, f) => {
                            value_htz(&handle_tz, *t).min(value_htz(&handle_tz, *f))
                        }
                        _ => 2,
                    };
                    if following != handle_tz[item as usize] {
                        handle_tz[item as usize] = following;
                        h_changed = true;
                    }
                }
            }
            if !h_changed {
                break;
            }
        }

        // 2. Greatest fixed point for `tz` (`0..=32`), 34-sweep cap.
        let mut tz_changed = false;
        for _ in 0..34 {
            tz_changed = false;
            for (index, block) in self.blocks.iter().enumerate() {
                if !reached[index] {
                    continue;
                }
                for &item in &block.phis {
                    if !self.is_i32(self.insts[item as usize].ty) {
                        continue;
                    }
                    let Op::Phi(inc) = &self.insts[item as usize].op else {
                        continue;
                    };
                    let following = inc
                        .iter()
                        .filter(|(_, origin)| reached[*origin])
                        .map(|&(this_item, _)| tz_of(&tz, this_item))
                        .min()
                        .unwrap_or(0);
                    if following != tz[item as usize] {
                        tz[item as usize] = following;
                        tz_changed = true;
                    }
                }
                for &item in &block.body {
                    let instruction = &self.insts[item as usize];
                    if !self.is_i32(instruction.ty) {
                        continue;
                    }
                    let following = match &instruction.op {
                        Op::Bin(operation, left, right, _) => match operation {
                            Bin::Add | Bin::Sub | Bin::Or | Bin::Xor => {
                                tz_of(&tz, *left).min(tz_of(&tz, *right))
                            }
                            Bin::And => tz_of(&tz, *left).max(tz_of(&tz, *right)),
                            Bin::Mul => {
                                tz_of(&tz, *left).saturating_add(tz_of(&tz, *right)).min(32)
                            }
                            Bin::Shl => match self.u32_const(*right) {
                                Some(s) if s < 32 => {
                                    tz_of(&tz, *left).saturating_add(s as u8).min(32)
                                }
                                _ => 0,
                            },
                            _ => 0,
                        },
                        Op::Select(_, t, f) => tz_of(&tz, *t).min(tz_of(&tz, *f)),
                        Op::Call(f, args) => {
                            if self.funcs[*f as usize].name == "dx.op.binary.i32"
                                && args.len() == 3
                                && matches!(self.u32_const(args[0]), Some(39 | 40))
                            {
                                tz_of(&tz, args[1]).min(tz_of(&tz, args[2]))
                            } else {
                                0
                            }
                        }
                        _ => 0,
                    };
                    if following != tz[item as usize] {
                        tz[item as usize] = following;
                        tz_changed = true;
                    }
                }
            }
            if !tz_changed {
                break;
            }
        }

        // 3. Least fixed point for `max_u32` (widening from pass 8), 34-sweep cap.
        let mut high_changed = false;
        for items in 0..34 {
            high_changed = false;
            let widen = items >= 8;
            for (index, block) in self.blocks.iter().enumerate() {
                if !reached[index] {
                    continue;
                }
                for &item in &block.phis {
                    if !self.is_i32(self.insts[item as usize].ty) {
                        continue;
                    }
                    let Op::Phi(inc) = &self.insts[item as usize].op else {
                        continue;
                    };
                    let following = inc
                        .iter()
                        .filter(|(_, origin)| reached[*origin])
                        .map(|&(this_item, _)| high_of(&high, this_item))
                        .max()
                        .unwrap_or(u32::MAX);
                    if following > high[item as usize] {
                        high[item as usize] = if widen { u32::MAX } else { following };
                        high_changed = true;
                    }
                }
                for &item in &block.body {
                    let instruction = &self.insts[item as usize];
                    if !self.is_i32(instruction.ty) {
                        continue;
                    }
                    let following = match &instruction.op {
                        Op::Bin(operation, left, right, _) => {
                            let (ha, hb) = (high_of(&high, *left), high_of(&high, *right));
                            match operation {
                                Bin::And => ha.min(hb),
                                Bin::LShr => match self.u32_const(*right) {
                                    Some(s) if s < 32 => ha >> s,
                                    _ => u32::MAX,
                                },
                                Bin::URem => match self.u32_const(*right) {
                                    Some(m) if m > 0 => ha.min(m - 1),
                                    _ => ha,
                                },
                                Bin::UDiv => match self.u32_const(*right) {
                                    Some(d) if d > 0 => ha / d,
                                    _ => ha,
                                },
                                Bin::Shl => match self.u32_const(*right) {
                                    Some(s) if s < 32 => {
                                        let p = u64::from(ha) << s;
                                        if p <= u64::from(u32::MAX) {
                                            p as u32
                                        } else {
                                            u32::MAX
                                        }
                                    }
                                    _ => u32::MAX,
                                },
                                Bin::Mul => {
                                    let p = u64::from(ha) * u64::from(hb);
                                    if p <= u64::from(u32::MAX) {
                                        p as u32
                                    } else {
                                        u32::MAX
                                    }
                                }
                                Bin::Add => {
                                    let s = u64::from(ha) + u64::from(hb);
                                    if s <= u64::from(u32::MAX) {
                                        s as u32
                                    } else {
                                        u32::MAX
                                    }
                                }
                                Bin::Or | Bin::Xor => {
                                    let top = ha | hb;
                                    if top == 0 {
                                        0
                                    } else {
                                        u32::MAX >> top.leading_zeros()
                                    }
                                }
                                _ => u32::MAX,
                            }
                        }
                        Op::Cast(Cast::ZExt, x) => match self.types[self.type_of(*x).0 as usize] {
                            TypeDef::Int(bit_pattern) if bit_pattern < 32 => {
                                ((1u64 << bit_pattern) - 1) as u32
                            }
                            _ => u32::MAX,
                        },
                        Op::Select(_, t, f) => high_of(&high, *t).max(high_of(&high, *f)),
                        Op::Call(f, arguments) => match self.funcs[*f as usize].name.as_str() {
                            "dx.op.binary.i32"
                                if arguments.len() == 3
                                    && self.u32_const(arguments[0]) == Some(40) =>
                            {
                                high_of(&high, arguments[1]).min(high_of(&high, arguments[2]))
                            }
                            "dx.op.threadIdInGroup.i32" | "dx.op.flattenedThreadIdInGroup.i32" => {
                                1023
                            }
                            "dx.op.waveGetLaneIndex" => 127,
                            _ => u32::MAX,
                        },
                        _ => u32::MAX,
                    };
                    if following > high[item as usize] {
                        high[item as usize] = if widen { u32::MAX } else { following };
                        high_changed = true;
                    }
                }
            }
            if !high_changed {
                break;
            }
        }

        // Fail closed across all three lattices if any 34-sweep cap failed to converge.
        if h_changed || tz_changed || high_changed {
            handle_tz.fill(2);
            tz.fill(0);
            high.fill(u32::MAX);
        }

        (handle_tz, tz, high)
    }

    fn is_system_table_load(&self, v: V, expected_slot: u8, depth: u8) -> bool {
        if depth > 6 {
            return false;
        }
        let V::Inst(instruction) = v else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Cast(Cast::Bitcast, nested) => {
                let V::Inst(ext_id) = *nested else {
                    return false;
                };
                let Op::Extract(V::Inst(load_id), 0) = self.insts[ext_id as usize].op else {
                    return false;
                };
                let Op::Call(f, arguments) = &self.insts[load_id as usize].op else {
                    return false;
                };
                if !self.funcs[*f as usize]
                    .name
                    .starts_with("dx.op.rawBufferLoad")
                {
                    return false;
                }
                arguments
                    .get(1)
                    .and_then(|&argument| self.root_binding_info(argument))
                    .is_some_and(|(slot, space, class)| {
                        slot == u32::from(expected_slot) && space == ROOT_CBV_SPACE && class == 0
                    })
            }
            Op::Select(_, t, f) => {
                self.is_system_table_load(*t, expected_slot, depth + 1)
                    && self.is_system_table_load(*f, expected_slot, depth + 1)
            }
            Op::Phi(inc) => {
                !inc.is_empty()
                    && inc
                        .iter()
                        .all(|&(item, _)| self.is_system_table_load(item, expected_slot, depth + 1))
            }
            _ => false,
        }
    }

    /// True when `s` is provably `<= SHIFT_SAFE_MAX` (`0x7fff_0000`), either by
    /// `max_u32` or because it is a host view-shift (`SLOT_SHIFTS` `t253` or
    /// `listed_shift` `select(in_heap, t252_word << 4, t253_shift)`).
    fn is_bounded_view_shift(&self, s: V, high: &[u32], depth: u8) -> bool {
        if depth > 6 {
            return false;
        }
        let maximum_v = match s {
            V::Const(c) => match &self.consts[c as usize] {
                (type_id, Const::Int(x)) if self.is_i32(*type_id) => *x as u32,
                _ => u32::MAX,
            },
            V::Inst(instruction) => high[instruction as usize],
            _ => u32::MAX,
        };
        if maximum_v <= SHIFT_SAFE_MAX {
            return true;
        }
        if self.is_system_table_load(s, SLOT_SHIFTS, 0) {
            return true;
        }
        let V::Inst(instruction) = s else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Bin(Bin::Shl, w, sh, _) if self.u32_const(*sh) == Some(4) => {
                self.is_system_table_load(*w, SLOT_TABLES, 0)
            }
            Op::Select(_, t, f) => {
                self.is_bounded_view_shift(*t, high, depth + 1)
                    && self.is_bounded_view_shift(*f, high, depth + 1)
            }
            Op::Phi(inc) => {
                !inc.is_empty()
                    && inc
                        .iter()
                        .all(|&(item, _)| self.is_bounded_view_shift(item, high, depth + 1))
            }
            _ => false,
        }
    }

    fn unpeel_raw_clamp(&self, v: V) -> (V, Option<u32>) {
        let V::Inst(instruction) = v else {
            return (v, None);
        };
        let Op::Call(f, arguments) = &self.insts[instruction as usize].op else {
            return (v, None);
        };
        if self.funcs[*f as usize].name == "dx.op.binary.i32"
            && arguments.len() == 3
            && self.u32_const(arguments[0]) == Some(40)
        {
            if self.u32_const(arguments[2]) == Some(RAW_CLAMP_MAX) {
                return (arguments[1], Some(*f));
            }
            if self.u32_const(arguments[1]) == Some(RAW_CLAMP_MAX) {
                return (arguments[2], Some(*f));
            }
        }
        (v, None)
    }

    fn match_shifted(&self, v: V) -> Option<(V, V)> {
        let V::Inst(sel_id) = v else { return None };
        let Op::Select(condition, off_arm, biased_arm) = self.insts[sel_id as usize].op else {
            return None;
        };
        let V::Inst(cmp_id) = condition else {
            return None;
        };
        let Op::Cmp(pred::IULT, cmp_lhs, shift_cand) = self.insts[cmp_id as usize].op else {
            return None;
        };
        if cmp_lhs != biased_arm {
            return None;
        }
        let V::Inst(add_id) = biased_arm else {
            return None;
        };
        let Op::Bin(Bin::Add, left, right, _) = self.insts[add_id as usize].op else {
            return None;
        };
        if (left == off_arm && right == shift_cand) || (right == off_arm && left == shift_cand) {
            Some((off_arm, shift_cand))
        } else {
            None
        }
    }

    fn peel_noop_umin(&self, v: V, high: &[u32]) -> V {
        let V::Inst(instruction) = v else { return v };
        let Op::Call(f, arguments) = &self.insts[instruction as usize].op else {
            return v;
        };
        if self.funcs[*f as usize].name == "dx.op.binary.i32"
            && arguments.len() == 3
            && self.u32_const(arguments[0]) == Some(40)
        {
            let high_value = |x: V| match x {
                V::Const(_) => self.u32_const(x).unwrap_or(u32::MAX),
                V::Inst(this_instruction) => high[this_instruction as usize],
                _ => u32::MAX,
            };
            if let Some(k) = self.u32_const(arguments[2])
                && high_value(arguments[1]) <= k
            {
                return arguments[1];
            }
            if let Some(k) = self.u32_const(arguments[1])
                && high_value(arguments[2]) <= k
            {
                return arguments[2];
            }
        }
        v
    }

    fn decompose_offset(
        &self,
        v: V,
        raw_bytes: &[u8],
        high: &[u32],
        depth: u8,
    ) -> (Option<V>, u32) {
        if depth > 8 {
            return (Some(v), 0);
        }
        let peel_noop_umin_result = self.peel_noop_umin(v, high);
        if let Some(k) = self.u32_const(peel_noop_umin_result) {
            return (None, k);
        }
        let V::Inst(instruction) = peel_noop_umin_result else {
            return (Some(peel_noop_umin_result), 0);
        };
        let tz_value = |x: V| -> u8 {
            match x {
                V::Const(_) => self.u32_const(x).map_or(0, |u| u.trailing_zeros() as u8),
                V::Inst(this_instruction) => raw_bytes[this_instruction as usize],
                _ => 0,
            }
        };
        match self.insts[instruction as usize].op {
            Op::Bin(Bin::Add, left, right, _) => {
                if let Some(k) = self.u32_const(right) {
                    let (base, d) = self.decompose_offset(left, raw_bytes, high, depth + 1);
                    return (base, d.wrapping_add(k));
                }
                if let Some(k) = self.u32_const(left) {
                    let (base, d) = self.decompose_offset(right, raw_bytes, high, depth + 1);
                    return (base, d.wrapping_add(k));
                }
                (Some(peel_noop_umin_result), 0)
            }
            Op::Bin(Bin::Or, left, right, _) => {
                if let Some(k) = self.u32_const(right) {
                    let ta = tz_value(left);
                    if ta > 0 && (ta >= 32 || k < (1u32 << ta)) {
                        let (base, d) = self.decompose_offset(left, raw_bytes, high, depth + 1);
                        return (base, d.wrapping_add(k));
                    }
                }
                if let Some(k) = self.u32_const(left) {
                    let tb = tz_value(right);
                    if tb > 0 && (tb >= 32 || k < (1u32 << tb)) {
                        let (base, d) = self.decompose_offset(right, raw_bytes, high, depth + 1);
                        return (base, d.wrapping_add(k));
                    }
                }
                (Some(peel_noop_umin_result), 0)
            }
            _ => (Some(peel_noop_umin_result), 0),
        }
    }

    fn view_shift_max(&self, s: V, high: &[u32], depth: u8) -> Option<u64> {
        if depth > 6 {
            return None;
        }
        if self.is_system_table_load(s, SLOT_SHIFTS, 0) {
            return Some(12);
        }
        match s {
            V::Const(_) => self.u32_const(s).map(u64::from),
            V::Inst(instruction) => match &self.insts[instruction as usize].op {
                Op::Select(_, t, f) => {
                    let (t, f) = (*t, *f);
                    Some(
                        self.view_shift_max(t, high, depth + 1)?
                            .max(self.view_shift_max(f, high, depth + 1)?),
                    )
                }
                _ => Some(u64::from(high[instruction as usize])),
            },
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn can_coalesce_span(
        &self,
        base: Option<V>,
        d0: u32,
        span_bytes: u32,
        shift: Option<V>,
        clamped: bool,
        raw_bytes: &[u8],
        high: &[u32],
    ) -> bool {
        if let Some(this_shift) = shift
            && !self.is_bounded_view_shift(this_shift, high, 0)
        {
            return false;
        }
        let (base_tz, base_high) = match base {
            None => (32u8, 0u32),
            Some(V::Const(_)) => match self.u32_const(base.unwrap()) {
                Some(k) => (k.trailing_zeros() as u8, k),
                None => (0, u32::MAX),
            },
            Some(V::Inst(instruction)) => {
                (raw_bytes[instruction as usize], high[instruction as usize])
            }
            Some(_) => (0, u32::MAX),
        };
        let in_range = |extra: u64| {
            u64::from(base_high) + u64::from(d0) + u64::from(span_bytes) + extra
                <= u64::from(RAW_CLAMP_MAX)
        };
        if clamped {
            let extra = match shift {
                None => Some(0),
                Some(this_shift) => self.view_shift_max(this_shift, high, 0),
            };
            return extra.is_some_and(in_range);
        }
        if in_range(0) {
            return true;
        }
        if base_tz >= 4 && (d0 & 15) + span_bytes < 16 {
            return true;
        }
        if span_bytes == 4 && base_tz >= 3 && (d0 & 7) == 0 {
            return true;
        }
        false
    }

    /// Coalesces same-block contiguous `+4` scalar `mask=1` `rawBufferLoad.f32`
    /// instructions within write-free epochs into `mask=3/7/15` vector loads.
    pub(crate) fn vectorize_raw_loads(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tune_span: Option<usize> =
            match tune_table::current_tune().and_then(|tv| tv.load_vec_span) {
                Some(0) => return false,
                Some(s) => Some(usize::from(s)),
                None => None,
            };
        let reached = self.reached();
        let effects = self.effects();
        let (_, tz, high) = self.compute_lattices(&reached);

        // Verify every use of a candidate scalar `rawBufferLoad.f32` is `Op::Extract(_, 0)`.
        let mut has_ch0_use = vec![false; self.insts.len()];
        let mut bad_use = vec![false; self.insts.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &item in &block.phis {
                for_each_operand(&self.insts[item as usize].op, |v| {
                    if let V::Inst(source) = v {
                        bad_use[source as usize] = true;
                    }
                });
            }
            for &item in &block.body {
                match &self.insts[item as usize].op {
                    Op::Extract(V::Inst(source), 0) => has_ch0_use[*source as usize] = true,
                    Op::Extract(V::Inst(source), _) => bad_use[*source as usize] = true,
                    operation => for_each_operand(operation, |v| {
                        if let V::Inst(source) = v {
                            bad_use[source as usize] = true;
                        }
                    }),
                }
            }
            if let Some(Term::CondBr(V::Inst(source), ..)) = block.term {
                bad_use[source as usize] = true;
            }
        }

        let i32t = self.int(32);
        let i1t = self.int(1);
        let mut consumed = vec![false; self.insts.len()];
        let mut merged_into: Vec<Option<(V, u32)>> = vec![None; self.insts.len()];
        let mut any_merged = false;
        let mut uni_memo: Vec<Option<bool>> = vec![None; self.insts.len()];
        #[cfg(test)]
        super::uniform_analysis::oracle::static_uniform(self, "uniform.load_vec", 16, &uni_memo);

        for index in 0..self.blocks.len() {
            if !reached[index] || self.blocks[index].body.len() < 2 {
                continue;
            }
            let old_body = mem::take(&mut self.blocks[index].body);

            // Partition `old_body` into write-free epochs `[start..end]`.
            let mut epochs = Vec::new();
            let mut begin = 0usize;
            for (position, &instruction_id) in old_body.iter().enumerate() {
                if self.has_effect(&effects, instruction_id) {
                    if begin < position {
                        epochs.push((begin, position));
                    }
                    begin = position + 1;
                }
            }
            if begin < old_body.len() {
                epochs.push((begin, old_body.len()));
            }

            let mut plans_by_position: HashMap<usize, Vec<CoalescePlan>> = HashMap::default();

            for (ep_start, ep_end) in epochs {
                let mut groups: HashMap<GroupKey, Vec<LoadCand>> = HashMap::default();
                let mut group_order: Vec<GroupKey> = Vec::new();

                for position in ep_start..ep_end {
                    let instruction_id = old_body[position];
                    if bad_use[instruction_id as usize] || !has_ch0_use[instruction_id as usize] {
                        continue;
                    }
                    let Op::Call(f, arguments) = &self.insts[instruction_id as usize].op else {
                        continue;
                    };
                    let fname = self.funcs[*f as usize].name.as_str();
                    let ok_name = fname == "dx.op.rawBufferLoad.f32"
                        || (emit::e3_load_vec_wide_enabled() && fname == "dx.op.rawBufferLoad.i32");
                    if !ok_name
                        || arguments.len() != 6
                        || self.u32_const(arguments[0]) != Some(139)
                        || self.i8_const(arguments[4]) != Some(1)
                    {
                        continue;
                    }
                    let raw_handle = arguments[1];
                    let (nested, mut umin_function) = self.unpeel_raw_clamp(arguments[2]);
                    if umin_function.is_some() && self.peel_noop_umin(arguments[2], &high) == nested
                    {
                        umin_function = None;
                    }
                    let load_function = *f;

                    let mut push_cand = |lookup_key: GroupKey, delta: u32| {
                        let list = groups.entry(lookup_key).or_insert_with(|| {
                            group_order.push(lookup_key);
                            Vec::new()
                        });
                        if !list.iter().any(|this_list| this_list.delta == delta) {
                            list.push(LoadCand {
                                pos: position,
                                inst: instruction_id,
                                func: load_function,
                                delta,
                            });
                        }
                    };

                    if let Some((off_arm, shift_v)) = self.match_shifted(nested) {
                        let (base, delta) = self.decompose_offset(off_arm, &tz, &high, 0);
                        push_cand(
                            GroupKey {
                                load_func: load_function,
                                handle: raw_handle,
                                base,
                                shift: Some(shift_v),
                                umin_func: umin_function,
                            },
                            delta,
                        );
                    } else {
                        let (base, delta) = self.decompose_offset(nested, &tz, &high, 0);
                        push_cand(
                            GroupKey {
                                load_func: load_function,
                                handle: raw_handle,
                                base,
                                shift: None,
                                umin_func: umin_function,
                            },
                            delta,
                        );
                        // `FOLD` simplifies `shifted(0, S)` to `S`; register it
                        // under `(base = None, shift = Some(S), delta = 0)` too.
                        if base == Some(nested)
                            && delta == 0
                            && self.is_bounded_view_shift(nested, &high, 0)
                        {
                            push_cand(
                                GroupKey {
                                    load_func: load_function,
                                    handle: raw_handle,
                                    base: None,
                                    shift: Some(nested),
                                    umin_func: umin_function,
                                },
                                0,
                            );
                        }
                    }
                }

                for lookup_key in &group_order {
                    if let Some(group) = groups.get_mut(lookup_key) {
                        group.sort_by_key(|this_group| this_group.delta);
                    }
                }

                // Prefer wider vectorization first (4 -> 3 -> 2).
                for target_w in [4usize, 3, 2] {
                    for lookup_key in &group_order {
                        let Some(group) = groups.get(lookup_key) else {
                            continue;
                        };
                        if group.len() < target_w {
                            continue;
                        }
                        let mut idx = 0usize;
                        while idx + target_w <= group.len() {
                            if consumed[group[idx].inst as usize] {
                                idx += 1;
                                continue;
                            }
                            let d0 = group[idx].delta;
                            let span = 4 * (target_w as u32 - 1);
                            let mut contiguous = true;
                            for lane in 1..target_w {
                                let cand = &group[idx + lane];
                                if consumed[cand.inst as usize]
                                    || u64::from(cand.delta) != u64::from(d0) + 4 * (lane as u64)
                                {
                                    contiguous = false;
                                    break;
                                }
                            }
                            if !contiguous
                                || !self.can_coalesce_span(
                                    lookup_key.base,
                                    d0,
                                    span,
                                    lookup_key.shift,
                                    lookup_key.umin_func.is_some(),
                                    &tz,
                                    &high,
                                )
                            {
                                idx += 1;
                                continue;
                            }
                            let slice = &group[idx..idx + target_w];
                            let anchor_position =
                                slice.iter().map(|this_slice| this_slice.pos).min().unwrap();
                            let last_position =
                                slice.iter().map(|this_slice| this_slice.pos).max().unwrap();
                            let wide = tune_span
                                .map_or_else(emit::e3_load_vec_wide_enabled, |span| {
                                    span > MAX_COALESCE_INST_SPAN
                                });
                            let maximum_span = if wide {
                                if uni_memo.len() < self.insts.len() {
                                    uni_memo.resize(self.insts.len(), None);
                                }
                                let is_unif =
                                    uniformity::uniform(self, lookup_key.handle, &mut uni_memo, 16)
                                        && lookup_key.base.is_none_or(|bv| {
                                            uniformity::uniform(self, bv, &mut uni_memo, 16)
                                        })
                                        && lookup_key.shift.is_none_or(|sv| {
                                            uniformity::uniform(self, sv, &mut uni_memo, 16)
                                        });
                                if is_unif {
                                    tune_span.unwrap_or(MAX_UNIFORM_COALESCE_INST_SPAN)
                                } else {
                                    MAX_COALESCE_INST_SPAN
                                }
                            } else {
                                tune_span.unwrap_or(MAX_COALESCE_INST_SPAN)
                            };
                            if last_position - anchor_position > maximum_span {
                                idx += 1;
                                continue;
                            }
                            let members: Vec<u32> =
                                slice.iter().map(|this_slice| this_slice.inst).collect();
                            for &member in &members {
                                consumed[member as usize] = true;
                            }
                            plans_by_position.entry(anchor_position).or_default().push(
                                CoalescePlan {
                                    anchor_pos: anchor_position,
                                    load_func: slice[0].func,
                                    umin_func: lookup_key.umin_func,
                                    handle: lookup_key.handle,
                                    base: lookup_key.base,
                                    d0,
                                    shift: lookup_key.shift,
                                    members,
                                },
                            );
                            idx += target_w;
                        }
                    }
                }
            }

            if plans_by_position.is_empty() {
                self.blocks[index].body = old_body;
                continue;
            }

            any_merged = true;
            let operation_139 = self.i32(139);
            let operation_40 = self.i32(40);
            let clamp_v = self.i32(RAW_CLAMP_MAX);
            let iu = self.undef(i32t);
            let align4 = self.i32(4);

            let mut new_body = Vec::with_capacity(old_body.len());
            for (position, &instruction_id) in old_body.iter().enumerate() {
                if let Some(plans) = plans_by_position.remove(&position) {
                    for chosen_plan in plans {
                        debug_assert_eq!(chosen_plan.anchor_pos, position);
                        let result_ty = self.insts[chosen_plan.members[0] as usize].ty;
                        let off0 = match (chosen_plan.base, chosen_plan.d0) {
                            (None, d) => self.i32(d),
                            (Some(base), 0) => base,
                            (Some(base), d) => {
                                let kd = self.i32(d);
                                self.push_into(&mut new_body, i32t, Op::Bin(Bin::Add, base, kd, 0))
                            }
                        };
                        let shifted = match chosen_plan.shift {
                            None => off0,
                            Some(this_shift)
                                if chosen_plan.base.is_none() && chosen_plan.d0 == 0 =>
                            {
                                this_shift
                            }
                            Some(this_shift) => {
                                let biased = self.push_into(
                                    &mut new_body,
                                    i32t,
                                    Op::Bin(Bin::Add, off0, this_shift, 0),
                                );
                                let wrapped = self.push_into(
                                    &mut new_body,
                                    i1t,
                                    Op::Cmp(pred::IULT, biased, this_shift),
                                );
                                self.push_into(
                                    &mut new_body,
                                    i32t,
                                    Op::Select(wrapped, off0, biased),
                                )
                            }
                        };
                        let final_off = match chosen_plan.umin_func {
                            Some(umin_function) => self.push_into(
                                &mut new_body,
                                i32t,
                                Op::Call(umin_function, vec![operation_40, shifted, clamp_v]),
                            ),
                            None => shifted,
                        };
                        let bit_mask = self.i8((1u8 << chosen_plan.members.len()) - 1);
                        let wide = self.push_into(
                            &mut new_body,
                            result_ty,
                            Op::Call(
                                chosen_plan.load_func,
                                vec![
                                    operation_139,
                                    chosen_plan.handle,
                                    final_off,
                                    iu,
                                    bit_mask,
                                    align4,
                                ],
                            ),
                        );
                        merged_into.resize(self.insts.len(), None);
                        for (lane, &old_instruction) in chosen_plan.members.iter().enumerate() {
                            merged_into[old_instruction as usize] = Some((wide, lane as u32));
                        }
                    }
                }
                if instruction_id as usize >= consumed.len() || !consumed[instruction_id as usize] {
                    new_body.push(instruction_id);
                }
            }
            self.blocks[index].body = new_body;
        }

        if any_merged {
            for instruction in &mut self.insts {
                if let Op::Extract(V::Inst(source), character) = &mut instruction.op
                    && *character == 0
                    && let Some(Some((wide, lane))) = merged_into.get(*source as usize).copied()
                {
                    instruction.op = Op::Extract(wide, lane);
                }
            }
        }

        any_merged
    }

    /// Upgrades `alignment` on wide `dx.op.rawBufferLoad.*` (`139`) and
    /// `dx.op.rawBufferStore.*` (`140`) calls to `8` or `16` when both the
    /// handle's hardware base and the byte offset are provably aligned.
    pub(crate) fn propagate_raw_alignment(&mut self) -> usize {
        if self.blocks.is_empty() {
            return 0;
        }
        let reached = self.reached();
        let (handle_tz, tz, _) = self.compute_lattices(&reached);

        let htz_of = |v: V| -> u8 {
            match v {
                V::Inst(instruction) => handle_tz.get(instruction as usize).copied().unwrap_or(2),
                _ => 2,
            }
        };
        let otz_of = |v: V| -> u8 {
            match v {
                V::Const(_) => self.u32_const(v).map_or(0, |u| u.trailing_zeros() as u8),
                V::Inst(instruction) => tz.get(instruction as usize).copied().unwrap_or(0),
                _ => 0,
            }
        };

        let mut upgrades: Vec<(u32, usize, u32)> = Vec::new();
        for (index, block) in self.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &item in &block.body {
                let Op::Call(f, arguments) = &self.insts[item as usize].op else {
                    continue;
                };
                let fname = self.funcs[*f as usize].name.as_str();
                let (mask_index, align_index) = if fname.starts_with("dx.op.rawBufferLoad")
                    && arguments.len() == 6
                    && self.u32_const(arguments[0]) == Some(139)
                {
                    (4usize, 5usize)
                } else if fname.starts_with("dx.op.rawBufferStore")
                    && arguments.len() == 10
                    && self.u32_const(arguments[0]) == Some(140)
                {
                    (8usize, 9usize)
                } else {
                    continue;
                };
                let Some(bit_mask) = self
                    .i8_const(arguments[mask_index])
                    .map(|this_item| this_item & 0xf)
                else {
                    continue;
                };
                let Some(current_align) = self.u32_const(arguments[align_index]) else {
                    continue;
                };
                let effective_tz = htz_of(arguments[1]).min(otz_of(arguments[2])).min(4);
                let target_align = match bit_mask {
                    3 => {
                        if effective_tz >= 3 {
                            8
                        } else {
                            4
                        }
                    }
                    7 | 15 => {
                        if effective_tz >= 4 {
                            16
                        } else if effective_tz >= 3 {
                            8
                        } else {
                            4
                        }
                    }
                    _ => 4,
                };
                if target_align > current_align {
                    upgrades.push((item, align_index, target_align));
                }
            }
        }

        let total = upgrades.len();
        for (instruction_id, align_index, target_align) in upgrades {
            let align_v = self.i32(target_align);
            if let Op::Call(_, arguments) = &mut self.insts[instruction_id as usize].op {
                arguments[align_index] = align_v;
            }
        }
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::shader::{SLOT_MEMORY, Shader};
    use crate::emit::{bitcode::Attr, with_load_vectorize_align};

    #[test]
    fn table_span_requires_the_same_epoch_and_demanded_adjacent_words() {
        for (total, gap, negative, expected) in [
            (2, 32, 0, 1),
            (4, 32, 0, 1),
            (2, 64, 0, 0),
            (2, 32, 1, 0),
            (2, 32, 2, 0),
            (2, 32, 3, 0),
        ] {
            let mut shader = Shader::new(false);
            let this_entry = shader.entry;
            let base = shader.m.i32(u32::MAX - 31);
            let raw_handle = shader.root_srv_handle(SLOT_TABLES);
            let undef = shader.m.undef(shader.t.i32);
            let single = shader.m.i8(1);
            let four = shader.m.i32(4);
            let result = shader
                .m
                .named_struct("dx.types.ResRet.i32", vec![shader.t.i32; 5]);
            for index in 0..total {
                if index == 1 && negative == 1 {
                    shader.op(
                        this_entry,
                        "barrier",
                        Attr::NoDuplicate,
                        shader.t.void,
                        80,
                        &[four],
                    );
                }
                let i32_result = shader.m.i32(if index == 1 && negative == 2 {
                    64
                } else {
                    gap * index
                });
                let five = shader.m.i32(5);
                let two = shader.m.i32(2);
                let address = shader.m.bin(this_entry, Bin::Add, base, i32_result);
                let slot = shader.m.bin(this_entry, Bin::LShr, address, five);
                let byte = shader.m.bin(this_entry, Bin::Shl, slot, two);
                let raw_value = shader.op(
                    this_entry,
                    "rawBufferLoad.i32",
                    Attr::ReadOnly,
                    result,
                    139,
                    &[raw_handle, byte, undef, single, four],
                );
                let value = shader.m.extract(this_entry, raw_value, 0);
                if index == 1 && negative == 3 {
                    shader.m.extract(this_entry, raw_value, 4);
                }
                shader
                    .m
                    .note_table_word(this_entry, base, gap * index, value);
            }
            shader.m.terminate(this_entry, Term::Ret);
            assert_eq!(
                shader.m.join_table_words(),
                expected,
                "count={total} gap={gap} negative={negative}"
            );
            if expected != 0 {
                assert_eq!(
                    shader
                        .m
                        .blocks
                        .iter()
                        .map(|block| block.phis.len())
                        .sum::<usize>(),
                    total as usize
                );
                assert!(shader.m.well_formed().is_ok());
            }
        }
    }

    fn clamped_pair_masks(base_mask: Option<u32>, offsets: [u32; 2]) -> Vec<u8> {
        let mut shader = Shader::new(false);
        shader.threads = Some([64, 1, 1]);
        let this_entry = shader.entry;
        let zero = shader.m.i32(0);
        let thread_id = shader.op(
            this_entry,
            "threadId.i32",
            Attr::ReadNone,
            shader.t.i32,
            93,
            &[zero],
        );
        let srv = shader.root_srv_handle(1);
        let u = shader.m.undef(shader.t.i32);
        let m1 = shader.m.i8(1);
        let al4 = shader.m.i32(4);
        let four = shader.m.i32(4);
        let limit = shader.m.i32(RAW_CLAMP_MAX);
        let result_i32 = shader
            .m
            .named_struct("dx.types.ResRet.i32", vec![shader.t.i32; 5]);
        let raw_value = shader.op(
            this_entry,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            result_i32,
            139,
            &[srv, thread_id, u, m1, al4],
        );
        let mut data_word = shader.m.extract(this_entry, raw_value, 0);
        if let Some(bit_mask) = base_mask {
            let mask_v = shader.m.i32(bit_mask);
            data_word = shader.m.bin(this_entry, Bin::And, data_word, mask_v);
        }
        let base = shader.m.bin(this_entry, Bin::Shl, data_word, four);
        for displacement in offsets {
            let kv = shader.m.i32(displacement);
            let address = shader.m.bin(this_entry, Bin::Add, base, kv);
            let clamped = shader.op(
                this_entry,
                "binary.i32",
                Attr::ReadNone,
                shader.t.i32,
                40,
                &[address, limit],
            );
            shader.clamped.insert(clamped);
            let ld = shader.op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                shader.t.res_ret,
                139,
                &[srv, clamped, u, m1, al4],
            );
            shader.m.extract(this_entry, ld, 0);
        }
        shader.m.terminate(this_entry, Term::Ret);
        shader.m.vectorize_raw_loads();
        raw_loads(&shader.m)
            .into_iter()
            .map(|(bit_mask, _)| bit_mask)
            .collect()
    }

    #[test]
    fn vectorizer_keeps_clamped_loads_apart_unless_the_clamp_is_proven_inactive() {
        for offsets in [[0, 4], [8, 12], [80, 84], [92, 96]] {
            assert_eq!(clamped_pair_masks(None, offsets), vec![1, 1], "{offsets:?}");
            assert_eq!(
                clamped_pair_masks(Some(0xFFFF), offsets),
                vec![3],
                "{offsets:?}"
            );
        }
    }

    fn raw_loads(module: &Module) -> Vec<(u8, u32)> {
        let reached = module.reached();
        let mut output = Vec::new();
        for (index, block) in module.blocks.iter().enumerate() {
            if !reached[index] {
                continue;
            }
            for &item in &block.body {
                if let Op::Call(f, arguments) = &module.insts[item as usize].op
                    && module.funcs[*f as usize].name == "dx.op.rawBufferLoad.f32"
                {
                    let bit_mask = module.i8_const(arguments[4]).unwrap();
                    let alignment = module.u32_const(arguments[5]).unwrap();
                    output.push((bit_mask, alignment));
                }
            }
        }
        output
    }

    #[test]
    fn alignment_proof_distinguishes_aligned_heap_uav_and_unaligned_title_srv_or_shifted() {
        let mut shader = Shader::new(false);
        shader.threads = Some([64, 1, 1]);
        let this_entry = shader.entry;
        let zero = shader.m.i32(0);
        let undef = shader.m.undef(shader.t.i32);
        let four = shader.m.i32(4);
        let mask15 = shader.m.i8(15);
        let mask3 = shader.m.i8(3);

        // 1. Heap handle at 16B-aligned offset (row * 16) => upgrades to align=16.
        let slot = shader.m.i32(12);
        let h_heap = shader.heap_handle(this_entry, slot, false, false, (11, 0));
        let off_16 = shader.m.i32(64);
        let l_heap = shader.op(
            this_entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            shader.t.res_ret,
            139,
            &[h_heap, off_16, undef, mask15, four],
        );
        let v0a = shader.m.extract(this_entry, l_heap, 0);
        let v0b = shader.m.extract(this_entry, l_heap, 1);
        let v0c = shader.m.extract(this_entry, l_heap, 2);
        let v0d = shader.m.extract(this_entry, l_heap, 3);
        let v0ab = shader.m.bin(this_entry, Bin::Add, v0a, v0b);
        let v0cd = shader.m.bin(this_entry, Bin::Add, v0c, v0d);
        let v0 = shader.m.bin(this_entry, Bin::Add, v0ab, v0cd);

        // 2. System Root SRV (SLOT_MEMORY = 254) at 8B-aligned offset (idx << 3) => align=8.
        let h_sys = shader.root_srv_handle(SLOT_MEMORY);
        let thread_id = shader.op(
            this_entry,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            shader.t.i32,
            96,
            &[],
        );
        let k3 = shader.m.i32(3);
        let off_8 = shader.m.bin(this_entry, Bin::Shl, thread_id, k3);
        let l_sys = shader.op(
            this_entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            shader.t.res_ret,
            139,
            &[h_sys, off_8, undef, mask3, four],
        );
        let v1a = shader.m.extract(this_entry, l_sys, 0);
        let v1b = shader.m.extract(this_entry, l_sys, 1);
        let v1 = shader.m.bin(this_entry, Bin::Add, v1a, v1b);

        // 3. Title Root SRV (slot 3 < 252) at byte 0 => MUST stay align=4!
        let h_title = shader.root_srv_handle(3);
        let l_title = shader.op(
            this_entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            shader.t.res_ret,
            139,
            &[h_title, zero, undef, mask15, four],
        );
        let v2a = shader.m.extract(this_entry, l_title, 0);
        let v2b = shader.m.extract(this_entry, l_title, 1);
        let v2c = shader.m.extract(this_entry, l_title, 2);
        let v2d = shader.m.extract(this_entry, l_title, 3);
        let v2ab = shader.m.bin(this_entry, Bin::Add, v2a, v2b);
        let v2cd = shader.m.bin(this_entry, Bin::Add, v2c, v2d);
        let v2 = shader.m.bin(this_entry, Bin::Add, v2ab, v2cd);

        // 4. Heap handle with runtime t253 shift => MUST stay align=4!
        let h_shifts = shader.root_srv_handle(SLOT_SHIFTS);
        let mask1 = shader.m.i8(1);
        let shift_load = shader.op(
            this_entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            shader.t.res_ret,
            139,
            &[h_shifts, zero, undef, mask1, four],
        );
        let shift_f = shader.m.extract(this_entry, shift_load, 0);
        let shift_i = shader
            .m
            .cast(this_entry, Cast::Bitcast, shift_f, shader.t.i32);
        let off_unaligned = shader.m.bin(this_entry, Bin::Add, off_16, shift_i);
        let l_shifted = shader.op(
            this_entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            shader.t.res_ret,
            139,
            &[h_heap, off_unaligned, undef, mask15, four],
        );
        let v3a = shader.m.extract(this_entry, l_shifted, 0);
        let v3b = shader.m.extract(this_entry, l_shifted, 1);
        let v3c = shader.m.extract(this_entry, l_shifted, 2);
        let v3d = shader.m.extract(this_entry, l_shifted, 3);
        let v3ab = shader.m.bin(this_entry, Bin::Add, v3a, v3b);
        let v3cd = shader.m.bin(this_entry, Bin::Add, v3c, v3d);
        let v3 = shader.m.bin(this_entry, Bin::Add, v3ab, v3cd);

        // 5. Root UAV store at 16B-aligned offset => upgrades rawBufferStore align=16.
        let h_uav = shader.root_uav_handle(0);
        let sum01 = shader.m.bin(this_entry, Bin::Add, v0, v1);
        let sum23 = shader.m.bin(this_entry, Bin::Add, v2, v3);
        let vi0 = shader
            .m
            .cast(this_entry, Cast::Bitcast, sum01, shader.t.i32);
        let vi1 = shader
            .m
            .cast(this_entry, Cast::Bitcast, sum23, shader.t.i32);
        shader.op(
            this_entry,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            shader.t.void,
            140,
            &[h_uav, off_16, undef, vi0, vi1, vi0, vi1, mask15, four],
        );
        shader.m.terminate(this_entry, Term::Ret);

        with_load_vectorize_align(true, || shader.m.optimise(super::super::opt::MODULE));

        assert_eq!(
            raw_loads(&shader.m),
            vec![(15, 16), (3, 8), (15, 4), (1, 4), (15, 4)]
        );
        // Check that rawBufferStore upgraded to align=16 as well.
        let store_aligns: Vec<u32> = shader.m.blocks[this_entry]
            .body
            .iter()
            .filter_map(|&this_body| match &shader.m.insts[this_body as usize].op {
                Op::Call(f, arguments)
                    if shader.m.funcs[*f as usize].name == "dx.op.rawBufferStore.i32" =>
                {
                    shader.m.u32_const(arguments[9])
                }
                _ => None,
            })
            .collect();
        assert_eq!(store_aligns, vec![16]);
    }

    #[test]
    fn coalesces_contiguous_scalar_runs_and_preserves_store_and_barrier_ordering() {
        let mut shader = Shader::new(false);
        shader.threads = Some([64, 1, 1]);
        let this_entry = shader.entry;
        let undef = shader.m.undef(shader.t.i32);
        let four = shader.m.i32(4);
        let mask1 = shader.m.i8(1);

        let slot = shader.m.i32(5);
        let h_heap = shader.heap_handle(this_entry, slot, false, false, (11, 0));
        let h_uav = shader.root_uav_handle(0);

        // Four contiguous scalar loads at 32, 36, 40, 44 => coalesces into 1x (mask=15, align=16).
        let mut values = Vec::new();
        for off in [32u32, 36, 40, 44] {
            let location = shader.m.i32(off);
            let operation_result = shader.op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                shader.t.res_ret,
                139,
                &[h_heap, location, undef, mask1, four],
            );
            values.push(shader.m.extract(this_entry, operation_result, 0));
        }

        // Two scalar loads split by a barrier => MUST NOT coalesce across the barrier!
        let at64 = shader.m.i32(64);
        let r_pre = shader.op(
            this_entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            shader.t.res_ret,
            139,
            &[h_heap, at64, undef, mask1, four],
        );
        values.push(shader.m.extract(this_entry, r_pre, 0));

        let chosen_mode = shader.m.i32(9);
        shader.op(
            this_entry,
            "barrier",
            Attr::NoDuplicate,
            shader.t.void,
            80,
            &[chosen_mode],
        );

        let at68 = shader.m.i32(68);
        let r_post = shader.op(
            this_entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            shader.t.res_ret,
            139,
            &[h_heap, at68, undef, mask1, four],
        );
        values.push(shader.m.extract(this_entry, r_post, 0));

        // Adversarial wrap-boundary pair at 0xffff_fffc and 0 => MUST NOT coalesce!
        for off in [0xffff_fffcu32, 0] {
            let location = shader.m.i32(off);
            let operation_result = shader.op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                shader.t.res_ret,
                139,
                &[h_heap, location, undef, mask1, four],
            );
            values.push(shader.m.extract(this_entry, operation_result, 0));
        }

        let mut accumulated = values[0];
        for &item in &values[1..] {
            accumulated = shader.m.bin(this_entry, Bin::Add, accumulated, item);
        }
        let acc_i = shader
            .m
            .cast(this_entry, Cast::Bitcast, accumulated, shader.t.i32);
        let zero = shader.m.i32(0);
        shader.op(
            this_entry,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            shader.t.void,
            140,
            &[h_uav, zero, undef, acc_i, undef, undef, undef, mask1, four],
        );
        shader.m.terminate(this_entry, Term::Ret);

        with_load_vectorize_align(true, || shader.m.optimise(super::super::opt::MODULE));

        // Expected surviving loads:
        // - 1x coalesced v4 at 32 (mask=15, align=16)
        // - 1x pre-barrier scalar at 64 (mask=1, align=4)
        // - 1x post-barrier scalar at 68 (mask=1, align=4)
        // - 2x wrap-boundary scalars at 0xffff_fffc and 0 (mask=1, align=4)
        assert_eq!(
            raw_loads(&shader.m),
            vec![(15, 16), (1, 4), (1, 4), (1, 4), (1, 4)]
        );
    }

    #[test]
    fn coalesces_shifted_loads_including_folded_zero_lead_offset() {
        let mut shader = Shader::new(false);
        shader.threads = Some([64, 1, 1]);
        let this_entry = shader.entry;
        let undef = shader.m.undef(shader.t.i32);
        let zero = shader.m.i32(0);
        let four = shader.m.i32(4);
        let mask1 = shader.m.i8(1);

        let slot = shader.m.i32(9);
        let h_heap = shader.heap_handle(this_entry, slot, false, false, (11, 0));
        let h_shifts = shader.root_srv_handle(SLOT_SHIFTS);
        let shift_r = shader.op(
            this_entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            shader.t.res_ret,
            139,
            &[h_shifts, zero, undef, mask1, four],
        );
        let shift_f = shader.m.extract(this_entry, shift_r, 0);
        let shift = shader
            .m
            .cast(this_entry, Cast::Bitcast, shift_f, shader.t.i32);

        let mut values = Vec::new();
        for off in [0u32, 4, 8, 12] {
            let off_v = shader.m.i32(off);
            let biased = shader.m.bin(this_entry, Bin::Add, off_v, shift);
            let wrapped = shader.m.cmp(this_entry, pred::IULT, biased, shift);
            let sel = shader.m.select(this_entry, wrapped, off_v, biased);
            let operation_result = shader.op(
                this_entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                shader.t.res_ret,
                139,
                &[h_heap, sel, undef, mask1, four],
            );
            values.push(shader.m.extract(this_entry, operation_result, 0));
        }

        let mut accumulated = values[0];
        for &item in &values[1..] {
            accumulated = shader.m.bin(this_entry, Bin::Add, accumulated, item);
        }
        let acc_i = shader
            .m
            .cast(this_entry, Cast::Bitcast, accumulated, shader.t.i32);
        let h_uav = shader.root_uav_handle(0);
        shader.op(
            this_entry,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            shader.t.void,
            140,
            &[h_uav, zero, undef, acc_i, undef, undef, undef, mask1, four],
        );
        shader.m.terminate(this_entry, Term::Ret);

        with_load_vectorize_align(true, || shader.m.optimise(super::super::opt::MODULE));

        // 1x t253 shift load (mask=1, align=4) + 1x coalesced v4 shifted load (mask=15, align=4, NOT 16!).
        assert_eq!(raw_loads(&shader.m), vec![(1, 4), (15, 4)]);
    }

    #[test]
    fn non_converging_over_34_sweep_cycle_fails_closed_to_align_4() {
        let build_reverse_cycle = |chain_length: usize| -> Shader {
            let mut shader = Shader::new(false);
            shader.threads = Some([64, 1, 1]);
            let record = shader.entry;
            let i32t = shader.t.i32;
            let undef = shader.m.undef(i32t);
            let zero = shader.m.i32(0);
            let four = shader.m.i32(4);
            let c64 = shader.m.i32(64);
            let mask15 = shader.m.i8(15);
            let mask1 = shader.m.i8(1);

            let slot = shader.m.i32(7);
            let h_heap = shader.heap_handle(record, slot, false, false, (11, 0));
            let h_uav = shader.root_uav_handle(0);
            let thread_id = shader.op(
                record,
                "flattenedThreadIdInGroup.i32",
                Attr::ReadNone,
                i32t,
                96,
                &[],
            );
            let ud_h = shader.user_data_handle();
            let cb = shader.op(
                record,
                "cbufferLoadLegacy.i32",
                Attr::ReadOnly,
                shader.t.cbuf_ret,
                59,
                &[ud_h, zero],
            );
            let cb0 = shader.m.extract(record, cb, 0);
            let condition = shader.m.cmp(record, pred::NE, cb0, zero);

            // Allocate blocks[0..chain_len] in ascending block-ID order, then wire
            // control flow backward (blocks[chain_len - 1] -> ... -> blocks[0] -> loop)
            // so each fixed-point sweep advances the unaligned `4` seed by only 1 hop.
            let mut step_blocks = Vec::with_capacity(chain_length);
            let mut bypass_blocks = Vec::with_capacity(chain_length);
            let mut phis = Vec::with_capacity(chain_length);
            for _ in 0..chain_length {
                let block = shader.m.new_block();
                let pb = shader.m.new_block();
                let phi_result = shader.m.phi(block, i32t);
                step_blocks.push(block);
                bypass_blocks.push(pb);
                phis.push(phi_result);
            }
            let exit_block = shader.m.new_block();

            let top = chain_length - 1;
            shader.m.terminate(record, Term::Br(step_blocks[top]));
            shader
                .m
                .set_phi(phis[top], vec![(four, record), (phis[0], step_blocks[0])]);

            for index in (0..top).rev() {
                let source_b = step_blocks[index + 1];
                let target_b = step_blocks[index];
                let byp_b = bypass_blocks[index];
                let source_phi = phis[index + 1];
                shader
                    .m
                    .terminate(source_b, Term::CondBr(condition, target_b, byp_b));
                let bumped = shader.m.bin(byp_b, Bin::Add, source_phi, c64);
                shader.m.terminate(byp_b, Term::Br(target_b));
                shader
                    .m
                    .set_phi(phis[index], vec![(source_phi, source_b), (bumped, byp_b)]);
            }
            shader.m.terminate(
                step_blocks[0],
                Term::CondBr(condition, step_blocks[top], exit_block),
            );

            // Load 1: uses `phis[0]`, whose runtime value is `4 + 64*m` (mod 16 == 4).
            // If >34 sweeps did not fail closed, `phis[0]` would still hold optimistic `tz = 6`!
            let r_cycle = shader.op(
                exit_block,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                shader.t.res_ret,
                139,
                &[h_heap, phis[0], undef, mask15, four],
            );
            let vc0 = shader.m.extract(exit_block, r_cycle, 0);
            let vc1 = shader.m.extract(exit_block, r_cycle, 1);
            let vc2 = shader.m.extract(exit_block, r_cycle, 2);
            let vc3 = shader.m.extract(exit_block, r_cycle, 3);
            let vcab = shader.m.bin(exit_block, Bin::Add, vc0, vc1);
            let vccd = shader.m.bin(exit_block, Bin::Add, vc2, vc3);
            let v_cycle = shader.m.bin(exit_block, Bin::Add, vcab, vccd);

            // Load 2: heap handle at constant 64 (`tz = 6`), testing `handle_tz = 2` fail-closed.
            let r_const = shader.op(
                exit_block,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                shader.t.res_ret,
                139,
                &[h_heap, c64, undef, mask15, four],
            );
            let vk0 = shader.m.extract(exit_block, r_const, 0);
            let vk1 = shader.m.extract(exit_block, r_const, 1);
            let vk2 = shader.m.extract(exit_block, r_const, 2);
            let vk3 = shader.m.extract(exit_block, r_const, 3);
            let vkab = shader.m.bin(exit_block, Bin::Add, vk0, vk1);
            let vkcd = shader.m.bin(exit_block, Bin::Add, vk2, vk3);
            let v_const = shader.m.bin(exit_block, Bin::Add, vkab, vkcd);

            // Loads 3 & 4: contiguous scalar loads at `tid` and `tid + 4`, testing `hi = u32::MAX` fail-closed.
            let thread_id_plus_4 = shader.m.bin(exit_block, Bin::Add, thread_id, four);
            let r_s0 = shader.op(
                exit_block,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                shader.t.res_ret,
                139,
                &[h_heap, thread_id, undef, mask1, four],
            );
            let r_s1 = shader.op(
                exit_block,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                shader.t.res_ret,
                139,
                &[h_heap, thread_id_plus_4, undef, mask1, four],
            );
            let v_s0 = shader.m.extract(exit_block, r_s0, 0);
            let v_s1 = shader.m.extract(exit_block, r_s1, 0);

            let sum0 = shader.m.bin(exit_block, Bin::Add, v_cycle, v_const);
            let sum1 = shader.m.bin(exit_block, Bin::Add, v_s0, v_s1);
            let total = shader.m.bin(exit_block, Bin::Add, sum0, sum1);
            let total_i = shader.m.cast(exit_block, Cast::Bitcast, total, i32t);
            shader.op(
                exit_block,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                shader.t.void,
                140,
                &[
                    h_uav, zero, undef, total_i, undef, undef, undef, mask1, four,
                ],
            );
            shader.m.terminate(exit_block, Term::Ret);
            shader
        };

        // Control (`chain_len = 10`, converges in <34 sweeps):
        // - `r_cycle` (`phis[0]` = `4 + 64*m`) converges to `tz = 2` => `(15, 4)`
        // - `r_const` (`c64` on `h_heap`) upgrades to `(15, 16)`
        // - `r_s0, r_s1` (`tid <= 1023`) coalesce to `(3, 4)`
        let mut converged_shader = build_reverse_cycle(10);
        with_load_vectorize_align(true, || {
            converged_shader
                .m
                .optimise(super::super::opt::MODULE & !super::super::opt::WIDE);
        });
        assert_eq!(
            raw_loads(&converged_shader.m),
            vec![(15, 4), (15, 16), (3, 4)]
        );

        // Adversarial (`chain_len = 40`, exceeds 34-sweep cap):
        // Verify raw lattice fails closed to `(handle_tz = 2, tz = 0, hi = u32::MAX)`
        // and every load stays at `align = 4` with uncoalesced `tid` scalars!
        let mut unconverged_shader = build_reverse_cycle(40);
        let reached = unconverged_shader.m.reached();
        let (htz, tz, high) = unconverged_shader.m.compute_lattices(&reached);
        assert!(htz.iter().all(|&this_htz| this_htz == 2));
        assert!(tz.iter().all(|&item| item == 0));
        assert!(high.iter().all(|&this_high| this_high == u32::MAX));

        with_load_vectorize_align(true, || {
            unconverged_shader
                .m
                .optimise(super::super::opt::MODULE & !super::super::opt::WIDE);
        });
        assert_eq!(
            raw_loads(&unconverged_shader.m),
            vec![(15, 4), (15, 4), (1, 4), (1, 4)]
        );
    }
}
