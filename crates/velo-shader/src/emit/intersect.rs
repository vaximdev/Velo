//! The console's ray-tracing node test, `image_bvh_intersect_ray` and
//! `image_bvh64_intersect_ray`, as inline DXIL: the host has no instruction
//! that tests one ray against one node of the title's own structures.
//!
//! [`crate::bvh`] says what the instruction computes. The code made here
//! does its float operations in a fixed order (DXIL float operations carry
//! no fast-math flags, so the host may not reorder or fuse them).
//!
//! The title's nodes are in title memory, named by address: they are read
//! through the host's copies of title memory ([`Lower::memory`]), one look
//! in its directory per node (two for a 128-byte box node).
//!
//! Shape of the code, under the instruction's lane guard:
//!
//! ```text
//! kind = pointer & 7
//! box (4, 5):  4 child pointers; 24 box floats (kind 5) or 24 halves widened (kind 4);
//!              four slab tests; the sorting network
//! triangle (0-3): the id dword, three vertices at the bytes it names; the watertight test
//! other (6, 7): a triangle miss
//! ```
//!
//! Each lane reads only the dwords its node's kind needs: 28 for a 32-bit
//! box node, 16 for a 16-bit one, 10 for a triangle.

use super::{Attr, Bin, Fields, Inst, Lower, Operand, Reg, Term, V, Why, flags, pred};
use crate::bvh;
use crate::resource::BvhNodes;
use std::array;

/// Where the instruction's node is.
#[derive(Clone, Copy)]
enum NodeAt {
    /// At this byte of a raw buffer of the host.
    Buffer { handle: V, byte: V },
    /// In title memory: the raw view of the host copy holding the node's
    /// first 64 bytes and the node's byte in it ([`Lower::memory`]),
    /// and the node's address, for the second half of a 128-byte node.
    Memory { handle: V, byte: V, low: V, high: V },
}

/// The ray operands, as floats.
struct Ray {
    extent: V,
    origin: [V; 3],
    direction: [V; 3],
    inverse: [V; 3],
}

