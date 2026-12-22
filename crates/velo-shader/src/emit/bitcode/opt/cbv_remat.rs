//! W32 M2 Lever 2 (`VELO_W32_CBV_REMAT`): Zero-ALU constant-bank `cbufferLoadLegacy`
//! and single-op constant-offset integer rematerialization across high-pressure (`>= 120r`)
//! Blackwell `sm_120` hotspots.
//!
//! Strictly bit-exact (`0` ULP) & cold-review hardened:
//! - Class 1 clones ONLY invocation-immutable host constant-bank `dx.op.cbufferLoadLegacy.*`
//!   (`ResBind` class == CBV `2` AND `space == 0` (`cb0` root constants) or `space == 3`
//!   (host flat descriptor table), never writable/volatile guest `space2` buffers) together
//!   with its `Op::Extract` lanes right before the first use in each distant target block.
//! - Class 2 clones single-op integer `Bin(Add|Sub|Or|And|Shl|LShr, base, const)` ONLY when
//!   `base` is ALREADY live through the use position in `use_b` (never extends `base`'s live
//!   range) and the original instruction has no PHI-edge uses (never overlaps a PHI-kept copy).
//! - Both classes reject any `use_b` reachable from itself without revisiting `def_b`
//!   (blocks BOTH deeper natural loops AND irreducible multi-entry cycles).

use crate::det::{HashMap, HashSet};
use std::collections::{BTreeMap, BTreeSet};
use std::mem;

use super::pressure::{HALF_REG, Pressure, natural_loops};
use super::*;

const CLIFF_THRESHOLD: usize = 120 * HALF_REG;

pub(super) fn is_immutable_host_cbv_handle(module: &Module, mut v: V) -> bool {
    let mut hops = 0usize;
    while let V::Inst(instruction) = v {
        if hops >= 4 {
            return false;
        }
        hops += 1;
        match &module.insts[instruction as usize].op {
            Op::Call(f, arguments) => match module.funcs[*f as usize].name.as_str() {
                "dx.op.annotateHandle" => {
                    let Some(&nested) = arguments.get(1) else {
                        return false;
                    };
                    v = nested;
                }
                "dx.op.createHandleFromBinding" => {
                    let Some(&V::Const(c)) = arguments.get(1) else {
                        return false;
                    };
                    let Const::Aggregate(fields) = &module.consts[c as usize].1 else {
                        return false;
                    };
                    // ResBind fields: [lower, upper, space, class].
                    // Class 2 == CBV; restrict strictly to invocation-immutable host spaces:
                    // space 0 (`cb0` root user data) and space 3 (host flat descriptor table).
                    let is_cbv = fields
                        .get(3)
                        .and_then(|&field| module.int_k(V::Const(field)))
                        .is_some_and(|(_, cls)| cls == 2);
                    let is_host_const_space = fields
                        .get(2)
                        .and_then(|&field| module.int_k(V::Const(field)))
                        .is_some_and(|(_, sp)| sp == 0 || sp == 3);
                    return is_cbv && is_host_const_space;
                }
                _ => return false,
            },
            _ => return false,
        }
    }
    false
}

fn is_remat_cbv_load(module: &Module, identifier: u32) -> Option<u32> {
    let Op::Call(f, arguments) = &module.insts[identifier as usize].op else {
        return None;
    };
    if !module.funcs[*f as usize]
        .name
        .starts_with("dx.op.cbufferLoadLegacy.")
    {
        return None;
    }
    if arguments.len() < 3 || module.int_k(arguments[2]).is_none() {
        return None;
    }
    let V::Inst(h_id) = arguments[1] else {
        return None;
    };
    if !is_immutable_host_cbv_handle(module, V::Inst(h_id)) {
        return None;
    }
    Some(h_id)
}

fn is_single_op_const_offset(module: &Module, identifier: u32) -> Option<u32> {
    let instruction = &module.insts[identifier as usize];
    module.int_bits(instruction.ty)?;
    let Op::Bin(operation, left, right, _) = &instruction.op else {
        return None;
    };
    match (operation, left, right) {
        (
            Bin::Add | Bin::Sub | Bin::Or | Bin::And | Bin::Shl | Bin::LShr,
            V::Inst(base),
            V::Const(_),
        ) => Some(*base),
        (Bin::Add | Bin::Or | Bin::And, V::Const(_), V::Inst(base)) => Some(*base),
        _ => None,
    }
}

