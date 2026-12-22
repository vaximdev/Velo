//! The small performance panel: one line in the style of the others, the frame rate (and with frame
//! generation the rate shown), then unless hidden the frame time and the 1 % low.

use super::super::panels::{self, Part};
use super::canvas::FIGURES;
use super::canvas::{Align, Canvas};
use super::paint::{O_CYAN, O_LABEL, O_WHITE, Snapshot};

/// The reference's height: layouts are drawn for a screen of this many pixels and scaled to the
/// screen's own.
const REF_H: f32 = 941.0;

/// Reference units to pixels for a screen `height` high.
pub(super) fn scale(height: u32) -> f32 {
    (height as f32 / REF_H).max(0.5)
}

/// The small panel: one line in the medium panel's style, the frame rate (and with frame
/// generation the rate shown), then unless hidden the frame time and the 1 % low.
#[inline(never)]
pub(super) fn paint(snapshot: &Snapshot, height: u32) -> Canvas {
    let k = scale(height) * panels::scale();
    let mut pieces: Vec<(String, i32, [u8; 3])> = vec![
        (format!("{:.0}", snapshot.fps), 600, O_WHITE),
        ("FPS".into(), 400, O_LABEL),
    ];
    if snapshot.generation.0 > 1 {
        pieces.push(("FG".into(), 400, O_LABEL));
        pieces.push((format!("{:.0}", snapshot.screen_fps), 600, O_CYAN));
    }
    if panels::shows(Part::SmallDetail) {
        pieces.push((format!("{:.1}", snapshot.frame_ms), 600, O_WHITE));
        pieces.push(("ms".into(), 400, O_LABEL));
        if snapshot.counted {
            pieces.push(("1%".into(), 400, O_LABEL));
            pieces.push((format!("{:.0}", snapshot.low1_fps), 600, O_WHITE));
        }
    }
    let size = 18.0;
    let padding = 14.0;
    let gaps: Vec<f32> = pieces
        .iter()
        .enumerate()
        .map(|(index, piece)| {
            if index == 0 {
                0.0
            } else if piece.1 == 600
                && pieces[index - 1].1 == 400
                && pieces[index - 1].0 != "FG"
                && pieces[index - 1].0 != "1%"
            {
                14.0
            } else {
                6.0
            }
        })
        .collect();
    // Drawn on a wide picture first, then cut to what it took: the same room at both ends.
    let h = ((16.0 + 18.0) * k).ceil() as u32;
    let mut this_canvas = Canvas::new((1400.0 * k).ceil() as u32, h);
    this_canvas.k = k;
    let mut x = padding;
    for (index, (t, weight, colour)) in pieces.iter().enumerate() {
        x += gaps[index];
        // (Each text's middle on the box's: the figures are drawn larger than the size asked,
        // `canvas::FIGURES`, and Bahnschrift sits a little lower in its cell.)
        let (drawn, lift) = if *weight >= 600 {
            (size * FIGURES, 1.5)
        } else {
            (size, 0.0)
        };
        let mid = (8.0 + 9.0) - lift;
        x += this_canvas.text(
            x * k,
            (mid - drawn * 0.62) * k,
            size * k,
            *weight,
            *colour,
            1.0,
            Align::Left,
            t,
        ) / k;
    }
    let w = (((x + padding) * k).ceil() as u32).min(this_canvas.w);
    let mut output = Canvas::new(w, h);
    output.k = k;
    for table_row in 0..h {
        let origin = (table_row * this_canvas.w * 4) as usize;
        let destination = (table_row * w * 4) as usize;
        output.px[destination..destination + (w * 4) as usize]
            .copy_from_slice(&this_canvas.px[origin..origin + (w * 4) as usize]);
    }
    output
}
