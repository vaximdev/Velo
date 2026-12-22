//! How the performance panels look, from the settings menu (live) or the
//! start (`VELO_PANEL_*`, set by `velo run` from the menu's file): the corner
//! the small and medium panels sit in, how dark the shade behind the panels
//! is, and which of their parts show.

use std::env;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

/// A part of the panels that can be hidden.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The frame time and the 1 % low after the rate (small).
    SmallDetail = 0,
}

/// Each part's start variable and key in the menu's file.
pub const PARTS: [(Part, &str); 1] = [(Part::SmallDetail, "panel_small_detail")];

const UNREAD: u32 = u32::MAX;
/// The hidden parts, a bit each ([`UNREAD`] until the start was read).
static HIDDEN: AtomicU32 = AtomicU32::new(UNREAD);
/// The corner: bit 0 the right side, bit 1 the bottom (`u8::MAX` unread).
static CORNER: AtomicU8 = AtomicU8::new(u8::MAX);
/// The shade's strength in percent (`u8::MAX` unread).
static OPACITY: AtomicU8 = AtomicU8::new(u8::MAX);
/// The background's colour, an index into [`COLOURS`] (`u8::MAX` unread).
static COLOUR: AtomicU8 = AtomicU8::new(u8::MAX);

/// The background's colours by their keys in the menu's file, black first (the default); each at
/// its corners (top left, top right, bottom left, bottom right): a little lighter at the top right.
pub const COLOURS: [(&str, [[f32; 3]; 4]); 10] = [
    (
        "black",
        [
            [0.0, 0.0, 0.0],
            [22.0, 22.0, 26.0],
            [0.0, 0.0, 0.0],
            [8.0, 8.0, 10.0],
        ],
    ),
    (
        "plum",
        [
            [90.0, 46.0, 99.0],
            [146.0, 77.0, 138.0],
            [69.0, 36.0, 86.0],
            [91.0, 37.0, 101.0],
        ],
    ),
    (
        "graphite",
        [
            [38.0, 40.0, 44.0],
            [62.0, 65.0, 70.0],
            [30.0, 32.0, 35.0],
            [44.0, 46.0, 50.0],
        ],
    ),
    (
        "navy",
        [
            [14.0, 24.0, 58.0],
            [32.0, 52.0, 104.0],
            [10.0, 18.0, 44.0],
            [18.0, 30.0, 70.0],
        ],
    ),
    (
        "petrol",
        [
            [8.0, 50.0, 60.0],
            [18.0, 88.0, 100.0],
            [6.0, 38.0, 46.0],
            [10.0, 58.0, 68.0],
        ],
    ),
    (
        "forest",
        [
            [16.0, 52.0, 30.0],
            [34.0, 90.0, 52.0],
            [12.0, 40.0, 22.0],
            [20.0, 58.0, 34.0],
        ],
    ),
    (
        "wine",
        [
            [76.0, 14.0, 30.0],
            [124.0, 30.0, 52.0],
            [58.0, 10.0, 22.0],
            [86.0, 18.0, 34.0],
        ],
    ),
    (
        "violet",
        [
            [52.0, 26.0, 96.0],
            [90.0, 52.0, 150.0],
            [40.0, 18.0, 76.0],
            [60.0, 30.0, 106.0],
        ],
    ),
    (
        "brown",
        [
            [64.0, 40.0, 22.0],
            [104.0, 70.0, 42.0],
            [50.0, 30.0, 16.0],
            [72.0, 46.0, 26.0],
        ],
    ),
    (
        "midnight",
        [
            [10.0, 12.0, 30.0],
            [26.0, 30.0, 64.0],
            [6.0, 8.0, 22.0],
            [14.0, 16.0, 38.0],
        ],
    ),
];

/// The background's colour at its corners.
pub fn background() -> [[f32; 3]; 4] {
    let mut load_result = COLOUR.load(Ordering::Relaxed);
    if load_result == u8::MAX {
        let desired = var("panel_color").unwrap_or_default();
        load_result = COLOURS
            .iter()
            .position(|colour| colour.0 == desired.trim())
            .unwrap_or(0) as u8;
        COLOUR.store(load_result, Ordering::Relaxed);
    }
    COLOURS[usize::from(load_result).min(COLOURS.len() - 1)].1
}

