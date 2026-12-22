//! The exchanges of a console wave64 program run as two host waves of 32 ([`Lower::exchange_values`]):
//! which bank of exchange dwords is free where, carried from IR block to IR block, and the
//! exchanges of one IR block made together. A child module of `lower`, split out of it to keep
//! that file under the asset policy's size limit.
//!
//! An exchange: each half stores its values to its dwords of a bank, the group meets, and both
//! load the two halves' dwords. The bank must not be written again before every thread has
//! loaded it. A thread loads a bank before the next group barrier it passes; the other half
//! passes that same barrier (in all-lane code the two halves pass the same barriers in the same
//! order, and lane-branch regions hold none), so any store made after it, by either half, comes
//! after the loads. So a bank is free again wherever a group barrier lies after its loads on
//! every way there: it is "pending" (`Lower::xpending`, a bit per bank) where some way from
//! its loads has passed none. That is followed through the program in the order the IR blocks
//! are lowered: a block starts with what is pending at the end of the blocks before it that are
//! lowered already, and a block that goes back to one lowered before it (a loop's back edge)
//! meets before its exit if anything is pending, so that what the earlier block was lowered
//! with stays true. Before, every IR block ended with a meeting if a bank was pending, and an
//! exchange in a block's exit (a wave-wide branch's) kept a second meeting of its own.
//!
//! Exchanges gathered: in the straight code of an IR block every lane runs, a first-lane read
//! or a whole-wave section's reduction over every lane stores this host wave's part to an open
//! exchange at once, and the group meets and both halves load only where a value it gives is
//! first read (an instruction reads it, or a lane guard or the block's branch is told by it),
//! where its bank has no room left (a bank holds [`width`] values), or at the end of the block
//! (with the exchange of a wave-wide branch there, if any). An exchange made where one is open
//! is gathered into it. The reductions of the later sections of a block over the same lanes,
//! whose inputs are lowered already, are taken with the first section's. Each host wave's part
//! (a DXIL wave operation over its lanes) is the same wherever it is taken in the straight code
//! of a block every lane runs: the same values (SSA), the same lanes running. A group barrier
//! met after the stores (the program's own, an LDS meeting) serves as the exchange's meeting.

#![allow(clippy::wildcard_imports)]

use super::super::bitcode::opt::FIRST;
use super::super::shader_opt;
use super::reads_mask_as_data;
use super::*;
use crate::emit::wave;
use crate::emit::wave::Section;
use crate::emit::wave::{Op, Shape};
use crate::ir;
use crate::ir::Left;
use crate::structure::Bools;

/// The most values one exchange gives ([`width`]).
const WIDTH_MOST: u32 = 16;

/// Bits 0 and 1 conservatively cover the two whole banks. Bit 2 refines
/// bank 0: its selected pair may still be read. Every prefix covering it
/// and every use of that pair alone sets BOTH bits 0 and 2. Thus unions at
/// joins and subset checks at back edges preserve both facts independently.
const BOTH_BANKS: u8 = 0b011;
const JOIN_PAIR: u8 = 0b100;

fn pending_mask(bank: u32, consumed: u32, pair: Option<u32>) -> u8 {
    if bank == 0 && pair.is_some_and(|this_pair| consumed > this_pair) {
        1 | JOIN_PAIR
    } else {
        1 << bank
    }
}

/// A scalar exchange writes [2p, 2p+2) for 0 < p < width. If JOIN_PAIR is
/// clear, every pending prefix of bank 0 ends by 2p. Bank 1 starts at
/// 2*width. Never borrow from an open batch, which can grow. The normal
/// post-store group sync and both cross-half loads remain in place.
fn borrow_pair(waiting: u8, open: bool, total: usize) -> bool {
    waiting == BOTH_BANKS && !open && total == 1
}

/// The banks and the exchanges made ahead ([`Lower::xs`]).
#[derive(Default)]
pub(super) struct Exchanges {
    /// Refine the bank-0 pending state only for a full, split console wave.
    pub(super) join_pair: Option<u32>,
    /// The values of one bank: two dwords each (`Lower::exchange_values`).
    pub(super) width: u32,
    /// Per IR block: the ways in (`LaneExit`s, which `Lower::exit` lowers).
    preds: Vec<Vec<usize>>,
    /// Per IR block once its lowering has started: the banks pending at its start.
    entry: Vec<Option<u8>>,
    /// Per IR block once lowered: the banks pending at its end.
    end: Vec<Option<u8>>,
    /// The exchange being gathered ([`Lower::defer`]).
    open: Option<Open>,
    /// The values its loads will give.
    waiting: HashSet<Value>,
    /// Section values taken ahead with an earlier section's ([`Lower::batch_sections`]).
    taken: HashSet<Value>,
    /// IR values proven identical across all 64 lanes of a console wave at every all-lane use
    /// ([`console_wave_uniform`]), used strictly to elide split-wave LDS meetings.
    pub(super) uniform: HashSet<Value>,
}

/// An exchange whose values are stored and whose loads wait until a value is needed
/// ([`Lower::defer`]).
struct Open {
    bank: u32,
    /// Its first dword.
    base: V,
    /// The values stored.
    used: u32,
    /// A group barrier has been passed since the stores.
    synced: bool,
    waits: Vec<Wait>,
}

/// What an [`Open`] exchange gives, from value `k` on.
enum Wait {
    /// A first-lane read writing `w`: (has a lane, value) a half, or the value alone.
    First { w: Value, k: u32, only_lo: bool },
    /// A wave reduction (this host wave's `r`) of (`op`, source, mask, identity) that section
    /// values `outs` are.
    Reduction {
        key: (Op, Value, Value, u32),
        r: V,
        k: u32,
        outs: Vec<Value>,
    },
    /// A 64-bit float sum of (`lo`, `hi`, `mask`): section values of its low or high word.
    F64 {
        key: (Value, Value, Value),
        k: u32,
        outs: Vec<(Value, bool)>,
    },
}

