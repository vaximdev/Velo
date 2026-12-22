use crate::primitives::{Kind, QuadInstance};
use crate::theme::{Rgba, vd};
use std::array;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiParams {
    pub lum_max: f32,
    pub text_gamma: f32,
    pub sheen_band: f32,
    pub rim_band: f32,
    pub rim_gain: f32,
    pub rim_min: f32,
    pub rim_max: f32,
}

impl Default for UiParams {
    fn default() -> Self {
        Self {
            lum_max: vd::GLASS_WORST_CASE.relative_luminance() as f32,
            text_gamma: 1.2,
            sheen_band: 0.18,
            rim_band: 0.35,
            rim_gain: 0.25,
            rim_min: vd::SHEEN_MIN,
            rim_max: vd::SHEEN_MAX,
        }
    }
}

pub fn srgb_to_linear(amount: f32) -> f32 {
    if amount <= 0.04045 {
        amount / 12.92
    } else {
        ((amount + 0.055) / 1.055).powf(2.4)
    }
}

pub fn linear_to_srgb(amount: f32) -> f32 {
    if amount <= 0.0031308 {
        amount * 12.92
    } else {
        1.055 * amount.max(0.0).powf(1.0 / 2.4) - 0.055
    }
}

pub fn srgb_decode_lut() -> [f32; 256] {
    array::from_fn(|i| srgb_to_linear(i as f32 / 255.0))
}

