//! Tools: shortcuts, files and support, grouped by what they are for.

use crate::gui::{skin::*, widgets::SWITCH_W, *};

const COLUMNS: usize = 3;
const COLUMN_GAP: f32 = 18.;
const COLUMN_W: f32 = (WIDTH - COLUMN_GAP * (COLUMNS as f32 - 1.)) / COLUMNS as f32;
const ENTRY_H: f32 = 82.;
const PANEL_TOP: f32 = TOP + 30.;

struct Entry {
    id: u32,
    name: &'static str,
    detail: String,
}

fn entry(identifier: u32, name: &'static str, detail: impl Into<String>) -> Entry {
    Entry {
        id: identifier,
        name,
        detail: detail.into(),
    }
}

fn column(x: f32, number: usize) -> f32 {
    x + LEFT + number as f32 * (COLUMN_W + COLUMN_GAP)
}

impl AppState {
    fn heap_line(&self) -> String {
        use nv_heap::State;
        let Some(record) = &self.heap else {
            return self.heap_status.clone();
        };
        let target = record.target;
        match record.state {
            State::Offer => match record.last_read {
                Some(current_time) => format!("Raise to {target} MB · now {current_time} MB"),
                None => format!("Raise to {target} MB · now 512 MB (default)"),
            },
            State::Adequate | State::Verified => {
                format!("OK · {} MB", record.last_read.unwrap_or(target))
            }
            State::Unknown if target > 0 => format!("Raise to {target} MB"),
            State::Unknown => "Click to configure".into(),
            State::Failed => format!("Failed · Click to retry ({target} MB)"),
            current_state => format!("{current_state:?} · Retry"),
        }
    }