fn var(lookup_key: &str) -> Option<String> {
    env::var(format!("VELO_{}", lookup_key.to_ascii_uppercase()))
        .ok()
        .filter(|item| !item.trim().is_empty())
}

/// Corner or top-edge anchor for performance HUD panels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft = 0,
    TopRight = 1,
    BottomLeft = 2,
    BottomRight = 3,
    TopCenter = 4,
}

impl Corner {
    fn from_code(code: u8) -> Self {
        match code {
            0 => Self::TopLeft,
            1 => Self::TopRight,
            2 => Self::BottomLeft,
            3 => Self::BottomRight,
            4 => Self::TopCenter,
            _ => Self::TopRight,
        }
    }
}

fn corner_of(value: &str) -> u8 {
    match value.trim().to_ascii_lowercase().as_str() {
        "top-left" | "top_left" | "left" => Corner::TopLeft as u8,
        "bottom-left" | "bottom_left" => Corner::BottomLeft as u8,
        "bottom-right" | "bottom_right" => Corner::BottomRight as u8,
        "top-center" | "top_center" | "center" => Corner::TopCenter as u8,
        "top-right" | "top_right" | "right" | "" | "default" => Corner::TopRight as u8,
        _ => Corner::TopRight as u8,
    }
}

fn opacity_of(value: &str) -> u8 {
    value
        .trim()
        .parse::<u32>()
        .map_or(50, |this_value| this_value.min(100) as u8)
}

fn off(value: &str) -> bool {
    matches!(value.trim(), "0" | "off" | "false")
}

fn hidden() -> u32 {
    let load_result = HIDDEN.load(Ordering::Acquire);
    if load_result != UNREAD {
        return load_result;
    }
    let read = PARTS.iter().fold(0, |accumulated, (piece, lookup_key)| {
        match var(lookup_key) {
            Some(v) if off(&v) => accumulated | 1 << *piece as u32,
            _ => accumulated,
        }
    });
    let _ = HIDDEN.compare_exchange(UNREAD, read, Ordering::AcqRel, Ordering::Acquire);
    HIDDEN.load(Ordering::Acquire)
}

/// Whether `part` shows.
pub fn shows(piece: Part) -> bool {
    hidden() & 1 << piece as u32 == 0
}

/// The active anchor corner (defaults to top-right so gameplay minimap/tips stay clear).
pub fn corner() -> Corner {
    let mut load_result = CORNER.load(Ordering::Relaxed);
    if load_result == u8::MAX {
        load_result = corner_of(&var("panel_corner").unwrap_or_default());
        CORNER.store(load_result, Ordering::Relaxed);
    }
    Corner::from_code(load_result)
}

/// The corner: whether it is on the right, and whether at the bottom.
pub fn sides() -> (bool, bool) {
    match corner() {
        Corner::TopRight => (true, false),
        Corner::BottomLeft => (false, true),
        Corner::BottomRight => (true, true),
        Corner::TopLeft | Corner::TopCenter => (false, false),
    }
}

/// The shade's strength behind the panels, 0 to 1.
pub fn opacity() -> f32 {
    let mut load_result = OPACITY.load(Ordering::Relaxed);
    if load_result == u8::MAX {
        load_result = var("panel_opacity").map_or(50, |value| opacity_of(&value));
        OPACITY.store(load_result, Ordering::Relaxed);
    }
    f32::from(load_result) / 100.0
}

/// The panels' size and their letters' size, in percent (`u8::MAX` unread).
static SCALE: AtomicU8 = AtomicU8::new(u8::MAX);

fn percent(atomic_u8: &AtomicU8, lookup_key: &str) -> f32 {
    let mut load_result = atomic_u8.load(Ordering::Relaxed);
    if load_result == u8::MAX {
        load_result = var(lookup_key)
            .and_then(|value| value.trim().parse::<u32>().ok())
            .map_or(100, |value| value.clamp(50, 200) as u8);
        atomic_u8.store(load_result, Ordering::Relaxed);
    }
    f32::from(load_result) / 100.0
}

