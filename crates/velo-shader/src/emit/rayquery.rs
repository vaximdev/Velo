//! The synthetic instructions of [`super::super::sites`](crate::emit::sites) as inline DXIL ray queries
//! (`AllocateRayQuery`, `TraceRayInline`, `Proceed`, `CommittedStatus`), and the counting
//! of the sites with a candidate body (diagnostics builds).
//!
//! The query of a site without a candidate body, under the instruction's lane guard:
//!
//! ```text
//! ray valid (no NaN among t min, t max, origin, direction; max(t min, 0) <= t max):
//!     q = AllocateRayQuery(flags); TraceRayInline(q, structure, flags | lane flags, mask, ray)
//!     while Proceed(q) {}      (triangles only, all opaque: no candidate to look at)
//!     hit = CommittedStatus(q) == triangle
//!     t = CommittedRayT(q)    (when an output gives it)
//!     (extended fields: the committed front face, barycentrics, field registers, object-to-
//!     world matrix, and the triangle's corners from the host's copy of its bottom level,
//!     `Lower::committed_corners`, or three square to the ray where there is none)
//! else: a miss
//! ```
//!
//! A site with a candidate body is a loop the program's own control flow makes
//! ([`sites`]' substitution); each synthetic instruction of it does one step, under its
//! lane guard:
//!
//! ```text
//! E (Trace):          q = AllocateRayQuery(flags); traced = guard and ray valid;
//!                     where traced: TraceRayInline(q, ...)
//! P (Proceed):        flag = traced and Proceed(q)        (in every lane)
//! P' (Candidate):     candidate registers and fields from q's candidate getters -> C
//! J (Commit):         where the decision register holds a commit value:
//!                     CommitNonOpaqueTriangleHit(q)        -> P
//! X' (Committed):     outputs and committed fields from q's committed getters, the
//!                     outputs' values at E where it missed -> X
//!                     (extended fields as above)
//! ```

use super::super::sites::{
    self, Kind, Meaning, RTAS_VIEWS, SAMPLE_DWORDS, SAMPLE_SITES, SAMPLES_AT, SAMPLES_KEPT,
    SITE_SAMPLES, SLOT_RT_COUNTS, SLOT_RTAS, Synthetic, Tmin, USER_RTAS,
};
use super::{Attr, Bin, Cast, Inst, Lower, Reg, Term, V, Why, pred};
use crate::emit;
use crate::emit::SHIFT_STRUCTURE;
use crate::emit::SLOT_STRIDES_COUNT;
use crate::native::RootType;
use std::array;

const RAY_QUERY_PROCEED_CAP: u32 = 4095;
const RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES: u32 = 0x200;

fn ray_flags(flag_bits: u32, skip_procedural: bool) -> u32 {
    if skip_procedural {
        flag_bits | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES
    } else {
        flag_bits & !RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES
    }
}

/// The triangle's corner (in the order of its indices) that each of the corner loads' elements
/// 0, 3 and 6 ([`sites::Field::TriangleVertex`]) reads: the title's corner order 0x09 puts its
/// first corner at the second load (element 3), its second at the first, its third at the third,
/// and the code after X makes the geometric normal (element 0 - element 3) x (element 6 -
/// element 3) from them, the triangle's (v1 - v0) x (v2 - v0).
const CORNERS: [usize; 3] = [1, 0, 2];

/// What [`Lower::ray_query`] gives.
struct Traced {
    /// Whether it hit (false in lanes it does not run).
    hit: V,
    /// The committed t (0 where it did not hit), when the site gives it.
    t: Option<V>,
    /// Where the site gives extended fields ([`sites::Site::extended_fields`]): the committed
    /// front face and barycentrics, and the committed field registers' values in
    /// [`sites::Field::slot`] order (false or 0 where it did not run).
    front: Option<V>,
    bary: Option<[V; 2]>,
    committed: Vec<V>,
}

/// A site's structure and ray ([`Lower::site_ray`]).
struct Ray {
    target: RayTarget,
    tmax: V,
    origin: [V; 3],
    direction: [V; 3],
    tmin: V,
    clamp_tmin: bool,
    /// As dwords: origin, direction, t min, t max.
    ray: [V; 8],
    /// For a structure from the view heap ([`sites::Site::heap_view`]): whether its slot is one
    /// of the title's (the lanes whose index lies past them trace nothing, a miss).
    in_heap: Option<V>,
}

enum RayTarget {
    Root(V),
    Heap(V),
}

impl RayTarget {
    fn handle(self, shader: &mut crate::emit::shader::Shader, block: usize) -> V {
        match self {
            Self::Root(raw_handle) => raw_handle,
            Self::Heap(index) => shader.rtas_heap_handle(block, index),
        }
    }
}

/// The query of a site with a candidate body, from its trace at E to its committed hit at
/// X' ([`Kind::Trace`]).
pub(super) struct OpenQuery {
    pub(super) rq: V,
    /// Whether the lane traced (in E's guard, with a valid ray).
    traced: V,
    /// The ray as traced, as dwords: origin, direction, t min, t max.
    ray: [V; 8],
}

impl<'a> Lower<'a> {
    /// A synthetic instruction of [`sites`].
    pub(super) fn synthetic(
        &mut self,
        instruction: &Inst,
        number: usize,
        this_number: usize,
        this_synthetic: Synthetic,
    ) -> Result<(), Why> {
        let site = sites::site(this_synthetic.site).ok_or("a ray-query site not in the table")?;
        match this_synthetic.kind {
            Kind::Init => {
                let zero = self.s.m.i32(0);
                for item in this_synthetic.spares() {
                    self.write_placed(instruction, item, zero, None);
                }
                Ok(())
            }
            Kind::Query => {
                let lock_guard = self.guard(number, this_number)?;
                let ray_query_result =
                    self.ray_query(instruction, this_synthetic, site, lock_guard)?;
                for &(register, meaning) in site.outputs {
                    let output_result =
                        self.output(instruction, register, meaning, &ray_query_result)?;
                    self.write_placed(instruction, Reg::V(register), output_result, lock_guard);
                }
                // (as at X' of a site with a body: 0 where it missed)
                let zero = self.s.m.i32(0);
                for (register, &v) in this_synthetic
                    .committed_fields()
                    .into_iter()
                    .zip(&ray_query_result.committed)
                {
                    let select_result = self.s.m.select(self.cur, ray_query_result.hit, v, zero);
                    self.write_placed(instruction, register, select_result, lock_guard);
                }
                Ok(())
            }
            Kind::Trace => self.ray_trace(instruction, number, this_number, this_synthetic, site),
            Kind::Proceed => self.ray_proceed(instruction, this_synthetic),
            Kind::Candidate => {
                self.ray_candidate(instruction, number, this_number, this_synthetic, site)
            }
            Kind::Commit => self.ray_commit(instruction, number, this_number, this_synthetic, site),
            Kind::Committed => {
                self.ray_committed(instruction, number, this_number, this_synthetic, site)
            }
        }
    }

    /// The value of output `reg` with this meaning after the query `q`, the register's value
    /// at E read from `inst`.
    fn output(
        &mut self,
        instruction: &Inst,
        register: u8,
        meaning: Meaning,
        traced: &Traced,
    ) -> Result<V, Why> {
        let (single, zero) = (self.s.m.i32(1), self.s.m.i32(0));
        let hit = traced.hit;
        let at_e = |l: &mut Self| -> Result<V, Why> {
            let ok_or_result = instruction
                .read(Reg::V(register))
                .ok_or("an unread output register")?;
            l.i32_of(ok_or_result)
        };
        Ok(match meaning {
            Meaning::Hit => self.s.m.select(self.cur, hit, single, zero),
            Meaning::Zero => zero,
            Meaning::CommittedTOrEntry => {
                let record = at_e(self)?;
                let ok_or_result = traced
                    .t
                    .ok_or("a committed-t output without the query's t")?;
                let int = self.as_int(ok_or_result);
                self.s.m.select(self.cur, hit, int, record)
            }
            // (the rest only where the site gives extended fields)
            Meaning::Instance if traced.front.is_some() => {
                self.s.m.select(self.cur, hit, single, zero)
            }
            Meaning::HitKind if traced.front.is_some() => {
                let record = at_e(self)?;
                let category = self.hit_kind(self.cur, traced.front.expect("checked"));
                self.s.m.select(self.cur, hit, category, record)
            }
            Meaning::BaryI | Meaning::BaryJ if traced.bary.is_some() => {
                let record = at_e(self)?;
                let bary = traced.bary.expect("checked")[usize::from(meaning == Meaning::BaryJ)];
                let int = self.as_int(bary);
                self.s.m.select(self.cur, hit, int, record)
            }
            Meaning::Stack => at_e(self)?,
            _ => return Err("an output a query without a candidate body cannot give"),
        })
    }