fn dominates(idom: &[usize], number: usize, mut this_number: usize) -> bool {
    let mut steps = 0usize;
    let n = idom.len();
    while this_number < n && steps <= n {
        if this_number == number {
            return true;
        }
        let following = idom[this_number];
        if following == this_number || following == usize::MAX {
            break;
        }
        this_number = following;
        steps += 1;
    }
    false
}

/// Returns `true` if `use_b` can reach itself again along CFG edges without
/// revisiting `def_b` (blocks both deeper natural loops and irreducible cycles).
pub(super) fn can_revisit_without(module: &Module, use_b: usize, definition_b: usize) -> bool {
    let block_count = module.blocks.len();
    let mut visited = vec![false; block_count];
    let mut stack = Vec::new();
    for &item in successors(module.blocks[use_b].term).iter() {
        if item == use_b {
            return true;
        }
        if item != definition_b && !visited[item] {
            visited[item] = true;
            stack.push(item);
        }
    }
    while let Some(current) = stack.pop() {
        for &item in successors(module.blocks[current].term).iter() {
            if item == use_b {
                return true;
            }
            if item != definition_b && !visited[item] {
                visited[item] = true;
                stack.push(item);
            }
        }
    }
    false
}

impl Module {
    pub(crate) fn pass_w32_cbv_remat(&mut self) -> bool {
        self.pass_w32_cbv_remat_threshold(CLIFF_THRESHOLD)
    }

