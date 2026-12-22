//! Control-flow structurisation (decision 0003): the program as one lane
//! runs it, without EXEC.
//!
//! Lane masks (EXEC, compare and carry results, the SGPRs they are saved
//! in) become per-lane booleans ([`Bools`]). A branch on a wave-wide test of
//! a mask (`s_cbranch_execz`, `vccz`, SCC of a mask operation) becomes a
//! branch on the lane's own bit: compiled code only skips work that lanes
//! outside the mask would not change, or tests a value that is the same in
//! every lane, so either way each lane can decide alone. A path-sensitive
//! pass then proves, for each vector instruction, that EXEC holds in every
//! lane that reaches it; what it cannot prove stays as the instruction's
//! guard, a per-lane `if` around it.
//!
//! The control-flow graph keeps its shape and must be reducible (DXIL's
//! only requirement). Helper lanes of a pixel shader count as live: on PC
//! their side effects are dropped too, and what they compute is only read
//! through derivatives and quad reads.
//!
//! A pixel program's kill is the exception to "each lane can decide alone"
//! ([`live_quad_sources`]): the console clears the killed lanes from its live
//! mask, leaves when no lane of the wave is live, and otherwise goes on in
//! whole-quad mode (`s_wqm` of the live mask into EXEC), so a killed lane of a
//! quad that still has a live lane runs on and its quad reads its values. The
//! lane's condition for leaving is that no lane of its quad is live
//! ([`Atom::QuadLive`]), not that its own bit is clear.

use crate::det::HashMapWith;
use crate::det::HashSetWith;
use crate::det::{HashMap, HashSet};
use crate::ir;
use crate::with_translation_setting;
use std::cmp::Ordering;
use std::env;
use std::hash::{BuildHasherDefault, Hasher};
use std::mem;
use std::sync::OnceLock;

use crate::ShaderError;
use crate::gfx10::{Fields, NULL, Operand};
use crate::ir::{EXEC, Exit, Inst, Program, Reg, VCC, Value};

/// A per-lane boolean: a node of [`Bools`]. Equal functions are equal nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Bool(u32);

impl Bool {
    pub const FALSE: Bool = Bool(0);
    pub const TRUE: Bool = Bool(1);
}

/// What a variable of [`Bools`] stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Atom {
    /// The lane's bit of the compare or carry result in this VALU-written
    /// value, before EXEC masking.
    Lane(Value),
    /// An SCC value, the same in every lane.
    Uniform(Value),
    /// A lane mask joined at a block entry, by its low dword's phi.
    Phi(Value),
    /// `s_wqm` result: some lane of the quad is in the source mask.
    Quad(Value),
    /// Some lane of the quad has its bit of this mask value set: a pixel program's live
    /// mask after a kill, which `s_wqm` widens into EXEC ([`live_quad_sources`]). The
    /// branch that leaves where SCC of the kill says no lane is live is taken by the
    /// lanes of the quads without a live lane.
    QuadLive(Value),
    /// A mask the pass cannot see into (loaded, built from scalars, an
    /// EXEC write it does not follow): the lane's bit of the register pair
    /// as it is read where the mask is used, (low dword, high dword); in
    /// wave32 both are the one dword. Lanes 32-63 take theirs from the high
    /// dword, whichever instruction wrote it: the halves of a mask moved
    /// apart (two `s_mov_b32`, a parked pair restored as two scalars) are
    /// still the pair the use reads.
    Opaque(Value, Value),
    /// A constant mask other than all lanes or none.
    Constant(u64),
}

impl Atom {
    /// The values the atom's lane bit is read from: one, both dwords of an
    /// opaque mask, none for a constant.
    pub fn values(self) -> impl Iterator<Item = Value> {
        let (left, right) = match self {
            Atom::Lane(v) | Atom::Uniform(v) | Atom::Phi(v) | Atom::Quad(v) | Atom::QuadLive(v) => {
                (Some(v), None)
            }
            Atom::Opaque(low, high) => (Some(low), (high != low).then_some(high)),
            Atom::Constant(_) => (None, None),
        };
        left.into_iter().chain(right)
    }
}

/// Reduced ordered binary decision diagrams over [`Atom`]s.
#[derive(Debug, Clone)]
pub struct Bools {
    /// (variable, low, high); nodes 0 and 1 are the constants.
    nodes: Vec<(u32, Bool, Bool)>,
    unique: Vec<u32>,
    memo: Vec<[u32; 4]>,
    memo_stored: usize,
    atoms: Vec<Atom>,
    /// Reverse-postorder index of the block that defines each atom.
    born: Vec<usize>,
    ids: Map<Atom, u32>,
    /// Memo of forced literals per BDD node: `(start, len)` in `forced_pool` (`FORCED_NONE` = unsat).
    forced: Map<Bool, (u32, u32)>,
    forced_pool: Vec<(u32, bool)>,
    overflow: bool,
    node_limit: usize,
}

/// The tables below have small integer keys; SipHash dominated run time.
type Map<K, V> = HashMapWith<K, V, BuildHasherDefault<Fx>>;
type Set<K> = HashSetWith<K, BuildHasherDefault<Fx>>;

/// FxHash's multiply-rotate step.
#[derive(Default)]
struct Fx(u64);

impl Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }

    fn write(&mut self, raw_bytes: &[u8]) {
        for &byte in raw_bytes {
            self.write_u64(u64::from(byte));
        }
    }

    fn write_u32(&mut self, number: u32) {
        self.write_u64(u64::from(number));
    }

    fn write_u64(&mut self, number: u64) {
        self.0 = (self.0.rotate_left(5) ^ number).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn write_usize(&mut self, number: usize) {
        self.write_u64(number as u64);
    }
}

const TERMINAL: u32 = u32::MAX;
const MAX_NODES: usize = 1 << 21;
// A whole-program RT proof can need more nodes than translation after the walks are replaced.
const MAX_RT_NODES: usize = 1 << 25;
const RT_NODES_PER_BLOCK_PAIR: usize = 8;
const FORCED_NONE: (u32, u32) = (u32::MAX, 0);
const MAX_FORCED: usize = 1 << 24;
/// Case splits [`Bools::meet`] makes before it gives up.
const MAX_MEET: usize = 1 << 16;
/// Conditions [`Meets`] keeps; past that, they are searched anew.
const MAX_MEETS: usize = 1 << 18;

/// What [`Bools::meet`] found out about one [`Bools`], for its later calls:
/// the conditions no lane satisfies.
#[derive(Debug, Default)]
pub struct Meets {
    words: Vec<u32>,
    spans: Vec<(usize, usize)>,
    slots: Vec<(u32, u32)>,
}

impl Meets {
    fn len(&self) -> usize {
        self.spans.len()
    }

    fn hash(set: &[u32]) -> u64 {
        let mut h = Fx::default();
        h.write_usize(set.len());
        for &item in set {
            h.write_u32(item);
        }
        h.finish()
    }

    fn kept(&self, number: u32) -> &[u32] {
        let (begin, length) = self.spans[number as usize];
        &self.words[begin..begin + length]
    }

    fn slot(&self, set: &[u32], number: u64) -> Result<usize, usize> {
        let bit_mask = self.slots.len() - 1;
        let marker = (number >> 32) as u32;
        let mut location = number as usize & bit_mask;
        loop {
            let (t, n) = self.slots[location];
            if n == 0 {
                return Err(location);
            }
            if t == marker && self.kept(n - 1) == set {
                return Ok(location);
            }
            location = (location + 1) & bit_mask;
        }
    }

    fn contains(&self, set: &[u32]) -> bool {
        !self.slots.is_empty() && self.slot(set, Self::hash(set)).is_ok()
    }

    fn insert(&mut self, set: &[u32]) {
        if 2 * (self.spans.len() + 1) > self.slots.len() {
            self.grow();
        }
        let hash_result = Self::hash(set);
        if let Err(error) = self.slot(set, hash_result) {
            self.spans.push((self.words.len(), set.len()));
            self.words.extend_from_slice(set);
            self.slots[error] = ((hash_result >> 32) as u32, self.spans.len() as u32);
        }
    }

    fn grow(&mut self) {
        let slots = (2 * self.slots.len()).max(64);
        self.slots.clear();
        self.slots.resize(slots, (0, 0));
        for index in 0..self.spans.len() as u32 {
            let hash_result = Self::hash(self.kept(index));
            let mut location = hash_result as usize & (slots - 1);
            while self.slots[location].1 != 0 {
                location = (location + 1) & (slots - 1);
            }
            self.slots[location] = ((hash_result >> 32) as u32, index + 1);
        }
    }
}

const NODE_BITS: u32 = MAX_NODES.trailing_zeros();
const RT_NODE_BITS: u32 = MAX_RT_NODES.trailing_zeros();
const _: () = assert!(MAX_RT_NODES.is_power_of_two() && RT_NODE_BITS < 32);
const _: () = assert!(MAX_NODES.is_power_of_two() && NODE_BITS < 32);
const UNIQUE_MIN: usize = 1 << 8;

#[inline]
fn unique_hash<const NODE_BITS: u32>(number: u32, low: Bool, high: Bool) -> u64 {
    let k =
        u64::from(low.0) | u64::from(high.0) << NODE_BITS | u64::from(number) << (2 * NODE_BITS);
    let wrapping_mul_result = (k ^ k >> 33).wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    let wrapping_mul_result =
        (wrapping_mul_result ^ wrapping_mul_result >> 33).wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    wrapping_mul_result ^ wrapping_mul_result >> 33
}

#[inline]
fn unique_slot<const NODE_BITS: u32>(number: u64, b: Bool) -> u32 {
    ((number >> (32 + NODE_BITS)) as u32) << NODE_BITS | b.0
}

const MEMO_MIN: usize = 1 << 8;
const MEMO_MAX: usize = 1 << 20;

#[inline]
fn memo_slot(f: Bool, g: Bool, h: Bool, length: usize) -> usize {
    let x = (u64::from(f.0) | u64::from(g.0) << 32).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ u64::from(h.0).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    ((x ^ x >> 29) as usize) & (length - 1)
}

impl Bools {
    fn new() -> Self {
        Bools {
            nodes: vec![
                (TERMINAL, Bool::FALSE, Bool::FALSE),
                (TERMINAL, Bool::TRUE, Bool::TRUE),
            ],
            unique: vec![0; UNIQUE_MIN],
            memo: vec![[u32::MAX; 4]; MEMO_MIN],
            memo_stored: 0,
            atoms: Vec::new(),
            born: Vec::new(),
            ids: Map::default(),
            forced: Map::default(),
            forced_pool: Vec::new(),
            overflow: false,
            node_limit: MAX_NODES,
        }
    }

    fn clear(&mut self) {
        self.nodes.truncate(2);
        self.unique.fill(0);
        self.memo.fill([u32::MAX; 4]);
        self.memo_stored = 0;
        self.atoms.clear();
        self.born.clear();
        self.ids.clear();
        self.forced.clear();
        self.forced_pool.clear();
        self.overflow = false;
    }

    /// An empty table that has a variable for each atom of `self`, a later atom nearer
    /// the root (here, it is the other way round).
    fn reversed(&self) -> Self {
        let mut bools = Bools::new();
        bools.node_limit = self.node_limit;
        bools.atoms = self.atoms.iter().rev().copied().collect();
        bools.born = self.born.iter().rev().copied().collect();
        bools.ids = bools
            .atoms
            .iter()
            .enumerate()
            .map(|(index, &atom)| (atom, index as u32))
            .collect();
        bools
    }