    /// The query of site `s` in the lanes `guard` lets through ([`Traced`]). Ends in a block
    /// of its own (`self.cur`).
    fn ray_query(
        &mut self,
        instruction: &Inst,
        synthetic: Synthetic,
        site: &sites::Site,
        lock_guard: Option<V>,
    ) -> Result<Traced, Why> {
        let Ray {
            target,
            tmax,
            origin,
            direction,
            tmin,
            clamp_tmin,
            ray: _,
            in_heap,
        } = self.site_ray(instruction, synthetic, site)?;
        let mask_reg = self.mask_register(instruction, site)?;
        let (i1, i32t, f32t) = (self.s.t.i1, self.s.t.i32, self.s.t.f32);
        let fls = self.s.m.bool(false);
        let no_t = self.s.m.f32(0);
        let gate = self.begin_guarded(lock_guard);
        let current = self.cur;
        let (valid, tmin) = self.ray_valid(tmin, clamp_tmin, tmax, origin, direction, in_heap);
        let constant = self
            .s
            .m
            .i32(ray_flags(site.flags, sites::skip_procedural()));
        let lane_flags = self.trace_flags(current, instruction, site, constant)?;
        let (trace, walk, finished, join) = (
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
        );
        self.s
            .m
            .terminate(current, Term::CondBr(valid, trace, join));
        let rq = self.s.op(
            trace,
            "allocateRayQuery",
            Attr::NoUnwind,
            i32t,
            178,
            &[constant],
        );
        let bit_mask = mask_reg.unwrap_or_else(|| self.s.m.i32(site.mask));
        let raw_handle = target.handle(&mut self.s, trace);
        emit_trace_ray_inline(
            &mut self.s,
            trace,
            rq,
            raw_handle,
            lane_flags,
            bit_mask,
            origin,
            tmin,
            direction,
            tmax,
        );
        self.s.m.terminate(trace, Term::Br(walk));
        let (step, following, abort) = (
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
        );
        let total = self.s.m.phi(walk, i32t);
        let at_cap = proceed_at_cap(&mut self.s, walk, total);
        self.s.m.terminate(walk, Term::CondBr(at_cap, abort, step));
        abort_query(&mut self.s, abort, rq);
        self.s.m.terminate(abort, Term::Br(finished));
        let more = self
            .s
            .op(step, "rayQuery_Proceed.i1", Attr::NoUnwind, i1, 180, &[rq]);
        self.s
            .m
            .terminate(step, Term::CondBr(more, following, finished));
        let single = self.s.m.i32(1);
        let incremented = self.s.m.bin(following, Bin::Add, total, single);
        self.s.m.terminate(following, Term::Br(walk));
        let zero = self.s.m.i32(0);
        self.s
            .m
            .set_phi(total, vec![(zero, trace), (incremented, following)]);
        let status = self.s.op(
            finished,
            "rayQuery_StateScalar.i32",
            Attr::NoUnwind,
            i32t,
            184,
            &[rq],
        );
        // (COMMITTED_TRIANGLE_HIT)
        let single = self.s.m.i32(1);
        let hit = self.s.m.cmp(finished, pred::EQ, status, single);
        // The committed hit's getters. With [`sites::committed_guard`] (an Intel card under
        // Windows) they are read in a block of its own that only a committed triangle hit
        // enters, so a lane that missed never calls a `Committed*` getter.
        let extended = site.extended_fields();
        let guarded = sites::committed_guard() && (site.needs_t() || extended);
        let location = if guarded {
            let on_hit = self.s.m.new_block();
            self.s
                .m
                .terminate(finished, Term::CondBr(hit, on_hit, join));
            on_hit
        } else {
            finished
        };
        // (CommittedRayT)
        let then_result = site.needs_t().then(|| {
            self.s.op(
                location,
                "rayQuery_StateScalar.f32",
                Attr::NoUnwind,
                f32t,
                200,
                &[rq],
            )
        });
        // Extended fields: the committed front face, barycentrics, field registers, matrix
        // (CommittedObjectToWorld3x4, row by row) and stand-in corners, as dwords.
        let front = extended.then(|| {
            self.s.op(
                location,
                "rayQuery_StateScalar.i1",
                Attr::NoUnwind,
                i1,
                192,
                &[rq],
            )
        });
        let bary = extended.then(|| self.query_barycentrics(location, rq, true));
        let mut committed = Vec::new();
        self.cur = location;
        if extended {
            let geometry;
            (committed, geometry) = self.query_fields(location, rq, true);
            let resource_view = self.view_index(synthetic, site)?.0;
            let triangle = [committed[2], geometry, committed[4]];
            committed.extend(self.matrix_and_corners(site, rq, hit, resource_view, triangle));
        }
        // (the corners' reads end in a block of their own)
        let finish = self.cur;
        self.s.m.terminate(finish, Term::Br(join));
        self.cur = join;
        // Each value joined with its own where the ray was not traced (and, guarded, where it missed).
        let mut values = Vec::new();
        let mut join_value = |l: &mut Self, v: V, none: V| {
            let type_id = l.s.m.type_of(v);
            let phi = l.s.m.phi(join, type_id);
            let mut incoming = vec![(v, finish)];
            if guarded {
                incoming.push((none, finished));
            }
            incoming.push((none, current));
            l.s.m.set_phi(phi, incoming);
            values.push((phi, none));
        };
        // (guarded: the hit block is entered only on a hit)
        let hit_there = if guarded { self.s.m.bool(true) } else { hit };
        join_value(self, hit_there, fls);
        if let Some(this_then_result) = then_result {
            join_value(self, this_then_result, no_t);
        }
        if let Some(front) = front {
            join_value(self, front, fls);
        }
        for &item in bary.iter().flatten() {
            join_value(self, item, no_t);
        }
        for &item in &committed {
            let zero = self.s.m.i32(0);
            join_value(self, item, zero);
        }
        let mut output = self.end_guarded(gate, &values).into_iter();
        let mut following = || output.next().expect("one value each");
        let hit = following();
        let map_result = then_result.map(|_| following());
        let front = front.map(|_| following());
        let bary = bary.map(|_| [following(), following()]);
        let committed = committed.iter().map(|_| following()).collect();
        Ok(Traced {
            hit,
            t: map_result,
            front,
            bary,
            committed,
        })
    }

    /// The instance mask of the site's query where an SGPR holds it ([`sites::MASK_SGPR`]):
    /// its value as `inst` (at E) reads it, in `self.cur`; `None`: the table's constant.
    fn mask_register(&mut self, instruction: &Inst, site: &sites::Site) -> Result<Option<V>, Why> {
        if site.mask & sites::MASK_SGPR == 0 {
            return Ok(None);
        }
        let ok_or_result = instruction
            .read(Reg::S(site.mask as u8))
            .ok_or("an unread instance-mask register")?;
        self.i32_of(ok_or_result).map(Some)
    }

    /// The extended committed fields after the five ([`sites::Site::extended_fields`]), as
    /// dwords from block `self.cur`: the object-to-world matrix (`CommittedObjectToWorld3x4`,
    /// row by row) and the triangle's corners ([`Self::committed_corners`]). Ends in a block
    /// of its own.
    fn matrix_and_corners(
        &mut self,
        site: &sites::Site,
        rq: V,
        hit: V,
        resource_view: u32,
        triangle: [V; 3],
    ) -> Vec<V> {
        let (i32t, f32t) = (self.s.t.i32, self.s.t.f32);
        let current = self.cur;
        let mut floats = Vec::with_capacity(21);
        for table_row in 0..3 {
            for column in 0..4 {
                let (r, k) = (self.s.m.i32(table_row), self.s.m.i8(column));
                floats.push(self.s.op(
                    current,
                    "rayQuery_StateMatrix.f32",
                    Attr::NoUnwind,
                    f32t,
                    188,
                    &[rq, r, k],
                ));
            }
        }
        let corners = if site.needs_triangle_vertices() {
            self.committed_corners(rq, hit, resource_view, triangle)
        } else {
            [self.s.m.f32(0); 9]
        };
        floats.extend(corners);
        let this_current = self.cur;
        floats
            .into_iter()
            .map(|float| self.s.m.cast(this_current, Cast::Bitcast, float, i32t))
            .collect()
    }

    /// The committed triangle's corners in the bottom level's space, as nine floats in the
    /// order of the loads' elements ([`sites::Field::TriangleVertex`] 0, 3, 6: the triangle's
    /// second, first and third corner, where the title's corner order 0x09 puts them), from
    /// block `self.cur`, where the query `rq` hit (`hit`): the host's copy of the bottom
    /// level's positions (`velo-gpu` `rt`'s pool, [`sites::SLOT_POOL`]: dword 0 the geometries
    /// G, dwords 1 to G each geometry's first triangle, dword G + 1 the triangles, then 36
    /// bytes a triangle, its corners in the order of its indices), found through the instance
    /// array of the top level bound to structure view `view` ([`sites::SLOT_INSTANCES`]: the
    /// copy's byte offset in the pool for each instance index, or all ones for none). Where
    /// there is none (no hit, an instance whose bottom level has no copy, a geometry or
    /// triangle past the copy's counts), the stand-in corners ([`PoolQuery::synthetic_triangle`]).
    /// Nothing is read unless the counts before it say it is in the copy. Ends in a block of
    /// its own (`self.cur`).
    fn committed_corners(&mut self, rq: V, hit: V, resource_view: u32, triangle: [V; 3]) -> [V; 9] {
        if sites::triangle_positions_6_10() || sites::nvapi_op98() {
            let current = self.cur;
            let (fetch, join) = (self.s.m.new_block(), self.s.m.new_block());
            self.s.m.terminate(current, Term::CondBr(hit, fetch, join));
            let corners = if sites::nvapi_op98() {
                nvapi_op98_triangle_positions(&mut self.s, fetch, rq)
            } else {
                native_triangle_positions(&mut self.s, fetch, rq)
            };
            self.s.m.terminate(fetch, Term::Br(join));
            self.cur = join;
            let zero = self.s.m.f32(0);
            return corners.map(|corner| {
                let phi = self.s.m.phi(join, self.s.t.f32);
                self.s
                    .m
                    .set_phi(phi, vec![(corner, fetch), (zero, current)]);
                phi
            });
        }
        let mut query = PoolQuery {
            s: &mut self.s,
            cur: self.cur,
        };
        let corners = query.pool_triangle_positions(rq, hit, resource_view, triangle);
        self.cur = query.cur;
        corners
    }
}

struct PoolQuery<'a> {
    s: &'a mut crate::emit::shader::Shader,
    cur: usize,
}