/// Conservative least-fixed-point console-wave uniformity proof scoped strictly to
/// Wave64-on-Wave32 LDS meeting elision.
///
/// Only marks an SSA value uniform when every lane (0..63) of the console wave is guaranteed to
/// hold the exact same bit pattern wherever it is defined:
/// - Program SGPR inputs (excluding EXEC).
/// - Plain SGPR ops, scalar memory loads, plain unguarded VALU ops (all read operands including
///   accumulator dst uniform; no DPP/SDWA/lane/swap/movrel/cmpx/mbcnt), and unguarded uniform
///   non-atomic buffer or explicit-LOD image loads in `all` blocks.
/// - Phis in `all` blocks whose predecessors are all in `all` and whose incoming args are uniform
///   (or the phi itself for a loop-invariant uniform value).
/// - Outputs of unguarded exchanged cross-wave ops (`v_readfirstlane_b32` outside `waterfall`,
///   `v_readlane_b32`, and whole-wave `Active`/`ActiveF64` reductions) in `all` blocks.
pub(super) fn console_wave_uniform(
    program: &Program,
    structured: &Structured,
    everything: &[bool],
    waterfall: &[Value],
    left: &[Left],
) -> HashSet<Value> {
    let is_mask = |this_value: Value| {
        structured.masks.contains_key(&this_value) || structured.highs.contains_key(&this_value)
    };
    let is_exec = |r: Reg| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1);
    let mut same: HashSet<Value> = HashSet::default();
    for &(reg, item) in &program.inputs {
        if matches!(reg, Reg::S(c) if c != EXEC && c != EXEC + 1) && !is_mask(item) {
            same.insert(item);
        }
    }
    let order = ir::reverse_postorder(&program.blocks);
    let sections: Vec<HashMap<usize, Section>> = (0..program.blocks.len())
        .map(|index| wave::sections(program, index))
        .collect();
    let in_section: Vec<HashSet<usize>> = sections
        .iter()
        .map(|seconds| {
            seconds
                .iter()
                .flat_map(|(&begin, sec)| begin + 1..sec.end)
                .collect()
        })
        .collect();
    // For unguarded VGPR-writing instructions (`Valu` non-RMW, `buffer_load` non-d16, `image_*`
    // non-d16), the IR records the destination VGPR's previous value in `inst.reads` solely for
    // EXEC-masked preservation (`kept`). When unguarded (all lanes active), that old VGPR is
    // unconditionally overwritten and must not block uniformity propagation.
    let reads_uniform = |instruction: &Inst,
                         same: &HashSet<Value>,
                         ignore_kept_vgpr: bool|
     -> bool {
        let name = instruction.name();
        let in_vrange = |register_n: u8, register: u8, dwords: u8| -> bool {
            let n = u16::from(register_n);
            let low = u16::from(register);
            n >= low && n < low + u16::from(dwords)
        };
        let is_source_vgpr = |reg_n: u8| -> bool {
            match &instruction.fields {
                Fields::Valu(vf) => {
                    if ir::keeps_dst_bits(name)
                        || vf.sdwa.is_some()
                        || vf.dpp.is_some()
                        || name.contains("writelane")
                    {
                        return true;
                    }
                    let rmw_target =
                        name.contains("fmac") || name.contains("mac_") || name.contains("dot");
                    if rmw_target
                        && matches!(
                            vf.dst,
                            Some(Operand::Vector { reg, dwords, .. }) if in_vrange(reg_n, reg, dwords)
                        )
                    {
                        return true;
                    }
                    vf.src.iter().any(|op| {
                        matches!(
                            *op,
                            Operand::Vector { reg, dwords, .. } if in_vrange(reg_n, reg, dwords)
                        )
                    })
                }
                Fields::Buffer {
                    addr, offen, idxen, ..
                } => {
                    if name.ends_with("_d16") || name.ends_with("_d16_hi") {
                        return true;
                    }
                    (*offen || *idxen)
                        && matches!(*addr, Operand::Vector { reg, dwords, .. } if in_vrange(reg_n, reg, dwords))
                }
                Fields::Image { addr: address, .. } => {
                    if name.ends_with("_d16") || name.ends_with("_d16_hi") {
                        return true;
                    }
                    address.iter().any(|op| matches!(*op, Operand::Vector { reg, dwords, .. } if in_vrange(reg_n, reg, dwords)))
                }
                _ => true,
            }
        };
        instruction.reads.iter().all(|&(item, this_item)| {
            if is_exec(item) {
                return true;
            }
            if ignore_kept_vgpr
                && let Reg::V(rn) = item
                && instruction.writes.iter().any(|write| write.0 == item)
                && !is_source_vgpr(rn)
            {
                return true;
            }
            same.contains(&this_item)
        })
    };
    loop {
        let earlier = same.len();
        for &item in &order {
            if !everything.get(item).copied().unwrap_or(false) {
                continue;
            }
            let block = &program.blocks[item];
            let entire = !block.preds.is_empty()
                && block
                    .preds
                    .iter()
                    .all(|&predicate| everything.get(predicate).copied().unwrap_or(false));
            if entire {
                for phi in &block.phis {
                    if !is_exec(phi.reg)
                        && !is_mask(phi.value)
                        && phi
                            .args
                            .iter()
                            .all(|&argument| argument == phi.value || same.contains(&argument))
                        && phi.args.iter().any(|&argument| argument != phi.value)
                    {
                        same.insert(phi.value);
                    }
                }
            }
            for (index, instruction) in block.insts.iter().enumerate() {
                let unguarded = structured
                    .guards
                    .get(item)
                    .and_then(|lock_guard| lock_guard.get(index))
                    .copied()
                    .flatten()
                    .is_none();
                if in_section[item].contains(&index) {
                    if unguarded {
                        for sec in sections[item].values() {
                            for &(_, w) in &instruction.writes {
                                if matches!(
                                    sec.shapes.get(&w),
                                    Some(Shape::K(_) | Shape::Active(..) | Shape::ActiveF64(..))
                                ) || matches!(sec.shapes.get(&w), Some(Shape::Value(src)) if same.contains(src))
                                {
                                    same.insert(w);
                                }
                            }
                        }
                    }
                    continue;
                }
                let name = instruction.name();
                // On RDNA2, scalar ALU (`Sop`) and scalar memory loads (`Smem`) write SGPRs
                // unconditionally regardless of EXEC. Only skip `Smem` inside a stripped-skip
                // region where `open_span` can skip loads for an inactive host half-wave.
                match &instruction.fields {
                    Fields::Sop { .. } => {
                        let touches_mask =
                            instruction.writes.iter().any(|&(this_item, inner_item)| {
                                is_exec(this_item) || is_mask(inner_item)
                            }) || instruction.reads.iter().any(|&(this_item, inner_item)| {
                                is_exec(this_item) || is_mask(inner_item)
                            }) || reads_mask_as_data(structured, instruction);
                        if !touches_mask && reads_uniform(instruction, &same, false) {
                            same.extend(instruction.writes.iter().map(|write| write.1));
                        }
                        continue;
                    }
                    Fields::Smem { .. } => {
                        let skippable = left.iter().any(|this_left| this_left.region[item]);
                        if (!skippable || unguarded)
                            && !name.contains("atomic")
                            && !name.contains("store")
                            && !name.contains("time")
                            && reads_uniform(instruction, &same, false)
                        {
                            same.extend(instruction.writes.iter().map(|write| write.1));
                        }
                        continue;
                    }
                    _ => {}
                }
                if !unguarded {
                    continue;
                }
                match &instruction.fields {
                    Fields::Valu(valu) => {
                        let plain = valu.dpp.is_none() && valu.sdwa.is_none();
                        if plain && name == "v_readfirstlane_b32" {
                            for &(r, this_item) in &instruction.writes {
                                if matches!(r, Reg::S(_))
                                    && !is_exec(r)
                                    && !is_mask(this_item)
                                    && !waterfall.contains(&this_item)
                                {
                                    same.insert(this_item);
                                }
                            }
                            continue;
                        }
                        if plain && name == "v_readlane_b32" {
                            for &(r, this_item) in &instruction.writes {
                                if matches!(r, Reg::S(_))
                                    && !is_exec(r)
                                    && !is_mask(this_item)
                                    && !waterfall.contains(&this_item)
                                {
                                    same.insert(this_item);
                                }
                            }
                            continue;
                        }
                        if !plain
                            || name.starts_with("v_mbcnt")
                            || name.starts_with("v_cmpx")
                            || name.starts_with("v_div_fmas")
                            || name.contains("lane")
                            || name.starts_with("v_swap")
                            || name.starts_with("v_movrel")
                            || name.starts_with("v_permlane")
                        {
                            continue;
                        }
                        // Reject any instruction reading lane-state constants, attributes, or divergent masks.
                        let bad_const = valu.src.iter().any(|op| {
                            matches!(
                                *op,
                                Operand::Scalar { code, .. } if matches!(code, 106 | 107 | 124 | 125 | 126 | 127)
                            ) || matches!(*op, Operand::Const(251..=254) | Operand::Attr { .. })
                        });
                        if !bad_const && reads_uniform(instruction, &same, true) {
                            same.extend(
                                instruction
                                    .writes
                                    .iter()
                                    .filter(|write| {
                                        !is_exec(write.0)
                                            && !is_mask(write.1)
                                            && write.0 != Reg::Scc
                                    })
                                    .map(|write| write.1),
                            );
                        }
                    }
                    Fields::Buffer { .. } => {
                        if name.starts_with("buffer_load")
                            && !name.contains("lds")
                            && !name.contains("atomic")
                            && reads_uniform(instruction, &same, true)
                        {
                            same.extend(instruction.writes.iter().map(|write| write.1));
                        }
                    }
                    Fields::Image { .. } => {
                        if matches!(
                            name,
                            "image_load"
                                | "image_load_mip"
                                | "image_sample_lz"
                                | "image_sample_l"
                                | "image_sample_lz_o"
                                | "image_get_resinfo"
                        ) && reads_uniform(instruction, &same, true)
                        {
                            same.extend(instruction.writes.iter().map(|write| write.1));
                        }
                    }
                    _ => {}
                }
            }
        }
        if same.len() == earlier {
            break;
        }
    }
    same
}

