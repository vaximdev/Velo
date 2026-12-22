//! The six settings pages: a searchable list with an explanation beside it.

use crate::gui::{
    shell::SCROLL_SPRING,
    skin::*,
    widgets::{SWITCH_W, arrows},
    *,
};
use std::mem;

const ROW_H: f32 = 58.;
const ROW_STRIDE: f32 = 64.;
const HEAD_H: f32 = 44.;
const GUARD_H: f32 = 108.;
const OPTION_H: f32 = 38.;
const VIEW: f32 = BOTTOM - TOP;
/// Width of the control at the right end of a row.
const CONTROL_W: f32 = 290.;

impl Item {
    fn height(self) -> f32 {
        match self {
            Item::Head(_) => HEAD_H,
            Item::Row(_) | Item::MfgUnlocker => ROW_STRIDE,
            Item::Guard(_) => GUARD_H,
            Item::Preset(_) | Item::Choice(..) => OPTION_H,
        }
    }

    /// The control that receives keyboard focus for this entry, if any.
    fn control(self, focus: u32) -> Option<u32> {
        Some(match self {
            Item::Row(table_row) => ROW + table_row as u32,
            Item::Head(Section::Raw) => RAW_TOGGLE,
            Item::Head(_) => return None,
            Item::Preset(preset) => TEMPLATE + preset as u32,
            Item::Choice(_, j) => CHOICE + j as u32,
            Item::Guard(lock_guard) => GUARD + lock_guard as u32 * 4,
            Item::MfgUnlocker if matches!(focus, MFG_REMOVE | MFG_DOWNLOAD) => focus,
            Item::MfgUnlocker => MFG_INSTALL,
        })
    }
}

impl AppState {
    /// Moves `scroll` so the span `top..top + height` is inside `view`.
    pub(crate) fn scroll_to(&mut self, top: f32, height: f32, resource_view: f32) {
        if top < self.scroll {
            self.scroll = top;
        } else if top + height > self.scroll + resource_view {
            self.scroll = top + height - resource_view;
        }
    }

    /// Clamps the scroll target and returns the animated offset.
    pub(crate) fn settle_scroll(&mut self) -> f32 {
        self.scroll = self.scroll.clamp(0., self.scroll_max);
        let destination = self.scroll;
        self.spring(SCROLL_SPRING, destination, destination, SPRING_GENTLE)
    }

    pub(crate) fn settings_page(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let heading = self.page.section().unwrap().title();
        self.title(painter, x, y, heading, false);
        self.search_box(painter, Rect::new(x + RIGHT - 340., y + 32., 340., 40.));
        let items = self.items();
        let total: f32 = items.iter().map(|this_item| this_item.height()).sum();
        self.scroll_max = (total - VIEW).max(0.);
        if mem::take(&mut self.reveal) {
            let mut top = 0.;
            for item in &items {
                if item.control(self.focus) == Some(self.focus) {
                    self.scroll_to(top, item.height(), VIEW);
                    break;
                }
                top += item.height();
            }
        }
        let displacement = self.settle_scroll();
        let (left, begin) = (x + LEFT, y + TOP);
        painter.push_clip(Rect::new(left - 8., begin, MAIN_W + 16., VIEW));
        if items.is_empty() && !self.settings_search.is_empty() {
            let contents = format!("No settings match \"{}\"", self.settings_search.trim());
            line(painter, &contents, left, begin + 34., MAIN_W, 18., INK);
            let hint = "Press Esc or click × to clear search.";
            write(painter, hint, left, begin + 62., BODY, MUTED);
        }
        let mut top = begin - displacement;
        for item in items {
            if top + item.height() >= begin && top <= begin + VIEW {
                self.list_item(painter, left, top, item);
            }
            top += item.height();
        }
        painter.pop_clip();
        let bar = left + MAIN_W + 8.;
        scrollbar(painter, bar, begin, VIEW, displacement, self.scroll_max);
        self.settings_aside(painter, x + ASIDE_X, begin);
    }

