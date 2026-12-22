//! The geometry shader that completes the console's rectangle lists (list
//! topology 17, pipeline topology type 19). A rectangle comes as three
//! vertices, three corners of a screen-aligned rectangle; the hardware
//! draws the whole rectangle and continues every vertex shader output
//! linearly into the fourth corner. The host has no such topology: the
//! draw goes out as a triangle list with this shader behind the translated
//! vertex shader, so vertex counts, vertex numbers, indices and indirect
//! arguments stay the title's, and each rectangle arrives here as one
//! triangle.
//!
//! Which vertex is the corner between the other two varies:
//! the title's full-screen rectangles come as top left, bottom left, bottom
//! right (the second), its tiled lighting as top left, bottom left, top
//! right (the first). The corner is the vertex that shares x with one of
//! the others and y with the other; the fourth vertex lies opposite it,
//! `a + b - corner` for the position and every float output. That holds
//! for three vertices with one positive w (then it is the same in clip
//! space and on the screen, whatever the interpolation mode); three that
//! differ in w, or are not such corners, stay the triangle they make.
//!
//! Flat values are the first vertex's: both triangles start with it (the
//! halves on either side of the diagonal through it, turning as the three
//! vertices do), which is the vertex the host takes a flat input from, and
//! the fourth vertex's integer outputs are the first vertex's.
//!
//! shortcut: that the console takes a rectangle's flat values from its
//! first vertex follows from the hardware's provoking-vertex setting for
//! triangles; it is not measured on a rectangle.

use super::host_signature;
use super::psv_interps;
use crate::det::{HashMap as FxHashMap, HashSet as FxHashSet};
use crate::dxbc;

use super::bitcode::{Attr, Bin, Cast, Term, Ty, V, pred};
use super::container::SigElement;
use super::shader::{Geometry, Mesh, Shader, flags};
use crate::ShaderError;
use crate::dxbc::{Container, FourCC};

/// Pure-native zero-GS `TOPO(19)` (`RECTANGLES`) transformation mode.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum RectTransform {
    /// 32-thread (`1`-wave, `10` rects/group) `ms_6_6` Mesh Shader using
    /// `WaveReadLaneAt` + `SetMeshOutputCounts` NaN-tile compaction.
    MeshShader,
    /// 6-vertex `TRIANGLELIST` `vs_6_6` Vertex Shader expansion.
    ExpandTriangles,
}

/// Rectangles processed per 32-thread (`1`-wave) `rect_list_ms` group (`30` active
/// vertex lanes -> up to `40` vertices and `20` triangles).
pub const RECT_MS_GROUP_RECTS: u32 = 10;
/// Maximum `DispatchMesh` X dimension before folding overflow into Z.
pub const RECT_MS_MAX_GROUPS_X: u32 = 65_535;
/// Maximum vertex+primitive output payload bytes allowed for `rect_list_ms`.
const RECT_MS_MAX_OUTPUT_BYTES: u32 = 32_768;

/// Pixel-shader requirements relevant to zero-GS `TOPO(19)` translation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PsRectInfo {
    /// Non-system-value PS inputs declared with `nointerpolation` (`interp == 1`):
    /// `(uppercase semantic name, semantic index)`.
    pub flat_outputs: Vec<(String, u32)>,
    /// `Some(elem)` when PS declares `SV_PrimitiveID` (`kind == 10`).
    pub wants_prim_id: bool,
    /// True when PS uses `SV_Barycentrics` (`kind == 28`) or `AttributeAtVertex`
    /// (`SFI0` bit 17 = `0x2_0000`).
    pub wants_barycentrics: bool,
    /// Non-system-value PS inputs with non-zero read mask:
    /// `(uppercase semantic name, semantic index, required_mask_in_row)`.
    pub non_sv_inputs: Vec<(String, u32, u8)>,
}

impl PsRectInfo {
    pub(crate) fn is_flat(&self, elem: &SigElement) -> bool {
        if !matches!(elem.comp, 8 | 9) {
            return true;
        }
        self.flat_outputs
            .iter()
            .any(|(name, idx)| *idx == elem.index && elem.name.eq_ignore_ascii_case(name))
    }

    /// Deterministic cache-key digest of the PS properties that affect generated
    /// `rect_list_ms` / `rect_expand_vs` code.
    pub fn cache_hash(&self) -> u64 {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&[
            u8::from(self.wants_prim_id),
            u8::from(self.wants_barycentrics),
        ]);
        for (name, index) in &self.flat_outputs {
            hasher.update(&(name.len() as u32).to_le_bytes());
            hasher.update(name.as_bytes());
            hasher.update(&index.to_le_bytes());
        }
        hasher.update(&(self.non_sv_inputs.len() as u32).to_le_bytes());
        for (name, index, bit_mask) in &self.non_sv_inputs {
            hasher.update(&(name.len() as u32).to_le_bytes());
            hasher.update(name.as_bytes());
            hasher.update(&index.to_le_bytes());
            hasher.update(&[*bit_mask]);
        }
        let raw_bytes = hasher.finalize();
        u64::from_le_bytes(raw_bytes.as_bytes()[..8].try_into().unwrap())
    }
}

/// Inspects an optional translated pixel shader DXIL container for zero-GS
/// `TOPO(19)` compatibility (`nointerpolation` flat attributes, `SV_PrimitiveID`,
/// `SV_Barycentrics`/`AttributeAtVertex`, and required non-SV inputs).
pub fn inspect_ps_for_rect(ps_dxil: Option<&[u8]>) -> Result<PsRectInfo, ShaderError> {
    let Some(ps_bytes) = ps_dxil else {
        return Ok(PsRectInfo::default());
    };
    let ps = Container::parse(ps_bytes)?;
    let mut desired = match ps.part(FourCC::ISG1) {
        Some(piece) => host_signature(piece.data)?,
        None => Vec::new(),
    };
    if let Some(modes) = ps
        .part(FourCC::PSV0)
        .and_then(|value| psv_interps(value.data, true))
    {
        for item in &mut desired {
            if let Some(table_row) = item.row {
                item.interp = modes
                    .get(&(true, table_row, item.col, 0))
                    .copied()
                    .unwrap_or(0);
            }
        }
    }
    let wants_barycentrics = desired.iter().any(|this_desired| this_desired.kind == 28)
        || ps.part(FourCC::SFI0).is_some_and(|value| {
            dxbc::u32_at(value.data, 0).is_ok_and(|flag_bits| flag_bits & 0x2_0000 != 0)
        });
    let wants_prim_id = desired.iter().any(|this_desired| this_desired.kind == 10);
    let mut flat_outputs: Vec<(String, u32)> = desired
        .iter()
        .filter(|this_desired| this_desired.interp == 1 && this_desired.kind == 0)
        .map(|this_desired| (this_desired.name.to_ascii_uppercase(), this_desired.index))
        .collect();
    flat_outputs.sort();
    flat_outputs.dedup();
    let non_sv_inputs = desired
        .iter()
        .filter(|this_desired| this_desired.kind == 0 && this_desired.usage != 0)
        .map(|this_desired| {
            (
                this_desired.name.to_ascii_uppercase(),
                this_desired.index,
                this_desired.usage << this_desired.col,
            )
        })
        .collect();
    Ok(PsRectInfo {
        flat_outputs,
        wants_prim_id,
        wants_barycentrics,
        non_sv_inputs,
    })
}

/// Checks whether a translated vertex shader DXIL and optional pixel shader DXIL
/// satisfy the signature-level eligibility invariants for pure-native zero-GS
/// `TOPO(19)` (`RectTransform::MeshShader` or `RectTransform::ExpandTriangles`).
pub fn vs_dxil_zero_gs_eligible(
    vs_dxil: &[u8],
    ps_dxil: Option<&[u8]>,
    chosen_mode: RectTransform,
) -> bool {
    let Ok(vs) = Container::parse(vs_dxil) else {
        return false;
    };
    let inputs = match vs.part(FourCC::ISG1) {
        Some(piece) => match host_signature(piece.data) {
            Ok(v) => v,
            Err(_) => return false,
        },
        None => Vec::new(),
    };
    // Invariant 1: zero per-vertex IA inputs (SV_VertexID=1 / SV_InstanceID=2 only).
    if inputs.iter().any(|e| !matches!(e.kind, 1 | 2)) {
        return false;
    }
    let outputs = match vs.part(FourCC::OSG1) {
        Some(piece) => match host_signature(piece.data) {
            Ok(v) => v,
            Err(_) => return false,
        },
        None => return false,
    };
    let Ok(ps_details) = inspect_ps_for_rect(ps_dxil) else {
        return false;
    };
    check_signatures_eligible(&inputs, &outputs, &ps_details, chosen_mode).is_ok()
}

// OSG1 loses the distinction between flat uints and packed half pairs.
// Refuse an ambiguous wide signature before synthesizing the fourth vertex.
fn reject_packed_rect(outputs: &[SigElement]) -> Result<(), ShaderError> {
    let mut scalars = 0;
    let mut possible_pairs = 0;
    for output in outputs
        .iter()
        .filter(|output| output.kind == 0 && output.row.is_some())
    {
        scalars += usize::from(output.cols);
        if output.comp == 5 && output.col == 0 && output.cols <= 2 {
            possible_pairs += usize::from(output.cols);
        }
    }
    if possible_pairs != 0 && scalars + possible_pairs > 60 {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "rectangle with possible packed half pairs",
        });
    }
    Ok(())
}

fn check_signatures_eligible(
    inputs: &[SigElement],
    outputs: &[SigElement],
    ps_rect_details: &PsRectInfo,
    chosen_mode: RectTransform,
) -> Result<usize, ShaderError> {
    reject_packed_rect(outputs)?;
    let unsupported = |subject| ShaderError::Unsupported {
        offset: 0,
        what: subject,
    };
    // Invariant 1: zero per-vertex IA inputs.
    if inputs.iter().any(|e| !matches!(e.kind, 1 | 2)) {
        return Err(unsupported(
            "zero-GS rect: vertex shader reads per-vertex IA inputs",
        ));
    }
    // Invariant 3: barycentrics / AttributeAtVertex require GS vertex_order.
    if ps_rect_details.wants_barycentrics {
        return Err(unsupported(
            "zero-GS rect: pixel shader requires barycentrics or AttributeAtVertex",
        ));
    }
    if chosen_mode == RectTransform::ExpandTriangles && ps_rect_details.wants_prim_id {
        return Err(unsupported(
            "zero-GS rect expand-vs: pixel shader requires SV_PrimitiveID",
        ));
    }
    // Invariant 2: valid 4-component f32 SV_Position, allocated rows, per-vertex kinds only.
    if outputs.iter().any(|output| output.row.is_none()) {
        return Err(unsupported(
            "zero-GS rect: output element without a register",
        ));
    }
    if outputs.iter().any(|e| !matches!(e.kind, 0 | 3 | 6 | 7)) {
        return Err(unsupported(
            "zero-GS rect: unsupported system-value output kind",
        ));
    }
    let Some(position) = outputs
        .iter()
        .position(|output| output.kind == 3 && output.comp == 9 && output.cols == 4)
    else {
        return Err(unsupported(
            "zero-GS rect: vertex shader lacks 4-component f32 SV_Position",
        ));
    };
    // Full PS ISG1 non-SV input coverage.
    for (request_name, request_index, request_mask) in &ps_rect_details.non_sv_inputs {
        let covered = outputs.iter().any(|output| {
            output.kind == 0
                && output.index == *request_index
                && output.name.eq_ignore_ascii_case(request_name)
                && ((((1u8 << output.cols) - 1) << output.col) & request_mask) == *request_mask
        });
        if !covered {
            return Err(unsupported(
                "zero-GS rect: VS outputs do not cover PS ISG1 inputs",
            ));
        }
    }
    if chosen_mode == RectTransform::MeshShader {
        let vertex_rows = outputs
            .iter()
            .filter_map(|output| output.row.map(|this_row| this_row + 1))
            .max()
            .unwrap_or(0);
        let prim_rows = u32::from(ps_rect_details.wants_prim_id);
        let maximum_bytes = 40u32
            .saturating_mul(vertex_rows)
            .saturating_mul(16)
            .saturating_add(20u32.saturating_mul(prim_rows).saturating_mul(16));
        if maximum_bytes > RECT_MS_MAX_OUTPUT_BYTES {
            return Err(unsupported(
                "zero-GS rect_list_ms: output payload exceeds 32 KiB MS limit",
            ));
        }
    }
    Ok(position)
}

/// Vertices emitted per rectangle: a 4-vertex triangle strip by default, or
/// two separate triangles (6 vertices) when the pixel shader observes vertex order.
const STRIP_VERTICES: u32 = 4;
const TRIANGLE_VERTICES: u32 = 6;

/// The scalars a geometry shader may emit per invocation (vertices times
/// output components).
const MAX_SCALARS: u32 = 1024;

