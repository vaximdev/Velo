//! Pages opened from Tools that manage files: shader cache, saves, snapshots.

use crate::gui::{skin::*, *};

const ENTRY_BUTTON: f32 = 130.;

impl AppState {
    /// A panel row with one action at its right end.
    fn file_row(
        &mut self,
        painter: &mut Painter,
        area: Rect,
        identifier: u32,
        action: &str,
    ) -> f32 {
        panel(painter, area);
        let h = area.h - 14.;
        let location = Rect::new(
            area.right() - ENTRY_BUTTON - 8.,
            area.y + 7.,
            ENTRY_BUTTON,
            h,
        );
        self.plain(painter, identifier, location, action);
        location.x - area.x - 34.
    }

    pub(crate) fn shader_cache(&mut self, painter: &mut Painter, x: f32, y: f32) {
        self.title(painter, x, y, "Shader cache", true);
        let left = x + LEFT;
        let portable = self.is_portable_cache();
        let place = if portable {
            "Portable folder (beside launcher)"
        } else if self.cfg.meta.cache_dir.trim().is_empty() {
            "Default folder"
        } else {
            "Custom folder"
        };
        let size = match self.cache_bytes {
            0 => "Empty (0 B)".to_string(),
            raw_bytes => legacy_cache::readable(raw_bytes),
        };
        let area = Rect::new(left, y + TOP + 8., WIDTH, 92.);
        panel(painter, area);
        write(
            painter,
            &format!("{place} · {size}"),
            area.x + 20.,
            area.y + 34.,
            BODY,
            MUTED,
        );
        let folder = self.cache_dir().display().to_string();
        line(
            painter,
            &folder,
            area.x + 20.,
            area.y + 66.,
            area.w - 40.,
            18.,
            INK,
        );

        let use_portable = if portable {
            "Portable folder ✓"
        } else {
            "Use portable folder"
        };
        let w = (WIDTH - 24.) / 3.;
        let top = area.bottom() + 20.;
        for (index, (identifier, contents, enabled)) in [
            (CACHE_PICK, "Choose folder…", false),
            (CACHE_PORTABLE, use_portable, portable),
            (CACHE_RESET, "Reset to default", false),
            (CACHE_OPEN, "Open folder", false),
            (CACHE_CLEAR, "Clear cache", false),
        ]
        .into_iter()
        .enumerate()
        {
            let (column, table_row) = ((index % 3) as f32, (index / 3) as f32);
            let location = Rect::new(left + column * (w + 12.), top + table_row * 58., w, 46.);
            self.choice(painter, identifier, location, contents, enabled);
        }
        let below = painter.wrap(
            "Portable mode moves your shader cache beside the launcher (cache-v07) so your install stays self-contained. Clearing the cache makes the next launch compile shaders again.",
            left,
            top + 146.,
            WIDTH,
            face(BODY),
            MUTED,
        );
        let location = Rect::new(left, below + 14., 560., 48.);
        if let Some(contents) = self.cleanup.label(false) {
            let armed = self.cleanup.armed();
            let identifier = if armed { CONFIRM_CLEAN } else { CLEAN };
            self.choice(painter, identifier, location, &contents, armed);
        } else if let Some(previous) = self.old_cache() {
            let contents = format!("Delete old shader cache · {}", leaf_name(&previous));
            self.plain(painter, OLD_CACHE, location, &contents);
        }
    }

    pub(crate) fn save_manager(&mut self, painter: &mut Painter, x: f32, y: f32) {
        self.title(painter, x, y, "Save manager", true);
        let left = x + LEFT;
        let import = Rect::new(x + RIGHT - 210., y + 30., 210., 40.);
        let backup = Rect::new(import.x - 160., import.y, 150., 40.);
        write(
            painter,
            "Found save folders",
            left,
            y + TOP + 24.,
            18.,
            MUTED,
        );
        let mut top = y + TOP + 40.;
        let sources = self.save_sources.clone();
        if sources.is_empty() {
            let contents = "No other saves found. Use Import from folder…";
            write(painter, contents, left, top + 26., BODY, INK);
            top += 60.;
        }
        for (index, source) in sources.iter().take(4).enumerate() {
            let area = Rect::new(left, top, WIDTH, 54.);
            let space_left = self.file_row(painter, area, SAVE_SOURCE + index as u32, "Import");
            let contents = format!(
                "{} · {} saves · {}",
                source.label,
                source.slot_count,
                legacy_cache::readable(source.total_bytes)
            );
            line(
                painter,
                &contents,
                area.x + 18.,
                area.y + 33.,
                space_left,
                BODY,
                INK,
            );
            top += 62.;
        }
        write(painter, "Backups", left, top + 28., 18., MUTED);
        top += 44.;
        let backups = self.backups.clone();
        if backups.is_empty() {
            write(painter, "No backups yet", left, top + 26., BODY, INK);
        }
        for (index, folder) in backups.iter().take(4).enumerate() {
            let area = Rect::new(left, top, WIDTH, 50.);
            let space_left = self.file_row(painter, area, BACKUP + index as u32, "Restore");
            line(
                painter,
                &leaf_name(folder),
                area.x + 18.,
                area.y + 31.,
                space_left,
                BODY,
                INK,
            );
            top += 58.;
        }
        self.plain(painter, SAVE_BACKUP, backup, "Back up now");
        self.plain(painter, SAVE_PICK, import, "Import from folder…");
    }

    pub(crate) fn snapshot_list(&mut self, painter: &mut Painter, x: f32, y: f32) {
        self.title(painter, x, y, "Snapshots", true);
        let left = x + LEFT;
        let origin = self.offset;
        let displayed: Vec<_> = self
            .snapshots
            .iter()
            .skip(origin)
            .take(PAGE_SIZE)
            .cloned()
            .collect();
        if displayed.is_empty() {
            write(
                painter,
                "No saved settings yet",
                left,
                y + TOP + 34.,
                18.,
                MUTED,
            );
        }
        for (index, snapshot) in displayed.iter().enumerate() {
            let area = Rect::new(left, y + TOP + 8. + index as f32 * 76., WIDTH, 66.);
            let space_left = self.file_row(painter, area, RESTORE + index as u32, "Restore");
            let pin = if snapshot.pinned { "★ " } else { "" };
            let when = format!("{pin}{}", snapshot.display_time);
            line(
                painter,
                &when,
                area.x + 18.,
                area.y + 28.,
                space_left,
                BODY,
                MUTED,
            );
            let subject = match snapshot.summary.as_str() {
                "" => "Settings saved",
                contents => contents,
            };
            line(
                painter,
                subject,
                area.x + 18.,
                area.y + 53.,
                space_left,
                BODY,
                INK,
            );
        }
        let foot = y + TOP + 8. + PAGE_SIZE as f32 * 76.;
        if origin > 0 {
            self.plain(painter, PREV, Rect::new(left, foot, 150., 42.), "Newer");
        }
        if origin + PAGE_SIZE < self.snapshots.len() {
            let area = Rect::new(x + RIGHT - 150., foot, 150., 42.);
            self.plain(painter, MORE, area, "Older");
        }
    }
}