    fn tool_groups(&self) -> [(&'static str, [Entry; 4]); COLUMNS] {
        let steam = match (self.installed, self.steam.is_empty()) {
            (true, _) => "Already in Steam · Add again",
            (false, true) => "Sign into Steam once first",
            (false, false) => "Shortcut with artwork",
        };
        let size = match self.cache_bytes {
            0 => "Empty".to_string(),
            raw_bytes => legacy_cache::readable(raw_bytes),
        };
        let summary = if self.include_save {
            "Zip of logs · includes latest save"
        } else {
            "Zip of logs for a bug report"
        };
        let cache = format!("{size} · {}", self.cache_dir().display());
        let overrides = format!("{} active · edit in velo.toml", self.cfg.overrides.len());
        [
            (
                "Game",
                [
                    entry(STEAM, "Add to Steam", steam),
                    entry(
                        DESKTOP,
                        "Desktop shortcut",
                        "Start the game from your desktop",
                    ),
                    entry(SAVES, "Save manager", "Import, back up and restore saves"),
                    entry(HISTORY, "Snapshots", "Restore earlier settings"),
                ],
            ),
            (
                "Files",
                [
                    entry(SHADERS, "Shader cache", cache),
                    entry(LOGS, "Open logs folder", "Launcher and game logs"),
                    entry(VELO_FILE, "Open velo.toml", "All settings in one file"),
                    entry(OVERRIDES, "Developer overrides", overrides),
                ],
            ),
            (
                "Support",
                [
                    entry(REPORT, "Bug report", summary),
                    entry(
                        INCLUDE_SAVE,
                        "Include latest save",
                        "Attach it to bug reports",
                    ),
                    entry(HEAP, "NVIDIA shader heap", self.heap_line()),
                    entry(
                        OVERLAY_PAGE,
                        "Overlay & HUD",
                        "Performance overlay settings",
                    ),
                ],
            ),
        ]
    }

    pub(crate) fn tools(&mut self, painter: &mut Painter, x: f32, y: f32) {
        self.title(painter, x, y, "Tools", false);
        let check = Rect::new(x + RIGHT - 200., y + 32., 200., 40.);
        let status = self.update_status_line();
        let ink = if self.update.is_some() { INK } else { MUTED };
        line_right(painter, &status, check.x - 16., y + 58., 520., ink);
        self.update_check_button(painter, check);
        for (index, (name, entries)) in self.tool_groups().into_iter().enumerate() {
            let left = column(x, index);
            write(painter, name, left, y + TOP + 16., 18., MUTED);
            let height = ENTRY_H * entries.len() as f32;
            panel(painter, Rect::new(left, y + PANEL_TOP, COLUMN_W, height));
            for (this_index, record) in entries.iter().enumerate() {
                let top = y + PANEL_TOP + this_index as f32 * ENTRY_H;
                if this_index > 0 {
                    rule(painter, left + 18., top, COLUMN_W - 36.);
                }
                self.tool_entry(painter, Rect::new(left, top, COLUMN_W, ENTRY_H), record);
            }
        }
        self.tool_switches(painter, x, y + PANEL_TOP + ENTRY_H * 4. + 18.);
    }

    fn tool_entry(&mut self, painter: &mut Painter, this_rect: Rect, record: &Entry) {
        if self.highlighted(record.id) {
            painter.rect(this_rect.inset(4., 4.), LIFTED, CORNER - 2.);
        }
        let switch = record.id == INCLUDE_SAVE;
        let space_left = this_rect.w - 36. - if switch { SWITCH_W + 12. } else { 0. };
        line(
            painter,
            record.name,
            this_rect.x + 18.,
            this_rect.y + 34.,
            space_left,
            18.,
            INK,
        );
        line(
            painter,
            &record.detail,
            this_rect.x + 18.,
            this_rect.y + 60.,
            space_left,
            BODY,
            MUTED,
        );
        if switch {
            let enabled = self.include_save;
            self.switch(
                painter,
                INCLUDE_SAVE,
                this_rect.right() - SWITCH_W - 18.,
                this_rect.y + 28.,
                enabled,
            );
        }
        self.target(painter, record.id, Part::Button, this_rect.inset(4., 4.));
    }

    fn tool_switches(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let [left, right, c] = [0, 1, 2].map(|item| column(x, item));
        let half = (COLUMN_W - 10.) * 0.5;
        self.plain(
            painter,
            PRESET_IMPORT,
            Rect::new(left, y, half, 44.),
            "Import preset…",
        );
        let export = Rect::new(left + half + 10., y, half, 44.);
        self.plain(painter, PRESET_EXPORT, export, "Export preset…");
        let bypass = self.cfg.launcher.allow_custom_binary;
        let (contents, ink) = if bypass {
            ("Custom velo.exe · BYPASS ON", CAUTION)
        } else {
            ("Allow custom velo.exe", INK)
        };
        let area = Rect::new(right, y, COLUMN_W, 44.);
        self.switch_row_tinted(painter, ALLOW_CUSTOM_EXE, area, contents, bypass, ink);
        let this_summary = &self.achievements.summary;
        let trophies = format!(
            "Achievements · {} / {} ({} G)",
            this_summary.base_unlocked, this_summary.base_total, this_summary.gamerscore
        );
        self.plain(
            painter,
            TOOLS_ACHIEVEMENTS,
            Rect::new(c, y, COLUMN_W, 44.),
            &trophies,
        );

        let y = y + 54.;
        if self.steam.len() > 1 {
            let contents = format!("Steam account {} of {}", self.account + 1, self.steam.len());
            self.plain(
                painter,
                ACCOUNT,
                Rect::new(left, y, COLUMN_W, 44.),
                &contents,
            );
        }
        self.steam_consent(painter, Rect::new(right, y, COLUMN_W, 44.));
        self.large_pages_line(painter, Rect::new(c, y, COLUMN_W, 44.));

        let mut y = y + 54.;
        if self.mfg_controls_visible() {
            self.mfg_controls(painter, x + LEFT, y);
            y += 53.;
        }
        if let Some(file_path) = &self.last_report {
            let contents = format!("Last report · {}", file_path.display());
            line(
                painter,
                &contents,
                x + LEFT,
                y + 26.,
                WIDTH - 170.,
                BODY,
                MUTED,
            );
            let show = Rect::new(x + RIGHT - 150., y, 150., 40.);
            self.plain(painter, REPORT_REVEAL, show, "Show file");
        }
    }

    fn large_pages_line(&mut self, painter: &mut Painter, area: Rect) {
        use large_pages::LargePageStatus as Status;
        let finished = match (&self.large_pages, &self.large_pages_note) {
            (Status::Available, _) => Some("2 MB Large Pages: Active"),
            (_, Some(LargePageNotice::EnabledNeedsSignOut)) => {
                Some("2 MB Large Pages · Reboot to activate")
            }
            (_, Some(LargePageNotice::GrantedRebootAndRunAsAdmin)) => {
                Some("2 MB Pages · Reboot & run as Admin")
            }
            _ => None,
        };
        if let Some(contents) = finished {
            line(
                painter,
                contents,
                area.x + 14.,
                area.y + 28.,
                area.w - 28.,
                BODY,
                GOOD,
            );
            return;
        }
        let action = match self.large_pages {
            Status::FilteredAdminToken => "Grant 2 MB Large Pages (Admin)",
            Status::NeedsPrivilege => "Enable 2 MB Large Pages (Admin)",
            _ => return,
        };
        self.plain(painter, LARGE_PAGES, area, action);
    }
}
