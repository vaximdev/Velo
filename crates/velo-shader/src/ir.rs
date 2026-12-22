//! One-to-one SSA form of a native program (decision 0003, step 1).
//!
//! Every machine instruction becomes one [`Inst`], except scheduling-only
//! ones (`s_nop`, `s_waitcnt*`, `s_inst_prefetch`...), which are dropped.
//! Each register dword is a variable: a read names the [`Value`] it sees, a
//! write defines a new one, and [`Phi`]s merge values where control flow
//! joins. Nothing is raised: an instruction keeps its opcode and decoded
//! fields, so its exact semantics stay with it.
//!
//! Implicit operands are explicit: SCC, M0, and EXEC, which every vector
//! instruction reads. A write to a VGPR also reads the register's old value,
//! because lanes disabled in EXEC keep it.
//!
//! M0-relative VGPR access (`v_movrels/d/sd_b32`, `v_swaprel_b32`) names its
//! operand's whole possible range: from the encoded register up to the
//! program's VGPR count, all read (and all written, for a destination).

use crate::ShaderError;
use crate::det::HashMap;
use crate::emit::sites::Synthetic;
use crate::gfx10::{self, Fields, Flow, Instruction, Operand};
use crate::with_translation_setting;
use std::cmp::Ordering;
use std::iter;
use std::iter::Take;
use std::ops;

/// One register dword. Scalar codes as in [`Operand::Scalar`]: 0-105 SGPRs,
/// 106/107 VCC, 108-123 trap temporaries, 124 M0, 126/127 EXEC. Codes from
/// [`PARKED`] up are scalars the compiler parked in VGPR lanes (`unspill`):
/// no machine instruction names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reg {
    S(u8),
    Scc,
    V(u8),
}

pub const VCC: u8 = 106;
pub const M0: u8 = 124;
pub const EXEC: u8 = 126;
/// The first scalar code past the machine's (0-127): see [`Reg`].
pub const PARKED: u8 = 128;

/// An SSA value: the content of one register dword (SCC: one bit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Value(pub u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub wave64: bool,
    /// VGPRs v0 up to this exist; bounds M0-relative access.
    pub vgprs: u16,
    /// In code order, then copies made to give every loop one entry; block 0
    /// is the entry.
    pub blocks: Vec<Block>,
    /// Registers read before any write, with their value on entry: what the
    /// hardware or a called fetch routine set up (user SGPRs, system values,
    /// vertex inputs).
    pub inputs: Vec<(Reg, Value)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// Byte offset of the block's first machine instruction (shared by a
    /// block and its copies).
    pub offset: usize,
    pub preds: Vec<usize>,
    pub phis: Vec<Phi>,
    pub insts: Vec<Inst>,
    pub exit: Exit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Jump(usize),
    /// `s_cbranch_*`, the block's last instruction.
    Branch {
        taken: usize,
        not_taken: usize,
    },
    /// `s_endpgm` and its variants.
    End,
    /// `s_setpc_b64` to an address held in registers, e.g. the handover to
    /// the next half of a merged hardware stage.
    Indirect,
}

/// Inline successor list for a basic block's [`Exit`] (0..=2 edges),
/// avoiding heap `Vec` allocations during CFG traversals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Successors {
    items: [usize; 2],
    len: u8,
}

impl Successors {
    #[inline]
    fn one(number: usize) -> Self {
        Self {
            items: [number, 0],
            len: 1,
        }
    }
}

impl ops::Deref for Successors {
    type Target = [usize];
    #[inline]
    fn deref(&self) -> &[usize] {
        &self.items[..usize::from(self.len)]
    }
}

impl IntoIterator for Successors {
    type Item = usize;
    type IntoIter = Take<std::array::IntoIter<usize, 2>>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter().take(usize::from(self.len))
    }
}

