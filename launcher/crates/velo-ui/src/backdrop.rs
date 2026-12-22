use crate::raster::Image;
use crate::shade::{encode_unorm, linear_to_srgb, srgb_to_linear};

fn hash(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

fn unit(x: u32) -> f32 {
    (hash(x) & 0xffff) as f32 / 65535.0
}

fn hex(number: u32) -> [f32; 3] {
    [(number >> 16) as u8, (number >> 8) as u8, number as u8]
        .map(|item| srgb_to_linear(item as f32 / 255.0))
}

fn mix(first: [f32; 3], second: [f32; 3], amount: f32) -> [f32; 3] {
    let clamp_result = amount.clamp(0.0, 1.0);
    [
        first[0] + (second[0] - first[0]) * clamp_result,
        first[1] + (second[1] - first[1]) * clamp_result,
        first[2] + (second[2] - first[2]) * clamp_result,
    ]
}

fn ramp(stops: &[(f32, u32)], amount: f32) -> [f32; 3] {
    let clamp_result = amount.clamp(0.0, 1.0);
    for pair in stops.windows(2) {
        let ((t0, c0), (t1, c1)) = (pair[0], pair[1]);
        if clamp_result <= t1 {
            let f = (clamp_result - t0) / (t1 - t0).max(1e-6);
            let s = f * f * (3.0 - 2.0 * f);
            return mix(hex(c0), hex(c1), s);
        }
    }
    hex(stops[stops.len() - 1].1)
}

fn put(picture: &mut Image, x: u32, y: u32, c: [f32; 3]) {
    let i = ((y * picture.width + x) * 4) as usize;
    let p = &mut picture.rgba[i..i + 4];
    for index in 0..3 {
        p[index] = encode_unorm(linear_to_srgb(c[index]));
    }
    p[3] = 255;
}

fn skyline_height(column: u32, random_seed: u32, base: f32, spread: f32) -> f32 {
    base + unit(column.wrapping_mul(31).wrapping_add(random_seed)) * spread
}

fn smooth(edge0: f32, edge1: f32, x: f32) -> f32 {
    let clamp_result = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    clamp_result * clamp_result * (3.0 - 2.0 * clamp_result)
}

pub fn dusk(width: u32, height: u32) -> Image {
    let mut picture = Image::new(width, height);
    let (w, h) = (width as f32, height as f32);
    let horizon = 0.66;
    let sun = [0.68, 0.56];
    let sky = [
        (0.0, 0x120B24),
        (0.30, 0x2B1446),
        (0.48, 0x6A1E5C),
        (0.60, 0xC2456A),
        (0.66, 0xFF9A7A),
    ];
    let sea = [(0.0, 0x3A1A4A), (0.4, 0x170E26), (1.0, 0x07060B)];
    let block = (w / 96.0).max(6.0);
    for index in 0..height {
        let v = index as f32 / h;
        for this_index in 0..width {
            let u = this_index as f32 / w;
            let mut c = if v < horizon {
                ramp(&sky, v / horizon * 0.66)
            } else {
                ramp(&sea, (v - horizon) / (1.0 - horizon))
            };
            let dx = (u - sun[0]) * w / h;
            let dy = v - sun[1];
            let sqrt_result = (dx * dx + dy * dy).sqrt();
            let disc = 1.0 - smooth(0.085, 0.088, sqrt_result);
            let stripes = if dy > 0.0 {
                smooth(0.35, 0.55, ((dy * 90.0).fract() - dy * 3.0).abs())
            } else {
                1.0
            };
            if v < horizon {
                c = mix(
                    c,
                    mix(hex(0xFFD08A), hex(0xFF5FA2), (dy + 0.09) / 0.18),
                    disc * stripes,
                );
                let glow = (-sqrt_result * 9.0).exp() * 0.35;
                c = [c[0] + glow, c[1] + glow * 0.45, c[2] + glow * 0.4];
            } else {
                let ripple = ((index as f32 * 0.9).sin() * 0.5 + 0.5)
                    * smooth(0.12, 0.0, (u - sun[0]).abs());
                let fade = 1.0 - smooth(0.0, 0.25, v - horizon);
                c = mix(c, hex(0xFF8A7A), ripple * fade * 0.55);
            }
            let column = (this_index as f32 / block) as u32;
            let far = skyline_height(column, 17, 0.03, 0.09);
            let near = skyline_height(column / 2, 101, 0.01, 0.06);
            let top_far = horizon - far;
            let top_near = horizon - near;
            if v < horizon && v > top_far {
                c = mix(c, hex(0x2A1238), 0.82);
                let lit = unit(column * 977 + (index as f32 / (block * 0.5)) as u32) > 0.86;
                if lit && v > top_far + 0.008 {
                    c = mix(c, hex(0xFFC27A), 0.55);
                }
            }
            if v < horizon && v > top_near {
                c = hex(0x13091C);
            }
            put(&mut picture, this_index, index, c);
        }
    }
    picture
}

pub fn bright_city(width: u32, height: u32) -> Image {
    let mut picture = Image::new(width, height);
    let (w, h) = (width as f32, height as f32);
    let horizon = 0.58;
    let sky = [
        (0.0, 0x8FC7FF),
        (0.35, 0xCFE6FF),
        (0.52, 0xFFD9B0),
        (0.58, 0xFFB38A),
    ];
    let block = (w / 40.0).max(8.0);
    for index in 0..height {
        let v = index as f32 / h;
        for this_index in 0..width {
            let u = this_index as f32 / w;
            let mut c = if v < horizon {
                ramp(&sky, v)
            } else {
                ramp(
                    &[(0.0, 0x6B6E78), (1.0, 0x2E2F36)],
                    (v - horizon) / (1.0 - horizon),
                )
            };
            let column = (this_index as f32 / block) as u32;
            let tower = skyline_height(column, 7, 0.06, 0.34);
            if v < horizon && v > horizon - tower {
                let shade = 0.55 + unit(column * 13) * 0.35;
                c = mix(hex(0xF2E6DA), hex(0x9AA6B8), 1.0 - shade);
                let wy = ((v * h) / (block * 0.22)) as u32;
                let wx = ((u * w) / (block * 0.18)) as u32;
                if unit(wx * 7919 + wy * 104_729) > 0.45 && !wx.is_multiple_of(5) {
                    c = mix(c, hex(0x4A6C8F), 0.55);
                }
            }
            if v > horizon {
                let lane = ((u - 0.5) / (v - horizon + 0.02)).abs();
                if (lane - 0.9).abs() < 0.03 && ((v * 40.0).fract() < 0.5) {
                    c = hex(0xF4F1EA);
                }
            }
            put(&mut picture, this_index, index, c);
        }
    }
    picture
}

fn catmull_rom(amount: f32) -> [f32; 4] {
    let t2 = amount * amount;
    let t3 = t2 * amount;
    [
        0.5 * (-t3 + 2.0 * t2 - amount),
        0.5 * (3.0 * t3 - 5.0 * t2 + 2.0),
        0.5 * (-3.0 * t3 + 4.0 * t2 + amount),
        0.5 * (t3 - t2),
    ]
}

fn resample_axis(
    source: &[f32],
    sw: usize,
    sh: usize,
    dw: usize,
    factor: f32,
    displacement: f32,
) -> Vec<f32> {
    let mut output = vec![0.0; dw * sh * 3];
    for index in 0..dw {
        let sx = (index as f32 + 0.5) / factor + displacement - 0.5;
        let x0 = sx.floor();
        let wts = catmull_rom(sx - x0);
        for this_index in 0..sh {
            let mut accumulated = [0.0f32; 3];
            for (k, wt) in wts.iter().enumerate() {
                let ix = (x0 as i64 - 1 + k as i64).clamp(0, sw as i64 - 1) as usize;
                let p = &source[(this_index * sw + ix) * 3..][..3];
                for item in 0..3 {
                    accumulated[item] += p[item] * wt;
                }
            }
            output[(this_index * dw + index) * 3..][..3].copy_from_slice(&accumulated);
        }
    }
    output
}

fn transpose(source: &[f32], w: usize, number: usize) -> Vec<f32> {
    let mut output = vec![0.0; w * number * 3];
    for index in 0..number {
        for this_index in 0..w {
            output[(this_index * number + index) * 3..][..3]
                .copy_from_slice(&source[(index * w + this_index) * 3..][..3]);
        }
    }
    output
}

pub fn cover_fit(source: &Image, width: u32, height: u32, focus: [f32; 2]) -> Image {
    let (sw, sh) = (source.width as usize, source.height as usize);
    let factor = (width as f32 / sw as f32).max(height as f32 / sh as f32);
    let visible = [width as f32 / factor, height as f32 / factor];
    let off_x = ((sw as f32 - visible[0]) * focus[0]).max(0.0);
    let off_y = ((sh as f32 - visible[1]) * focus[1]).max(0.0);
    let lin: Vec<f32> = source
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|item| {
            [item[0], item[1], item[2]].map(|this_item| srgb_to_linear(this_item as f32 / 255.0))
        })
        .collect();
    let horiz = resample_axis(&lin, sw, sh, width as usize, factor, off_x);
    let transpose_result = transpose(&horiz, width as usize, sh);
    let vertex = resample_axis(
        &transpose_result,
        sh,
        width as usize,
        height as usize,
        factor,
        off_y,
    );
    let full = transpose(&vertex, height as usize, width as usize);
    let mut picture = Image::new(width, height);
    for (index, p) in full.as_chunks::<3>().0.iter().enumerate() {
        let o = &mut picture.rgba[index * 4..index * 4 + 4];
        for this_index in 0..3 {
            o[this_index] = encode_unorm(linear_to_srgb(p[this_index].max(0.0)));
        }
        o[3] = 255;
    }
    picture
}

