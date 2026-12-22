//! `VELO_MESH_EXACT`: mesh programs tell the host their own vertex and
//! primitive counts instead of the declared maxima.
//!
//! The console program sends its counts from thread 0 in one allocation
//! request (`s_sendmsg` 9, `m0 = vertices | primitives << 12`), inside a
//! branch only thread 0 takes; DXIL wants one `setMeshOutputCounts` that
//! dominates every output write, with the same values in every thread. The
//! two count values are made in the block before that branch, which every
//! lane runs ([`plan`]): the call goes at that block's exit.
//!
//! Modes (unset, `1`, `on`: live exact counts by default; `0`, `off`: off):
//! - `report`: the maxima stay live; thread 0 of each group adds its counts
//!   to the host's report buffer (`shader::mesh_report_slot`), the host
//!   prints them (`velo-gpu`'s `meshreport`); programs are tallied by class
//!   at translation ([`summary`]).
//! - `verify`: `report` plus must-be-zero counters (`cut_*`, `over_max`,
//!   `unequal`), still with the maxima live, and at translation the exact
//!   form is lowered as well and compared with the live one
//!   (`shape_mismatch`).
//! - `1` (default): live exact counts, no report buffer. A program without a
//!   plan keeps the maxima, counted by reason.

use crate::det::{HashMap, HashSet};
use crate::ir;
use crate::ir::Inst;
use crate::with_translation_setting;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::env;
use std::mem;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::container::SigElement;
use crate::gfx10::{Fields, Operand};
use crate::ir::{Exit, M0, Program, Reg, Value};

/// The mode of [`mesh_exact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeshExact {
    Off,
    Report,
    Verify,
    Live,
}

impl MeshExact {
    /// The switch's value for this mode.
    pub fn name(self) -> &'static str {
        match self {
            MeshExact::Off => "0",
            MeshExact::Report => "report",
            MeshExact::Verify => "verify",
            MeshExact::Live => "1",
        }
    }

    /// Whether translations add to the report buffer.
    pub fn counts(self) -> bool {
        matches!(self, MeshExact::Report | MeshExact::Verify)
    }
}

/// The mode of a switch value (`None`: unset -> ON by default); the second is
/// the value when it is none of the known ones (then off).
fn parse(contents: Option<&str>) -> (MeshExact, Option<String>) {
    let Some(this_text) = contents else {
        return (MeshExact::Live, None);
    };
    let ascii_lowercase = this_text.trim().to_ascii_lowercase();
    match ascii_lowercase.as_str() {
        "0" | "off" => (MeshExact::Off, None),
        "report" => (MeshExact::Report, None),
        "verify" => (MeshExact::Verify, None),
        "" | "1" | "on" => (MeshExact::Live, None),
        _ => (MeshExact::Off, Some(ascii_lowercase)),
    }
}

/// The switch as set (ON by default unless `=0`/`=off`), and the value it was
/// set to when that is none of the known ones (then off).
pub fn mesh_exact_setting() -> (MeshExact, Option<&'static str>) {
    static SET: OnceLock<(MeshExact, Option<&'static str>)> = OnceLock::new();
    *SET.get_or_init(|| {
        let variable_os_result = env::var_os("VELO_MESH_EXACT");
        let (chosen_mode, unknown) = parse(
            variable_os_result
                .as_ref()
                .map(|item| item.to_string_lossy())
                .as_deref(),
        );
        (
            chosen_mode,
            unknown.map(|this_unknown| &*Box::leak(this_unknown.into_boxed_str())),
        )
    })
}

thread_local! {
    /// The mode a lowering on this thread runs in, over the switch ([`with_mode`]).
    static FORCE: Cell<Option<MeshExact>> = const { Cell::new(None) };
}

/// The mode translations run in: `VELO_MESH_EXACT` (part of the shader
/// cache's key, `crate::SWITCHES`), or the one [`with_mode`] sets.
pub fn mesh_exact() -> MeshExact {
    FORCE.get().unwrap_or_else(|| mesh_exact_setting().0)
}

/// Whether a lowering on this thread runs under [`with_mode`].
pub(super) fn forced() -> bool {
    FORCE.get().is_some()
}

/// Runs `f` with lowerings on this thread in mode `m` (verify's second,
/// exact lowering).
pub(super) fn with_mode<R>(mesh_exact: MeshExact, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&FORCE, Some(mesh_exact), callback)
}

