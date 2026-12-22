//! The sites of a program found from its code, without the table: the first stage of reading the
//! walks by rule in place of listing them by hand (`VELO_SITES_DERIVE=1`: one `RT-DERIVE` line a
//! site in the log, for every program with a node test; nothing is substituted from it yet).
//!
//! Found here, each as [`super::check_site`] and [`super::memory_check`] later demand it:
//! - the node tests (`image_bvh64_intersect_ray`, or `image_bvh_intersect_ray` twice, top and
//!   bottom level);
//! - the walk: of the loops around a node test, outermost first, the first that holds only one
//!   site's node tests, is entered from outside at one block (E) and leaves to one block (X),
//!   with W the blocks reachable from E without passing X;
//! - the ray's registers, from the first node test's operands;
//! - the structure view: the `s_load_dwordx4` whose descriptor the node test takes its nodes from.
//!
//! - the root loads: the dword loads outside the walks through the view's descriptor.
//!
//! - the query's flags, instance mask and t min ([`query`]).
//!
//! Not found yet (the table's other fields): the outputs and
//! their meanings, the field loads, the candidate bodies, the pairs.
//!
//! For a program in the table the line says whether each found site is the listed one: the
//! table is the ground the finder is measured on.

use super::ACCEPT_FIRST_HIT_AND_END_SEARCH;
use super::Body;
use super::CULL_BACK_FACING_TRIANGLES;
use super::CULL_FRONT_FACING_TRIANGLES;
use super::CULL_NON_OPAQUE;
use super::Commit;
use super::Entry;
use super::FORCE_NON_OPAQUE;
use super::FORCE_OPAQUE;
use super::FOUND;
use super::HEAP_VIEW;
use super::LISTED;
use super::MASK_SGPR;
use super::RAY_SGPR;
use super::Site;
use super::Tmin;
use super::Value;
use super::body_range;
use super::check_all;
use super::live_sets;
use super::local;
use super::loop_passes;
use super::reads_any;
use super::unique_inst;
use super::walk_values;
use super::{Fields, HashSet, Inst, Meaning, Program, Reg, follow, inst_at, regs_of, table};
use crate::NativeProgram;
use crate::ir;
use crate::ir::VCC;
use std::cell::Cell;
use std::cmp::Reverse;
use std::env;
use std::iter;
use std::mem;
use std::ptr;
use std::sync::OnceLock;

/// A site as found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Found {
    pub entry: usize,
    pub exit: usize,
    pub test: usize,
    pub bottom: Option<usize>,
    pub ray: [u8; 7],
    /// Every view load whose descriptor reaches the node test.
    pub views: Vec<usize>,
    /// The view load taken: the last of them before E in the code.
    pub view: Option<usize>,
    /// The loads outside the walks through that view's descriptor (the root pointer's), each given
    /// to the next site of its view after it in the code.
    pub roots: Vec<usize>,
    /// Each root load with the view load whose descriptor it goes through.
    pub root_views: Vec<(usize, usize)>,
    /// W, by block.
    pub walk: Vec<bool>,
}

fn reach(program: &Program, origin: usize, allowed: &[bool], back: bool) -> Vec<bool> {
    let mut visited = vec![false; program.blocks.len()];
    let mut workload = vec![origin];
    visited[origin] = true;
    while let Some(b) = workload.pop() {
        let following = if back {
            program.blocks[b].preds.clone()
        } else {
            program.blocks[b].exit.successors().to_vec()
        };
        for item in following {
            if allowed[item] && !visited[item] {
                visited[item] = true;
                workload.push(item);
            }
        }
    }
    visited
}

/// The loops around block `t`, outermost first: the blocks strongly connected with `t`, then
/// those still so once the blocks entered from outside are taken away, and so on.
fn loops_around(program: &Program, reached: &[bool], number: usize) -> Vec<Vec<bool>> {
    let mut allowed = reached.to_vec();
    let mut chain = Vec::new();
    loop {
        let forward = reach(program, number, &allowed, false);
        let bwd = reach(program, number, &allowed, true);
        let scc: Vec<bool> = forward
            .iter()
            .zip(&bwd)
            .map(|(left, right)| *left && *right)
            .collect();
        let cyclic = program.blocks[number]
            .exit
            .successors()
            .iter()
            .any(|&item| scc[item]);
        if !cyclic {
            return chain;
        }
        let heads: Vec<usize> = (0..program.blocks.len())
            .filter(|&index| {
                scc[index]
                    && program.blocks[index].preds.iter().any(|&predicate| {
                        reached[predicate] && allowed[predicate] && !scc[predicate]
                    })
            })
            .collect();
        chain.push(scc.clone());
        if heads.is_empty() || heads.contains(&number) || chain.len() > 16 {
            return chain;
        }
        allowed = scc;
        for head in heads {
            allowed[head] = false;
        }
    }
}

fn node_test(instruction: &Inst) -> bool {
    instruction.name().starts_with("image_bvh")
}

/// The walk a loop is, if it is one: E, X and W.
fn walk_of(program: &Program, reached: &[bool], scc: &[bool]) -> Option<(usize, usize, Vec<bool>)> {
    let entries: Vec<usize> = (0..program.blocks.len())
        .filter(|&index| {
            scc[index]
                && program.blocks[index]
                    .preds
                    .iter()
                    .any(|&predicate| reached[predicate] && !scc[predicate])
        })
        .collect();
    let [e] = entries[..] else { return None };
    let mut exits: Vec<usize> = (0..program.blocks.len())
        .filter(|&index| scc[index])
        .flat_map(|index| program.blocks[index].exit.successors())
        .filter(|&item| !scc[item])
        .collect();
    exits.sort_unstable();
    exits.dedup();
    // X is the block W, reached from E without passing it, leaves to and to no other: one of
    // the blocks the loop leaves to, or, where the loop leaves to several (the 32-bit form: its
    // ways out meet again), the first block every way out comes to. Of the blocks that do, the
    // one with the smallest W.
    let everything = vec![true; program.blocks.len()];
    let mut common = vec![true; program.blocks.len()];
    for &this_exit in &exits {
        let origin = reach(program, this_exit, &everything, false);
        common.iter_mut().zip(&origin).for_each(|(c, f)| *c &= *f);
    }
    let mut best: Option<(usize, usize, Vec<bool>)> = None;
    for index in (0..program.blocks.len()).filter(|&index| common[index] && !scc[index]) {
        let mut allowed = vec![true; program.blocks.len()];
        allowed[index] = false;
        let w = reach(program, e, &allowed, false);
        let one_exit = (0..program.blocks.len())
            .filter(|&this_index| w[this_index])
            .all(|this_index| {
                program.blocks[this_index]
                    .exit
                    .successors()
                    .iter()
                    .all(|&item| w[item] || item == index)
            });
        let one_entry = (0..program.blocks.len())
            .filter(|&this_index| w[this_index] && this_index != e)
            .all(|this_index| {
                program.blocks[this_index]
                    .preds
                    .iter()
                    .all(|&predicate| w[predicate] || !reached[predicate])
            });
        let reaches = (0..program.blocks.len())
            .filter(|&this_index| w[this_index])
            .any(|this_index| {
                program.blocks[this_index]
                    .exit
                    .successors()
                    .contains(&index)
            });
        let size = w.iter().filter(|&&item| item).count();
        if one_exit
            && one_entry
            && reaches
            && best.as_ref().is_none_or(|(_, _, previous)| {
                size < previous
                    .iter()
                    .filter(|&&this_previous| this_previous)
                    .count()
            })
        {
            best = Some((e, index, w));
        }
    }
    // A block that only branches on is not where the code after the walk begins: X is where it
    // goes (the 32-bit form leaves through an `s_branch` over the code of the lanes that did
    // not walk).
    best.map(|(e, mut x, w)| {
        let mut moved = false;
        for _ in 0..8 {
            let block = &program.blocks[x];
            let following = block.exit.successors();
            if following.len() == 1
                && following[0] != x
                && !scc[following[0]]
                && block
                    .insts
                    .iter()
                    .all(|instruction| instruction.name() == "s_branch")
            {
                x = following[0];
                moved = true;
            } else {
                break;
            }
        }
        if !moved {
            return (e, x, w);
        }
        let mut allowed = vec![true; program.blocks.len()];
        allowed[x] = false;
        let w = reach(program, e, &allowed, false);
        (e, x, w)
    })
}

/// The sites of `p`, by entry offset, and the node tests no walk was found for.
pub(super) fn find(program: &Program) -> (Vec<Found>, Vec<usize>) {
    let mut reached = vec![false; program.blocks.len()];
    for item in ir::reverse_postorder(&program.blocks) {
        reached[item] = true;
    }
    let tests: Vec<(usize, usize, bool)> = program
        .blocks
        .iter()
        .enumerate()
        .filter(|(index, _)| reached[*index])
        .flat_map(|(index, block)| {
            block
                .insts
                .iter()
                .filter(|instruction| node_test(instruction))
                .map(move |instruction| {
                    (
                        index,
                        instruction.machine.offset,
                        instruction.name() == "image_bvh64_intersect_ray",
                    )
                })
        })
        .collect();
    // The view loads, each with the values its descriptor reaches.
    let order = ir::reverse_postorder(&program.blocks);
    let mut views: Vec<(usize, HashSet<Value>)> = Vec::new();
    for block in &program.blocks {
        for inst in block
            .insts
            .iter()
            .filter(|instruction| instruction.name() == "s_load_dwordx4")
        {
            let mut hash_set: HashSet<Value> = inst.writes.iter().map(|write| write.1).collect();
            while order
                .iter()
                .fold(false, |c, &b| follow(&program.blocks[b], &mut hash_set) | c)
            {}
            views.push((inst.machine.offset, hash_set));
        }
    }
    let mut located: Vec<Found> = Vec::new();
    let mut lost: Vec<usize> = Vec::new();
    for &(item, displacement, wide) in &tests {
        if located.iter().any(|this_located| {
            this_located.test == displacement || this_located.bottom == Some(displacement)
        }) {
            continue;
        }
        let expected = if wide { 1 } else { 2 };
        // (the innermost loop that is such a walk: a program may loop over its rays around it)
        let site = loops_around(program, &reached, item)
            .into_iter()
            .filter_map(|scc| {
                let (e, x, w) = walk_of(program, &reached, &scc)?;
                let mut inside: Vec<usize> = (0..program.blocks.len())
                    .filter(|&index| w[index])
                    .flat_map(|index| program.blocks[index].insts.iter())
                    .filter(|this_item| node_test(this_item))
                    .map(|this_item| this_item.machine.offset)
                    .collect();
                inside.sort_unstable();
                inside.dedup();
                (inside.len() == expected && inside.contains(&displacement))
                    .then_some((e, x, inside))
            })
            .last();
        let Some((e, x, inside)) = site else {
            if env::var_os("VELO_SITES_DERIVE_WHY").is_some() {
                for (index, scc) in loops_around(program, &reached, item).iter().enumerate() {
                    let blocks: Vec<usize> = (0..program.blocks.len())
                        .filter(|&this_index| scc[this_index])
                        .collect();
                    let entries: Vec<String> = blocks
                        .iter()
                        .filter(|&&this_block| {
                            program.blocks[this_block]
                                .preds
                                .iter()
                                .any(|&predicate| reached[predicate] && !scc[predicate])
                        })
                        .map(|&this_block| format!("{:#x}", program.blocks[this_block].offset))
                        .collect();
                    let mut exits: Vec<String> = blocks
                        .iter()
                        .flat_map(|&this_block| program.blocks[this_block].exit.successors())
                        .filter(|&this_item| !scc[this_item])
                        .map(|this_item| format!("{:#x}", program.blocks[this_item].offset))
                        .collect();
                    exits.sort();
                    exits.dedup();
                    let tests: Vec<String> = blocks
                        .iter()
                        .flat_map(|&this_block| program.blocks[this_block].insts.iter())
                        .filter(|this_item| node_test(this_item))
                        .map(|this_item| format!("{:#x}", this_item.machine.offset))
                        .collect();
                    eprintln!(
                        "RT-DERIVE-WHY test {displacement:#x} loop {index}: {} blocks, entries {entries:?}, exits {exits:?}, tests {tests:?}, walk {}",
                        blocks.len(),
                        walk_of(program, &reached, scc).is_some()
                    );
                }
            }
            lost.push(displacement);
            continue;
        };
        // The top level's test is the one whose nodes come from a view (the 32-bit form); the
        // 64-bit form has one.
        let feeds = |test: &Inst, hash_set: &HashSet<Value>| match &test.fields {
            Fields::Image {
                addr: address,
                rsrc,
                ..
            } if wide => {
                let _ = rsrc;
                address.iter().flat_map(regs_of).take(2).any(|this_item| {
                    test.read(this_item)
                        .is_some_and(|this_test| hash_set.contains(&this_test))
                })
            }
            Fields::Image { rsrc, .. } => regs_of(rsrc).first().is_some_and(|&this_value| {
                test.read(this_value)
                    .is_some_and(|this_test| hash_set.contains(&this_test))
            }),
            _ => false,
        };
        let top = inside[0];
        let Some((_, test)) = inst_at(program, top) else {
            continue;
        };
        let Fields::Image { addr: address, .. } = &test.fields else {
            continue;
        };
        let registers: Vec<u8> = address
            .iter()
            .flat_map(regs_of)
            .filter_map(|this_item| match this_item {
                Reg::V(v) => Some(v),
                _ => None,
            })
            .collect();
        let skip = if wide { 2 } else { 1 };
        let Some(ray) = registers
            .get(skip..skip + 7)
            .and_then(|register| <[u8; 7]>::try_from(register).ok())
        else {
            lost.push(displacement);
            continue;
        };
        let visited: Vec<usize> = views
            .iter()
            .filter(|(_, origin)| feeds(test, origin))
            .map(|(o, _)| *o)
            .collect();
        let record = program.blocks[e].offset;
        let resource_view = visited
            .iter()
            .copied()
            .filter(|&this_visited| this_visited < record)
            .max()
            .or_else(|| visited.iter().copied().min());
        let mut allowed = vec![true; program.blocks.len()];
        allowed[x] = false;
        let walk = reach(program, e, &allowed, false);
        located.push(Found {
            entry: record,
            exit: program.blocks[x].offset,
            test: top,
            bottom: inside.get(1).copied(),
            ray,
            views: visited,
            view: resource_view,
            roots: Vec::new(),
            root_views: Vec::new(),
            walk,
        });
    }
    located.sort_by_key(|this_located| this_located.entry);
    // The root loads: outside every walk, a scalar or global dword load whose address comes from a
    // view's descriptor, followed outside the walks.
    let in_walk: Vec<bool> = (0..program.blocks.len())
        .map(|index| located.iter().any(|this_located| this_located.walk[index]))
        .collect();
    let inside = |number: usize| in_walk[number];
    let mut loads: Vec<(usize, usize)> = Vec::new();
    for (resource_view, _) in &views {
        // (any view a site's test is fed from: the one loaded nearest before a walk is not
        // always its own)
        if !located
            .iter()
            .any(|this_located| this_located.views.contains(resource_view))
        {
            continue;
        }
        let Some((_, load)) = inst_at(program, *resource_view) else {
            continue;
        };
        let mut hash_set: HashSet<Value> = load.writes.iter().map(|write| write.1).collect();
        while order
            .iter()
            .filter(|&&this_order| !inside(this_order))
            .fold(false, |c, &b| follow(&program.blocks[b], &mut hash_set) | c)
        {}
        for (index, block) in program
            .blocks
            .iter()
            .enumerate()
            .filter(|(index, _)| reached[*index] && !inside(*index))
        {
            let _ = index;
            for inst in &block.insts {
                if matches!(inst.name(), "global_load_dword" | "s_load_dword")
                    && inst.reads.iter().any(|(_, v)| hash_set.contains(v))
                {
                    loads.push((*resource_view, inst.machine.offset));
                }
            }
        }
    }
    loads.sort_unstable();
    loads.dedup();
    // A root load is a site's when the pointer it loads reaches the site's walk (it is where the
    // walk starts); the site's view is then that load's. (A root is loaded once and may serve
    // sites far below it.)
    for (resource_view, displacement) in loads {
        let Some((_, load)) = inst_at(program, displacement) else {
            continue;
        };
        // The pointer itself, through joins and copies outside the walks (not what is worked out
        // from it: the program's own loops would carry that into every walk).
        let mut hash_set: HashSet<Value> = load.writes.iter().map(|write| write.1).collect();
        loop {
            let mut grew = false;
            for &item in order.iter().filter(|&&this_order| !inside(this_order)) {
                for ph in &program.blocks[item].phis {
                    if !hash_set.contains(&ph.value)
                        && ph.args.iter().any(|argument| hash_set.contains(argument))
                    {
                        grew |= hash_set.insert(ph.value);
                    }
                }
                for instruction in &program.blocks[item].insts {
                    if instruction.name().ends_with("_mov_b32")
                        && instruction.reads.iter().any(|(_, v)| hash_set.contains(v))
                    {
                        for write in &instruction.writes {
                            grew |= hash_set.insert(write.1);
                        }
                    }
                }
            }
            if !grew {
                break;
            }
        }
        for item in located
            .iter_mut()
            .filter(|this_located| this_located.views.contains(&resource_view))
        {
            let read = (0..program.blocks.len())
                .filter(|&index| item.walk[index])
                .any(|index| {
                    program.blocks[index]
                        .phis
                        .iter()
                        .any(|ph| ph.args.iter().any(|argument| hash_set.contains(argument)))
                        || program.blocks[index].insts.iter().any(|instruction| {
                            instruction.reads.iter().any(|(_, v)| hash_set.contains(v))
                        })
                });
            if read {
                item.root_views.push((resource_view, displacement));
                item.roots.push(displacement);
                if item.roots.len() == 1 {
                    item.view = Some(resource_view);
                }
            }
        }
    }
    for item in &mut located {
        item.roots.sort_unstable();
        item.roots.dedup();
    }
    (located, lost)
}

