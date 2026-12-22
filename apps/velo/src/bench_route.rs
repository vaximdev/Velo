//! Deterministic scripted camera flight (`VELO_BENCH_ROUTE=<path>`).
//!
//! Clean-room port of Frontier's `bench.rs` wired into our built-in `PLAYER_PED_ID` detour
//! (`crate::spawn_spot`). Zero overhead when `VELO_BENCH_ROUTE` is unset (`OnceLock` + `AtomicBool`
//! fast path), and explicitly excluded from `velo_gpu::overlay::ingame::bench_mode()` so live F10,
//! `pipeline_env`, and QA tooling remain active.
//!
//! Supported route file directives (`#` starts a comment):
//! - `route <name>`                             optional route label
//! - `start <sec>`                              optional post-fade delay before zone 0 (default 0)
//! - `settle <sec>`                             default settle time at top level, or per-zone override
//! - `hold <sec>`                               alias for per-zone `settle`
//! - `fov <deg>`                                camera vertical FOV in degrees (default 50)
//! - `fixed_dt <sec>`                           optional deterministic step: frame n -> t = n * fixed_dt
//! - `zone <name> [<duration_sec>]`             starts a zone (duration defaults to last point's t_sec)
//! - `clock <h>`                                sets zone clock at t=0 (m=0, s=0; integral floats like `12.0` accepted)
//! - `clock <at_sec> <h>`                       scheduled zone clock change (m=0, s=0)
//! - `clock <h> <m> <s>`                        sets zone clock at t=0
//! - `clock <at_sec> <h> <m> <s>`               scheduled zone clock change
//! - `weather <name_or_hash>`                   sets zone weather at t=0 (JOAAT name or u32/0x hash)
//! - `weather <at_sec> <name_or_hash>`          scheduled zone weather change
//! - `point <t_sec> <x> <y> <z> <pitch> <yaw>`  camera keyframe (`p` shorthand alias also accepted)

use crate::hooks;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use velo_gpu::qa_remote;

use crate::spawn_spot::{
    Native, PLAYER_PED_ID, call_native, float_bits, from_vector, vector_cells,
};

// Verified GTA VI Series X 1.0.2.1 script native handlers (cross-checked against
// `natives-1794606036.json` and `larp-frontier/docs/title-interfaces.md`).
const IS_SCREEN_FADED_IN: Native = Native {
    rva: 0x3CD48C0,
    cells: 0,
};
const CREATE_CAMERA_WITH_PARAMS: Native = Native {
    rva: 0x3CCFEE0,
    cells: 8,
};
const SET_CAM_ACTIVE: Native = Native {
    rva: 0x3CD64A0,
    cells: 2,
};
const SET_CAM_COORD: Native = Native {
    rva: 0x3CD6540,
    cells: 4,
};
const SET_CAM_ROT: Native = Native {
    rva: 0x3CD67E0,
    cells: 5,
};
const RENDER_SCRIPT_CAMS: Native = Native {
    rva: 0x3CD5EE0,
    cells: 6,
};
const DESTROY_CAM: Native = Native {
    rva: 0x3CD00E0,
    cells: 2,
};
const SET_FOCUS_POS_AND_VEL: Native = Native {
    rva: 0x446A220,
    cells: 4,
};
const CLEAR_FOCUS: Native = Native {
    rva: 0x445C750,
    cells: 0,
};
const FREEZE_ENTITY_POSITION: Native = Native {
    rva: 0x3C08A00,
    cells: 3,
};
const SET_CLOCK_TIME: Native = Native {
    rva: 0x3CD69A0,
    cells: 4,
};
const SET_WEATHER_TYPE: Native = Native {
    rva: 0x3E920D0,
    cells: 7,
};
const GET_FINAL_RENDERED_CAM_COORD: Native = Native {
    rva: 0x3CD2F10,
    cells: 0,
};
const GET_FRAME_COUNT: Native = Native {
    rva: 0x3E85700,
    cells: 0,
};
const GET_ID_OF_THIS_THREAD: Native = Native {
    rva: 0x4468FF0,
    cells: 0,
};
const DOES_CAM_EXIST: Native = Native {
    rva: 0x3CD0250,
    cells: 1,
};
const IS_CAM_ACTIVE: Native = Native {
    rva: 0x3CD3AE0,
    cells: 1,
};
const IS_CAM_RENDERING: Native = Native {
    rva: 0x3CD3BA0,
    cells: 1,
};
const GET_CAM_ROT: Native = Native {
    rva: 0x3CD0CA0,
    cells: 2,
};
const ROT_ORDER_YAW_PITCH_ROLL: u64 = 2;

const MAX_ABS_PITCH_DEG: f32 = 80.0;
const MAX_ABS_ROLL_DEG: f32 = 45.0;
const MAX_VIEW_ERR_DEG: f32 = 20.0;
const ROT_FAIL_TICKS: u32 = 3;
const ROT_FAIL_SEC: f32 = 0.25;
const ROT_LOG_EVERY_SEC: f32 = 1.0;
const CADENCE_PERIOD_EMA: f32 = 0.05;
const CADENCE_WALL_PULL: f32 = 0.1;
const MAX_FRAME_GAP: u32 = 1000;

const ELECTION_WINDOW_FRAMES: u32 = 60;
const ELECTION_SILENCE_FRAMES: u32 = 90;
const ELECTION_TIMEOUT: Duration = Duration::from_secs(30);
const TAKEOVER_OK_M: f32 = 25.0;
const TAKEOVER_FAIL_M: f32 = 50.0;
const TAKEOVER_FAIL_SEC: f32 = 2.0;
const TAKEOVER_SETTLE_GRACE_SEC: f32 = 5.0;
const REASSERT_EVERY_SEC: f32 = 0.25;
const MAX_CAM_RECREATES: u32 = 3;

/// JOAAT hash for `"DEFAULT_SCRIPTED_CAMERA"`.
const SCRIPTED_CAMERA: u64 = 0x0192_86A9;

/// Adherence distance thresholds (meters): <= `PERFECT_ERR_M` scores 1000/1000,
/// linearly decaying to 0/1000 at `PERFECT_ERR_M + ZERO_SPAN_M`.
const ADHERENCE_PERFECT_ERR_M: f32 = 0.25;
const ADHERENCE_ZERO_SPAN_M: f32 = 5.0;

#[derive(Clone, Debug, PartialEq)]
pub struct ClockEvent {
    pub at_sec: f32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WeatherEvent {
    pub at_sec: f32,
    pub hash: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Zone {
    pub name: String,
    pub seconds: f32,
    pub settle: Option<f32>,
    pub clock: Vec<ClockEvent>,
    pub weather: Vec<WeatherEvent>,
    /// `[t_sec, x, y, z, pitch_deg, yaw_deg]`
    pub points: Vec<[f32; 6]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub name: String,
    pub start: f32,
    pub settle: f32,
    pub fov: f32,
    pub fixed_dt: Option<f32>,
    pub zones: Vec<Zone>,
}

/// Jenkins one-at-a-time (JOAAT) case-insensitive ASCII hash used by RAGE weather names.
pub fn joaat_lower(name: &str) -> u32 {
    let mut h = 0u32;
    for byte in name.bytes() {
        h = h.wrapping_add(u32::from(byte.to_ascii_lowercase()));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h = h.wrapping_add(h << 15);
    h
}

/// Parses a weather token as decimal `u32`, `0x` hex `u32`, or JOAAT weather name.
pub fn parse_weather_hash(token: &str) -> Result<u32, String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err(String::from("empty weather token"));
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return u32::from_str_radix(hex, 16)
            .map_err(|_| format!("invalid hex weather hash: {trimmed}"));
    }
    if let Ok(number) = trimmed.parse::<u32>() {
        return Ok(number);
    }
    Ok(joaat_lower(trimmed))
}

/// Parses a route text file into a validated [`Route`].
pub fn parse_route(contents: &str) -> Result<Route, String> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut route = Route {
        name: String::from("route"),
        start: 0.0,
        settle: 3.0,
        fov: 50.0,
        fixed_dt: None,
        zones: Vec::new(),
    };
    let mut explicit_durations: Vec<Option<f32>> = Vec::new();

    for (line_index, raw_line) in contents.lines().enumerate() {
        let text_line = raw_line.split('#').next().unwrap_or("").trim();
        if text_line.is_empty() {
            continue;
        }
        let mut data_words = text_line.split_whitespace();
        let Some(lookup_key) = data_words.next() else {
            continue;
        };
        let texts: Vec<&str> = data_words.collect();
        let bad = || format!("line {}: {text_line}", line_index + 1);
        let parse_f32 = |number: usize| -> Result<f32, String> {
            texts
                .get(number)
                .and_then(|text| text.parse::<f32>().ok())
                .filter(|item| item.is_finite())
                .ok_or_else(bad)
        };
        let parse_u32 = |number: usize| -> Result<u32, String> {
            let tok = texts.get(number).ok_or_else(bad)?;
            if let Ok(n) = tok.parse::<u32>() {
                return Ok(n);
            }
            let ok_or_else_result = tok
                .parse::<f64>()
                .ok()
                .filter(|item| {
                    item.is_finite()
                        && *item >= 0.0
                        && *item <= f64::from(u32::MAX)
                        && item.fract() == 0.0
                })
                .ok_or_else(bad)?;
            Ok(ok_or_else_result as u32)
        };

        match lookup_key {
            "route" => {
                if texts.is_empty() {
                    return Err(bad());
                }
                route.name = texts.join(" ");
            }
            "start" => route.start = parse_f32(0)?.clamp(0.0, 600.0),
            "fov" => route.fov = parse_f32(0)?.clamp(10.0, 120.0),
            "fixed_dt" => {
                let dt = parse_f32(0)?;
                if !(dt > 0.0 && dt <= 1.0) {
                    return Err(bad());
                }
                route.fixed_dt = Some(dt);
            }
            "settle" => {
                let sec = parse_f32(0)?.clamp(0.0, 600.0);
                if let Some(zone) = route.zones.last_mut() {
                    zone.settle = Some(sec);
                } else {
                    route.settle = sec;
                }
            }
            "hold" => {
                let zone = route.zones.last_mut().ok_or_else(bad)?;
                zone.settle = Some(parse_f32(0)?.clamp(0.0, 600.0));
            }
            "zone" => {
                let name = texts.first().ok_or_else(bad)?.to_string();
                let explicit = if texts.len() >= 2 {
                    let this_f32 = parse_f32(1)?;
                    if !(this_f32 > 0.0 && this_f32 <= 3600.0) {
                        return Err(bad());
                    }
                    Some(this_f32)
                } else {
                    None
                };
                route.zones.push(Zone {
                    name,
                    seconds: explicit.unwrap_or(0.0),
                    settle: None,
                    clock: Vec::new(),
                    weather: Vec::new(),
                    points: Vec::new(),
                });
                explicit_durations.push(explicit);
            }
            "clock" => {
                let zone = route.zones.last_mut().ok_or_else(bad)?;
                let ev = match texts.len() {
                    // `clock <h>`
                    1 => ClockEvent {
                        at_sec: 0.0,
                        hour: parse_u32(0)?.min(23),
                        minute: 0,
                        second: 0,
                    },
                    // `clock <at_sec> <h>` (Frontier format)
                    2 => ClockEvent {
                        at_sec: parse_f32(0)?.max(0.0),
                        hour: parse_u32(1)?.min(23),
                        minute: 0,
                        second: 0,
                    },
                    // `clock <h> <m> <s>` (clean format)
                    3 => ClockEvent {
                        at_sec: 0.0,
                        hour: parse_u32(0)?.min(23),
                        minute: parse_u32(1)?.min(59),
                        second: parse_u32(2)?.min(59),
                    },
                    // `clock <at_sec> <h> <m> <s>`
                    4 => ClockEvent {
                        at_sec: parse_f32(0)?.max(0.0),
                        hour: parse_u32(1)?.min(23),
                        minute: parse_u32(2)?.min(59),
                        second: parse_u32(3)?.min(59),
                    },
                    _ => return Err(bad()),
                };
                zone.clock.push(ev);
            }
            "weather" => {
                let zone = route.zones.last_mut().ok_or_else(bad)?;
                let ev = match texts.len() {
                    // `weather <name_or_hash>`
                    1 => WeatherEvent {
                        at_sec: 0.0,
                        hash: parse_weather_hash(texts[0]).map_err(|_| bad())?,
                    },
                    // `weather <at_sec> <name_or_hash>`
                    2 => WeatherEvent {
                        at_sec: parse_f32(0)?.max(0.0),
                        hash: parse_weather_hash(texts[1]).map_err(|_| bad())?,
                    },
                    _ => return Err(bad()),
                };
                zone.weather.push(ev);
            }
            "point" | "p" => {
                let zone = route.zones.last_mut().ok_or_else(bad)?;
                if texts.len() != 6 {
                    return Err(bad());
                }
                zone.points.push([
                    parse_f32(0)?,
                    parse_f32(1)?,
                    parse_f32(2)?,
                    parse_f32(3)?,
                    parse_f32(4)?,
                    parse_f32(5)?,
                ]);
            }
            _ => return Err(bad()),
        }
    }

