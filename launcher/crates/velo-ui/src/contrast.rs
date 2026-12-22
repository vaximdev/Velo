use crate::primitives::{FramePacket, Kind, SLOT_BITS};
use crate::raster::Image;
use crate::shade::srgb_decode_lut;

pub const WCAG_AA_TEXT: f64 = 4.5;
pub const FULL_COVERAGE: u8 = 250;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphContrast {
    pub quad: usize,
    pub rect: [i32; 4],
    pub ratio: f64,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContrastReport {
    pub glyphs: usize,
    pub measured: usize,
    pub skipped: usize,
    pub min_ratio: f64,
    pub failures: Vec<GlyphContrast>,
}

impl ContrastReport {
    pub fn pass(&self) -> bool {
        self.failures.is_empty() && self.measured > 0
    }
}

fn luminance(lut: &[f32; 256], raw_bytes: &[u8]) -> f64 {
    0.2126 * lut[raw_bytes[0] as usize] as f64
        + 0.7152 * lut[raw_bytes[1] as usize] as f64
        + 0.0722 * lut[raw_bytes[2] as usize] as f64
}

fn ratio(amount: f64, this_amount: f64) -> f64 {
    (amount.max(this_amount) + 0.05) / (amount.min(this_amount) + 0.05)
}

pub fn audit(
    packet: &FramePacket,
    gate: u32,
    with_text: &Image,
    without_text: &Image,
    atlas: &[u8],
    atlas_size: u32,
    threshold: f64,
) -> ContrastReport {
    assert_eq!(
        (with_text.width, with_text.height),
        (without_text.width, without_text.height)
    );
    let lut = srgb_decode_lut();
    let (w, h) = (with_text.width as i32, with_text.height as i32);
    let bit_mask = packet.slot_mask() & gate;
    let mut summary = ContrastReport {
        min_ratio: f64::INFINITY,
        ..ContrastReport::default()
    };
    let n = atlas_size as i64;
    for (span, bit) in packet.ranges().iter().zip(SLOT_BITS) {
        if bit_mask & bit == 0 {
            continue;
        }
        for index in span.start as usize..(span.start + span.len) as usize {
            let q = &packet.quads()[index];
            if q.kind() != Kind::Glyph {
                continue;
            }
            summary.glyphs += 1;
            let c = packet.clips()[q.clip as usize];
            let x0 = (q.rect[0] as i32).max(0).max(c[0].ceil() as i32);
            let y0 = (q.rect[1] as i32).max(0).max(c[1].ceil() as i32);
            let x1 = (q.rect[2] as i32).min(w).min(c[2].floor() as i32);
            let y1 = (q.rect[3] as i32).min(h).min(c[3].floor() as i32);
            let mut fg_sum = 0.0;
            let mut fg_n = 0u32;
            let mut fg_px = [0u8; 3];
            let mut bgs: Vec<(f64, [u8; 3])> = Vec::new();
            for this_index in y0..y1 {
                for item in x0..x1 {
                    let i = ((this_index * w + item) * 4) as usize;
                    let second = &without_text.rgba[i..i + 4];
                    bgs.push((luminance(&lut, second), [second[0], second[1], second[2]]));
                    let tx = q.uv[0] as i64 + (item - q.rect[0] as i32) as i64;
                    let type_id = q.uv[1] as i64 + (this_index - q.rect[1] as i32) as i64;
                    if !(0..n).contains(&tx) || !(0..n).contains(&type_id) || q.uv[2] <= q.uv[0] {
                        continue;
                    }
                    if atlas[(type_id * n + tx) as usize] >= FULL_COVERAGE {
                        let f = &with_text.rgba[i..i + 4];
                        fg_sum += luminance(&lut, f);
                        fg_n += 1;
                        fg_px = [f[0], f[1], f[2]];
                    }
                }
            }
            if fg_n == 0 || bgs.is_empty() {
                summary.skipped += 1;
                continue;
            }
            let fg = fg_sum / fg_n as f64;
            let (bl, bp) = bgs
                .iter()
                .copied()
                .min_by(|first, second| ratio(fg, first.0).total_cmp(&ratio(fg, second.0)))
                .unwrap_or((0.0, [0; 3]));
            let ratio_result = ratio(fg, bl);
            summary.measured += 1;
            summary.min_ratio = summary.min_ratio.min(ratio_result);
            if ratio_result < threshold {
                summary.failures.push(GlyphContrast {
                    quad: index,
                    rect: [x0, y0, x1, y1],
                    ratio: ratio_result,
                    fg: fg_px,
                    bg: bp,
                });
            }
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backdrop;
    use crate::primitives::{OutputSpec, SLOT_ALL};
    use crate::raster::render;
    use crate::shade::UiParams;
    use crate::text::{ATLAS_SIZE, TextSystem};
    use crate::views::{Scene, SceneState, build};

    fn audit_scene(scene: Scene, w: u32, number: u32, picture: &Image) -> ContrastReport {
        let mut contents = TextSystem::new();
        let mut packet = FramePacket::with_capacity();
        build(
            scene,
            &mut packet,
            &mut contents,
            OutputSpec::new(w, number, 1),
            1,
            &SceneState::default(),
        )
        .unwrap();
        let atlas = contents.atlas().pixels();
        let with = render(&packet, picture, atlas, ATLAS_SIZE, UiParams::default());
        let without = render(
            &packet.without_glyphs(),
            picture,
            atlas,
            ATLAS_SIZE,
            UiParams::default(),
        );
        audit(
            &packet,
            SLOT_ALL,
            &with,
            &without,
            atlas,
            ATLAS_SIZE,
            WCAG_AA_TEXT,
        )
    }

    fn describe(contrast_report: &ContrastReport) -> String {
        contrast_report
            .failures
            .iter()
            .take(12)
            .map(|failure| {
                format!(
                    "q{} {:?} {:.2} fg {:02x?} bg {:02x?}",
                    failure.quad, failure.rect, failure.ratio, failure.fg, failure.bg
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn all_four_scenes_meet_aa_on_their_procedural_backdrops() {
        std::thread::scope(|scope| {
            for scene in Scene::ALL {
                scope.spawn(move || {
                    for (w, h) in [(1920u32, 1080u32), (3840, 2160)] {
                        let background = backdrop::for_scene(scene.is_launcher(), w, h, None);
                        let audit_scene_result = audit_scene(scene, w, h, &background);
                        assert!(
                            audit_scene_result.pass(),
                            "{scene:?} {w}x{h} min {:.2} measured {} skipped {}\n{}",
                            audit_scene_result.min_ratio,
                            audit_scene_result.measured,
                            audit_scene_result.skipped,
                            describe(&audit_scene_result)
                        );
                    }
                });
            }
        });
    }

    #[test]
    fn in_game_scenes_meet_aa_over_a_white_frame() {
        let (w, h) = (1920u32, 1080u32);
        let white = Image::from_rgba(w, h, vec![255; (w * h * 4) as usize]).unwrap();
        for scene in [Scene::IngameQuicksheetHud, Scene::IngameCompactHud] {
            let audit_scene_result = audit_scene(scene, w, h, &white);
            assert!(
                audit_scene_result.pass(),
                "{scene:?} over white min {:.2}\n{}",
                audit_scene_result.min_ratio,
                describe(&audit_scene_result)
            );
        }
    }

    #[test]
    fn the_audit_catches_low_contrast_text() {
        let (w, h) = (640u32, 360u32);
        let grey =
            Image::from_rgba(w, h, [0x80u8, 0x80, 0x80, 0xFF].repeat((w * h) as usize)).unwrap();
        let mut contents = TextSystem::new();
        let mut packet = FramePacket::with_capacity();
        packet.reset(OutputSpec::new(w, h, 1), 1);
        packet.begin_slot(crate::primitives::SLOT_MIDDLE).unwrap();
        let mut glyphs = Vec::new();
        contents.layout(
            "Contrast",
            crate::text::Weight::Semibold,
            40.0,
            false,
            40.0,
            100.0,
            |g| glyphs.push(g),
        );
        for glyph in glyphs {
            let mut zeroed_result = bytemuck::Zeroable::zeroed();
            let quad: &mut crate::primitives::QuadInstance = &mut zeroed_result;
            quad.kind = Kind::Glyph as u8;
            quad.rect = [
                glyph.x as f32,
                glyph.y as f32,
                glyph.x as f32 + (glyph.uv[2] - glyph.uv[0]) as f32,
                glyph.y as f32 + (glyph.uv[3] - glyph.uv[1]) as f32,
            ];
            quad.uv = glyph.uv;
            quad.color[0] = crate::theme::Rgba::hex(0xA0A0A0).pack();
            quad.opacity = 255;
            packet.push_quad(zeroed_result).unwrap();
        }
        packet.finish();
        let atlas = contents.atlas().pixels();
        let with = render(&packet, &grey, atlas, ATLAS_SIZE, UiParams::default());
        let audit_result = audit(
            &packet,
            SLOT_ALL,
            &with,
            &grey,
            atlas,
            ATLAS_SIZE,
            WCAG_AA_TEXT,
        );
        assert!(audit_result.measured > 0);
        assert!(!audit_result.pass());
        assert!(audit_result.min_ratio < 2.0, "{}", audit_result.min_ratio);
    }
}
