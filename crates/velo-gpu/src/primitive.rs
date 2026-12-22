//! Console primitive types the host lacks. A rectangle list gives three
//! corners per rectangle, the second the one between the other two, and
//! the hardware adds the fourth at `v0 + v2 - v1` (the title's
//! full-screen rectangles come as top left, bottom left, bottom right); on
//! the host each rectangle becomes two triangles, with the fourth vertex
//! made from the other three on the CPU.
//!
//! shortcut: the fourth vertex is computed from vertex inputs, not from
//! vertex shader outputs as the hardware does; that is the same for vertex
//! shaders linear in their inputs (blits, 2D quads). Inputs in formats
//! [`components`] does not know keep the first vertex's value, and so do
//! components past the end of the vertex (an element that reaches into the
//! next one, which the layout allows).
//!
//! A pipeline the title makes for rectangles completes them on the GPU
//! instead, in a geometry stage (`velo_shader::emit::rect_list_gs`):
//! from the vertex shader's outputs, whichever vertex the corner is, for
//! direct, indexed and indirect draws alike. This expansion is what is
//! left for a pipeline that could not get that stage.

/// Expands `rects` rectangles of `stride`-byte vertices from `src` into six
/// vertices each in `dst`: `(v0, v1, v2)` and `(v0, v2, v3)`, so both
/// triangles turn the same way. `elements` are (byte offset, format).
pub(crate) fn expand_rects(
    source: &[u8],
    target: &mut [u8],
    stride: usize,
    elements: &[(u32, u32)],
) {
    for (area, output) in source
        .chunks_exact(3 * stride)
        .zip(target.chunks_exact_mut(6 * stride))
    {
        let callback = |number: usize| &area[number * stride..(number + 1) * stride];
        for (slot, i) in [0, 1, 2, 0, 2].into_iter().enumerate() {
            output[slot * stride..(slot + 1) * stride].copy_from_slice(callback(i));
        }
        let fourth = &mut output[5 * stride..];
        fourth.copy_from_slice(callback(0));
        for &(displacement, format) in elements {
            let location = displacement as usize;
            let Some((n, category)) = components(format) else {
                continue;
            };
            // Only the components inside the vertex: the rest belong to the
            // next one.
            let inside = stride.saturating_sub(location) / category.bytes();
            for index in 0..n.min(inside) {
                let get = |number: usize| category.read(&callback(number)[location..], index);
                let value = get(0) + get(2) - get(1);
                category.write(&mut fourth[location..], index, value);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    F32,
    F16,
    Unorm8,
    Unorm16,
}

/// Component count and kind of the vertex formats rectangles use.
fn components(format: u32) -> Option<(usize, Kind)> {
    Some(match format {
        2 => (4, Kind::F32),
        6 => (3, Kind::F32),
        16 => (2, Kind::F32),
        41 => (1, Kind::F32),
        10 => (4, Kind::F16),
        34 => (2, Kind::F16),
        54 => (1, Kind::F16),
        11 => (4, Kind::Unorm16),
        35 => (2, Kind::Unorm16),
        28 | 29 | 87 | 91 => (4, Kind::Unorm8),
        _ => return None,
    })
}

impl Kind {
    fn bytes(self) -> usize {
        match self {
            Kind::F32 => 4,
            Kind::F16 | Kind::Unorm16 => 2,
            Kind::Unorm8 => 1,
        }
    }

    fn read(self, location: &[u8], number: usize) -> f32 {
        let b = &location[number * self.bytes()..];
        match self {
            Kind::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Kind::F16 => half_to_f32(u16::from_le_bytes([b[0], b[1]])),
            Kind::Unorm16 => f32::from(u16::from_le_bytes([b[0], b[1]])) / 65535.0,
            Kind::Unorm8 => f32::from(b[0]) / 255.0,
        }
    }

    fn write(self, location: &mut [u8], number: usize, amount: f32) {
        let bytes_result = self.bytes();
        let b = &mut location[number * bytes_result..(number + 1) * bytes_result];
        match self {
            Kind::F32 => b.copy_from_slice(&amount.to_le_bytes()),
            Kind::F16 => b.copy_from_slice(&f32_to_half(amount).to_le_bytes()),
            Kind::Unorm16 => b.copy_from_slice(
                &((amount.clamp(0.0, 1.0) * 65535.0).round() as u16).to_le_bytes(),
            ),
            Kind::Unorm8 => b[0] = (amount.clamp(0.0, 1.0) * 255.0).round() as u8,
        }
    }
}

fn half_to_f32(number: u16) -> f32 {
    let sign = u32::from(number >> 15) << 31;
    let exp = u32::from((number >> 10) & 0x1f);
    let man = u32::from(number & 0x3ff);
    let bit_pattern = match (exp, man) {
        (0, 0) => sign,
        // Subnormal: scale the mantissa.
        (0, m) => {
            let v = m as f32 * 2f32.powi(-24);
            return if sign != 0 { -v } else { v };
        }
        (31, m) => sign | 0x7f80_0000 | m << 13,
        (e, m) => sign | (e + 112) << 23 | m << 13,
    };
    f32::from_bits(bit_pattern)
}

fn f32_to_half(amount: f32) -> u16 {
    let bit_pattern = amount.to_bits();
    let sign = ((bit_pattern >> 16) & 0x8000) as u16;
    let exp = ((bit_pattern >> 23) & 0xff) as i32 - 127 + 15;
    let man = bit_pattern & 0x7f_ffff;
    if exp >= 31 {
        return sign | 0x7c00; // too large: infinity
    }
    if exp <= 0 {
        if exp < -10 {
            return sign; // below half the smallest subnormal: zero
        }
        // Half subnormals are `m * 2^-24`. An f32 in this range is still
        // normal (exponent field >= 1), so its significand has the implicit
        // leading 1; shift it into the half mantissa, rounding to even.
        let signature = (1u32 << 23) | man;
        let shift = (14 - exp) as u32;
        let halfway = 1u32 << (shift - 1);
        let q = signature >> shift;
        let r = signature & ((1u32 << shift) - 1);
        let m = q + u32::from(r > halfway || (r == halfway && (q & 1) != 0));
        return sign | m as u16;
    }
    // Rounded to nearest: a carry out of the mantissa is added into the
    // exponent (`2 - 2^-12` is 2.0); at most it reaches infinity, 0x7c00.
    let half = (exp as u32) << 10;
    sign | (half + ((man + 0x1000) >> 13)) as u16
}