pub fn for_scene(launcher: bool, width: u32, height: u32, art: Option<&Image>) -> Image {
    match art {
        Some(this_art) => cover_fit(this_art, width, height, [0.5, 0.4]),
        None if launcher => dusk(width, height),
        None => bright_city(width, height),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn procedural_backdrops_are_deterministic_and_opaque() {
        let dusk_result = dusk(320, 180);
        assert_eq!(dusk_result, dusk(320, 180));
        assert!(
            dusk_result
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|item| item[3] == 255)
        );
        let bright_city_result = bright_city(320, 180);
        let mean = bright_city_result
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|item| item[0] as u64)
            .sum::<u64>()
            / (320 * 180);
        assert!(
            mean > 120,
            "the in-game fallback must be bright enough to stress the glass clamp: {mean}"
        );
    }

    #[test]
    fn cover_fit_preserves_flat_colour_and_fills_the_frame() {
        let mut source = Image::new(16, 9);
        for item in source.rgba.as_chunks_mut::<4>().0 {
            item.copy_from_slice(&[200, 100, 50, 255]);
        }
        let output = cover_fit(&source, 40, 40, [0.5, 0.5]);
        assert!(
            output
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|item| *item == [200, 100, 50, 255])
        );
    }

    #[test]
    fn cover_fit_crops_around_the_focus_point() {
        let mut source = Image::new(20, 10);
        for (index, p) in source.rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = if index % 20 < 10 { 0 } else { 255 };
            p.copy_from_slice(&[v, v, v, 255]);
        }
        let right = cover_fit(&source, 10, 10, [1.0, 0.5]);
        assert!(
            right
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|item| item[0] == 255)
        );
        let left = cover_fit(&source, 10, 10, [0.0, 0.5]);
        assert!(left.rgba.as_chunks::<4>().0.iter().all(|item| item[0] == 0));
    }
}
