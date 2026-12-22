//! The small performance panel, painted: the frame thread only records frame times ([`frame`]); a
//! thread of its own paints the panel twice a second (GDI, Windows' own fonts) into a picture the
//! overlay blends over the output. The drawing is the author's own, ported from his panels for
//! Painted HUD overlay (`painted/*`).

mod canvas;
mod paint;
mod small;

use super::Painter;
use super::hide_corner;
use super::panels;
use super::perf;
use super::perf::Size;
use super::show_painted_in_corner;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::Builder;
use std::time::{Duration, Instant};

use paint::Snapshot;

/// How often the panel is painted anew.
const EVERY: Duration = Duration::from_millis(500);
/// What the 1 % low is of.
const MINUTE_MS: f64 = 60_000.0;
/// After the panel opens, frames are not counted for this long (the first frames after a load or
/// a switch are not the game's usual ones).
const WARM_MS: f64 = 2000.0;
/// The shortest while a rate is figured over.
const MIN_RATE_MS: f64 = 100.0;

/// The output's size the panel was last asked for, as `width << 32 | height` (0: not yet).
static OUTPUT: AtomicU64 = AtomicU64::new(0);

/// The frames recorded while the panel shows.
struct Recorder {
    start: Instant,
    /// The last minute's counted frames: when each ended (ms since `start`) and its time.
    minute: VecDeque<(f64, f32)>,
    /// The presents' count and the time at the last paint, and the title's frames since.
    counts: (u64, f64, u32),
    last_paint: f64,
    /// When the last frame was noted.
    last_frame: Option<Instant>,
    to_paint: Sender<Snapshot>,
}

static RECORDER: Mutex<Option<Recorder>> = Mutex::new(None);

/// One of the title's frames reached the host's present, while the small panel shows.
pub(super) fn frame(presents: u64) {
    let mut retained = RECORDER.lock().unwrap_or_else(|error| error.into_inner());
    // The size is read again under the lock that hiding the panel takes: a present that read it
    // before F9 turned the panel off must not make a record (and a thread) anew.
    if perf::size() != Size::Small {
        return;
    }
    let or_insert_with = retained.get_or_insert_with(|| Recorder {
        start: Instant::now(),
        minute: VecDeque::new(),
        counts: (presents, 0.0, 0),
        last_paint: -1e9,
        last_frame: None,
        to_paint: painter(),
    });
    let location = Instant::now();
    let current_time = location.duration_since(or_insert_with.start).as_secs_f64() * 1000.0;
    // (The time since the last frame: none at the first.)
    let millis = or_insert_with
        .last_frame
        .replace(location)
        .map_or(0.0, |latest| {
            location.duration_since(latest).as_secs_f32() * 1000.0
        });
    or_insert_with.counts.2 += 1;
    if millis > 0.0 && current_time >= WARM_MS {
        or_insert_with.minute.push_back((current_time, millis));
        while or_insert_with
            .minute
            .front()
            .is_some_and(|value| current_time - value.0 > MINUTE_MS)
        {
            or_insert_with.minute.pop_front();
        }
    }
    // (Not at the first frames: a rate over a few milliseconds is not one.)
    if current_time - or_insert_with.last_paint < EVERY.as_secs_f64() * 1000.0
        || current_time - or_insert_with.counts.1 < MIN_RATE_MS
    {
        return;
    }
    or_insert_with.last_paint = current_time;
    let snapshot = or_insert_with.snapshot(current_time, presents);
    let _ = or_insert_with.to_paint.send(snapshot);
}

/// F9 or the menu changed the panel's size to `size`: the record goes with the panel.
pub(super) fn sized(size: Size) {
    // Under the record's lock, with the painting thread's showing the picture: what it paints for
    // the size left is not shown after this.
    let mut retained = RECORDER.lock().unwrap_or_else(|error| error.into_inner());
    if size != Size::Small {
        *retained = None;
    }
    if size == Size::Off {
        hide_corner();
    }
}