impl PoolQuery<'_> {
    fn pool_triangle_positions(
        &mut self,
        rq: V,
        hit: V,
        resource_view: u32,
        [index, geometry, primitive]: [V; 3],
    ) -> [V; 9] {
        let (i32t, f32t) = (self.s.t.i32, self.s.t.f32);
        let current = self.cur;
        let array = self
            .s
            .root_uav_handle(sites::SLOT_INSTANCES + resource_view as u8);
        let pool = self.s.root_uav_handle(sites::SLOT_POOL);
        let (undef, alignment) = (self.s.m.undef(i32t), self.s.m.i32(4));
        let mut load = |l: &mut Self, block: usize, raw_handle: V, byte: V, number: u8| -> Vec<V> {
            let bit_mask = l.s.m.i8((1u8 << number) - 1);
            let operation_result = l.s.op(
                block,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                l.s.t.res_ret,
                139,
                &[raw_handle, byte, undef, bit_mask, alignment],
            );
            (0..u32::from(number))
                .map(|this_index| l.s.m.extract(block, operation_result, this_index))
                .collect()
        };
        let dword =
            |l: &mut Self,
             block: usize,
             raw_handle: V,
             byte: V,
             load: &mut dyn FnMut(&mut Self, usize, V, V, u8) -> Vec<V>| {
                let f = load(l, block, raw_handle, byte, 1)[0];
                l.s.m.cast(block, Cast::Bitcast, f, i32t)
            };
        let (instance, header, extent, read, none, join) = (
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
        );
        self.s
            .m
            .terminate(current, Term::CondBr(hit, instance, none));
        let four = self.s.m.i32(4);
        // The copy's offset: the instance array's dword of the committed instance index.
        let byte = self.s.m.bin(instance, Bin::Mul, index, four);
        let location = dword(self, instance, array, byte, &mut load);
        // (all ones is no copy; its counts lie below the 2 GiB of the corners' reads too)
        let early = self.s.m.i32(0x7fff_0000);
        let has = self.s.m.cmp(instance, pred::IULT, location, early);
        self.s
            .m
            .terminate(instance, Term::CondBr(has, header, none));
        // Its geometries, the committed geometry among them.
        let geometries = dword(self, header, pool, location, &mut load);
        let in_copy = self.s.m.cmp(header, pred::IULT, geometry, geometries);
        self.s
            .m
            .terminate(header, Term::CondBr(in_copy, extent, none));
        // The geometry's first triangle and the copy's triangles, the committed one among them.
        let single = self.s.m.i32(1);
        let bin_result = self.s.m.bin(extent, Bin::Add, geometry, single);
        let bin_result = self.s.m.bin(extent, Bin::Mul, bin_result, four);
        let bin_result = self.s.m.bin(extent, Bin::Add, location, bin_result);
        let first = dword(self, extent, pool, bin_result, &mut load);
        let result = self.s.m.bin(extent, Bin::Add, geometries, single);
        let result = self.s.m.bin(extent, Bin::Mul, result, four);
        let result = self.s.m.bin(extent, Bin::Add, location, result);
        let triangles = dword(self, extent, pool, result, &mut load);
        let triangle = self.s.m.bin(extent, Bin::Add, first, primitive);
        let in_copy = self.s.m.cmp(extent, pred::IULT, triangle, triangles);
        // Its corners: 36 bytes a triangle after the 4 (G + 2) of the counts; below the 2 GiB
        // every buffer offset is held under (`Shader::op`), as a pool past 2 GiB
        // may put them.
        let two = self.s.m.i32(2);
        let area = self.s.m.bin(extent, Bin::Add, geometries, two);
        let area = self.s.m.bin(extent, Bin::Mul, area, four);
        let area = self.s.m.bin(extent, Bin::Add, location, area);
        let stride = self.s.m.i32(36);
        let tri = self.s.m.bin(extent, Bin::Mul, triangle, stride);
        let tri = self.s.m.bin(extent, Bin::Add, area, tri);
        let most = self.s.m.i32(0x7fff_ffc0 - 36);
        let below = self.s.m.cmp(extent, pred::IULE, tri, most);
        let in_copy = self.s.m.bin(extent, Bin::And, in_copy, below);
        self.s
            .m
            .terminate(extent, Term::CondBr(in_copy, read, none));
        let mut corners = Vec::with_capacity(3);
        for this_index in 0..3u32 {
            let off = self.s.m.i32(12 * this_index);
            let byte = self.s.m.bin(read, Bin::Add, tri, off);
            corners.push(load(self, read, pool, byte, 3));
        }
        self.s.m.terminate(read, Term::Br(join));
        let real: Vec<V> = CORNERS
            .iter()
            .flat_map(|&corner| corners[corner].clone())
            .collect();
        let stand_in = self.synthetic_triangle(none, rq);
        self.s.m.terminate(none, Term::Br(join));
        self.cur = join;
        array::from_fn(|k| {
            let phi = self.s.m.phi(join, f32t);
            self.s
                .m
                .set_phi(phi, vec![(real[k], read), (stand_in[k], none)]);
            phi
        })
    }

    /// Three object-space corners, as nine floats in the order of the loads' elements
    /// ([`sites::Field::TriangleVertex`] 0, 3, 6), that stand in for the committed triangle's
    /// where the host has no copy of them (`Lower::committed_corners`),
    /// in block `c`: 0, A and B, where A and B complete the committed object-space ray
    /// direction's unit vector n to an orthonormal basis with A x B = n (Duff et al.,
    /// "Building an Orthonormal Basis, Revisited", 2017; branchless). The title's normal from
    /// the corners p, q, r its three loads give is (p - q) x (r - q) (q its triangle's first
    /// corner, p the second, r the third): here -A x (B - A) = -n, facing the ray's origin as
    /// a front face's does, which the title then turns by the hit kind. A direction of no
    /// length (or not finite) gives three zero corners.
    fn synthetic_triangle(&mut self, number: usize, rq: V) -> [V; 9] {
        let f32t = self.s.t.f32;
        let zero = self.s.m.f32(0);
        let single = self.s.m.f32(1.0f32.to_bits());
        let minus_one = self.s.m.f32((-1.0f32).to_bits());
        let infinity = self.s.m.f32(f32::INFINITY.to_bits());
        let least = self.s.m.f32(1.0e-30f32.to_bits());
        // (CommittedObjectRayDirection)
        let from_fn_result: [V; 3] = array::from_fn(|k| {
            let i8_result = self.s.m.i8(k as u8);
            self.s.op(
                number,
                "rayQuery_StateVector.f32",
                Attr::NoUnwind,
                f32t,
                212,
                &[rq, i8_result],
            )
        });
        let mut len2 = zero;
        for item in from_fn_result {
            let square = self.s.m.bin(number, Bin::Mul, item, item);
            len2 = self.s.m.bin(number, Bin::Add, len2, square);
        }
        let positive = self.s.m.cmp(number, pred::OGT, len2, zero);
        let finite = self.s.m.cmp(number, pred::OLT, len2, infinity);
        let valid = self.s.m.bin(number, Bin::And, positive, finite);
        let small = self.s.m.cmp(number, pred::OLT, len2, least);
        let safe = self.s.m.select(number, small, least, len2);
        // (Rsqrt)
        let rsqrt = self
            .s
            .op(number, "unary.f32", Attr::ReadNone, f32t, 25, &[safe]);
        let factor = self.s.m.select(number, valid, rsqrt, zero);
        let map_result = from_fn_result.map(|item| {
            let select_result = self.s.m.select(number, valid, item, zero);
            self.s.m.bin(number, Bin::Mul, select_result, factor)
        });
        // sign = n.z >= 0 ? 1 : -1; a = -1 / (sign + n.z); b = n.x n.y a;
        // A = (1 + sign n.x^2 a, sign b, -sign n.x); B = (b, sign + n.y^2 a, -n.y)
        let nonnegative = self.s.m.cmp(number, pred::OGE, map_result[2], zero);
        let sign = self.s.m.select(number, nonnegative, single, minus_one);
        let denominator = self.s.m.bin(number, Bin::Add, sign, map_result[2]);
        // (SDiv of floats: fdiv)
        let bin_result = self.s.m.bin(number, Bin::SDiv, minus_one, denominator);
        let xy = self.s.m.bin(number, Bin::Mul, map_result[0], map_result[1]);
        let result = self.s.m.bin(number, Bin::Mul, xy, bin_result);
        let xx = self.s.m.bin(number, Bin::Mul, map_result[0], map_result[0]);
        let xxa = self.s.m.bin(number, Bin::Mul, xx, bin_result);
        let yy = self.s.m.bin(number, Bin::Mul, map_result[1], map_result[1]);
        let yya = self.s.m.bin(number, Bin::Mul, yy, bin_result);
        let sign_xxa = self.s.m.bin(number, Bin::Mul, sign, xxa);
        let a_x = self.s.m.bin(number, Bin::Add, single, sign_xxa);
        let a_y = self.s.m.bin(number, Bin::Mul, sign, result);
        let sign_x = self.s.m.bin(number, Bin::Mul, sign, map_result[0]);
        let a_z = self.s.m.bin(number, Bin::Sub, zero, sign_x);
        let b_y = self.s.m.bin(number, Bin::Add, sign, yya);
        let b_z = self.s.m.bin(number, Bin::Sub, zero, map_result[1]);
        [zero, zero, zero, a_x, a_y, a_z, result, b_y, b_z]
    }
}

impl<'a> Lower<'a> {
    /// The structure view `k` of site `s` ([`SLOT_RTAS`]): the place of its descriptor (root
    /// slot and dword) among the descriptors of the program's sites' views from tables, in
    /// table order (a descriptor loaded again before another walk is the same view; a view from
    /// the view heap, [`sites::Site::heap_view`], takes no slot); with the descriptor.
    fn view_index(
        &mut self,
        synthetic: Synthetic,
        site: &sites::Site,
    ) -> Result<(u32, u8, u32), Why> {
        let (slot, dword) = self.rtas_view(site.view)?;
        let (_, everything) =
            sites::program_of(synthetic.site).ok_or("a ray-query site not in the table")?;
        let mut views: Vec<(u8, u32)> = Vec::new();
        for another in everything
            .iter()
            .filter(|this_everything| !this_everything.heap_view())
        {
            let rtas_view_result = self.rtas_view(another.view)?;
            if !views.contains(&rtas_view_result) {
                views.push(rtas_view_result);
            }
        }
        let k = views
            .iter()
            .position(|&this_view| this_view == (slot, dword))
            .ok_or("a structure view not among the program's")? as u32;
        if k >= u32::from(RTAS_VIEWS) {
            return Err("more structure views in a program than structure slots");
        }
        Ok((k, slot, dword))
    }

    /// The structure site `s` traces against and its ray, as `inst` (at E) reads them.
    fn site_ray(
        &mut self,
        instruction: &Inst,
        synthetic: Synthetic,
        site: &sites::Site,
    ) -> Result<Ray, Why> {
        let (target, in_heap) = if site.heap_view() {
            self.rtas_heap(site)?
        } else {
            (RayTarget::Root(self.rtas_slot(synthetic, site)?), None)
        };
        let mut bit_pattern = Vec::with_capacity(8);
        for &item in &site.ray {
            let ok_or_result = instruction
                .read(sites::ray_reg(item))
                .ok_or("an unread ray register")?;
            bit_pattern.push(self.i32_of(ok_or_result)?);
        }
        let tmin_bits = match site.tmin {
            Tmin::Const(f) => self.s.m.i32(f.to_bits()),
            Tmin::Reg { reg: register, .. } => {
                let ok_or_result = instruction
                    .read(Reg::V(register))
                    .ok_or("an unread t min register")?;
                self.i32_of(ok_or_result)?
            }
        };
        let clamp_tmin = !matches!(site.tmin, Tmin::Const(f) if !f.is_nan() && f >= 0.0 && !f.is_sign_negative());
        bit_pattern.push(tmin_bits);
        let x: Vec<V> = bit_pattern.iter().map(|&bit| self.as_float(bit)).collect();
        Ok(Ray {
            target,
            tmax: x[0],
            origin: [x[1], x[2], x[3]],
            direction: [x[4], x[5], x[6]],
            tmin: x[7],
            clamp_tmin,
            // (as samples keep it: origin, direction, t min, t max)
            ray: [
                bit_pattern[1],
                bit_pattern[2],
                bit_pattern[3],
                bit_pattern[4],
                bit_pattern[5],
                bit_pattern[6],
                bit_pattern[7],
                bit_pattern[0],
            ],
            in_heap,
        })
    }

    /// The structure the view of site `s` names: the host's, bound at `t<SLOT_RTAS + k>`
    /// ([`Self::view_index`]); the user-data dword tells the host which view that is.
    fn rtas_slot(&mut self, synthetic: Synthetic, site: &sites::Site) -> Result<V, Why> {
        let (k, slot, dword) = self.view_index(synthetic, site)?;
        self.host_word(RootType::Other(USER_RTAS + k), slot, dword);
        Ok(self.s.rtas_handle(SLOT_RTAS + k as u8))
    }

    /// The structure of a site whose view comes from the view heap ([`sites::Site::heap_view`]),
    /// in `self.cur`: the one the heap shows at the slot the view load reads (its descriptor's
    /// index, as a descriptor the program picks there is indexed: clamped to the end of the
    /// title's slots, a null slot), and whether that slot is one of the title's (below the
    /// null slot). The index is the wave's (a scalar load's).
    fn rtas_heap(&mut self, site: &sites::Site) -> Result<(RayTarget, Option<V>), Why> {
        let location = self
            .inst_site(site.view_load())
            .ok_or("a ray-query site's structure view load is gone")?;
        let index = self.heap_index(location, 0, false)?;
        let current = self.cur;
        let limit = emit::view_title_limit();
        let marker = self.shift_at(index);
        // The offline translator has no configured null slot. Keep its metadata read bounded.
        let limit = if limit == 0 {
            SLOT_STRIDES_COUNT
        } else {
            limit
        };
        let in_heap = heap_rtas_valid(&mut self.s, current, index, marker, limit);
        Ok((RayTarget::Heap(index), Some(in_heap)))
    }