/// `VELO_SITES_DERIVE_DUMP=<hash>`: the code of each walk of that program, of the 0x180 bytes
/// before its entry and of the 0x140 from its exit on, with where each block goes, a line an instruction, for reading the forms the next stages look for.
pub(super) fn dump(digest: u64, program: &Program) {
    static WHICH: OnceLock<Vec<u64>> = OnceLock::new();
    let which = WHICH.get_or_init(|| {
        env::var("VELO_SITES_DERIVE_DUMP")
            .unwrap_or_default()
            .split(',')
            .filter_map(|item| u64::from_str_radix(item.trim(), 16).ok())
            .collect()
    });
    if !which.contains(&digest) {
        return;
    }
    let (located, _) = find(program);
    for (index, f) in located.iter().enumerate() {
        let mut lines: Vec<(usize, String)> = Vec::new();
        for (this_index, block) in program.blocks.iter().enumerate() {
            let earlier = block.offset < f.entry && block.offset + 0x180 >= f.entry;
            // (and the 0x140 bytes from X on: what the code after the walk does first)
            // (`VELO_SITES_DERIVE_DUMP_AFTER=<hex>`: that many bytes from X on instead)
            static AFTER: OnceLock<usize> = OnceLock::new();
            let span = *AFTER.get_or_init(|| {
                env::var("VELO_SITES_DERIVE_DUMP_AFTER")
                    .ok()
                    .and_then(|value| {
                        usize::from_str_radix(value.trim().trim_start_matches("0x"), 16).ok()
                    })
                    .unwrap_or(0x140)
            });
            let later = block.offset >= f.exit && block.offset < f.exit + span;
            if !(f.walk[this_index] || earlier || later) {
                continue;
            }
            let mark = if f.walk[this_index] {
                'W'
            } else if later {
                'X'
            } else {
                '-'
            };
            for instruction in &block.insts {
                lines.push((
                    instruction.machine.offset,
                    format!(
                        "{mark} b{this_index} {:#07x} {}",
                        instruction.machine.offset,
                        instruction.machine.text(program.wave64)
                    ),
                ));
            }
            // (where the block goes)
            let finish = block
                .insts
                .last()
                .map_or(block.offset, |instruction| instruction.machine.offset)
                + 1;
            let texts: Vec<String> = block
                .exit
                .successors()
                .iter()
                .map(|&item| format!("b{item}@{:#x}", program.blocks[item].offset))
                .collect();
            lines.push((
                finish,
                format!("{mark} b{this_index}   -> {}", texts.join(", ")),
            ));
        }
        lines.sort();
        lines.dedup();
        for (_, text_line) in lines {
            eprintln!("RT-DUMP {digest:016x} site {index}: {text_line}");
        }
    }
}

/// What a walk's code says of the query: its flags, its instance mask and its t min, each `None`
/// where the code has not the form read here; and the forms seen, as text, for the log.
///
/// The forms (the console compiler's inlined traversal, its constants folded):
/// - the instance mask: in the block the walk enters for an instance node (after
///   `v_cmpx_eq_u32 exec, 6, kind` and its branch), an AND of instance +48 with a literal of the
///   top byte alone (the mask), or a shift right by 24 + n (the one bit n); neither: every
///   instance (0xff);
/// - the face cull: the constant the winding product is multiplied by (`v_mul_i32_i24 d, C, d`):
///   0 none, 1 back faces, -1 front faces;
/// - opacity: what is OR'd to the two winding bits (`v_and_or_b32 d, d, 3, Z`, or an AND with 3
///   then an OR): 8 force non-opaque, 4 force opaque, a register the instance's own; and whether
///   the triangle path tests the opaque bit at all (`v_and_or_b32 d, x, 1, y` then
///   `v_cmpx_ne_u32 exec, 1, d`): without the test every triangle commits, which is force opaque;
/// - first hit: in the block that compares the candidate's t with the ray's t max, the walk's
///   action is set to 0 where the triangle is taken (`v_cndmask_b32 a, 0, 3, taken`);
/// - t min: the other compare of that t in the block: with 0, or with a register.
pub(super) struct Query {
    pub flags: Option<u32>,
    pub mask: Option<u32>,
    /// The register and the compare's offset; `None` in a `Some`: the constant 0.
    pub tmin: Option<Option<(u8, usize)>>,
    /// The register that holds flags per lane ([`super::Site::lane_flags`]).
    pub lane_flags: Option<u8>,
    pub seen: String,
}

