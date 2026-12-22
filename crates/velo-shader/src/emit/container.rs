//! The PC container around emitted DXIL: feature flags (`SFI0`), the
//! signatures (`ISG1`, `OSG1`), pipeline state validation (`PSV0`) and the
//! program (`DXIL`), laid out as validator version 1.6 lays them out, plus
//! the container hash that D3D12 checks.

use super::shader::Mesh;
/// One signature element: one row (D3D12 links stages by semantic).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SigElement {
    pub name: String,
    pub index: u32,
    /// DXIL semantic kind (0 arbitrary, 1 vertex id, 3 position, 16 target...).
    pub kind: u8,
    /// DXIL component type (2 i16, 3 u16, 4 i32, 5 u32, 8 f16, 9 f32, 1 i1).
    pub comp: u8,
    /// DXIL interpolation mode (0 for none).
    pub interp: u8,
    /// Start row, if the element has a register.
    pub row: Option<u32>,
    pub col: u8,
    pub cols: u8,
    /// Components read (inputs) or written (outputs), relative to `col`.
    pub usage: u8,
    /// 16-bit on the console (declared 32-bit here).
    pub half: bool,
}

impl SigElement {
    fn system_value(&self) -> u32 {
        match self.kind {
            1 => 6,  // vertex id
            2 => 8,  // instance id
            3 => 1,  // position
            4 => 4,  // render target array index
            5 => 5,  // viewport array index
            6 => 2,  // clip distance
            7 => 3,  // cull distance
            10 => 7, // primitive id
            12 => 10,
            13 => 9, // front face
            14 => 66,
            15 => 70,
            16 => 64, // target
            17 => 65, // depth
            18 => 68,
            19 => 67,
            20 => 69,
            28 => 23, // barycentrics
            30 => 25, // cull primitive
            _ => 0,
        }
    }

    pub fn is_16bit(&self) -> bool {
        matches!(self.comp, 2 | 3 | 8)
    }

    fn sig_comp(&self) -> u32 {
        match self.comp {
            1 | 5 => 1, // bool and u32
            4 => 2,
            9 => 3,
            3 => 4, // u16
            2 => 5, // i16
            8 => 6, // f16
            _ => 0,
        }
    }

    fn mask(&self) -> u8 {
        ((1u8 << self.cols) - 1) << self.col
    }
}

/// `ISG1`/`OSG1`: 32-byte rows, then the names.
pub(crate) fn signature(elements: &[SigElement], input: bool) -> Vec<u8> {
    let mut output = Vec::new();
    output.extend((elements.len() as u32).to_le_bytes());
    output.extend(8u32.to_le_bytes());
    // Validator 1.6 writes one name per element in element order, repeats
    // included, except that system values share theirs (it keys names by
    // the semantic's string, which is one static string per system value);
    // the rows sorted by register (unallocated last).
    let mut offsets: Vec<u32> = Vec::new();
    let mut following = 8 + 32 * elements.len() as u32;
    let mut names = Vec::new();
    for (this_index, element) in elements.iter().enumerate() {
        let shared = (element.kind != 0)
            .then(|| (0..this_index).find(|&item| elements[item].kind == element.kind))
            .flatten();
        match shared {
            Some(this_shared) => offsets.push(offsets[this_shared]),
            None => {
                offsets.push(following);
                following += element.name.len() as u32 + 1;
                names.push(&element.name);
            }
        }
    }
    let mut order: Vec<usize> = (0..elements.len()).collect();
    order.sort_by_key(|&this_order| {
        (
            elements[this_order].row.unwrap_or(u32::MAX),
            elements[this_order].col,
        )
    });
    for item in order {
        let (e, displacement) = (&elements[item], offsets[item]);
        let consumed = e.usage << e.col;
        let rw = if input { consumed } else { !consumed & 0xf };
        for this_item in [
            0,
            displacement,
            e.index,
            e.system_value(),
            e.sig_comp(),
            e.row.unwrap_or(u32::MAX),
        ] {
            output.extend(this_item.to_le_bytes());
        }
        output.extend([e.mask(), rw, 0, 0]);
        output.extend(0u32.to_le_bytes());
    }
    for name in names {
        output.extend(name.as_bytes());
        output.push(0);
    }
    output
}