    fn search_box(&mut self, painter: &mut Painter, this_rect: Rect) {
        let filled = !self.settings_search.is_empty();
        let typing = self.search_focused;
        painter.rect(this_rect, WELL, CORNER);
        let edge = if typing { INK } else { EDGE };
        painter.border(this_rect, edge, 1., CORNER, None);
        let input = Rect::new(
            this_rect.x,
            this_rect.y,
            this_rect.w - if filled { 40. } else { 0. },
            this_rect.h,
        );
        let (contents, ink) = match (typing, filled) {
            (true, _) => (format!("{}|", self.settings_search), INK),
            (false, true) => (self.settings_search.clone(), INK),
            (false, false) => ("Search settings… (/)".to_string(), MUTED),
        };
        line(
            painter,
            &contents,
            input.x + 14.,
            input.y + 26.,
            input.w - 26.,
            BODY,
            ink,
        );
        self.target(painter, SETTINGS_SEARCH, Part::Value, input);
        if filled {
            let clear = Rect::new(this_rect.right() - 36., this_rect.y + 4., 32., 32.);
            if self.highlighted(SETTINGS_SEARCH_CLEAR) {
                painter.rect(clear, LIFTED, 6.);
            }
            painter.text_center("×", clear.x + 16., clear.y + 22., face(18.), INK);
            self.target(painter, SETTINGS_SEARCH_CLEAR, Part::Button, clear);
        }
    }

    fn list_item(&mut self, painter: &mut Painter, x: f32, top: f32, item: Item) {
        let option = Rect::new(x + 24., top + 1., MAIN_W - 24., OPTION_H - 4.);
        match item {
            Item::Head(Section::Raw) => {
                let area = Rect::new(x, top + 4., MAIN_W, HEAD_H - 8.);
                let open = self.raw_tweaks;
                self.choice(painter, RAW_TOGGLE, area, Section::Raw.title(), open);
            }
            Item::Head(section) => {
                if !self.settings_search.trim().is_empty() {
                    write(painter, section.title(), x + 4., top + 30., 18., MUTED);
                }
            }
            Item::Row(table_row) => {
                self.setting(painter, Rect::new(x, top, MAIN_W, ROW_H), table_row)
            }
            Item::Preset(preset) => {
                let name = preset_library::display_name(&self.presets[preset].name).to_owned();
                let enabled = self.selected() == Some(preset);
                self.choice(painter, TEMPLATE + preset as u32, option, &name, enabled);
            }
            Item::Choice(i, j) => {
                let (value, contents) = self.choices(i)[j].clone();
                let enabled = ROWS[i].value(&self.settings) == value;
                self.choice(painter, CHOICE + j as u32, option, &contents, enabled);
            }
            Item::Guard(lock_guard) => {
                self.guardrail(painter, Rect::new(x, top, MAIN_W, GUARD_H - 8.), lock_guard)
            }
            Item::MfgUnlocker => self.mfg_controls(painter, x, top),
        }
    }

    fn guardrail(&mut self, painter: &mut Painter, this_rect: Rect, number: usize) {
        let lock_guard = self.guardrails[number].clone();
        let ink = match lock_guard.severity {
            frontier::GuardrailSeverity::Conflict => FAULT,
            _ => CAUTION,
        };
        painter.rect(this_rect, SURFACE, CORNER);
        painter.rect(
            Rect::new(this_rect.x, this_rect.y, 4., this_rect.h),
            ink,
            2.,
        );
        let space_left = this_rect.w - 34.;
        line(
            painter,
            &lock_guard.title,
            this_rect.x + 18.,
            this_rect.y + 24.,
            space_left,
            BODY,
            ink,
        );
        painter.wrap(
            &lock_guard.detail,
            this_rect.x + 18.,
            this_rect.y + 46.,
            space_left,
            face(BODY),
            MUTED,
        );
        if !self.writable() {
            return;
        }
        for (index, fix) in lock_guard.fixes.iter().enumerate() {
            let location = Rect::new(
                this_rect.x + 18. + index as f32 * 310.,
                this_rect.bottom() - 32.,
                300.,
                28.,
            );
            self.plain(
                painter,
                GUARD + number as u32 * 4 + index as u32,
                location,
                &fix.label,
            );
        }
    }