fn query(program: &Program, found: &Found) -> Query {
    let operations = |this_text: &str| -> Vec<String> {
        this_text.split_once(' ').map_or_else(Vec::new, |(_, o)| {
            o.split(", ")
                .map(|item| item.split(' ').next().unwrap_or("").to_string())
                .collect()
        })
    };
    let name_of = |this_text: &str| this_text.split(' ').next().unwrap_or("").to_string();
    let blocks: Vec<usize> = (0..program.blocks.len())
        .filter(|&index| found.walk[index])
        .collect();
    let contents = |this_number: usize| -> Vec<(usize, String)> {
        program.blocks[this_number]
            .insts
            .iter()
            .map(|instruction| {
                (
                    instruction.machine.offset,
                    instruction.machine.text(program.wave64),
                )
            })
            .collect()
    };
    let tmax = format!("v{}", found.ray[0]);
    let (mut masks, mut culls, mut opq, mut first, mut tmins) = (
        Vec::<(u32, usize)>::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let (mut bit_registers, mut bit_tests, mut literal_masks) = (
        Vec::<String>::new(),
        Vec::<String>::new(),
        Vec::<(u32, usize)>::new(),
    );
    let mut seen_blocks: HashSet<usize> = HashSet::default();
    for &this_block in &blocks {
        // A block and its copies share their code: read each offset once.
        if !seen_blocks.insert(program.blocks[this_block].offset) {
            continue;
        }
        let lines = contents(this_block);
        // The instance block: entered where the node's kind is 6.
        if let [.., (_, c), (o, br)] = &lines[..]
            && c.starts_with("v_cmpx_eq_u32 exec_lo, 6, ")
            && br.starts_with("s_cbranch_execz")
        {
            let following = program.blocks[this_block]
                .exit
                .successors()
                .into_iter()
                .filter(|&item| program.blocks[item].offset > *o)
                .min_by_key(|&item| program.blocks[item].offset);
            if let Some(this_following) = following {
                let mut found_mask = None;
                for (o, t) in contents(this_following) {
                    let operations_result = operations(&t);
                    if found_mask.is_none()
                        && matches!(name_of(&t).as_str(), "v_lshrrev_b32" | "s_lshr_b32")
                        && operations_result.len() == 3
                        && let Some(this_map) = operations_result
                            .iter()
                            .skip(1)
                            .find_map(|item| item.parse::<u32>().ok())
                        && (24..32).contains(&this_map)
                    {
                        found_mask = Some((1 << (this_map - 24), o));
                    }
                }
                if let Some(this_found_mask) = found_mask {
                    masks.push(this_found_mask);
                }
            }
        }
        for (index, (o, t)) in lines.iter().enumerate() {
            let (name, a) = (name_of(t), operations(t));
            if name == "v_mul_i32_i24" && a.len() == 3 && matches!(a[1].as_str(), "0" | "1" | "-1")
            {
                culls.push((a[1].clone(), *o));
            }
            if name == "v_and_or_b32" && a.len() == 4 && a[2] == "3" {
                opq.push((a[3].clone(), *o));
            }
            if name == "v_and_b32" && a.len() == 3 && a[1] == "3" && a[0] == a[2] {
                // The OR may stand a few instructions on.
                for (o2, t2) in lines.iter().skip(index + 1).take(4) {
                    let b2 = operations(t2);
                    if t2.starts_with("v_or_b32") && b2.len() == 3 && b2[0] == a[0] && b2[2] == a[0]
                    {
                        opq.push((b2[1].clone(), *o2));
                        break;
                    }
                }
            }
            if name == "v_and_or_b32" && a.len() == 4 && a[2] == "1" {
                bit_registers.push(a[0].clone());
            }
            if name == "v_cmpx_ne_u32" && a.len() == 3 && a[1] == "1" {
                bit_tests.push(a[2].clone());
            }
            // An AND with a literal of the top byte alone, anywhere in the walk (the 32-bit form
            // tests the mask in scalar code, outside the instance block of the 64-bit form).
            if matches!(name.as_str(), "v_and_b32" | "s_and_b32") {
                for item in &a {
                    if let Some(h) = item
                        .strip_prefix("lit(0x")
                        .and_then(|value| value.strip_suffix(')'))
                        .and_then(|value| u32::from_str_radix(value, 16).ok())
                        && h & 0x00ff_ffff == 0
                        && h != 0
                    {
                        literal_masks.push((h >> 24, *o));
                    }
                }
            }
        }
        // The block that compares a candidate's t with t max.
        let t_register = lines.iter().find_map(|(_, t)| {
            let (name, a) = (name_of(t), operations(t));
            (name.starts_with("v_cmp")
                && name.ends_with("_f32")
                && a.len() == 3
                && (a[1] == tmax || a[2] == tmax))
                .then(|| {
                    if a[1] == tmax {
                        a[2].clone()
                    } else {
                        a[1].clone()
                    }
                })
        });
        if let Some(t_register) = t_register {
            let mut action = None;
            for (o, t) in &lines {
                let (name, a) = (name_of(t), operations(t));
                // The 64-bit form: the action 0 where the triangle is taken, in this block.
                if name == "v_cndmask_b32"
                    && a.len() == 4
                    && ((a[1] == "0" && a[2] == "3") || (a[1] == "3" && a[2] == "0"))
                {
                    first.push(*o);
                }
                if name == "v_mov_b32" && a.len() == 2 && a[1] == "3" {
                    action = Some(a[0].clone());
                }
                if matches!(name.as_str(), "v_cmp_gt_f32" | "v_cmp_le_f32")
                    && a.len() == 3
                    && a[2] == t_register
                    && a[1] != tmax
                {
                    tmins.push((a[1].clone(), *o));
                }
                if matches!(name.as_str(), "v_cmp_ge_f32" | "v_cmp_lt_f32")
                    && a.len() == 3
                    && a[1] == t_register
                    && a[2] != tmax
                {
                    tmins.push((a[2].clone(), *o));
                }
            }
            // The 32-bit form: the action is 3 in this block and 0 in the block the taken
            // triangles go on to (the next in the code).
            if let (Some(action), Some((latest, _))) = (action, lines.last()) {
                let following = program.blocks[this_block]
                    .exit
                    .successors()
                    .into_iter()
                    .filter(|&item| program.blocks[item].offset > *latest)
                    .min_by_key(|&item| program.blocks[item].offset);
                if let Some(this_following) = following {
                    for (o, t) in contents(this_following) {
                        if t == format!("v_mov_b32 {action}, 0") {
                            first.push(o);
                        }
                    }
                }
            }
        }
    }
    let single = |v: &[(String, usize)]| -> Option<String> {
        let mut texts: Vec<&String> = v.iter().map(|item| &item.0).collect();
        texts.sort();
        texts.dedup();
        (texts.len() == 1).then(|| texts[0].clone())
    };
    let tests = bit_tests
        .iter()
        .filter(|bit_test| bit_registers.contains(bit_test))
        .count();
    // The 32-bit form tests the mask in scalar code after the top level's node test: the first of
    // an AND with a top-byte literal, a sign test of instance +48 (bit 31: 0x80), a test of one
    // bit from 24 up.
    // The 64-bit form's threshold test: `v_cmp_lt_u32 m, lit(K), w` (or `gt` the other way round), K
    // low ones from bit 24 up, w the instance's +48 as loaded (`v_or_b32 a, 48, a`, then the load
    // through a): the instance is taken where a mask bit above K's is set.
    for &this_block in &blocks {
        let tb = contents(this_block);
        for (index, (o, t)) in tb.iter().enumerate() {
            let (name, a) = (name_of(t), operations(t));
            if !matches!(name.as_str(), "v_cmp_lt_u32" | "v_cmp_gt_u32") || a.len() != 3 {
                continue;
            }
            let (lit, data_word) = if name == "v_cmp_lt_u32" {
                (&a[1], &a[2])
            } else {
                (&a[2], &a[1])
            };
            let Some(kv) = lit
                .strip_prefix("lit(0x")
                .and_then(|value| value.strip_suffix(')'))
                .and_then(|value| u32::from_str_radix(value, 16).ok())
            else {
                continue;
            };
            if kv < 0x00ff_ffff || !kv.wrapping_add(1).is_power_of_two() {
                continue;
            }
            // (the word's load, in the walk: through an address +48 was OR'd into)
            let wn = data_word.trim_start_matches('v');
            let loaded = blocks.iter().any(|&lb| {
                let lt = contents(lb);
                lt.iter().enumerate().any(|(this_index, (_, u))| {
                    let la = operations(u);
                    name_of(u).starts_with("global_load_dword")
                        && la.first().is_some_and(|value| {
                            value == data_word || value.starts_with(&format!("v[{wn}:"))
                        })
                        && la.get(1).is_some_and(|ad| {
                            let an = ad
                                .trim_start_matches("v[")
                                .split(':')
                                .next()
                                .unwrap_or("")
                                .to_string();
                            lt[..this_index].iter().rev().take(6).any(|(_, v)| {
                                name_of(v) == "v_or_b32"
                                    && operations(v)
                                        == vec![
                                            format!("v{an}"),
                                            "48".to_string(),
                                            format!("v{an}"),
                                        ]
                            })
                        })
                })
            });
            let _ = index;
            if loaded {
                literal_masks.push((!(kv >> 24) & 0xff, *o));
            }
        }
    }
    // The mask the program picks at run time, in a scalar: `s_lshl_b32 t, sM, 24`, then
    // `v_and_b32 d, t, w` (w the instance's +48) and a compare of d with 0: the mask is sM's value
    // (`MASK_SGPR | M`), where the walk does not write sM.
    for &this_block in &blocks {
        let tb = contents(this_block);
        for (index, (o, t)) in tb.iter().enumerate() {
            let operations_result = operations(t);
            if name_of(t) != "s_lshl_b32"
                || operations_result.len() != 3
                || operations_result[2] != "24"
            {
                continue;
            }
            let Some(m) = operations_result[1]
                .strip_prefix('s')
                .and_then(|value| value.parse::<u8>().ok())
            else {
                continue;
            };
            // (the 32-bit form tests it in scalars: `s_and_b32 d, t, w`)
            let consumed = tb.iter().skip(index + 1).take(6).any(|(_, u)| {
                matches!(name_of(u).as_str(), "v_and_b32" | "s_and_b32")
                    && operations(u)
                        .iter()
                        .skip(1)
                        .any(|item| *item == operations_result[0])
            });
            let stored = blocks.iter().any(|&wb| {
                program.blocks[wb]
                    .insts
                    .iter()
                    .any(|instruction| instruction.write(Reg::S(m)).is_some())
            });
            if consumed && !stored {
                literal_masks.push((MASK_SGPR | u32::from(m), *o));
            }
        }
    }
    let mut scalar_mask = None;
    let mut seen_word: Vec<String> = Vec::new();
    if found.bottom.is_some() {
        let mut everything: Vec<(usize, String)> = blocks
            .iter()
            .flat_map(|&this_block| contents(this_block))
            .filter(|(o, _)| *o > found.test)
            .collect();
        everything.sort();
        everything.dedup();
        // The word tested is instance +48 as the walk loads it: the address is made by
        // `s_or_b32 a, base, 48`, the load through `a` gives the word's register, and the test is
        // the first on that register before it is written again. No test: every instance.
        // (The address may pass through a register of the wave on its way: `v_mov_b32 v, a`, a
        // select that keeps one of two addresses, `v_readfirstlane_b32 s, v`.)
        let mut address: Option<String> = None;
        let mut carried: Vec<String> = Vec::new();
        let mut data_word: Option<String> = None;
        for (index, (o, t)) in everything.iter().enumerate() {
            let (o, t) = (*o, t.clone());
            let (name, a) = (name_of(&t), operations(&t));
            if data_word.is_none() {
                if name == "s_or_b32" && a.len() == 3 && a[2] == "48" {
                    address = Some(a[0].clone());
                    carried.clear();
                } else if address
                    .as_ref()
                    .is_some_and(|ad| name == "v_mov_b32" && a.len() == 2 && a[1] == *ad)
                {
                    carried.push(a[0].clone());
                } else if name == "v_readfirstlane_b32" && a.len() == 2 && carried.contains(&a[1]) {
                    address = Some(a[0].clone());
                } else if a.first().is_some_and(|value| carried.contains(value))
                    && !(name == "v_cndmask_b32" && a[1..].contains(&a[0]))
                {
                    carried.retain(|this_carried| *this_carried != a[0]);
                } else if let Some(ad) = &address
                    && name.starts_with("s_load_dword")
                    && a.len() >= 2
                    && (a[1] == *ad
                        || a[1].starts_with(&format!("s[{}:", ad.trim_start_matches('s'))))
                {
                    data_word = Some(
                        a[0].strip_prefix("s[")
                            .and_then(|value| value.split(':').next())
                            .map_or_else(|| a[0].clone(), |value| format!("s{value}")),
                    );
                }
                continue;
            }
            let w = data_word.clone().unwrap_or_default();
            let reads = a
                .iter()
                .skip(
                    if name.starts_with("s_cmp") || name.starts_with("s_bitcmp") {
                        0
                    } else {
                        1
                    },
                )
                .any(|item| *item == w);
            if reads {
                let literal = a.iter().find_map(|item| {
                    item.strip_prefix("lit(0x")
                        .and_then(|value| value.strip_suffix(')'))
                        .and_then(|value| u32::from_str_radix(value, 16).ok())
                });
                let number = a.last().and_then(|x| x.parse::<u32>().ok());
                let located = match name.as_str() {
                    "s_and_b32" => literal
                        .filter(|this_literal| {
                            this_literal & 0x00ff_ffff == 0 && *this_literal != 0
                        })
                        .map(|this_literal| this_literal >> 24),
                    "s_cmp_lt_i32" | "s_cmp_ge_i32" | "s_cmp_gt_i32" | "s_cmp_le_i32"
                        if a.len() == 2 && matches!(a[1].as_str(), "0" | "-1") =>
                    {
                        Some(0x80)
                    }
                    "s_bitcmp1_b32" | "s_bitcmp0_b32" => number
                        .filter(|this_number| (24..32).contains(this_number))
                        .map(|this_number| 1 << (this_number - 24)),
                    // The word against a threshold of low ones (`s_cmp_lt_u32 K, w`, K made just
                    // before by `s_brev_b32 k, C` or a literal move): past it where a mask bit above
                    // K's is set.
                    "s_cmp_lt_u32" | "s_cmp_gt_u32" if a.len() == 2 => {
                        let another = if a[0] == w { &a[1] } else { &a[0] };
                        let created = everything[..index]
                            .iter()
                            .rev()
                            .map(|(_, u)| (name_of(u), operations(u)))
                            .find(|(_, second)| second.first() == Some(another));
                        let k_value = created.and_then(|(n2, second)| {
                            let lit = second.get(1).and_then(|x| {
                                x.strip_prefix("lit(0x")
                                    .and_then(|value| value.strip_suffix(')'))
                                    .and_then(|value| u32::from_str_radix(value, 16).ok())
                                    .or_else(|| x.parse::<i32>().ok().map(|item| item as u32))
                            });
                            match n2.as_str() {
                                "s_brev_b32" => lit.map(u32::reverse_bits),
                                "s_mov_b32" => lit,
                                _ => None,
                            }
                        });
                        // (or K the compare's own literal)
                        let k_value = k_value.or(literal);
                        k_value
                            .filter(|this_k_value| {
                                *this_k_value >= 0x00ff_ffff
                                    && (this_k_value.wrapping_add(1)).is_power_of_two()
                            })
                            .map(|this_k_value| !(this_k_value >> 24) & 0xff)
                    }
                    // A field of one bit: the literal is the width in the high half, the place in the low.
                    "s_bfe_u32" => literal
                        .filter(|this_literal| {
                            this_literal >> 16 == 1 && (24..32).contains(&(this_literal & 0xffff))
                        })
                        .map(|this_literal| 1 << ((this_literal & 0xffff) - 24)),
                    // A shift right by 24 + n: the one bit n where the next use of the result takes
                    // its lowest bit (`s_and_b32 x, d, 1`), else every bit from n up.
                    "s_lshr_b32" if a.len() == 3 && a[1] == w => number
                        .filter(|this_number| (24..32).contains(this_number))
                        .map(|this_number| {
                            let d = &a[0];
                            let following = everything
                                .iter()
                                .skip(index + 1)
                                .map(|(_, u)| (name_of(u), operations(u)))
                                .find(|(_, second)| {
                                    second.iter().skip(1).any(|item| item == d)
                                        || (second.len() == 2 && second[0] == *d)
                                });
                            let one_bit = following.is_some_and(|(n2, second)| {
                                n2 == "s_and_b32"
                                    && second.len() == 3
                                    && second.iter().skip(1).any(|item| item == "1")
                            });
                            if one_bit {
                                1 << (this_number - 24)
                            } else {
                                (0xffu32 << (this_number - 24)) & 0xff
                            }
                        }),
                    _ => None,
                };
                if let Some(this_located) = located {
                    scalar_mask = Some((this_located, o));
                    break;
                }
                seen_word.push(format!("{t}@{o:#x}"));
            }
            if !name.starts_with("s_cmp")
                && !name.starts_with("s_bitcmp")
                && a.first().is_some_and(|value| *value == w)
            {
                break;
            }
        }
        // Where the word's load has another form (four dwords through an address made
        // elsewhere): one bit of a word the walk loads in scalars, shifted down and compared with
        // 1 (`s_lshr_b32 d, w, 24 + n`, `s_and_b32 d, 1, d`, `s_cmp_eq_u32 d, 1`): the mask's bit n.
        if scalar_mask.is_none() && data_word.is_none() {
            let loaded = |w: &str| {
                let call_result = w.trim_start_matches('s');
                everything.iter().any(|(_, t)| {
                    name_of(t).starts_with("s_load_dword")
                        && operations(t).first().is_some_and(|value| {
                            value == w || value.starts_with(&format!("s[{call_result}:"))
                        })
                })
            };
            let mut bit_pattern: Vec<(u32, usize)> = Vec::new();
            for (index, (o, t)) in everything.iter().enumerate() {
                let operations_result = operations(t);
                if name_of(t) != "s_lshr_b32"
                    || operations_result.len() != 3
                    || !loaded(&operations_result[1])
                {
                    continue;
                }
                let Some(n) = operations_result[2]
                    .parse::<u32>()
                    .ok()
                    .filter(|item| (24..32).contains(item))
                else {
                    continue;
                };
                let and = everything.get(index + 1).is_some_and(|(_, u)| {
                    name_of(u) == "s_and_b32"
                        && operations(u).first() == Some(&operations_result[0])
                        && operations(u).iter().skip(1).any(|item| item == "1")
                });
                let cmp = everything.get(index + 2).is_some_and(|(_, u)| {
                    name_of(u) == "s_cmp_eq_u32"
                        && operations(u) == vec![operations_result[0].clone(), "1".to_string()]
                });
                if and && cmp {
                    bit_pattern.push((1 << (n - 24), *o));
                }
            }
            if let [single] = bit_pattern[..] {
                scalar_mask = Some(single);
            }
        }
        if scalar_mask.is_none() && data_word.is_some() && seen_word.is_empty() {
            scalar_mask = Some((0xff, 0));
        }
    }
    let picked: Vec<(u32, usize)> = literal_masks
        .iter()
        .copied()
        .filter(|literal_mask| literal_mask.0 & MASK_SGPR != 0)
        .collect();
    if !picked.is_empty() {
        masks = picked;
    } else if let Some(this_scalar_mask) = scalar_mask {
        masks = vec![this_scalar_mask];
    } else if found.bottom.is_some() && !seen_word.is_empty() {
        // The word is read in a form not known here: not read.
        masks.clear();
    } else if !literal_masks.is_empty() {
        masks = literal_masks;
    } else if masks.is_empty() {
        masks.push((0xff, 0));
    }
    let cull = single(&culls).and_then(|value| match value.as_str() {
        "0" => Some(0),
        "1" => Some(CULL_BACK_FACING_TRIANGLES),
        "-1" => Some(CULL_FRONT_FACING_TRIANGLES),
        _ => None,
    });
    // The opaque bit compared for being set (`v_cmp_eq_u32 m, 1, bit`, the lanes it holds in go on
    // to the triangle's compares): a candidate that is not opaque is passed over, CULL_NON_OPAQUE.
    let only_opaque = blocks.iter().any(|&this_block| {
        contents(this_block).iter().any(|(_, t)| {
            let operations_result = operations(t);
            name_of(t) == "v_cmp_eq_u32"
                && operations_result.len() == 3
                && operations_result[1] == "1"
                && bit_registers.contains(&operations_result[2])
        })
    });
    let opacity = single(&opq).map(|item| match item.as_str() {
        "8" => FORCE_NON_OPAQUE,
        "4" => FORCE_OPAQUE,
        _ if tests == 0 && only_opaque => CULL_NON_OPAQUE,
        _ if tests == 0 => FORCE_OPAQUE,
        _ => 0,
    });
    let mut flag_bits = cull.zip(opacity).map(|(c, o)| {
        c | o
            | if first.is_empty() {
                0
            } else {
                ACCEPT_FIRST_HIT_AND_END_SEARCH
            }
    });
    // Flags per lane: the walk takes its cull from bits 4-5 of a register it does not write
    // (`v_bfe_i32 d, R, 4, 2`: 0, 1 or -1, D3D's cull flags as they lie), made before the walk as
    // `v_or_b32 R, lit(K), x`: K the flags every lane has, R the lane's.
    let mut lane_flags = None;
    for &this_block in &blocks {
        for (_, t) in contents(this_block) {
            let operations_result = operations(&t);
            if name_of(&t) == "v_bfe_i32"
                && operations_result.len() == 4
                && operations_result[2] == "4"
                && operations_result[3] == "2"
            {
                lane_flags = operations_result[1]
                    .strip_prefix('v')
                    .and_then(|value| value.parse::<u8>().ok());
            }
        }
    }
    if let Some(this_lane_flags) = lane_flags {
        let register = format!("v{this_lane_flags}");
        let stored = blocks.iter().any(|&this_block| {
            program.blocks[this_block]
                .insts
                .iter()
                .any(|instruction| instruction.write(Reg::V(this_lane_flags)).is_some())
        });
        let mut created: Option<(usize, u32)> = None;
        for (index, block) in program
            .blocks
            .iter()
            .enumerate()
            .filter(|(index, _)| !found.walk[*index])
        {
            if block.offset >= found.entry {
                continue;
            }
            for (o, t) in contents(index) {
                let operations_result = operations(&t);
                if name_of(&t) == "v_or_b32"
                    && operations_result.len() == 3
                    && operations_result[0] == register
                {
                    let this_map = operations_result[1..].iter().find_map(|item| {
                        item.strip_prefix("lit(0x").and_then(|value| {
                            u32::from_str_radix(value.trim_end_matches(')'), 16).ok()
                        })
                    });
                    if let Some(this_this_map) = this_map
                        && created.is_none_or(|this_created| o > this_created.0)
                    {
                        // The other operand a select of two numbers: the bits both carry are
                        // every lane's too.
                        let x = operations_result[1..]
                            .iter()
                            .find(|item| item.starts_with('v'));
                        let both = x
                            .and_then(|x| {
                                contents(index)
                                    .into_iter()
                                    .filter(|(o2, _)| *o2 < o)
                                    .map(|(_, t)| (name_of(&t), operations(&t)))
                                    .filter(|(n, second)| {
                                        n == "v_cndmask_b32" && second.len() == 4 && second[0] == *x
                                    })
                                    .last()
                            })
                            .and_then(|(_, second)| {
                                let num = |x: &String| {
                                    x.strip_prefix("lit(0x")
                                        .and_then(|value| {
                                            u32::from_str_radix(value.trim_end_matches(')'), 16)
                                                .ok()
                                        })
                                        .or_else(|| x.parse::<u32>().ok())
                                };
                                Some(num(&second[1])? & num(&second[2])?)
                            });
                        created = Some((o, this_this_map | both.unwrap_or(0)));
                    }
                }
            }
        }
        match created {
            Some((_, k)) if !stored => flag_bits = Some(k),
            _ => {
                lane_flags = None;
            }
        }
    }
    let mut millis: Vec<u32> = masks.iter().map(|this_mask| this_mask.0).collect();
    millis.sort_unstable();
    millis.dedup();
    let bit_mask = (millis.len() == 1).then(|| millis[0]);
    let tmin = single(&tmins).and_then(|value| match value.as_str() {
        "0" => Some(None),
        r => r
            .strip_prefix('v')
            .and_then(|this_value| this_value.parse::<u8>().ok())
            .map(|item| Some((item, tmins[0].1))),
    });
    let masks_note = if seen_word.is_empty() {
        String::new()
    } else {
        format!(" (instance +48 read by {seen_word:?})")
    };
    let visited = format!(
        "masks {masks:x?}{masks_note} culls {culls:x?} opacity {opq:x?} opaque tests {tests} first-hit {first:x?} t min {tmins:x?}"
    );
    Query {
        flags: flag_bits,
        mask: bit_mask,
        tmin,
        lane_flags,
        seen: visited,
    }
}

/// A site's commit as the walk's code shows it (the 64-bit form): the candidate body, where it has
/// one, and the registers a commit copies the candidate into, each with what it then holds.
///
/// The forms: the block that takes a triangle (the t block: `v_rcp_f32 r, den`, the candidate's t
/// `v_mul_legacy_f32 t, r, x`, its compares with t min and t max) either commits there
/// (`v_cndmask_b32 c, s, c, rejected`: the committed register `c` takes `s`), or goes on to a set-up
/// block that works out the candidate's barycentrics (`v_mul_legacy_f32 d, r, x`, twice: J, then
/// I), its hit kind (`v_mov_b32 k, 0xfe`, 0xff by the sign), copies its triangle and instance
/// pointers, and tests the opaque bit (`v_and_or_b32 d, x, 1, y`, `v_cmpx_ne_u32 exec, 1, d`, a
/// branch): the body starts after that branch (C) and ends at the test of its decision
/// (`v_cmp_eq_u32 vcc, -1, decision`: J), after which each `v_cndmask_b32 s, c, s, vcc` keeps the
/// candidate's `s` for the committed `c`.
#[derive(Debug, Default)]
pub(super) struct Committed {
    pub body: Option<(usize, usize, u8)>,
    /// (register, meaning) of the committed registers.
    pub outputs: Vec<(u8, Meaning)>,
    /// (register, meaning) of what the body is given.
    pub candidates: Vec<(u8, Meaning)>,
    /// Registers the body shifts right by 3 (a node pointer made a record's index).
    pub shifted: Vec<u8>,
    /// (SGPR, meaning) of the scalar registers the body is given ([`super::Body::scalars`]: the
    /// 32-bit form keeps the candidate's instance in scalars).
    pub scalars: Vec<(u8, Meaning)>,
    /// The body commits where its decision is not 0xfe (the short form: the hit kind decides), not
    /// where it is all ones.
    pub ne: bool,
    pub seen: String,
}

fn committed(program: &Program, located: &Found) -> Committed {
    let operations = |this_text: &str| -> Vec<String> {
        this_text.split_once(' ').map_or_else(Vec::new, |(_, o)| {
            o.split(", ")
                .map(|item| item.split(' ').next().unwrap_or("").to_string())
                .collect()
        })
    };
    let name_of = |this_text: &str| this_text.split(' ').next().unwrap_or("").to_string();
    let vreg = |x: &str| {
        x.strip_prefix('v')
            .and_then(|value| value.parse::<u8>().ok())
    };
    let mut everything: Vec<(usize, usize, String)> = Vec::new();
    for index in (0..program.blocks.len()).filter(|&index| located.walk[index]) {
        for instruction in &program.blocks[index].insts {
            everything.push((
                instruction.machine.offset,
                program.blocks[index].offset,
                instruction.machine.text(program.wave64),
            ));
        }
    }
    everything.sort();
    everything.dedup();
    let tmax = format!("v{}", located.ray[0]);
    let mut output = Committed::default();
    // The t block: the block of the compare with t max; r and t from it.
    let Some(tb) = everything.iter().find_map(|(_, b, t)| {
        let (n, a) = (name_of(t), operations(t));
        (n.starts_with("v_cmp")
            && n.ends_with("_f32")
            && a.len() == 3
            && (a[1] == tmax || a[2] == tmax))
            .then_some(*b)
    }) else {
        output.seen = "no compare with t max".into();
        return output;
    };
    let in_block = |this_number: usize| {
        everything
            .iter()
            .filter(move |this_everything| this_everything.1 == this_number)
    };
    let rcp = in_block(tb)
        .find_map(|(_, _, t)| (name_of(t) == "v_rcp_f32").then(|| operations(t)[0].clone()));
    let t_register = in_block(tb).find_map(|(_, _, t)| {
        let (n, a) = (name_of(t), operations(t));
        (n.starts_with("v_cmp")
            && n.ends_with("_f32")
            && a.len() == 3
            && (a[1] == tmax || a[2] == tmax))
            .then(|| {
                if a[1] == tmax {
                    a[2].clone()
                } else {
                    a[1].clone()
                }
            })
    });
    let (Some(rcp), Some(t_register)) = (rcp, t_register) else {
        output.seen = "no reciprocal or no t in the t block".into();
        return output;
    };
    // The opaque test and the set-up block it ends.
    let mut bit_registers: Vec<String> = Vec::new();
    let mut setup: Option<(usize, usize)> = None;
    for (index, (o, b, t)) in everything.iter().enumerate() {
        let (n, a) = (name_of(t), operations(t));
        if n == "v_and_or_b32" && a.len() == 4 && a[2] == "1" {
            bit_registers.push(a[0].clone());
        }
        if n == "v_cmpx_ne_u32"
            && a.len() == 3
            && a[1] == "1"
            && bit_registers.contains(&a[2])
            && let Some((bo, _, bt)) = everything.get(index + 1)
            && bt.starts_with("s_cbranch_execz")
        {
            let _ = o;
            // The body starts at the block the branch falls into (its first instruction may be a
            // no-op the program's blocks leave out: the block's own offset).
            let fall = (0..program.blocks.len())
                .filter(|&this_index| {
                    located.walk[this_index] && program.blocks[this_index].offset > *bo
                })
                .map(|this_index| program.blocks[this_index].offset)
                .min()
                .unwrap_or(*bo + 4);
            setup = Some((*b, fall));
            break;
        }
    }
    let pairs_after = |from: usize, owned: bool| -> Vec<(u8, String)> {
        // own: `v_cndmask_b32 c, s, c, m` (the committed register takes s); else `v_cndmask_b32 s, c, s, m`.
        let mut pairs = Vec::new();
        for (_, _, t) in everything
            .iter()
            .filter(|this_everything| this_everything.0 > from)
        {
            let (n, a) = (name_of(t), operations(t));
            // (after a body the candidate's instance may be a scalar: the 32-bit form)
            let register = |x: &String| {
                x.starts_with('v')
                    || (x.starts_with('s')
                        && x[1..].chars().all(|character| character.is_ascii_digit()))
            };
            let select = n == "v_cndmask_b32"
                && a.len() == 4
                && a[1].starts_with('v')
                && register(&a[2])
                && (!owned || a[0] == a[2] || a[0] == a[1]);
            if !select {
                // (a select between constants among them is no pair, and does not end them)
                if n == "v_cndmask_b32"
                    || (pairs.is_empty() && (n.starts_with("v_cmp") || n.starts_with("s_")))
                {
                    continue;
                }
                break;
            }
            // own: the committed register is the destination and takes the other source; else the
            // candidate's register is the destination and the committed one the other source.
            if owned {
                let another = if a[0] == a[2] {
                    a[1].clone()
                } else {
                    a[2].clone()
                };
                if let Some(c) = vreg(&a[0]) {
                    pairs.push((c, another));
                }
            } else if let Some(c) = vreg(&a[1]) {
                // After a body: `v_cndmask_b32 d, committed, candidate, commits`.
                pairs.push((c, a[2].clone()));
            }
        }
        pairs
    };
    // The short body: the opaque test narrows EXEC without a branch, the hit kind is worked out
    // (`v_cndmask_b32 k, 0xff, tmp, sign`), and the title's code that follows ends in
    // `v_cmp_eq_u32 s, 0xfe, k`: where the kind is 0xfe the committed registers stay. C is the
    // instruction after the kind's select; J the first select after the compare that takes the
    // candidate's t or a pointer the block copied; each select from J on is
    // `v_cndmask_b32 d, candidate, committed, s`.
    if setup.is_none() {
        let test = everything.iter().enumerate().find(|(_, (_, _, t))| {
            let operations_result = operations(t);
            name_of(t) == "v_cmpx_ne_u32"
                && operations_result.len() == 3
                && operations_result[1] == "1"
                && bit_registers.contains(&operations_result[2])
        });
        if let Some((k0, (_, sb, _))) = test {
            let block: Vec<&(usize, usize, String)> = everything
                .iter()
                .skip(k0)
                .filter(|this_everything| this_everything.1 == *sb)
                .collect();
            let kind_at = block.iter().position(|(_, _, t)| {
                name_of(t) == "v_cndmask_b32"
                    && operations(t).get(1).is_some_and(|x| x == "lit(0x000000ff)")
            });
            let decide = block.iter().position(|(_, _, t)| {
                name_of(t) == "v_cmp_eq_u32"
                    && operations(t).get(1).is_some_and(|x| x == "lit(0x000000fe)")
            });
            let copies: Vec<(String, String)> = everything
                .iter()
                .filter(|this_everything| this_everything.1 == *sb)
                .filter_map(|(_, _, t)| {
                    let operations_result = operations(t);
                    (name_of(t) == "v_mov_b32"
                        && operations_result.len() == 2
                        && operations_result[1].starts_with('v'))
                    .then(|| (operations_result[0].clone(), operations_result[1].clone()))
                })
                .collect();
            if let (Some(ka), Some(da)) = (kind_at, decide)
                && ka < da
                && let Some(category) = vreg(&operations(&block[ka].2)[0])
                && operations(&block[da].2).get(2).and_then(|x| vreg(x)) == Some(category)
                && let Some(c_at) = block.get(ka + 1)
            {
                let pointer = |x: &String| copies.iter().any(|(_, s)| s == x);
                let j_at = block
                    .iter()
                    .enumerate()
                    .skip(da + 1)
                    .find(|(_, (_, _, t))| {
                        let operations_result = operations(t);
                        name_of(t) == "v_cndmask_b32"
                            && operations_result.len() == 4
                            && (operations_result[1] == t_register
                                || pointer(&operations_result[1]))
                    });
                if let Some((jk, (j, _, _))) = j_at {
                    let mut first_pointer = true;
                    for (_, _, t) in block.iter().skip(jk) {
                        let operations_result = operations(t);
                        if name_of(t) != "v_cndmask_b32" || operations_result.len() != 4 {
                            break;
                        }
                        let Some(cm) = vreg(&operations_result[2]) else {
                            continue;
                        };
                        if operations_result[1] == t_register {
                            output.outputs.push((cm, Meaning::CommittedTOrEntry));
                        } else if pointer(&operations_result[1]) {
                            let m = if first_pointer {
                                Meaning::Hit
                            } else {
                                Meaning::Instance
                            };
                            first_pointer = false;
                            output.outputs.push((cm, m));
                            if let Some(r) = vreg(&operations_result[1]) {
                                output.candidates.push((r, m));
                            }
                        }
                    }
                    output.candidates.push((category, Meaning::HitKind));
                    if let Some(t) = vreg(&t_register) {
                        output.candidates.push((t, Meaning::T));
                    }
                    output.body = Some((c_at.0, *j, category));
                    output.ne = true;
                    // The 32-bit form of it: the instance's flags are in a scalar (`v_bfe_u32 w,
                    // sN, 1, 1`, the winding bit, between the opaque test and the kind's select),
                    // which a body is given as 0; so the body starts right after the opaque test
                    // and makes the kind itself, from the candidate's face (the reciprocal whose
                    // sign `v_cmp_lt_f32 vcc, 0, r` reads: `Meaning::Facing`) and that scalar.
                    let winding = block[1..=ka].iter().find_map(|(_, _, t)| {
                        let operations_result = operations(t);
                        (name_of(t) == "v_bfe_u32"
                            && operations_result.len() == 4
                            && operations_result[2] == "1"
                            && operations_result[3] == "1")
                            .then(|| {
                                operations_result[1]
                                    .strip_prefix('s')
                                    .and_then(|value| value.parse::<u8>().ok())
                            })
                            .flatten()
                    });
                    let face = block[1..=ka].iter().find_map(|(_, _, t)| {
                        let operations_result = operations(t);
                        (name_of(t) == "v_cmp_lt_f32"
                            && operations_result.len() == 3
                            && operations_result[1] == "0")
                            .then(|| vreg(&operations_result[2]))
                            .flatten()
                    });
                    // (so in every walk of the 32-bit form; where the flags are in a VGPR there, the
                    // lanes name it and it is a candidate read as 0)
                    if let (true, Some(face), Some(first)) =
                        (located.bottom.is_some(), face, block.get(1))
                    {
                        output.body = Some((first.0, *j, category));
                        output
                            .candidates
                            .retain(|option| option.1 != Meaning::HitKind);
                        output.candidates.push((face, Meaning::Facing));
                        output.scalars = winding
                            .map(|sreg| (sreg, Meaning::Zero))
                            .into_iter()
                            .collect();
                    }
                    output.seen =
                        format!("short body; t {t_register} kind v{category} copies {copies:?}");
                    return output;
                }
            }
        }
    }
    // The same body where the opaque test has another form (flags per lane: the opacity comes
    // from the lane's flags, and the set-up block ends in `s_and_saveexec` and a branch): found
    // from its end. J is `v_cmp_eq_u32 vcc, -1, decision` followed by selects on that mask; the
    // block after J's is where the lanes that skipped the body come back, and the set-up block
    // is the one before J that branches there on an empty EXEC and falls into the body (C).
    if setup.is_none() {
        let j_at = everything.iter().enumerate().find(|(index, (_, b, t))| {
            let operations_result = operations(t);
            name_of(t) == "v_cmp_eq_u32"
                && operations_result.len() == 3
                && operations_result[1] == "-1"
                && everything.get(index + 1).is_some_and(|(_, nb, nt)| nb == b && name_of(nt) == "v_cndmask_b32" && operations(nt).get(3) == Some(&operations_result[0]))
                // (one of the selects keeps the candidate's t for the committed t, which the walk
                // holds in the t max register)
                && everything.iter().skip(index + 1).take_while(|this_everything| this_everything.1 == *b).any(|(_, _, current_state)| {
                    let sa = operations(current_state);
                    name_of(current_state) == "v_cndmask_b32" && sa.len() == 4 && sa[1] == tmax && sa[2] == t_register
                })
        });
        if let Some((_, (_, jb, _))) = j_at
            && let Some(jblock) = (0..program.blocks.len())
                .find(|&index| located.walk[index] && program.blocks[index].offset == *jb)
            && let [later] = program.blocks[jblock].exit.successors()[..]
        {
            let set_up = (0..program.blocks.len())
                .filter(|&index| located.walk[index] && program.blocks[index].offset < *jb)
                .filter(|&index| {
                    let following = program.blocks[index].exit.successors();
                    following.len() == 2
                        && following.contains(&later)
                        && program.blocks[index]
                            .insts
                            .last()
                            .is_some_and(|instruction| instruction.name() == "s_cbranch_execz")
                })
                .max_by_key(|&index| program.blocks[index].offset);
            if let Some(this_set_up) = set_up
                && let Some(&fall) = program.blocks[this_set_up]
                    .exit
                    .successors()
                    .iter()
                    .find(|&&item| item != later)
            {
                setup = Some((
                    program.blocks[this_set_up].offset,
                    program.blocks[fall].offset,
                ));
            }
        }
    }
    match setup {
        None => {
            // No body: the commit is in the t block, after the compare with t max.
            let from = in_block(tb)
                .filter(|(_, _, t)| t.contains(&tmax) && t.starts_with("v_cmp"))
                .map(|item| item.0)
                .max()
                .unwrap_or(0);
            for (c, source) in pairs_after(from, true) {
                // (the instance from a scalar: the 32-bit form)
                let m = if source == t_register {
                    Meaning::CommittedTOrEntry
                } else if source.starts_with('s') {
                    Meaning::Instance
                } else {
                    Meaning::Hit
                };
                output.outputs.push((c, m));
            }
            // Or the lanes that take the triangle are left alone in EXEC (`s_and_saveexec` after
            // the compares) and the committed registers are written outright: the hit kind
            // (`v_mov_b32 k, 0xfe`, 0xff by the sign, XORed with the instance's winding bit), the
            // barycentrics (products with the reciprocal: the higher numerator is J's), the
            // triangle's pointer and then the instance's (copies), and t (a copy of the
            // candidate's t). A later write of a register is what it holds.
            if output.outputs.is_empty() {
                let narrowed = in_block(tb)
                    .filter(|(o, _, t)| *o > from && name_of(t).starts_with("s_and_saveexec"))
                    .map(|item| item.0)
                    .min();
                if let Some(begin) = narrowed {
                    let mut means: Vec<(u8, Meaning)> = Vec::new();
                    let set =
                        |this_number: u8, meaning: Meaning, means: &mut Vec<(u8, Meaning)>| {
                            means.retain(|mean| mean.0 != this_number);
                            means.push((this_number, meaning));
                        };
                    let mut bary: Vec<(u8, u8)> = Vec::new();
                    let mut pointers = 0;
                    for (_, _, t) in in_block(tb).filter(|item| item.0 > begin) {
                        let (n, a) = (name_of(t), operations(t));
                        let Some(d) = a.first().and_then(|x| vreg(x)) else {
                            continue;
                        };
                        match n.as_str() {
                            "v_mov_b32" if a.len() == 2 && a[1] == "lit(0x000000fe)" => {
                                set(d, Meaning::HitKind, &mut means)
                            }
                            "v_mov_b32" if a.len() == 2 && a[1] == t_register => {
                                set(d, Meaning::CommittedTOrEntry, &mut means)
                            }
                            // (the instance from a scalar: the top level walked by the wave together)
                            "v_mov_b32"
                                if a.len() == 2
                                    && a[1].starts_with('s')
                                    && a[1][1..]
                                        .chars()
                                        .all(|character| character.is_ascii_digit()) =>
                            {
                                set(d, Meaning::Instance, &mut means)
                            }
                            "v_mov_b32" if a.len() == 2 && a[1].starts_with('v') => {
                                set(
                                    d,
                                    if pointers == 0 {
                                        Meaning::Hit
                                    } else {
                                        Meaning::Instance
                                    },
                                    &mut means,
                                );
                                pointers += 1;
                            }
                            "v_xor_b32"
                                if a.len() == 3
                                    && a[1..].iter().filter_map(|item| vreg(item)).any(
                                        |item| {
                                            means.iter().any(|mean| {
                                                mean.0 == item && mean.1 == Meaning::HitKind
                                            })
                                        },
                                    ) =>
                            {
                                set(d, Meaning::HitKind, &mut means);
                            }
                            "v_mul_legacy_f32" | "v_mul_f32"
                                if a.len() == 3 && (a[1] == rcp || a[2] == rcp) =>
                            {
                                if let Some(number) = vreg(if a[1] == rcp { &a[2] } else { &a[1] })
                                {
                                    bary.push((d, number));
                                }
                            }
                            // (the kind's own select keeps it the kind; any other write ends what the
                            // register held)
                            "v_cndmask_b32"
                                if means
                                    .iter()
                                    .any(|mean| mean.0 == d && mean.1 == Meaning::HitKind) => {}
                            _ => means.retain(|mean| mean.0 != d),
                        }
                    }
                    if let [x, y] = bary[..] {
                        let (i, j) = if x.1 < y.1 { (x.0, y.0) } else { (y.0, x.0) };
                        set(i, Meaning::BaryI, &mut means);
                        set(j, Meaning::BaryJ, &mut means);
                    }
                    // (the kind's working register is no output unless it is still the kind: a
                    // register XORed from it is)
                    let kinds: Vec<u8> = means
                        .iter()
                        .filter(|mean| mean.1 == Meaning::HitKind)
                        .map(|mean| mean.0)
                        .collect();
                    if kinds.len() > 1 {
                        let keep = *kinds.last().expect("two");
                        means.retain(|mean| mean.1 != Meaning::HitKind || mean.0 == keep);
                    }
                    if means.iter().any(|mean| mean.1 == Meaning::Hit) {
                        output.outputs = means;
                    }
                }
            }
            output.seen = format!("no body; t {t_register} r {rcp}");
        }
        Some((sb, branch)) => {
            let this_branch = branch;
            let mut bary: Vec<String> = Vec::new();
            // (each product's numerator: the triangle test leaves t, the denominator, I and J in four
            // registers in a row, so of the two numerators the higher register is J's)
            let mut bary_from: Vec<Option<u8>> = Vec::new();
            let mut category: Option<String> = None;
            let mut copies: Vec<(String, String)> = Vec::new();
            for (_, _, t) in in_block(sb) {
                let (n, a) = (name_of(t), operations(t));
                // (a register written again holds what it was written last: the block uses its
                // working registers more than once)
                if matches!(n.as_str(), "v_mul_legacy_f32" | "v_mul_f32")
                    && a.len() == 3
                    && (a[1] == rcp || a[2] == rcp)
                {
                    if category.as_ref() == Some(&a[0]) {
                        category = None;
                    }
                    bary.push(a[0].clone());
                    bary_from.push(vreg(if a[1] == rcp { &a[2] } else { &a[1] }));
                }
                if n == "v_mov_b32" && a.len() == 2 && a[1] == "lit(0x000000fe)" {
                    if let Some(location) = bary.iter().position(|this_bary| *this_bary == a[0]) {
                        bary.remove(location);
                        bary_from.remove(location);
                    }
                    category = Some(a[0].clone());
                }
                // (the kind goes on through its select by the sign, 0xff for a back face, and
                // through the XOR with the instance's winding bit, each into a register of its own
                // or the same)
                if let Some(this_kind) = category.clone() {
                    let select = n == "v_cndmask_b32"
                        && a.len() == 4
                        && a[1] == "lit(0x000000ff)"
                        && a[2] == this_kind;
                    let wound = n == "v_xor_b32"
                        && a.len() == 3
                        && (a[1] == this_kind || a[2] == this_kind);
                    if select || wound {
                        category = Some(a[0].clone());
                    }
                }
                if n == "v_mov_b32" && a.len() == 2 && a[1].starts_with('v') {
                    copies.push((a[0].clone(), a[1].clone()));
                }
            }
            if let (Some(Some(first)), Some(Some(second))) = (bary_from.first(), bary_from.get(1))
                && bary.len() == 2
                && first < second
            {
                // (`bary` is J, then I)
                bary.swap(0, 1);
            }
            // J: the first test of a register against all ones after C that selects follow.
            let tests = |strict: bool| {
                everything.iter().enumerate().find_map(|(index, (o, b, t))| {
                    let operations_result = operations(t);
                    (*o > this_branch
                        && name_of(t) == "v_cmp_eq_u32"
                        && operations_result.len() == 3
                        && operations_result[1] == "-1"
                        && everything.get(index + 1).is_some_and(|x| x.2.starts_with("v_cndmask_b32"))
                        // (strict: one of its selects keeps the candidate's t for the committed t;
                        // a body with a loop of its own has such tests before its last)
                        && (!strict
                            || everything.iter().skip(index + 1).take_while(|this_everything| this_everything.1 == *b).any(|(_, _, current_state)| {
                                let sa = operations(current_state);
                                name_of(current_state) == "v_cndmask_b32" && sa.len() == 4 && sa[1] == tmax && sa[2] == t_register
                            })))
                    .then(|| (*o, operations_result[2].clone()))
                })
            };
            let or_else_result = tests(true).or_else(|| tests(false));
            let Some((j, decision)) = or_else_result else {
                output.seen = format!("a body from {this_branch:#x} without its decision test");
                return output;
            };
            let selects = pairs_after(j, false);
            // A candidate's value may reach its select through a copy made in the set-up block:
            // each select's source as the register the walk made it in.
            let origin = |this_text: &str| -> String {
                copies
                    .iter()
                    .find(|(d, _)| d == this_text)
                    .map_or_else(|| this_text.to_string(), |(_, s)| s.clone())
            };
            let known = |this_text: &String| {
                *this_text == t_register
                    || bary.contains(this_text)
                    || category.as_ref() == Some(this_text)
            };
            // The pointers, in the order the set-up block copies them: the triangle's, then the
            // instance's.
            let mut pointers: Vec<String> = Vec::new();
            for (_, source) in &copies {
                if !known(source)
                    && selects
                        .iter()
                        .any(|(_, s)| origin(s) == *source || s == source)
                    && !pointers.contains(source)
                {
                    pointers.push(source.clone());
                }
            }
            for (cm, source) in selects {
                let source = if known(&source) {
                    source
                } else {
                    origin(&source)
                };
                // The candidate's instance held in a scalar (the whole wave at one instance).
                if let Some(sreg) = source
                    .strip_prefix('s')
                    .and_then(|value| value.parse::<u8>().ok())
                {
                    output.outputs.push((cm, Meaning::Instance));
                    if !output.scalars.iter().any(|scalar| scalar.0 == sreg) {
                        output.scalars.push((sreg, Meaning::Instance));
                    }
                    continue;
                }
                let m = if source == t_register {
                    Some(Meaning::CommittedTOrEntry)
                } else if bary.first() == Some(&source) {
                    Some(Meaning::BaryJ)
                } else if bary.get(1) == Some(&source) {
                    Some(Meaning::BaryI)
                } else if category.as_ref() == Some(&source) {
                    Some(Meaning::HitKind)
                } else {
                    match pointers
                        .iter()
                        .position(|this_pointer| *this_pointer == source)
                    {
                        Some(0) | None => Some(Meaning::Hit),
                        Some(_) => Some(Meaning::Instance),
                    }
                };
                if let Some(m) = m {
                    output.outputs.push((cm, m));
                    if matches!(m, Meaning::Hit | Meaning::Instance)
                        && let Some(r) = vreg(&source)
                        && !output.candidates.iter().any(|option| option.0 == r)
                    {
                        output.candidates.push((r, m));
                    }
                }
            }
            // The candidate's barycentrics as the set-up block makes them (J, then I).
            for (k, m) in [(0, Meaning::BaryJ), (1, Meaning::BaryI)] {
                if let Some(r) = bary.get(k).and_then(|value| vreg(value))
                    && !output.candidates.iter().any(|option| option.0 == r)
                {
                    output.candidates.push((r, m));
                }
            }
            // What the body may be given, by register (which of them it reads: the checker's lanes).
            if let Some(k) = category.as_ref().and_then(|this_kind| vreg(this_kind))
                && !output.candidates.iter().any(|option| option.0 == k)
            {
                output.candidates.push((k, Meaning::HitKind));
            }
            // The registers some instruction from C up to J shifts right by 3: a node pointer made
            // an index of its 64-byte record (the instance's, where the body reads its fields).
            for (o, _, t) in &everything {
                let operations_result = operations(t);
                if *o >= this_branch
                    && *o < j
                    && name_of(t) == "v_lshrrev_b32"
                    && operations_result.len() == 3
                    && operations_result[1] == "3"
                    && let Some(r) = vreg(&operations_result[2])
                {
                    output.shifted.push(r);
                }
            }
            if let Some(t) = vreg(&t_register)
                && !output.candidates.iter().any(|option| option.0 == t)
            {
                output.candidates.push((t, Meaning::T));
            }
            // The other scalars the body is given: SGPRs the walk outside the body writes and the
            // body reads only in scalar address arithmetic without writing them (the candidate
            // instance's node offset, `Meaning::Offset`).
            let in_body = |this_number: usize| this_number >= this_branch && this_number <= j;
            let mut offsets: Vec<u8> = Vec::new();
            for index in (0..program.blocks.len()).filter(|&index| located.walk[index]) {
                for inst in program.blocks[index]
                    .insts
                    .iter()
                    .filter(|instruction| in_body(instruction.machine.offset))
                {
                    for &(item, _) in &inst.reads {
                        if let Reg::S(n) = item
                            && n < VCC
                            && !offsets.contains(&n)
                        {
                            offsets.push(n);
                        }
                    }
                }
            }
            let walk_instructions = || {
                (0..program.blocks.len())
                    .filter(|&index| located.walk[index])
                    .flat_map(|index| program.blocks[index].insts.iter())
            };
            offsets.retain(|&this_offset| {
                let r = Reg::S(this_offset);
                let made_outside = walk_instructions()
                    .any(|item| !in_body(item.machine.offset) && item.write(r).is_some());
                let written_inside = walk_instructions()
                    .any(|item| in_body(item.machine.offset) && item.write(r).is_some());
                let arithmetic = walk_instructions()
                    .filter(|item| in_body(item.machine.offset) && item.read(r).is_some())
                    .all(|i| {
                        matches!(
                            i.name(),
                            "s_add_u32"
                                | "s_addc_u32"
                                | "s_add_i32"
                                | "s_or_b32"
                                | "s_and_b32"
                                | "s_mov_b32"
                        )
                    });
                made_outside
                    && !written_inside
                    && arithmetic
                    && !output.scalars.iter().any(|scalar| scalar.0 == this_offset)
            });
            offsets.sort_unstable();
            output.scalars.extend(
                offsets
                    .into_iter()
                    .map(|this_offset| (this_offset, Meaning::Offset)),
            );
            output
                .scalars
                .sort_by_key(|scalar| (scalar.1 == Meaning::Instance, scalar.0));
            output.body = vreg(&decision).map(|item| (this_branch, j, item));
            output.seen = format!(
                "t {t_register} r {rcp} bary {bary:?} kind {category:?} copies {copies:?} scalars {:?}",
                output.scalars
            );
        }
    }
    output
}

/// The field of a load of the console's structure, from the offset OR'd (or added) into its
/// address and whether the address is made from a base loaded before (the triangle's data is
/// reached through the instance's base): straight from the instance's pointer +48 the instance ID,
/// +52 the contribution, +56 or +60 a base for further loads, +112 the instance's index; from a
/// base +48 the geometry, and with no constant (+52 or +56 by the pointer's kind) the primitive.
fn field_of(displacement: Option<u32>, based: bool) -> Option<super::Field> {
    use super::Field;
    match (displacement, based) {
        (Some(48), false) => Some(Field::InstanceId),
        (Some(52), false) => Some(Field::Contribution),
        (Some(56 | 60), false) => Some(Field::Base),
        // (+112 cannot be OR'd into a record's address: it is added from a scalar the program set)
        (Some(112) | None, false) => Some(Field::InstanceIndex),
        (Some(48), true) => Some(Field::Geometry),
        (None | Some(52 | 56), true) => Some(Field::Primitive),
        _ => None,
    }
}

/// The constant a load's address was given last, and the value it was given to: the load is
/// `global_load_dword d, v[a:b], ..`, and the write of `va` before it in its block is
/// `v_or_b32 va, K, x` (or an add of K): K and x's value.
fn address_offset(
    program: &Program,
    this_number: usize,
    inner_number: usize,
) -> (Option<u32>, Option<Value>) {
    let contents = program.blocks[this_number].insts[inner_number]
        .machine
        .text(program.wave64);
    let Some(address) = contents
        .split_once(", v[")
        .and_then(|x| x.1.split(':').next())
    else {
        return (None, None);
    };
    let register = format!("v{address}");
    for instruction in program.blocks[this_number].insts[..inner_number]
        .iter()
        .rev()
    {
        let text_result = instruction.machine.text(program.wave64);
        let Some((name, remainder)) = text_result.split_once(' ') else {
            continue;
        };
        let texts: Vec<&str> = remainder
            .split(", ")
            .map(|item| item.split(' ').next().unwrap_or(""))
            .collect();
        if texts.first().copied() != Some(register.as_str()) {
            continue;
        }
        let number = |x: &&str| {
            x.parse::<u32>().ok().or_else(|| {
                x.strip_prefix("lit(0x")
                    .and_then(|value| value.strip_suffix(')'))
                    .and_then(|value| u32::from_str_radix(value, 16).ok())
            })
        };
        let source = texts
            .iter()
            .skip(1)
            .filter_map(|this_text| {
                this_text
                    .strip_prefix('v')
                    .and_then(|value| value.parse::<u8>().ok())
            })
            .find_map(|item| instruction.read(Reg::V(item)));
        return match name {
            "v_or_b32" | "v_add_nc_u32" => (texts.iter().skip(1).find_map(number), source),
            "v_add_co_u32" => (texts.iter().skip(2).find_map(number), None),
            // The address made in scalars (the 32-bit form's candidate instance: `s_or_b32 s, base,
            // K`, then `v_mov_b32 va, s`): K and the base's value.
            "v_mov_b32" if texts.get(1).is_some_and(|x| x.starts_with('s')) => {
                let Some(sreg) = texts[1]
                    .strip_prefix('s')
                    .and_then(|value| value.parse::<u8>().ok())
                else {
                    return (None, None);
                };
                let location = instruction.machine.offset;
                for created in program.blocks[this_number]
                    .insts
                    .iter()
                    .rev()
                    .filter(|this_instruction| this_instruction.machine.offset < location)
                {
                    if created.write(Reg::S(sreg)).is_none() {
                        continue;
                    }
                    let mt = created.machine.text(program.wave64);
                    let Some((mname, mrest)) = mt.split_once(' ') else {
                        break;
                    };
                    let ma: Vec<&str> = mrest
                        .split(", ")
                        .map(|item| item.split(' ').next().unwrap_or(""))
                        .collect();
                    if !matches!(mname, "s_or_b32" | "s_add_u32" | "s_add_i32") {
                        break;
                    }
                    let base = ma
                        .iter()
                        .skip(1)
                        .filter_map(|item| {
                            item.strip_prefix('s')
                                .and_then(|value| value.parse::<u8>().ok())
                        })
                        .find_map(|item| created.read(Reg::S(item)));
                    return (ma.iter().skip(1).find_map(number), base);
                }
                (None, None)
            }
            _ => (None, None),
        };
    }
    (None, None)
}

/// A load's field: whether its address is made from a base is asked of the value the constant
/// was OR'd to where there is one (the address's high half may carry a base the low half does
/// not), else of the load's own operands.
fn field_at(
    program: &Program,
    number: usize,
    this_number: usize,
    triangle: &HashSet<Value>,
) -> Option<super::Field> {
    let (displacement, source) = address_offset(program, number, this_number);
    let instruction = &program.blocks[number].insts[this_number];
    let based = source.map_or_else(
        || reads_any(program, instruction, triangle),
        |this_source| triangle.contains(&this_source),
    );
    match (instruction.name(), displacement, based) {
        // Four dwords from the instance's +0, +16 or +32: its object-to-world matrix, by element.
        ("global_load_dwordx4", None | Some(0 | 16 | 32), false) => Some(
            super::Field::ObjectToWorld((displacement.unwrap_or(0) / 4) as u8),
        ),
        // Three dwords from the triangle's node: a corner (numbered by the caller: 0, 3, 6 in the
        // loads' order).
        ("global_load_dwordx3", _, true) => Some(super::Field::TriangleVertex(u8::MAX)),
        // +60 from a base: of the triangle's node (the base with the node's offset added) the
        // corners' order; of the bottom structure's header (the base alone, shifted) the scale.
        ("global_load_dword", Some(60), true) => {
            let made_by_add = source.is_some_and(|this_source| {
                program
                    .blocks
                    .iter()
                    .flat_map(|block| block.insts.iter())
                    .any(|item| {
                        item.writes.iter().any(|write| write.1 == this_source)
                            && item.name().starts_with("v_add")
                    })
            });
            Some(if made_by_add {
                super::Field::TriangleOrder
            } else {
                super::Field::Scale
            })
        }
        ("global_load_dword", ..) => field_of(displacement, based),
        _ => None,
    }
}

/// A site's field loads: (after X, in the body), each with its field where the address shows it,
/// and for the loads after X the other sites whose pointers also reach them (a pair).
type Loads = (
    Vec<(usize, Option<super::Field>)>,
    Vec<(usize, Option<super::Field>)>,
);

fn field_loads(program: &Program, located: &[Found], sites: &[Site]) -> Vec<Loads> {
    let in_walk: Vec<bool> = (0..program.blocks.len())
        .map(|index| located.iter().any(|this_located| this_located.walk[index]))
        .collect();
    let order = ir::reverse_postorder(&program.blocks);
    let mut everything = Vec::new();
    for (index, site) in sites.iter().enumerate() {
        let w = &located[index].walk;
        let span = site
            .body
            .as_ref()
            .and_then(|this_body| body_range(site, this_body, program, w).ok());
        let registers = |list: &[(u8, Meaning)], meaning: Meaning| -> Vec<Reg> {
            list.iter()
                .filter(|this_list| this_list.1 == meaning)
                .map(|this_list| Reg::V(this_list.0))
                .collect()
        };
        // After X: what is worked out, outside the walks, from the committed pointers and from the
        // bases loaded through them.
        let mut unknown: Vec<String> = Vec::new();
        let mut triangle: HashSet<Value> = HashSet::default();
        let mut any = walk_values(
            program,
            w,
            span.as_ref(),
            &registers(site.outputs, Meaning::Instance),
        );
        any.extend(walk_values(
            program,
            w,
            span.as_ref(),
            &registers(site.outputs, Meaning::Hit),
        ));
        let mut later: Vec<(usize, Option<super::Field>)> = Vec::new();
        let mut after_at: Vec<(usize, usize)> = Vec::new();
        loop {
            while order
                .iter()
                .filter(|&&this_order| !in_walk[this_order])
                .fold(false, |c, &b| {
                    follow(&program.blocks[b], &mut triangle)
                        | follow(&program.blocks[b], &mut any)
                        | c
                })
            {}
            let mut grew = false;
            for &item in order.iter().filter(|&&this_order| !in_walk[this_order]) {
                for (this_index, instruction) in program.blocks[item].insts.iter().enumerate() {
                    if !instruction.name().starts_with("global_load_dword")
                        || later
                            .iter()
                            .any(|this_later| this_later.0 == instruction.machine.offset)
                        || !reads_any(program, instruction, &any)
                    {
                        continue;
                    }
                    let field = field_at(program, item, this_index, &triangle);
                    later.push((instruction.machine.offset, field));
                    after_at.push((item, this_index));
                    if field == Some(super::Field::Base) {
                        // What is made from a base is the triangle's data (`tri`: from a base).
                        grew |= instruction
                            .writes
                            .iter()
                            .fold(false, |c, w| any.insert(w.1) | triangle.insert(w.1) | c);
                    }
                }
            }
            if !grew {
                break;
            }
        }
        // Each load's field once every base is known (a load met before its base was followed is
        // read again).
        while order
            .iter()
            .filter(|&&this_order| !in_walk[this_order])
            .fold(false, |c, &b| follow(&program.blocks[b], &mut triangle) | c)
        {}
        for (l, &(b, i)) in later.iter_mut().zip(&after_at) {
            // (a +60 taken for the instance's base before its own base was followed: the
            // triangle's corner order, or the structure's scale)
            if l.1 == Some(super::Field::Base)
                && let Some(f @ (super::Field::TriangleOrder | super::Field::Scale)) =
                    field_at(program, b, i, &triangle)
            {
                l.1 = Some(f);
            }
            if l.1 != Some(super::Field::Base) {
                l.1 = field_at(program, b, i, &triangle);
                if l.1.is_none() {
                    unknown.push(format!("{:#x}: {}", l.0, address_text(program, b, i)));
                }
            }
        }
        later.sort_by_key(|this_later| this_later.0);
        // The corners, by the loads' order: elements 0, 3 and 6 (and again for each further set).
        let mut corner = 0u8;
        for l in later.iter_mut() {
            if matches!(l.1, Some(super::Field::TriangleVertex(_))) {
                l.1 = Some(super::Field::TriangleVertex(3 * (corner % 3)));
                corner += 1;
            }
        }
        // In the body: from the candidate pointers, over the body's instructions.
        let mut inside: Vec<(usize, Option<super::Field>)> = Vec::new();
        if let (Some(content), Some(span)) = (&site.body, &span) {
            let mut inside_at: Vec<(usize, usize)> = Vec::new();
            let mut triangle: HashSet<Value> = HashSet::default();
            let mut any = walk_values(
                program,
                w,
                Some(span),
                &registers(content.candidates, Meaning::Instance),
            );
            any.extend(walk_values(
                program,
                w,
                Some(span),
                &registers(content.candidates, Meaning::Hit),
            ));
            // (the 32-bit form: the candidate's instance and its node offset in scalars)
            let scalars: Vec<Reg> = content
                .scalars
                .iter()
                .filter(|c| matches!(c.1, Meaning::Instance | Meaning::Offset))
                .map(|scalar| Reg::S(scalar.0))
                .collect();
            any.extend(walk_values(program, w, Some(span), &scalars));
            loop {
                while order
                    .iter()
                    .filter(|&&this_order| span.blocks[this_order])
                    .fold(false, |c, &b| {
                        follow(&program.blocks[b], &mut triangle)
                            | follow(&program.blocks[b], &mut any)
                            | c
                    })
                {}
                let mut grew = false;
                for &item in order.iter().filter(|&&this_order| span.blocks[this_order]) {
                    for (this_index, instruction) in program.blocks[item].insts.iter().enumerate() {
                        if !span.contains(item, this_index)
                            || instruction.name() != "global_load_dword"
                            || inside
                                .iter()
                                .any(|this_inside| this_inside.0 == instruction.machine.offset)
                            || !reads_any(program, instruction, &any)
                        {
                            continue;
                        }
                        let field = field_at(program, item, this_index, &triangle);
                        inside.push((instruction.machine.offset, field));
                        inside_at.push((item, this_index));
                        if field == Some(super::Field::Base) {
                            grew |= instruction
                                .writes
                                .iter()
                                .fold(false, |c, w| any.insert(w.1) | triangle.insert(w.1) | c);
                        }
                    }
                }
                if !grew {
                    break;
                }
            }
            while order
                .iter()
                .filter(|&&this_order| span.blocks[this_order])
                .fold(false, |c, &b| follow(&program.blocks[b], &mut triangle) | c)
            {}
            for (l, &(b, i)) in inside.iter_mut().zip(&inside_at) {
                if l.1 != Some(super::Field::Base) {
                    l.1 = field_at(program, b, i, &triangle);
                    if l.1.is_none() {
                        unknown.push(format!("{:#x}: {}", l.0, address_text(program, b, i)));
                    }
                }
            }
            inside.sort_by_key(|this_inside| this_inside.0);
        }
        if !unknown.is_empty() {
            eprintln!("RT-DERIVE-FIELD site {index}: {unknown:?}");
        }
        everything.push((later, inside));
    }
    everything
}

/// The instruction that last wrote a load's address register in its block, as text.
fn address_text(program: &Program, number: usize, this_number: usize) -> String {
    let contents = program.blocks[number].insts[this_number]
        .machine
        .text(program.wave64);
    let Some(address) = contents
        .split_once(", v[")
        .and_then(|x| x.1.split(':').next())
    else {
        return contents;
    };
    let register = format!("v{address},");
    program.blocks[number].insts[..this_number]
        .iter()
        .rev()
        .map(|instruction| instruction.machine.text(program.wave64))
        .find(|item| item.split(' ').nth(1) == Some(register.as_str()))
        .unwrap_or_else(|| format!("no write of v{address} in the block before {contents}"))
}

/// Pairs: two sites whose committed pointers reach the same loads after both (one block reads
/// either's hit). The loads stay with the first; the second lists none.
fn pairs(
    loads: &mut [Loads],
    located: &[Found],
    pointers: &[Vec<u8>],
    bodies: &[bool],
    apart: &dyn Fn(usize, usize) -> bool,
) -> Vec<Vec<usize>> {
    // A group: sites that leave a committed pointer in the same register and after whose X
    // some of the same loads are reached (walks to one join: two, or the 32-bit shadow traces'
    // three); each names the others. A load stays with one of them (below).
    let load_count = loads.len();
    let mut of: Vec<usize> = (0..load_count).collect();
    for index in 0..load_count {
        for this_index in index + 1..load_count {
            let shared = loads[index].0.iter().any(|item| {
                loads[this_index]
                    .0
                    .iter()
                    .any(|this_item| this_item.0 == item.0)
            });
            // (the same registers; or one of them, where neither walk is reached from the other's
            // X: two walks of which a lane runs one, each leaving its instance pointer in a
            // register of its own, and the code at the join reads the triangle's)
            let same = !pointers[index].is_empty() && pointers[index] == pointers[this_index];
            if shared
                && (same
                    || (pointers[index]
                        .iter()
                        .any(|pointer| pointers[this_index].contains(pointer))
                        && apart(index, this_index)))
            {
                let (x, y) = (of[index], of[this_index]);
                of.iter_mut()
                    .filter(|item| **item == y)
                    .for_each(|item| *item = x);
            }
        }
    }
    let pair: Vec<Vec<usize>> = (0..load_count)
        .map(|index| {
            (0..load_count)
                .filter(|&this_index| this_index != index && of[this_index] == of[index])
                .collect()
        })
        .collect();
    // A load two unpaired sites' pointers reach is listed once, with the first of them; a load of
    // some site's body is that body's alone.
    let in_bodies: Vec<usize> = loads
        .iter()
        .flat_map(|load| load.1.iter().map(|item| item.0))
        .collect();
    // Of several sites after whose X a load is reached, it is the one whose X is nearest before it.
    let holders: Vec<Vec<usize>> = loads
        .iter()
        .map(|load| load.0.iter().map(|item| item.0).collect())
        .collect();
    for index in 0..loads.len() {
        loads[index].0.retain(|item| {
            if in_bodies.contains(&item.0) {
                return false;
            }
            let near = |number: usize| {
                (
                    located[number].exit <= item.0,
                    if located[number].exit <= item.0 {
                        located[number].exit
                    } else {
                        0
                    },
                )
            };
            let holder = (0..holders.len())
                .filter(|&this_index| holders[this_index].contains(&item.0))
                .max_by_key(|&this_index| (near(this_index), Reverse(this_index)));
            holder == Some(index)
        });
    }
    // A group with a walk that has no body: its query at E writes the committed fields, and the
    // loads after them all are listed with the group's first site (the others list none).
    for index in 0..load_count {
        let first = pair[index]
            .iter()
            .copied()
            .chain([index])
            .min()
            .unwrap_or(index);
        let without_body = pair[index]
            .iter()
            .copied()
            .chain([index])
            .any(|item| !bodies[item]);
        // (likewise where they read the matrix or the corners: the table lists those with the first)
        let extended = loads[index].0.iter().any(|x| {
            matches!(
                x.1,
                Some(super::Field::ObjectToWorld(_) | super::Field::TriangleVertex(_))
            )
        });
        if first != index && (without_body || extended) && !pair[index].is_empty() {
            let moved = mem::take(&mut loads[index].0);
            loads[first].0.extend(moved);
            loads[first].0.sort_by_key(|item| item.0);
        }
    }
    pair
}

/// Stage 3, first part: the VGPRs the walk of site `k` writes whose value something outside the
/// walk reads (the candidates for the table's outputs), and the dword loads outside the walks
/// whose address is worked out from such a value (the candidates for its field loads).
fn after(program: &Program, located: &[Found], number: usize) -> (Vec<u8>, Vec<usize>) {
    let w = &located[number].walk;
    let inside = |this_number: usize| {
        located
            .iter()
            .any(|this_located| this_located.walk[this_number])
    };
    let mut created: HashSet<Value> = HashSet::default();
    for index in (0..program.blocks.len()).filter(|&index| w[index]) {
        created.extend(program.blocks[index].phis.iter().map(|ph| ph.value));
        created.extend(
            program.blocks[index]
                .insts
                .iter()
                .flat_map(|instruction| instruction.writes.iter().map(|write| write.1)),
        );
    }
    let mut registers: Vec<u8> = Vec::new();
    for index in (0..program.blocks.len()).filter(|&index| !w[index]) {
        for ph in &program.blocks[index].phis {
            if let Reg::V(v) = ph.reg
                && ph.args.iter().any(|argument| created.contains(argument))
            {
                registers.push(v);
            }
        }
        for instruction in &program.blocks[index].insts {
            for (r, v) in &instruction.reads {
                if let Reg::V(n) = r
                    && created.contains(v)
                {
                    registers.push(*n);
                }
            }
        }
    }
    registers.sort_unstable();
    registers.dedup();
    // What is worked out from the walk's values outside the walks, and the loads through it.
    let order = ir::reverse_postorder(&program.blocks);
    let mut origin = created;
    while order
        .iter()
        .filter(|&&this_order| !inside(this_order))
        .fold(false, |c, &b| follow(&program.blocks[b], &mut origin) | c)
    {}
    let mut loads: Vec<usize> = Vec::new();
    for &item in order.iter().filter(|&&this_order| !inside(this_order)) {
        for instruction in &program.blocks[item].insts {
            if instruction.name() == "global_load_dword"
                && instruction.reads.iter().any(|(_, v)| origin.contains(v))
            {
                loads.push(instruction.machine.offset);
            }
        }
    }
    loads.sort_unstable();
    loads.dedup();
    (registers, loads)
}

thread_local! {
    /// The loops after the walks that [`report_once`] lists as taken pass by pass (`Entry::unrolled`).
    static UNROLLED: std::cell::Cell<&'static [usize]> = const { std::cell::Cell::new(&[]) };
}

/// [`report_once`]; and where the entry as found is not accepted, once more with every loop
/// outside the walks whose pass count the program fixes ([`super::loop_passes`] takes it) listed
/// to be taken pass by pass: the checks then follow each pass's values apart, which is the same
/// program (the checker's own proof, no assertion).
pub(super) fn report(digest: u64, native: &NativeProgram, program: &Program) -> Vec<String> {
    let lines = report_all(digest, native, program);
    // The entry, where the checker accepts it, to a file of the folder `VELO_SITES_WRITE` names
    // ([`super::local`]): with what it asserts said in the file.
    // (a program the table lists has its entry there: written only where `VELO_SITES_WRITE_LISTED=1`)
    let desired = !LISTED.iter().any(|listed| listed.hash == digest)
        || env::var("VELO_SITES_WRITE_LISTED").is_ok_and(|value| value.trim() == "1");
    if desired
        && lines
            .iter()
            .any(|text_line| text_line.starts_with("check: the entry as found: ACCEPTED"))
    {
        let contents: Vec<&str> = lines
            .iter()
            .filter_map(|text_line| text_line.strip_prefix("entry: "))
            .collect();
        let notes: Vec<String> = lines
            .iter()
            .filter(|text_line| {
                text_line.starts_with("asserted, not shown") || text_line.starts_with("unrolled: ")
            })
            .cloned()
            .collect();
        local::write(digest, &contents.join("\n"), &notes);
    } else if desired
        && lines
            .iter()
            .any(|text_line| text_line.starts_with("check: "))
    {
        let reason: Vec<String> = lines
            .iter()
            .filter(|text_line| {
                text_line.starts_with("check: ")
                    || text_line.contains("node tests without a walk")
                    || text_line.contains("not read")
            })
            .cloned()
            .collect();
        local::refused(digest, &reason);
    }
    lines
}

fn report_all(digest: u64, native: &NativeProgram, this_program: &Program) -> Vec<String> {
    UNROLLED.with(|u| u.set(&[]));
    let first = report_once(digest, native, this_program);
    if first
        .iter()
        .any(|this_first| this_first.starts_with("check: the entry as found: ACCEPTED"))
        || !first
            .iter()
            .any(|this_first| this_first.starts_with("check: "))
    {
        return first;
    }
    let (located, _) = find(this_program);
    let heads: Vec<usize> = this_program
        .blocks
        .iter()
        .enumerate()
        .filter(|(index, _)| !located.iter().any(|this_located| this_located.walk[*index]))
        .map(|(_, block)| block.offset)
        .filter(|&item| loop_passes(this_program, item).is_ok())
        .collect();
    if heads.is_empty() {
        return first;
    }
    let accepted = |lines: &[String]| {
        lines
            .iter()
            .any(|text_line| text_line.starts_with("check: the entry as found: ACCEPTED"))
    };
    let with = |heads: &[usize]| {
        UNROLLED.with(|u| u.set(Box::leak(heads.to_vec().into_boxed_slice())));
        let lines = report_once(digest, native, this_program);
        UNROLLED.with(|u| u.set(&[]));
        lines
    };
    let mut heads = heads;
    let mut second = with(&heads);
    // (no more of them than the entry needs: each left out in turn, and kept out where the entry
    // is accepted without it)
    if accepted(&second) {
        let mut k = 0;
        while heads.len() > 1 && k < heads.len() {
            let mut fewer = heads.clone();
            fewer.remove(k);
            let lines = with(&fewer);
            if accepted(&lines) {
                heads = fewer;
                second = lines;
            } else {
                k += 1;
            }
        }
    }
    if accepted(&second) {
        second.push(format!("unrolled: {heads:x?} (loops after the walks whose pass count the program fixes, taken pass by pass)"));
        second
    } else {
        first
    }
}

fn report_once(digest: u64, native: &NativeProgram, program: &Program) -> Vec<String> {
    let (located, lost) = find(program);
    if located.is_empty() && lost.is_empty() {
        return Vec::new();
    }
    let listed = table().iter().find(|item| item.hash == digest);
    let mut lines = Vec::new();
    // The sites as found so far, for the checker's lanes: which registers must be outputs, which
    // candidates. Asked again with what the answer listed, until it stays (a register listed as an
    // output is written where the query ends, a candidate where the body is entered, which ends
    // reads the first answer still saw).
    let mut commits: Vec<Committed> = located
        .iter()
        .map(|this_located| committed(program, this_located))
        .collect();
    let classes: Vec<(Vec<(u8, Meaning)>, Vec<(u8, Meaning)>)> = commits
        .iter()
        .map(|this_commit| (this_commit.outputs.clone(), this_commit.candidates.clone()))
        .collect();
    // Asked with nothing listed but the candidate triangle pointer (which a commit needs): each
    // answer names what is read and not yet listed.
    for this_commit in &mut commits {
        this_commit.outputs.clear();
        this_commit
            .candidates
            .retain(|this_candidate| this_candidate.1 == Meaning::Hit);
    }
    let mut requested: Result<(), String> = Ok(());
    // Registers taken as not read after X though the lanes cannot show it (`Entry::unread`): a
    // body's candidate register (its t, a barycentric, its kind) that the answer also names as
    // read after X. The table's entries give a reason for each in words; here it is an
    // assertion, said in a line of its own, for a reader to check.
    let mut unread: Vec<u8> = Vec::new();
    // First-lane reads in a body taken as each lane's own (`Entry::own_lanes`): where the final
    // check refuses a wave64 body for one, it is listed and the check made again. The check
    // then proves the read's uses stay with the lane; that the lanes share the value on the
    // console is the assertion (said in a line of its own).
    let mut own_lanes: Vec<usize> = Vec::new();
    // The registers the commit gives no meaning are taken as outputs only once the meant ones and
    // every site's candidates have settled: until a later site lists a register as its candidate
    // (written where its body is entered), an earlier walk's write of it still reaches that body.
    let mut any = false;
    // The committed hit's kind where the body reads it (below).
    let mut kinds: Vec<Vec<u8>> = vec![Vec::new(); located.len()];
    for _ in 0..10 {
        let provisional: Vec<Site> = located
            .iter()
            .zip(&commits)
            .map(|(f, cm)| {
                let query_result = query(program, f);
                Site {
                    entry: f.entry,
                    exit: f.exit,
                    test: f.test,
                    bottom: f.bottom,
                    ray: rays(program, f),
                    lane_flags: query_result.lane_flags,
                    view: f.view.map_or(0, |this_view| heap_view(program, this_view)),
                    roots: Box::leak(f.roots.clone().into_boxed_slice()),
                    flags: query_result.flags.unwrap_or(0),
                    mask: query_result.mask.unwrap_or(0xff),
                    tmin: Tmin::Const(0.0),
                    outputs: Box::leak(cm.outputs.clone().into_boxed_slice()),
                    loads: &[],
                    body: cm.body.map(|(c, j, decision)| Body {
                        c,
                        j,
                        decision,
                        commit: if cm.ne {
                            Commit::Ne(0xfe)
                        } else {
                            Commit::Eq(u32::MAX)
                        },
                        candidates: Box::leak(cm.candidates.clone().into_boxed_slice()),
                        loads: &[],
                        scalars: Box::leak(cm.scalars.clone().into_boxed_slice()),
                    }),
                    group: &[],
                }
            })
            .collect();
        // The body's loads as they read so far (the checks of a body's first-lane reads need
        // them listed).
        let mut provisional = provisional;
        let read = field_loads(program, &located, &provisional);
        for (site, loads) in provisional.iter_mut().zip(&read) {
            if let Some(content) = &mut site.body {
                content.loads = Box::leak(
                    loads
                        .1
                        .iter()
                        .filter_map(|item| item.1.map(|this_item| (item.0, this_item)))
                        .collect::<Vec<_>>()
                        .into_boxed_slice(),
                );
            }
        }
        let record: &'static Entry = Box::leak(Box::new(Entry {
            hash: digest,
            unread: Box::leak(unread.clone().into_boxed_slice()),
            own_lanes: &[],
            unrolled: UNROLLED.with(Cell::get),
            sites: Box::leak(provisional.into_boxed_slice()),
        }));
        FOUND.with(|f| f.set(Some(record)));
        // (as the checks are made: on the program with the entry's listed loops taken pass by pass)
        let claimed = super::unrolled(record, program).ok().flatten();
        let sets = match live_sets(record, native, claimed.as_ref().unwrap_or(program)) {
            Ok(sets) => sets,
            Err(reason) => {
                requested = Err(reason);
                break;
            }
        };
        let callback = |register: &Reg| match register {
            Reg::V(n) => Some(*n),
            _ => None,
        };
        let mut modified = false;
        for (index, (output, into)) in sets.iter().enumerate() {
            let cm = &mut commits[index];
            let (out_classes, cand_classes) = &classes[index];
            // What is already listed stays listed (it is written at the query's end, so the answer
            // no longer names it); what the answer adds is added.
            // The outputs are what the answer names (a listed output still read is still named):
            // first only the registers the commit gives a meaning, then every one.
            let mut next_out: Vec<(u8, Meaning)> = Vec::new();
            for r in output.iter().filter_map(callback) {
                let class = out_classes
                    .iter()
                    .find(|out_class| out_class.0 == r)
                    .map(|out_class| out_class.1);
                if class.is_some() || any {
                    next_out.push((r, class.unwrap_or(Meaning::Zero)));
                }
            }
            for &r in &kinds[index] {
                next_out.retain(|this_next_out| this_next_out.0 != r);
                next_out.push((r, Meaning::HitKind));
            }
            next_out.sort_by_key(|this_next_out| this_next_out.0);
            let mut old_out = cm.outputs.clone();
            old_out.retain(|this_old_out| {
                this_old_out.1 != Meaning::Hit
                    || next_out
                        .iter()
                        .any(|this_next_out| this_next_out.0 == this_old_out.0)
            });
            old_out.sort_by_key(|this_old_out| this_old_out.0);
            if old_out != next_out {
                cm.outputs = next_out;
                modified = true;
            }
            // The hit's register is an output whatever reads it (a site has exactly one).
            if let Some(hit) = out_classes
                .iter()
                .find(|out_class| out_class.1 == Meaning::Hit)
                && !cm.outputs.iter().any(|this_output| this_output.0 == hit.0)
            {
                cm.outputs.push(*hit);
                modified = true;
            }

            let has_instance = cand_classes
                .iter()
                .any(|cand_class| cand_class.1 == Meaning::Instance);
            if cm.body.is_some() {
                for r in into.iter().filter_map(callback) {
                    // A register both read after X and in the body is the output.
                    if cm
                        .candidates
                        .iter()
                        .any(|this_candidate| this_candidate.0 == r)
                        || cm.outputs.iter().any(|this_output| this_output.0 == r)
                    {
                        continue;
                    }
                    // A register the walk writes only past J, by a move, and compares with 0xfe:
                    // the committed hit's kind, which the body reads as it stands (an output, not
                    // something the body is given).
                    let committed_kind = cm.body.is_some_and(|(_, j, _)| {
                        let name = format!("v{r}");
                        let (mut past, mut earlier, mut compared) = (false, false, false);
                        for b in (0..program.blocks.len()).filter(|&b| located[index].walk[b]) {
                            for instruction in &program.blocks[b].insts {
                                let text_result = instruction.machine.text(program.wave64);
                                if instruction.write(Reg::V(r)).is_some() {
                                    if instruction.machine.offset >= j
                                        && text_result.starts_with("v_mov_b32 ")
                                    {
                                        past = true;
                                    } else {
                                        earlier = true;
                                    }
                                }
                                compared |= text_result.starts_with("v_cmp")
                                    && text_result.contains("lit(0x000000fe)")
                                    && text_result.split(", ").any(|item| item.trim() == name);
                            }
                        }
                        past && !earlier && compared
                    });
                    if committed_kind {
                        kinds[index].push(r);
                        // (the candidate's kind then is no register the body is given: it is
                        // listed again below if the body reads it)
                        cm.candidates
                            .retain(|this_candidate| this_candidate.1 != Meaning::HitKind);
                        cm.outputs.push((r, Meaning::HitKind));
                        modified = true;
                        continue;
                    }
                    // (with the committed kind an output, the code past J that selects between it and
                    // the candidate's is the query's own: the candidate's kind is not given)
                    if !kinds[index].is_empty()
                        && cand_classes
                            .iter()
                            .any(|cand_class| cand_class.0 == r && cand_class.1 == Meaning::HitKind)
                    {
                        continue;
                    }
                    let map_or_result = cand_classes
                        .iter()
                        .find(|cand_class| cand_class.0 == r)
                        .map_or(
                            if cm.shifted.contains(&r) && !has_instance {
                                Meaning::Instance
                            } else {
                                Meaning::Zero
                            },
                            |this_cand_classes| this_cand_classes.1,
                        );
                    cm.candidates.push((r, map_or_result));
                    modified = true;
                }
                // The scalars the answer names (the 32-bit form): a part of the candidate
                // instance's node address where the body reads it only in scalar arithmetic
                // (`Meaning::Offset`), else read as 0 (`Meaning::Zero`: the instance's flags).
                if let Some((c, j, _)) = cm.body {
                    let w = &located[index].walk;
                    for item in into.iter().filter_map(|r| match r {
                        Reg::S(n) if *n < VCC => Some(*n),
                        _ => None,
                    }) {
                        if cm.scalars.iter().any(|scalar| scalar.0 == item) {
                            continue;
                        }
                        let arithmetic = (0..program.blocks.len())
                            .filter(|&b| w[b])
                            .flat_map(|b| program.blocks[b].insts.iter())
                            .filter(|this_item| {
                                this_item.machine.offset >= c
                                    && this_item.machine.offset <= j
                                    && this_item.read(Reg::S(item)).is_some()
                            })
                            .all(|this_item| {
                                let name = this_item.name();
                                !name.contains("xor") && !name.starts_with("s_bitcmp")
                            });
                        // (the candidate's instance, kept in a scalar the body only asks whether it
                        // is one: compared in scalars)
                        let compared = (0..program.blocks.len())
                            .filter(|&b| w[b])
                            .flat_map(|b| program.blocks[b].insts.iter())
                            .any(|this_item| {
                                this_item.machine.offset >= c
                                    && this_item.machine.offset <= j
                                    && this_item.read(Reg::S(item)).is_some()
                                    && this_item.name().starts_with("s_cmp")
                            });
                        let has_instance = cm
                            .scalars
                            .iter()
                            .any(|scalar| scalar.1 == Meaning::Instance);
                        cm.scalars.push((
                            item,
                            if compared && !has_instance {
                                Meaning::Instance
                            } else if arithmetic {
                                Meaning::Offset
                            } else {
                                Meaning::Zero
                            },
                        ));
                        cm.scalars
                            .sort_by_key(|scalar| (scalar.1 == Meaning::Instance, scalar.0));
                        modified = true;
                    }
                }
            }
        }
        if !modified {
            if any {
                break;
            }
            any = true;
        }
    }
    if let Err(reason) = &requested {
        lines.push(format!("lanes: not asked: {reason}"));
    }

    // The field loads, with the outputs and candidates as they now stand.
    let settled: Vec<Site> = located
        .iter()
        .zip(&commits)
        .map(|(f, cm)| Site {
            entry: f.entry,
            exit: f.exit,
            test: f.test,
            bottom: f.bottom,
            ray: rays(program, f),
            lane_flags: None,
            view: f.view.map_or(0, |this_view| heap_view(program, this_view)),
            roots: &[],
            flags: 0,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: Box::leak(cm.outputs.clone().into_boxed_slice()),
            loads: &[],
            body: cm.body.map(|(c, j, decision)| Body {
                c,
                j,
                decision,
                commit: if cm.ne {
                    Commit::Ne(0xfe)
                } else {
                    Commit::Eq(u32::MAX)
                },
                candidates: Box::leak(cm.candidates.clone().into_boxed_slice()),
                loads: &[],
                scalars: Box::leak(cm.scalars.clone().into_boxed_slice()),
            }),
            group: &[],
        })
        .collect();
    let mut field_loads = if requested.is_ok() {
        field_loads(program, &located, &settled)
    } else {
        Vec::new()
    };
    let pointers: Vec<Vec<u8>> = settled
        .iter()
        .map(|this_settled| {
            let mut raw_bytes: Vec<u8> = this_settled
                .outputs
                .iter()
                .filter(|o| matches!(o.1, super::Meaning::Hit | super::Meaning::Instance))
                .map(|output| output.0)
                .collect();
            raw_bytes.sort_unstable();
            raw_bytes
        })
        .collect();
    let paired = if field_loads.is_empty() {
        Vec::new()
    } else {
        {
            let everything = vec![true; program.blocks.len()];
            let location = |number: usize| {
                program
                    .blocks
                    .iter()
                    .position(|block| block.offset == number)
            };
            let apart = |a: usize, b: usize| {
                let single = |x: usize, y: usize| match (
                    location(located[x].exit),
                    location(located[y].entry),
                ) {
                    (Some(origin), Some(destination)) => {
                        reach(program, origin, &everything, false)[destination]
                    }
                    _ => true,
                };
                !single(a, b) && !single(b, a)
            };
            pairs(
                &mut field_loads,
                &located,
                &pointers,
                &commits
                    .iter()
                    .map(|this_commit| this_commit.body.is_some())
                    .collect::<Vec<_>>(),
                &apart,
            )
        }
    };
    let mut field_loads_same = 0usize;
    // The whole entry as found, given to the checker that judges the table's entries: accepted, the
    // program's walks could be made host queries from the code alone.
    if requested.is_ok() && !located.is_empty() {
        // Loads the checker's own derivation finds and the finder's did not (it names one at a time,
        // "an unlisted access"): each given to the first site with a body whose pointers it accepts.
        let mut extra: Vec<(usize, usize, super::Field)> = Vec::new();
        let bodied: Vec<usize> = (0..located.len())
            .filter(|&index| commits[index].body.is_some())
            .collect();
        let mut verdict = String::new();
        for _ in 0..24 {
            let all_loads: Vec<usize> = field_loads
                .iter()
                .flat_map(|field_load| field_load.0.iter().chain(&field_load.1).map(|item| item.0))
                .chain(extra.iter().map(|this_extra| this_extra.1))
                .collect();
            let mut missing: Vec<String> = Vec::new();
            let all_outputs =
                env::var("VELO_SITES_DERIVE_ALL_OUTPUTS").is_ok_and(|value| value.trim() == "1");
            let sites: Vec<Site> = located
                .iter()
                .zip(&commits)
                .enumerate()
                .map(|(index, (f, cm))| {
                    let query_result = query(program, f);
                    if query_result.flags.is_none()
                        || query_result.mask.is_none()
                        || query_result.tmin.is_none()
                    {
                        missing.push(format!("site {index}: flags, mask or t min not read"));
                    }
                    let (mut after_x, in_body) =
                        field_loads.get(index).cloned().unwrap_or_default();
                    after_x.extend(
                        extra
                            .iter()
                            .filter(|this_extra| this_extra.0 == index)
                            .map(|this_extra| (this_extra.1, Some(this_extra.2))),
                    );
                    after_x.sort_by_key(|this_after_x| this_after_x.0);
                    if after_x.iter().chain(&in_body).any(|item| item.1.is_none()) {
                        missing.push(format!(
                            "site {index}: a field load whose field is not read"
                        ));
                    }
                    let fields =
                        |l: &[(usize, Option<super::Field>)]| -> &'static [(usize, super::Field)] {
                            Box::leak(
                                l.iter()
                                    .filter_map(|item| item.1.map(|this_item| (item.0, this_item)))
                                    .collect::<Vec<_>>()
                                    .into_boxed_slice(),
                            )
                        };
                    // A load that is a field of some site's hit is no root. Of the rest, the site's view is
                    // that of the root nearest before E, and its roots are that view's.
                    // (nor is one that lies among a site's field loads after its X)
                    // (but a load of a header's +48 is a root wherever it lies)
                    let header = |number: usize| {
                        unique_inst(program, number)
                            .is_some_and(|(b, i)| address_offset(program, b, i).0 == Some(48))
                    };
                    let amid = |number: usize| {
                        !header(number)
                            && field_loads.iter().any(|field_load| {
                                field_load.0.len() > 1
                                    && field_load.0.iter().map(|item| item.0).min() < Some(number)
                                    && Some(number) < field_load.0.iter().map(|item| item.0).max()
                            })
                    };
                    let remainder: Vec<(usize, usize)> = f
                        .root_views
                        .iter()
                        .copied()
                        .filter(|root_view| !all_loads.contains(&root_view.1) && !amid(root_view.1))
                        .collect();
                    let nearest = remainder
                        .iter()
                        .filter(|r| r.1 < f.entry)
                        .max_by_key(|r| r.1)
                        .or_else(|| remainder.iter().min_by_key(|r| r.1))
                        .copied();
                    let view_now = nearest.map(|r| r.0).or(f.view);
                    let mut roots: Vec<usize> = remainder
                        .iter()
                        .filter(|r| Some(r.0) == view_now)
                        .map(|r| r.1)
                        .collect();
                    roots.sort_unstable();
                    roots.dedup();
                    // A root two sites reach is the root of the site it lies nearest before (each
                    // walk loads its own just before it); with another of its own, a site leaves it.
                    let nearest_of = |g: &Found| {
                        let remainder: Vec<(usize, usize)> = g
                            .root_views
                            .iter()
                            .copied()
                            .filter(|root_view| {
                                !all_loads.contains(&root_view.1) && !amid(root_view.1)
                            })
                            .collect();
                        remainder
                            .iter()
                            .filter(|r| r.1 < g.entry)
                            .max_by_key(|r| r.1)
                            .or_else(|| remainder.iter().min_by_key(|r| r.1))
                            .map(|r| r.1)
                    };
                    if roots.len() > 1 {
                        let mine = nearest_of(f);
                        roots.retain(|root| {
                            Some(*root) == mine
                                || !located
                                    .iter()
                                    .any(|g| !ptr::eq(g, f) && nearest_of(g) == Some(*root))
                        });
                    }
                    Site {
                        entry: f.entry,
                        exit: f.exit,
                        test: f.test,
                        bottom: f.bottom,
                        ray: rays(program, f),
                        lane_flags: query_result.lane_flags,
                        view: view_now.map_or(0, |this_view_now| heap_view(program, this_view_now)),
                        roots: Box::leak(roots.into_boxed_slice()),
                        flags: query_result.flags.unwrap_or(0),
                        mask: query_result.mask.unwrap_or(0xff),
                        tmin: match query_result.tmin {
                            Some(Some((register, test))) => Tmin::Reg {
                                reg: register,
                                test,
                            },
                            _ => Tmin::Const(0.0),
                        },
                        outputs: Box::leak(
                            cm.outputs
                                .iter()
                                .copied()
                                // (a walk without a body: a register it writes lane by lane is its
                                // wave stack, `Meaning::Stack`)
                                .map(|output| {
                                    if output.1 == Meaning::Zero
                                        && cm.body.is_none()
                                        && stack(program, f, output.0)
                                    {
                                        (output.0, Meaning::Stack)
                                    } else {
                                        output
                                    }
                                })
                                // (and the registers the commit writes with a meaning though no lane
                                // reads them after X, as the table lists them: experiment)
                                .chain(if all_outputs {
                                    classes[index]
                                        .0
                                        .iter()
                                        .copied()
                                        .filter(|item| {
                                            !cm.outputs.iter().any(|output| output.0 == item.0)
                                        })
                                        .collect::<Vec<_>>()
                                } else {
                                    Vec::new()
                                })
                                .filter(|item| !unread.contains(&item.0))
                                .collect::<Vec<_>>()
                                .into_boxed_slice(),
                        ),
                        loads: fields(&after_x),
                        body: cm.body.map(|(c, j, decision)| Body {
                            c,
                            j,
                            decision,
                            commit: if cm.ne {
                                Commit::Ne(0xfe)
                            } else {
                                Commit::Eq(u32::MAX)
                            },
                            candidates: Box::leak(cm.candidates.clone().into_boxed_slice()),
                            loads: fields(&in_body),
                            scalars: Box::leak(cm.scalars.clone().into_boxed_slice()),
                        }),
                        group: Box::leak(
                            paired
                                .get(index)
                                .cloned()
                                .unwrap_or_default()
                                .into_boxed_slice(),
                        ),
                    }
                })
                .collect();
            let record: &'static Entry = Box::leak(Box::new(Entry {
                hash: digest,
                unread: Box::leak(unread.clone().into_boxed_slice()),
                own_lanes: Box::leak(own_lanes.clone().into_boxed_slice()),
                unrolled: UNROLLED.with(Cell::get),
                sites: Box::leak(sites.into_boxed_slice()),
            }));
            FOUND.with(|f| f.set(Some(record)));
            if !missing.is_empty() {
                verdict = format!("NOT GIVEN: {}", missing.join("; "));
                break;
            }
            let claimed = match super::unrolled(record, program) {
                Ok(t) => t,
                Err(reason) => {
                    verdict = format!("REFUSED: {reason}");
                    break;
                }
            };
            match check_all(record, native, claimed.as_ref().unwrap_or(program)) {
                Ok(chosen_plan) => {
                    // Accepted is not the same as right: the checks do not prove the flags, the
                    // mask or a field's kind. Where the program is in the table, whether the
                    // entry as found is the listed one, field for field.
                    if let Some(this_listed) = listed {
                        let differ: Vec<usize> =
                            (0..record.sites.len().max(this_listed.sites.len()))
                                .filter(|&index| {
                                    (index < record.sites.len())
                                        .then(|| same(record.sites, index, program, false))
                                        != (index < this_listed.sites.len())
                                            .then(|| same(this_listed.sites, index, program, false))
                                })
                                .collect();
                        let remainder = (record.unread, record.own_lanes, record.unrolled)
                            == (
                                this_listed.unread,
                                this_listed.own_lanes,
                                this_listed.unrolled,
                            );
                        lines.push(if differ.is_empty() && remainder {
                            "equal: the entry as found is the listed one".to_string()
                        } else if alike(record, this_listed, program) {
                            "equal: ALIKE: the listed entry but for registers no lane reads (outputs the table lists besides, Zero or unread ones, a scalar read as 0 either way)".to_string()
                        } else {
                            format!("equal: NO, sites that differ {differ:?}{}", if remainder { "" } else { "; unread, own lanes or unrolled differ" })
                        });
                        // (the first site that differs, both ways, word by word)
                        // (the first site that is not alike either, if there is one)
                        let first = differ
                            .iter()
                            .copied()
                            .find(|&this_differ| {
                                this_differ < record.sites.len()
                                    && this_differ < this_listed.sites.len()
                                    && !alike_site(record, this_listed, this_differ, program)
                            })
                            .or(differ.first().copied());
                        if let Some(this_first) = first
                            && this_first < record.sites.len()
                            && this_first < this_listed.sites.len()
                        {
                            // (word by word without the registers' lists where those differ only in
                            // them; then the lists themselves)
                            let (lx, ly) = (
                                same(record.sites, this_first, program, true),
                                same(this_listed.sites, this_first, program, true),
                            );
                            if lx == ly {
                                let (fs, ls) =
                                    (&record.sites[this_first], &this_listed.sites[this_first]);
                                lines.push(format!(
                                    "unequal {this_first}: registers: found outputs {:?} candidates {:?} scalars {:?} | listed outputs {:?} candidates {:?} scalars {:?}",
                                    fs.outputs, fs.body.as_ref().map(|b| b.candidates), fs.body.as_ref().map(|b| b.scalars), ls.outputs, ls.body.as_ref().map(|b| b.candidates), ls.body.as_ref().map(|b| b.scalars)
                                ));
                            }
                            let (x, y) = if lx == ly {
                                (String::new(), String::new())
                            } else {
                                (lx, ly)
                            };
                            let (texts, ys): (Vec<&str>, Vec<&str>) =
                                (x.split(' ').collect(), y.split(' ').collect());
                            let location = texts
                                .iter()
                                .zip(&ys)
                                .position(|(a, b)| a != b)
                                .unwrap_or(texts.len().min(ys.len()));
                            lines.push(format!(
                                "unequal {this_first}: from word {location}: found {} | listed {}",
                                texts[location..]
                                    .iter()
                                    .take(14)
                                    .copied()
                                    .collect::<Vec<_>>()
                                    .join(" "),
                                ys[location..]
                                    .iter()
                                    .take(14)
                                    .copied()
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            ));
                        }
                    }
                    lines.extend(
                        rust(record)
                            .lines()
                            .map(|text_line| format!("entry: {text_line}")),
                    );
                    verdict = format!(
                        "ACCEPTED, {} sites{}",
                        chosen_plan.len(),
                        if extra.is_empty() {
                            String::new()
                        } else {
                            format!(" (loads the checker named: {extra:x?})")
                        }
                    );
                    break;
                }
                Err(reason) => {
                    let named = |mark: &str| {
                        reason
                            .split_once(mark)
                            .and_then(|x| x.1.strip_prefix("0x"))
                            .and_then(|x| {
                                usize::from_str_radix(
                                    x.split(|c: char| !c.is_ascii_hexdigit())
                                        .next()
                                        .unwrap_or(""),
                                    16,
                                )
                                .ok()
                            })
                    };
                    if reason.contains("an unlisted access at")
                        && reason.contains("(global_load_dword)")
                        && let Some(o) = named("an unlisted access at ")
                        && !extra.iter().any(|this_extra| this_extra.1 == o)
                        && let Some(&first) = bodied.first()
                        && let Some((b, i)) = unique_inst(program, o)
                    {
                        // Its field from the constant alone (which base it is made from is not followed
                        // here): none, the instance's index.
                        let field = field_of(address_offset(program, b, i).0, false)
                            .unwrap_or(super::Field::InstanceIndex);
                        extra.push((first, o, field));
                        continue;
                    }
                    if let Some(latest) = extra.last_mut()
                        && named("the load at ") == Some(latest.1)
                        && reason.contains("does not take its address")
                        && let Some(following) = bodied
                            .iter()
                            .copied()
                            .find(|&this_bodied| this_bodied > latest.0)
                    {
                        latest.0 = following;
                        continue;
                    }
                    // A candidate register the lanes also name as read after X: listed as both
                    // it is refused. Taken as not read after X (`Entry::unread`), which is an
                    // assertion (said in a line of its own).
                    if let Some(r) = reason
                        .split_once("meanings: v")
                        .and_then(|x| {
                            x.1.split_once(" is both an output and a candidate register")
                        })
                        .and_then(|x| x.0.parse::<u8>().ok())
                        && !unread.contains(&r)
                    {
                        unread.push(r);
                        unread.sort_unstable();
                        continue;
                    }
                    if let Some(o) = reason
                        .split_once("the first lane's read at 0x")
                        .filter(|item| item.1.contains("nor listed as the lane's own"))
                        .and_then(|x| {
                            usize::from_str_radix(
                                x.1.split(|c: char| !c.is_ascii_hexdigit())
                                    .next()
                                    .unwrap_or(""),
                                16,
                            )
                            .ok()
                        })
                        && !own_lanes.contains(&o)
                        && own_lanes.len() < 16
                    {
                        own_lanes.push(o);
                        own_lanes.sort_unstable();
                        continue;
                    }
                    verdict = format!("REFUSED: {reason}");
                    break;
                }
            }
        }
        lines.push(format!("check: the entry as found: {verdict}"));
        if !unread.is_empty() {
            lines.push(format!("asserted, not shown: v{unread:?} taken as not read after X (candidate registers the lanes name there)"));
        }
        if !own_lanes.is_empty() {
            lines.push(format!("asserted, not shown: the first-lane reads at {own_lanes:x?} taken as each lane's own (a wave64 body)"));
        }
    } else if let Err(reason) = &requested {
        lines.push(format!("check: the entry as found: NOT GIVEN: {reason}"));
    }
    let mut same = 0;
    let mut queries_same = 0;
    let (mut outputs_same, mut loads_same, mut bodies_same, mut candidates_same) =
        (0usize, 0usize, 0usize, 0usize);
    for (index, f) in located.iter().enumerate() {
        let against = match listed {
            None => String::new(),
            Some(record) => match record
                .sites
                .iter()
                .find(|this_site| this_site.entry == f.entry)
            {
                None => " NOT LISTED".into(),
                Some(this_sites) => {
                    let mut differs = Vec::new();
                    if this_sites.exit != f.exit {
                        differs.push(format!("exit {:#x}", this_sites.exit));
                    }
                    if this_sites.test != f.test || this_sites.bottom != f.bottom {
                        differs.push(format!(
                            "test {:#x} bottom {:x?}",
                            this_sites.test, this_sites.bottom
                        ));
                    }
                    if this_sites.ray != rays(program, f) {
                        differs.push(format!("ray {:?}", this_sites.ray));
                    }
                    if f.view.map(|this_view| heap_view(program, this_view))
                        != Some(this_sites.view)
                    {
                        differs.push(format!("view {:#x}", this_sites.view));
                    }
                    if f.roots != this_sites.roots {
                        differs.push(format!("roots {:x?}", this_sites.roots));
                    }
                    if differs.is_empty() {
                        same += 1;
                        " as listed".into()
                    } else {
                        format!(" DIFFERS, listed: {}", differs.join(", "))
                    }
                }
            },
        };
        let query_result = query(program, f);
        let said = match listed.and_then(|this_listed| {
            this_listed
                .sites
                .iter()
                .find(|this_site| this_site.entry == f.entry)
        }) {
            None => String::new(),
            Some(s) => {
                let tmin_same = match (query_result.tmin, s.tmin) {
                    (Some(None), Tmin::Const(c)) => c == 0.0,
                    (Some(Some((register, test))), Tmin::Reg { reg: r, test: t }) => {
                        register == r && test == t
                    }
                    _ => false,
                };
                if query_result.flags == Some(s.flags)
                    && query_result.lane_flags == s.lane_flags
                    && query_result.mask == Some(s.mask)
                    && tmin_same
                {
                    queries_same += 1;
                    " as listed".to_string()
                } else {
                    format!(
                        " DIFFERS, listed: flags {:#x} mask {:#x} tmin {:?}; {}",
                        s.flags, s.mask, s.tmin, query_result.seen
                    )
                }
            }
        };
        let (regs, loads) = after(program, &located, index);
        let said_after = match listed.and_then(|this_listed| {
            this_listed
                .sites
                .iter()
                .find(|this_site| this_site.entry == f.entry)
        }) {
            None => String::new(),
            Some(s) => {
                let mut raw_bytes: Vec<u8> = s.outputs.iter().map(|output| output.0).collect();
                raw_bytes.sort_unstable();
                let mut want_loads: Vec<usize> =
                    s.loads.iter().map(|this_load| this_load.0).collect();
                want_loads.sort_unstable();
                let (a, b) = (raw_bytes == regs, want_loads == loads);
                loads_same += usize::from(b);
                format!(
                    "{}{}",
                    if a {
                        " outputs as listed".to_string()
                    } else {
                        format!(" OUTPUTS DIFFER, listed {raw_bytes:?}")
                    },
                    if b {
                        " loads as listed".to_string()
                    } else {
                        format!(
                            " LOADS DIFFER, listed {want_loads:x?} pair {:?}",
                            s.group.first().copied()
                        )
                    }
                )
            }
        };
        let _ = (regs, said_after);
        let cm = &commits[index];
        let said_commit = match listed.and_then(|this_listed| {
            this_listed
                .sites
                .iter()
                .find(|this_site| this_site.entry == f.entry)
        }) {
            None => String::new(),
            Some(s) => {
                let lookup_key = |l: &[(u8, Meaning)]| -> Vec<String> {
                    let mut texts: Vec<String> = l
                        .iter()
                        .map(|item| format!("{} {:?}", item.0, item.1))
                        .collect();
                    texts.sort();
                    texts
                };
                let body_same = match (&s.body, cm.body) {
                    (None, None) => true,
                    (Some(b), Some((c, j, d))) => {
                        b.c == c
                            && b.j == j
                            && b.decision == d
                            && b.commit
                                == if cm.ne {
                                    Commit::Ne(0xfe)
                                } else {
                                    Commit::Eq(u32::MAX)
                                }
                    }
                    _ => false,
                };
                let out_same = lookup_key(s.outputs) == lookup_key(&cm.outputs);
                let cand_same = s
                    .body
                    .as_ref()
                    .is_none_or(|b| lookup_key(b.candidates) == lookup_key(&cm.candidates));
                bodies_same += usize::from(body_same);
                outputs_same += usize::from(out_same);
                candidates_same += usize::from(cand_same);
                if body_same && out_same && cand_same {
                    " as listed".to_string()
                } else {
                    format!(
                        " DIFFERS{}{}{}; {}",
                        if body_same {
                            String::new()
                        } else {
                            format!(
                                ", listed body {:x?}",
                                s.body.as_ref().map(|b| (b.c, b.j, b.decision, b.commit))
                            )
                        },
                        if out_same {
                            String::new()
                        } else {
                            format!(", listed outputs {:?}", s.outputs)
                        },
                        if cand_same {
                            String::new()
                        } else {
                            format!(
                                ", listed candidates {:?}",
                                s.body.as_ref().map(|b| b.candidates)
                            )
                        },
                        cm.seen
                    )
                }
            }
        };
        if let Some((after_x, in_body)) = field_loads.get(index) {
            let show = |l: &[(usize, Option<super::Field>)]| {
                l.iter()
                    .map(|(o, f)| {
                        format!(
                            "{o:#x} {}",
                            f.map_or_else(|| "?".to_string(), |value| format!("{value:?}"))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let said = match listed.and_then(|this_listed| {
                this_listed
                    .sites
                    .iter()
                    .find(|this_site| this_site.entry == f.entry)
            }) {
                None => String::new(),
                Some(s) => {
                    let expected = |l: &[(usize, super::Field)]| {
                        let mut v: Vec<(usize, Option<super::Field>)> =
                            l.iter().map(|item| (item.0, Some(item.1))).collect();
                        v.sort_by_key(|item| item.0);
                        v
                    };
                    let a = expected(s.loads) == *after_x
                        && paired.get(index).map(Vec::as_slice).unwrap_or(&[]) == s.group;
                    let b = s
                        .body
                        .as_ref()
                        .is_none_or(|content| expected(content.loads) == *in_body);
                    if a && b {
                        field_loads_same += 1;
                        " as listed".to_string()
                    } else {
                        format!(
                            " DIFFERS{}{} pair {:?}",
                            if a {
                                String::new()
                            } else {
                                format!(
                                    ", listed after X [{}]",
                                    s.loads
                                        .iter()
                                        .map(|(o, f)| format!("{o:#x} {f:?}"))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )
                            },
                            if b {
                                String::new()
                            } else {
                                format!(
                                    ", listed in the body [{}]",
                                    s.body.as_ref().map_or_else(String::new, |x| x
                                        .loads
                                        .iter()
                                        .map(|(o, f)| format!("{o:#x} {f:?}"))
                                        .collect::<Vec<_>>()
                                        .join(", "))
                                )
                            },
                            s.group.first().copied()
                        )
                    }
                }
            };
            lines.push(format!(
                "fields {index}: E {:#x} pair {:?} after X [{}] in the body [{}]{said}",
                f.entry,
                paired.get(index),
                show(after_x),
                show(in_body)
            ));
        }
        lines.push(format!("commit {index}: E {:#x} body {:x?} outputs {:?} candidates {:?} loads after {loads:x?}{said_commit}", f.entry, cm.body, cm.outputs, cm.candidates));
        lines.push(format!(
            "query {index}: E {:#x} flags {:x?} mask {:x?} tmin {:x?}{said}",
            f.entry, query_result.flags, query_result.mask, query_result.tmin
        ));
        if query_result.flags.is_none()
            || query_result.mask.is_none()
            || query_result.tmin.is_none()
        {
            lines.push(format!("query {index}: not read: {}", query_result.seen));
        }
        lines.push(format!(
            "site {index}: E {:#x} X {:#x} test {:#x} bottom {:x?} ray {:?} view {:x?} of {:x?} roots {:x?}{against}",
            f.entry, f.exit, f.test, f.bottom, f.ray, f.view, f.views, f.roots
        ));
    }
    for item in &lost {
        lines.push(format!("node test {item:#x}: no walk found around it"));
    }
    let of = match listed {
        Some(record) => format!(
            "; table: {} sites, {same} found as listed, {queries_same} queries as listed, {bodies_same} bodies, {outputs_same} outputs, {candidates_same} candidates, {loads_same} loads, {field_loads_same} field loads",
            record.sites.len()
        ),
        None => "; not in the table".into(),
    };
    lines.push(format!(
        "{} sites found, {} node tests without a walk{of}",
        located.len(),
        lost.len()
    ));
    lines
}

/// An entry as the text of [`super::TABLE`]'s file.
pub(super) fn rust(record: &Entry) -> String {
    use std::fmt::Write;
    let pairs = |l: &[(u8, Meaning)]| {
        l.iter()
            .map(|(r, m)| format!("({r}, Meaning::{m:?})"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let loads = |l: &[(usize, super::Field)]| {
        l.iter()
            .map(|(o, f)| format!("({o:#x}, Field::{f:?})"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut t = String::new();
    let _ = writeln!(t, "Entry {{");
    let _ = writeln!(t, "    hash: {:#x},", record.hash);
    let _ = writeln!(t, "    unread: &{:?},", record.unread);
    let _ = writeln!(t, "    own_lanes: &{:?},", record.own_lanes);
    let _ = writeln!(t, "    unrolled: &{:?},", record.unrolled);
    let _ = writeln!(t, "    sites: &[");
    for site in record.sites {
        let _ = writeln!(t, "        Site {{");
        let _ = writeln!(t, "            entry: {:#x},", site.entry);
        let _ = writeln!(t, "            exit: {:#x},", site.exit);
        let _ = writeln!(t, "            test: {:#x},", site.test);
        let _ = writeln!(
            t,
            "            bottom: {},",
            site.bottom.map_or("None".into(), |this_bottom| format!(
                "Some({this_bottom:#x})"
            ))
        );
        let _ = writeln!(t, "            ray: {:?},", site.ray);
        let _ = writeln!(t, "            view: {:#x},", site.view);
        let _ = writeln!(
            t,
            "            roots: &[{}],",
            site.roots
                .iter()
                .map(|root| format!("{root:#x}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let _ = writeln!(t, "            flags: {:#x},", site.flags);
        let _ = writeln!(t, "            lane_flags: {:?},", site.lane_flags);
        let _ = writeln!(t, "            mask: {:#x},", site.mask);
        let _ = match site.tmin {
            Tmin::Const(c) => writeln!(t, "            tmin: Tmin::Const({c:?}),"),
            Tmin::Reg {
                reg: register,
                test,
            } => writeln!(
                t,
                "            tmin: Tmin::Reg {{ reg: {register}, test: {test:#x} }},"
            ),
        };
        let _ = writeln!(t, "            outputs: &[{}],", pairs(site.outputs));
        let _ = writeln!(t, "            loads: &[{}],", loads(site.loads));
        match &site.body {
            None => {
                let _ = writeln!(t, "            body: None,");
            }
            Some(this_body) => {
                let _ = writeln!(t, "            body: Some(Body {{");
                let _ = writeln!(t, "                c: {:#x},", this_body.c);
                let _ = writeln!(t, "                j: {:#x},", this_body.j);
                let _ = writeln!(t, "                decision: {},", this_body.decision);
                let _ = match this_body.commit {
                    Commit::Eq(v) => {
                        writeln!(t, "                commit: Commit::Eq({v:#x}),")
                    }
                    Commit::Ne(v) => {
                        writeln!(t, "                commit: Commit::Ne({v:#x}),")
                    }
                };
                let _ = writeln!(
                    t,
                    "                candidates: &[{}],",
                    pairs(this_body.candidates)
                );
                let _ = writeln!(t, "                loads: &[{}],", loads(this_body.loads));
                let _ = writeln!(
                    t,
                    "                scalars: &[{}],",
                    this_body
                        .scalars
                        .iter()
                        .map(|(r, m)| format!("({r}, Meaning::{m:?})"))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                let _ = writeln!(t, "            }}),");
            }
        }
        let _ = writeln!(t, "            group: &{:?},", site.group);
        let _ = writeln!(t, "        }},");
    }
    let _ = writeln!(t, "    ],");
    let _ = writeln!(t, "}},");
    t
}

/// Site `k` of `sites` as text with its lists in one order, to compare two entries: C as the
/// start of its block (the table names a body's first block by its offset or by its first
/// instruction, 4 bytes on, where the block begins with a no-op), and a group's loads after X as
/// the group's together (each is listed with one member, either will do).
fn same(sites: &[Site], number: usize, program: &Program, loose: bool) -> String {
    let site = &sites[number];
    // (loose: the registers' lists are compared apart, [`alike`])
    let sorted = |l: &[(u8, Meaning)]| {
        let mut texts: Vec<String> = if loose {
            Vec::new()
        } else {
            l.iter().map(|item| format!("{item:?}")).collect()
        };
        texts.sort();
        texts
    };
    let loads = |l: Vec<(usize, super::Field)>| {
        let mut texts: Vec<String> = l.iter().map(|item| format!("{item:?}")).collect();
        texts.sort();
        texts
    };
    let block_start = |this_number: usize| match unique_inst(program, this_number) {
        Some((b, 0)) => program.blocks[b].offset,
        _ => this_number,
    };
    let content = site.body.as_ref().map(|this_body| {
        format!(
            "{:x} {:x} {} {:?} {:?} {:?} {:?}",
            block_start(this_body.c),
            this_body.j,
            this_body.decision,
            this_body.commit,
            sorted(this_body.candidates),
            loads(this_body.loads.to_vec()),
            sorted(this_body.scalars)
        )
    });
    let mut roots = site.roots.to_vec();
    roots.sort_unstable();
    let mut group = site.group.to_vec();
    group.sort_unstable();
    let together: Vec<(usize, super::Field)> = iter::once(number)
        .chain(site.group.iter().copied())
        .filter_map(|item| sites.get(item))
        .flat_map(|item| item.loads.iter().copied())
        .collect();
    format!(
        "{:x} {:x} {:x} {:?} {:?} {:x} {roots:x?} {:x} {:?} {:x} {:?} {:?} {:?} {content:?} {group:?}",
        site.entry,
        site.exit,
        site.test,
        site.bottom,
        site.ray,
        site.view,
        site.flags,
        site.lane_flags,
        site.mask,
        site.tmin,
        sorted(site.outputs),
        loads(together)
    )
}

/// A view load's place as the table names it: with [`super::HEAP_VIEW`] where the load reads the
/// view heap at an index the program computes (`s_load_dwordx4 d, base, sN`: a register for its
/// offset), which the query then takes its structure from.
fn heap_view(program: &Program, displacement: usize) -> usize {
    let picked = unique_inst(program, displacement).is_some_and(|(b, i)| {
        let text_result = program.blocks[b].insts[i].machine.text(program.wave64);
        text_result.starts_with("s_load_dword")
            && text_result.rsplit(", ").next().is_some_and(|latest| {
                latest.starts_with('s')
                    && latest[1..]
                        .chars()
                        .all(|character| character.is_ascii_digit())
            })
    });
    if picked {
        displacement | HEAP_VIEW
    } else {
        displacement
    }
}

/// Whether the entry as found does what the listed one does, where they are not the same text:
/// everything equal but the registers' lists, and of those
/// - the found outputs with a meaning are listed with that meaning (the table may list more: an
///   output no lane reads after X, which the finder, taking only what the lanes name, leaves out);
/// - outputs of `Zero` and the entry's `unread` registers are not compared (a register the lanes
///   name and the table says is not read: written 0 or left, nothing reads it by the table's word);
/// - the found candidates are listed with their meaning (the table may list more);
/// - the scalars are the same registers, `Instance` where listed so (`Zero` and `Offset` both read 0).
fn alike(located: &Entry, listed: &Entry, program: &Program) -> bool {
    if located.sites.len() != listed.sites.len()
        || located.own_lanes != listed.own_lanes
        || located.unrolled != listed.unrolled
    {
        return false;
    }
    (0..located.sites.len()).all(|index| alike_site(located, listed, index, program))
}

/// [`alike`] for site `k`.
fn alike_site(located: &Entry, listed: &Entry, number: usize, program: &Program) -> bool {
    let within = |first: &[(u8, Meaning)], second: &[(u8, Meaning)]| {
        first
            .iter()
            .filter(|item| item.1 != Meaning::Zero)
            .all(|item| second.contains(item))
    };
    {
        let (f, l) = (&located.sites[number], &listed.sites[number]);
        let bodies = match (&f.body, &l.body) {
            (None, None) => true,
            (Some(fb), Some(lb)) => {
                let registers = |s: &[(u8, Meaning)], flag: bool| {
                    let mut raw_bytes: Vec<u8> = s
                        .iter()
                        .filter(|item| (item.1 == Meaning::Instance) == flag)
                        .map(|item| item.0)
                        .collect();
                    raw_bytes.sort_unstable();
                    raw_bytes
                };
                within(fb.candidates, lb.candidates)
                    && registers(fb.scalars, true) == registers(lb.scalars, true)
                    && registers(fb.scalars, false) == registers(lb.scalars, false)
            }
            _ => false,
        };
        same(located.sites, number, program, true) == same(listed.sites, number, program, true)
            && within(f.outputs, l.outputs)
            && bodies
    }
}

/// A site's ray as the table names it: an element the walk copies into the test's VGPR from a
/// scalar just before the top level's node test (`v_mov_b32 vX, sN` in the test's block, the
/// write that reaches the test) is that scalar's (`RAY_SGPR | N`): the 32-bit form keeps what the
/// whole wave shares in scalars.
fn rays(program: &Program, located: &Found) -> [u16; 7] {
    // (the element's write that reaches the top level's node test, in the test's block)
    let Some((tb, ti)) = unique_inst(program, located.test) else {
        return located.ray.map(u16::from);
    };
    located.ray.map(|this_ray| {
        let latest = program.blocks[tb].insts[..ti]
            .iter()
            .rev()
            .find(|instruction| instruction.write(Reg::V(this_ray)).is_some())
            .map(|instruction| instruction.machine.text(program.wave64));
        let origin = latest.and_then(|this_last| {
            this_last
                .strip_prefix(&format!("v_mov_b32 v{this_ray}, s"))
                .and_then(|value| value.split(' ').next().unwrap_or("").parse::<u8>().ok())
        });
        match origin {
            Some(this_origin) => RAY_SGPR | u16::from(this_origin),
            None => u16::from(this_ray),
        }
    })
}

/// Whether the walk writes `v<reg>` with `v_writelane_b32` (its wave stack: [`super::Meaning::Stack`]).
fn stack(program: &Program, located: &Found, register: u8) -> bool {
    (0..program.blocks.len())
        .filter(|&index| located.walk[index])
        .flat_map(|index| program.blocks[index].insts.iter())
        .any(|item| item.name() == "v_writelane_b32" && item.write(Reg::V(register)).is_some())
}
