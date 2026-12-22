//! Achievements: progress, the trophy list and toast settings.

use crate::gui::{skin::*, *};
use std::mem;
use velo_launcher::achievements::{
    PLATINUM_ID, TrophyTier, detect_external_achievement_mod as external_mod,
};

const HEADER_H: f32 = 84.;
const LIST_TOP: f32 = TOP + HEADER_H + 58.;
const LIST_VIEW: f32 = BOTTOM - LIST_TOP;
const ENTRY_H: f32 = 74.;
const ENTRY_STRIDE: f32 = 80.;
const SLOTS: u32 = 256;

const BRONZE: Rgba = Rgba::hex(0xd99b66);
const SILVER: Rgba = Rgba::hex(0xc6ccd4);
const GOLD: Rgba = Rgba::hex(0xf0c65a);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AchievementFilter {
    #[default]
    All,
    Unlocked,
    Locked,
}

impl AchievementFilter {
    pub const ALL: [AchievementFilter; 3] = [Self::All, Self::Unlocked, Self::Locked];

    pub fn matches(self, unlocked: bool) -> bool {
        self == Self::All || (self == Self::Unlocked) == unlocked
    }
}

fn tier_ink(tier: TrophyTier) -> Rgba {
    match tier {
        TrophyTier::Bronze => BRONZE,
        TrophyTier::Silver => SILVER,
        TrophyTier::Gold => GOLD,
        TrophyTier::Mythic => INK,
    }
}

pub(crate) fn toasts_label(contents: &str) -> &'static str {
    match contents {
        "on" => "On",
        "off" => "Off",
        _ => "Auto",
    }
}