    fn setting(&mut self, painter: &mut Painter, this_rect: Rect, number: usize) {
        let row = ROWS[number];
        let identifier = ROW + number as u32;
        let usable = self.enabled(number);
        let ink = if usable { INK } else { INK.alpha(0.42) };
        let mid = this_rect.y + this_rect.h * 0.5;
        let fill = if self.highlighted(identifier) {
            LIFTED
        } else {
            SURFACE
        };
        painter.rect(this_rect, fill, CORNER);
        let badge = self.row_badge(number);
        let title_y = if badge.is_some() {
            this_rect.y + 25.
        } else {
            mid + 6.
        };
        let control_w = match row.kind {
            Kind::Toggle if usable => SWITCH_W,
            _ => CONTROL_W,
        };
        let space_left = this_rect.w - control_w - 40.;
        line(
            painter,
            row.title,
            this_rect.x + 18.,
            title_y,
            space_left,
            17.,
            ink,
        );
        if let Some(badge) = badge {
            line(
                painter,
                badge,
                this_rect.x + 18.,
                this_rect.y + 47.,
                space_left,
                BODY,
                CAUTION,
            );
        }
        if !usable {
            let value = self.value_label(number);
            let soft = MUTED.alpha(0.5);
            line_right(
                painter,
                &value,
                this_rect.right() - 18.,
                mid + 6.,
                CONTROL_W,
                soft,
            );
            self.target(painter, identifier, Part::Label, this_rect);
            return;
        }
        let typed = match &self.typing {
            Some((location, contents)) if *location == number => Some(contents.clone()),
            _ => None,
        };
        let control = Rect::new(
            this_rect.right() - CONTROL_W - 12.,
            this_rect.y + 9.,
            CONTROL_W,
            40.,
        );
        match row.kind {
            Kind::Toggle => {
                painter.hit(identifier, Part::Toggle, this_rect);
                let on = row.value(&self.settings) == "on";
                self.switch(
                    painter,
                    identifier,
                    this_rect.right() - SWITCH_W - 18.,
                    mid - 13.,
                    on,
                );
            }
            Kind::Slider {
                min: minimum,
                max: maximum,
                ..
            } => {
                painter.hit(identifier, Part::Row, this_rect);
                self.slider(painter, identifier, control, number, minimum, maximum);
            }
            Kind::Text => {
                painter.hit(identifier, Part::Row, this_rect);
                self.text_field(painter, identifier, control, number, typed);
            }
            _ if self.dropdown(number) || matches!(row.kind, Kind::Preset) => {
                painter.rect(control, WELL, 6.);
                let value = self.value_label(number);
                line(
                    painter,
                    &value,
                    control.x + 14.,
                    mid + 6.,
                    control.w - 50.,
                    BODY,
                    INK,
                );
                let arrow = Rect::new(control.right() - 26., mid - 4., 12., 8.);
                painter.shape(arrow, Shape::TriangleDown, MUTED);
                painter.hit(identifier, Part::Value, control);
            }
            _ => {
                painter.hit(identifier, Part::Row, this_rect);
                let previous = Rect::new(control.x, control.y, 40., 40.);
                let following = Rect::new(control.right() - 40., control.y, 40., 40.);
                let value = match &typed {
                    Some(contents) => format!("{contents}| fps · Enter"),
                    None => self.value_label(number),
                };
                let value = clip(painter, &value, control.w - 88., BODY);
                let middle = control.x + control.w * 0.5;
                painter.text_center(&value, middle, mid + 6., face(BODY), INK);
                arrows(painter, previous, following);
                painter.hit(identifier, Part::StepLeft, previous);
                painter.hit(identifier, Part::StepRight, following);
            }
        }
        self.mark(painter, identifier, this_rect);
    }