pub fn encode_unorm(amount: f32) -> u8 {
    (amount.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8
}

pub fn unpack_rgba(number: u32) -> [f32; 4] {
    let u = Rgba::unpack(number);
    [
        u.r as f32 / 255.0,
        u.g as f32 / 255.0,
        u.b as f32 / 255.0,
        u.a as f32 / 255.0,
    ]
}

pub fn premultiplied_linear(c: [f32; 4]) -> [f32; 4] {
    [
        srgb_to_linear(c[0]) * c[3],
        srgb_to_linear(c[1]) * c[3],
        srgb_to_linear(c[2]) * c[3],
        c[3],
    ]
}

pub fn relative_luminance(c: [f32; 3]) -> f32 {
    c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722
}

pub fn clamp_luminance(c: [f32; 3], lum_maximum: f32) -> [f32; 3] {
    let call_result = relative_luminance(c);
    if call_result > lum_maximum {
        c.map(|item| item * (lum_maximum / call_result))
    } else {
        c
    }
}

fn lerp(amount: f32, this_amount: f32, inner_amount: f32) -> f32 {
    amount + (this_amount - amount) * inner_amount
}

fn lerp3(first: [f32; 3], second: [f32; 3], amount: f32) -> [f32; 3] {
    [
        lerp(first[0], second[0], amount),
        lerp(first[1], second[1], amount),
        lerp(first[2], second[2], amount),
    ]
}

fn lerp4(first: [f32; 4], second: [f32; 4], amount: f32) -> [f32; 4] {
    [
        lerp(first[0], second[0], amount),
        lerp(first[1], second[1], amount),
        lerp(first[2], second[2], amount),
        lerp(first[3], second[3], amount),
    ]
}

fn saturate(amount: f32) -> f32 {
    amount.clamp(0.0, 1.0)
}

fn sign(amount: f32) -> f32 {
    if amount > 0.0 {
        1.0
    } else if amount < 0.0 {
        -1.0
    } else {
        0.0
    }
}

pub fn glass_composite(background: [f32; 3], tint: [f32; 4], dimension: f32) -> [f32; 3] {
    let t = [
        srgb_to_linear(tint[0]),
        srgb_to_linear(tint[1]),
        srgb_to_linear(tint[2]),
    ];
    lerp3(
        background.map(|this_background| this_background * dimension),
        t,
        tint[3],
    )
}

fn corner_radii(quad_instance: &QuadInstance) -> [f32; 4] {
    quad_instance
        .radii
        .map(|this_radii| this_radii as f32 * 0.25)
}

pub fn sd_round_rect(p: [f32; 2], r: [f32; 4], rad: [f32; 4]) -> f32 {
    let c = [(r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5];
    let he = [(r[2] - r[0]) * 0.5, (r[3] - r[1]) * 0.5];
    let d = [p[0] - c[0], p[1] - c[1]];
    let rr = if d[0] > 0.0 {
        if d[1] > 0.0 { rad[2] } else { rad[1] }
    } else if d[1] > 0.0 {
        rad[3]
    } else {
        rad[0]
    };
    let rr = rr.min(he[0].min(he[1]));
    let q = [d[0].abs() - he[0] + rr, d[1].abs() - he[1] + rr];
    let outside = (q[0].max(0.0).powi(2) + q[1].max(0.0).powi(2)).sqrt();
    outside + q[0].max(q[1]).min(0.0) - rr
}

pub fn sd_octagon(p: [f32; 2], amount: f32) -> f32 {
    let k = [-0.923_879_5_f32, 0.382_683_43_f32, 0.414_213_57_f32];
    let mut p = [p[0].abs(), p[1].abs()];
    let d1 = 2.0 * (k[0] * p[0] + k[1] * p[1]).min(0.0);
    p = [p[0] - d1 * k[0], p[1] - d1 * k[1]];
    let d2 = 2.0 * (-k[0] * p[0] + k[1] * p[1]).min(0.0);
    p = [p[0] - d2 * -k[0], p[1] - d2 * k[1]];
    p = [
        p[0] - p[0].clamp(-k[2] * amount, k[2] * amount),
        p[1] - amount,
    ];
    (p[0] * p[0] + p[1] * p[1]).sqrt() * sign(p[1])
}

fn dot(first: [f32; 2], second: [f32; 2]) -> f32 {
    first[0] * second[0] + first[1] * second[1]
}

fn sub(first: [f32; 2], second: [f32; 2]) -> [f32; 2] {
    [first[0] - second[0], first[1] - second[1]]
}

fn scale(a: [f32; 2], amount: f32) -> [f32; 2] {
    [a[0] * amount, a[1] * amount]
}

pub fn sd_triangle(p: [f32; 2], p0: [f32; 2], p1: [f32; 2], p2: [f32; 2]) -> f32 {
    let (e0, e1, e2) = (sub(p1, p0), sub(p2, p1), sub(p0, p2));
    let (v0, v1, v2) = (sub(p, p0), sub(p, p1), sub(p, p2));
    let pq0 = sub(v0, scale(e0, (dot(v0, e0) / dot(e0, e0)).clamp(0.0, 1.0)));
    let pq1 = sub(v1, scale(e1, (dot(v1, e1) / dot(e1, e1)).clamp(0.0, 1.0)));
    let pq2 = sub(v2, scale(e2, (dot(v2, e2) / dot(e2, e2)).clamp(0.0, 1.0)));
    let sign_result = sign(e0[0] * e2[1] - e0[1] * e2[0]);
    let d0 = [dot(pq0, pq0), sign_result * (v0[0] * e0[1] - v0[1] * e0[0])];
    let d1 = [dot(pq1, pq1), sign_result * (v1[0] * e1[1] - v1[1] * e1[0])];
    let d2 = [dot(pq2, pq2), sign_result * (v2[0] * e2[1] - v2[1] * e2[0])];
    let d = [d0[0].min(d1[0]).min(d2[0]), d0[1].min(d1[1]).min(d2[1])];
    -d[0].sqrt() * sign(d[1])
}

pub fn sd_segment(p: [f32; 2], first: [f32; 2], second: [f32; 2], half_width: f32) -> f32 {
    let pa = sub(p, first);
    let ba = sub(second, first);
    let saturate_result = saturate(dot(pa, ba) / dot(ba, ba).max(1e-6));
    let sub_result = sub(pa, scale(ba, saturate_result));
    dot(sub_result, sub_result).sqrt() - half_width
}

fn shape_sdf(quad_instance: &QuadInstance, p: [f32; 2]) -> f32 {
    let this_rect = quad_instance.rect;
    let c = [
        (this_rect[0] + this_rect[2]) * 0.5,
        (this_rect[1] + this_rect[3]) * 0.5,
    ];
    let he = [
        (this_rect[2] - this_rect[0]) * 0.5,
        (this_rect[3] - this_rect[1]) * 0.5,
    ];
    match quad_instance.shape {
        1 => sd_octagon(sub(p, c), he[0].min(he[1])),
        2 => sd_triangle(
            p,
            [this_rect[0], this_rect[1]],
            [this_rect[2], c[1]],
            [this_rect[0], this_rect[3]],
        ),
        3 => sd_triangle(
            p,
            [this_rect[2], this_rect[1]],
            [this_rect[2], this_rect[3]],
            [this_rect[0], c[1]],
        ),
        4 => sd_triangle(
            p,
            [this_rect[0], this_rect[3]],
            [c[0], this_rect[1]],
            [this_rect[2], this_rect[3]],
        ),
        5 => sd_triangle(
            p,
            [this_rect[0], this_rect[1]],
            [c[0], this_rect[3]],
            [this_rect[2], this_rect[1]],
        ),
        _ => sd_round_rect(p, this_rect, corner_radii(quad_instance)),
    }
}

pub fn primary_distance(quad_instance: &QuadInstance, p: [f32; 2]) -> f32 {
    match quad_instance.kind() {
        Kind::Glyph => 0.0,
        Kind::SparklineSeg => sd_segment(
            p,
            [quad_instance.rect[0], quad_instance.rect[1]],
            [quad_instance.rect[2], quad_instance.rect[3]],
            quad_instance.stroke * 0.5,
        ),
        _ => shape_sdf(quad_instance, p),
    }
}

pub fn gradient_srgba(quad_instance: &QuadInstance, p: [f32; 2]) -> [f32; 4] {
    let angle = quad_instance.param.to_radians();
    let folder = [angle.sin(), -angle.cos()];
    let size = [
        quad_instance.rect[2] - quad_instance.rect[0],
        quad_instance.rect[3] - quad_instance.rect[1],
    ];
    let length = (size[0] * folder[0]).abs() + (size[1] * folder[1]).abs();
    let c = [
        (quad_instance.rect[0] + quad_instance.rect[2]) * 0.5,
        (quad_instance.rect[1] + quad_instance.rect[3]) * 0.5,
    ];
    let saturate_result = saturate(dot(sub(p, c), folder) / length.max(1e-3) + 0.5);
    let [c0, c1, c2] = quad_instance.color.map(unpack_rgba);
    if saturate_result < 0.5 {
        lerp4(c0, c1, saturate_result * 2.0)
    } else {
        lerp4(c1, c2, saturate_result * 2.0 - 1.0)
    }
}

pub fn round_f16(x: f32) -> f32 {
    let bit_pattern = x.to_bits();
    let sign = bit_pattern & 0x8000_0000;
    let abs = bit_pattern & 0x7fff_ffff;
    if x.is_nan() {
        return x;
    }
    if abs >= 0x477f_f000 {
        return f32::from_bits(sign | 0x7f80_0000);
    }
    if abs < 0x3880_0000 {
        let q = (f32::from_bits(abs) * 16_777_216.0).round_ties_even() / 16_777_216.0;
        return f32::from_bits(sign | q.to_bits());
    }
    let lsb = (abs >> 13) & 1;
    f32::from_bits(sign | ((abs + 0x0fff + lsb) & !0x1fff))
}

#[derive(Clone, Debug)]
pub struct Plane {
    pub width: u32,
    pub height: u32,
    pub texels: Vec<[f32; 3]>,
}

impl Plane {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            texels: vec![[0.0; 3]; (width * height) as usize],
        }
    }

    pub fn from_srgb8(width: u32, height: u32, rgba: &[u8]) -> Self {
        let lut = srgb_decode_lut();
        let texels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|item| {
                [
                    lut[item[0] as usize],
                    lut[item[1] as usize],
                    lut[item[2] as usize],
                ]
            })
            .collect();
        Self {
            width,
            height,
            texels,
        }
    }

    fn texel(&self, x: i32, y: i32) -> [f32; 3] {
        let x = x.clamp(0, self.width as i32 - 1) as u32;
        let y = y.clamp(0, self.height as i32 - 1) as u32;
        self.texels[(y * self.width + x) as usize]
    }

    pub fn sample(&self, uv: [f32; 2]) -> [f32; 3] {
        let x = uv[0] * self.width as f32 - 0.5;
        let y = uv[1] * self.height as f32 - 0.5;
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (ix, iy) = (x0 as i32, y0 as i32);
        let texel_result = self.texel(ix, iy);
        let result = self.texel(ix + 1, iy);
        let outcome = self.texel(ix, iy + 1);
        let d = self.texel(ix + 1, iy + 1);
        array::from_fn(|i| {
            lerp(
                lerp(texel_result[i], result[i], fx),
                lerp(outcome[i], d[i], fx),
                fy,
            )
        })
    }
}