/// The most a mesh shader's outputs may take, in bytes (D3D12).
#[allow(dead_code)]
pub(crate) const MESH_OUTPUT_LIMIT: u64 = 32 * 1024;

/// A mesh shader's output size as the DXIL validator measures it against
/// [`MESH_OUTPUT_LIMIT`]: 4 bytes per component of every vertex element
/// and primitive element, times the maxima rounded up to multiples of 32.
#[allow(dead_code)]
pub(crate) fn mesh_output_bytes(
    vertex: &[SigElement],
    primitive: &[SigElement],
    maximum_vertices: u32,
    maximum_primitives: u32,
) -> u64 {
    let scalars = |els: &[SigElement]| {
        els.iter()
            .map(|this_els| u64::from(this_els.cols))
            .sum::<u64>()
    };
    let alignment = |number: u32| u64::from(number).next_multiple_of(32);
    4 * (scalars(vertex) * alignment(maximum_vertices)
        + scalars(primitive) * alignment(maximum_primitives))
}

/// A resource bound by register, as `PSV0` lists it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Binding {
    /// PSV resource type: 1 sampler, 2 CBV, 4 raw SRV, 7 raw UAV.
    pub kind: u32,
    pub space: u32,
    pub register: u32,
    /// DXIL resource kind (13 cbuffer, 14 sampler).
    pub dxil_kind: u32,
}

pub(crate) struct Psv<'a> {
    /// PSV shader kind: 0 pixel, 1 vertex, 2 geometry, 5 compute.
    pub stage: u8,
    /// Vertex: writes `SV_Position`. Pixel: writes depth.
    pub flag: bool,
    pub inputs: &'a [SigElement],
    pub outputs: &'a [SigElement],
    /// Mesh: per-primitive outputs.
    pub prims: &'a [SigElement],
    /// Mesh: its state and the group-shared bytes it declares.
    pub mesh: Option<(Mesh, u32)>,
    /// Geometry (triangles in, triangle strips out on stream 0): its
    /// maximum vertex count. `flag`: writes `SV_Position`.
    pub geometry: Option<u32>,
    pub bindings: &'a [Binding],
    /// Compute: thread-group size and required wave size.
    pub threads: [u32; 3],
    pub wave_size: Option<u32>,
    /// Optional exact `dx.viewIdState` dependency bitmasks (`ni * no.div_ceil(32)` words).
    pub view_id_table: Option<&'a [u32]>,
    /// SM 6.10 uses PSV runtime info v4, including the entry name and group-shared size.
    pub group_shared_bytes: Option<u32>,
}

