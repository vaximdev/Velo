//! The frame around every page: backdrop, navigation rail, notices and toasts.

use super::{skin::*, widgets::Tone};
use crate::gui::*;
use image::{
    DynamicImage, RgbaImage,
    imageops::{self, FilterType},
};
use std::array;
use std::mem;

const PAGE_SPRING: u32 = 900;
const TOAST_SPRING: u32 = 901;
pub(crate) const SCROLL_SPRING: u32 = 902;

const TAB_H: f32 = 40.;
const TAB_STEP: f32 = 44.;
const TAB_TOP: f32 = 116.;
/// Tabs that open a new group in the rail: the settings pages, then mods and tools.
const GROUP_STARTS: [usize; 2] = [1, 7];
const GROUP_GAP: f32 = 22.;

const NOTICE_H: f32 = 38.;
const NOTICE_STEP: f32 = 44.;

/// Where the 1280x800 canvas sits in the window.
#[derive(Clone, Copy)]
struct Frame {
    scale: f32,
    x: f32,
    y: f32,
    size: [u32; 2],
}

impl Frame {
    fn new(specification: OutputSpec) -> Self {
        let (w, h) = (specification.width as f32, specification.height as f32);
        let factor = (w / CANVAS[0]).min(h / CANVAS[1]);
        Self {
            scale: factor,
            x: (w / factor - CANVAS[0]) * 0.5,
            y: (h / factor - CANVAS[1]) * 0.5,
            size: [specification.width, specification.height],
        }
    }

    fn extent(&self) -> [f32; 2] {
        self.size.map(|this_size| this_size as f32 / self.scale)
    }

    fn px(&self, amount: f32) -> u32 {
        ((amount * self.scale).round() as u32).max(1)
    }

    fn place(&self, canvas: &mut RgbaImage, picture: &RgbaImage, x: f32, y: f32) {
        let location = |origin: f32, amount: f32| ((origin + amount) * self.scale) as i64;
        imageops::overlay(canvas, picture, location(self.x, x), location(self.y, y));
    }
}

pub(crate) fn tab_rects(x: f32, y: f32) -> [Rect; TABS.len()] {
    array::from_fn(|i| {
        let groups = GROUP_STARTS.iter().filter(|&&begin| i >= begin).count();
        let top = TAB_TOP + i as f32 * TAB_STEP + groups as f32 * GROUP_GAP;
        Rect::new(x + 10., y + top, RAIL_W - 20., TAB_H)
    })
}

fn ease(amount: f32) -> f32 {
    let clamp_result = amount.clamp(0., 1.);
    clamp_result * clamp_result * (3. - 2. * clamp_result)
}

fn ground(w: u32, number: u32) -> RgbaImage {
    RgbaImage::from_pixel(w, number, image::Rgba([GROUND.r, GROUND.g, GROUND.b, 255]))
}

/// Default Home backdrop: the logo's V, cropped by the window, barely lifted off black.
fn watermark(frame: Frame) -> RgbaImage {
    let mut output = ground(frame.size[0], frame.size[1]);
    let side = frame.px(860.);
    let mark = imageops::resize(core::art::mark(), side, side, FilterType::Triangle);
    let (left, top) = (
        ((frame.x + 470.) * frame.scale) as u32,
        ((frame.y - 70.) * frame.scale).round() as i64,
    );
    for (x, y, pixel) in output.enumerate_pixels_mut() {
        let table_row = y as i64 - top;
        if x < left || x - left >= side || table_row < 0 || table_row >= side as i64 {
            continue;
        }
        // The mark is enlarged about three times; tightening its edge keeps it crisp.
        let cover = mark.get_pixel(x - left, table_row as u32)[3] as f32 / 255.;
        let cover = ((cover - 0.5) * 3. + 0.5).clamp(0., 1.);
        let fade = 1. - ease(table_row as f32 / side as f32 * 1.1);
        let lift = cover * (5. + 19. * fade);
        for (channel, base) in pixel.0.iter_mut().zip([GROUND.r, GROUND.g, GROUND.b]) {
            *channel = (base as f32 + lift) as u8;
        }
    }
    output
}