    fn slider(
        &mut self,
        painter: &mut Painter,
        identifier: u32,
        this_rect: Rect,
        number: usize,
        minimum: i64,
        maximum: i64,
    ) {
        let table_row = ROWS[number];
        let raw_value = table_row.value(&self.settings);
        let value = raw_value.parse::<i64>().unwrap_or(minimum);
        let piece = ((value - minimum) as f32 / (maximum - minimum).max(1) as f32).clamp(0., 1.);
        let mid = this_rect.y + this_rect.h * 0.5;
        let track = Rect::new(this_rect.x, mid - 3., 180., 6.);
        painter.rect(track, EDGE, 3.);
        painter.rect(Rect::new(track.x, track.y, track.w * piece, 6.), INK, 3.);
        let knob = Rect::new(track.x + track.w * piece - 8., mid - 8., 16., 16.);
        painter.rect(knob, INK, 8.);
        painter.hit(identifier, Part::SliderTrack, track);
        let contents = table_row.label(&raw_value);
        painter.text_right(
            &contents,
            this_rect.right() - 6.,
            mid + 6.,
            face(BODY),
            INK,
            true,
        );
    }

    fn text_field(
        &mut self,
        painter: &mut Painter,
        identifier: u32,
        this_rect: Rect,
        number: usize,
        typed: Option<String>,
    ) {
        painter.rect(this_rect, WELL, 6.);
        let edge = if typed.is_some() { INK } else { EDGE };
        painter.border(this_rect, edge, 1., 6., None);
        let displayed = match typed {
            Some(contents) => format!("{contents}|"),
            None => match ROWS[number].value(&self.settings) {
                empty if empty.is_empty() => "None".into(),
                value => value,
            },
        };
        line(
            painter,
            &displayed,
            this_rect.x + 12.,
            this_rect.y + 26.,
            this_rect.w - 24.,
            BODY,
            INK,
        );
        painter.hit(identifier, Part::Value, this_rect);
    }

    fn settings_aside(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let focus = match self.mode {
            InputMode::Pointer => self.hover.unwrap_or(self.focus),
            _ => self.focus,
        };
        let table_row = (ROW..TITLE)
            .contains(&focus)
            .then(|| ROWS.get((focus - ROW) as usize))
            .flatten();
        let text_w = ASIDE_W - 40.;
        let about = table_row.map_or("", |table_row| table_row.about);
        let about_h = if about.is_empty() {
            0.
        } else {
            painter.wrapped_height(about, text_w, face(BODY)) + 12.
        };
        let help_h = table_row.map_or(0., |table_row| {
            painter.wrapped_height(table_row.help, text_w, face(BODY))
        });
        let effective: Vec<String> = table_row.map_or(vec![], |table_row| {
            let guarded = Self::guard_for_row(table_row.key);
            frontier::pipeline_features(&self.pipeline)
                .into_iter()
                .filter(|(identifier, ..)| guarded.contains(identifier))
                .map(|(_, name, truth)| format!("{name} · {}", truth.effective))
                .collect()
        });
        let library = self.page == Page::Graphics;
        let stored = 74. + about_h + help_h + effective.len() as f32 * 26.;
        let h = (stored + if library { 64. } else { 16. }).max(240.);
        let area = Rect::new(x, y, ASIDE_W, h);
        panel(painter, area);
        match table_row {
            Some(table_row) => {
                line(
                    painter,
                    table_row.title,
                    area.x + 20.,
                    area.y + 36.,
                    text_w,
                    19.,
                    INK,
                );
                let mut top = area.y + 68.;
                if !about.is_empty() {
                    painter.wrap(about, area.x + 20., top, text_w, face(BODY), INK);
                    top += about_h;
                }
                painter.wrap(table_row.help, area.x + 20., top, text_w, face(BODY), MUTED);
                top += help_h + 8.;
                for status in &effective {
                    line(painter, status, area.x + 20., top, text_w, BODY, GOOD);
                    top += 26.;
                }
            }
            None => {
                let hint = "Point at a setting to see what it does.";
                painter.wrap(hint, area.x + 20., area.y + 36., text_w, face(BODY), MUTED);
            }
        }
        if library {
            let half = (text_w - 10.) * 0.5;
            let top = area.bottom() - 52.;
            if self.writable() {
                let location = Rect::new(area.x + 20., top, half, 36.);
                self.plain(painter, PRESET_IMPORT, location, "Import preset");
            }
            let location = Rect::new(area.right() - 20. - half, top, half, 36.);
            self.plain(painter, PRESET_EXPORT, location, "Export preset");
            if let Some(notice) = &self.preset_notice {
                let below = area.bottom() + 28.;
                painter.wrap(notice, area.x + 20., below, text_w, face(BODY), CAUTION);
            }
        }
        let below = area.bottom() + 16.;
        match self.page {
            Page::Experimental => self.large_pages_card(painter, x, below),
            Page::PreLaunch => self.updates_card(painter, x, below),
            _ => {}
        }
    }