    pub(crate) fn pass_w32_cbv_remat_threshold(&mut self, cliff_threshold: usize) -> bool {
        if self.blocks.len() < 2 || self.insts.is_empty() {
            return false;
        }
        let Some(pressure) = Pressure::new(self) else {
            return false;
        };
        if pressure.peak < cliff_threshold {
            return false;
        }

        let n_blocks = self.blocks.len();
        let n_instructions = self.insts.len();
        let loops = natural_loops(&pressure.tree);
        let loops_of: Vec<Vec<usize>> = (0..n_blocks)
            .map(|index| {
                (0..loops.len())
                    .filter(|&this_index| loops[this_index][index])
                    .collect()
            })
            .collect();
        let mut revisit_cache: HashMap<(usize, usize), bool> = HashMap::default();
        let mut safe_freq = |definition_b: usize, use_b: usize| -> bool {
            if !loops_of[use_b]
                .iter()
                .all(|item| loops_of[definition_b].binary_search(item).is_ok())
            {
                return false;
            }
            !*revisit_cache
                .entry((use_b, definition_b))
                .or_insert_with(|| can_revisit_without(self, use_b, definition_b))
        };

        // Track which values cross at least one hot block (peak >= CLIFF_THRESHOLD).
        let mut crosses_hot = vec![false; n_instructions];
        for &item in &pressure.tree.order {
            if pressure.peaks[item] >= cliff_threshold {
                for &this_item in &pressure.live_in[item] {
                    if (this_item as usize) < n_instructions {
                        crosses_hot[this_item as usize] = true;
                    }
                }
            }
        }

        // Track values referenced by any Op::Phi (so Class 2 never overlaps a PHI-kept original).
        let mut has_phi_use = vec![false; n_instructions];
        for &item in &pressure.tree.order {
            for &phi_id in &self.blocks[item].phis {
                if let Op::Phi(ref inc) = self.insts[phi_id as usize].op {
                    for &(this_item, _) in inc {
                        if let V::Inst(instruction) = this_item
                            && (instruction as usize) < n_instructions
                        {
                            has_phi_use[instruction as usize] = true;
                        }
                    }
                }
            }
        }

        // Collect per-block non-PHI uses: map (val_id, use_b) -> (first_pos, last_pos).
        let mut non_phi_use_position: HashMap<(u32, usize), (usize, usize)> = HashMap::default();
        for &item in &pressure.tree.order {
            let term_position = self.blocks[item].body.len();
            for (position, &instruction_id) in self.blocks[item].body.iter().enumerate() {
                for_each_operand(&self.insts[instruction_id as usize].op, |v| {
                    if let V::Inst(instruction) = v
                        && (instruction as usize) < n_instructions
                    {
                        non_phi_use_position
                            .entry((instruction, item))
                            .and_modify(|e| {
                                e.0 = e.0.min(position);
                                e.1 = e.1.max(position);
                            })
                            .or_insert((position, position));
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), _, _)) = self.blocks[item].term
                && (u as usize) < n_instructions
            {
                non_phi_use_position
                    .entry((u, item))
                    .and_modify(|e| e.1 = e.1.max(term_position))
                    .or_insert((usize::MAX, term_position));
            }
        }

        // Helper: is `val_id` already live through position `pos` in `use_b` (so cloning at `pos`
        // does not extend `val_id`'s live range inside `use_b`)?
        let live_at_position = |value_id: u32, use_b: usize, position: usize| -> bool {
            let pt = if position == usize::MAX {
                self.blocks[use_b].body.len()
            } else {
                position + 1
            };
            pressure.spans[value_id as usize]
                .iter()
                .any(|(sb, r)| *sb == use_b && r.start <= pt && pt <= r.end)
        };

        // Index Class 1: immutable host CBV loads (`space0`/`space3`) and their Op::Extract children.
        let mut cbv_handle: HashMap<u32, u32> = HashMap::default();
        for index in 0..n_instructions as u32 {
            if pressure.defs[index as usize] != usize::MAX
                && let Some(h_id) = is_remat_cbv_load(self, index)
            {
                cbv_handle.insert(index, h_id);
            }
        }

        // Plan Class 1 clones: (use_b, cb_id) -> (earliest_pos, BTreeSet<(extract_id, lane)>)
        let mut cbv_plans: BTreeMap<(usize, u32), (usize, BTreeSet<(u32, u32)>)> = BTreeMap::new();
        for index in 0..n_instructions as u32 {
            let definition_b = pressure.defs[index as usize];
            if definition_b == usize::MAX || !crosses_hot[index as usize] {
                continue;
            }
            let Op::Extract(V::Inst(cb_id), lane) = self.insts[index as usize].op else {
                continue;
            };
            let Some(&h_id) = cbv_handle.get(&cb_id) else {
                continue;
            };
            let cb_definition_b = pressure.defs[cb_id as usize];
            let h_definition_b = pressure.defs[h_id as usize];
            if cb_definition_b == usize::MAX || h_definition_b == usize::MAX {
                continue;
            }
            for item in &pressure.uses[index as usize] {
                let use_b = item.block;
                if use_b == definition_b || use_b == cb_definition_b {
                    continue;
                }
                if !safe_freq(cb_definition_b, use_b) {
                    continue;
                }
                if !dominates(&pressure.tree.idom, h_definition_b, use_b) {
                    continue;
                }
                // Handle must already be live at use_b (or defined in block 0, zero-cost constant handle).
                if h_definition_b != 0 && !pressure.live_in[use_b].contains(&h_id) {
                    continue;
                }
                let Some(&(first_position, _)) = non_phi_use_position.get(&(index, use_b)) else {
                    continue;
                };
                let record = cbv_plans
                    .entry((use_b, cb_id))
                    .or_insert_with(|| (first_position, BTreeSet::new()));
                record.0 = record.0.min(first_position);
                record.1.insert((index, lane));
            }
        }

        // Plan Class 2 clones: (use_b, bin_id) -> earliest_pos
        let mut bin_plans: BTreeMap<(usize, u32), usize> = BTreeMap::new();
        for index in 0..n_instructions as u32 {
            let definition_b = pressure.defs[index as usize];
            if definition_b == usize::MAX
                || !crosses_hot[index as usize]
                || has_phi_use[index as usize]
            {
                continue;
            }
            let Some(base_id) = is_single_op_const_offset(self, index) else {
                continue;
            };
            let base_definition_b = pressure.defs[base_id as usize];
            if base_definition_b == usize::MAX {
                continue;
            }
            for item in &pressure.uses[index as usize] {
                let use_b = item.block;
                if use_b == definition_b || !safe_freq(definition_b, use_b) {
                    continue;
                }
                if !dominates(&pressure.tree.idom, base_definition_b, use_b) {
                    continue;
                }
                let Some(&(first_position, _)) = non_phi_use_position.get(&(index, use_b)) else {
                    continue;
                };
                // Strict register reduction: base must ALREADY be live through first_pos in use_b!
                if !pressure.live_in[use_b].contains(&base_id)
                    || !live_at_position(base_id, use_b, first_position)
                {
                    continue;
                }
                bin_plans
                    .entry((use_b, index))
                    .and_modify(|e| *e = (*e).min(first_position))
                    .or_insert(first_position);
            }
        }

        // Avoid cloning chained single-op offsets in the same block (keeps every clone 1-hop off root base).
        let planned_bins: HashSet<(usize, u32)> = bin_plans.keys().copied().collect();
        bin_plans.retain(|&(use_b, bin_id), _| {
            is_single_op_const_offset(self, bin_id)
                .is_none_or(|base_id| !planned_bins.contains(&(use_b, base_id)))
        });

        if cbv_plans.is_empty() && bin_plans.is_empty() {
            return false;
        }

        // Materialize clones per block, inserting immediately before earliest use position.
        // Also track each cloned extract's insert position so any cloned bin_inst in the same
        // block using that extract rewrites its operand cleanly (and keeps CBV insert <= bin pos).
        let mut inserts_by_block: BTreeMap<usize, Vec<(usize, Vec<u32>)>> = BTreeMap::new();
        let mut rewrite_map: HashMap<(usize, u32), u32> = HashMap::default();
        let mut cbv_ext_position: HashMap<(usize, u32), usize> = HashMap::default();

        for ((use_b, cb_id), (position, extracts)) in cbv_plans {
            let cb_instruction = self.insts[cb_id as usize].clone();
            let new_cb_id = self.insts.len() as u32;
            self.insts.push(cb_instruction);
            let mut batch = vec![new_cb_id];
            for (ext_id, lane) in extracts {
                let ext_ty = self.insts[ext_id as usize].ty;
                let new_ext_id = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: ext_ty,
                    op: Op::Extract(V::Inst(new_cb_id), lane),
                });
                batch.push(new_ext_id);
                rewrite_map.insert((use_b, ext_id), new_ext_id);
                cbv_ext_position.insert((use_b, ext_id), position);
            }
            inserts_by_block
                .entry(use_b)
                .or_default()
                .push((position, batch));
        }