/// `PSV0` with runtime info version 2 or 4, according to the emitted shader model.
pub(crate) fn psv(this_psv: &Psv) -> Vec<u8> {
    let vectors = |els: &[SigElement]| {
        els.iter()
            .filter_map(|this_els| this_els.row)
            .map(|item| item + 1)
            .max()
            .unwrap_or(0)
    };
    let (in_vectors, out_vectors) = (vectors(this_psv.inputs), vectors(this_psv.outputs));
    let mut output = Vec::new();
    let u32s = |output: &mut Vec<u8>, vs: &[u32]| {
        for item in vs {
            output.extend(item.to_le_bytes());
        }
    };
    let mut strings = vec![0u8];
    let mut details = [0u8; 60];
    let details_size = if let Some(raw_bytes) = this_psv.group_shared_bytes {
        details[48..52].copy_from_slice(&1u32.to_le_bytes()); // Offset of the entry name.
        details[52..56].copy_from_slice(&raw_bytes.to_le_bytes());
        strings.extend(b"main\0");
        60
    } else {
        48
    };
    u32s(&mut output, &[details_size]);
    details[0] = u8::from(this_psv.flag);
    if this_psv.stage == 0 {
        // PSInfo.SampleFrequency: an input interpolated per sample, or the
        // sample index.
        details[1] = u8::from(
            this_psv
                .inputs
                .iter()
                .any(|e| matches!(e.interp, 6 | 7) || e.kind == 12),
        );
    }
    let (minimum, maximum) = this_psv.wave_size.map_or((0, u32::MAX), |this_wave_size| {
        (this_wave_size, this_wave_size)
    });
    details[16..20].copy_from_slice(&minimum.to_le_bytes());
    details[20..24].copy_from_slice(&maximum.to_le_bytes());
    details[24] = this_psv.stage;
    for (this_index, thread) in this_psv.threads.into_iter().enumerate() {
        details[36 + 4 * this_index..40 + 4 * this_index].copy_from_slice(&thread.to_le_bytes());
    }
    details[28] = this_psv.inputs.len() as u8;
    details[29] = this_psv.outputs.len() as u8;
    details[31] = in_vectors as u8;
    details[32] = out_vectors as u8;
    if let Some((mesh, shared)) = this_psv.mesh {
        details[0..4].copy_from_slice(&shared.to_le_bytes());
        details[12..14].copy_from_slice(&(mesh.max_vertices as u16).to_le_bytes());
        details[14..16].copy_from_slice(&(mesh.max_primitives as u16).to_le_bytes());
        details[26] = vectors(this_psv.prims) as u8;
        details[27] = mesh.topology;
        details[30] = this_psv.prims.len() as u8;
    }
    if let Some(maximum_vertices) = this_psv.geometry {
        // Input primitive (3: triangles), output topology (5: triangle
        // strips), stream mask, position written; the vertex maximum.
        details[0..4].copy_from_slice(&3u32.to_le_bytes());
        details[4..8].copy_from_slice(&5u32.to_le_bytes());
        details[8..12].copy_from_slice(&1u32.to_le_bytes());
        details[12] = u8::from(this_psv.flag);
        details[26..28].copy_from_slice(&(maximum_vertices as u16).to_le_bytes());
    }
    output.extend(&details[..details_size as usize]);
    u32s(&mut output, &[this_psv.bindings.len() as u32]);
    if !this_psv.bindings.is_empty() {
        u32s(&mut output, &[24]);
        for binding in this_psv.bindings {
            u32s(
                &mut output,
                &[
                    binding.kind,
                    binding.space,
                    binding.register,
                    binding.register,
                    binding.dxil_kind,
                    0,
                ],
            );
        }
    }
    // Names of arbitrary semantics (system values use ""), then indices.
    let mut indices: Vec<u32> = Vec::new();
    let mut elements = Vec::new();
    for item in this_psv
        .inputs
        .iter()
        .chain(this_psv.outputs)
        .chain(this_psv.prims)
    {
        let name = if item.kind == 0 {
            let needle: Vec<u8> = item.name.bytes().chain([0]).collect();
            match find(&strings, &needle) {
                Some(location) => location,
                None => {
                    strings.extend(&needle);
                    strings.len() - needle.len()
                }
            }
        } else {
            0
        };
        let index = match indices.iter().position(|&indice| indice == item.index) {
            Some(location) => location,
            None => {
                indices.push(item.index);
                indices.len() - 1
            }
        };
        let (begin, allocation) = match item.row {
            Some(this_row) => (this_row as u8, 0x40 | (item.col << 4)),
            None => (0, 0),
        };
        elements.push((
            name as u32,
            index as u32,
            begin,
            item.cols | allocation,
            item,
        ));
    }
    strings.resize(strings.len().next_multiple_of(4), 0);
    u32s(&mut output, &[strings.len() as u32]);
    output.extend(&strings);
    u32s(&mut output, &[indices.len() as u32]);
    u32s(&mut output, &indices);
    if !elements.is_empty() {
        u32s(&mut output, &[16]);
        for (name, index, begin, columns, e) in elements {
            u32s(&mut output, &[name, index]);
            output.extend([
                1,
                begin,
                columns,
                e.kind,
                e.sig_comp() as u8,
                e.interp,
                0,
                0,
            ]);
        }
    }
    // Input-to-output dependencies, as the view-id state declares them:
    // every output scalar on every input scalar.
    if in_vectors > 0 && out_vectors > 0 {
        let scalars = |els: &[SigElement]| {
            els.iter()
                .filter_map(|this_els| {
                    this_els
                        .row
                        .map(|this_row| this_row * 4 + u32::from(this_els.col + this_els.cols))
                })
                .max()
                .unwrap_or(0)
        };
        let (ni, no) = (scalars(this_psv.inputs), scalars(this_psv.outputs));
        let per = (out_vectors * 4).div_ceil(32);
        let dxil_per = no.div_ceil(32);
        for this_index in 0..in_vectors * 4 {
            for item in 0..per {
                let bit_mask = if let Some(tbl) = this_psv.view_id_table {
                    if this_index < ni && item < dxil_per {
                        tbl[(this_index * dxil_per + item) as usize]
                    } else {
                        0
                    }
                } else {
                    let bit_pattern = if this_index < ni {
                        no.saturating_sub(32 * item).min(32)
                    } else {
                        0
                    };
                    if bit_pattern == 32 {
                        u32::MAX
                    } else {
                        (1u32 << bit_pattern) - 1
                    }
                };
                u32s(&mut output, &[bit_mask]);
            }
        }
    }
    output
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|pair| pair == needle)
}

