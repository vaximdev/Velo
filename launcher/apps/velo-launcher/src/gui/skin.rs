//! The Velo look: palette, page grid and text helpers shared by every view.
//!
//! The logo is a single off-white on black, so the interface is too. Colour is
//! reserved for state (good, caution, fault) and never used as decoration.

use crate::gui::*;

pub(crate) const INK: Rgba = Rgba::hex(0xf7f7f7);
pub(crate) const MUTED: Rgba = Rgba::hex(0xa3a3aa);
pub(crate) const GROUND: Rgba = Rgba::hex(0x0b0b0c);
pub(crate) const SURFACE: Rgba = Rgba::hex(0x151517);
pub(crate) const LIFTED: Rgba = Rgba::hex(0x232327);
pub(crate) const WELL: Rgba = Rgba::hex(0x0e0e10);
pub(crate) const EDGE: Rgba = Rgba::hex(0x303036);
pub(crate) const GOOD: Rgba = Rgba::hex(0x7fd8a4);
pub(crate) const CAUTION: Rgba = Rgba::hex(0xf2b84b);
pub(crate) const FAULT: Rgba = Rgba::hex(0xff8078);
pub(crate) const FAULT_FILL: Rgba = Rgba::hex(0x3a1a19);

/// Design canvas. Everything below is in these units and scaled to the window.
pub(crate) const CANVAS: [f32; 2] = [1280., 800.];
pub(crate) const RAIL_W: f32 = 200.;
pub(crate) const RAIL_PAD: f32 = 26.;
pub(crate) const LEFT: f32 = 224.;
pub(crate) const WIDTH: f32 = 1032.;
pub(crate) const RIGHT: f32 = LEFT + WIDTH;
pub(crate) const GAP: f32 = 20.;
pub(crate) const MAIN_W: f32 = 648.;
pub(crate) const ASIDE_X: f32 = LEFT + MAIN_W + GAP;
pub(crate) const ASIDE_W: f32 = WIDTH - MAIN_W - GAP;
/// First line of content under a page title, and the last line a page may use.
pub(crate) const TOP: f32 = 88.;
pub(crate) const BOTTOM: f32 = 740.;

pub(crate) const CORNER: f32 = 8.;
pub(crate) const BODY: f32 = 16.5;

/// Nothing in the launcher is set smaller than `BODY`, so it stays readable from a sofa.
pub(crate) fn face(size: f32) -> TypeToken {
    let size = size.max(BODY);
    TypeToken {
        size,
        line: size * 1.43,
        semibold: true,
    }
}

pub(crate) fn write(
    painter: &mut Painter,
    this_text: &str,
    x: f32,
    baseline: f32,
    size: f32,
    ink: Rgba,
) {
    painter.text(this_text, x, baseline, face(size), ink, false);
}

/// Shortens `s` with an ellipsis until it fits in `room`.
pub(crate) fn clip(painter: &mut Painter, contents: &str, space_left: f32, size: f32) -> String {
    let token = face(size);
    let mut output: String = contents.chars().take(160).collect();
    if painter.measure(&output, token, false) <= space_left {
        return output;
    }
    while !output.is_empty() && painter.measure(&output, token, false) > space_left - size * 1.3 {
        output.pop();
    }
    output.truncate(output.trim_end().len());
    output.push('…');
    output
}

/// `write`, clipped to `room`.
pub(crate) fn line(
    painter: &mut Painter,
    contents: &str,
    x: f32,
    baseline: f32,
    space_left: f32,
    size: f32,
    ink: Rgba,
) {
    let clip_result = clip(painter, contents, space_left, size);
    write(painter, &clip_result, x, baseline, size, ink);
}

pub(crate) fn line_right(
    painter: &mut Painter,
    contents: &str,
    right: f32,
    baseline: f32,
    space_left: f32,
    ink: Rgba,
) {
    let clip_result = clip(painter, contents, space_left, BODY);
    painter.text_right(&clip_result, right, baseline, face(BODY), ink, false);
}

pub(crate) fn panel(painter: &mut Painter, this_rect: Rect) {
    painter.rect(this_rect, SURFACE.with_alpha(240), CORNER);
    painter.border(this_rect, EDGE, 1., CORNER, None);
}

pub(crate) fn rule(painter: &mut Painter, x: f32, y: f32, w: f32) {
    painter.rect(Rect::new(x, y, w, 1.), EDGE, 0.);
}

pub(crate) fn tag(painter: &mut Painter, contents: &str, right: f32, top: f32, ink: Rgba) -> f32 {
    let w = painter.measure(contents, face(BODY), false) + 20.;
    let this_rect = Rect::new(right - w, top, w, 26.);
    painter.rect(this_rect, ink.alpha(0.14), 5.);
    painter.text_center(
        contents,
        this_rect.x + w * 0.5,
        this_rect.y + 19.,
        face(BODY),
        ink,
    );
    w
}

/// Horizontal meter; `None` draws an indeterminate segment at `phase`.
pub(crate) fn meter(
    painter: &mut Painter,
    this_rect: Rect,
    filled: Option<f32>,
    phase: f32,
    ink: Rgba,
) {
    let round = this_rect.h * 0.5;
    painter.rect(this_rect, EDGE, round);
    let (displacement, w) = match filled {
        Some(this_filled) => {
            let clamp_result = this_filled.clamp(0., 1.);
            if clamp_result == 0. {
                return;
            }
            (0., (this_rect.w * clamp_result).max(this_rect.h))
        }
        None => (this_rect.w * 0.75 * phase, this_rect.w * 0.25),
    };
    painter.rect(
        Rect::new(this_rect.x + displacement, this_rect.y, w, this_rect.h),
        ink,
        round,
    );
}

pub(crate) fn scrollbar(
    painter: &mut Painter,
    x: f32,
    top: f32,
    resource_view: f32,
    location: f32,
    maximum: f32,
) {
    if maximum <= 0. {
        return;
    }
    let bar = (resource_view * resource_view / (resource_view + maximum)).max(24.);
    let y = top + (resource_view - bar) * (location / maximum).clamp(0., 1.);
    painter.rect(Rect::new(x, y, 4., bar), EDGE, 2.);
}

pub(crate) fn leaf_name(file_path: &Path) -> String {
    file_path
        .file_name()
        .map(|item| item.to_string_lossy().into_owned())
        .unwrap_or_default()
}