        for ((use_b, bin_id), position) in bin_plans {
            let mut bin_instruction = self.insts[bin_id as usize].clone();
            // Rewrite operand if it references a cloned CBV extract already inserted at <= pos.
            map_operands(&mut bin_instruction.op, |v| {
                if let V::Inst(instruction) = v
                    && let Some(&rep) = rewrite_map.get(&(use_b, instruction))
                    && cbv_ext_position
                        .get(&(use_b, instruction))
                        .is_some_and(|&ep| ep <= position)
                {
                    V::Inst(rep)
                } else {
                    v
                }
            });
            let new_bin_id = self.insts.len() as u32;
            self.insts.push(bin_instruction);
            rewrite_map.insert((use_b, bin_id), new_bin_id);
            inserts_by_block
                .entry(use_b)
                .or_default()
                .push((position, vec![new_bin_id]));
        }

        // Rewrite non-PHI uses in each touched block and splice cloned instructions in place.
        let mut touched_blks: HashSet<usize> = HashSet::default();
        for &(use_b, _) in rewrite_map.keys() {
            touched_blks.insert(use_b);
        }
        for use_b in touched_blks {
            let old_body = mem::take(&mut self.blocks[use_b].body);
            for &instruction_id in &old_body {
                map_operands(&mut self.insts[instruction_id as usize].op, |v| {
                    if let V::Inst(instruction) = v
                        && let Some(&rep) = rewrite_map.get(&(use_b, instruction))
                    {
                        V::Inst(rep)
                    } else {
                        v
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), t, f)) = self.blocks[use_b].term
                && let Some(&rep) = rewrite_map.get(&(use_b, u))
            {
                self.blocks[use_b].term = Some(Term::CondBr(V::Inst(rep), t, f));
            }
            let mut by_position: BTreeMap<usize, Vec<u32>> = BTreeMap::new();
            if let Some(groups) = inserts_by_block.remove(&use_b) {
                for (position, ids) in groups {
                    by_position.entry(position).or_default().extend(ids);
                }
            }
            let mut new_body = Vec::with_capacity(old_body.len() + 16);
            for (index, instruction_id) in old_body.into_iter().enumerate() {
                if let Some(pre_ids) = by_position.remove(&index) {
                    new_body.extend(pre_ids);
                }
                new_body.push(instruction_id);
            }
            for (_, tail_ids) in by_position {
                new_body.extend(tail_ids);
            }
            self.blocks[use_b].body = new_body;
        }

        self.drop_dead_insts();
        true
    }
}
