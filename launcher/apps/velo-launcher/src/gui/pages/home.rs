//! Home: start the game, see whether the PC is ready, pick a quality preset.

use crate::gui::{skin::*, widgets::Tone, *};
use velo_launcher::preflight::{HealthCheck, HealthSeverity};

/// Bottom of the area shared by the play controls, health and notices.
const HERO_BOTTOM: f32 = 496.;
const NOTICE_STEP: f32 = 44.;
const NOTICE_SLOTS: f32 = 3.;
const HEALTH_X: f32 = LEFT + 508.;
const HEALTH_W: f32 = RIGHT - HEALTH_X;
const HEALTH_H: f32 = 292.;
const HEALTH_ROWS: usize = 5;

type Fixes = &'static [(u32, &'static str, f32)];

fn fixes_for(check: &HealthCheck) -> Fixes {
    if check.severity == HealthSeverity::Ok {
        return &[];
    }
    match check.id.as_str() {
        "nvidia.shader_heap" => &[(HEAP, "Fix", 84.)],
        "windows.developer_mode" => &[(DEVELOPER, "Open settings", 132.)],
        "windows.power_plan" => &[(POWER_SETTINGS, "Open settings", 132.)],
        "system.pagefile" if check.severity == HealthSeverity::Warning => &[
            (PAGEFILE, "Fix (Admin)", 116.),
            (PAGEFILE_SETTINGS, "Manual", 80.),
        ],
        _ => &[],
    }
}

fn rank(severity: HealthSeverity) -> u8 {
    match severity {
        HealthSeverity::Critical => 0,
        HealthSeverity::Warning => 1,
        HealthSeverity::Tip => 2,
        HealthSeverity::Ok => 3,
    }
}

fn severity_ink(severity: HealthSeverity) -> Rgba {
    match severity {
        HealthSeverity::Critical => FAULT,
        HealthSeverity::Warning => CAUTION,
        HealthSeverity::Tip => MUTED,
        HealthSeverity::Ok => GOOD,
    }
}

/// Full text of a clipped health row, floated above it.
fn explain(painter: &mut Painter, panel: Rect, row_top: f32, check: &HealthCheck) {
    let w = panel.w - 24.;
    let h = 46. + painter.wrapped_height(&check.detail, w - 32., face(BODY));
    let this_rect = Rect::new(panel.x + 12., row_top - h - 4., w, h);
    painter.rect(this_rect, LIFTED, CORNER);
    painter.border(this_rect, MUTED, 1., CORNER, None);
    line(
        painter,
        &check.title,
        this_rect.x + 16.,
        this_rect.y + 26.,
        w - 32.,
        BODY,
        INK,
    );
    painter.wrap(
        &check.detail,
        this_rect.x + 16.,
        this_rect.y + 50.,
        w - 32.,
        face(BODY),
        MUTED,
    );
}

impl AppState {
    pub(crate) fn subtitle(&self) -> String {
        preset_library::display_name(self.active_preset()).to_owned()
    }

    pub(crate) fn home(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let consumed = self.home_notices(painter, x, y);
        let floor = y + HERO_BOTTOM - consumed;
        self.play_area(painter, x + LEFT, floor);
        let health = Rect::new(x + HEALTH_X, floor - HEALTH_H, HEALTH_W, HEALTH_H);
        let hovered = self.health_panel(painter, health);
        self.preset_area(painter, x + LEFT, y + 520.);
        self.home_shortcuts(painter, x + LEFT, y + 688.);
        if let Some((top, check)) = hovered {
            explain(painter, health, top, &check);
        }
    }

    /// Stacks notices upwards from the presets; returns the height taken.
    fn home_notices(&mut self, painter: &mut Painter, x: f32, y: f32) -> f32 {
        let mut displayed = Vec::new();
        let mut slots = 0.;
        for banner in self.banners() {
            let has = |desired: u32| {
                banner
                    .buttons
                    .iter()
                    .any(|(identifier, _)| *identifier == desired)
            };
            let release = has(UPDATE_APPLY) || has(UPDATE_LATER);
            let table_rows = if release || has(UPDATE_DISMISS) {
                2.
            } else {
                1.
            };
            if slots + table_rows > NOTICE_SLOTS {
                break;
            }
            let height = match (release, table_rows > 1.) {
                (true, _) => 72.,
                (false, true) => 62.,
                (false, false) => 38.,
            };
            displayed.push((slots, height, banner));
            slots += table_rows;
        }
        let consumed = slots * NOTICE_STEP;
        for (slot, height, banner) in displayed {
            let top = y + HERO_BOTTOM + 6. - consumed + slot * NOTICE_STEP;
            self.notice(painter, Rect::new(x + LEFT, top, WIDTH, height), &banner);
        }
        if consumed > 0. { consumed + 8. } else { 0. }
    }

