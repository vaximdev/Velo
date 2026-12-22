use crate::host::LockReason;
use crate::host::SAVED_PRESET_SLOTS;
use velo_ui::hits::Part;
use velo_ui::primitives::{Rect, SLOT_CORNER, SLOT_MIDDLE, SLOT_TOP, Shape};
use velo_ui::theme::{Rgba, TypeToken, ty, vd};
use velo_ui::views::{Painter, SHEET_MAX_W, SHEET_MIN_W};

use crate::achievements::{
    AchievementFilter, AchievementNotice, AchievementRowView, AchievementTier,
    AchievementToastPosition, AchievementToastsMode, AchievementsSnapshot,
};
use crate::bundle;
use crate::host::{DisplayInfo, ScreenshotNotice, ToastKind};
use crate::input::Device;
use crate::line::Line;
use crate::prewarm::{self, PrewarmLook, PrewarmView};
use crate::restart::PendingSet;
use crate::settings::{
    Control, IdSet, Rows, SETTING_COUNT, SettingId, Settings, Tab, When, row_disabled_reason, value,
};
use crate::shell::{UndoRecord, ViewMode, node};
use crate::telemetry::{
    FgHealth, PerfStats, PerfStatus, SPARK_FRAMES, base_and_output_fps, base_and_output_low1_fps,
};
use crate::truth::{Status, Truth};

pub const ROW_H: f32 = 64.0;
pub const ACH_ROW_H: f32 = 64.0;
pub const ROWS_TOP: f32 = 192.0;
pub const HUD_MARGIN: f32 = 4.0;
pub const HUD_COMPACT_H: f32 = 25.0;
const CLASSIC_HUD_MARGIN: f32 = 28.0;
const CLASSIC_HUD_COMPACT_H: f32 = 44.0;
const CLASSIC_HUD_EXPANDED_W: f32 = 420.0;
const CLASSIC_HUD_EXPANDED_H: f32 = 340.0;
const CLASSIC_SPEC_H: f32 = 24.0;
const CLASSIC_SPEC_GAP: f32 = 6.0;
const SPARK_MS_RANGE: f32 = 25.0;
const VRAM_AMBER: f32 = 0.85;
const VRAM_CORAL: f32 = 0.93;
const HUD_DETAIL_ROW_H: f32 = 19.0;
const HUD_RADIUS: f32 = 3.0;
const HUD_PLATE: Rgba = Rgba::hex(0x101318).with_alpha(252);
pub const MENU_KEYS: &str = "F10";
pub const MENU_KEYS_WITH_CHORD: &str = "F10 / Start+Select";
const PAD: f32 = 40.0;
const FOOTER_H: f32 = 64.0;
const BANNER_H: f32 = 76.0;
const CARD_H: f32 = 100.0;
const GAP: f32 = 12.0;
const WHITE: Rgba = Rgba::hex(0xFFFFFF);
const VISIBLE: f32 = 0.002;
const BLURB_H: f32 = 92.0;
const EXPORT_H: f32 = 34.0;
pub const EXPORT_LABEL: &str = "Export Preset";
pub const EXIT_GAME_LABEL: &str = "Exit Game";
const FOOTER_TYPE: TypeToken = TypeToken {
    size: 15.0,
    line: 20.0,
    semibold: true,
};
const PILL_PLATE: f32 = 0.9;
const PILL_TINT: f32 = 0.063;
pub const BOX_FRACTION: f32 = 0.30;
pub const BOX_MARGIN: f32 = 24.0;
pub const OBSIDIAN: Rgba = vd::SURFACE_VOID.with_alpha(224);

pub fn box_width(full_w: f32) -> f32 {
    (full_w * BOX_FRACTION)
        .clamp(SHEET_MIN_W, SHEET_MAX_W)
        .min(full_w - 2.0 * BOX_MARGIN)
        .max(0.0)
}

pub fn delta_label(delta: f32) -> Option<(Line<16>, Rgba)> {
    let round_result = delta.round();
    if round_result >= 1.0 {
        Some((
            Line::format(format_args!("+{round_result:.0} FPS")),
            vd::STATUS_SUCCESS,
        ))
    } else if round_result <= -1.0 {
        Some((
            Line::format(format_args!("-{:.0} FPS", -round_result)),
            vd::ACCENT_CORAL,
        ))
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Strong,
    Muted,
    Faint,
}

impl Tone {
    fn color(self) -> Rgba {
        match self {
            Tone::Strong => vd::TEXT_PRIMARY,
            Tone::Muted => vd::TEXT_SECONDARY,
            Tone::Faint => vd::TEXT_TERTIARY,
        }
    }
}

pub fn menu_keys(settings: &Settings) -> &'static str {
    if settings.is_on(SettingId::PadChord) {
        MENU_KEYS_WITH_CHORD
    } else {
        MENU_KEYS
    }
}

