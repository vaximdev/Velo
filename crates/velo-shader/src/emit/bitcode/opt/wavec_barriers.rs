//! Wave C pure-native barrier & serial-LDS elimination passes (`VELO_WAVEC_BARRIERS`).
//!
//! All transformations are general, barrier- and LDS-hazard-checked DXIL IR rewrites
//! (verified via `dxv`, targeted IR unit tests, and corpus audits):
//! 1. **Pass 1 (`hoist_uniform_lane0_broadcasts`):** Elides cross-half `only_lo`
//!    `waveReadLaneFirst` LDS exchanges when the lane-0 expression is workgroup-uniform
//!    and pure/read-only before any UAV write (e.g., `191ecaed` L233 -> 0 barriers, 0 LDS).
//! 2. **Pass 2 (`simplify_monotonic_wave64_any_true`):** Elides cross-half `waveAnyTrue`
//!    exchanges when the predicate is either a single-thread test `tid == C` (`(tid>>6)==(C>>6)`)
//!    or a conjunction of monotonic non-wrapping upper bounds whose simultaneous minimum
//!    occurs at `console_lane == 0` (e.g., `191ecaed` L255, `eae3498e` L1995, `b8f3f797` L2077,
//!    `1f1fbd86` L163/L169/L1829/L2264/L2268).
//! 3. **Pass 3 (`lower_idempotent_epilogue_elect`):** Lowers cross-half `waveAnyTrue` +
//!    `FirstbitLo` lane-election pairs guarding only an idempotent epilogue UAV atomic or
//!    constant-mask bit-OR/AND RMW directly to host-Wave32 (e.g., `191ecaed` L12685 & L12736).
//! 4. **Pass 4 (`elide_single_thread_first_reads`):** Elides cross-half guarded
//!    `v_readfirstlane_b32` exchanges when the guard is a single-thread predicate `tid == C`
//!    and all transitive observable uses are gated by the same single-thread predicate
//!    (e.g., `eae3498e` L2066/L2075, `b8f3f797` L2231/L2258).
//! 5. **Pass 5 (`parallelize_serial_lds_clears`):** Rewrites `if (tid == 0) { lds[LO..LO+N] = K; }`
//!    followed by a group barrier into parallel strided writes across the workgroup
//!    (e.g., `eae3498e` & `b8f3f797`: 800 serial thread-0 LDS stores -> 1 parallel store/thread).
//! 6. **Pass 6 (`optimize_cross_half_exchanges`):**
//!    - 6A: Hoists loop-invariant cross-half `waveActiveBallot` exchanges into loop preheaders
//!      (piggybacking on an existing preheader barrier for zero extra barriers when present).
//!    - 6B: Same-block CSE of identical cross-half `waveActiveBallot`/`waveAnyTrue`/`waveActiveOp`.
//!    - 6C: Same-block fusion of consecutive data-independent cross-half exchanges into a single
//!      batched LDS store + single `barrier(9)` + batched loads (`1f1fbd86` B1259 `4 -> 1`).
//!    - 6D: Lowers loop cross-half `Countbits(waveActiveBallot(c))` stores into pre-zeroed
//!      user LDS directly to host-Wave32 `if (lane == 0) atomicrmw add @lds[idx], popcnt`
//!      (`eae3498e` L1948 -> 0 loop barriers!).
//! 7. **Pass 7 (`eliminate_redundant_tgsm_barriers`):** Exact one-at-a-time LDS dataflow &
//!    concrete thread-evaluated (`0..G`) disjoint-write hazard check removing provably redundant
//!    TGSM-only `barrier(9)` calls (dead leading/trailing, single-thread regions, disjoint
//!    write-only phases like `a25ed0e3` `4 -> 1`, disjoint title vs exchange LDS slots, and
//!    redundant `gone_slot` trailing barriers).

use super::*;
use crate::det::{HashMap, HashSet};
use crate::emit::bitcode::{LdsState, Rmw};
use crate::emit::by_hash;
use std::mem;

const BARRIER_SYNC: u32 = 1;
const BARRIER_TGSM: u32 = 8;

/// Identified cross-half exchange in a single basic block.
#[derive(Clone)]
struct HalfExchange {
    block: usize,
    kind: HalfExchangeKind,
    /// Instructions forming the store side (in block order) before `bar_inst`.
    store_insts: Vec<u32>,
    /// The `dx.op.barrier(80, 9)` instruction.
    bar_inst: u32,
    /// Load instructions immediately using the two halves.
    lo_load: u32,
    hi_load: Option<u32>,
    /// Optional trailing slot-reuse barrier (e.g., `gone_slot`).
    trailing_bar: Option<u32>,
    /// Optional `or(lo_load, hi_load)` instruction for `WaveAnyTrue`.
    or_inst: Option<u32>,
    /// Optional `icmp ne (or_inst, 0)` instruction for `WaveAnyTrue`.
    ne_inst: Option<u32>,
    /// True if `lo_ptr` and `hi_ptr` are the two halves of ONE 64-lane console wave
    /// (as opposed to a workgroup-wide >2-wave reduction).
    is_console_wave_pair: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum HalfExchangeKind {
    WaveAnyTrue(V),
    WaveBallot(V),
    WaveActiveOp {
        name: String,
        op_code: u64,
        sop: u64,
        val: V,
    },
}

/// Abstract LDS slot region for sound hazard analysis.
#[derive(Clone, Debug)]
pub(super) enum LdsRegion {
    /// Exact set of accessed LDS dword indices (for `G <= 1024`).
    Exact(Vec<u64>),
    /// Closed interval `[lo, hi]` of LDS dword indices.
    Interval(u32, u32),
    /// Unknown (conservative — overlaps everything).
    Top,
}

impl LdsRegion {
    fn exact_single(index: u32) -> Self {
        let data_word = (index / 64) as usize;
        let mut bit_pattern = vec![0u64; data_word + 1];
        bit_pattern[data_word] = 1u64 << (index % 64);
        Self::Exact(bit_pattern)
    }