    fn play_area(&mut self, painter: &mut Painter, x: f32, floor: f32) {
        let play = Rect::new(x, floor - 122., 236., 68.);
        let folder = self
            .game
            .as_deref()
            .and_then(Path::parent)
            .map(leaf_name)
            .unwrap_or_default();
        let preset = format!("{} preset", self.subtitle());
        if self.logo_art {
            let caption = if folder.is_empty() {
                preset
            } else {
                format!("{folder} · {preset}")
            };
            line(painter, &caption, x, play.y - 18., 488., 18., MUTED);
        } else {
            let heading = if folder.is_empty() {
                "No game chosen"
            } else {
                folder.as_str()
            };
            line(painter, heading, x, play.y - 54., 488., 42., INK);
            line(painter, &preset, x, play.y - 20., 488., 18., MUTED);
        }
        self.play_button(painter, play);
        if self.cfg.achievements.enabled {
            self.trophy_card(painter, Rect::new(play.right() + 16., play.y, 236., play.h));
        }
        let clean = self.cfg.mods.clean_launch;
        let mods = self.mods_summary(clean);
        let w = (painter.measure(&mods, face(BODY), false) + 32.).clamp(200., 488.);
        self.choice(
            painter,
            HOME_MODS_PILL,
            Rect::new(x, floor - 38., w, 38.),
            &mods,
            clean,
        );
    }

    fn mods_summary(&self, clean: bool) -> String {
        if clean {
            return "Clean Session ON · Mods bypassed".into();
        }
        if !self.mod_inv.mods_active(false) {
            return "Mods · Open Mods tab".into();
        }
        let loader = if self.mod_inv.vise_active() {
            "VISE + "
        } else {
            ""
        };
        let active = self.mod_inv.active_count();
        format!("Mods: {loader}{active} active · Clean Session OFF")
    }

    fn health_panel(
        &mut self,
        painter: &mut Painter,
        this_rect: Rect,
    ) -> Option<(f32, HealthCheck)> {
        panel(painter, this_rect);
        write(
            painter,
            "System health",
            this_rect.x + 20.,
            this_rect.y + 36.,
            19.,
            INK,
        );
        let Some(summary) = &self.health else {
            let waiting = if self.smoke {
                "Health checks run when the launcher opens"
            } else {
                "Checking your PC…"
            };
            write(
                painter,
                waiting,
                this_rect.x + 20.,
                this_rect.y + 76.,
                BODY,
                MUTED,
            );
            return None;
        };
        let (verdict, ink) = match summary.issue_count() {
            0 => ("All good".to_string(), GOOD),
            1 => ("1 issue".to_string(), CAUTION),
            n => (format!("{n} issues"), CAUTION),
        };
        let mut checks = summary.checks.clone();
        checks.sort_by_key(|this_check| rank(this_check.severity));
        tag(
            painter,
            &verdict,
            this_rect.right() - 18.,
            this_rect.y + 16.,
            ink,
        );
        rule(
            painter,
            this_rect.x + 20.,
            this_rect.y + 54.,
            this_rect.w - 40.,
        );
        let mut hovered = None;
        for (index, check) in checks.into_iter().take(HEALTH_ROWS).enumerate() {
            let top = this_rect.y + 62. + index as f32 * 45.;
            let fixes = fixes_for(&check);
            let claimed: f32 = fixes.iter().map(|(_, _, w)| w + 8.).sum();
            let space_left = this_rect.w - 62. - claimed;
            let ink = severity_ink(check.severity);
            painter.rect(Rect::new(this_rect.x + 20., top + 8., 4., 28.), ink, 2.);
            line(
                painter,
                &check.title,
                this_rect.x + 36.,
                top + 18.,
                space_left,
                BODY,
                INK,
            );
            line(
                painter,
                &check.detail,
                this_rect.x + 36.,
                top + 39.,
                space_left,
                BODY,
                MUTED,
            );
            let identifier = HEALTH_ROW + index as u32;
            painter.hit(
                identifier,
                Part::Label,
                Rect::new(this_rect.x + 12., top, space_left + 28., 44.),
            );
            let mut right = this_rect.right() - 18.;
            for &(fix, contents, item) in fixes.iter().rev() {
                self.plain(
                    painter,
                    fix,
                    Rect::new(right - item, top + 5., item, 34.),
                    contents,
                );
                right -= item + 8.;
            }
            if self.highlighted(identifier) {
                hovered = Some((top, check));
            }
        }
        hovered
    }