    fn large_pages_card(&mut self, painter: &mut Painter, x: f32, y: f32) {
        use large_pages::LargePageStatus as Status;
        const NAME: &str = "2 MB Large Pages";
        let text_w = ASIDE_W - 40.;
        // States with nothing left to press.
        let settled = match (&self.large_pages, &self.large_pages_note) {
            (Status::Available, _) => Some("Active"),
            (_, Some(LargePageNotice::EnabledNeedsSignOut)) => {
                Some("Enabled — sign out or reboot Windows once to activate.")
            }
            (_, Some(LargePageNotice::GrantedRebootAndRunAsAdmin)) => Some(
                "Granted — sign out or reboot once, then launch as Administrator (or use a standard Windows user account for automatic 2 MB pages without UAC).",
            ),
            _ => None,
        };
        if let Some(contents) = settled {
            let h = 62. + painter.wrapped_height(contents, text_w, face(BODY));
            panel(painter, Rect::new(x, y, ASIDE_W, h));
            write(painter, NAME, x + 20., y + 34., 18., INK);
            painter.wrap(contents, x + 20., y + 62., text_w, face(BODY), GOOD);
            return;
        }
        let filtered = self.large_pages == Status::FilteredAdminToken;
        if !filtered && self.large_pages != Status::NeedsPrivilege {
            return;
        }
        let (heading, action, reason) = if filtered {
            (
                "2 MB Large Pages · Filtered Admin",
                "Grant 2 MB Large Pages (Admin)",
                "Optional CPU boost (~1–2% FPS, steadier 0.1% lows) from 2 MB memory pages. Windows 11 strips 'Lock pages in memory' from admin accounts unless the app runs as Administrator: grant once (one UAC prompt), reboot, then launch as Administrator — or use a standard user account.",
            )
        } else {
            (
                NAME,
                "Enable 2 MB Large Pages (Admin)",
                "Optional CPU boost (~1–2% FPS, steadier 0.1% lows): the game keeps its memory in 2 MB pages instead of 4 KB ones. One Windows admin prompt (UAC) grants 'Lock pages in memory'; sign out or reboot once to activate.",
            )
        };
        let outcome = match &self.large_pages_note {
            Some(LargePageNotice::Canceled) => {
                Some(("Canceled — no system changes made.".to_string(), CAUTION))
            }
            Some(LargePageNotice::Error(error)) => Some((error.clone(), FAULT)),
            _ => None,
        };
        let why_h = painter.wrapped_height(reason, text_w, face(BODY));
        let extra = if outcome.is_some() { 30. } else { 0. };
        let area = Rect::new(x, y, ASIDE_W, 122. + why_h + extra);
        panel(painter, area);
        let ink = if filtered { CAUTION } else { INK };
        line(
            painter,
            heading,
            area.x + 20.,
            area.y + 34.,
            text_w,
            18.,
            ink,
        );
        let location = Rect::new(area.x + 20., area.y + 50., text_w, 38.);
        self.plain(painter, LARGE_PAGES, location, action);
        painter.wrap(
            reason,
            area.x + 20.,
            area.y + 114.,
            text_w,
            face(BODY),
            MUTED,
        );
        if let Some((contents, ink)) = outcome {
            line(
                painter,
                &contents,
                area.x + 20.,
                area.bottom() - 16.,
                text_w,
                BODY,
                ink,
            );
        }
    }

