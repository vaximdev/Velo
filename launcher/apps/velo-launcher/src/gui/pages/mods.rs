//! Mods: the VISE loader, installed files, conflicts and quick folder links.

use crate::gui::{
    skin::*,
    widgets::{SWITCH_W, Tone},
    *,
};
use std::mem;
use velo_launcher::mods::{ConflictKind, ConflictSeverity, ModConflict, ModKind, ViseStatus};

const LOADER_H: f32 = 148.;
const LIST_TOP: f32 = 336.;
const LIST_VIEW: f32 = BOTTOM - LIST_TOP;
const ENTRY_H: f32 = 64.;
const ENTRY_STRIDE: f32 = 70.;
const LINKS_H: f32 = 108.;
/// Part of an entry that selects it; the rest holds its own controls.
const SELECT_W: f32 = MAIN_W - 242.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ModFilter {
    #[default]
    All,
    Scripts,
    Plugins,
    Stream,
    Visuals,
    Dlls,
}

impl ModFilter {
    pub const ALL: [ModFilter; 6] = [
        Self::All,
        Self::Scripts,
        Self::Plugins,
        Self::Stream,
        Self::Visuals,
        Self::Dlls,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Scripts => "Scripts",
            Self::Plugins => "Plugins",
            Self::Stream => "Stream",
            Self::Visuals => "Visuals",
            Self::Dlls => "DLLs",
        }
    }

    pub fn matches(self, category: ModKind) -> bool {
        let group = match category {
            ModKind::LuauScript => Self::Scripts,
            ModKind::AsiPlugin | ModKind::Trainer => Self::Plugins,
            ModKind::StreamAsset => Self::Stream,
            ModKind::VisualAddon => Self::Visuals,
            ModKind::NativeDll | ModKind::ProxyDll => Self::Dlls,
        };
        self == Self::All || self == group
    }
}

impl AppState {
    pub(crate) fn filtered_mod_indices(&self) -> Vec<usize> {
        let mods = self.mod_inv.mods.iter().enumerate();
        mods.filter(|(_, m)| self.mod_filter.matches(m.kind))
            .map(|(i, _)| i)
            .collect()
    }

    pub(crate) fn mod_delete_armed_for(&self, contents: &str) -> bool {
        match &self.mod_delete_arm {
            Some((armed, until)) => armed == contents && Instant::now() < *until,
            None => false,
        }
    }

    pub(crate) fn mods_page(&mut self, painter: &mut Painter, x: f32, y: f32) {
        self.title(painter, x, y, "Mods", false);
        let (left, aside) = (x + LEFT, x + ASIDE_X);
        self.mod_actions(painter, x, y);
        self.loader_card(painter, Rect::new(left, y + TOP, MAIN_W, LOADER_H));
        self.mod_filters(painter, left, y + TOP + LOADER_H + 54.);
        self.mod_list(painter, left, y + LIST_TOP);
        self.safety_card(painter, Rect::new(aside, y + TOP, ASIDE_W, LOADER_H));
        let links = Rect::new(aside, y + BOTTOM - LINKS_H, ASIDE_W, LINKS_H);
        let top = y + TOP + LOADER_H + 12.;
        let below = self.conflict_cards(painter, aside, top, links.y - 12.);
        self.mod_inspector(
            painter,
            Rect::new(aside, below, ASIDE_W, links.y - 12. - below),
        );
        self.folder_links(painter, links);
        let hint = match self.mode {
            InputMode::Gamepad => "A Toggle  ·  X Remove  ·  Y Add Mod  ·  LB/RB Tabs  ·  B Home",
            InputMode::Keyboard => "Enter/Space Toggle  ·  Arrows Navigate  ·  Esc Home",
            InputMode::Pointer => {
                "Drag & drop .zip, .luau, .asi, .dll, .addon64, or stream files anywhere"
            }
        };
        line(painter, hint, left, y + 772., WIDTH, BODY, MUTED);
    }