    if route.zones.is_empty() {
        return Err(String::from("route has no zones"));
    }
    for (z, explicit) in route.zones.iter_mut().zip(explicit_durations) {
        if z.points.len() < 2 || z.points.windows(2).any(|pair| pair[1][0] < pair[0][0]) {
            return Err(format!(
                "zone {}: needs at least 2 points in non-decreasing t_sec order",
                z.name
            ));
        }
        if explicit.is_none() {
            let last_t = z.points.last().map_or(0.0, |this_point| this_point[0]);
            if !(last_t > 0.0 && last_t <= 3600.0) {
                return Err(format!(
                    "zone {}: last point t_sec ({last_t}) must be in (0, 3600]",
                    z.name
                ));
            }
            z.seconds = last_t;
        }
        z.clock.sort_by(|a, b| a.at_sec.total_cmp(&b.at_sec));
        z.weather.sort_by(|a, b| a.at_sec.total_cmp(&b.at_sec));
    }
    Ok(route)
}

/// Shortest-arc signed angular delta in `[-180, 180]` degrees from `from_deg` to `to_deg`.
pub fn shortest_arc_deg(from_deg: f32, to_deg: f32) -> f32 {
    (to_deg - from_deg + 540.0).rem_euclid(360.0) - 180.0
}

pub fn wrap_deg(deg: f32) -> f32 {
    (deg + 180.0).rem_euclid(360.0) - 180.0
}

pub fn rot_cells(pitch_deg: f32, yaw_deg: f32) -> [u64; 2] {
    vector_cells([pitch_deg.to_radians(), 0.0, yaw_deg.to_radians()])
}

pub fn rot_deg_from_cells(cells: [u64; 4]) -> [f32; 3] {
    from_vector(cells).map(f32::to_degrees)
}

const PITCH: usize = 4;
const YAW: usize = 5;

fn unwrapped_angle(points: &[[f32; 6]], column: usize, index: usize) -> f32 {
    if column != YAW {
        return points[index][column];
    }
    points[1..=index]
        .iter()
        .zip(points)
        .fold(points[0][YAW], |accumulated, (right, left)| {
            accumulated + shortest_arc_deg(left[YAW], right[YAW])
        })
}

fn monotone_slope(points: &[[f32; 6]], column: usize, number: usize) -> f32 {
    if number == 0 || number + 1 >= points.len() {
        return 0.0;
    }
    let (h0, h1) = (
        points[number][0] - points[number - 1][0],
        points[number + 1][0] - points[number][0],
    );
    if h0 <= 0.0 || h1 <= 0.0 {
        return 0.0;
    }
    let y = |i| unwrapped_angle(points, column, i);
    let (d0, d1) = (
        (y(number) - y(number - 1)) / h0,
        (y(number + 1) - y(number)) / h1,
    );
    if d0 * d1 <= 0.0 {
        return 0.0;
    }
    let (w0, w1) = (2.0 * h1 + h0, h1 + 2.0 * h0);
    (w0 + w1) / (w0 / d0 + w1 / d1)
}

fn eased_angle(points: &[[f32; 6]], column: usize, number: usize, amount: f32) -> f32 {
    let (left, right) = (
        unwrapped_angle(points, column, number - 1),
        unwrapped_angle(points, column, number),
    );
    let h = points[number][0] - points[number - 1][0];
    let (m0, m1) = (
        monotone_slope(points, column, number - 1) * h,
        monotone_slope(points, column, number) * h,
    );
    let (k2, k3) = (amount * amount, amount * amount * amount);
    (2.0 * k3 - 3.0 * k2 + 1.0) * left
        + (k3 - 2.0 * k2 + amount) * m0
        + (3.0 * k2 - 2.0 * k3) * right
        + (k3 - k2) * m1
}