    /// A table with the nodes and variables of `self`, without its memo of results.
    fn same_nodes(&self) -> Self {
        Bools {
            nodes: self.nodes.clone(),
            unique: self.unique.clone(),
            memo: vec![[u32::MAX; 4]; MEMO_MIN],
            memo_stored: 0,
            atoms: self.atoms.clone(),
            born: self.born.clone(),
            ids: self.ids.clone(),
            forced: Map::default(),
            forced_pool: Vec::new(),
            overflow: self.overflow,
            node_limit: self.node_limit,
        }
    }

    /// `x`, a node of `other`, as a node here: its Shannon expansion rebuilt in this
    /// table's order, so the same function. `memo` holds the nodes of `other` this
    /// made before. Every atom of `other` has a variable here.
    fn import(&mut self, bools: &Bools, x: Bool, memo: &mut Map<Bool, Bool>) -> Bool {
        if x == Bool::TRUE || x == Bool::FALSE {
            return x;
        }
        if let Some(&r) = memo.get(&x) {
            return r;
        }
        let (v, low, high) = bools.nodes[x.0 as usize];
        let low = self.import(bools, low, memo);
        let high = self.import(bools, high, memo);
        let variable = self.ids[&bools.atoms[v as usize]];
        let variable = self.mk(variable, Bool::FALSE, Bool::TRUE);
        let ite_result = self.ite(variable, high, low);
        memo.insert(x, ite_result);
        ite_result
    }

    /// The atom tested at the top of `b` and the results when it is false
    /// and true; `None` for the constants.
    pub fn node(&self, b: Bool) -> Option<(Atom, Bool, Bool)> {
        let (v, low, high) = self.nodes[b.0 as usize];
        (v != TERMINAL).then(|| (self.atoms[v as usize], low, high))
    }

    /// The atoms `b` depends on, in variable order.
    pub fn support(&self, b: Bool) -> Vec<Atom> {
        let mut variables = self.vars(b);
        variables.sort_unstable();
        variables
            .into_iter()
            .map(|variable| self.atoms[variable as usize])
            .collect()
    }

    fn vars(&self, b: Bool) -> Vec<u32> {
        let mut visited: Set<Bool> = Set::default();
        let mut have: Set<u32> = Set::default();
        let (mut variables, mut stack) = (Vec::new(), vec![b]);
        while let Some(b) = stack.pop() {
            let (v, low, high) = self.nodes[b.0 as usize];
            if v == TERMINAL || !visited.insert(b) {
                continue;
            }
            if have.insert(v) {
                variables.push(v);
            }
            stack.extend([low, high]);
        }
        variables
    }

    fn atom(&mut self, atom: Atom, born: usize) -> Bool {
        let v = *self.ids.entry(atom).or_insert_with(|| {
            self.atoms.push(atom);
            self.born.push(born);
            (self.atoms.len() - 1) as u32
        });
        self.mk(v, Bool::FALSE, Bool::TRUE)
    }

    fn mk(&mut self, number: u32, low: Bool, high: Bool) -> Bool {
        if self.node_limit == MAX_NODES {
            self.mk_in::<NODE_BITS>(number, low, high)
        } else {
            self.mk_in::<RT_NODE_BITS>(number, low, high)
        }
    }

    #[inline]
    fn mk_in<const NODE_BITS: u32>(&mut self, number: u32, low: Bool, high: Bool) -> Bool {
        if low == high {
            return low;
        }
        let unique_hash_result = unique_hash::<NODE_BITS>(number, low, high);
        let marker = unique_slot::<NODE_BITS>(unique_hash_result, Bool::FALSE);
        let bit_mask = self.unique.len() - 1;
        let mut location = unique_hash_result as usize & bit_mask;
        loop {
            let slot = self.unique[location];
            if slot == 0 {
                break;
            }
            let b = Bool(slot & ((1 << NODE_BITS) - 1));
            if slot ^ b.0 == marker && self.nodes[b.0 as usize] == (number, low, high) {
                return b;
            }
            location = (location + 1) & bit_mask;
        }
        if self.nodes.len() >= self.node_limit {
            // The caller fails once it sees `overflow`.
            self.overflow = true;
            return Bool::FALSE;
        }
        let b = Bool(self.nodes.len() as u32);
        self.nodes.push((number, low, high));
        if 2 * (self.nodes.len() - 2) > self.unique.len() {
            self.remake_unique::<NODE_BITS>(2 * self.unique.len());
        } else {
            self.unique[location] = unique_slot::<NODE_BITS>(unique_hash_result, b);
        }
        b
    }

    fn remake_unique<const NODE_BITS: u32>(&mut self, slots: usize) {
        self.unique.clear();
        self.unique.resize(slots, 0);
        let bit_mask = slots - 1;
        for (index, &(v, low, high)) in self.nodes.iter().enumerate().skip(2) {
            let unique_hash_result = unique_hash::<NODE_BITS>(v, low, high);
            let mut location = unique_hash_result as usize & bit_mask;
            while self.unique[location] != 0 {
                location = (location + 1) & bit_mask;
            }
            self.unique[location] =
                unique_slot::<NODE_BITS>(unique_hash_result, Bool(index as u32));
        }
    }

    /// Cofactors of `b` for `v`, which is `b`'s top variable or above it.
    fn split(&self, b: Bool, number: u32) -> (Bool, Bool) {
        match self.nodes[b.0 as usize] {
            (bv, low, high) if bv == number => (low, high),
            _ => (b, b),
        }
    }

    fn ite(&mut self, f: Bool, g: Bool, h: Bool) -> Bool {
        if f == Bool::TRUE || g == h {
            return g;
        }
        if f == Bool::FALSE {
            return h;
        }
        if (g, h) == (Bool::TRUE, Bool::FALSE) {
            return f;
        }
        let slot = memo_slot(f, g, h, self.memo.len());
        let e = self.memo[slot];
        if e[0] == f.0 && e[1] == g.0 && e[2] == h.0 {
            return Bool(e[3]);
        }
        let top = |b: Bool| self.nodes[b.0 as usize].0;
        let v = top(f).min(top(g)).min(top(h));
        let ((f0, f1), (g0, g1), (h0, h1)) = (self.split(f, v), self.split(g, v), self.split(h, v));
        let low = self.ite(f0, g0, h0);
        let high = self.ite(f1, g1, h1);
        let r = self.mk(v, low, high);
        self.memo_stored += 1;
        if self.memo_stored * 8 > self.memo.len() && self.memo.len() < MEMO_MAX {
            let grown = (self.memo.len() * 4).min(MEMO_MAX);
            let previous = mem::replace(&mut self.memo, vec![[u32::MAX; 4]; grown]);
            for item in previous
                .into_iter()
                .filter(|this_previous| this_previous[0] != u32::MAX)
            {
                let location =
                    memo_slot(Bool(item[0]), Bool(item[1]), Bool(item[2]), self.memo.len());
                self.memo[location] = item;
            }
            self.memo_stored = 0;
        }
        let slot = memo_slot(f, g, h, self.memo.len());
        self.memo[slot] = [f.0, g.0, h.0, r.0];
        r
    }

    pub(crate) fn and(&mut self, first: Bool, second: Bool) -> Bool {
        self.ite(first, second, Bool::FALSE)
    }

    pub(crate) fn or(&mut self, first: Bool, second: Bool) -> Bool {
        self.ite(first, Bool::TRUE, second)
    }

    pub(crate) fn not(&mut self, a: Bool) -> Bool {
        self.ite(a, Bool::FALSE, Bool::TRUE)
    }

    pub(crate) fn xor(&mut self, first: Bool, second: Bool) -> Bool {
        let nb = self.not(second);
        self.ite(first, nb, second)
    }

    /// Whether some lane can satisfy every `(b, holds)` of `all` at once:
    /// `b` where `holds`, its negation where not. Yes when the search grows
    /// too large to finish.
    pub fn meet(&self, everything: &[(Bool, bool)]) -> bool {
        self.meet_seen(everything, &mut Meets::default())
    }

    /// [`Self::meet`], which looks up in `seen` what earlier calls on these
    /// `Bools` found out and adds what it finds. Where `meet` answers that no
    /// lane satisfies them, so does this; it can also answer so where `meet`
    /// gives up.
    pub fn meet_seen(&self, everything: &[(Bool, bool)], visited: &mut Meets) -> bool {
        self.meet_within(everything, MAX_MEET, visited)
    }

    /// [`Self::meet_seen`] with `budget` case splits.
    fn meet_within(
        &self,
        everything: &[(Bool, bool)],
        mut allowance: usize,
        visited: &mut Meets,
    ) -> bool {
        let mut workload = everything
            .iter()
            .map(|&(item, holds)| item.0 << 1 | u32::from(holds))
            .collect();
        self.meet_in(0, &mut workload, &mut allowance, visited)
    }

    /// The search of [`Self::meet`] for the conditions `work[at..]` (a node
    /// doubled, plus one where it must hold), which it takes off `work`.
    ///
    /// The search is a case split on the top variable, and the cofactors of
    /// a few large functions come down to the same conditions over and over
    /// (a block's reach under a mask and under its negation share most of
    /// their nodes), so splitting each anew is exponential where the
    /// distinct conditions are few. `seen` keeps the conditions that no lane
    /// satisfies, and meeting one of them again costs nothing: the budget
    /// counts the splits this search makes, and it gives up only when the
    /// distinct conditions are that many. A search that splitting everything
    /// anew gives up for the paths through one large condition (a block's
    /// reach beside two small masks that exclude each other) finishes; and
    /// where splitting anew finds that no lane satisfies the conditions,
    /// this one finds the same.
    fn meet_in(
        &self,
        location: usize,
        workload: &mut Vec<u32>,
        allowance: &mut usize,
        visited: &mut Meets,
    ) -> bool {
        // Constants either fail or say nothing.
        let mut retained = location;
        for index in location..workload.len() {
            let (b, holds) = (workload[index] >> 1, workload[index] & 1 != 0);
            if b > Bool::TRUE.0 {
                workload[retained] = workload[index];
                retained += 1;
            } else if (b == Bool::TRUE.0) != holds {
                workload.truncate(location);
                return false;
            }
        }
        workload.truncate(retained);
        if retained == location || *allowance == 0 {
            workload.truncate(location);
            return true;
        }
        // As a set: neither order nor repeats change the search.
        workload[location..].sort_unstable();
        let mut finish = location + 1;
        for index in location + 1..retained {
            if workload[index] != workload[finish - 1] {
                workload[finish] = workload[index];
                finish += 1;
            }
        }
        workload.truncate(finish);
        if visited.contains(&workload[location..]) {
            workload.truncate(location);
            return false;
        }
        *allowance -= 1;
        let top = |code: u32| self.nodes[(code >> 1) as usize].0;
        let v = workload[location..]
            .iter()
            .map(|&item| top(item))
            .min()
            .expect("not empty");
        let mut located = false;
        for value in [false, true] {
            for index in location..finish {
                let (low, high) = self.split(Bool(workload[index] >> 1), v);
                workload.push((if value { high } else { low }).0 << 1 | workload[index] & 1);
            }
            if self.meet_in(finish, workload, allowance, visited) {
                located = true;
                break;
            }
        }
        if !located && visited.len() < MAX_MEETS {
            visited.insert(&workload[location..finish]);
        }
        workload.truncate(location);
        located
    }

    pub(crate) fn implies(&mut self, first: Bool, second: Bool) -> bool {
        let nb = self.not(second);
        self.and(first, nb) == Bool::FALSE
    }