impl Exchanges {
    fn pending(&self, bank: u32, consumed: u32) -> u8 {
        pending_mask(bank, consumed, self.join_pair)
    }

    pub(super) fn new(structured: &Structured, width: u32) -> Self {
        let exit_count = structured.exits.len();
        let mut predicates = vec![Vec::new(); exit_count];
        for (index, exit) in structured.exits.iter().enumerate() {
            for item in succ(*exit) {
                if item < exit_count && !predicates[item].contains(&index) {
                    predicates[item].push(index);
                }
            }
        }
        Exchanges {
            width,
            preds: predicates,
            entry: vec![None; exit_count],
            end: vec![None; exit_count],
            ..Default::default()
        }
    }

    /// Whether the instruction `inst` reads a value an open exchange will give.
    pub(super) fn waits_for(&self, instruction: &Inst) -> bool {
        self.open.is_some()
            && instruction
                .reads
                .iter()
                .any(|read| self.waiting.contains(&read.1))
    }

    /// Drops an exchange still open (where it cannot be made): whether there was one.
    pub(super) fn drop_open(&mut self) -> bool {
        self.waiting.clear();
        self.open.take().is_some()
    }

    /// Whether lanes chosen by `when` are told by a value an open exchange will give.
    pub(super) fn waits_for_bool(&self, bools: &Bools, when: Option<Bool>) -> bool {
        self.open.is_some()
            && when.is_some_and(|w| {
                bools
                    .support(w)
                    .into_iter()
                    .flat_map(crate::structure::Atom::values)
                    .any(|item| self.waiting.contains(&item))
            })
    }
}

fn succ(exit: LaneExit) -> Vec<usize> {
    match exit {
        LaneExit::Jump(jump) => vec![jump],
        LaneExit::Branch {
            taken: claimed,
            not_taken,
            ..
        } => vec![claimed, not_taken],
        LaneExit::End | LaneExit::Indirect => Vec::new(),
    }
}

/// The values a bank holds for a program whose console waves exchange through banks: enough
/// for the exchanges one IR block every lane runs may make together (two per whole-wave
/// section, two per first-lane read: an upper bound), a power of two from 2 (the one exchange
/// of two values that needs no more) to [`WIDTH_MOST`].
pub(super) fn width(program: &Program, everything: &[bool]) -> u32 {
    let mut most = 0;
    for (index, block) in program.blocks.iter().enumerate() {
        if !everything.get(index).copied().unwrap_or(false) {
            continue;
        }
        let firsts = block
            .insts
            .iter()
            .filter(|instruction| instruction.name() == "v_readfirstlane_b32")
            .count();
        let sections = if block.insts.iter().any(|instruction| {
            instruction.name().starts_with("s_or_saveexec")
                || instruction.name().starts_with("s_nand_saveexec")
        }) {
            wave::sections(program, index).len()
        } else {
            0
        };
        most = most.max(2 * (firsts + sections));
    }
    (most as u32).clamp(2, WIDTH_MOST).next_power_of_two()
}

