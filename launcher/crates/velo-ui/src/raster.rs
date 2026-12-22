use crate::blur::{BlurPlan, level_sizes};
use crate::primitives::{FramePacket, SLOT_BITS};
use crate::shade::{
    Plane, ShadeInputs, UiParams, encode_unorm, kawase_down, kawase_up, linear_to_srgb,
    primary_distance, round_f16, shade, srgb_decode_lut,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageSizeError {
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
}

impl Image {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            rgba: vec![0; (width as usize) * (height as usize) * 4],
        }
    }

    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, ImageSizeError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|value| value.checked_mul(4));
        if expected != Some(rgba.len()) || width == 0 || height == 0 {
            return Err(ImageSizeError {
                width,
                height,
                bytes: rgba.len(),
            });
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    pub fn is_consistent(&self) -> bool {
        (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|value| value.checked_mul(4))
            == Some(self.rgba.len())
    }
}

pub const POISON: [f32; 3] = [64.0, 0.0, 64.0];

fn run_level(source: &Plane, target: &mut Plane, rois: &[[i32; 4]], displacement: f32, up: bool) {
    let (dw, dh) = (target.width as f32, target.height as f32);
    for item in rois {
        for index in item[1]..item[3] {
            for this_index in item[0]..item[2] {
                let uv = [(this_index as f32 + 0.5) / dw, (index as f32 + 0.5) / dh];
                let s = if up {
                    kawase_up(source, uv, displacement)
                } else {
                    kawase_down(source, uv, displacement)
                };
                target.texels[(index as u32 * target.width + this_index as u32) as usize] =
                    s.map(round_f16);
            }
        }
    }
}

fn filled(width: u32, height: u32, fill: [f32; 3]) -> Plane {
    let mut plane = Plane::new(width, height);
    plane.texels.fill(fill);
    plane
}

pub fn glass_blur(
    frame: &Image,
    chosen_plan: &BlurPlan,
    poison: Option<[f32; 3]>,
) -> Option<Plane> {
    if chosen_plan.is_empty() {
        return None;
    }
    let sizes = level_sizes(frame.width, frame.height);
    let fill = poison.unwrap_or([0.0; 3]);
    let full = Plane::from_srgb8(frame.width, frame.height, &frame.rgba);
    let source = match poison {
        None => full,
        Some(this_poison) => {
            let mut scratch = filled(frame.width, frame.height, this_poison);
            for item in chosen_plan.frame_rects() {
                for index in item[1]..item[3] {
                    let table_row = (index as u32 * frame.width) as usize;
                    scratch.texels[table_row + item[0] as usize..table_row + item[2] as usize]
                        .copy_from_slice(
                            &full.texels
                                [table_row + item[0] as usize..table_row + item[2] as usize],
                        );
                }
            }
            scratch
        }
    };
    let mut filled_result = filled(sizes[0].width, sizes[0].height, fill);
    let mut result = filled(sizes[1].width, sizes[1].height, fill);
    let mut outcome = filled(sizes[2].width, sizes[2].height, fill);
    run_level(
        &source,
        &mut filled_result,
        chosen_plan.rois(0),
        chosen_plan.offset,
        false,
    );
    run_level(
        &filled_result,
        &mut result,
        chosen_plan.rois(1),
        chosen_plan.offset,
        false,
    );
    run_level(
        &result,
        &mut outcome,
        chosen_plan.rois(2),
        chosen_plan.offset,
        true,
    );
    Some(outcome)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderOptions {
    pub params: UiParams,
    pub gate: u32,
    pub poison: Option<[f32; 3]>,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            params: UiParams::default(),
            gate: crate::primitives::SLOT_ALL,
            poison: None,
        }
    }
}

pub fn render(
    packet: &FramePacket,
    backdrop: &Image,
    atlas: &[u8],
    atlas_size: u32,
    parameters: UiParams,
) -> Image {
    render_with(
        packet,
        backdrop,
        atlas,
        atlas_size,
        RenderOptions {
            params: parameters,
            ..RenderOptions::default()
        },
    )
}

