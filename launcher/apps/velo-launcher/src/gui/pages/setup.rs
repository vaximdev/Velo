//! First run: choose the game, pick a preset, play.

use crate::gui::{skin::*, widgets::Tone, *};

const STEPS: [&str; 3] = ["Game", "Quality", "Play"];
const FOOT: f32 = 690.;

impl AppState {
    /// Takes the navigation rail's place until setup is finished.
    pub(crate) fn setup_steps(&mut self, painter: &mut Painter, x: f32, y: f32, current: u8) {
        for (index, name) in STEPS.iter().enumerate() {
            let top = y + 116. + index as f32 * 44.;
            let step = index as u8 + 1;
            let ink = if step == current { INK } else { MUTED };
            let cy = top + 20.;
            if step < current {
                painter.check(x + 24., cy - 8., 14., GOOD);
            } else {
                let number = step.to_string();
                painter.text_center(&number, x + 31., cy + 6., face(BODY), ink);
            }
            if step == current {
                painter.rect(Rect::new(x + 10., top + 8., 4., 24.), INK, 2.);
            }
            write(painter, name, x + 50., cy + 6., BODY, ink);
        }
    }

    pub(crate) fn setup(&mut self, painter: &mut Painter, x: f32, y: f32, step: u8) {
        let left = x + LEFT;
        let first = step == 1 && !self.cfg.meta.setup_done;
        match step {
            1 => self.setup_game(painter, left, y),
            2 => self.setup_quality(painter, left, y),
            _ => self.setup_play(painter, left, y),
        }
        let back = if first { "Quit" } else { "‹ Back" };
        self.plain(painter, BACK, Rect::new(left, y + FOOT, 140., 54.), back);
        if step <= 2 {
            let following = Rect::new(left + WIDTH - 180., y + FOOT, 180., 54.);
            self.button(painter, NEXT, following, "Next", Tone::Lead);
        }
    }

    fn setup_heading(painter: &mut Painter, left: f32, y: f32, title: &str, detail: &str) {
        write(painter, title, left, y + 90., 38., INK);
        line(painter, detail, left, y + 126., WIDTH, 17., MUTED);
    }

    fn setup_game(&mut self, painter: &mut Painter, left: f32, y: f32) {
        let titles = self.titles.clone();
        let detail = if titles.is_empty() {
            "No game found automatically. Browse to the folder that holds the game."
        } else {
            "These folders were found on this PC."
        };
        Self::setup_heading(painter, left, y, "Choose your game", detail);
        let chosen = self.game.as_deref().and_then(Path::parent);
        let chosen = chosen.map(Path::to_path_buf);
        let mut top = y + 156.;
        for (index, folder) in titles.iter().take(3).enumerate() {
            let area = Rect::new(left, top, WIDTH, 68.);
            let enabled = chosen.as_deref() == Some(folder.as_path());
            panel(painter, area);
            if enabled {
                painter.border(area, INK, 2., CORNER, None);
                painter.check(area.right() - 40., area.y + 24., 18., INK);
            }
            line(
                painter,
                &leaf_name(folder),
                area.x + 20.,
                area.y + 29.,
                WIDTH - 90.,
                19.,
                INK,
            );
            let file_path = folder.display().to_string();
            line(
                painter,
                &file_path,
                area.x + 20.,
                area.y + 54.,
                WIDTH - 90.,
                BODY,
                MUTED,
            );
            self.target(painter, TITLE + index as u32, Part::Button, area);
            top += 78.;
        }
        self.plain(
            painter,
            BROWSE,
            Rect::new(left, top, 200., 46.),
            "Browse folder…",
        );
        if let Some(folder) = chosen.filter(|this_chosen| !titles.contains(this_chosen)) {
            let contents = format!("Selected · {}", folder.display());
            line(
                painter,
                &contents,
                left + 220.,
                top + 29.,
                WIDTH - 220.,
                BODY,
                INK,
            );
        }
        self.setup_hardware(painter, left, y + 566.);
    }

    fn setup_hardware(&mut self, painter: &mut Painter, left: f32, y: f32) {
        rule(painter, left, y, WIDTH);
        let hw = &self.hw;
        let known_facts = [
            (
                "Graphics",
                hw.gpu.clone().unwrap_or("System adapter".into()),
            ),
            (
                "Video memory",
                hw.dedicated_mib.map_or("Unknown".into(), |mib| {
                    format!("{:.1} GB", mib as f64 / 1024.)
                }),
            ),
            (
                "Display",
                match (&hw.resolution, hw.refresh) {
                    (Some(size), Some(rate)) => format!("{size}  ·  {rate} Hz"),
                    _ => "No active display".into(),
                },
            ),
        ];
        for (index, (name, value)) in known_facts.iter().enumerate() {
            let x = left + index as f32 * 350.;
            write(painter, name, x, y + 34., BODY, MUTED);
            line(painter, value, x, y + 60., 330., 17., INK);
        }
    }

    fn setup_quality(&mut self, painter: &mut Painter, left: f32, y: f32) {
        let memory = self.hw.dedicated_mib.map_or("your".to_string(), |mib| {
            format!("{:.0} GB", mib as f64 / 1024.)
        });
        let best = preset_library::display_name(&BUILTIN_PRESETS[self.recommended()].name);
        let detail = format!(
            "Recommended for your {memory} GPU: {best}. You can change this any time on Home."
        );
        Self::setup_heading(painter, left, y, "Pick a quality preset", &detail);
        self.preset_cards(painter, left, y + 170., true);
    }

    fn setup_play(&mut self, painter: &mut Painter, left: f32, y: f32) {
        let detail = format!("{} preset", self.subtitle());
        Self::setup_heading(painter, left, y, "Ready to play", &detail);
        if !self.steam.is_empty() && !self.installed {
            let add = self.first_steam;
            let table_row = Rect::new(left, y + 160., 500., 46.);
            self.switch_row(painter, STEAM, table_row, "Add to Steam", add);
            if add {
                self.steam_consent(painter, Rect::new(left, y + 214., 500., 46.));
            }
        }
        let play = Rect::new(left + WIDTH - 200., y + FOOT, 200., 54.);
        let customize = Rect::new(play.x - 224., play.y, 210., 54.);
        self.plain(painter, DONE, customize, "Customize settings");
        self.play_button(painter, play);
    }

    pub(crate) fn steam_consent(&mut self, painter: &mut Painter, area: Rect) {
        let enabled = self.close_steam;
        self.switch_row(painter, CONSENT, area, "Close Steam for me", enabled);
    }
}
