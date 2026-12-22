use crate::settings::When;
use crate::settings::{IdSet, SettingId, Settings};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PendingSet(IdSet);

impl PendingSet {
    pub fn contains(self, setting_id: SettingId) -> bool {
        self.0.contains(setting_id)
    }

    pub fn count(self) -> u32 {
        self.0.len()
    }

    pub fn is_empty(self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(self) -> impl Iterator<Item = SettingId> {
        self.0.iter()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestartTracker {
    applied: Settings,
    later: Option<u64>,
}

impl RestartTracker {
    pub fn new(boot: Settings) -> Self {
        Self {
            applied: boot,
            later: None,
        }
    }

    pub fn applied(&self) -> &Settings {
        &self.applied
    }

    pub fn mark_applied(&mut self, setting_id: SettingId, value: u16) {
        self.applied.set(setting_id, value);
    }

    /// Takes `id` as applied the way `current` holds it, a choice the sheet cannot show included.
    pub fn adopt(&mut self, setting_id: SettingId, current: &Settings) {
        self.applied = match current.known(setting_id) {
            Some(v) => self.applied.with(setting_id, v),
            None => self.applied.with_unknown(setting_id),
        };
    }

    /// Bundle diagnostics report the running choices. A native live edit may be newer than
    /// the last F10 snapshot, while a saved restart-only edit has not reached the renderer.
    pub fn running(&self, retained: Settings, when: impl Fn(SettingId) -> When) -> Settings {
        SettingId::ALL
            .into_iter()
            .fold(retained, |settings, identifier| {
                if when(identifier) == When::Start {
                    match self.applied.known(identifier) {
                        Some(v) => settings.with(identifier, v),
                        None => settings.with_unknown(identifier),
                    }
                } else {
                    settings
                }
            })
    }

    pub fn pending(&self, current: &Settings) -> PendingSet {
        PendingSet(
            SettingId::ALL
                .into_iter()
                .filter(|&everything| current.known(everything) != self.applied.known(everything))
                .collect(),
        )
    }

    fn signature(waiting: PendingSet, current: &Settings) -> u64 {
        let mut fold_result = waiting
            .0
            .words()
            .iter()
            .fold(0xcbf2_9ce4_8422_2325u64, |h, &w| {
                (h ^ w).wrapping_mul(0x0100_0000_01b3)
            });
        for identifier in waiting.iter() {
            fold_result = (fold_result
                ^ ((identifier.index() as u64) << 8 | current.get(identifier) as u64))
                .wrapping_mul(0x0100_0000_01b3);
        }
        fold_result
    }

    pub fn later(&mut self, waiting: PendingSet, current: &Settings) {
        self.later = Some(Self::signature(waiting, current));
    }

    pub fn banner_visible(&self, waiting: PendingSet, current: &Settings) -> bool {
        !waiting.is_empty() && self.later != Some(Self::signature(waiting, current))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::value;

    #[test]
    fn bundle_reports_running_start_values_and_live_external_edits() {
        let boot = Settings::defaults();
        let tracker = RestartTracker::new(boot);
        let retained = boot
            .with(SettingId::Hdr, value::ON)
            .with(SettingId::Vsync, value::ON);
        let runtime = tracker.running(retained, |identifier| identifier.spec().when);
        assert_eq!(runtime.known(SettingId::Hdr), Some(value::OFF));
        assert_eq!(runtime.known(SettingId::Vsync), Some(value::ON));
    }

    #[test]
    fn a_change_put_back_to_the_running_value_is_no_longer_pending() {
        let boot = Settings::defaults();
        let restart_tracker = RestartTracker::new(boot);
        let mut current_time = boot;
        current_time.set(SettingId::RtQuality, value::RT_AUTO);
        let pending_result = restart_tracker.pending(&current_time);
        assert_eq!(pending_result.count(), 1);
        assert!(pending_result.contains(SettingId::RtQuality));
        current_time.set(SettingId::RtQuality, boot.get(SettingId::RtQuality));
        assert!(restart_tracker.pending(&current_time).is_empty());
    }

    #[test]
    fn confirmed_live_applies_never_ask_for_a_restart() {
        let boot = Settings::defaults();
        let mut restart_tracker = RestartTracker::new(boot);
        let current_time = boot
            .with(SettingId::Sharpening, 4)
            .with(SettingId::Upscaler, 2);
        restart_tracker.mark_applied(SettingId::Sharpening, 4);
        restart_tracker.mark_applied(SettingId::Upscaler, 2);
        assert!(restart_tracker.pending(&current_time).is_empty());
    }

    #[test]
    fn returning_to_the_boot_value_after_a_live_apply_is_pending_when_it_cannot_apply_live() {
        let boot = Settings::defaults().with(SettingId::Sharpening, 1);
        let mut restart_tracker = RestartTracker::new(boot);
        restart_tracker.mark_applied(SettingId::Sharpening, 2);
        assert_eq!(restart_tracker.applied().get(SettingId::Sharpening), 2);
        let back = boot.with(SettingId::Sharpening, 1);
        assert_eq!(restart_tracker.pending(&back).count(), 1);
        assert!(
            restart_tracker
                .pending(&back)
                .contains(SettingId::Sharpening)
        );
    }

    #[test]
    fn later_is_remembered_per_value_set() {
        let boot = Settings::defaults();
        let mut restart_tracker = RestartTracker::new(boot);
        let with_result = boot.with(SettingId::RtQuality, value::RT_AUTO);
        let pa = restart_tracker.pending(&with_result);
        assert!(restart_tracker.banner_visible(pa, &with_result));
        restart_tracker.later(pa, &with_result);
        assert!(!restart_tracker.banner_visible(pa, &with_result));
        let result = with_result.with(SettingId::StreamlineFg, value::FG_BACKEND_STREAMLINE);
        let pb = restart_tracker.pending(&result);
        assert_eq!(pb.count(), 2);
        assert!(restart_tracker.banner_visible(pb, &result));
        let outcome = boot.with(SettingId::RtQuality, 1);
        assert!(restart_tracker.banner_visible(restart_tracker.pending(&outcome), &outcome));
    }
}