/// The geometry shader (a DXIL container) for rectangle lists drawn with
/// the translated vertex shader `vs` and, if the pipeline has one, the
/// translated pixel shader `ps` (both as [`super::HostShader::dxil`]). Its
/// inputs and outputs are the vertex shader's outputs, register for
/// register, so it links with both. A pixel shader that declares a
/// primitive id gets the rectangle's number, which the host leaves to the
/// geometry stage when there is one.
pub fn rect_list_gs(raw_bytes: &[u8], bytes: Option<&[u8]>) -> Result<Vec<u8>, ShaderError> {
    let signature = |container: &Container<'_>, fourcc| -> Result<Vec<SigElement>, ShaderError> {
        match container.part(fourcc) {
            Some(piece) => host_signature(piece.data),
            None => Ok(Vec::new()),
        }
    };
    let outputs = signature(&Container::parse(raw_bytes)?, FourCC::OSG1)?;
    let (desired, vertex_order) = match bytes {
        Some(ps) => {
            let ps = Container::parse(ps)?;
            let mut desired = signature(&ps, FourCC::ISG1)?;
            if let Some(modes) = ps
                .part(FourCC::PSV0)
                .and_then(|value| psv_interps(value.data, true))
            {
                for item in &mut desired {
                    if let Some(table_row) = item.row {
                        item.interp = modes
                            .get(&(true, table_row, item.col, 0))
                            .copied()
                            .unwrap_or(0);
                    }
                }
            }
            // D3D_SHADER_REQUIRES_BARYCENTRICS covers AttributeAtVertex
            // even when the shader has no SV_Barycentrics input.
            let vertex_order = desired.iter().any(|this_desired| this_desired.kind == 28)
                || ps.part(FourCC::SFI0).is_some_and(|value| {
                    dxbc::u32_at(value.data, 0).is_ok_and(|flag_bits| flag_bits & 0x2_0000 != 0)
                });
            (desired, vertex_order)
        }
        None => (Vec::new(), false),
    };
    build(outputs, &desired, vertex_order)
}

/// [`rect_list_gs`] from the vertex shader's outputs and the pixel
/// shader's inputs.
fn build(
    mut outputs: Vec<SigElement>,
    ps_inputs: &[SigElement],
    vertex_order: bool,
) -> Result<Vec<u8>, ShaderError> {
    reject_packed_rect(&outputs)?;
    let unsupported = |subject| ShaderError::Unsupported {
        offset: 0,
        what: subject,
    };
    if outputs.iter().any(|output| output.row.is_none()) {
        return Err(unsupported("a rectangle list output without a register"));
    }
    let Some(position) = outputs
        .iter()
        .position(|output| output.kind == 3 && output.comp == 9 && output.cols == 4)
    else {
        return Err(unsupported(
            "a rectangle list without a four-component position",
        ));
    };
    for output in &mut outputs {
        // Interpolation as `emit_program` declares a vertex shader's
        // outputs; a geometry shader's inputs carry the same modes.
        output.interp = match (output.kind, output.comp) {
            (3, _) => 4,
            (0 | 6 | 7, 8 | 9) => 2,
            (0, _) => 1,
            _ => 0,
        };
        output.usage = (1 << output.cols) - 1;
    }
    let mut shader = Shader::new(false);
    let maximum_vertices = if vertex_order {
        TRIANGLE_VERTICES
    } else {
        STRIP_VERTICES
    };
    shader.geometry = Some(Geometry {
        max_vertices: maximum_vertices,
    });
    shader.inputs = outputs.clone();
    // The primitive id the pixel shader declares, as one more output.
    let desired = ps_inputs
        .iter()
        .find(|ps_input| ps_input.kind == 10 && ps_input.row.is_some())
        .filter(|_| !outputs.iter().any(|output| output.kind == 10));
    let primitive = match desired {
        Some(this_desired) => {
            // Alone in its columns, and in a row of constant elements.
            let clash = outputs.iter().any(|output| {
                let overlap = output.col < this_desired.col + this_desired.cols
                    && this_desired.col < output.col + output.cols;
                output.row == this_desired.row && (output.interp != 1 || overlap)
            });
            if clash {
                return Err(unsupported(
                    "a rectangle list whose primitive id shares a register with a vertex output",
                ));
            }
            outputs.push(SigElement {
                interp: 1,
                usage: (1 << this_desired.cols) - 1,
                ..this_desired.clone()
            });
            Some(outputs.len() - 1)
        }
        None => None,
    };
    let scalars: u32 = outputs.iter().map(|output| u32::from(output.cols)).sum();
    if scalars * maximum_vertices > MAX_SCALARS {
        return Err(unsupported(
            "a rectangle list with more output components than a geometry shader emits",
        ));
    }
    shader.outputs = outputs;
    let this_entry = shader.entry;

    // Every input of the three vertices: [element][column][vertex].
    let mut corners: Vec<Vec<[V; 3]>> = Vec::new();
    for identifier in 0..shader.inputs.len() {
        let mut columns = Vec::new();
        for column in 0..shader.inputs[identifier].cols {
            columns.push([0, 1, 2].map(|vertex| load(&mut shader, identifier, column, vertex)));
        }
        corners.push(columns);
    }

    // One positive w, and no two vertices in one place.
    let (x, y, w) = (
        corners[position][0],
        corners[position][1],
        corners[position][3],
    );
    let zero = shader.m.f32(0);
    let mut plain = shader.m.cmp(this_entry, pred::OGT, w[0], zero);
    for &another in &w[1..] {
        let one_w = same(&mut shader, another, w[0]);
        plain = both(&mut shader, plain, one_w);
    }
    for (i, j) in [(0, 1), (0, 2), (1, 2)] {
        let (same_x, same_y) = (same(&mut shader, x[i], x[j]), same(&mut shader, y[i], y[j]));
        let together = both(&mut shader, same_x, same_y);
        let apart = not(&mut shader, together);
        plain = both(&mut shader, plain, apart);
    }
    // corner[i]: vertex i is the corner between the other two (the first
    // that shares x with one of them and y with the other).
    let mut corner = [shader.m.bool(false); 3];
    for this_index in 0..3 {
        let (first, c) = ((this_index + 1) % 3, (this_index + 2) % 3);
        let (xa, yc) = (
            same(&mut shader, x[this_index], x[first]),
            same(&mut shader, y[this_index], y[c]),
        );
        let (xc, ya) = (
            same(&mut shader, x[this_index], x[c]),
            same(&mut shader, y[this_index], y[first]),
        );
        let (single, another) = (both(&mut shader, xa, yc), both(&mut shader, xc, ya));
        let shares = either(&mut shader, single, another);
        let mut here = both(&mut shader, shares, plain);
        for &located in &corner[..this_index] {
            let earlier = not(&mut shader, located);
            here = both(&mut shader, here, earlier);
        }
        corner[this_index] = here;
    }
    let first_two = either(&mut shader, corner[0], corner[1]);
    let is_rect = either(&mut shader, first_two, corner[2]);

    // What the emitted vertices carry: [element][column][vertex].
    let mut emitted: Vec<Vec<[V; 6]>> = Vec::new();
    for (identifier, columns) in corners.iter().enumerate() {
        let input = &shader.inputs[identifier];
        let float = matches!(input.comp, 8 | 9);
        let flat = !float
            || ps_inputs.iter().any(|ps_input| {
                ps_input.interp == 1
                    && input.name.eq_ignore_ascii_case(&ps_input.name)
                    && input.index == ps_input.index
            });
        let mut output = Vec::new();
        for &[p0, p1, p2] in columns {
            if !vertex_order && flat {
                output.push([p0; 6]);
                continue;
            }
            // The fourth vertex: `a + b - corner`. Integers (flat), and
            // three vertices without a corner, keep the first vertex's
            // value; the second triangle of the latter is then empty.
            let mut fourth = p0;
            if float {
                for (this_index, (first, c, location)) in [(p1, p2, p0), (p2, p0, p1), (p0, p1, p2)]
                    .into_iter()
                    .enumerate()
                {
                    let running_sum = shader.m.bin(this_entry, Bin::Add, first, c);
                    let opposite = shader.m.bin(this_entry, Bin::Sub, running_sum, location);
                    fourth = shader
                        .m
                        .select(this_entry, corner[this_index], opposite, fourth);
                }
            }
            if vertex_order {
                // Corner first: (v0, v1, v3), (v0, v3, v2). Second: (v0, v1,
                // v2), (v0, v2, v3). Third: (v0, v1, v2), (v0, v3, v1).
                let third = shader.m.select(this_entry, corner[0], fourth, p2);
                let fifth = shader.m.select(this_entry, corner[1], p2, fourth);
                let sixth = shader.m.select(this_entry, corner[0], p2, p1);
                let sixth = shader.m.select(this_entry, corner[1], fourth, sixth);
                output.push([p0, p1, third, p0, fifth, sixth]);
            } else {
                let [first, c, d, e] =
                    strip_vertices([p0, p1, p2, fourth], corner, first_two, |k, x, y| {
                        shader.m.select(this_entry, k, x, y)
                    });
                output.push([first, c, d, e, p0, p0]);
            }
        }
        emitted.push(output);
    }

    // The rectangle's number: the triangle's, three vertices a rectangle.
    let mut number = None;
    if let Some(identifier) = primitive {
        let operation_result = shader.op(
            this_entry,
            "primitiveID.i32",
            Attr::ReadNone,
            shader.t.i32,
            108,
            &[],
        );
        number = Some((identifier, operation_result));
    }
    let stream = shader.m.i8(0);
    let mut block = this_entry;
    for vertex in 0..maximum_vertices as usize {
        if !vertex_order && vertex == 3 {
            block = shader.m.new_block();
        }
        for (identifier, columns) in emitted.iter().enumerate() {
            let comp = shader.outputs[identifier].comp;
            let name = match comp {
                9 => "storeOutput.f32",
                8 => "storeOutput.f16",
                2 | 3 => "storeOutput.i16",
                _ => "storeOutput.i32",
            };
            for (column, values) in columns.iter().enumerate() {
                let value = if comp == 8 {
                    let f16t = shader.m.half();
                    shader.m.cast(block, Cast::FpTrunc, values[vertex], f16t)
                } else {
                    values[vertex]
                };
                let arguments = [
                    shader.m.i32(identifier as u32),
                    shader.m.i32(0),
                    shader.m.i8(column as u8),
                    value,
                ];
                shader.op(block, name, Attr::NoUnwind, shader.t.void, 5, &arguments);
            }
        }
        if let Some((identifier, n)) = number {
            let arguments = [
                shader.m.i32(identifier as u32),
                shader.m.i32(0),
                shader.m.i8(0),
                n,
            ];
            shader.op(
                block,
                "storeOutput.i32",
                Attr::NoUnwind,
                shader.t.void,
                5,
                &arguments,
            );
        }
        shader.op(
            block,
            "emitStream",
            Attr::NoUnwind,
            shader.t.void,
            97,
            &[stream],
        );
        if vertex_order && vertex == 2 {
            shader.op(
                block,
                "cutStream",
                Attr::NoUnwind,
                shader.t.void,
                98,
                &[stream],
            );
        }
    }
    if vertex_order {
        shader.m.terminate(this_entry, Term::Ret);
    } else {
        let end = shader.m.new_block();
        shader
            .m
            .terminate(this_entry, Term::CondBr(is_rect, block, end));
        shader.m.terminate(block, Term::Br(end));
        shader.m.terminate(end, Term::Ret);
    }
    Ok(shader.finish())
}

/// D3D orders a strip as (0, 1, 2), (1, 3, 2). Keep the same
/// diagonal and oriented triangles as the cut version for each corner.
fn strip_vertices<T: Copy, C: Copy>(
    [p0, p1, p2, fourth]: [T; 4],
    [c0, c1, c2]: [C; 3],
    first_two: C,
    mut select: impl FnMut(C, T, T) -> T,
) -> [T; 4] {
    let first = select(c2, p2, p0);
    let first = select(first_two, p1, first);
    let second = select(c2, p0, p1);
    let second = select(c1, p2, second);
    let second = select(c0, fourth, second);
    let third = select(c2, p1, p2);
    let third = select(first_two, p0, third);
    [first, second, third, select(c0, p2, fourth)]
}

/// Column `col` of input `id` at vertex `vertex` of the triangle.
fn load(shader: &mut Shader, identifier: usize, column: u8, vertex: u32) -> V {
    let comp = shader.inputs[identifier].comp;
    let (name, type_id) = match comp {
        9 => ("loadInput.f32", shader.t.f32),
        8 => ("loadInput.f16", shader.m.half()),
        2 | 3 => ("loadInput.i16", shader.m.int(16)),
        _ => ("loadInput.i32", shader.t.i32),
    };
    let arguments = [
        shader.m.i32(identifier as u32),
        shader.m.i32(0),
        shader.m.i8(column),
        shader.m.i32(vertex),
    ];
    let record = shader.entry;
    let operation_result = shader.op(record, name, Attr::ReadNone, type_id, 4, &arguments);
    if comp == 8 {
        shader
            .m
            .cast(record, Cast::FpExt, operation_result, shader.t.f32)
    } else {
        operation_result
    }
}

/// Two floats are equal.
fn same(shader: &mut Shader, first: V, second: V) -> V {
    let record = shader.entry;
    shader.m.cmp(record, pred::OEQ, first, second)
}

fn both(shader: &mut Shader, first: V, second: V) -> V {
    let record = shader.entry;
    shader.m.bin(record, Bin::And, first, second)
}

fn either(shader: &mut Shader, first: V, second: V) -> V {
    let record = shader.entry;
    shader.m.bin(record, Bin::Or, first, second)
}