/// How much larger (or smaller) the panels are drawn than their own size.
pub fn scale() -> f32 {
    percent(&SCALE, "panel_scale")
}

/// Sets an option of the panels by its key in the menu's file, at once.
/// False if the key is not one of theirs.
pub fn set(lookup_key: &str, value: &str) -> bool {
    match lookup_key {
        "panel_corner" => CORNER.store(corner_of(value), Ordering::Relaxed),
        "panel_opacity" => OPACITY.store(opacity_of(value), Ordering::Relaxed),
        "panel_scale" => SCALE.store(
            value
                .trim()
                .parse::<u32>()
                .map_or(100, |this_value| this_value.clamp(50, 200)) as u8,
            Ordering::Relaxed,
        ),
        "panel_color" => COLOUR.store(
            COLOURS
                .iter()
                .position(|colour| colour.0 == value.trim())
                .unwrap_or(0) as u8,
            Ordering::Relaxed,
        ),
        _ => {
            let Some(&(piece, _)) = PARTS.iter().find(|(_, k)| *k == lookup_key) else {
                return false;
            };
            let bit = 1 << piece as u32;
            let current_time = hidden();
            let _ = HIDDEN.compare_exchange(
                current_time,
                if off(value) {
                    current_time | bit
                } else {
                    current_time & !bit
                },
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }
    true
}

pub(crate) fn place_in(
    corner: Corner,
    (w, h): (u32, u32),
    (width, height): (u32, u32),
    margin: u32,
) -> (u32, u32) {
    let (room_x, room_y) = (width.saturating_sub(w), height.saturating_sub(h));
    match corner {
        Corner::TopLeft => (margin.min(room_x), margin.min(room_y)),
        Corner::TopRight => (room_x.saturating_sub(margin), margin.min(room_y)),
        Corner::TopCenter => (room_x / 2, margin.min(room_y)),
        Corner::BottomLeft => (margin.min(room_x), room_y.saturating_sub(margin)),
        Corner::BottomRight => (room_x.saturating_sub(margin), room_y.saturating_sub(margin)),
    }
}

/// Where a box `(w, h)` goes in an output `(width, height)`: in the corner,
/// `margin` from its edges (at the edge where it does not fit).
pub(crate) fn place((w, h): (u32, u32), (width, height): (u32, u32), margin: u32) -> (u32, u32) {
    place_in(corner(), (w, h), (width, height), margin)
}

#[cfg(test)]
mod tests {
    use super::{Corner, corner_of, place_in};

    #[test]
    fn unset_corner_defaults_to_top_right_and_supports_top_center() {
        for raw_value in [
            "",
            " ",
            "default",
            "top-right",
            "top_right",
            "right",
            "bogus",
        ] {
            assert_eq!(
                Corner::from_code(corner_of(raw_value)),
                Corner::TopRight,
                "{raw_value:?}"
            );
        }
        for raw_value in ["top-center", "top_center", "TOP-CENTER", "center"] {
            assert_eq!(
                Corner::from_code(corner_of(raw_value)),
                Corner::TopCenter,
                "{raw_value:?}"
            );
        }
        assert_eq!(Corner::from_code(corner_of("top-left")), Corner::TopLeft);
        assert_eq!(
            Corner::from_code(corner_of("bottom-left")),
            Corner::BottomLeft
        );
        assert_eq!(
            Corner::from_code(corner_of("bottom-right")),
            Corner::BottomRight
        );
    }

    #[test]
    fn place_in_positions_all_five_anchors_cleanly() {
        assert_eq!(
            place_in(Corner::TopLeft, (200, 40), (1920, 1080), 16),
            (16, 16)
        );
        assert_eq!(
            place_in(Corner::TopCenter, (200, 40), (1920, 1080), 16),
            (860, 16)
        );
        assert_eq!(
            place_in(Corner::TopRight, (200, 40), (1920, 1080), 16),
            (1704, 16)
        );
        assert_eq!(
            place_in(Corner::BottomLeft, (200, 40), (1920, 1080), 16),
            (16, 1024)
        );
        assert_eq!(
            place_in(Corner::BottomRight, (200, 40), (1920, 1080), 16),
            (1704, 1024)
        );
    }
}