/// Where the counts are and where the call goes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Plan {
    /// IR block D: the request block's immediate dominator; the call goes at its exit.
    pub block: usize,
    pub vertices: Value,
    pub primitives: Value,
}

const SHAPE: &str = "m0 shape";

/// The count plan of mesh program `p` whose exports lie in `export_blocks`,
/// or why there is none.
pub(super) fn plan(
    p: &Program,
    export_blocks: &HashSet<usize>,
    alloc_req: u16,
) -> Result<Plan, &'static str> {
    let requests: Vec<(usize, usize)> = p
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(this_index, blk)| {
            blk.insts
                .iter()
                .enumerate()
                .map(move |(i, instruction)| (this_index, i, instruction))
        })
        .filter(|(_, _, inst)| {
            inst.name() == "s_sendmsg"
                && matches!(inst.fields, Fields::Sopp { imm } if imm & 0xF == alloc_req)
        })
        .map(|(second, i, _)| (second, i))
        .collect();
    let &[(first, ri)] = &requests[..] else {
        return Err("requests");
    };
    let mut definition: HashMap<Value, (usize, usize)> = HashMap::default();
    for (this_index, blk) in p.blocks.iter().enumerate() {
        for (i, instruction) in blk.insts.iter().enumerate() {
            for &(_, item) in &instruction.writes {
                definition.insert(item, (this_index, i));
            }
        }
    }
    let instruction_at = |(second, i): (usize, usize)| &p.blocks[second].insts[i];
    let scalar_source = |instruction: &Inst, number: usize| -> Option<Value> {
        let Fields::Sop { src: source, .. } = &instruction.fields else {
            return None;
        };
        match source.get(number)? {
            &Operand::Scalar { code, dwords: 1 } => instruction.read(Reg::S(code)),
            _ => None,
        }
    };
    // a value through its plain copies
    let moves = |mut this_value: Value| -> Value {
        for _ in 0..64 {
            match definition
                .get(&this_value)
                .map(|&item| instruction_at(item))
            {
                Some(instruction) if instruction.name() == "s_mov_b32" => {
                    match scalar_source(instruction, 0) {
                        Some(w) => this_value = w,
                        None => break,
                    }
                }
                _ => break,
            }
        }
        this_value
    };
    let m0 = instruction_at((first, ri)).read(Reg::S(M0)).ok_or(SHAPE)?;
    let or = definition
        .get(&moves(m0))
        .map(|&item| instruction_at(item))
        .ok_or(SHAPE)?;
    if or.name() != "s_or_b32" {
        return Err(SHAPE);
    }
    let sides = [
        scalar_source(or, 0).ok_or(SHAPE)?,
        scalar_source(or, 1).ok_or(SHAPE)?,
    ]
    .map(|item| moves(item));
    let shifted = |this_value: Value| -> Option<Value> {
        let instruction = definition
            .get(&this_value)
            .map(|&item| instruction_at(item))?;
        let Fields::Sop { src, .. } = &instruction.fields else {
            return None;
        };
        let by_12 = matches!(
            src.get(1),
            Some(Operand::Const(140)) | Some(Operand::Literal(12))
        );
        (instruction.name() == "s_lshl_b32" && by_12)
            .then(|| scalar_source(instruction, 0))
            .flatten()
            .map(|item| moves(item))
    };
    let (vertices, primitives) = match (shifted(sides[0]), shifted(sides[1])) {
        (None, Some(pr)) => (sides[0], pr),
        (Some(pr), None) => (sides[1], pr),
        _ => return Err(SHAPE),
    };
    // V and P: made outside the request block (not by its instructions, not by its joins)
    let phis_a: HashSet<Value> = p.blocks[first].phis.iter().map(|phi| phi.value).collect();
    for item in [vertices, primitives] {
        if definition
            .get(&item)
            .is_some_and(|this_value| this_value.0 == first)
            || phis_a.contains(&item)
        {
            return Err(SHAPE);
        }
    }
    let order = ir::reverse_postorder(&p.blocks);
    let mut index = vec![usize::MAX; p.blocks.len()];
    for (this_index, &second) in order.iter().enumerate() {
        index[second] = this_index;
    }
    let idom = ir::idoms(&p.blocks, &order, &index);
    let d = idom[first];
    if d == usize::MAX || d == first {
        return Err("request in the entry");
    }
    // every block reached from the entry without passing D
    let without_d = reached(p, 0, d);
    if export_blocks.contains(&d)
        || export_blocks
            .iter()
            .any(|&export_block| without_d[export_block])
    {
        return Err("export not behind");
    }
    let ends = |b: usize| matches!(p.blocks[b].exit, Exit::End | Exit::Indirect);
    if d != 0 && (0..p.blocks.len()).any(|this_index| without_d[this_index] && ends(this_index)) {
        return Err("not every lane");
    }
    // D again from its own successors: a loop
    let mut again = vec![false; p.blocks.len()];
    let mut stack: Vec<usize> = p.blocks[d].exit.successors().to_vec();
    while let Some(second) = stack.pop() {
        if second == d {
            return Err("in a loop");
        }
        if !mem::replace(&mut again[second], true) {
            stack.extend(p.blocks[second].exit.successors());
        }
    }
    Ok(Plan {
        block: d,
        vertices,
        primitives,
    })
}