impl Lower<'_> {
    /// At the start of IR block `b`: the banks pending are those pending at the end of the
    /// blocks before it lowered already. (A way in from a block lowered later is one back:
    /// that block meets before it leaves, [`Self::banks_leave`].)
    pub(super) fn banks_enter(&mut self, number: usize) {
        if !self.xbanks {
            return;
        }
        let waiting = self.xs.preds.get(number).map_or(0, |predicate| {
            predicate
                .iter()
                .filter_map(|&this_predicate| self.xs.end[this_predicate])
                .fold(0, |first, e| first | e)
        });
        self.xpending = waiting;
        if let Some(e) = self.xs.entry.get_mut(number) {
            *e = Some(waiting);
        }
    }

    /// Before the exit of IR block `b` (`wide_exit`: an exchange of its own decides it): where
    /// a way out goes back to a block lowered already (a loop's back edge), the group meets now
    /// if a bank is pending that was not pending where that block was lowered to be entered,
    /// and an exchange of the exit keeps its second meeting, so that the block is left with no
    /// more pending than that. Whether so (`xclosing`). (A loop with no exchange of its own so
    /// goes around with what was pending before it, and meets nowhere in it.)
    pub(super) fn banks_leave(&mut self, number: usize, wide_exit: bool) -> bool {
        if !self.xbanks {
            return true;
        }
        let back: Vec<u8> = succ(self.x.st.exits[number])
            .into_iter()
            .filter_map(|item| self.xs.entry.get(item).copied().flatten())
            .collect();
        if back
            .iter()
            .any(|&this_back| self.xpending & !this_back != 0)
            && !wide_exit
        {
            let current = self.cur;
            self.group_sync(current);
        }
        !back.is_empty()
    }

    /// After the exit of IR block `b`: what is pending at its end.
    pub(super) fn banks_left(&mut self, number: usize) {
        if self.xbanks
            && let Some(e) = self.xs.end.get_mut(number)
        {
            *e = Some(self.xpending);
        }
    }

    /// The first dword of the exchange dwords an exchange at `at` stores to
    /// ([`Self::exchange_values`]; `pair`: [`Self::exchange_pair`]), and the mask it leaves
    /// pending: `None` for one that keeps its second meeting. A bank not pending is taken; with
    /// both pending, borrow a free pair or meet first. An exchange in an earlier block keeps
    /// both meetings and takes bank 0, meeting before its store too unless that block is the
    /// end of an IR block lowered with nothing pending there.
    pub(super) fn exchange_bank(
        &mut self,
        location: usize,
        pair: V,
        total: Option<usize>,
    ) -> (V, Option<u8>) {
        if !self.xbanks {
            return (pair, None);
        }
        if location != self.cur {
            let ir_block_result = self.ir_block(location);
            let is_tail =
                ir_block_result != self.cur_ir && self.tail[ir_block_result] == Some(location);
            let waiting = match self.xs.end.get(ir_block_result).copied().flatten() {
                Some(e) if is_tail => e,
                _ => 3,
            };
            let bank = if waiting & BOTH_BANKS == BOTH_BANKS {
                self.group_sync(location);
                0
            } else if waiting & 1 == 0 {
                0
            } else {
                1
            };
            if is_tail && let Some(e) = self.xs.end.get_mut(ir_block_result) {
                // `exchange_done` with `None` emits a post-barrier at `at`, clearing both banks.
                *e = Some(0);
            }
            let i32_result = self.s.m.i32(2 * self.xs.width * bank);
            let base = self.s.m.bin(location, Bin::Add, pair, i32_result);
            return (base, None);
        }
        // A guarded readlane store may have no writer. Only borrow for a
        // complete exchange, where each half unconditionally writes its word.
        if let Some(this_join_pair) = self.xs.join_pair
            && borrow_pair(self.xpending, self.xs.open.is_some(), total.unwrap_or(0))
        {
            let i32_result = self.s.m.i32(2 * this_join_pair);
            let base = self.s.m.bin(location, Bin::Add, pair, i32_result);
            return (base, (!self.xclosing).then_some(1 | JOIN_PAIR));
        }
        let bank = self.free_bank();
        let i32_result = self.s.m.i32(2 * self.xs.width * bank);
        let base = self.s.m.bin(location, Bin::Add, pair, i32_result);
        (
            base,
            (!self.xclosing).then_some(self.xs.pending(bank, total.unwrap_or(1) as u32)),
        )
    }

    /// A bank neither pending nor gathering an open exchange, where the lowering stands; the
    /// group meets first if there is none (which frees the pending ones).
    fn free_bank(&mut self) -> u32 {
        let open = self
            .xs
            .open
            .as_ref()
            .map_or(0, |this_open| 1 << this_open.bank);
        let busy = self.xpending | open;
        if busy & BOTH_BANKS == BOTH_BANKS {
            let current = self.cur;
            self.group_sync(current);
        }
        let busy = self.xpending | open;
        if busy & 1 == 0 { 0 } else { 1 }
    }

    /// A group barrier has been passed where the lowering stands: no bank is pending, and an
    /// open exchange's stores are behind it.
    pub(super) fn met(&mut self) {
        self.xpending = 0;
        if let Some(this_open) = &mut self.xs.open {
            this_open.synced = true;
        }
    }

    /// After an exchange's loads at `at`: its bank pending, or the second meeting.
    pub(super) fn exchange_done(&mut self, location: usize, waiting: Option<u8>) {
        match waiting {
            Some(bit_mask) => self.xpending = bit_mask,
            None => self.group_sync(location),
        }
    }

    /// The input of a wave reduction in each lane: `src` where `mask` holds, `ident` elsewhere.
    pub(super) fn reduction_input(
        &mut self,
        source: Value,
        bit_mask: Value,
        ident: u32,
    ) -> Result<V, Why> {
        let current = self.cur;
        let &ok_or_result = self
            .x
            .st
            .masks
            .get(&bit_mask)
            .ok_or("a wave reduction's untracked mask")?;
        let enabled = self.boolean(ok_or_result, current)?;
        let x = self.i32_of(source)?;
        let identifier = self.s.m.i32(ident);
        Ok(self.s.m.select(current, enabled, x, identifier))
    }

    /// The DXIL wave operation of `op` (`prefix`: the prefix, inclusive or not) over this host
    /// wave's lanes of `x` (the lane's input, [`Self::reduction_input`]), as a float for a
    /// float operation.
    pub(super) fn host_reduction(&mut self, op: Op, x: V, prefix: Option<bool>) -> Result<V, Why> {
        let current = self.cur;
        let float = matches!(op, Op::AddF | Op::MinF | Op::MaxF);
        let (i32t, f32t) = (self.s.t.i32, self.s.t.f32);
        let argument = if float { self.as_float(x) } else { x };
        let type_id = if float { f32t } else { i32t };
        let sfx = if float { "f32" } else { "i32" };
        Ok(match (op, prefix) {
            (Op::AddU | Op::AddF, Some(inclusive)) => {
                let (k0, k1) = (self.s.m.i8(0), self.s.m.i8(1));
                let operation_result = self.s.op(
                    current,
                    &format!("wavePrefixOp.{sfx}"),
                    Attr::NoUnwind,
                    type_id,
                    121,
                    &[argument, k0, k1],
                );
                if inclusive {
                    self.s.m.bin(current, Bin::Add, operation_result, argument)
                } else {
                    operation_result
                }
            }
            (_, Some(_)) => return Err("a wave prefix of an operation other than a sum"),
            (Op::Or | Op::And | Op::Xor, None) => {
                let i8_result = self.s.m.i8(match op {
                    Op::And => 0,
                    Op::Or => 1,
                    _ => 2,
                });
                self.s.op(
                    current,
                    "waveActiveBit.i32",
                    Attr::NoUnwind,
                    i32t,
                    120,
                    &[argument, i8_result],
                )
            }
            (_, None) => {
                let (code, unsigned) = match op {
                    Op::AddU => (0, 1),
                    Op::AddF => (0, 0),
                    Op::MinU => (2, 1),
                    Op::MaxU => (3, 1),
                    Op::MinI | Op::MinF => (2, 0),
                    _ => (3, 0),
                };
                let (k, u) = (self.s.m.i8(code), self.s.m.i8(unsigned));
                self.s.op(
                    current,
                    &format!("waveActiveOp.{sfx}"),
                    Attr::NoUnwind,
                    type_id,
                    119,
                    &[argument, k, u],
                )
            }
        })
    }

    /// What this host wave gives the other for a wave reduction ([`Self::host_reduction`]'s
    /// `r` of input `x`), as a dword: its result; for a prefix, its total.
    pub(super) fn reduction_gives(&mut self, op: Op, x: V, r: V, prefix: Option<bool>) -> V {
        let current = self.cur;
        let float = matches!(op, Op::AddF | Op::MinF | Op::MaxF);
        let r = match prefix {
            Some(_) => {
                let (type_id, sfx) = if float {
                    (self.s.t.f32, "f32")
                } else {
                    (self.s.t.i32, "i32")
                };
                let argument = if float { self.as_float(x) } else { x };
                let (k0, ku) = (self.s.m.i8(0), self.s.m.i8(u8::from(!float)));
                self.s.op(
                    current,
                    &format!("waveActiveOp.{sfx}"),
                    Attr::NoUnwind,
                    type_id,
                    119,
                    &[argument, k0, ku],
                )
            }
            None => r,
        };
        if float { self.as_int(r) } else { r }
    }

    /// The console wave's result of a wave reduction from this host wave's `r` and what the
    /// halves gave ([`Self::reduction_gives`]: the lower half's `lo`, the upper half's `hi`),
    /// as a float for a float operation: the upper half adds the lower half's total to its
    /// prefix; a reduction joins the two halves' results.
    pub(super) fn reduction_joins(
        &mut self,
        op: Op,
        r: V,
        prefix: Option<bool>,
        low: V,
        high: V,
    ) -> V {
        let current = self.cur;
        let float = matches!(op, Op::AddF | Op::MinF | Op::MaxF);
        let back = |l: &mut Self, v: V| if float { l.as_float(v) } else { v };
        if prefix.is_some() {
            let low = back(self, low);
            let cl = self.console_lane();
            let k32 = self.s.m.i32(32);
            let upper = self.s.m.cmp(current, pred::IUGE, cl, k32);
            let zero = if float {
                self.s.m.f32(0)
            } else {
                self.s.m.i32(0)
            };
            let add = self.s.m.select(current, upper, low, zero);
            return self.s.m.bin(current, Bin::Add, r, add);
        }
        let (low, high) = (back(self, low), back(self, high));
        match op {
            Op::AddU | Op::AddF => self.s.m.bin(current, Bin::Add, low, high),
            Op::Or => self.s.m.bin(current, Bin::Or, low, high),
            Op::And => self.s.m.bin(current, Bin::And, low, high),
            Op::Xor => self.s.m.bin(current, Bin::Xor, low, high),
            _ => {
                // FMax 35, FMin 36, IMax 37, IMin 38, UMax 39, UMin 40
                let code = match op {
                    Op::MaxF => 35,
                    Op::MinF => 36,
                    Op::MinU => 40,
                    Op::MaxU => 39,
                    Op::MinI => 38,
                    _ => 37,
                };
                let (type_id, sfx) = if float {
                    (self.s.t.f32, "f32")
                } else {
                    (self.s.t.i32, "i32")
                };
                self.s.op(
                    current,
                    &format!("binary.{sfx}"),
                    Attr::ReadNone,
                    type_id,
                    code,
                    &[low, high],
                )
            }
        }
    }

    pub(super) fn scans(&self, number: usize) -> bool {
        !self.local
            && self
                .scan
                .as_ref()
                .is_some_and(|(_, _, blocks)| blocks.get(number).copied().unwrap_or(false))
    }

    pub(super) fn scan_through_lds_past_aborting_loops(&mut self) {
        let st = self.x.st;
        let jump_latched = |h: usize| {
            (0..st.exits.len()).any(|q| {
                self.rpo[q] != usize::MAX
                    && self.rpo[h] <= self.rpo[q]
                    && matches!(st.exits[q], LaneExit::Jump(t) if t == h)
            })
        };
        let aborts = self.counters.keys().any(|&lookup_key| {
            jump_latched(lookup_key)
                && !self
                    .folds
                    .values()
                    .flatten()
                    .any(|&(folded, _)| folded == lookup_key)
        });
        let group = self
            .s
            .threads
            .map_or(0, |this_threads| this_threads.iter().product::<u32>());
        let Some((slot @ None, width, _)) = &mut self.scan else {
            return;
        };
        if !aborts {
            return;
        }
        let scratch = group.next_multiple_of(*width);
        if self.s.lds_global().is_none() && self.s.lds_dwords.saturating_add(scratch) <= 8192 {
            *slot = Some(self.s.lds_dwords);
            self.s.lds_dwords += scratch;
        } else {
            self.scan = None;
        }
    }

    pub(super) fn scan_meets(&mut self) {
        self.close_span();
        let current = self.cur;
        if self.scan_met != Some(current) {
            self.group_sync(current);
        }
    }

    pub(super) fn lds_reduction(&mut self, op: Op, x: V, prefix: Option<bool>, ident: u32) -> V {
        let (slot, width) = self
            .scan
            .as_ref()
            .and_then(|&(slot, width, _)| Some((slot?, width)))
            .expect("scans");
        self.close_span();
        let thread = self.console_thread();
        let current = self.cur;
        let lds = self.s.lds();
        let base = self.s.m.i32(slot);
        let owned = self.s.m.bin(current, Bin::Add, base, thread);
        let pointer = self.s.m.element(current, lds, owned);
        self.s.m.store(current, pointer, x);
        self.group_sync(current);
        let (high, low) = (self.s.m.i32(!(width - 1)), self.s.m.i32(width - 1));
        let first = self.s.m.bin(current, Bin::And, thread, high);
        let lane = self.s.m.bin(current, Bin::And, thread, low);
        let begin = self.s.m.bin(current, Bin::Add, base, first);
        let group = self
            .s
            .threads
            .map_or(width, |this_threads| this_threads.iter().product());
        let identifier = self.s.m.i32(ident);
        let mut pieces: Vec<V> = (0..width)
            .map(|this_index| {
                let kk = self.s.m.i32(this_index);
                let index = self.s.m.bin(current, Bin::Add, begin, kk);
                let pointer = self.s.m.element(current, lds, index);
                let load_result = self.s.m.load(current, pointer);
                let v = match prefix {
                    Some(inclusive) => {
                        let keep = self.s.m.cmp(
                            current,
                            if inclusive { pred::IUGE } else { pred::IUGT },
                            lane,
                            kk,
                        );
                        self.s.m.select(current, keep, load_result, identifier)
                    }
                    None => load_result,
                };
                if group % width == 0 {
                    return v;
                }
                let location = self.s.m.bin(current, Bin::Add, first, kk);
                let k_group = self.s.m.i32(group);
                let there = self.s.m.cmp(current, pred::IULT, location, k_group);
                self.s.m.select(current, there, v, identifier)
            })
            .collect();
        while pieces.len() > 1 {
            pieces = pieces
                .chunks(2)
                .map(|two| match *two {
                    [lo, hi] => {
                        let reduction_joins_result = self.reduction_joins(op, lo, None, lo, hi);
                        if matches!(op, Op::AddF | Op::MinF | Op::MaxF) {
                            self.as_int(reduction_joins_result)
                        } else {
                            reduction_joins_result
                        }
                    }
                    [single] => single,
                    _ => unreachable!(),
                })
                .collect();
        }
        self.group_sync(current);
        pieces[0]
    }

    /// This host wave's 64-bit float sum of `f64(lo, hi)` where `mask` holds (+0.0 elsewhere),
    /// as its low and high words.
    pub(super) fn f64_part(
        &mut self,
        value: Value,
        high: Value,
        bit_mask: Value,
    ) -> Result<(V, V), Why> {
        let current = self.cur;
        let &ok_or_result = self
            .x
            .st
            .masks
            .get(&bit_mask)
            .ok_or("a wave reduction's untracked mask")?;
        let enabled = self.boolean(ok_or_result, current)?;
        let low = self.i32_of(value)?;
        let high = self.i32_of(high)?;
        let z = self.s.m.i32(0);
        let low = self.s.m.select(current, enabled, low, z);
        let high = self.s.m.select(current, enabled, high, z);
        self.s.flags |= flags::WAVE_OPS | flags::DOUBLES;
        let f64t = self.s.m.double();
        let argument = self.s.op(
            current,
            "makeDouble.f64",
            Attr::ReadNone,
            f64t,
            101,
            &[low, high],
        );
        let (k0, k0b) = (self.s.m.i8(0), self.s.m.i8(0));
        let running_sum = self.s.op(
            current,
            "waveActiveOp.f64",
            Attr::NoUnwind,
            f64t,
            119,
            &[argument, k0, k0b],
        );
        Ok(self.split_double(running_sum))
    }

    /// The low and high words of a double.
    fn split_double(&mut self, d: V) -> (V, V) {
        let current = self.cur;
        let i32t = self.s.t.i32;
        let split_ty = self
            .s
            .m
            .named_struct("dx.types.splitdouble", vec![i32t, i32t]);
        let split = self.s.op(
            current,
            "splitDouble.f64",
            Attr::ReadNone,
            split_ty,
            102,
            &[d],
        );
        (
            self.s.m.extract(current, split, 0),
            self.s.m.extract(current, split, 1),
        )
    }

    /// The console wave's 64-bit float sum from what the halves gave of [`Self::f64_part`]:
    /// (lower half's, upper half's) low words, then high words.
    pub(super) fn f64_joins(&mut self, (lo0, lo1): (V, V), (hi0, hi1): (V, V)) -> (V, V) {
        let current = self.cur;
        let f64t = self.s.m.double();
        let d0 = self.s.op(
            current,
            "makeDouble.f64",
            Attr::ReadNone,
            f64t,
            101,
            &[lo0, hi0],
        );
        let d1 = self.s.op(
            current,
            "makeDouble.f64",
            Attr::ReadNone,
            f64t,
            101,
            &[lo1, hi1],
        );
        let total = self.s.m.bin(current, Bin::Add, d0, d1);
        self.split_double(total)
    }

    /// Whether values can be given by an exchange gathered from here on in IR block `b`
    /// ([`Self::defer`]): two host waves that exchange through banks, a block every lane runs,
    /// its straight code (no span open, no value of scalars being evaluated), and no wave that
    /// may be gone and leave (a stripped form's).
    fn ahead(&self, number: usize) -> bool {
        self.xbanks
            && self
                .exchange
                .as_ref()
                .is_some_and(|this_exchange| !this_exchange.1)
            && !self.local
            && self.mask_data == MaskData::Console
            && self.all_lanes(number)
            && self.span.is_none()
            && !self.unguarded
    }

    /// Whether `v` is lowered already, as a dword.
    fn stands(&self, v: Value) -> bool {
        matches!(self.vals.get(&v), Some(Val::I32(_)))
    }

    /// Stores `gives` (this host wave's values) to the open exchange, opening one in a free
    /// bank if there is none or it has no room: the first of their slots there. The group
    /// meets and both halves load them when a value they give is needed ([`Self::flush`]).
    fn defer(&mut self, gives: &[V]) -> u32 {
        let n = gives.len() as u32;
        if self
            .xs
            .open
            .as_ref()
            .is_some_and(|this_open| this_open.used + n > self.xs.width)
        {
            self.flush();
        }
        let current = self.cur;
        if self.xs.open.is_none() {
            let slot = self
                .exchange
                .as_ref()
                .map_or(0, |this_exchange| this_exchange.0);
            let pair = self.exchange_pair(slot);
            let bank = self.free_bank();
            let i32_result = self.s.m.i32(2 * self.xs.width * bank);
            let base = self.s.m.bin(current, Bin::Add, pair, i32_result);
            self.xs.open = Some(Open {
                bank,
                base,
                used: 0,
                synced: false,
                waits: Vec::new(),
            });
        }
        let (base, first) = self
            .xs
            .open
            .as_ref()
            .map(|this_open| (this_open.base, this_open.used))
            .expect("opened");
        self.store_halves(base, first, gives);
        if let Some(this_open) = &mut self.xs.open {
            this_open.used += n;
            this_open.synced = false;
        }
        first
    }

    /// Each half stores `gives` to its dwords of the slots from `first` on of the bank at `base`.
    fn store_halves(&mut self, base: V, first: u32, gives: &[V]) {
        let current = self.cur;
        let cl = self.console_lane();
        let five = self.s.m.i32(5);
        let half = self.s.m.bin(current, Bin::LShr, cl, five);
        let lds = self.s.lds();
        for (this_index, &give) in gives.iter().enumerate() {
            let kk = self.s.m.i32(2 * (first + this_index as u32));
            let location = self.s.m.bin(current, Bin::Add, base, kk);
            let index = self.s.m.bin(current, Bin::Add, location, half);
            let pointer = self.s.m.element(current, lds, index);
            self.s.m.store(current, pointer, give);
        }
    }

    /// The open exchange made: with `extra` stored after its values (an exchange made where it
    /// is open, [`Self::exchange_values`]), the group meets unless it has since the stores, both
    /// halves load every slot, and the values it gives are made; what `extra` gives back.
    pub(super) fn flush_with(&mut self, extra: &[V]) -> Vec<(V, V)> {
        self.close_span();
        let Some(open) = self.xs.open.take() else {
            return Vec::new();
        };
        let current = self.cur;
        self.store_halves(open.base, open.used, extra);
        let meets = !open.synced || !extra.is_empty();
        if meets {
            self.group_sync(current);
        }
        let lds = self.s.lds();
        let single = self.s.m.i32(1);
        let mut actual = Vec::new();
        for index in 0..open.used + extra.len() as u32 {
            let kk = self.s.m.i32(2 * index);
            let first = self.s.m.bin(current, Bin::Add, open.base, kk);
            let k1 = self.s.m.bin(current, Bin::Add, first, single);
            let p0 = self.s.m.element(current, lds, first);
            let p1 = self.s.m.element(current, lds, k1);
            actual.push((self.s.m.load(current, p0), self.s.m.load(current, p1)));
        }
        for wait in open.waits {
            match wait {
                Wait::First {
                    w,
                    k,
                    only_lo: only_low,
                } => {
                    let r = if only_low {
                        actual[k as usize].0
                    } else {
                        let ((low_has, high_has), (low, hi)) =
                            (actual[k as usize], actual[k as usize + 1]);
                        self.first_of_halves((low_has, high_has), (low, hi))
                    };
                    self.vals.insert(w, Val::I32(r));
                }
                Wait::Reduction {
                    key: (op, ..),
                    r,
                    k,
                    outs,
                } => {
                    let (low, hi) = actual[k as usize];
                    let joined = self.reduction_joins(op, r, None, low, hi);
                    let v = if matches!(op, Op::AddF | Op::MinF | Op::MaxF) {
                        self.as_int(joined)
                    } else {
                        joined
                    };
                    for output in outs {
                        self.vals.insert(output, Val::I32(v));
                    }
                }
                Wait::F64 { k, outs, .. } => {
                    let (low, hi) = self.f64_joins(actual[k as usize], actual[k as usize + 1]);
                    for (w, high) in outs {
                        self.vals.insert(w, Val::I32(if high { hi } else { low }));
                    }
                }
            }
        }
        self.xs.waiting.clear();
        let bit_mask = self.xs.pending(open.bank, open.used + extra.len() as u32);
        if meets || self.xclosing {
            // (the meeting just made frees every other bank)
            self.exchange_done(current, (!self.xclosing).then_some(bit_mask));
        } else {
            self.xpending |= bit_mask;
        }
        actual.split_off(open.used as usize)
    }

    /// An exchange of `mine` at `at` where one is gathered: made with it if it has room (what
    /// it gives back); else the gathered one is made first, and `None`, as without one.
    pub(super) fn gathered(&mut self, location: usize, mine: &[V]) -> Option<Vec<(V, V)>> {
        if !self.xbanks || location != self.cur {
            return None;
        }
        let space_left =
            self.xs.open.as_ref()?.used as usize + mine.len() <= self.xs.width as usize;
        if space_left {
            return Some(self.flush_with(mine));
        }
        self.flush();
        None
    }

    /// [`Self::flush_with`] with nothing more.
    pub(super) fn flush(&mut self) {
        if self.xs.open.is_some() {
            self.flush_with(&[]);
        }
    }

    /// The console wave's first lane in EXEC from the halves' (has a lane, value): the lower
    /// half's if it has one, else the upper half's (neither: lane 0, the lower half's value).
    pub(super) fn first_of_halves(
        &mut self,
        (low_has, high_has): (V, V),
        (low, high): (V, V),
    ) -> V {
        let current = self.cur;
        let z = self.s.m.i32(0);
        let in_low = self.s.m.cmp(current, pred::NE, low_has, z);
        let in_high = self.s.m.cmp(current, pred::NE, high_has, z);
        let high = self.s.m.select(current, in_high, high, low);
        self.s.m.select(current, in_low, low, high)
    }

    /// `v_readfirstlane_b32 inst` of `a` (under `guard`) where the two host waves exchange, in
    /// IR block `b` where values can be given by a gathered exchange ([`Self::ahead`]): this
    /// host wave's first lane in EXEC (and whether it has one) is stored to the open exchange,
    /// and the result is made when it is needed. Whether so (else it is exchanged at once).
    pub(super) fn defer_first_read(
        &mut self,
        instruction: &Inst,
        a: V,
        lock_guard: Option<V>,
    ) -> bool {
        let Fields::Valu(valu) = &instruction.fields else {
            return false;
        };
        let Some(Operand::Scalar { code, .. }) = valu.dst else {
            return false;
        };
        let Some(w) = instruction.write(Reg::S(code)) else {
            return false;
        };
        // (a pixel program's helper lanes read their own: not here)
        if !self.ahead(self.cur_ir)
            || self.s.pixel
            || valu.clamp
            || valu.omod != 0
            || valu.sdwa.is_some()
        {
            return false;
        }
        // Every lane is in EXEC: the console's first lane is lane 0, which the lower half of
        // every console wave has; the lower half's value is the answer.
        let only_low = lock_guard.is_none() && shader_opt() & FIRST != 0;
        let (mine, any) = self.first_lane(a, lock_guard);
        let gives = if only_low {
            vec![mine]
        } else {
            let current = self.cur;
            let i32t = self.s.t.i32;
            vec![self.s.m.cast(current, Cast::ZExt, any, i32t), mine]
        };
        let defer_result = self.defer(&gives);
        self.xs
            .open
            .as_mut()
            .expect("opened")
            .waits
            .push(Wait::First {
                w,
                k: defer_result,
                only_lo: only_low,
            });
        self.xs.waiting.insert(w);
        true
    }

    /// Whether IR value `v` is proven uniform across all 64 lanes of the console wave at
    /// `self.cur_ir`, allowing split-wave LDS exchange elision.
    pub(super) fn exchange_ir_uniform(&self, value: Value) -> bool {
        self.xs.uniform.contains(&value)
            || self.uniform.contains(&value)
            || self
                .alike
                .as_ref()
                .is_some_and(|al| al.holds(value, self.cur_ir))
    }

    /// Whether a boolean expression `m` is proven identical across all 64 console lanes.
    pub(super) fn exchange_bool_uniform(&self, m: Bool) -> bool {
        self.x
            .st
            .bools
            .support(m)
            .into_iter()
            .all(|atom| match atom {
                Atom::Uniform(uniform) => self.exchange_ir_uniform(uniform),
                _ => false,
            })
    }

    /// Class-M idempotent reduction elision: if `op` is idempotent (`Min`/`Max`/`Or`/`And`),
    /// `src` is proven console-wave-uniform, and `mask` is proven console-wave-uniform, both
    /// Wave32 halves compute the exact same result without an LDS meeting.
    pub(super) fn can_elide_reduction(&self, op: Op, source: Value, bit_mask: Value) -> bool {
        matches!(
            op,
            Op::MinU | Op::MaxU | Op::MinI | Op::MaxI | Op::MinF | Op::MaxF | Op::Or | Op::And
        ) && self.exchange_ir_uniform(source)
            && self
                .x
                .st
                .masks
                .get(&bit_mask)
                .is_some_and(|&mask| self.exchange_bool_uniform(mask))
    }

    /// Section value `w` of IR block `b` ([`Self::section_inst`]) whose shape is a reduction
    /// over every lane (`Shape::Active`, a 64-bit float sum) the two host waves exchange, where
    /// values can be given by a gathered exchange: this host wave's part is stored to the open
    /// exchange, and `w` is made when it is needed. Whether so.
    pub(super) fn defer_section(
        &mut self,
        number: usize,
        value: Value,
        shape: Shape,
    ) -> Result<bool, Why> {
        if self.xs.taken.contains(&value) {
            // (taken ahead with an earlier section's, [`Self::batch_sections`])
            return Ok(true);
        }
        if !self.ahead(number) || self.scans(number) {
            return Ok(false);
        }
        match shape {
            Shape::Active(operation, source, bit_mask, ident) if operation != Op::AddH => {
                if self.can_elide_reduction(operation, source, bit_mask) {
                    return Ok(false);
                }
                let lookup_key = (operation, source, bit_mask, ident);
                let same = self.xs.open.as_mut().and_then(|this_open| {
                    this_open.waits.iter_mut().find_map(|wait| match wait {
                        Wait::Reduction { key: kk, outs, .. } if *kk == lookup_key => Some(outs),
                        _ => None,
                    })
                });
                if let Some(outs) = same {
                    outs.push(value);
                } else {
                    let x = self.reduction_input(source, bit_mask, ident)?;
                    self.s.flags |= flags::WAVE_OPS;
                    let host_reduction_result = self.host_reduction(operation, x, None)?;
                    let give = self.reduction_gives(operation, x, host_reduction_result, None);
                    let defer_result = self.defer(&[give]);
                    self.xs
                        .open
                        .as_mut()
                        .expect("opened")
                        .waits
                        .push(Wait::Reduction {
                            key: lookup_key,
                            r: host_reduction_result,
                            k: defer_result,
                            outs: vec![value],
                        });
                }
            }
            Shape::ActiveF64(low, hi, bit_mask, high) => {
                let lookup_key = (low, hi, bit_mask);
                let same = self.xs.open.as_mut().and_then(|this_open| {
                    this_open.waits.iter_mut().find_map(|wait| match wait {
                        Wait::F64 { key: kk, outs, .. } if *kk == lookup_key => Some(outs),
                        _ => None,
                    })
                });
                if let Some(outs) = same {
                    outs.push((value, high));
                } else {
                    let (r_low, r_high) = self.f64_part(low, hi, bit_mask)?;
                    let defer_result = self.defer(&[r_low, r_high]);
                    self.xs
                        .open
                        .as_mut()
                        .expect("opened")
                        .waits
                        .push(Wait::F64 {
                            key: lookup_key,
                            k: defer_result,
                            outs: vec![(value, high)],
                        });
                }
            }
            _ => return Ok(false),
        }
        self.xs.waiting.insert(value);
        Ok(true)
    }

    /// At the whole-wave section starting at instruction `i` of IR block `b`: the reductions
    /// over every lane the sections after it in the block leave whose inputs are lowered
    /// already and whose lanes are those of a reduction of this section (the same mask) are
    /// taken now too ([`Self::defer_section`]), so that one exchange gives them with this
    /// section's even where this section's values are needed before the next section stands.
    pub(super) fn batch_sections(&mut self, number: usize, this_number: usize) -> Result<(), Why> {
        if !self.ahead(number) {
            return Ok(());
        }
        let p = self.x.p;
        let Some(located) = self.sections.get(&number) else {
            return Ok(());
        };
        let masks: HashSet<Bool> = located[&this_number]
            .shapes
            .values()
            .filter_map(|sh| match *sh {
                Shape::Active(_, _, bit_mask, _) | Shape::ActiveF64(_, _, bit_mask, _) => {
                    self.x.st.masks.get(&bit_mask).copied()
                }
                _ => None,
            })
            .collect();
        let mut starts: Vec<usize> = located
            .keys()
            .copied()
            .filter(|&lookup_key| lookup_key > this_number)
            .collect();
        starts.sort_unstable();
        let mut ahead = Vec::new();
        for begin in starts {
            let sec = &self.sections[&number][&begin];
            for index in begin + 1..sec.end {
                for &(_, item) in &p.blocks[number].insts[index].writes {
                    if !self.section_out.contains(&item) || self.xs.taken.contains(&item) {
                        continue;
                    }
                    let (bit_mask, succeeded) = match sec.shapes.get(&item) {
                        Some(&Shape::Active(operation, source, bit_mask, _)) => {
                            (bit_mask, operation != Op::AddH && self.stands(source))
                        }
                        Some(&Shape::ActiveF64(low, high, bit_mask, _)) => {
                            (bit_mask, self.stands(low) && self.stands(high))
                        }
                        _ => continue,
                    };
                    if succeeded
                        && self
                            .x
                            .st
                            .masks
                            .get(&bit_mask)
                            .is_some_and(|mask| masks.contains(mask))
                    {
                        ahead.push((item, sec.shapes[&item]));
                    }
                }
            }
        }
        for (w, shape) in ahead {
            if self.defer_section(number, w, shape)? {
                self.xs.taken.insert(w);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod exchange_bank_tests {
    use super::{BOTH_BANKS, JOIN_PAIR, borrow_pair, pending_mask};

    #[test]
    fn join_may_borrow_only_a_disjoint_scalar_pair() {
        for width in [2, 4, 8, 16] {
            for index in 1..width {
                for consumed in 1..=width {
                    let left = pending_mask(0, consumed, Some(index));
                    let right = pending_mask(1, width, Some(index));
                    let waiting = left | right;
                    let disjoint = 2 * consumed <= 2 * index && 2 * index + 2 <= 2 * width;
                    assert_eq!(borrow_pair(waiting, false, 1), disjoint);
                    assert!(!borrow_pair(waiting, true, 1));
                    assert!(!borrow_pair(waiting, false, 2));
                    assert!(!borrow_pair(waiting, false, 0));
                }
            }
        }
        assert_eq!(pending_mask(0, 16, None), 1);
    }

    #[test]
    fn pending_tail_survives_a_join_and_forces_a_back_edge_meeting() {
        let record = BOTH_BANKS;
        let back = 1 | JOIN_PAIR;
        assert_ne!(back & !record, 0);
        assert!(!borrow_pair(record | back, false, 1));
        assert!(!borrow_pair(0, false, 1));
    }
}

#[cfg(test)]
mod scan_model_tests {
    #[derive(Clone, Copy, Debug)]
    enum Op {
        Add,
        FAdd,
        UMin,
        UMax,
        SMin,
        SMax,
        FMin,
        FMax,
        And,
        Or,
        Xor,
    }

    const OPS: [Op; 11] = [
        Op::Add,
        Op::FAdd,
        Op::UMin,
        Op::UMax,
        Op::SMin,
        Op::SMax,
        Op::FMin,
        Op::FMax,
        Op::And,
        Op::Or,
        Op::Xor,
    ];

    fn ident(operation: Op) -> u32 {
        match operation {
            Op::Add | Op::Or | Op::Xor | Op::UMax => 0,
            Op::FAdd => 0f32.to_bits(),
            Op::UMin | Op::And => u32::MAX,
            Op::SMin => i32::MAX as u32,
            Op::SMax => i32::MIN as u32,
            Op::FMin => f32::INFINITY.to_bits(),
            Op::FMax => f32::NEG_INFINITY.to_bits(),
        }
    }

    fn join(operation: Op, number: u32, this_number: u32) -> u32 {
        let (fa, fb) = (f32::from_bits(number), f32::from_bits(this_number));
        match operation {
            Op::Add => number.wrapping_add(this_number),
            Op::FAdd => (fa + fb).to_bits(),
            Op::UMin => number.min(this_number),
            Op::UMax => number.max(this_number),
            Op::SMin => (number as i32).min(this_number as i32) as u32,
            Op::SMax => (number as i32).max(this_number as i32) as u32,
            Op::FMin => fa.min(fb).to_bits(),
            Op::FMax => fa.max(fb).to_bits(),
            Op::And => number & this_number,
            Op::Or => number | this_number,
            Op::Xor => number ^ this_number,
        }
    }

    fn tree(operation: Op, mut pieces: Vec<u32>) -> u32 {
        while pieces.len() > 1 {
            pieces = pieces
                .chunks(2)
                .map(|two| {
                    if two.len() == 2 {
                        join(operation, two[0], two[1])
                    } else {
                        two[0]
                    }
                })
                .collect();
        }
        pieces[0]
    }

    fn through_lds(
        operation: Op,
        x: &[u32],
        width: usize,
        thread: usize,
        prefix: Option<bool>,
    ) -> u32 {
        let (first, lane) = (thread & !(width - 1), thread & (width - 1));
        let pieces = (0..width)
            .map(|index| {
                let retained = match prefix {
                    Some(true) => lane >= index,
                    Some(false) => lane > index,
                    None => true,
                };
                if retained && first + index < x.len() {
                    x[first + index]
                } else {
                    ident(operation)
                }
            })
            .collect();
        tree(operation, pieces)
    }

    fn host_wave(operation: Op, lanes: &[u32], lane: usize, prefix: Option<bool>) -> u32 {
        let upto = match prefix {
            Some(true) => lane + 1,
            Some(false) => lane,
            None => lanes.len(),
        };
        lanes[..upto]
            .iter()
            .fold(ident(operation), |accumulated, &v| {
                join(operation, accumulated, v)
            })
    }

    fn through_host(
        operation: Op,
        x: &[u32],
        width: usize,
        thread: usize,
        prefix: Option<bool>,
    ) -> u32 {
        let first = thread & !(width - 1);
        let finish = (first + width).min(x.len());
        if width == 32 {
            return host_wave(operation, &x[first..finish], thread - first, prefix);
        }
        let mid = (first + 32).min(finish);
        let (lower, upper) = (&x[first..mid], &x[mid..finish]);
        let gives = |half: &[u32]| host_wave(operation, half, 0, None);
        let (low, high) = (
            gives(lower),
            if upper.is_empty() {
                ident(operation)
            } else {
                gives(upper)
            },
        );
        let in_upper = thread >= first + 32;
        match prefix {
            Some(_) if in_upper => join(
                operation,
                host_wave(operation, upper, thread - mid, prefix),
                low,
            ),
            Some(_) => host_wave(operation, lower, thread - first, prefix),
            None => join(operation, low, high),
        }
    }

    fn values(operation: Op, number: usize, random_seed: u32) -> Vec<u32> {
        let mut s = random_seed.wrapping_mul(0x9e37_79b9) | 1;
        (0..number)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                match operation {
                    Op::FAdd | Op::FMin | Op::FMax => {
                        (((s >> 8) & 0xfff) as f32 - 2048.0).to_bits()
                    }
                    _ => s,
                }
            })
            .collect()
    }

    #[test]
    fn r1_p1_1_console_wave_uniform_checks_vgpr_ranges_and_partial_dst() {
        // VOP1: v_mov_b32 v2, s0 (uniform); v_lshrrev_b64 v[2:3], 16, v[2:3] (v3 is divergent entry VGPR!)
        // VOP1: v_cvt_f16_f32 v0, s0 (keeps high 16 bits of divergent v0!)
        // VOP3: v_writelane_b32 v1, s0, 0 (keeps other lanes of divergent v1!)
        let vop1 = |operation: u32, vdst: u32, src0: u32| {
            0x7E00_0000 | (vdst << 17) | (operation << 9) | (src0 & 0x1FF)
        };
        let data_words: [u32; 8] = [
            vop1(0x01, 2, 0), // v_mov_b32 v2, s0 (uniform)
            // v_lshrrev_b64 v[2:3], 16, v[2:3]: VOP3 op 0x300, vdst=2, src0=128+16=144, src1=256+2=258
            0xD400_0000 | (0x300 << 16) | 2,
            144 | (258 << 9),
            // v_cvt_f16_f32 v0, s0 (keeps_dst_bits on divergent v0)
            vop1(0x0A, 0, 0),
            // v_writelane_b32 v1, s0, s1: VOP3 op 0x361, vdst=1, src0=s0(0), src1=s1(1)
            0xD400_0000 | (0x361 << 16) | 1,
            0 | (1 << 9),
            // v_mov_b32 v4, s0 (uniform control)
            vop1(0x01, 4, 0),
            0xBF81_0000, // s_endpgm
        ];
        let code: Vec<u8> = data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect();
        let build_result = crate::ir::build(&code, true, 8).expect("IR");
        let current_state = crate::structure::structure(&build_result).expect("structure");
        let everything = vec![true; build_result.blocks.len()];
        let uniform =
            super::console_wave_uniform(&build_result, &current_state, &everything, &[], &[]);
        let instructions = &build_result.blocks[0].insts;
        assert_eq!(instructions[0].name(), "v_mov_b32");
        assert!(uniform.contains(&instructions[0].write(crate::ir::Reg::V(2)).unwrap()));
        assert_eq!(instructions[1].name(), "v_lshrrev_b64");
        assert!(
            !uniform.contains(&instructions[1].write(crate::ir::Reg::V(2)).unwrap()),
            "v_lshrrev_b64 reading divergent v3 in v[2:3] must not be marked uniform"
        );
        assert!(
            !uniform.contains(&instructions[1].write(crate::ir::Reg::V(3)).unwrap()),
            "v_lshrrev_b64 high dword must not be marked uniform"
        );
        assert_eq!(instructions[2].name(), "v_cvt_f16_f32");
        assert!(
            !uniform.contains(&instructions[2].write(crate::ir::Reg::V(0)).unwrap()),
            "keeps_dst_bits partial 16-bit write into divergent v0 must not be uniform"
        );
        assert_eq!(instructions[3].name(), "v_writelane_b32");
        assert!(
            !uniform.contains(&instructions[3].write(crate::ir::Reg::V(1)).unwrap()),
            "v_writelane_b32 into divergent v1 must not be uniform"
        );
        assert_eq!(instructions[4].name(), "v_mov_b32");
        assert!(uniform.contains(&instructions[4].write(crate::ir::Reg::V(4)).unwrap()));

        // N1: v255 (reg + dwords == 256) must not overflow u8 in is_src_vgpr!
        // v_fmac_f32 v255, s0, s1 (VOP3 op 0x12b, vdst=255, src0=s0, src1=s1) where v255 is entry VGPR.
        let v255_words: [u32; 3] = [0xD400_0000 | (0x12B << 16) | 255, 0 | (1 << 9), 0xBF81_0000];
        let v255_code: Vec<u8> = v255_words
            .iter()
            .flat_map(|v255_word| v255_word.to_le_bytes())
            .collect();
        let p255 = crate::ir::build(&v255_code, true, 256).expect("IR v255");
        let st255 = crate::structure::structure(&p255).expect("structure v255");
        let u255 =
            super::console_wave_uniform(&p255, &st255, &vec![true; p255.blocks.len()], &[], &[]);
        assert_eq!(p255.blocks[0].insts[0].name(), "v_fmac_f32");
        assert!(
            !u255.contains(
                &p255.blocks[0].insts[0]
                    .write(crate::ir::Reg::V(255))
                    .unwrap()
            ),
            "v_fmac_f32 on divergent v255 must not overflow u8 and mark v255 uniform"
        );
    }

    #[test]
    fn a_host_wave_scan_behind_a_meeting_gives_what_the_scan_through_lds_gives() {
        for operation in OPS {
            let prefixes: &[Option<bool>] = match operation {
                Op::Add | Op::FAdd => &[None, Some(true), Some(false)],
                _ => &[None],
            };
            for &prefix in prefixes {
                for width in [32usize, 64] {
                    for group in [1usize, 16, 31, 32, 33, 48, 64, 96, 128, 256] {
                        for random_seed in 1..=8 {
                            let x = values(operation, group, random_seed);
                            for thread in 0..group {
                                let (lds, host) = (
                                    through_lds(operation, &x, width, thread, prefix),
                                    through_host(operation, &x, width, thread, prefix),
                                );
                                assert_eq!(
                                    lds, host,
                                    "{operation:?} {prefix:?} width {width} group {group} thread {thread}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
