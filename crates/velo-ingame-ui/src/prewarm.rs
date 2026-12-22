use core::fmt::Write;

use velo_ui::primitives::Rect;
use velo_ui::theme::{Rgba, TypeToken, vd};
use velo_ui::views::Painter;

use crate::line::Line;

pub const COMPILING: &str = "COMPILING PIPELINES";
pub const LOADING: &str = "LOADING PIPELINES";
pub const FADE_S: f64 = 0.22;
pub const FILL_TAU_S: f64 = 0.12;
const FILL_SETTLE_S: f64 = 1.0;
const PULSE_S: f64 = 1.4;
const WARM: &str = "0123456789,/% ";

pub const HEADING: TypeToken = TypeToken {
    size: 24.0,
    line: 30.0,
    semibold: true,
};
pub const PERCENT: TypeToken = TypeToken {
    size: 14.0,
    line: 18.0,
    semibold: true,
};
pub const COUNT: TypeToken = TypeToken {
    size: 14.0,
    line: 18.0,
    semibold: false,
};
pub const PILL_TEXT: TypeToken = TypeToken {
    size: 12.0,
    line: 16.0,
    semibold: true,
};

pub const BAR_W: f32 = 540.0;
pub const BAR_H: f32 = 4.0;
pub const BAR_RADIUS: f32 = 2.0;
pub const SIDE_MARGIN: f32 = 48.0;
pub const HEADING_GAP: f32 = 15.0;
pub const READOUT_GAP: f32 = 11.0;
pub const BAR_CENTER_Y: f32 = 0.495;

pub const HEADING_INK: Rgba = Rgba::hex(0xFFFFFF).with_alpha(245);
pub const SHADOW: Rgba = Rgba::hex(0x000000).with_alpha(71);
pub const TRACK: Rgba = Rgba::hex(0xFFFFFF).with_alpha(46);
pub const FILL: Rgba = Rgba::hex(0xFFFFFF).with_alpha(240);
pub const PERCENT_INK: Rgba = Rgba::hex(0xFFFFFF).with_alpha(230);
pub const COUNT_INK: Rgba = Rgba::hex(0xFFFFFF).with_alpha(173);
pub const PULSE: Rgba = Rgba::hex(0xFFFFFF).with_alpha(200);
pub const PILL_PLATE: Rgba = Rgba::hex(0x101318).with_alpha(252);