    fn preset_area(&mut self, painter: &mut Painter, x: f32, y: f32) {
        write(painter, "Quality preset", x, y + 16., 18., INK);
        if self.beer_rr_offered() {
            let on = beer_rr::is_on(&self.settings);
            let contents = if on {
                format!("{} ✓", beer_rr::PILL)
            } else {
                beer_rr::PILL.to_string()
            };
            let w = painter.measure(&contents, face(BODY), false) + 32.;
            self.choice(
                painter,
                BEER_RR,
                Rect::new(x + WIDTH - w, y - 6., w, 32.),
                &contents,
                on,
            );
        }
        let enabled = self.writable();
        self.preset_cards(painter, x, y + 36., enabled);
    }

    /// The built-in presets side by side. Also used by first-run setup.
    pub(crate) fn preset_cards(&mut self, painter: &mut Painter, x: f32, y: f32, enabled: bool) {
        const SPACE: f32 = 10.;
        let total = BUILTIN_PRESETS.len() as f32;
        let w = ((WIDTH - SPACE * (total - 1.)) / total).floor();
        let chosen = self.selected();
        let suggested = self.recommended();
        let beer = self.beer_rr_offered();
        for (index, preset) in BUILTIN_PRESETS.iter().enumerate() {
            let summary = match preset.name.as_str() {
                "ps5_pro" | "high_end_pc" if beer => "Beer RR · 2× FG",
                "ps5_pro" | "high_end_pc" => "Balanced RR · 2× FG",
                "series_x" => "Quality · 2× FG",
                "series_s" => "Balanced · 2× FG",
                _ => "8 GB VRAM · 2× FG",
            };
            let this_rect = Rect::new(x + index as f32 * (w + SPACE), y, w, 112.);
            let on = chosen == Some(index);
            let (fill, ink, soft) = if on {
                (INK, GROUND, Rgba::hex(0x4a4a50))
            } else {
                (SURFACE, INK, MUTED)
            };
            painter.rect(this_rect, fill, CORNER);
            if !on {
                painter.border(this_rect, EDGE, 1., CORNER, None);
            }
            if suggested == index {
                let ink = if on { soft } else { CAUTION };
                write(
                    painter,
                    "Recommended",
                    this_rect.x + 16.,
                    y + 28.,
                    BODY,
                    ink,
                );
            }
            let name = preset_library::display_name(&preset.name);
            line(painter, name, this_rect.x + 16., y + 66., w - 28., 18., ink);
            let mut token = face(BODY);
            while token.size > 12. && painter.measure(summary, token, false) > w - 28. {
                token.size -= 0.5;
            }
            painter.text(summary, this_rect.x + 16., y + 92., token, soft, false);
            if enabled {
                self.target(painter, PRESET + index as u32, Part::Button, this_rect);
            }
        }
    }

    fn home_shortcuts(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let owned = |enabled: bool, name: &str| {
            let tick = if enabled { " ✓" } else { "" };
            format!("DLC: {name}{tick}")
        };
        let ultimate = self.home_dlc_owned(HOME_DLC_ULTIMATE);
        let vice_city = self.home_dlc_owned(HOME_DLC_VICE_CITY);
        let game = if self.game.is_some() {
            "Change game"
        } else {
            "Choose game"
        };
        let steam = if self.installed {
            "In Steam · Add again"
        } else {
            "Add to Steam"
        };
        let mut chips = vec![
            (GAME, game.to_string(), false),
            (STEAM, steam.to_string(), false),
            (HOME_DLC_ULTIMATE, owned(ultimate, "Ultimate"), ultimate),
            (HOME_DLC_VICE_CITY, owned(vice_city, "Vice City"), vice_city),
        ];
        if let Some(contents) = self.cleanup.label(true) {
            let armed = self.cleanup.armed();
            chips.push((if armed { CONFIRM_CLEAN } else { CLEAN }, contents, armed));
        }
        let finish = x + WIDTH;
        let mut left = x;
        for (identifier, contents, enabled) in chips {
            let w = (painter.measure(&contents, face(BODY), false) + 34.).min(finish - left);
            let tone = if enabled { Tone::Chosen } else { Tone::Plain };
            self.button(
                painter,
                identifier,
                Rect::new(left, y, w, 42.),
                &contents,
                tone,
            );
            left += w + 10.;
        }
    }
}