/// Player-supplied hero art, darkened behind the rail and the controls.
fn hero_backdrop(frame: Frame, hero: &DynamicImage, filter: FilterType) -> RgbaImage {
    let [w, h] = frame.size;
    let mut output = ground(w, h);
    let tall = ((w as f32 * 9. / 16.).round() as u32).max(1);
    imageops::overlay(&mut output, &hero.resize_exact(w, tall, filter), 0, 0);
    let floor = [GROUND.r, GROUND.g, GROUND.b].map(f32::from);
    for (px, py, pixel) in output.enumerate_pixels_mut() {
        let x = px as f32 / frame.scale - frame.x - RAIL_W;
        let y = py as f32 / frame.scale - frame.y;
        let across = if x < 0. {
            0.
        } else {
            0.18 + 0.7 * ease(x / 620.)
        };
        let keep = across * (1. - ease((y - 210.) / 300.));
        for (channel, base) in pixel.0.iter_mut().zip(floor) {
            *channel = (base + (*channel as f32 - base) * keep) as u8;
        }
        pixel.0[3] = 255;
    }
    output
}

impl AppState {
    fn artwork(&self, stem: &str) -> Option<DynamicImage> {
        let beside_game = self.game.as_deref().and_then(Path::parent);
        let folders = core::art::search_dirs(&self.root, beside_game, Some(&self.art));
        core::art::load_custom_image(&folders, stem)
    }

    /// Keeps two backdrops, Home and everywhere else, and swaps between them.
    fn refresh_backdrop(&mut self, frame: Frame) {
        let home = self.page == Page::Home;
        let [w, h] = frame.size;
        let quick = self.live_resize;
        let fits = (self.backdrop.width, self.backdrop.height) == (w, h);
        if fits && (self.resampled || quick) {
            if self.home_bg != home
                && let Some(another) = &mut self.alternate
            {
                mem::swap(&mut self.backdrop, another);
                self.home_bg = home;
            }
            return;
        }
        let filter = if quick {
            FilterType::Nearest
        } else {
            FilterType::Triangle
        };
        if self.sources.is_none() {
            self.sources = Some((self.artwork("logo"), self.artwork("launcher_hero")));
        }
        let (logo, hero) = self.sources.as_ref().unwrap();
        self.logo_art = logo.is_some();
        self.custom_art = hero.is_some();

        let mut front = match hero {
            Some(hero) => hero_backdrop(frame, hero, filter),
            None => watermark(frame),
        };
        let mut quiet = ground(w, h);
        let data_word = core::art::wordmark();
        let wide = RAIL_W - RAIL_PAD * 2.;
        let tall = wide * data_word.height() as f32 / data_word.width() as f32;
        let data_word = imageops::resize(
            data_word,
            frame.px(wide),
            frame.px(tall),
            FilterType::Triangle,
        );
        for canvas in [&mut front, &mut quiet] {
            frame.place(canvas, &data_word, RAIL_PAD, 34.);
        }
        if let Some(logo) = logo {
            let art = logo.resize_exact(frame.px(284.), frame.px(160.), filter);
            frame.place(&mut front, &art.to_rgba8(), LEFT, 40.);
        }

        let wrap = |picture: RgbaImage| Image {
            width: w,
            height: h,
            rgba: picture.into_raw(),
        };
        let (displayed, hidden) = if home { (front, quiet) } else { (quiet, front) };
        self.backdrop = wrap(displayed);
        self.alternate = Some(wrap(hidden));
        self.home_bg = home;
        self.resampled = !quick;
        self.bg_revision += 1;
    }

    pub fn paint(&mut self, specification: OutputSpec) -> Result<()> {
        let frame = Frame::new(specification);
        self.refresh_backdrop(frame);
        self.seq += 1;
        self.animate = false;
        let mut packet = mem::take(&mut self.packet);
        let mut contents = self.text.take().unwrap();
        contents.set_scale(frame.scale);
        packet.reset(specification, self.seq);
        let mut painter = Painter::new(&mut packet, &mut contents);
        painter.s = frame.scale;
        painter.begin_slot(SLOT_MIDDLE);
        self.rail(&mut painter, frame);
        self.page(&mut painter, frame);
        let raised = self.notices(&mut painter, frame);
        self.toast_card(&mut painter, frame, raised);
        let failed = painter.error();
        packet.finish();
        packet.require_atlas(contents.atlas());
        self.packet = packet;
        self.text = Some(contents);
        ensure!(failed.is_none(), "Paint failed {failed:?}");
        self.packet
            .validate(specification)
            .map_err(|this_error| anyhow::anyhow!("Packet {this_error:?}"))?;
        Ok(())
    }