impl Recorder {
    fn snapshot(&mut self, current_time: f64, presents: u64) -> Snapshot {
        // Rates over the last paint's while.
        let (presents0, at0, frames) = self.counts;
        let seconds = ((current_time - at0) / 1000.0).max(0.001);
        let title = f64::from(frames) / seconds;
        let screen = (presents - presents0) as f64 / seconds;
        self.counts = (presents, current_time, 0);
        let lows = perf::frame_lows(self.minute.iter().map(|this_minute| this_minute.1));
        let (times, _, amd, streamline) = perf::generation();
        let (_, height) = output();
        Snapshot {
            fps: title,
            frame_ms: if title > 0.0 { 1000.0 / title } else { 0.0 },
            low1_fps: lows.map_or(0.0, |[millis, _, _]| 1000.0 / f64::from(millis)),
            generation: (times, amd),
            // (Through Streamline our presents are the title's: the generated ones are its own.)
            screen_fps: if times > 1 && streamline {
                title * f64::from(times)
            } else if times > 1 {
                screen
            } else {
                title
            },
            counted: lows.is_some(),

            height,
        }
    }
}

fn output() -> (u32, u32) {
    match OUTPUT.load(Ordering::Relaxed) {
        0 => (1920, 1080),
        v => ((v >> 32) as u32, v as u32),
    }
}

/// A painted picture: its size and straight-alpha pixels.
type Strip = Arc<(u32, u32, Vec<[u8; 4]>)>;

/// Starts the painting thread; it ends when the recorder (the sender) goes.
fn painter() -> Sender<Snapshot> {
    let (destination, origin) = mpsc::channel::<Snapshot>();
    let _ = Builder::new()
        .name("velo-perf-panel".into())
        .spawn(move || paint_loop(origin));
    destination
}

#[inline(never)]
fn paint_loop(receiver: Receiver<Snapshot>) {
    while let Ok(mut s) = receiver.recv() {
        // Only the newest.
        while let Ok(newer) = receiver.try_recv() {
            s = newer;
        }
        if RECORDER
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_none()
        {
            continue;
        }
        let mut canvas = small::paint(&s, s.height);
        shade(&mut canvas.px, canvas.w, |_| 0.9 * panels::opacity());
        let strip = Arc::new((canvas.w, canvas.h, straight(&canvas.px)));
        // Under the record's lock, which a change of size takes: a picture made as the panel is
        // hidden is not shown after.
        let retained = RECORDER.lock().unwrap_or_else(|error| error.into_inner());
        if retained.is_some() && perf::size() == Size::Small {
            show_painted_in_corner(shows(strip));
        }
    }
}

/// The background's colour gradient under a premultiplied picture `w` wide, `strength(row)` (0 to
/// 1) at each row.
fn shade(raw_bytes: &mut [u8], w: u32, strength: impl Fn(usize) -> f32) {
    // The colour chosen in the menu, at the picture's corners (top left, top right, bottom left,
    // bottom right).
    let colour = panels::background();
    let table_rows = raw_bytes.len() / (w as usize * 4).max(1);
    for (index, table_row) in raw_bytes.chunks_exact_mut((w * 4) as usize).enumerate() {
        let clamp_result = strength(index).clamp(0.0, 1.0);
        if clamp_result <= 0.0 {
            continue;
        }
        let fy = index as f32 / table_rows.max(2).saturating_sub(1) as f32;
        for (x, p) in table_row.chunks_exact_mut(4).enumerate() {
            let fx = x as f32 / w.max(2).saturating_sub(1) as f32;
            let a = f32::from(p[3]) / 255.0;
            let under = clamp_result * (1.0 - a);
            for this_index in 0..3 {
                let top =
                    colour[0][this_index] + (colour[1][this_index] - colour[0][this_index]) * fx;
                let bottom =
                    colour[2][this_index] + (colour[3][this_index] - colour[2][this_index]) * fx;
                let location = top + (bottom - top) * fy;
                p[this_index] = (f32::from(p[this_index]) + under * location)
                    .round()
                    .min(255.0) as u8;
            }
            p[3] = ((a + under) * 255.0).round() as u8;
        }
    }
}