pub fn sample_path(points: &[[f32; 6]], amount: f32) -> ([f32; 3], f32, f32) {
    let clamp_result = points
        .partition_point(|p| p[0] <= amount)
        .clamp(1, points.len() - 1);
    let (left, right) = (&points[clamp_result - 1], &points[clamp_result]);
    let span = right[0] - left[0];
    let k = if span > 0.0 {
        ((amount - left[0]) / span).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let lerp = |index: usize| left[index] + (right[index] - left[index]) * k;
    let pitch = eased_angle(points, PITCH, clamp_result, k);
    let yaw = wrap_deg(eased_angle(points, YAW, clamp_result, k));
    ([lerp(1), lerp(2), lerp(3)], pitch, yaw)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CadenceClock {
    t: f32,
    period: Option<f32>,
}

impl CadenceClock {
    pub fn advance(&mut self, frames: u32, wall_dt: f32, wall_t: f32) -> f32 {
        let frames = frames.max(1) as f32;
        let sample = wall_dt / frames;
        let sample = (sample.is_finite() && sample > 0.0).then_some(sample);
        let period = match (self.period, sample) {
            (Some(p), Some(x)) => p + (x.min(p * 4.0) - p) * CADENCE_PERIOD_EMA,
            (Some(p), None) => p,
            (None, x) => x.unwrap_or(1.0 / 60.0),
        };
        self.period = Some(period);
        let predicted = self.t + frames * period;
        let pulled = if wall_t.is_finite() {
            predicted + (wall_t - predicted) * CADENCE_WALL_PULL
        } else {
            predicted
        };
        self.t = pulled.max(self.t);
        self.t
    }
}

fn forward(pitch_deg: f32, yaw_deg: f32) -> [f32; 3] {
    let (p, y) = (pitch_deg.to_radians(), yaw_deg.to_radians());
    [-y.sin() * p.cos(), y.cos() * p.cos(), p.sin()]
}

pub fn view_error_deg([tp, type_id]: [f32; 2], [ap, ay]: [f32; 2]) -> f32 {
    let (left, right) = (forward(tp, type_id), forward(ap, ay));
    (left[0] * right[0] + left[1] * right[1] + left[2] * right[2])
        .clamp(-1.0, 1.0)
        .acos()
        .to_degrees()
}

pub fn orientation_fault(
    target: [f32; 2],
    previous_target: Option<[f32; 2]>,
    actual: [f32; 3],
) -> Option<String> {
    let [pitch, roll, yaw] = actual;
    if !actual.iter().all(|this_actual| this_actual.is_finite()) {
        return Some(String::from("GET_CAM_ROT unreadable"));
    }
    if pitch.abs() > MAX_ABS_PITCH_DEG {
        return Some(format!(
            "|pitch| {:.1} > {MAX_ABS_PITCH_DEG:.0} deg",
            pitch.abs()
        ));
    }
    if roll.abs() > MAX_ABS_ROLL_DEG {
        return Some(format!(
            "|roll| {:.1} > {MAX_ABS_ROLL_DEG:.0} deg",
            roll.abs()
        ));
    }
    let err = view_error_deg(target, [pitch, yaw]);
    let err = previous_target.map_or(err, |previous| {
        err.min(view_error_deg(previous, [pitch, yaw]))
    });
    (err > MAX_VIEW_ERR_DEG).then(|| format!("view error {err:.1} > {MAX_VIEW_ERR_DEG:.0} deg"))
}

fn rot_line(target: [f32; 2], actual: [f32; 3]) -> String {
    let [tp, type_id] = target;
    let [ap, ar, ay] = actual;
    let error = view_error_deg(target, [ap, ay]);
    format!(
        "rot_target_deg=({tp:.1},0.0,{type_id:.1}) rot_actual_deg=({ap:.1},{ar:.1},{ay:.1}) err_deg={error:.1}"
    )
}

#[derive(Clone, Copy, Debug, Default)]
struct OrientationWatch {
    bad_since: Option<f32>,
    bad_ticks: u32,
}

impl OrientationWatch {
    fn observe(&mut self, now_sec: f32, faulty: bool) -> bool {
        if !faulty {
            *self = Self::default();
            return false;
        }
        let since = *self.bad_since.get_or_insert(now_sec);
        self.bad_ticks = self.bad_ticks.saturating_add(1);
        self.bad_ticks >= ROT_FAIL_TICKS && now_sec - since >= ROT_FAIL_SEC
    }
}

pub fn frame_gap(previous: Option<u32>, frame: u32) -> u32 {
    previous.map_or(1, |previous| {
        frame.wrapping_sub(previous).clamp(1, MAX_FRAME_GAP)
    })
}

pub fn missed_frames_line(missed: u32, ticks: usize) -> String {
    let rendered = u64::from(missed) + ticks as u64;
    let pct = if rendered == 0 {
        0.0
    } else {
        u64::from(missed) as f64 * 100.0 / rendered as f64
    };
    format!("missed_frames {missed}/{rendered} ({pct:.1}%)")
}

/// Deterministic elapsed time for `frame_idx` when `fixed_dt` is enabled, or wall-clock `elapsed`.
pub fn sample_time(frame_index: u32, fixed_dt: Option<f32>, wall_elapsed_sec: f32) -> f32 {
    match fixed_dt {
        Some(dt) => (frame_index as f32) * dt,
        None => wall_elapsed_sec.max(0.0),
    }
}

/// Euclidean distance in meters between two 3D points.
fn dist3(first: [f32; 3], second: [f32; 3]) -> f32 {
    let dx = first[0] - second[0];
    let dy = first[1] - second[1];
    let dz = first[2] - second[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// Computes single-frame camera adherence in permille (`0..=1000`).
/// Compares `actual` against the closer of `target` or `prev_target` to tolerate 1-frame
/// render-pipeline lag while catching real camera drift or hijack.
pub fn frame_adherence_permille(
    target: [f32; 3],
    previous_target: Option<[f32; 3]>,
    actual: [f32; 3],
) -> u32 {
    if !actual.into_iter().all(f32::is_finite) {
        return 0;
    }
    let d_now = dist3(target, actual);
    let error_m = match previous_target {
        Some(previous) => d_now.min(dist3(previous, actual)),
        None => d_now,
    };
    if !error_m.is_finite() {
        return 0;
    }
    if error_m <= ADHERENCE_PERFECT_ERR_M {
        return 1000;
    }
    let frac = (1.0 - (error_m - ADHERENCE_PERFECT_ERR_M) / ADHERENCE_ZERO_SPAN_M).clamp(0.0, 1.0);
    (frac * 1000.0).round() as u32
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ZoneAdherence {
    sum_permille: u64,
    samples: u32,
}

impl ZoneAdherence {
    pub fn record(
        &mut self,
        target: [f32; 3],
        previous_target: Option<[f32; 3]>,
        actual: [f32; 3],
    ) -> u32 {
        let call_result = frame_adherence_permille(target, previous_target, actual);
        self.sum_permille = self.sum_permille.saturating_add(u64::from(call_result));
        self.samples = self.samples.saturating_add(1);
        self.mean_permille()
    }

    pub fn mean_permille(&self) -> u32 {
        if self.samples == 0 {
            return 1000;
        }
        ((self.sum_permille + u64::from(self.samples) / 2) / u64::from(self.samples)).min(1000)
            as u32
    }
}

/// Returns `(avg_fps, low_1pct_fps, worst_ms, median_ms, p99_ms)` from a slice of frame times (ms).
pub fn frame_numbers(frames: &[f32]) -> (f32, f32, f32, f32, f32) {
    if frames.is_empty() {
        return (0.0, 0.0, 0.0, 0.0, 0.0);
    }
    let total: f32 = frames.iter().sum();
    let mut sorted = frames.to_vec();
    sorted.sort_by(f32::total_cmp);
    let n = sorted.len();
    let slow_count = (n / 100).max(1);
    let slow_sum: f32 = sorted[n - slow_count..].iter().sum();
    let average_fps = if total > 0.0 {
        (n as f32) * 1000.0 / total
    } else {
        0.0
    };
    let low_1pct = if slow_sum > 0.0 {
        (slow_count as f32) * 1000.0 / slow_sum
    } else {
        0.0
    };
    let worst = sorted[n - 1];
    let median = sorted[n / 2];
    let p99 = sorted[(n - 1).saturating_sub(n / 100)];
    (average_fps, low_1pct, worst, median, p99)
}

// ---------------------------------------------------------------------------
// Live runtime state machine
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Election {
    started: Option<u32>,
    owner: Option<(u32, u32)>,
    seen: BTreeMap<u32, (u32, u32)>,
}

impl Election {
    fn accepts(&mut self, frame: u32, script: u32) -> bool {
        if let Some((identifier, last_seen)) = self.owner {
            if identifier == script {
                self.owner = Some((identifier, frame));
                return true;
            }
            if frame.wrapping_sub(last_seen) < ELECTION_SILENCE_FRAMES {
                return false;
            }
            self.owner = None;
        }
        let begin = *self.started.get_or_insert(frame);
        let visited = self.seen.entry(script).or_default();
        if visited.0 == 0 || visited.1 != frame {
            visited.0 += 1;
            visited.1 = frame;
        }
        if frame.wrapping_sub(begin) < ELECTION_WINDOW_FRAMES {
            return false;
        }
        let Some((&best, _)) = self
            .seen
            .iter()
            .max_by_key(|(identifier, (total, _))| (*total, Reverse(**identifier)))
        else {
            return false;
        };
        self.owner = Some((best, frame));
        self.seen.clear();
        self.started = None;
        script == best
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnerChange {
    Keep,
    RecreateCamera,
    FailRoute,
}

fn owner_change_action(phase: &Phase) -> OwnerChange {
    match phase {
        Phase::WaitWorld { .. } | Phase::Done => OwnerChange::Keep,
        Phase::Settle { .. } => OwnerChange::RecreateCamera,
        Phase::Fly { .. } => OwnerChange::FailRoute,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Takeover {
    Taken,
    Waiting,
    Reassert,
    Failed,
}

#[derive(Clone, Copy, Debug, Default)]
struct TakeoverWatch {
    far_since: Option<f32>,
    last_reassert: Option<f32>,
}

impl TakeoverWatch {
    fn observe(&mut self, error_m: Option<f32>, rendering: Option<bool>, now_sec: f32) -> Takeover {
        let error =
            error_m.filter(|this_error_m| rendering != Some(false) && this_error_m.is_finite());
        if error.is_some_and(|this_error| this_error <= TAKEOVER_OK_M) {
            *self = Self::default();
            return Takeover::Taken;
        }
        if error.is_none_or(|this_error| this_error > TAKEOVER_FAIL_M) {
            let since = *self.far_since.get_or_insert(now_sec);
            if now_sec - since >= TAKEOVER_FAIL_SEC {
                return Takeover::Failed;
            }
        } else {
            self.far_since = None;
        }
        if self
            .last_reassert
            .is_none_or(|this_last_reassert| now_sec - this_last_reassert >= REASSERT_EVERY_SEC)
        {
            self.last_reassert = Some(now_sec);
            Takeover::Reassert
        } else {
            Takeover::Waiting
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CamDiag {
    thread_id: u32,
    cam_handle: u64,
    exists: Option<bool>,
    active: Option<bool>,
    rendering: Option<bool>,
    rendered: Option<[f32; 3]>,
    target: [f32; 3],
}

impl CamDiag {
    fn err_m(&self) -> Option<f32> {
        self.rendered
            .map(|this_rendered| dist3(self.target, this_rendered))
            .filter(|item| item.is_finite())
    }

    fn line(&self) -> String {
        let flag = |v: Option<bool>| v.map_or("?", |value| if value { "1" } else { "0" });
        let rendered = self.rendered.map_or_else(
            || String::from("unreadable"),
            |[x, y, z]| format!("({x:.1},{y:.1},{z:.1})"),
        );
        let error = self
            .err_m()
            .map_or_else(|| String::from("?"), |value| format!("{value:.1}"));
        let [tx, type_id, tz] = self.target;
        format!(
            "thread_id={} cam_handle={:#x} exists={} active={} rendering={} rendered={rendered} target=({tx:.1},{type_id:.1},{tz:.1}) err_m={error}",
            self.thread_id,
            self.cam_handle,
            flag(self.exists),
            flag(self.active),
            flag(self.rendering),
        )
    }
}

fn takeover_failure_reason(diagnostics: &CamDiag) -> String {
    format!("camera failed to take over: {}", diagnostics.line())
}

fn rendered_camera_telemetry(rendered: Option<[f32; 3]>, vel_mps: f32, fov: f32) {
    if let Some([x, y, z]) =
        rendered.filter(|this_rendered| this_rendered.iter().all(|item| item.is_finite()))
    {
        qa_remote::set_camera_state(x, y, z, vel_mps, fov);
    }
}

enum Phase {
    WaitWorld {
        shown_since: Option<Instant>,
        shown_frames: u32,
    },
    Settle {
        zone: usize,
        started: Instant,
        settle_frames: u32,
        settle_sec: f32,
    },
    Fly {
        zone: usize,
        started: Instant,
        frame_idx: u32,
    },
    Done,
}

struct State {
    route: Route,
    phase: Phase,
    cam: u64,
    ped: [u64; 2],
    last_tick: Instant,
    at: [f32; 3],
    prev_target: Option<[f32; 3]>,
    adherence: ZoneAdherence,
    frames: Vec<f32>,
    all_frames: Vec<f32>,
    clock_done: usize,
    weather_done: usize,
    election: Election,
    election_started: Option<Instant>,
    owner: Option<u32>,
    last_frame: Option<u32>,
    epoch: Instant,
    takeover: TakeoverWatch,
    taken: bool,
    reasserts: u32,
    recreates: u32,
    frame_gap: u32,
    cadence: CadenceClock,
    fly_t: f32,
    zone_missed: u32,
    all_missed: u32,
    rot_watch: OrientationWatch,
    rot_logged_at: Option<f32>,
    prev_rot_target: Option<[f32; 2]>,
}

impl State {
    fn new(route: Route) -> Self {
        let current_time = Instant::now();
        Self {
            route,
            phase: Phase::WaitWorld {
                shown_since: None,
                shown_frames: 0,
            },
            cam: 0,
            ped: [0, 0],
            last_tick: current_time,
            at: [0.0; 3],
            prev_target: None,
            adherence: ZoneAdherence::default(),
            frames: Vec::new(),
            all_frames: Vec::new(),
            clock_done: 0,
            weather_done: 0,
            election: Election::default(),
            election_started: None,
            owner: None,
            last_frame: None,
            epoch: current_time,
            takeover: TakeoverWatch::default(),
            taken: false,
            reasserts: 0,
            recreates: 0,
            frame_gap: 1,
            cadence: CadenceClock::default(),
            fly_t: 0.0,
            zone_missed: 0,
            all_missed: 0,
            rot_watch: OrientationWatch::default(),
            rot_logged_at: None,
            prev_rot_target: None,
        }
    }

    fn now_sec(&self, current_time: Instant) -> f32 {
        current_time.duration_since(self.epoch).as_secs_f32()
    }

    fn settle_takeover_expired(&self, wall: f32, settle_sec: f32) -> bool {
        !self.taken && wall >= settle_sec + TAKEOVER_SETTLE_GRACE_SEC
    }

    fn update_focus(
        &mut self,
        claimed: bool,
        position: [f32; 3],
        vel: [f32; 3],
        mut call: impl FnMut(Native, &[u64]),
    ) {
        let was_taken = mem::replace(&mut self.taken, claimed);
        if claimed {
            let vector_cells_result = vector_cells(position);
            let result = vector_cells(vel);
            call(
                SET_FOCUS_POS_AND_VEL,
                &[
                    vector_cells_result[0],
                    vector_cells_result[1],
                    result[0],
                    result[1],
                ],
            );
        } else if was_taken {
            call(CLEAR_FOCUS, &[]);
        }
    }
}

static CONFIGURED_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);
static IN_TICK: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<Option<State>> = Mutex::new(None);

fn env_route_path() -> Option<&'static Path> {
    CONFIGURED_PATH
        .get_or_init(|| {
            env::var_os("VELO_BENCH_ROUTE")
                .filter(|item| !item.is_empty())
                .map(PathBuf::from)
        })
        .as_deref()
}

/// Fast-path guard checked inside `PLAYER_PED_ID` detour (~1 ns when inactive).
#[inline]
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Loads `VELO_BENCH_ROUTE` once at startup (no-op when unset).
pub fn init() {
    let Some(file_path) = env_route_path() else {
        return;
    };
    match fs::read_to_string(file_path)
        .map_err(|error| error.to_string())
        .and_then(|contents| parse_route(&contents))
    {
        Ok(route) => {
            let total_sec: f32 = route
                .zones
                .iter()
                .map(|zone| zone.seconds + zone.settle.unwrap_or(route.settle))
                .sum();
            let fixed_note = route
                .fixed_dt
                .map_or_else(|| String::from("wall"), |dt| format!("fixed_dt={dt:.6}s"));
            eprintln!(
                "bench_route: loaded '{}' ({} zones, ~{:.1}s, mode={fixed_note})",
                route.name,
                route.zones.len(),
                total_sec + route.start,
            );
            tracing::info!(
                route = %route.name,
                zones = route.zones.len(),
                fixed_dt = ?route.fixed_dt,
                "bench_route: loaded"
            );
            *STATE.lock().unwrap_or_else(|error| error.into_inner()) = Some(State::new(route));
            qa_remote::set_route_state(qa_remote::ROUTE_WAIT_WORLD, 0, 1000, 0);
            ACTIVE.store(true, Ordering::Release);
        }
        Err(error) => {
            mark_error(&format!("failed to load {}: {error}", file_path.display()));
        }
    }
}

#[inline]
fn cam_handle(raw_value: u64) -> u64 {
    raw_value & 0xFFFF_FFFF
}

#[inline]
fn is_valid_cam_handle(cam: u64) -> bool {
    cam != 0 && cam <= 0xFFFF_FFFF && (cam as u32 as i32) > 0
}

fn validate_created_cam(raw_value: Option<u64>) -> Result<u64, &'static str> {
    match raw_value.map(cam_handle) {
        Some(cam) if is_valid_cam_handle(cam) => Ok(cam),
        _ => Err("CREATE_CAMERA_WITH_PARAMS failed"),
    }
}

unsafe fn release_camera(base: usize, current_state: &mut State) {
    if base != 0 && is_valid_cam_handle(current_state.cam) {
        let _ = unsafe { call_native(base, SET_CAM_ACTIVE, &[current_state.cam, 0]) };
        let _ = unsafe { call_native(base, DESTROY_CAM, &[current_state.cam, 0]) };
    }
    current_state.cam = 0;
}

unsafe fn cleanup_camera_and_ped(base: usize, current_state: &mut State) {
    if base != 0 {
        let _ = unsafe { call_native(base, RENDER_SCRIPT_CAMS, &[0, 0, 0, 1, 0, 0]) };
        unsafe { release_camera(base, current_state) };
        let _ = unsafe { call_native(base, CLEAR_FOCUS, &[]) };
        if current_state.ped != [0, 0] {
            let _ = unsafe {
                call_native(
                    base,
                    FREEZE_ENTITY_POSITION,
                    &[current_state.ped[0], current_state.ped[1], 0],
                )
            };
        }
    }
    current_state.cam = 0;
    current_state.taken = false;
}

unsafe fn mark_error_with_cleanup(base: usize, current_state: &mut State, reason: &str) {
    unsafe { cleanup_camera_and_ped(base, current_state) };
    current_state.phase = Phase::Done;
    mark_error(reason);
}

/// Records a fatal route setup/runtime error and disables further ticks.
pub fn mark_error(reason: &str) {
    eprintln!("bench_route: ERROR: {reason}");
    tracing::error!(reason, "bench_route: error");
    qa_remote::set_route_state(qa_remote::ROUTE_ERROR, 0, 0, 0);
    ACTIVE.store(false, Ordering::Release);
}

/// Invoked from `spawn_spot::player_ped_id_detour` on the live script thread.
pub fn on_script_tick(base: usize) {
    if !active() || base == 0 {
        return;
    }
    if IN_TICK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let resource = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: executing on the live 1.0.2.1 script thread inside `PLAYER_PED_ID` detour.
        unsafe { step_locked(base) };
    }));
    IN_TICK.store(false, Ordering::Release);
    if resource.is_err() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let mut lock_guard = STATE.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(this_lock_guard) = lock_guard.as_mut() {
                // SAFETY: restoring script camera/focus/ped state on the live script thread.
                unsafe { cleanup_camera_and_ped(base, this_lock_guard) };
                this_lock_guard.phase = Phase::Done;
            }
        }));
        mark_error("panic during bench_route tick");
    }
}

unsafe fn apply_conditions(base: usize, current_state: &mut State, zone: usize, amount: f32) {
    let z = &current_state.route.zones[zone];
    while let Some(ev) = z.clock.get(current_state.clock_done) {
        if ev.at_sec > amount {
            break;
        }
        let _ = unsafe {
            call_native(
                base,
                SET_CLOCK_TIME,
                &[
                    u64::from(ev.hour),
                    u64::from(ev.minute),
                    u64::from(ev.second),
                    0,
                ],
            )
        };
        qa_remote::set_clock(ev.hour, ev.minute, ev.second);
        current_state.clock_done += 1;
    }
    while let Some(ev) = z.weather.get(current_state.weather_done) {
        if ev.at_sec > amount {
            break;
        }
        if ev.hash != 0 {
            let _ = unsafe {
                call_native(
                    base,
                    SET_WEATHER_TYPE,
                    &[u64::from(ev.hash), 1, 0, 1, float_bits(0.0), 0, 0],
                )
            };
        }
        current_state.weather_done += 1;
    }
}

unsafe fn place_camera(
    base: usize,
    current_state: &mut State,
    position: [f32; 3],
    pitch: f32,
    yaw: f32,
    dt: f32,
) -> [f32; 3] {
    let vector_cells_result = vector_cells(position);
    let rot_cells_result = rot_cells(pitch, yaw);
    let _ = unsafe {
        call_native(
            base,
            SET_CAM_COORD,
            &[
                current_state.cam,
                vector_cells_result[0],
                vector_cells_result[1],
                0,
            ],
        )
    };
    let _ = unsafe {
        call_native(
            base,
            SET_CAM_ROT,
            &[
                current_state.cam,
                rot_cells_result[0],
                rot_cells_result[1],
                ROT_ORDER_YAW_PITCH_ROLL,
                0,
            ],
        )
    };
    let raw_vel = if dt > 0.0 && dt < 1.0 {
        [
            (position[0] - current_state.at[0]) / dt,
            (position[1] - current_state.at[1]) / dt,
            (position[2] - current_state.at[2]) / dt,
        ]
    } else {
        [0.0; 3]
    };
    let vel = if raw_vel
        .iter()
        .any(|this_raw_vel| !this_raw_vel.is_finite() || this_raw_vel.abs() > 150.0)
    {
        [0.0; 3]
    } else {
        raw_vel
    };
    current_state.at = position;
    vel
}

unsafe fn query_rendered_cam_coord(base: usize) -> Option<[f32; 3]> {
    if let Some(cells) = unsafe { call_native(base, GET_FINAL_RENDERED_CAM_COORD, &[]) } {
        let position = from_vector(cells);
        if position.into_iter().all(f32::is_finite) {
            return Some(position);
        }
    }
    hooks::latest_camera().map(|item| [item.matrix[3][0], item.matrix[3][1], item.matrix[3][2]])
}

unsafe fn cam_flag(base: usize, native: Native, cam: u64) -> Option<bool> {
    if !is_valid_cam_handle(cam) {
        return Some(false);
    }
    unsafe { call_native(base, native, &[cam]) }.map(|item| item[0] & 0xFF != 0)
}

unsafe fn probe_camera(
    base: usize,
    current_state: &State,
    target: [f32; 3],
    rendered: Option<[f32; 3]>,
) -> CamDiag {
    CamDiag {
        thread_id: current_state.owner.unwrap_or(0),
        cam_handle: current_state.cam,
        exists: unsafe { cam_flag(base, DOES_CAM_EXIST, current_state.cam) },
        active: unsafe { cam_flag(base, IS_CAM_ACTIVE, current_state.cam) },
        rendering: unsafe { cam_flag(base, IS_CAM_RENDERING, current_state.cam) },
        rendered,
        target,
    }
}

unsafe fn create_camera(
    base: usize,
    current_state: &mut State,
    position: [f32; 3],
    pitch: f32,
    yaw: f32,
) -> Result<(), &'static str> {
    let vector_cells_result = vector_cells(position);
    let rot_cells_result = rot_cells(pitch, yaw);
    let raw_cam = unsafe {
        call_native(
            base,
            CREATE_CAMERA_WITH_PARAMS,
            &[
                SCRIPTED_CAMERA,
                vector_cells_result[0],
                vector_cells_result[1],
                rot_cells_result[0],
                rot_cells_result[1],
                float_bits(current_state.route.fov),
                1,
                ROT_ORDER_YAW_PITCH_ROLL,
            ],
        )
    }
    .map(|output| output[0]);
    current_state.cam = validate_created_cam(raw_cam)?;
    let _ = unsafe { call_native(base, SET_CAM_ACTIVE, &[current_state.cam, 1]) };
    let _ = unsafe { call_native(base, RENDER_SCRIPT_CAMS, &[1, 0, 0, 1, 0, 0]) };
    if current_state.ped != [0, 0] {
        let _ = unsafe {
            call_native(
                base,
                FREEZE_ENTITY_POSITION,
                &[current_state.ped[0], current_state.ped[1], 1],
            )
        };
    }
    Ok(())
}

unsafe fn reassert_camera(
    base: usize,
    current_state: &mut State,
    diagnostics: &CamDiag,
    pitch: f32,
    yaw: f32,
) -> Result<(), &'static str> {
    current_state.reasserts = current_state.reasserts.saturating_add(1);
    let lost = !is_valid_cam_handle(current_state.cam) || diagnostics.exists == Some(false);
    if lost && current_state.recreates < MAX_CAM_RECREATES {
        current_state.recreates += 1;
        eprintln!(
            "bench_route: script camera lost; recreating ({}/{MAX_CAM_RECREATES}): {}",
            current_state.recreates,
            diagnostics.line()
        );
        unsafe { release_camera(base, current_state) };
        return unsafe { create_camera(base, current_state, diagnostics.target, pitch, yaw) };
    }
    if current_state.reasserts < 4 || current_state.reasserts.is_power_of_two() {
        eprintln!(
            "bench_route: re-asserting script camera #{}: {}",
            current_state.reasserts,
            diagnostics.line()
        );
    }
    let _ = unsafe { call_native(base, SET_CAM_ACTIVE, &[current_state.cam, 1]) };
    let _ = unsafe { call_native(base, RENDER_SCRIPT_CAMS, &[1, 0, 0, 1, 0, 0]) };
    Ok(())
}

