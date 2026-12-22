//! Automated Blackwell (`sm_120` / `GB202`) register-pressure & uniform-register
//! relief passes (`VELO_BLACKWELL_REG_OPT`).
//!
//! Combines four bit-exact (`0` ULP) SSA passes targeting the `1.5x-5.1x` RDNA 2
//! VGPR+SGPR -> Blackwell vector GPR inflation across the 2,527-shader corpus:
//!
//! 1. `sink_stage_inputs`: Sinks `dx.op.loadInput.*` (and their immediate
//!    `Bitcast`/`ZExt` casts) down to the dominator-tree LCA of their uses
//!    without entering deeper loops or moving across derivative/wave ops.
//! 2. `fuse_cbuffer_rows`: Decomposes row-aligned constant-buffer byte
//!    addresses into 16-byte-aligned base terms + constant offset, folds
//!    dynamic dword-lane extracts (`ubfe(2,2,at)` / `(at >> 2) & 3`) to
//!    constants, and CSEs dominated `dx.op.cbufferLoadLegacy.*` row loads.
//! 3. `relieve_pressure_remat`: Uses exact liveness peak analysis
//!    (`pressure::Pressure`) to rematerialize cheap 32-bit integer arithmetic
//!    across long intra-block live ranges (`split_integer_lifetime`) without
//!    extending any operand's lifetime, plus high-pressure host-CBV remat.
//! 4. `promote_uniform_registers`: On high-pressure shaders (`peak >= 80` GPRs),
//!    inserts canonical `dx.op.waveReadLaneFirst.{i32,f32}` at proven
//!    wave-uniform (`UniformAnalysis`) non-CBV load / uniform-PHI boundaries
//!    feeding divergent or cross-block consumers so NVVM promotes those chains
//!    into Blackwell's 64 hardware Uniform Registers (`UR0..UR63`) instead of
//!    burning per-lane vector GPRs (capped at 24 promotions per shader).

use crate::det::{HashMap, HashSet};
use std::env;
use std::fs;
use std::mem;
use std::sync::Arc;
use std::sync::OnceLock;

use super::pressure::{HALF_REG, Pressure};
use super::*;

/// Hardware-verified per-shader Blackwell `sm_120` optimization profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlackwellRegProfile {
    Stock,
    NoUr,
    I32Ur,
    F32I32Ur,
    UrOnly,
    SinkRematHigh,
    F32UrAggr,
    UrRematCombo,
}

impl BlackwellRegProfile {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Stock => "stock",
            Self::NoUr => "no-ur",
            Self::I32Ur => "i32-ur",
            Self::F32I32Ur => "f32-i32-ur",
            Self::UrOnly => "ur-only",
            Self::SinkRematHigh => "sink-remat-high",
            Self::F32UrAggr => "f32-ur-aggr",
            Self::UrRematCombo => "ur-remat-combo",
        }
    }

    pub(crate) fn parse_name(contents: &str) -> Option<Self> {
        match contents.trim().to_ascii_lowercase().as_str() {
            "stock" | "off" | "0" => Some(Self::Stock),
            "no-ur" | "no_ur" | "nour" => Some(Self::NoUr),
            "i32-ur" | "i32_ur" | "i32ur" | "all" => Some(Self::I32Ur),
            "f32-i32-ur" | "f32_i32_ur" | "f32i32ur" | "v1" => Some(Self::F32I32Ur),
            "ur-only" | "ur_only" | "ur" => Some(Self::UrOnly),
            "sink-remat-high" | "sink_remat_high" => Some(Self::SinkRematHigh),
            "f32-ur-aggr" | "f32_ur_aggr" => Some(Self::F32UrAggr),
            "ur-remat-combo" | "ur_remat_combo" => Some(Self::UrRematCombo),
            _ => None,
        }
    }

    pub(crate) const fn config(self) -> BlackwellRegConfig {
        match self {
            Self::Stock => BlackwellRegConfig::OFF,
            Self::NoUr => BlackwellRegConfig {
                sink_inputs: true,
                sink_deep: false,
                fuse_cbv: true,
                remat: true,
                remat_high: false,
                ur_promote: false,
                ur_allow_f32: false,
                ur_aggr: false,
                ur_cap: 0,
                auto_table: false,
            },
            Self::I32Ur => BlackwellRegConfig {
                sink_inputs: true,
                sink_deep: false,
                fuse_cbv: true,
                remat: true,
                remat_high: false,
                ur_promote: true,
                ur_allow_f32: false,
                ur_aggr: false,
                ur_cap: UR_MAX_PROMOTIONS_I32,
                auto_table: false,
            },
            Self::F32I32Ur => BlackwellRegConfig {
                sink_inputs: true,
                sink_deep: false,
                fuse_cbv: true,
                remat: true,
                remat_high: false,
                ur_promote: true,
                ur_allow_f32: true,
                ur_aggr: false,
                ur_cap: UR_MAX_PROMOTIONS_F32_I32,
                auto_table: false,
            },
            Self::UrOnly => BlackwellRegConfig {
                sink_inputs: false,
                sink_deep: false,
                fuse_cbv: false,
                remat: false,
                remat_high: false,
                ur_promote: true,
                ur_allow_f32: true,
                ur_aggr: false,
                ur_cap: UR_MAX_PROMOTIONS_F32_I32,
                auto_table: false,
            },
            Self::SinkRematHigh => BlackwellRegConfig {
                sink_inputs: true,
                sink_deep: true,
                fuse_cbv: true,
                remat: true,
                remat_high: true,
                ur_promote: false,
                ur_allow_f32: false,
                ur_aggr: false,
                ur_cap: 0,
                auto_table: false,
            },
            Self::F32UrAggr => BlackwellRegConfig {
                sink_inputs: false,
                sink_deep: false,
                fuse_cbv: false,
                remat: false,
                remat_high: false,
                ur_promote: true,
                ur_allow_f32: true,
                ur_aggr: true,
                ur_cap: UR_MAX_PROMOTIONS_AGGR,
                auto_table: false,
            },
            Self::UrRematCombo => BlackwellRegConfig {
                sink_inputs: true,
                sink_deep: true,
                fuse_cbv: true,
                remat: true,
                remat_high: true,
                ur_promote: true,
                ur_allow_f32: true,
                ur_aggr: true,
                ur_cap: UR_MAX_PROMOTIONS_AGGR,
                auto_table: false,
            },
        }
    }
}