impl<'a> Lower<'a> {
    /// `image_bvh_intersect_ray` and `image_bvh64_intersect_ray`.
    pub(super) fn bvh(
        &mut self,
        instruction: &Inst,
        number: usize,
        this_number: usize,
    ) -> Result<(), Why> {
        let Fields::Image {
            data: payload,
            addr: address,
            rsrc,
            dmask,
            a16,
            d16,
            tfe,
            lwe,
            ..
        } = &instruction.fields
        else {
            unreachable!()
        };
        if *a16 || *d16 || *tfe || *lwe || *dmask != 0xf {
            return Err("a ray-tracing node test with 16-bit operands or a partial result");
        }
        let wide = instruction.name() == "image_bvh64_intersect_ray";
        // Operand VGPRs in order: the node pointer (two dwords in the
        // 64-bit form), the ray's extent, origin, direction and inverse
        // direction.
        let mut registers = Vec::new();
        for item in address {
            if let Operand::Vector {
                reg: register,
                dwords,
            } = *item
            {
                registers.extend((0..dwords).map(|index| register + index));
            }
        }
        if registers.len() != if wide { 12 } else { 11 } {
            return Err("a ray-tracing node test's operands");
        }
        let Operand::Vector { reg: target, .. } = *payload else {
            return Err("a ray-tracing node test's result");
        };
        let site = (number, this_number);
        let nodes = self
            .x
            .res
            .bvh
            .iter()
            .find(|this_bvh| this_bvh.0 == site)
            .map(|this_bvh| this_bvh.1)
            .ok_or("an untracked ray-tracing structure")?;
        let (sort, barycentrics) = match nodes {
            BvhNodes::Resource => (true, true),
            BvhNodes::Memory { word1, word3 } => (
                word1 & bvh::BOX_SORT != 0,
                word3 & bvh::RETURN_BARYCENTRICS != 0,
            ),
        };
        if !barycentrics {
            // Mode 0 returns a triangle id and a hit status in the last two
            // dwords; no program of the title asks for it.
            return Err("a ray-tracing structure that returns triangle ids");
        }
        let lock_guard = self.guard(number, this_number)?;
        let mut x = Vec::with_capacity(registers.len());
        for &register in &registers {
            let ok_or_result = instruction
                .read(Reg::V(register))
                .ok_or("an unread operand")?;
            x.push(self.i32_of(ok_or_result)?);
        }
        let pointer = x[0];
        let pointer_high = wide.then(|| x[1]);
        let f: Vec<V> = x[1 + usize::from(wide)..]
            .iter()
            .map(|&item| self.as_float(item))
            .collect();
        let ray = Ray {
            extent: f[0],
            origin: [f[1], f[2], f[3]],
            direction: [f[4], f[5], f[6]],
            inverse: [f[7], f[8], f[9]],
        };
        let current = self.cur;
        let location = match nodes {
            BvhNodes::Resource => {
                let source = self
                    .descriptors
                    .get(&(site, false))
                    .copied()
                    .ok_or("an untracked ray-tracing structure")?;
                let raw_handle = self.handle(site, source, false, (11, 0))?;
                // (pointer >> 3) << 6 from the buffer's start.
                let (kind_bits, k3) = (self.s.m.i32(!7), self.s.m.i32(3));
                let byte = self.s.m.bin(current, Bin::And, pointer, kind_bits);
                let byte = self.s.m.bin(current, Bin::Shl, byte, k3);
                // Plus the bytes the host's raw view begins early by, as
                // every raw read through a view from a table or the heap
                // (`shader.rs` `SLOT_SHIFTS`).
                let byte = match self.view_shift(source)? {
                    Some(shift) => self.shifted(byte, shift),
                    None => byte,
                };
                NodeAt::Buffer {
                    handle: raw_handle,
                    byte,
                }
            }
            BvhNodes::Memory { .. } => {
                let Operand::Scalar { code, .. } = *rsrc else {
                    return Err("a ray-tracing structure descriptor not in SGPRs");
                };
                let mut data_words = [pointer; 2];
                for (index, data_word) in data_words.iter_mut().enumerate() {
                    let ok_or_result = instruction
                        .read(Reg::S(code + index as u8))
                        .ok_or("an unread operand")?;
                    *data_word = self.i32_of(ok_or_result)?;
                }
                let (low, high) =
                    self.bvh_address(data_words[0], data_words[1], pointer, pointer_high);
                // One look for the node's copy, before the branches: a
                // node is 64 bytes on 64, so its first half lies in one
                // 64 KiB page whatever its kind.
                let (raw_handle, byte) = self.memory(low, high, lock_guard);
                NodeAt::Memory {
                    handle: raw_handle,
                    byte,
                    low,
                    high,
                }
            }
        };
        let zero = self.s.m.i32(0);
        let gate = self.begin_guarded(lock_guard);
        let head = self.cur;
        let (k4, k6, k7) = (self.s.m.i32(4), self.s.m.i32(6), self.s.m.i32(7));
        let category = self.s.m.bin(head, Bin::And, pointer, k7);
        let pair = self.s.m.bin(head, Bin::And, pointer, k6);
        let is_box = self.s.m.cmp(head, pred::EQ, pair, k4);
        let is_triangle = self.s.m.cmp(head, pred::IULT, category, k4);
        let (box_block, leaf_block) = (self.s.m.new_block(), self.s.m.new_block());
        let (triangle_block, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s
            .m
            .terminate(head, Term::CondBr(is_box, box_block, leaf_block));
        self.s
            .m
            .terminate(leaf_block, Term::CondBr(is_triangle, triangle_block, join));
        self.cur = box_block;
        let boxes = self.bvh_boxes(location, category, &ray, sort);
        let box_end = self.cur;
        self.s.m.terminate(box_end, Term::Br(join));
        self.cur = triangle_block;
        let triangle = self.bvh_triangle(location, category, &ray);
        let triangle_end = self.cur;
        self.s.m.terminate(triangle_end, Term::Br(join));
        self.cur = join;
        // Kinds 6 and 7 (an instance, a procedural primitive): not known
        // what the console returns; the title's programs do not read it.
        let another = bvh::MISS.map(|miss| self.s.m.i32(miss.to_bits()));
        let i32t = self.s.t.i32;
        let mut results = Vec::with_capacity(4);
        for index in 0..4 {
            let phi = self.s.m.phi(join, i32t);
            self.s.m.set_phi(
                phi,
                vec![
                    (boxes[index], box_end),
                    (triangle[index], triangle_end),
                    (another[index], leaf_block),
                ],
            );
            results.push((phi, zero));
        }
        let results = self.end_guarded(gate, &results);
        for (index, &result) in results.iter().enumerate() {
            self.write(
                instruction,
                Reg::V(target + index as u8),
                result,
                lock_guard,
            );
        }
        Ok(())
    }

    /// `count` dwords of the node from its byte `base` + `offset` (`base`
    /// computed, `offset` fixed; none of the node's bytes past 127), read
    /// four at a time. Bytes from 64 on end in another block
    /// ([`Lower::memory`]): `self.cur` is where they are.
    fn bvh_node_words(
        &mut self,
        node_at: NodeAt,
        base: Option<V>,
        displacement: u32,
        total: u32,
    ) -> Vec<V> {
        let (undef, alignment) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
        // The second half of a 128-byte node may lie in the next 64 KiB
        // page, which may be in another copy: its own look, made once.
        let mut second = None;
        let mut output = Vec::with_capacity(total as usize);
        for begin in (0..total).step_by(4) {
            let n = (total - begin).min(4);
            let node_byte = displacement + 4 * begin;
            let (raw_handle, mut byte) = match node_at {
                NodeAt::Buffer {
                    handle: raw_handle,
                    byte,
                } => (raw_handle, byte),
                NodeAt::Memory {
                    handle: raw_handle,
                    byte,
                    ..
                } if node_byte < 64 => (raw_handle, byte),
                NodeAt::Memory { low, high, .. } => *second.get_or_insert_with(|| {
                    let (low, high) = self.address_plus(low, high, 64);
                    // Every lane in this block runs the instruction.
                    let (raw_handle, byte) = self.memory(low, high, None);
                    let k64 = self.s.m.i32(64);
                    (raw_handle, self.s.m.bin(self.cur, Bin::Sub, byte, k64))
                }),
            };
            let current = self.cur;
            if let Some(this_base) = base {
                byte = self.s.m.bin(current, Bin::Add, byte, this_base);
            }
            let i32_result = self.s.m.i32(node_byte);
            let byte = self.s.m.bin(current, Bin::Add, byte, i32_result);
            let bit_mask = self.s.m.i8((1u8 << n) - 1);
            let operation_result = self.s.op(
                current,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                self.s.t.res_ret,
                139,
                &[raw_handle, byte, undef, bit_mask, alignment],
            );
            for index in 0..n {
                let extract_result = self.s.m.extract(current, operation_result, index);
                output.push(self.as_int(extract_result));
            }
        }
        output
    }

    /// The node's title address: the descriptor's
    /// base (dword 0 and the low byte of dword 1, in 256-byte units) plus
    /// `(pointer >> 3) << 6`.
    fn bvh_address(&mut self, word0: V, word1: V, pointer: V, pointer_high: Option<V>) -> (V, V) {
        let current = self.cur;
        let i64t = self.s.m.int(64);
        let (zero, byte) = (self.s.m.i32(0), self.s.m.i32(0xff));
        let base_high = self.s.m.bin(current, Bin::And, word1, byte);
        let base = self.join64(word0, base_high);
        let k8 = self.s.m.int_const(i64t, 8);
        let base = self.s.m.bin(current, Bin::Shl, base, k8);
        let join64_result = self.join64(pointer, pointer_high.unwrap_or(zero));
        let (k3, k6) = (self.s.m.int_const(i64t, 3), self.s.m.int_const(i64t, 6));
        let bin_result = self.s.m.bin(current, Bin::LShr, join64_result, k3);
        let bin_result = self.s.m.bin(current, Bin::Shl, bin_result, k6);
        let result = self.s.m.bin(current, Bin::Add, base, bin_result);
        self.s.flags |= flags::INT64;
        self.split64(result)
    }

    /// The box test: four result dwords, the child pointers of the boxes the
    /// ray enters before its extent ([`bvh::NONE`] for the others), nearest
    /// entry first when `sort`, in child order otherwise; a box whose
    /// minimum x is NaN is switched off. Starts in the current block and
    /// leaves `self.cur` at the block it ends in.
    fn bvh_boxes(&mut self, node_at: NodeAt, category: V, ray: &Ray, sort: bool) -> [V; 4] {
        let children = self.bvh_node_words(node_at, None, 0, 4);
        let head = self.cur;
        let k5 = self.s.m.i32(5);
        let wide = self.s.m.cmp(head, pred::EQ, category, k5);
        let (wide_block, half_block) = (self.s.m.new_block(), self.s.m.new_block());
        let join = self.s.m.new_block();
        self.s
            .m
            .terminate(head, Term::CondBr(wide, wide_block, half_block));
        // 32-bit floats: 24 dwords from byte 16.
        self.cur = wide_block;
        let k16 = self.s.m.i32(16);
        let data_words = self.bvh_node_words(node_at, None, 16, 24);
        let floats: Vec<V> = data_words
            .iter()
            .map(|&data_word| self.as_float(data_word))
            .collect();
        // The second half's look ends in a block of its own.
        let wide_end = self.cur;
        self.s.m.terminate(wide_end, Term::Br(join));
        // 16-bit floats: 24 halves in 12 dwords from byte 16, the low half
        // of a dword first.
        self.cur = half_block;
        let data_words = self.bvh_node_words(node_at, None, 16, 12);
        let half_block = self.cur;
        let f32t = self.s.t.f32;
        let mut halves = Vec::with_capacity(24);
        for index in 0..24 {
            let mut data_word = data_words[index / 2];
            if index % 2 == 1 {
                data_word = self.s.m.bin(half_block, Bin::LShr, data_word, k16);
            }
            // The conversion reads the low 16 bits.
            halves.push(self.s.op(
                half_block,
                "legacyF16ToF32",
                Attr::ReadNone,
                f32t,
                131,
                &[data_word],
            ));
        }
        self.s.m.terminate(half_block, Term::Br(join));
        self.cur = join;
        let mut coordinates = Vec::with_capacity(24);
        for index in 0..24 {
            let phi = self.s.m.phi(join, f32t);
            self.s.m.set_phi(
                phi,
                vec![(floats[index], wide_end), (halves[index], half_block)],
            );
            coordinates.push(phi);
        }
        // The inverse direction held finite: an infinite inverse (a
        // direction component of 0) would turn an origin exactly on a box's
        // face into a NaN. (Maximum then minimum: a NaN becomes the lower
        // bound, where a clamp would keep it.)
        let (most, least) = (
            self.s.m.f32(f32::MAX.to_bits()),
            self.s.m.f32((-f32::MAX).to_bits()),
        );
        let inverse = ray.inverse.map(|this_inverse| {
            let x = self.binary(35, this_inverse, least);
            self.binary(36, x, most)
        });
        let this_join = join;
        let (none, infinity, fzero) = (
            self.s.m.i32(bvh::NONE),
            self.s.m.f32(f32::INFINITY.to_bits()),
            self.s.m.f32(0),
        );
        let far_slack = self.s.m.f32(bvh::FAR_SLACK.to_bits());
        let mut ids = [none; 4];
        let mut distances = [infinity; 4];
        for index in 0..4 {
            let coordinate = &coordinates[6 * index..6 * index + 6];
            let (mut near, mut far) = ([fzero; 3], [fzero; 3]);
            for this_index in 0..3 {
                let low = self.s.m.bin(
                    this_join,
                    Bin::Sub,
                    coordinate[this_index],
                    ray.origin[this_index],
                );
                let low = self.s.m.bin(this_join, Bin::Mul, low, inverse[this_index]);
                let high = self.s.m.bin(
                    this_join,
                    Bin::Sub,
                    coordinate[3 + this_index],
                    ray.origin[this_index],
                );
                let high = self.s.m.bin(this_join, Bin::Mul, high, inverse[this_index]);
                near[this_index] = self.binary(36, low, high);
                far[this_index] = self.binary(35, low, high);
            }
            let enter = self.binary(35, near[0], near[1]);
            let enter = self.binary(35, enter, near[2]);
            let leave = self.binary(36, far[0], far[1]);
            let leave = self.binary(36, leave, far[2]);
            // Push out the far end by `bvh::FAR_SLACK` of its size so a grazing
            // ray that meets the box is not lost to single-precision rounding
            // (`bvh::box_entry` is this test on the CPU, op for op).
            let size = self.unary(6, leave);
            let slack = self.s.m.bin(this_join, Bin::Mul, size, far_slack);
            let leave = self.s.m.bin(this_join, Bin::Add, leave, slack);
            let from = self.binary(35, enter, fzero);
            // Ordered compares: a NaN anywhere is a miss.
            let through = self.s.m.cmp(this_join, pred::OGE, leave, from);
            let earlier = self.s.m.cmp(this_join, pred::OLT, enter, ray.extent);
            let off = self.is_nan_f32(coordinate[0]);
            let enabled = self.s.m.bool(true);
            let enabled = self.s.m.bin(this_join, Bin::Xor, off, enabled);
            let hit = self.s.m.bin(this_join, Bin::And, through, earlier);
            let hit = self.s.m.bin(this_join, Bin::And, hit, enabled);
            ids[index] = self.s.m.select(this_join, hit, children[index], none);
            distances[index] = self.s.m.select(this_join, hit, enter, infinity);
        }
        if sort {
            for (left, right) in [(0, 1), (2, 3), (0, 2), (1, 3), (1, 2)] {
                let swap = self
                    .s
                    .m
                    .cmp(this_join, pred::OLT, distances[right], distances[left]);
                let (da, db) = (distances[left], distances[right]);
                distances[left] = self.s.m.select(this_join, swap, db, da);
                distances[right] = self.s.m.select(this_join, swap, da, db);
                let (ia, ib) = (ids[left], ids[right]);
                ids[left] = self.s.m.select(this_join, swap, ib, ia);
                ids[right] = self.s.m.select(this_join, swap, ia, ib);
            }
        }
        ids
    }

    /// The triangle test: four result dwords, made in the current block: the
    /// hit distance's numerator, the denominator, and the numerators of the
    /// weights I and J; [`bvh::MISS`] otherwise. Watertight: the vertices
    /// are sheared so the ray runs along its largest axis, and the signs of
    /// the three edge functions decide, so a ray between two triangles that
    /// share an edge cannot miss both. Any NaN misses, and so does a
    /// triangle seen edge-on.
    fn bvh_triangle(&mut self, node_at: NodeAt, category: V, ray: &Ray) -> [V; 4] {
        let current = self.cur;
        let callback = |l: &mut Self, number: u32| l.s.m.i32(number);
        // The triangle's byte of the dword at byte 60: which of its
        // vertices barycentric I and J weigh.
        let identifier = self.bvh_node_words(node_at, None, 60, 1)[0];
        let (k2, k3, k12, k15) = (
            callback(self, 2),
            callback(self, 3),
            callback(self, 12),
            callback(self, 15),
        );
        let shift = self.s.m.bin(current, Bin::Shl, category, k3);
        let identifier = self.s.m.bin(current, Bin::LShr, identifier, shift);
        let bin_result = self.s.m.bin(current, Bin::And, identifier, k3);
        let result = self.s.m.bin(current, Bin::LShr, identifier, k2);
        let result = self.s.m.bin(current, Bin::And, result, k3);
        let first = self.s.m.bin(current, Bin::Sub, k3, bin_result);
        let first = self.s.m.bin(current, Bin::Sub, first, result);
        let first = self.s.m.bin(current, Bin::And, first, k3);
        // The node's vertices the triangle is made of, four bits each.
        let (k0, k1) = (callback(self, 0), callback(self, 1));
        let maps: [V; 4] = array::from_fn(|n| callback(self, bvh::vertex_map(n as u32)));
        let (is0, is1, is2) = (
            self.s.m.cmp(current, pred::EQ, category, k0),
            self.s.m.cmp(current, pred::EQ, category, k1),
            self.s.m.cmp(current, pred::EQ, category, k2),
        );
        let mapping = self.s.m.select(current, is2, maps[2], maps[3]);
        let mapping = self.s.m.select(current, is1, maps[1], mapping);
        let mapping = self.s.m.select(current, is0, maps[0], mapping);
        let mut with_capacity_result = Vec::with_capacity(3);
        for item in [first, bin_result, result] {
            let nibble = self.s.m.bin(current, Bin::Shl, item, k2);
            let vertex = self.s.m.bin(current, Bin::LShr, mapping, nibble);
            let vertex = self.s.m.bin(current, Bin::And, vertex, k15);
            let byte = self.s.m.bin(current, Bin::Mul, vertex, k12);
            let data_words = self.bvh_node_words(node_at, Some(byte), 0, 3);
            // Relative to the ray's origin.
            let r: Vec<V> = (0..3)
                .map(|index| {
                    let float = self.as_float(data_words[index]);
                    self.s.m.bin(current, Bin::Sub, float, ray.origin[index])
                })
                .collect();
            with_capacity_result.push([r[0], r[1], r[2]]);
        }
        // The ray's largest axis z, and x and y after it in an order that
        // keeps the winding.
        let fzero = self.s.m.f32(0);
        let size = ray
            .direction
            .map(|this_direction| self.unary(6, this_direction));
        let xy = self.s.m.cmp(current, pred::OGE, size[0], size[1]);
        let xz = self.s.m.cmp(current, pred::OGE, size[0], size[2]);
        let yz = self.s.m.cmp(current, pred::OGE, size[1], size[2]);
        let z0 = self.s.m.bin(current, Bin::And, xy, xz);
        let enabled = self.s.m.bool(true);
        let not_xy = self.s.m.bin(current, Bin::Xor, xy, enabled);
        let z1 = self.s.m.bin(current, Bin::And, not_xy, yz);
        // Component (kz + n) % 3 of `q`.
        let choice = |l: &mut Self, q: [V; 3], number: usize| {
            let remainder =
                l.s.m
                    .select(current, z1, q[(1 + number) % 3], q[(2 + number) % 3]);
            l.s.m.select(current, z0, q[number % 3], remainder)
        };
        let dz = choice(self, ray.direction, 0);
        let backwards = self.s.m.cmp(current, pred::OLT, dz, fzero);
        // (x, y, z) of `q`: the two after the largest axis, swapped for a
        // ray that runs backwards along it.
        let axes = |l: &mut Self, q: [V; 3]| {
            let (x, y) = (choice(l, q, 1), choice(l, q, 2));
            [
                l.s.m.select(current, backwards, y, x),
                l.s.m.select(current, backwards, x, y),
                choice(l, q, 0),
            ]
        };
        let axes_result = axes(self, ray.direction);
        let sz = choice(self, ray.inverse, 0);
        let sx = self.s.m.bin(current, Bin::Mul, axes_result[0], sz);
        let sy = self.s.m.bin(current, Bin::Mul, axes_result[1], sz);
        let mut sheared = Vec::with_capacity(3);
        for item in with_capacity_result {
            let outcome = axes(self, item);
            let x = self.s.m.bin(current, Bin::Mul, sx, outcome[2]);
            let x = self.s.m.bin(current, Bin::Sub, outcome[0], x);
            let y = self.s.m.bin(current, Bin::Mul, sy, outcome[2]);
            let y = self.s.m.bin(current, Bin::Sub, outcome[1], y);
            let z = self.s.m.bin(current, Bin::Mul, sz, outcome[2]);
            sheared.push((x, y, z));
        }
        let [(ax, ay, az), (bx, by, bz), (cx, cy, cz)] = sheared[..] else {
            unreachable!()
        };
        // p * q - r * s.
        let cross = |l: &mut Self, p: V, q: V, r: V, s: V| {
            let outcome = l.s.m.bin(current, Bin::Mul, p, q);
            let second = l.s.m.bin(current, Bin::Mul, r, s);
            l.s.m.bin(current, Bin::Sub, outcome, second)
        };
        let u = cross(self, cx, by, cy, bx);
        let cross_result = cross(self, ax, cy, ay, cx);
        let w = cross(self, bx, ay, by, ax);
        let any = |l: &mut Self, number: u8| {
            let cmp_result = l.s.m.cmp(current, number, u, fzero);
            let outcome = l.s.m.cmp(current, number, cross_result, fzero);
            let d = l.s.m.cmp(current, number, w, fzero);
            let a = l.s.m.bin(current, Bin::Or, cmp_result, outcome);
            l.s.m.bin(current, Bin::Or, a, d)
        };
        let behind = any(self, pred::OLT);
        let earlier = any(self, pred::OGT);
        let outside = self.s.m.bin(current, Bin::And, behind, earlier);
        let inside = self.s.m.bin(current, Bin::Xor, outside, enabled);
        let det = self.s.m.bin(current, Bin::Add, cross_result, w);
        let det = self.s.m.bin(current, Bin::Add, u, det);
        let outcome = self.s.m.bin(current, Bin::Mul, u, az);
        let t2 = self.s.m.bin(current, Bin::Mul, cross_result, bz);
        let outcome = self.s.m.bin(current, Bin::Add, outcome, t2);
        let t2 = self.s.m.bin(current, Bin::Mul, w, cz);
        let outcome = self.s.m.bin(current, Bin::Add, outcome, t2);
        // The distance is not negative: the numerator has the
        // denominator's sign (or is 0). Ordered compares: a denominator
        // of 0 or a NaN is a miss.
        let front = self.s.m.cmp(current, pred::OGT, det, fzero);
        let front_ahead = self.s.m.cmp(current, pred::OGE, outcome, fzero);
        let front = self.s.m.bin(current, Bin::And, front, front_ahead);
        let back = self.s.m.cmp(current, pred::OLT, det, fzero);
        let back_ahead = self.s.m.cmp(current, pred::OLE, outcome, fzero);
        let back = self.s.m.bin(current, Bin::And, back, back_ahead);
        let ahead = self.s.m.bin(current, Bin::Or, front, back);
        let hit = self.s.m.bin(current, Bin::And, inside, ahead);
        let miss = bvh::MISS.map(|this_miss| self.s.m.f32(this_miss.to_bits()));
        let output = [outcome, det, cross_result, w];
        array::from_fn(|n| {
            let select_result = self.s.m.select(current, hit, output[n], miss[n]);
            self.as_int(select_result)
        })
    }
}