    /// `b` with every atom born at reverse-postorder index `from` or later
    /// existentially quantified: what still holds once those are redefined.
    fn forget(&mut self, b: Bool, origin: usize, memo: &mut Map<Bool, Bool>) -> Bool {
        let (v, low, high) = self.nodes[b.0 as usize];
        if v == TERMINAL {
            return b;
        }
        if let Some(&r) = memo.get(&b) {
            return r;
        }
        let low = self.forget(low, origin, memo);
        let high = self.forget(high, origin, memo);
        let r = if self.born[v as usize] >= origin {
            self.or(low, high)
        } else {
            self.mk(v, low, high)
        };
        memo.insert(b, r);
        r
    }

    fn restrict(&mut self, b: Bool, number: u32, value: bool, memo: &mut Map<Bool, Bool>) -> Bool {
        let (bv, low, high) = self.nodes[b.0 as usize];
        if bv == TERMINAL || bv > number {
            return b;
        }
        if bv == number {
            return if value { high } else { low };
        }
        if let Some(&r) = memo.get(&b) {
            return r;
        }
        let restrict_result = self.restrict(low, number, value, memo);
        let result = self.restrict(high, number, value, memo);
        let mk_result = self.mk(bv, restrict_result, result);
        memo.insert(b, mk_result);
        mk_result
    }

    /// Whether more nodes were asked for than the table holds: every result since is wrong.
    pub(crate) fn overflowed(&self) -> bool {
        self.overflow
    }

    /// The variable of `atom` as a boolean, if any function so far depends on it.
    pub(crate) fn var(&mut self, atom: Atom) -> Option<Bool> {
        let v = *self.ids.get(&atom)?;
        Some(self.mk(v, Bool::FALSE, Bool::TRUE))
    }

    /// `b` with the variable `var` (a [`Self::var`]) replaced by the function `f`.
    pub(crate) fn compose(&mut self, b: Bool, variable: Bool, f: Bool) -> Bool {
        let v = self.nodes[variable.0 as usize].0;
        if v == TERMINAL {
            return b;
        }
        let high = self.restrict(b, v, true, &mut Map::default());
        let low = self.restrict(b, v, false, &mut Map::default());
        self.ite(f, high, low)
    }

    /// `b` with every atom born at a reverse-postorder index for which `gone` holds
    /// existentially quantified: what still holds for some value of those atoms.
    pub(crate) fn forget_where(&mut self, b: Bool, missing: &dyn Fn(usize) -> bool) -> Bool {
        fn go(
            bools: &mut Bools,
            b: Bool,
            missing: &dyn Fn(usize) -> bool,
            memo: &mut Map<Bool, Bool>,
        ) -> Bool {
            let (v, low, high) = bools.nodes[b.0 as usize];
            if v == TERMINAL {
                return b;
            }
            if let Some(&r) = memo.get(&b) {
                return r;
            }
            let low = go(bools, low, missing, memo);
            let high = go(bools, high, missing, memo);
            let r = if missing(bools.born[v as usize]) {
                bools.or(low, high)
            } else {
                bools.mk(v, low, high)
            };
            memo.insert(b, r);
            r
        }
        go(self, b, missing, &mut Map::default())
    }

    /// The literals that hold in every lane satisfying `b`, as `(start, len)` in `forced_pool`
    /// in variable order, or `FORCED_NONE` when `b` is unsatisfiable (`Bools::forced`).
    fn forced(&mut self, second: Bool) -> (u32, u32) {
        if second == Bool::FALSE {
            return FORCED_NONE;
        }
        if second == Bool::TRUE {
            return (0, 0);
        }
        if let Some(&r) = self.forced.get(&second) {
            return r;
        }
        let (v, low, high) = self.nodes[second.0 as usize];
        let (l, h) = (self.forced(low), self.forced(high));
        let begin = self.forced_pool.len();
        match (l == FORCED_NONE, h == FORCED_NONE) {
            (true, false) => {
                self.forced_pool.push((v, true));
                self.forced_pool
                    .extend_from_within(h.0 as usize..(h.0 + h.1) as usize);
            }
            (false, true) => {
                self.forced_pool.push((v, false));
                self.forced_pool
                    .extend_from_within(l.0 as usize..(l.0 + l.1) as usize);
            }
            (false, false) => {
                let (mut i, mut j) = (l.0 as usize, h.0 as usize);
                let (iend, jend) = (i + l.1 as usize, j + h.1 as usize);
                while i < iend && j < jend {
                    let (first, c) = (self.forced_pool[i], self.forced_pool[j]);
                    match first.0.cmp(&c.0) {
                        Ordering::Less => i += 1,
                        Ordering::Greater => j += 1,
                        Ordering::Equal => {
                            if first.1 == c.1 {
                                self.forced_pool.push(first);
                            }
                            i += 1;
                            j += 1;
                        }
                    }
                }
            }
            (true, true) => return FORCED_NONE,
        }
        let r = (begin as u32, (self.forced_pool.len() - begin) as u32);
        self.forced.insert(second, r);
        r
    }

    /// `b` with all literals of `forced_pool[start..start + len]` applied in one pass.
    fn restrict_forced(
        &mut self,
        b: Bool,
        begin: usize,
        length: usize,
        memo: &mut Map<Bool, Bool>,
    ) -> Bool {
        let (bv, low, high) = self.nodes[b.0 as usize];
        if bv == TERMINAL || bv > self.forced_pool[begin + length - 1].0 {
            return b;
        }
        if let Some(&r) = memo.get(&b) {
            return r;
        }
        let r = match self.forced_pool[begin..begin + length].binary_search_by_key(&bv, |l| l.0) {
            Ok(k) => {
                let child = if self.forced_pool[begin + k].1 {
                    high
                } else {
                    low
                };
                self.restrict_forced(child, begin, length, memo)
            }
            Err(_) => {
                let restrict_forced_result = self.restrict_forced(low, begin, length, memo);
                let result = self.restrict_forced(high, begin, length, memo);
                self.mk(bv, restrict_forced_result, result)
            }
        };
        memo.insert(b, r);
        r
    }

    /// `b` with each atom that `known` decides replaced by its value.
    fn given(&mut self, b: Bool, known: Bool) -> Bool {
        if b == Bool::FALSE || b == Bool::TRUE {
            return b;
        }
        if self.forced_pool.len() > MAX_FORCED {
            self.forced.clear();
            self.forced_pool.clear();
        }
        let (begin, length) = self.forced(known);
        if (begin, length) == FORCED_NONE {
            let mut current = b;
            while current != Bool::FALSE && current != Bool::TRUE {
                current = self.nodes[current.0 as usize].2;
            }
            return current;
        }
        if length == 0 {
            return b;
        }
        self.restrict_forced(b, begin as usize, length as usize, &mut Map::default())
    }
}

/// The lane booleans of a [`Bools`] in the opposite variable order, the latest atom at
/// the root: the form they are lowered to code from.
///
/// The structurisation creates a branch's condition after the conditions it is nested
/// in, and its table puts a later atom further from the root. A nested guard (its
/// parent's and one atom more) then tests that atom at the bottom of every path: it
/// shares no node with its parent's guard, and code made node by node repeats the whole
/// parent for each nested guard and each test of one. In this order the nested guard is
/// a node on the new atom whose other branch is the parent's guard itself, and its code
/// is the parent's and one instruction. A reduced ordered decision diagram is the
/// function under any variable order, so a guard imported here holds in the same lanes
/// (in diagnostics builds, [`Self::import`] imports each result back and checks that it
/// is the node it came from).
pub(crate) struct Reordered {
    b: Bools,
    /// The nodes of the structurisation's table imported so far, and theirs here.
    from: Map<Bool, Bool>,
    /// Diagnostics builds: a table with the structurisation's nodes, and the nodes of
    /// this one imported back into it.
    back: Option<(Bools, Map<Bool, Bool>)>,
}

impl Reordered {
    /// An empty table over the atoms of `of`.
    pub(crate) fn new(bools: &Bools) -> Self {
        Reordered {
            b: bools.reversed(),
            from: Map::default(),
            back: None,
        }
    }

    /// `x`, a node of `of` (the table this was made for), as a node here; `None` once
    /// this table is full.
    pub(crate) fn import(&mut self, bools: &Bools, x: Bool) -> Option<Bool> {
        let import_result = self.b.import(bools, x, &mut self.from);
        if self.b.overflowed() {
            return None;
        }
        if cfg!(feature = "diagnostics") {
            let (back, memo) = self
                .back
                .get_or_insert_with(|| (bools.same_nodes(), Map::default()));
            let again = back.import(&self.b, import_result, memo);
            // (a copy too full to finish proves nothing either way)
            assert!(
                back.overflowed() || again == x,
                "a lane boolean reordered for lowering is another function"
            );
        }
        Some(import_result)
    }

    /// [`Bools::node`] of a node of this table.
    pub(crate) fn node(&self, b: Bool) -> Option<(Atom, Bool, Bool)> {
        self.b.node(b)
    }
}

/// How a lane leaves a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneExit {
    Jump(usize),
    /// To `taken` in lanes where `when` holds. A condition over
    /// [`Atom::Uniform`]s only is a uniform branch.
    Branch {
        when: Bool,
        taken: usize,
        not_taken: usize,
    },
    End,
    Indirect,
}

/// A [`Program`] as one lane runs it: same blocks, per-lane branches.
#[derive(Debug, Clone)]
pub struct Structured {
    pub bools: Bools,
    /// Per block.
    pub exits: Vec<LaneExit>,
    /// Per block and instruction: the condition, beyond reaching it, under
    /// which a lane runs a vector instruction; `None` when reaching it is
    /// enough (lanes outside EXEC then never get there, so a VGPR write
    /// needs no old value). Always `None` for scalar instructions.
    pub guards: Vec<Vec<Option<Bool>>>,
    /// Per block: what holds in every lane that enters it (over forward
    /// edges; a loop header forgets what its loop redefines).
    pub reach: Vec<Bool>,
    /// The lane's bit of each lane-mask value, by its low dword's value.
    pub masks: HashMap<Value, Bool>,
    /// Exact Wave64 pairs for checking masks at their uses.
    paired_masks: Map<Key, Bool>,
    /// Wave64 masks: low dword's value by the high dword's.
    pub highs: HashMap<Value, Value>,
    /// Masks (low dwords) set only in lanes whose EXEC bit is set where
    /// they are written: every such lane reaches the writing block, so a
    /// ballot there gives the mask as data. No split low dword, as in
    /// `masks`.
    pub active: HashSet<Value>,
    /// Incoming lane boolean per predecessor edge (in block predecessor order)
    /// for each [`Atom::Phi`] id.
    pub phi_masks: HashMap<Value, Vec<Bool>>,
    /// Blocks whose closing branch the whole wave takes together ([`structure_wide`]): its
    /// `when` is still the lane's own bit; the wave goes by all of them.
    pub wide: HashSet<usize>,
    /// Some of [`Self::wide`] is the test of a loop each lane leaves on its own
    /// (`emit::lower::own_latches`): lanes that left walk the loop on outside EXEC.
    pub latched: bool,
    /// Per block closed by a branch on a lane mask: whether the console takes it when some
    /// lane's `when` holds (`true`) or when every lane's does (`false`).
    pub wave_any: Vec<Option<bool>>,
    /// SCC values a mask operation sets when some lane's bit of its result is set, with that
    /// lane bit: as data such an SCC is "some lane of the wave has it".
    pub scc_some: HashMap<Value, Bool>,
    /// Per block closed by an `s_cbranch_execz` a stripped form left out
    /// ([`crate::ir::left`]): the lane's own condition for it (its EXEC bit is clear there).
    /// The console's wave takes the branch when that holds in every lane.
    pub left: HashMap<usize, Bool>,
    /// Instructions (block, index) inside the region of such a branch whose EXEC is not
    /// known to hold only lanes that were in EXEC at the branch: a wave the console takes
    /// past the region must be kept from them by more than their guard.
    pub revived: HashSet<(usize, usize)>,
    /// Such branches (by block) whose region may hand on an EXEC with lanes that were not
    /// in EXEC at the branch: after the region a wave the console took past it would have
    /// lanes it does not have on the console.
    pub leaks: HashSet<usize>,
    joins: Joins,
}