    fn overlaps(&self, another: &Self) -> bool {
        match (self, another) {
            (Self::Top, _) | (_, Self::Top) => true,
            (Self::Interval(a0, a1), Self::Interval(b0, b1)) => *a0 <= *b1 && *b0 <= *a1,
            (Self::Exact(left), Self::Exact(right)) => {
                left.iter().zip(right.iter()).any(|(x, y)| (x & y) != 0)
            }
            (Self::Exact(bit_pattern), Self::Interval(low, high))
            | (Self::Interval(low, high), Self::Exact(bit_pattern)) => {
                if bit_pattern.is_empty() || low > high {
                    return false;
                }
                let w0 = (*low / 64) as usize;
                let w1 = ((*high / 64) as usize).min(bit_pattern.len().saturating_sub(1));
                if w0 > w1 {
                    return false;
                }
                for index in w0..=w1 {
                    let data_word = bit_pattern.get(index).copied().unwrap_or(0);
                    if data_word == 0 {
                        continue;
                    }
                    let base = (index as u32) * 64;
                    let begin = low.saturating_sub(base);
                    let finish = (high - base).min(63);
                    let width = finish - begin + 1;
                    let bit_mask = if width >= 64 {
                        u64::MAX
                    } else {
                        ((1u64 << width) - 1) << begin
                    };
                    if (data_word & bit_mask) != 0 {
                        return true;
                    }
                }
                false
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccessKind {
    Read,
    Write { const_val: Option<u32> },
    Atomic { rmw: Rmw, result_used: bool },
}

#[derive(Clone, Debug)]
struct LdsAccess {
    kind: AccessKind,
    region: LdsRegion,
    /// If `Some(t0)`, ONLY thread `t0` executes this write (or observes this read).
    single_thread: Option<u32>,
}

/// Known per-thread expression classification for exact concrete evaluation.
#[derive(Clone, Copy, Debug)]
pub(super) enum TidVal {
    I32(u32),
    I1(bool),
}

enum MonotonicTerm {
    Uniform(V),
    AlwaysTrueAtLane0,
    UpperBound {
        base: V,
        wave_shift: Option<(u32, Option<u32>)>,
        bound: V,
        is_float: bool,
    },
}

struct GuardedFirstReadMatch {
    src_val: V,
    res_inst: u32,
    remove_insts: Vec<(usize, u32)>,
}

#[derive(Clone, Copy, Default)]
struct WcMemEffect {
    lds_read: bool,
    lds_write: bool,
    lds_atomic: bool,
    uav_write: bool,
    uav_atomic: bool,
    rov: bool,
}

impl Module {
    /// Primary Wave C pure-native barrier & serial-LDS elimination pipeline.
    pub(super) fn pass_wavec_barriers(&mut self, context: &OptContext) -> bool {
        if !context.is_compute
            || context.host_wave != 32
            || self.lane_pairs
            || self.blocks.is_empty()
        {
            return false;
        }
        let mut modified = false;
        modified |= self.hoist_uniform_lane0_broadcasts(context);
        modified |= self.simplify_monotonic_wave64_any_true(context);
        modified |= self.simplify_workgroup_single_thread_any_true(context);
        modified |= self.lower_idempotent_epilogue_elect(context);
        modified |= self.elide_single_thread_first_reads(context);
        modified |= self.parallelize_serial_lds_clears(context);
        modified |= self.optimize_cross_half_exchanges(context);
        modified |= self.eliminate_redundant_tgsm_barriers(context);
        modified |= self.compact_exchange_only_lds(context);
        modified
    }

    /// Post-cleanup pass run after `merge` / `prune` / `drop_dead` / `simplify_cfg`.
    pub(super) fn pass_wavec_barriers_post(&mut self, context: &OptContext) -> bool {
        if !context.is_compute
            || context.host_wave != 32
            || self.lane_pairs
            || self.blocks.is_empty()
        {
            return false;
        }
        let mut modified = false;
        modified |= self.simplify_monotonic_wave64_any_true(context);
        modified |= self.simplify_workgroup_single_thread_any_true(context);
        modified |= self.optimize_cross_half_exchanges(context);
        modified |= self.eliminate_redundant_tgsm_barriers(context);
        modified |= self.compact_exchange_only_lds(context);
        modified
    }

    // ---------------------------------------------------------------------
    // Common IR helpers
    // ---------------------------------------------------------------------

    fn wc_insert_inst(&mut self, block: usize, position: usize, type_id: Ty, operation: Op) -> V {
        let identifier = self.insts.len() as u32;
        self.insts.push(Inst {
            ty: type_id,
            op: operation,
        });
        self.blocks[block].body.insert(position, identifier);
        V::Inst(identifier)
    }

    fn wc_resize_lds_global(&mut self, global_index: u32, new_dwords: u32) -> bool {
        if new_dwords == 0 || new_dwords > 8192 {
            return false;
        }
        let i32t = self.int(32);
        let new_arr_ty = self.array(new_dwords, i32t);
        let new_pointer_ty = self.ptr_in(new_arr_ty, 3);
        let global = &mut self.globals[global_index as usize];
        global.ty = new_arr_ty;
        global.ptr = new_pointer_ty;
        let target_global = V::Global(global_index);
        for instruction in &mut self.insts {
            if let Op::Gep(ref mut type_id, pointer, _) = instruction.op
                && pointer == target_global
            {
                *type_id = new_arr_ty;
            }
        }
        true
    }

    fn wc_dx_func(&mut self, name: &str, attribute: Attr, result: Ty, parameters: &[Ty]) -> u32 {
        let i32t = self.int(32);
        let mut signature = Vec::with_capacity(1 + parameters.len());
        signature.push(i32t);
        signature.extend_from_slice(parameters);
        let fty = self.func_ty(result, signature);
        let full = format!("dx.op.{name}");
        let V::Func(identifier) = self.function(&full, fty, Some(attribute), false) else {
            unreachable!()
        };
        identifier
    }

    pub(super) fn wc_is_lds_ptr(&self, ptr: V) -> bool {
        matches!(self.types[self.type_of(ptr).0 as usize], TypeDef::Ptr(_, 3))
    }

    fn wc_mem_effect(&self, number: u32, effects: &[Effect]) -> WcMemEffect {
        let mut wc_memory_effect = WcMemEffect::default();
        match &self.insts[number as usize].op {
            Op::Load(load) => {
                if self.wc_is_lds_ptr(*load) {
                    wc_memory_effect.lds_read = true;
                }
            }
            Op::Store(p, _) => {
                if self.wc_is_lds_ptr(*p) {
                    wc_memory_effect.lds_write = true;
                } else {
                    wc_memory_effect.uav_write = true;
                }
            }
            Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, _, _) => {
                if self.wc_is_lds_ptr(*p) {
                    wc_memory_effect.lds_atomic = true;
                    wc_memory_effect.lds_read = true;
                    wc_memory_effect.lds_write = true;
                } else {
                    wc_memory_effect.uav_atomic = true;
                    wc_memory_effect.uav_write = true;
                }
            }
            Op::Call(f, _) => {
                let name = self.wc_dx_name(*f);
                if name == "barrier" {
                    return wc_memory_effect;
                }
                if name.starts_with("atomic") {
                    wc_memory_effect.uav_atomic = true;
                    wc_memory_effect.uav_write = true;
                    return wc_memory_effect;
                }
                if name.starts_with("rawBufferStore")
                    || name.starts_with("bufferStore")
                    || name.starts_with("textureStore")
                {
                    wc_memory_effect.uav_write = true;
                    return wc_memory_effect;
                }
                if self.class(effects, number) == Effect::Writes {
                    wc_memory_effect.uav_write = true;
                    wc_memory_effect.rov = true;
                }
            }
            _ => {}
        }
        wc_memory_effect
    }

    pub(super) fn wc_dx_name(&self, number: u32) -> &str {
        let name = self.func_name(number);
        name.strip_prefix("dx.op.").unwrap_or(name)
    }

    fn wc_call_info(&self, v: V) -> Option<(&str, &[V])> {
        let V::Inst(instruction) = v else { return None };
        let Op::Call(f, arguments) = &self.insts[instruction as usize].op else {
            return None;
        };
        Some((self.wc_dx_name(*f), arguments.as_slice()))
    }

    fn wc_strip_not(&self, mut v: V) -> (V, bool) {
        let mut neg = false;
        for _ in 0..8 {
            let V::Inst(instruction) = v else { break };
            match &self.insts[instruction as usize].op {
                Op::Bin(Bin::Xor, left, right, _) => {
                    if self.int_k(*right) == Some((1, 1)) {
                        v = *left;
                        neg = !neg;
                        continue;
                    }
                    if self.int_k(*left) == Some((1, 1)) {
                        v = *right;
                        neg = !neg;
                        continue;
                    }
                    break;
                }
                _ => break,
            }
        }
        (v, neg)
    }

    /// True if `v` evaluates identically to `FlattenedThreadIdInGroup()` (for all threads in group).
    fn wc_is_tid(&self, v: V) -> bool {
        let V::Inst(instruction) = v else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Call(f, _) if self.wc_dx_name(*f) == "flattenedThreadIdInGroup.i32" => true,
            Op::Bin(Bin::And, left, right, _) => {
                // `tid & 1023` (or `tid & ((1<<k)-1)` with k >= 10) is identity for any D3D12 CS group (max 1024 threads).
                let is_full_mask = |number: u64| number >= 1023 && ((number + 1) & number) == 0;
                (self.wc_is_tid(*left)
                    && self
                        .int_k(*right)
                        .is_some_and(|(bit_pattern, m)| bit_pattern == 32 && is_full_mask(m)))
                    || (self.wc_is_tid(*right)
                        && self
                            .int_k(*left)
                            .is_some_and(|(bit_pattern, m)| bit_pattern == 32 && is_full_mask(m)))
            }
            Op::Bin(Bin::Add, left, right, _) | Op::Bin(Bin::Or, left, right, _) => {
                let is_lane = |x: V| matches!(self.wc_call_info(x), Some(("waveGetLaneIndex", _)));
                let is_wave_base = |x: V| {
                    let V::Inst(xi) = x else { return false };
                    let Op::Bin(Bin::And, p, q, _) = &self.insts[xi as usize].op else {
                        return false;
                    };
                    let (src, bit_mask) = match (self.int_k(*p), self.int_k(*q)) {
                        (_, Some((32, m))) => (*p, m),
                        (Some((32, m)), _) => (*q, m),
                        _ => return false,
                    };
                    if bit_mask as u32 != 0xFFFF_FFE0 {
                        return false;
                    }
                    matches!(
                        self.wc_call_info(src),
                        Some(("waveReadLaneFirst.i32", [_, arg])) if self.wc_is_tid(*arg)
                    )
                };
                (is_lane(*left) && is_wave_base(*right)) || (is_lane(*right) && is_wave_base(*left))
            }
            _ => false,
        }
    }

    /// True if `v` evaluates identically to `tid & 63` (console lane index `0..63`).
    fn wc_is_console_lane(&self, v: V) -> bool {
        let V::Inst(instruction) = v else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Bin(Bin::And, left, right, _) => {
                (self.wc_is_tid(*left) && self.int_k(*right) == Some((32, 63)))
                    || (self.wc_is_tid(*right) && self.int_k(*left) == Some((32, 63)))
            }
            Op::Bin(Bin::Add, left, right, _) => {
                // Fast syntactic check for `(((tid >> 3) & 7) << 3) + (lane & 7)` == `tid & 63`
                let is_lo3 = |x: V| -> bool {
                    let V::Inst(xi) = x else { return false };
                    matches!(
                        &self.insts[xi as usize].op,
                        Op::Bin(Bin::And, p, q, _)
                            if (self.int_k(*q) == Some((32, 7)) && (matches!(self.wc_call_info(*p), Some(("waveGetLaneIndex", _))) || self.wc_is_tid(*p)))
                                || (self.int_k(*p) == Some((32, 7)) && (matches!(self.wc_call_info(*q), Some(("waveGetLaneIndex", _))) || self.wc_is_tid(*q)))
                    )
                };
                let is_hi3 = |x: V| -> bool {
                    let V::Inst(xi) = x else { return false };
                    let Op::Bin(Bin::Shl, p, q, _) = &self.insts[xi as usize].op else {
                        return false;
                    };
                    if self.int_k(*q) != Some((32, 3)) {
                        return false;
                    }
                    let V::Inst(pi) = *p else { return false };
                    let Op::Bin(Bin::And, r, s, _) = &self.insts[pi as usize].op else {
                        return false;
                    };
                    let shifted = if self.int_k(*s) == Some((32, 7)) {
                        *r
                    } else if self.int_k(*r) == Some((32, 7)) {
                        *s
                    } else {
                        return false;
                    };
                    let V::Inst(si) = shifted else { return false };
                    matches!(
                        &self.insts[si as usize].op,
                        Op::Bin(Bin::LShr, t, k, _) if self.int_k(*k) == Some((32, 3)) && self.wc_is_tid(*t)
                    )
                };
                if (is_lo3(*left) && is_hi3(*right)) || (is_lo3(*right) && is_hi3(*left)) {
                    return true;
                }
                let is_low = |x: V| -> Option<V> {
                    let ("binary.i32", [operation, lhs, rhs]) = self.wc_call_info(x)? else {
                        return None;
                    };
                    if self.int_k(*operation) != Some((32, 40)) {
                        return None;
                    }
                    if self.int_k(*rhs) == Some((32, 32)) && self.wc_is_console_lane(*lhs) {
                        return Some(*lhs);
                    }
                    if self.int_k(*lhs) == Some((32, 32)) && self.wc_is_console_lane(*rhs) {
                        return Some(*rhs);
                    }
                    None
                };
                let is_high = |x: V, c: V| -> bool {
                    let Some(("binary.i32", [op, lhs, rhs])) = self.wc_call_info(x) else {
                        return false;
                    };
                    if self.int_k(*op) != Some((32, 40)) {
                        return false;
                    }
                    let sel = if self.int_k(*rhs) == Some((32, 32)) {
                        *lhs
                    } else if self.int_k(*lhs) == Some((32, 32)) {
                        *rhs
                    } else {
                        return false;
                    };
                    let V::Inst(si) = sel else { return false };
                    let Op::Select(condition, t_v, f_v) = &self.insts[si as usize].op else {
                        return false;
                    };
                    let V::Inst(ci) = *condition else {
                        return false;
                    };
                    let Op::Cmp(p, ca, cb) = &self.insts[ci as usize].op else {
                        return false;
                    };
                    let lt32 = (*p == pred::IULT && *ca == c && self.int_k(*cb) == Some((32, 32)))
                        || (*p == pred::IUGT && self.int_k(*ca) == Some((32, 32)) && *cb == c);
                    if !lt32 || self.int_k(*t_v) != Some((32, 0)) {
                        return false;
                    }
                    let V::Inst(fi) = *f_v else { return false };
                    matches!(
                        &self.insts[fi as usize].op,
                        Op::Bin(Bin::Sub, sa, sb, _) if *sa == c && self.int_k(*sb) == Some((32, 32))
                    )
                };
                if let Some(c) = is_low(*left)
                    && is_high(*right, c)
                {
                    return true;
                }
                if let Some(c) = is_low(*right)
                    && is_high(*left, c)
                {
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// True if `v` evaluates identically to `console_lane == 0` (i.e. `(tid & 63) == 0`).
    fn wc_is_console_lane0(&self, v: V) -> bool {
        let (base, neg) = self.wc_strip_not(v);
        if neg {
            return false;
        }
        let V::Inst(instruction) = base else {
            return false;
        };
        match &self.insts[instruction as usize].op {
            Op::Cmp(pred::EQ, left, right) => {
                (self.wc_is_console_lane(*left) && self.int_k(*right) == Some((32, 0)))
                    || (self.wc_is_console_lane(*right) && self.int_k(*left) == Some((32, 0)))
            }
            Op::Bin(Bin::And, left, right, _) => {
                self.wc_is_console_lane0(*left) && self.wc_is_console_lane0(*right)
            }
            _ => false,
        }
    }

    /// If `v` is a single-thread predicate (`tid == C`, closed under `and` / `select(P, Q, false)`),
    /// returns `Some(C)`. If `exact_only` is true, requires exact equivalence to `tid == C`.
    fn wc_single_thread_pred(&self, v: V, exact_only: bool) -> Option<u32> {
        let (base, neg) = self.wc_strip_not(v);
        if neg {
            return None;
        }
        let V::Inst(instruction) = base else {
            return None;
        };
        match &self.insts[instruction as usize].op {
            Op::Cmp(pred::EQ, left, right) => {
                if self.wc_is_tid(*left)
                    && let Some((32, c)) = self.int_k(*right)
                {
                    return Some(c as u32);
                }
                if self.wc_is_tid(*right)
                    && let Some((32, c)) = self.int_k(*left)
                {
                    return Some(c as u32);
                }
                None
            }
            Op::Bin(Bin::And, left, right, _) => {
                if exact_only {
                    let ta = self.wc_single_thread_pred(*left, true);
                    let tb = self.wc_single_thread_pred(*right, true);
                    if ta.is_some() && ta == tb {
                        return ta;
                    }
                    return None;
                }
                self.wc_single_thread_pred(*left, false)
                    .or_else(|| self.wc_single_thread_pred(*right, false))
            }
            Op::Select(c, t_v, f_v) if !exact_only => {
                if self.int_k(*f_v) == Some((1, 0)) {
                    self.wc_single_thread_pred(*c, false)
                        .or_else(|| self.wc_single_thread_pred(*t_v, false))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Extracts `index_v` if `ptr` is `getelementptr @lds, 0, idx`.
    pub(super) fn wc_lds_gep(&self, pointer: V, lds_global: V) -> Option<V> {
        let V::Inst(instruction) = pointer else {
            return None;
        };
        let Op::Gep(_, base, idxs) = &self.insts[instruction as usize].op else {
            return None;
        };
        if *base != lds_global || idxs.len() != 2 || self.int_k(idxs[0]) != Some((32, 0)) {
            return None;
        }
        Some(idxs[1])
    }

    fn wc_def_blocks(&self) -> Vec<usize> {
        let mut definition_block = vec![usize::MAX; self.insts.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            for &identifier in block.phis.iter().chain(&block.body) {
                definition_block[identifier as usize] = index;
            }
        }
        definition_block
    }

    fn wc_use_counts(&self) -> Vec<u32> {
        let mut uses = vec![0u32; self.insts.len()];
        for block in &self.blocks {
            for &identifier in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        uses[instruction as usize] = uses[instruction as usize].saturating_add(1);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), _, _)) = block.term {
                uses[c as usize] = uses[c as usize].saturating_add(1);
            }
        }
        uses
    }

    /// True if `v` is proven console-wave-uniform (identical across all 64 lanes of each
    /// console wave; i.e., may depend on `GroupId`, constants, CBV/uniform loads, and `tid >> 6`).
    fn wc_is_cw_uniform(&self, v: V, depth: u8, memo: &mut HashMap<V, bool>) -> bool {
        if let Some(&resource) = memo.get(&v) {
            return resource;
        }
        if depth == 0 {
            return false;
        }
        let resource = match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(instruction) => match &self.insts[instruction as usize].op {
                Op::Bin(Bin::LShr, left, right, _) if self.wc_is_tid(*left) => self
                    .int_k(*right)
                    .is_some_and(|(bit_pattern, k)| bit_pattern == 32 && k >= 6),
                Op::Bin(_, left, right, _) | Op::Cmp(_, left, right) => {
                    self.wc_is_cw_uniform(*left, depth - 1, memo)
                        && self.wc_is_cw_uniform(*right, depth - 1, memo)
                }
                Op::Cast(_, first) | Op::Extract(first, _) => {
                    self.wc_is_cw_uniform(*first, depth - 1, memo)
                }
                Op::Select(c, t, f) => {
                    self.wc_is_cw_uniform(*c, depth - 1, memo)
                        && self.wc_is_cw_uniform(*t, depth - 1, memo)
                        && self.wc_is_cw_uniform(*f, depth - 1, memo)
                }
                Op::Call(f, arguments) => {
                    let name = self.wc_dx_name(*f);
                    match name {
                        "groupId.i32" | "createHandleFromBinding" => true,
                        "createHandleFromHeap" | "annotateHandle" => {
                            arguments.get(1).is_some_and(|&argument| {
                                self.wc_is_cw_uniform(argument, depth - 1, memo)
                            })
                        }
                        "cbufferLoadLegacy.i32" | "cbufferLoadLegacy.f32" => arguments
                            .iter()
                            .skip(1)
                            .all(|&argument| self.wc_is_cw_uniform(argument, depth - 1, memo)),
                        this_name
                            if this_name.starts_with("binary.")
                                || this_name.starts_with("unary.")
                                || this_name.starts_with("unaryBits.")
                                || this_name.starts_with("tertiary.")
                                || this_name.starts_with("rawBufferLoad.")
                                || this_name.starts_with("bufferLoad.")
                                || this_name.starts_with("textureLoad.")
                                || this_name.starts_with("isSpecialFloat.") =>
                        {
                            arguments
                                .iter()
                                .skip(1)
                                .all(|&argument| self.wc_is_cw_uniform(argument, depth - 1, memo))
                        }
                        _ => false,
                    }
                }
                _ => false,
            },
        };
        memo.insert(v, resource);
        resource
    }

    /// Returns true if NO UAV store, UAV atomic, or ROV can execute on any path from entry
    /// reaching `(target_blk, target_pos)` (strictly before `target_pos` in `target_blk`).
    fn wc_no_prior_uav_write(&self, target_block: usize, target_position: usize) -> bool {
        let effects = self.effects();
        let tree = self.dominator_tree();
        let block_count = self.blocks.len();
        let mut wr_in = vec![false; block_count];
        let mut wr_out = vec![false; block_count];
        for _ in 0..32 {
            let mut chg = false;
            for &item in &tree.order {
                let ni = tree.preds[item].iter().any(|&predicate| wr_out[predicate]);
                let mut current = ni;
                for &identifier in &self.blocks[item].body {
                    let effective = self.wc_mem_effect(identifier, &effects);
                    current |= effective.uav_write || effective.uav_atomic || effective.rov;
                }
                if ni != wr_in[item] || current != wr_out[item] {
                    wr_in[item] = ni;
                    wr_out[item] = current;
                    chg = true;
                }
            }
            if !chg {
                break;
            }
        }
        if wr_in[target_block] {
            return false;
        }
        for &identifier in &self.blocks[target_block].body[..target_position] {
            let effective = self.wc_mem_effect(identifier, &effects);
            if effective.uav_write || effective.uav_atomic || effective.rov {
                return false;
            }
        }
        true
    }

    fn wc_match_half_slot(
        &self,
        store_index: V,
        low_index: V,
        high_index: Option<V>,
        group_size: u32,
    ) -> Option<(V, bool)> {
        let is_half = |v: V| -> bool {
            let V::Inst(instruction) = v else {
                return false;
            };
            match &self.insts[instruction as usize].op {
                Op::Bin(Bin::LShr, left, right, _) => {
                    self.int_k(*right) == Some((32, 5))
                        && (self.wc_is_console_lane(*left)
                            || (group_size == 64 && self.wc_is_tid(*left)))
                }
                Op::Bin(Bin::And, left, right, _) => {
                    let check = |x: V, k: V| -> bool {
                        self.int_k(k) == Some((32, 1))
                            && matches!(
                                x,
                                V::Inst(xi) if matches!(
                                    self.insts[xi as usize].op,
                                    Op::Bin(Bin::LShr, t, k5, _)
                                        if self.int_k(k5) == Some((32, 5)) && self.wc_is_tid(t)
                                )
                            )
                    };
                    check(*left, *right) || check(*right, *left)
                }
                _ => false,
            }
        };
        let is_wave32_index = |v: V| -> bool {
            let V::Inst(i) = v else { return false };
            matches!(
                &self.insts[i as usize].op,
                Op::Bin(Bin::LShr, a, b, _) if self.int_k(*b) == Some((32, 5)) && self.wc_is_tid(*a)
            )
        };

        let V::Inst(instruction) = store_index else {
            return None;
        };
        let Op::Bin(Bin::Add, sa, sb, _) = &self.insts[instruction as usize].op else {
            return None;
        };
        let base_opt = if is_half(*sb) {
            Some(*sa)
        } else if is_half(*sa) {
            Some(*sb)
        } else {
            None
        };
        if let Some(base) = base_opt
            && low_index == base
        {
            if let Some(high) = high_index {
                let ok_high = match (self.int_k(base), self.int_k(high)) {
                    (Some((32, second)), Some((32, h))) => h == second + 1,
                    _ => {
                        if let V::Inst(high_i) = high {
                            match &self.insts[high_i as usize].op {
                                Op::Bin(Bin::Add, ha, hb, _) => {
                                    (*ha == base && self.int_k(*hb) == Some((32, 1)))
                                        || (*hb == base && self.int_k(*ha) == Some((32, 1)))
                                        || self.wc_is_plus_one(base, high)
                                }
                                _ => false,
                            }
                        } else {
                            false
                        }
                    }
                };
                if ok_high {
                    return Some((base, true));
                }
            } else {
                return Some((base, true));
            }
        }

        let (k_const, wave_v) = if is_wave32_index(*sb)
            && let Some((32, k)) = self.int_k(*sa)
        {
            (k as u32, *sb)
        } else if is_wave32_index(*sa)
            && let Some((32, k)) = self.int_k(*sb)
        {
            (k as u32, *sa)
        } else {
            return None;
        };
        if let Some(high) = high_index {
            if low_index == store_index
                && let V::Inst(high_i) = high
                && let Op::Bin(Bin::Add, ha, hb, _) = &self.insts[high_i as usize].op
            {
                let xor_v = if self.int_k(*ha) == Some((32, u64::from(k_const))) {
                    Some(*hb)
                } else if self.int_k(*hb) == Some((32, u64::from(k_const))) {
                    Some(*ha)
                } else {
                    None
                };
                if let Some(V::Inst(xi)) = xor_v
                    && let Op::Bin(Bin::Xor, xa, xb, _) = &self.insts[xi as usize].op
                    && ((*xa == wave_v && self.int_k(*xb) == Some((32, 1)))
                        || (*xb == wave_v && self.int_k(*xa) == Some((32, 1))))
                {
                    return Some((V::Const(0), true));
                }
            }
            if group_size == 64
                && self.int_k(low_index) == Some((32, u64::from(k_const)))
                && self.int_k(high) == Some((32, u64::from(k_const + 1)))
            {
                return Some((low_index, true));
            }
        }
        None
    }

    fn wc_is_plus_one(&self, base: V, high: V) -> bool {
        let split_add_k = |v: V| -> Option<(V, u32)> {
            let V::Inst(instruction) = v else { return None };
            let Op::Bin(Bin::Add, left, right, _) = &self.insts[instruction as usize].op else {
                return None;
            };
            if let Some((32, k)) = self.int_k(*right) {
                Some((*left, k as u32))
            } else if let Some((32, k)) = self.int_k(*left) {
                Some((*right, k as u32))
            } else {
                None
            }
        };
        if let (Some((ba, bk)), Some((ha, hk))) = (split_add_k(base), split_add_k(high))
            && ba == ha
            && hk == bk.wrapping_add(1)
        {
            return true;
        }
        false
    }

    // ---------------------------------------------------------------------
    // Pass 1: Group-Uniform Lane-0 Broadcast Hoist (191ecaed L233)
    // ---------------------------------------------------------------------

    fn hoist_uniform_lane0_broadcasts(&mut self, context: &OptContext) -> bool {
        let LdsState::Valid {
            global: lds_global, ..
        } = self.resolve_lds_state()
        else {
            return false;
        };
        let group_size = context.threads.map_or(0, |this_threads| {
            this_threads[0] * this_threads[1] * this_threads[2]
        });
        if group_size < 64 {
            return false;
        }
        let tree = self.dominator_tree();
        let definition_block = self.wc_def_blocks();
        let mut modified = false;

        for &item in &tree.order {
            let content = self.blocks[item].body.clone();
            let mut pos = 0;
            while pos < content.len() {
                let bar_instruction = content[pos];
                if self.barrier_mode(bar_instruction) != Some(BARRIER_SYNC | BARRIER_TGSM) {
                    pos += 1;
                    continue;
                }
                let mut entries: Vec<(u32, V, V)> = Vec::new(); // (store_id, base_idx, val_i)
                let mut first_store_position = pos;
                let mut scan = pos;
                let mut succeeded = true;
                while scan > 0 {
                    scan -= 1;
                    let identifier = content[scan];
                    match &self.insts[identifier as usize].op {
                        Op::Store(pointer, value) => {
                            let Some(store_index) = self.wc_lds_gep(*pointer, lds_global) else {
                                break;
                            };
                            let Some(("waveReadLaneFirst.i32", [_, nested])) =
                                self.wc_call_info(*value)
                            else {
                                break;
                            };
                            let V::Inst(instruction) = store_index else {
                                succeeded = false;
                                break;
                            };
                            let Op::Bin(Bin::Add, sa, sb, _) = &self.insts[instruction as usize].op
                            else {
                                succeeded = false;
                                break;
                            };
                            let is_half = |v: V| -> bool {
                                let V::Inst(hi) = v else { return false };
                                matches!(
                                    &self.insts[hi as usize].op,
                                    Op::Bin(Bin::LShr, a, k, _)
                                        if self.int_k(*k) == Some((32, 5))
                                            && (self.wc_is_console_lane(*a)
                                                || (group_size == 64 && self.wc_is_tid(*a)))
                                )
                            };
                            let base_i = if is_half(*sb) {
                                *sa
                            } else if is_half(*sa) {
                                *sb
                            } else {
                                succeeded = false;
                                break;
                            };
                            entries.push((identifier, base_i, *nested));
                            first_store_position = scan;
                        }
                        Op::Gep(..) | Op::Bin(..) | Op::Cast(..) => {}
                        Op::Call(f, _) if self.wc_dx_name(*f) == "waveReadLaneFirst.i32" => {}
                        _ => break,
                    }
                }
                if !succeeded || entries.is_empty() {
                    pos += 1;
                    continue;
                }
                entries.reverse();

                let mut load_map: HashMap<V, Vec<u32>> = HashMap::default();
                let mut high_used = false;
                let mut after_scan = pos + 1;
                while after_scan < content.len() {
                    let identifier = content[after_scan];
                    if self.barrier_mode(identifier).is_some() {
                        break;
                    }
                    match &self.insts[identifier as usize].op {
                        Op::Load(load) => {
                            if let Some(ld_index) = self.wc_lds_gep(*load, lds_global) {
                                if entries.iter().any(|this_entry| this_entry.1 == ld_index) {
                                    load_map.entry(ld_index).or_default().push(identifier);
                                } else if entries.iter().any(|e| {
                                    self.wc_is_plus_one(e.1, ld_index)
                                        || match ld_index {
                                            V::Inst(k) => matches!(
                                                &self.insts[k as usize].op,
                                                Op::Bin(Bin::Add, a, b_op, _)
                                                    if (*a == e.1 && self.int_k(*b_op) == Some((32, 1)))
                                                        || (*b_op == e.1 && self.int_k(*a) == Some((32, 1)))
                                            ),
                                            _ => false,
                                        }
                                }) {
                                    high_used = true;
                                    break;
                                }
                            }
                        }
                        Op::Store(pointer, _) | Op::AtomicRmw(_, pointer, _) => {
                            if self.wc_lds_gep(*pointer, lds_global).is_some() {
                                break;
                            }
                        }
                        _ => {}
                    }
                    after_scan += 1;
                }
                if high_used
                    || !entries
                        .iter()
                        .all(|this_entry| load_map.contains_key(&this_entry.1))
                {
                    pos += 1;
                    continue;
                }
                if !self.wc_no_prior_uav_write(item, first_store_position) {
                    pos += 1;
                    continue;
                }

                let mut memo_u: HashMap<V, bool> = HashMap::default();
                let mut plan_nodes: Vec<u32> = Vec::new();
                let mut seen_nodes: HashSet<u32> = HashSet::default();
                let mut all_hoistable = true;
                for &(_, _, value_i) in &entries {
                    if !self.wc_check_lane0_pure(
                        value_i,
                        item,
                        &tree,
                        &definition_block,
                        &mut memo_u,
                        &mut seen_nodes,
                        &mut plan_nodes,
                        0,
                    ) {
                        all_hoistable = false;
                        break;
                    }
                }
                if !all_hoistable {
                    pos += 1;
                    continue;
                }

                let mut clone_map: HashMap<V, V> = HashMap::default();
                let mut inserted: Vec<u32> = Vec::new();
                let mut new_values: Vec<(V, V)> = Vec::new();
                for &(_, base_i, value_i) in &entries {
                    let cloned = self.wc_clone_lane0_expr(
                        value_i,
                        item,
                        &tree,
                        &definition_block,
                        &mut clone_map,
                        &mut inserted,
                    );
                    new_values.push((base_i, cloned));
                }

                if let Some(insert_index) = self.blocks[item]
                    .body
                    .iter()
                    .position(|&identifier| identifier == entries[0].0)
                {
                    let tail = self.blocks[item].body.split_off(insert_index);
                    self.blocks[item].body.extend(inserted);
                    self.blocks[item].body.extend(tail);
                }

                let mut to_remove: HashSet<u32> = HashSet::default();
                for (store_id, _, _) in &entries {
                    to_remove.insert(*store_id);
                }
                for (base_i, cloned_v) in new_values {
                    if let Some(loads) = load_map.get(&base_i) {
                        for &load in loads {
                            self.replace_uses(V::Inst(load), cloned_v);
                            to_remove.insert(load);
                        }
                    }
                }
                self.remove_body_insts(item, |identifier| to_remove.contains(&identifier));
                modified = true;
                break;
            }
        }
        modified
    }

    #[allow(clippy::too_many_arguments)]
    fn wc_check_lane0_pure(
        &self,
        v: V,
        use_block: usize,
        tree: &Tree,
        definition_block: &[usize],
        memo_u: &mut HashMap<V, bool>,
        visited: &mut HashSet<u32>,
        order: &mut Vec<u32>,
        depth: u8,
    ) -> bool {
        if depth > 64 {
            return false;
        }
        if self.wc_is_cw_uniform(v, 64, memo_u) {
            return true;
        }
        let V::Inst(instruction) = v else {
            return false;
        };
        if visited.contains(&instruction) {
            return true;
        }
        let b = definition_block[instruction as usize];
        if b == usize::MAX {
            return false;
        }
        match &self.insts[instruction as usize].op {
            Op::Select(condition, t_v, f_v) => {
                if self.wc_is_console_lane0(*condition) {
                    return self.wc_check_lane0_pure(
                        *t_v,
                        use_block,
                        tree,
                        definition_block,
                        memo_u,
                        visited,
                        order,
                        depth + 1,
                    );
                }
                let (c_base, neg) = self.wc_strip_not(*condition);
                if neg && self.wc_is_console_lane0(c_base) {
                    return self.wc_check_lane0_pure(
                        *f_v,
                        use_block,
                        tree,
                        definition_block,
                        memo_u,
                        visited,
                        order,
                        depth + 1,
                    );
                }
                if !tree.dominates(b, use_block) {
                    return false;
                }
                let succeeded = self.wc_check_lane0_pure(
                    *condition,
                    use_block,
                    tree,
                    definition_block,
                    memo_u,
                    visited,
                    order,
                    depth + 1,
                ) && self.wc_check_lane0_pure(
                    *t_v,
                    use_block,
                    tree,
                    definition_block,
                    memo_u,
                    visited,
                    order,
                    depth + 1,
                ) && self.wc_check_lane0_pure(
                    *f_v,
                    use_block,
                    tree,
                    definition_block,
                    memo_u,
                    visited,
                    order,
                    depth + 1,
                );
                if succeeded {
                    visited.insert(instruction);
                    order.push(instruction);
                }
                succeeded
            }
            Op::Phi(inc) => {
                if inc.len() != 2 || b != use_block {
                    return false;
                }
                let (v0, p0) = inc[0];
                let (v1, p1) = inc[1];
                let check_diamond = |then_b: usize, entry_b: usize, then_v: V| -> Option<V> {
                    if tree.preds[then_b].len() != 1 || tree.preds[then_b][0] != entry_b {
                        return None;
                    }
                    let Some(Term::CondBr(condition, t_target, f_target)) =
                        self.blocks[entry_b].term
                    else {
                        return None;
                    };
                    let (c_base, neg) = self.wc_strip_not(condition);
                    let Some(("waveAnyTrue", [_, argument])) = self.wc_call_info(c_base) else {
                        return None;
                    };
                    if !self.wc_is_console_lane0(*argument) {
                        return None;
                    }
                    let taken_when_lane0 = if neg { f_target } else { t_target };
                    if taken_when_lane0 != then_b {
                        return None;
                    }
                    let effects = self.effects();
                    for &ti in &self.blocks[then_b].body {
                        let effective = self.wc_mem_effect(ti, &effects);
                        if effective.lds_write
                            || effective.lds_read
                            || effective.lds_atomic
                            || effective.uav_write
                            || effective.uav_atomic
                            || effective.rov
                            || self.barrier_mode(ti).is_some()
                        {
                            return None;
                        }
                    }
                    Some(then_v)
                };
                let then_v = check_diamond(p0, p1, v0).or_else(|| check_diamond(p1, p0, v1));
                let Some(tv) = then_v else { return false };
                self.wc_check_lane0_pure(
                    tv,
                    use_block,
                    tree,
                    definition_block,
                    memo_u,
                    visited,
                    order,
                    depth + 1,
                )
            }
            Op::Bin(_, x, y, _) | Op::Cmp(_, x, y) => {
                let succeeded = self.wc_check_lane0_pure(
                    *x,
                    use_block,
                    tree,
                    definition_block,
                    memo_u,
                    visited,
                    order,
                    depth + 1,
                ) && self.wc_check_lane0_pure(
                    *y,
                    use_block,
                    tree,
                    definition_block,
                    memo_u,
                    visited,
                    order,
                    depth + 1,
                );
                if succeeded {
                    visited.insert(instruction);
                    order.push(instruction);
                }
                succeeded
            }
            Op::Cast(_, x) | Op::Extract(x, _) => {
                let succeeded = self.wc_check_lane0_pure(
                    *x,
                    use_block,
                    tree,
                    definition_block,
                    memo_u,
                    visited,
                    order,
                    depth + 1,
                );
                if succeeded {
                    visited.insert(instruction);
                    order.push(instruction);
                }
                succeeded
            }
            Op::Call(f, arguments) => {
                let name = self.wc_dx_name(*f);
                let allowed = name == "createHandleFromHeap"
                    || name == "createHandleFromBinding"
                    || name == "annotateHandle"
                    || name.starts_with("binary.")
                    || name.starts_with("unary.")
                    || name.starts_with("unaryBits.")
                    || name.starts_with("tertiary.")
                    || name.starts_with("rawBufferLoad.")
                    || name.starts_with("bufferLoad.")
                    || name.starts_with("textureLoad.")
                    || name.starts_with("cbufferLoadLegacy.");
                if !allowed {
                    return false;
                }
                let succeeded = arguments.iter().skip(1).all(|&argument| {
                    self.wc_check_lane0_pure(
                        argument,
                        use_block,
                        tree,
                        definition_block,
                        memo_u,
                        visited,
                        order,
                        depth + 1,
                    )
                });
                if succeeded {
                    visited.insert(instruction);
                    order.push(instruction);
                }
                succeeded
            }
            _ => false,
        }
    }

    fn wc_clone_lane0_expr(
        &mut self,
        v: V,
        use_block: usize,
        tree: &Tree,
        definition_block: &[usize],
        clone_map: &mut HashMap<V, V>,
        inserted: &mut Vec<u32>,
    ) -> V {
        if let Some(&mapped) = clone_map.get(&v) {
            return mapped;
        }
        let V::Inst(instruction) = v else { return v };
        // If `v` is already CW-uniform and strictly dominates `use_blk`, reuse it directly without cloning!
        let mut memo_u: HashMap<V, bool> = HashMap::default();
        let get_result = definition_block
            .get(instruction as usize)
            .copied()
            .unwrap_or(usize::MAX);
        if get_result != usize::MAX
            && get_result != use_block
            && tree.dominates(get_result, use_block)
            && self.wc_is_cw_uniform(v, 64, &mut memo_u)
        {
            clone_map.insert(v, v);
            return v;
        }
        let inst = self.insts[instruction as usize].clone();
        let resource = match inst.op {
            Op::Select(condition, t_v, f_v) => {
                if self.wc_is_console_lane0(condition) {
                    let call_result = self.wc_clone_lane0_expr(
                        t_v,
                        use_block,
                        tree,
                        definition_block,
                        clone_map,
                        inserted,
                    );
                    clone_map.insert(v, call_result);
                    return call_result;
                }
                let (c_base, neg) = self.wc_strip_not(condition);
                if neg && self.wc_is_console_lane0(c_base) {
                    let call_result = self.wc_clone_lane0_expr(
                        f_v,
                        use_block,
                        tree,
                        definition_block,
                        clone_map,
                        inserted,
                    );
                    clone_map.insert(v, call_result);
                    return call_result;
                }
                let nc = self.wc_clone_lane0_expr(
                    condition,
                    use_block,
                    tree,
                    definition_block,
                    clone_map,
                    inserted,
                );
                let nt = self.wc_clone_lane0_expr(
                    t_v,
                    use_block,
                    tree,
                    definition_block,
                    clone_map,
                    inserted,
                );
                let nf = self.wc_clone_lane0_expr(
                    f_v,
                    use_block,
                    tree,
                    definition_block,
                    clone_map,
                    inserted,
                );
                let nid = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: inst.ty,
                    op: Op::Select(nc, nt, nf),
                });
                inserted.push(nid);
                V::Inst(nid)
            }
            Op::Phi(inc) => {
                let (v0, p0) = inc[0];
                let (v1, p1) = inc[1];
                let then_v = if tree.preds[p0].len() == 1 && tree.preds[p0][0] == p1 {
                    v0
                } else {
                    v1
                };
                let call_result = self.wc_clone_lane0_expr(
                    then_v,
                    use_block,
                    tree,
                    definition_block,
                    clone_map,
                    inserted,
                );
                clone_map.insert(v, call_result);
                return call_result;
            }
            Op::Bin(operation, first, b_operation, fl) => {
                let na = self.wc_clone_lane0_expr(
                    first,
                    use_block,
                    tree,
                    definition_block,
                    clone_map,
                    inserted,
                );
                let nb = self.wc_clone_lane0_expr(
                    b_operation,
                    use_block,
                    tree,
                    definition_block,
                    clone_map,
                    inserted,
                );
                let nid = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: inst.ty,
                    op: Op::Bin(operation, na, nb, fl),
                });
                inserted.push(nid);
                V::Inst(nid)
            }
            Op::Cmp(p, first, b_operation) => {
                let na = self.wc_clone_lane0_expr(
                    first,
                    use_block,
                    tree,
                    definition_block,
                    clone_map,
                    inserted,
                );
                let nb = self.wc_clone_lane0_expr(
                    b_operation,
                    use_block,
                    tree,
                    definition_block,
                    clone_map,
                    inserted,
                );
                let nid = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: inst.ty,
                    op: Op::Cmp(p, na, nb),
                });
                inserted.push(nid);
                V::Inst(nid)
            }
            Op::Cast(c, first) => {
                let na = self.wc_clone_lane0_expr(
                    first,
                    use_block,
                    tree,
                    definition_block,
                    clone_map,
                    inserted,
                );
                let nid = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: inst.ty,
                    op: Op::Cast(c, na),
                });
                inserted.push(nid);
                V::Inst(nid)
            }
            Op::Extract(first, index) => {
                let na = self.wc_clone_lane0_expr(
                    first,
                    use_block,
                    tree,
                    definition_block,
                    clone_map,
                    inserted,
                );
                let nid = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: inst.ty,
                    op: Op::Extract(na, index),
                });
                inserted.push(nid);
                V::Inst(nid)
            }
            Op::Call(f, arguments) => {
                let mut nargs = Vec::with_capacity(arguments.len());
                for (index, argument) in arguments.into_iter().enumerate() {
                    if index == 0 {
                        nargs.push(argument);
                    } else {
                        nargs.push(self.wc_clone_lane0_expr(
                            argument,
                            use_block,
                            tree,
                            definition_block,
                            clone_map,
                            inserted,
                        ));
                    }
                }
                let nid = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: inst.ty,
                    op: Op::Call(f, nargs),
                });
                inserted.push(nid);
                V::Inst(nid)
            }
            _ => v,
        };
        clone_map.insert(v, resource);
        resource
    }

    // ---------------------------------------------------------------------
    // Pass 2: Monotonic Lane-0 Dominator & Single-Thread `Wave64AnyTrue`
    // ---------------------------------------------------------------------

    fn simplify_monotonic_wave64_any_true(&mut self, context: &OptContext) -> bool {
        let LdsState::Valid {
            global: lds_global, ..
        } = self.resolve_lds_state()
        else {
            return false;
        };
        let group_size = context.threads.map_or(0, |this_threads| {
            this_threads[0] * this_threads[1] * this_threads[2]
        });
        if group_size < 64 {
            return false;
        }
        let exchanges = self.wc_find_half_exchanges(lds_global, group_size);
        let mut modified = false;

        for exchange in exchanges {
            let HalfExchangeKind::WaveAnyTrue(condition) = exchange.kind else {
                continue;
            };
            if !exchange.is_console_wave_pair {
                continue;
            }
            let Some(or_instruction) = exchange.or_inst else {
                continue;
            };
            let uses = self.wc_use_counts();
            if uses[exchange.lo_load as usize] != 1 {
                continue;
            }
            let Some(high_load) = exchange.hi_load else {
                continue;
            };
            if uses[high_load as usize] != 1 {
                continue;
            }

            // Case 2A: exact single-thread predicate `tid == C` -> `(tid >> 6) == (C >> 6)`.
            if let Some(t0) = self.wc_single_thread_pred(condition, true) {
                let Some(thread_id_v) = self.wc_find_dominating_tid(exchange.block) else {
                    continue;
                };
                let Some(instruction_position) = self.blocks[exchange.block]
                    .body
                    .iter()
                    .position(|&identifier| identifier == exchange.store_insts[0])
                else {
                    continue;
                };
                let i32t = self.int(32);
                let i1t = self.int(1);
                let k6 = self.i32(6);
                let kw = self.i32(t0 >> 6);
                let wave_id = self.wc_insert_inst(
                    exchange.block,
                    instruction_position,
                    i32t,
                    Op::Bin(Bin::LShr, thread_id_v, k6, 0),
                );
                let eq = self.wc_insert_inst(
                    exchange.block,
                    instruction_position + 1,
                    i1t,
                    Op::Cmp(pred::EQ, wave_id, kw),
                );
                let z = self.wc_insert_inst(
                    exchange.block,
                    instruction_position + 2,
                    i32t,
                    Op::Cast(Cast::ZExt, eq),
                );
                self.replace_uses(V::Inst(or_instruction), z);
                if let Some(ne_instruction) = exchange.ne_inst {
                    self.replace_uses(V::Inst(ne_instruction), eq);
                }
                self.wc_remove_exchange(&exchange);
                modified = true;
                continue;
            }

            // Case 2B: conjunction of monotonic non-wrapping upper bounds minimized at lane 0.
            let mut terms: Vec<(V, bool)> = Vec::new();
            self.wc_collect_conjuncts(condition, false, &mut terms, 0);
            if terms.is_empty() {
                continue;
            }
            let mut memo_u: HashMap<V, bool> = HashMap::default();
            let mut analyzed: Vec<MonotonicTerm> = Vec::new();
            let mut all_ok = true;
            for &(tv, tneg) in &terms {
                if let Some(mt) = self.wc_analyze_monotonic_term(tv, tneg, &mut memo_u) {
                    analyzed.push(mt);
                } else {
                    all_ok = false;
                    break;
                }
            }
            if !all_ok || analyzed.is_empty() {
                continue;
            }

            let needs_thread_id = analyzed.iter().any(|mt| {
                matches!(
                    mt,
                    MonotonicTerm::UpperBound {
                        wave_shift: Some(_),
                        ..
                    }
                )
            });
            let thread_id_v = if needs_thread_id {
                match self.wc_find_dominating_tid(exchange.block) {
                    Some(t) => Some(t),
                    None => continue,
                }
            } else {
                None
            };

            let Some(mut instruction_position) = self.blocks[exchange.block]
                .body
                .iter()
                .position(|&identifier| identifier == exchange.store_insts[0])
            else {
                continue;
            };
            let i32t = self.int(32);
            let i1t = self.int(1);
            let f32t = self.float();
            let mut accumulated: Option<V> = None;
            for mt in analyzed {
                let term_v = match mt {
                    MonotonicTerm::Uniform(uniform) => uniform,
                    MonotonicTerm::AlwaysTrueAtLane0 => continue,
                    MonotonicTerm::UpperBound {
                        base,
                        wave_shift,
                        bound,
                        is_float,
                    } => {
                        let minimum_x = if let Some((s, m)) = wave_shift {
                            let k6 = self.i32(6);
                            let w = self.wc_insert_inst(
                                exchange.block,
                                instruction_position,
                                i32t,
                                Op::Bin(Bin::LShr, thread_id_v.unwrap(), k6, 0),
                            );
                            instruction_position += 1;
                            let shifted = if s < 6 {
                                let ks = self.i32(6 - s);
                                let sh = self.wc_insert_inst(
                                    exchange.block,
                                    instruction_position,
                                    i32t,
                                    Op::Bin(Bin::Shl, w, ks, 0),
                                );
                                instruction_position += 1;
                                sh
                            } else {
                                w
                            };
                            let masked = if let Some(mask_value) = m {
                                let km = self.i32(mask_value);
                                let ma = self.wc_insert_inst(
                                    exchange.block,
                                    instruction_position,
                                    i32t,
                                    Op::Bin(Bin::And, shifted, km, 0),
                                );
                                instruction_position += 1;
                                ma
                            } else {
                                shifted
                            };
                            let running_sum = self.wc_insert_inst(
                                exchange.block,
                                instruction_position,
                                i32t,
                                Op::Bin(Bin::Add, base, masked, 0),
                            );
                            instruction_position += 1;
                            running_sum
                        } else {
                            base
                        };
                        if is_float {
                            let fx = self.wc_insert_inst(
                                exchange.block,
                                instruction_position,
                                f32t,
                                Op::Cast(Cast::UiToFp, minimum_x),
                            );
                            instruction_position += 1;
                            let wc_insert_inst_result = self.wc_insert_inst(
                                exchange.block,
                                instruction_position,
                                i1t,
                                Op::Cmp(pred::OGT, bound, fx),
                            );
                            instruction_position += 1;
                            wc_insert_inst_result
                        } else {
                            let wc_insert_inst_result = self.wc_insert_inst(
                                exchange.block,
                                instruction_position,
                                i1t,
                                Op::Cmp(pred::IULT, minimum_x, bound),
                            );
                            instruction_position += 1;
                            wc_insert_inst_result
                        }
                    }
                };
                accumulated = Some(match accumulated {
                    None => term_v,
                    Some(previous) => {
                        let wc_insert_inst_result = self.wc_insert_inst(
                            exchange.block,
                            instruction_position,
                            i1t,
                            Op::Bin(Bin::And, previous, term_v, 0),
                        );
                        instruction_position += 1;
                        wc_insert_inst_result
                    }
                });
            }
            let resource_bool = accumulated.unwrap_or_else(|| self.bool(true));
            let z = self.wc_insert_inst(
                exchange.block,
                instruction_position,
                i32t,
                Op::Cast(Cast::ZExt, resource_bool),
            );
            self.replace_uses(V::Inst(or_instruction), z);
            if let Some(ne_instruction) = exchange.ne_inst {
                self.replace_uses(V::Inst(ne_instruction), resource_bool);
            }
            self.wc_remove_exchange(&exchange);
            modified = true;
        }
        modified
    }

    fn wc_find_dominating_tid(&self, block: usize) -> Option<V> {
        let tree = self.dominator_tree();
        let mut current = block;
        loop {
            for &id in &self.blocks[current].body {
                if matches!(
                    self.wc_call_info(V::Inst(id)),
                    Some(("flattenedThreadIdInGroup.i32", _))
                ) {
                    return Some(V::Inst(id));
                }
            }
            if current == 0 {
                return None;
            }
            let following = tree.idom[current];
            if following == current || following == usize::MAX {
                return None;
            }
            current = following;
        }
    }

    /// Collects conjuncts `(v, negated)` whose logical AND equals `(root ^ init_neg)`.
    fn wc_collect_conjuncts(
        &self,
        v: V,
        initial_neg: bool,
        output: &mut Vec<(V, bool)>,
        depth: u8,
    ) {
        if depth > 16 {
            output.push((v, initial_neg));
            return;
        }
        let (base, strip_neg) = self.wc_strip_not(v);
        let neg = initial_neg ^ strip_neg;
        if let V::Inst(instruction) = base {
            match &self.insts[instruction as usize].op {
                Op::Bin(Bin::And, left, right, _) if !neg => {
                    self.wc_collect_conjuncts(*left, false, output, depth + 1);
                    self.wc_collect_conjuncts(*right, false, output, depth + 1);
                    return;
                }
                Op::Bin(Bin::Or, left, right, _) if neg => {
                    // De Morgan: `!(a || b)` == `(!a) && (!b)`
                    self.wc_collect_conjuncts(*left, true, output, depth + 1);
                    self.wc_collect_conjuncts(*right, true, output, depth + 1);
                    return;
                }
                Op::Select(c, t_v, f_v) if neg => {
                    // `!select(c, t, true)` == `c && !t`
                    if self.int_k(*f_v) == Some((1, 1)) {
                        self.wc_collect_conjuncts(*c, false, output, depth + 1);
                        self.wc_collect_conjuncts(*t_v, true, output, depth + 1);
                        return;
                    }
                    // `!select(c, true, f)` == `!c && !f`
                    if self.int_k(*t_v) == Some((1, 1)) {
                        self.wc_collect_conjuncts(*c, true, output, depth + 1);
                        self.wc_collect_conjuncts(*f_v, true, output, depth + 1);
                        return;
                    }
                }
                Op::Select(c, t_v, f_v) if !neg => {
                    // `select(c, t, false)` == `c && t`
                    if self.int_k(*f_v) == Some((1, 0)) {
                        self.wc_collect_conjuncts(*c, false, output, depth + 1);
                        self.wc_collect_conjuncts(*t_v, false, output, depth + 1);
                        return;
                    }
                    // `select(c, false, f)` == `!c && f`
                    if self.int_k(*t_v) == Some((1, 0)) {
                        self.wc_collect_conjuncts(*c, true, output, depth + 1);
                        self.wc_collect_conjuncts(*f_v, false, output, depth + 1);
                        return;
                    }
                }
                _ => {}
            }
        }
        output.push((base, neg));
    }

    fn wc_analyze_monotonic_term(
        &self,
        base: V,
        neg: bool,
        memo_u: &mut HashMap<V, bool>,
    ) -> Option<MonotonicTerm> {
        if !neg && self.wc_is_cw_uniform(base, 64, memo_u) {
            return Some(MonotonicTerm::Uniform(base));
        }
        let V::Inst(instruction) = base else {
            return None;
        };
        let Op::Cmp(p, left, right) = self.insts[instruction as usize].op else {
            return None;
        };
        let effective_p = if neg { self.wc_invert_int_pred(p)? } else { p };
        self.wc_analyze_cmp_term(effective_p, left, right, memo_u)
    }

    fn wc_invert_int_pred(&self, number: u8) -> Option<u8> {
        match number {
            pred::IULT => Some(pred::IUGE),
            pred::IULE => Some(pred::IUGT),
            pred::IUGT => Some(pred::IULE),
            pred::IUGE => Some(pred::IULT),
            pred::EQ => Some(pred::NE),
            pred::NE => Some(pred::EQ),
            _ => None,
        }
    }

    fn wc_analyze_cmp_term(
        &self,
        number: u8,
        first: V,
        second: V,
        memo_u: &mut HashMap<V, bool>,
    ) -> Option<MonotonicTerm> {
        let (expression, bound, is_float) = match number {
            pred::IULT => (first, second, false),
            pred::IUGT => (second, first, false),
            pred::OLT => (first, second, true),
            pred::OGT => (second, first, true),
            _ => return None,
        };
        if !self.wc_is_cw_uniform(bound, 64, memo_u) {
            return None;
        }
        if !is_float
            && let Some((32, c)) = self.int_k(bound)
            && c >= 1
            && (self.wc_is_console_lane(expression) || self.wc_is_tid(expression))
        {
            return Some(MonotonicTerm::AlwaysTrueAtLane0);
        }
        let int_expression = if is_float {
            let V::Inst(instruction) = expression else {
                return None;
            };
            let Op::Cast(Cast::UiToFp, nested) = self.insts[instruction as usize].op else {
                return None;
            };
            nested
        } else {
            expression
        };
        let (base, wave_shift) = self.wc_decompose_aligned_lane_sum(int_expression, memo_u)?;
        Some(MonotonicTerm::UpperBound {
            base,
            wave_shift,
            bound,
            is_float,
        })
    }

    fn wc_decompose_aligned_lane_sum(
        &self,
        v: V,
        memo_u: &mut HashMap<V, bool>,
    ) -> Option<(V, Option<(u32, Option<u32>)>)> {
        let V::Inst(instruction) = v else { return None };
        let (left, right) = match &self.insts[instruction as usize].op {
            Op::Bin(Bin::Add | Bin::Or, left, right, _) => (*left, *right),
            _ => return None,
        };
        let (base, off) = if self.wc_is_cw_uniform(left, 64, memo_u) {
            (left, right)
        } else if self.wc_is_cw_uniform(right, 64, memo_u) {
            (right, left)
        } else {
            return None;
        };
        let zbits = self.wc_known_trailing_zeros(base);
        if zbits == 0 {
            return None;
        }
        let align_cap = 1u64 << zbits.min(31);
        let (maximum_total, wave_shift) = self.wc_lane_offset_info(off)?;
        if maximum_total >= align_cap {
            return None;
        }
        Some((base, wave_shift))
    }

    fn wc_known_trailing_zeros(&self, v: V) -> u32 {
        if let Some((32, k)) = self.int_k(v) {
            return if k == 0 {
                32
            } else {
                (k as u32).trailing_zeros()
            };
        }
        let V::Inst(instruction) = v else { return 0 };
        match &self.insts[instruction as usize].op {
            Op::Bin(Bin::Shl, _, second, _) => {
                self.int_k(*second).map_or(0, |(_, k)| (k as u32).min(31))
            }
            Op::Bin(Bin::And, left, right, _) => self
                .wc_known_trailing_zeros(*left)
                .max(self.wc_known_trailing_zeros(*right)),
            Op::Select(_, t, f) => self
                .wc_known_trailing_zeros(*t)
                .min(self.wc_known_trailing_zeros(*f)),
            _ => 0,
        }
    }

    fn wc_lane_offset_info(&self, v: V) -> Option<(u64, Option<(u32, Option<u32>)>)> {
        let V::Inst(instruction) = v else { return None };
        match &self.insts[instruction as usize].op {
            Op::Bin(Bin::And, left, right, _) => {
                let (src, m) = match (self.int_k(*left), self.int_k(*right)) {
                    (_, Some((32, m))) => (*left, m as u32),
                    (Some((32, m)), _) => (*right, m as u32),
                    _ => return None,
                };
                if matches!(self.wc_call_info(src), Some(("waveGetLaneIndex", _))) && m <= 31 {
                    return Some((u64::from(m), None));
                }
                if self.wc_is_console_lane(src) && m <= 63 {
                    return Some((u64::from(m), None));
                }
                if self.wc_is_tid(src) && m <= 63 {
                    return Some((u64::from(m), None));
                }
                if let V::Inst(si) = src
                    && let Op::Bin(Bin::LShr, sa, sb, _) = &self.insts[si as usize].op
                    && let Some((32, s)) = self.int_k(*sb)
                    && (1..6).contains(&s)
                {
                    let s = s as u32;
                    if self.wc_is_console_lane(*sa) {
                        return Some((u64::from(m.min(63 >> s)), None));
                    }
                    if self.wc_is_tid(*sa) && (m & (m + 1)) == 0 {
                        return Some((u64::from(m), Some((s, Some(m)))));
                    }
                }
                None
            }
            Op::Bin(Bin::LShr, left, right, _) => {
                let (_, s) = self.int_k(*right)?;
                if (1..6).contains(&s) && self.wc_is_console_lane(*left) {
                    return Some((u64::from(63u32 >> (s as u32)), None));
                }
                None
            }
            _ => None,
        }
    }

    // ---------------------------------------------------------------------
    // Pass 3: Idempotent Epilogue Store/Atomic Wave-Elect (191ecaed L12685 & L12736)
    // ---------------------------------------------------------------------

    fn lower_idempotent_epilogue_elect(&mut self, context: &OptContext) -> bool {
        let LdsState::Valid {
            global: lds_global, ..
        } = self.resolve_lds_state()
        else {
            return false;
        };
        let group_size = context.threads.map_or(0, |this_threads| {
            this_threads[0] * this_threads[1] * this_threads[2]
        });
        if group_size < 64 {
            return false;
        }
        let exchanges = self.wc_find_half_exchanges(lds_global, group_size);
        let definition_block = self.wc_def_blocks();
        let mut modified = false;

        let mut by_block: HashMap<usize, Vec<HalfExchange>> = HashMap::default();
        for ex in exchanges {
            if matches!(ex.kind, HalfExchangeKind::WaveBallot(_)) && ex.is_console_wave_pair {
                by_block.entry(ex.block).or_default().push(ex);
            }
        }

        let n_blocks = self.blocks.len();
        for b_check in 0..n_blocks {
            let Some(Term::CondBr(any_condition, b_elect, b_ret1)) = self.blocks[b_check].term
            else {
                continue;
            };
            if !self.wc_is_trivial_ret(b_ret1) {
                continue;
            }
            let Some((ex1, condition_any)) =
                self.wc_match_ballot_any(any_condition, &by_block, &definition_block)
            else {
                continue;
            };
            let Some(elect_exs) = by_block.get(&b_elect) else {
                continue;
            };
            if elect_exs.len() != 1 {
                continue;
            }
            let ex2 = elect_exs[0].clone();
            let HalfExchangeKind::WaveBallot(condition_act) = ex2.kind else {
                continue;
            };
            if !self.wc_implies(condition_any, condition_act) {
                continue;
            }
            let Some(Term::CondBr(_, b_ret2, b_body)) = self.blocks[b_elect].term else {
                continue;
            };
            if !self.wc_is_trivial_ret(b_ret2) {
                continue;
            }
            let Some(eq_lane_instruction) =
                self.wc_find_firstbit_eq_lane(b_elect, ex2.lo_load, ex2.hi_load)
            else {
                continue;
            };
            if !self.wc_verify_idempotent_epilogue_body(b_body, b_ret1) {
                continue;
            }

            let i1t = self.int(1);
            let i32t = self.int(32);
            let Some(pos1) = self.blocks[ex1.block]
                .body
                .iter()
                .position(|&identifier| identifier == ex1.store_insts[0])
            else {
                continue;
            };
            let f_any = self.wc_dx_func("waveAnyTrue", Attr::NoUnwind, i1t, &[i1t]);
            let operation_any = self.i32(113);
            let host_any = self.wc_insert_inst(
                ex1.block,
                pos1,
                i1t,
                Op::Call(f_any, vec![operation_any, condition_any]),
            );
            self.replace_uses(any_condition, host_any);
            self.wc_remove_exchange(&ex1);

            let Some(pos2) = self.blocks[b_elect]
                .body
                .iter()
                .position(|&identifier| identifier == ex2.store_insts[0])
            else {
                continue;
            };
            let Some(ballot_x) = self.wc_find_ballot_extract(&ex2) else {
                continue;
            };
            let f_fbl = self.wc_dx_func("unaryBits.i32", Attr::ReadNone, i32t, &[i32t]);
            let operation_fbl = self.i32(32);
            let f_lane = self.wc_dx_func("waveGetLaneIndex", Attr::ReadOnly, i32t, &[]);
            let operation_lane = self.i32(111);
            let host_fbl = self.wc_insert_inst(
                b_elect,
                pos2,
                i32t,
                Op::Call(f_fbl, vec![operation_fbl, ballot_x]),
            );
            let host_lane = self.wc_insert_inst(
                b_elect,
                pos2 + 1,
                i32t,
                Op::Call(f_lane, vec![operation_lane]),
            );
            let host_eq = self.wc_insert_inst(
                b_elect,
                pos2 + 2,
                i1t,
                Op::Cmp(pred::EQ, host_fbl, host_lane),
            );
            self.replace_uses(V::Inst(eq_lane_instruction), host_eq);
            self.wc_remove_exchange(&ex2);
            modified = true;
        }
        modified
    }

    fn wc_is_trivial_ret(&self, blk: usize) -> bool {
        self.blocks[blk].phis.is_empty()
            && self.blocks[blk].body.is_empty()
            && matches!(self.blocks[blk].term, Some(Term::Ret))
    }

    pub(super) fn wc_implies(&self, first: V, second: V) -> bool {
        if first == second {
            return true;
        }
        if let V::Inst(instruction) = first
            && let Op::Bin(Bin::And, x, y, _) = self.insts[instruction as usize].op
        {
            return self.wc_implies(x, second) || self.wc_implies(y, second);
        }
        false
    }

    fn wc_match_ballot_any(
        &self,
        any_condition: V,
        by_block: &HashMap<usize, Vec<HalfExchange>>,
        definition_block: &[usize],
    ) -> Option<(HalfExchange, V)> {
        let V::Inst(instruction) = any_condition else {
            return None;
        };
        let Op::Cmp(pred::NE, lhs, rhs) = &self.insts[instruction as usize].op else {
            return None;
        };
        let sum_v = if self.int_k(*rhs) == Some((32, 0)) {
            *lhs
        } else if self.int_k(*lhs) == Some((32, 0)) {
            *rhs
        } else {
            return None;
        };
        let V::Inst(si) = sum_v else { return None };
        let (low_cand, high_cand) = match &self.insts[si as usize].op {
            Op::Bin(Bin::Add, left, right, _) => {
                let cb = |x: V| -> Option<u32> {
                    let ("unaryBits.i32", [operation, V::Inst(argument)]) = self.wc_call_info(x)?
                    else {
                        return None;
                    };
                    (self.int_k(*operation) == Some((32, 31))).then_some(*argument)
                };
                (cb(*left)?, cb(*right)?)
            }
            Op::Bin(Bin::Or, V::Inst(left), V::Inst(right), _) => (*left, *right),
            _ => return None,
        };
        let second = definition_block[low_cand as usize];
        let exs = by_block.get(&second)?;
        let uses = self.wc_use_counts();
        for ex in exs {
            if (ex.lo_load == low_cand && ex.hi_load == Some(high_cand))
                || (ex.lo_load == high_cand && ex.hi_load == Some(low_cand))
            {
                if let HalfExchangeKind::WaveBallot(wave_ballot) = ex.kind
                    && uses[ex.lo_load as usize] == 1
                    && uses[ex.hi_load? as usize] == 1
                {
                    return Some((ex.clone(), wave_ballot));
                }
            }
        }
        None
    }

    fn wc_find_firstbit_eq_lane(
        &self,
        block: usize,
        low_load: u32,
        high_load: Option<u32>,
    ) -> Option<u32> {
        let high_load = high_load?;
        let mut fbl_low = None;
        let mut fbl_high = None;
        for &identifier in &self.blocks[block].body {
            if let Some(("unaryBits.i32", [operation, argument])) =
                self.wc_call_info(V::Inst(identifier))
                && self.int_k(*operation) == Some((32, 32))
            {
                if *argument == V::Inst(low_load) {
                    fbl_low = Some(identifier);
                } else if *argument == V::Inst(high_load) {
                    fbl_high = Some(identifier);
                }
            }
        }
        let (fbl_low, _fbl_hi) = (fbl_low?, fbl_high?);
        let mut first64 = None;
        for &identifier in &self.blocks[block].body {
            if let Op::Select(_, t_v, _) = self.insts[identifier as usize].op
                && t_v == V::Inst(fbl_low)
            {
                first64 = Some(identifier);
            }
        }
        let first64 = first64?;
        for &identifier in &self.blocks[block].body {
            if let Op::Cmp(pred::EQ, left, right) = self.insts[identifier as usize].op
                && (left == V::Inst(first64) || right == V::Inst(first64))
            {
                return Some(identifier);
            }
        }
        None
    }

    fn wc_find_ballot_extract(&self, half_exchange: &HalfExchange) -> Option<V> {
        let st_id = *half_exchange.store_insts.last()?;
        let Op::Store(_, value) = self.insts[st_id as usize].op else {
            return None;
        };
        Some(value)
    }

    fn wc_verify_idempotent_epilogue_body(&self, b_body: usize, b_result: usize) -> bool {
        let mut region = Vec::new();
        let mut workload = vec![b_body];
        let mut visited = HashSet::default();
        while let Some(second) = workload.pop() {
            if second == b_result || !visited.insert(second) {
                continue;
            }
            if region.len() >= 4 {
                return false;
            }
            region.push(second);
            match self.blocks[second].term {
                Some(Term::Br(t)) => workload.push(t),
                Some(Term::CondBr(_, t, f)) => {
                    workload.push(t);
                    workload.push(f);
                }
                Some(Term::Ret) => {}
                None => return false,
            }
        }
        let effects = self.effects();
        let uses = self.wc_use_counts();
        let mut memo_u: HashMap<V, bool> = HashMap::default();
        let mut saw_write = false;
        for &item in &region {
            for &identifier in &self.blocks[item].body {
                if self.barrier_mode(identifier).is_some() {
                    return false;
                }
                let effective = self.wc_mem_effect(identifier, &effects);
                if effective.lds_write || effective.lds_atomic || effective.rov {
                    return false;
                }
                if effective.uav_atomic {
                    let Some((name, arguments)) = self.wc_call_info(V::Inst(identifier)) else {
                        return false;
                    };
                    if !name.starts_with("atomicBinOp.") {
                        return false;
                    }
                    if uses[identifier as usize] != 0 {
                        return false;
                    }
                    let Some((_, aop)) =
                        arguments.get(2).and_then(|&argument| self.int_k(argument))
                    else {
                        return false;
                    };
                    if !matches!(aop, 1 | 2 | 4 | 5 | 6 | 7) {
                        return false;
                    }
                    if !arguments.iter().skip(1).all(|&a| {
                        matches!(a, V::Const(_)) || self.wc_is_cw_uniform(a, 64, &mut memo_u)
                    }) {
                        return false;
                    }
                    saw_write = true;
                } else if effective.uav_write {
                    let Some((name, arguments)) = self.wc_call_info(V::Inst(identifier)) else {
                        return false;
                    };
                    if name != "bufferStore.f32"
                        && name != "bufferStore.i32"
                        && name != "rawBufferStore.i32"
                    {
                        return false;
                    }
                    if arguments.len() < 9 {
                        return false;
                    }
                    let store_handle = arguments[1];
                    let store_coordinate = arguments[2];
                    let store_coord1 = arguments[3];
                    let store_mask = arguments[8];
                    for (index, oblk) in self.blocks.iter().enumerate() {
                        if visited.contains(&index) {
                            continue;
                        }
                        for &oid in &oblk.body {
                            if let Some((oname, _)) = self.wc_call_info(V::Inst(oid))
                                && oname == name
                            {
                                return false;
                            }
                        }
                    }
                    if !self.wc_is_cw_uniform(store_handle, 64, &mut memo_u) {
                        return false;
                    }
                    let coordinate_unwrapped = self.wc_unwrap_elect_select(store_coordinate);
                    if !self.wc_is_cw_uniform(coordinate_unwrapped, 64, &mut memo_u) {
                        return false;
                    }
                    if !matches!(store_coord1, V::Const(_))
                        && !self.wc_is_cw_uniform(
                            self.wc_unwrap_elect_select(store_coord1),
                            64,
                            &mut memo_u,
                        )
                    {
                        return false;
                    }
                    let Some((_, mask_bits)) = self.int_k(store_mask) else {
                        return false;
                    };
                    let val0_rmw = self.wc_idempotent_rmw_core(
                        arguments[4],
                        store_handle,
                        store_coordinate,
                        store_coord1,
                        0,
                    );
                    for index in 0..4usize {
                        let v_ch = arguments[4 + index];
                        if (mask_bits & (1u64 << index)) == 0 {
                            if !matches!(v_ch, V::Const(_))
                                && !self.wc_is_cw_uniform(v_ch, 64, &mut memo_u)
                            {
                                return false;
                            }
                            continue;
                        }
                        let succeeded = self.wc_is_cw_uniform(v_ch, 64, &mut memo_u)
                            || self
                                .wc_idempotent_rmw_core(
                                    v_ch,
                                    store_handle,
                                    store_coordinate,
                                    store_coord1,
                                    index as u32,
                                )
                                .is_some()
                            || (index > 0
                                && val0_rmw.is_some()
                                && self.wc_idempotent_rmw_core(
                                    v_ch,
                                    store_handle,
                                    store_coordinate,
                                    store_coord1,
                                    0,
                                ) == val0_rmw);
                        if !succeeded {
                            return false;
                        }
                    }
                    saw_write = true;
                }
            }
        }
        saw_write
    }

    fn wc_unwrap_elect_select(&self, mut v: V) -> V {
        for _ in 0..4 {
            let V::Inst(instruction) = v else { break };
            match &self.insts[instruction as usize].op {
                Op::Select(_, t_v, _) => v = *t_v,
                Op::Call(f, arguments)
                    if self.wc_dx_name(*f) == "binary.i32"
                        && arguments.first().and_then(|&argument| self.int_k(argument))
                            == Some((32, 40)) =>
                {
                    let nested = self.wc_unwrap_elect_select(arguments[1]);
                    if nested != arguments[1] {
                        return nested;
                    }
                    break;
                }
                _ => break,
            }
        }
        v
    }

    fn wc_idempotent_rmw_core(
        &self,
        mut v: V,
        handle: V,
        coord: V,
        coord1: V,
        chan: u32,
    ) -> Option<V> {
        for _ in 0..4 {
            let V::Inst(instruction) = v else { return None };
            match &self.insts[instruction as usize].op {
                Op::Cast(Cast::Bitcast, nested) | Op::Select(_, nested, _) => v = *nested,
                _ => break,
            }
        }
        let V::Inst(instruction) = v else { return None };
        let Op::Bin(Bin::Or | Bin::And, left, right, _) = &self.insts[instruction as usize].op
        else {
            return None;
        };
        let loaded = if self.int_k(*right).is_some() {
            *left
        } else if self.int_k(*left).is_some() {
            *right
        } else {
            return None;
        };
        let mut cur = loaded;
        let mut saw_extract = false;
        for _ in 0..3 {
            let V::Inst(ci) = cur else { return None };
            match &self.insts[ci as usize].op {
                Op::Cast(Cast::Bitcast, nested) => cur = *nested,
                Op::Extract(nested, index) if *index == chan && !saw_extract => {
                    saw_extract = true;
                    cur = *nested;
                }
                _ => break,
            }
        }
        if !saw_extract {
            return None;
        }
        matches!(
            self.wc_call_info(cur),
            Some(("bufferLoad.f32" | "bufferLoad.i32" | "rawBufferLoad.i32", args))
                if args.get(1) == Some(&handle)
                    && args.get(2) == Some(&coord)
                    && args.get(3) == Some(&coord1)
        )
        .then_some(V::Inst(instruction))
    }

    // ---------------------------------------------------------------------
    // Pass 4: Single-Thread Guarded `v_readfirstlane_b32` Elision
    // ---------------------------------------------------------------------

    fn elide_single_thread_first_reads(&mut self, context: &OptContext) -> bool {
        let LdsState::Valid {
            global: lds_global, ..
        } = self.resolve_lds_state()
        else {
            return false;
        };
        let group_size = context.threads.map_or(0, |this_threads| {
            this_threads[0] * this_threads[1] * this_threads[2]
        });
        if group_size < 64 {
            return false;
        }
        let mut modified = false;

        for index in 0..self.blocks.len() {
            let content = self.blocks[index].body.clone();
            let mut position = 0;
            while position < content.len() {
                let identifier = content[position];
                let Some(("waveActiveBallot", [_, lock_guard])) =
                    self.wc_call_info(V::Inst(identifier))
                else {
                    position += 1;
                    continue;
                };
                let Some(t0) = self.wc_single_thread_pred(*lock_guard, false) else {
                    position += 1;
                    continue;
                };
                if let Some(matched) = self.wc_match_guarded_first_read(index, position, lds_global)
                    && self.wc_only_observed_by_thread(V::Inst(matched.res_inst), t0)
                {
                    self.replace_uses(V::Inst(matched.res_inst), matched.src_val);
                    let mut rem_by_block: HashMap<usize, HashSet<u32>> = HashMap::default();
                    for &(rb, rid) in &matched.remove_insts {
                        rem_by_block.entry(rb).or_default().insert(rid);
                    }
                    for (rb, set) in rem_by_block {
                        self.remove_body_insts(rb, |x| set.contains(&x));
                    }
                    self.wc_remove_dead_readers(
                        matched.remove_insts.iter().map(|&(_, rid)| rid).collect(),
                    );
                    modified = true;
                    break;
                }
                position += 1;
            }
        }
        modified
    }

    fn wc_match_guarded_first_read(
        &self,
        block: usize,
        ballot_position: usize,
        lds_global: V,
    ) -> Option<GuardedFirstReadMatch> {
        let content = &self.blocks[block].body;
        let mut source_value = None;
        let mut flag_store = None;
        let mut value_store = None;
        let mut bar1 = None;

        let finish = (ballot_position + 24).min(content.len());
        for &identifier in &content[ballot_position + 1..finish] {
            if self.barrier_mode(identifier) == Some(BARRIER_SYNC | BARRIER_TGSM)
                && flag_store.is_some()
                && value_store.is_some()
            {
                bar1 = Some(identifier);
                break;
            }
            if let Some(("waveReadLaneAt.i32", [_, v, _])) = self.wc_call_info(V::Inst(identifier))
            {
                source_value = Some(*v);
            }
            if let Op::Store(pointer, v) = &self.insts[identifier as usize].op
                && self.wc_lds_gep(*pointer, lds_global).is_some()
            {
                if flag_store.is_none() {
                    if let V::Inst(vi) = *v
                        && matches!(self.insts[vi as usize].op, Op::Cast(Cast::ZExt, _))
                    {
                        flag_store = Some(identifier);
                    }
                } else if value_store.is_none() {
                    value_store = Some(identifier);
                }
            }
        }
        bar1?;
        let (source_value, flag_store, value_store) = (source_value?, flag_store?, value_store?);

        let mut cand_blocks = vec![block];
        let mut search_queue = vec![block];
        let mut visited = HashSet::default();
        visited.insert(block);
        while let Some(cb) = search_queue.pop() {
            if cand_blocks.len() >= 5 {
                break;
            }
            for &item in successors(self.blocks[cb].term).iter() {
                if visited.insert(item) {
                    cand_blocks.push(item);
                    search_queue.push(item);
                }
            }
        }

        let uses = self.wc_use_counts();
        let definition_block = self.wc_def_blocks();
        for &cand_block in &cand_blocks {
            let sbody = &self.blocks[cand_block].body;
            for &sid in sbody {
                let Op::Select(V::Inst(c_low), V::Inst(low_v), V::Inst(inner_sel)) =
                    self.insts[sid as usize].op
                else {
                    continue;
                };
                let Op::Select(V::Inst(c_high), V::Inst(high_v), V::Inst(low_v2)) =
                    self.insts[inner_sel as usize].op
                else {
                    continue;
                };
                if low_v != low_v2 {
                    continue;
                }
                let cmp_ne_zero = |cid: u32| -> Option<u32> {
                    let Op::Cmp(pred::NE, left, right) = self.insts[cid as usize].op else {
                        return None;
                    };
                    if self.int_k(right) == Some((32, 0))
                        && let V::Inst(instruction) = left
                    {
                        Some(instruction)
                    } else if self.int_k(left) == Some((32, 0))
                        && let V::Inst(instruction) = right
                    {
                        Some(instruction)
                    } else {
                        None
                    }
                };
                let (Some(low_h), Some(high_h)) = (cmp_ne_zero(c_low), cmp_ne_zero(c_high)) else {
                    continue;
                };
                let is_lds_ld = |lid: u32| -> bool {
                    matches!(self.insts[lid as usize].op, Op::Load(p) if self.wc_lds_gep(p, lds_global).is_some())
                };
                if !(is_lds_ld(low_h) && is_lds_ld(high_h) && is_lds_ld(low_v) && is_lds_ld(high_v))
                {
                    continue;
                }
                if uses[low_h as usize] != 1
                    || uses[high_h as usize] != 1
                    || uses[low_v as usize] != 2
                    || uses[high_v as usize] != 1
                    || uses[c_low as usize] != 1
                    || uses[c_high as usize] != 1
                    || uses[inner_sel as usize] != 1
                {
                    continue;
                }
                let remove_instructions = vec![
                    (block, flag_store),
                    (block, value_store),
                    (definition_block[low_h as usize], low_h),
                    (definition_block[high_h as usize], high_h),
                    (definition_block[low_v as usize], low_v),
                    (definition_block[high_v as usize], high_v),
                ];
                return Some(GuardedFirstReadMatch {
                    src_val: source_value,
                    res_inst: sid,
                    remove_insts: remove_instructions,
                });
            }
        }
        None
    }

    fn wc_only_observed_by_thread(&self, root: V, t0: u32) -> bool {
        let tree = self.dominator_tree();
        let block_guard = self.wc_compute_single_thread_blocks(&tree);

        let mut users: Vec<Vec<(usize, Option<u32>)>> = vec![Vec::new(); self.insts.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            for &identifier in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v {
                        users[instruction as usize].push((index, Some(identifier)));
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), _, _)) = block.term {
                users[c as usize].push((index, None));
            }
        }

        let mut workload = Vec::new();
        let mut visited = HashSet::default();
        if let V::Inst(instruction) = root {
            workload.push(instruction);
            visited.insert(instruction);
        } else {
            return true;
        }
        while let Some(current) = workload.pop() {
            for &(ub, user_opt) in &users[current as usize] {
                if block_guard[ub] == Some(t0) {
                    continue;
                }
                let Some(uid) = user_opt else {
                    return false;
                };
                match &self.insts[uid as usize].op {
                    Op::Select(condition, t_v, f_v) => {
                        if *condition == V::Inst(current) {
                            return false;
                        }
                        if *t_v == V::Inst(current)
                            && self.wc_single_thread_pred(*condition, false) == Some(t0)
                        {
                            continue;
                        }
                        if *f_v == V::Inst(current) {
                            let (cb, neg) = self.wc_strip_not(*condition);
                            if neg && self.wc_single_thread_pred(cb, false) == Some(t0) {
                                continue;
                            }
                        }
                        if visited.insert(uid) {
                            workload.push(uid);
                        }
                    }
                    Op::Phi(_)
                    | Op::Bin(..)
                    | Op::Cast(..)
                    | Op::Cmp(..)
                    | Op::Extract(..)
                    | Op::Gep(..)
                    | Op::Load(..) => {
                        if visited.insert(uid) {
                            workload.push(uid);
                        }
                    }
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => {
                        return false;
                    }
                    Op::Call(f, _) => {
                        let name = self.wc_dx_name(*f);
                        if name.starts_with("binary.")
                            || name.starts_with("unary.")
                            || name.starts_with("tertiary.")
                        {
                            if visited.insert(uid) {
                                workload.push(uid);
                            }
                        } else {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }

    fn wc_compute_single_thread_blocks(&self, tree: &Tree) -> Vec<Option<u32>> {
        let block_count = self.blocks.len();
        let mut lock_guard: Vec<Option<u32>> = vec![None; block_count];
        for &item in &tree.order {
            if item == 0 {
                continue;
            }
            let predicates = &tree.preds[item];
            if predicates.is_empty() {
                continue;
            }
            let mut common: Option<u32> = None;
            let mut succeeded = true;
            for &predicate in predicates {
                let edge_t0 = lock_guard[predicate].or_else(|| {
                    let Some(Term::CondBr(c, t_target, f_target)) = self.blocks[predicate].term
                    else {
                        return None;
                    };
                    if t_target == item && f_target != item {
                        self.wc_single_thread_pred(c, false)
                    } else if f_target == item && t_target != item {
                        let (cb, neg) = self.wc_strip_not(c);
                        if neg {
                            self.wc_single_thread_pred(cb, false)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                });
                match (common, edge_t0) {
                    (_, None) => {
                        succeeded = false;
                        break;
                    }
                    (None, Some(t)) => common = Some(t),
                    (Some(c), Some(t)) if c == t => {}
                    _ => {
                        succeeded = false;
                        break;
                    }
                }
            }
            if succeeded {
                lock_guard[item] = common;
            }
        }
        lock_guard
    }

    // ---------------------------------------------------------------------
    // Pass 5: Serial Thread-0 LDS Clear Parallelization (`eae3498e`, `b8f3f797`)
    // ---------------------------------------------------------------------

    fn parallelize_serial_lds_clears(&mut self, context: &OptContext) -> bool {
        let LdsState::Valid {
            global: lds_global,
            dwords: lds_dwords,
        } = self.resolve_lds_state()
        else {
            return false;
        };
        let group_size = context.threads.map_or(0, |this_threads| {
            this_threads[0] * this_threads[1] * this_threads[2]
        });
        if group_size < 32 {
            return false;
        }
        let tree = self.dominator_tree();
        let mut modified = false;

        for b_predicate in 0..self.blocks.len() {
            let Some(Term::CondBr(condition, t_target, f_dst)) = self.blocks[b_predicate].term
            else {
                continue;
            };
            let Some(0) = self.wc_single_thread_pred(condition, true) else {
                continue;
            };
            let b_clear = t_target;
            if tree.preds[b_clear].len() != 1 || tree.preds[b_clear][0] != b_predicate {
                continue;
            }
            let Some(Term::Br(b_merge)) = self.blocks[b_clear].term else {
                continue;
            };
            if !self.blocks[b_clear].phis.is_empty() {
                continue;
            }
            let b_skip_opt = if f_dst == b_merge {
                None
            } else if tree.preds[f_dst].len() == 1
                && tree.preds[f_dst][0] == b_predicate
                && self.blocks[f_dst].phis.is_empty()
                && self.blocks[f_dst].body.is_empty()
                && matches!(self.blocks[f_dst].term, Some(Term::Br(m)) if m == b_merge)
            {
                Some(f_dst)
            } else {
                continue;
            };
            let skip_predicate_in_merge = b_skip_opt.unwrap_or(b_predicate);
            if tree.preds[b_merge].len() != 2
                || !tree.preds[b_merge].contains(&b_clear)
                || !tree.preds[b_merge].contains(&skip_predicate_in_merge)
            {
                continue;
            }

            let mut minimum_index = u32::MAX;
            let mut maximum_index = 0u32;
            let mut stored: HashSet<u32> = HashSet::default();
            let mut const_value: Option<u32> = None;
            let mut gep_index: HashMap<u32, u32> = HashMap::default();
            let mut clear_ok = true;
            for &identifier in &self.blocks[b_clear].body {
                match &self.insts[identifier as usize].op {
                    Op::Gep(_, pointer, idxs)
                        if *pointer == lds_global
                            && idxs.len() == 2
                            && self.int_k(idxs[0]) == Some((32, 0)) =>
                    {
                        let Some((32, k)) = self.int_k(idxs[1]) else {
                            clear_ok = false;
                            break;
                        };
                        gep_index.insert(identifier, k as u32);
                    }
                    Op::Store(V::Inst(gid), value) => {
                        let Some(&index) = gep_index.get(gid) else {
                            clear_ok = false;
                            break;
                        };
                        let effective_value = match *value {
                            V::Inst(instruction) => match self.insts[instruction as usize].op {
                                Op::Select(sc, tv, _) if sc == condition => tv,
                                _ => *value,
                            },
                            another => another,
                        };
                        let Some((32, cv)) = self.int_k(effective_value) else {
                            clear_ok = false;
                            break;
                        };
                        match const_value {
                            None => const_value = Some(cv as u32),
                            Some(previous) if previous == cv as u32 => {}
                            _ => {
                                clear_ok = false;
                                break;
                            }
                        }
                        minimum_index = minimum_index.min(index);
                        maximum_index = maximum_index.max(index);
                        stored.insert(index);
                    }
                    _ => {
                        clear_ok = false;
                        break;
                    }
                }
            }
            if !clear_ok || stored.len() < 16 {
                continue;
            }
            let total = maximum_index - minimum_index + 1;
            if stored.len() as u32 != total || maximum_index >= lds_dwords {
                continue;
            }
            let const_value = const_value.unwrap();

            let effects = self.effects();
            let mut has_barrier_first = false;
            for &identifier in &self.blocks[b_merge].body {
                if let Some(m) = self.barrier_mode(identifier)
                    && (m & (BARRIER_SYNC | BARRIER_TGSM)) == (BARRIER_SYNC | BARRIER_TGSM)
                {
                    has_barrier_first = true;
                    break;
                }
                let effective = self.wc_mem_effect(identifier, &effects);
                if effective.lds_read || effective.lds_write || effective.lds_atomic {
                    break;
                }
            }
            if !has_barrier_first {
                continue;
            }
            let Some(thread_id_v) = self.wc_find_dominating_tid(b_predicate) else {
                continue;
            };

            let merge_phis = mem::take(&mut self.blocks[b_merge].phis);
            let mut new_selects = Vec::new();
            for phi_id in merge_phis {
                let type_id = self.insts[phi_id as usize].ty;
                let Op::Phi(inc) = self.insts[phi_id as usize].op.clone() else {
                    unreachable!()
                };
                let mut v_clear = None;
                let mut v_skip = None;
                for (value, predicate_b) in inc {
                    if predicate_b == b_clear {
                        v_clear = Some(value);
                    } else if predicate_b == skip_predicate_in_merge {
                        v_skip = Some(value);
                    }
                }
                let (vc, vs) = (v_clear.unwrap(), v_skip.unwrap());
                let sel_id = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: type_id,
                    op: Op::Select(condition, vc, vs),
                });
                self.replace_uses(V::Inst(phi_id), V::Inst(sel_id));
                new_selects.push(sel_id);
            }
            if !new_selects.is_empty() {
                let old_body = mem::take(&mut self.blocks[b_merge].body);
                self.blocks[b_merge].body = new_selects;
                self.blocks[b_merge].body.extend(old_body);
            }

            let i32t = self.int(32);
            let k_value = self.i32(const_value);
            if total <= group_size {
                let k_count = self.i32(total);
                let in_rng = self.cmp(b_predicate, pred::IULT, thread_id_v, k_count);
                self.blocks[b_clear].body.clear();
                let store_index = if minimum_index == 0 {
                    thread_id_v
                } else {
                    let k_low = self.i32(minimum_index);
                    self.bin(b_clear, Bin::Add, thread_id_v, k_low)
                };
                let pointer = self.element(b_clear, lds_global, store_index);
                self.store(b_clear, pointer, k_value);
                self.terminate(b_clear, Term::Br(b_merge));
                self.terminate(b_predicate, Term::CondBr(in_rng, b_clear, b_merge));
            } else {
                let k_count = self.i32(total);
                let k_step = self.i32(group_size);
                let initial_condition = self.cmp(b_predicate, pred::IULT, thread_id_v, k_count);
                self.blocks[b_clear].body.clear();
                let index_phi = self.phi(b_clear, i32t);
                let store_index = if minimum_index == 0 {
                    index_phi
                } else {
                    let k_low = self.i32(minimum_index);
                    self.bin(b_clear, Bin::Add, index_phi, k_low)
                };
                let pointer = self.element(b_clear, lds_global, store_index);
                self.store(b_clear, pointer, k_value);
                let next_i = self.bin(b_clear, Bin::Add, index_phi, k_step);
                let keep_going = self.cmp(b_clear, pred::IULT, next_i, k_count);
                self.set_phi(
                    index_phi,
                    vec![(thread_id_v, b_predicate), (next_i, b_clear)],
                );
                self.terminate(b_clear, Term::CondBr(keep_going, b_clear, b_merge));
                self.terminate(
                    b_predicate,
                    Term::CondBr(initial_condition, b_clear, b_merge),
                );
            }
            modified = true;
            break;
        }
        modified
    }

    // ---------------------------------------------------------------------
    // Pass 6: Cross-Half Exchange LICM + CSE + Fusion + Zeroed-LDS Atomic Add
    // ---------------------------------------------------------------------

    fn optimize_cross_half_exchanges(&mut self, context: &OptContext) -> bool {
        let mut modified = false;
        let pre_6e = self.hoist_loop_invariant_ballot_exchanges(context)
            | self.lower_ballot_count_to_zeroed_lds_atomic(context);
        if pre_6e {
            modified = true;
            self.eliminate_redundant_tgsm_barriers(context);
        }
        modified |= self.double_buffer_loop_exchanges(context);
        if self.cse_same_block_exchanges(context) {
            modified = true;
            self.eliminate_redundant_tgsm_barriers(context);
        }
        modified |= self.fuse_same_block_independent_exchanges(context);
        modified
    }

    fn hoist_loop_invariant_ballot_exchanges(&mut self, context: &OptContext) -> bool {
        let LdsState::Valid {
            global: lds_global,
            dwords: lds_dwords,
        } = self.resolve_lds_state()
        else {
            return false;
        };
        let group_size = context.threads.map_or(0, |this_threads| {
            this_threads[0] * this_threads[1] * this_threads[2]
        });
        if group_size < 64 || !group_size.is_multiple_of(64) {
            return false;
        }
        let tree = self.dominator_tree();
        let definition_block = self.wc_def_blocks();
        let exchanges = self.wc_find_half_exchanges(lds_global, group_size);
        let mut modified = false;

        for exchange in exchanges {
            let HalfExchangeKind::WaveBallot(condition) = exchange.kind else {
                continue;
            };
            if !exchange.is_console_wave_pair || exchange.trailing_bar.is_some() {
                continue;
            }
            let Some(high_load) = exchange.hi_load else {
                continue;
            };
            let this_block = exchange.block;
            let mut preheaders = Vec::new();
            let mut latches = Vec::new();
            for &item in &tree.preds[this_block] {
                if tree.dominates(this_block, item) {
                    latches.push(item);
                } else {
                    preheaders.push(item);
                }
            }
            if preheaders.len() != 1 || latches.is_empty() {
                continue;
            }
            let pre = preheaders[0];
            if let V::Inst(instruction) = condition {
                let cb = definition_block[instruction as usize];
                if cb == usize::MAX || !tree.dominates(cb, pre) {
                    continue;
                }
            }
            let Some(thread_id_v) = self.wc_find_dominating_tid(pre) else {
                continue;
            };
            let pre_bar_position = self.blocks[pre].body.iter().enumerate().rev().find_map(
                |(position, &identifier)| {
                    let barrier_mode_result = self.barrier_mode(identifier)?;
                    if (barrier_mode_result & (BARRIER_SYNC | BARRIER_TGSM))
                        == (BARRIER_SYNC | BARRIER_TGSM)
                    {
                        let before_position = |v: V| -> bool {
                            let V::Inst(instruction) = v else { return true };
                            if definition_block[instruction as usize] != pre {
                                return true;
                            }
                            self.blocks[pre].body[..position].contains(&instruction)
                                || self.blocks[pre].phis.contains(&instruction)
                        };
                        if before_position(condition) && before_position(thread_id_v) {
                            return Some(position);
                        }
                    }
                    None
                },
            );
            let Some(bar_position) = pre_bar_position else {
                continue;
            };
            let waves = group_size / 64;
            let new_base = lds_dwords;
            let new_total = new_base + 2 * waves;
            let V::Global(gidx) = lds_global else {
                continue;
            };
            if !self.wc_resize_lds_global(gidx, new_total) {
                continue;
            }

            let i32t = self.int(32);
            let i1t = self.int(1);
            let k6 = self.i32(6);
            let k5 = self.i32(5);
            let k1 = self.i32(1);
            let k_base = self.i32(new_base);
            let k_zero = self.i32(0);
            let fouri32 = self.named_struct("dx.types.fouri32", vec![i32t, i32t, i32t, i32t]);
            let f_bal = self.wc_dx_func("waveActiveBallot", Attr::NoUnwind, fouri32, &[i1t]);
            let operation_bal = self.i32(116);
            let TypeDef::Ptr(arr_ty, _) = self.types[self.type_of(lds_global).0 as usize] else {
                continue;
            };
            let element_pointer_ty = self.ptr_in(i32t, 3);
            let void_ty = self.void();

            let mut this_bar_position = bar_position;
            let w_id = self.wc_insert_inst(
                pre,
                this_bar_position,
                i32t,
                Op::Bin(Bin::LShr, thread_id_v, k6, 0),
            );
            this_bar_position += 1;
            let w_off =
                self.wc_insert_inst(pre, this_bar_position, i32t, Op::Bin(Bin::Shl, w_id, k1, 0));
            this_bar_position += 1;
            let slot_base = self.wc_insert_inst(
                pre,
                this_bar_position,
                i32t,
                Op::Bin(Bin::Add, k_base, w_off, 0),
            );
            this_bar_position += 1;
            let t_shr5 = self.wc_insert_inst(
                pre,
                this_bar_position,
                i32t,
                Op::Bin(Bin::LShr, thread_id_v, k5, 0),
            );
            this_bar_position += 1;
            let half = self.wc_insert_inst(
                pre,
                this_bar_position,
                i32t,
                Op::Bin(Bin::And, t_shr5, k1, 0),
            );
            this_bar_position += 1;
            let st_index = self.wc_insert_inst(
                pre,
                this_bar_position,
                i32t,
                Op::Bin(Bin::Add, slot_base, half, 0),
            );
            this_bar_position += 1;
            let st_pointer = self.wc_insert_inst(
                pre,
                this_bar_position,
                element_pointer_ty,
                Op::Gep(arr_ty, lds_global, vec![k_zero, st_index]),
            );
            this_bar_position += 1;
            let bal = self.wc_insert_inst(
                pre,
                this_bar_position,
                fouri32,
                Op::Call(f_bal, vec![operation_bal, condition]),
            );
            this_bar_position += 1;
            let bal_x = self.wc_insert_inst(pre, this_bar_position, i32t, Op::Extract(bal, 0));
            this_bar_position += 1;
            self.wc_insert_inst(
                pre,
                this_bar_position,
                void_ty,
                Op::Store(st_pointer, bal_x),
            );
            this_bar_position += 1;

            let after_p = this_bar_position + 1;
            let low_pointer = self.wc_insert_inst(
                pre,
                after_p,
                element_pointer_ty,
                Op::Gep(arr_ty, lds_global, vec![k_zero, slot_base]),
            );
            let low_new = self.wc_insert_inst(pre, after_p + 1, i32t, Op::Load(low_pointer));
            let high_index =
                self.wc_insert_inst(pre, after_p + 2, i32t, Op::Bin(Bin::Add, slot_base, k1, 0));
            let high_pointer = self.wc_insert_inst(
                pre,
                after_p + 3,
                element_pointer_ty,
                Op::Gep(arr_ty, lds_global, vec![k_zero, high_index]),
            );
            let high_new = self.wc_insert_inst(pre, after_p + 4, i32t, Op::Load(high_pointer));

            self.replace_uses(V::Inst(exchange.lo_load), low_new);
            self.replace_uses(V::Inst(high_load), high_new);
            self.wc_remove_exchange(&exchange);
            modified = true;
            break;
        }
        modified
    }

    fn lower_ballot_count_to_zeroed_lds_atomic(&mut self, context: &OptContext) -> bool {
        let LdsState::Valid {
            global: lds_global, ..
        } = self.resolve_lds_state()
        else {
            return false;
        };
        let group_size = context.threads.map_or(0, |this_threads| {
            this_threads[0] * this_threads[1] * this_threads[2]
        });
        if group_size < 64 || !group_size.is_multiple_of(64) || context.title_lds_dwords == 0 {
            return false;
        }
        let tree = self.dominator_tree();
        let definition_block = self.wc_def_blocks();
        let uses = self.wc_use_counts();
        let exchanges = self.wc_find_half_exchanges(lds_global, group_size);
        let mut modified = false;

        for exchange in exchanges {
            let HalfExchangeKind::WaveBallot(condition) = exchange.kind else {
                continue;
            };
            if !exchange.is_console_wave_pair || exchange.trailing_bar.is_some() {
                continue;
            }
            let Some(high_load) = exchange.hi_load else {
                continue;
            };
            if uses[exchange.lo_load as usize] != 1 || uses[high_load as usize] != 1 {
                continue;
            }
            let this_block = exchange.block;
            let mut cb_low = None;
            let mut cb_high = None;
            for &identifier in &self.blocks[this_block].body {
                if let Some(("unaryBits.i32", [operation, argument])) =
                    self.wc_call_info(V::Inst(identifier))
                    && self.int_k(*operation) == Some((32, 31))
                {
                    if *argument == V::Inst(exchange.lo_load) {
                        cb_low = Some(identifier);
                    } else if *argument == V::Inst(high_load) {
                        cb_high = Some(identifier);
                    }
                }
            }
            let (Some(cb_low), Some(cb_high)) = (cb_low, cb_high) else {
                continue;
            };
            if uses[cb_low as usize] != 1 || uses[cb_high as usize] != 1 {
                continue;
            }
            let mut sum_id = None;
            for &identifier in &self.blocks[this_block].body {
                if let Op::Bin(Bin::Add, x, y, _) = self.insts[identifier as usize].op
                    && ((x == V::Inst(cb_low) && y == V::Inst(cb_high))
                        || (x == V::Inst(cb_high) && y == V::Inst(cb_low)))
                {
                    sum_id = Some(identifier);
                    break;
                }
            }
            let Some(sum_id) = sum_id else { continue };
            if uses[sum_id as usize] != 1 {
                continue;
            }

            let mut sel_value = None;
            for &identifier in &self.blocks[this_block].body {
                if let Op::Select(g, t_v, f_v) = self.insts[identifier as usize].op
                    && t_v == V::Inst(sum_id)
                {
                    sel_value = Some((identifier, g, f_v));
                    break;
                }
            }
            let Some((sel_value_id, elect_guard, fallback_v)) = sel_value else {
                continue;
            };
            let Some(Term::CondBr(br_cond, b_store, b_after)) = self.blocks[this_block].term else {
                continue;
            };
            if !self.wc_pass6d_guard_covers_cond(
                elect_guard,
                condition,
                lds_global,
                group_size,
                &tree,
                &definition_block,
                this_block,
            ) {
                continue;
            }
            if tree.preds[b_store].len() != 1 || tree.preds[b_store][0] != this_block {
                continue;
            }
            if self.blocks[b_store].body.len() != 1
                || !matches!(self.blocks[b_store].term, Some(Term::Br(dst)) if dst == b_after)
            {
                continue;
            }
            let st_id = self.blocks[b_store].body[0];
            let Op::Store(st_pointer, st_v) = self.insts[st_id as usize].op else {
                continue;
            };
            if st_v != V::Inst(sel_value_id) {
                continue;
            }
            // Verify every use of `sel_val_id` other than `st_id` is a dead false-arm fallback
            // in `select(g, _, sel_val_id)` where `sel_val_id` is never observed on active lanes!
            if uses[sel_value_id as usize] > 1
                && !self.wc_only_dead_fallback_uses(sel_value_id, st_id, &tree)
            {
                continue;
            }
            let Some(target_index) = self.wc_lds_gep(st_pointer, lds_global) else {
                continue;
            };

            let Some(zeroed_cap) =
                self.wc_find_pre_loop_zero_clear(this_block, lds_global, group_size, &tree)
            else {
                continue;
            };
            let Some((clean_index, phi_id, sh, bnd_guard)) =
                self.wc_extract_cw_uniform_lds_idx(target_index, elect_guard, this_block)
            else {
                continue;
            };
            let br_ok = br_cond == elect_guard
                || matches!(
                    (bnd_guard, br_cond),
                    (Some((bc, _)), V::Inst(bi))
                        if matches!(
                            self.insts[bi as usize].op,
                            Op::Bin(Bin::And, x, y, _)
                                if (x == elect_guard && y == bc) || (x == bc && y == elect_guard)
                        )
                );
            if !br_ok {
                continue;
            }
            let Some((0, high)) = self.wc_u32_interval(V::Inst(phi_id), group_size, 4) else {
                continue;
            };
            let waves = u64::from(group_size / 64);
            if waves > (1u64 << sh) {
                continue;
            }
            let Some(maximum_slot) = u64::from(high)
                .checked_shl(sh)
                .and_then(|x| x.checked_add(waves - 1))
            else {
                continue;
            };
            if maximum_slot >= u64::from(zeroed_cap) {
                continue;
            }
            if let Some((_, lim)) = bnd_guard
                && maximum_slot >= u64::from(lim)
            {
                continue;
            }
            if !self.wc_verify_loop_no_title_lds_reads(
                this_block,
                &tree,
                lds_global,
                context.title_lds_dwords,
                group_size,
                exchange.lo_load,
                high_load,
            ) {
                continue;
            }
            if !self.wc_verify_post_loop_barrier(
                this_block,
                &tree,
                lds_global,
                context.title_lds_dwords,
                group_size,
            ) {
                continue;
            }

            let i32t = self.int(32);
            let i1t = self.int(1);
            let fouri32 = self.named_struct("dx.types.fouri32", vec![i32t, i32t, i32t, i32t]);
            let f_bal = self.wc_dx_func("waveActiveBallot", Attr::NoUnwind, fouri32, &[i1t]);
            let f_cb = self.wc_dx_func("unaryBits.i32", Attr::ReadNone, i32t, &[i32t]);
            let f_lane = self.wc_dx_func("waveGetLaneIndex", Attr::ReadOnly, i32t, &[]);
            let operation_bal = self.i32(116);
            let operation_cb = self.i32(31);
            let operation_lane = self.i32(111);
            let k0 = self.i32(0);

            let bal = self.call(this_block, V::Func(f_bal), vec![operation_bal, condition]);
            let bal_x = self.extract(this_block, bal, 0);
            let host_count = self.call(this_block, V::Func(f_cb), vec![operation_cb, bal_x]);
            let lane = self.call(this_block, V::Func(f_lane), vec![operation_lane]);
            let is_lane0 = self.cmp(this_block, pred::EQ, lane, k0);
            let nz = self.cmp(this_block, pred::NE, host_count, k0);
            let do_add = self.bin(this_block, Bin::And, is_lane0, nz);
            self.terminate(this_block, Term::CondBr(do_add, b_store, b_after));

            self.blocks[b_store].body.clear();
            let pointer = self.element(b_store, lds_global, clean_index);
            let _ = self.atomic(b_store, Rmw::Add, pointer, host_count);
            self.terminate(b_store, Term::Br(b_after));

            self.replace_uses(V::Inst(sel_value_id), fallback_v);
            self.wc_remove_exchange(&exchange);
            self.remove_body_insts(this_block, |identifier| {
                identifier == cb_low
                    || identifier == cb_high
                    || identifier == sum_id
                    || identifier == sel_value_id
            });
            modified = true;
            break;
        }
        modified
    }

    /// True if every use of `val_id` other than `ignore_user` is the FALSE arm of a `select(g, _, val_id)`
    /// whose result is only observed when `g` is true (an EXEC-preservation dead fallback).
    fn wc_only_dead_fallback_uses(&self, value_id: u32, ignore_user: u32, tree: &Tree) -> bool {
        let block_guard = self.wc_compute_single_thread_blocks(tree);
        for (index, block) in self.blocks.iter().enumerate() {
            for &identifier in block.phis.iter().chain(&block.body) {
                if identifier == ignore_user {
                    continue;
                }
                let mut mentions = false;
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if v == V::Inst(value_id) {
                        mentions = true;
                    }
                });
                if !mentions {
                    continue;
                }
                let Op::Select(g, t_v, f_v) = self.insts[identifier as usize].op else {
                    return false;
                };
                if t_v == V::Inst(value_id) || f_v != V::Inst(value_id) {
                    return false;
                }
                // If `g` is a single-thread predicate `t0`, verify `id` is ONLY observed by `t0` (where `g` is true!).
                let Some(t0) = self.wc_single_thread_pred(g, false) else {
                    return false;
                };
                if block_guard[index] != Some(t0)
                    && !self.wc_only_observed_by_thread(V::Inst(identifier), t0)
                {
                    return false;
                }
            }
            if let Some(Term::CondBr(V::Inst(c), _, _)) = block.term
                && c == value_id
            {
                return false;
            }
        }
        true
    }

    /// Pass 6E: Double-buffer a single-exchange natural loop using `(iv_phi & 1)` alternating banks
    /// so that a WAR-only second barrier inside the loop is eliminated (`b8f3f797` `5 -> 4` barriers,
    /// halving dynamic loop barriers from `50 -> 25`!).
    fn double_buffer_loop_exchanges(&mut self, context: &OptContext) -> bool {
        let LdsState::Valid {
            global: lds_global,
            dwords: lds_dwords,
        } = self.resolve_lds_state()
        else {
            return false;
        };
        let group_size = context.threads.map_or(0, |this_threads| {
            this_threads[0] * this_threads[1] * this_threads[2]
        });
        if group_size < 64 || !group_size.is_multiple_of(64) {
            return false;
        }
        let tree = self.dominator_tree();
        let exchanges = self.wc_find_half_exchanges(lds_global, group_size);
        let effects = self.effects();
        let mut modified = false;

        for exchange in exchanges {
            if !exchange.is_console_wave_pair
                || exchange.hi_load.is_none()
                || exchange.trailing_bar.is_some()
            {
                continue;
            }
            let header = exchange.block;
            // Require `hdr` to be a natural loop header with a `0..N` step-1 induction phi!
            let latches: Vec<usize> = tree.preds[header]
                .iter()
                .copied()
                .filter(|&predicate| tree.dominates(header, predicate))
                .collect();
            if latches.len() != 1 {
                continue;
            }
            let iv_phi = self.blocks[header]
                .phis
                .iter()
                .copied()
                .find(|&pid| self.wc_u32_interval(V::Inst(pid), group_size, 4).is_some());
            let Some(iv_phi) = iv_phi else { continue };

            // Collect all blocks in this natural loop and find all barriers in the loop.
            let loop_blocks = self.wc_natural_loop_blocks(header, &tree);
            let mut loop_bars: Vec<(usize, usize, u32)> = Vec::new();
            for &loop_block in &loop_blocks {
                for (pos, &identifier) in self.blocks[loop_block].body.iter().enumerate() {
                    if let Some(m) = self.barrier_mode(identifier) {
                        loop_bars.push((loop_block, pos, identifier));
                        if m != (BARRIER_SYNC | BARRIER_TGSM) {
                            loop_bars.clear();
                            break;
                        }
                    }
                }
            }
            // Target: loop has EXACTLY 2 `barrier(9)`s — `ex.bar_inst` and one WAR-only second barrier `war_bar`!
            if loop_bars.len() != 2 {
                continue;
            }
            let Some(&(war_block, _war_pos, war_bar)) = loop_bars
                .iter()
                .find(|&&(_, _, identifier)| identifier != exchange.bar_inst)
            else {
                continue;
            };
            // Verify NO other LDS access inside the loop overlaps `[title_lds_dwords, lds_dwords)` except `ex` itself,
            // AND NO title-LDS read exists inside the loop (so `war_bar` ONLY existed to protect WAR on `ex`'s bank)!
            let ex_instructions: HashSet<u32> = [Some(exchange.lo_load), exchange.hi_load]
                .into_iter()
                .flatten()
                .chain(exchange.store_insts.iter().copied())
                .collect();
            let mut safe = true;
            for &loop_block in &loop_blocks {
                for &identifier in &self.blocks[loop_block].body {
                    if ex_instructions.contains(&identifier) {
                        continue;
                    }
                    let effective = self.wc_mem_effect(identifier, &effects);
                    if effective.uav_write
                        || effective.uav_atomic
                        || effective.rov
                        || effective.lds_read
                        || effective.lds_atomic
                    {
                        safe = false;
                        break;
                    }
                    if let Op::Store(p, _) = self.insts[identifier as usize].op
                        && let Some(index) = self.wc_lds_gep(p, lds_global)
                    {
                        let condition_v = self.wc_block_entry_cond(loop_block, &tree);
                        let register =
                            self.wc_lds_store_region(index, condition_v, None, group_size);
                        if context.title_lds_dwords == 0
                            || register.overlaps(&LdsRegion::Interval(
                                context.title_lds_dwords,
                                lds_dwords,
                            ))
                        {
                            safe = false;
                            break;
                        }
                    }
                }
                if !safe {
                    break;
                }
            }
            // Also verify `loop` has a single title-LDS store (no two colliding stores inside the loop)
            // and exits into a barrier before any title-LDS read!
            if !safe
                || !self.wc_verify_post_loop_barrier(
                    header,
                    &tree,
                    lds_global,
                    context.title_lds_dwords,
                    group_size,
                )
            {
                continue;
            }
            let Some(thread_id_v) = self.wc_find_dominating_tid(header) else {
                continue;
            };
            // Allocate `4 * waves` fresh `@lds` dwords (`2` alternating banks × `2` dwords per console wave)!
            let waves = group_size / 64;
            let new_base = lds_dwords;
            let new_total = new_base + 4 * waves;
            let V::Global(gidx) = lds_global else {
                continue;
            };
            if !self.wc_resize_lds_global(gidx, new_total) {
                continue;
            }
            let TypeDef::Ptr(arr_ty, _) = self.types[self.type_of(lds_global).0 as usize] else {
                continue;
            };
            let i32t = self.int(32);
            let element_pointer_ty = self.ptr_in(i32t, 3);
            let k6 = self.i32(6);
            let k5 = self.i32(5);
            let k2 = self.i32(2);
            let k1 = self.i32(1);
            let k0 = self.i32(0);
            let k_base = self.i32(new_base);

            let Some(st_position) = self.blocks[header]
                .body
                .iter()
                .position(|&identifier| identifier == exchange.store_insts[0])
            else {
                continue;
            };
            // `slot_base = new_base + ((tid >> 6) << 2) + ((iv_phi & 1) << 1)`
            let mut this_st_position = st_position;
            let w_id = self.wc_insert_inst(
                header,
                this_st_position,
                i32t,
                Op::Bin(Bin::LShr, thread_id_v, k6, 0),
            );
            this_st_position += 1;
            let w_off = self.wc_insert_inst(
                header,
                this_st_position,
                i32t,
                Op::Bin(Bin::Shl, w_id, k2, 0),
            );
            this_st_position += 1;
            let wave_base = self.wc_insert_inst(
                header,
                this_st_position,
                i32t,
                Op::Bin(Bin::Add, k_base, w_off, 0),
            );
            this_st_position += 1;
            let bank_bit = self.wc_insert_inst(
                header,
                this_st_position,
                i32t,
                Op::Bin(Bin::And, V::Inst(iv_phi), k1, 0),
            );
            this_st_position += 1;
            let bank_off = self.wc_insert_inst(
                header,
                this_st_position,
                i32t,
                Op::Bin(Bin::Shl, bank_bit, k1, 0),
            );
            this_st_position += 1;
            let slot_base = self.wc_insert_inst(
                header,
                this_st_position,
                i32t,
                Op::Bin(Bin::Add, wave_base, bank_off, 0),
            );
            this_st_position += 1;
            let t_shr5 = self.wc_insert_inst(
                header,
                this_st_position,
                i32t,
                Op::Bin(Bin::LShr, thread_id_v, k5, 0),
            );
            this_st_position += 1;
            let half = self.wc_insert_inst(
                header,
                this_st_position,
                i32t,
                Op::Bin(Bin::And, t_shr5, k1, 0),
            );
            this_st_position += 1;
            let st_index = self.wc_insert_inst(
                header,
                this_st_position,
                i32t,
                Op::Bin(Bin::Add, slot_base, half, 0),
            );
            this_st_position += 1;
            let st_pointer = self.wc_insert_inst(
                header,
                this_st_position,
                element_pointer_ty,
                Op::Gep(arr_ty, lds_global, vec![k0, st_index]),
            );
            this_st_position += 1;
            let low_pointer = self.wc_insert_inst(
                header,
                this_st_position,
                element_pointer_ty,
                Op::Gep(arr_ty, lds_global, vec![k0, slot_base]),
            );
            this_st_position += 1;
            let high_index = self.wc_insert_inst(
                header,
                this_st_position,
                i32t,
                Op::Bin(Bin::Add, slot_base, k1, 0),
            );
            this_st_position += 1;
            let high_pointer = self.wc_insert_inst(
                header,
                this_st_position,
                element_pointer_ty,
                Op::Gep(arr_ty, lds_global, vec![k0, high_index]),
            );

            if let Op::Store(ref mut pointer, _) = self.insts[exchange.store_insts[0] as usize].op {
                *pointer = st_pointer;
            }
            if let Op::Load(ref mut load) = self.insts[exchange.lo_load as usize].op {
                *load = low_pointer;
            }
            if let Op::Load(ref mut load) = self.insts[exchange.hi_load.unwrap() as usize].op {
                *load = high_pointer;
            }
            // Delete the now-redundant WAR barrier!
            self.remove_body_insts(war_block, |identifier| identifier == war_bar);
            modified = true;
            break;
        }
        modified
    }

    fn wc_find_pre_loop_zero_clear(
        &self,
        loop_header: usize,
        lds_global: V,
        group_size: u32,
        tree: &Tree,
    ) -> Option<u32> {
        let mut preheaders = Vec::new();
        for &item in &tree.preds[loop_header] {
            if !tree.dominates(loop_header, item) {
                preheaders.push(item);
            }
        }
        if preheaders.len() != 1 {
            return None;
        }
        let pre = preheaders[0];
        if pre == 0 {
            return None;
        }
        let mut limit = None;
        for &p in &tree.preds[pre] {
            if self.blocks[p].body.len() == 2 {
                let id0 = self.blocks[p].body[0];
                let id1 = self.blocks[p].body[1];
                if let (Op::Gep(_, g, idxs), Op::Store(V::Inst(gid), kv)) =
                    (&self.insts[id0 as usize].op, &self.insts[id1 as usize].op)
                    && *g == lds_global
                    && *gid == id0
                    && idxs.len() == 2
                    && self.int_k(idxs[0]) == Some((32, 0))
                    && self.wc_is_tid(idxs[1])
                    && self.int_k(*kv) == Some((32, 0))
                    && tree.preds[p].len() == 1
                {
                    let pp = tree.preds[p][0];
                    if let Some(Term::CondBr(V::Inst(ci), t_target, f_dst)) = self.blocks[pp].term
                        && t_target == p
                        && matches!(self.blocks[p].term, Some(Term::Br(x)) if x == pre)
                        && let Some(other_predicate) = if f_dst == pre {
                            Some(pp)
                        } else if self.blocks[f_dst].body.is_empty()
                            && self.blocks[f_dst].phis.is_empty()
                            && matches!(self.blocks[f_dst].term, Some(Term::Br(x)) if x == pre)
                            && tree.preds[f_dst].len() == 1
                            && tree.preds[f_dst][0] == pp
                        {
                            Some(f_dst)
                        } else {
                            None
                        }
                        && tree.preds[pre]
                            .iter()
                            .all(|&predicate| predicate == p || predicate == other_predicate)
                        && let Op::Cmp(pred::IULT, left, right) = self.insts[ci as usize].op
                        && self.wc_is_tid(left)
                        && let Some((32, n)) = self.int_k(right)
                    {
                        limit = Some((n as u32).min(group_size));
                        break;
                    }
                }
            }
        }
        let limit = limit?;
        let effects = self.effects();
        let mut saw_bar = false;
        for &identifier in &self.blocks[pre].body {
            if self.wc_is_tgsm_sync_barrier(identifier) {
                saw_bar = true;
            } else {
                let effective = self.wc_mem_effect(identifier, &effects);
                if effective.lds_write || effective.lds_atomic {
                    if saw_bar || effective.lds_atomic {
                        return None;
                    }
                    let Op::Store(pointer, _) = self.insts[identifier as usize].op else {
                        return None;
                    };
                    let index = self.wc_lds_gep(pointer, lds_global)?;
                    let (low, _) = self.wc_u32_interval(index, group_size, 10)?;
                    if low < limit {
                        return None;
                    }
                }
            }
        }
        saw_bar.then_some(limit)
    }

    #[allow(clippy::too_many_arguments)]
    fn wc_pass6d_guard_covers_cond(
        &self,
        elect_guard: V,
        condition: V,
        lds_global: V,
        group_size: u32,
        tree: &Tree,
        definition_block: &[usize],
        use_block: usize,
    ) -> bool {
        if self.wc_is_console_lane0(elect_guard) {
            return true;
        }
        let is_fbl = |x: V| -> Option<u32> {
            let ("unaryBits.i32", [operation, V::Inst(argument)]) = self.wc_call_info(x)? else {
                return None;
            };
            (self.int_k(*operation) == Some((32, 32))).then_some(*argument)
        };
        let is_fbl_plus_32 = |x: V| -> Option<u32> {
            let V::Inst(instruction) = x else { return None };
            let Op::Bin(Bin::Add, p, q, _) = self.insts[instruction as usize].op else {
                return None;
            };
            if self.int_k(q) == Some((32, 32)) {
                is_fbl(p)
            } else if self.int_k(p) == Some((32, 32)) {
                is_fbl(q)
            } else {
                None
            }
        };
        let cmp_zero = |c: V| -> Option<(u8, u32)> {
            let V::Inst(instruction) = c else { return None };
            let Op::Cmp(p, left, right) = self.insts[instruction as usize].op else {
                return None;
            };
            if p != pred::EQ && p != pred::NE {
                return None;
            }
            if self.int_k(right) == Some((32, 0))
                && let V::Inst(x) = left
            {
                Some((p, x))
            } else if self.int_k(left) == Some((32, 0))
                && let V::Inst(x) = right
            {
                Some((p, x))
            } else {
                None
            }
        };
        let match_is_first = |v: V| -> Option<(u32, u32)> {
            let V::Inst(instruction) = v else { return None };
            let Op::Cmp(pred::EQ, left, right) = self.insts[instruction as usize].op else {
                return None;
            };
            let first64 = if self.wc_is_console_lane(left) {
                right
            } else if self.wc_is_console_lane(right) {
                left
            } else {
                return None;
            };
            let V::Inst(fi) = first64 else { return None };
            let Op::Select(low_c, tv, fv) = self.insts[fi as usize].op else {
                return None;
            };
            let (low_predicate, low) = cmp_zero(low_c)?;
            let (f_low, high_part) = if low_predicate == pred::NE {
                (tv, fv)
            } else {
                (fv, tv)
            };
            if is_fbl(f_low) != Some(low) {
                return None;
            }
            let high = if let Some(h) = is_fbl_plus_32(high_part) {
                h
            } else if let V::Inst(high_si) = high_part
                && let Op::Select(high_c, ht, hf) = self.insts[high_si as usize].op
                && let Some((high_predicate, h)) = cmp_zero(high_c)
            {
                let (h_zero, h_nz) = if high_predicate == pred::EQ {
                    (ht, hf)
                } else {
                    (hf, ht)
                };
                if is_fbl(h_zero) != Some(h) || is_fbl_plus_32(h_nz) != Some(h) {
                    return None;
                }
                h
            } else {
                return None;
            };
            Some((low, high))
        };
        let (low, high, extra_active) = if let Some((low, high)) = match_is_first(elect_guard) {
            (low, high, None)
        } else if let V::Inst(instruction) = elect_guard
            && let Op::Bin(Bin::And, x, y, _) = self.insts[instruction as usize].op
        {
            if let Some((low, high)) = match_is_first(x) {
                (low, high, Some(y))
            } else if let Some((low, high)) = match_is_first(y) {
                (low, high, Some(x))
            } else {
                return false;
            }
        } else {
            return false;
        };
        let Some(active_predicate) = self.wc_pass6d_ballot_exchange_pred(
            low,
            high,
            lds_global,
            group_size,
            tree,
            definition_block,
            use_block,
        ) else {
            return false;
        };
        extra_active.is_none_or(|this_extra_active| this_extra_active == active_predicate)
            && self.wc_implies(condition, active_predicate)
    }

    #[allow(clippy::too_many_arguments)]
    fn wc_pass6d_ballot_exchange_pred(
        &self,
        low: u32,
        high: u32,
        lds_global: V,
        group_size: u32,
        tree: &Tree,
        definition_block: &[usize],
        use_block: usize,
    ) -> Option<V> {
        let eb = definition_block[low as usize];
        if eb == usize::MAX
            || eb != definition_block[high as usize]
            || !tree.dominates(eb, use_block)
        {
            return None;
        }
        let Op::Load(p_low) = self.insts[low as usize].op else {
            return None;
        };
        let Op::Load(p_high) = self.insts[high as usize].op else {
            return None;
        };
        let low_index = self.wc_lds_gep(p_low, lds_global)?;
        let high_index = self.wc_lds_gep(p_high, lds_global)?;
        let content = &self.blocks[eb].body;
        let low_position = content.iter().position(|&identifier| identifier == low)?;
        let high_position = content.iter().position(|&identifier| identifier == high)?;
        let first_ld = low_position.min(high_position);
        let last_ld = low_position.max(high_position);
        let effects = self.effects();
        let mut bar_position = None;
        for pos in (0..last_ld).rev() {
            let identifier = content[pos];
            if self.wc_is_tgsm_sync_barrier(identifier) {
                if pos < first_ld {
                    bar_position = Some(pos);
                }
                break;
            }
            let effective = self.wc_mem_effect(identifier, &effects);
            if effective.lds_write || effective.lds_atomic {
                return None;
            }
        }
        let bar_position = bar_position?;
        if bar_position == 0 {
            return None;
        }
        let Op::Store(st_pointer, st_value) = self.insts[content[bar_position - 1] as usize].op
        else {
            return None;
        };
        let st_index = self.wc_lds_gep(st_pointer, lds_global)?;
        if !self
            .wc_match_half_slot(st_index, low_index, Some(high_index), group_size)
            .is_some_and(|(base, p)| p && base == low_index)
        {
            return None;
        }
        let HalfExchangeKind::WaveBallot(active_predicate) =
            self.wc_classify_exchange_val(st_value)?
        else {
            return None;
        };
        Some(active_predicate)
    }

    fn wc_extract_cw_uniform_lds_idx(
        &self,
        mut v: V,
        elect_guard: V,
        loop_header: usize,
    ) -> Option<(V, u32, u32, Option<(V, u32)>)> {
        let mut bnd_guard = None;
        if let V::Inst(instruction) = v
            && let Op::Select(c, t_v, f_v) = self.insts[instruction as usize].op
            && self.int_k(f_v) == Some((32, 0))
        {
            let V::Inst(ci) = c else { return None };
            let lim = match self.insts[ci as usize].op {
                Op::Cmp(pred::IULT, lhs, rhs) if lhs == t_v => self
                    .int_k(rhs)
                    .and_then(|(w, k)| (w == 32).then_some(k as u32))?,
                Op::Cmp(pred::IUGT, lhs, rhs) if rhs == t_v => self
                    .int_k(lhs)
                    .and_then(|(w, k)| (w == 32).then_some(k as u32))?,
                _ => return None,
            };
            bnd_guard = Some((c, lim));
            v = t_v;
        }
        let V::Inst(instruction) = v else { return None };
        let Op::Bin(Bin::LShr, lsrc, lamt, _) = self.insts[instruction as usize].op else {
            return None;
        };
        if self.int_k(lamt) != Some((32, 2)) {
            return None;
        }
        let V::Inst(si) = lsrc else { return None };
        let Op::Select(g, t_v, _) = self.insts[si as usize].op else {
            return None;
        };
        if g != elect_guard {
            return None;
        }
        let V::Inst(shi) = t_v else { return None };
        let Op::Bin(Bin::Shl, dword_index, shamt, _) = self.insts[shi as usize].op else {
            return None;
        };
        if self.int_k(shamt) != Some((32, 2)) {
            return None;
        }
        let V::Inst(ai) = dword_index else {
            return None;
        };
        let Op::Bin(Bin::Add, left, right, _) = self.insts[ai as usize].op else {
            return None;
        };
        let is_wave64 = |x: V| -> bool {
            let V::Inst(xi) = x else { return false };
            matches!(
                self.insts[xi as usize].op,
                Op::Bin(Bin::LShr, t, k, _) if self.wc_is_tid(t) && self.int_k(k) == Some((32, 6))
            )
        };
        let items_part = if is_wave64(left) {
            right
        } else if is_wave64(right) {
            left
        } else {
            return None;
        };
        let V::Inst(ipi) = items_part else {
            return None;
        };
        let Op::Bin(Bin::Shl, phi_v, sh_k, _) = self.insts[ipi as usize].op else {
            return None;
        };
        let (_, sh) = self.int_k(sh_k)?;
        let V::Inst(phi_id) = phi_v else { return None };
        if !self.blocks[loop_header].phis.contains(&phi_id) || !(4..=10).contains(&sh) {
            return None;
        }
        Some((dword_index, phi_id, sh as u32, bnd_guard))
    }

    fn wc_verify_loop_no_title_lds_reads(
        &self,
        loop_header: usize,
        tree: &Tree,
        lds_global: V,
        title_lds_dwords: u32,
        group_size: u32,
        ignore_low: u32,
        ignore_high: u32,
    ) -> bool {
        let loop_blocks = self.wc_natural_loop_blocks(loop_header, tree);
        for &loop_block in &loop_blocks {
            for &identifier in &self.blocks[loop_block].body {
                if identifier == ignore_low || identifier == ignore_high {
                    continue;
                }
                if let Op::Load(load) = self.insts[identifier as usize].op
                    && let Some(index) = self.wc_lds_gep(load, lds_global)
                {
                    let register = self.wc_lds_index_region(index, group_size);
                    if register.overlaps(&LdsRegion::Interval(0, title_lds_dwords - 1)) {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn wc_verify_post_loop_barrier(
        &self,
        loop_header: usize,
        tree: &Tree,
        lds_global: V,
        title_lds_dwords: u32,
        group_size: u32,
    ) -> bool {
        let loop_blocks = self.wc_natural_loop_blocks(loop_header, tree);
        let in_loop: HashSet<usize> = loop_blocks.iter().copied().collect();
        let mut exits = Vec::new();
        for &loop_block in &loop_blocks {
            for &item in successors(self.blocks[loop_block].term).iter() {
                if !in_loop.contains(&item) && !exits.contains(&item) {
                    exits.push(item);
                }
            }
        }
        if exits.is_empty() {
            return false;
        }
        for exit in exits {
            let mut saw_bar = false;
            for &identifier in &self.blocks[exit].body {
                if let Some(m) = self.barrier_mode(identifier)
                    && (m & (BARRIER_SYNC | BARRIER_TGSM)) == (BARRIER_SYNC | BARRIER_TGSM)
                {
                    saw_bar = true;
                    break;
                }
                if let Op::Load(pointer) | Op::Store(pointer, _) | Op::AtomicRmw(_, pointer, _) =
                    self.insts[identifier as usize].op
                    && let Some(index) = self.wc_lds_gep(pointer, lds_global)
                {
                    let register = self.wc_lds_index_region(index, group_size);
                    if register.overlaps(&LdsRegion::Interval(0, title_lds_dwords - 1)) {
                        return false;
                    }
                }
            }
            if !saw_bar {
                return false;
            }
        }
        true
    }

    fn wc_natural_loop_blocks(&self, header: usize, tree: &Tree) -> Vec<usize> {
        let mut set = HashSet::default();
        let mut workload = Vec::new();
        set.insert(header);
        for &item in &tree.preds[header] {
            if tree.dominates(header, item) && set.insert(item) {
                workload.push(item);
            }
        }
        while let Some(b) = workload.pop() {
            for &item in &tree.preds[b] {
                if set.insert(item) {
                    workload.push(item);
                }
            }
        }
        set.into_iter().collect()
    }

    fn cse_same_block_exchanges(&mut self, context: &OptContext) -> bool {
        let LdsState::Valid {
            global: lds_global, ..
        } = self.resolve_lds_state()
        else {
            return false;
        };
        let group_size = context.threads.map_or(0, |this_threads| {
            this_threads[0] * this_threads[1] * this_threads[2]
        });
        if group_size < 64 {
            return false;
        }
        let exchanges = self.wc_find_half_exchanges(lds_global, group_size);
        let mut visited: HashMap<(usize, HalfExchangeKind), (u32, Option<u32>)> =
            HashMap::default();
        let mut modified = false;

        for exchange in exchanges {
            if !exchange.is_console_wave_pair {
                continue;
            }
            let lookup_key = (exchange.block, exchange.kind.clone());
            if let Some(&(previous_low, previous_high)) = visited.get(&lookup_key) {
                if exchange.hi_load.is_some() != previous_high.is_some() {
                    continue;
                }
                self.replace_uses(V::Inst(exchange.lo_load), V::Inst(previous_low));
                if let (Some(h), Some(ph)) = (exchange.hi_load, previous_high) {
                    self.replace_uses(V::Inst(h), V::Inst(ph));
                }
                self.wc_remove_exchange(&exchange);
                modified = true;
            } else {
                visited.insert(lookup_key, (exchange.lo_load, exchange.hi_load));
            }
        }
        modified
    }

    fn fuse_same_block_independent_exchanges(&mut self, context: &OptContext) -> bool {
        let LdsState::Valid {
            global: lds_global,
            dwords: mut lds_dwords,
        } = self.resolve_lds_state()
        else {
            return false;
        };
        let group_size = context.threads.map_or(0, |this_threads| {
            this_threads[0] * this_threads[1] * this_threads[2]
        });
        if group_size < 64 || !group_size.is_multiple_of(64) {
            return false;
        }
        let exchanges = self.wc_find_half_exchanges(lds_global, group_size);
        let mut by_block: HashMap<usize, Vec<HalfExchange>> = HashMap::default();
        for exchange in exchanges {
            if exchange.is_console_wave_pair
                && exchange.hi_load.is_some()
                && exchange.trailing_bar.is_none()
            {
                by_block.entry(exchange.block).or_default().push(exchange);
            }
        }
        let effects = self.effects();
        let mut modified = false;

        for (b, mut exs) in by_block {
            if exs.len() < 2 {
                continue;
            }
            let position_map: HashMap<u32, usize> = self.blocks[b]
                .body
                .iter()
                .enumerate()
                .map(|(index, &identifier)| (identifier, index))
                .collect();
            exs.sort_by_key(|this_exs| position_map[&this_exs.bar_inst]);

            let mut index = 0;
            while index + 1 < exs.len() {
                let mut group = vec![exs[index].clone()];
                let mut group_outputs: HashSet<u32> = HashSet::default();
                group_outputs.insert(exs[index].lo_load);
                if let Some(high_load) = exs[index].hi_load {
                    group_outputs.insert(high_load);
                }
                let mut j = index + 1;
                while j < exs.len() {
                    let previous_bar_position = position_map[&exs[j - 1].bar_inst];
                    let next_bar_position = position_map[&exs[j].bar_inst];
                    let mut clean_between = true;
                    let allowed_lds: HashSet<u32> = [Some(exs[j - 1].lo_load), exs[j - 1].hi_load]
                        .into_iter()
                        .flatten()
                        .chain(exs[j].store_insts.iter().copied())
                        .collect();
                    for &mid in &self.blocks[b].body[previous_bar_position + 1..next_bar_position] {
                        if self.barrier_mode(mid).is_some() {
                            clean_between = false;
                            break;
                        }
                        if allowed_lds.contains(&mid) {
                            continue;
                        }
                        let effective = self.wc_mem_effect(mid, &effects);
                        if effective.lds_read
                            || effective.lds_write
                            || effective.lds_atomic
                            || effective.uav_write
                            || effective.uav_atomic
                            || effective.rov
                        {
                            clean_between = false;
                            break;
                        }
                    }
                    if !clean_between {
                        break;
                    }
                    let st_value = match self.insts[*exs[j].store_insts.last().unwrap() as usize].op
                    {
                        Op::Store(_, v) => v,
                        _ => break,
                    };
                    if self.wc_depends_on_in_block(
                        st_value,
                        &group_outputs,
                        &position_map,
                        previous_bar_position,
                    ) {
                        break;
                    }
                    group_outputs.insert(exs[j].lo_load);
                    if let Some(high_load) = exs[j].hi_load {
                        group_outputs.insert(high_load);
                    }
                    group.push(exs[j].clone());
                    j += 1;
                }

                if group.len() >= 2 {
                    let Some(thread_id_v) = self.wc_find_dominating_tid(b) else {
                        index = j;
                        continue;
                    };
                    let waves = group_size / 64;
                    let extra_dwords = 2 * waves * (group.len() as u32);
                    let allocation_base = lds_dwords;
                    let new_total = allocation_base + extra_dwords;
                    let V::Global(gidx) = lds_global else { break };
                    if !self.wc_resize_lds_global(gidx, new_total) {
                        index = j;
                        continue;
                    }
                    lds_dwords = new_total;

                    let first_bar_position = self.blocks[b]
                        .body
                        .iter()
                        .position(|&identifier| identifier == group[0].bar_inst)
                        .unwrap();
                    let last_bar_position = self.blocks[b]
                        .body
                        .iter()
                        .position(|&identifier| identifier == group.last().unwrap().bar_inst)
                        .unwrap();

                    let mut to_hoist_set: HashSet<u32> = HashSet::default();
                    let mut st_values: Vec<V> = Vec::with_capacity(group.len());
                    for (this_index, ex) in group.iter().enumerate() {
                        let st_id = *ex.store_insts.last().unwrap();
                        let Op::Store(_, sv) = self.insts[st_id as usize].op else {
                            unreachable!()
                        };
                        st_values.push(sv);
                        if this_index >= 1 {
                            self.wc_collect_block_deps(
                                sv,
                                b,
                                first_bar_position,
                                &mut to_hoist_set,
                            );
                        }
                    }
                    // Verify none of `to_hoist_set` has memory/barrier side effects!
                    let hoist_safe = to_hoist_set.iter().all(|&hid| {
                        let effective = self.wc_mem_effect(hid, &effects);
                        !(effective.lds_read
                            || effective.lds_write
                            || effective.lds_atomic
                            || effective.uav_write
                            || effective.uav_atomic
                            || effective.rov
                            || self.barrier_mode(hid).is_some())
                    });
                    if !hoist_safe {
                        index = j;
                        continue;
                    }
                    let mut to_hoist: Vec<u32> = self.blocks[b].body
                        [first_bar_position + 1..last_bar_position]
                        .iter()
                        .copied()
                        .filter(|identifier| to_hoist_set.contains(identifier))
                        .collect();

                    let mut old_stores_bars_loads: HashSet<u32> = HashSet::default();
                    for ex in &group {
                        for &sid in &ex.store_insts {
                            old_stores_bars_loads.insert(sid);
                        }
                        old_stores_bars_loads.insert(ex.lo_load);
                        if let Some(high_load) = ex.hi_load {
                            old_stores_bars_loads.insert(high_load);
                        }
                    }
                    let mut remove_old = to_hoist_set.clone();
                    remove_old.extend(old_stores_bars_loads.iter().copied());
                    self.remove_body_insts(b, |identifier| remove_old.contains(&identifier));

                    let bar0_position = self.blocks[b]
                        .body
                        .iter()
                        .position(|&identifier| identifier == group[0].bar_inst)
                        .unwrap();

                    let i32t = self.int(32);
                    let void_ty = self.void();
                    let k6 = self.i32(6);
                    let k5 = self.i32(5);
                    let k1 = self.i32(1);
                    let k0 = self.i32(0);
                    let k_stride = self.i32(2 * (group.len() as u32));
                    let k_allocation = self.i32(allocation_base);
                    let TypeDef::Ptr(arr_ty, _) = self.types[self.type_of(lds_global).0 as usize]
                    else {
                        unreachable!()
                    };
                    let element_pointer_ty = self.ptr_in(i32t, 3);

                    let mut pre_instructions: Vec<u32> = Vec::new();
                    pre_instructions.append(&mut to_hoist);
                    let mk =
                        |m: &mut Self, type_id: Ty, operation: Op, output: &mut Vec<u32>| -> V {
                            let identifier = m.insts.len() as u32;
                            m.insts.push(Inst {
                                ty: type_id,
                                op: operation,
                            });
                            output.push(identifier);
                            V::Inst(identifier)
                        };
                    let w_id = mk(
                        self,
                        i32t,
                        Op::Bin(Bin::LShr, thread_id_v, k6, 0),
                        &mut pre_instructions,
                    );
                    let w_off = mk(
                        self,
                        i32t,
                        Op::Bin(Bin::Mul, w_id, k_stride, 0),
                        &mut pre_instructions,
                    );
                    let wave_base = mk(
                        self,
                        i32t,
                        Op::Bin(Bin::Add, k_allocation, w_off, 0),
                        &mut pre_instructions,
                    );
                    let t_shr5 = mk(
                        self,
                        i32t,
                        Op::Bin(Bin::LShr, thread_id_v, k5, 0),
                        &mut pre_instructions,
                    );
                    let half = mk(
                        self,
                        i32t,
                        Op::Bin(Bin::And, t_shr5, k1, 0),
                        &mut pre_instructions,
                    );

                    let mut slot_bases = Vec::with_capacity(group.len());
                    for (this_index, &st_value) in st_values.iter().enumerate() {
                        let sb = if this_index == 0 {
                            wave_base
                        } else {
                            let kk = self.i32((2 * this_index) as u32);
                            mk(
                                self,
                                i32t,
                                Op::Bin(Bin::Add, wave_base, kk, 0),
                                &mut pre_instructions,
                            )
                        };
                        slot_bases.push(sb);
                        let st_index = mk(
                            self,
                            i32t,
                            Op::Bin(Bin::Add, sb, half, 0),
                            &mut pre_instructions,
                        );
                        let st_pointer = mk(
                            self,
                            element_pointer_ty,
                            Op::Gep(arr_ty, lds_global, vec![k0, st_index]),
                            &mut pre_instructions,
                        );
                        mk(
                            self,
                            void_ty,
                            Op::Store(st_pointer, st_value),
                            &mut pre_instructions,
                        );
                    }

                    let mut post_instructions: Vec<u32> = Vec::new();
                    for (this_index, ex) in group.iter().enumerate() {
                        let slot_base = slot_bases[this_index];
                        let low_pointer = mk(
                            self,
                            element_pointer_ty,
                            Op::Gep(arr_ty, lds_global, vec![k0, slot_base]),
                            &mut post_instructions,
                        );
                        let low_new = mk(self, i32t, Op::Load(low_pointer), &mut post_instructions);
                        let high_index = mk(
                            self,
                            i32t,
                            Op::Bin(Bin::Add, slot_base, k1, 0),
                            &mut post_instructions,
                        );
                        let high_pointer = mk(
                            self,
                            element_pointer_ty,
                            Op::Gep(arr_ty, lds_global, vec![k0, high_index]),
                            &mut post_instructions,
                        );
                        let high_new =
                            mk(self, i32t, Op::Load(high_pointer), &mut post_instructions);
                        self.replace_uses(V::Inst(ex.lo_load), low_new);
                        self.replace_uses(V::Inst(ex.hi_load.unwrap()), high_new);
                    }

                    let after_bar0 = self.blocks[b].body.split_off(bar0_position + 1);
                    let bar0 = self.blocks[b].body.pop().unwrap();
                    self.blocks[b].body.extend(pre_instructions);
                    self.blocks[b].body.push(bar0);
                    self.blocks[b].body.extend(post_instructions);
                    self.blocks[b].body.extend(after_bar0);

                    modified = true;
                    break;
                }
                index = j;
            }
        }
        modified
    }

    fn wc_depends_on_in_block(
        &self,
        v: V,
        targets: &HashSet<u32>,
        position_map: &HashMap<u32, usize>,
        minimum_position: usize,
    ) -> bool {
        let mut workload = Vec::new();
        let mut visited = HashSet::default();
        if let V::Inst(instruction) = v {
            workload.push(instruction);
            visited.insert(instruction);
        }
        while let Some(current) = workload.pop() {
            if targets.contains(&current) {
                return true;
            }
            if position_map.get(&current).copied().unwrap_or(0) <= minimum_position {
                continue;
            }
            for_each_operand(&self.insts[current as usize].op, |operation_v| {
                if let V::Inst(instruction) = operation_v
                    && visited.insert(instruction)
                {
                    workload.push(instruction);
                }
            });
        }
        false
    }

    fn wc_collect_block_deps(
        &self,
        v: V,
        block: usize,
        minimum_position: usize,
        hash_set: &mut HashSet<u32>,
    ) {
        let position_map: HashMap<u32, usize> = self.blocks[block]
            .body
            .iter()
            .enumerate()
            .map(|(index, &identifier)| (identifier, index))
            .collect();
        let mut workload = Vec::new();
        if let V::Inst(instruction) = v {
            workload.push(instruction);
        }
        while let Some(current) = workload.pop() {
            let Some(&p) = position_map.get(&current) else {
                continue;
            };
            if p <= minimum_position {
                continue;
            }
            if !hash_set.insert(current) {
                continue;
            }
            for_each_operand(&self.insts[current as usize].op, |operation_v| {
                if let V::Inst(instruction) = operation_v {
                    workload.push(instruction);
                }
            });
        }
    }

    fn wc_find_half_exchanges(&self, lds_global: V, group_size: u32) -> Vec<HalfExchange> {
        let mut resource = Vec::new();
        for (index, blk) in self.blocks.iter().enumerate() {
            let content = &blk.body;
            for (position, &bar_id) in content.iter().enumerate() {
                if self.barrier_mode(bar_id) != Some(BARRIER_SYNC | BARRIER_TGSM) {
                    continue;
                }
                if position == 0 || position + 1 >= content.len() {
                    continue;
                }
                let st_id = content[position - 1];
                let Op::Store(st_pointer, st_value) = self.insts[st_id as usize].op else {
                    continue;
                };
                let Some(st_index) = self.wc_lds_gep(st_pointer, lds_global) else {
                    continue;
                };
                let Some(kind) = self.wc_classify_exchange_val(st_value) else {
                    continue;
                };
                let mut loads: Vec<(u32, V)> = Vec::new();
                let mut scan = position + 1;
                while scan < content.len() && loads.len() < 2 {
                    let identifier = content[scan];
                    if self.barrier_mode(identifier).is_some() {
                        break;
                    }
                    match &self.insts[identifier as usize].op {
                        Op::Load(load) => {
                            if let Some(li) = self.wc_lds_gep(*load, lds_global) {
                                loads.push((identifier, li));
                            } else {
                                break;
                            }
                        }
                        Op::Gep(..) | Op::Bin(..) => {}
                        _ => break,
                    }
                    scan += 1;
                }
                if loads.len() != 2 {
                    continue;
                }
                let (low_load, low_index) = loads[0];
                let (high_load, high_index) = loads[1];
                let is_pair = self
                    .wc_match_half_slot(st_index, low_index, Some(high_index), group_size)
                    .is_some_and(|(_, p)| p);
                if !is_pair {
                    continue;
                }
                let mut or_instruction = None;
                let mut ne_instruction = None;
                let mut trailing_bar = None;
                if matches!(kind, HalfExchangeKind::WaveAnyTrue(_)) {
                    let mut s2 = scan;
                    while s2 < (scan + 6).min(content.len()) {
                        let identifier = content[s2];
                        match &self.insts[identifier as usize].op {
                            Op::Bin(Bin::Or, a, b_operation, _)
                                if (*a == V::Inst(low_load)
                                    && *b_operation == V::Inst(high_load))
                                    || (*a == V::Inst(high_load)
                                        && *b_operation == V::Inst(low_load)) =>
                            {
                                or_instruction = Some(identifier);
                            }
                            Op::Cmp(pred::NE, a, b_operation)
                                if or_instruction.is_some()
                                    && ((*a == V::Inst(or_instruction.unwrap())
                                        && self.int_k(*b_operation) == Some((32, 0)))
                                        || (*b_operation == V::Inst(or_instruction.unwrap())
                                            && self.int_k(*a) == Some((32, 0)))) =>
                            {
                                ne_instruction = Some(identifier);
                                break;
                            }
                            _ if self.barrier_mode(identifier)
                                == Some(BARRIER_SYNC | BARRIER_TGSM)
                                && trailing_bar.is_none() =>
                            {
                                trailing_bar = Some(identifier);
                            }
                            _ => {}
                        }
                        s2 += 1;
                    }
                }
                resource.push(HalfExchange {
                    block: index,
                    kind,
                    store_insts: vec![st_id],
                    bar_inst: bar_id,
                    lo_load: low_load,
                    hi_load: Some(high_load),
                    trailing_bar,
                    or_inst: or_instruction,
                    ne_inst: ne_instruction,
                    is_console_wave_pair: true,
                });
            }
        }
        resource
    }

    fn wc_classify_exchange_val(&self, v: V) -> Option<HalfExchangeKind> {
        let V::Inst(instruction) = v else { return None };
        match &self.insts[instruction as usize].op {
            Op::Cast(Cast::ZExt, nested) => {
                let ("waveAnyTrue", [_, condition]) = self.wc_call_info(*nested)? else {
                    return None;
                };
                Some(HalfExchangeKind::WaveAnyTrue(*condition))
            }
            Op::Extract(agg, 0) => {
                let ("waveActiveBallot", [_, condition]) = self.wc_call_info(*agg)? else {
                    return None;
                };
                Some(HalfExchangeKind::WaveBallot(*condition))
            }
            Op::Cast(Cast::Bitcast, nested) => {
                let (name, [_, value, operation, sop]) = self.wc_call_info(*nested)? else {
                    return None;
                };
                if !name.starts_with("waveActiveOp.") {
                    return None;
                }
                let (_, operation_code) = self.int_k(*operation)?;
                let (_, sop_v) = self.int_k(*sop)?;
                Some(HalfExchangeKind::WaveActiveOp {
                    name: name.to_owned(),
                    op_code: operation_code,
                    sop: sop_v,
                    val: *value,
                })
            }
            Op::Call(f, arguments) => {
                let name = self.wc_dx_name(*f);
                if name.starts_with("waveActiveOp.") && arguments.len() == 4 {
                    let (_, operation_code) = self.int_k(arguments[2])?;
                    let (_, sop_v) = self.int_k(arguments[3])?;
                    return Some(HalfExchangeKind::WaveActiveOp {
                        name: name.to_owned(),
                        op_code: operation_code,
                        sop: sop_v,
                        val: arguments[1],
                    });
                }
                None
            }
            _ => None,
        }
    }

    fn wc_remove_exchange(&mut self, half_exchange: &HalfExchange) {
        let mut to_rem: HashSet<u32> = HashSet::default();
        for &sid in &half_exchange.store_insts {
            to_rem.insert(sid);
        }
        to_rem.insert(half_exchange.lo_load);
        if let Some(high_load) = half_exchange.hi_load {
            to_rem.insert(high_load);
        }
        self.remove_body_insts(half_exchange.block, |identifier| {
            to_rem.contains(&identifier)
        });
        self.wc_remove_dead_readers(to_rem);
    }

    fn wc_reads_any(&self, identifier: u32, values: &HashSet<u32>) -> bool {
        let mut reads = false;
        for_each_operand(&self.insts[identifier as usize].op, |v| {
            reads |= matches!(v, V::Inst(u) if values.contains(&u));
        });
        reads
    }

    fn wc_remove_dead_readers(&mut self, missing: HashSet<u32>) {
        let effects = self.effects();
        let mut stale = missing;
        let mut grew = true;
        while grew {
            grew = false;
            for block in &self.blocks {
                for &identifier in &block.body {
                    if !stale.contains(&identifier) && self.wc_reads_any(identifier, &stale) {
                        stale.insert(identifier);
                        grew = true;
                    }
                }
            }
        }
        loop {
            let uses = self.wc_use_counts();
            let mut dead: HashSet<u32> = HashSet::default();
            for block in &self.blocks {
                for &identifier in &block.body {
                    if uses[identifier as usize] == 0
                        && stale.contains(&identifier)
                        && self.class(&effects, identifier) == Effect::Pure
                    {
                        dead.insert(identifier);
                    }
                }
            }
            if dead.is_empty() {
                return;
            }
            for index in 0..self.blocks.len() {
                self.remove_body_insts(index, |identifier| dead.contains(&identifier));
            }
        }
    }

    fn wc_read_only_by(&self, values: &HashSet<u32>, readers: &HashSet<u32>) -> bool {
        self.blocks.iter().all(|block| {
            block.phis.iter().chain(&block.body).all(|&identifier| {
                readers.contains(&identifier) || !self.wc_reads_any(identifier, values)
            })
        })
    }

    // ---------------------------------------------------------------------
    // Pass 7: Exact LDS Dataflow & Concrete-Evaluated Disjoint-Write Barrier Elim
    // ---------------------------------------------------------------------

    fn eliminate_redundant_tgsm_barriers(&mut self, context: &OptContext) -> bool {
        let group_size = context.threads.map_or(0, |this_threads| {
            this_threads[0] * this_threads[1] * this_threads[2]
        });
        let lds_state = self.resolve_lds_state();
        let lds_global = match lds_state {
            LdsState::Valid { global, .. } => Some(global),
            LdsState::Absent => None,
            LdsState::Unsupported => return false,
        };
        let tree = self.dominator_tree();
        let block_guard = self.wc_compute_single_thread_blocks(&tree);
        let effects = self.effects();
        let uses = self.wc_use_counts();

        let mut acc_by_instruction: HashMap<u32, LdsAccess> = HashMap::default();
        if let Some(lg) = lds_global {
            for &item in &tree.order {
                for &identifier in &self.blocks[item].body {
                    match &self.insts[identifier as usize].op {
                        Op::Load(load) => {
                            if let Some(index) = self.wc_lds_gep(*load, lg) {
                                let region = self.wc_lds_index_region(index, group_size);
                                let current_state = block_guard[item]
                                    .or_else(|| self.wc_load_single_thread_observer(identifier));
                                acc_by_instruction.insert(
                                    identifier,
                                    LdsAccess {
                                        kind: AccessKind::Read,
                                        region,
                                        single_thread: current_state,
                                    },
                                );
                            }
                        }
                        Op::Store(pointer, value) => {
                            if let Some(index) = self.wc_lds_gep(*pointer, lg) {
                                let condition_v = self.wc_block_entry_cond(item, &tree);
                                let region = self.wc_lds_store_region(
                                    index,
                                    condition_v,
                                    block_guard[item],
                                    group_size,
                                );
                                let const_value =
                                    self.int_k(*value).map(|(_, k)| k as u32).or_else(|| {
                                        let Some((ec, true)) = condition_v else {
                                            return None;
                                        };
                                        let V::Inst(instruction) = *value else {
                                            return None;
                                        };
                                        if let Op::Select(sc, tv, _) =
                                            self.insts[instruction as usize].op
                                            && self.wc_implies(ec, sc)
                                        {
                                            self.int_k(tv).map(|(_, k)| k as u32)
                                        } else {
                                            None
                                        }
                                    });
                                acc_by_instruction.insert(
                                    identifier,
                                    LdsAccess {
                                        kind: AccessKind::Write {
                                            const_val: const_value,
                                        },
                                        region,
                                        single_thread: block_guard[item],
                                    },
                                );
                            }
                        }
                        Op::AtomicRmw(rmw, pointer, _) => {
                            if let Some(index) = self.wc_lds_gep(*pointer, lg) {
                                let condition_v = self.wc_block_entry_cond(item, &tree);
                                let region = self.wc_lds_store_region(
                                    index,
                                    condition_v,
                                    block_guard[item],
                                    group_size,
                                );
                                acc_by_instruction.insert(
                                    identifier,
                                    LdsAccess {
                                        kind: AccessKind::Atomic {
                                            rmw: *rmw,
                                            result_used: uses[identifier as usize] != 0,
                                        },
                                        region,
                                        single_thread: block_guard[item],
                                    },
                                );
                            }
                        }
                        Op::CmpXchg(pointer, _, _) => {
                            if self.wc_lds_gep(*pointer, lg).is_some() {
                                acc_by_instruction.insert(
                                    identifier,
                                    LdsAccess {
                                        kind: AccessKind::Write { const_val: None },
                                        region: LdsRegion::Top,
                                        single_thread: None,
                                    },
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        let mut modified = false;
        loop {
            let mut deleted_one = None;
            let mut candidates: Vec<(usize, usize, u32)> = Vec::new();
            for &item in &tree.order {
                for (position, &identifier) in self.blocks[item].body.iter().enumerate() {
                    if let Some(m) = self.barrier_mode(identifier)
                        && (m & !(BARRIER_SYNC | BARRIER_TGSM)) == 0
                    {
                        candidates.push((item, position, identifier));
                    }
                }
            }
            for (b, position, bar_id) in candidates {
                if self.wc_is_tgsm_barrier_redundant(
                    b,
                    position,
                    &tree,
                    &effects,
                    &acc_by_instruction,
                ) {
                    deleted_one = Some((b, bar_id));
                    break;
                }
            }
            if let Some((b, bar_id)) = deleted_one {
                self.remove_body_insts(b, |identifier| identifier == bar_id);
                modified = true;
            } else {
                break;
            }
        }
        modified
    }

    fn wc_is_tgsm_sync_barrier(&self, identifier: u32) -> bool {
        self.barrier_mode(identifier).is_some_and(|value| {
            (value & (BARRIER_SYNC | BARRIER_TGSM)) == (BARRIER_SYNC | BARRIER_TGSM)
        })
    }

    fn wc_is_tgsm_barrier_redundant(
        &self,
        bar_block: usize,
        bar_position: usize,
        tree: &Tree,
        effects: &[Effect],
        acc_by_instruction: &HashMap<u32, LdsAccess>,
    ) -> bool {
        let bar_id = self.blocks[bar_block].body[bar_position];
        let mut before_lds: Vec<&LdsAccess> = Vec::new();
        let mut before_any_uav_wr = false;
        {
            let mut hit_bar = false;
            for &identifier in self.blocks[bar_block].body[..bar_position].iter().rev() {
                if self.wc_is_tgsm_sync_barrier(identifier) {
                    hit_bar = true;
                    break;
                }
                if let Some(a) = acc_by_instruction.get(&identifier) {
                    before_lds.push(a);
                }
                let effective = self.wc_mem_effect(identifier, effects);
                before_any_uav_wr |= effective.uav_write || effective.uav_atomic || effective.rov;
            }
            if !hit_bar {
                let mut seen_block: HashSet<usize> = HashSet::default();
                let mut workload: Vec<usize> = tree.preds[bar_block].clone();
                while let Some(pb) = workload.pop() {
                    if !seen_block.insert(pb) {
                        continue;
                    }
                    let mut p_hit_bar = false;
                    for &identifier in self.blocks[pb].body.iter().rev() {
                        if identifier == bar_id || self.wc_is_tgsm_sync_barrier(identifier) {
                            p_hit_bar = true;
                            break;
                        }
                        if let Some(a) = acc_by_instruction.get(&identifier) {
                            before_lds.push(a);
                        }
                        let effective = self.wc_mem_effect(identifier, effects);
                        before_any_uav_wr |=
                            effective.uav_write || effective.uav_atomic || effective.rov;
                    }
                    if !p_hit_bar {
                        for &pp in &tree.preds[pb] {
                            workload.push(pp);
                        }
                    }
                }
            }
        }

        if before_lds.is_empty() && !before_any_uav_wr {
            return true;
        }

        let mut after_lds: Vec<&LdsAccess> = Vec::new();
        let mut after_any_uav_wr = false;
        {
            let mut hit_bar = false;
            for &identifier in &self.blocks[bar_block].body[bar_position + 1..] {
                if self.wc_is_tgsm_sync_barrier(identifier) {
                    hit_bar = true;
                    break;
                }
                if let Some(a) = acc_by_instruction.get(&identifier) {
                    after_lds.push(a);
                }
                let effective = self.wc_mem_effect(identifier, effects);
                after_any_uav_wr |= effective.uav_write || effective.uav_atomic || effective.rov;
            }
            if !hit_bar {
                let mut seen_block: HashSet<usize> = HashSet::default();
                let mut workload: Vec<usize> = successors(self.blocks[bar_block].term).to_vec();
                while let Some(sb) = workload.pop() {
                    if !seen_block.insert(sb) {
                        continue;
                    }
                    let mut s_hit_bar = false;
                    for &identifier in &self.blocks[sb].body {
                        if identifier == bar_id || self.wc_is_tgsm_sync_barrier(identifier) {
                            s_hit_bar = true;
                            break;
                        }
                        if let Some(a) = acc_by_instruction.get(&identifier) {
                            after_lds.push(a);
                        }
                        let effective = self.wc_mem_effect(identifier, effects);
                        after_any_uav_wr |=
                            effective.uav_write || effective.uav_atomic || effective.rov;
                    }
                    if !s_hit_bar {
                        for &ss in successors(self.blocks[sb].term).iter() {
                            workload.push(ss);
                        }
                    }
                }
            }
        }

        if after_lds.is_empty() && !after_any_uav_wr {
            return true;
        }

        for before_ld in &before_lds {
            for after_ld in &after_lds {
                if Self::wc_accesses_hazard(before_ld, after_ld) {
                    return false;
                }
            }
        }
        true
    }

    fn wc_accesses_hazard(lds_access: &LdsAccess, this_lds_access: &LdsAccess) -> bool {
        if lds_access.kind == AccessKind::Read && this_lds_access.kind == AccessKind::Read {
            return false;
        }
        if !lds_access.region.overlaps(&this_lds_access.region) {
            return false;
        }
        if lds_access.single_thread.is_some()
            && lds_access.single_thread == this_lds_access.single_thread
        {
            return false;
        }
        if let (
            AccessKind::Write {
                const_val: Some(va),
            },
            AccessKind::Write {
                const_val: Some(vb),
            },
        ) = (lds_access.kind, this_lds_access.kind)
            && va == vb
        {
            return false;
        }
        if let (
            AccessKind::Atomic {
                rmw: ra,
                result_used: false,
            },
            AccessKind::Atomic {
                rmw: rb,
                result_used: false,
            },
        ) = (lds_access.kind, this_lds_access.kind)
            && ra == rb
            && matches!(
                ra,
                Rmw::Add
                    | Rmw::And
                    | Rmw::Or
                    | Rmw::Xor
                    | Rmw::Min
                    | Rmw::Max
                    | Rmw::UMin
                    | Rmw::UMax
            )
        {
            return false;
        }
        true
    }

    fn wc_load_single_thread_observer(&self, load_id: u32) -> Option<u32> {
        let Op::Load(load) = self.insts[load_id as usize].op else {
            return None;
        };
        let V::Inst(instruction) = load else {
            return None;
        };
        let Op::Gep(_, _, idxs) = &self.insts[instruction as usize].op else {
            return None;
        };
        let index = *idxs.get(1)?;
        let cand_t0 = self.wc_find_single_thread_in_expr(index, 6)?;
        if self.wc_only_observed_by_thread(V::Inst(load_id), cand_t0) {
            Some(cand_t0)
        } else {
            None
        }
    }

    fn wc_find_single_thread_in_expr(&self, v: V, depth: u8) -> Option<u32> {
        if depth == 0 {
            return None;
        }
        let V::Inst(instruction) = v else { return None };
        match &self.insts[instruction as usize].op {
            Op::Select(c, t, f) => self
                .wc_single_thread_pred(*c, false)
                .or_else(|| self.wc_find_single_thread_in_expr(*t, depth - 1))
                .or_else(|| self.wc_find_single_thread_in_expr(*f, depth - 1)),
            Op::Bin(_, left, right, _) | Op::Cmp(_, left, right) => self
                .wc_find_single_thread_in_expr(*left, depth - 1)
                .or_else(|| self.wc_find_single_thread_in_expr(*right, depth - 1)),
            Op::Cast(_, first) => self.wc_find_single_thread_in_expr(*first, depth - 1),
            _ => None,
        }
    }

    fn wc_block_entry_cond(&self, number: usize, tree: &Tree) -> Option<(V, bool)> {
        if tree.preds[number].len() != 1 {
            return None;
        }
        let p = tree.preds[number][0];
        let Some(Term::CondBr(c, t, f)) = self.blocks[p].term else {
            return None;
        };
        if t == number && f != number {
            Some((c, true))
        } else if f == number && t != number {
            Some((c, false))
        } else {
            None
        }
    }

    pub(super) fn wc_lds_store_region(
        &self,
        index: V,
        entry_condition: Option<(V, bool)>,
        single_t0: Option<u32>,
        group_size: u32,
    ) -> LdsRegion {
        if let Some((32, k)) = self.int_k(index) {
            return LdsRegion::exact_single(k as u32);
        }
        // Unwrap `lshr(select(entry_cond, shl(dword_v, 2), _), 2)` or `select(in_bounds, lshr(...), 0)`
        // or constant-under-entry_cond `lshr(add(select(c, K, _), C), 2)`!
        let mut effective_index = index;
        if let Some((ec, true)) = entry_condition {
            if let V::Inst(instruction) = effective_index
                && let Op::Select(_, t_v, f_v) = self.insts[instruction as usize].op
                && self.int_k(f_v) == Some((32, 0))
                && let V::Inst(li) = t_v
                && matches!(self.insts[li as usize].op, Op::Bin(Bin::LShr, _, _, _))
            {
                effective_index = t_v;
            }
            if let V::Inst(instruction) = effective_index
                && let Op::Bin(Bin::LShr, V::Inst(argument_i), sh, _) =
                    self.insts[instruction as usize].op
                && self.int_k(sh) == Some((32, 2))
            {
                match self.insts[argument_i as usize].op {
                    Op::Select(sc, V::Inst(bi), _) if self.wc_implies(ec, sc) => {
                        if let Op::Bin(Bin::Shl, dword_v, sh2, _) = self.insts[bi as usize].op
                            && self.int_k(sh2) == Some((32, 2))
                        {
                            effective_index = dword_v;
                        }
                    }
                    Op::Bin(Bin::Add, first, b_operation, _) => {
                        let eval_const = |v: V| -> Option<u32> {
                            if let Some((32, k)) = self.int_k(v) {
                                return Some(k as u32);
                            }
                            if let V::Inst(vi) = v
                                && let Op::Select(sc, tv, _) = self.insts[vi as usize].op
                                && self.wc_implies(ec, sc)
                                && let Some((32, k)) = self.int_k(tv)
                            {
                                return Some(k as u32);
                            }
                            None
                        };
                        if let (Some(ka), Some(kb)) = (eval_const(first), eval_const(b_operation)) {
                            let slot = ka.wrapping_add(kb) >> 2;
                            return LdsRegion::exact_single(slot);
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some((32, k)) = self.int_k(effective_index) {
            return LdsRegion::exact_single(k as u32);
        }
        if group_size > 0 && group_size <= 1024 {
            let mut bit_pattern: Vec<u64> = Vec::new();
            let mut all_eval = true;
            let mut any_active = false;
            let span = if let Some(t0) = single_t0 {
                t0..=t0
            } else {
                0..=(group_size - 1)
            };
            for item in span {
                if let Some((cv, sense)) = entry_condition
                    && let Some(TidVal::I1(second)) = self.wc_eval_tid_expr(cv, item, 24)
                    && second != sense
                {
                    continue;
                }
                match self.wc_eval_tid_expr(effective_index, item, 24) {
                    Some(TidVal::I32(slot)) if slot < 8192 => {
                        any_active = true;
                        let w = (slot / 64) as usize;
                        if bit_pattern.len() <= w {
                            bit_pattern.resize(w + 1, 0);
                        }
                        bit_pattern[w] |= 1u64 << (slot % 64);
                    }
                    _ => {
                        all_eval = false;
                        break;
                    }
                }
            }
            if all_eval {
                if !any_active {
                    return LdsRegion::Exact(Vec::new());
                }
                return LdsRegion::Exact(bit_pattern);
            }
        }
        self.wc_lds_index_region(effective_index, group_size)
    }

    fn wc_lds_index_region(&self, index: V, group_size: u32) -> LdsRegion {
        if let Some((32, k)) = self.int_k(index) {
            return LdsRegion::exact_single(k as u32);
        }
        if let Some((low, high)) = self.wc_u32_interval(index, group_size, 10) {
            return LdsRegion::Interval(low, high);
        }
        LdsRegion::Top
    }

    pub(super) fn wc_u32_interval(&self, v: V, group_size: u32, depth: u8) -> Option<(u32, u32)> {
        if depth == 0 {
            return None;
        }
        if let Some((32, k)) = self.int_k(v) {
            return Some((k as u32, k as u32));
        }
        if self.wc_is_tid(v) {
            return (group_size > 0).then(|| (0, group_size - 1));
        }
        if self.wc_is_console_lane(v) {
            return Some((0, 63));
        }
        let V::Inst(instruction) = v else { return None };
        match &self.insts[instruction as usize].op {
            Op::Select(condition, t_v, f_v) => {
                if let V::Inst(ci) = *condition
                    && let Op::Cmp(pred::IULT, left, right) = self.insts[ci as usize].op
                    && left == *t_v
                    && let Some((32, n)) = self.int_k(right)
                    && n > 0
                    && self.int_k(*f_v).is_some_and(|(_, fk)| fk < n)
                {
                    return Some((0, (n as u32) - 1));
                }
                let (t0, t1) = self.wc_u32_interval(*t_v, group_size, depth - 1)?;
                let (f0, f1) = self.wc_u32_interval(*f_v, group_size, depth - 1)?;
                Some((t0.min(f0), t1.max(f1)))
            }
            Op::Bin(Bin::Add, left, right, _) => {
                let (a0, a1) = self.wc_u32_interval(*left, group_size, depth - 1)?;
                let (b0, b1) = self.wc_u32_interval(*right, group_size, depth - 1)?;
                Some((a0.checked_add(b0)?, a1.checked_add(b1)?))
            }
            Op::Bin(Bin::Mul, left, right, _) => {
                let (a0, a1) = self.wc_u32_interval(*left, group_size, depth - 1)?;
                let (b0, b1) = self.wc_u32_interval(*right, group_size, depth - 1)?;
                Some((a0.checked_mul(b0)?, a1.checked_mul(b1)?))
            }
            Op::Bin(Bin::Shl, left, right, _) => {
                let (a0, a1) = self.wc_u32_interval(*left, group_size, depth - 1)?;
                let (_, sh) = self.int_k(*right)?;
                if sh >= 32 {
                    return None;
                }
                let sh = sh as u32;
                Some((
                    (u64::from(a0) << sh).try_into().ok()?,
                    (u64::from(a1) << sh).try_into().ok()?,
                ))
            }
            Op::Bin(Bin::LShr, left, right, _) => {
                let (a0, a1) = self.wc_u32_interval(*left, group_size, depth - 1)?;
                let (_, sh) = self.int_k(*right)?;
                if sh >= 32 {
                    return None;
                }
                Some((a0 >> (sh as u32), a1 >> (sh as u32)))
            }
            Op::Bin(Bin::And, left, right, _) => {
                if let Some((32, m)) = self.int_k(*right) {
                    let m = m as u32;
                    let high = self
                        .wc_u32_interval(*left, group_size, depth - 1)
                        .map_or(m, |(_, a1)| a1.min(m));
                    return Some((0, high));
                }
                if let Some((32, m)) = self.int_k(*left) {
                    let m = m as u32;
                    let high = self
                        .wc_u32_interval(*right, group_size, depth - 1)
                        .map_or(m, |(_, b1)| b1.min(m));
                    return Some((0, high));
                }
                None
            }
            Op::Bin(Bin::Xor, left, right, _) => {
                if self.int_k(*right) == Some((32, 1)) {
                    let (a0, a1) = self.wc_u32_interval(*left, group_size, depth - 1)?;
                    return Some((a0 & !1, a1 | 1));
                }
                if self.int_k(*left) == Some((32, 1)) {
                    let (b0, b1) = self.wc_u32_interval(*right, group_size, depth - 1)?;
                    return Some((b0 & !1, b1 | 1));
                }
                None
            }
            Op::Call(f, _) if self.wc_dx_name(*f) == "waveGetLaneIndex" => Some((0, 31)),
            Op::Phi(inc) if inc.len() == 2 => {
                // Bounded induction variable: `phi [0, pre], [next, latch]` where `next = add(phi, 1)`
                // and `latch` exits when `next == N` (or `next > N-1`) -> `[0, N - 1]`!
                let (v0, p0) = inc[0];
                let (v1, p1) = inc[1];
                let (initial_v, next_v, latch) = if self.int_k(v0) == Some((32, 0)) {
                    (v0, v1, p1)
                } else if self.int_k(v1) == Some((32, 0)) {
                    (v1, v0, p0)
                } else {
                    return None;
                };
                let _ = initial_v;
                let V::Inst(ni) = next_v else { return None };
                let Op::Bin(Bin::Add, na, nb, _) = self.insts[ni as usize].op else {
                    return None;
                };
                let is_step1 = (na == v && self.int_k(nb) == Some((32, 1)))
                    || (nb == v && self.int_k(na) == Some((32, 1)));
                if !is_step1 {
                    return None;
                }
                let definition_block = self.wc_def_blocks();
                let header = definition_block[instruction as usize];
                let Some(Term::CondBr(condition, t_target, f_target)) = self.blocks[latch].term
                else {
                    return None;
                };
                if t_target != header && f_target != header {
                    return None;
                }
                let exit_when_true = f_target == header;
                // Extract `icmp eq(next_v, N)` or `icmp ugt(next_v, N-1)` from `cond` (including `or(cmp, _)`).
                let bound = self.wc_extract_iv_bound(condition, next_v, exit_when_true)?;
                (bound > 0).then(|| (0, bound - 1))
            }
            _ => None,
        }
    }

    fn wc_extract_iv_bound(&self, condition: V, next_v: V, exit_when_true: bool) -> Option<u32> {
        let V::Inst(instruction) = condition else {
            return None;
        };
        match self.insts[instruction as usize].op {
            Op::Bin(Bin::Or, left, right, _) if exit_when_true => self
                .wc_extract_iv_bound(left, next_v, true)
                .or_else(|| self.wc_extract_iv_bound(right, next_v, true)),
            Op::Cmp(pred::EQ, left, right) if exit_when_true => {
                if left == next_v
                    && let Some((32, n)) = self.int_k(right)
                {
                    Some(n as u32)
                } else if right == next_v
                    && let Some((32, n)) = self.int_k(left)
                {
                    Some(n as u32)
                } else {
                    None
                }
            }
            Op::Cmp(pred::IUGT, left, right) if exit_when_true => {
                if left == next_v
                    && let Some((32, n)) = self.int_k(right)
                {
                    (n as u32).checked_add(1)
                } else {
                    None
                }
            }
            Op::Cmp(pred::IULT, left, right) if !exit_when_true => {
                if left == next_v
                    && let Some((32, n)) = self.int_k(right)
                {
                    Some(n as u32)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Pass 2C: Workgroup-wide `gone_slot` `WaveAnyTrue(tid == C)` (reducing all `G/32` waves)
    /// evaluates identically to `true` when `C < G` (e.g., `b8f3f797` L483)!
    fn simplify_workgroup_single_thread_any_true(&mut self, context: &OptContext) -> bool {
        let LdsState::Valid {
            global: lds_global, ..
        } = self.resolve_lds_state()
        else {
            return false;
        };
        let group_size = context.threads.map_or(0, |this_threads| {
            this_threads[0] * this_threads[1] * this_threads[2]
        });
        let n_waves = group_size.div_ceil(32);
        if n_waves < 3 {
            return false;
        }
        let mut modified = false;
        for index in 0..self.blocks.len() {
            let content = self.blocks[index].body.clone();
            for (position, &bar_id) in content.iter().enumerate() {
                if self.barrier_mode(bar_id) != Some(BARRIER_SYNC | BARRIER_TGSM) || position == 0 {
                    continue;
                }
                let st_id = content[position - 1];
                let Op::Store(st_pointer, st_value) = self.insts[st_id as usize].op else {
                    continue;
                };
                let Some(st_index) = self.wc_lds_gep(st_pointer, lds_global) else {
                    continue;
                };
                // Expect `st_idx = K + (tid >> 5)`
                let V::Inst(instruction) = st_index else {
                    continue;
                };
                let Op::Bin(Bin::Add, sa, sb, _) = self.insts[instruction as usize].op else {
                    continue;
                };
                let is_w32 = |v: V| -> bool {
                    let V::Inst(vi) = v else { return false };
                    matches!(self.insts[vi as usize].op, Op::Bin(Bin::LShr, t, k, _) if self.wc_is_tid(t) && self.int_k(k) == Some((32, 5)))
                };
                let base_k = if is_w32(sb)
                    && let Some((32, k)) = self.int_k(sa)
                {
                    k as u32
                } else if is_w32(sa)
                    && let Some((32, k)) = self.int_k(sb)
                {
                    k as u32
                } else {
                    continue;
                };
                // Expect `st_val = zext(waveAnyTrue(cond))` where `cond` is exact `tid == C` with `C < group_size`!
                let Some(HalfExchangeKind::WaveAnyTrue(condition)) =
                    self.wc_classify_exchange_val(st_value)
                else {
                    continue;
                };
                let Some(t0) = self.wc_single_thread_pred(condition, true) else {
                    continue;
                };
                if t0 >= group_size {
                    continue;
                }
                // Scan after `bar_id` for loads of `base_k + 0 .. base_k + n_waves - 1` OR'd together!
                let mut loaded_slots: HashSet<u32> = HashSet::default();
                let mut load_ids: Vec<u32> = Vec::new();
                let mut last_or: Option<u32> = None;
                let mut ors: HashSet<u32> = HashSet::default();
                let mut saw_trailing_bar = false;
                let mut ne_instruction: Option<u32> = None;
                let mut scan = position + 1;
                while scan < content.len() {
                    let identifier = content[scan];
                    if self.barrier_mode(identifier) == Some(BARRIER_SYNC | BARRIER_TGSM) {
                        if loaded_slots.len() as u32 == n_waves && !saw_trailing_bar {
                            saw_trailing_bar = true;
                            scan += 1;
                            continue;
                        }
                        break;
                    }
                    match &self.insts[identifier as usize].op {
                        Op::Load(load) => {
                            if let Some(li) = self.wc_lds_gep(*load, lds_global)
                                && let Some((32, k)) = self.int_k(li)
                                && (k as u32) >= base_k
                                && (k as u32) < base_k + n_waves
                            {
                                loaded_slots.insert(k as u32);
                                load_ids.push(identifier);
                            } else {
                                break;
                            }
                        }
                        Op::Gep(..) => {}
                        Op::Bin(Bin::Or, _, _, _) => {
                            last_or = Some(identifier);
                            ors.insert(identifier);
                        }
                        Op::Cmp(pred::NE, a, b_operation)
                            if last_or.is_some()
                                && ((*a == V::Inst(last_or.unwrap())
                                    && self.int_k(*b_operation) == Some((32, 0)))
                                    || (*b_operation == V::Inst(last_or.unwrap())
                                        && self.int_k(*a) == Some((32, 0)))) =>
                        {
                            ne_instruction = Some(identifier);
                            break;
                        }
                        _ => break,
                    }
                    scan += 1;
                }
                if loaded_slots.len() as u32 != n_waves {
                    continue;
                }
                let Some(or_id) = last_or else { continue };
                let mut folded: HashSet<u32> = load_ids.iter().copied().collect();
                folded.extend(
                    ors.iter()
                        .copied()
                        .filter(|&identifier| identifier != or_id),
                );
                if !self.wc_read_only_by(&folded, &ors) {
                    continue;
                }
                let k1 = self.i32(1);
                self.replace_uses(V::Inst(or_id), k1);
                if let Some(ne) = ne_instruction {
                    let ktrue = self.bool(true);
                    self.replace_uses(V::Inst(ne), ktrue);
                }
                let mut to_rem: HashSet<u32> = HashSet::default();
                to_rem.insert(st_id);
                for lid in load_ids {
                    to_rem.insert(lid);
                }
                self.remove_body_insts(index, |identifier| to_rem.contains(&identifier));
                self.wc_remove_dead_readers(to_rem);
                modified = true;
                break;
            }
        }
        modified
    }

    /// Pass 8: Compact `@lds` on exchange-only compute shaders (`ctx.title_lds_dwords == 0`,
    /// e.g. `191ecaed` `544 B -> 64 B`) when all remaining `@lds` accesses are 2-slot cross-half
    /// exchanges, assigning them to alternating 2-dword banks (`4 * waves` dwords total)!
    fn compact_exchange_only_lds(&mut self, context: &OptContext) -> bool {
        let LdsState::Valid {
            global: lds_global,
            dwords: lds_dwords,
        } = self.resolve_lds_state()
        else {
            return false;
        };
        let group_size = context.threads.map_or(0, |this_threads| {
            this_threads[0] * this_threads[1] * this_threads[2]
        });
        if group_size < 64 || !group_size.is_multiple_of(64) {
            return false;
        }
        let waves = group_size / 64;
        let exchanges = self.wc_find_half_exchanges(lds_global, group_size);
        if exchanges.is_empty() || exchanges.len() > 8 {
            return false;
        }
        let compact_dwords = 2 * (exchanges.len() as u32) * waves;
        if lds_dwords <= compact_dwords {
            return false;
        }
        // Each exchange gets its own disjoint `2 * waves` bank (strictly injective remapping of
        // live exchange slots, sound even when exchanges sit inside loops).
        // Verify EVERY LDS Load/Store/Atomic in the entire shader belongs to one of `exchanges`!
        let mut covered: HashSet<u32> = HashSet::default();
        for exchange in &exchanges {
            if !exchange.is_console_wave_pair
                || exchange.hi_load.is_none()
                || exchange.trailing_bar.is_some()
            {
                return false;
            }
            for &store_instruction in &exchange.store_insts {
                covered.insert(store_instruction);
            }
            covered.insert(exchange.lo_load);
            covered.insert(exchange.hi_load.unwrap());
        }
        for blk in &self.blocks {
            for &identifier in &blk.body {
                match self.insts[identifier as usize].op {
                    Op::Load(p)
                    | Op::Store(p, _)
                    | Op::AtomicRmw(_, p, _)
                    | Op::CmpXchg(p, _, _)
                        if self.wc_lds_gep(p, lds_global).is_some() =>
                    {
                        if !covered.contains(&identifier) {
                            return false;
                        }
                    }
                    _ => {}
                }
            }
        }
        let Some(thread_id_v) = self.wc_find_dominating_tid(0) else {
            return false;
        };
        let V::Global(gidx) = lds_global else {
            return false;
        };
        if !self.wc_resize_lds_global(gidx, compact_dwords) {
            return false;
        }
        let TypeDef::Ptr(arr_ty, _) = self.types[self.type_of(lds_global).0 as usize] else {
            return false;
        };
        let i32t = self.int(32);
        let element_pointer_ty = self.ptr_in(i32t, 3);
        let k6 = self.i32(6);
        let k5 = self.i32(5);
        let k1 = self.i32(1);
        let k0 = self.i32(0);

        let stride = 2 * (exchanges.len() as u32);
        let k_stride = self.i32(stride);
        for (index, exchange) in exchanges.iter().enumerate() {
            let bank_off = (index as u32) * 2;
            let this_block = exchange.block;
            let Some(st_position) = self.blocks[this_block]
                .body
                .iter()
                .position(|&identifier| identifier == exchange.store_insts[0])
            else {
                continue;
            };
            let w_id = self.wc_insert_inst(
                this_block,
                st_position,
                i32t,
                Op::Bin(Bin::LShr, thread_id_v, k6, 0),
            );
            let w_base = self.wc_insert_inst(
                this_block,
                st_position + 1,
                i32t,
                Op::Bin(Bin::Mul, w_id, k_stride, 0),
            );
            let bank_base = if bank_off == 0 {
                w_base
            } else {
                let kb = self.i32(bank_off);
                self.wc_insert_inst(
                    this_block,
                    st_position + 2,
                    i32t,
                    Op::Bin(Bin::Add, w_base, kb, 0),
                )
            };
            let instruction_off = if bank_off == 0 { 2 } else { 3 };
            let t_shr5 = self.wc_insert_inst(
                this_block,
                st_position + instruction_off,
                i32t,
                Op::Bin(Bin::LShr, thread_id_v, k5, 0),
            );
            let half = self.wc_insert_inst(
                this_block,
                st_position + instruction_off + 1,
                i32t,
                Op::Bin(Bin::And, t_shr5, k1, 0),
            );
            let st_index = self.wc_insert_inst(
                this_block,
                st_position + instruction_off + 2,
                i32t,
                Op::Bin(Bin::Add, bank_base, half, 0),
            );
            let st_pointer = self.wc_insert_inst(
                this_block,
                st_position + instruction_off + 3,
                element_pointer_ty,
                Op::Gep(arr_ty, lds_global, vec![k0, st_index]),
            );
            let low_pointer = self.wc_insert_inst(
                this_block,
                st_position + instruction_off + 4,
                element_pointer_ty,
                Op::Gep(arr_ty, lds_global, vec![k0, bank_base]),
            );
            let high_index = self.wc_insert_inst(
                this_block,
                st_position + instruction_off + 5,
                i32t,
                Op::Bin(Bin::Add, bank_base, k1, 0),
            );
            let high_pointer = self.wc_insert_inst(
                this_block,
                st_position + instruction_off + 6,
                element_pointer_ty,
                Op::Gep(arr_ty, lds_global, vec![k0, high_index]),
            );

            if let Op::Store(ref mut p, _) = self.insts[exchange.store_insts[0] as usize].op {
                *p = st_pointer;
            }
            if let Op::Load(ref mut load) = self.insts[exchange.lo_load as usize].op {
                *load = low_pointer;
            }
            if let Op::Load(ref mut load) = self.insts[exchange.hi_load.unwrap() as usize].op {
                *load = high_pointer;
            }
        }
        true
    }

    /// Bound an exchange address without assuming a one-to-one mapping between host
    /// lanes and flat thread IDs. With G a multiple of 32, even the relabelled ID
    /// (first(flat) & !31) + lane is at most (G - 32) + 31. Reject overflow,
    /// unknown loop counts and nonconstant shifts. A mask alone gives a valid cap.
    fn wc_scratch_max(&self, v: V, group: u32, depth: u8) -> Option<u32> {
        if depth == 0 {
            return None;
        }
        if let Some((32, n)) = self.int_k(v) {
            return Some(n as u32);
        }
        if self.wc_is_tid(v) {
            return Some(group - 1);
        }
        let V::Inst(i) = v else { return None };
        let bound = |x| self.wc_scratch_max(x, group, depth - 1);
        match self.insts[i as usize].op {
            Op::Bin(Bin::And, left, right, _) => bound(left).into_iter().chain(bound(right)).min(),
            Op::Bin(Bin::Add, left, right, _) => bound(left)?.checked_add(bound(right)?),
            Op::Bin(Bin::Mul, left, right, _) => bound(left)?.checked_mul(bound(right)?),
            Op::Bin(Bin::Shl | Bin::LShr, left, right, _) => {
                let (32, shift @ 0..=31) = self.int_k(right)? else {
                    return None;
                };
                if matches!(self.insts[i as usize].op, Op::Bin(Bin::Shl, ..)) {
                    bound(left)?.checked_mul(1 << shift)
                } else {
                    Some(bound(left)? >> shift)
                }
            }
            Op::Select(_, left, right) => Some(bound(left)?.max(bound(right)?)),
            _ => None,
        }
    }

    /// Trim an unused suffix after final DCE. Unlike exchange repacking, this changes
    /// no address, alias, instruction order or synchronisation. Every shared pointer
    /// must be a direct dword GEP with a proven bound, used only as a memory address.
    pub(super) fn trim_wave32_lds(&mut self, context: &OptContext) -> bool {
        if !context.is_compute
            || context.host_wave != 32
            || context.wave_size != Some(32)
            || self.lane_pairs
        {
            return false;
        }
        let Some(dimensions) = context.threads else {
            return false;
        };
        let group = dimensions.into_iter().product::<u32>();
        if !(64..=1024).contains(&group) || !group.is_multiple_of(64) || by_hash::keep_lds_size() {
            return false;
        }
        let LdsState::Valid { global, dwords } = self.resolve_lds_state() else {
            return false;
        };
        let V::Global(this_global) = global else {
            return false;
        };
        if self
            .mds
            .iter()
            .any(|md| matches!(md, MdDef::Value(_, v) if *v == global))
        {
            return false;
        }
        let mut consumed = 0;
        for block in &self.blocks {
            for &identifier in block.phis.iter().chain(&block.body) {
                let op = &self.insts[identifier as usize].op;
                if let Op::Gep(_, base, _) = op
                    && *base == global
                {
                    let Some(index) = self.wc_lds_gep(V::Inst(identifier), global) else {
                        return false;
                    };
                    let Some(high) = self.wc_scratch_max(index, group, 12) else {
                        return false;
                    };
                    if high >= dwords - 1 {
                        return false;
                    }
                    consumed = consumed.max(high + 1);
                    continue;
                }
                let mut escaped = false;
                for_each_operand(op, |v| {
                    if v == global
                        || (matches!(v, V::Inst(_))
                            && self.wc_is_lds_ptr(v)
                            && !matches!(op, Op::Load(p) | Op::Store(p, _) | Op::AtomicRmw(_, p, _)
                            | Op::CmpXchg(p, _, _) if *p == v && self.wc_lds_gep(v, global).is_some()))
                    {
                        escaped = true;
                    }
                });
                if escaped {
                    return false;
                }
            }
        }
        consumed > 0 && self.wc_resize_lds_global(this_global, consumed)
    }

    pub(super) fn wc_eval_tid_expr(&self, v: V, number: u32, depth: u8) -> Option<TidVal> {
        if depth == 0 {
            return None;
        }
        if let Some((bit_pattern, k)) = self.int_k(v) {
            return match bit_pattern {
                1 => Some(TidVal::I1(k != 0)),
                32 => Some(TidVal::I32(k as u32)),
                _ => None,
            };
        }
        if self.wc_is_tid(v) {
            return Some(TidVal::I32(number));
        }
        if self.wc_is_console_lane(v) {
            return Some(TidVal::I32(number & 63));
        }
        let V::Inst(instruction) = v else { return None };
        match &self.insts[instruction as usize].op {
            Op::Call(f, arguments) => match self.wc_dx_name(*f) {
                "waveGetLaneIndex" => Some(TidVal::I32(number & 31)),
                "binary.i32" => {
                    let (_, operation) = self.int_k(*arguments.first()?)?;
                    let TidVal::I32(this_i32) =
                        self.wc_eval_tid_expr(*arguments.get(1)?, number, depth - 1)?
                    else {
                        return None;
                    };
                    let TidVal::I32(second) =
                        self.wc_eval_tid_expr(*arguments.get(2)?, number, depth - 1)?
                    else {
                        return None;
                    };
                    match operation {
                        39 => Some(TidVal::I32(this_i32.max(second))),
                        40 => Some(TidVal::I32(this_i32.min(second))),
                        _ => None,
                    }
                }
                _ => None,
            },
            Op::Bin(operation, left, right, _) => {
                let va = self.wc_eval_tid_expr(*left, number, depth - 1)?;
                let vb = self.wc_eval_tid_expr(*right, number, depth - 1)?;
                match (va, vb) {
                    (TidVal::I32(x), TidVal::I32(y)) => Some(TidVal::I32(match operation {
                        Bin::Add => x.wrapping_add(y),
                        Bin::Sub => x.wrapping_sub(y),
                        Bin::Mul => x.wrapping_mul(y),
                        Bin::Shl => x.wrapping_shl(y & 31),
                        Bin::LShr => x.wrapping_shr(y & 31),
                        Bin::AShr => ((x as i32).wrapping_shr(y & 31)) as u32,
                        Bin::And => x & y,
                        Bin::Or => x | y,
                        Bin::Xor => x ^ y,
                        _ => return None,
                    })),
                    (TidVal::I1(x), TidVal::I1(y)) => Some(TidVal::I1(match operation {
                        Bin::And => x && y,
                        Bin::Or => x || y,
                        Bin::Xor => x ^ y,
                        _ => return None,
                    })),
                    _ => None,
                }
            }
            Op::Cmp(p, left, right) => {
                let TidVal::I32(x) = self.wc_eval_tid_expr(*left, number, depth - 1)? else {
                    return None;
                };
                let TidVal::I32(y) = self.wc_eval_tid_expr(*right, number, depth - 1)? else {
                    return None;
                };
                let r = match *p {
                    pred::EQ => x == y,
                    pred::NE => x != y,
                    pred::IULT => x < y,
                    pred::IULE => x <= y,
                    pred::IUGT => x > y,
                    pred::IUGE => x >= y,
                    pred::SLT => (x as i32) < (y as i32),
                    pred::SLE => (x as i32) <= (y as i32),
                    pred::SGT => (x as i32) > (y as i32),
                    pred::SGE => (x as i32) >= (y as i32),
                    _ => return None,
                };
                Some(TidVal::I1(r))
            }
            Op::Select(c, tv, fv) => {
                let TidVal::I1(condition) = self.wc_eval_tid_expr(*c, number, depth - 1)? else {
                    return None;
                };
                if condition {
                    self.wc_eval_tid_expr(*tv, number, depth - 1)
                } else {
                    self.wc_eval_tid_expr(*fv, number, depth - 1)
                }
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_compute_ctx(threads: u32, title_lds_dwords: u32) -> OptContext {
        let mut context = OptContext::default();
        context.is_compute = true;
        context.host_wave = 32;
        context.threads = Some([threads, 1, 1]);
        context.title_lds_dwords = title_lds_dwords;
        context
    }

    fn count_barriers(module: &Module) -> usize {
        module
            .blocks
            .iter()
            .flat_map(|block| block.body.iter())
            .filter(|&&identifier| module.barrier_mode(identifier).is_some())
            .count()
    }

    fn count_lds_stores(m: &Module) -> usize {
        m.blocks
            .iter()
            .flat_map(|block| block.body.iter())
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Store(p, _) if m.wc_is_lds_ptr(p)))
            .count()
    }

    fn base_module() -> (Module, usize) {
        let mut module = Module::default();
        let void = module.void();
        let main_ty = module.func_ty(void, vec![]);
        module.ptr(main_ty);
        module.function("main", main_ty, None, true);
        let block = module.new_block();
        (module, block)
    }

    fn add_lds(module: &mut Module, dwords: u32) -> V {
        let i32t = module.int(32);
        let arr = module.array(dwords, i32t);
        module.global("lds", arr, 3)
    }

    fn mk_tid(module: &mut Module, number: usize) -> V {
        let i32t = module.int(32);
        let f_thread_id =
            module.wc_dx_func("flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, &[]);
        let operation = module.i32(96);
        module.call(number, V::Func(f_thread_id), vec![operation])
    }

    fn mk_bar(module: &mut Module, number: usize, chosen_mode: u32) -> V {
        let void = module.void();
        let i32t = module.int(32);
        let f_bar = module.wc_dx_func("barrier", Attr::NoDuplicate, void, &[i32t]);
        let operation = module.i32(80);
        let mv = module.i32(chosen_mode);
        module.call(number, V::Func(f_bar), vec![operation, mv])
    }

    #[test]
    fn pass1_uniform_lane0_broadcast_elided_and_divergent_preserved() {
        // Case A: group-uniform value (`groupId + 7`) broadcast via only_lo exchange -> 0 barriers!
        let (mut m, b) = base_module();
        let lds = add_lds(&mut m, 16);
        let i32t = m.int(32);
        let thread_id = mk_tid(&mut m, b);
        let f_gid = m.wc_dx_func("groupId.i32", Attr::ReadNone, i32t, &[i32t]);
        let operation_gid = m.i32(94);
        let k0 = m.i32(0);
        let k5 = m.i32(5);
        let k6 = m.i32(6);
        let k1 = m.i32(1);
        let k7 = m.i32(7);
        let gid = m.call(b, V::Func(f_gid), vec![operation_gid, k0]);
        let unif_value = m.bin(b, Bin::Add, gid, k7);
        let f_first = m.wc_dx_func("waveReadLaneFirst.i32", Attr::NoUnwind, i32t, &[i32t]);
        let operation_first = m.i32(118);
        let first_v = m.call(b, V::Func(f_first), vec![operation_first, unif_value]);

        let k63 = m.i32(63);
        let wave = m.bin(b, Bin::LShr, thread_id, k6);
        let base = m.bin(b, Bin::Shl, wave, k1);
        let clane = m.bin(b, Bin::And, thread_id, k63);
        let half = m.bin(b, Bin::LShr, clane, k5);
        let st_index = m.bin(b, Bin::Add, base, half);
        let st_pointer = m.element(b, lds, st_index);
        m.store(b, st_pointer, first_v);
        mk_bar(&mut m, b, BARRIER_SYNC | BARRIER_TGSM);
        let low_pointer = m.element(b, lds, base);
        let loaded = m.load(b, low_pointer);
        let _use_it = m.bin(b, Bin::Add, loaded, k1);
        m.terminate(b, Term::Ret);

        let context = mk_compute_ctx(256, 0);
        assert_eq!(count_barriers(&m), 1);
        assert!(m.hoist_uniform_lane0_broadcasts(&context));
        assert_eq!(count_lds_stores(&m), 0);
        assert!(m.eliminate_redundant_tgsm_barriers(&context));
        assert_eq!(count_barriers(&m), 0);

        // Case B: divergent value (`tid + 7`) must NOT be elided!
        let (mut m2, b2) = base_module();
        let lds2 = add_lds(&mut m2, 16);
        let i32t = m2.int(32);
        let tid2 = mk_tid(&mut m2, b2);
        let (k1_2, k5_2, k6_2, k7_2, k63_2, op118_2) = (
            m2.i32(1),
            m2.i32(5),
            m2.i32(6),
            m2.i32(7),
            m2.i32(63),
            m2.i32(118),
        );
        let div_value = m2.bin(b2, Bin::Add, tid2, k7_2);
        let f_first2 = m2.wc_dx_func("waveReadLaneFirst.i32", Attr::NoUnwind, i32t, &[i32t]);
        let first2 = m2.call(b2, V::Func(f_first2), vec![op118_2, div_value]);
        let wave2 = m2.bin(b2, Bin::LShr, tid2, k6_2);
        let base2 = m2.bin(b2, Bin::Shl, wave2, k1_2);
        let clane2 = m2.bin(b2, Bin::And, tid2, k63_2);
        let half2 = m2.bin(b2, Bin::LShr, clane2, k5_2);
        let st_idx2 = m2.bin(b2, Bin::Add, base2, half2);
        let st_ptr2 = m2.element(b2, lds2, st_idx2);
        m2.store(b2, st_ptr2, first2);
        mk_bar(&mut m2, b2, BARRIER_SYNC | BARRIER_TGSM);
        let low_ptr2 = m2.element(b2, lds2, base2);
        let loaded2 = m2.load(b2, low_ptr2);
        let _u2 = m2.bin(b2, Bin::Add, loaded2, k1_2);
        m2.terminate(b2, Term::Ret);

        assert!(!m2.hoist_uniform_lane0_broadcasts(&context));
        assert_eq!(count_barriers(&m2), 1);
    }

    #[test]
    fn pass2_single_thread_wave64_any_true_folds_to_zero_barriers() {
        let (mut m, b) = base_module();
        let lds = add_lds(&mut m, 16);
        let i32t = m.int(32);
        let i1t = m.int(1);
        let thread_id = mk_tid(&mut m, b);
        let (k0, k1, k5, k6, k63, op113) = (
            m.i32(0),
            m.i32(1),
            m.i32(5),
            m.i32(6),
            m.i32(63),
            m.i32(113),
        );
        let is_t0 = m.cmp(b, pred::EQ, thread_id, k0);
        let f_any = m.wc_dx_func("waveAnyTrue", Attr::NoUnwind, i1t, &[i1t]);
        let any_v = m.call(b, V::Func(f_any), vec![op113, is_t0]);
        let zext = m.cast(b, Cast::ZExt, any_v, i32t);

        let wave = m.bin(b, Bin::LShr, thread_id, k6);
        let base = m.bin(b, Bin::Shl, wave, k1);
        let clane = m.bin(b, Bin::And, thread_id, k63);
        let half = m.bin(b, Bin::LShr, clane, k5);
        let st_index = m.bin(b, Bin::Add, base, half);
        let st_pointer = m.element(b, lds, st_index);
        m.store(b, st_pointer, zext);
        mk_bar(&mut m, b, BARRIER_SYNC | BARRIER_TGSM);
        let low_pointer = m.element(b, lds, base);
        let high_index = m.bin(b, Bin::Add, base, k1);
        let high_pointer = m.element(b, lds, high_index);
        let low = m.load(b, low_pointer);
        let high = m.load(b, high_pointer);
        let or_v = m.bin(b, Bin::Or, low, high);
        let ne_v = m.cmp(b, pred::NE, or_v, k0);
        let b_t = m.new_block();
        let b_f = m.new_block();
        m.terminate(b, Term::CondBr(ne_v, b_t, b_f));
        m.terminate(b_t, Term::Ret);
        m.terminate(b_f, Term::Ret);

        let context = mk_compute_ctx(256, 0);
        assert_eq!(count_barriers(&m), 1);
        assert!(m.simplify_monotonic_wave64_any_true(&context));
        assert_eq!(count_lds_stores(&m), 0);
        assert!(m.eliminate_redundant_tgsm_barriers(&context));
        assert_eq!(count_barriers(&m), 0);
    }

    #[test]
    fn pass5_parallelizes_serial_thread0_lds_clear() {
        let (mut m, b_predicate) = base_module();
        let b_clear = m.new_block();
        let b_merge = m.new_block();
        let lds = add_lds(&mut m, 64);
        let thread_id = mk_tid(&mut m, b_predicate);
        let k0 = m.i32(0);
        let is_t0 = m.cmp(b_predicate, pred::EQ, thread_id, k0);
        m.terminate(b_predicate, Term::CondBr(is_t0, b_clear, b_merge));

        for index in 0..32u32 {
            let ki = m.i32(index);
            let element_result = m.element(b_clear, lds, ki);
            m.store(b_clear, element_result, k0);
        }
        m.terminate(b_clear, Term::Br(b_merge));

        mk_bar(&mut m, b_merge, BARRIER_SYNC | BARRIER_TGSM);
        m.terminate(b_merge, Term::Ret);

        let context = mk_compute_ctx(64, 64);
        assert_eq!(count_lds_stores(&m), 32);
        assert!(m.parallelize_serial_lds_clears(&context));
        assert_eq!(count_lds_stores(&m), 1);
    }

    #[test]
    fn pass7_drops_disjoint_write_barrier_but_keeps_raw_and_uav_barriers() {
        let (mut m, b) = base_module();
        let lds = add_lds(&mut m, 128);
        let thread_id = mk_tid(&mut m, b);
        let (k1, k2, k63, k64) = (m.i32(1), m.i32(2), m.i32(63), m.i32(64));

        // Phase 1: write @lds[0..63]
        let p1 = m.element(b, lds, thread_id);
        m.store(b, p1, k1);
        // Redundant barrier(9): next phase writes disjoint @lds[64..127]!
        mk_bar(&mut m, b, BARRIER_SYNC | BARRIER_TGSM);

        // Phase 2: write @lds[64..127]
        let idx2 = m.bin(b, Bin::Add, thread_id, k64);
        let p2 = m.element(b, lds, idx2);
        m.store(b, p2, k2);
        // Required barrier(9): next phase reads neighbor @lds[(tid + 1) & 63]!
        mk_bar(&mut m, b, BARRIER_SYNC | BARRIER_TGSM);

        let t1 = m.bin(b, Bin::Add, thread_id, k1);
        let ridx = m.bin(b, Bin::And, t1, k63);
        let rp = m.element(b, lds, ridx);
        let _rv = m.load(b, rp);

        // UAV-fence barrier(11) must NEVER be removed by Pass 7!
        mk_bar(&mut m, b, BARRIER_SYNC | BARRIER_TGSM | 2);
        m.terminate(b, Term::Ret);

        let context = mk_compute_ctx(64, 128);
        assert_eq!(count_barriers(&m), 3);
        assert!(m.eliminate_redundant_tgsm_barriers(&context));
        // Only the disjoint write-only barrier(9) is removed; RAW barrier(9) and UAV barrier(11) stay!
        assert_eq!(count_barriers(&m), 2);
    }

    #[test]
    fn scratch_trim_preserves_both_halves_in_every_console_wave() {
        let (mut m, b) = base_module();
        let lds = add_lds(&mut m, 128);
        let thread_id = mk_tid(&mut m, b);
        let (single, five, six, bit_mask) = (m.i32(1), m.i32(5), m.i32(6), m.i32(63));
        let wave = m.bin(b, Bin::LShr, thread_id, six);
        let base = m.bin(b, Bin::Shl, wave, five);
        let lane = m.bin(b, Bin::And, thread_id, bit_mask);
        let half = m.bin(b, Bin::LShr, lane, five);
        let index = m.bin(b, Bin::Add, base, half);
        let pointer = m.element(b, lds, index);
        m.store(b, pointer, half);
        mk_bar(&mut m, b, 9);
        let another = m.bin(b, Bin::Xor, half, single);
        let another = m.bin(b, Bin::And, another, single);
        let index = m.bin(b, Bin::Add, base, another);
        let pointer = m.element(b, lds, index);
        m.load(b, pointer);
        m.terminate(b, Term::Ret);

        let mut context = mk_compute_ctx(128, 0);
        assert!(!m.trim_wave32_lds(&context));
        context.wave_size = Some(32);
        assert!(m.trim_wave32_lds(&context));
        assert_eq!(m.group_shared_bytes(), 34 * 4);
        assert_eq!(count_barriers(&m), 1);
        assert_eq!(count_lds_stores(&m), 1);
    }

    #[test]
    fn scratch_trim_rejects_unknown_wrapping_or_high_addresses() {
        for case in 0..3 {
            let (mut m, b) = base_module();
            let lds = add_lds(&mut m, 128);
            let thread_id = mk_tid(&mut m, b);
            let pointer = m.element(b, lds, thread_id);
            m.store(b, pointer, thread_id);
            mk_bar(&mut m, b, 9);
            let high = m.i32(127);
            let top = m.i32(u32::MAX);
            let index = match case {
                0 => m.load(b, pointer),
                1 => m.bin(b, Bin::Add, thread_id, top),
                _ => high,
            };
            let pointer = m.element(b, lds, index);
            m.load(b, pointer);
            m.terminate(b, Term::Ret);
            let mut context = mk_compute_ctx(64, 0);
            context.wave_size = Some(32);
            assert!(!m.trim_wave32_lds(&context));
            assert_eq!(m.group_shared_bytes(), 128 * 4);
        }
    }

    #[test]
    fn pass8_compacts_exchange_only_lds_size() {
        let (mut m, b) = base_module();
        let lds = add_lds(&mut m, 136);
        let i32t = m.int(32);
        let i1t = m.int(1);
        let thread_id = mk_tid(&mut m, b);
        let (k1, k5, k6, k63, k128, op116) = (
            m.i32(1),
            m.i32(5),
            m.i32(6),
            m.i32(63),
            m.i32(128),
            m.i32(116),
        );
        let condition = m.cmp(b, pred::IULT, thread_id, k128);
        let fouri32 = m.named_struct("dx.types.fouri32", vec![i32t, i32t, i32t, i32t]);
        let f_bal = m.wc_dx_func("waveActiveBallot", Attr::NoUnwind, fouri32, &[i1t]);
        let bal = m.call(b, V::Func(f_bal), vec![op116, condition]);
        let bx = m.extract(b, bal, 0);

        let wave = m.bin(b, Bin::LShr, thread_id, k6);
        let base = m.bin(b, Bin::Shl, wave, k5);
        let clane = m.bin(b, Bin::And, thread_id, k63);
        let half = m.bin(b, Bin::LShr, clane, k5);
        let st_index = m.bin(b, Bin::Add, base, half);
        let st_pointer = m.element(b, lds, st_index);
        m.store(b, st_pointer, bx);
        mk_bar(&mut m, b, BARRIER_SYNC | BARRIER_TGSM);
        let low_pointer = m.element(b, lds, base);
        let high_index = m.bin(b, Bin::Add, base, k1);
        let high_pointer = m.element(b, lds, high_index);
        let low = m.load(b, low_pointer);
        let high = m.load(b, high_pointer);
        let _s = m.bin(b, Bin::Add, low, high);
        m.terminate(b, Term::Ret);

        let context = mk_compute_ctx(256, 0);
        assert!(m.compact_exchange_only_lds(&context));
        assert!(matches!(
            m.resolve_lds_state(),
            LdsState::Valid { dwords: 8, .. }
        ));
    }

    #[test]
    fn p1_1_eliding_middle_banked_exchange_preserves_war_barrier() {
        // Build `E0 (bank 0) -> E1 (elidable, bank 1) -> E2 (e2_bank)`.
        // Under banked exchanges, E1's barrier is the sole WAR fence between E0's bank-0 loads
        // and E2's bank-0 stores; when E2 aliases bank 0, E1's LDS ops are elided while its
        // barrier(9) stays. When E2 uses disjoint bank 2, Pass 7 safely removes E1's barrier.
        let build = |e2_bank_off: u32| -> Module {
            let (mut m, b) = base_module();
            let lds = add_lds(&mut m, 16);
            let i32t = m.int(32);
            let i1t = m.int(1);
            let thread_id = mk_tid(&mut m, b);
            let (k0, k1, k4, k5, k6, k50, k63, k100, op113) = (
                m.i32(0),
                m.i32(1),
                m.i32(4),
                m.i32(5),
                m.i32(6),
                m.i32(50),
                m.i32(63),
                m.i32(100),
                m.i32(113),
            );
            let f_any = m.wc_dx_func("waveAnyTrue", Attr::NoUnwind, i1t, &[i1t]);
            let wave = m.bin(b, Bin::LShr, thread_id, k6);
            let bank0_base = m.bin(b, Bin::Shl, wave, k1);
            let clane = m.bin(b, Bin::And, thread_id, k63);
            let half = m.bin(b, Bin::LShr, clane, k5);

            // E0 (bank 0, non-elidable: tid > 100 is not minimized at lane 0)
            let c0 = m.cmp(b, pred::IUGT, thread_id, k100);
            let a0 = m.call(b, V::Func(f_any), vec![op113, c0]);
            let z0 = m.cast(b, Cast::ZExt, a0, i32t);
            let st0_index = m.bin(b, Bin::Add, bank0_base, half);
            let st0_pointer = m.element(b, lds, st0_index);
            m.store(b, st0_pointer, z0);
            mk_bar(&mut m, b, BARRIER_SYNC | BARRIER_TGSM);
            let lo0_pointer = m.element(b, lds, bank0_base);
            let hi0_index = m.bin(b, Bin::Add, bank0_base, k1);
            let hi0_pointer = m.element(b, lds, hi0_index);
            let lo0 = m.load(b, lo0_pointer);
            let hi0 = m.load(b, hi0_pointer);
            let or0 = m.bin(b, Bin::Or, lo0, hi0);

            // E1 (bank 1, elidable by Pass 2A: tid == 0)
            let bank1_base = m.bin(b, Bin::Add, bank0_base, k4);
            let c1 = m.cmp(b, pred::EQ, thread_id, k0);
            let a1 = m.call(b, V::Func(f_any), vec![op113, c1]);
            let z1 = m.cast(b, Cast::ZExt, a1, i32t);
            let st1_index = m.bin(b, Bin::Add, bank1_base, half);
            let st1_pointer = m.element(b, lds, st1_index);
            m.store(b, st1_pointer, z1);
            mk_bar(&mut m, b, BARRIER_SYNC | BARRIER_TGSM);
            let lo1_pointer = m.element(b, lds, bank1_base);
            let hi1_index = m.bin(b, Bin::Add, bank1_base, k1);
            let hi1_pointer = m.element(b, lds, hi1_index);
            let lo1 = m.load(b, lo1_pointer);
            let hi1 = m.load(b, hi1_pointer);
            let or1 = m.bin(b, Bin::Or, lo1, hi1);
            let _ne1 = m.cmp(b, pred::NE, or1, k0);

            // E2 (e2_bank_off == 0 aliases bank 0; e2_bank_off == 8 is disjoint bank 2)
            let bank2_base = if e2_bank_off == 0 {
                bank0_base
            } else {
                let ko = m.i32(e2_bank_off);
                m.bin(b, Bin::Add, bank0_base, ko)
            };
            let c2 = m.cmp(b, pred::IUGT, thread_id, k50);
            let a2 = m.call(b, V::Func(f_any), vec![op113, c2]);
            let z2 = m.cast(b, Cast::ZExt, a2, i32t);
            let st2_index = m.bin(b, Bin::Add, bank2_base, half);
            let st2_pointer = m.element(b, lds, st2_index);
            m.store(b, st2_pointer, z2);
            mk_bar(&mut m, b, BARRIER_SYNC | BARRIER_TGSM);
            let lo2_pointer = m.element(b, lds, bank2_base);
            let hi2_index = m.bin(b, Bin::Add, bank2_base, k1);
            let hi2_pointer = m.element(b, lds, hi2_index);
            let lo2 = m.load(b, lo2_pointer);
            let hi2 = m.load(b, hi2_pointer);
            let or2 = m.bin(b, Bin::Or, lo2, hi2);
            let _sum = m.bin(b, Bin::Add, or0, or2);
            m.terminate(b, Term::Ret);
            m
        };

        let context = mk_compute_ctx(128, 0);

        // Case A: E2 aliases bank 0 -> E1 LDS ops removed, WAR barrier(9) preserved!
        let mut m_alias = build(0);
        assert_eq!(count_lds_stores(&m_alias), 3);
        assert_eq!(count_barriers(&m_alias), 3);
        assert!(m_alias.pass_wavec_barriers(&context));
        assert_eq!(count_lds_stores(&m_alias), 2, "E1 LDS store must be elided");
        assert_eq!(
            count_barriers(&m_alias),
            3,
            "middle WAR barrier must be preserved when E2 reuses bank 0"
        );

        // Case B: E2 uses disjoint bank 2 -> E1 LDS ops removed AND Pass 7 deletes E1's barrier!
        let mut m_disjoint = build(8);
        assert_eq!(count_lds_stores(&m_disjoint), 3);
        assert_eq!(count_barriers(&m_disjoint), 3);
        assert!(m_disjoint.pass_wavec_barriers(&context));
        assert_eq!(
            count_lds_stores(&m_disjoint),
            2,
            "E1 LDS store must be elided"
        );
        assert_eq!(
            count_barriers(&m_disjoint),
            2,
            "Pass 7 must delete E1 barrier when E2 uses disjoint bank"
        );
    }

    #[test]
    fn p1_2_pass3_rejects_xor_exchange_and_used_atomic_result() {
        let build = |aop: u32, use_result: bool| -> Module {
            let (mut m, b_check) = base_module();
            let b_elect = m.new_block();
            let b_body = m.new_block();
            let b_ret1 = m.new_block();
            let b_ret2 = m.new_block();
            let lds = add_lds(&mut m, 16);
            let i32t = m.int(32);
            let i1t = m.int(1);
            let i8t = m.int(8);
            let i8p = m.ptr(i8t);
            let handle_ty = m.named_struct("dx.types.Handle", vec![i8p]);
            let fouri32 = m.named_struct("dx.types.fouri32", vec![i32t, i32t, i32t, i32t]);

            let thread_id = mk_tid(&mut m, b_check);
            let (k0, k1, k4, k5, k6, k32, k63, op116, op32, op78, op57) = (
                m.i32(0),
                m.i32(1),
                m.i32(4),
                m.i32(5),
                m.i32(6),
                m.i32(32),
                m.i32(63),
                m.i32(116),
                m.i32(32),
                m.i32(78),
                m.i32(57),
            );
            let f_bal = m.wc_dx_func("waveActiveBallot", Attr::NoUnwind, fouri32, &[i1t]);
            let f_fbl = m.wc_dx_func("unaryBits.i32", Attr::ReadNone, i32t, &[i32t]);
            let f_h = m.wc_dx_func(
                "createHandleFromBinding",
                Attr::ReadNone,
                handle_ty,
                &[i32t, i32t, i1t],
            );
            let f_atm = m.wc_dx_func(
                "atomicBinOp.i32",
                Attr::NoUnwind,
                i32t,
                &[handle_ty, i32t, i32t, i32t, i32t, i32t],
            );

            let wave = m.bin(b_check, Bin::LShr, thread_id, k6);
            let base0 = m.bin(b_check, Bin::Shl, wave, k1);
            let clane = m.bin(b_check, Bin::And, thread_id, k63);
            let half = m.bin(b_check, Bin::LShr, clane, k5);
            let condition = m.cmp(b_check, pred::IUGT, thread_id, k5);

            // ex1 in b_check (bank 0)
            let bal1 = m.call(b_check, V::Func(f_bal), vec![op116, condition]);
            let bx1 = m.extract(b_check, bal1, 0);
            let st1_index = m.bin(b_check, Bin::Add, base0, half);
            let st1_pointer = m.element(b_check, lds, st1_index);
            m.store(b_check, st1_pointer, bx1);
            mk_bar(&mut m, b_check, BARRIER_SYNC | BARRIER_TGSM);
            let lo1_pointer = m.element(b_check, lds, base0);
            let hi1_index = m.bin(b_check, Bin::Add, base0, k1);
            let hi1_pointer = m.element(b_check, lds, hi1_index);
            let lo1 = m.load(b_check, lo1_pointer);
            let hi1 = m.load(b_check, hi1_pointer);
            let or1 = m.bin(b_check, Bin::Or, lo1, hi1);
            let any_condition = m.cmp(b_check, pred::NE, or1, k0);
            m.terminate(b_check, Term::CondBr(any_condition, b_elect, b_ret1));

            // ex2 in b_elect (bank 1) + FirstbitLo election
            let base1 = m.bin(b_elect, Bin::Add, base0, k4);
            let bal2 = m.call(b_elect, V::Func(f_bal), vec![op116, condition]);
            let bx2 = m.extract(b_elect, bal2, 0);
            let st2_index = m.bin(b_elect, Bin::Add, base1, half);
            let st2_pointer = m.element(b_elect, lds, st2_index);
            m.store(b_elect, st2_pointer, bx2);
            mk_bar(&mut m, b_elect, BARRIER_SYNC | BARRIER_TGSM);
            let lo2_pointer = m.element(b_elect, lds, base1);
            let hi2_index = m.bin(b_elect, Bin::Add, base1, k1);
            let hi2_pointer = m.element(b_elect, lds, hi2_index);
            let lo2 = m.load(b_elect, lo2_pointer);
            let hi2 = m.load(b_elect, hi2_pointer);
            let fbl_low = m.call(b_elect, V::Func(f_fbl), vec![op32, lo2]);
            let fbl_high = m.call(b_elect, V::Func(f_fbl), vec![op32, hi2]);
            let fbl_high_off = m.bin(b_elect, Bin::Add, fbl_high, k32);
            let low_nz = m.cmp(b_elect, pred::NE, lo2, k0);
            let first64 = m.select(b_elect, low_nz, fbl_low, fbl_high_off);
            let eq_lane = m.cmp(b_elect, pred::EQ, first64, clane);
            let ktrue = m.bool(true);
            let not_eq = m.bin(b_elect, Bin::Xor, eq_lane, ktrue);
            m.terminate(b_elect, Term::CondBr(not_eq, b_ret2, b_body));

            // b_body: single UAV atomicBinOp
            let kfalse = m.bool(false);
            let uav = m.call(b_body, V::Func(f_h), vec![op57, k0, k0, kfalse]);
            let kaop = m.i32(aop);
            let iu = m.undef(i32t);
            let atm_resource = m.call(
                b_body,
                V::Func(f_atm),
                vec![op78, uav, kaop, k0, iu, iu, k1],
            );
            if use_result {
                let _consumed = m.bin(b_body, Bin::Add, atm_resource, k1);
            }
            m.terminate(b_body, Term::Br(b_ret1));

            m.terminate(b_ret1, Term::Ret);
            m.terminate(b_ret2, Term::Ret);
            m
        };

        let context = mk_compute_ctx(128, 0);

        // InterlockedXor (3): must be REJECTED (running twice cancels it!).
        let mut m_xor = build(3, false);
        assert!(!m_xor.lower_idempotent_epilogue_elect(&context));
        assert_eq!(count_lds_stores(&m_xor), 2);

        // InterlockedExchange (8): must be REJECTED.
        let mut m_xchg = build(8, false);
        assert!(!m_xchg.lower_idempotent_epilogue_elect(&context));
        assert_eq!(count_lds_stores(&m_xchg), 2);

        // InterlockedOr (2) with USED return value: must be REJECTED.
        let mut m_or_used = build(2, true);
        assert!(!m_or_used.lower_idempotent_epilogue_elect(&context));
        assert_eq!(count_lds_stores(&m_or_used), 2);

        // InterlockedOr (2) with UNUSED return value: ACCEPTED, and Pass 7 clears both barriers!
        let mut m_or_ok = build(2, false);
        assert!(m_or_ok.lower_idempotent_epilogue_elect(&context));
        assert_eq!(count_lds_stores(&m_or_ok), 0);
        assert!(m_or_ok.eliminate_redundant_tgsm_barriers(&context));
        assert_eq!(count_barriers(&m_or_ok), 0);
    }

    #[test]
    fn p1_3_pass7_keeps_barrier_for_same_op_lds_atomics_with_used_result() {
        let build = |use_first: bool, use_second: bool| -> Module {
            let (mut m, b) = base_module();
            let lds = add_lds(&mut m, 16);
            let (k0, k1, k2) = (m.i32(0), m.i32(1), m.i32(2));
            let p0 = m.element(b, lds, k0);
            let prev1 = m.atomic(b, Rmw::Or, p0, k1);
            if use_first {
                let _u1 = m.cmp(b, pred::EQ, prev1, k0);
            }
            mk_bar(&mut m, b, BARRIER_SYNC | BARRIER_TGSM);
            let prev2 = m.atomic(b, Rmw::Or, p0, k2);
            if use_second {
                let _u2 = m.cmp(b, pred::EQ, prev2, k1);
            }
            m.terminate(b, Term::Ret);
            m
        };

        let context = mk_compute_ctx(64, 16);

        // Phase-2 return value used -> MUST keep barrier!
        let mut m_use2 = build(false, true);
        assert!(!m_use2.eliminate_redundant_tgsm_barriers(&context));
        assert_eq!(count_barriers(&m_use2), 1);

        // Phase-1 return value used -> MUST keep barrier!
        let mut m_use1 = build(true, false);
        assert!(!m_use1.eliminate_redundant_tgsm_barriers(&context));
        assert_eq!(count_barriers(&m_use1), 1);

        // Neither return value used -> same-op commutative Or safely collapses!
        let mut m_unused = build(false, false);
        assert!(m_unused.eliminate_redundant_tgsm_barriers(&context));
        assert_eq!(count_barriers(&m_unused), 0);
    }

    #[test]
    fn p1_4_pass6d_rejects_non_step1_iv_and_oob_cap() {
        let build = |step: u32, trip_count: u32, sh: u32, zeroed_cap: u32| -> Module {
            let (mut m, b_entry) = base_module();
            let b_zero = m.new_block();
            let b_pre = m.new_block();
            let b_header = m.new_block();
            let b_store = m.new_block();
            let b_after = m.new_block();
            let b_exit = m.new_block();

            let lds = add_lds(&mut m, 512);
            let i32t = m.int(32);
            let i1t = m.int(1);
            let fouri32 = m.named_struct("dx.types.fouri32", vec![i32t, i32t, i32t, i32t]);

            let thread_id = mk_tid(&mut m, b_entry);
            let (k0, k1, k2, k5, k6, k63, k_cap, k_sh, k_step, k_trip, k_exbase, op116, op31) = (
                m.i32(0),
                m.i32(1),
                m.i32(2),
                m.i32(5),
                m.i32(6),
                m.i32(63),
                m.i32(zeroed_cap),
                m.i32(sh),
                m.i32(step),
                m.i32(trip_count),
                m.i32(400),
                m.i32(116),
                m.i32(31),
            );
            let f_bal = m.wc_dx_func("waveActiveBallot", Attr::NoUnwind, fouri32, &[i1t]);
            let f_cb = m.wc_dx_func("unaryBits.i32", Attr::ReadNone, i32t, &[i32t]);

            // Entry: if tid < zeroed_cap { lds[tid] = 0; } -> b_pre
            let z_condition = m.cmp(b_entry, pred::IULT, thread_id, k_cap);
            m.terminate(b_entry, Term::CondBr(z_condition, b_zero, b_pre));

            let zp = m.element(b_zero, lds, thread_id);
            m.store(b_zero, zp, k0);
            m.terminate(b_zero, Term::Br(b_pre));

            // Preheader with barrier(9)
            mk_bar(&mut m, b_pre, BARRIER_SYNC | BARRIER_TGSM);
            m.terminate(b_pre, Term::Br(b_header));

            // Loop header: phi = [0, b_pre], [next, b_after]
            let phi = m.phi(b_header, i32t);
            let wave = m.bin(b_header, Bin::LShr, thread_id, k6);
            let ex_off = m.bin(b_header, Bin::Shl, wave, k1);
            let ex_base = m.bin(b_header, Bin::Add, k_exbase, ex_off);
            let clane = m.bin(b_header, Bin::And, thread_id, k63);
            let half = m.bin(b_header, Bin::LShr, clane, k5);
            let condition = m.cmp(b_header, pred::IUGT, thread_id, k5);

            let bal = m.call(b_header, V::Func(f_bal), vec![op116, condition]);
            let bx = m.extract(b_header, bal, 0);
            let st_index = m.bin(b_header, Bin::Add, ex_base, half);
            let st_pointer = m.element(b_header, lds, st_index);
            m.store(b_header, st_pointer, bx);
            mk_bar(&mut m, b_header, BARRIER_SYNC | BARRIER_TGSM);
            let low_pointer = m.element(b_header, lds, ex_base);
            let high_index = m.bin(b_header, Bin::Add, ex_base, k1);
            let high_pointer = m.element(b_header, lds, high_index);
            let low = m.load(b_header, low_pointer);
            let high = m.load(b_header, high_pointer);
            let cb_low = m.call(b_header, V::Func(f_cb), vec![op31, low]);
            let cb_high = m.call(b_header, V::Func(f_cb), vec![op31, high]);
            let running_sum = m.bin(b_header, Bin::Add, cb_low, cb_high);
            let elect_guard = m.cmp(b_header, pred::EQ, clane, k0);
            let sel_value = m.select(b_header, elect_guard, running_sum, k0);

            // Build `dword_idx = (tid >> 6) + (phi << sh)` -> `select(elect_guard, dword_idx << 2, 0) >> 2`
            let items_part = m.bin(b_header, Bin::Shl, phi, k_sh);
            let dword_index = m.bin(b_header, Bin::Add, wave, items_part);
            let byte_off = m.bin(b_header, Bin::Shl, dword_index, k2);
            let sel_off = m.select(b_header, elect_guard, byte_off, k0);
            let target_index = m.bin(b_header, Bin::LShr, sel_off, k2);
            let target_pointer = m.element(b_header, lds, target_index);
            m.terminate(b_header, Term::CondBr(elect_guard, b_store, b_after));

            // b_store: single LDS store of `sel_val`
            m.store(b_store, target_pointer, sel_value);
            m.terminate(b_store, Term::Br(b_after));

            // b_after: latch `next = phi + step`, exit when `next == trip_count`
            let following = m.bin(b_after, Bin::Add, phi, k_step);
            let finished = m.cmp(b_after, pred::EQ, following, k_trip);
            m.terminate(b_after, Term::CondBr(finished, b_exit, b_header));
            m.set_phi(phi, vec![(k0, b_pre), (following, b_after)]);

            // b_exit: post-loop barrier
            mk_bar(&mut m, b_exit, BARRIER_SYNC | BARRIER_TGSM);
            m.terminate(b_exit, Term::Ret);
            m
        };

        let has_lds_atomic_add = |m: &Module| -> bool {
            m.blocks
                .iter()
                .flat_map(|block| block.body.iter())
                .any(|&id| matches!(m.insts[id as usize].op, Op::AtomicRmw(Rmw::Add, _, _)))
        };

        let context = mk_compute_ctx(256, 300);

        let mut m_step2 = build(2, 8, 4, 256);
        assert!(!m_step2.lower_ballot_count_to_zeroed_lds_atomic(&context));
        assert!(!has_lds_atomic_add(&m_step2));

        let mut m_oob = build(1, 17, 4, 256);
        assert!(!m_oob.lower_ballot_count_to_zeroed_lds_atomic(&context));
        assert!(!has_lds_atomic_add(&m_oob));

        let mut m_ok = build(1, 16, 4, 256);
        assert!(m_ok.lower_ballot_count_to_zeroed_lds_atomic(&context));
        assert!(has_lds_atomic_add(&m_ok));
        let header_has_cap_cmp = m_ok.blocks[3].body.iter().any(|&id| {
            matches!(m_ok.insts[id as usize].op, Op::Cmp(pred::IULT, _, b) if m_ok.int_k(b) == Some((32, 256)))
        });
        assert!(
            !header_has_cap_cmp,
            "in-bounds proven Pass 6D must drop in_bnd guard"
        );
    }

    fn build_pass6d_fixture(
        trip_count: u32,
        sh: u32,
        zeroed_cap: u32,
        extra_br_condition: bool,
        extra_elect_guard: bool,
        outer_backedge_to_pre: bool,
    ) -> Module {
        let (mut m, b_entry) = base_module();
        let b_zero = m.new_block();
        let b_pre = m.new_block();
        let b_header = m.new_block();
        let b_store = m.new_block();
        let b_after = m.new_block();
        let b_exit = m.new_block();
        let b_result = if outer_backedge_to_pre {
            Some(m.new_block())
        } else {
            None
        };

        let lds = add_lds(&mut m, 512);
        let i32t = m.int(32);
        let i1t = m.int(1);
        let fouri32 = m.named_struct("dx.types.fouri32", vec![i32t, i32t, i32t, i32t]);

        let thread_id = mk_tid(&mut m, b_entry);
        let (k0, k1, k2, k5, k6, k63, k_cap, k_sh, k_trip, k_exbase, op116, op31) = (
            m.i32(0),
            m.i32(1),
            m.i32(2),
            m.i32(5),
            m.i32(6),
            m.i32(63),
            m.i32(zeroed_cap),
            m.i32(sh),
            m.i32(trip_count),
            m.i32(400),
            m.i32(116),
            m.i32(31),
        );
        let f_bal = m.wc_dx_func("waveActiveBallot", Attr::NoUnwind, fouri32, &[i1t]);
        let f_cb = m.wc_dx_func("unaryBits.i32", Attr::ReadNone, i32t, &[i32t]);

        let z_condition = m.cmp(b_entry, pred::IULT, thread_id, k_cap);
        m.terminate(b_entry, Term::CondBr(z_condition, b_zero, b_pre));

        let zp = m.element(b_zero, lds, thread_id);
        m.store(b_zero, zp, k0);
        m.terminate(b_zero, Term::Br(b_pre));

        mk_bar(&mut m, b_pre, BARRIER_SYNC | BARRIER_TGSM);
        m.terminate(b_pre, Term::Br(b_header));

        let phi = m.phi(b_header, i32t);
        let wave = m.bin(b_header, Bin::LShr, thread_id, k6);
        let ex_off = m.bin(b_header, Bin::Shl, wave, k1);
        let ex_base = m.bin(b_header, Bin::Add, k_exbase, ex_off);
        let clane = m.bin(b_header, Bin::And, thread_id, k63);
        let half = m.bin(b_header, Bin::LShr, clane, k5);
        let condition = m.cmp(b_header, pred::IUGT, thread_id, k5);

        let bal = m.call(b_header, V::Func(f_bal), vec![op116, condition]);
        let bx = m.extract(b_header, bal, 0);
        let st_index = m.bin(b_header, Bin::Add, ex_base, half);
        let st_pointer = m.element(b_header, lds, st_index);
        m.store(b_header, st_pointer, bx);
        mk_bar(&mut m, b_header, BARRIER_SYNC | BARRIER_TGSM);
        let low_pointer = m.element(b_header, lds, ex_base);
        let high_index = m.bin(b_header, Bin::Add, ex_base, k1);
        let high_pointer = m.element(b_header, lds, high_index);
        let low = m.load(b_header, low_pointer);
        let high = m.load(b_header, high_pointer);
        let cb_low = m.call(b_header, V::Func(f_cb), vec![op31, low]);
        let cb_high = m.call(b_header, V::Func(f_cb), vec![op31, high]);
        let running_sum = m.bin(b_header, Bin::Add, cb_low, cb_high);

        let lane0 = m.cmp(b_header, pred::EQ, clane, k0);
        let extra_x = m.cmp(b_header, pred::NE, phi, k1);
        let elect_guard = if extra_elect_guard {
            m.bin(b_header, Bin::And, lane0, extra_x)
        } else {
            lane0
        };
        let br_condition = if extra_br_condition {
            m.bin(b_header, Bin::And, elect_guard, extra_x)
        } else {
            elect_guard
        };
        let sel_value = m.select(b_header, elect_guard, running_sum, k0);

        let items_part = m.bin(b_header, Bin::Shl, phi, k_sh);
        let dword_index = m.bin(b_header, Bin::Add, wave, items_part);
        let byte_off = m.bin(b_header, Bin::Shl, dword_index, k2);
        let sel_off = m.select(b_header, elect_guard, byte_off, k0);
        let target_index = m.bin(b_header, Bin::LShr, sel_off, k2);
        let target_pointer = m.element(b_header, lds, target_index);
        m.terminate(b_header, Term::CondBr(br_condition, b_store, b_after));

        m.store(b_store, target_pointer, sel_value);
        m.terminate(b_store, Term::Br(b_after));

        let following = m.bin(b_after, Bin::Add, phi, k1);
        let finished = m.cmp(b_after, pred::EQ, following, k_trip);
        m.terminate(b_after, Term::CondBr(finished, b_exit, b_header));
        m.set_phi(phi, vec![(k0, b_pre), (following, b_after)]);

        mk_bar(&mut m, b_exit, BARRIER_SYNC | BARRIER_TGSM);
        if let Some(b_result) = b_result {
            let outer_done = m.cmp(b_exit, pred::IUGT, thread_id, k_cap);
            m.terminate(b_exit, Term::CondBr(outer_done, b_result, b_pre));
            m.terminate(b_result, Term::Ret);
        } else {
            m.terminate(b_exit, Term::Ret);
        }
        m
    }

    fn has_lds_atomic_add(m: &Module) -> bool {
        m.blocks
            .iter()
            .flat_map(|block| block.body.iter())
            .any(|&id| matches!(m.insts[id as usize].op, Op::AtomicRmw(Rmw::Add, _, _)))
    }

    #[test]
    fn r2_p1a_rejects_extra_br_cond_guard() {
        let context = mk_compute_ctx(256, 300);
        let mut m_ok = build_pass6d_fixture(16, 4, 256, false, false, false);
        assert!(m_ok.lower_ballot_count_to_zeroed_lds_atomic(&context));
        assert!(has_lds_atomic_add(&m_ok));

        let mut m_bad = build_pass6d_fixture(16, 4, 256, true, false, false);
        assert!(!m_bad.lower_ballot_count_to_zeroed_lds_atomic(&context));
        assert!(!has_lds_atomic_add(&m_bad));
    }

    #[test]
    fn r2_p1a_rejects_extra_elect_guard() {
        let context = mk_compute_ctx(256, 300);
        let mut m_bad = build_pass6d_fixture(16, 4, 256, false, true, false);
        assert!(!m_bad.lower_ballot_count_to_zeroed_lds_atomic(&context));
        assert!(!has_lds_atomic_add(&m_bad));
    }

    #[test]
    fn r2_p1a_rejects_outer_loop_backedge_into_pre() {
        let context = mk_compute_ctx(256, 300);
        let mut m_bad = build_pass6d_fixture(16, 4, 256, false, false, true);
        assert!(!m_bad.lower_ballot_count_to_zeroed_lds_atomic(&context));
        assert!(!has_lds_atomic_add(&m_bad));
    }

    #[test]
    fn r2_p1a_clamps_zeroed_cap_to_group_size() {
        let context = mk_compute_ctx(128, 300);
        let mut m_oob = build_pass6d_fixture(16, 4, 256, false, false, false);
        assert!(!m_oob.lower_ballot_count_to_zeroed_lds_atomic(&context));
        assert!(!has_lds_atomic_add(&m_oob));

        let mut m_in_bounds = build_pass6d_fixture(8, 4, 256, false, false, false);
        assert!(m_in_bounds.lower_ballot_count_to_zeroed_lds_atomic(&context));
        assert!(has_lds_atomic_add(&m_in_bounds));
    }

    #[test]
    fn wc_dx_name_handles_erased_call_u32_max() {
        let mut module = Module::default();
        let record = module.new_block();
        let i32t = module.int(32);
        let dead_id = module.insts.len() as u32;
        module.insts.push(Inst {
            ty: i32t,
            op: Op::Call(u32::MAX, Vec::new()),
        });
        module.blocks[record].body.push(dead_id);
        assert_eq!(module.wc_dx_name(u32::MAX), "");
        assert_eq!(module.wc_call_info(V::Inst(dead_id)), Some(("", &[][..])));
    }

    fn lds_loads(m: &Module) -> usize {
        m.blocks
            .iter()
            .flat_map(|block| block.body.iter())
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Load(p) if m.wc_is_lds_ptr(p)))
            .count()
    }

    fn branch_on(module: &mut Module, number: usize, condition: V) {
        let claimed = module.new_block();
        let skipped = module.new_block();
        module.terminate(number, Term::CondBr(condition, claimed, skipped));
        module.terminate(claimed, Term::Ret);
        module.terminate(skipped, Term::Ret);
    }

    fn keep_alive(module: &mut Module, number: usize, lds: V, value: V) {
        let slot = module.i32(20);
        let pointer = module.element(number, lds, slot);
        module.store(number, pointer, value);
    }

    #[test]
    fn pair_any_true_fold_removes_the_reader_of_its_loads() {
        let (mut m, b) = base_module();
        let lds = add_lds(&mut m, 16);
        let i32t = m.int(32);
        let i1t = m.int(1);
        let thread_id = mk_tid(&mut m, b);
        let (k0, k1, k5, k6, k63, op113) = (
            m.i32(0),
            m.i32(1),
            m.i32(5),
            m.i32(6),
            m.i32(63),
            m.i32(113),
        );
        let is_t0 = m.cmp(b, pred::EQ, thread_id, k0);
        let f_any = m.wc_dx_func("waveAnyTrue", Attr::NoUnwind, i1t, &[i1t]);
        let any_v = m.call(b, V::Func(f_any), vec![op113, is_t0]);
        let zext = m.cast(b, Cast::ZExt, any_v, i32t);
        let wave = m.bin(b, Bin::LShr, thread_id, k6);
        let base = m.bin(b, Bin::Shl, wave, k1);
        let clane = m.bin(b, Bin::And, thread_id, k63);
        let half = m.bin(b, Bin::LShr, clane, k5);
        let st_index = m.bin(b, Bin::Add, base, half);
        let st_pointer = m.element(b, lds, st_index);
        m.store(b, st_pointer, zext);
        mk_bar(&mut m, b, BARRIER_SYNC | BARRIER_TGSM);
        let low_pointer = m.element(b, lds, base);
        let high_index = m.bin(b, Bin::Add, base, k1);
        let high_pointer = m.element(b, lds, high_index);
        let low = m.load(b, low_pointer);
        let high = m.load(b, high_pointer);
        let or_v = m.bin(b, Bin::Or, low, high);
        let ne_v = m.cmp(b, pred::NE, or_v, k0);
        branch_on(&mut m, b, ne_v);
        assert_eq!(m.verify(), Ok(()));

        assert!(m.simplify_monotonic_wave64_any_true(&mk_compute_ctx(256, 0)));
        assert_eq!(lds_loads(&m), 0);
        assert_eq!(m.verify(), Ok(()));
    }

    #[derive(Clone, Copy)]
    enum AnyTrueReader {
        Fold,
        BalancedFold,
        Word,
        PartialOr,
    }

    fn workgroup_any_true_fixture(extra: AnyTrueReader) -> Module {
        let (mut m, b) = base_module();
        let lds = add_lds(&mut m, 32);
        let i32t = m.int(32);
        let i1t = m.int(1);
        let thread_id = mk_tid(&mut m, b);
        let (k0, k5, k8, op113) = (m.i32(0), m.i32(5), m.i32(8), m.i32(113));
        let is_t5 = m.cmp(b, pred::EQ, thread_id, k5);
        let f_any = m.wc_dx_func("waveAnyTrue", Attr::NoUnwind, i1t, &[i1t]);
        let any_v = m.call(b, V::Func(f_any), vec![op113, is_t5]);
        let zext = m.cast(b, Cast::ZExt, any_v, i32t);
        let wave = m.bin(b, Bin::LShr, thread_id, k5);
        let st_index = m.bin(b, Bin::Add, k8, wave);
        let st_pointer = m.element(b, lds, st_index);
        m.store(b, st_pointer, zext);
        mk_bar(&mut m, b, BARRIER_SYNC | BARRIER_TGSM);
        let mut data_words = Vec::new();
        for slot in 8..12 {
            let index = m.i32(slot);
            let pointer = m.element(b, lds, index);
            data_words.push(m.load(b, pointer));
        }
        let first = m.bin(b, Bin::Or, data_words[0], data_words[1]);
        let ors = if matches!(extra, AnyTrueReader::BalancedFold) {
            let second = m.bin(b, Bin::Or, data_words[2], data_words[3]);
            [first, second, m.bin(b, Bin::Or, first, second)]
        } else {
            let second = m.bin(b, Bin::Or, first, data_words[2]);
            [first, second, m.bin(b, Bin::Or, second, data_words[3])]
        };
        let ne_v = m.cmp(b, pred::NE, ors[2], k0);
        match extra {
            AnyTrueReader::Fold | AnyTrueReader::BalancedFold => {}
            AnyTrueReader::Word => keep_alive(&mut m, b, lds, data_words[2]),
            AnyTrueReader::PartialOr => keep_alive(&mut m, b, lds, ors[0]),
        }
        branch_on(&mut m, b, ne_v);
        m
    }

    #[test]
    fn workgroup_any_true_fold_removes_the_or_chain_of_its_loads() {
        let mut call_result = workgroup_any_true_fixture(AnyTrueReader::Fold);
        assert_eq!(call_result.verify(), Ok(()));
        assert!(call_result.simplify_workgroup_single_thread_any_true(&mk_compute_ctx(128, 0)));
        assert_eq!(lds_loads(&call_result), 0);
        assert_eq!(call_result.verify(), Ok(()));
    }

    #[test]
    fn workgroup_any_true_fold_removes_a_balanced_or_tree_of_its_loads() {
        let mut call_result = workgroup_any_true_fixture(AnyTrueReader::BalancedFold);
        assert_eq!(call_result.verify(), Ok(()));
        assert!(call_result.simplify_workgroup_single_thread_any_true(&mk_compute_ctx(128, 0)));
        assert_eq!(lds_loads(&call_result), 0);
        assert_eq!(call_result.verify(), Ok(()));
    }

    #[test]
    fn workgroup_any_true_fold_keeps_loads_with_another_reader() {
        for extra in [AnyTrueReader::Word, AnyTrueReader::PartialOr] {
            let mut call_result = workgroup_any_true_fixture(extra);
            assert!(
                !call_result.simplify_workgroup_single_thread_any_true(&mk_compute_ctx(128, 0))
            );
            assert_eq!(lds_loads(&call_result), 4);
            assert_eq!(call_result.verify(), Ok(()));
        }
    }

    #[derive(Clone, Copy)]
    enum FirstReadShare {
        Nothing,
        LowFlagTest,
        HighFlagTest,
        InnerSelect,
    }

    fn guarded_first_read_fixture(shared: FirstReadShare) -> Module {
        let (mut m, b) = base_module();
        let lds = add_lds(&mut m, 32);
        let i32t = m.int(32);
        let i1t = m.int(1);
        let thread_id = mk_tid(&mut m, b);
        let (k0, k1, k2, k3, k7, op116, op117) = (
            m.i32(0),
            m.i32(1),
            m.i32(2),
            m.i32(3),
            m.i32(7),
            m.i32(116),
            m.i32(117),
        );
        let is_t0 = m.cmp(b, pred::EQ, thread_id, k0);
        let fouri32 = m.named_struct("dx.types.fouri32", vec![i32t, i32t, i32t, i32t]);
        let f_ballot = m.wc_dx_func("waveActiveBallot", Attr::NoUnwind, fouri32, &[i1t]);
        m.call(b, V::Func(f_ballot), vec![op116, is_t0]);
        let source = m.bin(b, Bin::Add, thread_id, k7);
        let f_read = m.wc_dx_func("waveReadLaneAt.i32", Attr::NoUnwind, i32t, &[i32t, i32t]);
        let first = m.call(b, V::Func(f_read), vec![op117, source, k0]);
        let flag = m.cast(b, Cast::ZExt, is_t0, i32t);
        let flag_pointer = m.element(b, lds, k0);
        m.store(b, flag_pointer, flag);
        let value_pointer = m.element(b, lds, k2);
        m.store(b, value_pointer, first);
        mk_bar(&mut m, b, BARRIER_SYNC | BARRIER_TGSM);
        let [low_flag, high_flag, low_value, high_value] = [k0, k1, k2, k3].map(|slot| {
            let pointer = m.element(b, lds, slot);
            m.load(b, pointer)
        });
        let has_low = m.cmp(b, pred::NE, low_flag, k0);
        let has_high = m.cmp(b, pred::NE, high_flag, k0);
        let nested = m.select(b, has_high, high_value, low_value);
        let read = m.select(b, has_low, low_value, nested);
        let visited = m.select(b, is_t0, read, k0);
        let widened = |module: &mut Module, test: V| module.cast(b, Cast::ZExt, test, i32t);
        match shared {
            FirstReadShare::Nothing => {}
            FirstReadShare::LowFlagTest => {
                let wide = widened(&mut m, has_low);
                keep_alive(&mut m, b, lds, wide);
            }
            FirstReadShare::HighFlagTest => {
                let wide = widened(&mut m, has_high);
                keep_alive(&mut m, b, lds, wide);
            }
            FirstReadShare::InnerSelect => keep_alive(&mut m, b, lds, nested),
        }
        let ne_v = m.cmp(b, pred::NE, visited, k0);
        branch_on(&mut m, b, ne_v);
        m
    }

    #[test]
    fn single_thread_first_read_removes_the_selects_of_its_loads() {
        let mut call_result = guarded_first_read_fixture(FirstReadShare::Nothing);
        assert_eq!(call_result.verify(), Ok(()));
        assert!(call_result.elide_single_thread_first_reads(&mk_compute_ctx(64, 0)));
        assert_eq!(lds_loads(&call_result), 0);
        assert_eq!(call_result.verify(), Ok(()));
    }

    #[test]
    fn single_thread_first_read_keeps_loads_whose_selection_is_shared() {
        for shared in [
            FirstReadShare::LowFlagTest,
            FirstReadShare::HighFlagTest,
            FirstReadShare::InnerSelect,
        ] {
            let mut call_result = guarded_first_read_fixture(shared);
            assert!(!call_result.elide_single_thread_first_reads(&mk_compute_ctx(64, 0)));
            assert_eq!(lds_loads(&call_result), 4);
            assert_eq!(call_result.verify(), Ok(()));
        }
    }

    #[test]
    fn dead_reader_sweep_leaves_effects_and_live_values() {
        let (mut m, b) = base_module();
        let lds = add_lds(&mut m, 32);
        let (k0, k1) = (m.i32(0), m.i32(1));
        let pointer = m.element(b, lds, k0);
        let data_word = m.load(b, pointer);
        let alive = m.bin(b, Bin::Add, data_word, k1);
        let dead = m.bin(b, Bin::Shl, data_word, k1);
        let other_pointer = m.element(b, lds, k1);
        let another = m.load(b, other_pointer);
        let unrelated = m.bin(b, Bin::Shl, another, k1);
        keep_alive(&mut m, b, lds, alive);
        let out_pointer = m.element(b, lds, k1);
        m.store(b, out_pointer, data_word);
        let effect = *m.blocks[b].body.last().unwrap();
        m.terminate(b, Term::Ret);
        let [data_word, alive, dead, unrelated] = [data_word, alive, dead, unrelated].map(|item| {
            let V::Inst(instruction) = item else {
                unreachable!()
            };
            instruction
        });

        m.wc_remove_dead_readers([data_word].into_iter().collect());
        let content = &m.blocks[b].body;
        assert!(
            content.contains(&alive) && content.contains(&effect) && content.contains(&unrelated)
        );
        assert!(!content.contains(&dead));
    }

    #[test]
    fn dead_reader_sweep_follows_readers_into_blocks_numbered_before_their_operand() {
        let (mut m, record) = base_module();
        let lds = add_lds(&mut m, 32);
        let (k0, k1) = (m.i32(0), m.i32(1));
        let latest = m.new_block();
        let middle = m.new_block();
        let pointer = m.element(record, lds, k0);
        let data_word = m.load(record, pointer);
        m.terminate(record, Term::Br(middle));
        let near = m.bin(middle, Bin::Shl, data_word, k1);
        m.terminate(middle, Term::Br(latest));
        let far = m.bin(latest, Bin::Shl, near, k1);
        m.terminate(latest, Term::Ret);
        assert_eq!(m.verify(), Ok(()));
        let [data_word, near, far] = [data_word, near, far].map(|item| {
            let V::Inst(instruction) = item else {
                unreachable!()
            };
            instruction
        });

        m.remove_body_insts(record, |identifier| identifier == data_word);
        m.wc_remove_dead_readers([data_word].into_iter().collect());
        assert!(!m.blocks[middle].body.contains(&near));
        assert!(!m.blocks[latest].body.contains(&far));
        assert_eq!(m.verify(), Ok(()));
    }
}