pub(crate) fn position_label(contents: &str) -> &'static str {
    match contents {
        "bottom_center" => "Bottom Center",
        "top_right" => "Top Right",
        "bottom_right" => "Bottom Right",
        _ => "Top Center",
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Emblem {
    Won,
    Open,
    Secret,
}

/// A cup drawn from plain shapes, so no artwork has to ship with the launcher.
fn emblem(
    painter: &mut Painter,
    x: f32,
    y: f32,
    size: f32,
    tier: TrophyTier,
    current_state: Emblem,
) {
    let plate = Rect::new(x, y, size, size);
    let won = current_state == Emblem::Won;
    let tint = tier_ink(tier);
    painter.rect(plate, if won { tint.alpha(0.16) } else { WELL }, 6.);
    if current_state == Emblem::Secret {
        painter.text_center("?", x + size * 0.5, y + size * 0.5 + 6., face(18.), MUTED);
        return;
    }
    let ink = if won { tint } else { MUTED.alpha(0.55) };
    let u = size / 44.;
    let block = |x0: f32, y0: f32, w: f32, amount: f32| {
        Rect::new(x + x0 * u, y + y0 * u, w * u, amount * u)
    };
    for raw_handle in [block(8., 12., 7., 10.), block(29., 12., 7., 10.)] {
        painter.border(raw_handle, ink, (1.8 * u).max(1.2), 3.5 * u, None);
    }
    let bowl = [2.5, 2.5, 8., 8.].map(|item| item * u);
    painter.rect_corners(block(13., 10., 18., 15.), ink, bowl);
    painter.rect(block(20., 24., 4., 7.), ink, u);
    painter.rect(block(14., 30., 16., 4.5), ink, u);
    if tier == TrophyTier::Mythic {
        painter.shape(block(19., 4., 6., 5.), Shape::Octagon, ink);
    }
}

fn overlap(area: Rect, this_rect: Rect) -> Rect {
    let (x, y) = (area.x.max(this_rect.x), area.y.max(this_rect.y));
    let (right, bottom) = (
        area.right().min(this_rect.right()),
        area.bottom().min(this_rect.bottom()),
    );
    Rect::new(x, y, (right - x).max(0.), (bottom - y).max(0.))
}

impl AppState {
    pub(crate) fn filtered_achievement_indices(&self) -> Vec<usize> {
        let items = self.achievements.items.iter().enumerate();
        items
            .filter(|(_, item)| self.ach_filter.matches(item.unlocked()))
            .map(|(i, _)| i)
            .collect()
    }

    pub(crate) fn ach_reset_armed(&self) -> bool {
        matches!(self.ach_reset_arm, Some(until) if Instant::now() < until)
    }

    /// Share of the base set that is unlocked, and the emblem that goes with it.
    fn trophy_progress(&self) -> (f32, TrophyTier, Emblem) {
        let this_summary = &self.achievements.summary;
        let tier = if this_summary.platinum_unlocked {
            TrophyTier::Mythic
        } else {
            TrophyTier::Gold
        };
        let current_state = if this_summary.base_unlocked > 0 {
            Emblem::Won
        } else {
            Emblem::Open
        };
        let share = this_summary.base_unlocked as f32 / this_summary.base_total.max(1) as f32;
        (share, tier, current_state)
    }

    /// Compact progress card beside Play on Home.
    pub(crate) fn trophy_card(&mut self, painter: &mut Painter, this_rect: Rect) {
        let (share, tier, current_state) = self.trophy_progress();
        let this_summary = self.achievements.summary.clone();
        let hot = self.highlighted(HOME_ACHIEVEMENTS_PILL);
        painter.rect(this_rect, if hot { LIFTED } else { SURFACE }, CORNER);
        painter.border(this_rect, EDGE, 1., CORNER, None);
        emblem(
            painter,
            this_rect.x + 12.,
            this_rect.y + 11.,
            38.,
            tier,
            current_state,
        );
        let space_left = this_rect.w - 72.;
        let total = format!(
            "Trophies: {} / {}",
            this_summary.base_unlocked, this_summary.base_total
        );
        line(
            painter,
            &total,
            this_rect.x + 60.,
            this_rect.y + 25.,
            space_left,
            BODY,
            INK,
        );
        let score = format!(
            "{} / {} G",
            this_summary.gamerscore, this_summary.max_gamerscore
        );
        line(
            painter,
            &score,
            this_rect.x + 60.,
            this_rect.y + 47.,
            space_left,
            BODY,
            MUTED,
        );
        let bar = Rect::new(
            this_rect.x + 12.,
            this_rect.bottom() - 9.,
            this_rect.w - 24.,
            3.,
        );
        meter(painter, bar, Some(share), 0., INK);
        self.target(painter, HOME_ACHIEVEMENTS_PILL, Part::Button, this_rect);
    }

    pub(crate) fn achievements_page(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let custom = self.achievements.custom_catalog_loaded;
        let heading = if custom {
            "Achievements · Custom Catalog"
        } else {
            "Achievements"
        };
        self.title(painter, x, y, heading, true);
        let title_id = format!("Title {}", self.achievements.title_id);
        line_right(painter, &title_id, x + RIGHT, y + 58., 260., MUTED);
        let left = x + LEFT;
        self.trophy_header(painter, Rect::new(left, y + TOP, MAIN_W, HEADER_H));
        self.trophy_filters(painter, left, y + TOP + HEADER_H + 12.);
        self.trophy_list(painter, left, y + LIST_TOP);
        self.trophy_settings(painter, x + ASIDE_X, y + TOP);
        let hint = match self.mode {
            InputMode::Gamepad => {
                "A Toggle  ·  Left/Right Adjust  ·  Y Import  ·  LB/RB Tabs  ·  B Home"
            }
            InputMode::Keyboard => {
                "Enter/Space Toggle  ·  Left/Right Adjust  ·  Up/Down Scroll  ·  Esc Home"
            }
            InputMode::Pointer => {
                "Offline progress stored in data\\<title_id>\\achievements.json · settings saved to velo.toml"
            }
        };
        line(painter, hint, left, y + 772., WIDTH, BODY, MUTED);
    }

    fn trophy_header(&mut self, painter: &mut Painter, area: Rect) {
        let (share, tier, current_state) = self.trophy_progress();
        let this_summary = self.achievements.summary.clone();
        panel(painter, area);
        emblem(
            painter,
            area.x + 16.,
            area.y + 18.,
            48.,
            tier,
            current_state,
        );
        let left = area.x + 82.;
        let total = format!(
            "{} / {} Unlocked",
            this_summary.base_unlocked, this_summary.base_total
        );
        line(painter, &total, left, area.y + 36., 300., 20., INK);
        let score = format!(
            "{} / {} G",
            this_summary.gamerscore, this_summary.max_gamerscore
        );
        line_right(
            painter,
            &score,
            area.right() - 84.,
            area.y + 36.,
            200.,
            MUTED,
        );
        let finished = format!("{}%", this_summary.percent());
        painter.text_right(
            &finished,
            area.right() - 20.,
            area.y + 36.,
            face(20.),
            INK,
            true,
        );
        let bar = Rect::new(left, area.y + 54., area.right() - 20. - left, 8.);
        meter(painter, bar, Some(share), 0., INK);
    }

    fn trophy_filters(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let item_count = self.achievements.items.len();
        let won = self.achievements.summary.total_unlocked;
        let mut left = x;
        for (index, filter) in AchievementFilter::ALL.into_iter().enumerate() {
            let contents = match filter {
                AchievementFilter::All => format!("All ({item_count})"),
                AchievementFilter::Unlocked => format!("Unlocked ({won})"),
                AchievementFilter::Locked => format!("Locked ({})", item_count.saturating_sub(won)),
            };
            let w = (painter.measure(&contents, face(BODY), false) + 32.).clamp(100., 190.);
            let enabled = self.ach_filter == filter;
            let area = Rect::new(left, y, w, 36.);
            self.choice(
                painter,
                ACH_FILTER_BASE + index as u32,
                area,
                &contents,
                enabled,
            );
            left += w + 8.;
        }
    }

    fn trophy_list(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let displayed = self.filtered_achievement_indices();
        self.scroll_max = (displayed.len() as f32 * ENTRY_STRIDE - LIST_VIEW).max(0.);
        if mem::take(&mut self.reveal)
            && (ACH_ITEM_BASE..ACH_ITEM_BASE + SLOTS).contains(&self.focus)
        {
            let desired = (self.focus - ACH_ITEM_BASE) as usize;
            if let Some(location) = displayed
                .iter()
                .position(|&this_displayed| this_displayed == desired)
            {
                self.scroll_to(location as f32 * ENTRY_STRIDE, ENTRY_STRIDE, LIST_VIEW);
            }
        }
        let displacement = self.settle_scroll();
        let resource_view = Rect::new(x, y, MAIN_W, LIST_VIEW);
        painter.push_clip(resource_view.inset(-8., 0.));
        if displayed.is_empty() {
            let contents = match self.ach_filter {
                AchievementFilter::Unlocked => {
                    "No achievements unlocked yet. Play offline or click Import Progress on the right."
                }
                AchievementFilter::Locked => "Every achievement is unlocked — King of Leonida!",
                AchievementFilter::All => "No achievements in catalog.",
            };
            painter.wrap(contents, x, y + 30., MAIN_W, face(BODY), INK);
        }
        for (index, &i) in displayed.iter().take(SLOTS as usize).enumerate() {
            let top = y + index as f32 * ENTRY_STRIDE - displacement;
            if top + ENTRY_H >= y && top <= y + LIST_VIEW {
                self.trophy_entry(
                    painter,
                    Rect::new(x, top, MAIN_W, ENTRY_H),
                    i,
                    resource_view,
                );
            }
        }
        painter.pop_clip();
        scrollbar(
            painter,
            x + MAIN_W + 8.,
            y,
            LIST_VIEW,
            displacement,
            self.scroll_max,
        );
    }

    fn trophy_entry(
        &mut self,
        painter: &mut Painter,
        this_rect: Rect,
        number: usize,
        resource_view: Rect,
    ) {
        let Some(item) = self.achievements.items.get(number).cloned() else {
            return;
        };
        let identifier = ACH_ITEM_BASE + number as u32;
        let won = item.unlocked();
        let secret = self.cfg.achievements.hide_secrets && item.def.hidden && !won;
        let chosen = self.ach_selected == number;
        let hot = self.highlighted(identifier);
        painter.rect(
            this_rect,
            if chosen || hot { LIFTED } else { SURFACE },
            CORNER,
        );
        if chosen {
            painter.rect(
                Rect::new(this_rect.x, this_rect.y + 10., 4., this_rect.h - 20.),
                INK,
                2.,
            );
        }
        let current_state = match (won, secret) {
            (true, _) => Emblem::Won,
            (false, true) => Emblem::Secret,
            (false, false) => Emblem::Open,
        };
        emblem(
            painter,
            this_rect.x + 14.,
            this_rect.y + 15.,
            44.,
            item.def.tier,
            current_state,
        );

        let right = this_rect.right() - 16.;
        let worth = if item.def.id == PLATINUM_ID {
            "Mythic · 0G".to_string()
        } else {
            format!("{} · {}G", item.def.tier.label(), item.def.gamerscore)
        };
        let ink = if secret {
            MUTED
        } else {
            tier_ink(item.def.tier)
        };
        let worth_w = painter.measure(&worth, face(BODY), false);
        painter.text_right(&worth, right, this_rect.y + 27., face(BODY), ink, false);
        let status = item.status_text(self.achievements.summary.base_unlocked);
        let status_w = painter.measure(&status, face(BODY), true).min(210.);
        let ink = if won { GOOD } else { MUTED };
        painter.text_right(&status, right, this_rect.y + 51., face(BODY), ink, true);

        let (name, about) = if secret {
            ("Secret Achievement", "Hidden until unlocked.")
        } else {
            (item.def.title.as_str(), item.def.description.as_str())
        };
        let left = this_rect.x + 72.;
        let space_left = |claimed: f32| (right - claimed - 16. - left).max(160.);
        line(
            painter,
            name,
            left,
            this_rect.y + 27.,
            space_left(worth_w),
            17.,
            INK,
        );
        line(
            painter,
            about,
            left,
            this_rect.y + 51.,
            space_left(status_w),
            BODY,
            MUTED,
        );
        if item.percent > 0 && !won {
            let bar = Rect::new(left, this_rect.bottom() - 11., right - left, 4.);
            meter(painter, bar, Some(item.percent as f32 / 100.), 0., INK);
        }
        // Rows cut by the edge of the list stay clickable only where they show.
        let hit = overlap(this_rect, resource_view);
        if hit.h >= 12. {
            self.target(painter, identifier, Part::Row, hit);
        }
    }

    /// Who is showing toasts right now: Velo or another mod.
    fn toast_status(&self) -> (String, Rgba) {
        let config = &self.cfg.achievements;
        let Some(another) = external_mod(&self.mod_inv) else {
            return if config.enabled {
                (
                    "No external achievement DLL active · Velo ready.".into(),
                    GOOD,
                )
            } else {
                (
                    "Built-in achievements are disabled in velo.toml.".into(),
                    MUTED,
                )
            };
        };
        let name = &another.name;
        if self.cfg.mods.clean_launch {
            let contents = format!("External mod ({name}) bypassed — Clean Session ON");
            return (contents, MUTED);
        }
        let (velo, ink) = match config.toasts.as_str() {
            "auto" => ("paused (Auto)", CAUTION),
            "on" => ("forced On", CAUTION),
            _ => ("Off", MUTED),
        };
        let contents = format!("External mod active ({name}) — Velo toasts {velo}");
        (contents, ink)
    }

    fn trophy_settings(&mut self, painter: &mut Painter, x: f32, y: f32) {
        const ROW: f32 = 40.;
        const STEP: f32 = 46.;
        let area = Rect::new(x, y, ASIDE_W, BOTTOM - TOP);
        panel(painter, area);
        let (left, w) = (area.x + 14., area.w - 28.);
        let (status, ink) = self.toast_status();
        write(painter, "Toasts", left + 4., area.y + 32., 18., INK);
        painter.wrap(&status, left + 4., area.y + 60., w - 8., face(BODY), ink);

        let config = self.cfg.achievements.clone();
        let volume = format!("{}%", config.volume);
        let table_row =
            |number: usize| Rect::new(left, area.y + 104. + number as f32 * STEP, w, ROW);
        self.switch_row(
            painter,
            ACH_SET_ENABLED,
            table_row(0),
            "Enabled",
            config.enabled,
        );
        let toasts = toasts_label(&config.toasts);
        self.stepper_row(painter, ACH_SET_TOASTS, table_row(1), "Toasts", toasts);
        self.switch_row(painter, ACH_SET_SOUND, table_row(2), "Sound", config.sound);
        self.stepper_row(painter, ACH_SET_VOLUME, table_row(3), "Volume", &volume);
        let position = position_label(&config.position);
        self.stepper_row(
            painter,
            ACH_SET_POSITION,
            table_row(4),
            "Position",
            position,
        );
        self.switch_row(
            painter,
            ACH_SET_HIDE_SECRETS,
            table_row(5),
            "Hide Secrets",
            config.hide_secrets,
        );
        let progress = config.progress_toasts;
        self.switch_row(
            painter,
            ACH_SET_PROGRESS_TOASTS,
            table_row(6),
            "Progress Toasts",
            progress,
        );

        let top = table_row(7).y + 10.;
        rule(painter, left, top, w);
        write(painter, "Progress", left + 4., top + 34., 18., INK);
        painter.wrap(
            "Import scans LarpCity, ViceTrack, SumoNoir & Enhanced.",
            left + 4.,
            top + 62.,
            w - 8.,
            face(BODY),
            MUTED,
        );
        let renewed = self.achievements.summary.base_unlocked == 0;
        let import = Rect::new(left, area.bottom() - 98., w, 38.);
        self.choice(painter, ACH_IMPORT, import, "Import Progress", renewed);
        let armed = self.ach_reset_armed();
        let contents = if armed {
            "Confirm Reset? (Backup Saved)"
        } else {
            "Reset Progress (with Backup)"
        };
        let reset = Rect::new(left, area.bottom() - 52., w, 38.);
        self.choice(painter, ACH_RESET, reset, contents, armed);
    }
}