    /// The place (block, index) of the instruction at console offset `offset`.
    fn inst_site(&self, displacement: usize) -> Option<(usize, usize)> {
        self.x
            .p
            .blocks
            .iter()
            .enumerate()
            .find_map(|(index, block)| {
                block
                    .insts
                    .iter()
                    .position(|instruction| instruction.machine.offset == displacement)
                    .map(|item| (index, item))
            })
    }

    /// `TraceRayInline`'s flags, in block `c`: the constant flags `flags`, OR the lane-flags
    /// register's value as `inst` (at E) reads it where the site has one.
    fn trace_flags(
        &mut self,
        number: usize,
        instruction: &Inst,
        site: &sites::Site,
        flag_bits: V,
    ) -> Result<V, Why> {
        let Some(register) = site.lane_flags else {
            return Ok(flag_bits);
        };
        let ok_or_result = instruction
            .read(Reg::V(register))
            .ok_or("an unread lane-flags register")?;
        let i32_of_result = self.i32_of(ok_or_result)?;
        let v = if sites::skip_procedural() {
            i32_of_result
        } else {
            let bit_mask = self.s.m.i32(!RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES);
            self.s.m.bin(number, Bin::And, i32_of_result, bit_mask)
        };
        Ok(self.s.m.bin(number, Bin::Or, flag_bits, v))
    }

    /// Whether the ray is valid (every input ordered, `max(tmin, 0.0) <= tmax`, and a structure
    /// from the view heap at one of the title's slots: `in_heap`, [`Ray::in_heap`]), along with
    /// the non-negative `tmin` so `0.0 <= TMin <= TMax` holds unconditionally (in `self.cur`).
    fn ray_valid(
        &mut self,
        tmin: V,
        clamp_tmin: bool,
        tmax: V,
        origin: [V; 3],
        direction: [V; 3],
        in_heap: Option<V>,
    ) -> (V, V) {
        let (mut valid, tmin) = emit_ray_valid(
            &mut self.s,
            self.cur,
            tmin,
            clamp_tmin,
            tmax,
            origin,
            direction,
        );
        if let Some(in_heap) = in_heap {
            let current = self.cur;
            valid = self.s.m.bin(current, Bin::And, valid, in_heap);
        }
        (valid, tmin)
    }

    /// The root parameter slot and table dword of the structure view the scalar load at
    /// `offset` reads (as `Self::view_address` takes it).
    fn rtas_view(&mut self, displacement: usize) -> Result<(u8, u32), Why> {
        let location = self
            .inst_site(displacement)
            .ok_or("a ray-query site's structure view load is gone")?;
        let ok_or_result = self
            .scalar
            .get(&location)
            .copied()
            .ok_or("an untracked structure view load")?;
        let rp = *self
            .x
            .native
            .layout
            .get(ok_or_result.param)
            .ok_or("a structure view not in a table")?;
        if rp.root != RootType::Table
            || ok_or_result.dynamic.is_some()
            || ok_or_result.offset % 32 != 0
        {
            return Err("a structure view not at a fixed place of a table");
        }
        Ok((rp.slot, ok_or_result.offset / 4))
    }