impl Exit {
    #[inline]
    pub fn successors(&self) -> Successors {
        match *self {
            Exit::Jump(jump) => Successors {
                items: [jump, 0],
                len: 1,
            },
            Exit::Branch {
                taken: claimed,
                not_taken,
            } => Successors {
                items: [claimed, not_taken],
                len: 2,
            },
            Exit::End | Exit::Indirect => Successors {
                items: [0, 0],
                len: 0,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Phi {
    pub reg: Reg,
    pub value: Value,
    /// One per predecessor, in [`Block::preds`] order.
    pub args: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inst {
    pub machine: Instruction,
    pub fields: Fields,
    /// Every register dword read, with the value it holds.
    pub reads: Vec<(Reg, Value)>,
    /// Every register dword written, with the value it receives.
    pub writes: Vec<(Reg, Value)>,
}

impl Inst {
    pub fn name(&self) -> &'static str {
        self.machine.name().unwrap_or("")
    }

    /// The value `reg` holds when this instruction reads it.
    pub fn read(&self, register: Reg) -> Option<Value> {
        self.reads
            .iter()
            .find(|this_read| this_read.0 == register)
            .map(|this_read| this_read.1)
    }

    /// The value this instruction writes to `reg`.
    pub fn write(&self, register: Reg) -> Option<Value> {
        self.writes
            .iter()
            .find(|this_write| this_write.0 == register)
            .map(|this_write| this_write.1)
    }
}

/// Decodes `code` and builds its SSA form; `vgprs` is the program's VGPR
/// count. Fails on instructions the IR cannot express yet
/// ([`ShaderError::Unsupported`]).
pub fn build(code: &[u8], wave64: bool, vgprs: u16) -> Result<Program, ShaderError> {
    let mut list = gfx10::decode(code)?;
    let lanes = 1 + u8::from(wave64);
    let isa = |displacement, reason| ShaderError::Isa {
        offset: displacement,
        reason,
    };

    let mut flows = Vec::with_capacity(list.len());
    let mut leaders = vec![0];
    for (index, instruction) in list.iter().enumerate() {
        let flow = gfx10::control(instruction, code.len(), |location| {
            list[..list.partition_point(|i| i.offset < location)].last()
        })?;
        if let Flow::Jump(t) | Flow::Branch(t) = flow {
            leaders.push(t);
        }
        if flow != Flow::Next
            && let Some(following) = list.get(index + 1)
        {
            leaders.push(following.offset);
        }
        flows.push(flow);
    }
    leaders.sort_unstable();
    leaders.dedup();
    let parked = unspill(&mut list, &leaders, &flows, wave64, lanes, vgprs);
    let block_at = |displacement: usize| {
        leaders
            .binary_search(&displacement)
            .map_err(|_| isa(displacement, "jump into a block"))
    };

    let mut blocks: Vec<Block> = leaders
        .iter()
        .map(|&displacement| Block {
            offset: displacement,
            preds: Vec::new(),
            phis: Vec::new(),
            insts: Vec::new(),
            exit: Exit::End,
        })
        .collect();
    let next_offsets: Vec<Option<usize>> = (0..list.len())
        .map(|index| list.get(index + 1).map(|item| item.offset))
        .collect();
    for (index, ((machine, flow), following)) in
        list.into_iter().zip(flows).zip(next_offsets).enumerate()
    {
        let b = leaders.partition_point(|&l| l <= machine.offset) - 1;
        let name = machine.name().ok_or(ShaderError::Unsupported {
            offset: machine.offset,
            what: "unknown opcode",
        })?;
        let mut fields = machine.fields(wave64);
        // A move to or from a scalar parked in a VGPR lane (`unspill`): its register
        // codes may be ones the machine word cannot hold.
        if let Ok(k) = parked.binary_search_by_key(&index, |m| m.0)
            && let Fields::Sop {
                dst:
                    Some(Operand::Scalar {
                        code: destination, ..
                    }),
                src: source,
                ..
            } = &mut fields
            && let Some(Operand::Scalar { code: origin, .. }) = source.first_mut()
        {
            (*destination, *origin) = (parked[k].1, parked[k].2);
        }
        let fallthrough = || block_at(following.ok_or(isa(machine.offset, "falls off the code"))?);
        let ends = flow != Flow::Next
            || following
                .is_none_or(|this_following| leaders.binary_search(&this_following).is_ok());
        if ends {
            blocks[b].exit = match flow {
                Flow::Next => Exit::Jump(fallthrough()?),
                Flow::Jump(jump) => Exit::Jump(block_at(jump)?),
                Flow::Branch(branch) => Exit::Branch {
                    taken: block_at(branch)?,
                    not_taken: fallthrough()?,
                },
                Flow::Stop if name == "s_setpc_b64" => Exit::Indirect,
                Flow::Stop => Exit::End,
            };
        }
        if let Some((mut reads, writes)) = effects(&machine, &fields, name, lanes, vgprs)? {
            // Lanes disabled in EXEC keep the old value.
            for write in writes.iter().filter(|w| matches!(w, Reg::V(_))) {
                if !reads.contains(write) {
                    reads.push(*write);
                }
            }
            let unset = |registers: Vec<Reg>| {
                registers
                    .into_iter()
                    .map(|register| (register, NONE))
                    .collect()
            };
            blocks[b].insts.push(Inst {
                machine,
                fields,
                reads: unset(reads),
                writes: unset(writes),
            });
        }
    }
    link(&mut blocks);
    if !blocks[0].preds.is_empty() {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "a branch to the program entry",
        });
    }
    split_irreducible(&mut blocks)?;

    Ok(rename(blocks, wave64, vgprs))
}

/// Scalar registers the compiler parked in lanes of a VGPR, as scalar moves.
///
/// When it runs out of SGPRs the console compiler saves one in a lane of a
/// spare VGPR (`v_writelane_b32 vN, sX, K`) and takes it back later
/// (`v_readlane_b32 sX, vN, K`). A VGPR whose every use in the program is one
/// of those two forms with a constant lane is such a store: lane K of it is a
/// scalar register by another name. Each (VGPR, lane) gets a register code
/// the program does not use (the trap temporaries first, then SGPRs it never
/// names, then codes from [`PARKED`] up, which no machine word can hold), and
/// the save and the restore become `s_mov_b32` to and from it. Returns those
/// moves (index in `list`, destination code, source code) in order, for
/// `build` to put the codes into the decoded fields. They are then copies for
/// every later stage: a parked descriptor is traced to its load, and nothing
/// is left of a cross-lane operation, which a console wave run as two host
/// waves could not do where not every lane runs (the lane may be in the other
/// wave, or not running).
/// A register pair parked in two neighbouring lanes (a lane mask, a 64-bit
/// address) moves as a pair (`s_mov_b64`) when every save and every restore
/// of the two lanes come together, so a parked lane mask comes back as the
/// mask it is; otherwise its halves come back as two scalars. A lane that holds other
/// scalars elsewhere (the compiler reuses lanes) has such pairs all the same, one by one: a
/// save of a pair into two lanes and the restores that read exactly that save, with no write
/// to the lanes on the way ([`site_pairs`] (GPL-3.0-or-later;
/// Magalhães).
fn unspill(
    instructions: &mut [gfx10::Instruction],
    leaders: &[usize],
    flows: &[Flow],
    wave64: bool,
    lanes: u8,
    vgprs: u16,
) -> Vec<(usize, u8, u8)> {
    /// `v_writelane_b32 vN, sX, K` / `v_readlane_b32 sX, vN, K`: (save, N, X, K).
    fn parked(instruction: &gfx10::Instruction, fields: &Fields) -> Option<(bool, u8, u8, u32)> {
        let Fields::Valu(valu) = fields else {
            return None;
        };
        if valu.abs != 0
            || valu.neg != 0
            || valu.opsel != 0
            || valu.clamp
            || valu.omod != 0
            || valu.sdwa.is_some()
            || valu.dpp.is_some()
        {
            return None;
        }
        let lane = |operand: &Operand| match *operand {
            Operand::Const(c @ 128..=191) => Some(u32::from(c) - 128),
            _ => None,
        };
        match (instruction.name()?, valu.dst?, valu.src.as_slice()) {
            (
                "v_writelane_b32",
                Operand::Vector { reg: register, .. },
                [Operand::Scalar { code, .. }, k],
            ) if *code < 105 => Some((true, register, *code, lane(k)?)),
            (
                "v_readlane_b32",
                Operand::Scalar { code, .. },
                [Operand::Vector { reg: register, .. }, k],
            ) if code < 105 => Some((false, *register, code, lane(k)?)),
            _ => None,
        }
    }
    // Fast path: scalar parking only ever matches `v_writelane_b32` or
    // `v_readlane_b32`. Skip the full `fields()` + `effects()` pass for the
    // common case where no lane spill/reload exists.
    if !instructions
        .iter()
        .any(|inst| matches!(inst.name(), Some("v_writelane_b32" | "v_readlane_b32")))
    {
        return Vec::new();
    }
    // VGPRs used by parking alone, the scalar codes the program uses, and
    // per instruction the scalar codes it writes.
    let mut stores = [false; 256];
    let mut another = [false; 256];
    let mut consumed = [false; 128];
    let mut parks: Vec<Option<Park>> = Vec::with_capacity(instructions.len());
    let mut stored: Vec<Vec<u8>> = Vec::with_capacity(instructions.len());
    let mut read: Vec<Vec<u8>> = Vec::with_capacity(instructions.len());
    for instruction in instructions.iter() {
        let Some(name) = instruction.name() else {
            return Vec::new();
        };
        let fields = instruction.fields(wave64);
        let park = parked(instruction, &fields);
        let Ok(effects) = effects(instruction, &fields, name, lanes, vgprs) else {
            return Vec::new();
        };
        let mut codes = Vec::new();
        let mut origin = Vec::new();
        if let Some((reads, writes)) = effects {
            for &register in &writes {
                if let Reg::S(c) = register {
                    codes.push(c);
                }
            }
            for &register in &reads {
                if let Reg::S(c) = register {
                    origin.push(c);
                }
            }
            // An M0-relative read (`v_movrels_b32`) names every VGPR from its
            // base up; the compiler indexes a small array with it, never the
            // lanes it parks scalars in, so it does not make those VGPRs
            // ordinary ones. (Relative writes still do.)
            let relative = name == "v_movrels_b32";
            let n_reads = reads.len();
            for (index, reg) in reads.into_iter().chain(writes).enumerate() {
                if relative && index < n_reads && matches!(reg, Reg::V(_)) {
                    continue;
                }
                match reg {
                    Reg::S(c) => consumed[usize::from(c)] = true,
                    Reg::V(r) if park.is_some_and(|this_park| this_park.1 == r) => {
                        stores[usize::from(r)] = true
                    }
                    Reg::V(r) => another[usize::from(r)] = true,
                    Reg::Scc => {}
                }
            }
        }
        parks.push(park);
        stored.push(codes);
        read.push(origin);
    }
    for (index, park) in parks.iter_mut().enumerate() {
        if park.is_some_and(|this_park| another[usize::from(this_park.1)]) {
            *park = None;
        }
        let _ = index;
    }
    if parks.iter().all(Option::is_none) {
        return Vec::new();
    }
    let leader = |number: usize| leaders.binary_search(&instructions[number].offset).is_ok();
    // Lane pairs (register, lower lane) that always move together: each
    // save of the lower lane is followed, in the same block and before its
    // register changes, by the save of the next register into the next
    // lane; each restore of the lower lane is followed at once by the
    // restore of the next lane into the next register.
    // The second save may come any number of instructions after the first (the
    // compiler puts loads and constants between the two: five instructions later
    // in the ped mesh programs). Only wave64 programs have pairs: a wave32 mask
    // is one dword, and a pair move of it with its neighbour would hide it.
    let mut slots: Vec<(u8, u32)> = parks
        .iter()
        .flatten()
        .map(|item| (item.1, item.3))
        .collect();
    slots.sort_unstable();
    slots.dedup();
    // instruction -> the instruction that completes its pair
    let partner = |number: usize| -> Option<usize> {
        let (save, register, code, lane) = parks[number]?;
        if save {
            let mut j = number + 1;
            while j < instructions.len() && !leader(j) {
                if parks[j] == Some((true, register, code + 1, lane + 1)) {
                    return Some(j);
                }
                if parks[j].is_some_and(|this_park| {
                    this_park.1 == register && (this_park.3 == lane || this_park.3 == lane + 1)
                }) || stored[j].contains(&code)
                    || stored[j].contains(&(code + 1))
                {
                    return None;
                }
                j += 1;
            }
            None
        } else {
            // The second restore may come a few instructions later (the
            // compiler schedules other work between the two): the pair is
            // restored at the first, so nothing between may read or write
            // the second register, write the first, or save into the lanes.
            let mut j = number + 1;
            while j < instructions.len() && !leader(j) {
                if parks[j] == Some((false, register, code + 1, lane + 1)) {
                    return Some(j);
                }
                if parks[j].is_some_and(|this_park| {
                    this_park.0
                        && this_park.1 == register
                        && (this_park.3 == lane || this_park.3 == lane + 1)
                }) || stored[j].contains(&code)
                    || stored[j].contains(&(code + 1))
                    || read[j].contains(&(code + 1))
                {
                    return None;
                }
                j += 1;
            }
            None
        }
    };
    let mut pairs: Vec<(u8, u32)> = Vec::new();
    for &(register, lane) in &slots {
        if !wave64
            || pairs
                .iter()
                .any(|&(item, this_item)| item == register && this_item + 1 == lane)
            || !slots.contains(&(register, lane + 1))
        {
            continue;
        }
        let lower: Vec<usize> = (0..instructions.len())
            .filter(|&index| {
                parks[index].is_some_and(|this_park| (this_park.1, this_park.3) == (register, lane))
            })
            .collect();
        let upper = parks
            .iter()
            .flatten()
            .filter(|item| (item.1, item.3) == (register, lane + 1))
            .count();
        let partners: Vec<Option<usize>> = lower
            .iter()
            .map(|&this_lower| partner(this_lower))
            .collect();
        let mut distinct: Vec<usize> = partners.iter().flatten().copied().collect();
        distinct.sort_unstable();
        distinct.dedup();
        if partners.iter().all(Option::is_some)
            && distinct.len() == lower.len()
            && upper == lower.len()
        {
            pairs.push((register, lane));
        }
    }
    // Codes for the parked scalars: the trap temporaries (108..=123), then
    // user SGPRs the program never names, from the top, then the codes past
    // the machine's (`PARKED`..=254; 255 stays unused so that the code after a
    // parked one always exists). A material resolve program parks up to 63
    // scalars and leaves about 20 machine codes unused.
    let past = usize::from(PARKED);
    let mut free = [false; 256];
    for item in (0..105).chain(108..=123) {
        free[item] = !consumed[item];
    }
    free[past..255].fill(true);
    let take_pair = |free: &mut [bool; 256]| {
        let chain_result = (108..123)
            .chain((0..104).rev())
            .chain(past..254)
            .find(|&item| free[item] && free[item + 1])?;
        (free[chain_result], free[chain_result + 1]) = (false, false);
        Some(chain_result as u8)
    };
    let mut codes: Vec<((u8, u32), u8)> = Vec::new();
    for &(register, lane) in &pairs {
        // Not enough spare codes: leave the program as it is.
        let Some(pair) = take_pair(&mut free) else {
            return Vec::new();
        };
        codes.push(((register, lane), pair));
        codes.push(((register, lane + 1), pair + 1));
    }
    let graph = BlockGraph::new(instructions, leaders, flows);
    let candidates: Vec<(u8, u32)> = slots
        .iter()
        .copied()
        .filter(|&(register, lane)| {
            let near = [lane.wrapping_sub(1), lane, lane + 1]
                .map(|item| pairs.contains(&(register, item)));
            wave64 && !near.contains(&true) && slots.contains(&(register, lane + 1))
        })
        .collect();
    let mut webs = site_webs(&candidates, &parks, &partner, &graph);
    let mut fitted = 0usize;
    for web in &mut webs {
        let Some(pair) = take_pair(&mut free) else {
            break;
        };
        web.code = pair;
        fitted += 1;
    }
    webs.truncate(fitted);
    let in_web: Vec<usize> = webs.iter().flat_map(WebPair::sites).collect();
    for &slot in &slots {
        if codes.iter().any(|this_code| this_code.0 == slot) {
            continue;
        }
        let Some(c) = (108..=123)
            .chain((0..105).rev())
            .chain(past..255)
            .find(|&item| free[item])
        else {
            return Vec::new();
        };
        free[c] = false;
        codes.push((slot, c as u8));
    }
    let code_of = |register: u8, lane: u32| {
        codes
            .iter()
            .find(|this_code| this_code.0 == (register, lane))
            .map(|this_code| this_code.1)
    };
    let put = |instructions: &mut [gfx10::Instruction],
               number: usize,
               encoding,
               opcode: u16,
               data_word: u32| {
        instructions[number] = gfx10::Instruction {
            offset: instructions[number].offset,
            encoding,
            opcode,
            words: vec![data_word],
        };
    };
    // `s_mov_b32` / `s_mov_b64 dst, src` (SOP1, opcodes 3 and 4); `s_nop`. A code
    // from `PARKED` up does not fit the word: s0 stands in for it there.
    let field = |code: u8| if code < PARKED { u32::from(code) } else { 0 };
    let mov = |wide: bool, target: u8, source: u8| {
        0xBE80_0000 | field(target) << 16 | (3 + u32::from(wide)) << 8 | field(source)
    };
    const NOP: u32 = 0xBF80_0000;
    let mut edits: Vec<(usize, Option<(bool, u8, u8)>)> = webs
        .iter()
        .flat_map(|this_web| this_web.edits(&parks))
        .collect();
    for index in 0..instructions.len() {
        let Some((save, register, code, lane)) = parks[index] else {
            continue;
        };
        if in_web.contains(&index) {
            continue;
        }
        let Some(slot) = code_of(register, lane) else {
            return Vec::new();
        };
        if pairs.contains(&(register, lane)) {
            let Some(j) = partner(index) else {
                return Vec::new();
            };
            // A save moves the pair where its second half is saved; a
            // restore where its first half is restored.
            let (location, missing) = if save { (j, index) } else { (index, j) };
            let (target, source) = if save { (slot, code) } else { (code, slot) };
            edits.push((location, Some((true, target, source))));
            edits.push((missing, None));
        } else if lane > 0 && pairs.contains(&(register, lane - 1)) {
            // the upper half of a pair: moved with the lower
        } else {
            let (target, source) = if save { (slot, code) } else { (code, slot) };
            edits.push((index, Some((false, target, source))));
        }
    }
    let mut moves = Vec::new();
    for (i, edit) in edits {
        match edit {
            Some((wide, target, source)) => {
                put(
                    instructions,
                    i,
                    gfx10::Encoding::Sop1,
                    3 + u16::from(wide),
                    mov(wide, target, source),
                );
                moves.push((i, target, source));
            }
            None => put(instructions, i, gfx10::Encoding::Sopp, 0, NOP),
        }
    }
    moves.sort_unstable();
    moves
}

/// `v_writelane_b32` / `v_readlane_b32` of a parked scalar, as [`unspill`] reads it:
/// (save, VGPR, scalar code, lane).
type Park = (bool, u8, u8, u32);

/// A pair of scalars saved into two lanes at some sites and restored from them at others,
/// and nothing else of those lanes' content touches (see [`site_pairs`]). Its sites, as
/// instruction indices: each save or restore of the first lane with the one of the second.
#[derive(Debug)]
struct WebPair {
    saves: Vec<(usize, usize)>,
    restores: Vec<(usize, usize)>,
    /// The scalar code the pair is parked in, with the one after it.
    code: u8,
}

impl WebPair {
    fn sites(&self) -> impl Iterator<Item = usize> + '_ {
        self.saves
            .iter()
            .chain(&self.restores)
            .flat_map(|&(left, right)| [left, right])
    }

    /// The pair moves that stand for its sites, and the no-ops that take the other halves'
    /// places: a save moves the pair where its second half is saved, a restore where its
    /// first half is restored.
    fn edits(&self, parks: &[Option<Park>]) -> Vec<(usize, Option<(bool, u8, u8)>)> {
        let code_of = |number: usize| parks[number].map_or(0, |park| park.2);
        let mut edits = Vec::new();
        for &(first, second) in &self.saves {
            edits.push((second, Some((true, self.code, code_of(first)))));
            edits.push((first, None));
        }
        for &(first, second) in &self.restores {
            edits.push((first, Some((true, code_of(first), self.code))));
            edits.push((second, None));
        }
        edits
    }
}

/// The blocks of the decoded code, as `build` cuts it: each instruction's block (an index into
/// the leaders) and each block's successors.
struct BlockGraph {
    block_of: Vec<usize>,
    succ: Vec<Vec<usize>>,
}

impl BlockGraph {
    fn new(instructions: &[gfx10::Instruction], leaders: &[usize], flows: &[Flow]) -> Self {
        let block_of: Vec<usize> = instructions
            .iter()
            .map(|instruction| leaders.partition_point(|&l| l <= instruction.offset) - 1)
            .collect();
        let mut succ = vec![Vec::new(); leaders.len()];
        let block_at = |displacement: usize| leaders.binary_search(&displacement).ok();
        for (index, flow) in flows.iter().enumerate() {
            let b = block_of[index];
            let fall = block_of.get(index + 1).copied();
            if fall == Some(b) {
                continue;
            }
            match *flow {
                Flow::Next => succ[b].extend(fall),
                Flow::Jump(jump) => succ[b].extend(block_at(jump)),
                Flow::Branch(branch) => {
                    succ[b].extend(block_at(branch));
                    succ[b].extend(fall);
                }
                Flow::Stop => {}
            }
        }
        Self { block_of, succ }
    }
}

/// The saves (bit k for the k-th, `entry` for none) that can reach the start of each block,
/// when the block `b` leaves only `last_save[b]` if it saves at all.
fn reach_blocks(graph: &BlockGraph, last_save: &[Option<u64>], record: u64) -> Vec<u64> {
    let mut reach = vec![0u64; graph.succ.len()];
    reach[0] = record;
    let mut modified = true;
    while modified {
        modified = false;
        for (index, succ) in graph.succ.iter().enumerate() {
            let output = last_save[index].unwrap_or(reach[index]);
            for &item in succ {
                let visited = reach[item];
                reach[item] |= output;
                modified |= reach[item] != visited;
            }
        }
    }
    reach
}

/// For each restore of the parked `slot` (VGPR, lane), the saves that can reach it: `None`
/// for the program's entry, where the lane holds nothing. Gives up (`None`) on a lane saved
/// too often for the sets to be bit masks.
fn reaching_saves(
    parks: &[Option<Park>],
    graph: &BlockGraph,
    slot: (u8, u32),
) -> Option<Vec<(usize, Vec<Option<usize>>)>> {
    let here = |number: usize| parks[number].filter(|park| (park.1, park.3) == slot);
    let saves: Vec<usize> = (0..parks.len())
        .filter(|&index| here(index).is_some_and(|value| value.0))
        .collect();
    if saves.len() >= 63 {
        return None;
    }
    let mut last_save: Vec<Option<u64>> = vec![None; graph.succ.len()];
    for (index, &save) in saves.iter().enumerate() {
        last_save[graph.block_of[save]] = Some(1 << index);
    }
    let reach = reach_blocks(graph, &last_save, 1 << saves.len());
    let restores = (0..parks.len()).filter(|&index| here(index).is_some_and(|value| !value.0));
    Some(
        restores
            .map(|restore| {
                let b = graph.block_of[restore];
                let mut earlier = saves
                    .iter()
                    .enumerate()
                    .filter(|&(_, &save)| graph.block_of[save] == b && save < restore);
                let bit_pattern = earlier.next_back().map_or(reach[b], |(k, _)| 1 << k);
                let definitions = (0..=saves.len()).filter(|index| bit_pattern >> index & 1 != 0);
                (
                    restore,
                    definitions
                        .map(|definition| saves.get(definition).copied())
                        .collect(),
                )
            })
            .collect(),
    )
}

fn root_of(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

/// The pairs of every candidate lane pair (VGPR, lower lane), none sharing a site with an
/// earlier one.
fn site_webs(
    candidates: &[(u8, u32)],
    parks: &[Option<Park>],
    partner: &dyn Fn(usize) -> Option<usize>,
    graph: &BlockGraph,
) -> Vec<WebPair> {
    let mut webs: Vec<WebPair> = Vec::new();
    for &option in candidates {
        let claimed: Vec<usize> = webs.iter().flat_map(WebPair::sites).collect();
        let renewed = site_pairs(parks, partner, graph, option)
            .into_iter()
            .filter(|web| !web.sites().any(|item| claimed.contains(&item)));
        webs.extend(renewed);
    }
    webs
}

/// Whether each restore pair (first, second) reads exactly the saves that go with the saves
/// its first restore reads: `reaching` gives the saves each restore can see.
fn restores_read_their_pair(
    restores: &[(usize, usize)],
    reaching: &[(usize, Vec<Option<usize>>)],
    partner: &dyn Fn(usize) -> Option<usize>,
) -> bool {
    let reads = |number: usize| -> Vec<Option<usize>> {
        let mut saves = reaching
            .iter()
            .find(|this_reaching| this_reaching.0 == number)
            .map_or_else(Vec::new, |this_reaching| this_reaching.1.clone());
        saves.sort_unstable();
        saves
    };
    restores.iter().all(|&(first, second)| {
        let mut expected: Vec<Option<usize>> = reads(first)
            .iter()
            .map(|item| item.and_then(partner))
            .collect();
        expected.sort_unstable();
        expected == reads(second)
    })
}

/// The pairs (see [`WebPair`]) parked in the lanes `lane` and `lane + 1` of a VGPR that
/// `unspill` can move as one 64-bit register though the lanes hold other scalars at other
/// places. Sites are joined into webs: a save with the save of the next lane that goes with it
/// (`partner`), a restore likewise, and a save with every restore it can reach. A web is a
/// pair when every one of its sites has its partner in it, the saves match the restores one
/// to one, each restore pair reads exactly the saves of one save pair, and no path reaches a
/// restore without a save. Then nothing else reads what the web saves and the web reads
/// nothing else's, so it can have registers of its own.
fn site_pairs(
    parks: &[Option<Park>],
    partner: &dyn Fn(usize) -> Option<usize>,
    graph: &BlockGraph,
    (register, lane): (u8, u32),
) -> Vec<WebPair> {
    let in_lane = |number: usize, this_number: u32| {
        parks[number].is_some_and(|park| park.1 == register && park.3 == this_number)
    };
    let sites: Vec<usize> = (0..parks.len())
        .filter(|&index| in_lane(index, lane) || in_lane(index, lane + 1))
        .collect();
    let location = |number: usize| sites.binary_search(&number).expect("a site of the lanes");
    let is_save = |number: usize| parks[number].is_some_and(|park| park.0);
    let mut parent: Vec<usize> = (0..sites.len()).collect();
    let mut broken = vec![false; sites.len()];
    let join = |parent: &mut [usize], number: usize, this_number: usize| {
        let (left, right) = (
            root_of(parent, location(number)),
            root_of(parent, location(this_number)),
        );
        parent[left] = right;
    };
    let mut partners = Vec::new();
    for &site in sites.iter().filter(|&&site| in_lane(site, lane)) {
        match partner(site) {
            Some(j) => {
                join(&mut parent, site, j);
                partners.push(j);
            }
            None => broken[location(site)] = true,
        }
    }
    for &site in sites
        .iter()
        .filter(|&&site| in_lane(site, lane + 1) && !partners.contains(&site))
    {
        broken[location(site)] = true;
    }
    let mut reaching: Vec<(usize, Vec<Option<usize>>)> = Vec::new();
    for item in [lane, lane + 1] {
        let Some(located) = reaching_saves(parks, graph, (register, item)) else {
            return Vec::new();
        };
        reaching.extend(located);
    }
    for (r, definitions) in &reaching {
        for definition in definitions {
            match definition {
                Some(this_definition) => join(&mut parent, *r, *this_definition),
                None => broken[location(*r)] = true,
            }
        }
    }
    let mut components: Vec<usize> = (0..sites.len())
        .map(|index| root_of(&mut parent, index))
        .collect();
    components.sort_unstable();
    components.dedup();
    let mut webs = Vec::new();
    for component in components {
        let members: Vec<usize> = sites
            .iter()
            .copied()
            .filter(|&site| root_of(&mut parent, location(site)) == component)
            .collect();
        if members.iter().any(|&member| broken[location(member)]) {
            continue;
        }
        let (saves, restores): (Vec<usize>, Vec<usize>) = members
            .iter()
            .copied()
            .filter(|&member| in_lane(member, lane))
            .partition(|&member| is_save(member));
        let (upper_saves, upper_restores): (Vec<usize>, Vec<usize>) = members
            .iter()
            .copied()
            .filter(|&member| in_lane(member, lane + 1))
            .partition(|&member| is_save(member));
        if saves.is_empty()
            || restores.is_empty()
            || saves.len() != upper_saves.len()
            || restores.len() != upper_restores.len()
        {
            continue;
        }
        let pairs = |sites: &[usize]| -> Vec<(usize, usize)> {
            sites
                .iter()
                .filter_map(|&site| Some((site, partner(site)?)))
                .collect()
        };
        let restores = pairs(&restores);
        if restores_read_their_pair(&restores, &reaching, partner) {
            webs.push(WebPair {
                saves: pairs(&saves),
                restores,
                code: 0,
            });
        }
    }
    webs
}

/// Rename register reads and writes after changing edges in a reducible graph.
fn rename(mut blocks: Vec<Block>, wave64: bool, vgprs: u16) -> Program {
    let order = reverse_postorder(&blocks);
    let (live_in, live_out) = liveness(&blocks, &order);
    let mut values = 0u32;
    let mut new_value = || {
        values += 1;
        Value(values - 1)
    };
    let mut inputs = Vec::new();
    let mut outs: Vec<Vec<(Reg, Value)>> = vec![Vec::new(); blocks.len()];
    let mut current = [NONE; REGS];
    for &item in &order {
        current.fill(NONE);
        let block = &mut blocks[item];
        for register in members(&live_in[item]) {
            current[index(register)] = match block.preds[..] {
                [] => {
                    let this_value = new_value();
                    inputs.push((register, this_value));
                    this_value
                }
                // A single predecessor comes earlier in reverse postorder.
                [p] => lookup(&outs[p], register),
                _ => {
                    let value = new_value();
                    block.phis.push(Phi {
                        reg: register,
                        value,
                        args: Vec::new(),
                    });
                    value
                }
            };
        }
        for instruction in &mut block.insts {
            for (register, v) in &mut instruction.reads {
                *v = current[index(*register)];
                debug_assert_ne!(
                    *v, NONE,
                    "{register:?} read at {:#x}",
                    instruction.machine.offset
                );
            }
            for (register, v) in &mut instruction.writes {
                *v = new_value();
                current[index(*register)] = *v;
            }
        }
        outs[item] = members(&live_out[item])
            .map(|register| (register, current[index(register)]))
            .collect();
    }
    for block in &mut blocks {
        for phi in &mut block.phis {
            phi.args = block
                .preds
                .iter()
                .map(|&predicate| lookup(&outs[predicate], phi.reg))
                .collect();
            debug_assert!(!phi.args.contains(&NONE), "{phi:?}");
        }
    }
    remove_trivial_phis(&mut blocks, values);
    Program {
        wave64,
        vgprs,
        blocks,
        inputs,
    }
}

/// `p` with its blocks changed by `edit` (`crate::emit::sites`), in SSA form anew: `edit` sees
/// the blocks without phis, their instructions' registers as before (the values are
/// renamed afterwards) and may change instructions and exits; the predecessors are
/// recomputed.
pub(crate) fn rebuilt(
    program: &Program,
    edit: impl FnOnce(&mut Vec<Block>) -> Result<(), &'static str>,
) -> Result<Program, ShaderError> {
    let mut blocks = program.blocks.clone();
    for block in &mut blocks {
        block.phis.clear();
    }
    edit(&mut blocks).map_err(|error| ShaderError::Unsupported {
        offset: 0,
        what: error,
    })?;
    link(&mut blocks);
    split_irreducible(&mut blocks)?;
    Ok(rename(blocks, program.wave64, program.vgprs))
}

/// The IR instruction of `machine`, as [`build`] makes it (values unset); `None` if the IR
/// drops it.
pub(crate) fn inst_of(
    machine: Instruction,
    wave64: bool,
    vgprs: u16,
) -> Result<Option<Inst>, ShaderError> {
    let lanes = 1 + u8::from(wave64);
    let name = machine.name().ok_or(ShaderError::Unsupported {
        offset: machine.offset,
        what: "unknown opcode",
    })?;
    let fields = machine.fields(wave64);
    let Some((mut reads, writes)) = effects(&machine, &fields, name, lanes, vgprs)? else {
        return Ok(None);
    };
    for write in writes.iter().filter(|w| matches!(w, Reg::V(_))) {
        if !reads.contains(write) {
            reads.push(*write);
        }
    }
    let unset = |registers: Vec<Reg>| {
        registers
            .into_iter()
            .map(|register| (register, NONE))
            .collect()
    };
    Ok(Some(Inst {
        machine,
        fields,
        reads: unset(reads),
        writes: unset(writes),
    }))
}

/// Duplicate a join for each proven (predecessor, join, destination) edge.
/// The instructions still execute on that path and define fresh SSA values.
pub(crate) fn thread_edges(
    program: &Program,
    edges: &[(usize, usize, usize)],
) -> Result<Program, ShaderError> {
    let mut blocks = program.blocks.clone();
    for block in &mut blocks {
        block.phis.clear();
    }
    for &(predicate, join, destination) in edges {
        let mut duplicate = blocks[join].clone();
        duplicate.exit = Exit::Jump(destination);
        let target = blocks.len();
        match &mut blocks[predicate].exit {
            Exit::Jump(jump) => *jump = target,
            Exit::Branch {
                taken: claimed,
                not_taken,
            } => {
                if *claimed == join {
                    *claimed = target;
                }
                if *not_taken == join {
                    *not_taken = target;
                }
            }
            _ => unreachable!("threading an incoming edge"),
        }
        blocks.push(duplicate);
    }
    link(&mut blocks);
    split_irreducible(&mut blocks)?;
    Ok(rename(blocks, program.wave64, program.vgprs))
}

/// The program without its early-outs: an `s_cbranch_execz` to a block that
/// only ends the program (`if (!inBounds) return;`, the outermost branch of
/// most compute programs) is left out, so the lanes that would have left
/// walk the body with EXEC clear. The body is then code every lane runs,
/// which a console wave run as two host waves needs for the barriers of its
/// exchanges and LDS accesses.
/// Vector instructions and every effect are masked by EXEC, as on the
/// console. Scalar code is not: the console takes the branch when no lane of
/// the wave is left and then runs none of the body, while here such a wave
/// would walk the body's scalar loads and loops on whatever its registers
/// hold. So the branch instruction stays where it was, as the last of a
/// block that only goes on ([`left`]): the lowering asks there whether the
/// wave has a lane left, and a wave that has none loads and stores nothing
/// behind it and leaves every loop at its next test ([`ways`]). A branch
/// whose region that cannot be done for is not left out ([`unfit`]).
/// A program too long for the branch to reach its end has the other form of the same
/// early-out: `s_cbranch_execnz` over a far jump to that end ([`early_out_continuation`]).
/// That one has no mark: the instruction goes, as it did before the marks.
/// `None` if the program has no such branch.
pub(crate) fn without_early_outs(program: &Program) -> Option<Program> {
    let which = (0..program.blocks.len())
        .filter_map(|index| Some((index, early_out_continuation(program, index)?)))
        .collect();
    strip(program, which)
}

pub(crate) fn reconverge_entry_barrier(program: &Program) -> Option<Program> {
    let record = program.blocks.first()?;
    let Exit::Branch {
        taken: claimed,
        not_taken,
    } = record.exit
    else {
        return None;
    };
    let lock_guard = record.insts.last()?;
    if lock_guard.name() != "s_cbranch_execz" || !record.preds.is_empty() {
        return None;
    }
    if program.blocks[claimed]
        .phis
        .iter()
        .any(|phi| phi.reg == Reg::Scc)
    {
        return None;
    }
    let mut barriers = program.blocks.iter().enumerate().flat_map(|(block, code)| {
        code.insts
            .iter()
            .enumerate()
            .filter(|(_, instruction)| instruction.name() == "s_barrier")
            .map(move |(index, _)| (block, index))
    });
    let (site, index) = barriers.next()?;
    if barriers.next().is_some() || site == 0 || site == claimed {
        return None;
    }
    let writes_exec = |instruction: &Inst| {
        instruction
            .writes
            .iter()
            .any(|w| matches!(w.0, Reg::S(c) if c == EXEC || c == EXEC + 1))
    };
    let mut prefix = vec![not_taken];
    let mut visited = crate::det::HashSet::default();
    while let Some(block) = prefix.pop() {
        if block == claimed {
            return None;
        }
        if !visited.insert(block) {
            continue;
        }
        let code = &program.blocks[block];
        let before_barrier = if block == site {
            &code.insts[..index]
        } else {
            &code.insts[..]
        };
        if before_barrier.iter().any(writes_exec) {
            return None;
        }
        if block != site {
            let successors = code.exit.successors();
            if successors.is_empty() || successors.iter().any(|&following| following <= block) {
                return None;
            }
            prefix.extend(successors);
        }
    }
    let entered_elsewhere = visited.iter().any(|&block| {
        program.blocks[block].preds.iter().any(|&predicate| {
            predicate != 0 && (!visited.contains(&predicate) || predicate == site)
        })
    });
    if !visited.contains(&site) || entered_elsewhere {
        return None;
    }
    let mut blocks = program.blocks.clone();
    let meeting = blocks.len();
    let tail = blocks[site].insts.split_off(index + 1);
    let barrier = blocks[site].insts.pop()?;
    let tail_offset = tail
        .first()
        .map_or(barrier.machine.offset + 4, |instruction| {
            instruction.machine.offset
        });
    let old_exit = blocks[site].exit;
    blocks[0].exit = Exit::Branch {
        taken: meeting,
        not_taken,
    };
    blocks[site].exit = Exit::Jump(meeting);
    blocks.push(Block {
        offset: barrier.machine.offset,
        preds: Vec::new(),
        phis: Vec::new(),
        insts: vec![barrier, lock_guard.clone()],
        exit: Exit::Branch {
            taken: claimed,
            not_taken: meeting + 1,
        },
    });
    blocks.push(Block {
        offset: tail_offset,
        preds: Vec::new(),
        phis: Vec::new(),
        insts: tail,
        exit: old_exit,
    });
    for block in &mut blocks {
        block.phis.clear();
    }
    link(&mut blocks);
    Some(rename(blocks, program.wave64, program.vgprs))
}
/// `p` with the branches closing the blocks of `which` left out (each with the block it
/// goes on to): an `s_cbranch_execz` keeps its instruction as the mark of where a wave would
/// have left ([`left`]); the other branch (an `s_cbranch_execnz` over a far jump, see
/// [`early_out_continuation`]) has no mark and goes. Branches that turn out [`unfit`] are
/// put back, until none is. `None` if no branch is left out.
fn strip(program: &Program, mut which: Vec<(usize, usize)>) -> Option<Program> {
    loop {
        if which.is_empty() {
            return None;
        }
        let mut blocks = program.blocks.clone();
        for &(item, following) in &which {
            leave_out(program, &mut blocks, item, following);
        }
        for block in &mut blocks {
            block.phis.clear();
        }
        link(&mut blocks);
        split_irreducible(&mut blocks).ok()?;
        let stripped = rename(blocks, program.wave64, program.vgprs);
        if !gone_on() {
            return Some(stripped);
        }
        let bad = unfit(&stripped);
        if bad.is_empty() {
            return Some(stripped);
        }
        let mark = |number: usize| {
            program.blocks[number]
                .insts
                .last()
                .map(|instruction| instruction.machine.offset)
        };
        let earlier = which.len();
        which.retain(|&(item, _)| mark(item).is_none_or(|value| !bad.contains(&value)));
        if which.len() == earlier {
            return None;
        }
    }
}

/// Leaves out the branch that closes block `b` of `p`: the block goes on to `next`. The
/// instruction goes, unless it is a mark ([`is_mark`]) of a program that keeps them
/// ([`gone_on`]; without the repair it always went). The far jump of an `s_cbranch_execnz`
/// early-out that no one reaches now is emptied, for its values are the program's before.
fn leave_out(program: &Program, blocks: &mut [Block], number: usize, following: usize) {
    blocks[number].exit = Exit::Jump(following);
    if !gone_on() || !is_mark(program, number) {
        blocks[number].insts.pop();
    }
    if let Exit::Branch {
        taken: claimed,
        not_taken,
    } = program.blocks[number].exit
        && following == claimed
        && program.blocks[not_taken].preds == [number]
    {
        blocks[not_taken].insts.clear();
        blocks[not_taken].exit = Exit::End;
    }
}

/// Whether the stripped forms of the program being translated keep the branches they leave
/// out as marks and keep a wave with no lane left there from the region behind them: for the
/// programs `emit::by_hash::STRIPPED_GONE` names ([`with_gone`]). The stripped forms of other
/// programs leave such a wave to walk the region like any other (its scalar loads and loops on
/// whatever its registers hold).
pub(crate) fn gone_on() -> bool {
    GONE.get()
}

thread_local! {
    /// See [`gone_on`].
    static GONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

thread_local! {
    /// See [`stall_guard_off`].
    static STALL_GUARD_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// See [`note_still_wide`].
    static STILL_WIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether [`without_skips`] leaves out the cautious half of its stall guard (the skips kept
/// in front of a region that reads lanes and has any loop): for a console wave64 compute
/// program that the guard leaves at 64 lanes on a host of 32-lane waves, which refuses its
/// pipeline, so the program would not run at all ([`without_stall_guard`]). A skip in front
/// of a loop that provably never ends for a wave with no lane is kept either way.
pub(crate) fn stall_guard_off() -> bool {
    STALL_GUARD_OFF.get()
}

/// Runs `f` with [`stall_guard_off`]; says whether the program was still left at 64 lanes
/// ([`note_still_wide`]).
pub(crate) fn without_stall_guard<R>(callback: impl FnOnce() -> R) -> (R, bool) {
    with_translation_setting(&STALL_GUARD_OFF, true, || {
        with_translation_setting(&STILL_WIDE, false, || (callback(), STILL_WIDE.get()))
    })
}

/// The program translated under [`without_stall_guard`] is left at 64 lanes all the same.
pub(crate) fn note_still_wide() {
    STILL_WIDE.set(true);
}

/// Runs `f` with [`gone_on`] for the program being translated on this thread.
pub(crate) fn with_gone<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&GONE, enabled, callback)
}

/// Whether [`without_skips`] leaves out the cautious half of its stall guard for the program
/// being translated when [`gone_on`] is also active (`emit::by_hash::LOOPS_OPEN`).
pub(crate) fn loops_open() -> bool {
    LOOPS_OPEN.get()
}

thread_local! {
    static LOOPS_OPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with [`loops_open`] for the program being translated on this thread.
pub(crate) fn with_loops_open<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&LOOPS_OPEN, enabled, callback)
}

/// The natural loops of a reducible graph: per header, the blocks of its loop (the header,
/// and every block that reaches one of its back edges without passing it).
fn loops(blocks: &[Block]) -> Vec<(usize, Vec<bool>)> {
    let block_count = blocks.len();
    let order = reverse_postorder(blocks);
    let mut index = vec![usize::MAX; block_count];
    for (this_index, &b) in order.iter().enumerate() {
        index[b] = this_index;
    }
    let mut output: Vec<(usize, Vec<bool>)> = Vec::new();
    for &item in &order {
        for this_item in blocks[item].exit.successors() {
            if index[this_item] > index[item] {
                continue;
            }
            let k = match output
                .iter()
                .position(|this_output| this_output.0 == this_item)
            {
                Some(k) => k,
                None => {
                    let mut content = vec![false; block_count];
                    content[this_item] = true;
                    output.push((this_item, content));
                    output.len() - 1
                }
            };
            let content = &mut output[k].1;
            let mut stack = vec![item];
            while let Some(x) = stack.pop() {
                if content[x] || index[x] == usize::MAX {
                    continue;
                }
                content[x] = true;
                stack.extend(blocks[x].preds.iter().copied());
            }
        }
    }
    output
}

/// The way out of a loop for a lane that has no part in it: see [`ways`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Way {
    /// The successor to take.
    pub to: usize,
    /// The header of the innermost loop around the block.
    pub header: usize,
    /// The branch tests a lane mask and this is not the way of a lane outside the mask:
    /// the only way out of the loop lies behind code for lanes in the mask (a loop kept
    /// going while "no lane has found its end", whose exit test comes after the body).
    pub against: bool,
}

/// Per block closed by a conditional branch inside a loop: the successor a lane takes that
/// was out of EXEC at a branch a stripped form left out ([`left`]), whatever the branch
/// tests - so that it leaves every loop of the region at the loop's next test, having run
/// none of its body twice. Distances count blocks along edges that go on (a back edge
/// never leads out):
/// - a test of a lane mask (`execz`, `vccz`, ...): the way of a lane outside the mask, if
///   that leads out of the loop; the other one if only that does ([`Way::against`]);
/// - any other test (a scalar's; SCC of a mask operation): the way from which the loop's
///   end is nearer.
///
/// `None` where neither way leads out without a back edge or both are as long (the lane
/// may take either: it does nothing on the way), or the block is in no loop.
pub(crate) fn ways(program: &Program) -> Vec<Option<Way>> {
    let block_count = program.blocks.len();
    let everything = loops(&program.blocks);
    let order = reverse_postorder(&program.blocks);
    let mut index = vec![usize::MAX; block_count];
    for (this_index, &b) in order.iter().enumerate() {
        index[b] = this_index;
    }
    let size = |l: &(usize, Vec<bool>)| l.1.iter().filter(|&&item| item).count();
    // per block: its innermost loop
    let nested: Vec<Option<usize>> = (0..block_count)
        .map(|this_index| {
            (0..everything.len())
                .filter(|&item| everything[item].1[this_index])
                .min_by_key(|&item| size(&everything[item]))
        })
        .collect();
    const NEVER: usize = usize::MAX;
    let mut output = vec![None; block_count];
    for (this_index, (header, content)) in everything.iter().enumerate() {
        // blocks to the nearest block outside the loop, along edges that go on
        let mut far = vec![NEVER; block_count];
        let step = |far: &[usize], origin: usize, destination: usize| {
            if !content[destination] {
                0
            } else if index[destination] <= index[origin] {
                NEVER
            } else {
                far[destination]
            }
        };
        for &item in order
            .iter()
            .rev()
            .filter(|&&this_order| content[this_order])
        {
            let nearest = program.blocks[item]
                .exit
                .successors()
                .into_iter()
                .map(|this_item| step(&far, item, this_item))
                .min();
            far[item] = nearest.map_or(NEVER, |this_nearest| this_nearest.saturating_add(1));
        }
        for item in (0..block_count).filter(|&item| nested[item] == Some(this_index)) {
            let Exit::Branch {
                taken: claimed,
                not_taken,
            } = program.blocks[item].exit
            else {
                continue;
            };
            let (t, f) = (step(&far, item, claimed), step(&far, item, not_taken));
            let way = |destination: usize, against: bool| {
                Some(Way {
                    to: destination,
                    header: *header,
                    against,
                })
            };
            // the way of a lane that is in no mask
            let masked = match program.blocks[item].insts.last().map(Inst::name) {
                Some("s_cbranch_execz" | "s_cbranch_vccz") => Some((claimed, t, not_taken, f)),
                Some("s_cbranch_execnz" | "s_cbranch_vccnz") => Some((not_taken, f, claimed, t)),
                _ => None,
            };
            output[item] = match masked {
                Some((owned, d, _, _)) if d != NEVER => way(owned, false),
                Some((_, _, another, d)) if d != NEVER => way(another, true),
                Some(_) => None,
                None => match t.cmp(&f) {
                    Ordering::Less => way(claimed, false),
                    Ordering::Greater => way(not_taken, false),
                    Ordering::Equal => None,
                },
            };
        }
    }
    output
}

/// The branches a stripped form left out ([`left`], by the offset of the instruction) that
/// must stay branches after all:
/// - one whose region is not all behind it (some block of the region is reached by a way
///   that does not pass the branch: the answer to "has the wave a lane left" taken at the
///   branch would not be known there);
/// - one whose region holds a loop a wave with no lane left could go round ([`ways`] sends
///   it out of the region's loops at conditional branches; a way round a loop that passes
///   none of those would be walked to the iteration limit).
fn unfit(program: &Program) -> Vec<usize> {
    let block_count = program.blocks.len();
    let sites = left(program);
    if sites.is_empty() {
        return Vec::new();
    }
    let order = reverse_postorder(&program.blocks);
    let mut index = vec![usize::MAX; block_count];
    for (this_index, &b) in order.iter().enumerate() {
        index[b] = this_index;
    }
    let idom = idoms(&program.blocks, &order, &index);
    let ways = ways(program);
    let mut bad = Vec::new();
    for site in &sites {
        let behind = (0..block_count)
            .filter(|&this_index| site.region[this_index])
            .all(|mut this_index| {
                loop {
                    if this_index == site.block {
                        return true;
                    }
                    if idom[this_index] == this_index || idom[this_index] == usize::MAX {
                        return false;
                    }
                    this_index = idom[this_index];
                }
            });
        // the ways a wave with no lane left may go, inside the region: no cycle
        let following = |x: usize| -> Vec<usize> {
            let everything = match ways[x] {
                Some(way) if site.region[way.header] => Successors::one(way.to),
                _ => program.blocks[x].exit.successors(),
            };
            everything
                .into_iter()
                .filter(|&this_everything| site.region[this_everything])
                .collect()
        };
        // (0 new, 1 on the stack, 2 done)
        let mut current_state = vec![0u8; block_count];
        let mut round = false;
        for begin in (0..block_count).filter(|&this_index| site.region[this_index]) {
            if current_state[begin] != 0 {
                continue;
            }
            let mut stack = vec![(begin, 0usize)];
            current_state[begin] = 1;
            while let Some(top) = stack.last_mut() {
                let (x, k) = *top;
                top.1 += 1;
                match following(x).get(k) {
                    Some(&t) if current_state[t] == 1 => round = true,
                    Some(&t) if current_state[t] == 0 => {
                        current_state[t] = 1;
                        stack.push((t, 0));
                    }
                    Some(_) => {}
                    None => {
                        current_state[x] = 2;
                        stack.pop();
                    }
                }
            }
        }
        if (!behind || round)
            && let Some(mark) = program.blocks[site.block].insts.last()
        {
            bad.push(mark.machine.offset);
        }
    }
    bad
}

/// Whether block `b` ends in a branch a stripped form that leaves it out keeps as the mark
/// of where a wave would have left ([`left`]): `s_cbranch_execz` (the console takes it when
/// no lane is left) or `s_cbranch_execnz` over a far jump to the end (it takes that one when
/// a lane is left, and the jump goes to the end otherwise).
fn is_mark(program: &Program, number: usize) -> bool {
    program.blocks[number]
        .insts
        .last()
        .is_some_and(|i| matches!(i.name(), "s_cbranch_execz" | "s_cbranch_execnz"))
}

/// Whether block `b` only ends the program.
fn ends_program(program: &Program, number: usize) -> bool {
    program.blocks[number].exit == Exit::End
        && program.blocks[number].insts.iter().all(|i| {
            matches!(i.fields, crate::gfx10::Fields::Sopp { .. })
                && matches!(
                    i.name(),
                    "s_nop"
                        | "s_waitcnt"
                        | "s_waitcnt_depctr"
                        | "s_wait_idle"
                        | "s_clause"
                        | "s_inst_prefetch"
                        | "s_endpgm"
                        | "s_code_end"
                )
        })
}

/// Whether block `b` is the far jump of a console branch whose target is too far for the
/// branch's 16-bit offset (`s_getpc_b64`, an address added to it, `s_setpc_b64`) to a block
/// that only ends the program. Code that does any work on the way stays what it is.
fn far_jump_to_end(p: &Program, number: usize) -> bool {
    let block = &p.blocks[number];
    matches!(block.exit, Exit::Jump(target) if ends_program(p, target))
        && block.insts.iter().all(|i| {
            matches!(
                i.name(),
                "s_getpc_b64" | "s_add_u32" | "s_addc_u32" | "s_setpc_b64"
            )
        })
}

/// Where the lanes that stay go when block `b` ends in an early-out: `s_cbranch_execz` to a
/// block that only ends the program, or `s_cbranch_execnz` whose other way is a far jump to
/// such a block (a program too long for the branch to reach its end). The branch is then
/// left out and the code goes on there. The far jump form follows upstream commit
/// 077f9da (Bruno Magalhães).
fn early_out_continuation(program: &Program, number: usize) -> Option<usize> {
    let Exit::Branch {
        taken: claimed,
        not_taken,
    } = program.blocks[number].exit
    else {
        return None;
    };
    match program.blocks[number].insts.last()?.name() {
        "s_cbranch_execz" if ends_program(program, claimed) => Some(not_taken),
        "s_cbranch_execnz" if far_jump_to_end(program, not_taken) => Some(claimed),
        _ => None,
    }
}

/// As [`without_early_outs`], and also without the branches that only skip a
/// region when no lane is left for it: an `s_cbranch_execz` whose target is
/// where the skipped code ends up anyway (`if (c) { ... }` with nothing
/// else leaving the region). Every lane then walks the region with EXEC
/// clear for those that would have skipped it, and LDS accesses and
/// exchanges inside it are in code every lane runs.
/// The console takes such a branch only when no lane of the wave is left,
/// and then its scalar code does not run: a branch is kept if the code
/// after it could see that (a scalar register or SCC that the region
/// changes and the join merges with the value from before; EXEC aside,
/// which is empty either way). What the region itself would do on such a
/// wave's registers is kept from happening as for the early-outs: the
/// instruction stays as the mark ([`left`]). `None` if nothing changes.
///
/// `deep` looks closer at what the code after the branch can see. A scalar the region moves
/// away and back (the compiler parks scalars in VGPR lanes around a branch and takes them
/// back before the join, `unspill`) is the value it copies, and so is a scalar phi whose
/// arguments all come to one value (a join of branches that left it alone); a join nothing
/// reads shows no one the difference (a restore of EXEC that the next one overwrites reads
/// nothing); and the join may have other ways in (an inner branch that ends together with an
/// outer one).
/// That leaves out most of the skips of the title's large lighting programs, whose bodies
/// are then code every lane runs.
pub(crate) fn without_skips(p: &Program, deep: bool) -> Option<Program> {
    let block_count = p.blocks.len();
    // Scalars moved from register to register (a scalar the compiler parked in a VGPR lane
    // comes back by such a move, `unspill`) are the value they copy.
    let mut duplicate: HashMap<Value, Value> = Default::default();
    // Values something reads, directly or through joins. A scalar operation none of whose
    // results is read reads nothing either (the compiler restores EXEC from a saved mask
    // and overwrites it at once where two branches end together).
    let mut alive: crate::det::HashSet<Value> = Default::default();
    let idle = |inst: &Inst, alive: &crate::det::HashSet<Value>| {
        let name = inst.name();
        matches!(inst.fields, crate::gfx10::Fields::Sop { .. })
            && !(name.starts_with("s_setpc")
                || name.starts_with("s_swappc")
                || name.starts_with("s_call")
                || name.starts_with("s_rfe")
                || name.starts_with("s_movrel")
                || name.starts_with("s_subvector"))
            && inst.writes.iter().all(|write| !alive.contains(&write.1))
    };
    for block in &p.blocks {
        for inst in &block.insts {
            if matches!(inst.name(), "s_mov_b32" | "s_mov_b64")
                && inst.reads.len() == inst.writes.len()
                && inst
                    .reads
                    .iter()
                    .chain(&inst.writes)
                    .all(|r| matches!(r.0, Reg::S(_)))
            {
                duplicate.extend(
                    inst.writes
                        .iter()
                        .zip(&inst.reads)
                        .map(|(write, this_read)| (write.1, this_read.1)),
                );
            }
        }
    }
    let mut modified = true;
    while modified {
        modified = false;
        for block in &p.blocks {
            for instruction in &block.insts {
                if !idle(instruction, &alive) {
                    for this_read in &instruction.reads {
                        modified |= alive.insert(this_read.1);
                    }
                }
            }
            for phi in &block.phis {
                if alive.contains(&phi.value) {
                    for &argument in &phi.args {
                        modified |= alive.insert(argument);
                    }
                }
            }
        }
    }
    if deep {
        copy_through_phis(p, &mut duplicate);
    }
    let root = |this_value: Value| {
        if deep {
            follow(&duplicate, this_value)
        } else {
            this_value
        }
    };
    // Water mosaic fix (`water_shading:CS_TransmissionVolumetrics_Tiled`):
    // keep `s_cbranch_execz` skips whose skipped region contains a loop that never ends
    // when EXEC is empty (otherwise the watchdog aborts the tile and leaves dark 8x8
    // mosaic slabs on the water surface, Issue #24).
    let stalls = |number: usize, target: usize, first: usize, inside: &[bool]| -> bool {
        use crate::det::HashSet;
        use std::collections::{BTreeMap, BTreeSet};
        type Facts = (BTreeSet<Value>, BTreeMap<Value, bool>);
        type State = (usize, usize, Facts);
        let exec = |r: &(Reg, Value)| matches!(r.0, Reg::S(c) if c == EXEC || c == EXEC + 1);
        let empty_mask = |instruction: &Inst, known_facts: &Facts, low: u8| {
            let mut dwords = instruction
                .reads
                .iter()
                .filter(|r| matches!(r.0, Reg::S(c) if c == low || c == low + 1))
                .peekable();
            dwords.peek().is_some() && dwords.all(|dword| known_facts.0.contains(&dword.1))
        };
        let Some(branch) = p.blocks[number].insts.last() else {
            return false;
        };
        let mut known_facts: Facts = Default::default();
        known_facts.0.extend(
            branch
                .reads
                .iter()
                .filter(|this_read| exec(this_read))
                .map(|this_read| this_read.1),
        );
        if known_facts.0.is_empty() {
            return false;
        }
        let step = |(x, origin, mut known_facts): State| -> (bool, Vec<State>) {
            let block = &p.blocks[x];
            let location = block
                .preds
                .iter()
                .position(|&predicate| predicate == origin);
            let merged: Vec<(Value, bool, Option<bool>)> = block
                .phis
                .iter()
                .map(
                    |phi| match location.and_then(|location| phi.args.get(location)) {
                        Some(a) => (
                            phi.value,
                            known_facts.0.contains(a),
                            known_facts.1.get(a).copied(),
                        ),
                        None => (phi.value, false, None),
                    },
                )
                .collect();
            let set =
                |known_facts: &mut Facts, this_value: Value, empty: bool, scc: Option<bool>| {
                    if empty {
                        known_facts.0.insert(this_value);
                    } else {
                        known_facts.0.remove(&this_value);
                    }
                    match scc {
                        Some(this_scc) => {
                            known_facts.1.insert(this_value, this_scc);
                        }
                        None => {
                            known_facts.1.remove(&this_value);
                        }
                    }
                };
            for (v, empty, scc) in merged {
                set(&mut known_facts, v, empty, scc);
            }
            for instruction in &block.insts {
                let name = instruction.name();
                let none = empty_mask(instruction, &known_facts, EXEC);
                let mut empty = vec![false; instruction.writes.len()];
                let mut scc = None;
                if matches!(name, "s_mov_b32" | "s_mov_b64")
                    && instruction.reads.len() == instruction.writes.len()
                    && instruction
                        .reads
                        .iter()
                        .chain(&instruction.writes)
                        .all(|r| matches!(r.0, Reg::S(_)))
                {
                    for (e, this_read) in empty.iter_mut().zip(&instruction.reads) {
                        *e = known_facts.0.contains(&this_read.1);
                    }
                } else if none && name.contains("saveexec") {
                    let narrows =
                        name.starts_with("s_and_saveexec") || name.starts_with("s_andn1_saveexec");
                    for (e, write) in empty.iter_mut().zip(&instruction.writes) {
                        *e = match write.0 {
                            Reg::S(_) if exec(write) => narrows,
                            Reg::S(_) => true,
                            _ => false,
                        };
                    }
                    scc = narrows.then_some(false);
                } else if none && name.starts_with("v_cmp") {
                    empty.fill(true);
                }
                for (e, write) in empty.into_iter().zip(&instruction.writes) {
                    set(
                        &mut known_facts,
                        write.1,
                        e,
                        if write.0 == Reg::Scc { scc } else { None },
                    );
                }
            }
            let enabled = |this_number: usize, known_facts: Facts| {
                (this_number != target && inside[this_number]).then_some((
                    this_number,
                    x,
                    known_facts,
                ))
            };
            match block.exit {
                Exit::Jump(jump) => (true, enabled(jump, known_facts).into_iter().collect()),
                Exit::Branch {
                    taken: claimed,
                    not_taken,
                } => {
                    let decided = block.insts.last().and_then(|latest| match latest.name() {
                        "s_cbranch_execz" => {
                            empty_mask(latest, &known_facts, EXEC).then_some(claimed)
                        }
                        "s_cbranch_execnz" => {
                            empty_mask(latest, &known_facts, EXEC).then_some(not_taken)
                        }
                        "s_cbranch_vccz" => {
                            empty_mask(latest, &known_facts, VCC).then_some(claimed)
                        }
                        "s_cbranch_vccnz" => {
                            empty_mask(latest, &known_facts, VCC).then_some(not_taken)
                        }
                        name @ ("s_cbranch_scc0" | "s_cbranch_scc1") => latest
                            .read(Reg::Scc)
                            .and_then(|this_last| known_facts.1.get(&this_last))
                            .map(|&item| {
                                if item == (name == "s_cbranch_scc1") {
                                    claimed
                                } else {
                                    not_taken
                                }
                            }),
                        _ => None,
                    });
                    match decided {
                        Some(this_decided) => (
                            true,
                            enabled(this_decided, known_facts).into_iter().collect(),
                        ),
                        None => (
                            false,
                            enabled(claimed, known_facts.clone())
                                .into_iter()
                                .chain(enabled(not_taken, known_facts))
                                .collect(),
                        ),
                    }
                }
                Exit::End | Exit::Indirect => (false, Vec::new()),
            }
        };
        let decided_cycle = |begin: State| -> bool {
            let mut visited: HashSet<State> = HashSet::default();
            let mut workload = vec![begin];
            let mut allowance = 20_000u32;
            while let Some(begin) = workload.pop() {
                if !visited.insert(begin.clone()) {
                    continue;
                }
                let mut chain = vec![begin.clone()];
                let mut location = begin;
                loop {
                    allowance -= 1;
                    if allowance == 0 {
                        return false;
                    }
                    let (decided, following) = step(location);
                    if !decided {
                        workload.extend(following);
                        break;
                    }
                    let Some(following) = following.into_iter().next() else {
                        break;
                    };
                    if chain.contains(&following) {
                        return true;
                    }
                    if !visited.insert(following.clone()) {
                        break;
                    }
                    chain.push(following.clone());
                    location = following;
                }
            }
            false
        };
        let any_cycle = |begin: State| -> bool {
            let mut visiting = HashSet::default();
            let mut finished = HashSet::default();
            let mut workload = vec![(false, begin)];
            let mut allowance = 20_000u32;
            while let Some((leaving, current_state)) = workload.pop() {
                if leaving {
                    visiting.remove(&current_state);
                    finished.insert(current_state);
                    continue;
                }
                if finished.contains(&current_state) {
                    continue;
                }
                if allowance == 0 || !visiting.insert(current_state.clone()) {
                    return true;
                }
                allowance -= 1;
                let (_, following) = step(current_state.clone());
                workload.push((true, current_state));
                workload.extend(
                    following
                        .into_iter()
                        .map(|this_following| (false, this_following)),
                );
            }
            false
        };
        let lane_read = |instruction: &Inst| {
            instruction.name().starts_with("v_readfirstlane")
                || instruction.name().starts_with("v_readlane")
        };
        // The values a lane read of the region reaches: through any instruction or join that
        // reads one, and, once a scalar or memory store takes one, through every scalar load
        // of the region (the store may be read back). (`R14 ab8ba75` C3 stall-guard precision.)
        let mut steered: HashSet<Value> = HashSet::default();
        let mut loads_too = false;
        let mut modified = true;
        while modified {
            modified = false;
            for index in (0..block_count).filter(|&index| inside[index]) {
                let block = &p.blocks[index];
                for phi in &block.phis {
                    if phi.args.iter().any(|argument| steered.contains(argument)) {
                        modified |= steered.insert(phi.value);
                    }
                }
                for inst in &block.insts {
                    let name = inst.name();
                    let reached = lane_read(inst)
                        || inst
                            .reads
                            .iter()
                            .any(|this_read| steered.contains(&this_read.1))
                        || loads_too
                            && (name.starts_with("s_load") || name.starts_with("s_buffer_load"));
                    if !reached {
                        continue;
                    }
                    if inst.writes.is_empty() && !matches!(inst.fields, Fields::Sopp { .. }) {
                        modified |= !loads_too;
                        loads_too = true;
                    }
                    for write in &inst.writes {
                        modified |= steered.insert(write.1);
                    }
                }
            }
        }
        let lanes_steer = (0..block_count).filter(|&index| inside[index]).any(|x| {
            matches!(p.blocks[x].exit, Exit::Branch { .. } | Exit::Indirect)
                && p.blocks[x].insts.last().is_some_and(|latest| {
                    latest
                        .reads
                        .iter()
                        .any(|this_read| steered.contains(&this_read.1))
                })
        });
        let begin: State = (first, number, known_facts);
        decided_cycle(begin.clone())
            || !stall_guard_off() && !(gone_on() && loops_open()) && lanes_steer && any_cycle(begin)
    };
    // The region a skip of `b` to `target` leaves out, if it is a pure skip.
    let skipped = |number: usize, target: usize, first: usize| -> Option<Vec<bool>> {
        let mut inside = vec![false; block_count];
        let mut stack = vec![first];
        while let Some(x) = stack.pop() {
            if x == target || inside[x] {
                continue;
            }
            if x == number {
                return None; // a loop back to the branch
            }
            inside[x] = true;
            match p.blocks[x].exit {
                Exit::End | Exit::Indirect => return None,
                exit => stack.extend(exit.successors()),
            }
        }
        // entered only through the branch
        for index in (0..block_count).filter(|&index| inside[index]) {
            if p.blocks[index]
                .preds
                .iter()
                .any(|&predicate| predicate != number && !inside[predicate])
            {
                return None;
            }
        }
        // the join sees no scalar the region changed
        let join = &p.blocks[target];
        for phi in &join.phis {
            let scalar = match phi.reg {
                Reg::S(c) => c != 126 && c != 127,
                Reg::Scc => true,
                Reg::V(_) => false,
            };
            // (a join nothing reads shows no one the difference)
            if !scalar || deep && !alive.contains(&phi.value) {
                continue;
            }
            let earlier: Vec<Value> = join
                .preds
                .iter()
                .zip(&phi.args)
                .filter(|(predicate, _)| **predicate == number)
                .map(|(_, argument)| root(*argument))
                .collect();
            let within = join
                .preds
                .iter()
                .zip(&phi.args)
                .filter(|(predicate, _)| inside[**predicate])
                .map(|(_, argument)| root(*argument));
            if within
                .into_iter()
                .any(|this_within| !earlier.contains(&this_within))
            {
                return None;
            }
        }
        // Other ways into the join than the branch and the region (an inner branch that ends
        // together with an outer one) change nothing in that: the lanes that would have
        // skipped arrive from the region instead, with the same scalars.
        if !deep
            && join
                .preds
                .iter()
                .any(|&predicate| predicate != number && !inside[predicate])
        {
            return None;
        }
        if stalls(number, target, first, &inside) {
            return None;
        }
        Some(inside)
    };
    let which = (0..block_count)
        .filter_map(|index| {
            let Exit::Branch {
                taken: claimed,
                not_taken,
            } = p.blocks[index].exit
            else {
                return None;
            };
            let skip = || {
                p.blocks[index]
                    .insts
                    .last()
                    .is_some_and(|instruction| instruction.name() == "s_cbranch_execz")
                    && skipped(index, claimed, not_taken).is_some()
            };
            let following =
                early_out_continuation(p, index).or_else(|| skip().then_some(not_taken))?;
            Some((index, following))
        })
        .collect();
    strip(p, which)
}

/// An `s_cbranch_execz` that [`without_early_outs`] or [`without_skips`] left out: the
/// instruction is still the last of its block, which now only goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Left {
    /// The block the branch closed.
    pub block: usize,
    /// The blocks the console runs only when some lane of the wave is left at the branch:
    /// what is reachable from the block without passing the branch's target.
    pub region: Vec<bool>,
    /// The branch went to the end of the program (an early-out); else to where the region
    /// ends up anyway (a skip).
    pub ends: bool,
    /// The block the branch went to.
    pub to: Option<usize>,
}