unsafe fn watch_takeover(
    base: usize,
    current_state: &mut State,
    current_time: Instant,
    target: [f32; 3],
    [pitch, yaw]: [f32; 2],
    velocity: [f32; 3],
    rendered: Option<[f32; 3]>,
) -> bool {
    let error = rendered.map(|this_rendered| dist3(target, this_rendered));
    let rendering = unsafe { cam_flag(base, IS_CAM_RENDERING, current_state.cam) };
    let takeover =
        current_state
            .takeover
            .observe(error, rendering, current_state.now_sec(current_time));
    let was_taken = current_state.taken;
    current_state.update_focus(
        takeover == Takeover::Taken,
        target,
        velocity,
        |native, arguments| {
            let _ = unsafe { call_native(base, native, arguments) };
        },
    );
    match takeover {
        Takeover::Taken => {
            if !was_taken {
                let diagnostics = unsafe { probe_camera(base, current_state, target, rendered) };
                eprintln!(
                    "bench_route: script camera took over: {}",
                    diagnostics.line()
                );
            }
            true
        }
        Takeover::Waiting => false,
        Takeover::Reassert => {
            let diagnostics = unsafe { probe_camera(base, current_state, target, rendered) };
            if let Err(reason) =
                unsafe { reassert_camera(base, current_state, &diagnostics, pitch, yaw) }
            {
                unsafe { mark_error_with_cleanup(base, current_state, reason) };
            }
            false
        }
        Takeover::Failed => {
            let diagnostics = unsafe { probe_camera(base, current_state, target, rendered) };
            unsafe {
                mark_error_with_cleanup(base, current_state, &takeover_failure_reason(&diagnostics))
            };
            false
        }
    }
}

unsafe fn verify_orientation(
    base: usize,
    current_state: &mut State,
    zone: usize,
    amount: f32,
    current_time: Instant,
    target: [f32; 2],
) {
    let previous = current_state.prev_rot_target.replace(target);
    if !current_state.taken {
        current_state.rot_watch = OrientationWatch::default();
        return;
    }
    let actual = unsafe {
        call_native(
            base,
            GET_CAM_ROT,
            &[current_state.cam, ROT_ORDER_YAW_PITCH_ROLL],
        )
    }
    .map_or([f32::NAN; 3], rot_deg_from_cells);
    let fault = orientation_fault(target, previous, actual);
    let now_sec = current_state.now_sec(current_time);
    let first_fault = fault.is_some() && current_state.rot_watch.bad_ticks == 0;
    if first_fault
        || current_state
            .rot_logged_at
            .is_none_or(|location| now_sec - location >= ROT_LOG_EVERY_SEC)
    {
        current_state.rot_logged_at = Some(now_sec);
        eprintln!(
            "bench_route: cam_rot zone {} '{}' t={amount:.2}s {}",
            zone + 1,
            current_state.route.zones[zone].name,
            rot_line(target, actual),
        );
    }
    if current_state.rot_watch.observe(now_sec, fault.is_some()) {
        let reason = format!(
            "camera orientation invalid: {} in zone {} '{}': {}",
            fault.unwrap_or_default(),
            zone + 1,
            current_state.route.zones[zone].name,
            rot_line(target, actual),
        );
        unsafe { mark_error_with_cleanup(base, current_state, &reason) };
    }
}

unsafe fn enter_zone(base: usize, current_state: &mut State, zone: usize, current_time: Instant) {
    let first = current_state.route.zones[zone].points[0];
    let p0 = [first[1], first[2], first[3]];
    let pitch0 = first[4];
    let yaw0 = first[5];

    if !is_valid_cam_handle(current_state.cam)
        && let Err(reason) = unsafe { create_camera(base, current_state, p0, pitch0, yaw0) }
    {
        unsafe { mark_error_with_cleanup(base, current_state, reason) };
        return;
    }

    current_state.clock_done = 0;
    current_state.weather_done = 0;
    current_state.prev_target = None;
    current_state.adherence = ZoneAdherence::default();
    current_state.takeover = TakeoverWatch::default();
    current_state.rot_watch = OrientationWatch::default();
    current_state.rot_logged_at = None;
    current_state.prev_rot_target = None;
    current_state.update_focus(false, p0, [0.0; 3], |native, arguments| {
        let _ = unsafe { call_native(base, native, arguments) };
    });
    current_state.at = p0;

    unsafe {
        apply_conditions(base, current_state, zone, 0.0);
        let _ = place_camera(base, current_state, p0, pitch0, yaw0, 0.0);
    }

    let settle_sec = current_state.route.zones[zone]
        .settle
        .unwrap_or(current_state.route.settle);
    qa_remote::set_route_state(qa_remote::ROUTE_SETTLE, zone as u32, 1000, 0);
    let diagnostics =
        unsafe { probe_camera(base, current_state, p0, query_rendered_cam_coord(base)) };
    eprintln!(
        "bench_route: zone {} '{}' settle ({settle_sec:.1}s): {}",
        zone + 1,
        current_state.route.zones[zone].name,
        diagnostics.line(),
    );
    current_state.phase = Phase::Settle {
        zone,
        started: current_time,
        settle_frames: 0,
        settle_sec,
    };
}