    /// A site with a candidate body, at E: allocates its query and traces the ray in the
    /// lanes of the guard whose ray is valid; diagnostics builds count them.
    fn ray_trace(
        &mut self,
        instruction: &Inst,
        number: usize,
        this_number: usize,
        synthetic: Synthetic,
        site: &sites::Site,
    ) -> Result<(), Why> {
        let lock_guard = self.guard(number, this_number)?;
        let Ray {
            target,
            tmax,
            origin,
            direction,
            tmin,
            clamp_tmin,
            mut ray,
            in_heap,
        } = self.site_ray(instruction, synthetic, site)?;
        let mask_reg = self.mask_register(instruction, site)?;
        let i32t = self.s.t.i32;
        let current = self.cur;
        let flag_bits = self
            .s
            .m
            .i32(ray_flags(site.flags, sites::skip_procedural()));
        let rq = self.s.op(
            current,
            "allocateRayQuery",
            Attr::NoUnwind,
            i32t,
            178,
            &[flag_bits],
        );
        let lane_flags = self.trace_flags(current, instruction, site, flag_bits)?;
        let (valid, tmin) = self.ray_valid(tmin, clamp_tmin, tmax, origin, direction, in_heap);
        ray[6] = self.as_int(tmin);
        let traced = match lock_guard {
            Some(this_lock_guard) => self.s.m.bin(current, Bin::And, this_lock_guard, valid),
            None => valid,
        };
        let (trace, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s
            .m
            .terminate(current, Term::CondBr(traced, trace, join));
        let bit_mask = mask_reg.unwrap_or_else(|| self.s.m.i32(site.mask));
        let raw_handle = target.handle(&mut self.s, trace);
        emit_trace_ray_inline(
            &mut self.s,
            trace,
            rq,
            raw_handle,
            lane_flags,
            bit_mask,
            origin,
            tmin,
            direction,
            tmax,
        );
        if sites::counted() {
            self.body_count(trace, synthetic, 0);
        }
        self.s.m.terminate(trace, Term::Br(join));
        self.cur = join;
        let zero = self.s.m.i32(0);
        self.write_placed(instruction, synthetic.proceed_count(), zero, None);
        self.ray_queries
            .insert(synthetic.site, OpenQuery { rq, traced, ray });
        Ok(())
    }

    /// The query of a site with a candidate body (its [`Kind::Trace`] came first: E
    /// dominates the loop).
    fn open_query(&self, synthetic: Synthetic) -> Result<(V, V, [V; 8]), Why> {
        let ok_or_result = self
            .ray_queries
            .get(&synthetic.site)
            .ok_or("a ray query used before its trace")?;
        Ok((ok_or_result.rq, ok_or_result.traced, ok_or_result.ray))
    }

    /// At the loop head: the proceed flag, 1 where the query has a candidate (in the lanes
    /// that traced), else 0, in every lane; diagnostics builds count the candidates.
    fn ray_proceed(&mut self, instruction: &Inst, synthetic: Synthetic) -> Result<(), Why> {
        let (rq, traced, _) = self.open_query(synthetic)?;
        let (i1, i32t) = (self.s.t.i1, self.s.t.i32);
        let current = self.cur;
        let total = instruction
            .read(synthetic.proceed_count())
            .ok_or("an unread ray-query candidate count")?;
        let total = self.i32_of(total)?;
        let (check, abort, step, option, join) = (
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
        );
        self.s
            .m
            .terminate(current, Term::CondBr(traced, check, join));
        let at_cap = proceed_at_cap(&mut self.s, check, total);
        self.s.m.terminate(check, Term::CondBr(at_cap, abort, step));
        abort_query(&mut self.s, abort, rq);
        self.s.m.terminate(abort, Term::Br(join));
        let more = self
            .s
            .op(step, "rayQuery_Proceed.i1", Attr::NoUnwind, i1, 180, &[rq]);
        self.s.m.terminate(step, Term::CondBr(more, option, join));
        let single = self.s.m.i32(1);
        let following = self.s.m.bin(option, Bin::Add, total, single);
        if sites::counted() {
            self.body_count(option, synthetic, 1);
        }
        self.s.m.terminate(option, Term::Br(join));
        self.cur = join;
        let count_phi = self.s.m.phi(join, i32t);
        self.s.m.set_phi(
            count_phi,
            vec![
                (total, current),
                (total, abort),
                (total, step),
                (following, option),
            ],
        );
        let flag = self.s.m.phi(join, i32t);
        let zero = self.s.m.i32(0);
        self.s.m.set_phi(
            flag,
            vec![
                (zero, current),
                (zero, abort),
                (zero, step),
                (single, option),
            ],
        );
        self.write_placed(instruction, synthetic.proceed_count(), count_phi, None);
        self.write_placed(instruction, synthetic.proceed(), flag, None);
        Ok(())
    }

    /// The field registers' values from the query's getters (`committed`: the committed
    /// hit's, else the candidate's), in [`sites::Field::slot`] order, in block `c`.
    fn query_fields(&mut self, number: usize, rq: V, committed: bool) -> (Vec<V>, V) {
        let i32t = self.s.t.i32;
        // (Candidate / Committed InstanceID, InstanceContributionToHitGroupIndex,
        // InstanceIndex, GeometryIndex, PrimitiveIndex)
        let operations: [(u32, u32); 5] =
            [(202, 208), (214, 215), (201, 207), (203, 209), (204, 210)];
        let mut output = Vec::with_capacity(operations.len());
        let mut geometry = None;
        for (slot, &(option, commit)) in operations.iter().enumerate() {
            let operation = if committed { commit } else { option };
            let mut operation_result = self.s.op(
                number,
                "rayQuery_StateScalar.i32",
                Attr::NoUnwind,
                i32t,
                operation,
                &[rq],
            );
            if slot == 3 {
                geometry = Some(operation_result);
                // (the geometry's word holds its index from bit 8)
                let eight = self.s.m.i32(8);
                operation_result = self.s.m.bin(number, Bin::Shl, operation_result, eight);
            }
            output.push(operation_result);
        }
        (output, geometry.expect("the geometry among the five"))
    }

    /// The triangle's barycentrics (`committed`: the committed hit's), in block `c`.
    fn query_barycentrics(&mut self, number: usize, rq: V, committed: bool) -> [V; 2] {
        let f32t = self.s.t.f32;
        let operation = if committed { 194 } else { 193 };
        let (i, j) = (self.s.m.i8(0), self.s.m.i8(1));
        let bi = self.s.op(
            number,
            "rayQuery_StateVector.f32",
            Attr::NoUnwind,
            f32t,
            operation,
            &[rq, i],
        );
        let bj = self.s.op(
            number,
            "rayQuery_StateVector.f32",
            Attr::NoUnwind,
            f32t,
            operation,
            &[rq, j],
        );
        [bi, bj]
    }

    /// The hit kind of a triangle hit: 0xFE front face, 0xFF back face.
    fn hit_kind(&mut self, number: usize, front: V) -> V {
        let (f, k) = (self.s.m.i32(0xFE), self.s.m.i32(0xFF));
        self.s.m.select(number, front, f, k)
    }

    /// At P', under the guard: the candidate registers and the candidate's field registers.
    fn ray_candidate(
        &mut self,
        instruction: &Inst,
        number: usize,
        this_number: usize,
        synthetic: Synthetic,
        site: &sites::Site,
    ) -> Result<(), Why> {
        let content = site
            .body
            .as_ref()
            .ok_or("a candidate at a site without a body")?;
        let (rq, _, _) = self.open_query(synthetic)?;
        let (i1, f32t) = (self.s.t.i1, self.s.t.f32);
        let lock_guard = self.guard(number, this_number)?;
        let gate = self.begin_guarded(lock_guard);
        let current = self.cur;
        let zero = self.s.m.i32(0);
        let operation_result = self.s.op(
            current,
            "rayQuery_StateScalar.f32",
            Attr::NoUnwind,
            f32t,
            199,
            &[rq],
        );
        let front = self.s.op(
            current,
            "rayQuery_StateScalar.i1",
            Attr::NoUnwind,
            i1,
            191,
            &[rq],
        );
        let bary = content
            .candidates
            .iter()
            .any(|o| matches!(o.1, Meaning::BaryI | Meaning::BaryJ))
            .then(|| self.query_barycentrics(current, rq, false));
        let mut registers = Vec::new();
        let mut values = Vec::new();
        for &(register, meaning) in content.candidates {
            let v = match meaning {
                Meaning::T => self.as_int(operation_result),
                Meaning::HitKind => self.hit_kind(current, front),
                Meaning::Hit | Meaning::Instance => self.s.m.i32(1),
                Meaning::BaryI | Meaning::BaryJ => {
                    let [bi, bj] = bary.ok_or("barycentrics not read")?;
                    self.as_int(if meaning == Meaning::BaryI { bi } else { bj })
                }
                Meaning::Zero => zero,
                Meaning::Facing => {
                    let (plus, minus) = (
                        self.s.m.f32(1.0f32.to_bits()),
                        self.s.m.f32((-1.0f32).to_bits()),
                    );
                    let facing = self.s.m.select(current, front, plus, minus);
                    self.as_int(facing)
                }
                Meaning::CommittedTOrEntry | Meaning::Offset | Meaning::Stack => {
                    return Err("a candidate register the query cannot give");
                }
            };
            registers.push(Reg::V(register));
            values.push((v, zero));
        }
        for (register, v) in synthetic
            .candidate_fields()
            .into_iter()
            .zip(self.query_fields(current, rq, false).0)
        {
            registers.push(register);
            values.push((v, zero));
        }
        let output = self.end_guarded(gate, &values);
        for (register, v) in registers.into_iter().zip(output) {
            self.write_placed(instruction, register, v, lock_guard);
        }
        // The scalar candidates: the instance's pointer 1 (not 0), its node offset 0 (only
        // listed loads' addresses, which the field registers replace, are made of it).
        for &(register, meaning) in content.scalars {
            let i32_result = self.s.m.i32(u32::from(meaning == Meaning::Instance));
            self.write_placed(instruction, Reg::S(register), i32_result, None);
        }
        Ok(())
    }

    /// At J: `CommitNonOpaqueTriangleHit` where the decision register holds the commit
    /// value, under J's guard; diagnostics builds count the commits.
    fn ray_commit(
        &mut self,
        instruction: &Inst,
        number: usize,
        this_number: usize,
        synthetic: Synthetic,
        site: &sites::Site,
    ) -> Result<(), Why> {
        let content = site
            .body
            .as_ref()
            .ok_or("a commit at a site without a body")?;
        let (rq, _, _) = self.open_query(synthetic)?;
        let void = self.s.t.void;
        let lock_guard = self.guard(number, this_number)?;
        let ok_or_result = instruction
            .read(Reg::V(content.decision))
            .ok_or("an unread decision register")?;
        let i32_of_result = self.i32_of(ok_or_result)?;
        let current = self.cur;
        let (p, value) = match content.commit {
            sites::Commit::Eq(k) => (pred::EQ, k),
            sites::Commit::Ne(k) => (pred::NE, k),
        };
        let expected = self.s.m.i32(value);
        let yes = self.s.m.cmp(current, p, i32_of_result, expected);
        let yes = match lock_guard {
            Some(this_lock_guard) => self.s.m.bin(current, Bin::And, this_lock_guard, yes),
            None => yes,
        };
        let (commit, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(current, Term::CondBr(yes, commit, join));
        self.s.op(
            commit,
            "rayQuery_CommitNonOpaqueTriangleHit",
            Attr::NoUnwind,
            void,
            182,
            &[rq],
        );
        if sites::counted() {
            self.body_count(commit, synthetic, 2);
        }
        self.s.m.terminate(commit, Term::Br(join));
        self.cur = join;
        Ok(())
    }

    /// At X', under the guard: the outputs and the committed field registers from the
    /// committed hit, in lanes that traced; a miss elsewhere. Diagnostics builds count the
    /// hits and keep samples of them.
    fn ray_committed(
        &mut self,
        instruction: &Inst,
        number: usize,
        this_number: usize,
        synthetic: Synthetic,
        site: &sites::Site,
    ) -> Result<(), Why> {
        let (rq, traced, ray) = self.open_query(synthetic)?;
        let (i1, i32t, f32t) = (self.s.t.i1, self.s.t.i32, self.s.t.f32);
        let lock_guard = self.guard(number, this_number)?;
        let current = self.cur;
        let run = match lock_guard {
            Some(this_lock_guard) => self.s.m.bin(current, Bin::And, this_lock_guard, traced),
            None => traced,
        };
        let gate = self.begin_guarded(Some(run));
        let this_current = self.cur;
        let status = self.s.op(
            this_current,
            "rayQuery_StateScalar.i32",
            Attr::NoUnwind,
            i32t,
            184,
            &[rq],
        );
        // (COMMITTED_TRIANGLE_HIT)
        let single = self.s.m.i32(1);
        let hit = self.s.m.cmp(this_current, pred::EQ, status, single);
        // With [`sites::committed_guard`] (an Intel card under Windows) the committed
        // hit's getters are in a block of their own that only a committed triangle hit
        // enters, and a miss takes its values at the join; elsewhere they are read in `d`
        // whatever the status, and the fields are selected after.
        let guarded = sites::committed_guard();
        let needs_bary = site
            .outputs
            .iter()
            .any(|o| matches!(o.1, Meaning::BaryI | Meaning::BaryJ));
        let hit_blocks = guarded.then(|| {
            let (on_hit, after_hit) = (self.s.m.new_block(), self.s.m.new_block());
            self.s
                .m
                .terminate(this_current, Term::CondBr(hit, on_hit, after_hit));
            (on_hit, after_hit)
        });
        let location = hit_blocks.map_or(this_current, |(on_hit, _)| on_hit);
        let operation_result = self.s.op(
            location,
            "rayQuery_StateScalar.f32",
            Attr::NoUnwind,
            f32t,
            200,
            &[rq],
        );
        let front = self.s.op(
            location,
            "rayQuery_StateScalar.i1",
            Attr::NoUnwind,
            i1,
            192,
            &[rq],
        );
        let bary = needs_bary.then(|| self.query_barycentrics(location, rq, true));
        let (mut fields, geometry) = self.query_fields(location, rq, true);
        // (a site that gives extended fields: the matrix and the corners after the five)
        let location = if site.extended_fields() {
            let resource_view = self.view_index(synthetic, site)?.0;
            self.cur = location;
            let triangle = [fields[2], geometry, fields[4]];
            fields.extend(self.matrix_and_corners(site, rq, hit, resource_view, triangle));
            self.cur
        } else {
            location
        };
        let (fls, zero, no_t) = (self.s.m.bool(false), self.s.m.i32(0), self.s.m.f32(0));
        let (t, front, geometry, bary, fields) = if let Some((_, after_hit)) = hit_blocks {
            self.s.m.terminate(location, Term::Br(after_hit));
            self.cur = after_hit;
            let m = &mut self.s.m;
            let mut join_phi = |type_id, hv, mv| {
                let phi_result = m.phi(after_hit, type_id);
                m.set_phi(phi_result, vec![(hv, location), (mv, this_current)]);
                phi_result
            };
            let join_phi_result = join_phi(f32t, operation_result, no_t);
            let front = join_phi(i1, front, fls);
            let geometry = join_phi(i32t, geometry, zero);
            let bary = bary.map(|[bi, bj]| [join_phi(f32t, bi, no_t), join_phi(f32t, bj, no_t)]);
            let fields: Vec<V> = fields
                .into_iter()
                .map(|field| join_phi(i32t, field, zero))
                .collect();
            (join_phi_result, front, geometry, bary, fields)
        } else {
            (operation_result, front, geometry, bary, fields)
        };
        let mut values = vec![(hit, fls), (t, no_t), (front, fls), (geometry, zero)];
        values.extend(bary.iter().flatten().map(|&item| (item, no_t)));
        values.extend(fields.iter().map(|&field| (field, zero)));
        let output = self.end_guarded(gate, &values);
        let j = self.cur;
        let (hit, t, front, geometry) = (output[0], self.as_int(output[1]), output[2], output[3]);
        let bary: Vec<V> = output[4..4 + 2 * usize::from(needs_bary)]
            .iter()
            .map(|&item| self.as_int(item))
            .collect();
        let fields: Vec<V> = if guarded {
            output[4 + 2 * usize::from(needs_bary)..].to_vec()
        } else {
            output[4 + 2 * usize::from(needs_bary)..]
                .iter()
                .map(|&item| self.s.m.select(j, hit, item, zero))
                .collect()
        };
        let category = self.hit_kind(j, front);
        let (mut registers, mut vals) = (Vec::new(), Vec::new());
        for &(register, meaning) in site.outputs {
            let at_e = |l: &mut Self| -> Result<V, Why> {
                let ok_or_result = instruction
                    .read(Reg::V(register))
                    .ok_or("an unread output register")?;
                l.i32_of(ok_or_result)
            };
            let v = match meaning {
                Meaning::Hit | Meaning::Instance => self.s.m.select(j, hit, single, zero),
                Meaning::Zero => zero,
                Meaning::CommittedTOrEntry => {
                    let at_e_result = at_e(self)?;
                    self.s.m.select(j, hit, t, at_e_result)
                }
                Meaning::HitKind => {
                    let at_e_result = at_e(self)?;
                    self.s.m.select(j, hit, category, at_e_result)
                }
                Meaning::BaryI | Meaning::BaryJ => {
                    let at_e_result = at_e(self)?;
                    let v = bary[usize::from(meaning == Meaning::BaryJ)];
                    self.s.m.select(j, hit, v, at_e_result)
                }
                Meaning::T | Meaning::Offset | Meaning::Stack | Meaning::Facing => {
                    return Err("an output the committed hit cannot give");
                }
            };
            registers.push(Reg::V(register));
            vals.push(v);
        }
        registers.extend(synthetic.committed_fields());
        vals.extend(fields.iter().copied());
        if sites::counted() {
            let (total, later) = (self.s.m.new_block(), self.s.m.new_block());
            self.s.m.terminate(j, Term::CondBr(hit, total, later));
            self.body_count(total, synthetic, 3);
            self.s.m.terminate(total, Term::Br(later));
            self.cur = later;
            if synthetic.site < SAMPLE_SITES {
                let front = self.s.m.cast(later, Cast::ZExt, front, i32t);
                let [index, identifier, primitive] = [fields[2], fields[0], fields[4]];
                let geometry = self.s.m.select(later, hit, geometry, zero);
                let none = self.s.m.i32(0);
                let record: Vec<V> = ray
                    .iter()
                    .copied()
                    .chain([t, index, identifier, geometry, primitive, front, none, none])
                    .collect();
                self.body_sample(synthetic, hit, &record);
            }
        }
        for (register, value) in registers.into_iter().zip(vals) {
            self.write_placed(instruction, register, value, lock_guard);
        }
        Ok(())
    }

    /// Adds 1 to cell `cell` of site `s`'s counts, in block `block`.
    fn body_count(&mut self, block: usize, synthetic: Synthetic, cell: u32) {
        let i32t = self.s.t.i32;
        let root_uav_handle_result = self.s.root_uav_handle(SLOT_RT_COUNTS);
        let (zero, single) = (self.s.m.i32(0), self.s.m.i32(1));
        let byte = self.s.m.i32((synthetic.site * 4 + cell) * 4);
        let iu = self.s.m.undef(i32t);
        self.s.op(
            block,
            "atomicBinOp.i32",
            Attr::NoUnwind,
            i32t,
            78,
            &[root_uav_handle_result, zero, byte, iu, iu, single],
        );
    }

    /// A site with a candidate body, at X': where it hit, the lane's sample ([`SAMPLES_AT`])
    /// if it is among the first: `record` (the ray, the committed hit's t, instance index,
    /// instance ID, geometry, primitive and front face, two dwords 0).
    fn body_sample(&mut self, synthetic: Synthetic, hit: V, record: &[V]) {
        let (i32t, void) = (self.s.t.i32, self.s.t.void);
        let current = self.cur;
        let area = SAMPLES_AT + synthetic.site * SITE_SAMPLES;
        let (take, store, join) = (
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
        );
        self.s.m.terminate(current, Term::CondBr(hit, take, join));
        let root_uav_handle_result = self.s.root_uav_handle(SLOT_RT_COUNTS);
        let (iu, zero, single, four) = (
            self.s.m.undef(i32t),
            self.s.m.i32(0),
            self.s.m.i32(1),
            self.s.m.i32(4),
        );
        let counter = self.s.m.i32(area * 4);
        let operation_result = self.s.op(
            take,
            "atomicBinOp.i32",
            Attr::NoUnwind,
            i32t,
            78,
            &[root_uav_handle_result, zero, counter, iu, iu, single],
        );
        let limit = self.s.m.i32(SAMPLES_KEPT);
        let space_left = self.s.m.cmp(take, pred::IULT, operation_result, limit);
        self.s
            .m
            .terminate(take, Term::CondBr(space_left, store, join));
        let stride = self.s.m.i32(SAMPLE_DWORDS);
        let first = self.s.m.i32(area + 1);
        let location = self.s.m.bin(store, Bin::Mul, operation_result, stride);
        let location = self.s.m.bin(store, Bin::Add, first, location);
        let location = self.s.m.bin(store, Bin::Mul, location, four);
        let (bit_mask, alignment) = (self.s.m.i8(0xF), self.s.m.i32(4));
        for (index, quad) in record.chunks(4).enumerate() {
            let off = self.s.m.i32(16 * index as u32);
            let byte = self.s.m.bin(store, Bin::Add, location, off);
            let mut arguments = vec![root_uav_handle_result, byte, iu];
            arguments.extend(quad);
            arguments.extend([bit_mask, alignment]);
            self.s.op(
                store,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                void,
                140,
                &arguments,
            );
        }
        self.s.m.terminate(store, Term::Br(join));
        self.cur = join;
    }
}

/// NvGetRayQueryCommittedTriangleObjectPosition: the counter result is the message
/// index, then nine successive counter results carry the float bits in vertex order.
fn nvapi_op98_triangle_positions(
    this_shader: &mut crate::emit::shader::Shader,
    block: usize,
    rq: V,
) -> [V; 9] {
    let (counter, stores) = this_shader.nvapi_handles();
    let inc = this_shader.m.i8(1);
    let flag_bits = this_shader.op(
        block,
        "rayQuery_StateScalar.i32",
        Attr::NoUnwind,
        this_shader.t.i32,
        195,
        &[rq],
    );
    let index = this_shader.op(
        block,
        "bufferUpdateCounter",
        Attr::NoUnwind,
        this_shader.t.i32,
        70,
        &[counter, inc],
    );
    let undef = this_shader.m.undef(this_shader.t.i32);
    let bit_mask = this_shader.m.i8(1);
    let alignment = this_shader.m.i32(4);
    let opcode = this_shader.m.i32(98);
    for (displacement, value) in [(0, opcode), (76, flag_bits)] {
        let displacement = this_shader.m.i32(displacement);
        // The extension protocol requires the unmodified counter token as the index.
        this_shader.dx_op(
            block,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            this_shader.t.void,
            140,
            &[
                stores,
                index,
                displacement,
                value,
                undef,
                undef,
                undef,
                bit_mask,
                alignment,
            ],
        );
    }
    let positions: [V; 9] = array::from_fn(|_| {
        let bit_pattern = this_shader.op(
            block,
            "bufferUpdateCounter",
            Attr::NoUnwind,
            this_shader.t.i32,
            70,
            &[counter, inc],
        );
        this_shader
            .m
            .cast(block, Cast::Bitcast, bit_pattern, this_shader.t.f32)
    });
    array::from_fn(|i| positions[CORNERS[i / 3] * 3 + i % 3])
}

fn native_triangle_positions(
    this_shader: &mut crate::emit::shader::Shader,
    block: usize,
    rq: V,
) -> [V; 9] {
    this_shader.triangle_positions_6_10 = true;
    let type_id = this_shader.m.vector(9, this_shader.t.f32);
    let positions = this_shader.op(
        block,
        "rayQuery_CommittedTriangleObjectPosition.f32",
        Attr::NoUnwind,
        type_id,
        320,
        &[rq],
    );
    array::from_fn(|i| {
        this_shader
            .m
            .extract(block, positions, (CORNERS[i / 3] * 3 + i % 3) as u32)
    })
}

fn heap_rtas_valid(
    this_shader: &mut crate::emit::shader::Shader,
    block: usize,
    index: V,
    marker: V,
    limit: u32,
) -> V {
    let structure = this_shader.m.i32(SHIFT_STRUCTURE);
    let set = this_shader.m.bin(block, Bin::And, marker, structure);
    let marked = this_shader.m.cmp(block, pred::EQ, set, structure);
    let finish = this_shader.m.i32(limit);
    let bounded = this_shader.m.cmp(block, pred::IULT, index, finish);
    this_shader.m.bin(block, Bin::And, marked, bounded)
}

fn proceed_at_cap(this_shader: &mut crate::emit::shader::Shader, block: usize, total: V) -> V {
    let limit = this_shader.m.i32(RAY_QUERY_PROCEED_CAP);
    this_shader.m.cmp(block, pred::IUGE, total, limit)
}

fn abort_query(this_shader: &mut crate::emit::shader::Shader, block: usize, rq: V) {
    this_shader.op(
        block,
        "rayQuery_Abort",
        Attr::NoUnwind,
        this_shader.t.void,
        181,
        &[rq],
    );
}

/// Emits `dx.op.rayQuery_TraceRayInline` (op 179) in `block` with `(rq, handle, flags, mask,
/// origin, clamped_tmin, direction, tmax)`.
#[allow(clippy::too_many_arguments)]
fn emit_trace_ray_inline(
    this_shader: &mut crate::emit::shader::Shader,
    block: usize,
    rq: V,
    raw_handle: V,
    flag_bits: V,
    bit_mask: V,
    origin: [V; 3],
    clamped_tmin: V,
    direction: [V; 3],
    tmax: V,
) {
    let mut arguments = vec![rq, raw_handle, flag_bits, bit_mask];
    arguments.extend(origin);
    arguments.push(clamped_tmin);
    arguments.extend(direction);
    arguments.push(tmax);
    this_shader.op(
        block,
        "rayQuery_TraceRayInline",
        Attr::NoUnwind,
        this_shader.t.void,
        179,
        &arguments,
    );
}

/// `v`'s bits as an i32 that orders as the float does (in block `c`): -0 becomes +0, a
/// negative value's magnitude bits are flipped so it sorts below every positive one.
fn order_key(this_shader: &mut crate::emit::shader::Shader, number: usize, v: V) -> V {
    let i32t = this_shader.t.i32;
    let bit_pattern = this_shader.m.cast(number, Cast::Bitcast, v, i32t);
    let neg_zero = this_shader.m.i32((-0.0_f32).to_bits());
    let zero = this_shader.m.i32(0);
    let is_neg_zero = this_shader.m.cmp(number, pred::EQ, bit_pattern, neg_zero);
    let bit_pattern = this_shader.m.select(number, is_neg_zero, zero, bit_pattern);
    let k31 = this_shader.m.i32(31);
    let sign = this_shader.m.bin(number, Bin::AShr, bit_pattern, k31);
    let low = this_shader.m.i32(0x7fff_ffff);
    let flip = this_shader.m.bin(number, Bin::And, sign, low);
    this_shader.m.bin(number, Bin::Xor, bit_pattern, flip)
}

/// Emits DXIL ray-validity checks (`origin`, `direction` ordered, `tmin` and `tmax`
/// ordered, and `clamped_tmin <= tmax` compared on bit order via [`order_key`] so
/// the guard agrees with the range the host traces even where GPU float compares
/// flush subnormals to zero, #4550) in block `c`, returning `(valid, non_negative_tmin)`.
fn emit_ray_valid(
    this_shader: &mut crate::emit::shader::Shader,
    number: usize,
    tmin: V,
    clamp_tmin: bool,
    tmax: V,
    origin: [V; 3],
    direction: [V; 3],
) -> (V, V) {
    let clamped_tmin = if clamp_tmin {
        let zero_f = this_shader.m.f32(0);
        // `fcmp ogt(tmin, +0.0)` with `select` guarantees `-0.0`, negative subnormals,
        // and NaN produce canonical `+0.0` (`0x0000_0000`) across all drivers.
        let tmin_position = this_shader.m.cmp(number, pred::OGT, tmin, zero_f);
        this_shader.m.select(number, tmin_position, tmin, zero_f)
    } else {
        tmin
    };
    let low = order_key(this_shader, number, clamped_tmin);
    let high = order_key(this_shader, number, tmax);
    let in_order = this_shader.m.cmp(number, pred::SLE, low, high);
    let ordered = this_shader.m.cmp(number, pred::ORD, tmin, tmax);
    let mut valid = this_shader.m.bin(number, Bin::And, ordered, in_order);
    for &item in origin.iter().chain(&direction) {
        let ordered = this_shader.m.cmp(number, pred::ORD, item, item);
        valid = this_shader.m.bin(number, Bin::And, valid, ordered);
    }
    (valid, clamped_tmin)
}

#[cfg(test)]
mod ray_valid_tests {
    use super::super::cube_least_level_tests::dxil_records;
    use super::*;
    use crate::emit::shader::Shader;
    use std::iter;

    fn ftz(x: f32) -> f32 {
        if x.is_subnormal() {
            if x.is_sign_negative() { -0.0 } else { 0.0 }
        } else {
            x
        }
    }

    fn eval(
        flush_subnormals: bool,
        build: impl FnOnce(&mut Shader, usize) -> (V, V),
    ) -> (u32, u32) {
        let mut shader = Shader::new(false);
        let this_entry = shader.entry;
        let (left, right) = build(&mut shader, this_entry);
        shader.m.terminate(this_entry, Term::Ret);
        let mut values = Vec::<u32>::new();
        let mut constants = 0;
        dxil_records(&shader.m.write(), |blk, code, operations| {
            let Some(block) = blk else { return };
            let read = |number: usize| values[values.len() - operations[number] as usize];
            let callback = |number: usize| {
                let x = f32::from_bits(read(number));
                if flush_subnormals { ftz(x) } else { x }
            };
            let bit_pattern = match (block, code) {
                (11, 4) => {
                    let n = (operations[0] >> 1) as u32;
                    if operations[0] & 1 == 0 {
                        n
                    } else {
                        n.wrapping_neg()
                    }
                }
                (11, 6) => operations[0] as u32,
                (12, 1) => {
                    constants = values.len();
                    return;
                }
                (12, 2) if operations[2] == Bin::And as u64 => read(0) & read(1),
                (12, 2) if operations[2] == Bin::Xor as u64 => read(0) ^ read(1),
                (12, 2) if operations[2] == Bin::AShr as u64 => {
                    ((read(0) as i32) >> (read(1) & 31)) as u32
                }
                (12, 3) if operations[2] == Cast::Bitcast as u64 => read(0),
                (12, 28) if operations[2] == u64::from(pred::EQ) => u32::from(read(0) == read(1)),
                (12, 28) if operations[2] == u64::from(pred::IULT) => u32::from(read(0) < read(1)),
                (12, 28) if operations[2] == u64::from(pred::IUGE) => u32::from(read(0) >= read(1)),
                (12, 28) if operations[2] == u64::from(pred::SLE) => {
                    u32::from((read(0) as i32) <= (read(1) as i32))
                }
                (12, 28) if operations[2] == u64::from(pred::OGT) => {
                    u32::from(callback(0) > callback(1))
                }
                (12, 28) if operations[2] == u64::from(pred::ORD) => {
                    u32::from(!callback(0).is_nan() && !callback(1).is_nan())
                }
                (12, 29) => read(usize::from(read(2) == 0)),
                (12, 10) => return,
                (12, _) => panic!("unexpected scalar instruction {code}: {operations:?}"),
                _ => return,
            };
            values.push(bit_pattern);
        });
        let resolve = |v: V| match v {
            V::Inst(this_instruction) => values[constants + this_instruction as usize],
            V::Const(i) => values[i as usize],
            _ => unreachable!(),
        };
        (resolve(left), resolve(right))
    }

    #[test]
    fn the_candidate_cap_is_4095() {
        for (total, expected) in [(0, 0), (4094, 0), (4095, 1), (4096, 1)] {
            assert_eq!(
                eval(false, |s, block| {
                    let total = s.m.i32(total);
                    let at_cap = proceed_at_cap(s, block, total);
                    (at_cap, at_cap)
                })
                .0,
                expected
            );
        }
    }

    #[test]
    fn heap_rtas_requires_a_live_index_and_the_structure_marker() {
        for (index, marker, expected) in [
            (63, 0x80, 1),
            (63, 0x81, 1),
            (63, 0, 0),
            (63, 0x7f, 0),
            (64, 0x80, 0),
        ] {
            assert_eq!(
                eval(false, |s, block| {
                    let index = s.m.i32(index);
                    let marker = s.m.i32(marker);
                    let valid = heap_rtas_valid(s, block, index, marker, 64);
                    (valid, valid)
                })
                .0,
                expected
            );
        }
    }

    #[test]
    fn traversal_skips_procedural_geometry_unless_explicitly_disabled() {
        for index in 0..sites::sites_listed() {
            let flag_bits = sites::site(index as u32).unwrap().flags;
            assert_eq!(ray_flags(flag_bits, true), flag_bits | 0x200);
            assert_eq!(ray_flags(flag_bits, false), flag_bits & !0x200);
        }
    }

    #[test]
    fn nvapi_positions_declare_a_counter_uav_and_keep_all_nine_results() {
        let mut shader = Shader::new(false);
        shader.threads = Some([1, 1, 1]);
        let this_entry = shader.entry;
        let rq = shader.m.i32(0);
        let positions = nvapi_op98_triangle_positions(&mut shader, this_entry, rq);
        let output = shader.root_uav_handle(0);
        let undef = shader.m.undef(shader.t.i32);
        let bit_mask = shader.m.i8(1);
        let alignment = shader.m.i32(4);
        for (index, position) in positions.into_iter().enumerate() {
            let displacement = shader.m.i32(4 * index as u32);
            let data_word = shader
                .m
                .cast(this_entry, Cast::Bitcast, position, shader.t.i32);
            shader.op(
                this_entry,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                shader.t.void,
                140,
                &[
                    output,
                    displacement,
                    undef,
                    data_word,
                    undef,
                    undef,
                    undef,
                    bit_mask,
                    alignment,
                ],
            );
        }
        shader.m.terminate(this_entry, Term::Ret);
        let blob = shader.finish();
        assert!(crate::emit::uses_nvapi_op98(&blob));
        let container = crate::Container::parse(&blob).unwrap();
        let psv = container.part(crate::FourCC::PSV0).unwrap().data;
        let table = &psv[4 + u32::from_le_bytes(psv[..4].try_into().unwrap()) as usize..];
        assert_eq!(u32::from_le_bytes(table[..4].try_into().unwrap()), 2);
        let types: Vec<_> = table[8..]
            .chunks_exact(24)
            .take(2)
            .map(|chunk| u32::from_le_bytes(chunk[..4].try_into().unwrap()))
            .collect();
        assert_eq!(
            types,
            [7, 9],
            "raw output followed by counter UAV, in dx.resources order"
        );
        assert!(!crate::emit::uses_nvapi_op98(&[]));
    }

    /// Used by the native D3D12 readback test. One ray through (0.25, 0.25)
    /// compares the production op98 emitter with the SM 6.6 position copy.
    #[test]
    #[ignore = "writes the GPU parity fixture to VELO_RT_TEST_OUT"]
    fn emit_committed_position_readback_fixture() {
        for native in [false, true] {
            let (name, dxil) = if native {
                ("committed-readback.dxil", position_fixture(true))
            } else {
                ("pool-readback.dxil", position_fixture(false))
            };
            assert_eq!(crate::emit::uses_nvapi_op98(&dxil), native);
            std::fs::write(
                std::path::PathBuf::from(std::env::var_os("VELO_RT_TEST_OUT").unwrap()).join(name),
                dxil,
            )
            .unwrap();
        }
    }

    fn position_fixture(native: bool) -> Vec<u8> {
        let mut shader = Shader::new(false);
        shader.threads = Some([1, 1, 1]);
        let this_entry = shader.entry;
        let raw_handle = shader.rtas_handle(sites::SLOT_RTAS);
        let output = shader.root_uav_handle(0);
        let flag_bits = shader.m.i32(1); // FORCE_OPAQUE
        let rq = shader.op(
            this_entry,
            "allocateRayQuery",
            Attr::NoUnwind,
            shader.t.i32,
            178,
            &[flag_bits],
        );
        let z = shader.m.f32(0);
        let single = shader.m.f32(1.0_f32.to_bits());
        let xy = shader.m.f32(0.25_f32.to_bits());
        let end = shader.m.f32(32.0_f32.to_bits());
        let bit_mask = shader.m.i32(255);
        emit_trace_ray_inline(
            &mut shader,
            this_entry,
            rq,
            raw_handle,
            flag_bits,
            bit_mask,
            [xy, xy, z],
            z,
            [z, z, single],
            end,
        );
        let walk = shader.m.new_block();
        let check = shader.m.new_block();
        let hit = shader.m.new_block();
        let exit = shader.m.new_block();
        shader.m.terminate(this_entry, Term::Br(walk));
        let more = shader.op(
            walk,
            "rayQuery_Proceed.i1",
            Attr::NoUnwind,
            shader.t.i1,
            180,
            &[rq],
        );
        shader.m.terminate(walk, Term::CondBr(more, walk, check));
        let status = shader.op(
            check,
            "rayQuery_StateScalar.i32",
            Attr::NoUnwind,
            shader.t.i32,
            184,
            &[rq],
        );
        let triangle = shader.m.i32(1);
        let committed = shader.m.cmp(check, pred::EQ, status, triangle);
        shader
            .m
            .terminate(check, Term::CondBr(committed, hit, exit));
        let (positions, write) = if native {
            (nvapi_op98_triangle_positions(&mut shader, hit, rq), hit)
        } else {
            let indices = [207, 209, 210].map(|operation| {
                shader.op(
                    hit,
                    "rayQuery_StateScalar.i32",
                    Attr::NoUnwind,
                    shader.t.i32,
                    operation,
                    &[rq],
                )
            });
            let mut pool_query = PoolQuery {
                s: &mut shader,
                cur: hit,
            };
            (
                pool_query.pool_triangle_positions(rq, committed, 0, indices),
                pool_query.cur,
            )
        };
        let yes = shader.m.i32(0x8000_0000);
        let undef = shader.m.undef(shader.t.i32);
        let bit_mask = shader.m.i8(1);
        let alignment = shader.m.i32(4);
        let bit_pattern =
            positions.map(|position| shader.m.cast(write, Cast::Bitcast, position, shader.t.i32));
        for (index, data_word) in iter::once(yes).chain(bit_pattern).enumerate() {
            let location = shader.m.i32(index as u32 * 4);
            shader.op(
                write,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                shader.t.void,
                140,
                &[
                    output, location, undef, data_word, undef, undef, undef, bit_mask, alignment,
                ],
            );
        }
        shader.m.terminate(write, Term::Br(exit));
        shader.m.terminate(exit, Term::Ret);
        shader.finish()
    }

    #[test]
    fn native_positions_survive_the_opt_pipeline_as_a_single_vector_query() {
        let mut shader = Shader::new(false);
        shader.threads = Some([32, 1, 1]);
        shader.wave_size = Some(32);
        let this_entry = shader.entry;
        let zero = shader.m.i32(0);
        let corners = native_triangle_positions(&mut shader, this_entry, zero);
        let raw_handle = shader.root_uav_handle(0);
        let undef = shader.m.undef(shader.t.i32);
        let bit_mask = shader.m.i8(1);
        let alignment = shader.m.i32(4);
        for (index, position) in corners.into_iter().enumerate() {
            let location = shader.m.i32(4 * index as u32);
            let value = shader
                .m
                .cast(this_entry, Cast::Bitcast, position, shader.t.i32);
            shader.op(
                this_entry,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                shader.t.void,
                140,
                &[
                    raw_handle, location, undef, value, undef, undef, undef, bit_mask, alignment,
                ],
            );
        }
        shader.m.terminate(this_entry, Term::Ret);
        let blob = shader.finish();
        let container = crate::Container::parse(&blob).unwrap();
        let dxil = container.part(crate::FourCC::DXIL).unwrap().data;
        assert_eq!(u32::from_le_bytes(dxil[0..4].try_into().unwrap()), 0x5006a);
        assert_eq!(u32::from_le_bytes(dxil[12..16].try_into().unwrap()), 0x10a);
        let psv = container.part(crate::FourCC::PSV0).unwrap().data;
        assert_eq!(u32::from_le_bytes(psv[0..4].try_into().unwrap()), 60);
        let (mut calls, mut extracts) = (0, 0);
        dxil_records(&dxil[24..], |block, code, _| match (block, code) {
            (Some(12), 34) => calls += 1,
            (Some(12), 6) => extracts += 1,
            _ => {}
        });
        assert_eq!(
            calls, 12,
            "one query, nine stores, and two handle operations"
        );
        assert_eq!(extracts, 9);
    }

    #[test]
    fn order_key_orders_subnormals_and_unifies_zeros() {
        let ordered = [
            f32::NEG_INFINITY.to_bits(),
            (-2.0f32).to_bits(),
            (-1.0f32).to_bits(),
            0x8000_0002, // -2 * min_subnormal
            0x8000_0001, // -min_subnormal
            0x0000_0000, // +0.0
            0x0000_0001, // +min_subnormal
            0x0000_0002, // +2 * min_subnormal
            1.0f32.to_bits(),
            f32::INFINITY.to_bits(),
        ];
        let lookup_key = |bit_pattern: u32| -> i32 {
            eval(false, |s, c| {
                let f32_result = s.m.f32(bit_pattern);
                let order_key_result = order_key(s, c, f32_result);
                (order_key_result, order_key_result)
            })
            .0 as i32
        };
        assert_eq!(
            lookup_key((-0.0f32).to_bits()),
            lookup_key(0.0f32.to_bits())
        );
        let keys: Vec<i32> = ordered.iter().copied().map(lookup_key).collect();
        for pair in keys.windows(2) {
            assert!(pair[0] < pair[1], "not strictly ordered: {keys:?}");
        }
    }

    #[test]
    fn emit_ray_valid_rejects_inverted_subnormals_even_under_ftz() {
        const POS_SUB1: u32 = 0x0000_0001;
        const POS_SUB2: u32 = 0x0000_0002;
        const NEG_SUB1: u32 = 0x8000_0001;
        const POS_ZERO: u32 = 0x0000_0000;
        const NEG_ZERO: u32 = 0x8000_0000;
        const ONE: u32 = 0x3f80_0000;
        const QNAN: u32 = 0x7fc0_0000;

        let run = |ftz_mode: bool, tmin: u32, clamp: bool, tmax: u32, o0: u32, d0: u32| {
            eval(ftz_mode, |s, c| {
                let z = s.m.f32(POS_ZERO);
                let origin = [s.m.f32(o0), z, z];
                let folder = [s.m.f32(d0), z, z];
                let (tmin_v, tmax_v) = (s.m.f32(tmin), s.m.f32(tmax));
                emit_ray_valid(s, c, tmin_v, clamp, tmax_v, origin, folder)
            })
        };

        for ftz_mode in [false, true] {
            // +0.0 <= -subnormal is FALSE even when GPU float compare flushes subnormals.
            assert_eq!(run(ftz_mode, POS_ZERO, false, NEG_SUB1, POS_ZERO, ONE).0, 0);
            assert_eq!(
                run(ftz_mode, POS_ZERO, true, NEG_SUB1, POS_ZERO, ONE),
                (0, POS_ZERO)
            );
            // Inverted positive subnormals rejected even under FTZ.
            assert_eq!(run(ftz_mode, POS_SUB2, false, POS_SUB1, POS_ZERO, ONE).0, 0);
            assert_eq!(run(ftz_mode, POS_SUB1, false, POS_ZERO, POS_ZERO, ONE).0, 0);
            // Ordered subnormals accepted.
            assert_eq!(run(ftz_mode, POS_SUB1, false, POS_SUB1, POS_ZERO, ONE).0, 1);
            assert_eq!(run(ftz_mode, POS_ZERO, false, POS_SUB1, POS_ZERO, ONE).0, 1);
            // clamp_tmin canonicalizes -0.0, negative subnormal, and NaN to +0.0.
            assert_eq!(
                run(ftz_mode, NEG_ZERO, true, POS_ZERO, POS_ZERO, ONE),
                (1, POS_ZERO)
            );
            assert_eq!(
                run(ftz_mode, NEG_SUB1, true, ONE, POS_ZERO, ONE),
                (1, POS_ZERO)
            );
            assert_eq!(run(ftz_mode, QNAN, true, ONE, POS_ZERO, ONE), (0, POS_ZERO));
            // NaN in tmax, origin, or direction rejects the ray.
            assert_eq!(run(ftz_mode, POS_ZERO, false, QNAN, POS_ZERO, ONE).0, 0);
            assert_eq!(run(ftz_mode, POS_ZERO, false, ONE, QNAN, ONE).0, 0);
            assert_eq!(run(ftz_mode, POS_ZERO, false, ONE, POS_ZERO, QNAN).0, 0);
        }
    }
}
#[cfg(test)]
mod tests {
    /// [`super::PoolQuery::synthetic_triangle`]'s corners, as floats.
    fn corners(direction: [f32; 3]) -> [[f32; 3]; 3] {
        let len2: f32 = direction
            .iter()
            .map(|this_direction| this_direction * this_direction)
            .sum();
        if !(len2 > 0.0 && len2 < f32::INFINITY) {
            return [[0.0; 3]; 3];
        }
        let map_result =
            direction.map(|this_direction| this_direction * len2.max(1.0e-30).sqrt().recip());
        let sign = if map_result[2] >= 0.0 { 1.0 } else { -1.0 };
        let first = -1.0 / (sign + map_result[2]);
        let second = map_result[0] * map_result[1] * first;
        [
            [0.0; 3],
            [
                1.0 + sign * map_result[0] * map_result[0] * first,
                sign * second,
                -sign * map_result[0],
            ],
            [
                second,
                sign + map_result[1] * map_result[1] * first,
                -map_result[1],
            ],
        ]
    }

    fn sub(first: [f32; 3], second: [f32; 3]) -> [f32; 3] {
        [
            first[0] - second[0],
            first[1] - second[1],
            first[2] - second[2],
        ]
    }

    fn cross(first: [f32; 3], second: [f32; 3]) -> [f32; 3] {
        [
            first[1] * second[2] - first[2] * second[1],
            first[2] * second[0] - first[0] * second[2],
            first[0] * second[1] - first[1] * second[0],
        ]
    }

    fn dot(first: [f32; 3], second: [f32; 3]) -> f32 {
        first[0] * second[0] + first[1] * second[1] + first[2] * second[2]
    }

    #[test]
    fn grouped_corner_loads_require_vertices_from_both_producers() {
        use super::sites;
        let site = |digest, member| {
            let index = (0..sites::sites_listed())
                .find(|&this_index| {
                    sites::counter_site(this_index)
                        .is_some_and(|(h, m, _, _)| (h, m) == (digest, member))
                })
                .unwrap();
            sites::site(index as u32).unwrap()
        };
        let dead = site(0x0273_7aba_304c_298a, 0);
        assert!(dead.extended_fields() && !dead.needs_triangle_vertices());
        for member in [0, 1] {
            let producer = site(0x41d9_4341_5588_0e8a, member);
            assert!(producer.extended_fields() && producer.needs_triangle_vertices());
        }
    }

    #[test]
    #[ignore = "requires VELO_RT_TEST_CORPUS with native captures"]
    fn pool_bindings_follow_committed_vertex_consumption() {
        let folder = std::path::PathBuf::from(std::env::var_os("VELO_RT_TEST_CORPUS").unwrap());
        for (digest, uses_pool) in [("02737aba304c298a", false), ("41d9434155880e8a", true)] {
            let raw_value = std::fs::read(folder.join(format!("{digest}.dxbc"))).unwrap();
            let shader = crate::emit::translate(&raw_value).unwrap();
            assert!(
                shader
                    .root_srvs
                    .iter()
                    .copied()
                    .any(super::sites::is_rtas_slot)
            );
            assert_eq!(
                shader.root_uavs.contains(&super::sites::SLOT_POOL),
                uses_pool
            );
            assert_eq!(
                shader
                    .root_uavs
                    .iter()
                    .any(|root_uav| (248..252).contains(root_uav)),
                uses_pool
            );
        }
    }

    /// The real corners as the loads' elements give them: the title's normal from them,
    /// (e0 - e3) x (e6 - e3), is the triangle's (v1 - v0) x (v2 - v0), which for a front face
    /// (clockwise seen from the ray's origin, D3D's default) faces the origin, as the stand-in
    /// corners' does.
    #[test]
    fn the_real_corners_keep_the_triangles_winding() {
        // (seen from the origin down +z, with y up: top, bottom right, bottom left, clockwise)
        let v = [[0.0, 1.0, 5.0], [1.0, -1.0, 5.0], [-1.0, -1.0, 5.0]];
        let map_result = super::CORNERS.map(|corner| v[corner]);
        let normal = cross(
            sub(map_result[0], map_result[1]),
            sub(map_result[2], map_result[1]),
        );
        assert_eq!(normal, cross(sub(v[1], v[0]), sub(v[2], v[0])));
        assert!(dot(normal, [0.0, 0.0, 1.0]) < 0.0);
    }

    /// The stand-in corners are finite, their edges from the first an orthonormal pair, and
    /// the title's normal from them, (p - q) x (r - q), faces the ray's origin.
    #[test]
    fn the_stand_in_triangle_faces_the_ray_origin() {
        let directions = [
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
            [0.3, -0.4, 0.5],
            [-0.7, 0.2, -0.1],
        ];
        for direction in directions {
            let [p, q, r] = corners(direction);
            assert!([p, q, r].into_iter().flatten().all(f32::is_finite));
            let (left, right) = (sub(q, p), sub(r, p));
            assert!(
                dot(left, right).abs() < 1.0e-5,
                "not orthogonal for {direction:?}"
            );
            assert!(
                (dot(left, left) - 1.0).abs() < 1.0e-4 && (dot(right, right) - 1.0).abs() < 1.0e-4,
                "not unit for {direction:?}"
            );
            let normal = cross(sub(p, q), sub(r, q));
            let map_result =
                direction.map(|this_direction| this_direction / dot(direction, direction).sqrt());
            assert!(
                (0..3).all(|index| (normal[index] + map_result[index]).abs() < 1.0e-4),
                "{normal:?} does not face the origin for {direction:?}"
            );
        }
        assert!(
            corners([0.0; 3])
                .into_iter()
                .flatten()
                .all(|item| item == 0.0)
        );
        assert!(
            corners([f32::INFINITY, 0.0, 0.0])
                .into_iter()
                .flatten()
                .all(|item| item == 0.0)
        );
    }
}