#[derive(Debug, Clone, Default)]
pub struct Joins {
    unresolved: HashSet<Value>,
    derived: HashSet<Value>,
}

impl Joins {
    fn is_empty(&self) -> bool {
        self.unresolved.is_empty() && self.derived.is_empty()
    }
}

impl Structured {
    pub(crate) fn joins(&self) -> &Joins {
        &self.joins
    }

    pub(crate) fn mask_bits(&self, low: Value, high: Option<Value>) -> Option<Bool> {
        match high {
            Some(high) => self.paired_masks.get(&(low, high)),
            None => self.masks.get(&low),
        }
        .copied()
    }
}

/// The mask values an `s_wqm` reads (low and high dwords): a pixel program's live mask,
/// whose quads go on in whole-quad mode. SCC of the mask operation that writes such a value
/// (`s_andn2 live, live, exec`, the kill) is "some lane is live", and the branch on it that
/// leaves when none is ([`Atom::QuadLive`]) is not the lane's own bit's to take: past it
/// the console's EXEC is `wqm(live)`, which holds the killed lanes of every quad with a
/// live lane. The quad reads (`ds_swizzle` and DPP quad permutations, derivatives) after
/// it take those lanes' values.
pub fn live_quad_sources(program: &Program) -> HashSet<Value> {
    let mut sources = HashSet::default();
    for instruction in program.blocks.iter().flat_map(|block| &block.insts) {
        if instruction.name().starts_with("s_wqm_b") {
            sources.extend(
                instruction
                    .reads
                    .iter()
                    .filter(|r| matches!(r.0, Reg::S(_)))
                    .map(|read| read.1),
            );
        }
    }
    sources
}

thread_local! {
    /// Off inside [`without_live_quads`].
    static LIVE_QUADS: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// `f` with a pixel program's killed lanes leaving at the kill on their own bit, as every
/// lane-mask branch is taken ([`Atom::QuadLive`] not made): for a program whose form with
/// them going on with their quad does not translate.
pub fn without_live_quads<T>(callback: impl FnOnce() -> T) -> T {
    with_translation_setting(&LIVE_QUADS, false, callback)
}

/// Builds the per-lane form of `program`.
pub fn structure(program: &Program) -> Result<Structured, ShaderError> {
    structure_wide(program, &HashSet::default())
}

/// [`structure`], with the branches that close the blocks of `wide` kept as the console has
/// them: one decision for the whole wave (`s_cbranch_execz` and `vccz`: taken when no lane's
/// bit is set; `execnz` and `vccnz`: when some lane's is; SCC of a mask operation likewise,
/// [`Structured::wave_any`]), which every lane follows. A lane
/// then learns nothing about its own bit from the way it went, so past such a branch EXEC
/// stays a guard on every vector instruction, as it is on the console. For a console wave
/// run as two host waves, which exchange that decision and can then meet (a group barrier)
/// inside the branch.
pub fn structure_wide(program: &Program, wide: &HashSet<usize>) -> Result<Structured, ShaderError> {
    let _zone = velo_tracy::zone!("shader: structurise");
    Lanes::over(program, wide)?.settle()
}

/// Structures the original walks for the RT site proof, with capacity sized for the
/// combined lane-liveness checks across all the walks. Lowering retains the ordinary budget.
pub(crate) fn structure_rt_sites(program: &Program) -> Result<Structured, ShaderError> {
    let _zone = velo_tracy::zone!("shader: structurise RT sites");
    let blocks = program.blocks.len();
    let mut lanes = Lanes::new(program)?;
    lanes.b.node_limit = blocks
        .saturating_mul(blocks)
        .saturating_mul(RT_NODES_PER_BLOCK_PAIR)
        .clamp(MAX_NODES, MAX_RT_NODES);
    lanes.settle()
}

pub(crate) fn structure_wide_tests(
    program: &Program,
    wide: &HashSet<usize>,
    tests: &HashSet<usize>,
) -> Result<Structured, ShaderError> {
    let _zone = velo_tracy::zone!("shader: structurise");
    let mut lanes = Lanes::over(program, wide)?;
    lanes.tests.clone_from(tests);
    lanes.settle()
}

pub(crate) fn structure_wide_after(
    program: &Program,
    wide: &HashSet<usize>,
    earlier: &Joins,
) -> Result<Structured, ShaderError> {
    let _zone = velo_tracy::zone!("shader: structurise");
    if earlier.is_empty() {
        return Lanes::over(program, wide)?.settle();
    }
    let Some(seeded) = Lanes::over(program, wide)?.settled_from(earlier) else {
        return Lanes::over(program, wide)?.settle();
    };
    if checking_seeds() {
        let plain = Lanes::over(program, wide)?.settle()?;
        assert!(
            plain.joins.unresolved == seeded.joins.unresolved
                && plain.joins.derived == seeded.joins.derived,
            "joins settled otherwise from an earlier structure"
        );
    }
    Ok(seeded)
}

fn checking_seeds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    cfg!(test)
        || *ON.get_or_init(|| {
            env::var("VELO_VERIFY").is_ok_and(|v| matches!(v.as_str(), "1" | "on" | "true" | "yes"))
        })
}

/// A lane mask by the values of its low and high dword (both the low one in
/// wave32).
type Key = (Value, Value);

struct Lanes<'a> {
    p: &'a Program,
    order: Vec<usize>,
    /// Reverse-postorder index per block.
    index: Vec<usize>,
    /// Per block, in predecessor order: (block, over its taken edge).
    incoming: Vec<Vec<(usize, bool)>>,
    /// Block and instruction index writing each value.
    defs: Map<Value, (usize, usize)>,
    /// Block and index of each phi value.
    phis: Map<Value, (usize, usize)>,
    /// Mask joins found wrong when resolved to a constant: atoms instead.
    unresolved: HashSet<Value>,
    /// Phi ids whose joins depend on EXEC or VALU results (including along
    /// back edges), carried across resets so their joins stay in `masks`.
    derived_phis: HashSet<Value>,
    b: Bools,
    /// Masks derived from EXEC and VALU results.
    masks: Map<Key, Bool>,
    /// Other values read as masks: constants, uniform selects, opaque ones.
    other: Map<Key, Bool>,
    /// Pairs read as masks that `mask` does not see: carry-ins, and pairs
    /// joins take over back edges.
    seen: Vec<Key>,
    /// For branches: SCC of a mask operation ("some lane is set") as the
    /// lane's own bit.
    scc_lane: Map<Value, Bool>,
    /// Joins resolved to a constant, to check once all edges are known.
    joins: Vec<Join>,
    /// [`Atom::Phi`] joins created in the current pass, resolved in
    /// `check_joins` and exported in `finish`.
    phi_joins: Vec<PhiJoin>,
    phi_join_ids: HashSet<Value>,
    /// Per block: what a lane knows on entry, over forward edges only.
    first: Vec<Bool>,
    /// Per block ending in a branch: when a lane takes it.
    when: Vec<Option<Bool>>,
    /// See [`Structured::active`].
    active: HashSet<Value>,
    /// See [`Structured::wide`].
    wide: HashSet<usize>,
    /// Dense O(1) lookup mirror of [`Self::wide`] for [`Self::edge`].
    wide_bits: Vec<bool>,
    tests: HashSet<usize>,
    /// SCC values of [`Self::scc_lane`] that are set when EVERY lane's bit is (`s_cmp_eq` of
    /// two masks: "no lane differs"); the others are set when some lane's is.
    scc_every: HashSet<Value>,
    /// See [`Structured::wave_any`].
    wave_any: Vec<Option<bool>>,
    /// See [`Structured::left`].
    left: Vec<Option<Bool>>,
    /// [`live_quad_sources`]; empty inside [`without_live_quads`].
    quad_sources: HashSet<Value>,
    /// For branches: SCC of a kill ([`Atom::QuadLive`]), in place of [`Self::scc_lane`]'s.
    scc_quad: Map<Value, Bool>,
}

/// A mask join taken as `value` in every lane that reaches `block`: each
/// incoming mask held (or failed) on its edge.
struct Join {
    block: usize,
    /// The phi value naming the join.
    id: Value,
    value: bool,
    derived: bool,
    args: Vec<Key>,
}

/// A mask join represented as [`Atom::Phi`], whose incoming edge masks are
/// resolved once every block (including loop back edges) has been visited.
struct PhiJoin {
    block: usize,
    id: Value,
    derived: bool,
    args: Vec<Key>,
}

struct SopMasks {
    dst: Option<(Key, Bool)>,
    exec: Option<(Key, Bool)>,
    /// Some operand derives from EXEC or a VALU result.
    derived: bool,
    /// For branches: SCC ("result is not zero") per lane.
    scc: Option<Bool>,
}

const MAX_ROUNDS: usize = 256;

impl<'a> Lanes<'a> {
    fn new(program: &'a Program) -> Result<Self, ShaderError> {
        let blocks = &program.blocks;
        let order = ir::reverse_postorder(blocks);
        let mut index = vec![usize::MAX; blocks.len()];
        for (this_index, &second) in order.iter().enumerate() {
            index[second] = this_index;
        }
        check_reducible(program, &order, &index)?;
        let mut incoming = vec![Vec::new(); blocks.len()];
        let (mut definitions, mut phis) = (Map::default(), Map::default());
        for (this_index, block) in blocks.iter().enumerate() {
            for (k, s) in block.exit.successors().into_iter().enumerate() {
                incoming[s].push((this_index, k == 0));
            }
            for (i, phi) in block.phis.iter().enumerate() {
                phis.insert(phi.value, (this_index, i));
            }
            for (i, instruction) in block.insts.iter().enumerate() {
                for &(_, item) in &instruction.writes {
                    definitions.insert(item, (this_index, i));
                }
            }
        }
        Ok(Lanes {
            p: program,
            order,
            index,
            incoming,
            defs: definitions,
            phis,
            unresolved: HashSet::default(),
            derived_phis: HashSet::default(),
            b: Bools::new(),
            masks: Map::default(),
            other: Map::default(),
            seen: Vec::new(),
            scc_lane: Map::default(),
            joins: Vec::new(),
            phi_joins: Vec::new(),
            phi_join_ids: HashSet::default(),
            first: vec![Bool::FALSE; blocks.len()],
            when: vec![None; blocks.len()],
            active: HashSet::default(),
            wide: HashSet::default(),
            wide_bits: vec![false; blocks.len()],
            tests: HashSet::default(),
            scc_every: HashSet::default(),
            wave_any: vec![None; blocks.len()],
            left: vec![None; blocks.len()],
            quad_sources: if LIVE_QUADS.get() {
                live_quad_sources(program)
            } else {
                HashSet::default()
            },
            scc_quad: Map::default(),
        })
    }