/// The branches a stripped form of the program left out ([`Left`]), in block order. A block
/// that ends in `s_cbranch_execz` and only goes on is such a branch: [`build`] gives every
/// conditional branch two ways out. So is one that ends in `s_cbranch_execnz` over a far
/// jump: its target is where a wave with a lane left goes on, and the far jump takes a wave
/// with no lane left to the program's end.
pub(crate) fn left(program: &Program) -> Vec<Left> {
    let block_count = program.blocks.len();
    let mut output = Vec::new();
    for (index, block) in program.blocks.iter().enumerate() {
        let (Exit::Jump(first), Some(latest)) = (block.exit, block.insts.last()) else {
            continue;
        };
        let mark = latest.name();
        if mark != "s_cbranch_execz" && mark != "s_cbranch_execnz" {
            continue;
        }
        let following = latest.machine.offset as i64 + 4 * latest.machine.words.len() as i64;
        let target = following + 4 * i64::from(latest.machine.words[0] as u16 as i16);
        if mark == "s_cbranch_execnz" {
            // The branch's target is the block the stripped block only goes on to; from
            // there the program runs to its end. The far jump (the other way) is not in
            // the program any more.
            if program.blocks[first].offset as i64 != target {
                continue;
            }
            let mut reachable = vec![false; block_count];
            let mut stack = vec![first];
            while let Some(x) = stack.pop() {
                if reachable[x] {
                    continue;
                }
                reachable[x] = true;
                if ends_program(program, x) {
                    continue;
                }
                stack.extend(program.blocks[x].exit.successors());
            }
            let destination = (0..block_count)
                .find(|&this_index| reachable[this_index] && ends_program(program, this_index));
            // The end blocks are where the branch's other way goes, not code behind it.
            for this_index in 0..block_count {
                if ends_program(program, this_index) {
                    reachable[this_index] = false;
                }
            }
            output.push(Left {
                block: index,
                region: reachable,
                ends: true,
                to: destination,
            });
            continue;
        }
        let at_target = |x: usize| program.blocks[x].offset as i64 == target;
        let mut region = vec![false; block_count];
        let mut stack = vec![first];
        while let Some(x) = stack.pop() {
            if at_target(x) || region[x] {
                continue;
            }
            region[x] = true;
            stack.extend(program.blocks[x].exit.successors());
        }
        let ends = (0..block_count)
            .any(|this_index| at_target(this_index) && ends_program(program, this_index));
        let destination = (0..block_count).find(|&this_index| at_target(this_index));
        output.push(Left {
            block: index,
            region,
            ends,
            to: destination,
        });
    }
    output
}