unsafe fn finish_route(
    base: usize,
    current_state: &mut State,
    last_zone: u32,
    adherence: u32,
    frames: u32,
) {
    unsafe { cleanup_camera_and_ped(base, current_state) };
    qa_remote::set_route_state(qa_remote::ROUTE_DONE, last_zone, adherence, frames);
    current_state.phase = Phase::Done;
    ACTIVE.store(false, Ordering::Release);
}

unsafe fn elect_owner(base: usize, current_state: &mut State, current_time: Instant) -> bool {
    if current_state.owner.is_none() {
        let started = *current_state.election_started.get_or_insert(current_time);
        if current_time.duration_since(started) >= ELECTION_TIMEOUT {
            current_state.phase = Phase::Done;
            mark_error("script owner election timed out");
            return false;
        }
    }
    let Some(frame) =
        (unsafe { call_native(base, GET_FRAME_COUNT, &[]) }).map(|item| item[0] as u32)
    else {
        return false;
    };
    if current_state.last_frame == Some(frame) {
        return false;
    }
    let Some(thread) = (unsafe { call_native(base, GET_ID_OF_THIS_THREAD, &[]) })
        .map(|item| item[0] as u32)
        .filter(|item| (1..=0x7fff_ffff).contains(item))
    else {
        return false;
    };
    if !current_state.election.accepts(frame, thread) {
        return false;
    }
    current_state.frame_gap = frame_gap(current_state.last_frame, frame);
    current_state.last_frame = Some(frame);
    match current_state.owner {
        None => eprintln!("bench_route: script thread {thread} elected at frame {frame}"),
        Some(previous) if previous != thread => {
            eprintln!(
                "bench_route: script thread {previous} went silent; thread {thread} elected at frame {frame}"
            );
            current_state.owner = Some(thread);
            match owner_change_action(&current_state.phase) {
                OwnerChange::Keep => {}
                OwnerChange::RecreateCamera => {
                    let Phase::Settle { zone, .. } = current_state.phase else {
                        return false;
                    };
                    unsafe {
                        cleanup_camera_and_ped(base, current_state);
                        enter_zone(base, current_state, zone, current_time);
                    }
                    return false;
                }
                OwnerChange::FailRoute => {
                    let reason =
                        format!("script owner thread changed mid-zone ({previous} -> {thread})");
                    unsafe { mark_error_with_cleanup(base, current_state, &reason) };
                    return false;
                }
            }
        }
        Some(_) => {}
    }
    current_state.owner = Some(thread);
    current_state.election_started = None;
    true
}