    fn over(program: &'a Program, wide: &HashSet<usize>) -> Result<Self, ShaderError> {
        let mut lanes = Lanes::new(program)?;
        lanes.wide = wide.clone();
        for &item in wide {
            if let Some(slot) = lanes.wide_bits.get_mut(item) {
                *slot = true;
            }
        }
        Ok(lanes)
    }

    fn settle(mut self) -> Result<Structured, ShaderError> {
        loop {
            let execs = self.masks_in_order();
            let condition = self.paths()?;
            let (wrong, new_derived) = self.check_joins(&condition);
            if self.b.overflow {
                return Err(TOO_LARGE);
            }
            if wrong.is_empty() && new_derived.is_empty() {
                return self.finish(&execs, &condition);
            }
            self.unresolved.extend(wrong);
            self.derived_phis.extend(new_derived);
            self.reset();
        }
    }

    fn settled_from(mut self, earlier: &Joins) -> Option<Structured> {
        self.unresolved.clone_from(&earlier.unresolved);
        self.derived_phis.clone_from(&earlier.derived);
        let execs = self.masks_in_order();
        let condition = self.paths().ok()?;
        let (wrong, new_derived) = self.check_joins(&condition);
        if self.b.overflow || !wrong.is_empty() || !new_derived.is_empty() {
            return None;
        }
        self.finish(&execs, &condition).ok()
    }

    fn reset(&mut self) {
        self.b.clear();
        self.masks.clear();
        self.other.clear();
        self.seen.clear();
        self.scc_lane.clear();
        self.scc_quad.clear();
        self.scc_every.clear();
        self.wave_any.fill(None);
        self.joins.clear();
        self.phi_joins.clear();
        self.phi_join_ids.clear();
        self.first.fill(Bool::FALSE);
        self.when.fill(None);
        self.left.fill(None);
        self.active.clear();
    }

    /// Lane masks, branch conditions and forward-edge knowledge, block by
    /// block in reverse postorder; returns EXEC at each instruction reading it.
    fn masks_in_order(&mut self) -> Vec<Vec<Option<Bool>>> {
        let p = self.p;
        let input = |register| {
            p.inputs
                .iter()
                .find(|this_input| this_input.0 == register)
                .map(|this_input| this_input.1)
        };
        if let Some(low) = input(Reg::S(EXEC)) {
            let high = if p.wave64 {
                input(Reg::S(EXEC + 1)).unwrap_or(low)
            } else {
                low
            };
            self.masks.insert((low, high), Bool::TRUE);
            self.active.insert(low);
        }
        let mut execs: Vec<Vec<Option<Bool>>> = p
            .blocks
            .iter()
            .map(|block| vec![None; block.insts.len()])
            .collect();
        for this_index in 0..self.order.len() {
            let b = self.order[this_index];
            let mut c = if this_index == 0 {
                Bool::TRUE
            } else {
                Bool::FALSE
            };
            for item in 0..self.incoming[b].len() {
                let (q, claimed) = self.incoming[b][item];
                if self.index[q] < this_index {
                    let edge_result = self.edge(self.first[q], q, claimed);
                    c = self.b.or(c, edge_result);
                }
            }
            self.first[b] = c;
            // EXEC joined at the block's entry holds the lanes that arrive.
            for phi in &p.blocks[b].phis {
                if phi.reg == Reg::S(EXEC) {
                    self.active.insert(phi.value);
                }
            }
            // EXEC where known in this block (read or written so far).
            let mut current_time = None;
            for (i, instruction) in p.blocks[b].insts.iter().enumerate() {
                if instruction.read(Reg::S(EXEC)).is_some() {
                    let exec_result = self.exec(instruction);
                    execs[b][i] = Some(exec_result);
                    current_time = Some(exec_result);
                }
                self.step(instruction, current_time);
                if let Some(k) = self.key(|r| instruction.write(r), EXEC) {
                    current_time = self.masks.get(&k).or(self.other.get(&k)).copied();
                }
            }
            if let Exit::Branch { .. } = p.blocks[b].exit
                && let Some(latest) = p.blocks[b].insts.last()
            {
                self.when[b] = Some(self.branch(b, latest));
                self.wave_any[b] = self.wave_kind(latest);
            }
            // A branch a stripped form left out: the block only goes on, and the lane's
            // condition for it (its EXEC bit clear, whether the console's branch was
            // `s_cbranch_execz` or the `s_cbranch_execnz` over a far jump) is kept beside
            // the path conditions (it narrows no edge).
            if let Exit::Jump(_) = p.blocks[b].exit
                && let Some(last) = p.blocks[b].insts.last()
                && matches!(last.name(), "s_cbranch_execz" | "s_cbranch_execnz")
            {
                let exec = self.exec(last);
                self.left[b] = Some(self.b.not(exec));
            }
        }
        execs
    }

    /// `c` narrowed by the branch at the end of `q` towards one successor.
    fn edge(&mut self, c: Bool, number: usize, claimed: bool) -> Bool {
        if self.wide_bits.get(number).copied().unwrap_or(false) {
            // the wave's decision: it says nothing about this lane's own bit
            return c;
        }
        match self.when[number] {
            Some(w) if claimed => self.b.and(c, w),
            Some(w) => {
                let nw = self.b.not(w);
                self.b.and(c, nw)
            }
            None => c,
        }
    }

    /// Joins whose constant fails on some edge, and joins that need another
    /// pass because a later edge turned out to derive from EXEC or VALU.
    fn check_joins(&mut self, condition: &[Bool]) -> (Vec<Value>, Vec<Value>) {
        let mut wrong = Vec::new();
        let mut new_derived = Vec::new();
        let mut seen_derived = HashSet::default();
        let mut j = 0;
        let mut p = 0;
        // Checking an argument can resolve another join; it is checked too.
        while j < self.joins.len() || p < self.phi_joins.len() {
            while j < self.joins.len() {
                let (block, identifier, value, was_derived) = (
                    self.joins[j].block,
                    self.joins[j].id,
                    self.joins[j].value,
                    self.joins[j].derived,
                );
                let mut failed = false;
                for (index, argument) in self.joins[j].args.clone().into_iter().enumerate() {
                    let (q, claimed) = self.incoming[block][index];
                    let edge_result = self.edge(condition[q], q, claimed);
                    let (mut m, d) = self.mask(argument);
                    if !was_derived
                        && d
                        && !self.derived_phis.contains(&identifier)
                        && seen_derived.insert(identifier)
                    {
                        new_derived.push(identifier);
                    }
                    if !value {
                        m = self.b.not(m);
                    }
                    if !failed && !self.b.implies(edge_result, m) {
                        wrong.push(identifier);
                        failed = true;
                    }
                }
                j += 1;
            }
            while p < self.phi_joins.len() {
                let (identifier, was_derived) = (self.phi_joins[p].id, self.phi_joins[p].derived);
                for argument in self.phi_joins[p].args.clone() {
                    let (_, d) = self.mask(argument);
                    if !was_derived
                        && d
                        && !self.derived_phis.contains(&identifier)
                        && seen_derived.insert(identifier)
                    {
                        new_derived.push(identifier);
                    }
                }
                p += 1;
            }
        }
        (wrong, new_derived)
    }