fn not(shader: &mut Shader, a: V) -> V {
    let (record, enabled) = (shader.entry, shader.m.bool(true));
    shader.m.bin(record, Bin::Xor, a, enabled)
}

/// Detects rectangle corner orientation in block `b` from the three vertices'
/// clip-space `(x, y, w)` coordinates (exact `rect_list_gs` semantics).
/// Returns `(corner[0..3], is_rect)`.
fn detect_corners_in(
    shader: &mut Shader,
    number: usize,
    x: [V; 3],
    y: [V; 3],
    w: [V; 3],
) -> ([V; 3], V) {
    let same_b = |shader: &mut Shader, first: V, c: V| shader.m.cmp(number, pred::OEQ, first, c);
    let both_b = |shader: &mut Shader, first: V, c: V| shader.m.bin(number, Bin::And, first, c);
    let either_b = |shader: &mut Shader, first: V, c: V| shader.m.bin(number, Bin::Or, first, c);
    let not_b = |shader: &mut Shader, first: V| {
        let enabled = shader.m.bool(true);
        shader.m.bin(number, Bin::Xor, first, enabled)
    };
    let zero = shader.m.f32(0);
    let mut plain = shader.m.cmp(number, pred::OGT, w[0], zero);
    for &another in &w[1..] {
        let one_w = same_b(shader, another, w[0]);
        plain = both_b(shader, plain, one_w);
    }
    for (i, j) in [(0, 1), (0, 2), (1, 2)] {
        let (same_x, same_y) = (same_b(shader, x[i], x[j]), same_b(shader, y[i], y[j]));
        let together = both_b(shader, same_x, same_y);
        let apart = not_b(shader, together);
        plain = both_b(shader, plain, apart);
    }
    let mut corner = [shader.m.bool(false); 3];
    for index in 0..3 {
        let (first, c) = ((index + 1) % 3, (index + 2) % 3);
        let (xa, yc) = (
            same_b(shader, x[index], x[first]),
            same_b(shader, y[index], y[c]),
        );
        let (xc, ya) = (
            same_b(shader, x[index], x[c]),
            same_b(shader, y[index], y[first]),
        );
        let (single, another) = (both_b(shader, xa, yc), both_b(shader, xc, ya));
        let shares = either_b(shader, single, another);
        let mut here = both_b(shader, shares, plain);
        for &located in &corner[..index] {
            let earlier = not_b(shader, located);
            here = both_b(shader, here, earlier);
        }
        corner[index] = here;
    }
    let first_two = either_b(shader, corner[0], corner[1]);
    let is_rect = either_b(shader, first_two, corner[2]);
    (corner, is_rect)
}

/// Linearly continues float attribute `[p0, p1, p2]` into the 4th rectangle
/// corner `a + b - corner` (exact `rect_list_gs` semantics).
fn fourth_float_in(shader: &mut Shader, number: usize, [p0, p1, p2]: [V; 3], corner: [V; 3]) -> V {
    let mut fourth = p0;
    for (index, (first, c, location)) in [(p1, p2, p0), (p2, p0, p1), (p0, p1, p2)]
        .into_iter()
        .enumerate()
    {
        let running_sum = shader.m.bin(number, Bin::Add, first, c);
        let opposite = shader.m.bin(number, Bin::Sub, running_sum, location);
        fourth = shader.m.select(number, corner[index], opposite, fourth);
    }
    fourth
}

fn output_ty(shader: &mut Shader, comp: u8) -> Ty {
    match comp {
        9 => shader.t.f32,
        8 => shader.m.half(),
        2 | 3 => shader.m.int(16),
        _ => shader.t.i32,
    }
}

fn typed_zero(shader: &mut Shader, comp: u8) -> V {
    match comp {
        9 => shader.m.f32(0),
        8 => shader.m.f16(0),
        2 | 3 => shader.m.i16(0),
        _ => shader.m.i32(0),
    }
}

/// Canonicalized VS body ready to be wrapped as either `rect_list_ms` or
/// `rect_expand_vs`.
struct CanonicalVs {
    body_entry: usize,
    vs_done: usize,
    body_blocks: Vec<usize>,
    position: usize,
    vid_loads: Vec<V>,
    iid_loads: Vec<V>,
    /// Output SSA values at `vs_done`, indexed `[elem_id][col]`.
    outputs: Vec<Vec<V>>,
}

/// Validates and canonicalizes a lowered VS `Shader` in-place:
/// - splits entry block (`0`) out so block `0` is empty for the new prologue;
/// - redirects every reachable `Term::Ret` to a single `vs_done` block;
/// - strips `storeOutput` instructions and reconstructs exact SSA output values
///   at `vs_done` via memoized Braun-style Phi insertion;
/// - collects all `loadInput` instructions for `SV_VertexID` / `SV_InstanceID`.
fn canonicalize_vs(
    s: &mut Shader,
    ps_rect_details: &PsRectInfo,
    chosen_mode: RectTransform,
) -> Result<CanonicalVs, ShaderError> {
    let unsupported = |subject| ShaderError::Unsupported {
        offset: 0,
        what: subject,
    };
    let position = check_signatures_eligible(&s.inputs, &s.outputs, ps_rect_details, chosen_mode)?;
    if s.pixel || s.mesh.is_some() || s.geometry.is_some() || s.threads.is_some() {
        return Err(unsupported(
            "zero-GS rect: input shader is not a vertex shader",
        ));
    }

    if chosen_mode == RectTransform::ExpandTriangles {
        let stores = s.m.store_provenance();
        if stores.store_flags != 0 {
            return Err(unsupported(
                "zero-GS rect expand-vs: vertex shader performs UAV/memory writes",
            ));
        }
    }

    // Build flat output slot table: `(elem_id, col)` -> `slot`.
    let mut slot_of: FxHashMap<(usize, u8), usize> = FxHashMap::default();
    let mut slot_metadata: Vec<(usize, u8, u8)> = Vec::new();
    for (index, output) in s.outputs.iter().enumerate() {
        for column in 0..output.cols {
            let slot = slot_metadata.len();
            slot_of.insert((index, column), slot);
            slot_metadata.push((index, column, output.comp));
        }
    }

    let body_entry = s.m.split_entry();
    let reachable = s.m.reachable_blocks(body_entry);
    let reach_set: FxHashSet<usize> = reachable.iter().copied().collect();

    let mut vid_loads: Vec<V> = Vec::new();
    let mut interface_id_loads: Vec<V> = Vec::new();
    let mut last_write: FxHashMap<(usize, usize), V> = FxHashMap::default();
    let mut to_remove: FxHashMap<usize, FxHashSet<u32>> = FxHashMap::default();
    let mut written_slots: Vec<bool> = vec![false; slot_metadata.len()];

    for &item in &reachable {
        let content: Vec<u32> = s.m.block_body(item).to_vec();
        for identifier in content {
            let Some((callee, arguments, result_ty)) = s.m.inst_call(identifier) else {
                continue;
            };
            let short = callee.strip_prefix("dx.op.").unwrap_or(callee);
            let base = short.split('.').next().unwrap_or(short);
            if matches!(
                base,
                "barrier"
                    | "waveIsFirstLane"
                    | "waveGetLaneIndex"
                    | "waveGetLaneCount"
                    | "waveAnyTrue"
                    | "waveAllTrue"
                    | "waveActiveAllEqual"
                    | "waveActiveBallot"
                    | "waveReadLaneAt"
                    | "waveActiveOp"
                    | "waveActiveBit"
                    | "wavePrefixOp"
                    | "quadReadLaneAt"
                    | "quadOp"
                    | "quadVote"
                    | "waveAllBitCount"
                    | "wavePrefixBitCount"
                    | "waveMatch"
                    | "waveMultiPrefixOp"
                    | "waveMultiPrefixBitCount"
            ) {
                return Err(unsupported(
                    "zero-GS rect: vertex shader uses wave/quad/barrier op",
                ));
            }
            if base == "loadInput" {
                let Some(signature_id) = arguments
                    .get(1)
                    .and_then(|&argument| s.m.int_value(argument))
                    .map(|this_item| this_item as usize)
                else {
                    return Err(unsupported("zero-GS rect: dynamic loadInput signature id"));
                };
                let row_ok = arguments
                    .get(2)
                    .and_then(|&argument| s.m.int_value(argument))
                    == Some(0);
                let column_ok = arguments
                    .get(3)
                    .and_then(|&argument| s.m.int_value(argument))
                    == Some(0);
                let Some(element) = s.inputs.get(signature_id) else {
                    return Err(unsupported(
                        "zero-GS rect: out-of-range loadInput signature id",
                    ));
                };
                if !row_ok || !column_ok || result_ty != s.t.i32 {
                    return Err(unsupported(
                        "zero-GS rect: unsupported loadInput row/col/type",
                    ));
                }
                match element.kind {
                    1 => vid_loads.push(V::Inst(identifier)),
                    2 => interface_id_loads.push(V::Inst(identifier)),
                    _ => {
                        return Err(unsupported(
                            "zero-GS rect: vertex shader loads non-system-value IA input",
                        ));
                    }
                }
                to_remove.entry(item).or_default().insert(identifier);
            } else if base == "storeOutput" {
                let Some(signature_id) = arguments
                    .get(1)
                    .and_then(|&argument| s.m.int_value(argument))
                    .map(|this_item| this_item as usize)
                else {
                    return Err(unsupported(
                        "zero-GS rect: dynamic storeOutput signature id",
                    ));
                };
                let row_ok = arguments
                    .get(2)
                    .and_then(|&argument| s.m.int_value(argument))
                    == Some(0);
                let Some(column) = arguments
                    .get(3)
                    .and_then(|&argument| s.m.int_value(argument))
                    .map(|this_item| this_item as u8)
                else {
                    return Err(unsupported("zero-GS rect: dynamic storeOutput column"));
                };
                let Some(&argument) = arguments.get(4) else {
                    return Err(unsupported("zero-GS rect: malformed storeOutput"));
                };
                if !row_ok {
                    return Err(unsupported("zero-GS rect: non-zero storeOutput row"));
                }
                let Some(&slot) = slot_of.get(&(signature_id, column)) else {
                    return Err(unsupported(
                        "zero-GS rect: out-of-range storeOutput element/col",
                    ));
                };
                let expected = output_ty(s, slot_metadata[slot].2);
                if s.m.type_of(argument) != expected {
                    return Err(unsupported(
                        "zero-GS rect: unexpected storeOutput value type",
                    ));
                }
                last_write.insert((item, slot), argument);
                written_slots[slot] = true;
                to_remove.entry(item).or_default().insert(identifier);
            }
        }
    }

    // Require all 4 SV_Position components to be written somewhere.
    for column in 0..4u8 {
        let slot = slot_of[&(position, column)];
        if !written_slots[slot] {
            return Err(unsupported(
                "zero-GS rect: SV_Position component never written",
            ));
        }
    }

    // Remove loadInput & storeOutput instructions from VS blocks.
    for (b, ids) in &to_remove {
        s.m.remove_body_insts(*b, |identifier| ids.contains(&identifier));
    }

    // Redirect every reachable `Term::Ret` to a single unified `vs_done` block.
    let vs_done = s.m.new_block();
    let mut result_predicates: Vec<usize> = Vec::new();
    for &b in &reachable {
        if matches!(s.m.term(b), Some(Term::Ret)) {
            s.m.terminate(b, Term::Br(vs_done));
            result_predicates.push(b);
        }
    }
    if result_predicates.is_empty() {
        return Err(unsupported(
            "zero-GS rect: vertex shader has no reachable return",
        ));
    }

    // Build predecessor lists over `reachable` + `vs_done`.
    let mut body_blocks = reachable;
    body_blocks.push(vs_done);
    let mut predicates: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
    for &body_block in &body_blocks {
        predicates.entry(body_block).or_default();
    }
    for &body_block in &body_blocks {
        if body_block == vs_done {
            continue;
        }
        for succ in s.m.block_succs(body_block) {
            if succ == vs_done || reach_set.contains(&succ) {
                predicates.entry(succ).or_default().push(body_block);
            }
        }
    }
    // Deduplicate predecessor lists while preserving deterministic order (e.g.
    // CondBr(c, x, x) has duplicate successor `x`; LLVM Phis still expect one
    // entry per CFG edge, so keep edge multiplicity intact — DO NOT dedup!).

    // Reconstruct exact SSA output values at `vs_done` for every `(elem, col)`.
    let mut entry_memo: FxHashMap<(usize, usize), V> = FxHashMap::default();
    #[allow(clippy::too_many_arguments)]
    fn resolve_exit(
        shader: &mut Shader,
        number: usize,
        slot: usize,
        comp: u8,
        is_position: bool,
        body_entry: usize,
        last_write: &FxHashMap<(usize, usize), V>,
        predicates: &FxHashMap<usize, Vec<usize>>,
        entry_memo: &mut FxHashMap<(usize, usize), V>,
    ) -> Result<V, ShaderError> {
        if let Some(&v) = last_write.get(&(number, slot)) {
            return Ok(v);
        }
        resolve_entry(
            shader,
            number,
            slot,
            comp,
            is_position,
            body_entry,
            last_write,
            predicates,
            entry_memo,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_entry(
        shader: &mut Shader,
        number: usize,
        slot: usize,
        comp: u8,
        is_position: bool,
        body_entry: usize,
        last_write: &FxHashMap<(usize, usize), V>,
        predicates: &FxHashMap<usize, Vec<usize>>,
        entry_memo: &mut FxHashMap<(usize, usize), V>,
    ) -> Result<V, ShaderError> {
        if let Some(&v) = entry_memo.get(&(number, slot)) {
            return Ok(v);
        }
        if number == body_entry {
            if is_position {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "zero-GS rect: SV_Position not written on all paths",
                });
            }
            let z = typed_zero(shader, comp);
            entry_memo.insert((number, slot), z);
            return Ok(z);
        }
        let ps = predicates.get(&number).map(Vec::as_slice).unwrap_or(&[]);
        if ps.is_empty() {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "zero-GS rect: unreachable block during SSA output capture",
            });
        }
        if ps.len() == 1 {
            let resolve_exit_result = resolve_exit(
                shader,
                ps[0],
                slot,
                comp,
                is_position,
                body_entry,
                last_write,
                predicates,
                entry_memo,
            )?;
            entry_memo.insert((number, slot), resolve_exit_result);
            return Ok(resolve_exit_result);
        }
        let type_id = output_ty(shader, comp);
        let phi = shader.m.phi(number, type_id);
        entry_memo.insert((number, slot), phi);
        let mut incoming = Vec::with_capacity(ps.len());
        for &item in ps {
            let resolve_exit_result = resolve_exit(
                shader,
                item,
                slot,
                comp,
                is_position,
                body_entry,
                last_write,
                predicates,
                entry_memo,
            )?;
            incoming.push((resolve_exit_result, item));
        }
        shader.m.set_phi(phi, incoming);
        Ok(phi)
    }

    let out_specs: Vec<(u8, u8)> = s
        .outputs
        .iter()
        .map(|output| (output.cols, output.comp))
        .collect();
    let mut outputs: Vec<Vec<V>> = Vec::with_capacity(out_specs.len());
    for (element_id, (ncols, comp)) in out_specs.into_iter().enumerate() {
        let mut columns = Vec::with_capacity(usize::from(ncols));
        for column in 0..ncols {
            let slot = slot_of[&(element_id, column)];
            let v = if written_slots[slot] {
                resolve_entry(
                    s,
                    vs_done,
                    slot,
                    comp,
                    element_id == position,
                    body_entry,
                    &last_write,
                    &predicates,
                    &mut entry_memo,
                )?
            } else {
                typed_zero(s, comp)
            };
            columns.push(v);
        }
        outputs.push(columns);
    }

    Ok(CanonicalVs {
        body_entry,
        vs_done,
        body_blocks,
        position,
        vid_loads,
        iid_loads: interface_id_loads,
        outputs,
    })
}