/// The blocks reached from `from` without entering `avoid` (`from` itself
/// counts unless it is `avoid`).
fn reached(program: &Program, origin: usize, avoid: usize) -> Vec<bool> {
    let mut visited = vec![false; program.blocks.len()];
    if origin == avoid {
        return visited;
    }
    let mut stack = vec![origin];
    visited[origin] = true;
    while let Some(b) = stack.pop() {
        for item in program.blocks[b].exit.successors() {
            if item != avoid && !visited[item] {
                visited[item] = true;
                stack.push(item);
            }
        }
    }
    visited
}

/// Whether host block `dom` dominates every block of `blocks` in the graph
/// `succ` from `entry`.
pub(super) fn dominates_all(
    succ: &[Vec<usize>],
    record: usize,
    dom: usize,
    blocks: &[usize],
) -> bool {
    if dom == record {
        return true;
    }
    let mut visited = vec![false; succ.len()];
    let mut stack = vec![record];
    visited[record] = true;
    while let Some(b) = stack.pop() {
        for &item in &succ[b] {
            if item != dom && !visited[item] {
                visited[item] = true;
                stack.push(item);
            }
        }
    }
    blocks
        .iter()
        .all(|&block| block == dom || !visited.get(block).copied().unwrap_or(false))
}

/// What verify compares between the live (maxima) lowering and the exact
/// one of a program: the outputs' signatures and declared maxima, the
/// count calls and output writes, the wave size; and, of the exact one,
/// whether its count call dominates every output write in the host's own
/// block graph.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Shape {
    pub count_calls: u32,
    pub vertex_stores: u32,
    pub primitive_stores: u32,
    pub index_writes: u32,
    pub outputs: Vec<SigElement>,
    pub prims: Vec<SigElement>,
    pub max: (u32, u32),
    pub wave: Option<u32>,
    /// Exact form: the call dominates every write (`true` for the maxima form, whose call is
    /// in the entry block).
    pub dominated: bool,
}