fn add3(first: [f32; 3], second: [f32; 3], w: f32) -> [f32; 3] {
    [
        first[0] + second[0] * w,
        first[1] + second[1] * w,
        first[2] + second[2] * w,
    ]
}

pub fn kawase_down(source: &Plane, uv: [f32; 2], displacement: f32) -> [f32; 3] {
    let h = [
        0.5 * displacement / source.width as f32,
        0.5 * displacement / source.height as f32,
    ];
    let mut map_result = source.sample(uv).map(|item| item * 4.0);
    map_result = add3(map_result, source.sample([uv[0] - h[0], uv[1] - h[1]]), 1.0);
    map_result = add3(map_result, source.sample([uv[0] + h[0], uv[1] + h[1]]), 1.0);
    map_result = add3(map_result, source.sample([uv[0] + h[0], uv[1] - h[1]]), 1.0);
    map_result = add3(map_result, source.sample([uv[0] - h[0], uv[1] + h[1]]), 1.0);
    map_result.map(|item| item * 0.125)
}

pub fn kawase_up(source: &Plane, uv: [f32; 2], displacement: f32) -> [f32; 3] {
    let h = [
        0.5 * displacement / source.width as f32,
        0.5 * displacement / source.height as f32,
    ];
    let taps: [([f32; 2], f32); 8] = [
        ([-2.0 * h[0], 0.0], 1.0),
        ([-h[0], h[1]], 2.0),
        ([0.0, 2.0 * h[1]], 1.0),
        ([h[0], h[1]], 2.0),
        ([2.0 * h[0], 0.0], 1.0),
        ([h[0], -h[1]], 2.0),
        ([0.0, -2.0 * h[1]], 1.0),
        ([-h[0], -h[1]], 2.0),
    ];
    let mut s = [0.0; 3];
    for (o, w) in taps {
        s = add3(s, source.sample([uv[0] + o[0], uv[1] + o[1]]), w);
    }
    s.map(|item| item / 12.0)
}

