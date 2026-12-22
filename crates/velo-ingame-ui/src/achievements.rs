use crate::line::Line;

/// Maximum number of achievement rows carried in a zero-allocation UI snapshot.
pub const MAX_ACHIEVEMENTS: usize = 64;
/// Default hold time (seconds) for an achievement toast before sliding/fading out.
pub const ACHIEVEMENT_TOAST_HOLD_S: f64 = 4.5;
/// Slide/fade transition window (seconds) used when stepping between queued notices.
pub const ACHIEVEMENT_TOAST_FADE_S: f64 = 0.35;
/// Capacity of the in-shell FIFO achievement toast ring buffer.
pub const ACHIEVEMENT_TOAST_QUEUE_CAP: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AchievementTier {
    #[default]
    Bronze,
    Silver,
    Gold,
    Mythic,
}

impl AchievementTier {
    pub const fn is_rare(self) -> bool {
        matches!(self, Self::Gold | Self::Mythic)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Bronze => "Bronze",
            Self::Silver => "Silver",
            Self::Gold => "Gold",
            Self::Mythic => "Mythic",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AchievementToastsMode {
    #[default]
    Auto,
    On,
    Off,
}

impl AchievementToastsMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::On => "On",
            Self::Off => "Off",
        }
    }

    pub const fn as_toml_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }

    pub const fn step(self, delta: i32) -> Self {
        const ALL: [AchievementToastsMode; 3] = [
            AchievementToastsMode::Auto,
            AchievementToastsMode::On,
            AchievementToastsMode::Off,
        ];
        let index = match self {
            Self::Auto => 0,
            Self::On => 1,
            Self::Off => 2,
        };
        ALL[(index + delta).rem_euclid(3) as usize]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AchievementToastPosition {
    #[default]
    TopCenter,
    BottomCenter,
    TopRight,
    BottomRight,
}

impl AchievementToastPosition {
    pub const fn label(self) -> &'static str {
        match self {
            Self::TopCenter => "Top Center",
            Self::BottomCenter => "Bottom Center",
            Self::TopRight => "Top Right",
            Self::BottomRight => "Bottom Right",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::TopCenter => "Top Ctr",
            Self::BottomCenter => "Btm Ctr",
            Self::TopRight => "Top Right",
            Self::BottomRight => "Btm Right",
        }
    }

    pub const fn as_toml_str(self) -> &'static str {
        match self {
            Self::TopCenter => "top_center",
            Self::BottomCenter => "bottom_center",
            Self::TopRight => "top_right",
            Self::BottomRight => "bottom_right",
        }
    }

    pub const fn step(self, delta: i32) -> Self {
        const ALL: [AchievementToastPosition; 4] = [
            AchievementToastPosition::TopCenter,
            AchievementToastPosition::BottomCenter,
            AchievementToastPosition::TopRight,
            AchievementToastPosition::BottomRight,
        ];
        let index = match self {
            Self::TopCenter => 0,
            Self::BottomCenter => 1,
            Self::TopRight => 2,
            Self::BottomRight => 3,
        };
        ALL[(index + delta).rem_euclid(4) as usize]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AchievementFilter {
    #[default]
    All,
    Unlocked,
    Locked,
}

impl AchievementFilter {
    pub const ALL: [Self; 3] = [Self::All, Self::Unlocked, Self::Locked];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Unlocked => "Unlocked",
            Self::Locked => "Locked",
        }
    }

    pub const fn step(self, delta: i32) -> Self {
        let index = match self {
            Self::All => 0,
            Self::Unlocked => 1,
            Self::Locked => 2,
        };
        Self::ALL[(index + delta).rem_euclid(3) as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AchievementNotice {
    pub id: u32,
    pub title: Line<64>,
    pub subtitle: Line<64>,
    pub gamerscore: u16,
    pub tier: AchievementTier,
    pub secret: bool,
    pub progress_only: bool,
    pub position: AchievementToastPosition,
}

impl Default for AchievementNotice {
    fn default() -> Self {
        Self {
            id: 0,
            title: Line::new(),
            subtitle: Line::new(),
            gamerscore: 0,
            tier: AchievementTier::Bronze,
            secret: false,
            progress_only: false,
            position: AchievementToastPosition::TopCenter,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AchievementSettingsView {
    pub enabled: bool,
    pub toasts: AchievementToastsMode,
    pub sound: bool,
    pub volume: u8,
    pub position: AchievementToastPosition,
    pub hide_secrets: bool,
    pub progress_toasts: bool,
}

impl Default for AchievementSettingsView {
    fn default() -> Self {
        Self {
            enabled: false,
            toasts: AchievementToastsMode::Auto,
            sound: true,
            volume: 50,
            position: AchievementToastPosition::TopCenter,
            hide_secrets: true,
            progress_toasts: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AchievementRowView {
    pub id: u32,
    pub title: Line<48>,
    pub description: Line<96>,
    pub gamerscore: u16,
    pub tier: AchievementTier,
    pub percent: u8,
    pub max_value: u32,
    pub hidden: bool,
    pub imported: bool,
    pub unlocked_date: Line<24>,
}

impl Default for AchievementRowView {
    fn default() -> Self {
        Self {
            id: 0,
            title: Line::new(),
            description: Line::new(),
            gamerscore: 0,
            tier: AchievementTier::Bronze,
            percent: 0,
            max_value: 1,
            hidden: false,
            imported: false,
            unlocked_date: Line::new(),
        }
    }
}

impl AchievementRowView {
    pub const fn unlocked(&self) -> bool {
        self.percent >= 100
    }

    pub const fn masked(&self, hide_secrets: bool) -> bool {
        hide_secrets && self.hidden && !self.unlocked()
    }

    pub fn current_value(&self) -> u32 {
        if self.max_value <= 1 {
            u32::from(self.unlocked())
        } else if self.percent >= 100 {
            self.max_value
        } else {
            ((u64::from(self.max_value) * u64::from(self.percent)) / 100) as u32
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AchievementsSnapshot {
    pub settings: AchievementSettingsView,
    pub unlocked_base: u16,
    pub total_base: u16,
    pub earned_gamerscore: u32,
    pub total_gamerscore: u32,
    pub external_mod: Line<48>,
    pub rows: [AchievementRowView; MAX_ACHIEVEMENTS],
    pub len: usize,
}

impl Default for AchievementsSnapshot {
    fn default() -> Self {
        Self {
            settings: AchievementSettingsView::default(),
            unlocked_base: 0,
            total_base: 0,
            earned_gamerscore: 0,
            total_gamerscore: 0,
            external_mod: Line::new(),
            rows: [AchievementRowView::default(); MAX_ACHIEVEMENTS],
            len: 0,
        }
    }
}

impl AchievementsSnapshot {
    pub fn rows(&self) -> &[AchievementRowView] {
        &self.rows[..self.len.min(MAX_ACHIEVEMENTS)]
    }

    pub fn matches_filter(table_row: &AchievementRowView, filter: AchievementFilter) -> bool {
        match filter {
            AchievementFilter::All => true,
            AchievementFilter::Unlocked => table_row.unlocked(),
            AchievementFilter::Locked => !table_row.unlocked(),
        }
    }

    pub fn filtered_count(&self, filter: AchievementFilter) -> usize {
        self.rows()
            .iter()
            .filter(|item| Self::matches_filter(item, filter))
            .count()
    }

    pub fn filtered_nth(
        &self,
        filter: AchievementFilter,
        index: usize,
    ) -> Option<&AchievementRowView> {
        self.rows()
            .iter()
            .filter(|item| Self::matches_filter(item, filter))
            .nth(index)
    }

    pub fn unlocked_count(&self) -> usize {
        self.rows().iter().filter(|item| item.unlocked()).count()
    }

    pub fn locked_count(&self) -> usize {
        self.rows().iter().filter(|item| !item.unlocked()).count()
    }
}