/// The value `v` is a copy of, followed to the end of `copy`'s chains.
fn follow(duplicate: &HashMap<Value, Value>, mut value: Value) -> Value {
    while let Some(&c) = duplicate.get(&value) {
        value = c;
    }
    value
}

/// The one value every argument of the scalar `phi` comes to (the phi's own value left
/// aside, as a loop's back edge brings it), if there is one.
fn single_source(duplicate: &HashMap<Value, Value>, phi: &Phi) -> Option<Value> {
    let mut none = None;
    for item in phi
        .args
        .iter()
        .map(|&argument| follow(duplicate, argument))
        .filter(|&item| item != phi.value)
    {
        if *none.get_or_insert(item) != item {
            return None;
        }
    }
    none
}

/// Adds to `copy` the scalar phis that pass one value through (a join of branches none of
/// which changed it, one after the other, as the console's compiler leaves them): such a phi
/// is a copy of that value. A phi that merges a real change is not. Repeats until no phi is
/// added, for a phi may pass through the ones before it. Upstream commit 077f9da
/// (Bruno Magalhães).
fn copy_through_phis(program: &Program, duplicate: &mut HashMap<Value, Value>) {
    let mut added = true;
    while added {
        added = false;
        for phi in program.blocks.iter().flat_map(|block| &block.phis) {
            if duplicate.contains_key(&phi.value) || !matches!(phi.reg, Reg::S(_) | Reg::Scc) {
                continue;
            }
            if let Some(single) = single_source(duplicate, phi) {
                duplicate.insert(phi.value, single);
                added = true;
            }
        }
    }
}