/// Transforms a lowered zero-IA `TOPO(19)` vertex `Shader` in-place into either
/// a pure-native `ms_6_6` (`RectTransform::MeshShader`) or `vs_6_6`
/// (`RectTransform::ExpandTriangles`) rectangle shader.
pub(crate) fn transform_vs_to_rect(
    shader: &mut Shader,
    ps_rect_details: &PsRectInfo,
    chosen_mode: RectTransform,
) -> Result<(), ShaderError> {
    let vs = canonicalize_vs(shader, ps_rect_details, chosen_mode)?;
    match chosen_mode {
        RectTransform::MeshShader => build_rect_list_ms(shader, ps_rect_details, vs),
        RectTransform::ExpandTriangles => build_rect_expand_vs(shader, ps_rect_details, vs),
    }
}

/// Option A (Primary): Pure-native `rect_list_ms` (`ms_6_6`, `[32, 1, 1]`, `10`
/// rects/group -> `<=40` verts, `<=20` tris, `WaveReadLaneAt` +
/// `SetMeshOutputCounts` pre-raster NaN/culled-tile compaction).
fn build_rect_list_ms(
    shader: &mut Shader,
    ps_rect_details: &PsRectInfo,
    mut canonical_vs: CanonicalVs,
) -> Result<(), ShaderError> {
    let millis_entry = shader.entry; // block 0
    let vs_merge = shader.m.new_block();
    let gather_block = shader.m.new_block();
    let emit_live_block = shader.m.new_block();
    let emit_rect_block = shader.m.new_block();
    let millis_result = shader.m.new_block();

    // --- Prologue (block 0): lane/group mapping + bounds check ---
    let i32t = shader.t.i32;
    let f32t = shader.t.f32;
    let lane = shader.op(
        millis_entry,
        "flattenedThreadIdInGroup.i32",
        Attr::ReadNone,
        i32t,
        96,
        &[],
    );
    let c0 = shader.m.i32(0);
    let c1 = shader.m.i32(1);
    let c2 = shader.m.i32(2);
    let c3 = shader.m.i32(3);
    let c4 = shader.m.i32(4);
    let c9 = shader.m.i32(9);
    let c10 = shader.m.i32(10);
    let c30 = shader.m.i32(30);
    let c65535 = shader.m.i32(RECT_MS_MAX_GROUPS_X);
    let gx = shader.op(millis_entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[c0]);
    let gy = shader.op(millis_entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[c1]);
    let gz = shader.op(millis_entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[c2]);

    let rect_cb = shader.rect_draw_cbv_handle();
    let draw_row = shader.op(
        millis_entry,
        "cbufferLoadLegacy.i32",
        Attr::ReadOnly,
        shader.t.cbuf_ret,
        59,
        &[rect_cb, c0],
    );
    let total_rects = shader.m.extract(millis_entry, draw_row, 0);
    let base_rect = shader.m.extract(millis_entry, draw_row, 1);
    let instruction_word = shader.m.extract(millis_entry, draw_row, 2);
    let total_instances = shader.m.extract(millis_entry, draw_row, 3);

    // Bit 31 of word 2 selects high-instance Z-fold mode (iid = gz * 65535 + gy,
    // group_id = gx) for indirect draws with icount > 65535; normal mode uses
    // group_id = gz * 65535 + gx and iid = (word2 & 0x7fff_ffff) + gy.
    let c_sign_bit = shader.m.i32(0x8000_0000);
    let c_instruction_mask = shader.m.i32(0x7fff_ffff);
    let instruction_z_bits = shader
        .m
        .bin(millis_entry, Bin::And, instruction_word, c_sign_bit);
    let instruction_z_mode = shader.m.cmp(millis_entry, pred::NE, instruction_z_bits, c0);
    let base_instance = shader
        .m
        .bin(millis_entry, Bin::And, instruction_word, c_instruction_mask);

    let gz_mul = shader.m.bin(millis_entry, Bin::Mul, gz, c65535);
    let group_id_z = shader.m.bin(millis_entry, Bin::Add, gz_mul, gx);
    let group_id = shader
        .m
        .select(millis_entry, instruction_z_mode, gx, group_id_z);
    let group_rect_base = shader.m.bin(millis_entry, Bin::Mul, group_id, c10);

    let interface_id_z = shader.m.bin(millis_entry, Bin::Add, gz_mul, gy);
    let interface_id_relative =
        shader
            .m
            .select(millis_entry, instruction_z_mode, interface_id_z, gy);
    let interface_id = shader
        .m
        .bin(millis_entry, Bin::Add, base_instance, interface_id_relative);
    let instruction_lt_total =
        shader
            .m
            .cmp(millis_entry, pred::IULT, interface_id, total_instances);

    let local_rect = shader.m.bin(millis_entry, Bin::UDiv, lane, c3);
    let local_rect_x3 = shader.m.bin(millis_entry, Bin::Mul, local_rect, c3);
    let local_vertex = shader.m.bin(millis_entry, Bin::Sub, lane, local_rect_x3);
    let rect_index = shader
        .m
        .bin(millis_entry, Bin::Add, group_rect_base, local_rect);
    let lane_lt_30 = shader.m.cmp(millis_entry, pred::IULT, lane, c30);
    let rect_lt_total = shader
        .m
        .cmp(millis_entry, pred::IULT, rect_index, total_rects);
    let lane_rect_ok = shader
        .m
        .bin(millis_entry, Bin::And, lane_lt_30, rect_lt_total);
    let in_bounds = shader
        .m
        .bin(millis_entry, Bin::And, lane_rect_ok, instruction_lt_total);

    let abs_rect_index = shader.m.bin(millis_entry, Bin::Add, base_rect, rect_index);
    let rect_x3 = shader.m.bin(millis_entry, Bin::Mul, abs_rect_index, c3);
    let vid = shader.m.bin(millis_entry, Bin::Add, rect_x3, local_vertex);

    for &vid_load in &canonical_vs.vid_loads {
        shader.m.replace_uses(vid_load, vid);
        for columns in &mut canonical_vs.outputs {
            for this_column in columns {
                if *this_column == vid_load {
                    *this_column = vid;
                }
            }
        }
    }
    for &interface_id_load in &canonical_vs.iid_loads {
        shader.m.replace_uses(interface_id_load, interface_id);
        for columns in &mut canonical_vs.outputs {
            for this_column in columns {
                if *this_column == interface_id_load {
                    *this_column = interface_id;
                }
            }
        }
    }

    shader.m.terminate(
        millis_entry,
        Term::CondBr(in_bounds, canonical_vs.body_entry, vs_merge),
    );
    shader.m.terminate(canonical_vs.vs_done, Term::Br(vs_merge));

    // --- vs_merge (ALL 32 lanes reconverged!): Phi outputs + position shuffle + culling ---
    let mut merged: Vec<Vec<V>> = Vec::with_capacity(shader.outputs.len());
    for (element_id, columns) in canonical_vs.outputs.iter().enumerate() {
        let comp = shader.outputs[element_id].comp;
        let type_id = output_ty(shader, comp);
        let z = typed_zero(shader, comp);
        let mut mcols = Vec::with_capacity(columns.len());
        for &vs_value in columns {
            let phi = shader.m.phi(vs_merge, type_id);
            shader.m.set_phi(
                phi,
                vec![(vs_value, canonical_vs.vs_done), (z, millis_entry)],
            );
            mcols.push(phi);
        }
        merged.push(mcols);
    }

    let lane_lt_10 = shader.m.cmp(vs_merge, pred::IULT, lane, c10);
    let r_clamped = shader.m.select(vs_merge, lane_lt_10, lane, c9);
    let l0 = shader.m.bin(vs_merge, Bin::Mul, r_clamped, c3);
    let l1 = shader.m.bin(vs_merge, Bin::Add, l0, c1);
    let l2 = shader.m.bin(vs_merge, Bin::Add, l0, c2);
    let source_lanes = [l0, l1, l2];

    let out_relative_rect = shader.m.bin(vs_merge, Bin::Add, group_rect_base, lane);
    let out_lt_total = shader
        .m
        .cmp(vs_merge, pred::IULT, out_relative_rect, total_rects);
    let out_lane_rect = shader.m.bin(vs_merge, Bin::And, lane_lt_10, out_lt_total);
    let rect_valid = shader
        .m
        .bin(vs_merge, Bin::And, out_lane_rect, instruction_lt_total);
    let out_rect_index = shader
        .m
        .bin(vs_merge, Bin::Add, base_rect, out_relative_rect);

    // Gather SV_Position [col][k=0..3] via WaveReadLaneAt.f32 (all 32 lanes active).
    let mut pos = [[c0; 3]; 4];
    for column in 0..4 {
        let value = merged[canonical_vs.position][column];
        for this_index in 0..3 {
            pos[column][this_index] = shader.op(
                vs_merge,
                "waveReadLaneAt.f32",
                Attr::NoUnwind,
                f32t,
                117,
                &[value, source_lanes[this_index]],
            );
        }
    }

    // Pre-raster culling: drop any rect with NaN in SV_Position or all-3 w <= 0.
    let uno0 = shader.m.cmp(vs_merge, pred::UNO, pos[0][0], pos[0][1]);
    let uno1 = shader.m.cmp(vs_merge, pred::UNO, pos[0][2], pos[1][0]);
    let uno2 = shader.m.cmp(vs_merge, pred::UNO, pos[1][1], pos[1][2]);
    let uno3 = shader.m.cmp(vs_merge, pred::UNO, pos[2][0], pos[2][1]);
    let uno4 = shader.m.cmp(vs_merge, pred::UNO, pos[2][2], pos[3][0]);
    let uno5 = shader.m.cmp(vs_merge, pred::UNO, pos[3][1], pos[3][2]);
    let any_nan_a = shader.m.bin(vs_merge, Bin::Or, uno0, uno1);
    let any_nan_b = shader.m.bin(vs_merge, Bin::Or, uno2, uno3);
    let any_nan_c = shader.m.bin(vs_merge, Bin::Or, uno4, uno5);
    let any_nan_ab = shader.m.bin(vs_merge, Bin::Or, any_nan_a, any_nan_b);
    let any_nan = shader.m.bin(vs_merge, Bin::Or, any_nan_ab, any_nan_c);

    let fzero = shader.m.f32(0);
    let w0_le = shader.m.cmp(vs_merge, pred::OLE, pos[3][0], fzero);
    let w1_le = shader.m.cmp(vs_merge, pred::OLE, pos[3][1], fzero);
    let w2_le = shader.m.cmp(vs_merge, pred::OLE, pos[3][2], fzero);
    let w01_le = shader.m.bin(vs_merge, Bin::And, w0_le, w1_le);
    let all_w_le = shader.m.bin(vs_merge, Bin::And, w01_le, w2_le);

    let culled = shader.m.bin(vs_merge, Bin::Or, any_nan, all_w_le);
    let btrue = shader.m.bool(true);
    let not_culled = shader.m.bin(vs_merge, Bin::Xor, culled, btrue);
    let is_live = shader.m.bin(vs_merge, Bin::And, rect_valid, not_culled);

    // Exact rect_list_gs corner detection.
    let (corner, raw_is_rect) = detect_corners_in(shader, vs_merge, pos[0], pos[1], pos[3]);
    let is_rect = shader.m.bin(vs_merge, Bin::And, is_live, raw_is_rect);
    let corner_live = [
        shader.m.bin(vs_merge, Bin::And, corner[0], is_rect),
        shader.m.bin(vs_merge, Bin::And, corner[1], is_rect),
        shader.m.bin(vs_merge, Bin::And, corner[2], is_rect),
    ];

    // Wave compaction (0 LDS, 0 barriers) -> SetMeshOutputCounts(total_verts, total_prims).
    let v_if_live = shader.m.select(vs_merge, is_rect, c4, c3);
    let v_need = shader.m.select(vs_merge, is_live, v_if_live, c0);
    let p_if_live = shader.m.select(vs_merge, is_rect, c2, c1);
    let p_need = shader.m.select(vs_merge, is_live, p_if_live, c0);

    let operation_sum = shader.m.i8(0);
    let sop_unsigned = shader.m.i8(1);
    let total_verts = shader.op(
        vs_merge,
        "waveActiveOp.i32",
        Attr::NoUnwind,
        i32t,
        119,
        &[v_need, operation_sum, sop_unsigned],
    );
    let total_prims = shader.op(
        vs_merge,
        "waveActiveOp.i32",
        Attr::NoUnwind,
        i32t,
        119,
        &[p_need, operation_sum, sop_unsigned],
    );
    let v_base = shader.op(
        vs_merge,
        "wavePrefixOp.i32",
        Attr::NoUnwind,
        i32t,
        121,
        &[v_need, operation_sum, sop_unsigned],
    );
    let p_base = shader.op(
        vs_merge,
        "wavePrefixOp.i32",
        Attr::NoUnwind,
        i32t,
        121,
        &[p_need, operation_sum, sop_unsigned],
    );
    let void = shader.t.void;
    shader.op(
        vs_merge,
        "setMeshOutputCounts",
        Attr::NoUnwind,
        void,
        168,
        &[total_verts, total_prims],
    );

    // Uniform early exit when all 10 rects in this wave were culled!
    let has_any = shader.m.cmp(vs_merge, pred::NE, total_prims, c0);
    shader
        .m
        .terminate(vs_merge, Term::CondBr(has_any, gather_block, millis_result));

    // --- gather_blk (UNIFORM — all 32 lanes active): WaveReadLaneAt non-position outputs ---
    enum GatheredAttr {
        /// Flat (integer or `nointerpolation`): only `p0` is needed (in native store type).
        Flat(V),
        /// Smooth float (`f32`, or `f16` promoted to `f32`): `[p0, p1, p2]`.
        SmoothFloat([V; 3]),
    }
    let mut gathered: Vec<Vec<GatheredAttr>> = Vec::with_capacity(shader.outputs.len());
    for (element_id, mcols) in merged.iter().enumerate() {
        if element_id == canonical_vs.position {
            gathered.push(
                pos.iter()
                    .map(|&this_position| GatheredAttr::SmoothFloat(this_position))
                    .collect(),
            );
            continue;
        }
        let element = &shader.outputs[element_id];
        let comp = element.comp;
        let flat = ps_rect_details.is_flat(element);
        let mut gcols = Vec::with_capacity(mcols.len());
        for &mcol in mcols {
            if flat {
                let p0 = match comp {
                    9 => shader.op(
                        gather_block,
                        "waveReadLaneAt.f32",
                        Attr::NoUnwind,
                        f32t,
                        117,
                        &[mcol, l0],
                    ),
                    8 => {
                        let i16t = shader.m.int(16);
                        let f16t = shader.m.half();
                        let as_i16 = shader.m.cast(gather_block, Cast::Bitcast, mcol, i16t);
                        let as_i32 = shader.m.cast(gather_block, Cast::ZExt, as_i16, i32t);
                        let read = shader.op(
                            gather_block,
                            "waveReadLaneAt.i32",
                            Attr::NoUnwind,
                            i32t,
                            117,
                            &[as_i32, l0],
                        );
                        let tr = shader.m.cast(gather_block, Cast::Trunc, read, i16t);
                        shader.m.cast(gather_block, Cast::Bitcast, tr, f16t)
                    }
                    2 | 3 => {
                        let i16t = shader.m.int(16);
                        let as_i32 = shader.m.cast(gather_block, Cast::ZExt, mcol, i32t);
                        let read = shader.op(
                            gather_block,
                            "waveReadLaneAt.i32",
                            Attr::NoUnwind,
                            i32t,
                            117,
                            &[as_i32, l0],
                        );
                        shader.m.cast(gather_block, Cast::Trunc, read, i16t)
                    }
                    _ => shader.op(
                        gather_block,
                        "waveReadLaneAt.i32",
                        Attr::NoUnwind,
                        i32t,
                        117,
                        &[mcol, l0],
                    ),
                };
                gcols.push(GatheredAttr::Flat(p0));
            } else {
                let value_f32 = if comp == 8 {
                    shader.m.cast(gather_block, Cast::FpExt, mcol, f32t)
                } else {
                    mcol
                };
                let mut triple = [c0; 3];
                for this_index in 0..3 {
                    triple[this_index] = shader.op(
                        gather_block,
                        "waveReadLaneAt.f32",
                        Attr::NoUnwind,
                        f32t,
                        117,
                        &[value_f32, source_lanes[this_index]],
                    );
                }
                gcols.push(GatheredAttr::SmoothFloat(triple));
            }
        }
        gathered.push(gcols);
    }
    shader.m.terminate(
        gather_block,
        Term::CondBr(is_live, emit_live_block, millis_result),
    );

    // --- emit_live_blk: emit v0..v2 + Tri 0 ---
    let v0 = v_base;
    let v1 = shader.m.bin(emit_live_block, Bin::Add, v_base, c1);
    let v2 = shader.m.bin(emit_live_block, Bin::Add, v_base, c2);
    let v3 = shader.m.bin(emit_live_block, Bin::Add, v_base, c3);
    let v_indices = [v0, v1, v2];

    let store_vertex = |shader: &mut Shader,
                        block: usize,
                        element_id: usize,
                        column: u8,
                        comp: u8,
                        value: V,
                        vidx: V| {
        let (name, store_value) = match comp {
            9 => ("storeVertexOutput.f32", value),
            8 => {
                let f16t = shader.m.half();
                let v = if shader.m.type_of(value) == shader.t.f32 {
                    shader.m.cast(block, Cast::FpTrunc, value, f16t)
                } else {
                    value
                };
                ("storeVertexOutput.f16", v)
            }
            2 | 3 => ("storeVertexOutput.i16", value),
            _ => ("storeVertexOutput.i32", value),
        };
        let arguments = [
            shader.m.i32(element_id as u32),
            shader.m.i32(0),
            shader.m.i8(column),
            store_value,
            vidx,
        ];
        shader.op(block, name, Attr::NoUnwind, shader.t.void, 171, &arguments);
    };

    for (element_id, gcols) in gathered.iter().enumerate() {
        let comp = shader.outputs[element_id].comp;
        for (column, attribute) in gcols.iter().enumerate() {
            let column_u8 = column as u8;
            match *attribute {
                GatheredAttr::Flat(p0) => {
                    for &vidx in &v_indices {
                        store_vertex(
                            shader,
                            emit_live_block,
                            element_id,
                            column_u8,
                            comp,
                            p0,
                            vidx,
                        );
                    }
                }
                GatheredAttr::SmoothFloat(triple) => {
                    for this_index in 0..3 {
                        store_vertex(
                            shader,
                            emit_live_block,
                            element_id,
                            column_u8,
                            comp,
                            triple[this_index],
                            v_indices[this_index],
                        );
                    }
                }
            }
        }
    }

    // Tri 0: corner[0] -> (v0, v1, v3); corner[1] / corner[2] / !is_rect -> (v0, v1, v2).
    let t0_i2 = shader.m.select(emit_live_block, corner_live[0], v3, v2);
    shader.op(
        emit_live_block,
        "emitIndices",
        Attr::NoUnwind,
        void,
        169,
        &[p_base, v0, v1, t0_i2],
    );
    if ps_rect_details.wants_prim_id {
        let zero8 = shader.m.i8(0);
        shader.op(
            emit_live_block,
            "storePrimitiveOutput.i32",
            Attr::NoUnwind,
            void,
            172,
            &[c0, c0, zero8, out_rect_index, p_base],
        );
    }
    shader.m.terminate(
        emit_live_block,
        Term::CondBr(is_rect, emit_rect_block, millis_result),
    );

    // --- emit_rect_blk: emit v3 + Tri 1 ---
    for (element_id, gcols) in gathered.iter().enumerate() {
        let comp = shader.outputs[element_id].comp;
        for (column, attribute) in gcols.iter().enumerate() {
            let column_u8 = column as u8;
            let val3 = match *attribute {
                GatheredAttr::Flat(p0) => p0,
                GatheredAttr::SmoothFloat(triple) => {
                    fourth_float_in(shader, emit_rect_block, triple, corner_live)
                }
            };
            store_vertex(
                shader,
                emit_rect_block,
                element_id,
                column_u8,
                comp,
                val3,
                v3,
            );
        }
    }
    // Tri 1: corner[0] -> (v0, v3, v2); corner[1] -> (v0, v2, v3); corner[2] -> (v0, v3, v1).
    let p1 = shader.m.bin(emit_rect_block, Bin::Add, p_base, c1);
    let t1_i1 = shader.m.select(emit_rect_block, corner_live[1], v2, v3);
    let t1_i2_02 = shader.m.select(emit_rect_block, corner_live[0], v2, v1);
    let t1_i2 = shader
        .m
        .select(emit_rect_block, corner_live[1], v3, t1_i2_02);
    shader.op(
        emit_rect_block,
        "emitIndices",
        Attr::NoUnwind,
        void,
        169,
        &[p1, v0, t1_i1, t1_i2],
    );
    if ps_rect_details.wants_prim_id {
        let zero8 = shader.m.i8(0);
        shader.op(
            emit_rect_block,
            "storePrimitiveOutput.i32",
            Attr::NoUnwind,
            void,
            172,
            &[c0, c0, zero8, out_rect_index, p1],
        );
    }
    shader.m.terminate(emit_rect_block, Term::Br(millis_result));
    shader.m.terminate(millis_result, Term::Ret);

    // --- Finalize MS signatures and metadata ---
    shader.inputs.clear();
    for output in &mut shader.outputs {
        output.usage = (1 << output.cols) - 1;
    }
    shader.prims.clear();
    if ps_rect_details.wants_prim_id {
        shader.prims.push(SigElement {
            name: "SV_PrimitiveID".into(),
            index: 0,
            kind: 10,
            comp: 5,
            interp: 1,
            row: Some(0),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        });
    }
    shader.threads = Some([32, 1, 1]);
    // SM 6.6 forbids `[WaveSize]` on mesh shaders; wave >= 32 is enforced by host eligibility.
    shader.wave_size = None;
    shader.mesh = Some(Mesh {
        max_vertices: 40,
        max_primitives: 20,
        topology: 2, // triangle
    });
    shader.flags |= flags::WAVE_OPS;
    Ok(())
}

