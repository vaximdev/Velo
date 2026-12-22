//! Steam controller glyphs redrawn in the title's existing icon shapes.

use velo_core::pad::PadControl;
use velo_formats::gfx::Contour;

use super::playstation::{self, Redraw, Twips, circle, ring, rounded_box};
use super::{Glyph, Refusal};

pub(super) const FACE: [u8; 4] = [28, 32, 39, 255];
pub(super) const INK: [u8; 4] = [239, 244, 250, 255];

fn icon(controls: &'static [PadControl]) -> Option<Redraw> {
    use PadControl as C;
    Some(match controls {
        [C::A] => Redraw::SteamFace('A'),
        [C::B] => Redraw::SteamFace('B'),
        [C::X] => Redraw::SteamFace('X'),
        [C::Y] => Redraw::SteamFace('Y'),
        [C::View] => Redraw::SteamSystem { menu: false },
        [C::Menu] => Redraw::SteamSystem { menu: true },
        _ => playstation::redraw(controls)?,
    })
}

pub(super) fn face_ring(center: Twips, radius: f64) -> Vec<Contour<Twips>> {
    ring(
        circle(center, radius * 0.89, true),
        &circle(center, radius * 0.78, true),
    )
}

pub(super) fn system_icon(
    [x, y]: Twips,
    width: f64,
    menu: bool,
) -> (Contour<Twips>, Vec<Contour<Twips>>) {
    let face = rounded_box([x, y], [width * 0.5, width * 0.34], width * 0.13);
    let lines = if menu {
        [-0.14, 0.0, 0.14]
            .map(|displacement| {
                rounded_box(
                    [x, y + displacement * width],
                    [width * 0.24, width * 0.033],
                    width * 0.025,
                )
            })
            .to_vec()
    } else {
        // Two view panes, offset so both stay legible at the title's smallest icon size.
        let mut outlines = Vec::with_capacity(4);
        for [dx, dy] in [[-0.14, 0.07], [0.14, -0.07]] {
            let center = [x + dx * width, y + dy * width];
            let outline = rounded_box(center, [width * 0.125, width * 0.12], width * 0.026);
            let hole = rounded_box(center, [width * 0.077, width * 0.072], width * 0.013);
            outlines.extend(ring(outline, &hole));
        }
        outlines
    };
    (face, lines)
}

pub(super) fn steam(
    movie: &[u8],
    glyph: &dyn Fn(char) -> Option<Glyph>,
) -> Result<Vec<u8>, Refusal> {
    playstation::controller_movie(movie, glyph, "ABXYLR123", icon)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompts::{Style, read_icons};

    #[test]
    fn steam_rewrites_the_title_vectors_and_can_be_exported_for_live_switching() {
        let initial = playstation::tests::title_like();
        let steam = Style::Steam
            .redraw(&initial, &playstation::tests::square)
            .unwrap();
        let original_icons = read_icons(&initial).unwrap();
        let steam_icons = read_icons(&steam).unwrap();
        for &(number, ref shapes) in &original_icons.icons {
            if icon(crate::prompts::controls(number).unwrap_or(&[])).is_some() {
                let back = shapes[0];
                let front = *shapes.last().unwrap();
                assert!(
                    original_icons.movie.shape_look(back) != steam_icons.movie.shape_look(back)
                        || original_icons.movie.shape_look(front)
                            != steam_icons.movie.shape_look(front),
                    "icon {number} still has its stock shapes",
                );
            }
        }
        let (alive, exported) = crate::prompts::with_alternates(
            &initial,
            &[(None, &initial), (Some(Style::Steam), &steam)],
        )
        .unwrap();
        assert!(
            alive
                .windows(b"platform_steam".len())
                .any(|raw_bytes| raw_bytes == b"platform_steam")
        );
        assert!(
            exported
                .iter()
                .any(|look| look.style == Some(Style::Steam) && look.numbers != 0)
        );
    }
}