/// Placeholder before renaming.
pub(crate) const NONE: Value = Value(u32::MAX);
/// Scalar codes 0-255 (from [`PARKED`] up: parked scalars), SCC, VGPRs 0-255.
const REGS: usize = 256 + 1 + 256;
type RegSet = [u64; REGS.div_ceil(64)];

fn index(register: Reg) -> usize {
    match register {
        Reg::S(c) => usize::from(c),
        Reg::Scc => 256,
        Reg::V(r) => 257 + usize::from(r),
    }
}

fn reg_at(number: usize) -> Reg {
    match number {
        0..256 => Reg::S(number as u8),
        256 => Reg::Scc,
        _ => Reg::V((number - 257) as u8),
    }
}

fn insert(register_set: &mut RegSet, register: Reg) {
    let index_result = index(register);
    register_set[index_result / 64] |= 1 << (index_result % 64);
}

fn contains(register_set: &RegSet, register: Reg) -> bool {
    let index_result = index(register);
    register_set[index_result / 64] >> (index_result % 64) & 1 != 0
}

/// In [`Reg`] order, which is also index order. Ported from slatefield's
/// sparse register-set walk in the IR pass: most blocks use only a
/// handful of the 513 possible registers.
fn members(register_set: &RegSet) -> impl Iterator<Item = Reg> + '_ {
    let (mut data_word, mut bit_pattern) = (0, register_set[0]);
    iter::from_fn(move || {
        loop {
            if bit_pattern != 0 {
                let location = data_word * 64 + bit_pattern.trailing_zeros() as usize;
                bit_pattern &= bit_pattern - 1;
                return (location < REGS).then(|| reg_at(location));
            }
            data_word += 1;
            bit_pattern = *register_set.get(data_word)?;
        }
    })
}