/// Mesh programs lowered, by class: `exact` or the reason the plan failed.
static CLASSES: Mutex<BTreeMap<&'static str, u64>> = Mutex::new(BTreeMap::new());
/// Verify: programs whose two forms were compared, and those that differed.
static SHAPES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
/// Verify: the first programs that differed (hashes), for the summary.
static MISMATCHED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Counts one lowered mesh program in `class`.
pub(super) fn tally(class: &'static str) {
    *CLASSES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entry(class)
        .or_insert(0) += 1;
}

/// Counts one comparison of verify's two forms.
pub(super) fn tally_shape(same: bool, digest: u64) {
    SHAPES[0].fetch_add(1, Relaxed);
    if !same {
        SHAPES[1].fetch_add(1, Relaxed);
        let mut mismatched = MISMATCHED.lock().unwrap_or_else(|error| error.into_inner());
        if mismatched.len() < 8 {
            mismatched.push(digest);
        }
    }
}

/// The translation-time tally as one line (`None` with the switch off):
/// mesh programs lowered this run (a translation served from the shader
/// cache is not lowered and not counted) by class, and in verify the
/// comparisons of the two forms.
pub fn summary() -> Option<String> {
    let chosen_mode = mesh_exact_setting().0;
    if chosen_mode == MeshExact::Off {
        return None;
    }
    let classes = CLASSES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let total: u64 = classes.values().sum();
    let exact = classes.get("exact").copied().unwrap_or(0);
    let pct = if total == 0 {
        0.0
    } else {
        100.0 * exact as f64 / total as f64
    };
    let fallback: Vec<String> = classes
        .iter()
        .filter(|(k, _)| **k != "exact")
        .map(|(k, n)| format!("{k}={n}"))
        .collect();
    let mut text_line = format!(
        "mesh exact (VELO_MESH_EXACT={}): mesh programs lowered this run {total}: exact {exact} ({pct:.1} %), \
         fallback {} [{}]",
        chosen_mode.name(),
        total - exact,
        fallback.join(", ")
    );
    if chosen_mode == MeshExact::Verify {
        let mismatched = MISMATCHED
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let texts: Vec<String> = mismatched
            .iter()
            .map(|this_mismatched| format!("{this_mismatched:016x}"))
            .collect();
        text_line.push_str(&format!(
            "; forms compared {}, shape_mismatch {} (must be 0){}",
            SHAPES[0].load(Relaxed),
            SHAPES[1].load(Relaxed),
            if texts.is_empty() {
                String::new()
            } else {
                format!(" e.g. {}", texts.join(" "))
            }
        ));
    }
    Some(text_line)
}

#[cfg(test)]
mod tests {
    use super::{MeshExact, parse};

    #[test]
    fn the_switch_parses_with_live_default() {
        assert_eq!(parse(None).0, MeshExact::Live);
        assert_eq!(parse(Some("0")).0, MeshExact::Off);
        assert_eq!(parse(Some("off")).0, MeshExact::Off);
        assert_eq!(parse(Some(" Report ")).0, MeshExact::Report);
        assert_eq!(parse(Some("verify")).0, MeshExact::Verify);
        assert_eq!(parse(Some("1")).0, MeshExact::Live);
        let (chosen_mode, unknown) = parse(Some("yes"));
        assert_eq!(chosen_mode, MeshExact::Off);
        assert_eq!(unknown.as_deref(), Some("yes"));
    }
}

#[cfg(test)]
mod tls_tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    #[test]
    fn with_mode_restores_on_unwind() {
        assert!(!forced());
        let catch_unwind_result = catch_unwind(AssertUnwindSafe(|| {
            with_mode(MeshExact::Live, || {
                assert!(forced());
                assert_eq!(mesh_exact(), MeshExact::Live);
                panic!("meshexact unwind");
            })
        }));
        assert!(catch_unwind_result.is_err());
        assert!(!forced());
    }
}