    fn mod_actions(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let add = Rect::new(x + RIGHT - 140., y + 32., 140., 40.);
        let open = Rect::new(add.x - 190., add.y, 180., 40.);
        self.plain(painter, MOD_OPEN_ROOT, open, "Open Mods Folder");
        self.button(painter, MOD_ADD, add, "+ Add Mod…", Tone::Lead);
    }

    /// Version of VISE that is newer than the installed one, if any.
    fn vise_upgrade(&self) -> Option<String> {
        let installed = self.mod_inv.vise.version()?;
        let latest = &self.vise_latest.as_ref()?.version;
        (latest != installed).then(|| latest.clone())
    }

    fn loader_card(&mut self, painter: &mut Painter, area: Rect) {
        panel(painter, area);
        write(
            painter,
            "VISE Mod Loader & Trainer",
            area.x + 18.,
            area.y + 32.,
            19.,
            INK,
        );
        let upgrade = self.vise_upgrade();
        let desired = self
            .mod_inv
            .conflicts
            .iter()
            .any(|conflict| conflict.kind == ConflictKind::NeedsVise);
        let (current_state, state_ink, note, note_ink) = match &self.mod_inv.vise {
            ViseStatus::NotInstalled if desired => (
                "Not Installed".to_string(),
                CAUTION,
                "Installed scripts or plugins need VISE — click Install VISE below.".to_string(),
                CAUTION,
            ),
            ViseStatus::NotInstalled => (
                "Not Installed".to_string(),
                MUTED,
                "Loads .luau scripts, .asi plugins (ViceHook / SHVI), and VFS stream overrides."
                    .to_string(),
                MUTED,
            ),
            ViseStatus::Active { version } => {
                let (note, ink) = match &upgrade {
                    Some(this_upgrade) => (
                        format!(
                            "Update available: v{this_upgrade} · Press F4 or Insert in-game for trainer"
                        ),
                        INK,
                    ),
                    None => (
                        "Loads bin\\scripts, bin\\plugins, and bin\\mods\\stream · F4 for trainer"
                            .to_string(),
                        MUTED,
                    ),
                };
                (format!("Active v{version}"), GOOD, note, ink)
            }
            ViseStatus::Paused { version } => (
                format!("Paused v{version}"),
                MUTED,
                "VISE paused (xinput1_4.dll.off) — scripts and plugins will not load.".to_string(),
                CAUTION,
            ),
            ViseStatus::ForeignProxy => (
                "Foreign Proxy".to_string(),
                FAULT,
                "Another bin\\xinput1_4.dll is present — Install VISE backs it up safely."
                    .to_string(),
                FAULT,
            ),
        };
        tag(
            painter,
            &current_state,
            area.right() - 16.,
            area.y + 12.,
            state_ink,
        );
        line(
            painter,
            &note,
            area.x + 18.,
            area.y + 58.,
            area.w - 36.,
            BODY,
            note_ink,
        );

        let absent = matches!(
            self.mod_inv.vise,
            ViseStatus::NotInstalled | ViseStatus::ForeignProxy
        );
        let mut left = area.x + 18.;
        let mut place = |w: f32| {
            let location = Rect::new(left, area.y + 68., w, 34.);
            left += w + 10.;
            location
        };
        if absent {
            self.choice(painter, MOD_VISE_INSTALL, place(160.), "Install VISE", true);
            self.plain(painter, MOD_VISE_ZIP, place(140.), "Import ZIP…");
            return;
        }
        let contents = match &upgrade {
            Some(this_upgrade) => format!("Update v{this_upgrade}"),
            None => "Update / Check".to_string(),
        };
        self.choice(
            painter,
            MOD_VISE_INSTALL,
            place(160.),
            &contents,
            upgrade.is_some(),
        );
        if let Some(previous) = self.mod_inv.vise_rollback_version.clone() {
            let contents = format!("Rollback v{previous}");
            let w = (painter.measure(&contents, face(BODY), false) + 28.).clamp(138., 190.);
            self.plain(painter, MOD_VISE_ROLLBACK, place(w), &contents);
        }
        self.plain(painter, MOD_VISE_ZIP, place(140.), "Import ZIP…");

        let master = Rect::new(area.x + 18., area.y + 109., 228., 32.);
        let enabled = self.mod_inv.vise_active();
        self.switch_row(painter, MOD_VISE_MASTER, master, "VISE Loader", enabled);
        if let Some(enabled) = self.mod_inv.vise_menu_enabled {
            let menu = Rect::new(master.right() + 12., master.y, 270., 32.);
            self.switch_row(painter, MOD_VISE_MENU, menu, "Trainer Menu (F4)", enabled);
        }
    }