#[cfg(test)]
#[test]
fn sparse_members_match_a_full_scan_in_register_order() {
    let verify = |register_set: RegSet| {
        let scan = (0..REGS)
            .filter(|&index| (register_set[index / 64] >> (index % 64)) & 1 != 0)
            .map(reg_at);
        assert!(members(&register_set).eq(scan));
    };
    verify([0; REGS.div_ceil(64)]);
    verify([u64::MAX; REGS.div_ceil(64)]); // Includes padding in the final word.
    let mut spread = [0; REGS.div_ceil(64)];
    for item in [0, 63, 64, 255, 256, 257, 319, 320, REGS - 1] {
        insert(&mut spread, reg_at(item));
        verify(spread);
    }
}

/// `outs` is sorted by register, and holds every register live out.
fn lookup(outs: &[(Reg, Value)], register: Reg) -> Value {
    outs.binary_search_by_key(&register, |&(r, _)| r)
        .map_or(NONE, |value| outs[value].1)
}

pub(crate) fn reverse_postorder(blocks: &[Block]) -> Vec<usize> {
    let mut visited = vec![false; blocks.len()];
    let mut post = Vec::with_capacity(blocks.len());
    let mut stack = vec![(0, 0)];
    visited[0] = true;
    while let Some(top) = stack.last_mut() {
        let (b, i) = *top;
        top.1 += 1;
        match blocks[b].exit.successors().get(i) {
            Some(&s) if !visited[s] => {
                visited[s] = true;
                stack.push((s, 0));
            }
            Some(_) => {}
            None => {
                post.push(b);
                stack.pop();
            }
        }
    }
    post.reverse();
    post
}