    fn updates_card(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let offer = self.update.clone();
        let rollback = self.rollback.clone();
        let h = 160.
            + if offer.is_some() { 84. } else { 0. }
            + if rollback.is_some() { 44. } else { 0. };
        let area = Rect::new(x, y, ASIDE_W, h);
        let (left, w) = (area.x + 20., area.w - 40.);
        panel(painter, area);
        write(painter, "Launcher Updates", left, area.y + 34., 19., INK);
        let installed = format!(
            "Installed {} · Channel: {}",
            updater::format_display_version(&self.version),
            updater::UpdateChannel::parse(&self.cfg.updates.channel).label()
        );
        line(painter, &installed, left, area.y + 62., w, BODY, MUTED);
        let status = self.update_status_line();
        line(painter, &status, left, area.y + 90., w, BODY, INK);
        let mut top = area.y + 106.;
        self.update_check_button(painter, Rect::new(left, top, w, 36.));
        top += 44.;
        if let Some(offer) = offer {
            let (identifier, contents) = if offer.has_download() {
                (UPDATE_APPLY, "Update & Restart")
            } else {
                (UPDATE_OPEN, "Release Notes")
            };
            self.choice(
                painter,
                identifier,
                Rect::new(left, top, w, 36.),
                contents,
                true,
            );
            top += 44.;
            let skip = Rect::new(left, top, w, 32.);
            self.plain(painter, UPDATE_SKIP, skip, "Skip this version");
            top += 40.;
        }
        if let Some(rollback) = rollback {
            let contents = if rollback.from_version.is_empty() {
                "Roll back previous update".to_string()
            } else {
                let origin = updater::format_display_version(&rollback.from_version);
                format!("Roll back to {origin}")
            };
            self.plain(
                painter,
                UPDATE_ROLLBACK,
                Rect::new(left, top, w, 34.),
                &contents,
            );
        }
    }

    pub(crate) fn update_check_button(&mut self, painter: &mut Painter, area: Rect) {
        let contents = if self.update_job.is_some() {
            "Checking…"
        } else {
            "Check for Updates"
        };
        self.plain(painter, UPDATE_CHECK, area, contents);
    }

    /// Frame-generation unlocker: install, locate or remove its DLL.
    pub(crate) fn mfg_controls(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let usable = self.writable() && !self.busy();
        let when = |identifier: u32| if usable { identifier } else { 0 };
        let located: Vec<String> = mfg_unlocker::installed_mfg_unlockers(&self.root)
            .map(|name| format!("bin\\mfg\\{name}"))
            .collect();
        let locate_x = if located.is_empty() {
            let area = Rect::new(x, y + 5., 290., 42.);
            let identifier = when(MFG_DOWNLOAD);
            self.choice(
                painter,
                identifier,
                area,
                mfg_unlocker::DOWNLOAD_LABEL,
                usable,
            );
            x + 302.
        } else {
            let status = format!("Installed: {}", located.join(", "));
            line(painter, &status, x + 4., y + 32., 310., BODY, MUTED);
            let area = Rect::new(x + MAIN_W - 120., y + 5., 120., 42.);
            self.plain(painter, when(MFG_REMOVE), area, "Remove");
            x + 326.
        };
        let area = Rect::new(locate_x, y + 5., 190., 42.);
        self.plain(painter, when(MFG_INSTALL), area, "Locate DLL / ZIP...");
    }
}