/// Option B (Companion / Fallback): Pure-native `rect_expand_vs` (`vs_6_6`,
/// `6`-vertex `TRIANGLELIST` expansion per rectangle).
fn build_rect_expand_vs(
    shader: &mut Shader,
    ps_rect_details: &PsRectInfo,
    mut canonical_vs: CanonicalVs,
) -> Result<(), ShaderError> {
    let vs_entry = shader.entry; // block 0
    let i32t = shader.t.i32;
    let f32t = shader.t.f32;

    // Ensure SV_VertexID is declared in ISG1.
    let vid_signature_id = match shader.inputs.iter().position(|input| input.kind == 1) {
        Some(identifier) => {
            shader.inputs[identifier].usage |= 1;
            identifier
        }
        None => {
            let next_row = shader
                .inputs
                .iter()
                .filter_map(|input| input.row.map(|this_row| this_row + 1))
                .max()
                .unwrap_or(0);
            shader.inputs.push(SigElement {
                name: "SV_VertexID".into(),
                index: 0,
                kind: 1,
                comp: 5,
                interp: 0,
                row: Some(next_row),
                col: 0,
                cols: 1,
                usage: 1,
                half: false,
            });
            shader.inputs.len() - 1
        }
    };
    let undef_i32 = shader.m.undef(i32t);
    let vid_arguments = [
        shader.m.i32(vid_signature_id as u32),
        shader.m.i32(0),
        shader.m.i8(0),
        undef_i32,
    ];
    let vid_out = shader.op(
        vs_entry,
        "loadInput.i32",
        Attr::ReadNone,
        i32t,
        4,
        &vid_arguments,
    );

    // If the VS loaded SV_InstanceID, load it once in block 0 and share across all 3 copies.
    if !canonical_vs.iid_loads.is_empty() {
        let Some(iid_signature_id) = shader.inputs.iter().position(|input| input.kind == 2) else {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "zero-GS rect expand-vs: missing SV_InstanceID input element",
            });
        };
        shader.inputs[iid_signature_id].usage |= 1;
        let interface_id_arguments = [
            shader.m.i32(iid_signature_id as u32),
            shader.m.i32(0),
            shader.m.i8(0),
            undef_i32,
        ];
        let interface_id = shader.op(
            vs_entry,
            "loadInput.i32",
            Attr::ReadNone,
            i32t,
            4,
            &interface_id_arguments,
        );
        for &interface_id_load in &canonical_vs.iid_loads {
            shader.m.replace_uses(interface_id_load, interface_id);
            for columns in &mut canonical_vs.outputs {
                for this_column in columns {
                    if *this_column == interface_id_load {
                        *this_column = interface_id;
                    }
                }
            }
        }
    }

    let c1 = shader.m.i32(1);
    let c2 = shader.m.i32(2);
    let c3 = shader.m.i32(3);
    let c4 = shader.m.i32(4);
    let c5 = shader.m.i32(5);
    let c6 = shader.m.i32(6);
    let rect_id = shader.m.bin(vs_entry, Bin::UDiv, vid_out, c6);
    let rect_x6 = shader.m.bin(vs_entry, Bin::Mul, rect_id, c6);
    let slot = shader.m.bin(vs_entry, Bin::Sub, vid_out, rect_x6);
    let base_vid = shader.m.bin(vs_entry, Bin::Mul, rect_id, c3);
    let v0_id = base_vid;
    let v1_id = shader.m.bin(vs_entry, Bin::Add, base_vid, c1);
    let v2_id = shader.m.bin(vs_entry, Bin::Add, base_vid, c2);

    // Clone copies 1 and 2 BEFORE replacing vid_loads in copy 0 so `subst` sees original ids.
    let eval_done = shader.m.new_block();
    let mut subst2: FxHashMap<V, V> = FxHashMap::default();
    let mut subst1: FxHashMap<V, V> = FxHashMap::default();
    for &vid_load in &canonical_vs.vid_loads {
        subst1.insert(vid_load, v1_id);
        subst2.insert(vid_load, v2_id);
    }
    let (copy2_entry, map2) = shader.m.clone_subgraph(
        &canonical_vs.body_blocks,
        canonical_vs.body_entry,
        canonical_vs.vs_done,
        eval_done,
        &subst2,
    );
    let (copy1_entry, map1) = shader.m.clone_subgraph(
        &canonical_vs.body_blocks,
        canonical_vs.body_entry,
        canonical_vs.vs_done,
        copy2_entry,
        &subst1,
    );
    for &vid_load in &canonical_vs.vid_loads {
        shader.m.replace_uses(vid_load, v0_id);
        for columns in &mut canonical_vs.outputs {
            for this_column in columns {
                if *this_column == vid_load {
                    *this_column = v0_id;
                }
            }
        }
    }
    shader
        .m
        .terminate(vs_entry, Term::Br(canonical_vs.body_entry));
    shader
        .m
        .terminate(canonical_vs.vs_done, Term::Br(copy1_entry));

    // Resolve the 3 vertices' outputs in `eval_done`.
    let lookup = |fx_hash_map: &FxHashMap<V, V>, v: V| fx_hash_map.get(&v).copied().unwrap_or(v);
    let position_x = [
        canonical_vs.outputs[canonical_vs.position][0],
        lookup(&map1, canonical_vs.outputs[canonical_vs.position][0]),
        lookup(&map2, canonical_vs.outputs[canonical_vs.position][0]),
    ];
    let position_y = [
        canonical_vs.outputs[canonical_vs.position][1],
        lookup(&map1, canonical_vs.outputs[canonical_vs.position][1]),
        lookup(&map2, canonical_vs.outputs[canonical_vs.position][1]),
    ];
    let position_w = [
        canonical_vs.outputs[canonical_vs.position][3],
        lookup(&map1, canonical_vs.outputs[canonical_vs.position][3]),
        lookup(&map2, canonical_vs.outputs[canonical_vs.position][3]),
    ];
    let (corner, is_rect) =
        detect_corners_in(shader, eval_done, position_x, position_y, position_w);

    let eq1 = shader.m.cmp(eval_done, pred::EQ, slot, c1);
    let eq2 = shader.m.cmp(eval_done, pred::EQ, slot, c2);
    let eq4 = shader.m.cmp(eval_done, pred::EQ, slot, c4);
    let eq5 = shader.m.cmp(eval_done, pred::EQ, slot, c5);

    for (element_id, columns) in canonical_vs.outputs.iter().enumerate() {
        let element = &shader.outputs[element_id];
        let comp = element.comp;
        let flat = ps_rect_details.is_flat(element);
        for (column, &p0_raw) in columns.iter().enumerate() {
            let p1_raw = lookup(&map1, p0_raw);
            let p2_raw = lookup(&map2, p0_raw);
            let chosen = if flat {
                p0_raw
            } else {
                let (p0, p1, p2) = if comp == 8 {
                    (
                        shader.m.cast(eval_done, Cast::FpExt, p0_raw, f32t),
                        shader.m.cast(eval_done, Cast::FpExt, p1_raw, f32t),
                        shader.m.cast(eval_done, Cast::FpExt, p2_raw, f32t),
                    )
                } else {
                    (p0_raw, p1_raw, p2_raw)
                };
                let fourth = fourth_float_in(shader, eval_done, [p0, p1, p2], corner);
                // Tri 0: (v0, v1, third); Tri 1: (v0, fifth, sixth) when is_rect, else (v0, v0, v0).
                let third = shader.m.select(eval_done, corner[0], fourth, p2);
                let fifth_rect = shader.m.select(eval_done, corner[1], p2, fourth);
                let sixth_02 = shader.m.select(eval_done, corner[0], p2, p1);
                let sixth_rect = shader.m.select(eval_done, corner[1], fourth, sixth_02);
                let fifth = shader.m.select(eval_done, is_rect, fifth_rect, p0);
                let sixth = shader.m.select(eval_done, is_rect, sixth_rect, p0);
                // slot 0 and 3 both take p0!
                let select_result = shader.m.select(eval_done, eq1, p1, p0);
                let select_result = shader.m.select(eval_done, eq2, third, select_result);
                let select_result = shader.m.select(eval_done, eq4, fifth, select_result);
                let select_result = shader.m.select(eval_done, eq5, sixth, select_result);
                if comp == 8 {
                    let f16t = shader.m.half();
                    shader.m.cast(eval_done, Cast::FpTrunc, select_result, f16t)
                } else {
                    select_result
                }
            };
            let name = match comp {
                9 => "storeOutput.f32",
                8 => "storeOutput.f16",
                2 | 3 => "storeOutput.i16",
                _ => "storeOutput.i32",
            };
            let arguments = [
                shader.m.i32(element_id as u32),
                shader.m.i32(0),
                shader.m.i8(column as u8),
                chosen,
            ];
            shader.op(
                eval_done,
                name,
                Attr::NoUnwind,
                shader.t.void,
                5,
                &arguments,
            );
        }
    }
    shader.m.terminate(eval_done, Term::Ret);

    for output in &mut shader.outputs {
        output.usage = (1 << output.cols) - 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::validator::Validator;
    use super::*;

    #[test]
    fn strip_keeps_the_same_faces_and_winding_for_each_corner() {
        let previous = [
            [[0, 1, 3], [0, 3, 2]],
            [[0, 1, 2], [0, 2, 3]],
            [[0, 1, 2], [0, 3, 1]],
        ];
        let select = |condition, first, second| if condition { first } else { second };
        let face = |points: [[i32; 2]; 4], [i, j, k]: [usize; 3]| {
            let ([left, right], [c, d], [e, f]) = (points[i], points[j], points[k]);
            (c - left) * (f - right) - (d - right) * (e - left)
        };
        for index in 0..3 {
            let [left, right, c, d] = strip_vertices(
                [0, 1, 2, 3],
                [index == 0, index == 1, index == 2],
                index != 2,
                select,
            );
            let strip = [[left, right, c], [right, d, c]];
            for (strip_face, old_face) in strip.into_iter().zip(previous[index]) {
                let [i, j, l] = old_face;
                assert!([[i, j, l], [j, l, i], [l, i, j]].contains(&strip_face));
            }
            for ccw in [false, true] {
                let mut points = [[0, 0]; 4];
                points[(index + 1) % 3] = [1, 0];
                points[(index + 2) % 3] = [0, 1];
                points[3] = [1, 1];
                if ccw {
                    for [_, y] in &mut points {
                        *y = -*y;
                    }
                }
                assert_eq!(
                    strip.map(|this_strip| face(points, this_strip)),
                    [if ccw { -1 } else { 1 }; 2]
                );
                let values = points.map(|[x, y]| 11 + 3 * x - 5 * y);
                assert_eq!(
                    strip.map(|this_strip| this_strip.map(|item| values[item]).iter().sum::<i32>()),
                    previous[index]
                        .map(|item| item.map(|this_item| values[this_item]).iter().sum::<i32>())
                );
            }
        }
        let [left, right, c, _] = strip_vertices([0, 1, 2, 3], [false; 3], false, select);
        assert_eq!([left, right, c], [0, 1, 2]);
    }

    #[test]
    fn rectangle_geometry_declares_four_vertices_and_validates() {
        let position = SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        };
        let flat = SigElement {
            name: "COLOR".into(),
            index: 0,
            kind: 0,
            comp: 5,
            interp: 1,
            row: Some(1),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        };
        let mut validator =
            Validator::default_path().map(|file_path| Validator::load(Some(&file_path)).unwrap());
        for (vertex_order, total) in [(false, 4u16), (true, 6)] {
            let mut shader =
                build(vec![position.clone(), flat.clone()], &[], vertex_order).unwrap();
            let container = Container::parse(&shader).unwrap();
            let psv = container.part(FourCC::PSV0).unwrap().data;
            assert_eq!(&psv[30..32], &total.to_le_bytes());
            if let Some(validator) = &mut validator {
                validator.validate(&mut shader).unwrap();
            }
        }
    }

    fn validate_dxil_bytes(validator: &mut Option<Validator>, dxil: &mut Vec<u8>, label: &str) {
        if let Some(this_validator) = validator {
            this_validator
                .validate(dxil)
                .unwrap_or_else(|error| panic!("{label}: dxil.dll validation failed: {error}"));
            return;
        }
        #[cfg(unix)]
        {
            let dxv = std::path::Path::new("dxv");
            if dxv.is_file() {
                use std::sync::atomic::{AtomicU64, Ordering};
                static SEQ: AtomicU64 = AtomicU64::new(0);
                let scratch = std::env::temp_dir().join(format!(
                    "velo_rect_dxv_{}_{}.dxil",
                    std::process::id(),
                    SEQ.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::write(&scratch, &*dxil).unwrap();
                let out = std::process::Command::new(dxv)
                    .arg(&scratch)
                    .env("LD_LIBRARY_PATH", "")
                    .output()
                    .unwrap();
                let _ = std::fs::remove_file(&scratch);
                assert!(
                    out.status.success(),
                    "{label}: dxv failed:\nstdout: {}\nstderr: {}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr),
                );
            }
        }
    }

    fn make_synthetic_vs(
        with_ia_vb: bool,
        with_extra_attributes: bool,
        multi_block: bool,
    ) -> Shader {
        let mut shader = Shader::new(false);
        let vid = SigElement {
            name: "SV_VertexID".into(),
            index: 0,
            kind: 1,
            comp: 5,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        };
        let interface_id = SigElement {
            name: "SV_InstanceID".into(),
            index: 0,
            kind: 2,
            comp: 5,
            interp: 0,
            row: Some(1),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        };
        shader.inputs = vec![vid, interface_id];
        if with_ia_vb {
            shader.inputs.push(SigElement {
                name: "POSITION".into(),
                index: 0,
                kind: 0,
                comp: 9,
                interp: 0,
                row: Some(2),
                col: 0,
                cols: 2,
                usage: 3,
                half: false,
            });
        }
        shader.outputs = vec![SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        }];
        if with_extra_attributes {
            shader.outputs.push(SigElement {
                name: "TEXCOORD".into(),
                index: 0,
                kind: 0,
                comp: 9,
                interp: 2,
                row: Some(1),
                col: 0,
                cols: 2,
                usage: 3,
                half: false,
            });
            shader.outputs.push(SigElement {
                name: "TEXCOORD".into(),
                index: 1,
                kind: 0,
                comp: 9,
                interp: 1,
                row: Some(2),
                col: 0,
                cols: 1,
                usage: 1,
                half: false,
            });
            shader.outputs.push(SigElement {
                name: "TEXCOORD".into(),
                index: 2,
                kind: 0,
                comp: 5,
                interp: 1,
                row: Some(3),
                col: 0,
                cols: 1,
                usage: 1,
                half: false,
            });
        }
        let b0 = shader.entry;
        let i32t = shader.t.i32;
        let f32t = shader.t.f32;
        let undef = shader.m.undef(i32t);
        let a0 = [shader.m.i32(0), shader.m.i32(0), shader.m.i8(0), undef];
        let v_id = shader.op(b0, "loadInput.i32", Attr::ReadNone, i32t, 4, &a0);
        let a1 = [shader.m.i32(1), shader.m.i32(0), shader.m.i8(0), undef];
        let i_id = shader.op(b0, "loadInput.i32", Attr::ReadNone, i32t, 4, &a1);
        let c1 = shader.m.i32(1);
        let c3 = shader.m.i32(3);
        let lv = shader.m.bin(b0, Bin::URem, v_id, c3);
        let x_i = shader.m.bin(b0, Bin::And, lv, c1);
        let y_i = shader.m.bin(b0, Bin::LShr, lv, c1);
        let xf = shader.m.cast(b0, Cast::UiToFp, x_i, f32t);
        let yf = shader.m.cast(b0, Cast::UiToFp, y_i, f32t);
        let zf = shader.m.f32(0);
        let wf = shader.m.f32(1.0f32.to_bits());
        let nanf = shader.m.f32(0xffff_ffff);

        let emit_stores = |shader: &mut Shader, block: usize, position_xy: [V; 2]| {
            let void = shader.t.void;
            for (column, value) in [position_xy[0], position_xy[1], zf, wf]
                .into_iter()
                .enumerate()
            {
                let arguments = [
                    shader.m.i32(0),
                    shader.m.i32(0),
                    shader.m.i8(column as u8),
                    value,
                ];
                shader.op(
                    block,
                    "storeOutput.f32",
                    Attr::NoUnwind,
                    void,
                    5,
                    &arguments,
                );
            }
            if with_extra_attributes {
                for (column, value) in [position_xy[0], position_xy[1]].into_iter().enumerate() {
                    let arguments = [
                        shader.m.i32(1),
                        shader.m.i32(0),
                        shader.m.i8(column as u8),
                        value,
                    ];
                    shader.op(
                        block,
                        "storeOutput.f32",
                        Attr::NoUnwind,
                        void,
                        5,
                        &arguments,
                    );
                }
                let flat_f = shader.m.cast(block, Cast::UiToFp, i_id, f32t);
                let args2 = [shader.m.i32(2), shader.m.i32(0), shader.m.i8(0), flat_f];
                shader.op(block, "storeOutput.f32", Attr::NoUnwind, void, 5, &args2);
                let args3 = [shader.m.i32(3), shader.m.i32(0), shader.m.i8(0), i_id];
                shader.op(block, "storeOutput.i32", Attr::NoUnwind, void, 5, &args3);
            }
        };

        if multi_block {
            let b_live = shader.m.new_block();
            let b_cull = shader.m.new_block();
            let c2 = shader.m.i32(2);
            let odd = shader.m.bin(b0, Bin::And, i_id, c1);
            let is_cull = shader.m.cmp(b0, pred::EQ, odd, c2);
            shader
                .m
                .terminate(b0, Term::CondBr(is_cull, b_cull, b_live));
            emit_stores(&mut shader, b_live, [xf, yf]);
            shader.m.terminate(b_live, Term::Ret);
            emit_stores(&mut shader, b_cull, [nanf, nanf]);
            shader.m.terminate(b_cull, Term::Ret);
        } else {
            emit_stores(&mut shader, b0, [xf, yf]);
            shader.m.terminate(b0, Term::Ret);
        }
        shader
    }

    #[test]
    fn wide_packed_rows_never_flat_copy_the_fourth_vertex() {
        let mut outputs = make_synthetic_vs(false, true, false).outputs;
        assert!(reject_packed_rect(&outputs).is_ok());
        let mut pair = outputs.pop().unwrap();
        pair.cols = 2;
        for this_index in 3..19 {
            pair.row = Some(this_index);
            pair.index = this_index;
            outputs.push(pair.clone());
        }
        for chosen_mode in [RectTransform::MeshShader, RectTransform::ExpandTriangles] {
            assert!(
                check_signatures_eligible(&[], &outputs, &PsRectInfo::default(), chosen_mode)
                    .is_err()
            );
        }
        assert!(build(outputs, &[], false).is_err());
    }

    #[test]
    fn rect_ms_and_expand_vs_validate_with_dxv_and_enforce_guards() {
        let mut validator =
            Validator::default_path().map(|file_path| Validator::load(Some(&file_path)).unwrap());

        for multi_block in [false, true] {
            for with_extra in [false, true] {
                let ps_details = PsRectInfo {
                    flat_outputs: if with_extra {
                        vec![("TEXCOORD".into(), 1)]
                    } else {
                        Vec::new()
                    },
                    wants_prim_id: false,
                    wants_barycentrics: false,
                    non_sv_inputs: if with_extra {
                        vec![
                            ("TEXCOORD".into(), 0, 3),
                            ("TEXCOORD".into(), 1, 1),
                            ("TEXCOORD".into(), 2, 1),
                        ]
                    } else {
                        Vec::new()
                    },
                };

                // Option A: rect_list_ms (with and without SV_PrimitiveID)
                for wants_prim in [false, true] {
                    let mut ps = ps_details.clone();
                    ps.wants_prim_id = wants_prim;
                    let mut synthetic_vs = make_synthetic_vs(false, with_extra, multi_block);
                    transform_vs_to_rect(&mut synthetic_vs, &ps, RectTransform::MeshShader)
                        .unwrap();
                    let mut dxil = synthetic_vs.finish();
                    let parse_result = Container::parse(&dxil).unwrap();
                    assert!(parse_result.part(FourCC::PSG1).is_some());
                    validate_dxil_bytes(
                        &mut validator,
                        &mut dxil,
                        &format!(
                            "synth ms multi={multi_block} extra={with_extra} prim={wants_prim}"
                        ),
                    );
                }

                // Option B: rect_expand_vs
                let mut synthetic_vs = make_synthetic_vs(false, with_extra, multi_block);
                transform_vs_to_rect(
                    &mut synthetic_vs,
                    &ps_details,
                    RectTransform::ExpandTriangles,
                )
                .unwrap();
                let mut dxil = synthetic_vs.finish();
                validate_dxil_bytes(
                    &mut validator,
                    &mut dxil,
                    &format!("synth vs multi={multi_block} extra={with_extra}"),
                );
            }
        }

        // Guard: IA vertex buffer input must be rejected in both modes.
        for chosen_mode in [RectTransform::MeshShader, RectTransform::ExpandTriangles] {
            let mut synthetic_vs = make_synthetic_vs(true, false, false);
            assert!(
                transform_vs_to_rect(&mut synthetic_vs, &PsRectInfo::default(), chosen_mode)
                    .is_err()
            );
        }

        // Guard: barycentrics / AttributeAtVertex must be rejected in both modes.
        let ps_bary = PsRectInfo {
            wants_barycentrics: true,
            ..Default::default()
        };
        for chosen_mode in [RectTransform::MeshShader, RectTransform::ExpandTriangles] {
            let mut synthetic_vs = make_synthetic_vs(false, false, false);
            assert!(transform_vs_to_rect(&mut synthetic_vs, &ps_bary, chosen_mode).is_err());
        }

        // Guard: SV_PrimitiveID rejected by ExpandTriangles, accepted by MeshShader.
        let ps_prim = PsRectInfo {
            wants_prim_id: true,
            ..Default::default()
        };
        let mut s_vs = make_synthetic_vs(false, false, false);
        assert!(transform_vs_to_rect(&mut s_vs, &ps_prim, RectTransform::ExpandTriangles).is_err());
        let mut s_millis = make_synthetic_vs(false, false, false);
        transform_vs_to_rect(&mut s_millis, &ps_prim, RectTransform::MeshShader).unwrap();

        // Guard: missing PS ISG1 output coverage rejected in both modes.
        let ps_missing = PsRectInfo {
            non_sv_inputs: vec![("TEXCOORD".into(), 7, 1)],
            ..Default::default()
        };
        for chosen_mode in [RectTransform::MeshShader, RectTransform::ExpandTriangles] {
            let mut synthetic_vs = make_synthetic_vs(false, false, false);
            assert!(transform_vs_to_rect(&mut synthetic_vs, &ps_missing, chosen_mode).is_err());
        }
    }

    #[test]
    fn rect_ms_winding_and_provoking_vertex_match_gs_all_corners() {
        let face = |points: [[i32; 2]; 4], [i, j, k]: [usize; 3]| {
            let ([left, right], [c, d], [e, f]) = (points[i], points[j], points[k]);
            (c - left) * (f - right) - (d - right) * (e - left)
        };
        for index in 0..3 {
            let c = [index == 0, index == 1, index == 2];
            let t0 = [0, 1, if c[0] { 3 } else { 2 }];
            let t1 = [
                0,
                if c[1] { 2 } else { 3 },
                if c[1] {
                    3
                } else if c[0] {
                    2
                } else {
                    1
                },
            ];
            // Provoking vertex v0 on BOTH triangles!
            assert_eq!(t0[0], 0);
            assert_eq!(t1[0], 0);
            for ccw in [false, true] {
                let mut points = [[0, 0]; 4];
                points[(index + 1) % 3] = [1, 0];
                points[(index + 2) % 3] = [0, 1];
                points[3] = [1, 1];
                if ccw {
                    for [_, y] in &mut points {
                        *y = -*y;
                    }
                }
                let expected = if ccw { -1 } else { 1 };
                assert_eq!(face(points, t0), expected, "corner {index} ccw={ccw} tri0");
                assert_eq!(face(points, t1), expected, "corner {index} ccw={ccw} tri1");
            }
        }
    }

    #[test]
    fn real_topo19_catalog_shaders_translate_and_validate() {
        let cat = std::path::Path::new("./shader-catalog");
        if !cat.is_dir() {
            return;
        }
        let mut validator =
            Validator::default_path().map(|file_path| Validator::load(Some(&file_path)).unwrap());
        let eligible = [
            "25ebc92075b62822",
            "1d7b30217b395cd8",
            "72c739b61097456d",
            "23f70fe3863757dc",
            "58c9487ae46facf1",
            "c5310733d58458c8",
            "2fa687db9a9f04fd",
            "bb17060a3ca7b24d",
        ];
        let mut checked = 0usize;
        for digest in eligible {
            let file_path = cat.join(format!("{digest}.dxbc"));
            if !file_path.is_file() {
                continue;
            }
            let raw_bytes = std::fs::read(&file_path).unwrap();
            for chosen_mode in [RectTransform::MeshShader, RectTransform::ExpandTriangles] {
                let mut host = super::super::translate_rect_list(&raw_bytes, None, chosen_mode)
                    .unwrap_or_else(|error| panic!("{digest} {chosen_mode:?} failed: {error}"));
                let expected_stage = match chosen_mode {
                    RectTransform::MeshShader => crate::native::HwStage::Ms,
                    RectTransform::ExpandTriangles => crate::native::HwStage::Vs,
                };
                assert_eq!(host.stage, expected_stage, "{digest} stage");
                validate_dxil_bytes(
                    &mut validator,
                    &mut host.dxil,
                    &format!("real {digest} {chosen_mode:?}"),
                );
            }
            checked += 1;
        }
        assert!(checked >= 4, "expected real catalog TOPO(19) shaders");

        // IA-VB TOPO(19) shaders must be cleanly rejected (fallback to GeometryShader).
        for ia_hash in ["7affbd5bbaa830f3", "e732a8b4bea4c0dd"] {
            let file_path = cat.join(format!("{ia_hash}.dxbc"));
            if !file_path.is_file() {
                continue;
            }
            let raw_bytes = std::fs::read(&file_path).unwrap();
            for chosen_mode in [RectTransform::MeshShader, RectTransform::ExpandTriangles] {
                assert!(
                    super::super::translate_rect_list(&raw_bytes, None, chosen_mode).is_err(),
                    "IA-VB shader {ia_hash} must reject {chosen_mode:?}"
                );
            }
        }
    }

    /// Builds a `ByteAddressBuffer` (`t0 space1`) driven synthetic `vs_6_6`
    /// where each vertex record is 32 bytes `[pos.xyzw, uv.xy, flat_f, flat_u]`
    /// indexed by `((iid * 128) + vid) * 32`.
    fn build_hw_synth_vs() -> Shader {
        let mut shader = Shader::new(false);
        let this_entry = shader.entry;
        let i32t = shader.t.i32;
        let undef = shader.m.undef(i32t);

        shader.inputs.push(SigElement {
            name: "SV_VertexID".into(),
            index: 0,
            kind: 1,
            comp: 5,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        });
        shader.inputs.push(SigElement {
            name: "SV_InstanceID".into(),
            index: 0,
            kind: 2,
            comp: 5,
            interp: 0,
            row: Some(1),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        });
        shader.outputs.push(SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        });
        shader.outputs.push(SigElement {
            name: "TEXCOORD".into(),
            index: 0,
            kind: 0,
            comp: 9,
            interp: 2,
            row: Some(1),
            col: 0,
            cols: 2,
            usage: 3,
            half: false,
        });
        shader.outputs.push(SigElement {
            name: "TEXCOORD".into(),
            index: 1,
            kind: 0,
            comp: 9,
            interp: 1,
            row: Some(2),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        });
        shader.outputs.push(SigElement {
            name: "TEXCOORD".into(),
            index: 2,
            kind: 0,
            comp: 5,
            interp: 1,
            row: Some(3),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        });

        let c0 = shader.m.i32(0);
        let c1 = shader.m.i32(1);
        let c2 = shader.m.i32(2);
        let c3 = shader.m.i32(3);
        let c4 = shader.m.i32(4);
        let c16 = shader.m.i32(16);
        let c32 = shader.m.i32(32);
        let c128 = shader.m.i32(128);
        let z8 = shader.m.i8(0);
        let m15 = shader.m.i8(15);

        let vid = shader.op(
            this_entry,
            "loadInput.i32",
            Attr::ReadNone,
            i32t,
            4,
            &[c0, c0, z8, undef],
        );
        let interface_id = shader.op(
            this_entry,
            "loadInput.i32",
            Attr::ReadNone,
            i32t,
            4,
            &[c1, c0, z8, undef],
        );
        let instruction_base = shader.m.bin(this_entry, Bin::Mul, interface_id, c128);
        let idx = shader.m.bin(this_entry, Bin::Add, instruction_base, vid);
        let off0 = shader.m.bin(this_entry, Bin::Mul, idx, c32);
        let off1 = shader.m.bin(this_entry, Bin::Add, off0, c16);

        let root_srv_handle_result = shader.root_srv_handle(0);
        let result_f32 = shader.t.res_ret;
        let r0 = shader.op(
            this_entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            result_f32,
            139,
            &[root_srv_handle_result, off0, undef, m15, c4],
        );
        let r1 = shader.op(
            this_entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            result_f32,
            139,
            &[root_srv_handle_result, off1, undef, m15, c4],
        );

        let void = shader.t.void;
        for column in 0..4u8 {
            let extract_result = shader.m.extract(this_entry, r0, u32::from(column));
            let col8 = shader.m.i8(column);
            shader.op(
                this_entry,
                "storeOutput.f32",
                Attr::NoUnwind,
                void,
                5,
                &[c0, c0, col8, extract_result],
            );
        }
        for column in 0..2u8 {
            let extract_result = shader.m.extract(this_entry, r1, u32::from(column));
            let col8 = shader.m.i8(column);
            shader.op(
                this_entry,
                "storeOutput.f32",
                Attr::NoUnwind,
                void,
                5,
                &[c1, c0, col8, extract_result],
            );
        }
        let flat_f = shader.m.extract(this_entry, r1, 2);
        shader.op(
            this_entry,
            "storeOutput.f32",
            Attr::NoUnwind,
            void,
            5,
            &[c2, c0, z8, flat_f],
        );
        let flat_u_f = shader.m.extract(this_entry, r1, 3);
        let flat_u = shader.m.cast(this_entry, Cast::Bitcast, flat_u_f, i32t);
        shader.op(
            this_entry,
            "storeOutput.i32",
            Attr::NoUnwind,
            void,
            5,
            &[c3, c0, z8, flat_u],
        );
        shader.m.terminate(this_entry, Term::Ret);
        shader
    }

    /// Builds a matching `ps_6_6` reading `TEXCOORD0/1/2` (and optionally `SV_PrimitiveID`)
    /// and writing `float4(uv.x, uv.y, flat_f, float(flat_u) [+ float(prim_id) * 1024.0])`.
    fn build_hw_synth_ps(want_prim_id: bool) -> Vec<u8> {
        let mut shader = Shader::new(true);
        let this_entry = shader.entry;
        let i32t = shader.t.i32;
        let f32t = shader.t.f32;
        let void = shader.t.void;
        let undef = shader.m.undef(i32t);

        shader.inputs.push(SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 0,
            half: false,
        });
        shader.inputs.push(SigElement {
            name: "TEXCOORD".into(),
            index: 0,
            kind: 0,
            comp: 9,
            interp: 2,
            row: Some(1),
            col: 0,
            cols: 2,
            usage: 3,
            half: false,
        });
        shader.inputs.push(SigElement {
            name: "TEXCOORD".into(),
            index: 1,
            kind: 0,
            comp: 9,
            interp: 1,
            row: Some(2),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        });
        shader.inputs.push(SigElement {
            name: "TEXCOORD".into(),
            index: 2,
            kind: 0,
            comp: 5,
            interp: 1,
            row: Some(3),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        });
        if want_prim_id {
            shader.inputs.push(SigElement {
                name: "SV_PrimitiveID".into(),
                index: 0,
                kind: 10,
                comp: 5,
                interp: 1,
                row: Some(4),
                col: 0,
                cols: 1,
                usage: 1,
                half: false,
            });
        }
        shader.outputs.push(SigElement {
            name: "SV_Target".into(),
            index: 0,
            kind: 16,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        });

        let c0 = shader.m.i32(0);
        let c1 = shader.m.i32(1);
        let c2 = shader.m.i32(2);
        let c3 = shader.m.i32(3);
        let c4 = shader.m.i32(4);
        let z8 = shader.m.i8(0);
        let o8 = shader.m.i8(1);
        let t8 = shader.m.i8(2);
        let r8 = shader.m.i8(3);

        let uv_x = shader.op(
            this_entry,
            "loadInput.f32",
            Attr::ReadNone,
            f32t,
            4,
            &[c1, c0, z8, undef],
        );
        let uv_y = shader.op(
            this_entry,
            "loadInput.f32",
            Attr::ReadNone,
            f32t,
            4,
            &[c1, c0, o8, undef],
        );
        let flat_f = shader.op(
            this_entry,
            "loadInput.f32",
            Attr::ReadNone,
            f32t,
            4,
            &[c2, c0, z8, undef],
        );
        let flat_u = shader.op(
            this_entry,
            "loadInput.i32",
            Attr::ReadNone,
            i32t,
            4,
            &[c3, c0, z8, undef],
        );
        let mut alpha = shader.m.cast(this_entry, Cast::UiToFp, flat_u, f32t);
        if want_prim_id {
            let pid = shader.op(
                this_entry,
                "loadInput.i32",
                Attr::ReadNone,
                i32t,
                4,
                &[c4, c0, z8, undef],
            );
            let pid_f = shader.m.cast(this_entry, Cast::UiToFp, pid, f32t);
            let k1024 = shader.m.f32(1024.0f32.to_bits());
            let scaled = shader.m.bin(this_entry, Bin::Mul, pid_f, k1024);
            alpha = shader.m.bin(this_entry, Bin::Add, alpha, scaled);
        }
        shader.op(
            this_entry,
            "storeOutput.f32",
            Attr::NoUnwind,
            void,
            5,
            &[c0, c0, z8, uv_x],
        );
        shader.op(
            this_entry,
            "storeOutput.f32",
            Attr::NoUnwind,
            void,
            5,
            &[c0, c0, o8, uv_y],
        );
        shader.op(
            this_entry,
            "storeOutput.f32",
            Attr::NoUnwind,
            void,
            5,
            &[c0, c0, t8, flat_f],
        );
        shader.op(
            this_entry,
            "storeOutput.f32",
            Attr::NoUnwind,
            void,
            5,
            &[c0, c0, r8, alpha],
        );
        shader.m.terminate(this_entry, Term::Ret);
        shader.finish()
    }

    #[test]
    fn hw_synth_rect_fixtures_validate_and_optionally_dump() {
        let mut and_then_result =
            Validator::default_path().and_then(|value| Validator::load(Some(&value)).ok());
        let mut ps_basic = build_hw_synth_ps(false);
        validate_dxil_bytes(&mut and_then_result, &mut ps_basic, "synth ps_basic");
        let mut ps_primid = build_hw_synth_ps(true);
        validate_dxil_bytes(&mut and_then_result, &mut ps_primid, "synth ps_primid");

        let mut vs_dxil = build_hw_synth_vs().finish();
        validate_dxil_bytes(&mut and_then_result, &mut vs_dxil, "synth vs");

        let mut gs_basic = rect_list_gs(&vs_dxil, Some(&ps_basic)).expect("synth gs_basic");
        validate_dxil_bytes(&mut and_then_result, &mut gs_basic, "synth gs_basic");
        let mut gs_primid = rect_list_gs(&vs_dxil, Some(&ps_primid)).expect("synth gs_primid");
        validate_dxil_bytes(&mut and_then_result, &mut gs_primid, "synth gs_primid");

        let details_basic = inspect_ps_for_rect(Some(&ps_basic)).expect("info_basic");
        let details_primid = inspect_ps_for_rect(Some(&ps_primid)).expect("info_primid");
        assert!(details_primid.wants_prim_id);
        assert_eq!(details_basic.flat_outputs.len(), 2);

        let mut millis_basic_s = build_hw_synth_vs();
        transform_vs_to_rect(
            &mut millis_basic_s,
            &details_basic,
            RectTransform::MeshShader,
        )
        .expect("synth ms_basic");
        let mut millis_basic = millis_basic_s.finish();
        validate_dxil_bytes(&mut and_then_result, &mut millis_basic, "synth ms_basic");

        let mut expand_basic_s = build_hw_synth_vs();
        transform_vs_to_rect(
            &mut expand_basic_s,
            &details_basic,
            RectTransform::ExpandTriangles,
        )
        .expect("synth expand_basic");
        let mut expand_basic = expand_basic_s.finish();
        validate_dxil_bytes(
            &mut and_then_result,
            &mut expand_basic,
            "synth expand_basic",
        );

        let mut millis_primid_s = build_hw_synth_vs();
        transform_vs_to_rect(
            &mut millis_primid_s,
            &details_primid,
            RectTransform::MeshShader,
        )
        .expect("synth ms_primid");
        let mut millis_primid = millis_primid_s.finish();
        validate_dxil_bytes(&mut and_then_result, &mut millis_primid, "synth ms_primid");

        let Ok(out_folder) = std::env::var("VELO_DUMP_RECT_FIXTURES") else {
            return;
        };
        let path_buffer = std::path::PathBuf::from(out_folder);
        std::fs::create_dir_all(&path_buffer).expect("create fixture dir");
        std::fs::write(path_buffer.join("synth.vs.dxil"), &vs_dxil).unwrap();
        std::fs::write(path_buffer.join("synth.ps.dxil"), &ps_basic).unwrap();
        std::fs::write(path_buffer.join("synth.gs.dxil"), &gs_basic).unwrap();
        std::fs::write(path_buffer.join("synth.ms.dxil"), &millis_basic).unwrap();
        std::fs::write(path_buffer.join("synth.expand.dxil"), &expand_basic).unwrap();
        std::fs::write(path_buffer.join("synth_primid.ps.dxil"), &ps_primid).unwrap();
        std::fs::write(path_buffer.join("synth_primid.gs.dxil"), &gs_primid).unwrap();
        std::fs::write(path_buffer.join("synth_primid.ms.dxil"), &millis_primid).unwrap();

        let catalog = std::path::Path::new("./shader-catalog");
        if catalog.exists() {
            for prefix in ["25ebc920", "1d7b3021", "72c739b6", "23f70fe3"] {
                if let Some(record) = std::fs::read_dir(catalog).ok().and_then(|folder| {
                    folder.filter_map(Result::ok).find(|item| {
                        let owned = item.file_name().to_string_lossy().into_owned();
                        owned.starts_with(prefix) && owned.ends_with(".dxbc")
                    })
                }) {
                    let raw_bytes = std::fs::read(record.path()).unwrap();
                    let mut initial =
                        super::super::translate(&raw_bytes).expect("translate catalog");
                    let mut millis = super::super::translate_rect_list(
                        &raw_bytes,
                        None,
                        RectTransform::MeshShader,
                    )
                    .expect("translate catalog ms");
                    let mut expand = super::super::translate_rect_list(
                        &raw_bytes,
                        None,
                        RectTransform::ExpandTriangles,
                    )
                    .expect("translate catalog expand");
                    let mut gs = rect_list_gs(&initial.dxil, None).expect("catalog gs");
                    validate_dxil_bytes(
                        &mut and_then_result,
                        &mut initial.dxil,
                        &format!("{prefix} base"),
                    );
                    validate_dxil_bytes(
                        &mut and_then_result,
                        &mut millis.dxil,
                        &format!("{prefix} ms"),
                    );
                    validate_dxil_bytes(
                        &mut and_then_result,
                        &mut expand.dxil,
                        &format!("{prefix} expand"),
                    );
                    validate_dxil_bytes(&mut and_then_result, &mut gs, &format!("{prefix} gs"));
                    std::fs::write(
                        path_buffer.join(format!("{prefix}.base.dxil")),
                        &initial.dxil,
                    )
                    .unwrap();
                    std::fs::write(path_buffer.join(format!("{prefix}.ms.dxil")), &millis.dxil)
                        .unwrap();
                    std::fs::write(
                        path_buffer.join(format!("{prefix}.expand.dxil")),
                        &expand.dxil,
                    )
                    .unwrap();
                    std::fs::write(path_buffer.join(format!("{prefix}.gs.dxil")), &gs).unwrap();
                }
            }
        }
    }
}