/// The container: parts in order, hashed.
pub(crate) fn build(pieces: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let table = 0x20 + 4 * pieces.len();
    let total = table + pieces.iter().map(|(_, d)| 8 + d.len()).sum::<usize>();
    let mut output = Vec::with_capacity(total);
    output.extend(b"DXBC");
    output.extend([0; 16]);
    output.extend(1u16.to_le_bytes());
    output.extend(0u16.to_le_bytes());
    output.extend((total as u32).to_le_bytes());
    output.extend((pieces.len() as u32).to_le_bytes());
    let mut displacement = table;
    for (_, d) in pieces {
        output.extend((displacement as u32).to_le_bytes());
        displacement += 8 + d.len();
    }
    for (fourcc, d) in pieces {
        output.extend(*fourcc);
        output.extend((d.len() as u32).to_le_bytes());
        output.extend(*d);
    }
    let digest = hash(&output[20..]);
    output[4..20].copy_from_slice(&digest);
    output
}

/// Standard RFC 1321 MD5 sine constants: `floor(|sin(i + 1)| * 2^32)`.
const MD5_K: [u32; 64] = [
    0xd76a_a478,
    0xe8c7_b756,
    0x2420_70db,
    0xc1bd_ceee,
    0xf57c_0faf,
    0x4787_c62a,
    0xa830_4613,
    0xfd46_9501,
    0x6980_98d8,
    0x8b44_f7af,
    0xffff_5bb1,
    0x895c_d7be,
    0x6b90_1122,
    0xfd98_7193,
    0xa679_438e,
    0x49b4_0821,
    0xf61e_2562,
    0xc040_b340,
    0x265e_5a51,
    0xe9b6_c7aa,
    0xd62f_105d,
    0x0244_1453,
    0xd8a1_e681,
    0xe7d3_fbc8,
    0x21e1_cde6,
    0xc337_07d6,
    0xf4d5_0d87,
    0x455a_14ed,
    0xa9e3_e905,
    0xfcef_a3f8,
    0x676f_02d9,
    0x8d2a_4c8a,
    0xfffa_3942,
    0x8771_f681,
    0x6d9d_6122,
    0xfde5_380c,
    0xa4be_ea44,
    0x4bde_cfa9,
    0xf6bb_4b60,
    0xbebf_bc70,
    0x289b_7ec6,
    0xeaa1_27fa,
    0xd4ef_3085,
    0x0488_1d05,
    0xd9d4_d039,
    0xe6db_99e5,
    0x1fa2_7cf8,
    0xc4ac_5665,
    0xf429_2244,
    0x432a_ff97,
    0xab94_23a7,
    0xfc93_a039,
    0x655b_59c3,
    0x8f0c_cc92,
    0xffef_f47d,
    0x8584_5dd1,
    0x6fa8_7e4f,
    0xfe2c_e6e0,
    0xa301_4314,
    0x4e08_11a1,
    0xf753_7e82,
    0xbd3a_f235,
    0x2ad7_d2bb,
    0xeb86_d391,
];

