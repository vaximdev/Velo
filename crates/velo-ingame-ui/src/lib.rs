#![forbid(unsafe_code)]

pub mod achievements;
pub mod anim;
pub mod bundle;
mod canon;
pub mod host;
pub mod input;
pub mod line;
pub mod paint;
pub mod prewarm;
pub mod restart;
pub mod settings;
pub mod shell;
pub mod showcase;
pub mod telemetry;
pub mod truth;

pub use achievements::{
    AchievementFilter, AchievementNotice, AchievementRowView, AchievementSettingsView,
    AchievementTier, AchievementToastPosition, AchievementToastsMode, AchievementsSnapshot,
};
pub use bundle::BundleNotice;
pub use host::{DisplayInfo, GamePauseState, HostError, OverlayHost, ToastKind};
pub use input::{
    Device, InputController, InputEvent, InputKind, Key, Owner, PadButton, PadFamily, Replay,
    Replays, Routed, Verdict,
};
pub use prewarm::{PrewarmLook, PrewarmReport};
pub use restart::{PendingSet, RestartTracker};
pub use settings::{Canon, IdSet, SettingId, Settings, Tab, When};
pub use shell::{HudMode, OverlayShell, SheetState, ToastState, ViewMode};
pub use telemetry::{FgHealth, FrameSample, HudCorner, PerfStats, PerfStatus, Telemetry};
pub use truth::{Feature, PipelineBase, Status, Truth};