    fn finish(
        mut self,
        execs: &[Vec<Option<Bool>>],
        condition: &[Bool],
    ) -> Result<Structured, ShaderError> {
        let phi_joins = mem::take(&mut self.phi_joins);
        let mut phi_masks = HashMap::with_capacity_and_hasher(phi_joins.len(), Default::default());
        // (per joined mask: its block, and what each edge brings where the edge is taken;
        // only where a stripped form left a branch out)
        let sites = ir::left(self.p);
        let mut joined: Vec<(Value, usize, Vec<Bool>)> = Vec::new();
        for phi_join in phi_joins {
            let mut brought = Vec::new();
            let incoming: Vec<Bool> = phi_join
                .args
                .into_iter()
                .enumerate()
                .map(|(this_index, argument)| {
                    let (q, claimed) = self.incoming[phi_join.block][this_index];
                    let edge_result = self.edge(condition[q], q, claimed);
                    let m = self.mask(argument).0;
                    if !sites.is_empty() {
                        brought.push(self.b.and(m, edge_result));
                    }
                    self.b.given(m, edge_result)
                })
                .collect();
            if !sites.is_empty() {
                joined.push((phi_join.id, phi_join.block, brought));
            }
            phi_masks.insert(phi_join.id, incoming);
        }
        let blocks = &self.p.blocks;
        let b = &mut self.b;
        let mut gcache: Map<(Bool, Bool), Option<Bool>> = Map::default();
        let guards = blocks
            .iter()
            .enumerate()
            .map(|(this_index, block)| {
                let cn = condition[this_index];
                block
                    .insts
                    .iter()
                    .zip(&execs[this_index])
                    .map(|(instruction, exec)| match (exec, &instruction.fields) {
                        (None, _)
                        | (_, Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. }) => {
                            None
                        }
                        (&Some(e), _) => *gcache.entry((e, cn)).or_insert_with(|| {
                            if b.implies(cn, e) {
                                None
                            } else {
                                Some(b.given(e, cn))
                            }
                        }),
                    })
                    .collect()
            })
            .collect();
        let mut when_cache: Map<(Bool, Bool), Bool> = Map::default();
        let exits = blocks
            .iter()
            .enumerate()
            .map(|(this_index, block)| match block.exit {
                Exit::Jump(jump) => LaneExit::Jump(jump),
                Exit::End => LaneExit::End,
                Exit::Indirect => LaneExit::Indirect,
                Exit::Branch {
                    taken: claimed,
                    not_taken,
                } => {
                    let w = self.when[this_index].unwrap_or(Bool::FALSE);
                    let cn = condition[this_index];
                    let when = *when_cache.entry((w, cn)).or_insert_with(|| b.given(w, cn));
                    LaneExit::Branch {
                        when,
                        taken: claimed,
                        not_taken,
                    }
                }
            })
            .collect();
        if self.b.overflow {
            return Err(TOO_LARGE);
        }
        // Exports go by low dword. A low dword read with two high dwords
        // (one rewritten alone) names no one mask: it is left out, so
        // lowering refuses what reads it instead of taking the other
        // pair's lanes 32-63. Not where the low dword holds a number: see
        // the shortcut in `mask`.
        let (mut high, mut split) = (Map::default(), HashSet::default());
        let keys = self.masks.keys().chain(self.other.keys());
        for &(low, hi) in keys.chain(&self.seen) {
            if *high.entry(low).or_insert(hi) != hi {
                split.insert(low);
            }
        }
        self.masks.retain(|k, _| !split.contains(&k.0));
        self.active.retain(|low| !split.contains(low));
        let mut left = HashMap::default();
        let mut revived = HashSet::default();
        let mut leaks = HashSet::default();
        for site in &sites {
            let Some(missing) = self.left[site.block] else {
                continue;
            };
            let stayed = self.b.not(missing);
            // Masks joined inside the region (the lanes still in a loop, the lanes of
            // either arm of a branch) hold only lanes that stayed if every edge brings
            // only such lanes, taking the same of the other joins: the largest set of
            // joins for which that holds, found by dropping the ones that fail.
            let mut tame: Vec<usize> = (0..joined.len())
                .filter(|&this_index| site.region[joined[this_index].1])
                .collect();
            let mut known;
            loop {
                known = Bool::TRUE;
                for &item in &tame {
                    let born = self.index[joined[item].1];
                    let phi = self.b.atom(Atom::Phi(joined[item].0), born);
                    let not = self.b.not(phi);
                    let within = self.b.or(not, stayed);
                    known = self.b.and(known, within);
                }
                let earlier = tame.len();
                tame.retain(|&this_tame| {
                    joined[this_tame].2.iter().all(|&item| {
                        let and_result = self.b.and(item, known);
                        self.b.implies(and_result, stayed)
                    })
                });
                if tame.len() == earlier {
                    break;
                }
            }
            for this_index in (0..blocks.len()).filter(|&this_index| site.region[this_index]) {
                for (i, e) in execs[this_index].iter().enumerate() {
                    let &Some(e) = e else { continue };
                    let and_result = self.b.and(e, condition[this_index]);
                    let and_result = self.b.and(and_result, known);
                    if !self.b.implies(and_result, stayed) {
                        revived.insert((this_index, i));
                    }
                }
            }
            // EXEC as the region leaves it: joined after the region from one of its blocks, or
            // written in it and read after it. (A pair no instruction reads as a mask is no
            // one's EXEC.)
            let wave64 = self.p.wave64;
            let mut handed: Vec<(Key, Bool)> = Vec::new();
            for (this_index, block) in blocks
                .iter()
                .enumerate()
                .filter(|(this_index, _)| !site.region[*this_index])
            {
                let argument = |register: Reg, number: usize| {
                    block
                        .phis
                        .iter()
                        .find(|this_phis| this_phis.reg == register)
                        .map(|this_phis| this_phis.args[number])
                };
                for item in 0..self.incoming[this_index].len() {
                    let (q, claimed) = self.incoming[this_index][item];
                    if !site.region[q] {
                        continue;
                    }
                    let Some(low) = argument(Reg::S(EXEC), item) else {
                        continue;
                    };
                    let hi = if wave64 {
                        argument(Reg::S(EXEC + 1), item).unwrap_or(low)
                    } else {
                        low
                    };
                    let edge_result = self.edge(condition[q], q, claimed);
                    handed.push(((low, hi), edge_result));
                }
                for instruction in &block.insts {
                    let Some(k) = self.key(|r| instruction.read(r), EXEC) else {
                        continue;
                    };
                    let created = self
                        .defs
                        .get(&k.0)
                        .or(self.phis.get(&k.0))
                        .map(|item| item.0);
                    if created.is_some_and(|x| site.region[x]) {
                        handed.push((k, Bool::TRUE));
                    }
                }
            }
            for (k, e) in handed {
                let Some(&m) = self.masks.get(&k).or(self.other.get(&k)) else {
                    continue;
                };
                let and_result = self.b.and(m, e);
                let and_result = self.b.and(and_result, known);
                if !self.b.implies(and_result, stayed) {
                    leaks.insert(site.block);
                }
            }
            left.insert(site.block, self.b.given(missing, condition[site.block]));
        }
        if !sites.is_empty() && self.b.overflow {
            return Err(TOO_LARGE);
        }
        Ok(Structured {
            masks: self.masks.iter().map(|(&(low, _), &m)| (low, m)).collect(),
            highs: self
                .masks
                .keys()
                .filter(|(low, hi)| low != hi)
                .map(|&(low, hi)| (hi, low))
                .collect(),
            paired_masks: if self.p.wave64 {
                self.masks
            } else {
                Map::default()
            },
            active: self.active,
            wide: self.wide,
            latched: false,
            wave_any: self.wave_any,
            scc_some: self
                .scc_lane
                .iter()
                .filter(|(scc, _)| !self.scc_every.contains(scc))
                .map(|(&scc, &m)| (scc, m))
                .collect(),
            phi_masks,
            left,
            revived,
            leaks,
            bools: self.b,
            exits,
            guards,
            reach: condition.to_vec(),
            joins: Joins {
                unresolved: self.unresolved,
                derived: self.derived_phis,
            },
        })
    }

    fn key(&self, value: impl Fn(Reg) -> Option<Value>, code: u8) -> Option<Key> {
        let low = value(Reg::S(code))?;
        let high = if self.p.wave64 {
            value(Reg::S(code + 1))?
        } else {
            low
        };
        Some((low, high))
    }

    fn born(&self, value: Value) -> usize {
        match (self.defs.get(&value), self.phis.get(&value)) {
            (Some(&(b, _)), _) | (_, Some(&(b, _))) => self.index[b],
            _ => 0,
        }
    }

    fn exec(&mut self, instruction: &Inst) -> Bool {
        match self.key(|r| instruction.read(r), EXEC) {
            Some(k) => self.mask(k).0,
            None => Bool::TRUE,
        }
    }

    /// The mask a value pair holds, and whether it derives from EXEC or a
    /// VALU result.
    fn mask(&mut self, lookup_key: Key) -> (Bool, bool) {
        if let Some(&this_mask) = self.masks.get(&lookup_key) {
            return (this_mask, true);
        }
        if let Some(&m) = self.other.get(&lookup_key) {
            return (m, false);
        }
        let p = self.p;
        let (m, derived) = match self.join(lookup_key) {
            Some(join) => join,
            None => {
                let (low, high) = (
                    self.defs.get(&lookup_key.0).copied(),
                    self.defs.get(&lookup_key.1).copied(),
                );
                let definition = |d: Option<(usize, usize)>| d.map(|(b, i)| &p.blocks[b].insts[i]);
                let m = match (low, high) {
                    (Some(location), Some(high)) if location == high => definition(low)
                        .and_then(|this_value| self.sop(this_value))
                        .and_then(|this_value| this_value.dst)
                        .map(|item| item.1),
                    _ => None,
                };
                // What an EXEC write the pass does not follow leaves there.
                let exec_write = |d: Option<(usize, usize)>, value: Value| {
                    definition(d).is_some_and(|this_value| {
                        this_value.write(Reg::S(EXEC)) == Some(value)
                            || this_value.write(Reg::S(EXEC + 1)) == Some(value)
                    })
                };
                let derived = exec_write(low, lookup_key.0) || exec_write(high, lookup_key.1);
                // The atom holds both dwords as read here, so each lane
                // tests its own half however the two were written.
                let m = m.unwrap_or_else(|| {
                    let born = self.born(lookup_key.0).max(self.born(lookup_key.1));
                    self.b.atom(Atom::Opaque(lookup_key.0, lookup_key.1), born)
                });
                (m, derived)
            }
        };
        let cache = if derived {
            &mut self.masks
        } else {
            &mut self.other
        };
        cache.insert(lookup_key, m);
        (m, derived)
    }

    /// A mask joined by phis at a block entry, and whether a mask coming in
    /// on a forward edge derives from EXEC or a VALU result. Where every
    /// lane arriving so far has the incoming mask set (or clear), the join
    /// is that constant, for a lane can only read it after arriving.
    fn join(&mut self, lookup_key: Key) -> Option<(Bool, bool)> {
        let p = self.p;
        let (low, high) = (
            self.phis.get(&lookup_key.0).copied(),
            self.phis.get(&lookup_key.1).copied(),
        );
        let block = match (low, high) {
            (Some((left, _)), Some((right, _))) if left != right => return None,
            (Some((second, _)), _) | (_, Some((second, _))) => second,
            _ => return None,
        };
        let target = &p.blocks[block];
        let argument = |phi: Option<(usize, usize)>, owned: Value, number: usize| {
            phi.map_or(owned, |(_, i)| target.phis[i].args[number])
        };
        let arguments: Vec<Key> = (0..target.preds.len())
            .map(|this_index| {
                (
                    argument(low, lookup_key.0, this_index),
                    argument(high, lookup_key.1, this_index),
                )
            })
            .collect();
        let identifier = low.map_or(lookup_key.1, |_| lookup_key.0);
        let mut derived = self.derived_phis.contains(&identifier);
        // (edge condition, mask) per forward edge; back edges come later.
        let mut forward = Vec::new();
        for (this_index, &this_argument) in arguments.iter().enumerate() {
            let (q, claimed) = self.incoming[block][this_index];
            if self.index[q] < self.index[block] {
                let (m, d) = self.mask(this_argument);
                derived |= d;
                let edge_result = self.edge(self.first[q], q, claimed);
                forward.push((edge_result, m));
            } else {
                self.seen.push(this_argument);
            }
        }
        if forward.len() == arguments.len()
            && let Some(&(_, m)) = forward.first()
            && forward.iter().all(|this_forward| this_forward.1 == m)
        {
            return Some((m, derived));
        }
        if !self.unresolved.contains(&identifier) {
            for value in [true, false] {
                let second = &mut self.b;
                let holds = forward.iter().all(|&(item, this_item)| {
                    let m = if value {
                        this_item
                    } else {
                        second.not(this_item)
                    };
                    second.implies(item, m)
                });
                if holds {
                    self.joins.push(Join {
                        block,
                        id: identifier,
                        value,
                        derived,
                        args: arguments,
                    });
                    let m = if value { Bool::TRUE } else { Bool::FALSE };
                    return Some((m, derived));
                }
            }
        }
        if self.phi_join_ids.insert(identifier) {
            self.phi_joins.push(PhiJoin {
                block,
                id: identifier,
                derived,
                args: arguments,
            });
        }
        let born = self.index[block];
        Some((self.b.atom(Atom::Phi(identifier), born), derived))
    }

    fn operand(&mut self, instruction: &Inst, operation: &Operand) -> Option<(Bool, bool)> {
        let wave64 = self.p.wave64;
        let constant = |bools: &mut Bools, number: u64| {
            let v = if wave64 { number } else { number & 0xFFFF_FFFF };
            match v {
                0 => Bool::FALSE,
                _ if v == u64::MAX >> (32 * u8::from(!wave64)) => Bool::TRUE,
                _ => bools.atom(Atom::Constant(v), 0),
            }
        };
        Some(match *operation {
            Operand::Scalar { code, .. } if code != NULL => {
                let key_result = self.key(|r| instruction.read(r), code)?;
                self.mask(key_result)
            }
            Operand::Const(c @ 128..=208) => {
                let v = if c <= 192 {
                    i64::from(c) - 128
                } else {
                    192 - i64::from(c)
                };
                (constant(&mut self.b, v as u64), false)
            }
            Operand::Literal(literal) => (constant(&mut self.b, u64::from(literal)), false),
            _ => return None,
        })
    }

    /// Lane-mask meaning of a lane-width scalar operation.
    fn sop(&mut self, instruction: &Inst) -> Option<SopMasks> {
        let Fields::Sop {
            dst: target,
            src: source,
            ..
        } = &instruction.fields
        else {
            return None;
        };
        let width = if self.p.wave64 { "_b64" } else { "_b32" };
        let operation = instruction.name().strip_prefix("s_")?.strip_suffix(width)?;
        let target = match target {
            Some(Operand::Scalar { code, .. }) if *code != NULL => {
                self.key(|r| instruction.write(r), *code)
            }
            _ => None,
        };
        let exec_out = self.key(|r| instruction.write(r), EXEC);
        let (save, f) = match (
            operation.strip_suffix("_saveexec"),
            operation.strip_suffix("_wrexec"),
        ) {
            (Some(f), _) => (Some(true), f),
            (_, Some(f)) => (Some(false), f),
            _ => (None, operation),
        };
        let mut derived = exec_out.is_some() || save.is_some();
        let mut argument = |number: usize, l: &mut Self| {
            let (m, d) = l.operand(instruction, source.get(number)?)?;
            derived |= d;
            Some(m)
        };
        if let Some(saveexec) = save {
            let argument_result = argument(0, self)?;
            let exec = self.exec(instruction);
            let updated = self.combine(f, argument_result, exec)?;
            let stored = if saveexec { exec } else { updated };
            return Some(SopMasks {
                dst: target.map(|this_target| (this_target, stored)),
                exec: exec_out.map(|this_exec_out| (this_exec_out, updated)),
                derived,
                scc: Some(updated),
            });
        }
        let (result, scc) = match operation {
            "mov" => (argument(0, self)?, None),
            "not" => {
                let argument_result = argument(0, self)?;
                let not_result = self.b.not(argument_result);
                (not_result, Some(not_result))
            }
            "wqm" => {
                let argument_result = argument(0, self)?;
                let low = target.or(exec_out)?.0;
                let born = self.born(low);
                let atom_result = self.b.atom(Atom::Quad(low), born);
                let or_result = self.b.or(argument_result, atom_result);
                (or_result, Some(or_result))
            }
            "cselect" => {
                let (first, c) = (argument(0, self)?, argument(1, self)?);
                let scc = instruction.read(Reg::Scc)?;
                if self.clear_after_loop(scc) {
                    (c, None)
                } else {
                    let born = self.born(scc);
                    let u = self.b.atom(Atom::Uniform(scc), born);
                    (self.b.ite(u, first, c), None)
                }
            }
            _ => {
                let (first, c) = (argument(0, self)?, argument(1, self)?);
                let combine_result = self.combine(operation, first, c)?;
                (combine_result, Some(combine_result))
            }
        };
        Some(SopMasks {
            dst: target.map(|this_target| (this_target, result)),
            exec: exec_out.map(|this_exec_out| (this_exec_out, result)),
            derived,
            scc,
        })
    }

    /// Whether SCC value `scc` is clear wherever it is read: the instruction before an
    /// `s_cbranch_execnz` that closes a loop wrote it as "the EXEC it leaves is not
    /// empty" (`s_andn2_wrexec`, say), and the wave leaves `do { .. } while (EXEC)`
    /// with EXEC empty. A read inside the loop or behind another way out of it sees a
    /// join of this value, not the value itself.
    fn clear_after_loop(&self, scc: Value) -> bool {
        let Some(&(b, i)) = self.defs.get(&scc) else {
            return false;
        };
        let block = &self.p.blocks[b];
        let (Some(writer), Some(latest)) = (block.insts.get(i), block.insts.last()) else {
            return false;
        };
        let exec = writer.write(Reg::S(EXEC));
        let back = match block.exit {
            Exit::Branch { taken: claimed, .. } => self.index[claimed] <= self.index[b],
            _ => false,
        };
        back && i + 2 == block.insts.len()
            && exec.is_some()
            && latest.name() == "s_cbranch_execnz"
            && latest.read(Reg::S(EXEC)) == exec
            && (!self.p.wave64 || latest.read(Reg::S(EXEC + 1)) == writer.write(Reg::S(EXEC + 1)))
    }

    fn combine(&mut self, contents: &str, first: Bool, c: Bool) -> Option<Bool> {
        let second = &mut self.b;
        Some(match contents {
            "and" => second.and(first, c),
            "or" => second.or(first, c),
            "xor" => second.xor(first, c),
            "andn2" => {
                let nc = second.not(c);
                second.and(first, nc)
            }
            "orn2" => {
                let nc = second.not(c);
                second.or(first, nc)
            }
            "andn1" => {
                let na = second.not(first);
                second.and(na, c)
            }
            "orn1" => {
                let na = second.not(first);
                second.or(na, c)
            }
            "nand" => {
                let and_result = second.and(first, c);
                second.not(and_result)
            }
            "nor" => {
                let or_result = second.or(first, c);
                second.not(or_result)
            }
            "xnor" => {
                let xor_result = second.xor(first, c);
                second.not(xor_result)
            }
            _ => return None,
        })
    }

    /// Records the masks `inst` defines; `exec` is EXEC there, if known.
    fn step(&mut self, instruction: &Inst, exec: Option<Bool>) {
        let name = instruction.name();
        match &instruction.fields {
            Fields::Sop { src: source, .. } => {
                let mut takes_mask = false;
                for item in source {
                    if let Operand::Scalar { code, .. } = *item
                        && code != NULL
                        && let Some(k) = self.key(|r| instruction.read(r), code)
                    {
                        let phi = self.phis.contains_key(&k.0) || self.phis.contains_key(&k.1);
                        takes_mask |= self.masks.contains_key(&k) || phi && self.mask(k).1;
                    }
                }
                let touches_exec = instruction.write(Reg::S(EXEC)).is_some()
                    || instruction.read(Reg::S(EXEC)).is_some();
                if (takes_mask || touches_exec)
                    && let Some(r) = self.sop(instruction).filter(|item| item.derived)
                {
                    for (k, m) in r.dst.into_iter().chain(r.exec) {
                        self.masks.insert(k, m);
                        // EXEC itself holds the lanes that run here.
                        if r.exec.is_some_and(|this_exec| this_exec.0 == k)
                            || exec.is_some_and(|this_exec| self.b.implies(m, this_exec))
                        {
                            self.active.insert(k.0);
                        }
                    }
                    if let (Some(scc), Some(m)) = (instruction.write(Reg::Scc), r.scc) {
                        self.scc_lane.insert(scc, m);
                        // A kill: SCC is "the result is not zero", and `s_wqm` widens the
                        // result into EXEC past the branch on it.
                        if let (Some((k, d)), None) = (r.dst, r.exec)
                            && d == m
                            && self.quad_sources.contains(&k.0)
                        {
                            let born = self.born(k.0);
                            let atom_result = self.b.atom(Atom::QuadLive(k.0), born);
                            self.scc_quad.insert(scc, atom_result);
                        }
                    }
                }
                // `s_cmp_eq/lg` of a mask: "no lane differs" per lane.
                let width = if self.p.wave64 { "64" } else { "32" };
                if takes_mask
                    && let (Some(remainder), Some(scc)) =
                        (name.strip_prefix("s_cmp_"), instruction.write(Reg::Scc))
                    && remainder
                        .strip_suffix(width)
                        .is_some_and(|value| value == "eq_u" || value == "lg_u")
                    && let [first, c] = &source[..]
                    && let (Some((first, _)), Some((c, _))) = (
                        self.operand(instruction, first),
                        self.operand(instruction, c),
                    )
                {
                    let ne = self.b.xor(first, c);
                    let m = if remainder.starts_with("eq") {
                        self.b.not(ne)
                    } else {
                        ne
                    };
                    self.scc_lane.insert(scc, m);
                    if remainder.starts_with("eq") {
                        self.scc_every.insert(scc);
                    }
                }
                // `s_bcnt1` of a mask every running lane sees alike (EXEC under a scalar
                // condition, or EXEC itself): its SCC, "some lane is set", is each lane's own
                // bit. A branch on it then reads no ballot.
                if takes_mask
                    && name.starts_with("s_bcnt1_i32_b")
                    && let Some(scc) = instruction.write(Reg::Scc)
                    && let [a] = &source[..]
                    && let Some((m, true)) = self.operand(instruction, a)
                {
                    let this_exec = exec.unwrap_or(Bool::TRUE);
                    let owned = self.b.given(m, this_exec);
                    if self.b.implies(m, this_exec)
                        && self
                            .b
                            .support(owned)
                            .iter()
                            .all(|a| matches!(a, Atom::Uniform(_)))
                    {
                        self.scc_lane.insert(scc, owned);
                    }
                }
            }
            Fields::Valu(valu) => {
                let exec = self.exec(instruction);
                let lane = |l: &mut Self, this_key: Key| {
                    let born = l.born(this_key.0);
                    let atom_result = l.b.atom(Atom::Lane(this_key.0), born);
                    let and_result = l.b.and(exec, atom_result);
                    l.masks.insert(this_key, and_result);
                    l.active.insert(this_key.0);
                };
                // A select reads a mask nothing else may: a join of compare
                // results is resolved here, as for EXEC. A carry-in is only
                // recorded for `finish`: resolving its join would turn a
                // refusal into a per-lane phi, wrong after a divergent branch.
                if (name == "v_cndmask_b32" || name.contains("_co_ci_"))
                    && let Some(&Operand::Scalar { code, .. }) = valu.src.get(2)
                    && code != NULL
                    && let Some(k) = self.key(|r| instruction.read(r), code)
                {
                    if name == "v_cndmask_b32" {
                        self.mask(k);
                    } else {
                        self.seen.push(k);
                    }
                }
                if matches!(name, "v_div_fmas_f32" | "v_div_fmas_f64")
                    && let Some(k) = self.key(|r| instruction.read(r), VCC)
                {
                    self.mask(k);
                }
                if name.starts_with("v_cmpx") {
                    if let Some(k) = self.key(|r| instruction.write(r), EXEC) {
                        lane(self, k);
                    }
                } else {
                    let compare = valu.dst.filter(|_| name.starts_with("v_cmp"));
                    for operation in compare.iter().chain(&valu.carry) {
                        if let Operand::Scalar { code, .. } = *operation
                            && let Some(k) = self.key(|r| instruction.write(r), code)
                        {
                            lane(self, k);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// The per-lane condition under which a block's closing branch is taken.
    /// How the console decides the branch `inst` on a lane mask, in terms of the lanes' own
    /// `when` ([`Self::branch`]): taken when some lane's holds (`true`) or when every lane's
    /// does (`false`). `execnz`/`vccnz` ask for some set bit, `execz`/`vccz` for none; SCC
    /// of a mask operation is "some lane's bit is set", SCC of `s_cmp_eq` of two masks is
    /// "every lane's is" ([`Self::scc_every`]), and `scc0` branches on the opposite. None
    /// for a branch on a scalar condition.
    fn wave_kind(&self, instruction: &Inst) -> Option<bool> {
        match instruction.name() {
            "s_cbranch_execnz" | "s_cbranch_vccnz" => Some(true),
            "s_cbranch_execz" | "s_cbranch_vccz" => Some(false),
            n @ ("s_cbranch_scc0" | "s_cbranch_scc1") => {
                let scc = instruction.read(Reg::Scc)?;
                self.scc_lane.get(&scc)?;
                // set: SCC is 1 when some lane's bit is set (every lane's, for a compare)
                let every = self.scc_every.contains(&scc);
                Some((n == "s_cbranch_scc1") != every)
            }
            _ => None,
        }
    }

    fn branch(&mut self, number: usize, instruction: &Inst) -> Bool {
        let exec = self.exec(instruction);
        match instruction.name() {
            "s_cbranch_execz" => self.b.not(exec),
            "s_cbranch_execnz" => exec,
            n @ ("s_cbranch_vccz" | "s_cbranch_vccnz") => {
                let any = match self.key(|r| instruction.read(r), VCC) {
                    Some(k) if self.tests.contains(&number) => {
                        let born = self.born(k.0);
                        self.b.atom(Atom::Uniform(k.0), born)
                    }
                    Some(k) => {
                        let vcc = self.mask(k).0;
                        self.b.and(vcc, exec)
                    }
                    None => Bool::FALSE,
                };
                if n.ends_with("nz") {
                    any
                } else {
                    self.b.not(any)
                }
            }
            n => {
                let Some(scc) = instruction.read(Reg::Scc) else {
                    return Bool::FALSE;
                };
                let set = match self.scc_quad.get(&scc).or(self.scc_lane.get(&scc)) {
                    Some(&m) => m,
                    None => {
                        let born = self.born(scc);
                        self.b.atom(Atom::Uniform(scc), born)
                    }
                };
                if n == "s_cbranch_scc1" {
                    set
                } else {
                    self.b.not(set)
                }
            }
        }
    }

    /// What a lane knows on entering each block, to a fixpoint. A loop
    /// header forgets what the back edge says about atoms the loop redefines.
    fn paths(&mut self) -> Result<Vec<Bool>, ShaderError> {
        let block_count = self.p.blocks.len();
        let mut condition = vec![Bool::FALSE; block_count];
        let mut changed_at = vec![0u32; block_count];
        let mut done_at = vec![0u32; block_count];
        let mut timestamp = 1u32;
        if let Some(&record) = self.order.first() {
            condition[record] = Bool::TRUE;
            changed_at[record] = timestamp;
        }
        let mut forget_cache: Map<(Bool, usize), Bool> = Map::default();
        let mut forget_memo: Map<Bool, Bool> = Map::default();
        for _ in 0..MAX_ROUNDS {
            let mut modified = false;
            for this_index in 1..self.order.len() {
                let s = self.order[this_index];
                let d = done_at[s];
                if d != 0
                    && self.incoming[s]
                        .iter()
                        .all(|&(item, _)| changed_at[item] < d)
                {
                    continue;
                }
                let mut c = Bool::FALSE;
                for item in 0..self.incoming[s].len() {
                    let (q, claimed) = self.incoming[s][item];
                    let mut edge_result = self.edge(condition[q], q, claimed);
                    if this_index <= self.index[q] {
                        edge_result = *forget_cache
                            .entry((edge_result, this_index))
                            .or_insert_with(|| {
                                forget_memo.clear();
                                self.b.forget(edge_result, this_index, &mut forget_memo)
                            });
                    }
                    c = self.b.or(c, edge_result);
                }
                timestamp = timestamp.wrapping_add(1);
                done_at[s] = timestamp;
                if c != condition[s] {
                    condition[s] = c;
                    modified = true;
                    timestamp = timestamp.wrapping_add(1);
                    changed_at[s] = timestamp;
                }
            }
            if self.b.overflow {
                return Err(TOO_LARGE);
            }
            if !modified {
                return Ok(condition);
            }
        }
        Err(ShaderError::Isa {
            offset: 0,
            reason: "lane conditions do not settle",
        })
    }
}

const TOO_LARGE: ShaderError = ShaderError::Isa {
    offset: 0,
    reason: "lane conditions too large",
};

/// `ir::build` splits irreducible loops; checked again because everything
/// here assumes a reducible graph.
fn check_reducible(program: &Program, order: &[usize], index: &[usize]) -> Result<(), ShaderError> {
    match ir::irreducible_edge(&program.blocks, order, index) {
        Some((origin, _)) => Err(ShaderError::Unsupported {
            offset: program.blocks[origin].offset,
            what: "irreducible control flow",
        }),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem;

    fn next(current_state: &mut u64) -> u64 {
        *current_state ^= *current_state << 13;
        *current_state ^= *current_state >> 7;
        *current_state ^= *current_state << 17;
        *current_state
    }

    struct Reference {
        nodes: Vec<(u32, u32, u32)>,
        unique: HashMap<(u32, u32, u32), u32>,
        memo: HashMap<(u32, u32, u32), u32>,
    }

    impl Reference {
        fn new() -> Self {
            Reference {
                nodes: vec![(TERMINAL, 0, 0), (TERMINAL, 1, 1)],
                unique: HashMap::default(),
                memo: HashMap::default(),
            }
        }

        fn mk(&mut self, number: u32, low: u32, high: u32) -> u32 {
            if low == high {
                return low;
            }
            if let Some(&b) = self.unique.get(&(number, low, high)) {
                return b;
            }
            let b = self.nodes.len() as u32;
            self.nodes.push((number, low, high));
            self.unique.insert((number, low, high), b);
            b
        }

        fn ite(&mut self, number: u32, g: u32, this_number: u32) -> u32 {
            if number == 1 || g == this_number {
                return g;
            }
            if number == 0 {
                return this_number;
            }
            if (g, this_number) == (1, 0) {
                return number;
            }
            if let Some(&r) = self.memo.get(&(number, g, this_number)) {
                return r;
            }
            let top = |b: u32| self.nodes[b as usize].0;
            let v = top(number).min(top(g)).min(top(this_number));
            let split = |s: &Self, b: u32| match s.nodes[b as usize] {
                (bv, low, high) if bv == v => (low, high),
                _ => (b, b),
            };
            let ((f0, f1), (g0, g1), (h0, h1)) = (
                split(self, number),
                split(self, g),
                split(self, this_number),
            );
            let low = self.ite(f0, g0, h0);
            let high = self.ite(f1, g1, h1);
            let r = self.mk(v, low, high);
            self.memo.insert((number, g, this_number), r);
            r
        }
    }

    fn same_as_reference(
        bools: &mut Bools,
        random_seed: u64,
        atoms: u32,
        steps: usize,
        wipe: usize,
    ) {
        let mut current_state = random_seed;
        let mut reference = Reference::new();
        let mut pool: Vec<Bool> = vec![Bool::FALSE, Bool::TRUE];
        for index in 0..atoms {
            let x = bools.atom(Atom::Lane(Value(index)), index as usize);
            assert_eq!(x.0, reference.mk(index, 0, 1));
            pool.push(x);
        }
        for step in 1..=steps {
            let mut choice = || pool[next(&mut current_state) as usize % pool.len()];
            let (f, g, h) = (choice(), choice(), choice());
            let (actual, expected) = match next(&mut current_state) % 4 {
                0 => (bools.and(f, g), reference.ite(f.0, g.0, 0)),
                1 => (bools.or(f, g), reference.ite(f.0, 1, g.0)),
                2 => {
                    let ng = reference.ite(g.0, 0, 1);
                    (bools.xor(f, g), reference.ite(f.0, ng, g.0))
                }
                _ => (bools.ite(f, g, h), reference.ite(f.0, g.0, h.0)),
            };
            assert_eq!(actual.0, expected, "step {step}");
            pool.push(actual);
            if step % wipe == 0 {
                bools.memo.fill([u32::MAX; 4]);
            }
            if reference.nodes.len() > MAX_NODES / 8 {
                break;
            }
        }
        let nodes: Vec<(u32, u32, u32)> = bools
            .nodes
            .iter()
            .map(|&(item, low, high)| (item, low.0, high.0))
            .collect();
        assert_eq!(nodes, reference.nodes);
        assert!(!bools.overflowed());
    }

    fn unique_holds_every_node(bools: &mut Bools) {
        let total = bools.nodes.len();
        for index in 2..total {
            let (v, low, high) = bools.nodes[index];
            assert_eq!(bools.mk(v, low, high), Bool(index as u32));
        }
        assert_eq!(bools.nodes.len(), total, "a node made again");
        let mut retained = vec![false; total];
        for &slot in bools.unique.iter().filter(|&&this_unique| this_unique != 0) {
            let n = (slot & ((1 << NODE_BITS) - 1)) as usize;
            let (v, low, high) = bools.nodes[n];
            let expected =
                unique_slot::<NODE_BITS>(unique_hash::<NODE_BITS>(v, low, high), Bool(n as u32));
            assert_eq!(slot, expected, "node {n} mistagged");
            let again = mem::replace(&mut retained[n], true);
            assert!(!again, "node {n} held twice");
        }
        assert!(!retained[0] && !retained[1], "a constant held");
        assert!(retained[2..].iter().all(|&item| item), "a node not held");
        let (consumed, slots) = (total - 2, bools.unique.len());
        assert!(2 * consumed <= slots, "{consumed} nodes in {slots} slots");
    }

    #[test]
    fn nodes_are_numbered_as_with_maps() {
        let mut bools = Bools::new();
        same_as_reference(&mut bools, 0x9E37_79B9_7F4A_7C15, 12, 20_000, usize::MAX);
        assert!(
            bools.nodes.len() > 16 * UNIQUE_MIN,
            "{} nodes",
            bools.nodes.len()
        );
        assert!(bools.memo.len() > MEMO_MIN);
        unique_holds_every_node(&mut bools);
    }

    #[test]
    fn a_memo_that_forgets_makes_no_other_node() {
        let mut bools = Bools::new();
        same_as_reference(&mut bools, 0xD1B5_4A32_D192_ED03, 10, 5_000, 7);
        unique_holds_every_node(&mut bools);
    }

    #[test]
    fn cleared_is_new() {
        let mut bools = Bools::new();
        same_as_reference(&mut bools, 0xA076_1D64_78BD_642F, 12, 10_000, usize::MAX);
        bools.clear();
        assert_eq!(bools.nodes.len(), 2);
        assert!(
            bools.unique.iter().all(|&this_unique| this_unique == 0)
                && bools.memo.iter().all(|this_memo| this_memo[0] == u32::MAX)
        );
        same_as_reference(&mut bools, 0xE703_7ED1_A0B4_28DB, 9, 4_000, usize::MAX);
        unique_holds_every_node(&mut bools);
        let mut renewed = Bools::new();
        same_as_reference(&mut renewed, 0xE703_7ED1_A0B4_28DB, 9, 4_000, usize::MAX);
        assert_eq!(bools.nodes, renewed.nodes);
    }

    #[test]
    fn same_nodes_keeps_the_numbering() {
        let mut bools = Bools::new();
        same_as_reference(&mut bools, 0x8EBC_6AF0_9C88_C6E3, 8, 3_000, usize::MAX);
        let mut same_nodes_result = bools.same_nodes();
        unique_holds_every_node(&mut same_nodes_result);
        let n = bools.nodes.len() as u32;
        let (x, y) = (Bool(n - 1), Bool(n - 2));
        assert_eq!(bools.xor(x, y), same_nodes_result.xor(x, y));
        assert_eq!(bools.nodes, same_nodes_result.nodes);
    }

    #[test]
    fn meets_keep_each_condition_set_by_its_words() {
        let workload: Vec<u32> = (0..9)
            .map(|index| 0x9E37_79B9u32.wrapping_mul(index + 1))
            .collect();
        let mut visited = Meets::default();
        for len in 0..=6 {
            let cut = &workload[3..3 + len];
            assert!(!visited.contains(cut), "length {len}");
            visited.insert(cut);
            visited.insert(cut);
            assert!(visited.contains(cut), "length {len}");
        }
        assert_eq!(visited.len(), 7);
        for len in 0..=6 {
            let padded: Vec<u32> = workload[3..3 + len].iter().copied().chain([0]).collect();
            assert!(!visited.contains(&padded[..]), "length {len} and a zero");
        }
        let many: Vec<Vec<u32>> = (0..500u32)
            .map(|index| vec![index, index.wrapping_mul(0x9E37_79B9), 7])
            .collect();
        for set in &many {
            visited.insert(set);
        }
        assert_eq!(visited.len(), 507);
        assert!(many.iter().all(|set| visited.contains(set)));
        assert!(!visited.contains(&[500, 500u32.wrapping_mul(0x9E37_79B9), 7]));
    }
}

#[cfg(test)]
mod live_quads_tls_tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    #[test]
    fn without_live_quads_restores_on_unwind() {
        assert!(LIVE_QUADS.get());
        let catch_unwind_result = catch_unwind(AssertUnwindSafe(|| {
            without_live_quads(|| {
                assert!(!LIVE_QUADS.get());
                panic!("live quads unwind");
            })
        }));
        assert!(catch_unwind_result.is_err());
        assert!(LIVE_QUADS.get());
    }
}