/// Recomputes every block's predecessors from the exits.
fn link(blocks: &mut [Block]) {
    for block in blocks.iter_mut() {
        block.preds.clear();
    }
    for index in 0..blocks.len() {
        for item in blocks[index].exit.successors() {
            blocks[item].preds.push(index);
        }
    }
}

/// An edge to an earlier block in reverse postorder whose target does not
/// dominate its source, if any: there the control flow is irreducible.
/// `index` is each block's position in `order`.
pub(crate) fn irreducible_edge(
    blocks: &[Block],
    order: &[usize],
    index: &[usize],
) -> Option<(usize, usize)> {
    let &record = order.first()?;
    let idom = idoms(blocks, order, index);
    for &item in order {
        for this_item in blocks[item].exit.successors() {
            if index[this_item] > index[item] {
                continue;
            }
            let mut d = item;
            while d != this_item && d != record {
                d = idom[d];
            }
            if d != this_item {
                return Some((item, this_item));
            }
        }
    }
    None
}

/// Each block's immediate dominator (the entry's is itself, unreachable
/// blocks' `usize::MAX`); `order` is reverse postorder, `index` each
/// block's position in it.
pub(crate) fn idoms(blocks: &[Block], order: &[usize], index: &[usize]) -> Vec<usize> {
    let mut idom = vec![usize::MAX; blocks.len()];
    let Some(&record) = order.first() else {
        return idom;
    };
    idom[record] = record;
    let intersect = |idom: &[usize], mut number: usize, mut this_number: usize| {
        while number != this_number {
            while index[number] > index[this_number] {
                number = idom[number];
            }
            while index[this_number] > index[number] {
                this_number = idom[this_number];
            }
        }
        number
    };
    let mut modified = true;
    while modified {
        modified = false;
        for &item in &order[1..] {
            let mut maximum = usize::MAX;
            for &predicate in blocks[item]
                .preds
                .iter()
                .filter(|&&predicate| idom[predicate] != usize::MAX)
            {
                maximum = if maximum == usize::MAX {
                    predicate
                } else {
                    intersect(&idom, predicate, maximum)
                };
            }
            if idom[item] != maximum {
                idom[item] = maximum;
                modified = true;
            }
        }
    }
    idom
}

/// Node splitting, before SSA. While a loop is entered at several blocks
/// (a compiler-rotated loop whose peeled first test jumps into its body),
/// the entry first in reverse postorder stays the header, and another
/// entry's outside predecessors move to a copy of everything that entry
/// reaches in the loop before the header. The copies run the same
/// instructions, so behaviour is unchanged.
fn split_irreducible(blocks: &mut Vec<Block>) -> Result<(), ShaderError> {
    let limit = 4 * blocks.len() + 64;
    loop {
        let order = reverse_postorder(blocks);
        let mut index = vec![usize::MAX; blocks.len()];
        for (this_index, &b) in order.iter().enumerate() {
            index[b] = this_index;
        }
        let Some((origin, _)) = irreducible_edge(blocks, &order, &index) else {
            return Ok(());
        };
        let located = multi_entry_loop(blocks, &vec![true; blocks.len()]);
        let Some((region, mut entries)) = located.filter(|_| blocks.len() < limit) else {
            return Err(ShaderError::Unsupported {
                offset: blocks[origin].offset,
                what: "irreducible control flow",
            });
        };
        entries.sort_by_key(|&entry| index[entry]);
        let (header, record) = (entries[0], entries[1]);

        // What `entry` reaches in the loop before the header, and its copies.
        let mut duplicate = vec![usize::MAX; blocks.len()];
        let mut copied = Vec::new();
        let mut stack = vec![record];
        while let Some(b) = stack.pop() {
            if duplicate[b] != usize::MAX {
                continue;
            }
            duplicate[b] = blocks.len() + copied.len();
            copied.push(b);
            for item in blocks[b].exit.successors() {
                if region[item] && item != header {
                    stack.push(item);
                }
            }
        }
        let retarget = |exit: &mut Exit, destination: &dyn Fn(usize) -> usize| match exit {
            Exit::Jump(jump) => *jump = destination(*jump),
            Exit::Branch {
                taken: claimed,
                not_taken,
            } => {
                *claimed = destination(*claimed);
                *not_taken = destination(*not_taken);
            }
            Exit::End | Exit::Indirect => {}
        };
        for &item in &copied {
            let mut block = blocks[item].clone();
            retarget(&mut block.exit, &|s| {
                if duplicate[s] == usize::MAX {
                    s
                } else {
                    duplicate[s]
                }
            });
            blocks.push(block);
        }
        let outside: Vec<usize> = blocks[record]
            .preds
            .iter()
            .copied()
            .filter(|&predicate| !region[predicate])
            .collect();
        for item in outside {
            retarget(&mut blocks[item].exit, &|s| {
                if s == record { duplicate[record] } else { s }
            });
        }
        link(blocks);
    }
}

/// A loop among the `inside` blocks entered at more than one block, with
/// its entries. Loops nested in a single-entry loop are searched with its
/// header removed, so one is found whenever the control flow is irreducible.
fn multi_entry_loop(blocks: &[Block], inside: &[bool]) -> Option<(Vec<bool>, Vec<usize>)> {
    let reach = |origin: usize, forward: bool| {
        let mut visited = vec![false; blocks.len()];
        let mut stack = vec![origin];
        while let Some(second) = stack.pop() {
            let succs = blocks[second].exit.successors();
            let following: &[usize] = if forward {
                &succs
            } else {
                &blocks[second].preds
            };
            for &item in following {
                if inside[item] && !visited[item] {
                    visited[item] = true;
                    stack.push(item);
                }
            }
        }
        visited
    };
    let mut finished = vec![false; blocks.len()];
    for index in (0..blocks.len()).filter(|&index| inside[index]) {
        if finished[index] {
            continue;
        }
        // Blocks on a cycle through `v`; `v` itself only if there is one.
        let (ahead, behind) = (reach(index, true), reach(index, false));
        let region: Vec<bool> = ahead
            .iter()
            .zip(&behind)
            .map(|(left, right)| left & right)
            .collect();
        if !region[index] {
            continue;
        }
        let members = (0..blocks.len()).filter(|&this_index| region[this_index]);
        for member in members.clone() {
            finished[member] = true;
        }
        let entries: Vec<usize> = members
            .filter(|&member| {
                blocks[member]
                    .preds
                    .iter()
                    .any(|&predicate| !region[predicate])
            })
            .collect();
        match entries[..] {
            [] => {}
            [header] => {
                let mut nested = region;
                nested[header] = false;
                if let Some(located) = multi_entry_loop(blocks, &nested) {
                    return Some(located);
                }
            }
            _ => return Some((region, entries)),
        }
    }
    None
}

/// Registers live into and out of each block.
fn liveness(blocks: &[Block], order: &[usize]) -> (Vec<RegSet>, Vec<RegSet>) {
    let empty = [0; REGS.div_ceil(64)];
    let mut uses = vec![empty; blocks.len()];
    let mut definitions = vec![empty; blocks.len()];
    for (index, block) in blocks.iter().enumerate() {
        for instruction in &block.insts {
            for &(register, _) in &instruction.reads {
                if !contains(&definitions[index], register) {
                    insert(&mut uses[index], register);
                }
            }
            for &(register, _) in &instruction.writes {
                insert(&mut definitions[index], register);
            }
        }
    }
    let mut live_in = vec![empty; blocks.len()];
    let mut live_out = vec![empty; blocks.len()];
    let mut modified = true;
    while modified {
        modified = false;
        for &item in order.iter().rev() {
            let mut output = empty;
            for this_item in blocks[item].exit.successors() {
                for (o, i) in output.iter_mut().zip(&live_in[this_item]) {
                    *o |= i;
                }
            }
            let mut inn = empty;
            for index in 0..inn.len() {
                inn[index] = uses[item][index] | output[index] & !definitions[item][index];
            }
            if inn != live_in[item] || output != live_out[item] {
                (live_in[item], live_out[item]) = (inn, output);
                modified = true;
            }
        }
    }
    (live_in, live_out)
}

/// Phis are placed for every live register at every join; those whose
/// arguments are all one value (or the phi itself) are replaced by it.
fn remove_trivial_phis(blocks: &mut [Block], values: u32) {
    let mut replaced: Vec<Value> = (0..values).map(Value).collect();
    let find = |replaced: &[Value], mut this_value: Value| {
        while replaced[this_value.0 as usize] != this_value {
            this_value = replaced[this_value.0 as usize];
        }
        this_value
    };
    let mut modified = true;
    while modified {
        modified = false;
        for block in blocks.iter_mut() {
            block.phis.retain(|phi| {
                let mut only = None;
                for &argument in &phi.args {
                    let find_result = find(&replaced, argument);
                    if find_result == phi.value || Some(find_result) == only {
                        continue;
                    }
                    if only.is_some() {
                        return true;
                    }
                    only = Some(find_result);
                }
                let Some(this_only) = only else { return true };
                replaced[phi.value.0 as usize] = this_only;
                modified = true;
                false
            });
        }
    }
    for block in blocks {
        for phi in &mut block.phis {
            for argument in &mut phi.args {
                *argument = find(&replaced, *argument);
            }
        }
        for instruction in &mut block.insts {
            for (_, v) in &mut instruction.reads {
                *v = find(&replaced, *v);
            }
        }
    }
}

/// Scheduling hints, performance counters and tracing: no effect on results.
const DROPPED: &[&str] = &[
    "s_nop",
    "s_waitcnt",
    "s_waitcnt_vscnt",
    "s_waitcnt_vmcnt",
    "s_waitcnt_expcnt",
    "s_waitcnt_lgkmcnt",
    "s_waitcnt_depctr",
    "s_wait_idle",
    "s_inst_prefetch",
    "s_clause",
    "s_setprio",
    "s_sleep",
    "s_ttracedata",
    "s_ttracedata_imm",
    "s_incperflevel",
    "s_decperflevel",
    "v_nop",
    "v_pipeflush",
    "v_clrexcp",
];

/// Registers read, registers written.
type Effects = (Vec<Reg>, Vec<Reg>);

/// The registers `inst` of `p` reads as operands: its reads without the old
/// value of a VGPR it only writes.
pub(crate) fn operand_reads(program: &Program, instruction: &Inst) -> Vec<Reg> {
    let lanes = 1 + u8::from(program.wave64);
    if let Some(s) = Synthetic::of(&instruction.machine) {
        return s.operand_reads(lanes);
    }
    effects(
        &instruction.machine,
        &instruction.fields,
        instruction.name(),
        lanes,
        program.vgprs,
    )
    .ok()
    .flatten()
    .map_or_else(Vec::new, |value| value.0)
}