/// The container hash D3D12 checks: MD5 whose last block carries the bit
/// count first and `2 × bytes + 1` last instead of standard padding.
pub(crate) fn hash(raw_bytes: &[u8]) -> [u8; 16] {
    let length = raw_bytes.len();
    let left = length % 64;
    let mut tail = [0u8; 128];
    let tail_length = if left < 56 {
        tail[..4].copy_from_slice(&((length as u32) << 3).to_le_bytes());
        tail[4..4 + left].copy_from_slice(&raw_bytes[length - left..]);
        tail[4 + left] = 0x80;
        tail[60..64].copy_from_slice(&(((length as u32) << 1) | 1).to_le_bytes());
        64
    } else {
        tail[..left].copy_from_slice(&raw_bytes[length - left..]);
        tail[left] = 0x80;
        tail[64..68].copy_from_slice(&((length as u32) << 3).to_le_bytes());
        tail[124..128].copy_from_slice(&(((length as u32) << 1) | 1).to_le_bytes());
        128
    };
    let mut current_state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    for block in raw_bytes[..length - left]
        .as_chunks::<64>()
        .0
        .iter()
        .chain(tail[..tail_length].as_chunks::<64>().0)
    {
        md5_block(&mut current_state, block);
    }
    let mut output = [0; 16];
    for (o, s) in output.as_chunks_mut::<4>().0.iter_mut().zip(current_state) {
        o.copy_from_slice(&s.to_le_bytes());
    }
    output
}