/// Hardware-verified Blackwell `sm_120` (RTX PRO 6000 / `GB202`, driver `595.97`,
/// `nv-sass-runner.exe` + `dxv` PASS) per-shader profile table consulted by
/// `VELO_BLACKWELL_REG_OPT=auto` (and `=1`).
///
/// Strictly sorted by ascending 64-bit shader hash (`by_hash::hash`). Unlisted
/// shaders stay at [`BlackwellRegProfile::Stock`] (0 byte diff, 0 regression).
pub(crate) const BLACKWELL_CLIFF_TABLE: &[(u64, BlackwellRegProfile)] =
    include!("blackwell_cliff_table.rs");

struct OverrideCliffTable {
    entries: Vec<(u64, BlackwellRegProfile)>,
    digest: [u8; 32],
}

impl OverrideCliffTable {
    fn from_entries(mut entries: Vec<(u64, BlackwellRegProfile)>) -> Self {
        entries.sort_by_key(|&(item, _)| item);
        let mut dedup: Vec<(u64, BlackwellRegProfile)> = Vec::with_capacity(entries.len());
        for (h, prof) in entries {
            if let Some(latest) = dedup.last_mut()
                && latest.0 == h
            {
                latest.1 = prof;
            } else {
                dedup.push((h, prof));
            }
        }
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"velo-blackwell-reg-table-v1");
        for &(item, prof) in &dedup {
            hasher.update(&item.to_le_bytes());
            hasher.update(prof.as_str().as_bytes());
            hasher.update(&[0]);
        }
        Self {
            entries: dedup,
            digest: *hasher.finalize().as_bytes(),
        }
    }

    fn parse_tsv(contents: &str) -> Self {
        let mut entries = Vec::new();
        for raw_line in contents.trim_start_matches('\u{feff}').lines() {
            let text_line = raw_line.split('#').next().unwrap_or("").trim();
            if text_line.is_empty() {
                continue;
            }
            let mut pieces = text_line.split_whitespace();
            let (Some(h_text), Some(p_text)) = (pieces.next(), pieces.next()) else {
                continue;
            };
            let hex = h_text
                .strip_prefix("0x")
                .or_else(|| h_text.strip_prefix("0X"))
                .unwrap_or(h_text)
                .replace('_', "");
            let Ok(digest) = u64::from_str_radix(&hex, 16) else {
                continue;
            };
            let Some(prof) = BlackwellRegProfile::parse_name(p_text) else {
                continue;
            };
            entries.push((digest, prof));
        }
        Self::from_entries(entries)
    }

    fn lookup(&self, digest: u64) -> BlackwellRegProfile {
        match self.entries.binary_search_by_key(&digest, |&(h, _)| h) {
            Ok(index) => self.entries[index].1,
            Err(_) => BlackwellRegProfile::Stock,
        }
    }
}

thread_local! {
    static BLACKWELL_REG_TABLE_TLS: std::cell::RefCell<Option<std::sync::Arc<OverrideCliffTable>>> =
        const { std::cell::RefCell::new(None) };
}

fn env_override_cliff_table() -> Option<&'static OverrideCliffTable> {
    static TABLE: OnceLock<Option<OverrideCliffTable>> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            let file_path = env::var_os("VELO_BLACKWELL_REG_TABLE")?;
            if file_path.is_empty() {
                return None;
            }
            let contents = fs::read_to_string(&file_path).ok()?;
            Some(OverrideCliffTable::parse_tsv(&contents))
        })
        .as_ref()
}

/// Digest of the active `VELO_BLACKWELL_REG_TABLE=<path.tsv>` runtime override
/// (or thread-local test override), or `None` when using the compiled-in table.
pub fn blackwell_reg_table_digest() -> Option<[u8; 32]> {
    if let Some(d) = BLACKWELL_REG_TABLE_TLS.with(|c| c.borrow().as_ref().map(|item| item.digest)) {
        return Some(d);
    }
    env_override_cliff_table().map(|item| item.digest)
}

/// Scoped runtime override of the `VELO_BLACKWELL_REG_TABLE` lookup table for tests.
pub fn with_blackwell_reg_table<R>(tsv: Option<&str>, callback: impl FnOnce() -> R) -> R {
    struct Guard(Option<Arc<OverrideCliffTable>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            BLACKWELL_REG_TABLE_TLS.with(|c| {
                *c.borrow_mut() = self.0.take();
            });
        }
    }
    let following = tsv.map(|this_tsv| Arc::new(OverrideCliffTable::parse_tsv(this_tsv)));
    let previous = BLACKWELL_REG_TABLE_TLS.with(|c| mem::replace(&mut *c.borrow_mut(), following));
    let _guard = Guard(previous);
    callback()
}

#[inline]
pub(crate) fn lookup_cliff_profile(digest: u64) -> BlackwellRegProfile {
    if let Some(prof) =
        BLACKWELL_REG_TABLE_TLS.with(|c| c.borrow().as_ref().map(|item| item.lookup(digest)))
    {
        return prof;
    }
    if let Some(table) = env_override_cliff_table() {
        return table.lookup(digest);
    }
    match BLACKWELL_CLIFF_TABLE.binary_search_by_key(&digest, |&(h, _)| h) {
        Ok(index) => BLACKWELL_CLIFF_TABLE[index].1,
        Err(_) => BlackwellRegProfile::Stock,
    }
}