unsafe fn step_locked(base: usize) {
    let mut lock_guard = STATE.lock().unwrap_or_else(|error| error.into_inner());
    let Some(s) = lock_guard.as_mut() else {
        ACTIVE.store(false, Ordering::Release);
        return;
    };
    let current_time = Instant::now();
    if !unsafe { elect_owner(base, s, current_time) } {
        return;
    }
    let real_dt = current_time.duration_since(s.last_tick).as_secs_f32();
    s.last_tick = current_time;

    match s.phase {
        Phase::WaitWorld {
            shown_since,
            shown_frames,
        } => {
            let ped = unsafe { call_native(base, PLAYER_PED_ID, &[]) }
                .map_or([0, 0], |value| [value[0], value[1]]);
            let faded_in = unsafe { call_native(base, IS_SCREEN_FADED_IN, &[]) }
                .is_some_and(|value| value[0] & 0xFF != 0);
            if ped == [0, 0] || !faded_in {
                s.phase = Phase::WaitWorld {
                    shown_since: None,
                    shown_frames: 0,
                };
                qa_remote::set_route_state(qa_remote::ROUTE_WAIT_WORLD, 0, 1000, 0);
                return;
            }
            s.ped = ped;
            let since = match shown_since {
                Some(t0) => t0,
                None => {
                    eprintln!(
                        "bench_route: world shown; entering zone 1 in {:.1}s",
                        s.route.start
                    );
                    current_time
                }
            };
            let elapsed = sample_time(
                shown_frames,
                s.route.fixed_dt,
                current_time.duration_since(since).as_secs_f32(),
            );
            if elapsed >= s.route.start {
                unsafe { enter_zone(base, s, 0, current_time) };
            } else {
                s.phase = Phase::WaitWorld {
                    shown_since: Some(since),
                    shown_frames: shown_frames.saturating_add(1),
                };
                qa_remote::set_route_state(qa_remote::ROUTE_WAIT_WORLD, 0, 1000, shown_frames);
            }
        }
        Phase::Settle {
            zone,
            started,
            settle_frames,
            settle_sec,
        } => {
            let first = s.route.zones[zone].points[0];
            let p0 = [first[1], first[2], first[3]];
            let velocity = unsafe { place_camera(base, s, p0, first[4], first[5], 0.0) };
            let rendered = unsafe { query_rendered_cam_coord(base) };
            rendered_camera_telemetry(rendered, 0.0, s.route.fov);
            qa_remote::set_route_state(qa_remote::ROUTE_SETTLE, zone as u32, 1000, settle_frames);
            let claimed = unsafe {
                watch_takeover(
                    base,
                    s,
                    current_time,
                    p0,
                    [first[4], first[5]],
                    velocity,
                    rendered,
                )
            };
            if matches!(s.phase, Phase::Done) {
                return;
            }
            let wall = current_time.duration_since(started).as_secs_f32();
            unsafe { verify_orientation(base, s, zone, 0.0, current_time, [first[4], first[5]]) };
            if matches!(s.phase, Phase::Done) {
                return;
            }

            let elapsed = sample_time(settle_frames, s.route.fixed_dt, wall);
            if elapsed >= settle_sec && claimed {
                s.frames.clear();
                s.prev_target = Some(p0);
                s.adherence = ZoneAdherence::default();
                s.cadence = CadenceClock::default();
                s.fly_t = 0.0;
                s.zone_missed = 0;
                eprintln!(
                    "bench_route: zone {} '{}' start",
                    zone + 1,
                    s.route.zones[zone].name,
                );
                tracing::info!(
                    zone = zone + 1,
                    name = %s.route.zones[zone].name,
                    "bench_route: zone start"
                );
                s.phase = Phase::Fly {
                    zone,
                    started: current_time,
                    frame_idx: 0,
                };
            } else if s.settle_takeover_expired(wall, settle_sec) {
                let diagnostics = unsafe { probe_camera(base, s, p0, rendered) };
                unsafe { mark_error_with_cleanup(base, s, &takeover_failure_reason(&diagnostics)) };
            } else {
                s.phase = Phase::Settle {
                    zone,
                    started,
                    settle_frames: settle_frames.saturating_add(1),
                    settle_sec,
                };
            }
        }
        Phase::Fly {
            zone,
            started,
            frame_idx: frame_index,
        } => {
            let wall_t = current_time.duration_since(started).as_secs_f32();
            let t = match s.route.fixed_dt {
                Some(_) => sample_time(frame_index, s.route.fixed_dt, wall_t),
                None => s.cadence.advance(s.frame_gap, real_dt, wall_t),
            };
            let step_dt = t - mem::replace(&mut s.fly_t, t);
            s.zone_missed = s.zone_missed.saturating_add(s.frame_gap.saturating_sub(1));
            s.frames.push(real_dt * 1000.0);

            unsafe { apply_conditions(base, s, zone, t) };
            let (position, pitch, yaw) = sample_path(&s.route.zones[zone].points, t);
            let velocity = unsafe { place_camera(base, s, position, pitch, yaw, step_dt) };
            let rendered = unsafe { query_rendered_cam_coord(base) };
            let adherence =
                s.adherence
                    .record(position, s.prev_target, rendered.unwrap_or([f32::NAN; 3]));
            s.prev_target = Some(position);

            rendered_camera_telemetry(rendered, dist3(velocity, [0.0; 3]), s.route.fov);
            qa_remote::set_route_state(qa_remote::ROUTE_FLY, zone as u32, adherence, frame_index);
            let _ = unsafe {
                watch_takeover(
                    base,
                    s,
                    current_time,
                    position,
                    [pitch, yaw],
                    velocity,
                    rendered,
                )
            };
            if matches!(s.phase, Phase::Done) {
                return;
            }
            unsafe { verify_orientation(base, s, zone, t, current_time, [pitch, yaw]) };
            if matches!(s.phase, Phase::Done) {
                return;
            }

            let next_frame = frame_index.saturating_add(1);
            if t >= s.route.zones[zone].seconds {
                let (avg, low, worst, median, p99) = frame_numbers(&s.frames);
                eprintln!(
                    "bench_route: zone {} '{}' end: {} frames in {t:.2}s, {avg:.1} fps avg, 1% low {low:.1} fps, worst {worst:.1} ms, median {median:.1} ms, p99 {p99:.1} ms, adherence {adherence}/1000, {}",
                    zone + 1,
                    s.route.zones[zone].name,
                    s.frames.len(),
                    missed_frames_line(s.zone_missed, s.frames.len()),
                );
                s.all_missed = s.all_missed.saturating_add(s.zone_missed);
                tracing::info!(
                    zone = zone + 1,
                    name = %s.route.zones[zone].name,
                    frames = s.frames.len(),
                    adherence_permille = adherence,
                    avg_fps = avg,
                    low_1pct_fps = low,
                    "bench_route: zone end"
                );
                let done = mem::take(&mut s.frames);
                s.all_frames.extend(done);
                if zone + 1 < s.route.zones.len() {
                    unsafe { enter_zone(base, s, zone + 1, current_time) };
                } else {
                    let (average, low, worst, median, p99) = frame_numbers(&s.all_frames);
                    let total_s: f32 = s.all_frames.iter().sum::<f32>() / 1000.0;
                    eprintln!(
                        "bench_route: finished: {} zones, {} frames in {total_s:.2}s, {average:.1} fps avg, 1% low {low:.1} fps, worst {worst:.1} ms, median {median:.1} ms, p99 {p99:.1} ms, {}",
                        s.route.zones.len(),
                        s.all_frames.len(),
                        missed_frames_line(s.all_missed, s.all_frames.len()),
                    );
                    unsafe { finish_route(base, s, zone as u32, adherence, next_frame) };
                }
            } else {
                s.phase = Phase::Fly {
                    zone,
                    started,
                    frame_idx: next_frame,
                };
            }
        }
        Phase::Done => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_clean_route_with_fixed_dt_clock_weather_and_points() {
        let source = r#"
            # QA camera rail
            route downtown_rail
            fov 55
            fixed_dt 0.016666668
            settle 2.5

            zone vice_beach
            settle 1.5
            clock 12 30 45
            weather SUNNY
            point 0.0 100.0 200.0 15.0 -5.0 170.0
            point 10.0 150.0 200.0 25.0 5.0 -170.0

            zone night_rain 20.0
            clock 22 15 0
            weather RAIN
            p 0.0 -10.0 20.0 30.0 0.0 350.0
            p 20.0 10.0 40.0 30.0 0.0 10.0
        "#;
        let route = parse_route(source).expect("valid route");
        assert_eq!(route.name, "downtown_rail");
        assert_eq!(route.fov, 55.0);
        assert_eq!(route.settle, 2.5);
        assert!((route.fixed_dt.unwrap() - (1.0 / 60.0)).abs() < 1e-6);
        assert_eq!(route.zones.len(), 2);

        let zone = &route.zones[0];
        assert_eq!(zone.name, "vice_beach");
        assert_eq!(zone.seconds, 10.0);
        assert_eq!(zone.settle, Some(1.5));
        assert_eq!(
            zone.clock,
            vec![ClockEvent {
                at_sec: 0.0,
                hour: 12,
                minute: 30,
                second: 45
            }]
        );
        assert_eq!(
            zone.weather,
            vec![WeatherEvent {
                at_sec: 0.0,
                hash: velo_weather::brain::hash::SUNNY
            }]
        );

        let z1 = &route.zones[1];
        assert_eq!(z1.name, "night_rain");
        assert_eq!(z1.seconds, 20.0);
        assert_eq!(z1.settle, None);
        assert_eq!(
            z1.weather,
            vec![WeatherEvent {
                at_sec: 0.0,
                hash: velo_weather::brain::hash::RAIN
            }]
        );
    }

    #[test]
    fn parse_frontier_alias_format_and_reject_invalid_routes() {
        let frontier = "\
            route test\n\
            start 5\n\
            zone a 60 # one\n\
            hold 30\n\
            clock 30 22\n\
            clock 0 12\n\
            weather 0 1632247697\n\
            p 0 1 2 3 0 170\n\
            p 60 11 2 3 0 -170\n";
        let route = parse_route(frontier).expect("frontier format parses");
        assert_eq!(
            (route.name.as_str(), route.start, route.zones.len()),
            ("test", 5.0, 1)
        );
        assert_eq!(route.zones[0].settle, Some(30.0));
        assert_eq!(route.zones[0].clock.len(), 2);
        assert_eq!(route.zones[0].clock[0].hour, 12);
        assert_eq!(route.zones[0].clock[1].hour, 22);
        assert_eq!(
            route.zones[0].weather[0].hash,
            velo_weather::brain::hash::SUNNY
        );

        assert!(parse_route("").is_err());
        assert!(parse_route("zone a 60\npoint 0 1 2 3 0 0\n").is_err());
        assert!(parse_route("point 0 1 2 3 0 0\n").is_err());
        assert!(parse_route("zone a\npoint 5 0 0 0 0 0\npoint 2 1 1 1 0 0\n").is_err());
        assert!(parse_route("fixed_dt 0\nzone a\npoint 0 0 0 0 0 0\npoint 1 1 0 0 0 0\n").is_err());
    }

    #[test]
    fn weather_joaat_matches_known_1021_hashes() {
        assert_eq!(
            parse_weather_hash("SUNNY").unwrap(),
            velo_weather::brain::hash::SUNNY
        );
        assert_eq!(
            parse_weather_hash("clear").unwrap(),
            velo_weather::brain::hash::CLEAR
        );
        assert_eq!(
            parse_weather_hash("Clouds").unwrap(),
            velo_weather::brain::hash::CLOUDS
        );
        assert_eq!(
            parse_weather_hash("OVERCAST").unwrap(),
            velo_weather::brain::hash::OVERCAST
        );
        assert_eq!(
            parse_weather_hash("rain").unwrap(),
            velo_weather::brain::hash::RAIN
        );
        assert_eq!(
            parse_weather_hash("thunder").unwrap(),
            velo_weather::brain::hash::THUNDER
        );
        assert_eq!(
            parse_weather_hash("thunderstorm").unwrap(),
            velo_weather::brain::hash::THUNDERSTORM
        );
        assert_eq!(
            parse_weather_hash("0x614A1F91").unwrap(),
            velo_weather::brain::hash::SUNNY
        );
        assert_eq!(
            parse_weather_hash("1632247697").unwrap(),
            velo_weather::brain::hash::SUNNY
        );
    }

    fn smoothstep(amount: f32) -> f32 {
        amount * amount * (3.0 - 2.0 * amount)
    }

    fn yaw_pts(keys: &[(f32, f32, f32)]) -> Vec<[f32; 6]> {
        keys.iter()
            .map(|&(item, pitch, yaw)| [item, 0.0, 0.0, 0.0, pitch, yaw])
            .collect()
    }

    fn unwrap_series(yaws: &[f32]) -> Vec<f32> {
        let mut output = vec![yaws[0]];
        for pair in yaws.windows(2) {
            output.push(output.last().unwrap() + shortest_arc_deg(pair[0], pair[1]));
        }
        output
    }

    #[test]
    fn shortest_arc_yaw_interpolation_wraps_cleanly() {
        let pts = [
            [0.0, 0.0, 0.0, 10.0, -10.0, 170.0],
            [10.0, 100.0, 0.0, 20.0, 10.0, -170.0],
        ];
        let (position, pitch, yaw) = sample_path(&pts, 5.0);
        assert!((position[0] - 50.0).abs() < 1e-4);
        assert!((position[2] - 15.0).abs() < 1e-4);
        assert!(pitch.abs() < 1e-4);
        assert!(shortest_arc_deg(yaw, 180.0).abs() < 1e-3, "got yaw={yaw}");
        for index in 0..=100 {
            let (_, _, y) = sample_path(&pts, index as f32 * 0.1);
            assert!(
                y >= 170.0 - 1e-3 || y <= -170.0 + 1e-3,
                "yaw {y} left the 20 deg arc through 180"
            );
        }

        let pts2 = [
            [0.0, 0.0, 0.0, 0.0, 0.0, 350.0],
            [2.0, 0.0, 0.0, 0.0, 0.0, 10.0],
        ];
        let (_, _, yaw2) = sample_path(&pts2, 1.0);
        assert!(yaw2.abs() < 1e-3, "got yaw2={yaw2}");
        let (_, _, yaw2q) = sample_path(&pts2, 0.5);
        assert!(
            (yaw2q - (-10.0 + 20.0 * smoothstep(0.25))).abs() < 1e-3,
            "got yaw2q={yaw2q}"
        );

        let pts3 = [
            [0.0, 0.0, 0.0, 0.0, 0.0, 10.0],
            [2.0, 0.0, 0.0, 0.0, 0.0, 350.0],
        ];
        let (_, _, yaw3) = sample_path(&pts3, 1.0);
        assert!(yaw3.abs() < 1e-3, "got yaw3={yaw3}");
    }

    #[test]
    fn sampled_yaw_always_lands_in_half_open_degree_range() {
        let pts = yaw_pts(&[(0.0, -8.0, 170.0), (4.0, -8.0, -175.0), (8.0, -8.0, -160.0)]);
        let mut previous = None;
        for index in 0..=800 {
            let (_, _, y) = sample_path(&pts, index as f32 * 0.01);
            assert!((-180.0..180.0).contains(&y), "yaw {y} out of range");
            if let Some(this_previous) = previous {
                let step = shortest_arc_deg(this_previous, y);
                assert!((0.0..0.2).contains(&step), "step {step} at sample {index}");
            }
            previous = Some(y);
        }
        assert!(shortest_arc_deg(sample_path(&pts, 8.0).2, -160.0).abs() < 1e-3);
    }

    #[test]
    fn two_key_pan_eases_with_peak_rate_one_and_a_half_times_average() {
        let pts = yaw_pts(&[(0.0, -6.0, 0.0), (10.0, -12.0, 30.0)]);
        let dt = 0.01;
        let mut peak: f32 = 0.0;
        for index in 0..1_000 {
            let t = index as f32 * dt;
            let (_, p0, y0) = sample_path(&pts, t);
            let (_, p1, y1) = sample_path(&pts, t + dt);
            peak = peak.max(shortest_arc_deg(y0, y1) / dt);
            assert!(p1 <= p0 + 1e-5, "pitch reversed at t={t}");
            assert!((-12.0 - 1e-4..=-6.0 + 1e-4).contains(&p0));
        }
        assert!((peak - 4.5).abs() < 0.02, "peak {peak} deg/s");
        assert!(sample_path(&pts, 0.0).2.abs() < 1e-5);
        assert!((sample_path(&pts, 10.0).2 - 30.0).abs() < 1e-4);
    }

    #[test]
    fn monotone_keys_never_overshoot_and_holds_stay_flat() {
        let pts = yaw_pts(&[
            (0.0, -6.0, 0.0),
            (2.0, -6.0, 2.0),
            (4.0, -6.0, 20.0),
            (6.0, -6.0, 20.0),
            (8.0, -6.0, 21.0),
        ]);
        let mut previous = f32::MIN;
        for index in 0..=800 {
            let t = index as f32 * 0.01;
            let (_, pitch, y) = sample_path(&pts, t);
            assert!((pitch + 6.0).abs() < 1e-5);
            assert!(
                y >= previous - 1e-4,
                "yaw reversed at t={t}: {previous} -> {y}"
            );
            assert!((-1e-4..=21.0 + 1e-4).contains(&y), "overshoot {y} at t={t}");
            if (4.0..=6.0).contains(&t) {
                assert!((y - 20.0).abs() < 1e-4, "hold drifted to {y} at t={t}");
            }
            previous = y;
        }
    }

    #[test]
    fn evenly_spaced_keys_pan_at_constant_rate_between_interior_keys() {
        let pts = yaw_pts(&[
            (0.0, -5.0, 0.0),
            (2.0, -5.0, 6.0),
            (4.0, -5.0, 12.0),
            (6.0, -5.0, 18.0),
        ]);
        for index in 0..=200 {
            let t = 2.0 + index as f32 * 0.01;
            let (_, _, y) = sample_path(&pts, t);
            assert!((y - 3.0 * t).abs() < 1e-3, "yaw {y} at t={t}");
        }
    }

    #[test]
    fn interpolation_follows_unwrapped_path_across_many_wraps() {
        let yaws = [-150.0, 150.0, 90.0, 30.0, -30.0, -90.0];
        let keys: Vec<_> = yaws
            .iter()
            .enumerate()
            .map(|(index, &yaw)| (index as f32, 0.0, yaw))
            .collect();
        let pts = yaw_pts(&keys);
        let unwrapped = unwrap_series(&yaws);
        for (index, &u) in unwrapped.iter().enumerate() {
            let (_, _, y) = sample_path(&pts, index as f32);
            assert!(shortest_arc_deg(u, y).abs() < 1e-3);
        }
        let mut previous = sample_path(&pts, 0.0).2;
        for index in 1..=500 {
            let (_, _, y) = sample_path(&pts, index as f32 * 0.01);
            assert!(
                shortest_arc_deg(previous, y) <= 1e-4,
                "turned the long way at sample {index}"
            );
            previous = y;
        }
    }

    #[test]
    fn fixed_dt_advances_deterministically_by_n_times_dt() {
        let dt = 1.0 / 60.0;
        let pts = [
            [0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            [1.0, 60.0, 0.0, 0.0, 0.0, 90.0],
        ];
        for index in 0u32..=60 {
            let sample_time_result = sample_time(index, Some(dt), 999.0);
            assert!((sample_time_result - (index as f32) * dt).abs() < 1e-6);
            let (position, _, yaw) = sample_path(&pts, sample_time_result);
            assert!((position[0] - (index as f32)).abs() < 1e-3);
            assert!(
                (yaw - 90.0 * smoothstep(sample_time_result)).abs() < 1e-2,
                "n={index} yaw={yaw}"
            );
        }
        assert!((sample_time(500, None, 2.75) - 2.75).abs() < 1e-6);
    }

    #[test]
    fn rotation_cells_carry_radians_in_engine_axis_order() {
        let cells = rot_cells(-10.0, 165.5);
        let [x, y, z] = from_vector([cells[0], cells[1], 0, 0]);
        assert!((x - (-0.174_532_9)).abs() < 1e-6, "pitch cell {x}");
        assert_eq!(y, 0.0);
        assert!((z - 2.888_520_5).abs() < 1e-5, "yaw cell {z}");
        assert_eq!(
            cells,
            vector_cells([(-10.0f32).to_radians(), 0.0, 165.5f32.to_radians()])
        );
        let back = rot_deg_from_cells([cells[0], cells[1], 0, 0]);
        assert!((back[0] + 10.0).abs() < 1e-4 && back[1] == 0.0 && (back[2] - 165.5).abs() < 1e-4);
        for deg in [-24.7f32, -15.0, -5.0, 0.0] {
            let rot_cells_result = rot_cells(deg, 0.0);
            let [px, _, _] = from_vector([rot_cells_result[0], rot_cells_result[1], 0, 0]);
            assert_eq!(px, deg.to_radians(), "pitch {deg} deg packed as {px}");
        }
    }

    fn readback_deg(rad: [f32; 3]) -> [f32; 3] {
        let vector_cells_result = vector_cells(rad);
        rot_deg_from_cells([vector_cells_result[0], vector_cells_result[1], 0, 0])
    }

    #[test]
    fn degree_values_fed_as_radians_are_caught_by_readback() {
        let upside_down = readback_deg([0.5752, std::f32::consts::PI, std::f32::consts::PI]);
        let fault = orientation_fault([-10.0, -4.195], None, upside_down)
            .expect("upside-down camera passed");
        assert!(fault.contains("roll"), "{fault}");

        let sky = readback_deg([0.4327, 0.0, 0.0]);
        let fault =
            orientation_fault([-24.7, 70.0], Some([-24.7, 69.9]), sky).expect("sky camera passed");
        assert!(fault.contains("view error"), "{fault}");

        let good = readback_deg([(-10.0f32).to_radians(), 0.0, 2.888_520_5]);
        assert_eq!(orientation_fault([-10.0, 165.5], None, good), None);
    }

    #[test]
    fn orientation_fault_checks_pitch_roll_error_and_finite() {
        assert_eq!(
            orientation_fault([-6.0, 179.5], None, [-6.0, 0.0, -179.8]),
            None
        );
        assert_eq!(
            orientation_fault([-6.0, 10.0], None, [-6.5, 2.0, 25.0]),
            None
        );
        let orientation_fault_result =
            orientation_fault([85.0, 0.0], None, [85.0, 0.0, 0.0]).unwrap();
        assert!(
            orientation_fault_result.contains("pitch"),
            "{orientation_fault_result}"
        );
        let orientation_fault_result =
            orientation_fault([-80.0, 0.0], None, [-80.5, 0.0, 0.0]).unwrap();
        assert!(
            orientation_fault_result.contains("pitch"),
            "{orientation_fault_result}"
        );
        let orientation_fault_result =
            orientation_fault([0.0, 0.0], None, [0.0, 46.0, 0.0]).unwrap();
        assert!(
            orientation_fault_result.contains("roll"),
            "{orientation_fault_result}"
        );
        let orientation_fault_result =
            orientation_fault([0.0, 0.0], None, [0.0, f32::NAN, 0.0]).unwrap();
        assert!(
            orientation_fault_result.contains("unreadable"),
            "{orientation_fault_result}"
        );
        let orientation_fault_result =
            orientation_fault([-10.0, 0.0], None, [-10.0, 0.0, 25.0]).unwrap();
        assert!(
            orientation_fault_result.contains("view error"),
            "{orientation_fault_result}"
        );
        let orientation_fault_result =
            orientation_fault([-10.0, 0.0], None, [-35.0, 0.0, 0.0]).unwrap();
        assert!(
            orientation_fault_result.contains("view error"),
            "{orientation_fault_result}"
        );
    }

    #[test]
    fn orientation_fault_tolerates_one_tick_readback_lag() {
        let actual = [-10.0, 0.0, 15.0];
        assert!(orientation_fault([-10.0, 40.0], None, actual).is_some());
        assert_eq!(
            orientation_fault([-10.0, 40.0], Some([-10.0, 15.0]), actual),
            None
        );
        assert!(orientation_fault([-10.0, 40.0], Some([-10.0, 70.0]), actual).is_some());
    }

    #[test]
    fn view_error_is_great_circle_angle_between_forward_vectors() {
        assert!((view_error_deg([0.0, 0.0], [0.0, 90.0]) - 90.0).abs() < 1e-3);
        assert!((view_error_deg([0.0, 0.0], [0.0, 180.0]) - 180.0).abs() < 1e-3);
        assert!((view_error_deg([-10.0, 0.0], [10.0, 0.0]) - 20.0).abs() < 1e-3);
        assert!((view_error_deg([0.0, 179.0], [0.0, -179.0]) - 2.0).abs() < 1e-3);
        assert!(view_error_deg([89.0, 0.0], [89.0, 90.0]) < 2.0);
    }

    #[test]
    fn orientation_watch_needs_three_ticks_over_a_quarter_second() {
        let mut orientation_watch = OrientationWatch::default();
        assert!(!orientation_watch.observe(0.0, true));
        assert!(!orientation_watch.observe(0.1, true));
        assert!(!orientation_watch.observe(0.2, true));
        assert!(orientation_watch.observe(0.3, true));

        let mut orientation_watch = OrientationWatch::default();
        assert!(!orientation_watch.observe(0.0, true));
        assert!(!orientation_watch.observe(0.5, true));
        assert!(orientation_watch.observe(0.6, true));

        let mut orientation_watch = OrientationWatch::default();
        assert!(!orientation_watch.observe(0.0, true));
        assert!(!orientation_watch.observe(0.1, true));
        assert!(!orientation_watch.observe(0.2, false));
        assert!(!orientation_watch.observe(0.3, true));
        assert!(!orientation_watch.observe(0.4, true));
        assert!(!orientation_watch.observe(0.5, true));
        assert!(orientation_watch.observe(0.6, true));
    }

    #[test]
    fn rot_line_reports_target_and_actual_in_degrees() {
        let text_line = rot_line([-10.0, 165.5], [-10.04, 0.0, 165.46]);
        assert!(
            text_line.starts_with(
                "rot_target_deg=(-10.0,0.0,165.5) rot_actual_deg=(-10.0,0.0,165.5) err_deg="
            ),
            "{text_line}"
        );
    }

    #[test]
    fn cadence_clock_smooths_jittered_ticks() {
        let mut cadence_clock = CadenceClock::default();
        let mut wall = 0.0;
        let mut ts = Vec::new();
        for index in 0..600 {
            let dt = if index % 2 == 0 { 0.010 } else { 0.0233 };
            wall += dt;
            ts.push(cadence_clock.advance(1, dt, wall));
        }
        let steps: Vec<f32> = ts.windows(2).map(|pair| pair[1] - pair[0]).collect();
        let tail = &steps[300..];
        let low = tail.iter().cloned().fold(f32::MAX, f32::min);
        let high = tail.iter().cloned().fold(f32::MIN, f32::max);
        assert!(
            high - low < 0.0045,
            "step spread {low}..{high} vs raw 0.010..0.0233"
        );
        assert!(
            (ts.last().unwrap() - wall).abs() < 0.02,
            "drifted {} vs {wall}",
            ts.last().unwrap()
        );
    }

    #[test]
    fn cadence_clock_counts_missed_frames_and_stays_monotone() {
        let mut cadence_clock = CadenceClock::default();
        let mut wall = 0.0;
        let mut previous = 0.0;
        for _ in 0..240 {
            wall += 1.0 / 60.0;
            previous = cadence_clock.advance(1, 1.0 / 60.0, wall);
        }
        wall += 2.0 / 60.0;
        let advance_result = cadence_clock.advance(2, 2.0 / 60.0, wall);
        assert!(
            ((advance_result - previous) - 2.0 / 60.0).abs() < 0.002,
            "double step {}",
            advance_result - previous
        );

        wall += 0.25;
        let hitch = cadence_clock.advance(1, 0.25, wall);
        assert!(
            hitch > advance_result && hitch - advance_result < 0.1,
            "hitch step {}",
            hitch - advance_result
        );
        let mut latest = hitch;
        for _ in 0..120 {
            wall += 1.0 / 60.0;
            let following = cadence_clock.advance(1, 1.0 / 60.0, wall);
            assert!(following >= latest);
            latest = following;
        }
        assert!(
            (latest - wall).abs() < 0.01,
            "did not reconverge: {latest} vs {wall}"
        );

        let back = cadence_clock.advance(1, 1.0 / 60.0, latest - 5.0);
        assert!(back >= latest);
        let first = CadenceClock::default().advance(1, f32::NAN, f32::NAN);
        assert!((first - 1.0 / 60.0).abs() < 1e-6);
    }

    #[test]
    fn frame_gap_counts_skipped_engine_frames() {
        assert_eq!(frame_gap(None, 500), 1);
        assert_eq!(frame_gap(Some(499), 500), 1);
        assert_eq!(frame_gap(Some(497), 500), 3);
        assert_eq!(frame_gap(Some(500), 500), 1);
        assert_eq!(frame_gap(Some(u32::MAX), 1), 2);
        assert_eq!(frame_gap(Some(10), 1_000_000), MAX_FRAME_GAP);
        assert_eq!(missed_frames_line(5, 95), "missed_frames 5/100 (5.0%)");
        assert_eq!(missed_frames_line(0, 0), "missed_frames 0/0 (0.0%)");
    }

    #[test]
    fn adherence_permille_math_tolerates_pipeline_lag_and_penalizes_drift() {
        let target = [100.0, 200.0, 30.0];
        let previous = [98.0, 200.0, 30.0];

        // Exact match -> 1000.
        assert_eq!(
            frame_adherence_permille(target, Some(previous), target),
            1000
        );
        // Within 0.25m tolerance -> 1000.
        assert_eq!(
            frame_adherence_permille(target, None, [100.2, 200.0, 30.0]),
            1000
        );
        // 1-frame render lag matching previous target -> 1000.
        assert_eq!(
            frame_adherence_permille(target, Some(previous), previous),
            1000
        );
        // Halfway drift (0.25 + 2.5 = 2.75m) -> 500.
        assert_eq!(
            frame_adherence_permille(target, None, [102.75, 200.0, 30.0]),
            500
        );
        // Hijacked far away (>= 5.25m) -> 0.
        assert_eq!(
            frame_adherence_permille(target, Some(previous), [120.0, 200.0, 30.0]),
            0
        );
        // Non-finite -> 0.
        assert_eq!(
            frame_adherence_permille(target, None, [f32::NAN, 0.0, 0.0]),
            0
        );

        // Running average across 10 frames: 9 perfect + 1 hijacked = 900.
        let mut tracker = ZoneAdherence::default();
        for _ in 0..9 {
            tracker.record(target, None, target);
        }
        assert_eq!(tracker.record(target, None, [500.0, 0.0, 0.0]), 900);
    }

    #[test]
    fn frame_numbers_computes_avg_low_median_p99_and_worst() {
        let mut frames = vec![10.0_f32; 198];
        frames.extend([50.0, 50.0]);
        let (average, low, worst, median, p99) = frame_numbers(&frames);
        assert!((average - 200.0 * 1000.0 / 2080.0).abs() < 0.01);
        assert!((low - 20.0).abs() < 0.01);
        assert!((worst - 50.0).abs() < 0.01);
        assert!((median - 10.0).abs() < 0.01);
        assert!((p99 - 10.0).abs() < 0.01);
    }

    #[test]
    fn parse_route_strips_utf8_bom() {
        let source = "\u{feff}route bom_route\nzone z0\npoint 0 1 2 3 0 0\npoint 5 4 5 6 0 90\n";
        let this_route = parse_route(source).expect("BOM-prefixed route must parse");
        assert_eq!(this_route.name, "bom_route");
        assert_eq!(this_route.zones.len(), 1);
        assert_eq!(this_route.zones[0].name, "z0");
        assert!((this_route.zones[0].seconds - 5.0).abs() < 1e-4);
    }

    #[test]
    fn parse_route_accepts_float_clock_values() {
        let source = r#"
            route float_clock_route
            zone z0
            clock 12.0
            clock 2.5 18.0
            clock 20.0 30.0 45.0
            clock 4.0 23.0 59.0 15.0
            point 0 0 0 0 0 0
            point 6 10 0 0 0 0
        "#;
        let route = parse_route(source).expect("float clock values must parse");
        let clocks = &route.zones[0].clock;
        assert_eq!(clocks.len(), 4);
        assert_eq!(
            (clocks[0].hour, clocks[0].minute, clocks[0].second),
            (12, 0, 0)
        );
        assert_eq!(
            (clocks[1].hour, clocks[1].minute, clocks[1].second),
            (20, 30, 45)
        );
        assert!((clocks[2].at_sec - 2.5).abs() < 1e-4);
        assert_eq!(
            (clocks[2].hour, clocks[2].minute, clocks[2].second),
            (18, 0, 0)
        );
        assert!((clocks[3].at_sec - 4.0).abs() < 1e-4);
        assert_eq!(
            (clocks[3].hour, clocks[3].minute, clocks[3].second),
            (23, 59, 15)
        );
        // Non-integral fractional clock hour must still be rejected.
        let bad_source = "zone z0\nclock 12.5\npoint 0 0 0 0 0 0\npoint 1 1 0 0 0 0\n";
        assert!(parse_route(bad_source).is_err());
    }

    static ROUTE_GLOBALS: Mutex<()> = Mutex::new(());

    fn one_zone_state() -> State {
        let route = parse_route("zone z0\npoint 0 1 2 3 0 0\npoint 2 4 5 6 0 0\n").unwrap();
        let mut current_state = State::new(route);
        current_state.ped = [1, 2];
        current_state
    }

    #[test]
    fn cam_create_failure_sets_route_error_and_cleans_state() {
        let _globals = ROUTE_GLOBALS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        assert!(validate_created_cam(None).is_err());
        assert!(validate_created_cam(Some(0)).is_err());
        assert!(validate_created_cam(Some(u64::from(u32::MAX))).is_err());
        assert!(validate_created_cam(Some(u64::MAX)).is_err());
        assert!(validate_created_cam(Some((-7i32) as u32 as u64)).is_err());
        assert_eq!(validate_created_cam(Some(42)), Ok(42));

        let mut s = one_zone_state();
        ACTIVE.store(true, Ordering::Release);
        qa_remote::set_route_state(qa_remote::ROUTE_WAIT_WORLD, 0, 1000, 0);
        unsafe { enter_zone(0, &mut s, 0, Instant::now()) };
        assert!(!active(), "cam-create failure must disable bench_route");
        assert_eq!(qa_remote::route_phase(), qa_remote::ROUTE_ERROR);
        assert!(matches!(s.phase, Phase::Done));
        assert_eq!(s.cam, 0);
    }

    #[test]
    fn cam_handle_masks_upper_32_bits_like_frontier() {
        assert_eq!(cam_handle(0xDEAD_BEEF_0000_002A), 0x2A);
        assert_eq!(validate_created_cam(Some(0xDEAD_BEEF_0000_002A)), Ok(0x2A));
        assert_eq!(
            validate_created_cam(Some(0x0000_0001_7FFF_FFFF)),
            Ok(0x7FFF_FFFF)
        );
        assert!(validate_created_cam(Some(0xFFFF_FFFF_0000_0000)).is_err());
        assert!(validate_created_cam(Some(0x1234_5678_FFFF_FFFF)).is_err());
        assert!(!is_valid_cam_handle(0x1_0000_002A));
        assert!(is_valid_cam_handle(0x2A));
    }

    #[test]
    fn election_ignores_transient_scripts_and_follows_the_persistent_owner() {
        let mut election = Election::default();
        for index in 0..60 {
            assert!(!election.accepts(index, 10));
            if index % 2 == 0 {
                assert!(!election.accepts(index, 11));
            }
            if index == 7 {
                assert!(!election.accepts(index, 99));
            }
        }
        assert!(!election.accepts(60, 11));
        assert!(election.accepts(60, 10));
        for index in 61..150 {
            assert!(!election.accepts(index, 11), "frame {index}");
            assert!(!election.accepts(index, 99), "frame {index}");
            assert!(election.accepts(index, 10), "frame {index}");
        }
    }

    #[test]
    fn election_replaces_an_owner_silent_for_ninety_frames() {
        let mut election = Election::default();
        for index in 0..=60 {
            let _ = election.accepts(index, 10);
        }
        assert!(election.accepts(60, 10));
        for index in 61..150 {
            assert!(!election.accepts(index, 11), "frame {index}");
        }
        for index in 150..210 {
            assert!(!election.accepts(index, 11), "frame {index}");
        }
        assert!(election.accepts(210, 11));
        assert!(election.accepts(211, 11));
        assert!(!election.accepts(211, 10));
    }

    #[test]
    fn election_times_out_thirty_seconds_after_the_first_tick_without_an_owner() {
        let _globals = ROUTE_GLOBALS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut s = one_zone_state();
        // Route loading can precede the first script tick by more than the timeout.
        let begin = s.epoch + Duration::from_secs(60);
        ACTIVE.store(true, Ordering::Release);
        qa_remote::set_route_state(qa_remote::ROUTE_WAIT_WORLD, 0, 1000, 0);

        // A zero base makes the native frame counter unavailable.
        assert!(!unsafe { elect_owner(0, &mut s, begin) });
        assert_eq!(s.election_started, Some(begin));
        let before_deadline = begin + Duration::from_millis(29_999);
        assert!(!unsafe { elect_owner(0, &mut s, before_deadline) });
        assert!(active());
        assert_eq!(qa_remote::route_phase(), qa_remote::ROUTE_WAIT_WORLD);

        let deadline = begin + Duration::from_secs(30);
        assert!(!unsafe { elect_owner(0, &mut s, deadline) });
        assert!(!active());
        assert_eq!(qa_remote::route_phase(), qa_remote::ROUTE_ERROR);
        assert!(matches!(s.phase, Phase::Done));
    }

    #[test]
    fn owner_change_recreates_in_settle_and_fails_mid_flight() {
        let current_time = Instant::now();
        assert_eq!(
            owner_change_action(&Phase::WaitWorld {
                shown_since: None,
                shown_frames: 0
            }),
            OwnerChange::Keep
        );
        assert_eq!(owner_change_action(&Phase::Done), OwnerChange::Keep);
        assert_eq!(
            owner_change_action(&Phase::Settle {
                zone: 0,
                started: current_time,
                settle_frames: 0,
                settle_sec: 3.0
            }),
            OwnerChange::RecreateCamera
        );
        assert_eq!(
            owner_change_action(&Phase::Fly {
                zone: 0,
                started: current_time,
                frame_idx: 5
            }),
            OwnerChange::FailRoute
        );
    }

    #[test]
    fn takeover_watch_reasserts_then_fails_when_stuck_far_for_two_seconds() {
        let mut takeover_watch = TakeoverWatch::default();
        assert_eq!(
            takeover_watch.observe(Some(9_000.0), None, 0.0),
            Takeover::Reassert
        );
        assert_eq!(
            takeover_watch.observe(Some(9_000.0), None, 0.1),
            Takeover::Waiting
        );
        assert_eq!(
            takeover_watch.observe(Some(9_000.0), None, 0.3),
            Takeover::Reassert
        );
        assert_eq!(
            takeover_watch.observe(Some(9_000.0), None, 1.99),
            Takeover::Reassert
        );
        assert_eq!(
            takeover_watch.observe(Some(9_000.0), None, 2.0),
            Takeover::Failed
        );

        let mut unreadable = TakeoverWatch::default();
        assert_eq!(unreadable.observe(None, None, 0.0), Takeover::Reassert);
        assert_eq!(
            unreadable.observe(Some(f32::NAN), None, 1.0),
            Takeover::Reassert
        );
        assert_eq!(unreadable.observe(None, None, 2.5), Takeover::Failed);
    }

    #[test]
    fn takeover_watch_accepts_a_late_takeover_and_never_fails_inside_fifty_metres() {
        let mut takeover_watch = TakeoverWatch::default();
        assert_eq!(
            takeover_watch.observe(Some(9_000.0), None, 0.0),
            Takeover::Reassert
        );
        assert_eq!(
            takeover_watch.observe(Some(24.9), None, 1.5),
            Takeover::Taken
        );
        assert_eq!(
            takeover_watch.observe(Some(9_000.0), None, 1.6),
            Takeover::Reassert
        );
        assert_eq!(
            takeover_watch.observe(Some(9_000.0), None, 3.5),
            Takeover::Reassert
        );
        assert_eq!(
            takeover_watch.observe(Some(9_000.0), None, 3.7),
            Takeover::Failed
        );

        let mut near = TakeoverWatch::default();
        for index in 0..100 {
            assert_ne!(
                near.observe(Some(40.0), None, index as f32 * 0.1),
                Takeover::Failed
            );
        }
        assert_eq!(near.observe(Some(0.5), None, 10.0), Takeover::Taken);
    }

    #[test]
    fn focus_waits_for_takeover_and_clears_when_the_script_camera_stops_rendering() {
        let mut one_zone_state_result = one_zone_state();
        let mut calls = Vec::new();
        let mut record =
            |native: Native, arguments: &[u64]| calls.push((native.rva, arguments.to_vec()));
        let position = [1.0, 2.0, 3.0];
        let vel = [4.0, 5.0, 6.0];

        // The gameplay camera is nearby throughout, even when the script camera is off.
        for (current_time, rendering, expected) in [
            (0.0, false, Takeover::Reassert),
            (0.1, true, Takeover::Taken),
            (0.2, false, Takeover::Reassert),
            (0.3, false, Takeover::Waiting),
        ] {
            let takeover =
                one_zone_state_result
                    .takeover
                    .observe(Some(5.0), Some(rendering), current_time);
            assert_eq!(takeover, expected);
            one_zone_state_result.update_focus(
                takeover == Takeover::Taken,
                position,
                vel,
                &mut record,
            );
            assert_eq!(one_zone_state_result.taken, rendering);
        }
        let vector_cells_result = vector_cells(position);
        let result = vector_cells(vel);
        assert_eq!(
            calls,
            vec![
                (
                    SET_FOCUS_POS_AND_VEL.rva,
                    vec![
                        vector_cells_result[0],
                        vector_cells_result[1],
                        result[0],
                        result[1]
                    ]
                ),
                (CLEAR_FOCUS.rva, vec![]),
            ],
        );
    }

    #[test]
    fn fixed_dt_settle_can_keep_counting_frames_past_the_takeover_deadline() {
        let mut one_zone_state_result = one_zone_state();
        one_zone_state_result.route.fixed_dt = Some(1.0 / 60.0);
        let settle_sec = 3.0;
        let wall = 20.0;
        assert!(sample_time(60, one_zone_state_result.route.fixed_dt, wall) < settle_sec);
        assert!(one_zone_state_result.settle_takeover_expired(wall, settle_sec));
        one_zone_state_result.taken = true;
        assert!(!one_zone_state_result.settle_takeover_expired(wall, settle_sec));
        assert!(sample_time(181, one_zone_state_result.route.fixed_dt, wall) >= settle_sec);
    }

    #[test]
    fn takeover_failure_cleans_up_and_reports_rendered_and_target() {
        let _globals = ROUTE_GLOBALS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut s = one_zone_state();
        s.cam = 42;
        s.owner = Some(7);
        let t0 = Instant::now();
        s.epoch = t0;
        s.phase = Phase::Settle {
            zone: 0,
            started: t0,
            settle_frames: 0,
            settle_sec: 3.0,
        };
        ACTIVE.store(true, Ordering::Release);
        qa_remote::set_route_state(qa_remote::ROUTE_SETTLE, 0, 1000, 0);
        let lucia = Some([1628.7, 126.9, 3.1]);
        let target = [-2054.0, -5476.0, 40.0];

        let claimed = unsafe { watch_takeover(0, &mut s, t0, target, [0.0; 2], [0.0; 3], lucia) };
        assert!(!claimed);
        assert!(active(), "one far frame only re-asserts");
        assert_eq!(s.cam, 42);

        let later = t0 + std::time::Duration::from_millis(2_100);
        let claimed =
            unsafe { watch_takeover(0, &mut s, later, target, [0.0; 2], [0.0; 3], lucia) };
        assert!(!claimed);
        assert!(!active(), "a camera stuck far away must stop the route");
        assert_eq!(qa_remote::route_phase(), qa_remote::ROUTE_ERROR);
        assert!(matches!(s.phase, Phase::Done));
        assert_eq!(s.cam, 0);

        let diagnostics = CamDiag {
            thread_id: 7,
            cam_handle: 42,
            exists: Some(true),
            active: Some(true),
            rendering: Some(false),
            rendered: lucia,
            target,
        };
        let reason = takeover_failure_reason(&diagnostics);
        assert!(
            reason.starts_with("camera failed to take over: "),
            "{reason}"
        );
        for piece in [
            "thread_id=7",
            "cam_handle=0x2a",
            "rendering=0",
            "rendered=(1628.7,126.9,3.1)",
            "target=(-2054.0,-5476.0,40.0)",
            "err_m=6",
        ] {
            assert!(reason.contains(piece), "{piece} missing from {reason}");
        }
        let unknown = CamDiag {
            rendered: None,
            exists: None,
            ..diagnostics
        };
        let reason = takeover_failure_reason(&unknown);
        assert!(
            reason.contains("rendered=unreadable")
                && reason.contains("err_m=?")
                && reason.contains("exists=?"),
            "{reason}"
        );
    }

    #[test]
    fn camera_telemetry_publishes_the_rendered_position_not_the_target() {
        let _globals = ROUTE_GLOBALS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let rendered = [1628.7, 126.9, 3.1];
        rendered_camera_telemetry(Some(rendered), 12.0, 50.0);
        assert_eq!(qa_remote::camera_pos(), rendered);
        rendered_camera_telemetry(None, 12.0, 50.0);
        assert_eq!(
            qa_remote::camera_pos(),
            rendered,
            "an unreadable camera must not publish a made-up position"
        );
        rendered_camera_telemetry(Some([f32::NAN, 0.0, 0.0]), 12.0, 50.0);
        assert_eq!(qa_remote::camera_pos(), rendered);
    }
}