    fn page(&mut self, painter: &mut Painter, frame: Frame) {
        let (x, y) = (frame.x, frame.y);
        let moving = x + self.spring(PAGE_SPRING, 19., 0., SPRING_PAGE);
        match self.page {
            Page::Setup(step) => self.setup(painter, moving, y, step),
            Page::Home => self.home(painter, moving, y),
            Page::Graphics
            | Page::Display
            | Page::Controls
            | Page::Overlay
            | Page::Experimental
            | Page::PreLaunch => self.settings_page(painter, moving, y),
            Page::Mods => self.mods_page(painter, moving, y),
            Page::Achievements => self.achievements_page(painter, moving, y),
            Page::Tools => self.tools(painter, moving, y),
            Page::Shader => self.shader_cache(painter, moving, y),
            Page::Saves => self.save_manager(painter, moving, y),
            Page::Snapshots => self.snapshot_list(painter, moving, y),
            Page::Launching => self.launching_view(painter, x, y),
            Page::Crash => self.crash_view(painter, moving, y),
        }
    }

    fn rail(&mut self, painter: &mut Painter, frame: Frame) {
        let (x, y) = (frame.x, frame.y);
        painter.rect(
            Rect::new(x + RAIL_W, 0., 1., frame.extent()[1]),
            EDGE.alpha(0.7),
            0.,
        );
        match self.page {
            Page::Launching | Page::Crash => return,
            Page::Setup(step) => {
                self.setup_steps(painter, x, y, step);
                return self.discord_link(painter, x, y);
            }
            _ => {}
        }
        let current = self.page.tab();
        for (index, (name, r)) in TABS.iter().zip(tab_rects(x, y)).enumerate() {
            let identifier = NAV + index as u32;
            let here = current == Some(index);
            if GROUP_STARTS.contains(&index) {
                rule(painter, r.x + 8., r.y - GROUP_GAP * 0.5 - 2., r.w - 16.);
            }
            if here || self.highlighted(identifier) {
                painter.rect(r, if here { LIFTED } else { SURFACE }, CORNER);
            }
            if here {
                painter.rect(Rect::new(r.x, r.y + 8., 4., r.h - 16.), INK, 2.);
            }
            let ink = if here { INK } else { MUTED };
            write(painter, name, r.x + 16., r.y + 26., BODY, ink);
            self.target(painter, identifier, Part::Button, r);
        }
        self.discord_link(painter, x, y);
        let version = updater::format_display_version(&self.version);
        line(
            painter,
            &version,
            x + RAIL_PAD,
            y + 776.,
            160.,
            BODY,
            MUTED.alpha(0.7),
        );
    }

    fn discord_link(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let area = Rect::new(x + 10., y + 706., RAIL_W - 20., TAB_H);
        self.plain(painter, DISCORD, area, "Join our Discord");
    }

    /// Strips along the bottom edge. Returns how much room they take up.
    fn notices(&mut self, painter: &mut Painter, frame: Frame) -> f32 {
        let setup = matches!(self.page, Page::Setup(_));
        let elsewhere = !setup && self.page != Page::Home;
        let mut strips = Vec::new();
        if let Some(error) = &self.save_error
            && !self.external
        {
            strips.push(Banner {
                text: error.clone(),
                buttons: vec![],
                alert: true,
            });
        }
        if self.external && elsewhere && !matches!(self.page, Page::Launching | Page::Crash) {
            strips.push(Banner {
                text: "velo.toml changed outside the launcher".into(),
                buttons: vec![(EXT_RELOAD, "Reload"), (EXT_KEEP, "Keep mine")],
                alert: true,
            });
        }
        if !setup && (self.launch.is_some() || (self.game_running && elsewhere)) {
            strips.push(Banner {
                text: "Game is running — edit settings in F10 (changes reload automatically when you exit)".into(),
                buttons: vec![],
                alert: false,
            });
        }
        let mut raised = 0.;
        for strip in &strips {
            let top = frame.y + CANVAS[1] - 8. - NOTICE_H - raised;
            let this_rect = Rect::new(frame.x + LEFT, top, WIDTH, NOTICE_H);
            painter.rect(this_rect, GROUND, CORNER);
            self.notice(painter, this_rect, strip);
            raised += NOTICE_STEP;
        }
        raised
    }

