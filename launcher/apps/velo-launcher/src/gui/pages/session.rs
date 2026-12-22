//! What the launcher shows while the game starts and after it crashes.

use crate::gui::{skin::*, *};

const SHADERS_SHOWN: usize = 4;

impl AppState {
    pub(crate) fn launching_view(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let mut phase = "Finishing".to_string();
        let mut fraction = Some(1.);
        let mut notice = String::new();
        if let Some(launch) = &self.launch {
            let carried = match launch.progress {
                None => self.carry_status(),
                Some(_) => None,
            };
            phase = carried.unwrap_or_else(|| launch.phase());
            fraction = launch.fraction();
            if let Some(progress) = &launch.progress {
                notice = progress.message.clone();
            }
        }
        let (left, w) = (x + LEFT, 720.);
        write(painter, "Starting the game", left, y + 290., 42., INK);
        line(painter, &phase, left, y + 336., w, 19., MUTED);
        let sweep = if fraction.is_none() { self.sweep() } else { 0. };
        meter(
            painter,
            Rect::new(left, y + 366., w, 8.),
            fraction,
            sweep,
            INK,
        );
        line(painter, &notice, left, y + 408., w - 80., BODY, MUTED);
        if let Some(finished) = fraction {
            let contents = format!("{:.0}%", finished * 100.);
            painter.text_right(&contents, left + w, y + 408., face(BODY), INK, true);
        }
        painter.wrap(
            "The launcher minimizes when the game window opens and comes back when you quit.",
            left,
            y + 452.,
            w,
            face(BODY),
            MUTED,
        );
        self.plain(
            painter,
            CANCEL,
            Rect::new(left, y + 506., 160., 48.),
            "Cancel",
        );
    }

    pub(crate) fn crash_view(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let Some(crash) = self.crash.clone() else {
            return;
        };
        let left = x + LEFT;
        write(
            painter,
            "The game closed unexpectedly",
            left,
            y + 66.,
            18.,
            FAULT,
        );
        line(painter, &crash.title, left, y + 112., WIDTH, 32., INK);
        let code = format!("Exit code {}", crash.code_hex);
        write(painter, &code, left, y + 146., BODY, MUTED);
        let mut top = painter.wrap(&crash.summary, left, y + 190., WIDTH, face(BODY), INK) + 30.;
        let hashes = &crash.faulting_pipelines;
        if !hashes.is_empty() {
            write(painter, "Shaders in flight", left, top, BODY, CAUTION);
            let total = hashes.len().min(SHADERS_SHOWN);
            let mut displayed = hashes[..total].join("  ");
            if hashes.len() > total {
                displayed.push_str(&format!("  +{} more", hashes.len() - total));
            }
            painter.text(&displayed, left, top + 26., face(BODY), INK, true);
            top += 58.;
        }
        let w = (WIDTH - 24.) / 3.;
        for (index, fix) in self.crash_fixes().iter().enumerate() {
            let (column, table_row) = ((index % 3) as f32, (index / 3) as f32);
            let area = Rect::new(left + column * (w + 12.), top + table_row * 60., w, 48.);
            let best = fix.recommended(&crash);
            self.choice(painter, CRASH + index as u32, area, fix.label(), best);
        }
    }
}