pub fn rim_alpha(edge_alpha: f32, sheen: f32, top: f32, parameters: &UiParams) -> f32 {
    (edge_alpha + sheen * top * parameters.rim_gain).clamp(parameters.rim_min, parameters.rim_max)
}

pub struct ShadeInputs<'a> {
    pub params: UiParams,
    pub viewport: [f32; 2],
    pub blur_offset: f32,
    pub clips: &'a [[f32; 4]],
    pub atlas: &'a [u8],
    pub atlas_size: u32,
    pub glass_blur: Option<&'a Plane>,
}

pub fn shade(
    quad_instance: &QuadInstance,
    inputs: &ShadeInputs,
    p: [f32; 2],
    amount: f32,
    w: f32,
) -> [f32; 4] {
    let w = w.max(1e-3);
    let cov = saturate(0.5 - amount / w);
    let cr = inputs.clips[quad_instance.clip as usize];
    let inside = p[0] >= cr[0] && p[1] >= cr[1] && p[0] < cr[2] && p[1] < cr[3];
    let opacity = if inside {
        quad_instance.opacity as f32 / 255.0
    } else {
        0.0
    };
    if opacity == 0.0 {
        return [0.0; 4];
    }
    let c0 = unpack_rgba(quad_instance.color[0]);
    let c1 = unpack_rgba(quad_instance.color[1]);
    let o = match quad_instance.kind() {
        Kind::Solid | Kind::SparklineSeg => premultiplied_linear(c0).map(|item| item * cov),
        Kind::Gradient => {
            premultiplied_linear(gradient_srgba(quad_instance, p)).map(|item| item * cov)
        }
        Kind::Border => {
            let ring = saturate(cov - saturate(0.5 - (amount + quad_instance.stroke) / w));
            let ring_c = premultiplied_linear(c0).map(|item| item * ring);
            let g = if quad_instance.param > 0.0 && amount > 0.0 {
                saturate(1.0 - amount / quad_instance.param)
            } else {
                0.0
            };
            let glow_c = premultiplied_linear(c1).map(|item| item * (g * g));
            array::from_fn(|i| ring_c[i] + glow_c[i] * (1.0 - ring_c[3]))
        }
        Kind::Glass => {
            let height = (quad_instance.rect[3] - quad_instance.rect[1]).max(1.0);
            let yl = (p[1] - quad_instance.rect[1]) / height;
            let sheen = quad_instance.sheen as f32 / 255.0;
            let wash = saturate(1.0 - yl / inputs.params.sheen_band);
            let background = match inputs.glass_blur {
                Some(this_glass_blur) => {
                    let uv = [p[0] / inputs.viewport[0], p[1] / inputs.viewport[1]];
                    kawase_up(this_glass_blur, uv, inputs.blur_offset)
                }
                None => [0.0; 3],
            };
            let mut column = glass_composite(background, c0, quad_instance.param);
            column = lerp3(column, [1.0; 3], sheen * 0.5 * wash * wash);
            column = clamp_luminance(column, inputs.params.lum_max);
            let rim = saturate(cov - saturate(0.5 - (amount + quad_instance.stroke) / w));
            let top = saturate(1.0 - yl / inputs.params.rim_band);
            let rim_a = rim_alpha(c1[3], sheen, top, &inputs.params);
            let edge = [
                srgb_to_linear(c1[0]),
                srgb_to_linear(c1[1]),
                srgb_to_linear(c1[2]),
            ];
            column = lerp3(column, edge, rim * rim_a);
            [column[0] * cov, column[1] * cov, column[2] * cov, cov]
        }
        Kind::Glyph => {
            let tx = (quad_instance.uv[0] as f32 + (p[0] - quad_instance.rect[0]).floor()) as i64;
            let type_id =
                (quad_instance.uv[1] as f32 + (p[1] - quad_instance.rect[1]).floor()) as i64;
            let n = inputs.atlas_size as i64;
            let a = if (0..n).contains(&tx) && (0..n).contains(&type_id) {
                inputs.atlas[(type_id * n + tx) as usize] as f32 / 255.0
            } else {
                0.0
            };
            let a = a.powf(inputs.params.text_gamma) * c0[3];
            [
                srgb_to_linear(c0[0]) * a,
                srgb_to_linear(c0[1]) * a,
                srgb_to_linear(c0[2]) * a,
                a,
            ]
        }
    };
    o.map(|item| item * opacity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::primitives::pack_radius;
    use bytemuck::Zeroable;

    #[test]
    fn srgb_round_trip_is_identity_for_every_byte() {
        let lut = srgb_decode_lut();
        for index in 0..=255u8 {
            assert_eq!(encode_unorm(linear_to_srgb(lut[index as usize])), index);
        }
    }

    #[test]
    fn f16_rounding_matches_ieee_half() {
        assert_eq!(round_f16(1.0), 1.0);
        assert_eq!(round_f16(1.0 + 1.0 / 2048.0), 1.0);
        assert_eq!(round_f16(1.0 + 3.0 / 2048.0), 1.0 + 2.0 / 1024.0);
        assert_eq!(round_f16(1.0 + 1.5 / 1024.0), 1.0 + 2.0 / 1024.0);
        assert_eq!(round_f16(0.1), 0.099_975_586);
        assert_eq!(round_f16(1e-6), 1.013_279e-6);
        assert_eq!(round_f16(70_000.0), f32::INFINITY);
    }

    #[test]
    fn round_rect_sdf_is_signed_distance() {
        let r = [0.0, 0.0, 100.0, 40.0];
        let rad = [10.0; 4];
        assert!((sd_round_rect([50.0, 20.0], r, rad) + 20.0).abs() < 1e-4);
        assert!((sd_round_rect([105.0, 20.0], r, rad) - 5.0).abs() < 1e-4);
        let corner = sd_round_rect([0.0, 0.0], r, rad);
        assert!((corner - (2.0f32.sqrt() * 10.0 - 10.0)).abs() < 1e-4);
    }

    #[test]
    fn segment_and_triangle_sdfs_have_zero_on_the_edge() {
        assert!(sd_segment([5.0, 1.0], [0.0, 0.0], [10.0, 0.0], 1.0).abs() < 1e-6);
        let sd_triangle_result = sd_triangle([0.0, 5.0], [0.0, 0.0], [10.0, 5.0], [0.0, 10.0]);
        assert!(sd_triangle_result.abs() < 1e-5, "{sd_triangle_result}");
        assert!(sd_triangle([2.0, 5.0], [0.0, 0.0], [10.0, 5.0], [0.0, 10.0]) < 0.0);
        assert!(sd_octagon([0.0, 10.0], 10.0).abs() < 1e-5);
    }

    #[test]
    fn gradient_runs_along_the_css_angle() {
        let mut zeroed_result = QuadInstance::zeroed();
        zeroed_result.rect = [0.0, 0.0, 100.0, 100.0];
        zeroed_result.param = 90.0;
        zeroed_result.color = [
            Rgba::hex(0x000000).pack(),
            Rgba::hex(0x808080).pack(),
            Rgba::hex(0xFFFFFF).pack(),
        ];
        assert!(gradient_srgba(&zeroed_result, [0.0, 50.0])[0] < 1e-6);
        assert!((gradient_srgba(&zeroed_result, [100.0, 50.0])[0] - 1.0).abs() < 1e-6);
        assert!((gradient_srgba(&zeroed_result, [50.0, 50.0])[0] - 128.0 / 255.0).abs() < 1e-6);
    }

    #[test]
    fn glass_clamp_holds_text_contrast_on_a_white_backdrop() {
        let ui_parameters = UiParams::default();
        let column = clamp_luminance(
            glass_composite(
                [1.0; 3],
                unpack_rgba(vd::GLASS_TINT_SHEET.pack()),
                vd::GLASS_DIM,
            ),
            ui_parameters.lum_max,
        );
        assert!(relative_luminance(column) <= ui_parameters.lum_max + 1e-6);
        let tertiary = vd::TEXT_TERTIARY.relative_luminance() as f32;
        assert!((tertiary + 0.05) / (relative_luminance(column) + 0.05) >= 4.5);
    }

    #[test]
    fn clip_and_opacity_zero_the_output() {
        let mut zeroed_result = QuadInstance::zeroed();
        zeroed_result.rect = [0.0, 0.0, 10.0, 10.0];
        zeroed_result.radii = [pack_radius(0.0); 4];
        zeroed_result.color[0] = Rgba::hex(0xFFFFFF).pack();
        zeroed_result.opacity = 255;
        let clips = [[0.0, 0.0, 5.0, 5.0]];
        let inputs = ShadeInputs {
            params: UiParams::default(),
            viewport: [10.0, 10.0],
            blur_offset: 1.0,
            clips: &clips,
            atlas: &[],
            atlas_size: 0,
            glass_blur: None,
        };
        assert_eq!(
            shade(&zeroed_result, &inputs, [2.5, 2.5], -2.0, 1.0),
            [1.0; 4]
        );
        assert_eq!(
            shade(&zeroed_result, &inputs, [7.5, 2.5], -2.0, 1.0),
            [0.0; 4]
        );
    }

    #[test]
    fn top_rim_highlight_stays_between_four_and_ten_percent_white() {
        let parameters = UiParams::default();
        let edge = vd::GLASS_EDGE.a as f32 / 255.0;
        for sheen in [0.0f32, 0.06, 0.08, 0.5, 1.0] {
            for top in [0.0f32, 0.5, 1.0] {
                let rim_alpha_result = rim_alpha(edge, sheen, top, &parameters);
                assert!(
                    (0.04..=0.10).contains(&rim_alpha_result),
                    "sheen {sheen} top {top} -> {rim_alpha_result}"
                );
            }
        }
        assert!(rim_alpha(edge, 0.08, 1.0, &parameters) > rim_alpha(edge, 0.08, 0.0, &parameters));
    }
}