pub fn render_with(
    packet: &FramePacket,
    backdrop: &Image,
    atlas: &[u8],
    atlas_size: u32,
    opts: RenderOptions,
) -> Image {
    assert_eq!(
        (backdrop.width, backdrop.height),
        (packet.width(), packet.height())
    );
    let mut frame = backdrop.clone();
    let bit_mask = packet.slot_mask() & opts.gate;
    if bit_mask == 0 {
        return frame;
    }
    let chosen_plan = BlurPlan::new(packet.glass(), bit_mask, packet.width(), packet.height());
    let blurred = glass_blur(&frame, &chosen_plan, opts.poison);
    let inputs = ShadeInputs {
        params: opts.params,
        viewport: [packet.width() as f32, packet.height() as f32],
        blur_offset: chosen_plan.offset,
        clips: packet.clips(),
        atlas,
        atlas_size,
        glass_blur: blurred.as_ref(),
    };
    let lut = srgb_decode_lut();
    let (w, h) = (packet.width() as i32, packet.height() as i32);
    let quads = packet.quads();
    let visible = packet
        .ranges()
        .iter()
        .zip(SLOT_BITS)
        .filter(|(_, bit)| bit_mask & bit != 0)
        .flat_map(|(r, _)| &quads[r.start as usize..(r.start + r.len) as usize]);
    for item in visible {
        let raster_bounds_result = item.raster_bounds();
        let (x0, y0, x1, y1) = (
            raster_bounds_result[0].max(0),
            raster_bounds_result[1].max(0),
            raster_bounds_result[2].min(w),
            raster_bounds_result[3].min(h),
        );
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        let mut by = y0 & !1;
        while by < y1 {
            let mut bx = x0 & !1;
            while bx < x1 {
                let centre = |number: i32, this_number: i32| {
                    [(bx + number) as f32 + 0.5, (by + this_number) as f32 + 0.5]
                };
                let d = [
                    [
                        primary_distance(item, centre(0, 0)),
                        primary_distance(item, centre(1, 0)),
                    ],
                    [
                        primary_distance(item, centre(0, 1)),
                        primary_distance(item, centre(1, 1)),
                    ],
                ];
                for index in 0..2 {
                    let y = by + index;
                    if y < y0 || y >= y1 {
                        continue;
                    }
                    let ddx = d[index as usize][1] - d[index as usize][0];
                    for this_index in 0..2 {
                        let x = bx + this_index;
                        if x < x0 || x >= x1 {
                            continue;
                        }
                        let ddy = d[1][this_index as usize] - d[0][this_index as usize];
                        let shade_result = shade(
                            item,
                            &inputs,
                            centre(this_index, index),
                            d[index as usize][this_index as usize],
                            ddx.abs() + ddy.abs(),
                        );
                        if shade_result == [0.0; 4] {
                            continue;
                        }
                        let idx = ((y * w + x) * 4) as usize;
                        let px = &mut frame.rgba[idx..idx + 4];
                        let inv = 1.0 - shade_result[3];
                        for this_item in 0..3 {
                            px[this_item] = encode_unorm(linear_to_srgb(
                                shade_result[this_item] + lut[px[this_item] as usize] * inv,
                            ));
                        }
                        px[3] = encode_unorm(shade_result[3] + px[3] as f32 / 255.0 * inv);
                    }
                }
                bx += 2;
            }
            by += 2;
        }
    }
    frame
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParityReport {
    pub pixels: u64,
    pub max_diff: u8,
    pub p99_diff: u8,
    pub over4: u64,
    pub over4_fraction: f64,
    pub pass: bool,
}

pub fn parity(picture: &Image, this_image: &Image) -> ParityReport {
    assert_eq!(
        (picture.width, picture.height),
        (this_image.width, this_image.height)
    );
    let mut hist = [0u64; 256];
    for (pa, pb) in picture
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(this_image.rgba.as_chunks::<4>().0)
    {
        let d = (0..3)
            .map(|index| pa[index].abs_diff(pb[index]))
            .max()
            .unwrap_or(0);
        hist[d as usize] += 1;
    }
    let pixels = (picture.width as u64) * (picture.height as u64);
    let over4: u64 = hist[5..].iter().sum();
    let target = (pixels as f64 * 0.99).ceil() as u64;
    let mut accumulated = 0;
    let mut p99 = 0u8;
    for (index, n) in hist.iter().enumerate() {
        accumulated += n;
        if accumulated >= target {
            p99 = index as u8;
            break;
        }
    }
    let maximum_difference = hist
        .iter()
        .rposition(|&this_hist| this_hist > 0)
        .unwrap_or(0) as u8;
    let over4_fraction = over4 as f64 / pixels as f64;
    ParityReport {
        pixels,
        max_diff: maximum_difference,
        p99_diff: p99,
        over4,
        over4_fraction,
        pass: p99 <= 2 && over4_fraction <= 0.001,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::primitives::{Kind, OutputSpec, QuadInstance, SLOT_ALL, SLOT_MIDDLE, pack_radius};
    use crate::theme::{Rgba, vd};
    use bytemuck::Zeroable;

    fn packet(w: u32, number: u32) -> FramePacket {
        let mut frame_packet = FramePacket::with_capacity();
        frame_packet.reset(OutputSpec::new(w, number, 1), 1);
        frame_packet.begin_slot(SLOT_MIDDLE).unwrap();
        frame_packet
    }

    fn solid(area: [f32; 4], color: Rgba, radius: f32) -> QuadInstance {
        let mut zeroed_result = QuadInstance::zeroed();
        zeroed_result.rect = area;
        zeroed_result.radii = [pack_radius(radius); 4];
        zeroed_result.color[0] = color.pack();
        zeroed_result.opacity = 255;
        zeroed_result
    }

    #[test]
    fn opaque_rect_fills_exactly_its_pixels() {
        let mut packet_result = packet(16, 16);
        packet_result
            .push_quad(solid([4.0, 4.0, 12.0, 8.0], Rgba::hex(0xFF0000), 0.0))
            .unwrap();
        packet_result.finish();
        let output = render(
            &packet_result,
            &Image::new(16, 16),
            &[],
            0,
            UiParams::default(),
        );
        let location = |x: u32, y: u32| &output.rgba[((y * 16 + x) * 4) as usize..][..4];
        assert_eq!(location(4, 4), [255, 0, 0, 255]);
        assert_eq!(location(11, 7), [255, 0, 0, 255]);
        assert_eq!(location(3, 4), [0, 0, 0, 0]);
        assert_eq!(location(12, 4), [0, 0, 0, 0]);
        assert_eq!(location(4, 8), [0, 0, 0, 0]);
    }

    #[test]
    fn rounded_corner_is_antialiased() {
        let mut packet_result = packet(32, 32);
        packet_result
            .push_quad(solid([0.0, 0.0, 32.0, 32.0], Rgba::hex(0xFFFFFF), 12.0))
            .unwrap();
        packet_result.finish();
        let output = render(
            &packet_result,
            &Image::new(32, 32),
            &[],
            0,
            UiParams::default(),
        );
        let callback = |x: u32, y: u32| output.rgba[((y * 32 + x) * 4 + 3) as usize];
        assert_eq!(callback(0, 0), 0);
        assert_eq!(callback(16, 16), 255);
        let edge = callback(3, 3);
        assert!(edge > 0 && edge < 255, "{edge}");
    }

    #[test]
    fn glass_only_changes_pixels_under_glass_quads() {
        let mut packet_result = packet(64, 64);
        let mut picture = Image::new(64, 64);
        for (index, px) in picture.rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = if (index % 64 / 4 + index / 64 / 4) % 2 == 0 {
                250
            } else {
                10
            };
            px.copy_from_slice(&[v, v, v, 255]);
        }
        let mut solid_result = solid([32.0, 0.0, 64.0, 64.0], vd::GLASS_TINT_SHEET, 0.0);
        solid_result.kind = Kind::Glass as u8;
        solid_result.param = vd::GLASS_DIM;
        solid_result.color[1] = vd::GLASS_EDGE.pack();
        packet_result.push_quad(solid_result).unwrap();
        packet_result.push_glass([32, 0, 64, 64]).unwrap();
        packet_result.finish();
        let output = render(&packet_result, &picture, &[], 0, UiParams::default());
        for index in 0..64 {
            assert_eq!(
                &output.rgba[index * 256..index * 256 + 31 * 4],
                &picture.rgba[index * 256..index * 256 + 31 * 4]
            );
        }
        let table_row = &output.rgba[40 * 256 + 40 * 4..40 * 256 + 56 * 4];
        let maximum = table_row
            .as_chunks::<4>()
            .0
            .iter()
            .map(|item| item[0])
            .max()
            .unwrap();
        let minimum = table_row
            .as_chunks::<4>()
            .0
            .iter()
            .map(|item| item[0])
            .min()
            .unwrap();
        assert!(
            maximum - minimum <= 3,
            "checkerboard must be blurred and clamped under glass: {minimum}..{maximum}"
        );
        assert!(maximum <= 0x30);
    }

    #[test]
    fn parity_measures_p99_and_tail() {
        let picture = Image::new(100, 100);
        let mut this_image = picture.clone();
        for index in 0..20 {
            this_image.rgba[index * 4] = 9;
        }
        let parity_result = parity(&picture, &this_image);
        assert_eq!(
            (
                parity_result.max_diff,
                parity_result.p99_diff,
                parity_result.over4
            ),
            (9, 0, 20)
        );
        assert!(!parity_result.pass);
        this_image
            .rgba
            .iter_mut()
            .take(80)
            .for_each(|this_rgba| *this_rgba = 0);
        this_image.rgba[0] = 9;
        assert!(parity(&picture, &this_image).pass);
    }

    fn glass_quad(area: [f32; 4]) -> QuadInstance {
        let mut solid_result = solid(area, vd::GLASS_TINT_SHEET, 8.0);
        solid_result.kind = Kind::Glass as u8;
        solid_result.param = vd::GLASS_DIM;
        solid_result.color[1] = vd::GLASS_EDGE.pack();
        solid_result.sheen = 20;
        solid_result
    }

    fn noisy(w: u32, number: u32) -> Image {
        let mut picture = Image::new(w, number);
        let mut random_seed = 0x9e37_79b9u32;
        for px in picture.rgba.as_chunks_mut::<4>().0 {
            random_seed ^= random_seed << 13;
            random_seed ^= random_seed >> 17;
            random_seed ^= random_seed << 5;
            px.copy_from_slice(&[
                random_seed as u8,
                (random_seed >> 8) as u8,
                (random_seed >> 16) as u8,
                255,
            ]);
        }
        picture
    }

    #[test]
    fn poisoned_blur_scratch_never_reaches_the_output_for_adjacent_panels() {
        for (w, h) in [(333u32, 187u32), (640, 360), (1281, 721), (1919, 1081)] {
            let (kx, ky) = (w as f32 / 333.0, h as f32 / 187.0);
            let mut packet_result = packet(w, h);
            let panels = [
                [20.0, 30.0, 120.0, 170.0],
                [124.0, 30.0, 300.0, 170.0],
                [301.0, 2.0, 330.0, 30.0],
            ];
            for panel in panels {
                let r = [
                    (panel[0] * kx).round(),
                    (panel[1] * ky).round(),
                    (panel[2] * kx).round().min(w as f32),
                    (panel[3] * ky).round().min(h as f32),
                ];
                packet_result.push_quad(glass_quad(r)).unwrap();
                packet_result.push_glass(r.map(|item| item as i32)).unwrap();
            }
            packet_result.finish();
            let background = noisy(w, h);
            let clean = render(&packet_result, &background, &[], 0, UiParams::default());
            let poisoned = render_with(
                &packet_result,
                &background,
                &[],
                0,
                RenderOptions {
                    poison: Some(POISON),
                    ..RenderOptions::default()
                },
            );
            assert!(clean == poisoned, "poison leaked at {w}x{h}");
        }
    }

    #[test]
    fn poisoned_blur_scratch_never_reaches_any_scene_output() {
        use crate::views::{Scene, SceneState, build};
        for (w, h) in [(1281u32, 721u32), (1280, 1080), (1920, 1080)] {
            for scene in [
                Scene::LauncherHome,
                Scene::LauncherGraphics,
                Scene::IngameQuicksheetHud,
            ] {
                let mut contents = crate::text::TextSystem::new();
                let mut frame_packet = FramePacket::with_capacity();
                build(
                    scene,
                    &mut frame_packet,
                    &mut contents,
                    OutputSpec::new(w, h, 1),
                    1,
                    &SceneState::default(),
                )
                .unwrap();
                let without_glyphs_result = frame_packet.without_glyphs();
                let background = noisy(w, h);
                let clean = render(
                    &without_glyphs_result,
                    &background,
                    &[],
                    0,
                    UiParams::default(),
                );
                let poisoned = render_with(
                    &without_glyphs_result,
                    &background,
                    &[],
                    0,
                    RenderOptions {
                        poison: Some(POISON),
                        ..RenderOptions::default()
                    },
                );
                assert!(clean == poisoned, "poison leaked in {scene:?} at {w}x{h}");
            }
        }
    }

    #[test]
    fn poison_detector_fires_when_rois_are_too_small() {
        let (w, h) = (640u32, 360u32);
        let mut packet_result = packet(w, h);
        packet_result
            .push_quad(glass_quad([100.0, 100.0, 300.0, 300.0]))
            .unwrap();
        packet_result.push_glass([100, 100, 300, 300]).unwrap();
        packet_result.finish();
        let mut chosen_plan = BlurPlan::new(packet_result.glass(), SLOT_ALL, w, h);
        let background = noisy(w, h);
        let honest = glass_blur(&background, &chosen_plan, Some(POISON)).unwrap();
        chosen_plan.shrink_for_test(3);
        let starved = glass_blur(&background, &chosen_plan, Some(POISON)).unwrap();
        let displacement = chosen_plan.offset;
        let probe = |plane: &Plane| {
            (100..300)
                .flat_map(|index| (100..300).map(move |this_index| (this_index, index)))
                .filter(|&(item, this_item)| {
                    let uv = [
                        (item as f32 + 0.5) / w as f32,
                        (this_item as f32 + 0.5) / h as f32,
                    ];
                    kawase_up(plane, uv, displacement)[0] > 4.0
                })
                .count()
        };
        assert_eq!(probe(&honest), 0);
        assert!(probe(&starved) > 0);
    }

    #[test]
    fn masked_slots_are_not_drawn() {
        let mut frame_packet = FramePacket::with_capacity();
        frame_packet.reset(OutputSpec::new(16, 16, 1), 1);
        frame_packet
            .begin_slot(crate::primitives::SLOT_CORNER)
            .unwrap();
        frame_packet
            .push_quad(solid([0.0, 0.0, 8.0, 8.0], Rgba::hex(0x00FF00), 0.0))
            .unwrap();
        frame_packet.begin_slot(SLOT_MIDDLE).unwrap();
        frame_packet
            .push_quad(solid([8.0, 8.0, 16.0, 16.0], Rgba::hex(0xFF0000), 0.0))
            .unwrap();
        frame_packet.finish();
        let picture = Image::new(16, 16);
        let corner = render_with(
            &frame_packet,
            &picture,
            &[],
            0,
            RenderOptions {
                gate: crate::primitives::SLOT_CORNER,
                ..RenderOptions::default()
            },
        );
        assert_eq!(&corner.rgba[0..4], [0, 255, 0, 255]);
        assert_eq!(&corner.rgba[(12 * 16 + 12) * 4..][..4], [0, 0, 0, 0]);
        let off = render_with(
            &frame_packet,
            &picture,
            &[],
            0,
            RenderOptions {
                gate: 0,
                ..RenderOptions::default()
            },
        );
        assert_eq!(off, picture);
    }

    #[test]
    fn image_from_rgba_checks_its_length() {
        assert!(Image::from_rgba(4, 4, vec![0; 64]).is_ok());
        assert!(Image::from_rgba(4, 4, vec![0; 63]).is_err());
        assert!(Image::from_rgba(4, 4, vec![]).is_err());
        assert!(Image::from_rgba(0, 4, vec![]).is_err());
    }
}