    pub(crate) fn notice(&mut self, painter: &mut Painter, this_rect: Rect, banner: &Banner) {
        let accent = if banner.alert { FAULT } else { MUTED };
        painter.rect(
            this_rect,
            if banner.alert { FAULT_FILL } else { LIFTED },
            CORNER,
        );
        painter.rect(
            Rect::new(this_rect.x, this_rect.y, 4., this_rect.h),
            accent,
            2.,
        );
        let text_x = this_rect.x + 18.;
        let button_w = |painter: &mut Painter, contents: &str, most: f32| {
            (painter.measure(contents, face(BODY), false) + 28.).min(most)
        };
        // A release offer puts its heading above the buttons.
        let release = banner
            .buttons
            .iter()
            .any(|(id, _)| matches!(*id, UPDATE_APPLY | UPDATE_LATER));
        if release && this_rect.h >= 60. {
            line(
                painter,
                &banner.text,
                text_x,
                this_rect.y + 25.,
                this_rect.w - 36.,
                BODY,
                INK,
            );
            let mut left = text_x;
            for (identifier, contents) in &banner.buttons {
                let w = button_w(painter, contents, 260.);
                let lead = *identifier == UPDATE_APPLY;
                self.choice(
                    painter,
                    *identifier,
                    Rect::new(left, this_rect.y + 35., w, 30.),
                    contents,
                    lead,
                );
                left += w + 8.;
            }
            return;
        }
        let mut right = this_rect.right() - 4.;
        for (identifier, contents) in banner.buttons.iter().rev() {
            let w = button_w(painter, contents, 330.);
            right -= w;
            self.plain(
                painter,
                *identifier,
                Rect::new(right, this_rect.y + 4., w, 30.),
                contents,
            );
            right -= 6.;
        }
        let space_left = right - text_x - 10.;
        if this_rect.h > NOTICE_H {
            painter.wrap(
                &banner.text,
                text_x,
                this_rect.y + 25.,
                space_left,
                face(BODY),
                INK,
            );
        } else {
            line(
                painter,
                &banner.text,
                text_x,
                this_rect.y + this_rect.h * 0.5 + 6.,
                space_left,
                BODY,
                INK,
            );
        }
    }

    /// Text and, for a download, its meter: `Some(None)` means size unknown.
    fn toast_text(&self) -> (String, Option<Option<f32>>) {
        let Some(task) = &self.task else {
            return (self.message.clone(), None);
        };
        let waiting = format!("{}…", task.label);
        if let Some(update) = &task.update_progress {
            let current_time = update
                .lock()
                .map(|this_update| this_update.clone())
                .unwrap_or_default();
            let summary = current_time.summary();
            let contents = if summary.is_empty() { waiting } else { summary };
            return (contents, Some(current_time.fraction()));
        }
        let contents = match task.progress.load(Ordering::Relaxed) {
            0 => waiting,
            n => format!("{} · {n}", task.label),
        };
        (contents, None)
    }

    fn toast_card(&mut self, painter: &mut Painter, frame: Frame, raised: f32) {
        if self.now() >= self.until {
            self.until = 0.;
        }
        if self.until <= 0. && self.task.is_none() {
            return;
        }
        let drop = self.spring(TOAST_SPRING, 45., 0., SPRING_TOAST);
        let top = frame.y + 734. - raised + drop;
        let this_rect = Rect::new(frame.x + RIGHT - 560., top, 560., 54.);
        painter.rect(this_rect, LIFTED, CORNER);
        painter.border(this_rect, MUTED.alpha(0.5), 1., CORNER, None);
        let (notice, progress) = self.toast_text();
        let undo = self.undo.is_some() && self.task.is_none();
        let baseline = this_rect.y + if progress.is_some() { 27. } else { 33. };
        let space_left = this_rect.w - if undo { 146. } else { 36. };
        line(
            painter,
            &notice,
            this_rect.x + 18.,
            baseline,
            space_left,
            BODY,
            INK,
        );
        if let Some(filled) = progress {
            let phase = if filled.is_none() { self.sweep() } else { 0. };
            let bar = Rect::new(
                this_rect.x + 18.,
                this_rect.bottom() - 13.,
                this_rect.w - 36.,
                5.,
            );
            meter(painter, bar, filled, phase, INK);
        }
        if undo {
            let location = Rect::new(this_rect.right() - 106., this_rect.y + 9., 96., 36.);
            self.button(painter, UNDO, location, "Undo", Tone::Lead);
        }
    }

    /// Page title, with an optional way back for pages reached from Tools.
    pub(crate) fn title(
        &mut self,
        painter: &mut Painter,
        x: f32,
        y: f32,
        contents: &str,
        back: bool,
    ) {
        let mut left = x + LEFT;
        if back {
            self.plain(painter, BACK, Rect::new(left, y + 30., 92., 40.), "‹ Back");
            left += 112.;
        }
        write(painter, contents, left, y + 60., 28., INK);
    }
}