#[inline]
fn md5_block(current_state: &mut [u32; 4], block: &[u8; 64]) {
    const S0: [u32; 4] = [7, 12, 17, 22];
    const S1: [u32; 4] = [5, 9, 14, 20];
    const S2: [u32; 4] = [4, 11, 16, 23];
    const S3: [u32; 4] = [6, 10, 15, 21];

    let mut x = [0u32; 16];
    for (target, chunk) in x.iter_mut().zip(block.as_chunks::<4>().0) {
        *target = u32::from_le_bytes(*chunk);
    }
    let [mut a, mut b, mut c, mut d] = *current_state;

    for index in 0..16 {
        let f = (b & c) | (!b & d);
        let r = a
            .wrapping_add(f)
            .wrapping_add(MD5_K[index])
            .wrapping_add(x[index])
            .rotate_left(S0[index & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }
    for index in 16..32 {
        let f = (d & b) | (!d & c);
        let g = (5 * index + 1) & 15;
        let r = a
            .wrapping_add(f)
            .wrapping_add(MD5_K[index])
            .wrapping_add(x[g])
            .rotate_left(S1[index & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }
    for index in 32..48 {
        let f = b ^ c ^ d;
        let g = (3 * index + 5) & 15;
        let r = a
            .wrapping_add(f)
            .wrapping_add(MD5_K[index])
            .wrapping_add(x[g])
            .rotate_left(S2[index & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }
    for index in 48..64 {
        let f = c ^ (b | !d);
        let g = (7 * index) & 15;
        let r = a
            .wrapping_add(f)
            .wrapping_add(MD5_K[index])
            .wrapping_add(x[g])
            .rotate_left(S3[index & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }

    current_state[0] = current_state[0].wrapping_add(a);
    current_state[1] = current_state[1].wrapping_add(b);
    current_state[2] = current_state[2].wrapping_add(c);
    current_state[3] = current_state[3].wrapping_add(d);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Original reference implementation (dynamic `sin()` + `Vec` allocations).
    fn hash_reference(raw_bytes: &[u8]) -> [u8; 16] {
        const S: [u32; 16] = [7, 12, 17, 22, 5, 9, 14, 20, 4, 11, 16, 23, 6, 10, 15, 21];
        let length = raw_bytes.len();
        let left = length % 64;
        let mut tail = Vec::with_capacity(128);
        if left < 56 {
            tail.extend(((length as u32) << 3).to_le_bytes());
            tail.extend(&raw_bytes[length - left..]);
            tail.push(0x80);
            tail.resize(60, 0);
        } else {
            tail.extend(&raw_bytes[length - left..]);
            tail.push(0x80);
            tail.resize(64, 0);
            tail.extend(((length as u32) << 3).to_le_bytes());
            tail.resize(124, 0);
        }
        tail.extend(((length as u32) << 1 | 1).to_le_bytes());
        let mut current_state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
        for block in raw_bytes[..length - left]
            .as_chunks::<64>()
            .0
            .iter()
            .chain(tail.as_chunks::<64>().0)
        {
            let x: Vec<u32> = block
                .as_chunks::<4>()
                .0
                .iter()
                .map(|item| u32::from_le_bytes(*item))
                .collect();
            let [mut a, mut right, mut c, mut d] = current_state;
            for index in 0..64 {
                let (f, g) = match index / 16 {
                    0 => ((right & c) | (!right & d), index),
                    1 => ((d & right) | (!d & c), (5 * index + 1) % 16),
                    2 => (right ^ c ^ d, (3 * index + 5) % 16),
                    _ => (c ^ (right | !d), (7 * index) % 16),
                };
                let k = ((index as f64 + 1.0).sin().abs() * 4_294_967_296.0) as u32;
                let rotated = a
                    .wrapping_add(f)
                    .wrapping_add(k)
                    .wrapping_add(x[g])
                    .rotate_left(S[(index / 16) * 4 + index % 4]);
                (a, right, c, d) = (d, right.wrapping_add(rotated), right, c);
            }
            for (s, v) in current_state.iter_mut().zip([a, right, c, d]) {
                *s = s.wrapping_add(v);
            }
        }
        let mut output = [0; 16];
        for (o, s) in output.as_chunks_mut::<4>().0.iter_mut().zip(current_state) {
            o.copy_from_slice(&s.to_le_bytes());
        }
        output
    }

    #[test]
    fn md5_constants_and_container_hash_are_bit_exact() {
        for (index, &k) in MD5_K.iter().enumerate() {
            let expected = ((index as f64 + 1.0).sin().abs() * 4_294_967_296.0) as u32;
            assert_eq!(k, expected, "MD5_K[{index}] mismatch");
        }
        // Exhaustively verify every tail-padding boundary (0..=200) plus a large blob.
        let buffer: Vec<u8> = (0..4096usize)
            .map(|index| ((index * 131 + 17) & 0xff) as u8)
            .collect();
        for length in (0..=200).chain([511, 512, 1023, 1024, 4096]) {
            assert_eq!(
                hash(&buffer[..length]),
                hash_reference(&buffer[..length]),
                "mismatch at len={length}"
            );
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_container_md5_hash() {
        use std::time::Instant;
        let payload: Vec<u8> = (0..(512 << 10))
            .map(|index| ((index * 73 + 11) & 0xff) as u8)
            .collect();
        let iters = 100usize;

        let t0 = Instant::now();
        let mut ref_digest = [0u8; 16];
        for _ in 0..iters {
            ref_digest = hash_reference(&payload);
        }
        let old_dt = t0.elapsed();

        let t1 = Instant::now();
        let mut new_digest = [0u8; 16];
        for _ in 0..iters {
            new_digest = hash(&payload);
        }
        let new_dt = t1.elapsed();
        assert_eq!(ref_digest, new_digest);
        eprintln!(
            "container::hash ({iters} x 512 KiB): old={:.2} ms -> new={:.2} ms, speedup={:.2}x",
            old_dt.as_secs_f64() * 1e3,
            new_dt.as_secs_f64() * 1e3,
            old_dt.as_secs_f64() / new_dt.as_secs_f64(),
        );
    }
}