    fn mod_filters(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let w = (MAIN_W - 8. * (ModFilter::ALL.len() as f32 - 1.)) / ModFilter::ALL.len() as f32;
        for (index, filter) in ModFilter::ALL.into_iter().enumerate() {
            let area = Rect::new(x + index as f32 * (w + 8.), y - 38., w, 34.);
            let enabled = self.mod_filter == filter;
            self.choice(
                painter,
                MOD_FILTER_BASE + index as u32,
                area,
                filter.label(),
                enabled,
            );
        }
        let displayed = self.filtered_mod_indices().len();
        let contents = match displayed {
            1 => "1 file".to_string(),
            this_displayed => format!("{this_displayed} files"),
        };
        write(painter, &contents, x, y + 24., BODY, MUTED);
        let hint = "Drop ZIP, scripts, plugins, or DLLs anywhere";
        line_right(painter, hint, x + MAIN_W, y + 24., 460., MUTED);
    }

    fn mod_list(&mut self, painter: &mut Painter, x: f32, y: f32) {
        let displayed = self.filtered_mod_indices();
        self.scroll_max = (displayed.len() as f32 * ENTRY_STRIDE - LIST_VIEW).max(0.);
        if mem::take(&mut self.reveal) && (MOD_ITEM_BASE..MOD_CONFLICT_FIX).contains(&self.focus) {
            let desired = ((self.focus - MOD_ITEM_BASE) / 4) as usize;
            if let Some(location) = displayed
                .iter()
                .position(|&this_displayed| this_displayed == desired)
            {
                self.scroll_to(location as f32 * ENTRY_STRIDE, ENTRY_STRIDE, LIST_VIEW);
            }
        }
        let displacement = self.settle_scroll();
        painter.push_clip(Rect::new(x - 8., y, MAIN_W + 16., LIST_VIEW));
        if displayed.is_empty() {
            let contents = if self.mod_inv.mods.is_empty() {
                "No mods installed yet. Click + Add Mod… or drop files anywhere on this window."
            } else {
                "No mods match this filter."
            };
            painter.wrap(contents, x, y + 30., MAIN_W, face(BODY), INK);
        }
        for (index, &i) in displayed.iter().take(200).enumerate() {
            let top = y + index as f32 * ENTRY_STRIDE - displacement;
            if top + ENTRY_H >= y && top <= y + LIST_VIEW {
                self.mod_entry(painter, Rect::new(x, top, MAIN_W, ENTRY_H), i);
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

    fn mod_entry(&mut self, painter: &mut Painter, this_rect: Rect, number: usize) {
        let Some(record) = self.mod_inv.mods.get(number).cloned() else {
            return;
        };
        let identifier = MOD_ITEM_BASE + number as u32 * 4;
        let [flip, reveal, delete] = [identifier + 1, identifier + 2, identifier + 3];
        let chosen = self.mod_selected == number;
        let hot = (identifier..=delete).any(|piece| self.highlighted(piece));
        painter.rect(
            this_rect,
            if chosen || hot { LIFTED } else { SURFACE },
            CORNER,
        );
        if chosen {
            painter.rect(
                Rect::new(this_rect.x, this_rect.y + 8., 4., this_rect.h - 16.),
                INK,
                2.,
            );
        }
        let fade = if record.enabled { 1. } else { 0.52 };
        let kind_w = tag(
            painter,
            record.kind.pill(),
            this_rect.x + SELECT_W - 6.,
            this_rect.y + 8.,
            MUTED,
        );
        let space_left = SELECT_W - kind_w - 34.;
        line(
            painter,
            &record.name,
            this_rect.x + 18.,
            this_rect.y + 27.,
            space_left,
            17.,
            INK.alpha(fade),
        );
        let warning = match (record.dual_copy, record.shadowed_by.is_some()) {
            (true, _) => " · Dual Copy",
            (false, true) => " · Shadowed",
            _ => "",
        };
        let about = format!("{}{warning} · {}", record.display_dir, record.description);
        let space_left = SELECT_W - 24.;
        line(
            painter,
            &about,
            this_rect.x + 18.,
            this_rect.y + 52.,
            space_left,
            BODY,
            MUTED.alpha(fade),
        );
        self.target(
            painter,
            identifier,
            Part::Row,
            Rect::new(this_rect.x, this_rect.y, SELECT_W, this_rect.h),
        );

        let location = Rect::new(this_rect.x + SELECT_W + 8., this_rect.y + 15., 82., 34.);
        self.plain(painter, reveal, location, "Reveal");
        if !record.protected {
            let armed = self.mod_delete_armed_for(&record.id);
            let location = Rect::new(location.right() + 6., location.y, 72., 34.);
            self.choice(
                painter,
                delete,
                location,
                if armed { "Sure?" } else { "Del" },
                armed,
            );
        }
        let hit = Rect::new(
            this_rect.right() - SWITCH_W - 20.,
            this_rect.y + 12.,
            SWITCH_W + 14.,
            40.,
        );
        self.switch(painter, flip, hit.x + 7., this_rect.y + 19., record.enabled);
        self.target(painter, flip, Part::Toggle, hit);
    }

    fn safety_card(&mut self, painter: &mut Painter, area: Rect) {
        panel(painter, area);
        let clean = self.cfg.mods.clean_launch;
        let table_row = Rect::new(area.x + 14., area.y + 14., area.w - 28., 46.);
        let ink = if clean { CAUTION } else { INK };
        self.switch_row_tinted(
            painter,
            MOD_CLEAN_LAUNCH,
            table_row,
            "Clean Session (No Mods)",
            clean,
            ink,
        );
        let note = if clean {
            "Bypassing VISE, mods\\, and bin\\ proxies on launch."
        } else {
            "Turn on to launch without any mods for troubleshooting."
        };
        painter.wrap(
            note,
            area.x + 18.,
            area.y + 84.,
            area.w - 36.,
            face(BODY),
            MUTED,
        );
        let conflicts = self.mod_inv.conflicts.len();
        let contents = format!("{} active", self.mod_inv.active_count());
        write(
            painter,
            &contents,
            area.x + 18.,
            area.bottom() - 14.,
            BODY,
            INK,
        );
        let (contents, ink) = match conflicts {
            0 => ("No conflicts".to_string(), GOOD),
            1 => ("1 conflict".to_string(), CAUTION),
            this_conflicts => (format!("{this_conflicts} conflicts"), CAUTION),
        };
        line_right(
            painter,
            &contents,
            area.right() - 18.,
            area.bottom() - 14.,
            180.,
            ink,
        );
    }

    /// Up to two problems with their one-click fix; returns where they end.
    fn conflict_cards(&mut self, painter: &mut Painter, x: f32, y: f32, limit: f32) -> f32 {
        let located: Vec<ModConflict> = self.mod_inv.conflicts.iter().take(2).cloned().collect();
        let mut top = y;
        for (index, conflict) in located.iter().enumerate() {
            let fix = conflict.fix.as_ref().and(conflict.fix_label.as_deref());
            let h = if fix.is_some() { 122. } else { 80. };
            if top + h > limit {
                break;
            }
            let ink = match conflict.severity {
                ConflictSeverity::Error => FAULT,
                ConflictSeverity::Warning => CAUTION,
                ConflictSeverity::Info => MUTED,
            };
            let this_rect = Rect::new(x, top, ASIDE_W, h);
            panel(painter, this_rect);
            painter.rect(
                Rect::new(this_rect.x, this_rect.y, 4., this_rect.h),
                ink,
                2.,
            );
            line(
                painter,
                &conflict.title,
                this_rect.x + 18.,
                this_rect.y + 29.,
                this_rect.w - 34.,
                BODY,
                ink,
            );
            line(
                painter,
                &conflict.detail,
                this_rect.x + 18.,
                this_rect.y + 56.,
                this_rect.w - 34.,
                BODY,
                MUTED,
            );
            if let Some(contents) = fix {
                let location =
                    Rect::new(this_rect.x + 18., this_rect.y + 74., this_rect.w - 34., 34.);
                self.plain(painter, MOD_CONFLICT_FIX + index as u32, location, contents);
            }
            top += h + 10.;
        }
        top
    }

    fn mod_inspector(&mut self, painter: &mut Painter, area: Rect) {
        if area.h < 110. {
            return;
        }
        panel(painter, area);
        let (left, w) = (area.x + 18., area.w - 36.);
        let Some(record) = self.mod_inv.mods.get(self.mod_selected).cloned() else {
            write(painter, "Nothing selected", left, area.y + 34., 18., INK);
            painter.wrap(
                "Select a mod to see its folder, size, loader and tips.",
                left,
                area.y + 62.,
                w,
                face(BODY),
                MUTED,
            );
            return;
        };
        let current_state = if record.enabled {
            "Enabled"
        } else {
            "Disabled"
        };
        let size = legacy_cache::readable(record.size_bytes);
        let known_facts = format!("{} · {current_state} · {size}", record.kind.pill());
        let folder = format!("Folder: {}  ({})", record.display_dir, record.loader);
        line(painter, &record.name, left, area.y + 34., w, 18., INK);
        line(
            painter,
            &known_facts,
            left,
            area.y + 60.,
            w,
            BODY,
            if record.enabled { GOOD } else { MUTED },
        );
        line(painter, &folder, left, area.y + 86., w, BODY, MUTED);
        let about_h = painter.wrapped_height(&record.description, w, face(BODY));
        if area.h >= 110. + about_h {
            painter.wrap(&record.description, left, area.y + 116., w, face(BODY), INK);
        }
        if let Some(digest) = &record.sha256_prefix
            && area.h >= 146. + about_h
        {
            let contents = format!("SHA-256: {digest}…");
            line(
                painter,
                &contents,
                left,
                area.bottom() - 18.,
                w,
                BODY,
                MUTED,
            );
        }
    }

    fn folder_links(&mut self, painter: &mut Painter, area: Rect) {
        write(painter, "Open folder", area.x, area.y + 18., BODY, MUTED);
        let w = (area.w - 10.) * 0.5;
        for (index, (identifier, name)) in [
            (MOD_DIR_SCRIPTS, "bin\\scripts"),
            (MOD_DIR_PLUGINS, "bin\\plugins"),
            (MOD_DIR_STREAM, "bin\\mods\\stream"),
            (MOD_DIR_ROOT, "mods"),
        ]
        .into_iter()
        .enumerate()
        {
            let (column, table_row) = ((index % 2) as f32, (index / 2) as f32);
            let location = Rect::new(
                area.x + column * (w + 10.),
                area.y + 30. + table_row * 40.,
                w,
                34.,
            );
            self.plain(painter, identifier, location, name);
        }
    }
}