pub fn hint_segments(settings: &Settings) -> [(&'static str, Tone); 5] {
    [
        ("Graphics: ", Tone::Muted),
        (menu_keys(settings), Tone::Strong),
        ("  ·  ", Tone::Faint),
        ("Perf HUD: ", Tone::Muted),
        ("F9", Tone::Strong),
    ]
}

pub fn hint_text(settings: &Settings) -> Line<64> {
    let mut text_line = Line::new();
    for (s, _) in hint_segments(settings) {
        let _ = core::fmt::Write::write_str(&mut text_line, s);
    }
    text_line
}

pub fn restart_banner_lines(number: u32) -> (Line<64>, &'static str) {
    let head = if number == 1 {
        Line::format(format_args!("1 setting needs a game restart to apply"))
    } else {
        Line::format(format_args!(
            "{number} settings need a game restart to apply"
        ))
    };
    (head, "Keep playing or Restart later")
}

#[derive(Clone, Copy, Debug)]
pub struct View {
    pub t: f64,
    pub reduce_motion: bool,
    pub settings: Settings,
    pub effective: [When; SETTING_COUNT],
    pub locked: IdSet,
    pub lock_reasons: [Option<LockReason>; SETTING_COUNT],
    pub clamped: IdSet,
    pub display: DisplayInfo,
    pub sheet: f32,
    pub sheet_open: bool,
    pub native_pause: bool,
    pub exit_confirm: bool,
    pub tab: Tab,
    pub tab_pos: f32,
    pub mode: ViewMode,
    pub mode_pos: f32,
    pub rows: Rows,
    pub hover: Option<usize>,
    pub focus_visible: bool,
    pub fps_delta: Option<f32>,
    pub focus: usize,
    pub focus_y: f32,
    pub flash: [f32; SETTING_COUNT],
    pub truth: Truth,
    pub saved_presets: [Option<Line<32>>; SAVED_PRESET_SLOTS],
    pub custom_labels: [Option<Line<32>>; SETTING_COUNT],
    pub query: Line<32>,
    pub searching: bool,
    pub pending: PendingSet,
    pub banner: bool,
    pub hud_vis: f32,
    pub spark: [f32; SPARK_FRAMES],
    pub spark_n: usize,
    pub hud_morph: f32,
    pub stats: PerfStats,
    pub status: PerfStatus,
    pub hint: f32,
    pub notice: f32,
    pub notice_kind: ToastKind,
    pub undo_live: bool,
    pub fixed: UndoRecord,
    pub device: Device,
    pub prewarm: Option<PrewarmView>,
    pub achievements_enabled: bool,
    pub ach_filter: AchievementFilter,
    pub ach_scroll_px: f32,
    pub ach_scroll_manual: bool,
    pub ach_toast: Option<AchievementNotice>,
    pub ach_toast_level: f32,
    pub footer_slot_base: usize,
}

impl View {
    fn motion(&self) -> f32 {
        if self.reduce_motion { 0.0 } else { 1.0 }
    }

    fn sheet_visible_w(&self, fw: f32) -> f32 {
        let lane = box_width(fw) + BOX_MARGIN;
        if self.sheet <= VISIBLE {
            0.0
        } else if self.reduce_motion {
            lane
        } else {
            lane * self.sheet.clamp(0.0, 1.0)
        }
    }

    pub(crate) fn explained(&self) -> Option<SettingId> {
        let table_rows = self.rows.as_slice();
        if !self.sheet_open {
            return None;
        }
        self.hover
            .or(Some(self.focus))
            .and_then(|value| table_rows.get(value).copied())
    }
}

fn faded(rgba: Rgba, amount: f32) -> Rgba {
    rgba.with_alpha((rgba.a as f32 * amount.clamp(0.0, 1.0)).round() as u8)
}

fn lerp(amount: f32, this_amount: f32, inner_amount: f32) -> f32 {
    amount + (this_amount - amount) * inner_amount
}

pub fn overlay(painter: &mut Painter, resource_view: &View) {
    overlay_with_achievements(painter, resource_view, None);
}

pub fn overlay_with_achievements(
    painter: &mut Painter,
    resource_view: &View,
    achievements: Option<&AchievementsSnapshot>,
) {
    painter.set_screen_origin();
    let fw = painter.full_w();
    let boot = resource_view.prewarm.filter(|this_prewarm| {
        this_prewarm.look == PrewarmLook::Boot && this_prewarm.level > VISIBLE
    });
    let banner = resource_view.prewarm.filter(|this_prewarm| {
        this_prewarm.look == PrewarmLook::Banner
            && this_prewarm.level > VISIBLE
            && resource_view.settings.is_on(SettingId::ShaderToast)
    });
    if resource_view.sheet > VISIBLE || boot.is_some() {
        painter.begin_slot(SLOT_MIDDLE);
        if let Some(w) = boot {
            prewarm::paint_boot(painter, &w);
        }
        if resource_view.sheet > VISIBLE {
            sheet(painter, resource_view, achievements);
        }
    }
    if resource_view.hud_vis > VISIBLE {
        painter.begin_slot(SLOT_CORNER);
        hud(painter, resource_view);
    }
    let has_ach_toast =
        resource_view.ach_toast.is_some() && resource_view.ach_toast_level > VISIBLE;
    if resource_view.hint > VISIBLE
        || resource_view.notice > VISIBLE
        || has_ach_toast
        || banner.is_some()
    {
        painter.begin_slot(SLOT_TOP);
        if let Some(w) = banner {
            prewarm::paint_banner(painter, &w);
        }
        let sheet_w = resource_view.sheet_visible_w(fw);
        let lane = ToastLane {
            center: (fw - sheet_w) * 0.5,
            avoid: hud_footprint(painter, resource_view),
        };
        let other_top = resource_view.hint > VISIBLE || resource_view.notice > VISIBLE;
        if resource_view.hint > VISIBLE {
            hint_toast(painter, resource_view, lane);
        }
        if resource_view.notice > VISIBLE {
            notice_toast(painter, resource_view, lane);
        }
        if let Some(notice) = resource_view
            .ach_toast
            .filter(|_| resource_view.ach_toast_level > VISIBLE)
        {
            achievement_toast(painter, resource_view, notice, lane, sheet_w, other_top);
        }
    }
    painter.set_opacity(1.0);
}

fn sheen_line(painter: &mut Painter, area: Rect, strength: f32) {
    let edge = faded(WHITE, 0.0);
    let mid = faded(WHITE, strength);
    painter.gradient(
        Rect::new(area.x, area.y, area.w, 1.0),
        [edge, mid, edge],
        90.0,
        0.0,
    );
}

fn sheet(painter: &mut Painter, resource_view: &View, achievements: Option<&AchievementsSnapshot>) {
    let (fw, fh) = (painter.full_w(), painter.full_h());
    let sw = box_width(fw);
    let level = resource_view.sheet.clamp(0.0, 1.0);
    let slide = (1.0 - resource_view.sheet.min(1.02)) * (sw + BOX_MARGIN) * resource_view.motion();
    let sheet = Rect::new(
        fw - BOX_MARGIN - sw + slide,
        BOX_MARGIN,
        sw,
        (fh - 2.0 * BOX_MARGIN).max(0.0),
    );

    painter.set_opacity(1.0);
    painter.hit(node::SCRIM, Part::Button, Rect::new(0.0, 0.0, fw, fh));
    painter.set_opacity(if resource_view.reduce_motion {
        level
    } else {
        (level * 2.5).min(1.0)
    });
    let radius = vd::RADIUS_L * 1.4;
    painter.glass(sheet, OBSIDIAN, [radius; 4], 0.08);
    painter.border(sheet, vd::BORDER_HAIRLINE, 1.0, radius, None);
    painter.gradient(
        Rect::new(sheet.x, sheet.y + radius, 1.0, sheet.h * 0.6),
        [faded(WHITE, 0.30), faded(WHITE, 0.10), faded(WHITE, 0.0)],
        180.0,
        0.0,
    );
    painter.hit(node::SHEET, Part::Row, sheet);
    painter.push_clip(sheet);

    let x = sheet.x + PAD;
    let right = sheet.right() - PAD;
    header(painter, resource_view, x, right);
    tabs(painter, resource_view, x, right);

    let footer_top = sheet.bottom() - FOOTER_H;
    let export_y = footer_top - GAP - EXPORT_H;
    if resource_view.tab == Tab::Achievements {
        achievements_tab(
            painter,
            resource_view,
            achievements,
            sheet,
            x,
            right,
            export_y,
        );
    } else {
        let banner_y = export_y - GAP - BANNER_H;
        let mut stack_top = export_y;
        if resource_view.banner {
            stack_top = banner_y;
        }
        let card_y = stack_top - GAP - CARD_H;
        if !resource_view.truth.is_empty() {
            stack_top = card_y;
        }
        let explained = resource_view.explained();
        let blurb_h = explained.map_or(BLURB_H, |identifier| {
            BLURB_H
                + 22.0
                    * resource_view
                        .settings
                        .blurb(identifier)
                        .len()
                        .saturating_sub(2) as f32
        });
        let blurb_y = stack_top - GAP - blurb_h;
        if explained.is_some() {
            stack_top = blurb_y;
        }

        painter.push_clip(Rect::new(
            sheet.x,
            ROWS_TOP - 4.0,
            sw,
            stack_top - ROWS_TOP - 4.0,
        ));
        let scroll = row_scroll(
            resource_view.focus_y,
            resource_view.rows.len(),
            stack_top - 8.0 - ROWS_TOP,
        );
        rows(painter, resource_view, x, right, scroll);
        painter.pop_clip();

        if let Some(identifier) = explained {
            blurb_card(
                painter,
                &resource_view.settings,
                identifier,
                Rect::new(x - 12.0, blurb_y, right - x + 24.0, blurb_h),
            );
        }
        if !resource_view.truth.is_empty() {
            conflict_card(
                painter,
                resource_view,
                Rect::new(x - 12.0, card_y, right - x + 24.0, CARD_H),
            );
        }
        if resource_view.banner {
            restart_banner(
                painter,
                resource_view,
                Rect::new(x - 12.0, banner_y, right - x + 24.0, BANNER_H),
            );
        }
    }
    let total_w = right - x + 24.0;
    let third = (total_w - GAP * 2.0) / 3.0;
    export_button(
        painter,
        resource_view,
        Rect::new(x - 12.0, export_y, third, EXPORT_H),
    );
    bundle_button(
        painter,
        resource_view,
        Rect::new(x - 12.0 + third + GAP, export_y, third, EXPORT_H),
    );
    exit_game_button(
        painter,
        resource_view,
        Rect::new(x - 12.0 + (third + GAP) * 2.0, export_y, third, EXPORT_H),
    );
    painter.rect(
        Rect::new(x, footer_top, right - x, 1.0),
        vd::BORDER_HAIRLINE,
        0.0,
    );
    let cy = footer_top + FOOTER_H * 0.5;
    if resource_view.exit_confirm {
        painter.text(
            "Exit to Desktop? Press Enter/A again to confirm",
            x,
            cy + 5.0,
            FOOTER_TYPE,
            vd::TEXT_PRIMARY,
            false,
        );
    } else {
        glyph_bar(painter, resource_view, x, cy);
    }
    painter.pop_clip();
}

fn export_button(painter: &mut Painter, resource_view: &View, area: Rect) {
    footer_button(
        painter,
        resource_view,
        area,
        resource_view.footer_slot_base,
        EXPORT_LABEL,
        node::EXPORT,
    );
}

fn bundle_button(painter: &mut Painter, resource_view: &View, area: Rect) {
    footer_button(
        painter,
        resource_view,
        area,
        resource_view.footer_slot_base + 1,
        "Bug Bundle (Ctrl+F12)",
        node::BUG_BUNDLE,
    );
}

fn exit_game_button(painter: &mut Painter, resource_view: &View, area: Rect) {
    footer_button(
        painter,
        resource_view,
        area,
        resource_view.footer_slot_base + 2,
        EXIT_GAME_LABEL,
        node::EXIT_GAME,
    );
}

fn footer_button(
    painter: &mut Painter,
    resource_view: &View,
    this_rect: Rect,
    slot: usize,
    label: &str,
    node: u32,
) {
    if resource_view.sheet_open && resource_view.focus_visible && resource_view.focus == slot {
        focus_frame(painter, this_rect);
    } else {
        painter.rect(this_rect, faded(vd::SURFACE_BASE, 0.85), vd::RADIUS_PILL);
        painter.border(this_rect, vd::BORDER_STRONG, 1.0, vd::RADIUS_PILL, None);
    }
    painter.text_center(
        label,
        this_rect.x + this_rect.w * 0.5,
        this_rect.y + this_rect.h * 0.5 + 5.0,
        FOOTER_TYPE,
        vd::TEXT_PRIMARY,
    );
    painter.hit(node, Part::Button, this_rect);
}

/// How far the rows scroll up so the focused one shows whole in `view_h`; none while every row fits.
pub fn row_scroll(focus_y: f32, table_rows: usize, view_h: f32) -> f32 {
    let content = table_rows as f32 * ROW_H - 6.0;
    let maximum = (content - view_h).max(0.0);
    (focus_y + ROW_H - 6.0 - view_h).clamp(0.0, maximum)
}

fn header(painter: &mut Painter, resource_view: &View, x: f32, right: f32) {
    painter.text(
        "VELO SETTINGS",
        x,
        54.0,
        ty::OVERLINE,
        vd::ACCENT_CYAN,
        false,
    );
    let search = (resource_view.searching || !resource_view.query.as_str().is_empty()).then(|| {
        Line::<48>::format(format_args!(
            "Search: {}{}",
            resource_view.query.as_str(),
            if resource_view.searching { "_" } else { "" }
        ))
    });
    let heading = match &search {
        Some(text_line) => text_line.as_str(),
        None if resource_view.tab == Tab::Achievements => "Achievements",
        None => "Graphics",
    };
    painter.text(heading, x, 88.0, ty::TITLE_L, vd::TEXT_PRIMARY, false);
    let rate_left = rate_badge(painter, resource_view, right, 114.0);
    let long = display_line(&resource_view.display, true);
    let fits = x + painter.measure(long.as_str(), ty::CAPTION, true) + GAP <= rate_left;
    let text_line = if fits {
        long
    } else {
        display_line(&resource_view.display, false)
    };
    painter.text(
        text_line.as_str(),
        x,
        114.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
        true,
    );

    let labels = ["Simple", "Advanced"];
    let seg_w = 104.0;
    let seg = Rect::new(right - seg_w * 2.0, 58.0, seg_w * 2.0, 38.0);
    painter.rect(seg, faded(vd::SURFACE_BASE, 0.85), vd::RADIUS_PILL);
    painter.border(seg, vd::BORDER_HAIRLINE, 1.0, vd::RADIUS_PILL, None);
    let knob = Rect::new(
        seg.x + 3.0 + seg_w * resource_view.mode_pos.clamp(0.0, 1.0),
        seg.y + 3.0,
        seg_w - 6.0,
        seg.h - 6.0,
    );
    painter.rect(knob, vd::SURFACE_HOVER, vd::RADIUS_PILL);
    painter.border(knob, vd::BORDER_STRONG, 1.0, vd::RADIUS_PILL, None);
    for (index, label) in labels.iter().enumerate() {
        let active = (index == 1) == (resource_view.mode == ViewMode::Advanced);
        let color = if active {
            vd::TEXT_PRIMARY
        } else {
            vd::TEXT_SECONDARY
        };
        let cx = seg.x + seg_w * (index as f32 + 0.5);
        painter.text_center(label, cx, seg.y + 25.0, ty::CAPTION, color);
        let identifier = if index == 0 {
            node::MODE_SIMPLE
        } else {
            node::MODE_ADVANCED
        };
        painter.hit(
            identifier,
            Part::Button,
            Rect::new(seg.x + seg_w * index as f32, seg.y, seg_w, seg.h),
        );
    }
}

fn display_line(display_details: &DisplayInfo, long: bool) -> Line<96> {
    let sync = if display_details.vrr { "VRR" } else { "Fixed" };
    match (long, display_details.hdr) {
        (false, _) => Line::format(format_args!(
            "{} × {} · {} Hz",
            display_details.width, display_details.height, display_details.refresh_hz
        )),
        (true, true) => Line::format(format_args!(
            "{} × {} · {} Hz {} · HDR {} nits",
            display_details.width,
            display_details.height,
            display_details.refresh_hz,
            sync,
            display_details.peak_nits
        )),
        (true, false) => Line::format(format_args!(
            "{} × {} · {} Hz {} · SDR",
            display_details.width, display_details.height, display_details.refresh_hz, sync
        )),
    }
}

fn rate_badge(painter: &mut Painter, resource_view: &View, right: f32, baseline: f32) -> f32 {
    let mut edge = right;
    if let Some((label, color)) = resource_view.fps_delta.and_then(delta_label) {
        let w = painter.measure(label.as_str(), ty::CAPTION, true) + 20.0;
        let pill = Rect::new(right - w, baseline - 17.0, w, 24.0);
        painter.rect(pill, faded(vd::SURFACE_VOID, PILL_PLATE), vd::RADIUS_PILL);
        painter.rect(pill, faded(color, PILL_TINT), vd::RADIUS_PILL);
        painter.text(
            label.as_str(),
            pill.x + 10.0,
            baseline,
            ty::CAPTION,
            color,
            true,
        );
        edge = pill.x - 8.0;
    }
    painter.text_right(
        rate_line(&resource_view.stats).as_str(),
        edge,
        baseline,
        ty::CAPTION,
        vd::TEXT_PRIMARY,
        true,
    )
}

fn blurb_card(painter: &mut Painter, settings: &Settings, setting_id: SettingId, this_rect: Rect) {
    painter.rect(this_rect, faded(vd::SURFACE_BASE, 0.85), vd::RADIUS_M);
    painter.border(this_rect, vd::BORDER_HAIRLINE, 1.0, vd::RADIUS_M, None);
    painter.push_clip(this_rect);
    let specification = setting_id.spec();
    let x = this_rect.x + 16.0;
    painter.text(
        specification.label,
        x,
        this_rect.y + 28.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    for (text_line, contents) in settings.blurb(setting_id).iter().enumerate() {
        painter.text(
            contents,
            x,
            this_rect.y + 52.0 + 22.0 * text_line as f32,
            ty::CAPTION,
            vd::TEXT_SECONDARY,
            false,
        );
    }
    painter.pop_clip();
}

fn tabs(painter: &mut Painter, resource_view: &View, x: f32, right: f32) {
    let y = 132.0;
    let h = 42.0;
    let nested = right - x;
    let first_tab = usize::from(resource_view.native_pause);
    let end_tab = if resource_view.achievements_enabled {
        Tab::ALL.len()
    } else {
        Tab::ALL.len() - 1
    };
    let tabs = &Tab::ALL[first_tab..end_tab];
    let count = tabs.len();
    let mut widths = [0.0f32; Tab::ALL.len()];
    for (this_index, tab) in tabs.iter().enumerate() {
        widths[this_index] = painter.measure(tab.short_label(), ty::CAPTION, false) + 12.0;
    }
    let total = widths.iter().sum::<f32>();
    let extra = ((nested - total) / count as f32).max(0.0);
    let factor = (nested / total).min(1.0);
    let mut xs = [0.0f32; Tab::ALL.len() + 1];
    xs[0] = x;
    for this_index in 0..count {
        widths[this_index] = widths[this_index] * factor + extra;
        xs[this_index + 1] = xs[this_index] + widths[this_index];
    }
    let bar = Rect::new(x, y, nested, h);
    painter.rect(bar, faded(vd::SURFACE_BASE, 0.85), vd::RADIUS_PILL);
    let latest = count - 1;
    let position = (resource_view.tab_pos - first_tab as f32).clamp(0.0, latest as f32);
    let (i0, frac) = (position.floor() as usize, position.fract());
    let i1 = (i0 + 1).min(latest);
    let ix = lerp(xs[i0], xs[i1], frac);
    let iw = lerp(widths[i0], widths[i1], frac);
    painter.rect(
        Rect::new(ix + 3.0, y + 3.0, iw - 6.0, h - 6.0),
        vd::SURFACE_HOVER,
        vd::RADIUS_PILL,
    );
    painter.gradient(
        Rect::new(ix + iw * 0.5 - 16.0, y + h - 7.0, 32.0, 3.0),
        vd::SUNSET_STOPS,
        90.0,
        1.5,
    );
    for (this_index, tab) in tabs.iter().enumerate() {
        let color = if *tab == resource_view.tab {
            vd::TEXT_PRIMARY
        } else {
            vd::TEXT_SECONDARY
        };
        let slot = Rect::new(xs[this_index], y, widths[this_index], h);
        painter.push_clip(slot);
        painter.text_center(
            tab.short_label(),
            xs[this_index] + widths[this_index] * 0.5,
            y + 27.0,
            ty::CAPTION,
            color,
        );
        painter.pop_clip();
        painter.hit(node::TAB_BASE + tab.index() as u32, Part::Tab, slot);
    }
}

fn when_color(when: When) -> Rgba {
    match when {
        When::Now => vd::STATUS_SUCCESS,
        When::Reset => vd::STATUS_INFO,
        When::Start => vd::STATUS_WARNING,
    }
}

fn octagon(painter: &mut Painter, x: f32, cy: f32, size: f32) {
    painter.shape(
        Rect::new(x, cy - size * 0.5, size, size),
        Shape::Octagon,
        vd::STATUS_DANGER,
    );
    let bar = (size * 0.11).max(2.0);
    painter.rect(
        Rect::new(x + (size - bar) * 0.5, cy - size * 0.28, bar, size * 0.36),
        vd::TEXT_PRIMARY,
        1.0,
    );
    painter.rect(
        Rect::new(x + (size - bar) * 0.5, cy + size * 0.16, bar, bar),
        vd::TEXT_PRIMARY,
        1.0,
    );
}

fn focus_frame(painter: &mut Painter, this_rect: Rect) {
    painter.rect(this_rect, vd::FOCUS_FILL, vd::RADIUS_M);
    painter.border(
        this_rect,
        vd::FOCUS_RING,
        2.0,
        vd::RADIUS_M,
        Some((vd::FOCUS_GLOW, 12.0)),
    );
}

fn rows(painter: &mut Painter, resource_view: &View, x: f32, right: f32, scroll: f32) {
    let nested = right - x;
    let row_count = resource_view.rows.len();
    let ring =
        resource_view.sheet_open && resource_view.focus_visible && resource_view.focus < row_count;
    if ring {
        let fy = ROWS_TOP
            + resource_view
                .focus_y
                .clamp(0.0, (row_count - 1) as f32 * ROW_H)
            - scroll;
        focus_frame(painter, Rect::new(x - 16.0, fy, nested + 32.0, ROW_H - 6.0));
    }
    for (this_index, &row) in resource_view.rows.as_slice().iter().enumerate() {
        let y = ROWS_TOP + this_index as f32 * ROW_H - scroll;
        if y + ROW_H < ROWS_TOP - 4.0 {
            continue;
        }
        let table_row = Rect::new(x - 16.0, y, nested + 32.0, ROW_H - 6.0);
        let focused = ring && this_index == resource_view.focus;
        let hovered = resource_view.sheet_open && resource_view.hover == Some(this_index);
        if hovered && !focused {
            painter.rect(table_row, vd::SURFACE_HOVER, vd::RADIUS_M);
        }
        let flash = resource_view.flash[row.index()];
        if flash > 0.01 {
            painter.border(
                table_row,
                faded(vd::ACCENT_CYAN, 0.95 * flash),
                2.0,
                vd::RADIUS_M,
                Some((faded(vd::ACCENT_CYAN, 0.3 * flash), 10.0)),
            );
        } else if this_index + 1 < row_count
            && !focused
            && !hovered
            && !(ring && this_index + 1 == resource_view.focus)
            && resource_view.hover != Some(this_index + 1)
        {
            painter.rect(
                Rect::new(x, table_row.bottom() + 2.0, nested, 1.0),
                faded(vd::BORDER_HAIRLINE, 0.7),
                0.0,
            );
        }
        let specification = row.spec();
        let lw = painter.text(
            specification.label,
            x,
            y + 27.0,
            ty::LABEL,
            vd::TEXT_PRIMARY,
            false,
        );
        if resource_view.truth.involves(row) {
            octagon(painter, x + lw + 10.0, y + 21.0, 18.0);
        }
        let locked = resource_view.locked.contains(row);
        let clamped = resource_view.clamped.contains(row);
        let disabled_reason = row_disabled_reason(&resource_view.settings, row);
        let when = resource_view.effective[row.index()];
        let (wc, badge) = if locked {
            (
                vd::TEXT_TERTIARY,
                resource_view.lock_reasons[row.index()]
                    .unwrap_or(LockReason::Launch)
                    .label(),
            )
        } else if let Some(reason) = disabled_reason {
            (vd::TEXT_TERTIARY, reason)
        } else if clamped {
            (vd::STATUS_WARNING, "(clamped)")
        } else if when == When::Start {
            if resource_view.pending.contains(row) {
                (vd::STATUS_WARNING, "Restart required")
            } else {
                (vd::TEXT_SECONDARY, "Restart")
            }
        } else if row == SettingId::FrameGen && resource_view.status.fg_name == "Streamline" {
            (when_color(when), "Live · Streamline")
        } else if row == SettingId::FrameGen && resource_view.status.fg_name == "NGX" {
            (when_color(when), "Live · NGX")
        } else {
            (when_color(when), when.badge())
        };
        painter.rect(Rect::new(x + 1.0, y + 39.0, 6.0, 6.0), wc, vd::RADIUS_PILL);
        painter.text(badge, x + 13.0, y + 46.0, ty::OVERLINE, wc, false);

        let cy = y + 27.0;
        let value_color = if focused || hovered {
            vd::TEXT_PRIMARY
        } else {
            vd::TEXT_SECONDARY
        };
        let n = node::ROW_BASE + row.index() as u32;
        painter.hit(n, Part::Label, table_row);
        match specification.control {
            _ if locked || disabled_reason.is_some() => {
                painter.text_right(
                    value_label(resource_view, row),
                    right,
                    cy + 6.0,
                    ty::LABEL,
                    vd::TEXT_TERTIARY,
                    false,
                );
            }
            Control::Toggle => {
                let track = toggle(painter, right, cy, resource_view.settings.is_on(row));
                painter.hit(n, Part::Toggle, arrow_target(track, table_row));
            }
            Control::Choice => {
                let (left, right_arrow) = stepper(
                    painter,
                    right,
                    cy,
                    value_label(resource_view, row),
                    value_color,
                );
                painter.hit(n, Part::StepLeft, arrow_target(left, table_row));
                painter.hit(n, Part::StepRight, arrow_target(right_arrow, table_row));
            }
            Control::Slider => {
                let (track, knob_x) = slider(painter, right, cy, resource_view, row, value_color);
                let left = track.x - ARROW_PAD;
                let finish = track.right() + ARROW_PAD;
                painter.hit(
                    n,
                    Part::StepLeft,
                    Rect::new(left, table_row.y, knob_x - left, table_row.h),
                );
                painter.hit(
                    n,
                    Part::StepRight,
                    Rect::new(knob_x, table_row.y, finish - knob_x, table_row.h),
                );
            }
        }
    }
}

const ARROW_PAD: f32 = 6.0;

fn arrow_target(painted: Rect, table_row: Rect) -> Rect {
    Rect::new(
        painted.x - ARROW_PAD,
        table_row.y,
        painted.w + 2.0 * ARROW_PAD,
        table_row.h,
    )
}

fn toggle(painter: &mut Painter, right: f32, cy: f32, enabled: bool) -> Rect {
    let track = Rect::new(right - 52.0, cy - 14.0, 52.0, 28.0);
    if enabled {
        painter.gradient(
            track,
            vd::SUNSET_STOPS,
            vd::SUNSET_ANGLE_DEG,
            vd::RADIUS_PILL,
        );
    } else {
        painter.rect(track, vd::SURFACE_HOVER, vd::RADIUS_PILL);
        painter.border(track, vd::BORDER_CONTROL, 1.0, vd::RADIUS_PILL, None);
    }
    let kx = if enabled {
        track.x + 28.0
    } else {
        track.x + 4.0
    };
    let knob = if enabled {
        vd::TEXT_PRIMARY
    } else {
        vd::TEXT_SECONDARY
    };
    painter.rect(Rect::new(kx, cy - 10.0, 20.0, 20.0), knob, vd::RADIUS_PILL);
    track
}

fn value_label(resource_view: &View, setting_id: SettingId) -> &str {
    let stored = usize::from(resource_view.settings.get(setting_id))
        .checked_sub(usize::from(value::PRESET_FIRST_SAVED));
    match stored
        .and_then(|this_saved| resource_view.saved_presets.get(this_saved))
        .and_then(Option::as_ref)
    {
        Some(name) if setting_id == SettingId::GraphicsPreset => name.as_str(),
        _ if !resource_view.settings.is_known(setting_id) => resource_view.custom_labels
            [setting_id.index()]
        .as_ref()
        .map_or_else(|| resource_view.settings.label(setting_id), Line::as_str),
        _ => resource_view.settings.label(setting_id),
    }
}

fn stepper(painter: &mut Painter, right: f32, cy: f32, value: &str, color: Rgba) -> (Rect, Rect) {
    let right_arrow = Rect::new(right - 9.0, cy - 7.0, 9.0, 14.0);
    painter.shape(right_arrow, Shape::TriangleRight, vd::TEXT_SECONDARY);
    let x = painter.text_right(value, right - 22.0, cy + 6.0, ty::LABEL, color, false);
    let left_arrow = Rect::new(x - 22.0, cy - 7.0, 9.0, 14.0);
    painter.shape(left_arrow, Shape::TriangleLeft, vd::TEXT_SECONDARY);
    (left_arrow, right_arrow)
}

fn slider(
    painter: &mut Painter,
    right: f32,
    cy: f32,
    resource_view: &View,
    setting_id: SettingId,
    color: Rgba,
) -> (Rect, f32) {
    let this_settings = &resource_view.settings;
    let label = value_label(resource_view, setting_id);
    let tw = painter.measure(label, ty::LABEL, true);
    let value_x = right - tw.max(84.0);
    painter.text(label, value_x, cy + 6.0, ty::LABEL, color, true);
    let w = 150.0;
    let x = value_x - 18.0 - w;
    let steps = setting_id.spec().options.len().saturating_sub(1).max(1) as f32;
    let f = this_settings.get(setting_id) as f32 / steps;
    let d = setting_id.spec().default as f32 / steps;
    painter.rect(
        Rect::new(x, cy - 3.0, w, 6.0),
        vd::SURFACE_HOVER,
        vd::RADIUS_PILL,
    );
    painter.rect(
        Rect::new(x, cy - 3.0, w * f, 6.0),
        vd::ACCENT_CYAN,
        vd::RADIUS_PILL,
    );
    painter.rect(
        Rect::new(x + w * d - 1.0, cy - 9.0, 2.0, 18.0),
        vd::TEXT_TERTIARY,
        1.0,
    );
    let kx = x + w * f;
    painter.rect(
        Rect::new(kx - 9.0, cy - 9.0, 18.0, 18.0),
        vd::TEXT_PRIMARY,
        vd::RADIUS_PILL,
    );
    (Rect::new(x, cy - 3.0, w, 6.0), kx)
}

fn conflict_card(painter: &mut Painter, resource_view: &View, this_rect: Rect) {
    let Some((feature, status)) = resource_view.truth.first() else {
        return;
    };
    let blocked = matches!(status, Status::Blocked { .. });
    let (tone, text_tone, verb) = if blocked {
        (vd::STATUS_DANGER, vd::STATUS_DANGER_TEXT, "blocked")
    } else {
        (vd::STATUS_WARNING, vd::STATUS_WARNING, "adjusted")
    };
    painter.rect(this_rect, faded(vd::SURFACE_VOID, 0.55), vd::RADIUS_M);
    painter.rect(this_rect, faded(tone, 0.10), vd::RADIUS_M);
    painter.border(this_rect, faded(tone, 0.55), 1.0, vd::RADIUS_M, None);
    octagon(painter, this_rect.x + 18.0, this_rect.y + 30.0, 24.0);
    let more = resource_view.truth.count().saturating_sub(1);
    let title: Line<80> = if more > 0 {
        Line::format(format_args!("{} {verb} · +{more} more", feature.title()))
    } else {
        Line::format(format_args!("{} {verb}", feature.title()))
    };
    painter.text(
        title.as_str(),
        this_rect.x + 54.0,
        this_rect.y + 36.0,
        ty::LABEL,
        text_tone,
        false,
    );
    let why_x = this_rect.x + 54.0;
    let ww = painter.text(
        "Why?",
        why_x,
        this_rect.y + 72.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    painter.text(
        status.reason(),
        why_x + ww + 8.0,
        this_rect.y + 72.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
        false,
    );
    if resource_view.truth.first_fix().is_none() {
        return;
    }

    let label = "Auto-Fix";
    let lw = painter.measure(label, ty::LABEL, false);
    let pill = Rect::new(
        this_rect.right() - 16.0 - lw - 32.0,
        this_rect.y + 12.0,
        lw + 32.0,
        36.0,
    );
    painter.border(
        pill,
        faded(vd::ACCENT_CYAN, 0.0),
        1.0,
        vd::RADIUS_PILL,
        Some((faded(vd::ACCENT_CYAN, 0.45), 10.0)),
    );
    painter.rect(pill, vd::ACCENT_CYAN, vd::RADIUS_PILL);
    painter.text(
        label,
        pill.x + 16.0,
        pill.y + 24.0,
        ty::LABEL,
        vd::ON_ACCENT,
        false,
    );
    let gw = glyph_width(painter, resource_view.device, Cue::Fix);
    let gx = pill.x - 10.0 - gw;
    glyph(painter, resource_view.device, Cue::Fix, gx, pill.y + 18.0);
    painter.hit(
        node::FIX,
        Part::Button,
        Rect::new(
            gx - 4.0,
            pill.y - 4.0,
            pill.right() - gx + 8.0,
            pill.h + 8.0,
        ),
    );
}

fn restart_banner(painter: &mut Painter, resource_view: &View, this_rect: Rect) {
    painter.rect(this_rect, faded(vd::SURFACE_VOID, 0.62), vd::RADIUS_M);
    painter.rect(this_rect, faded(vd::STATUS_WARNING, 0.09), vd::RADIUS_M);
    painter.border(
        this_rect,
        faded(vd::STATUS_WARNING, 0.55),
        1.0,
        vd::RADIUS_M,
        None,
    );
    painter.restart_icon(
        this_rect.x + 30.0,
        this_rect.y + 30.0,
        11.0,
        vd::STATUS_WARNING,
    );
    let (head, tail) = restart_banner_lines(resource_view.pending.count());
    let x = this_rect.x + 56.0;
    painter.text(
        head.as_str(),
        x,
        this_rect.y + 32.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    let (lead, link) = tail.split_at(tail.len() - "Restart later".len());
    let lw = painter.text(
        lead,
        x,
        this_rect.y + 58.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
        false,
    );
    let lx = x + lw;
    let kw = painter.text(
        link,
        lx,
        this_rect.y + 58.0,
        ty::CAPTION,
        vd::ACCENT_CYAN,
        false,
    );
    painter.rect(
        Rect::new(lx, this_rect.y + 62.0, kw, 1.5),
        vd::ACCENT_CYAN,
        0.0,
    );
    let link_r = Rect::new(lx - 8.0, this_rect.y + 40.0, kw + 16.0, 30.0);
    if resource_view.sheet_open && resource_view.focus == resource_view.rows.len() {
        focus_frame(painter, link_r);
    }
    painter.hit(node::LATER, Part::Button, link_r);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    Change,
    Back,
    Fix,
    Mode,
    Tabs,
}

const CUES: [Cue; 5] = [Cue::Change, Cue::Back, Cue::Fix, Cue::Mode, Cue::Tabs];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Face {
    A,
    B,
    X,
    Y,
    Cross,
    Circle,
    Square,
    Triangle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Glyph {
    Face(Face),
    Caps(&'static str, Option<&'static str>),
}

fn glyph_for(device: Device, cue: Cue) -> Glyph {
    match (device, cue) {
        (Device::Xbox, Cue::Change) => Glyph::Face(Face::A),
        (Device::Xbox, Cue::Back) => Glyph::Face(Face::B),
        (Device::Xbox, Cue::Fix) => Glyph::Face(Face::X),
        (Device::Xbox, Cue::Mode) => Glyph::Face(Face::Y),
        (Device::Xbox, Cue::Tabs) => Glyph::Caps("LB", Some("RB")),
        (Device::PlayStation, Cue::Change) => Glyph::Face(Face::Cross),
        (Device::PlayStation, Cue::Back) => Glyph::Face(Face::Circle),
        (Device::PlayStation, Cue::Fix) => Glyph::Face(Face::Square),
        (Device::PlayStation, Cue::Mode) => Glyph::Face(Face::Triangle),
        (Device::PlayStation, Cue::Tabs) => Glyph::Caps("L1", Some("R1")),
        (Device::Keyboard, Cue::Change) => Glyph::Caps("Enter", None),
        (Device::Keyboard, Cue::Back) => Glyph::Caps("Esc", None),
        (Device::Keyboard, Cue::Fix) => Glyph::Caps("X", None),
        (Device::Keyboard, Cue::Mode) => Glyph::Caps("M", None),
        (Device::Keyboard, Cue::Tabs) => Glyph::Caps("Tab", None),
    }
}

const FACE: f32 = 24.0;

fn caps_width(painter: &mut Painter, label: &str) -> f32 {
    (painter.measure(label, ty::OVERLINE, false) + 14.0).max(26.0)
}

fn glyph_width(painter: &mut Painter, device: Device, cue: Cue) -> f32 {
    match glyph_for(device, cue) {
        Glyph::Face(_) => FACE,
        Glyph::Caps(first, None) => caps_width(painter, first),
        Glyph::Caps(left, Some(right)) => {
            caps_width(painter, left) + 4.0 + caps_width(painter, right)
        }
    }
}

fn glyph(painter: &mut Painter, device: Device, cue: Cue, x: f32, cy: f32) -> f32 {
    match glyph_for(device, cue) {
        Glyph::Face(this_face) => {
            face(painter, this_face, x, cy);
            FACE
        }
        Glyph::Caps(first, second) => {
            let mut w = painter.keycap(first, x, cy, vd::TEXT_PRIMARY);
            if let Some(this_second) = second {
                w += 4.0 + painter.keycap(this_second, x + w + 4.0, cy, vd::TEXT_PRIMARY);
            }
            w
        }
    }
}

fn face(painter: &mut Painter, this_face: Face, x: f32, cy: f32) {
    let this_rect = Rect::new(x, cy - FACE * 0.5, FACE, FACE);
    let (cx, s) = (x + FACE * 0.5, FACE * 0.22);
    let letter = |painter: &mut Painter, fill: Rgba, contents: &str| {
        painter.rect(this_rect, fill, vd::RADIUS_PILL);
        painter.text_center(contents, cx, cy + 5.0, ty::OVERLINE, vd::ON_ACCENT);
    };
    match this_face {
        Face::A => letter(painter, vd::STATUS_SUCCESS, "A"),
        Face::B => letter(painter, vd::STATUS_DANGER_TEXT, "B"),
        Face::X => letter(painter, vd::STATUS_INFO, "X"),
        Face::Y => letter(painter, vd::STATUS_WARNING, "Y"),
        _ => {
            painter.rect(this_rect, vd::SURFACE_HOVER, vd::RADIUS_PILL);
            painter.border(this_rect, vd::BORDER_CONTROL, 1.0, vd::RADIUS_PILL, None);
            match this_face {
                Face::Cross => {
                    painter.segment([cx - s, cy - s], [cx + s, cy + s], 2.0, vd::STATUS_INFO);
                    painter.segment([cx - s, cy + s], [cx + s, cy - s], 2.0, vd::STATUS_INFO);
                }
                Face::Circle => painter.border(
                    Rect::new(cx - s, cy - s, s * 2.0, s * 2.0),
                    vd::STATUS_DANGER_TEXT,
                    2.0,
                    vd::RADIUS_PILL,
                    None,
                ),
                Face::Square => painter.border(
                    Rect::new(cx - s, cy - s, s * 2.0, s * 2.0),
                    vd::ACCENT_MAGENTA,
                    2.0,
                    1.0,
                    None,
                ),
                _ => {
                    let (left, right, c) = (
                        [cx, cy - s * 1.1],
                        [cx + s * 1.1, cy + s * 0.8],
                        [cx - s * 1.1, cy + s * 0.8],
                    );
                    for (u, w) in [(left, right), (right, c), (c, left)] {
                        painter.segment(u, w, 2.0, vd::STATUS_SUCCESS);
                    }
                }
            }
        }
    }
}

fn cue_label(resource_view: &View, cue: Cue) -> &'static str {
    match cue {
        Cue::Change => "Change",
        Cue::Back => "Close",
        Cue::Fix if resource_view.truth.first_fix().is_none() && resource_view.undo_live => "Undo",
        Cue::Fix => "Auto-Fix",
        Cue::Mode => "Simple / Advanced",
        Cue::Tabs => "Tabs",
    }
}

fn glyph_bar(painter: &mut Painter, resource_view: &View, x: f32, cy: f32) {
    let mut cx = x;
    for cue in CUES {
        if cue == Cue::Fix && resource_view.truth.first_fix().is_none() && !resource_view.undo_live
        {
            continue;
        }
        cx += glyph(painter, resource_view.device, cue, cx, cy) + 8.0;
        cx += painter.text(
            cue_label(resource_view, cue),
            cx,
            cy + 5.0,
            ty::CAPTION,
            vd::TEXT_SECONDARY,
            false,
        ) + 22.0;
    }
}

pub fn rate_line_with_status(statistics: &PerfStats, status: &PerfStatus) -> Line<96> {
    use core::fmt::Write;
    let mut text_line = if statistics.samples == 0 {
        Line::format(format_args!("-- FPS | -- ms"))
    } else if let Some((base, output)) = base_and_output_fps(statistics, status) {
        Line::format(format_args!(
            "{:.0}->{:.0} FPS ({}x) | {:.1} ms",
            base, output, status.fg_factor, statistics.frame_ms
        ))
    } else {
        Line::format(format_args!(
            "{:.0} FPS | {:.1} ms",
            statistics.fps, statistics.frame_ms
        ))
    };
    let (consumed, total) = (status.vram_used_gb, status.vram_total_gb);
    if consumed.is_finite() && consumed >= 0.0 && total.is_finite() && total > 0.0 {
        let entire = total.round();
        let _ = if (total - entire).abs() < 0.05 {
            write!(text_line, " | VRAM {consumed:.1}/{entire:.0}G")
        } else {
            write!(text_line, " | VRAM {consumed:.1}/{total:.1}G")
        };
    }
    let ram = status.ram_used_gb;
    if ram.is_finite() && ram > 0.0 {
        let _ = write!(text_line, " | RAM {ram:.1}G");
    }
    text_line
}

fn rate_line(statistics: &PerfStats) -> Line<40> {
    if statistics.samples == 0 {
        Line::format(format_args!("-- FPS · -- ms"))
    } else {
        Line::format(format_args!(
            "{:.0} FPS · {:.1} ms",
            statistics.fps, statistics.frame_ms
        ))
    }
}

fn hud_specs_line(status: &PerfStatus) -> Option<&str> {
    let specs = status.specs.as_str();
    (!specs.is_empty()).then_some(specs)
}

fn hud_layout(
    painter: &mut Painter,
    resource_view: &View,
    rate: &str,
    specs: Option<&str>,
    details: &[Line<128>],
) -> Rect {
    let mut base = painter.measure(rate, ty::CAPTION, true);
    if let Some(specs) = specs {
        base = base.max(painter.measure(specs, ty::CAPTION, true));
    }
    let detail = details.iter().fold(base, |width, text_line| {
        width.max(painter.measure(text_line.as_str(), ty::CAPTION, true))
    });
    let morph = resource_view.hud_morph.clamp(0.0, 1.0);
    let w = (lerp(base, detail, morph) + 20.0).min(painter.full_w() - 2.0 * HUD_MARGIN);
    let compact_h = HUD_COMPACT_H
        + if specs.is_some() {
            HUD_DETAIL_ROW_H
        } else {
            0.0
        };
    let h = compact_h + details.len() as f32 * HUD_DETAIL_ROW_H * morph;
    let sheet_w = resource_view.sheet_visible_w(painter.full_w());
    let avail_w = (painter.full_w() - sheet_w).max(w + 2.0 * HUD_MARGIN);
    let x = if resource_view.status.hud_corner.is_center() {
        ((avail_w - w) * 0.5).max(HUD_MARGIN)
    } else if resource_view.status.hud_corner.is_right() {
        (avail_w - HUD_MARGIN - w).max(HUD_MARGIN)
    } else {
        HUD_MARGIN
    };
    let y = if resource_view.status.hud_corner.is_bottom() {
        (painter.full_h() - HUD_MARGIN - h).max(HUD_MARGIN)
    } else {
        HUD_MARGIN
    };
    Rect::new(x, y, w, h)
}

fn timing_line(gpu_millis: Option<f32>, cpu_millis: f32) -> Option<Line<128>> {
    let gpu = gpu_millis.filter(|gpu_m| gpu_m.is_finite() && *gpu_m >= 0.0);
    let cpu = (cpu_millis.is_finite() && cpu_millis > 0.0).then_some(cpu_millis);
    match (gpu, cpu) {
        (Some(g), Some(c)) => Some(Line::format(format_args!(
            "GPU  {g:.1} ms  |  CPU  {c:.1} ms"
        ))),
        (Some(g), None) => Some(Line::format(format_args!("GPU  {g:.1} ms"))),
        (None, Some(c)) => Some(Line::format(format_args!("CPU  {c:.1} ms"))),
        (None, None) => None,
    }
}

fn hud_details(resource_view: &View) -> ([Line<128>; 3], usize) {
    let status = &resource_view.status;
    let low_line =
        if let Some((base, output)) = base_and_output_low1_fps(&resource_view.stats, status) {
            Line::format(format_args!("1% low  {base:.0}->{output:.0} FPS"))
        } else if resource_view.stats.low1_fps.is_finite() && resource_view.stats.low1_fps > 0.0 {
            Line::format(format_args!(
                "1% low  {:.0} FPS",
                resource_view.stats.low1_fps
            ))
        } else {
            Line::format(format_args!("1% low  --"))
        };
    let (fg, _) = fg_line(status);
    let upscaler = if status.upscaler.is_empty() {
        "Native"
    } else {
        status.upscaler
    };
    let mut table_rows = [Line::new(), Line::new(), Line::new()];
    let mut length = 0;
    table_rows[length] = low_line;
    length += 1;
    if let Some(timing) = timing_line(resource_view.stats.gpu_ms, resource_view.stats.cpu_ms) {
        table_rows[length] = timing;
        length += 1;
    }
    table_rows[length] = Line::format(format_args!("{upscaler}  |  {}", fg.as_str()));
    length += 1;
    (table_rows, length)
}

fn chip(painter: &mut Painter, x: f32, y: f32, label: &str, fill: Option<Rgba>) -> f32 {
    let w = painter.measure(label, ty::OVERLINE, false) + 20.0;
    let this_rect = Rect::new(x, y, w, 24.0);
    match fill {
        Some(this_fill) => painter.rect(this_rect, this_fill, vd::RADIUS_PILL),
        None => painter.gradient(
            this_rect,
            vd::SUNSET_STOPS,
            vd::SUNSET_ANGLE_DEG,
            vd::RADIUS_PILL,
        ),
    }
    painter.text(
        label,
        x + 10.0,
        y + 17.0,
        ty::OVERLINE,
        vd::ON_ACCENT,
        false,
    );
    w
}

struct Chips {
    fg: Line<24>,
    items: [(&'static str, Option<Rgba>); 3],
    len: usize,
}

fn chips(perf_status: &PerfStatus) -> Chips {
    let name = if perf_status.fg_name.is_empty() {
        "FG"
    } else {
        perf_status.fg_name
    };
    let fg = if perf_status.fg == FgHealth::Off {
        Line::new()
    } else {
        Line::format(format_args!("{name} {}×", perf_status.fg_factor))
    };
    let mut output = Chips {
        fg,
        items: [("", None); 3],
        len: 0,
    };
    let mut push = |label: &'static str, rgba: Rgba| {
        output.items[output.len] = (label, Some(rgba));
        output.len += 1;
    };
    if !perf_status.upscaler.is_empty() {
        push(perf_status.upscaler, vd::ACCENT_CYAN);
    }
    if perf_status.rt {
        push("RT", vd::STATUS_EXPERIMENTAL);
    }
    if perf_status.hdr {
        push("HDR", vd::STATUS_INFO);
    }
    output
}

fn chips_width(painter: &mut Painter, chips: &Chips) -> f32 {
    let mut w = 0.0;
    if !chips.fg.as_str().is_empty() {
        w += painter.measure(chips.fg.as_str(), ty::OVERLINE, false) + 26.0;
    }
    for (label, _) in &chips.items[..chips.len] {
        w += painter.measure(label, ty::OVERLINE, false) + 26.0;
    }
    (w - 6.0).max(0.0)
}

fn draw_chips(painter: &mut Painter, chips: &Chips, x: f32, y: f32) {
    let mut cx = x;
    if !chips.fg.as_str().is_empty() {
        cx += chip(painter, cx, y, chips.fg.as_str(), None) + 6.0;
    }
    for (label, fill) in &chips.items[..chips.len] {
        cx += chip(painter, cx, y, label, *fill) + 6.0;
    }
}

fn health_color(fps: f32) -> Rgba {
    if fps >= 58.0 {
        vd::STATUS_SUCCESS
    } else if fps >= 40.0 {
        vd::STATUS_WARNING
    } else {
        vd::ACCENT_CORAL
    }
}

fn is_classic_hud(resource_view: &View) -> bool {
    resource_view.settings.get(SettingId::PerfOverlayStyle) == value::PERF_STYLE_CLASSIC
}

fn lerp_rect(area: Rect, this_rect: Rect, amount: f32) -> Rect {
    Rect::new(
        lerp(area.x, this_rect.x, amount),
        lerp(area.y, this_rect.y, amount),
        lerp(area.w, this_rect.w, amount),
        lerp(area.h, this_rect.h, amount),
    )
}

fn classic_rate_line(resource_view: &View) -> Line<64> {
    if let Some((raw_value, presented)) =
        base_and_output_fps(&resource_view.stats, &resource_view.status)
    {
        Line::format(format_args!(
            "{raw_value:.0}->{presented:.0} FPS · {:.1} ms",
            resource_view.stats.frame_ms
        ))
    } else {
        Line::format(format_args!("{}", rate_line(&resource_view.stats).as_str()))
    }
}

fn classic_fps(resource_view: &View) -> Line<32> {
    if let Some((raw_value, presented)) =
        base_and_output_fps(&resource_view.stats, &resource_view.status)
    {
        Line::format(format_args!("{raw_value:.0}->{presented:.0}"))
    } else if resource_view.stats.samples == 0 {
        Line::format(format_args!("--"))
    } else {
        Line::format(format_args!("{:.0}", resource_view.stats.fps))
    }
}

fn classic_hud_frames(painter: &mut Painter, resource_view: &View) -> (Rect, Rect) {
    let margin = CLASSIC_HUD_MARGIN;
    let corner = resource_view.status.hud_corner;
    let available = painter.full_w() - resource_view.sheet_visible_w(painter.full_w());
    let width_limit = (available - 2.0 * margin).max(1.0);
    let full_h = painter.full_h();
    let bottom = corner.is_bottom();
    let drop =
        (1.0 - resource_view.hud_vis) * if bottom { 14.0 } else { -14.0 } * resource_view.motion();
    let frame = |w: f32, amount: f32| {
        let w = w.min(width_limit);
        let x = if corner.is_center() {
            ((available - w) * 0.5).max(margin)
        } else if corner.is_right() {
            (available - margin - w).max(margin)
        } else {
            margin
        };
        let y = if bottom {
            (full_h - margin - amount).max(margin)
        } else {
            margin
        };
        Rect::new(x, y + drop, w, amount)
    };
    let rate = classic_rate_line(resource_view);
    let rate_w = painter.measure(rate.as_str(), ty::LABEL, true);
    let cw = chips_width(painter, &chips(&resource_view.status));
    let compact_w = 18.0 + 8.0 + 10.0 + rate_w + if cw > 0.0 { 16.0 + cw } else { 0.0 } + 12.0;
    (
        frame(compact_w, CLASSIC_HUD_COMPACT_H),
        frame(CLASSIC_HUD_EXPANDED_W, CLASSIC_HUD_EXPANDED_H),
    )
}

fn classic_specs_rect(resource_view: &View, hud: Rect) -> Rect {
    let y = if resource_view.status.hud_corner.is_bottom() {
        hud.y - CLASSIC_SPEC_GAP - CLASSIC_SPEC_H
    } else {
        hud.bottom() + CLASSIC_SPEC_GAP
    };
    Rect::new(hud.x, y, hud.w, CLASSIC_SPEC_H)
}

fn classic_hud_footprint(painter: &mut Painter, resource_view: &View) -> Rect {
    let (compact, expanded) = classic_hud_frames(painter, resource_view);
    let hud = lerp_rect(compact, expanded, resource_view.hud_morph.clamp(0.0, 1.0));
    if hud_specs_line(&resource_view.status).is_some() {
        let specs = classic_specs_rect(resource_view, hud);
        Rect::new(
            hud.x,
            hud.y.min(specs.y),
            hud.w,
            hud.h + CLASSIC_SPEC_GAP + CLASSIC_SPEC_H,
        )
    } else {
        hud
    }
}

fn classic_hud(painter: &mut Painter, resource_view: &View) {
    let vis = resource_view.hud_vis;
    let morph = resource_view.hud_morph.clamp(0.0, 1.0);
    let chips_result = chips(&resource_view.status);
    let rate = classic_rate_line(resource_view);
    let (compact, expanded) = classic_hud_frames(painter, resource_view);
    let lerp_rect_result = lerp_rect(compact, expanded, morph);
    let radius = lerp(CLASSIC_HUD_COMPACT_H * 0.5, vd::RADIUS_L, morph);
    painter.set_opacity(vis);
    painter.glass(
        lerp_rect_result,
        vd::GLASS_TINT_FULL,
        [radius; 4],
        vd::SHEEN_MAX,
    );
    sheen_line(
        painter,
        Rect::new(
            lerp_rect_result.x + radius,
            lerp_rect_result.y,
            (lerp_rect_result.w - radius * 2.0).max(0.0),
            1.0,
        ),
        0.35,
    );
    painter.push_clip(lerp_rect_result);
    let compact_alpha = (1.0 - morph * 2.5).clamp(0.0, 1.0) * vis;
    if compact_alpha > VISIBLE {
        painter.set_opacity(compact_alpha);
        let cy = compact.y + CLASSIC_HUD_COMPACT_H * 0.5;
        let x = compact.x + 18.0;
        painter.rect(
            Rect::new(x, cy - 4.0, 8.0, 8.0),
            health_color(resource_view.stats.fps),
            vd::RADIUS_PILL,
        );
        let rate_w = painter.text(
            rate.as_str(),
            x + 18.0,
            cy + 6.0,
            ty::LABEL,
            vd::TEXT_PRIMARY,
            true,
        );
        draw_chips(painter, &chips_result, x + 18.0 + rate_w + 16.0, cy - 12.0);
    }
    let expanded_alpha = ((morph - 0.35) / 0.65).clamp(0.0, 1.0) * vis;
    if expanded_alpha > VISIBLE {
        painter.set_opacity(expanded_alpha);
        classic_expanded_hud(
            painter,
            resource_view,
            Rect::new(
                lerp_rect_result.x,
                lerp_rect_result.y,
                expanded.w,
                CLASSIC_HUD_EXPANDED_H,
            ),
            &chips_result,
        );
    }
    painter.pop_clip();
    if let Some(specs) = hud_specs_line(&resource_view.status) {
        let specs_rect = classic_specs_rect(resource_view, lerp_rect_result);
        painter.set_opacity(vis);
        painter.glass(specs_rect, vd::GLASS_TINT_FULL, [12.0; 4], vd::SHEEN_MAX);
        painter.push_clip(specs_rect);
        painter.text(
            specs,
            specs_rect.x + 12.0,
            specs_rect.y + 17.0,
            ty::CAPTION,
            vd::TEXT_PRIMARY,
            true,
        );
        painter.pop_clip();
    }
    painter.set_opacity(1.0);
}

fn frame_time(millis: Option<f32>) -> Line<16> {
    match millis {
        Some(millis) => Line::format(format_args!("{millis:.1} ms")),
        None => Line::format(format_args!("-")),
    }
}

fn classic_expanded_hud(
    painter: &mut Painter,
    resource_view: &View,
    this_rect: Rect,
    chips: &Chips,
) {
    let x = this_rect.x + 20.0;
    let nested = this_rect.w - 40.0;
    let this_statistics = &resource_view.stats;
    let fps = classic_fps(resource_view);
    let fw = painter.text(
        fps.as_str(),
        x,
        this_rect.y + 44.0,
        ty::TITLE_L,
        vd::TEXT_PRIMARY,
        true,
    );
    painter.text(
        "FPS",
        x + fw + 6.0,
        this_rect.y + 44.0,
        ty::OVERLINE,
        vd::TEXT_SECONDARY,
        false,
    );
    let millis: Line<16> = Line::format(format_args!("{:.1} ms", this_statistics.frame_ms));
    painter.text_right(
        millis.as_str(),
        x + nested,
        this_rect.y + 44.0,
        ty::LABEL,
        vd::TEXT_SECONDARY,
        true,
    );
    draw_chips(painter, chips, x, this_rect.y + 58.0);

    let g = Rect::new(x, this_rect.y + 94.0, nested, 96.0);
    sparkline(painter, resource_view, g);

    let low = if this_statistics.low1_fps > 0.0 {
        Line::format(format_args!("{:.0} fps", this_statistics.low1_fps))
    } else {
        Line::format(format_args!("-"))
    };
    let columns = [
        ("GPU", frame_time(this_statistics.gpu_ms)),
        (
            "CPU",
            frame_time((this_statistics.cpu_ms > 0.0).then_some(this_statistics.cpu_ms)),
        ),
        ("1% LOW", low),
    ];
    let column_w = nested / 3.0;
    for (index, (label, contents)) in columns.iter().enumerate() {
        let cx = x + column_w * index as f32;
        painter.text(
            label,
            cx,
            this_rect.y + 216.0,
            ty::OVERLINE,
            vd::TEXT_SECONDARY,
            false,
        );
        painter.text(
            contents.as_str(),
            cx,
            this_rect.y + 240.0,
            ty::LABEL,
            vd::TEXT_PRIMARY,
            true,
        );
    }

    let current_state = &resource_view.status;
    let vy = this_rect.y + 272.0;
    painter.text("VRAM", x, vy, ty::OVERLINE, vd::TEXT_SECONDARY, false);
    let vram: Line<32> = Line::format(format_args!(
        "{:.1} / {:.1} GB",
        current_state.vram_used_gb, current_state.vram_total_gb
    ));
    painter.text_right(
        vram.as_str(),
        x + nested,
        vy,
        ty::CAPTION,
        vd::TEXT_PRIMARY,
        true,
    );
    let frac = current_state.vram_fraction();
    let bar = Rect::new(x, vy + 9.0, nested, 6.0);
    painter.rect(bar, vd::SURFACE_HOVER, vd::RADIUS_PILL);
    let fill = if frac > VRAM_CORAL {
        vd::ACCENT_CORAL
    } else if frac > VRAM_AMBER {
        vd::STATUS_WARNING
    } else {
        vd::STATUS_INFO
    };
    painter.rect(
        Rect::new(bar.x, bar.y, bar.w * frac, bar.h),
        fill,
        vd::RADIUS_PILL,
    );

    let (text_line, warn) = fg_line(current_state);
    let fy = this_rect.y + 318.0;
    let dot = if warn {
        vd::STATUS_WARNING
    } else if current_state.fg == FgHealth::Off {
        vd::TEXT_TERTIARY
    } else {
        vd::STATUS_SUCCESS
    };
    painter.rect(Rect::new(x, fy - 9.0, 8.0, 8.0), dot, vd::RADIUS_PILL);
    let color = if warn {
        vd::STATUS_WARNING
    } else {
        vd::TEXT_SECONDARY
    };
    painter.text(text_line.as_str(), x + 16.0, fy, ty::CAPTION, color, false);
}

fn spark_range(frame_millis: f32) -> f32 {
    if frame_millis > 20.0 {
        SPARK_MS_RANGE.max((frame_millis * 1.4).ceil())
    } else {
        SPARK_MS_RANGE
    }
}

fn sparkline(painter: &mut Painter, resource_view: &View, this_rect: Rect) {
    painter.rect(this_rect, faded(vd::SURFACE_VOID, 0.55), vd::RADIUS_S);
    let plot = this_rect.inset(8.0, 8.0);
    let span = spark_range(resource_view.stats.frame_ms);
    let to_y = |millis: f32| plot.bottom() - (millis.clamp(0.0, span) / span) * plot.h;
    for (millis, label) in [(16.6f32, "16.6"), (8.3, "8.3")] {
        let y = to_y(millis);
        painter.rect(
            Rect::new(plot.x + 34.0, y, plot.w - 34.0, 1.0),
            faded(vd::BORDER_CONTROL, 0.55),
            0.0,
        );
        painter.text(
            label,
            plot.x,
            y + 5.0,
            ty::OVERLINE,
            vd::TEXT_SECONDARY,
            true,
        );
    }
    let n = resource_view.spark_n.min(SPARK_FRAMES);
    if n < 2 {
        return;
    }
    let payload = &resource_view.spark[..n];
    let spike_millis = (resource_view.stats.frame_ms * 1.35).max(16.6);
    let x0 = plot.x + 38.0;
    let step = (plot.right() - x0) / (SPARK_FRAMES - 1) as f32;
    let begin = SPARK_FRAMES - n;
    let location = |number: usize| [x0 + (begin + number) as f32 * step, to_y(payload[number])];
    for index in 0..n - 1 {
        let spike = payload[index].max(payload[index + 1]) > spike_millis;
        let color = if spike {
            vd::ACCENT_CORAL
        } else {
            vd::ACCENT_CYAN
        };
        painter.segment(
            location(index),
            location(index + 1),
            if spike { 2.5 } else { 2.0 },
            color,
        );
    }
    for (index, &millis) in payload.iter().enumerate() {
        if millis > spike_millis {
            let [px, py] = location(index);
            painter.rect(
                Rect::new(px - 4.0, py - 4.0, 8.0, 8.0),
                vd::ACCENT_CORAL,
                vd::RADIUS_PILL,
            );
        }
    }
}

fn hud_footprint(painter: &mut Painter, resource_view: &View) -> Option<Rect> {
    if resource_view.hud_vis <= VISIBLE {
        return None;
    }
    if is_classic_hud(resource_view) {
        return Some(classic_hud_footprint(painter, resource_view));
    }
    let rate = rate_line_with_status(&resource_view.stats, &resource_view.status);
    let specs = hud_specs_line(&resource_view.status);
    let (details, length) = hud_details(resource_view);
    Some(hud_layout(
        painter,
        resource_view,
        rate.as_str(),
        specs,
        &details[..length],
    ))
}

fn hud(painter: &mut Painter, resource_view: &View) {
    if is_classic_hud(resource_view) {
        classic_hud(painter, resource_view);
        return;
    }
    let rate = rate_line_with_status(&resource_view.stats, &resource_view.status);
    let specs = hud_specs_line(&resource_view.status);
    let (details, length) = hud_details(resource_view);
    let details = &details[..length];
    let hud_layout_result = hud_layout(painter, resource_view, rate.as_str(), specs, details);
    painter.set_opacity(resource_view.hud_vis);
    painter.glass(hud_layout_result, HUD_PLATE, [HUD_RADIUS; 4], 0.0);
    painter.border(hud_layout_result, vd::BORDER_CONTROL, 1.0, HUD_RADIUS, None);
    painter.push_clip(hud_layout_result);
    let baseline = hud_layout_result.y + 17.0;
    painter.text(
        rate.as_str(),
        hud_layout_result.x + 10.0,
        baseline,
        ty::CAPTION,
        WHITE,
        true,
    );
    let mut table_row = 1usize;
    if let Some(specs) = specs {
        let y = baseline + HUD_DETAIL_ROW_H * table_row as f32;
        if y <= hud_layout_result.bottom() - 3.0 {
            painter.text(
                specs,
                hud_layout_result.x + 10.0,
                y,
                ty::CAPTION,
                vd::TEXT_PRIMARY,
                true,
            );
        }
        table_row += 1;
    }
    for text_line in details {
        let y = baseline + HUD_DETAIL_ROW_H * table_row as f32;
        if y > hud_layout_result.bottom() - 3.0 {
            break;
        }
        painter.text(
            text_line.as_str(),
            hud_layout_result.x + 10.0,
            y,
            ty::CAPTION,
            vd::TEXT_PRIMARY,
            true,
        );
        table_row += 1;
    }
    painter.pop_clip();
    painter.set_opacity(1.0);
}

pub fn fg_line(perf_status: &PerfStatus) -> (Line<96>, bool) {
    let name = if perf_status.fg_name.is_empty() {
        "FG"
    } else {
        perf_status.fg_name
    };
    let mut limit: Line<32> = Line::new();
    if perf_status.reflex_cap_fps > 0 {
        limit = Line::format(format_args!(
            " · Reflex {} fps cap",
            perf_status.reflex_cap_fps
        ));
    }
    match perf_status.fg {
        FgHealth::Off => (
            Line::format(format_args!("Frame generation off{}", limit.as_str())),
            false,
        ),
        FgHealth::Active => (
            Line::format(format_args!(
                "{name} {}×{}",
                perf_status.fg_factor,
                limit.as_str()
            )),
            false,
        ),
        FgHealth::Paused => (
            Line::format(format_args!(
                "{name} {}× paused{}",
                perf_status.fg_factor,
                limit.as_str()
            )),
            true,
        ),
        FgHealth::Fallback => (
            Line::format(format_args!("{name} fell back to 1×{}", limit.as_str())),
            true,
        ),
    }
}

#[derive(Clone, Copy)]
struct ToastLane {
    center: f32,
    avoid: Option<Rect>,
}

const TOAST_TOP: f32 = 36.0;
const TOAST_H: f32 = 44.0;
const TOAST_GAP: f32 = 12.0;
const TOAST_RISE: f32 = 24.0;

fn toast_rect(lane: ToastLane, w: f32, level: f32, motion: f32) -> Rect {
    let x = lane.center - w * 0.5;
    let hidden = 1.0 - level.clamp(0.0, 1.0);
    let y = match lane.avoid {
        Some(this_avoid)
            if x < this_avoid.right()
                && x + w > this_avoid.x
                && this_avoid.y < TOAST_TOP + TOAST_H + TOAST_GAP =>
        {
            TOAST_TOP.max(this_avoid.bottom() + TOAST_GAP) + hidden * TOAST_RISE * motion
        }
        _ => TOAST_TOP - hidden * (TOAST_TOP + 60.0) * motion,
    };
    Rect::new(x, y, w, TOAST_H)
}

fn toast_shell(painter: &mut Painter, area: Rect, level: f32) {
    painter.set_opacity(level.clamp(0.0, 1.0));
    painter.glass(area, vd::GLASS_TINT_FULL, [area.h * 0.5; 4], vd::SHEEN_MAX);
    sheen_line(
        painter,
        Rect::new(area.x + area.h * 0.5, area.y, area.w - area.h, 1.0),
        0.40,
    );
}

fn segments_width(painter: &mut Painter, segments: &[(&str, Tone)], token: TypeToken) -> f32 {
    segments
        .iter()
        .map(|(s, _)| painter.measure(s, token, false))
        .sum()
}

fn hint_toast(painter: &mut Painter, resource_view: &View, lane: ToastLane) {
    let segments = hint_segments(&resource_view.settings);
    let tw = segments_width(painter, &segments, ty::LABEL);
    let toast_rect_result = toast_rect(lane, tw + 64.0, resource_view.hint, resource_view.motion());
    toast_shell(painter, toast_rect_result, resource_view.hint);
    painter.gradient(
        Rect::new(
            toast_rect_result.x + 22.0,
            toast_rect_result.y + 18.0,
            8.0,
            8.0,
        ),
        vd::SUNSET_STOPS,
        vd::SUNSET_ANGLE_DEG,
        vd::RADIUS_PILL,
    );
    let mut x = toast_rect_result.x + 42.0;
    for (s, tone) in segments {
        x += painter.text(
            s,
            x,
            toast_rect_result.y + 28.0,
            ty::LABEL,
            tone.color(),
            false,
        );
    }
    painter.set_opacity(1.0);
}

fn notice_message(
    category: ToastKind,
    first_fixed: Option<(SettingId, u16, u16)>,
    fixed_length: usize,
    settings: &Settings,
) -> Line<224> {
    match (category, first_fixed, fixed_length) {
        (ToastKind::Screenshot(ScreenshotNotice::Saved(file_path)), _, _) => {
            Line::format(format_args!("Screenshot saved to {}", file_path.as_str()))
        }
        (ToastKind::Screenshot(ScreenshotNotice::Failed(error)), _, _) => {
            Line::format(format_args!("Couldn't save screenshot: {}", error.as_str()))
        }
        (ToastKind::BeerRrEnabled, _, _) => {
            let quality = SettingId::RtQuality;
            match settings.known(quality) {
                Some(chosen_mode) if chosen_mode != value::RT_STOCK => Line::format(format_args!(
                    "Beer RR on: DLSS + Ray Reconstruction + RT {} (restart to apply)",
                    settings.label(quality)
                )),
                _ => Line::format(format_args!(
                    "Beer RR on: DLSS + Ray Reconstruction (restart to apply)"
                )),
            }
        }
        (ToastKind::SettingSaved(SettingId::FrameGen, When::Start), _, _) => Line::format(
            format_args!("Saved — restart the game to start Streamline Frame Generation"),
        ),
        (ToastKind::SettingSaved(_, When::Start), _, _) => {
            Line::format(format_args!("Saved — restart to apply"))
        }
        (ToastKind::SettingSaved(_, When::Reset), _, _) => {
            Line::format(format_args!("Saved — applies at the next frame reset"))
        }
        (ToastKind::SettingSaved(_, When::Now), _, _) => Line::format(format_args!("Applied live")),
        (ToastKind::Undone, _, _) => Line::format(format_args!("Auto-Fix undone")),
        (ToastKind::BundleCapturing, _, _) => Line::format(format_args!("Capturing bug bundle...")),
        (ToastKind::PresetExported(name), _, _) => Line::format(format_args!(
            "Preset exported to presets\\{}",
            name.as_str()
        )),
        (ToastKind::ExportFailed, _, _) => Line::format(format_args!("Couldn't export the preset")),
        (ToastKind::Bundle(n), _, _) if n.is_saved() && n.in_default_folder() => {
            Line::format(format_args!(
                "Saved {}\\{} — Saved locally, nothing is uploaded automatically.",
                bundle::FOLDER,
                n.name()
            ))
        }
        (ToastKind::Bundle(n), _, _) if n.is_saved() => Line::format(format_args!(
            "Saved {} — Saved locally, nothing is uploaded automatically.",
            n.name()
        )),
        (ToastKind::Bundle(_), _, _) => Line::format(format_args!("Couldn't save the bug bundle")),
        (ToastKind::Achievement(n), _, _) => Line::format(format_args!("{}", n.title.as_str())),
        (ToastKind::ApplyFailed(identifier), _, _) => Line::format(format_args!(
            "Couldn't change {}, kept {}",
            identifier.spec().label,
            settings.label(identifier)
        )),
        (ToastKind::SaveFailed(identifier), _, _) => Line::format(format_args!(
            "{} changed but couldn't be saved",
            identifier.spec().label
        )),
        (_, Some((identifier, _, updated)), 1) => Line::format(format_args!(
            "Auto-Fix: {} turned {}",
            identifier.spec().label,
            identifier
                .spec()
                .options
                .get(updated as usize)
                .copied()
                .unwrap_or("")
        )),
        (_, _, n) => Line::format(format_args!("Auto-Fix changed {n} settings")),
    }
}

fn notice_toast(painter: &mut Painter, v: &View, lane: ToastLane) {
    let message = notice_message(v.notice_kind, v.fixed.get(0), v.fixed.len(), &v.settings);
    let mw = painter.measure(message.as_str(), ty::LABEL, false);
    let undo = v.undo_live && v.notice_kind == ToastKind::AutoFixed;
    let gw = glyph_width(painter, v.device, Cue::Fix);
    let uw = painter.measure("Undo", ty::LABEL, false);
    let tail = if undo { 24.0 + gw + 8.0 + uw } else { 0.0 };
    let toast_rect_result = toast_rect(lane, 42.0 + mw + tail + 22.0, v.notice, v.motion());
    toast_shell(painter, toast_rect_result, v.notice);
    let cy = toast_rect_result.y + toast_rect_result.h * 0.5;
    if matches!(
        v.notice_kind,
        ToastKind::Undone | ToastKind::BundleCapturing
    ) {
        painter.restart_icon(toast_rect_result.x + 26.0, cy, 7.0, vd::TEXT_SECONDARY);
    } else if matches!(
        v.notice_kind,
        ToastKind::ApplyFailed(_)
            | ToastKind::SaveFailed(_)
            | ToastKind::ExportFailed
            | ToastKind::Screenshot(ScreenshotNotice::Failed(_))
    ) || matches!(v.notice_kind, ToastKind::Bundle(n) if !n.is_saved())
    {
        octagon(painter, toast_rect_result.x + 17.0, cy, 16.0);
    } else {
        painter.check(toast_rect_result.x + 18.0, cy - 7.0, 14.0, vd::ACCENT_CYAN);
    }
    painter.text(
        message.as_str(),
        toast_rect_result.x + 42.0,
        cy + 6.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    if undo {
        let ux = toast_rect_result.x + 42.0 + mw + 24.0;
        painter.rect(
            Rect::new(ux - 12.0, cy - 12.0, 1.0, 24.0),
            vd::BORDER_STRONG,
            0.0,
        );
        glyph(painter, v.device, Cue::Fix, ux, cy);
        painter.text(
            "Undo",
            ux + gw + 8.0,
            cy + 6.0,
            ty::LABEL,
            vd::ACCENT_CYAN,
            false,
        );
        painter.hit(
            node::UNDO,
            Part::Button,
            Rect::new(
                ux - 8.0,
                toast_rect_result.y,
                gw + uw + 24.0,
                toast_rect_result.h,
            ),
        );
    }
    painter.set_opacity(1.0);
}

const ACH_GOLD: Rgba = Rgba::hex(0xF5C451);
const ACH_GOLD_LIGHT: Rgba = Rgba::hex(0xFFE58F);
const ACH_GOLD_DEEP: Rgba = Rgba::hex(0xC99326);
const ACH_EMERALD: Rgba = Rgba::hex(0x2ECC8F);
const ACH_SILVER: Rgba = Rgba::hex(0xD4DCE6);
const ACH_GRAPHITE: Rgba = Rgba::hex(0x11131A).with_alpha(242);

fn tier_accent(tier: AchievementTier) -> Rgba {
    match tier {
        AchievementTier::Gold => ACH_GOLD,
        AchievementTier::Mythic => ACH_GOLD_LIGHT,
        AchievementTier::Silver => ACH_SILVER,
        AchievementTier::Bronze => ACH_EMERALD,
    }
}

fn draw_trophy_emblem(
    painter: &mut Painter,
    cx: f32,
    cy: f32,
    amount: f32,
    tier: AchievementTier,
    unlocked: bool,
    secret_masked: bool,
) {
    let medallion = Rect::new(cx - amount, cy - amount, amount * 2.0, amount * 2.0);
    let accent = if unlocked {
        tier_accent(tier)
    } else {
        vd::TEXT_DISABLED
    };
    let fill = if !unlocked {
        faded(vd::SURFACE_BASE, 0.92)
    } else if tier.is_rare() {
        Rgba::hex(0x241C0E).with_alpha(244)
    } else if tier == AchievementTier::Silver {
        Rgba::hex(0x181E28).with_alpha(244)
    } else {
        Rgba::hex(0x0E211A).with_alpha(244)
    };
    let rim = if unlocked {
        faded(accent, 0.85)
    } else {
        vd::BORDER_HAIRLINE
    };
    painter.rect(medallion, fill, amount);
    painter.border(medallion, rim, 1.5, amount, None);

    let s = amount / 20.0;
    if secret_masked {
        // Minimal SDF padlock silhouette for masked secret achievements.
        painter.border(
            Rect::new(cx - 4.5 * s, cy - 8.5 * s, 9.0 * s, 9.0 * s),
            vd::TEXT_TERTIARY,
            2.0 * s,
            4.5 * s,
            None,
        );
        painter.rect(
            Rect::new(cx - 6.5 * s, cy - 1.5 * s, 13.0 * s, 10.0 * s),
            vd::TEXT_TERTIARY,
            2.2 * s,
        );
        painter.rect(
            Rect::new(cx - 1.4 * s, cy + 1.5 * s, 2.8 * s, 4.2 * s),
            vd::SURFACE_BASE,
            1.2 * s,
        );
        return;
    }

    // Left and right curved trophy handles.
    let handle_y = cy - 6.5 * s;
    let handle_w = 4.2 * s;
    let handle_h = 7.0 * s;
    painter.border(
        Rect::new(cx - 9.4 * s, handle_y, handle_w, handle_h),
        accent,
        1.5 * s,
        2.2 * s,
        None,
    );
    painter.border(
        Rect::new(cx + 5.2 * s, handle_y, handle_w, handle_h),
        accent,
        1.5 * s,
        2.2 * s,
        None,
    );
    // Trophy cup bowl (rounded bottom chalice).
    let cup = Rect::new(cx - 6.2 * s, cy - 8.2 * s, 12.4 * s, 10.2 * s);
    painter.rect_corners(cup, accent, [1.8 * s, 1.8 * s, 6.2 * s, 6.2 * s]);
    // Top rim highlight.
    painter.rect(
        Rect::new(cx - 6.8 * s, cy - 8.8 * s, 13.6 * s, 1.8 * s),
        if unlocked { faded(WHITE, 0.80) } else { accent },
        0.9 * s,
    );
    // Star/diamond center emblem on rare tiers.
    if unlocked && tier.is_rare() {
        painter.shape(
            Rect::new(cx - 2.4 * s, cy - 5.2 * s, 4.8 * s, 4.8 * s),
            Shape::Octagon,
            Rgba::hex(0x241C0E).with_alpha(220),
        );
    }
    // Narrow stem + tiered pedestal base.
    painter.rect(
        Rect::new(cx - 1.6 * s, cy + 1.4 * s, 3.2 * s, 5.2 * s),
        accent,
        0.8 * s,
    );
    painter.rect(
        Rect::new(cx - 4.4 * s, cy + 5.8 * s, 8.8 * s, 2.0 * s),
        accent,
        1.0 * s,
    );
    painter.rect(
        Rect::new(cx - 6.6 * s, cy + 7.6 * s, 13.2 * s, 2.4 * s),
        accent,
        1.2 * s,
    );
}

fn achievement_toast_rect(
    lane: ToastLane,
    fw: f32,
    fh: f32,
    sheet_w: f32,
    w: f32,
    amount: f32,
    position: AchievementToastPosition,
    level: f32,
    motion: f32,
    other_top_toast: bool,
) -> Rect {
    let hidden = 1.0 - level.clamp(0.0, 1.0);
    let top_padding = if other_top_toast {
        TOAST_H + TOAST_GAP
    } else {
        0.0
    };
    let margin = 28.0;
    match position {
        AchievementToastPosition::TopCenter => {
            let x = (lane.center - w * 0.5).clamp(margin, (fw - w - margin).max(margin));
            let base_y = match lane.avoid {
                Some(hud)
                    if x < hud.right()
                        && x + w > hud.x
                        && hud.y < TOAST_TOP + amount + TOAST_GAP =>
                {
                    TOAST_TOP.max(hud.bottom() + TOAST_GAP)
                }
                _ => TOAST_TOP,
            } + top_padding;
            let y = base_y - hidden * (amount + 48.0) * motion;
            Rect::new(x, y, w, amount)
        }
        AchievementToastPosition::BottomCenter => {
            let x = (lane.center - w * 0.5).clamp(margin, (fw - w - margin).max(margin));
            let mut base_y = (fh - 36.0 - amount).max(margin);
            if let Some(hud) = lane.avoid
                && x < hud.right()
                && x + w > hud.x
                && base_y < hud.bottom()
                && base_y + amount > hud.y
            {
                base_y = (hud.y - TOAST_GAP - amount).max(margin);
            }
            let y = base_y + hidden * (amount + 48.0) * motion;
            Rect::new(x, y, w, amount)
        }
        AchievementToastPosition::TopRight => {
            let x = (fw - sheet_w - margin - w).max(margin);
            let base_y = match lane.avoid {
                Some(hud)
                    if x < hud.right()
                        && x + w > hud.x
                        && hud.y < TOAST_TOP + amount + TOAST_GAP =>
                {
                    TOAST_TOP.max(hud.bottom() + TOAST_GAP)
                }
                _ => TOAST_TOP,
            };
            let y = base_y - hidden * (amount + 48.0) * motion;
            Rect::new(x, y, w, amount)
        }
        AchievementToastPosition::BottomRight => {
            let x = (fw - sheet_w - margin - w).max(margin);
            let mut base_y = (fh - 36.0 - amount).max(margin);
            if let Some(hud) = lane.avoid
                && x < hud.right()
                && x + w > hud.x
                && base_y < hud.bottom()
                && base_y + amount > hud.y
            {
                base_y = (hud.y - TOAST_GAP - amount).max(margin);
            }
            let y = base_y + hidden * (amount + 48.0) * motion;
            Rect::new(x, y, w, amount)
        }
    }
}

fn achievement_toast(
    painter: &mut Painter,
    resource_view: &View,
    notice: AchievementNotice,
    lane: ToastLane,
    sheet_w: f32,
    other_top_toast: bool,
) {
    let badge_text = if notice.tier == AchievementTier::Mythic && notice.gamerscore == 0 {
        Line::<16>::format(format_args!("MYTHIC"))
    } else if notice.gamerscore > 0 {
        Line::<16>::format(format_args!("{}G", notice.gamerscore))
    } else {
        Line::<16>::new()
    };
    let badge_w = if badge_text.as_str().is_empty() {
        0.0
    } else {
        painter.measure(badge_text.as_str(), ty::CAPTION, true) + 22.0
    };
    let title_w = painter.measure(notice.title.as_str(), ty::LABEL, false);
    let sub_w = painter.measure(notice.subtitle.as_str(), ty::CAPTION, false);
    let text_w = title_w.max(sub_w);
    let card_h = 68.0;
    let card_w = (76.0 + text_w + if badge_w > 0.0 { badge_w + 20.0 } else { 0.0 } + 22.0)
        .clamp(320.0, 520.0);

    let call_result = achievement_toast_rect(
        lane,
        painter.full_w(),
        painter.full_h(),
        sheet_w,
        card_w,
        card_h,
        notice.position,
        resource_view.ach_toast_level,
        resource_view.motion(),
        other_top_toast,
    );

    let level = resource_view.ach_toast_level.clamp(0.0, 1.0);
    let accent = if notice.tier.is_rare() {
        ACH_GOLD
    } else {
        ACH_EMERALD
    };
    painter.set_opacity(level);
    painter.glass(call_result, ACH_GRAPHITE, [14.0; 4], vd::SHEEN_MAX);
    painter.border(call_result, faded(accent, 0.55), 1.0, 14.0, None);
    sheen_line(
        painter,
        Rect::new(
            call_result.x + 14.0,
            call_result.y,
            call_result.w - 28.0,
            1.0,
        ),
        0.42,
    );

    // Left vertical accent bar (gold for Gold/Mythic, emerald for Bronze/Silver).
    let bar = Rect::new(
        call_result.x + 7.0,
        call_result.y + 10.0,
        4.0,
        call_result.h - 20.0,
    );
    if notice.tier.is_rare() {
        painter.gradient(bar, [ACH_GOLD_LIGHT, ACH_GOLD, ACH_GOLD_DEEP], 180.0, 2.0);
    } else {
        painter.rect(bar, ACH_EMERALD, 2.0);
    }

    // Procedural SDF trophy medallion.
    draw_trophy_emblem(
        painter,
        call_result.x + 39.0,
        call_result.y + call_result.h * 0.5,
        19.0,
        notice.tier,
        !notice.progress_only,
        false,
    );

    // Achievement title + unlock subtitle (clipped cleanly before badge).
    let text_x = call_result.x + 70.0;
    let text_right = if badge_w > 0.0 {
        call_result.right() - badge_w - 22.0
    } else {
        call_result.right() - 18.0
    };
    painter.push_clip(Rect::new(
        text_x,
        call_result.y + 4.0,
        (text_right - text_x).max(0.0),
        call_result.h - 8.0,
    ));
    painter.text(
        notice.title.as_str(),
        text_x,
        call_result.y + 30.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    painter.text(
        notice.subtitle.as_str(),
        text_x,
        call_result.y + 51.0,
        ty::CAPTION,
        if notice.tier.is_rare() {
            ACH_GOLD_LIGHT
        } else {
            vd::TEXT_SECONDARY
        },
        false,
    );
    painter.pop_clip();

    // Right Gamerscore / Mythic pill badge.
    if badge_w > 0.0 {
        let badge_r = Rect::new(
            call_result.right() - badge_w - 14.0,
            call_result.y + (call_result.h - 28.0) * 0.5,
            badge_w,
            28.0,
        );
        painter.rect(badge_r, faded(vd::SURFACE_VOID, 0.90), vd::RADIUS_PILL);
        painter.rect(badge_r, faded(accent, 0.14), vd::RADIUS_PILL);
        painter.border(badge_r, faded(accent, 0.50), 1.0, vd::RADIUS_PILL, None);
        painter.text_center(
            badge_text.as_str(),
            badge_r.x + badge_r.w * 0.5,
            badge_r.y + 19.0,
            ty::CAPTION,
            if notice.tier.is_rare() {
                ACH_GOLD_LIGHT
            } else {
                vd::TEXT_PRIMARY
            },
        );
    }

    painter.set_opacity(1.0);
}

fn achievements_tab(
    painter: &mut Painter,
    resource_view: &View,
    achievements: Option<&AchievementsSnapshot>,
    sheet: Rect,
    x: f32,
    right: f32,
    export_y: f32,
) {
    let default_snap = AchievementsSnapshot::default();
    let ach = achievements.unwrap_or(&default_snap);
    let nested = right - x;
    let card_x = x - 12.0;
    let card_w = nested + 24.0;

    // 1. Summary header card (+ optional external-mod coexistence pill).
    let has_ext = !ach.external_mod.as_str().is_empty();
    let summary_h = if has_ext { 92.0 } else { 66.0 };
    let summary_r = Rect::new(card_x, ROWS_TOP, card_w, summary_h);
    painter.rect(summary_r, faded(vd::SURFACE_BASE, 0.88), vd::RADIUS_M);
    painter.border(summary_r, vd::BORDER_HAIRLINE, 1.0, vd::RADIUS_M, None);

    let count_line = Line::<48>::format(format_args!(
        "{} / {} Unlocked",
        ach.unlocked_base, ach.total_base
    ));
    let gs_line = Line::<48>::format(format_args!(
        "{} / {} G",
        ach.earned_gamerscore, ach.total_gamerscore
    ));
    painter.text(
        count_line.as_str(),
        x,
        ROWS_TOP + 28.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        true,
    );
    painter.text_right(
        gs_line.as_str(),
        right,
        ROWS_TOP + 28.0,
        ty::LABEL,
        ACH_GOLD_LIGHT,
        true,
    );

    // Overall progress bar.
    let bar_y = ROWS_TOP + 42.0;
    let bar_r = Rect::new(x, bar_y, nested, 8.0);
    painter.rect(bar_r, vd::SURFACE_VOID, 4.0);
    let frac = if ach.total_base > 0 {
        (f32::from(ach.unlocked_base) / f32::from(ach.total_base)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if frac > 0.001 {
        let fill_w = (nested * frac).max(8.0);
        painter.gradient(
            Rect::new(x, bar_y, fill_w, 8.0),
            [ACH_EMERALD, ACH_GOLD, ACH_GOLD_LIGHT],
            90.0,
            4.0,
        );
    }

    if has_ext {
        let pill_r = Rect::new(x, ROWS_TOP + 58.0, nested, 24.0);
        painter.rect(pill_r, faded(vd::STATUS_WARNING, 0.14), vd::RADIUS_PILL);
        painter.border(
            pill_r,
            faded(vd::STATUS_WARNING, 0.45),
            1.0,
            vd::RADIUS_PILL,
            None,
        );
        let note = match ach.settings.toasts {
            AchievementToastsMode::Auto => Line::<96>::format(format_args!(
                "External mod active ({}) — Velo toasts paused (Auto)",
                ach.external_mod.as_str()
            )),
            AchievementToastsMode::On => Line::<96>::format(format_args!(
                "External mod active ({}) — Velo toasts forced On",
                ach.external_mod.as_str()
            )),
            AchievementToastsMode::Off => Line::<96>::format(format_args!(
                "External mod active ({}) — Velo toasts Off",
                ach.external_mod.as_str()
            )),
        };
        painter.push_clip(pill_r);
        painter.text(
            note.as_str(),
            pill_r.x + 12.0,
            pill_r.y + 16.0,
            ty::OVERLINE,
            vd::STATUS_WARNING,
            false,
        );
        painter.pop_clip();
    }

    // 2. Filter chips row (focus slot 0).
    let filter_y = summary_r.bottom() + 10.0;
    let filter_h = 34.0;
    let chip_gap = 8.0;
    let chip_w = (card_w - chip_gap * 2.0) / 3.0;
    let filter_ring =
        resource_view.sheet_open && resource_view.focus_visible && resource_view.focus == 0;
    if filter_ring {
        focus_frame(
            painter,
            Rect::new(card_x - 3.0, filter_y - 3.0, card_w + 6.0, filter_h + 6.0),
        );
    }
    let filter_specs = [
        (
            AchievementFilter::All,
            ach.rows().len(),
            node::ACH_FILTER_ALL,
        ),
        (
            AchievementFilter::Unlocked,
            ach.unlocked_count(),
            node::ACH_FILTER_UNLOCKED,
        ),
        (
            AchievementFilter::Locked,
            ach.locked_count(),
            node::ACH_FILTER_LOCKED,
        ),
    ];
    for (index, (filt, total, hit_node)) in filter_specs.iter().enumerate() {
        let cr = Rect::new(
            card_x + (chip_w + chip_gap) * index as f32,
            filter_y,
            chip_w,
            filter_h,
        );
        let active = resource_view.ach_filter == *filt;
        let background = if active {
            vd::SURFACE_HOVER
        } else {
            faded(vd::SURFACE_BASE, 0.85)
        };
        let border = if active {
            vd::ACCENT_CYAN
        } else {
            vd::BORDER_HAIRLINE
        };
        painter.rect(cr, background, vd::RADIUS_PILL);
        painter.border(cr, border, 1.0, vd::RADIUS_PILL, None);
        let lbl = Line::<32>::format(format_args!("{} ({total})", filt.label()));
        painter.text_center(
            lbl.as_str(),
            cr.x + cr.w * 0.5,
            cr.y + 22.0,
            ty::CAPTION,
            if active {
                vd::TEXT_PRIMARY
            } else {
                vd::TEXT_SECONDARY
            },
        );
        painter.hit(*hit_node, Part::Button, cr);
    }

    // 3. Settings & Test Strip pinned above footer buttons.
    let strip_h = 112.0;
    let strip_y = export_y - GAP - strip_h;
    let strip_r = Rect::new(card_x, strip_y, card_w, strip_h);
    painter.rect(strip_r, faded(vd::SURFACE_BASE, 0.88), vd::RADIUS_M);
    painter.border(strip_r, vd::BORDER_HAIRLINE, 1.0, vd::RADIUS_M, None);

    let filtered_count = ach.filtered_count(resource_view.ach_filter);
    let control_base = 1 + filtered_count;
    let padding_in = 10.0;
    let column_gap = 8.0;
    let row_gap = 8.0;
    let cell_w = (strip_r.w - padding_in * 2.0 - column_gap * 2.0) / 3.0;
    let cell_h = (strip_r.h - padding_in * 2.0 - row_gap) / 2.0;
    let config = ach.settings;

    let control_labels = [
        (
            "TOASTS",
            Line::<24>::format(format_args!("{}", config.toasts.label())),
            node::ACH_CTRL_TOASTS,
            false,
            false,
        ),
        (
            "SOUND",
            Line::<24>::format(format_args!("{}", if config.sound { "On" } else { "Off" })),
            node::ACH_CTRL_SOUND,
            false,
            false,
        ),
        (
            "VOLUME",
            Line::<24>::format(format_args!("{}%", config.volume)),
            node::ACH_CTRL_VOLUME,
            true,
            false,
        ),
        (
            "POSITION",
            Line::<24>::format(format_args!("{}", config.position.short_label())),
            node::ACH_CTRL_POSITION,
            false,
            false,
        ),
        (
            "SECRETS",
            Line::<24>::format(format_args!(
                "{}",
                if config.hide_secrets {
                    "Hidden"
                } else {
                    "Shown"
                }
            )),
            node::ACH_CTRL_SECRETS,
            false,
            false,
        ),
        (
            "PREVIEW",
            Line::<24>::format(format_args!("Test Toast")),
            node::ACH_CTRL_TEST_TOAST,
            false,
            true,
        ),
    ];

    for (index, (k, value, hit_node, is_stepper, is_action)) in control_labels.iter().enumerate() {
        let column = index % 3;
        let table_row = index / 3;
        let cr = Rect::new(
            strip_r.x + padding_in + (cell_w + column_gap) * column as f32,
            strip_r.y + padding_in + (cell_h + row_gap) * table_row as f32,
            cell_w,
            cell_h,
        );
        let focused = resource_view.sheet_open
            && resource_view.focus_visible
            && resource_view.focus == control_base + index;
        if focused {
            focus_frame(painter, cr);
        } else if *is_action {
            painter.rect(cr, faded(ACH_GOLD, 0.16), vd::RADIUS_M);
            painter.border(cr, faded(ACH_GOLD, 0.55), 1.0, vd::RADIUS_M, None);
        } else {
            painter.rect(cr, faded(vd::SURFACE_RAISED, 0.90), vd::RADIUS_M);
            painter.border(cr, vd::BORDER_HAIRLINE, 1.0, vd::RADIUS_M, None);
        }
        painter.push_clip(cr);
        if *is_action {
            painter.text_center(
                value.as_str(),
                cr.x + cr.w * 0.5,
                cr.y + cr.h * 0.5 + 5.0,
                ty::CAPTION,
                ACH_GOLD_LIGHT,
            );
        } else {
            painter.text(
                k,
                cr.x + 10.0,
                cr.y + 14.0,
                ty::OVERLINE,
                vd::TEXT_TERTIARY,
                false,
            );
            painter.text(
                value.as_str(),
                cr.x + 10.0,
                cr.y + 33.0,
                ty::CAPTION,
                vd::TEXT_PRIMARY,
                true,
            );
        }
        painter.pop_clip();
        if *is_stepper {
            painter.hit_stepper(*hit_node, cr, cr.x + cr.w * 0.5);
        } else {
            painter.hit(*hit_node, Part::Button, cr);
        }
    }

    // 4. Scrollable achievements list viewport.
    let list_top = filter_y + filter_h + 10.0;
    let list_h = (strip_y - 10.0 - list_top).max(ACH_ROW_H);
    let list_clip = Rect::new(sheet.x, list_top, sheet.w, list_h);
    painter.push_clip(list_clip);

    if filtered_count == 0 {
        let empty = match resource_view.ach_filter {
            AchievementFilter::Unlocked => "No achievements unlocked yet.",
            AchievementFilter::Locked => "All achievements unlocked!",
            AchievementFilter::All => "No achievements recorded for this title.",
        };
        painter.text_center(
            empty,
            sheet.x + sheet.w * 0.5,
            list_top + list_h * 0.45,
            ty::LABEL,
            vd::TEXT_SECONDARY,
        );
    } else {
        let content_h = filtered_count as f32 * ACH_ROW_H - 6.0;
        let maximum_scroll = (content_h - list_h).max(0.0);
        let mut scroll = resource_view.ach_scroll_px.clamp(0.0, maximum_scroll);
        if resource_view.focus_visible
            && !resource_view.ach_scroll_manual
            && resource_view.focus >= 1
            && resource_view.focus <= filtered_count
        {
            let fy = (resource_view.focus - 1) as f32 * ACH_ROW_H;
            if fy < scroll {
                scroll = fy;
            } else if fy + ACH_ROW_H - 6.0 > scroll + list_h {
                scroll = (fy + ACH_ROW_H - 6.0 - list_h).clamp(0.0, maximum_scroll);
            }
        }

        let mut visible_index = 0usize;
        for table_row in ach.rows() {
            if !AchievementsSnapshot::matches_filter(table_row, resource_view.ach_filter) {
                continue;
            }
            let row_index = visible_index;
            visible_index += 1;
            let y = list_top + row_index as f32 * ACH_ROW_H - scroll;
            if y + ACH_ROW_H < list_top || y > list_top + list_h {
                continue;
            }
            paint_achievement_row(
                painter,
                resource_view,
                table_row,
                row_index,
                Rect::new(card_x, y, card_w - 6.0, ACH_ROW_H - 6.0),
                config.hide_secrets,
            );
        }

        // Thin scrollbar indicator on the right edge when content overflows.
        if maximum_scroll > 1.0 {
            let track = Rect::new(card_x + card_w - 3.0, list_top + 2.0, 3.0, list_h - 4.0);
            painter.rect(track, faded(vd::BORDER_HAIRLINE, 0.5), 1.5);
            let thumb_h = (track.h * (list_h / content_h)).clamp(24.0, track.h);
            let thumb_y = track.y + (track.h - thumb_h) * (scroll / maximum_scroll);
            painter.rect(
                Rect::new(track.x, thumb_y, track.w, thumb_h),
                vd::BORDER_CONTROL,
                1.5,
            );
        }
    }

    painter.pop_clip();
}

fn paint_achievement_row(
    painter: &mut Painter,
    resource_view: &View,
    table_row: &AchievementRowView,
    row_index: usize,
    this_rect: Rect,
    hide_secrets: bool,
) {
    let focused = resource_view.sheet_open
        && resource_view.focus_visible
        && resource_view.focus == 1 + row_index;
    if focused {
        focus_frame(painter, this_rect);
    } else {
        painter.rect(
            this_rect,
            if table_row.unlocked() {
                faded(vd::SURFACE_RAISED, 0.85)
            } else {
                faded(vd::SURFACE_BASE, 0.72)
            },
            vd::RADIUS_M,
        );
        painter.border(
            this_rect,
            if table_row.unlocked() {
                faded(tier_accent(table_row.tier), 0.30)
            } else {
                faded(vd::BORDER_HAIRLINE, 0.65)
            },
            1.0,
            vd::RADIUS_M,
            None,
        );
    }

    let masked = table_row.masked(hide_secrets);
    draw_trophy_emblem(
        painter,
        this_rect.x + 26.0,
        this_rect.y + this_rect.h * 0.5,
        16.0,
        table_row.tier,
        table_row.unlocked(),
        masked,
    );

    let right_column_w = 88.0;
    let text_x = this_rect.x + 52.0;
    let text_w = (this_rect.w - 52.0 - right_column_w - 10.0).max(40.0);

    painter.push_clip(Rect::new(
        text_x,
        this_rect.y + 2.0,
        text_w,
        this_rect.h - 4.0,
    ));
    let title = if masked {
        "Secret Achievement"
    } else {
        table_row.title.as_str()
    };
    painter.text(
        title,
        text_x,
        this_rect.y + 23.0,
        ty::LABEL,
        if table_row.unlocked() {
            vd::TEXT_PRIMARY
        } else {
            vd::TEXT_SECONDARY
        },
        false,
    );

    if masked {
        painter.text(
            "Continue playing to unlock this secret achievement.",
            text_x,
            this_rect.y + 44.0,
            ty::CAPTION,
            vd::TEXT_TERTIARY,
            false,
        );
    } else if !table_row.unlocked() && table_row.max_value > 1 {
        let current = table_row.current_value();
        let prog = Line::<48>::format(format_args!(
            "{current} / {} · {}%",
            table_row.max_value, table_row.percent
        ));
        let bar_w = (text_w * 0.44).clamp(60.0, 130.0);
        let bar_y = this_rect.y + 38.0;
        painter.rect(Rect::new(text_x, bar_y, bar_w, 6.0), vd::SURFACE_VOID, 3.0);
        if table_row.percent > 0 {
            let fill = (bar_w * (f32::from(table_row.percent) / 100.0)).max(6.0);
            painter.rect(
                Rect::new(text_x, bar_y, fill, 6.0),
                tier_accent(table_row.tier),
                3.0,
            );
        }
        painter.text(
            prog.as_str(),
            text_x + bar_w + 10.0,
            this_rect.y + 45.0,
            ty::CAPTION,
            vd::TEXT_TERTIARY,
            true,
        );
    } else {
        painter.text(
            table_row.description.as_str(),
            text_x,
            this_rect.y + 44.0,
            ty::CAPTION,
            vd::TEXT_TERTIARY,
            false,
        );
    }
    painter.pop_clip();

    // Right column: Gamerscore + local unlock date / Imported / Locked.
    let badge = if table_row.tier == AchievementTier::Mythic && table_row.gamerscore == 0 {
        Line::<16>::format(format_args!("MYTHIC"))
    } else if table_row.gamerscore > 0 {
        Line::<16>::format(format_args!("{}G", table_row.gamerscore))
    } else {
        Line::<16>::new()
    };
    if !badge.as_str().is_empty() {
        painter.text_right(
            badge.as_str(),
            this_rect.right() - 12.0,
            this_rect.y + 23.0,
            ty::CAPTION,
            if table_row.unlocked() {
                tier_accent(table_row.tier)
            } else {
                vd::TEXT_TERTIARY
            },
            true,
        );
    }
    let status = if table_row.unlocked() {
        if table_row.unlocked_date.as_str().is_empty() {
            Line::<24>::format(format_args!("Unlocked"))
        } else {
            table_row.unlocked_date
        }
    } else if table_row.percent > 0 {
        Line::<24>::format(format_args!("{}%", table_row.percent))
    } else {
        Line::<24>::format(format_args!("Locked"))
    };
    painter.text_right(
        status.as_str(),
        this_rect.right() - 12.0,
        this_rect.y + 44.0,
        ty::OVERLINE,
        if table_row.unlocked() {
            ACH_EMERALD
        } else {
            vd::TEXT_DISABLED
        },
        true,
    );

    painter.hit(node::ACH_ROW_BASE + row_index as u32, Part::Row, this_rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::FgHealth;

    #[test]
    fn expanded_hud_omits_unknown_gpu_and_formats_known_timings() {
        assert_eq!(
            timing_line(Some(7.5), 3.2).as_ref().map(Line::as_str),
            Some("GPU  7.5 ms  |  CPU  3.2 ms")
        );
        assert_eq!(
            timing_line(None, 3.2).as_ref().map(Line::as_str),
            Some("CPU  3.2 ms")
        );
        assert_eq!(
            timing_line(Some(7.5), 0.0).as_ref().map(Line::as_str),
            Some("GPU  7.5 ms")
        );
        assert!(timing_line(None, 0.0).is_none());
    }

    #[test]
    fn a_saved_choice_reports_the_actual_apply_timing() {
        let notice = |identifier, when| {
            notice_message(
                ToastKind::SettingSaved(identifier, when),
                None,
                0,
                &Settings::defaults(),
            )
        };
        assert_eq!(notice(SettingId::Vsync, When::Now).as_str(), "Applied live");
        assert_eq!(
            notice(SettingId::Hdr, When::Start).as_str(),
            "Saved — restart to apply"
        );
        assert!(
            notice(SettingId::FrameGen, When::Start)
                .as_str()
                .contains("restart the game to start Streamline")
        );
    }

    #[test]
    fn the_hint_and_banner_copy_is_exact() {
        let chord = Settings::defaults();
        let solo = chord.with(SettingId::PadChord, crate::settings::value::OFF);
        assert_eq!(
            hint_text(&chord).as_str(),
            "Graphics: F10 / Start+Select  ·  Perf HUD: F9"
        );
        assert_eq!(hint_text(&solo).as_str(), "Graphics: F10  ·  Perf HUD: F9");
        assert_eq!(menu_keys(&chord), "F10 / Start+Select");
        assert_eq!(menu_keys(&solo), "F10");
        let (head, tail) = restart_banner_lines(2);
        assert_eq!(
            format!("{} — {tail}", head.as_str()),
            "2 settings need a game restart to apply — Keep playing or Restart later"
        );
        assert_eq!(
            restart_banner_lines(1).0.as_str(),
            "1 setting needs a game restart to apply"
        );
    }

    #[test]
    fn the_fg_health_line_reads_naturally_and_warns_on_trouble() {
        let perf_status = PerfStatus {
            fg: FgHealth::Active,
            fg_factor: 2,
            fg_name: "Skodar",
            reflex_cap_fps: 118,
            ..PerfStatus::default()
        };
        let (l, warn) = fg_line(&perf_status);
        assert_eq!(l.as_str(), "Skodar 2× · Reflex 118 fps cap");
        assert!(!warn);
        let (uncapped, uncapped_warn) = fg_line(&PerfStatus {
            reflex_cap_fps: 0,
            ..perf_status
        });
        assert_eq!((uncapped.as_str(), uncapped_warn), ("Skodar 2×", false));
        for fg in [FgHealth::Paused, FgHealth::Fallback] {
            assert!(fg_line(&PerfStatus { fg, ..perf_status }).1);
        }
        assert!(
            !fg_line(&PerfStatus {
                fg: FgHealth::Off,
                ..perf_status
            })
            .1
        );
        for (fg_name, label) in [
            ("DLSS", "DLSS"),
            ("XeSS", "XeSS"),
            ("Skodar", "Skodar"),
            ("", "FG"),
        ] {
            for fg in [
                FgHealth::Off,
                FgHealth::Active,
                FgHealth::Paused,
                FgHealth::Fallback,
            ] {
                let status = PerfStatus {
                    fg_name,
                    fg,
                    ..perf_status
                };
                let text_line = fg_line(&status).0;
                if fg != FgHealth::Off {
                    assert!(text_line.as_str().starts_with(label));
                }
                assert!(
                    !text_line.as_str().contains("Smooth")
                        && !text_line.as_str().contains("Uneven"),
                    "{}",
                    text_line.as_str()
                );
            }
        }
    }

    fn linear(number: u8) -> f64 {
        let c = f64::from(number) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    fn luminance(rgba: Rgba) -> f64 {
        0.2126 * linear(rgba.r) + 0.7152 * linear(rgba.g) + 0.0722 * linear(rgba.b)
    }

    fn over(top: Rgba, under: Rgba) -> Rgba {
        let a = f32::from(top.a) / 255.0;
        let mix =
            |number: u8, u: u8| (f32::from(number) * a + f32::from(u) * (1.0 - a)).round() as u8;
        Rgba {
            r: mix(top.r, under.r),
            g: mix(top.g, under.g),
            b: mix(top.b, under.b),
            a: 255,
        }
    }

    #[test]
    fn the_box_is_obsidian_glass_at_088_and_its_text_reads_over_a_white_scene() {
        assert_eq!(OBSIDIAN.a, (0.88f32 * 255.0).round() as u8);
        let worst = over(OBSIDIAN, WHITE);
        let card = over(faded(vd::SURFACE_BASE, 0.85), worst);
        for background in [worst, card] {
            for fg in [
                vd::TEXT_PRIMARY,
                vd::TEXT_SECONDARY,
                vd::TEXT_TERTIARY,
                vd::ACCENT_CYAN,
                vd::ACCENT_CORAL,
                vd::STATUS_SUCCESS,
            ] {
                let (left, right) = (luminance(fg), luminance(background));
                let ratio = (left.max(right) + 0.05) / (left.min(right) + 0.05);
                assert!(ratio >= 4.5, "{fg:?} on {background:?}: {ratio:.2}");
            }
        }
    }

    fn to_linear(rgba: Rgba) -> [f64; 3] {
        [linear(rgba.r), linear(rgba.g), linear(rgba.b)]
    }

    fn blend_linear(top: Rgba, under: [f64; 3]) -> [f64; 3] {
        let a = f64::from(top.a) / 255.0;
        let linear = to_linear(top);
        [0, 1, 2].map(|item| linear[item] * a + under[item] * (1.0 - a))
    }

    fn contrast(first: [f64; 3], second: [f64; 3]) -> f64 {
        let callback = |c: [f64; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        let (left, right) = (callback(first), callback(second));
        (left.max(right) + 0.05) / (left.min(right) + 0.05)
    }

    #[test]
    fn the_boot_screen_reads_over_the_slate_boot_backdrop_in_sdr_and_hdr() {
        use crate::prewarm::{COUNT_INK, FILL, HEADING_INK, PERCENT_INK, TRACK};
        let slate = Rgba::hex(0x353643);
        for scene_over_paper in [1.0, 203.0 / 80.0, 203.0 / 300.0] {
            let background = to_linear(slate).map(|linear| linear * scene_over_paper);
            for fg in [HEADING_INK, PERCENT_INK, COUNT_INK] {
                let ratio = contrast(blend_linear(fg, background), background);
                assert!(
                    ratio >= 4.5,
                    "{fg:?} with the scene at {scene_over_paper:.2}x paper white: {ratio:.2}"
                );
            }
            let ratio = contrast(
                blend_linear(FILL, background),
                blend_linear(TRACK, background),
            );
            assert!(
                ratio >= 3.0,
                "fill over track with the scene at {scene_over_paper:.2}x paper white: {ratio:.2}"
            );
        }
    }

    #[test]
    fn the_gameplay_pill_reads_over_a_thousand_nit_sky() {
        use crate::prewarm::{HEADING_INK, PERCENT_INK, PILL_PLATE};
        assert!(PILL_PLATE.a >= HUD_PLATE.a);
        for paper in [80.0, 150.0, 203.0, 300.0] {
            let sky = [1000.0 / paper; 3];
            let plate = blend_linear(PILL_PLATE, sky);
            for fg in [HEADING_INK, PERCENT_INK] {
                let ratio = contrast(blend_linear(fg, plate), plate);
                assert!(
                    ratio >= 4.5,
                    "{fg:?} at {paper} nit paper white: {ratio:.2}"
                );
            }
        }
    }

    #[test]
    fn hud_paper_white_reads_over_a_thousand_nit_sky() {
        for paper in [80.0, 150.0, 203.0, 300.0] {
            let sky = [1000.0 / paper; 3];
            let plate = blend_linear(HUD_PLATE, sky);
            assert!(
                contrast(to_linear(WHITE), plate) >= 4.5,
                "WHITE at {paper} nits"
            );
            assert!(
                contrast(to_linear(vd::TEXT_PRIMARY), plate) >= 4.5,
                "TEXT_PRIMARY detail rows must meet 4.5:1 at {paper} nits"
            );
        }
    }

    #[test]
    fn detailed_hud_has_no_duplicate_vram_omits_dead_gpu_splits_fg_low1_and_honors_corners_and_specs()
     {
        use crate::settings::value;
        use crate::shell::OverlayShell;
        use crate::showcase::display_4k;
        use crate::telemetry::HudCorner;
        use velo_ui::primitives::{FramePacket, OutputSpec};
        use velo_ui::text::TextSystem;

        let boot = Settings::defaults().with(SettingId::PerfHud, value::HUD_EXPANDED);
        let mut view_result = OverlayShell::new(boot, display_4k(), 0.0).view();
        view_result.hud_vis = 1.0;
        view_result.hud_morph = 1.0;
        view_result.stats = PerfStats {
            samples: 60,
            fps: 240.0,
            frame_ms: 4.16,
            gpu_ms: None,
            cpu_ms: 3.4,
            low1_fps: 200.0,
            jitter_ms: 0.2,
        };
        view_result.status = PerfStatus {
            fg: FgHealth::Active,
            fg_factor: 4,
            fg_name: "Skodar",
            upscaler: "DLSS",
            vram_used_gb: 0.0,
            vram_total_gb: 0.0,
            ram_used_gb: 18.4,
            specs: Line::format(format_args!("RTX 5090 | v0.7.0 | 3840x2160")),
            ..PerfStatus::default()
        };

        let rate = rate_line_with_status(&view_result.stats, &view_result.status);
        assert!(
            !rate.as_str().contains("VRAM"),
            "zero VRAM budget must not print: {}",
            rate.as_str()
        );
        let (details, length) = hud_details(&view_result);
        let lines: Vec<&str> = details[..length].iter().map(Line::as_str).collect();
        assert_eq!(lines[0], "1% low  50->200 FPS");
        assert_eq!(lines[1], "CPU  3.4 ms");
        assert!(
            lines[2].starts_with("DLSS  |  Skodar 4"),
            "got: {}",
            lines[2]
        );
        assert!(
            lines.iter().all(|text_line| !text_line.contains("VRAM")),
            "no duplicate VRAM in details: {lines:?}"
        );
        assert!(
            lines.iter().all(|text_line| !text_line.contains("GPU  -")),
            "no dead GPU - in details: {lines:?}"
        );

        // Without FG active, 1% low is a single FPS number.
        view_result.status.fg = FgHealth::Off;
        view_result.status.fg_factor = 1;
        view_result.stats.gpu_ms = Some(6.2);
        let (details_no_fg, length_no_fg) = hud_details(&view_result);
        assert_eq!(details_no_fg[0].as_str(), "1% low  200 FPS");
        assert_eq!(details_no_fg[1].as_str(), "GPU  6.2 ms  |  CPU  3.4 ms");
        assert_eq!(length_no_fg, 3);

        // Compact mode with hud_specs enabled reserves room for the specs strip instead of clipping it.
        let mut packet = FramePacket::with_capacity();
        let mut contents = TextSystem::new();
        packet.reset(OutputSpec::new(1920, 1080, 1), 1);
        let mut painter = Painter::new(&mut packet, &mut contents);
        view_result.hud_morph = 0.0;
        let compact_with_specs = hud_footprint(&mut painter, &view_result).expect("visible");
        assert_eq!(compact_with_specs.h, HUD_COMPACT_H + HUD_DETAIL_ROW_H);

        // Default corner is TopRight; all five anchors position cleanly inside screen bounds.
        assert_eq!(HudCorner::default(), HudCorner::TopRight);
        for corner in [
            HudCorner::TopLeft,
            HudCorner::TopCenter,
            HudCorner::TopRight,
            HudCorner::BottomLeft,
            HudCorner::BottomRight,
        ] {
            view_result.status.hud_corner = corner;
            view_result.hud_morph = 1.0;
            let hud_footprint_result = hud_footprint(&mut painter, &view_result).expect("visible");
            if corner.is_center() {
                let expected_x =
                    ((painter.full_w() - hud_footprint_result.w) * 0.5).max(HUD_MARGIN);
                assert!(
                    (hud_footprint_result.x - expected_x).abs() < 0.01,
                    "{corner:?}: {hud_footprint_result:?}"
                );
            } else if corner.is_right() {
                assert!(
                    (hud_footprint_result.right() - (painter.full_w() - HUD_MARGIN)).abs() < 0.01,
                    "{corner:?}: {hud_footprint_result:?}"
                );
            } else {
                assert!(
                    (hud_footprint_result.x - HUD_MARGIN).abs() < 0.01,
                    "{corner:?}: {hud_footprint_result:?}"
                );
            }
            if corner.is_bottom() {
                assert!(
                    (hud_footprint_result.bottom() - (painter.full_h() - HUD_MARGIN)).abs() < 0.01,
                    "{corner:?}: {hud_footprint_result:?}"
                );
                let lane = ToastLane {
                    center: hud_footprint_result.x + hud_footprint_result.w * 0.5,
                    avoid: Some(hud_footprint_result),
                };
                let toast = toast_rect(lane, 300.0, 1.0, 1.0);
                assert_eq!(
                    toast.y, TOAST_TOP,
                    "{corner:?}: bottom HUD must not push top toast down"
                );
            } else {
                assert!(
                    (hud_footprint_result.y - HUD_MARGIN).abs() < 0.01,
                    "{corner:?}: {hud_footprint_result:?}"
                );
            }
        }
    }

    #[test]
    fn the_frame_rate_pill_reads_at_4_5_to_1_once_composited_in_linear_light() {
        let glass = blend_linear(OBSIDIAN, to_linear(vd::GLASS_WORST_CASE));
        let scenes = [[0.0; 3], to_linear(vd::GLASS_WORST_CASE), glass];
        for delta in [12.0, -12.0] {
            let (_, ink) = delta_label(delta).expect("label");
            for scene in scenes {
                let plate = blend_linear(faded(vd::SURFACE_VOID, PILL_PLATE), scene);
                let pill = blend_linear(faded(ink, PILL_TINT), plate);
                let ratio = contrast(to_linear(ink), pill);
                assert!(ratio >= 4.5, "{ink:?} over {scene:?}: {ratio:.2}");
            }
            let previous = blend_linear(faded(ink, 0.16), to_linear(vd::GLASS_WORST_CASE));
            assert!(contrast(to_linear(ink), previous) < 4.5);
        }
    }

    #[test]
    fn the_box_takes_about_a_third_of_the_screen_and_never_leaves_it() {
        assert_eq!(box_width(1920.0), 576.0);
        assert_eq!(box_width(3840.0), SHEET_MAX_W);
        assert_eq!(box_width(1280.0), SHEET_MIN_W);
        assert_eq!(box_width(500.0), 500.0 - 2.0 * BOX_MARGIN);
    }

    #[test]
    fn the_frame_rate_delta_reads_plus_or_minus_in_mint_or_coral() {
        let (gain, mint) = delta_label(8.2).expect("gain");
        assert_eq!((gain.as_str(), mint), ("+8 FPS", vd::STATUS_SUCCESS));
        let (loss, coral) = delta_label(-4.6).expect("loss");
        assert_eq!((loss.as_str(), coral), ("-5 FPS", vd::ACCENT_CORAL));
        assert!(delta_label(0.4).is_none());
        assert!(delta_label(-0.4).is_none());
    }

    #[test]
    fn the_beer_rr_toast_reports_the_rt_mode_that_was_saved() {
        let crisp = Settings::defaults().with(SettingId::RtQuality, value::RT_CRISP);
        assert_eq!(
            notice_message(ToastKind::BeerRrEnabled, None, 0, &crisp).as_str(),
            "Beer RR on: DLSS + Ray Reconstruction + RT Crisp (restart to apply)"
        );
        let maximum = crisp.with(SettingId::RtQuality, value::RT_MAX);
        assert_eq!(
            notice_message(ToastKind::BeerRrEnabled, None, 0, &maximum).as_str(),
            "Beer RR on: DLSS + Ray Reconstruction + RT Max (restart to apply)"
        );
    }

    #[test]
    fn every_blurb_is_plain_and_fits_its_card_in_the_narrowest_box() {
        use crate::settings::SettingId;
        use velo_ui::primitives::{FramePacket, OutputSpec};
        use velo_ui::text::TextSystem;
        let mut packet = FramePacket::with_capacity();
        let mut contents = TextSystem::new();
        packet.reset(OutputSpec::new(1920, 1080, 1), 1);
        let mut painter = Painter::new(&mut packet, &mut contents);
        let nested = SHEET_MIN_W - 2.0 * PAD + 24.0 - 32.0;
        let mut wide = Vec::new();
        let settings = Settings::defaults();
        let standard = SettingId::ALL
            .into_iter()
            .map(|everything| (everything, settings.blurb(everything)));
        let backend = SettingId::StreamlineFg;
        let backend_blurbs = (0..backend.spec().options.len())
            .map(|index| (backend, settings.with(backend, index as u16).blurb(backend)));
        for (identifier, lines) in standard.chain(backend_blurbs) {
            for text_line in lines {
                assert!(!text_line.is_empty(), "{identifier:?}");
                assert!(!text_line.contains("VELO_"), "{identifier:?}: {text_line}");
                let w = painter.measure(text_line, ty::CAPTION, false);
                if w > nested {
                    wide.push(format!("{identifier:?}: {text_line} ({w:.0})"));
                }
            }
        }
        assert!(wide.is_empty(), "wider than the card's {nested}: {wide:#?}");
    }

    #[test]
    fn the_fallback_tab_labels_fit_the_narrowest_sheet() {
        use velo_ui::primitives::{FramePacket, OutputSpec};
        use velo_ui::text::TextSystem;
        let mut packet = FramePacket::with_capacity();
        let mut contents = TextSystem::new();
        packet.reset(OutputSpec::new(1280, 720, 1), 1);
        let mut painter = Painter::new(&mut packet, &mut contents);
        let width: f32 = Tab::ALL
            .iter()
            .map(|tab| painter.measure(tab.short_label(), ty::CAPTION, false) + 12.0)
            .sum();
        assert!(width <= SHEET_MIN_W - 2.0 * PAD);
    }

    #[test]
    fn both_footer_buttons_fit_their_half_of_the_narrowest_box() {
        use velo_ui::primitives::{FramePacket, OutputSpec};
        use velo_ui::text::TextSystem;
        let mut packet = FramePacket::with_capacity();
        let mut contents = TextSystem::new();
        packet.reset(OutputSpec::new(1920, 1080, 1), 1);
        let mut painter = Painter::new(&mut packet, &mut contents);
        let half = (SHEET_MIN_W - 2.0 * PAD + 24.0 - GAP) * 0.5;
        for label in [EXPORT_LABEL, bundle::BUTTON_LABEL] {
            let w = painter.measure(label, FOOTER_TYPE, false);
            assert!(
                w + 24.0 <= half,
                "{label} is {w:.0} wide in a {half:.0} button"
            );
        }
        assert!(bundle::BUTTON_LABEL.contains(bundle::HOTKEY));
    }

    #[test]
    fn the_rows_scroll_only_as_far_as_the_focused_row_needs() {
        assert_eq!(row_scroll(9.0 * ROW_H, 10, 10.0 * ROW_H), 0.0);
        let resource_view = 4.0 * ROW_H;
        assert_eq!(row_scroll(0.0, 10, resource_view), 0.0);
        assert_eq!(row_scroll(3.0 * ROW_H, 10, resource_view), 0.0);
        for index in 0..10 {
            let focus_y = index as f32 * ROW_H;
            let row_scroll_result = row_scroll(focus_y, 10, resource_view);
            let top = focus_y - row_scroll_result;
            assert!(
                top >= 0.0 && top + ROW_H - 6.0 <= resource_view,
                "row {index}: scroll {row_scroll_result}"
            );
            assert!(row_scroll_result <= 10.0 * ROW_H - 6.0 - resource_view);
        }
        assert_eq!(
            row_scroll(9.0 * ROW_H, 10, resource_view),
            10.0 * ROW_H - 6.0 - resource_view
        );
    }

    #[test]
    fn f9_hud_shows_base_to_output_fps_split_specs_strip_and_local_bug_toast() {
        use crate::bundle::BundleNotice;
        use crate::line::Line;
        use crate::telemetry::{FgHealth, PerfStats, PerfStatus};

        let mut status = PerfStatus::default();
        status.fg = FgHealth::Active;
        status.fg_factor = 4;
        status.fg_name = "Skodar";
        status.specs = Line::format(format_args!(
            "RTX 5090 | drv 621.01 | v0.7.0 | 3840x2160 | DLSS + Skodar 4x"
        ));

        let statistics = PerfStats {
            samples: 60,
            fps: 240.0,
            low1_fps: 200.0,
            frame_ms: 4.16,
            cpu_ms: 3.0,
            gpu_ms: Some(3.5),
            jitter_ms: 0.2,
        };
        let text_line = rate_line_with_status(&statistics, &status);
        assert_eq!(text_line.as_str(), "60->240 FPS (4x) | 4.2 ms");
        assert_eq!(
            rate_line_with_status(&statistics, &PerfStatus::default()).as_str(),
            "240 FPS | 4.2 ms"
        );
        assert!(
            status.specs.as_str().contains("Skodar 4x"),
            "got: {}",
            status.specs.as_str()
        );

        let notice = notice_message(
            ToastKind::Bundle(BundleNotice::saved("bug-repro-20261216.zip")),
            None,
            0,
            &Settings::defaults(),
        );
        assert!(
            notice.as_str().contains("bug-repro-20261216.zip"),
            "got: {}",
            notice.as_str()
        );
        assert!(
            notice
                .as_str()
                .contains("nothing is uploaded automatically"),
            "got: {}",
            notice.as_str()
        );
    }

    #[test]
    fn classic_hud_renders_the_glass_pill_and_card_with_both_fps_readings() {
        use crate::shell::OverlayShell;
        use crate::showcase::display_4k;
        use crate::telemetry::HudCorner;
        use velo_ui::primitives::{FramePacket, Kind, OutputSpec, pack_radius};
        use velo_ui::text::TextSystem;

        let settings =
            Settings::defaults().with(SettingId::PerfOverlayStyle, value::PERF_STYLE_CLASSIC);
        let mut view_result = OverlayShell::new(settings, display_4k(), 0.0).view();
        view_result.hud_vis = 1.0;
        view_result.hud_morph = 0.0;
        view_result.stats = mini_stats(96.0, 10.4);
        view_result.status = PerfStatus {
            fg: FgHealth::Active,
            fg_factor: 2,
            fg_name: "DLSS",
            upscaler: "DLSS RR",
            rt: true,
            hdr: true,
            vram_used_gb: 15.0,
            vram_total_gb: 16.0,
            ..PerfStatus::default()
        };
        view_result.spark = [10.4; SPARK_FRAMES];
        view_result.spark[SPARK_FRAMES - 3] = 21.0;
        view_result.spark_n = SPARK_FRAMES;
        assert_eq!(
            classic_rate_line(&view_result).as_str(),
            "48->96 FPS · 10.4 ms"
        );
        assert_eq!(classic_fps(&view_result).as_str(), "48->96");

        let mut packet = FramePacket::with_capacity();
        let mut contents = TextSystem::new();
        for corner in [
            HudCorner::TopLeft,
            HudCorner::TopCenter,
            HudCorner::TopRight,
            HudCorner::BottomLeft,
            HudCorner::BottomRight,
        ] {
            view_result.status.hud_corner = corner;
            view_result.sheet = 1.0;
            packet.reset(OutputSpec::new(1920, 1080, 1), 1);
            let mut painter = Painter::new(&mut packet, &mut contents);
            let pill = hud_footprint(&mut painter, &view_result).unwrap();
            assert_eq!(pill.h, CLASSIC_HUD_COMPACT_H);
            assert!(
                pill.right() <= painter.full_w() - view_result.sheet_visible_w(painter.full_w())
            );
            let rate = classic_rate_line(&view_result);
            let chip_w = chips_width(&mut painter, &chips(&view_result.status));
            assert!(pill.w >= painter.measure(rate.as_str(), ty::LABEL, true) + chip_w + 63.0);
            painter.begin_slot(SLOT_CORNER);
            hud(&mut painter, &view_result);
            assert_eq!(painter.error(), None);
            assert!(
                packet
                    .quads()
                    .iter()
                    .any(|item| item.kind() == Kind::Glass && item.radii == [pack_radius(22.0); 4])
            );
            for color in [
                vd::STATUS_SUCCESS,
                vd::ACCENT_CYAN,
                vd::STATUS_EXPERIMENTAL,
                vd::STATUS_INFO,
            ] {
                assert!(
                    packet
                        .quads()
                        .iter()
                        .any(|item| item.color[0] == color.pack())
                );
            }
        }
        view_result.hud_morph = 1.0;
        packet.reset(OutputSpec::new(1920, 1080, 1), 2);
        let mut painter = Painter::new(&mut packet, &mut contents);
        let card = hud_footprint(&mut painter, &view_result).unwrap();
        assert_eq!((card.w, card.h), (420.0, 340.0));
        assert!(
            painter.measure(classic_fps(&view_result).as_str(), ty::TITLE_L, true) < card.w - 150.0
        );
        painter.begin_slot(SLOT_CORNER);
        hud(&mut painter, &view_result);
        assert_eq!(painter.error(), None);
        assert!(packet.quads().iter().any(|item| item.kind() == Kind::Glass));
        for color in [vd::ACCENT_CYAN, vd::ACCENT_CORAL] {
            assert!(
                packet
                    .quads()
                    .iter()
                    .any(|item| item.kind() == Kind::SparklineSeg && item.color[0] == color.pack())
            );
        }
        assert!(spark_range(35.0) > 35.0);

        view_result.status.fg = FgHealth::Off;
        view_result.stats = mini_stats(60.0, 16.7);
        assert_eq!(classic_rate_line(&view_result).as_str(), "60 FPS · 16.7 ms");
        assert_eq!(classic_fps(&view_result).as_str(), "60");
    }

    fn mini_status(vram_used_gb: f32, vram_total_gb: f32, ram_used_gb: f32) -> PerfStatus {
        PerfStatus {
            vram_used_gb,
            vram_total_gb,
            ram_used_gb,
            ..PerfStatus::default()
        }
    }

    fn mini_stats(fps: f32, frame_millis: f32) -> PerfStats {
        PerfStats {
            samples: 60,
            fps,
            frame_ms: frame_millis,
            ..PerfStats::default()
        }
    }

    #[test]
    fn the_mini_pill_appends_compact_vram_and_ram_to_the_rate() {
        let generated = PerfStatus {
            fg: FgHealth::Active,
            fg_factor: 2,
            ..mini_status(14.2, 32.0, 18.4)
        };
        assert_eq!(
            rate_line_with_status(&mini_stats(131.0, 7.6), &generated).as_str(),
            "66->131 FPS (2x) | 7.6 ms | VRAM 14.2/32G | RAM 18.4G"
        );
        assert_eq!(
            rate_line_with_status(&mini_stats(65.0, 15.4), &mini_status(8.4, 11.8, 12.0)).as_str(),
            "65 FPS | 15.4 ms | VRAM 8.4/11.8G | RAM 12.0G"
        );
        assert_eq!(
            rate_line_with_status(&PerfStats::default(), &mini_status(14.2, 32.0, 18.4)).as_str(),
            "-- FPS | -- ms | VRAM 14.2/32G | RAM 18.4G"
        );
        for (total, displayed) in [
            (32.0, "32G"),
            (31.96, "32G"),
            (24.04, "24G"),
            (16.0, "16G"),
            (0.97, "1G"),
            (31.4, "31.4G"),
            (23.94, "23.9G"),
            (11.8, "11.8G"),
            (0.5, "0.5G"),
        ] {
            let text_line =
                rate_line_with_status(&mini_stats(65.0, 15.4), &mini_status(0.0, total, 0.0));
            assert_eq!(
                text_line.as_str(),
                format!("65 FPS | 15.4 ms | VRAM 0.0/{displayed}"),
                "{total}"
            );
        }
    }

    #[test]
    fn the_mini_pill_leaves_out_vram_and_ram_it_has_no_reading_for() {
        let statistics = mini_stats(65.0, 15.4);
        let bare = "65 FPS | 15.4 ms";
        assert_eq!(
            rate_line_with_status(&statistics, &PerfStatus::default()).as_str(),
            bare
        );
        for total in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                rate_line_with_status(&statistics, &mini_status(14.2, total, 0.0)).as_str(),
                bare,
                "total {total}"
            );
            assert_eq!(
                rate_line_with_status(&statistics, &mini_status(14.2, total, 18.4)).as_str(),
                "65 FPS | 15.4 ms | RAM 18.4G",
                "total {total}"
            );
        }
        for consumed in [-0.1, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                rate_line_with_status(&statistics, &mini_status(consumed, 32.0, 0.0)).as_str(),
                bare,
                "used {consumed}"
            );
        }
        for ram in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                rate_line_with_status(&statistics, &mini_status(14.2, 32.0, ram)).as_str(),
                "65 FPS | 15.4 ms | VRAM 14.2/32G",
                "ram {ram}"
            );
            assert_eq!(
                rate_line_with_status(&statistics, &mini_status(14.2, 0.0, ram)).as_str(),
                bare,
                "ram {ram}"
            );
        }
    }

    #[test]
    fn the_mini_pill_holds_its_widest_line_unclipped_at_1080p_1440p_and_4k() {
        use crate::host::DisplayInfo;
        use crate::settings::value;
        use crate::shell::OverlayShell;
        use crate::showcase::display_4k;
        use velo_ui::primitives::{FramePacket, OutputSpec};
        use velo_ui::text::TextSystem;

        let widest = "240->960 FPS (4x) | 104.2 ms | VRAM 123.4/127.5G | RAM 255.9G";
        let status = PerfStatus {
            fg: FgHealth::Active,
            fg_factor: 4,
            ..mini_status(123.4, 127.5, 255.9)
        };
        let statistics = mini_stats(960.0, 104.2);
        assert_eq!(rate_line_with_status(&statistics, &status).as_str(), widest);
        let launch = "66->131 FPS (2x) | 7.6 ms | VRAM 14.2/32G | RAM 18.4G";
        let mut packet = FramePacket::with_capacity();
        let mut contents = TextSystem::new();
        for (width, height) in [(1920, 1080), (2560, 1440), (3840, 2160)] {
            let display = DisplayInfo {
                width,
                height,
                ..display_4k()
            };
            let boot = Settings::defaults().with(SettingId::PerfHud, value::HUD_COMPACT);
            let mut view_result = OverlayShell::new(boot, display, 0.0).view();
            view_result.hud_vis = 1.0;
            view_result.hud_morph = 0.0;
            view_result.stats = statistics;
            view_result.status = status;
            packet.reset(OutputSpec::new(width, height, 1), 1);
            let mut painter = Painter::new(&mut packet, &mut contents);
            let text_line = painter.measure(widest, ty::CAPTION, true);
            assert!(
                text_line > painter.measure(launch, ty::CAPTION, true),
                "{width}x{height}"
            );
            let hud_footprint_result =
                hud_footprint(&mut painter, &view_result).expect("a shown pill has a footprint");
            assert_eq!(
                hud_footprint_result.w,
                text_line + 20.0,
                "{width}x{height}: the pill is narrower than its line and padding"
            );
            assert_eq!(
                hud_footprint_result.h, HUD_COMPACT_H,
                "{width}x{height}: the line wrapped"
            );
            assert!(
                (hud_footprint_result.right() - (painter.full_w() - HUD_MARGIN)).abs() < 0.01
                    && hud_footprint_result.y == HUD_MARGIN,
                "{width}x{height}: {hud_footprint_result:?}"
            );
            assert!(
                hud_footprint_result.right() <= painter.full_w() - HUD_MARGIN,
                "{width}x{height}: {} of {}",
                hud_footprint_result.right(),
                painter.full_w()
            );
            overlay(&mut painter, &view_result);
            assert!(painter.error().is_none(), "{width}x{height}");
        }
    }

    #[test]
    fn top_center_hud_and_shader_toast_toggle_behave_as_configured() {
        use crate::host::DisplayInfo;
        use crate::prewarm::{PrewarmLook, PrewarmView};
        use crate::settings::value;
        use crate::shell::OverlayShell;
        use crate::showcase::display_4k;
        use crate::telemetry::HudCorner;
        use velo_ui::primitives::{FramePacket, OutputSpec};
        use velo_ui::text::TextSystem;

        let display = DisplayInfo {
            width: 1920,
            height: 1080,
            ..display_4k()
        };
        let boot_config = Settings::defaults()
            .with(SettingId::PerfHud, value::HUD_COMPACT)
            .with(SettingId::ShaderToast, value::OFF);
        let mut view_result = OverlayShell::new(boot_config, display, 0.0).view();
        view_result.hud_vis = 1.0;
        view_result.hud_morph = 0.0;
        view_result.stats = mini_stats(90.0, 11.1);
        view_result.status = PerfStatus {
            hud_corner: HudCorner::TopCenter,
            ..PerfStatus::default()
        };
        let mut packet = FramePacket::with_capacity();
        let mut contents = TextSystem::new();
        packet.reset(OutputSpec::new(1920, 1080, 1), 1);
        let mut painter = Painter::new(&mut packet, &mut contents);
        let hud_footprint_result =
            hud_footprint(&mut painter, &view_result).expect("top-center hud has a footprint");
        let center = hud_footprint_result.x + hud_footprint_result.w * 0.5;
        assert!(
            (center - painter.full_w() * 0.5).abs() < 0.5,
            "expected centered x, got {hud_footprint_result:?}"
        );
        assert_eq!(hud_footprint_result.y, HUD_MARGIN);

        // With ShaderToast = OFF, gameplay Banner is suppressed (SLOT_TOP stays clear), while Boot screen still renders.
        view_result.hud_vis = 0.0;
        view_result.hint = 0.0;
        view_result.notice = 0.0;
        view_result.sheet = 0.0;
        view_result.prewarm = Some(PrewarmView {
            t: 0.5,
            level: 1.0,
            look: PrewarmLook::Banner,
            made: 10,
            of: 100,
            fill: 0.1,
            title: Line::format(format_args!("COMPILING PIPELINES")),
            reduce_motion: false,
        });
        packet.reset(OutputSpec::new(1920, 1080, 1), 2);
        {
            let mut painter = Painter::new(&mut packet, &mut contents);
            overlay(&mut painter, &view_result);
        }
        packet.finish();
        assert_eq!(
            packet.slot_mask() & SLOT_TOP,
            0,
            "shader toast OFF must suppress PrewarmLook::Banner"
        );

        view_result.prewarm = Some(PrewarmView {
            t: 0.5,
            level: 1.0,
            look: PrewarmLook::Boot,
            made: 10,
            of: 100,
            fill: 0.1,
            title: Line::format(format_args!("COMPILING PIPELINES")),
            reduce_motion: false,
        });
        packet.reset(OutputSpec::new(1920, 1080, 1), 3);
        {
            let mut painter = Painter::new(&mut packet, &mut contents);
            overlay(&mut painter, &view_result);
        }
        packet.finish();
        assert_ne!(
            packet.slot_mask() & SLOT_MIDDLE,
            0,
            "shader toast OFF must never suppress boot hold screen"
        );
    }

    #[test]
    fn every_device_has_a_glyph_for_every_cue() {
        for item in [Device::Xbox, Device::PlayStation, Device::Keyboard] {
            let faces: Vec<_> = CUES.iter().map(|&cue| glyph_for(item, cue)).collect();
            for (index, face) in faces.iter().enumerate() {
                for this_item in &faces[index + 1..] {
                    assert_ne!(face, this_item, "{item:?}");
                }
            }
        }
    }
}
