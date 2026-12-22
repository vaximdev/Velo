//! A mesh program's own counts in place of the declared maxima
//! (`VELO_MESH_EXACT`, `super::super::meshexact`): the lowering's side.
//!
//! - [`Lower::mesh_counts_at`] runs at the exit of the plan's block D, which
//!   every lane runs once before any export: with `1` it makes the count
//!   call and the culls there; with `report` / `verify` thread 0 of the group
//!   adds the counts to the report buffer.
//! - The exports read the counts there ([`Lower::mesh_check_vertex`],
//!   [`Lower::mesh_check_primitive`] and the guards in `export` /
//!   `emit_indices`).
//! - [`settled`] tallies each program by class and, in verify, lowers the
//!   exact form as well and compares the two.

use super::super::bitcode::{Attr, Bin, Cast, Term, V, pred};
use super::super::meshexact::{self, MeshExact, Shape};
use super::super::shader::{
    MESH_REPORT_BUCKETS, MESH_REPORT_DWORDS, flags, mesh_report_cell as cell,
};
use super::Val;
use super::lower;
use super::{Lower, Lowered, Parts, Why};
use crate::emit::by_hash;

impl Lower<'_> {
    /// Whether the count call and the culls wait for the plan's block
    /// (`VELO_MESH_EXACT=1` and a plan that holds). First drops a plan whose
    /// block lies behind a branch a stripped form left out, or not every
    /// lane runs.
    pub(super) fn mesh_exact_live(&mut self) -> bool {
        if let Some(chosen_plan) = self.mesh_plan {
            let reason = if self
                .inner
                .get(chosen_plan.block)
                .copied()
                .flatten()
                .is_some()
            {
                Some("gone region")
            } else if !self.all_lanes(chosen_plan.block) {
                Some("not every lane")
            } else {
                None
            };
            if let Some(reason) = reason {
                self.mesh_plan = None;
                self.mesh_class = Some(reason);
            }
        }
        self.mesh_mode == MeshExact::Live && self.mesh_plan.is_some()
    }

    /// The count call was made in DXIL block `block`.
    pub(super) fn mesh_counted(&mut self, block: usize) {
        self.mesh_call = Some(block);
        self.mesh_shape.count_calls += 1;
    }

    /// An output write was made in the current block: 0 a vertex output, 1 a
    /// primitive output, 2 indices.
    pub(super) fn mesh_wrote(&mut self, category: u8) {
        self.mesh_writes.push(self.cur);
        match category {
            0 => self.mesh_shape.vertex_stores += 1,
            1 => self.mesh_shape.primitive_stores += 1,
            _ => self.mesh_shape.index_writes += 1,
        }
    }

    /// At the exit of the plan's block (the current block): the program's
    /// own counts, clamped to the declared maxima, and what the mode does
    /// with them.
    pub(super) fn mesh_counts_at(&mut self) -> Result<(), Why> {
        let Some(chosen_plan) = self.mesh_plan else {
            return Ok(());
        };
        let mesh = self.s.mesh.ok_or("mesh counts outside a mesh program")?;
        let counts = match (
            self.i32_of(chosen_plan.vertices),
            self.i32_of(chosen_plan.primitives),
        ) {
            (Ok(v), Ok(p)) => Some((v, p)),
            _ => None,
        };
        let Some((vr, pr)) = counts else {
            // No value to take: the maxima, as without the switch (the call here
            // with mode 1, where the entry block has none).
            self.mesh_plan = None;
            self.mesh_class = Some("count value missing");
            if self.mesh_mode == MeshExact::Live {
                let void = self.s.t.void;
                let (v, p) = (
                    self.s.m.i32(mesh.max_vertices),
                    self.s.m.i32(mesh.max_primitives),
                );
                let current = self.cur;
                self.s.op(
                    current,
                    "setMeshOutputCounts",
                    Attr::NoUnwind,
                    void,
                    168,
                    &[v, p],
                );
                self.mesh_counted(current);
                self.mesh_pre_cull(mesh, p, false);
            } else if self.mesh_mode.counts() {
                self.mesh_fallback_group();
            }
            return Ok(());
        };
        let current = self.cur;
        let (mv, mp) = (
            self.s.m.i32(mesh.max_vertices),
            self.s.m.i32(mesh.max_primitives),
        );
        let v_in = self.s.m.cmp(current, pred::IULT, vr, mv);
        let select_result = self.s.m.select(current, v_in, vr, mv);
        let p_in = self.s.m.cmp(current, pred::IULT, pr, mp);
        let result = self.s.m.select(current, p_in, pr, mp);
        self.mesh_counts = Some((select_result, result));
        match self.mesh_mode {
            MeshExact::Live => {
                let void = self.s.t.void;
                self.s.op(
                    current,
                    "setMeshOutputCounts",
                    Attr::NoUnwind,
                    void,
                    168,
                    &[select_result, result],
                );
                self.mesh_counted(current);
                self.s.m.exact_mesh_counts = true;
                // the culls of the primitives below the count, before any lane exports its own
                self.mesh_pre_cull(mesh, result, true);
            }
            MeshExact::Report | MeshExact::Verify => {
                let verify = self.mesh_mode == MeshExact::Verify;
                let flat = self.mesh_thread();
                let z = self.s.m.i32(0);
                let first = self.s.m.cmp(self.cur, pred::EQ, flat, z);
                let location = self.begin_guarded(Some(first));
                let single = self.s.m.i32(1);
                self.mesh_add(cell::GROUPS, single);
                self.mesh_add(cell::VERTICES, select_result);
                self.mesh_add(cell::VERTICES_DECLARED, mv);
                self.mesh_add(cell::PRIMITIVES, result);
                self.mesh_add(cell::PRIMITIVES_DECLARED, mp);
                if verify {
                    let current = self.cur;
                    let ov = self.s.m.cmp(current, pred::IUGT, vr, mv);
                    let opr = self.s.m.cmp(current, pred::IUGT, pr, mp);
                    let over = self.s.m.bin(current, Bin::Or, ov, opr);
                    let over = self.s.m.cast(current, Cast::ZExt, over, self.s.t.i32);
                    self.mesh_add(cell::OVER_MAX, over);
                }
                self.end_guarded(location, &[]);
                if verify {
                    // the counts the same in every lane of each host wave
                    let (c, i1t) = (self.cur, self.s.t.i1);
                    let ev =
                        self.s
                            .op(c, "waveActiveAllEqual.i32", Attr::NoUnwind, i1t, 115, &[vr]);
                    let ep =
                        self.s
                            .op(c, "waveActiveAllEqual.i32", Attr::NoUnwind, i1t, 115, &[pr]);
                    let fl = self
                        .s
                        .op(c, "waveIsFirstLane", Attr::NoUnwind, i1t, 110, &[]);
                    self.s.flags |= flags::WAVE_OPS;
                    let bool_result = self.s.m.bool(true);
                    let eq = self.s.m.bin(c, Bin::And, ev, ep);
                    let ne = self.s.m.bin(c, Bin::Xor, eq, bool_result);
                    let bad = self.s.m.bin(c, Bin::And, ne, fl);
                    self.mesh_add_if(bad, cell::UNEQUAL);
                }
            }
            MeshExact::Off => {}
        }
        Ok(())
    }

    /// Report / verify, a program without a plan: thread 0 counts its group.
    pub(super) fn mesh_fallback_group(&mut self) {
        let flat = self.mesh_thread();
        let z = self.s.m.i32(0);
        let first = self.s.m.cmp(self.cur, pred::EQ, flat, z);
        self.mesh_add_if(first, cell::FALLBACK_GROUPS);
    }

    /// Verify, at a lane's position export (inside its guard): counted if
    /// the lane is at or past the vertex count.
    pub(super) fn mesh_check_vertex(&mut self, flat: V) {
        let Some((v, _)) = self.mesh_counts else {
            return;
        };
        if self.mesh_mode != MeshExact::Verify {
            return;
        }
        let past = self.s.m.cmp(self.cur, pred::IUGE, flat, v);
        self.mesh_add_if(past, cell::CUT_VERTICES);
    }

    /// At a lane's primitive export (inside its guard), `culled` today's cull
    /// and `indices` the corners: with `1` the cull also of a primitive
    /// naming a vertex at or past the vertex count; with verify, counted
    /// where such a primitive or one of a lane at or past the primitive
    /// count is not culled. The cull to use.
    pub(super) fn mesh_check_primitive(&mut self, flat: V, culled: V, indices: [V; 3]) -> V {
        let Some((v, p)) = self.mesh_counts else {
            return culled;
        };
        if !matches!(self.mesh_mode, MeshExact::Live | MeshExact::Verify) {
            return culled;
        }
        let current = self.cur;
        let mut past = self.s.m.cmp(current, pred::IUGE, indices[0], v);
        for &item in &indices[1..] {
            let cmp_result = self.s.m.cmp(current, pred::IUGE, item, v);
            past = self.s.m.bin(current, Bin::Or, past, cmp_result);
        }
        if self.mesh_mode == MeshExact::Live {
            return self.s.m.bin(current, Bin::Or, culled, past);
        }
        let bool_result = self.s.m.bool(true);
        let alive = self.s.m.bin(current, Bin::Xor, culled, bool_result);
        let cut_indices = self.s.m.bin(current, Bin::And, alive, past);
        let beyond = self.s.m.cmp(current, pred::IUGE, flat, p);
        let cut_primitive = self.s.m.bin(current, Bin::And, alive, beyond);
        self.mesh_add_if(cut_indices, cell::CUT_INDICES);
        self.mesh_add_if(cut_primitive, cell::CUT_PRIMITIVES);
        culled
    }

    /// The report buffer's handle and this group's bucket's first byte,
    /// made once in the entry block.
    fn mesh_report_at(&mut self) -> (V, V) {
        if let Some(this_mesh_report) = self.mesh_report {
            return this_mesh_report;
        }
        let this_entry = self.s.entry;
        let call_result = self.s.mesh_report_handle(this_entry);
        let Val::I32(group) = self.compute_id("groupId.i32", 94, 0) else {
            unreachable!("a group id is a value")
        };
        let bit_mask = self.s.m.i32(MESH_REPORT_BUCKETS - 1);
        let bucket = self.s.m.bin(this_entry, Bin::And, group, bit_mask);
        let raw_bytes = self.s.m.i32(MESH_REPORT_DWORDS * 4);
        let base = self.s.m.bin(this_entry, Bin::Mul, bucket, raw_bytes);
        self.mesh_report = Some((call_result, base));
        (call_result, base)
    }

    /// Adds `value` to cell `cell` of this group's bucket, in the current block.
    fn mesh_add(&mut self, cell: u32, value: V) {
        let (h, base) = self.mesh_report_at();
        let current = self.cur;
        let i32t = self.s.t.i32;
        let off = self.s.m.i32(cell * 4);
        let location = self.s.m.bin(current, Bin::Add, base, off);
        let (add, iu) = (self.s.m.i32(0), self.s.m.undef(i32t));
        self.s.op(
            current,
            "atomicBinOp.i32",
            Attr::NoUnwind,
            i32t,
            78,
            &[h, add, location, iu, iu, value],
        );
    }

    /// Adds 1 to cell `cell` where `cond` holds.
    fn mesh_add_if(&mut self, condition: V, cell: u32) {
        let location = self.begin_guarded(Some(condition));
        let single = self.s.m.i32(1);
        self.mesh_add(cell, single);
        self.end_guarded(location, &[]);
    }

    /// Verify (the switch, whatever mode this lowering runs in): what
    /// [`settled`] compares. `None` for every other program or mode.
    pub(super) fn mesh_shape_now(&self) -> Option<Shape> {
        let mesh = self.s.mesh?;
        if self.mesh_class.is_none() || meshexact::mesh_exact_setting().0 != MeshExact::Verify {
            return None;
        }
        let mut shape = self.mesh_shape.clone();
        shape.outputs = self.s.outputs.clone();
        shape.prims = self.s.prims.clone();
        shape.max = (mesh.max_vertices, mesh.max_primitives);
        shape.wave = self.s.wave_size;
        shape.dominated = self.mesh_call.is_some_and(|call| {
            let succ: Vec<Vec<usize>> = (0..self.s.m.block_count())
                .map(|index| match self.s.m.term(index) {
                    Some(Term::Br(t)) => vec![t],
                    Some(Term::CondBr(_, t, f)) => vec![t, f],
                    _ => Vec::new(),
                })
                .collect();
            meshexact::dominates_all(&succ, self.s.entry, call, &self.mesh_writes)
        });
        Some(shape)
    }
}