/// Whether a VALU opcode preserves part of its old destination VGPR
/// (accumulator ops, `v_fma_mix{lo,hi}_f16`, or 16-bit/8-bit scalar-result
/// ops that keep untouched bits of the destination register).
pub(crate) fn keeps_dst_bits(name: &str) -> bool {
    if matches!(
        name,
        "v_fmac_f32"
            | "v_fmac_legacy_f32"
            | "v_mac_f32"
            | "v_mac_legacy_f32"
            | "v_fmac_f16"
            | "v_mac_f16"
            | "v_pk_fmac_f16"
            | "v_dot2c_f32_f16"
            | "v_dot4c_i32_i8"
    ) {
        return true;
    }
    if name.starts_with("v_cmp") || name.starts_with("v_pk_") || name.starts_with("v_cvt_pk") {
        return false;
    }
    if name.contains("mixlo") || name.contains("mixhi") {
        return true;
    }
    name.split('_')
        .find(|t| {
            t.len() > 1
                && t[1..].chars().all(|character| character.is_ascii_digit())
                && matches!(&t[..1], "f" | "i" | "u" | "b")
        })
        .is_some_and(|value| value.ends_with("16") || value.ends_with('8'))
}

/// Registers an instruction reads and writes, one per dword, or `None` if
/// the IR drops it.
fn effects(
    instruction: &Instruction,
    fields: &Fields,
    name: &'static str,
    lanes: u8,
    vgprs: u16,
) -> Result<Option<Effects>, ShaderError> {
    if DROPPED.contains(&name) {
        return Ok(None);
    }
    let unsupported = || ShaderError::Unsupported {
        offset: instruction.offset,
        what: name,
    };
    let bit_mask = |code: u8| (0..lanes).map(move |index| Reg::S(code + index));
    let (mut r, mut w) = (Vec::new(), Vec::new());
    // `build` writes parked codes only into the scalar ALU moves `unspill` makes.
    let allow_parked = matches!(fields, Fields::Sop { .. });
    let regs = |operand: &Operand, registers: &mut Vec<Reg>| {
        add_regs(operand, lanes, allow_parked, registers).map_err(|_| ShaderError::Isa {
            offset: instruction.offset,
            reason: "register range out of bounds",
        })
    };
    let vector = !matches!(
        fields,
        Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. }
    );
    match fields {
        Fields::Sop {
            dst: target,
            src: source,
            ..
        } => {
            if name.starts_with("s_movrel")
                || name.starts_with("s_subvector_loop")
                || matches!(name, "s_call_b64" | "s_rfe_b64")
            {
                return Err(unsupported());
            }
            for item in source {
                regs(item, &mut r)?;
            }
            if let Some(this_target) = target {
                regs(this_target, &mut w)?;
                // These change (or may keep) the destination's old value.
                if name.starts_with("s_bitset")
                    || name.starts_with("s_cmov")
                    || matches!(name, "s_addk_i32" | "s_mulk_i32")
                {
                    regs(this_target, &mut r)?;
                }
            }
            if matches!(name, "s_addc_u32" | "s_subb_u32" | "s_cmovk_i32")
                || name.starts_with("s_cselect_")
                || name.starts_with("s_cmov_")
            {
                r.push(Reg::Scc);
            }
            if name.contains("saveexec") || name.contains("wrexec") {
                r.extend(bit_mask(EXEC));
                w.extend(bit_mask(EXEC));
            }
            if writes_scc(instruction.encoding, name) {
                w.push(Reg::Scc);
            }
        }
        Fields::Sopp { .. } => match name {
            "s_cbranch_scc0" | "s_cbranch_scc1" => r.push(Reg::Scc),
            "s_cbranch_vccz" | "s_cbranch_vccnz" => r.extend(bit_mask(VCC)),
            "s_cbranch_execz" | "s_cbranch_execnz" => r.extend(bit_mask(EXEC)),
            "s_sendmsg" | "s_sendmsghalt" => r.push(Reg::S(M0)),
            "s_endpgm"
            | "s_endpgm_saved"
            | "s_endpgm_ordered_ps_done"
            | "s_code_end"
            | "s_branch"
            | "s_barrier"
            | "s_icache_inv"
            | "s_wakeup"
            | "s_round_mode"
            | "s_denorm_mode" => {}
            _ => return Err(unsupported()),
        },
        Fields::Smem {
            data: payload,
            base,
            soffset,
            ..
        } => match name {
            "s_memtime" | "s_memrealtime" | "s_get_waveid_in_workgroup" => {
                regs(payload.as_ref().ok_or_else(unsupported)?, &mut w)?;
            }
            "s_gl1_inv" | "s_dcache_inv" | "s_dcache_wb" => {}
            _ if name.contains("_load_") || name.contains("_store_") => {
                regs(base, &mut r)?;
                regs(soffset, &mut r)?;
                let payload = payload.as_ref().ok_or_else(unsupported)?;
                regs(
                    payload,
                    if name.contains("_load_") {
                        &mut w
                    } else {
                        &mut r
                    },
                )?;
            }
            _ => return Err(unsupported()),
        },
        Fields::Valu(valu) => {
            let (source_indexed, target_indexed) = match name {
                "v_movrels_b32" => (true, false),
                "v_movreld_b32" => (false, true),
                "v_movrelsd_b32" | "v_movrelsd_2_b32" | "v_swaprel_b32" => (true, true),
                _ => (false, false),
            };
            // v[reg + M0] for any M0 that stays inside the program's VGPRs.
            let indexed = |operand: &Operand, registers: &mut Vec<Reg>| match *operand {
                Operand::Vector { reg: register, .. } if u16::from(register) < vgprs => {
                    registers.extend((u16::from(register)..vgprs).map(|index| Reg::V(index as u8)));
                    Ok(())
                }
                _ => Err(ShaderError::Isa {
                    offset: instruction.offset,
                    reason: "relative VGPR base outside the program's VGPRs",
                }),
            };
            for (index, s) in valu.src.iter().enumerate() {
                if index == 0 && source_indexed {
                    indexed(s, &mut r)?;
                } else {
                    regs(s, &mut r)?;
                }
            }
            // GFX10 compares into EXEC write nothing else.
            if name.starts_with("v_cmpx") {
                w.extend(bit_mask(EXEC));
            } else if let Some(target) = &valu.dst {
                if target_indexed {
                    indexed(target, &mut w)?;
                } else {
                    regs(target, &mut w)?;
                }
            }
            if let Some(this_carry) = &valu.carry {
                regs(this_carry, &mut w)?;
            }
            match name {
                "v_swap_b32" => {
                    regs(&valu.src[0], &mut w)?;
                    if let Some(target) = &valu.dst {
                        regs(target, &mut r)?;
                    }
                }
                "v_swaprel_b32" => {
                    indexed(&valu.src[0], &mut w)?;
                    if let Some(target) = &valu.dst {
                        indexed(target, &mut r)?;
                    }
                }
                "v_div_fmas_f32" | "v_div_fmas_f64" => r.extend(bit_mask(VCC)),
                _ if keeps_dst_bits(name) => {
                    if let Some(target @ Operand::Vector { .. }) = &valu.dst {
                        regs(target, &mut r)?;
                    }
                }
                _ => {}
            }
            if name.starts_with("v_interp_") || source_indexed || target_indexed {
                r.push(Reg::S(M0));
            }
        }
        Fields::Vintrp {
            dst: target,
            src: source,
            ..
        } => {
            regs(source, &mut r)?;
            r.push(Reg::S(M0));
            regs(target, &mut w)?;
        }
        Fields::Ds {
            dst: target,
            addr: address,
            data: payload,
            gds,
            ..
        } => {
            for item in address.iter().chain(payload) {
                regs(item, &mut r)?;
            }
            if let Some(this_target) = target {
                regs(this_target, &mut w)?;
            }
            if *gds
                || name.starts_with("ds_gws")
                || name.contains("addtid")
                || matches!(name, "ds_ordered_count" | "ds_append" | "ds_consume")
            {
                r.push(Reg::S(M0));
            }
        }
        Fields::Buffer {
            data: payload,
            addr: address,
            rsrc,
            soffset,
            offen,
            idxen,
            lds,
            cache,
            ..
        } => {
            if *offen || *idxen {
                regs(address, &mut r)?;
            }
            regs(rsrc, &mut r)?;
            regs(soffset, &mut r)?;
            if *lds {
                r.push(Reg::S(M0));
            }
            if let Some(this_payload) = payload {
                if name.contains("_load_") {
                    if !lds {
                        regs(this_payload, &mut w)?;
                        if name.ends_with("_d16") || name.ends_with("_d16_hi") {
                            regs(this_payload, &mut r)?;
                        }
                    }
                } else if name.contains("_store_") {
                    regs(this_payload, &mut r)?;
                } else if name.contains("_atomic_") {
                    regs(this_payload, &mut r)?;
                    if cache.glc {
                        regs(&atomic_result(this_payload, name), &mut w)?;
                    }
                } else {
                    return Err(unsupported());
                }
            }
        }
        Fields::Image {
            data: payload,
            addr: address,
            rsrc,
            sampler,
            cache,
            ..
        } => {
            for item in address.iter().chain([rsrc]).chain(sampler) {
                regs(item, &mut r)?;
            }
            if name.contains("_store") {
                regs(payload, &mut r)?;
            } else if name.contains("_atomic_") {
                regs(payload, &mut r)?;
                if cache.glc {
                    regs(&atomic_result(payload, name), &mut w)?;
                }
            } else {
                regs(payload, &mut w)?;
            }
        }
        Fields::Flat {
            dst: target,
            addr: address,
            data: payload,
            saddr,
            ..
        } => {
            for item in [address, payload, saddr].into_iter().flatten() {
                regs(item, &mut r)?;
            }
            if let Some(this_target) = target {
                regs(this_target, &mut w)?;
            }
        }
        Fields::Exp { src: source, .. } => {
            for item in source.iter().flatten() {
                regs(item, &mut r)?;
            }
        }
    }
    if vector {
        r.extend(bit_mask(EXEC));
    }
    let mut visited = Vec::with_capacity(r.len());
    r.retain(|register| {
        let updated = !visited.contains(register);
        visited.push(*register);
        updated
    });
    Ok(Some((r, w)))
}

/// Scalar ALU opcodes that set SCC (carry, overflow, comparison, or "result
/// is not zero").
fn writes_scc(encoding: gfx10::Encoding, name: &str) -> bool {
    use gfx10::Encoding::*;
    match encoding {
        Sopc => true,
        Sopk => name.starts_with("s_cmpk_") || name == "s_addk_i32",
        _ => {
            let stem = name.split('_').nth(1).unwrap_or("");
            name.contains("saveexec")
                || name.contains("wrexec")
                || matches!(
                    stem,
                    "add"
                        | "sub"
                        | "addc"
                        | "subb"
                        | "min"
                        | "max"
                        | "and"
                        | "or"
                        | "xor"
                        | "andn2"
                        | "orn2"
                        | "nand"
                        | "nor"
                        | "xnor"
                        | "lshl"
                        | "lshr"
                        | "ashr"
                        | "bfe"
                        | "absdiff"
                        | "lshl1"
                        | "lshl2"
                        | "lshl3"
                        | "lshl4"
                        | "not"
                        | "wqm"
                        | "bcnt0"
                        | "bcnt1"
                        | "quadmask"
                        | "abs"
                )
        }
    }
}

/// What an atomic with `glc` returns: the old value (for compare-and-swap,
/// half the data operand).
fn atomic_result(operand: &Operand, name: &str) -> Operand {
    match *operand {
        Operand::Vector {
            reg: register,
            dwords,
        } if name.contains("cmpswap") => Operand::Vector {
            reg: register,
            dwords: dwords / 2,
        },
        operation => operation,
    }
}

/// Appends the register dwords an operand names; reading `vccz`, `execz`,
/// `scc` or `lds_direct` reads the register behind it. Scalar codes from
/// [`PARKED`] up name parked scalars only where `allow_parked` says so.
fn add_regs(
    operand: &Operand,
    lanes: u8,
    allow_parked: bool,
    registers: &mut Vec<Reg>,
) -> Result<(), ()> {
    match *operand {
        Operand::Scalar { code, .. } if code == gfx10::NULL => {}
        Operand::Scalar { code, dwords } => {
            let finish = u16::from(code) + u16::from(dwords);
            // A machine operand ends within the machine's codes, a parked
            // scalar (`unspill`) within those past them. An 8-bit VALU scalar
            // destination can encode a code past the machine's, which names
            // no register.
            let limit = match code {
                ..PARKED => 128,
                _ if allow_parked => 256,
                _ => return Err(()),
            };
            if finish > limit {
                return Err(());
            }
            registers.extend((u16::from(code)..finish).map(|index| Reg::S(index as u8)));
        }
        Operand::Vector {
            reg: register,
            dwords,
        } => {
            if u16::from(register) + u16::from(dwords) > 256 {
                return Err(());
            }
            registers.extend((0..dwords).map(|index| Reg::V(register + index)));
        }
        Operand::Const(251) => registers.extend((0..lanes).map(|index| Reg::S(VCC + index))),
        Operand::Const(252) => registers.extend((0..lanes).map(|index| Reg::S(EXEC + index))),
        Operand::Const(253) => registers.push(Reg::Scc),
        Operand::Const(254) => registers.push(Reg::S(M0)),
        Operand::Const(_) | Operand::Literal(_) | Operand::Attr { .. } => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests;