pub const PILL_TOP: f32 = 6.0;
pub const PILL_H: f32 = 26.0;
const PILL_PAD: f32 = 12.0;
const PILL_GAP: f32 = 10.0;
const PILL_BAR_W: f32 = 120.0;
const PILL_BAR_H: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrewarmLook {
    Boot,
    Banner,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrewarmReport {
    pub made: u64,
    pub of: u64,
    pub loading_cache: bool,
    pub look: Option<PrewarmLook>,
}

impl PrewarmReport {
    pub const IDLE: PrewarmReport = PrewarmReport {
        made: 0,
        of: 0,
        loading_cache: false,
        look: None,
    };

    pub fn active(created: u64, of: u64, loading_cache: bool, look: PrewarmLook) -> Self {
        Self {
            made: created,
            of,
            loading_cache,
            look: Some(look),
        }
    }
}

pub fn percent(created: u64, of: u64) -> Option<u8> {
    if of == 0 {
        return None;
    }
    if created >= of {
        return Some(100);
    }
    let rounded = (u128::from(created) * 100 + u128::from(of) / 2) / u128::from(of);
    Some(rounded.min(99) as u8)
}

pub fn fraction(created: u64, of: u64) -> f32 {
    if of == 0 {
        0.0
    } else {
        (created.min(of) as f64 / of as f64) as f32
    }
}

pub fn grouped(number: u64) -> Line<32> {
    let mut digits = [0u8; 20];
    let mut length = 0;
    let mut remainder = number;
    loop {
        digits[length] = b'0' + (remainder % 10) as u8;
        length += 1;
        remainder /= 10;
        if remainder == 0 {
            break;
        }
    }
    let mut text_line = Line::new();
    for index in (0..length).rev() {
        let _ = text_line.write_char(digits[index] as char);
        if index > 0 && index % 3 == 0 {
            let _ = text_line.write_char(',');
        }
    }
    text_line
}

pub fn count_line(created: u64, of: u64) -> Line<48> {
    if of == 0 {
        return Line::new();
    }
    let (created, of) = (grouped(created.min(of)), grouped(of));
    Line::format(format_args!("{} / {}", created.as_str(), of.as_str()))
}

pub fn percent_line(created: u64, of: u64) -> Line<8> {
    match percent(created, of) {
        Some(p) => Line::format(format_args!("{p}%")),
        None => Line::new(),
    }
}

pub fn upper(contents: &str) -> Line<96> {
    let mut text_line = Line::new();
    for item in contents.chars().flat_map(char::to_uppercase) {
        if text_line.write_char(item).is_err() {
            break;
        }
    }
    text_line
}

fn smoothstep(amount: f64) -> f64 {
    let clamp_result = amount.clamp(0.0, 1.0);
    clamp_result * clamp_result * (3.0 - 2.0 * clamp_result)
}

#[derive(Clone, Copy, Debug)]
pub struct Prewarm {
    latest: PrewarmReport,
    latched: PrewarmReport,
    level_from: f32,
    level_to: f32,
    level_at: f64,
    fill_from: f32,
    fill_to: f32,
    fill_at: f64,
    titles: [Line<96>; 2],
}

#[derive(Clone, Copy, Debug)]
pub struct PrewarmView {
    pub t: f64,
    pub level: f32,
    pub look: PrewarmLook,
    pub made: u64,
    pub of: u64,
    pub fill: f32,
    pub title: Line<96>,
    pub reduce_motion: bool,
}

impl Prewarm {
    pub fn new(amount: f64) -> Self {
        Self {
            latest: PrewarmReport::IDLE,
            latched: PrewarmReport::IDLE,
            level_from: 0.0,
            level_to: 0.0,
            level_at: amount,
            fill_from: 0.0,
            fill_to: 0.0,
            fill_at: amount,
            titles: [upper(COMPILING), upper(LOADING)],
        }
    }

    pub fn set_titles(&mut self, compiling: &str, loading: &str) {
        self.titles = [upper(compiling), upper(loading)];
    }

    pub fn latest(&self) -> PrewarmReport {
        self.latest
    }

    pub fn level(&self, amount: f64) -> f32 {
        if self.level_from == self.level_to {
            return self.level_to;
        }
        let span = FADE_S * f64::from((self.level_to - self.level_from).abs());
        let smoothstep_result = smoothstep((amount - self.level_at) / span.max(1e-6));
        self.level_from + (self.level_to - self.level_from) * smoothstep_result as f32
    }

    pub fn fill(&self, amount: f64) -> f32 {
        let dt = amount - self.fill_at;
        if self.fill_from == self.fill_to || dt >= FILL_SETTLE_S {
            return self.fill_to;
        }
        let k = (-dt.max(0.0) / FILL_TAU_S).exp() as f32;
        self.fill_to + (self.fill_from - self.fill_to) * k
    }

    fn fade(&mut self, target: f32, amount: f64, instant: bool) {
        if instant {
            self.level_from = target;
            self.level_to = target;
            self.level_at = amount;
        } else if self.level_to != target {
            self.level_from = self.level(amount);
            self.level_to = target;
            self.level_at = amount;
        }
    }

    fn snap_fill(&mut self, value: f32, amount: f64) {
        self.fill_from = value;
        self.fill_to = value;
        self.fill_at = amount;
    }

    pub fn set(&mut self, summary: PrewarmReport, amount: f64, instant: bool) {
        self.latest = summary;
        let Some(look) = summary.look else {
            self.fade(0.0, amount, instant);
            return;
        };
        let level = self.level(amount);
        let switching = self.latched.look != Some(look);
        if switching && level > 0.0 {
            self.fade(0.0, amount, instant);
            if self.level(amount) > 0.0 {
                return;
            }
        }
        let target = fraction(summary.made, summary.of);
        let renewed = switching || (self.level_to == 0.0 && self.level(amount) == 0.0);
        if renewed
            || instant
            || summary.of != self.latched.of
            || target < self.fill_to
            || summary.made >= summary.of
        {
            self.snap_fill(target, amount);
        } else if target != self.fill_to {
            self.fill_from = self.fill(amount);
            self.fill_to = target;
            self.fill_at = amount;
        }
        self.latched = summary;
        self.fade(1.0, amount, instant);
    }

    pub fn idle(&self, amount: f64) -> bool {
        self.latest.look.is_none() && self.level_to == 0.0 && self.level(amount) <= 0.0
    }

    pub fn view(&self, amount: f64, reduce_motion: bool) -> Option<PrewarmView> {
        let level = self.level(amount);
        let look = self.latched.look?;
        if level <= 0.0 {
            return None;
        }
        Some(PrewarmView {
            t: amount,
            level,
            look,
            made: self.latched.made,
            of: self.latched.of,
            fill: self.fill(amount),
            title: self.titles[usize::from(self.latched.loading_cache)],
            reduce_motion,
        })
    }
}

pub fn bar_width(full_w: f32) -> f32 {
    BAR_W.min(full_w - 2.0 * SIDE_MARGIN).max(1.0)
}

pub fn boot_bar(full_w: f32, full_h: f32) -> Rect {
    let w = bar_width(full_w);
    Rect::new(
        (full_w - w) * 0.5,
        (full_h * BAR_CENTER_Y - BAR_H * 0.5).round(),
        w,
        BAR_H,
    )
}

fn pulse(prewarm_view: &PrewarmView, bar: Rect) -> Rect {
    let w = bar.w * 0.28;
    let phase = if prewarm_view.reduce_motion {
        0.5
    } else {
        ((prewarm_view.t / PULSE_S).fract()) as f32
    };
    Rect::new(bar.x - w + (bar.w + w) * phase, bar.y, w, bar.h)
}

fn track_and_fill(painter: &mut Painter, prewarm_view: &PrewarmView, bar: Rect, radius: f32) {
    painter.rect(bar, TRACK, radius);
    if prewarm_view.of == 0 {
        let edge = PULSE.with_alpha(0);
        painter.push_clip(bar);
        painter.gradient(pulse(prewarm_view, bar), [edge, PULSE, edge], 90.0, radius);
        painter.pop_clip();
    } else {
        let w = (bar.w * prewarm_view.fill.clamp(0.0, 1.0)).max(0.0);
        if w > 0.0 {
            painter.rect(Rect::new(bar.x, bar.y, w, bar.h), FILL, radius.min(w * 0.5));
        }
    }
}

pub fn paint_boot(painter: &mut Painter, prewarm_view: &PrewarmView) {
    let (fw, fh) = (painter.full_w(), painter.full_h());
    painter.measure(WARM, PERCENT, true);
    painter.measure(WARM, COUNT, true);
    painter.set_opacity(prewarm_view.level);
    let bar = boot_bar(fw, fh);
    let cx = fw * 0.5;
    let heading = prewarm_view.title.as_str();
    let baseline = bar.y - HEADING_GAP;
    painter.text_center(heading, cx + 1.0, baseline + 1.0, HEADING, SHADOW);
    painter.text_center(heading, cx, baseline, HEADING, HEADING_INK);
    track_and_fill(painter, prewarm_view, bar, BAR_RADIUS);
    if prewarm_view.of > 0 {
        let readout = bar.bottom() + READOUT_GAP + PERCENT.size * 0.72;
        let pct = percent_line(prewarm_view.made, prewarm_view.of);
        let total = count_line(prewarm_view.made, prewarm_view.of);
        painter.text(pct.as_str(), bar.x, readout, PERCENT, PERCENT_INK, true);
        painter.text_right(total.as_str(), bar.right(), readout, COUNT, COUNT_INK, true);
    }
    painter.set_opacity(1.0);
}

pub fn pill_rect(painter: &mut Painter, prewarm_view: &PrewarmView) -> Rect {
    let title = painter.measure(prewarm_view.title.as_str(), PILL_TEXT, false);
    let pct = painter.measure("100%", PILL_TEXT, true);
    let w = (PILL_PAD * 2.0 + title + PILL_GAP + PILL_BAR_W + PILL_GAP + pct)
        .min(painter.full_w() - 2.0 * PILL_PAD);
    Rect::new((painter.full_w() - w) * 0.5, PILL_TOP, w, PILL_H)
}

pub fn paint_banner(painter: &mut Painter, prewarm_view: &PrewarmView) {
    painter.measure(WARM, PILL_TEXT, true);
    let pill_rect_result = pill_rect(painter, prewarm_view);
    painter.set_opacity(prewarm_view.level);
    painter.rect(pill_rect_result, PILL_PLATE, pill_rect_result.h * 0.5);
    painter.border(
        pill_rect_result,
        vd::BORDER_CONTROL,
        1.0,
        pill_rect_result.h * 0.5,
        None,
    );
    painter.push_clip(pill_rect_result);
    let baseline = pill_rect_result.y + pill_rect_result.h * 0.5 + PILL_TEXT.size * 0.36;
    let x = pill_rect_result.x + PILL_PAD;
    let title_w = painter.text(
        prewarm_view.title.as_str(),
        x,
        baseline,
        PILL_TEXT,
        HEADING_INK,
        false,
    );
    let bar = Rect::new(
        x + title_w + PILL_GAP,
        (pill_rect_result.y + (pill_rect_result.h - PILL_BAR_H) * 0.5).round(),
        PILL_BAR_W,
        PILL_BAR_H,
    );
    track_and_fill(painter, prewarm_view, bar, PILL_BAR_H * 0.5);
    let pct = percent_line(prewarm_view.made, prewarm_view.of);
    painter.text(
        pct.as_str(),
        bar.right() + PILL_GAP,
        baseline,
        PILL_TEXT,
        PERCENT_INK,
        true,
    );
    painter.pop_clip();
    painter.set_opacity(1.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentages_round_to_nearest_and_never_claim_done_early() {
        assert_eq!(percent(58_565, 60_620), Some(97));
        assert_eq!(percent(25_460, 60_620), Some(42));
        assert_eq!(percent(60_619, 60_620), Some(99));
        assert_eq!(percent(60_620, 60_620), Some(100));
        assert_eq!(percent(70_000, 60_620), Some(100));
        assert_eq!(percent(0, 60_620), Some(0));
        assert_eq!(percent(0, 0), None);
        assert_eq!(percent(u64::MAX - 1, u64::MAX), Some(99));
        assert_eq!(fraction(5, 0), 0.0);
        assert_eq!(fraction(9, 3), 1.0);
    }

    #[test]
    fn counts_are_grouped_by_thousands_in_a_fixed_buffer() {
        assert_eq!(grouped(0).as_str(), "0");
        assert_eq!(grouped(999).as_str(), "999");
        assert_eq!(grouped(1_000).as_str(), "1,000");
        assert_eq!(grouped(58_565).as_str(), "58,565");
        assert_eq!(grouped(1_234_567).as_str(), "1,234,567");
        assert_eq!(grouped(u64::MAX).as_str(), "18,446,744,073,709,551,615");
        assert_eq!(count_line(58_565, 60_620).as_str(), "58,565 / 60,620");
        assert_eq!(count_line(70_000, 60_620).as_str(), "60,620 / 60,620");
        assert_eq!(percent_line(58_565, 60_620).as_str(), "97%");
        assert_eq!(count_line(0, 0).as_str(), "");
        assert_eq!(percent_line(0, 0).as_str(), "");
    }

    #[test]
    fn headings_are_uppercased_without_allocating_and_keep_their_translation() {
        assert_eq!(upper("Compiling pipelines").as_str(), "COMPILING PIPELINES");
        assert_eq!(upper("Компиляция шейдеров").as_str(), "КОМПИЛЯЦИЯ ШЕЙДЕРОВ");
        assert_eq!(upper("Kompilacja shaderów").as_str(), "KOMPILACJA SHADERÓW");
        let prewarm = Prewarm::new(0.0);
        assert_eq!(prewarm.titles[0].as_str(), COMPILING);
        assert_eq!(prewarm.titles[1].as_str(), LOADING);
    }

    fn boot(created: u64, of: u64) -> PrewarmReport {
        PrewarmReport::active(created, of, false, PrewarmLook::Boot)
    }

    #[test]
    fn the_screen_fades_in_and_out_over_220_ms_and_then_rests_idle() {
        let mut prewarm = Prewarm::new(0.0);
        assert!(prewarm.idle(0.0) && prewarm.view(0.0, false).is_none());
        prewarm.set(boot(100, 1_000), 1.0, false);
        assert!(!prewarm.idle(1.0));
        let mid = prewarm.level(1.0 + FADE_S * 0.5);
        assert!(mid > 0.2 && mid < 0.8, "{mid}");
        assert_eq!(prewarm.level(1.0 + FADE_S + 1e-3), 1.0);
        prewarm.set(PrewarmReport::IDLE, 2.0, false);
        assert!(!prewarm.idle(2.0 + FADE_S * 0.5));
        let fading = prewarm
            .view(2.0 + FADE_S * 0.5, false)
            .expect("still fading");
        assert_eq!(
            (fading.made, fading.of, fading.look),
            (100, 1_000, PrewarmLook::Boot),
            "the fade keeps the last layout"
        );
        assert!(prewarm.idle(2.0 + FADE_S + 1e-3));
        assert!(prewarm.view(2.0 + FADE_S + 1e-3, false).is_none());
    }

    #[test]
    fn reduce_motion_snaps_both_the_fade_and_the_fill() {
        let mut prewarm = Prewarm::new(0.0);
        prewarm.set(boot(100, 1_000), 1.0, true);
        assert_eq!(prewarm.level(1.0), 1.0);
        prewarm.set(boot(900, 1_000), 1.1, true);
        assert_eq!(prewarm.fill(1.1), 0.9);
        prewarm.set(PrewarmReport::IDLE, 1.2, true);
        assert!(prewarm.idle(1.2));
    }

    #[test]
    fn the_fill_eases_toward_progress_and_snaps_when_done_or_restarted() {
        let mut prewarm = Prewarm::new(0.0);
        prewarm.set(boot(0, 1_000), 0.0, false);
        assert_eq!(prewarm.fill(0.0), 0.0);
        prewarm.set(boot(500, 1_000), 1.0, false);
        let eased = prewarm.fill(1.0 + FILL_TAU_S);
        assert!(eased > 0.25 && eased < 0.45, "{eased}");
        assert_eq!(prewarm.fill(3.0), 0.5);
        prewarm.set(boot(1_000, 1_000), 3.0, false);
        assert_eq!(prewarm.fill(3.0), 1.0, "made == of fills at once");
        prewarm.set(boot(10, 2_000), 4.0, false);
        assert_eq!(prewarm.fill(4.0), 0.005, "a new batch restarts the bar");
    }

    #[test]
    fn a_look_change_fades_the_boot_screen_out_before_the_banner_comes_in() {
        let mut prewarm = Prewarm::new(0.0);
        prewarm.set(boot(10, 100), 0.0, true);
        prewarm.set(
            PrewarmReport::active(50, 100, false, PrewarmLook::Banner),
            1.0,
            false,
        );
        let view_result = prewarm
            .view(1.0 + FADE_S * 0.5, false)
            .expect("fading boot screen");
        assert_eq!(view_result.look, PrewarmLook::Boot);
        prewarm.set(
            PrewarmReport::active(50, 100, false, PrewarmLook::Banner),
            1.0 + FADE_S + 1e-3,
            false,
        );
        prewarm.set(
            PrewarmReport::active(50, 100, false, PrewarmLook::Banner),
            1.0 + 3.0 * FADE_S,
            false,
        );
        let view_result = prewarm.view(1.0 + 3.0 * FADE_S, false).expect("banner");
        assert_eq!(view_result.look, PrewarmLook::Banner);
        assert_eq!(view_result.level, 1.0);
    }

    #[test]
    fn the_bar_stays_on_screen_on_narrow_and_ultrawide_outputs() {
        for (w, h) in [
            (1920.0, 1080.0),
            (2560.0 * 1080.0 / 1440.0, 1080.0),
            (3440.0 * 1080.0 / 1440.0, 1080.0),
            (480.0, 1080.0),
        ] {
            let bar = boot_bar(w, h);
            assert!(
                bar.x >= SIDE_MARGIN - 0.01 && bar.right() <= w - SIDE_MARGIN + 0.01,
                "{w}: {bar:?}"
            );
            assert!((bar.x + bar.w * 0.5 - w * 0.5).abs() < 0.01);
            assert!(bar.w <= BAR_W);
        }
    }
}