/// A mesh program lowered with the switch set (not verify's second
/// lowering): counted by class; in verify, with a plan, its exact form
/// lowered too and compared (`shape_mismatch` when they differ: other
/// outputs, maxima, wave size, a count call other than one, other numbers
/// of output writes, or an exact call that does not dominate every write;
/// or the exact form not lowered at all).
pub(super) fn settled(pieces: &Parts, lowered: &Lowered) {
    let Some(class) = lowered.mesh_class else {
        return;
    };
    meshexact::tally(class);
    if meshexact::mesh_exact() != MeshExact::Verify || class != "exact" {
        return;
    }
    let Some(mine) = &lowered.mesh_shape else {
        return;
    };
    let another = meshexact::with_mode(MeshExact::Live, || lower(pieces));
    let same = match another {
        Ok(this_other) => {
            this_other.mesh_class == Some("exact")
                && this_other
                    .mesh_shape
                    .as_ref()
                    .is_some_and(|this_mesh_shape| alike(mine, this_mesh_shape))
        }
        Err(_) => false,
    };
    meshexact::tally_shape(same, by_hash::current_hash());
}

/// The maxima form `a` and the exact form `b` of one program agree.
fn alike(shape: &Shape, this_shape: &Shape) -> bool {
    shape.count_calls == 1
        && this_shape.count_calls == 1
        && shape.vertex_stores == this_shape.vertex_stores
        && shape.primitive_stores == this_shape.primitive_stores
        && shape.index_writes == this_shape.index_writes
        && shape.outputs == this_shape.outputs
        && shape.prims == this_shape.prims
        && shape.max == this_shape.max
        && shape.wave == this_shape.wave
        && this_shape.dominated
}