/// Premultiplied RGBA bytes as straight-alpha pixels.
fn straight(raw_bytes: &[u8]) -> Vec<[u8; 4]> {
    raw_bytes
        .chunks_exact(4)
        .map(|chunk| {
            let a = chunk[3];
            if a == 0 {
                [0, 0, 0, 0]
            } else {
                let un = |number: u8| {
                    ((u32::from(number) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8
                };
                [un(chunk[0]), un(chunk[1]), un(chunk[2]), a]
            }
        })
        .collect()
}

/// A painter for the overlay giving `strip`, if it was painted for that output.
fn shows(strip: Strip) -> Painter {
    let painted_for = output();
    Arc::new(move |w, h| {
        OUTPUT.store((u64::from(w) << 32) | u64::from(h), Ordering::Relaxed);
        // (Whether it fits is the overlay's to say, once squeezed as the picture is.)
        ((w, h) == painted_for && strip.1 > 0).then(|| (strip.0, strip.1, strip.2.clone()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// A recorder with `frames` counted frames in its last minute, as 10 ms ones.
    fn recorder_with(frames: usize) -> Recorder {
        let (to_paint, _) = mpsc::channel();
        Recorder {
            start: Instant::now(),
            minute: (0..frames).map(|index| (index as f64, 10.0)).collect(),
            counts: (0, 0.0, 0),
            last_paint: -1e9,
            last_frame: None,
            to_paint,
        }
    }

    /// The 1 % low is shown from 100 frames and includes the whole slow tail.
    #[test]
    fn low_needs_enough_frames() {
        assert!(!recorder_with(0).snapshot(1000.0, 0).counted);
        assert!(!recorder_with(1).snapshot(1000.0, 0).counted);
        assert!(!recorder_with(99).snapshot(1000.0, 0).counted);
        assert!(recorder_with(100).snapshot(1000.0, 0).counted);
        let mut recorder_with_result = recorder_with(200);
        recorder_with_result.minute[0].1 = 90.0;
        assert_eq!(recorder_with_result.snapshot(2000.0, 0).low1_fps, 20.0);
    }

    /// The panel over a grey picture, at several screens' sizes, written where
    /// `VELO_PANEL_PICTURES` says (nothing is written without it).
    #[test]
    fn pictures() {
        let Some(folder) = std::env::var_os("VELO_PANEL_PICTURES") else {
            return;
        };
        for (w, h) in [
            (1280u32, 720u32),
            (1920, 1080),
            (2560, 1440),
            (3840, 2160),
            (2560, 1600),
        ] {
            let snapshot = Snapshot {
                fps: 60.0,
                frame_ms: 16.7,
                low1_fps: 56.0,
                generation: (2, false),
                screen_fps: 120.0,
                counted: true,
                height: h,
            };
            let mut canvas = small::paint(&snapshot, h);
            shade(&mut canvas.px, canvas.w, |_| {
                0.9 * super::super::panels::opacity()
            });
            let displayed = straight(&canvas.px);
            let mut px = vec![[70u8, 80, 90]; (w * h) as usize];
            let (x0, y0) =
                super::super::panels::place((canvas.w, canvas.h), (w, h), (14 * h).div_ceil(941));
            for index in 0..canvas.h.min(h.saturating_sub(y0)) {
                for this_index in 0..canvas.w.min(w.saturating_sub(x0)) {
                    let [r, g, b, a] = displayed[(index * canvas.w + this_index) as usize];
                    let d = &mut px[((y0 + index) * w + x0 + this_index) as usize];
                    let mix = |number: u8, this_number: u8| {
                        ((u32::from(this_number) * u32::from(a)
                            + u32::from(number) * (255 - u32::from(a)))
                            / 255) as u8
                    };
                    *d = [mix(d[0], r), mix(d[1], g), mix(d[2], b)];
                }
            }
            let mut raw_bytes = format!("P6 {w} {h} 255\n").into_bytes();
            raw_bytes.extend(px.iter().flatten());
            std::fs::write(
                std::path::Path::new(&folder).join(format!("small-{w}x{h}.ppm")),
                raw_bytes,
            )
            .expect("written");
        }
    }
}