/// Returns `(hash, profile_name)` pairs for every entry in [`BLACKWELL_CLIFF_TABLE`].
pub fn blackwell_cliff_table_entries() -> Vec<(u64, &'static str)> {
    BLACKWELL_CLIFF_TABLE
        .iter()
        .map(|&(item, prof)| (item, prof.as_str()))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct BlackwellRegConfig {
    pub sink_inputs: bool,
    pub sink_deep: bool,
    pub fuse_cbv: bool,
    pub remat: bool,
    pub remat_high: bool,
    pub ur_promote: bool,
    pub ur_allow_f32: bool,
    pub ur_aggr: bool,
    pub ur_cap: usize,
    pub auto_table: bool,
}

impl BlackwellRegConfig {
    pub(crate) const OFF: Self = Self {
        sink_inputs: false,
        sink_deep: false,
        fuse_cbv: false,
        remat: false,
        remat_high: false,
        ur_promote: false,
        ur_allow_f32: false,
        ur_aggr: false,
        ur_cap: 0,
        auto_table: false,
    };

    pub(crate) const AUTO: Self = Self {
        sink_inputs: false,
        sink_deep: false,
        fuse_cbv: false,
        remat: false,
        remat_high: false,
        ur_promote: false,
        ur_allow_f32: false,
        ur_aggr: false,
        ur_cap: 0,
        auto_table: true,
    };

    pub(crate) const fn any(self) -> bool {
        self.sink_inputs || self.sink_deep || self.fuse_cbv || self.remat || self.ur_promote
    }

    pub(crate) fn resolve_for_hash(self, digest: u64) -> Self {
        if self.auto_table {
            return lookup_cliff_profile(digest).config();
        }
        self
    }

    pub(crate) fn parse(contents: Option<&str>) -> Self {
        let Some(value) = contents.map(str::trim).filter(|item| !item.is_empty()) else {
            return Self::OFF;
        };
        let lower = value.to_ascii_lowercase();
        match lower.as_str() {
            "0" | "off" | "false" | "no" | "stock" => Self::OFF,
            "auto" | "1" | "on" | "true" | "yes" => Self::AUTO,
            _ => {
                if let Some(prof) = BlackwellRegProfile::parse_name(&lower) {
                    return prof.config();
                }
                let mut cfg = Self::OFF;
                for tok in lower.split(',') {
                    match tok.trim() {
                        "auto" | "1" => return Self::AUTO,
                        "stock" | "off" | "0" => return Self::OFF,
                        "sink" | "sink_inputs" => cfg.sink_inputs = true,
                        "deep" | "sink_deep" | "sink-deep" => {
                            cfg.sink_inputs = true;
                            cfg.sink_deep = true;
                        }
                        "cbv" | "fuse_cbv" => cfg.fuse_cbv = true,
                        "remat" => cfg.remat = true,
                        "remat-high" | "remat_high" => {
                            cfg.remat = true;
                            cfg.remat_high = true;
                        }
                        "ur" | "ur_promote" => {
                            cfg.ur_promote = true;
                            if cfg.ur_cap == 0 {
                                cfg.ur_cap = UR_MAX_PROMOTIONS_I32;
                            }
                        }
                        "f32" | "ur_f32" => {
                            cfg.ur_promote = true;
                            cfg.ur_allow_f32 = true;
                            cfg.ur_cap = cfg.ur_cap.max(UR_MAX_PROMOTIONS_F32_I32);
                        }
                        "ur-aggr" | "ur_aggr" => {
                            cfg.ur_promote = true;
                            cfg.ur_allow_f32 = true;
                            cfg.ur_aggr = true;
                            cfg.ur_cap = UR_MAX_PROMOTIONS_AGGR;
                        }
                        another => {
                            if let Some(prof) = BlackwellRegProfile::parse_name(another) {
                                return prof.config();
                            }
                        }
                    }
                }
                cfg
            }
        }
    }
}

const UR_PEAK_THRESHOLD_I32: usize = 100 * HALF_REG;
const UR_MESH_PEAK_THRESHOLD_I32: usize = 72 * HALF_REG;
const UR_PEAK_THRESHOLD_F32: usize = 80 * HALF_REG;
const UR_MESH_PEAK_THRESHOLD_F32: usize = 64 * HALF_REG;
const UR_PEAK_THRESHOLD_AGGR: usize = 56 * HALF_REG;
const UR_MESH_PEAK_THRESHOLD_AGGR: usize = 48 * HALF_REG;
const UR_MAX_PROMOTIONS_I32: usize = 16;
const UR_MAX_PROMOTIONS_F32_I32: usize = 48;
const UR_MAX_PROMOTIONS_AGGR: usize = 60;
const CBV_REMAT_HIGH_THRESHOLD: usize = 56 * HALF_REG;

impl Module {
    /// Returns true if the instruction is provably a multiple of `2^bits`.
    fn bw_low_bits_zero(&self, v: V, bit_pattern: u32, depth: u32) -> bool {
        if bit_pattern == 0 {
            return true;
        }
        if let Some((_, k)) = self.int_k(v) {
            return (k & ((1u64 << bit_pattern) - 1)) == 0;
        }
        if depth == 0 {
            return false;
        }
        let V::Inst(instruction) = v else {
            return false;
        };
        match self.insts[instruction as usize].op {
            Op::Bin(Bin::Shl, _, by, _) => self
                .int_k(by)
                .is_some_and(|(_, s)| s >= u64::from(bit_pattern) && s < 32),
            Op::Bin(Bin::And, left, right, _) => {
                self.bw_low_bits_zero(left, bit_pattern, depth - 1)
                    || self.bw_low_bits_zero(right, bit_pattern, depth - 1)
            }
            Op::Bin(Bin::Add | Bin::Sub | Bin::Or | Bin::Xor, left, right, _) => {
                self.bw_low_bits_zero(left, bit_pattern, depth - 1)
                    && self.bw_low_bits_zero(right, bit_pattern, depth - 1)
            }
            Op::Bin(Bin::Mul, left, right, _) => {
                self.bw_low_bits_zero(left, bit_pattern, depth - 1)
                    || self.bw_low_bits_zero(right, bit_pattern, depth - 1)
            }
            Op::Select(_, t, f) => {
                self.bw_low_bits_zero(t, bit_pattern, depth - 1)
                    && self.bw_low_bits_zero(f, bit_pattern, depth - 1)
            }
            _ => false,
        }
    }

    fn bw_split_wrapping_sum(&self, v: V, depth: u32, terms: &mut Vec<V>, displacement: &mut u32) {
        if let Some((32, k)) = self.int_k(v) {
            *displacement = displacement.wrapping_add(k as u32);
            return;
        }
        if depth > 0
            && let V::Inst(instruction) = v
        {
            match self.insts[instruction as usize].op {
                Op::Bin(Bin::Add, left, right, _) => {
                    self.bw_split_wrapping_sum(left, depth - 1, terms, displacement);
                    self.bw_split_wrapping_sum(right, depth - 1, terms, displacement);
                    return;
                }
                Op::Bin(Bin::Or, left, right, _) => {
                    if let Some((32, k)) = self.int_k(right)
                        && k != 0
                        && k < 16
                        && self.bw_low_bits_zero(left, 4, depth - 1)
                    {
                        *displacement = displacement.wrapping_add(k as u32);
                        self.bw_split_wrapping_sum(left, depth - 1, terms, displacement);
                        return;
                    }
                    if let Some((32, k)) = self.int_k(left)
                        && k != 0
                        && k < 16
                        && self.bw_low_bits_zero(right, 4, depth - 1)
                    {
                        *displacement = displacement.wrapping_add(k as u32);
                        self.bw_split_wrapping_sum(right, depth - 1, terms, displacement);
                        return;
                    }
                }
                _ => {}
            }
        }
        terms.push(v);
    }

    fn bw_row_aligned_address(&self, location: V) -> Option<(Vec<V>, u32)> {
        let mut terms = Vec::new();
        let mut displacement = 0u32;
        self.bw_split_wrapping_sum(location, 6, &mut terms, &mut displacement);
        if terms.is_empty() || !terms.iter().all(|&term| self.bw_low_bits_zero(term, 4, 6)) {
            return None;
        }
        terms.sort_unstable();
        Some((terms, displacement))
    }

    /// Pass 2: Fuses row-aligned `dx.op.cbufferLoadLegacy.*` loads across
    /// dominated blocks and folds constant dword-lane extracts (`ubfe(2,2,at)` /
    /// `(at >> 2) & 3`).
    pub(super) fn fuse_cbuffer_rows(&mut self, cross_block: bool) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let is_row_read: Vec<bool> = self
            .funcs
            .iter()
            .map(|function| function.name.starts_with("dx.op.cbufferLoadLegacy."))
            .collect();
        if !is_row_read.iter().any(|&r| r) {
            return false;
        }
        let tree = self.dominator_tree();
        let mut replacement: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut visited: HashMap<(u32, V, Vec<V>, u32), Vec<(u32, usize)>> = HashMap::default();
        let mut dwords: Vec<(u32, u32)> = Vec::new();
        for &b in &tree.order {
            for &item in &self.blocks[b].body {
                match &self.insts[item as usize].op {
                    Op::Call(f, arguments)
                        if self.funcs[*f as usize].name == "dx.op.tertiary.i32" =>
                    {
                        if let &[opcode, width, by, location] = arguments.as_slice()
                            && self.int_k(opcode) == Some((32, 52))
                            && self.int_k(width) == Some((32, 2))
                            && self.int_k(by) == Some((32, 2))
                            && let Some((_, displacement)) = self.bw_row_aligned_address(location)
                        {
                            dwords.push((item, (displacement >> 2) & 3));
                        }
                    }
                    Op::Call(f, arguments) if is_row_read[*f as usize] => {
                        let &[_, raw_handle, table_row] = arguments.as_slice() else {
                            continue;
                        };
                        let location = match table_row {
                            V::Inst(rid) => match &self.insts[rid as usize].op {
                                &Op::Bin(Bin::LShr, location, by, _)
                                    if self.int_k(by) == Some((32, 4)) =>
                                {
                                    location
                                }
                                Op::Call(g, a)
                                    if self.funcs[*g as usize].name == "dx.op.tertiary.i32"
                                        && a.len() == 4
                                        && self.int_k(a[0]) == Some((32, 52))
                                        && self.int_k(a[1]) == Some((32, 28))
                                        && self.int_k(a[2]) == Some((32, 4)) =>
                                {
                                    a[3]
                                }
                                _ => continue,
                            },
                            _ => continue,
                        };
                        let Some((terms, displacement)) = self.bw_row_aligned_address(location)
                        else {
                            continue;
                        };
                        let reads = visited
                            .entry((*f, raw_handle, terms, displacement >> 4))
                            .or_default();
                        let earlier = reads.iter().find(|&&(_, at_b)| {
                            at_b == b || (cross_block && Self::dominates(&tree.idom, at_b, b))
                        });
                        match earlier {
                            Some(&(first, _)) => replacement[item as usize] = Some(V::Inst(first)),
                            None => reads.push((item, b)),
                        }
                    }
                    &Op::Bin(Bin::And, x, y, _) => {
                        let (shifted, bit_mask) = if self.int_k(y).is_some() {
                            (x, y)
                        } else {
                            (y, x)
                        };
                        if self.int_k(bit_mask) != Some((32, 3)) {
                            continue;
                        }
                        let V::Inst(sid) = shifted else { continue };
                        let Op::Bin(Bin::LShr, location, by, _) = self.insts[sid as usize].op
                        else {
                            continue;
                        };
                        if self.int_k(by) != Some((32, 2)) {
                            continue;
                        }
                        if let Some((_, displacement)) = self.bw_row_aligned_address(location) {
                            dwords.push((item, (displacement >> 2) & 3));
                        }
                    }
                    _ => {}
                }
            }
        }
        for (i, dword) in dwords {
            replacement[i as usize] = Some(self.i32(dword));
        }
        if replacement.iter().all(Option::is_none) {
            return false;
        }
        for block in &mut self.blocks {
            block
                .body
                .retain(|&this_body| replacement[this_body as usize].is_none());
        }
        self.apply_replacements(&replacement);
        true
    }

    fn apply_replacements(&mut self, replacement: &[Option<V>]) {
        let resolve_v = |mut v: V| -> V {
            let mut hops = 0;
            while let V::Inst(instruction) = v {
                if hops >= 32 {
                    break;
                }
                if let Some(following) = replacement
                    .get(instruction as usize)
                    .and_then(|value| *value)
                {
                    v = following;
                    hops += 1;
                } else {
                    break;
                }
            }
            v
        };
        for block in &mut self.blocks {
            for &identifier in block.phis.iter().chain(&block.body) {
                map_operands(&mut self.insts[identifier as usize].op, |v| resolve_v(v));
            }
            if let Some(Term::CondBr(ref mut c, _, _)) = block.term {
                *c = resolve_v(*c);
            }
        }
    }

    fn bw_loop_depths(&self, tree: &Tree) -> Vec<u32> {
        let block_count = self.blocks.len();
        let mut depth = vec![0u32; block_count];
        let mut predicates = vec![Vec::new(); block_count];
        for &item in &tree.order {
            for &this_item in successors(self.blocks[item].term).iter() {
                predicates[this_item].push(item);
            }
        }
        for &item in &tree.order {
            for &this_item in successors(self.blocks[item].term).iter() {
                if !Self::dominates(&tree.idom, this_item, item) {
                    continue;
                }
                let mut in_loop = vec![false; block_count];
                in_loop[this_item] = true;
                let mut workload = Vec::new();
                if !in_loop[item] {
                    in_loop[item] = true;
                    workload.push(item);
                }
                while let Some(current) = workload.pop() {
                    for &inner_item in &predicates[current] {
                        if !in_loop[inner_item] {
                            in_loop[inner_item] = true;
                            workload.push(inner_item);
                        }
                    }
                }
                for (block, &inside) in in_loop.iter().enumerate() {
                    if inside {
                        depth[block] += 1;
                    }
                }
            }
        }
        depth
    }

    fn bw_lane_local_use(&self, identifier: u32) -> bool {
        match &self.insts[identifier as usize].op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
            Op::Call(f, _) => {
                let name = self.funcs[*f as usize].name.as_str();
                name.starts_with("dx.op.storeOutput.")
                    || name.starts_with("dx.op.unary.")
                    || name.starts_with("dx.op.binary.")
                    || name.starts_with("dx.op.tertiary.")
                    || name.starts_with("dx.op.dot")
                    || name.starts_with("dx.op.isSpecialFloat.")
                    || name.starts_with("dx.op.saturate.")
                    || name.starts_with("dx.op.makeDouble.")
                    || name.starts_with("dx.op.splitDouble.")
            }
            _ => false,
        }
    }

    /// Pass 1: Sinks `dx.op.loadInput.*` (and their immediate `Bitcast`/`ZExt`
    /// casts) down to the LCA of their uses without entering deeper loops or
    /// crossing derivative/wave/memory uses.
    pub(super) fn sink_stage_inputs(&mut self) -> bool {
        if self.blocks.len() < 2 {
            return false;
        }
        let is_input: Vec<bool> = self
            .funcs
            .iter()
            .map(|function| function.name.starts_with("dx.op.loadInput."))
            .collect();
        if !is_input.iter().any(|&this_is_input| this_is_input) {
            return false;
        }
        let tree = self.dominator_tree();
        let loop_depth = self.bw_loop_depths(&tree);
        let reached = |number: usize| {
            number == 0
                || tree
                    .idom
                    .get(number)
                    .is_some_and(|&value| value != usize::MAX)
        };
        let mut any_changed = false;
        for round in 0..2 {
            let instruction_count = self.insts.len();
            let input_call = |m: &Self, v: V| matches!(v, V::Inst(u) if matches!(m.insts[u as usize].op, Op::Call(f, _) if is_input[f as usize]));
            let movable = |m: &Self, identifier: u32| match &m.insts[identifier as usize].op {
                Op::Call(f, arguments) => {
                    round == 1
                        && is_input[*f as usize]
                        && arguments.iter().all(|v| matches!(v, V::Const(_)))
                }
                &Op::Cast(Cast::Bitcast | Cast::ZExt, source) => {
                    round == 0 && input_call(m, source)
                }
                _ => false,
            };
            let mut lca = vec![usize::MAX; instruction_count];
            let mut pinned = vec![false; instruction_count];
            let add_use = |lca: &mut [usize], v: V, location: usize| {
                if let V::Inst(instruction) = v {
                    let current = lca[instruction as usize];
                    lca[instruction as usize] = if current == usize::MAX {
                        location
                    } else {
                        let mut x = current;
                        while x != location && !Self::dominates(&tree.idom, x, location) {
                            let following = tree.idom[x];
                            if following == usize::MAX || following == x {
                                break;
                            }
                            x = following;
                        }
                        x
                    };
                }
            };
            for &item in &tree.order {
                for &this_item in &self.blocks[item].phis {
                    if let Op::Phi(incoming) = &self.insts[this_item as usize].op {
                        for &(inner_item, origin) in incoming {
                            if reached(origin) {
                                add_use(&mut lca, inner_item, origin);
                            } else if let V::Inst(instruction) = inner_item {
                                pinned[instruction as usize] = true;
                            }
                        }
                    }
                }
                for &identifier in &self.blocks[item].body {
                    let local = self.bw_lane_local_use(identifier);
                    for_each_operand(&self.insts[identifier as usize].op, |v| {
                        add_use(&mut lca, v, item);
                        if !local && let V::Inst(instruction) = v {
                            pinned[instruction as usize] = true;
                        }
                    });
                }
                if let Some(Term::CondBr(v, _, _)) = self.blocks[item].term {
                    add_use(&mut lca, v, item);
                }
            }
            for (index, block) in self.blocks.iter().enumerate() {
                if reached(index) {
                    continue;
                }
                for &identifier in block.phis.iter().chain(&block.body) {
                    for_each_operand(&self.insts[identifier as usize].op, |v| {
                        if let V::Inst(instruction) = v {
                            pinned[instruction as usize] = true;
                        }
                    });
                }
            }
            let mut moved = vec![false; instruction_count];
            let mut prefix: Vec<Vec<u32>> = vec![Vec::new(); self.blocks.len()];
            let mut round_changed = false;
            for &item in &tree.order {
                for &identifier in &self.blocks[item].body {
                    if pinned[identifier as usize]
                        || lca[identifier as usize] == usize::MAX
                        || !movable(self, identifier)
                    {
                        continue;
                    }
                    let mut target = lca[identifier as usize];
                    while target != item && loop_depth[target] > loop_depth[item] {
                        target = tree.idom[target];
                    }
                    if target == item || !Self::dominates(&tree.idom, item, target) {
                        continue;
                    }
                    moved[identifier as usize] = true;
                    prefix[target].push(identifier);
                    round_changed = true;
                }
            }
            if !round_changed {
                continue;
            }
            any_changed = true;
            for &item in &tree.order {
                let mut content = mem::take(&mut prefix[item]);
                for identifier in self.blocks[item].body.drain(..) {
                    if !moved[identifier as usize] {
                        content.push(identifier);
                    }
                }
                self.blocks[item].body = content;
            }
        }
        any_changed
    }

    fn bw_cheap_remat(&self, identifier: u32, high: bool) -> bool {
        let inst = &self.insts[identifier as usize];
        match inst.op {
            Op::Bin(
                Bin::Add
                | Bin::Sub
                | Bin::Or
                | Bin::And
                | Bin::Xor
                | Bin::Shl
                | Bin::LShr
                | Bin::AShr,
                a,
                b,
                _,
            ) => {
                self.int_bits(inst.ty) == Some(32)
                    || (high
                        && matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                        && (!matches!(a, V::Inst(_)) || !matches!(b, V::Inst(_))))
            }
            Op::Bin(Bin::Mul, a, b, _) if high => {
                matches!(
                    self.types[inst.ty.0 as usize],
                    TypeDef::Int(32) | TypeDef::Float
                ) && (!matches!(a, V::Inst(_)) || !matches!(b, V::Inst(_)))
            }
            Op::Cmp(_, first, _) => self.int_bits(self.type_of(first)) == Some(32),
            Op::Cast(Cast::Trunc | Cast::ZExt | Cast::SExt | Cast::Bitcast, _) if high => true,
            _ => false,
        }
    }

    fn bw_split_integer_lifetime(
        &mut self,
        number: usize,
        minimum_gap: usize,
        high: bool,
        live_out: &HashSet<u32>,
    ) -> bool {
        let content = mem::take(&mut self.blocks[number].body);
        let mut latest: HashMap<V, usize> = HashMap::default();
        let mut definition_in_block: HashSet<u32> = HashSet::default();
        for (position, &identifier) in content.iter().enumerate() {
            definition_in_block.insert(identifier);
            for_each_operand(&self.insts[identifier as usize].op, |v| {
                latest.insert(v, position);
            });
        }
        let mut pinned: HashSet<V> = HashSet::default();
        let mut previous: HashMap<V, usize> = HashMap::default();
        let mut output = Vec::with_capacity(content.len());
        let mut modified = false;

        for (position, identifier) in content.into_iter().enumerate() {
            let mut operands = Vec::new();
            for_each_operand(&self.insts[identifier as usize].op, |v| {
                if matches!(v, V::Inst(_)) && !operands.contains(&v) {
                    operands.push(v);
                }
            });
            for operand in operands {
                let V::Inst(source) = operand else { continue };
                let Some(prev) = previous.insert(operand, position) else {
                    continue;
                };
                if position - prev < minimum_gap
                    || latest.get(&operand).copied() != Some(position)
                    || live_out.contains(&source)
                    || pinned.contains(&operand)
                    || !definition_in_block.contains(&source)
                    || !self.bw_cheap_remat(source, high)
                {
                    continue;
                }
                let mut operands_still_live = true;
                let mut source_inputs = Vec::new();
                for_each_operand(&self.insts[source as usize].op, |input| {
                    if let V::Inst(in_id) = input {
                        let still_live = live_out.contains(&in_id)
                            || latest.get(&input).is_some_and(|&finish| finish > position);
                        operands_still_live &= still_live;
                        source_inputs.push(input);
                    }
                });
                if !operands_still_live {
                    continue;
                }
                for input in source_inputs {
                    pinned.insert(input);
                }
                let duplicate = self.insts.len() as u32;
                self.insts.push(self.insts[source as usize].clone());
                output.push(duplicate);
                map_operands(&mut self.insts[identifier as usize].op, |x| {
                    if x == operand { V::Inst(duplicate) } else { x }
                });
                modified = true;
            }
            output.push(identifier);
        }
        self.blocks[number].body = output;
        modified
    }

    pub(super) fn relieve_pressure_remat_cfg(&mut self, high: bool) -> bool {
        let Some(pressure) = Pressure::new(self) else {
            return false;
        };
        let high_shader = pressure.peak >= 128 * HALF_REG;
        let threshold = if high {
            32 * HALF_REG
        } else if high_shader {
            48 * HALF_REG
        } else {
            64 * HALF_REG
        };
        let mut modified = false;
        for &item in &pressure.tree.order {
            if self.blocks[item].body.len() < 12 || pressure.peaks[item] < threshold {
                continue;
            }
            let mut live_out: HashSet<u32> = HashSet::default();
            if let Some(Term::CondBr(V::Inst(c), _, _)) = self.blocks[item].term {
                live_out.insert(c);
            }
            for &succ in successors(self.blocks[item].term).iter() {
                for &this_item in &pressure.live_in[succ] {
                    live_out.insert(this_item);
                }
                for &this_item in &self.blocks[succ].phis {
                    if let Op::Phi(incoming) = &self.insts[this_item as usize].op {
                        for &(value, predicate_b) in incoming {
                            if predicate_b == item
                                && let V::Inst(instruction) = value
                            {
                                live_out.insert(instruction);
                            }
                        }
                    }
                }
            }
            let minimum_gap = if high {
                if pressure.peaks[item] >= 64 * HALF_REG {
                    8
                } else {
                    12
                }
            } else if pressure.peaks[item] >= 80 * HALF_REG {
                16
            } else {
                24
            };
            modified |= self.bw_split_integer_lifetime(item, minimum_gap, high, &live_out);
        }
        if high {
            if pressure.peak >= CBV_REMAT_HIGH_THRESHOLD {
                modified |= self.pass_w32_cbv_remat_threshold(CBV_REMAT_HIGH_THRESHOLD);
            }
        } else if pressure.peak >= 120 * HALF_REG {
            modified |= self.pass_w32_cbv_remat();
        }
        modified
    }

    /// Pass 4: Uniform-Register (`UR0..UR63`) provenance preservation on
    /// high-pressure shaders (`peak >= 80` GPRs).
    ///
    /// Emits canonical `dx.op.waveReadLaneFirst.{i32,f32}` at proven
    /// wave-uniform non-CBV load (`rawBufferLoad`/`bufferLoad`/`textureLoad`)
    /// or uniform-PHI boundaries that feed divergent or cross-block consumers,
    /// signaling NVVM to allocate Blackwell's 64 hardware Uniform Registers
    /// (`UR0..UR63`) instead of burning vector GPRs.
    pub(super) fn promote_uniform_registers(
        &mut self,
        context: &OptContext,
        config: BlackwellRegConfig,
    ) -> bool {
        // Pixel shaders incur helper-lane convergence guards around WaveReadLaneFirst
        // (measured +21% SASS / +16B spill on 48e74d16 sm_120); restrict to CS/MS.
        if self.blocks.is_empty() || (!context.is_compute && !context.is_mesh) || config.ur_cap == 0
        {
            return false;
        }
        let Some(pressure) = Pressure::new(self) else {
            return false;
        };
        let ur_threshold = if config.ur_aggr {
            if context.is_mesh {
                UR_MESH_PEAK_THRESHOLD_AGGR
            } else {
                UR_PEAK_THRESHOLD_AGGR
            }
        } else {
            match (context.is_mesh, config.ur_allow_f32) {
                (true, true) => UR_MESH_PEAK_THRESHOLD_F32,
                (true, false) => UR_MESH_PEAK_THRESHOLD_I32,
                (false, true) => UR_PEAK_THRESHOLD_F32,
                (false, false) => UR_PEAK_THRESHOLD_I32,
            }
        };
        if pressure.peak < ur_threshold {
            return false;
        }
        let ua = self.uniform_analysis(Scope::of_context(context));
        if !ua.reducible() {
            return false;
        }
        let is_uniform_v = |v: V| ua.is_wave(v);

        // Identify candidate provenance: Extract from rawBufferLoad/bufferLoad/textureLoad,
        // or uniform Phi, of scalar i32/f32 type.
        let is_non_cbv_load_extract = |identifier: u32| -> bool {
            let mut current = identifier;
            if let Op::Cast(Cast::Bitcast, V::Inst(nested)) = self.insts[current as usize].op {
                current = nested;
            }
            let Op::Extract(V::Inst(agg), _) = self.insts[current as usize].op else {
                return false;
            };
            let Op::Call(f, _) = &self.insts[agg as usize].op else {
                return false;
            };
            let name = self.funcs[*f as usize].name.as_str();
            name.starts_with("dx.op.rawBufferLoad.")
                || name.starts_with("dx.op.bufferLoad.")
                || name.starts_with("dx.op.textureLoad.")
        };

        // Score every uniform candidate by (cross_block_uses, divergent_uses, total_uses).
        let instruction_count = self.insts.len();
        let mut cross_block = vec![0u32; instruction_count];
        let mut divergent_uses = vec![0u32; instruction_count];
        let mut total_uses = vec![0u32; instruction_count];
        let mut already_promoted: HashSet<u32> = HashSet::default();

        for &item in &pressure.tree.order {
            for &identifier in &self.blocks[item].body {
                if let Op::Call(f, arguments) = &self.insts[identifier as usize].op
                    && self.funcs[*f as usize]
                        .name
                        .starts_with("dx.op.waveReadLaneFirst.")
                    && let Some(&V::Inst(source)) = arguments.get(1)
                {
                    already_promoted.insert(source);
                    already_promoted.insert(identifier);
                }
                let user_divergent = ua.level(V::Inst(identifier)) == Level::Divergent;
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        total_uses[instruction as usize] += 1;
                        if pressure.defs[instruction as usize] != item {
                            cross_block[instruction as usize] += 1;
                        }
                        if user_divergent {
                            divergent_uses[instruction as usize] += 1;
                        }
                    }
                });
            }
            for &this_item in &self.blocks[item].phis {
                if let Op::Phi(incoming) = &self.insts[this_item as usize].op {
                    let phi_div = ua.level(V::Inst(this_item)) == Level::Divergent;
                    for &(inner_item, _) in incoming {
                        if let V::Inst(instruction) = inner_item {
                            total_uses[instruction as usize] += 1;
                            if pressure.defs[instruction as usize] != item {
                                cross_block[instruction as usize] += 1;
                            }
                            if phi_div {
                                divergent_uses[instruction as usize] += 1;
                            }
                        }
                    }
                }
            }
        }

        // Collect candidates `(score, id, def_block, is_phi, is_f32)`.
        let mut cands: Vec<(u32, u32, usize, bool, bool)> = Vec::new();
        for &item in &pressure.tree.order {
            let _ = item;
            for (is_phi, &identifier) in self.blocks[item]
                .phis
                .iter()
                .map(|this_phis| (true, this_phis))
                .chain(
                    self.blocks[item]
                        .body
                        .iter()
                        .map(|this_body| (false, this_body)),
                )
            {
                if already_promoted.contains(&identifier) || !is_uniform_v(V::Inst(identifier)) {
                    continue;
                }
                let type_id = &self.types[self.insts[identifier as usize].ty.0 as usize];
                let is_f32 = match type_id {
                    TypeDef::Int(32) => false,
                    TypeDef::Float if config.ur_allow_f32 => true,
                    _ => continue,
                };
                let is_primary = is_phi || is_non_cbv_load_extract(identifier);
                let is_aggr_expression = if !is_primary && config.ur_aggr {
                    match &self.insts[identifier as usize].op {
                        Op::Bin(..) | Op::Cast(..) | Op::Select(..) | Op::Extract(..) => true,
                        Op::Call(f, _) => !self.funcs[*f as usize].name.starts_with("dx.op.wave"),
                        _ => false,
                    }
                } else {
                    false
                };
                if !is_primary && !is_aggr_expression {
                    continue;
                }
                let cb = cross_block[identifier as usize];
                let divergent_use = divergent_uses[identifier as usize];
                let tot = total_uses[identifier as usize];
                let worthy = if is_aggr_expression {
                    cb >= 1 && divergent_use >= 1
                } else if config.ur_aggr {
                    cb >= 1 || divergent_use >= 1
                } else if is_phi {
                    divergent_use >= 1 && tot >= 2
                } else if context.is_mesh {
                    cb >= 1 || divergent_use >= 1
                } else {
                    (cb >= 1 && tot >= 2) || divergent_use >= 2
                };
                if !worthy {
                    continue;
                }
                let priority_bonus = if config.ur_aggr && is_primary { 64 } else { 0 };
                let score = priority_bonus + cb * 4 + divergent_use * 3 + tot;
                cands.push((score, identifier, item, is_phi, is_f32));
            }
        }
        if cands.is_empty() {
            return false;
        }
        cands.sort_by(|first, second| second.0.cmp(&first.0).then_with(|| first.1.cmp(&second.1)));
        cands.truncate(config.ur_cap);

        let i32_ty = self.int(32);
        let f32_ty = self.float();
        let op118 = self.i32(118);
        let rlf_i32_ty = self.func_ty(i32_ty, vec![i32_ty, i32_ty]);
        let rlf_f32_ty = self.func_ty(f32_ty, vec![i32_ty, f32_ty]);
        let mut rlf_i32_fn = None;
        let mut rlf_f32_fn = None;

        // Emit `waveReadLaneFirst` right after each candidate definition and
        // redirect all downstream uses (except the new `waveReadLaneFirst` itself).
        let mut replacement: Vec<Option<V>> = vec![None; self.insts.len() + cands.len()];
        let mut new_calls: HashSet<u32> = HashSet::default();
        let mut insertions: HashMap<usize, Vec<(Option<u32>, u32)>> = HashMap::default();

        for &(_, source_id, definition_b, is_phi, is_f32) in &cands {
            let (function_v, result_ty) = if is_f32 {
                let or_insert_with = *rlf_f32_fn.get_or_insert_with(|| {
                    self.function(
                        "dx.op.waveReadLaneFirst.f32",
                        rlf_f32_ty,
                        Some(Attr::NoUnwind),
                        false,
                    )
                });
                (or_insert_with, f32_ty)
            } else {
                let or_insert_with = *rlf_i32_fn.get_or_insert_with(|| {
                    self.function(
                        "dx.op.waveReadLaneFirst.i32",
                        rlf_i32_ty,
                        Some(Attr::NoUnwind),
                        false,
                    )
                });
                (or_insert_with, i32_ty)
            };
            let V::Func(fid) = function_v else { continue };
            let rlf_id = self.insts.len() as u32;
            self.insts.push(Inst {
                ty: result_ty,
                op: Op::Call(fid, vec![op118, V::Inst(source_id)]),
            });
            new_calls.insert(rlf_id);
            replacement[source_id as usize] = Some(V::Inst(rlf_id));
            insertions
                .entry(definition_b)
                .or_default()
                .push((if is_phi { None } else { Some(source_id) }, rlf_id));
        }

        // Redirect existing uses (leaving each new `waveReadLaneFirst` reading `src_id`).
        for block in &mut self.blocks {
            for &identifier in block.phis.iter().chain(&block.body) {
                if new_calls.contains(&identifier) {
                    continue;
                }
                map_operands(&mut self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v
                        && let Some(following) = replacement[instruction as usize]
                    {
                        following
                    } else {
                        v
                    }
                });
            }
            if let Some(Term::CondBr(ref mut c, _, _)) = block.term
                && let V::Inst(instruction) = *c
                && let Some(following) = replacement[instruction as usize]
            {
                *c = following;
            }
        }

        // Splice new `waveReadLaneFirst` calls into their defining blocks
        // (at start of body for PHIs, immediately after `src_id` for body defs).
        for (second, items) in insertions {
            let mut phi_prefix = Vec::new();
            let mut after_definition: HashMap<u32, Vec<u32>> = HashMap::default();
            for (later, rlf_id) in items {
                match later {
                    None => phi_prefix.push(rlf_id),
                    Some(source) => after_definition.entry(source).or_default().push(rlf_id),
                }
            }
            let old_body = mem::take(&mut self.blocks[second].body);
            let mut new_body =
                Vec::with_capacity(old_body.len() + phi_prefix.len() + after_definition.len());
            new_body.extend(phi_prefix);
            for identifier in old_body {
                new_body.push(identifier);
                if let Some(rlfs) = after_definition.remove(&identifier) {
                    new_body.extend(rlfs);
                }
            }
            self.blocks[second].body = new_body;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_profiles_and_auto_resolution() {
        assert!(!BlackwellRegConfig::parse(None).any());
        assert!(!BlackwellRegConfig::parse(None).auto_table);
        assert!(!BlackwellRegConfig::parse(Some("0")).any());
        assert!(!BlackwellRegConfig::parse(Some("off")).any());
        assert!(!BlackwellRegConfig::parse(Some("stock")).any());

        // `auto` and `1` resolve via BLACKWELL_CLIFF_TABLE; unlisted hashes stay Stock.
        for chosen_mode in ["auto", "1", "on", "true", "yes"] {
            let cfg = BlackwellRegConfig::parse(Some(chosen_mode));
            assert!(cfg.auto_table, "{chosen_mode} must enable auto_table");
            assert!(!cfg.resolve_for_hash(0xdead_beef_cafe_babe).any());
            for &(item, prof) in BLACKWELL_CLIFF_TABLE {
                assert_eq!(cfg.resolve_for_hash(item), prof.config());
            }
        }

        // Explicit blanket profiles resolve identically for any hash.
        assert_eq!(
            BlackwellRegConfig::parse(Some("no-ur")),
            BlackwellRegProfile::NoUr.config()
        );
        assert_eq!(
            BlackwellRegConfig::parse(Some("i32-ur")),
            BlackwellRegProfile::I32Ur.config()
        );
        assert_eq!(
            BlackwellRegConfig::parse(Some("all")),
            BlackwellRegProfile::I32Ur.config()
        );
        assert_eq!(
            BlackwellRegConfig::parse(Some("f32-i32-ur")),
            BlackwellRegProfile::F32I32Ur.config()
        );
        assert_eq!(
            BlackwellRegConfig::parse(Some("ur-only")),
            BlackwellRegProfile::UrOnly.config()
        );
        assert_eq!(
            BlackwellRegConfig::parse(Some("sink-remat-high")),
            BlackwellRegProfile::SinkRematHigh.config()
        );
        assert_eq!(
            BlackwellRegConfig::parse(Some("f32-ur-aggr")),
            BlackwellRegProfile::F32UrAggr.config()
        );
        assert_eq!(
            BlackwellRegConfig::parse(Some("ur-remat-combo")),
            BlackwellRegProfile::UrRematCombo.config()
        );

        assert!(!BLACKWELL_CLIFF_TABLE.is_empty());
        for pair in BLACKWELL_CLIFF_TABLE.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "unsorted table: {:016x} >= {:016x}",
                pair[0].0,
                pair[1].0
            );
        }
    }

    #[test]
    fn override_table_tsv_parsing_and_digest() {
        assert!(blackwell_reg_table_digest().is_none());
        let tsv_a = "# comment
0xdead_beef_0000_0001	sink-remat-high
deadbeef00000002 f32-ur-aggr
";
        let tsv_b = "deadbeef00000001	ur-remat-combo
deadbeef00000001	no-ur
";
        let (da, db) = with_blackwell_reg_table(Some(tsv_a), || {
            let call_result = blackwell_reg_table_digest().expect("digest set");
            assert_eq!(
                lookup_cliff_profile(0xdead_beef_0000_0001),
                BlackwellRegProfile::SinkRematHigh
            );
            assert_eq!(
                lookup_cliff_profile(0xdead_beef_0000_0002),
                BlackwellRegProfile::F32UrAggr
            );
            assert_eq!(
                lookup_cliff_profile(BLACKWELL_CLIFF_TABLE[0].0),
                BlackwellRegProfile::Stock
            );
            let d2 = with_blackwell_reg_table(Some(tsv_b), || {
                assert_eq!(
                    lookup_cliff_profile(0xdead_beef_0000_0001),
                    BlackwellRegProfile::NoUr
                );
                blackwell_reg_table_digest().expect("inner digest")
            });
            assert_eq!(
                lookup_cliff_profile(0xdead_beef_0000_0001),
                BlackwellRegProfile::SinkRematHigh
            );
            (call_result, d2)
        });
        assert_ne!(da, db);
        assert!(blackwell_reg_table_digest().is_none());
    }
}
