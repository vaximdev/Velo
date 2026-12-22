use crate::host::LockReason;
use crate::settings::PRESET_CHOICES;
use std::array;
use std::cell::Cell;
use velo_ui::blur::ui_scale;
use velo_ui::hits::Hit;
use velo_ui::hits::{HitMap, MAX_HITS, Part};
use velo_ui::primitives::{FramePacket, MAX_OUTPUT_DIM, OutputSpec, PacketError, Stamp};
use velo_ui::text::TextSystem;
use velo_ui::theme::{SPRING_FOCUS, SPRING_SHEET, SPRING_SNAP, SPRING_TOAST};
use velo_ui::views::Painter;

use crate::achievements::{
    ACHIEVEMENT_TOAST_FADE_S, ACHIEVEMENT_TOAST_HOLD_S, ACHIEVEMENT_TOAST_QUEUE_CAP,
    AchievementFilter, AchievementNotice, AchievementSettingsView, AchievementsSnapshot,
    MAX_ACHIEVEMENTS,
};
use crate::anim::Anim;
use crate::bundle;
use crate::host::{
    DisplayInfo, GamePauseState, HostError, OverlayHost, SAVED_PRESET_SLOTS, ToastKind,
};
use crate::input::{
    Action, BACKSPACE, Device, Dir, InputController, InputEvent, InputKind, Replays, RouteCtx,
    Routed,
};
use crate::line::Line;
use crate::paint::{self, ROW_H, View};
use crate::prewarm::{Prewarm, PrewarmReport};
use crate::restart::{PendingSet, RestartTracker};
use crate::settings::{
    Control, IdSet, Rows, SETTING_COUNT, SettingId, Settings, Tab, When, row_disabled_reason, value,
};
use crate::telemetry::{FrameSample, PerfStatus, SPARK_FRAMES, Telemetry};
use crate::truth::{Feature, PipelineBase, Truth};

pub const HINT_SECONDS: f64 = 4.0;
pub const UNDO_SECONDS: f64 = 5.0;
pub const UNDONE_SECONDS: f64 = 2.5;
pub const FLASH_DECAY_S: f64 = 0.35;
pub const FLASH_CUTOFF_S: f64 = 1.2;
pub const FAILED_SECONDS: f64 = 4.0;
pub const DELTA_SETTLE_S: f64 = 1.0;
const HIT_HISTORY: usize = 3;
const UNDO_MAX: usize = Feature::ALL.len();

pub mod node {
    pub const SCRIM: u32 = 1;
    pub const SHEET: u32 = 2;
    pub const MODE_SIMPLE: u32 = 3;
    pub const MODE_ADVANCED: u32 = 4;
    pub const TAB_BASE: u32 = 10;
    pub const ROW_BASE: u32 = 300;
    pub const FIX: u32 = 200;
    pub const LATER: u32 = 201;
    pub const UNDO: u32 = 202;
    pub const EXPORT: u32 = 203;
    pub const BUG_BUNDLE: u32 = 204;
    pub const EXIT_GAME: u32 = 205;
    pub const ACH_FILTER_ALL: u32 = 220;
    pub const ACH_FILTER_UNLOCKED: u32 = 221;
    pub const ACH_FILTER_LOCKED: u32 = 222;
    pub const ACH_CTRL_TOASTS: u32 = 224;
    pub const ACH_CTRL_SOUND: u32 = 225;
    pub const ACH_CTRL_VOLUME: u32 = 226;
    pub const ACH_CTRL_POSITION: u32 = 227;
    pub const ACH_CTRL_SECRETS: u32 = 228;
    pub const ACH_CTRL_TEST_TOAST: u32 = 229;
    pub const ACH_ROW_BASE: u32 = 1000;
}

const ACH_CTRL_COUNT: usize = 6;

const _: () = assert!(node::ACH_CTRL_TEST_TOAST < node::ROW_BASE);
const _: () = assert!(node::ROW_BASE + SETTING_COUNT as u32 <= node::ACH_ROW_BASE);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetState {
    Closed,
    Open,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudMode {
    Off,
    Compact,
    Expanded,
}

impl HudMode {
    pub fn from_value(number: u16) -> Self {
        match number {
            value::HUD_COMPACT => HudMode::Compact,
            value::HUD_EXPANDED => HudMode::Expanded,
            _ => HudMode::Off,
        }
    }

    pub fn value(self) -> u16 {
        match self {
            HudMode::Off => value::HUD_OFF,
            HudMode::Compact => value::HUD_COMPACT,
            HudMode::Expanded => value::HUD_EXPANDED,
        }
    }

    pub fn next(self) -> Self {
        match self {
            HudMode::Off => HudMode::Compact,
            HudMode::Compact => HudMode::Expanded,
            HudMode::Expanded => HudMode::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastState {
    Hidden,
    Visible,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Simple,
    Advanced,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Toast {
    pub kind: ToastKind,
    until: f64,
    anim: Anim,
}

impl Toast {
    fn new(amount: f64) -> Self {
        Self {
            kind: ToastKind::BootHint,
            until: f64::NEG_INFINITY,
            anim: Anim::unit(0.0, SPRING_TOAST, amount),
        }
    }

    fn show(&mut self, category: ToastKind, amount: f64, seconds: f64) {
        self.kind = category;
        self.until = amount + seconds;
        self.anim.set(1.0, amount, false);
    }

    fn dismiss(&mut self, amount: f64) {
        self.until = self.until.min(amount);
        self.anim.set(0.0, amount, false);
    }

    fn tick(&mut self, amount: f64) {
        if amount >= self.until && self.anim.target() != 0.0 {
            self.anim.set(0.0, self.until, false);
        }
    }

    pub fn shown(&self, amount: f64) -> bool {
        amount < self.until
    }

    pub fn level(&self, amount: f64) -> f32 {
        self.anim.value(amount).clamp(0.0, 1.0)
    }

    fn active(&self, amount: f64) -> bool {
        self.shown(amount) || !self.anim.resting_at(0.0, amount)
    }
}

#[derive(Clone, Copy, Debug)]
struct AchToastQueue {
    items: [Option<AchievementNotice>; ACHIEVEMENT_TOAST_QUEUE_CAP],
    head: usize,
    len: usize,
}

impl Default for AchToastQueue {
    fn default() -> Self {
        Self {
            items: [None; ACHIEVEMENT_TOAST_QUEUE_CAP],
            head: 0,
            len: 0,
        }
    }
}

impl AchToastQueue {
    fn push(&mut self, notice: AchievementNotice) {
        if self.len == ACHIEVEMENT_TOAST_QUEUE_CAP {
            self.head = (self.head + 1) % ACHIEVEMENT_TOAST_QUEUE_CAP;
            self.len -= 1;
        }
        let tail = (self.head + self.len) % ACHIEVEMENT_TOAST_QUEUE_CAP;
        self.items[tail] = Some(notice);
        self.len += 1;
    }

    fn pop(&mut self) -> Option<AchievementNotice> {
        if self.len == 0 {
            return None;
        }
        let item = self.items[self.head].take();
        self.head = (self.head + 1) % ACHIEVEMENT_TOAST_QUEUE_CAP;
        self.len -= 1;
        item
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }
}

#[derive(Clone, Copy, Debug)]
struct AchToastState {
    current: Option<AchievementNotice>,
    until: f64,
    fade_until: f64,
    anim: Anim,
    queue: AchToastQueue,
}

impl AchToastState {
    fn new(amount: f64) -> Self {
        Self {
            current: None,
            until: f64::NEG_INFINITY,
            fade_until: f64::NEG_INFINITY,
            anim: Anim::unit(0.0, SPRING_TOAST, amount),
            queue: AchToastQueue::default(),
        }
    }

    fn push(&mut self, notice: AchievementNotice) {
        self.queue.push(notice);
    }

    fn tick(&mut self, amount: f64, reduce_motion: bool, host: &mut dyn OverlayHost) {
        if self.current.is_some() {
            if amount >= self.until && self.anim.target() != 0.0 {
                self.anim.set(0.0, self.until, reduce_motion);
            }
            if (reduce_motion && amount >= self.until)
                || (amount >= self.fade_until && self.anim.resting_at(0.0, amount))
            {
                self.current = None;
            }
        }
        if self.current.is_none()
            && let Some(following) = self.queue.pop()
        {
            self.current = Some(following);
            self.until = amount + ACHIEVEMENT_TOAST_HOLD_S;
            self.fade_until = self.until + ACHIEVEMENT_TOAST_FADE_S;
            self.anim.set(1.0, amount, reduce_motion);
            host.trigger_toast(ToastKind::Achievement(following));
        }
    }

    fn level(&self, amount: f64) -> f32 {
        if self.current.is_some() {
            self.anim.value(amount).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    fn active(&self, amount: f64) -> bool {
        self.current.is_some() || !self.queue.is_empty() || !self.anim.resting_at(0.0, amount)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UndoRecord {
    changes: [(u8, u16, u16); UNDO_MAX],
    len: usize,
}

impl UndoRecord {
    fn push(&mut self, setting_id: SettingId, previous: u16, updated: u16) {
        if self.len < UNDO_MAX {
            self.changes[self.len] = (setting_id as u8, previous, updated);
            self.len += 1;
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, number: usize) -> Option<(SettingId, u16, u16)> {
        (number < self.len).then(|| {
            let (identifier, previous, updated) = self.changes[number];
            (SettingId::ALL[identifier as usize], previous, updated)
        })
    }
}

fn check_spec(specification: OutputSpec) -> Result<(), PacketError> {
    if specification.width == 0 || specification.height == 0 {
        return Err(PacketError::ZeroOutput);
    }
    if specification.width > MAX_OUTPUT_DIM || specification.height > MAX_OUTPUT_DIM {
        return Err(PacketError::OutputTooLarge {
            width: specification.width,
            height: specification.height,
        });
    }
    Ok(())
}

#[derive(Clone)]
pub struct OverlayShell {
    settings: Settings,
    effective: [When; SETTING_COUNT],
    restart: RestartTracker,
    input: InputController,
    telemetry: Telemetry,
    status: PerfStatus,
    display: DisplayInfo,
    pause: GamePauseState,
    now: f64,
    sheet_open: bool,
    exit_confirm: bool,
    sheet: Anim,
    hud_hidden: bool,
    hud_vis: Anim,
    hud_morph: Anim,
    view_mode: ViewMode,
    mode: Anim,
    tab: Tab,
    tab_pos: Anim,
    focus: usize,
    focus_y: Anim,
    hint: Toast,
    notice: Toast,
    hint_shown: bool,
    undo: Option<UndoRecord>,
    fixed: UndoRecord,
    pipeline: Option<PipelineBase>,
    truth: Cell<Option<(Settings, Truth)>>,
    query: Line<32>,
    typing: bool,
    found: Option<Rows>,
    flash: [f64; SETTING_COUNT],
    hits: [HitMap; HIT_HISTORY],
    hit_layout: [u64; HIT_HISTORY],
    next_hits: usize,
    latest_hits: usize,
    layout: u64,
    last_spec: Option<OutputSpec>,
    presented: Option<Presented>,
    hover: Option<usize>,
    focus_visible: bool,
    fps_base: Option<(f32, f64)>,
    locked: IdSet,
    lock_reasons: [Option<LockReason>; SETTING_COUNT],
    saved_presets: [Option<Line<32>>; SAVED_PRESET_SLOTS],
    custom_labels: [Option<Line<32>>; SETTING_COUNT],
    clamped: IdSet,
    bundle_since: Option<f64>,
    prewarm: Prewarm,
    prewarm_only: bool,
    ach_toast: AchToastState,
    achievements: AchievementsSnapshot,
    ach_filter: AchievementFilter,
    ach_scroll_px: f32,
    ach_scroll_manual: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Presented {
    stamp: Stamp,
    drawn_mask: u32,
}

impl OverlayShell {
    pub fn new(boot: Settings, display: DisplayInfo, amount: f64) -> Self {
        let hud = HudMode::from_value(boot.get(SettingId::PerfHud));
        let enabled = |flag: bool| if flag { 1.0 } else { 0.0 };
        Self {
            settings: boot,
            effective: SettingId::ALL.map(|everything| everything.spec().when),
            restart: RestartTracker::new(boot),
            input: InputController::new(),
            telemetry: Telemetry::new(),
            status: PerfStatus::default(),
            display,
            pause: GamePauseState::Playing,
            now: amount,
            sheet_open: false,
            exit_confirm: false,
            sheet: Anim::unit(0.0, SPRING_SHEET, amount),
            hud_hidden: false,
            hud_vis: Anim::unit(enabled(hud != HudMode::Off), SPRING_SHEET, amount),
            hud_morph: Anim::unit(enabled(hud == HudMode::Expanded), SPRING_SHEET, amount),
            view_mode: ViewMode::Simple,
            mode: Anim::unit(0.0, SPRING_SNAP, amount),
            tab: Tab::Graphics,
            tab_pos: Anim::unit(0.0, SPRING_FOCUS, amount),
            focus: 0,
            focus_y: Anim::px(0.0, SPRING_FOCUS, amount),
            hint: Toast::new(amount),
            notice: Toast::new(amount),
            hint_shown: false,
            undo: None,
            fixed: UndoRecord::default(),
            pipeline: None,
            truth: Cell::new(None),
            query: Line::new(),
            typing: false,
            found: None,
            flash: [f64::NEG_INFINITY; SETTING_COUNT],
            hits: array::from_fn(|_| HitMap::with_capacity(MAX_HITS)),
            hit_layout: [0; HIT_HISTORY],
            next_hits: 0,
            latest_hits: 0,
            layout: 1,
            last_spec: None,
            presented: None,
            hover: None,
            focus_visible: true,
            fps_base: None,
            locked: IdSet::default(),
            lock_reasons: [None; SETTING_COUNT],
            saved_presets: [None; SAVED_PRESET_SLOTS],
            custom_labels: [None; SETTING_COUNT],
            clamped: IdSet::default(),
            bundle_since: None,
            prewarm: Prewarm::new(amount),
            prewarm_only: false,
            ach_toast: AchToastState::new(amount),
            achievements: AchievementsSnapshot::default(),
            ach_filter: AchievementFilter::All,
            ach_scroll_px: 0.0,
            ach_scroll_manual: false,
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn running_settings(&self, host: &dyn OverlayHost) -> Settings {
        self.restart
            .running(host.snapshot().unwrap_or(self.settings), |identifier| {
                self.effective(identifier)
            })
    }

    /// Takes each row's restart timing from the host instead of the catalog.
    pub fn adopt_timing(&mut self, host: &dyn OverlayHost) {
        self.effective = SettingId::ALL.map(|everything| host.timing(everything));
        if let Some(snapshot) = host.achievements_snapshot() {
            self.achievements = snapshot;
        }
    }

    /// Opens the sheet directly onto the Achievements tab when enabled.
    pub fn open_achievements_tab(&mut self, amount: f64, host: &dyn OverlayHost) {
        let t = amount.max(self.now);
        self.focus_visible = true;
        self.sync_host(t, host);
        if !self.achievements_enabled() {
            return;
        }
        self.open_sheet(t);
        if self.sheet_open {
            self.set_tab(Tab::Achievements, t);
            self.tab_pos.set(Tab::Achievements.index() as f32, t, true);
        }
    }

    pub fn achievements_enabled(&self) -> bool {
        self.achievements.settings.enabled
    }

    pub fn achievement_filter(&self) -> AchievementFilter {
        self.ach_filter
    }

    pub fn achievement_toast(&self) -> Option<AchievementNotice> {
        self.ach_toast.current
    }

    pub fn push_achievement_toast(&mut self, notice: AchievementNotice, amount: f64) {
        let t = amount.max(self.now);
        self.now = t;
        self.ach_toast.push(notice);
    }

    /// Closes the sheet without touching any setting.
    pub fn close(&mut self, amount: f64) {
        self.close_sheet(amount.max(self.now));
    }

    /// Hands every held key, button and pointer press back to the game.
    pub fn release_input(&mut self) -> Replays {
        self.hover = None;
        self.input.release_all()
    }

    pub fn effective(&self, setting_id: SettingId) -> When {
        self.effective[setting_id.index()]
    }

    pub fn sheet_state(&self) -> SheetState {
        if self.sheet_open {
            SheetState::Open
        } else {
            SheetState::Closed
        }
    }

    pub fn hud_mode(&self) -> HudMode {
        HudMode::from_value(self.live(SettingId::PerfHud))
    }

    fn live(&self, setting_id: SettingId) -> u16 {
        self.restart.applied().get(setting_id)
    }

    pub fn toast_state(&self) -> ToastState {
        if self.hint.active(self.now)
            || self.notice.active(self.now)
            || self.ach_toast.active(self.now)
        {
            ToastState::Visible
        } else {
            ToastState::Hidden
        }
    }

    pub fn view_mode(&self) -> ViewMode {
        self.view_mode
    }

    pub fn tab(&self) -> Tab {
        self.tab
    }

    pub fn pause_state(&self) -> GamePauseState {
        self.pause
    }

    pub fn device(&self) -> Device {
        match self.live(SettingId::Prompts) {
            value::PROMPTS_XBOX => Device::Xbox,
            value::PROMPTS_PLAYSTATION => Device::PlayStation,
            value::PROMPTS_KEYBOARD => Device::Keyboard,
            _ => self.input.device(),
        }
    }

    pub fn now(&self) -> f64 {
        self.now
    }

    pub fn rows(&self) -> Rows {
        match self.found {
            Some(table_rows) => table_rows,
            None => Rows::for_view(
                self.tab,
                self.view_mode == ViewMode::Advanced,
                self.settings.is_on(SettingId::RawTweaks),
            ),
        }
    }

    pub fn focused(&self) -> Option<SettingId> {
        self.rows().as_slice().get(self.focus).copied()
    }

    pub fn truth(&self) -> Truth {
        let Some(base) = &self.pipeline else {
            return Truth::default();
        };
        if let Some((location, truth)) = self.truth.get()
            && location == self.settings
        {
            return truth;
        }
        let truth = Truth::resolve(&self.settings, base, &self.locked);
        self.truth.set(Some((self.settings, truth)));
        truth
    }

    pub fn pending_restart(&self) -> PendingSet {
        self.restart.pending(&self.settings)
    }

    pub fn restart_banner_visible(&self) -> bool {
        self.restart
            .banner_visible(self.pending_restart(), &self.settings)
    }

    pub fn undo_available(&self) -> bool {
        self.sheet_open
            && self.undo.is_some()
            && self.notice.kind == ToastKind::AutoFixed
            && self.notice.shown(self.now)
    }

    pub fn hint_visible(&self) -> bool {
        self.hint.shown(self.now)
    }

    pub fn hit_map(&self) -> &HitMap {
        &self.hits[self.latest_hits]
    }

    pub fn perf_status(&self) -> &PerfStatus {
        &self.status
    }

    pub fn telemetry(&self) -> &Telemetry {
        &self.telemetry
    }

    pub fn clear_telemetry(&mut self) {
        self.telemetry.clear();
    }

    pub fn push_frame_sample(&mut self, sample: FrameSample) {
        self.telemetry.push_frame_sample(sample);
    }

    pub fn set_perf_status(&mut self, status: PerfStatus) {
        self.status = status;
    }

    pub fn display_info(&self) -> DisplayInfo {
        self.display
    }

    pub fn set_display_info(&mut self, display: DisplayInfo) {
        if display != self.display {
            self.display = display;
            self.relayout();
        }
    }

    pub fn presented(&mut self, timestamp: Stamp, drawn_mask: u32) {
        self.presented = Some(Presented {
            stamp: timestamp,
            drawn_mask,
        });
    }

    pub fn input(&self) -> &InputController {
        &self.input
    }

    pub fn resized(&mut self) {
        self.input.reset_held();
        self.relayout();
    }

    fn relayout(&mut self) {
        self.layout += 1;
        self.hover = None;
    }

    fn reduce_motion(&self) -> bool {
        self.live(SettingId::ReduceMotion) == value::ON
    }

    fn ctx(&self) -> RouteCtx {
        RouteCtx {
            sheet_open: self.sheet_open,
            pause: self.pause,
            searching: self.typing,
        }
    }

    pub fn accepts_pointer(&self, kind: InputKind) -> bool {
        self.sheet_open || matches!(kind, InputKind::PointerButton { down: false, .. })
    }

    pub fn handle(&mut self, input_event: InputEvent, host: &mut dyn OverlayHost) -> Routed {
        let t = input_event.t.max(self.now);
        let context = self.ctx();
        let (routed, actions) = self.input.route(input_event, context);
        if input_event.kind == InputKind::FocusLost {
            self.close_sheet(t);
        }
        for action in actions.as_slice() {
            self.apply(*action, t, host);
        }
        routed
    }

    pub fn tick(&mut self, amount: f64, host: &mut dyn OverlayHost) -> Replays {
        let t = amount.max(self.now);
        self.now = t;
        let (actions, replays) = self.input.tick(t, self.ctx());
        for action in actions.as_slice() {
            self.apply(*action, t, host);
        }
        if self.boot_hint_pending() {
            self.hint_shown = true;
            self.hint.show(ToastKind::BootHint, t, HINT_SECONDS);
            host.trigger_toast(ToastKind::BootHint);
        }
        self.poll_bundle(t, host);
        if let Some(notice) = host.poll_screenshot_toast() {
            self.notify(ToastKind::Screenshot(notice), bundle::TOAST_S, t, host);
        }
        self.poll_achievements(t, host);
        self.hint.tick(t);
        self.notice.tick(t);
        if !self.notice.shown(t) {
            self.undo = None;
        }
        replays
    }

    fn poll_achievements(&mut self, amount: f64, host: &mut dyn OverlayHost) {
        let mut got_new = false;
        while let Some(notice) = host.poll_achievement_toast() {
            self.ach_toast.push(notice);
            got_new = true;
        }
        if got_new
            && self.sheet_open
            && self.tab == Tab::Achievements
            && let Some(snapshot) = host.achievements_snapshot()
        {
            self.achievements = snapshot;
        }
        self.ach_toast.tick(amount, self.reduce_motion(), host);
    }

    pub fn set_pause_state(&mut self, pause: GamePauseState, amount: f64) {
        let t = amount.max(self.now);
        if pause == self.pause {
            return;
        }
        self.pause = pause;
        self.input.reset_held();
        self.relayout();
        if pause != GamePauseState::Playing {
            if self.sheet_open {
                self.close_sheet(t);
            }
            self.hint.dismiss(t);
        }
    }

    /// Enter from the full settings menu without synthesizing a key press.
    pub fn open_from_menu(&mut self, amount: f64, host: &dyn OverlayHost) {
        self.focus_visible = true;
        self.sync_host(amount, host);
        self.open_sheet(amount);
    }

    fn open_sheet(&mut self, amount: f64) {
        if self.sheet_open || !self.pause.allows_sheet() {
            return;
        }
        self.sheet_open = true;
        self.input.reset_held();
        self.relayout();
        self.sheet.set(1.0, amount, false);
        self.hint.dismiss(amount);
        self.clamp_focus(amount, true);
        if self.focus == self.bundle_slot() || self.focus == self.exit_game_slot() {
            self.set_focus(0, amount, true);
        }
    }

    fn sync_host(&mut self, amount: f64, host: &dyn OverlayHost) {
        self.effective[SettingId::FrameGen.index()] = host.timing(SettingId::FrameGen);
        self.lock_reasons = SettingId::ALL.map(|everything| host.lock_reason(everything));
        self.locked = SettingId::ALL
            .into_iter()
            .filter(|&everything| self.lock_reasons[everything.index()].is_some())
            .collect();
        self.clamped = SettingId::ALL
            .into_iter()
            .filter(|&everything| host.clamped(everything))
            .collect();
        self.pipeline = host.pipeline_base();
        self.truth.set(None);
        self.saved_presets = host.saved_preset_names();
        self.custom_labels = SettingId::ALL.map(|everything| host.custom_label(everything));
        if let Some(snap) = host.achievements_snapshot() {
            self.achievements = snap;
            if !self.achievements_enabled() && self.tab == Tab::Achievements {
                self.tab = Tab::OverlayHud;
                self.tab_pos
                    .set(Tab::OverlayHud.index() as f32, amount, true);
            }
        }
        let Some(retained) = host.snapshot() else {
            return;
        };
        for identifier in SettingId::ALL {
            if self.effective(identifier) != When::Start
                && retained.known(identifier) != self.settings.known(identifier)
            {
                self.restart.adopt(identifier, &retained);
            }
        }
        self.settings = retained;
        self.sync_hud(amount);
    }

    fn is_locked(&self, setting_id: SettingId) -> bool {
        self.locked.contains(setting_id)
    }

    fn close_sheet(&mut self, amount: f64) {
        if !self.sheet_open {
            return;
        }
        self.end_search(amount);
        self.sheet_open = false;
        self.exit_confirm = false;
        self.fps_base = None;
        self.input.reset_held();
        self.relayout();
        self.sheet.set(0.0, amount, false);
    }

    fn ach_filtered_count(&self) -> usize {
        self.achievements.filtered_count(self.ach_filter)
    }

    fn ach_ctrl_base(&self) -> usize {
        1 + self.ach_filtered_count()
    }

    fn footer_slot_base(&self) -> usize {
        if self.tab == Tab::Achievements {
            self.ach_ctrl_base() + ACH_CTRL_COUNT
        } else {
            self.rows().len() + self.restart_banner_visible() as usize
        }
    }

    fn focus_slots(&self) -> usize {
        self.footer_slot_base() + 3
    }

    fn set_focus(&mut self, number: usize, amount: f64, instant: bool) {
        self.exit_confirm &= number == self.exit_game_slot();
        self.focus = number;
        let instant = instant || self.reduce_motion();
        self.focus_y.set(number as f32 * ROW_H, amount, instant);
        if self.tab == Tab::Achievements && number >= 1 && number <= self.ach_filtered_count() {
            self.ach_scroll_manual = false;
            let row_index = number - 1;
            let row_top = row_index as f32 * paint::ACH_ROW_H;
            let row_bottom = row_top + paint::ACH_ROW_H - 6.0;
            let est_view_h = 384.0;
            if row_top < self.ach_scroll_px {
                self.ach_scroll_px = row_top;
            } else if row_bottom > self.ach_scroll_px + est_view_h {
                self.ach_scroll_px = row_bottom - est_view_h;
            }
        }
    }

    fn clamp_focus(&mut self, amount: f64, instant: bool) {
        let maximum = self.focus_slots().saturating_sub(1);
        self.set_focus(self.focus.min(maximum), amount, instant);
    }

    fn tab_allowed(&self, tab: Tab) -> bool {
        if tab == Tab::Achievements && !self.achievements_enabled() {
            return false;
        }
        true
    }

    fn step_tab(&mut self, delta: i32, amount: f64) {
        let mut following = self.tab.step(delta);
        for _ in 0..Tab::ALL.len() {
            if self.tab_allowed(following) {
                break;
            }
            following = following.step(delta);
        }
        self.set_tab(following, amount);
    }

    fn search(&self) -> Option<Rows> {
        (!self.query.as_str().is_empty()).then(|| {
            Rows::search(
                self.query.as_str(),
                self.settings.is_on(SettingId::RawTweaks),
            )
        })
    }

    fn type_query(&mut self, number: u8, amount: f64) {
        if number == BACKSPACE {
            self.query.pop();
        } else {
            let _ = core::fmt::Write::write_char(&mut self.query, char::from(number));
        }
        self.found = self.search();
        self.relayout();
        self.set_focus(0, amount, true);
    }

    fn end_search(&mut self, amount: f64) {
        self.typing = false;
        if self.found.is_some() {
            self.query.clear();
            self.found = None;
            self.relayout();
            self.set_focus(0, amount, true);
        }
    }

    fn set_tab(&mut self, tab: Tab, amount: f64) {
        if tab == self.tab || !self.tab_allowed(tab) {
            return;
        }
        self.end_search(amount);
        self.tab = tab;
        self.input.reset_held();
        self.relayout();
        self.tab_pos
            .set(tab.index() as f32, amount, self.reduce_motion());
        self.ach_scroll_px = 0.0;
        self.ach_scroll_manual = false;
        self.set_focus(0, amount, true);
    }

    fn set_view_mode(&mut self, chosen_mode: ViewMode, amount: f64) {
        if chosen_mode == self.view_mode {
            return;
        }
        let keep = self.focused();
        self.view_mode = chosen_mode;
        self.input.reset_held();
        self.relayout();
        let target = if chosen_mode == ViewMode::Advanced {
            1.0
        } else {
            0.0
        };
        self.mode.set(target, amount, self.reduce_motion());
        let and_then_result = keep
            .and_then(|identifier| {
                self.rows()
                    .as_slice()
                    .iter()
                    .position(|&item| item == identifier)
            })
            .unwrap_or(0);
        self.set_focus(and_then_result, amount, true);
    }

    pub fn set_hud_mode(&mut self, chosen_mode: u16, amount: f64) {
        self.settings.set(SettingId::PerfHud, chosen_mode);
        self.restart.mark_applied(SettingId::PerfHud, chosen_mode);
        self.sync_hud(amount);
    }

    pub fn set_perf_overlay_style(&mut self, style: u16) {
        self.settings.set(SettingId::PerfOverlayStyle, style);
        self.restart
            .mark_applied(SettingId::PerfOverlayStyle, style);
    }

    fn sync_hud(&mut self, amount: f64) {
        let chosen_mode = self.hud_mode();
        let visible = self.hud_vis.value(amount) > 0.0 || self.hud_vis.target() > 0.0;
        let instant = self.reduce_motion();
        self.hud_vis.set(
            if chosen_mode == HudMode::Off {
                0.0
            } else {
                1.0
            },
            amount,
            instant,
        );
        if chosen_mode != HudMode::Off {
            let morph = if chosen_mode == HudMode::Expanded {
                1.0
            } else {
                0.0
            };
            self.hud_morph.set(morph, amount, instant || !visible);
        }
    }

    fn notify(
        &mut self,
        category: ToastKind,
        seconds: f64,
        amount: f64,
        host: &mut dyn OverlayHost,
    ) {
        self.notice.show(category, amount, seconds);
        host.trigger_toast(category);
    }

    fn write(
        &mut self,
        setting_id: SettingId,
        number: u16,
        show_feedback: bool,
        amount: f64,
        host: &mut dyn OverlayHost,
    ) -> Result<bool, HostError> {
        let mut following = self.settings;
        if !following.set(setting_id, number) {
            return Ok(false);
        }
        let get_result = following.get(setting_id);
        let when = match host.apply_live_setting(
            setting_id,
            get_result,
            self.effective[setting_id.index()],
        ) {
            Ok(when) => when,
            Err(error) => {
                self.undo = None;
                self.notify(
                    ToastKind::ApplyFailed(setting_id),
                    FAILED_SECONDS,
                    amount,
                    host,
                );
                return Err(error);
            }
        };
        let beer_rr_enabled = setting_id == SettingId::RrRaw && get_result == value::ON;
        self.settings = following;
        self.effective[setting_id.index()] = when;
        let alive = when != When::Start;
        if alive {
            self.restart.mark_applied(setting_id, get_result);
            let statistics = self.telemetry.stats();
            if statistics.samples > 0 {
                self.fps_base = Some((statistics.fps, amount));
            }
        }
        if host.persist_setting(setting_id, get_result).is_err() {
            self.undo = None;
            self.notify(
                ToastKind::SaveFailed(setting_id),
                FAILED_SECONDS,
                amount,
                host,
            );
        } else if show_feedback && self.sheet_open {
            let notice = if beer_rr_enabled {
                ToastKind::BeerRrEnabled
            } else {
                ToastKind::SettingSaved(setting_id, when)
            };
            self.notify(
                notice,
                if beer_rr_enabled { 4.0 } else { 2.5 },
                amount,
                host,
            );
        }
        if beer_rr_enabled {
            for prerequisite in [
                SettingId::Upscaler,
                SettingId::RayReconstruction,
                SettingId::RtQuality,
            ] {
                if let Some(v) = host.current(prerequisite) {
                    self.settings.set(prerequisite, v);
                    let when = host.timing(prerequisite);
                    self.effective[prerequisite.index()] = when;
                    if when != When::Start {
                        self.restart.mark_applied(prerequisite, v);
                    }
                }
            }
        }
        self.refresh_linked(setting_id, alive, host);
        self.refresh_preset(setting_id, host);
        if setting_id == SettingId::RawTweaks && self.found.is_some() {
            self.found = self.search();
        }
        if setting_id == SettingId::FrameGen {
            self.effective[setting_id.index()] = host.timing(setting_id);
        }
        if alive {
            match setting_id {
                SettingId::PerfHud => self.sync_hud(amount),
                SettingId::BootHint if get_result == value::OFF => self.hint.dismiss(amount),
                SettingId::Achievements => {
                    self.achievements.settings.enabled = get_result == value::ON;
                    if let Some(snapshot) = host.achievements_snapshot() {
                        self.achievements = snapshot;
                        self.achievements.settings.enabled = get_result == value::ON;
                    }
                    if !self.achievements_enabled() && self.tab == Tab::Achievements {
                        self.set_tab(Tab::OverlayHud, amount);
                    }
                }
                _ => {}
            }
        }
        if self.sheet_open {
            self.clamp_focus(amount, false);
        }
        Ok(true)
    }

    fn refresh_linked(&mut self, setting_id: SettingId, alive: bool, host: &mut dyn OverlayHost) {
        let partner = match setting_id {
            SettingId::Upscaler => SettingId::RayReconstruction,
            SettingId::RayReconstruction => SettingId::Upscaler,
            _ => return,
        };
        let Some(v) = host.current(partner) else {
            return;
        };
        self.settings.set(partner, v);
        if alive {
            self.restart.mark_applied(partner, v);
        }
    }

    fn refresh_preset(&mut self, setting_id: SettingId, host: &dyn OverlayHost) {
        if setting_id == SettingId::GraphicsPreset {
            if let Some(retained) = host.snapshot() {
                self.settings = retained;
            }
        } else if let Some(v) = host.current(SettingId::GraphicsPreset) {
            self.settings.set(SettingId::GraphicsPreset, v);
        }
    }

    fn preset_step(&self, delta: i32, wrap: bool) -> u16 {
        let is_offered = |number: &u16| {
            usize::from(*number)
                .checked_sub(usize::from(value::PRESET_FIRST_SAVED))
                .is_none_or(|this_value| self.saved_presets[this_value].is_some())
        };
        let mut offered = [0u16; PRESET_CHOICES.len()];
        let mut n = 0;
        for index in (0..offered.len() as u16).filter(is_offered) {
            offered[n] = index;
            n += 1;
        }
        let current = self.settings.get(SettingId::GraphicsPreset);
        let location = offered[..n]
            .iter()
            .position(|&item| item == current)
            .unwrap_or(0) as i32
            + delta;
        let location = if wrap {
            location.rem_euclid(n as i32)
        } else {
            location.clamp(0, n as i32 - 1)
        };
        offered[location as usize]
    }

    fn edit(
        &mut self,
        setting_id: SettingId,
        number: u16,
        amount: f64,
        host: &mut dyn OverlayHost,
    ) {
        if let Ok(true) = self.write(setting_id, number, true, amount, host) {
            self.undo = None;
        }
    }

    fn export_preset(&mut self, amount: f64, host: &mut dyn OverlayHost) {
        let category = match host.export_preset() {
            Ok(name) => ToastKind::PresetExported(name),
            Err(_) => ToastKind::ExportFailed,
        };
        self.notify(category, bundle::TOAST_S, amount, host);
    }

    fn export_slot(&self) -> usize {
        self.focus_slots() - 3
    }

    fn bundle_slot(&self) -> usize {
        self.focus_slots() - 2
    }

    fn exit_game_slot(&self) -> usize {
        self.focus_slots() - 1
    }

    pub fn bundle_focused(&self) -> bool {
        self.sheet_open && self.focus == self.bundle_slot()
    }

    pub fn exit_game_focused(&self) -> bool {
        self.sheet_open && self.focus == self.exit_game_slot()
    }

    fn exit_game(&mut self, amount: f64, host: &mut dyn OverlayHost) {
        if !self.exit_confirm {
            self.set_focus(self.exit_game_slot(), amount, true);
            self.exit_confirm = true;
            return;
        }
        self.exit_confirm = false;
        if host.exit_game() {
            self.close_sheet(amount);
            self.sheet.set(0.0, amount, true);
        }
    }

    /// Asks the host for a bug bundle (the Quick panel's button or Ctrl+F12) and says so in a toast.
    pub fn request_bug_bundle(&mut self, amount: f64, host: &mut dyn OverlayHost) -> bool {
        let t = amount.max(self.now);
        if host.request_bug_bundle().is_err() {
            return false;
        }
        self.bundle_since = Some(t);
        self.notify(ToastKind::BundleCapturing, bundle::GIVE_UP_S, t, host);
        true
    }

    fn poll_bundle(&mut self, amount: f64, host: &mut dyn OverlayHost) {
        let Some(since) = self.bundle_since else {
            return;
        };
        if let Some(notice) = host.poll_bundle_toast() {
            self.bundle_since = None;
            self.notify(ToastKind::Bundle(notice), bundle::TOAST_S, amount, host);
        } else if amount - since >= bundle::GIVE_UP_S {
            self.bundle_since = None;
            if self.notice.kind == ToastKind::BundleCapturing {
                self.notice.dismiss(amount);
            }
        }
    }

    fn scroll(&mut self, notches: i8, amount: f64) {
        if self.tab == Tab::Achievements {
            let total = self.ach_filtered_count();
            if total == 0 {
                return;
            }
            let content = total as f32 * paint::ACH_ROW_H;
            let maximum_scroll = (content - 240.0).max(0.0);
            self.ach_scroll_px = (self.ach_scroll_px - f32::from(notches) * paint::ACH_ROW_H)
                .clamp(0.0, maximum_scroll);
            self.ach_scroll_manual = true;
            return;
        }
        let n = self.rows().len();
        if n == 0 {
            return;
        }
        let location = self.focus.min(n - 1) as i32 - i32::from(notches);
        self.set_focus(location.clamp(0, n as i32 - 1) as usize, amount, false);
    }

    fn set_ach_filter(&mut self, filter: AchievementFilter, amount: f64) {
        if self.ach_filter == filter {
            return;
        }
        self.ach_filter = filter;
        self.ach_scroll_px = 0.0;
        self.ach_scroll_manual = false;
        self.relayout();
        self.clamp_focus(amount, true);
    }

    fn edit_ach_settings(
        &mut self,
        amount: f64,
        host: &mut dyn OverlayHost,
        mutate: impl FnOnce(&mut AchievementSettingsView),
    ) {
        let mut following = self.achievements.settings;
        mutate(&mut following);
        following.volume = following.volume.min(100);
        if following == self.achievements.settings {
            return;
        }
        self.achievements.settings = following;
        let _ = host.set_achievement_settings(following);
        self.relayout();
        self.clamp_focus(amount, true);
    }

    fn ach_step_control(
        &mut self,
        control_index: usize,
        delta: i32,
        wrap: bool,
        amount: f64,
        host: &mut dyn OverlayHost,
    ) {
        match control_index {
            0 => self.edit_ach_settings(amount, host, |s| s.toasts = s.toasts.step(delta)),
            1 => self.edit_ach_settings(amount, host, |s| s.sound = !s.sound),
            2 => self.edit_ach_settings(amount, host, |s| {
                let current = i32::from(s.volume);
                let following = if wrap {
                    let stepped = ((current / 10) * 10) + delta * 10;
                    if stepped > 100 {
                        0
                    } else if stepped < 0 {
                        100
                    } else {
                        stepped
                    }
                } else {
                    (current + delta * 10).clamp(0, 100)
                };
                s.volume = following as u8;
            }),
            3 => self.edit_ach_settings(amount, host, |s| s.position = s.position.step(delta)),
            4 => self.edit_ach_settings(amount, host, |s| s.hide_secrets = !s.hide_secrets),
            5 => {
                if host.trigger_test_achievement_toast().is_ok() {
                    self.poll_achievements(amount, host);
                }
            }
            _ => {}
        }
    }

    pub fn export_focused(&self) -> bool {
        self.sheet_open && self.focus == self.export_slot()
    }

    fn step(
        &mut self,
        setting_id: SettingId,
        delta: i32,
        wrap: bool,
        amount: f64,
        host: &mut dyn OverlayHost,
    ) {
        if self.is_locked(setting_id) || row_disabled_reason(&self.settings, setting_id).is_some() {
            return;
        }
        let toggle = setting_id.spec().control == Control::Toggle;
        let v = if setting_id == SettingId::GraphicsPreset {
            self.preset_step(delta, wrap)
        } else {
            self.settings.stepped(setting_id, delta, wrap || toggle)
        };
        self.edit(setting_id, v, amount, host);
    }

    fn auto_fix(&mut self, amount: f64, host: &mut dyn OverlayHost) {
        let mut record = UndoRecord::default();
        for _ in 0..UNDO_MAX {
            let Some((identifier, v)) = self.truth().first_fix() else {
                break;
            };
            let setting = self.settings.get(identifier);
            match self.write(identifier, v, false, amount, host) {
                Ok(true) => {}
                Ok(false) => break,
                Err(_) => return,
            }
            record.push(identifier, setting, self.settings.get(identifier));
            self.flash[identifier.index()] = amount;
        }
        if record.is_empty() {
            return;
        }
        self.fixed = record;
        if self.notice.shown(amount) && matches!(self.notice.kind, ToastKind::SaveFailed(_)) {
            return;
        }
        self.undo = Some(record);
        self.notify(ToastKind::AutoFixed, UNDO_SECONDS, amount, host);
    }

    fn undo_fix(&mut self, amount: f64, host: &mut dyn OverlayHost) {
        let Some(record) = self.undo.take() else {
            return;
        };
        let mut restored = [(SettingId::Upscaler, 0); UNDO_MAX];
        let mut n = 0;
        let mut failed = false;
        for this_index in (0..record.len()).rev() {
            let Some((identifier, previous, _)) = record.get(this_index) else {
                continue;
            };
            if self
                .write(identifier, previous, false, amount, host)
                .is_err()
            {
                failed = true;
                break;
            }
            restored[n] = (identifier, previous);
            n += 1;
            self.flash[identifier.index()] = amount;
        }
        if n > 0 {
            host.undo_last(&restored[..n]);
        }
        if !failed
            && !(self.notice.shown(amount) && matches!(self.notice.kind, ToastKind::SaveFailed(_)))
        {
            self.notify(ToastKind::Undone, UNDONE_SECONDS, amount, host);
        }
    }

    fn later(&mut self, amount: f64) {
        let waiting = self.pending_restart();
        self.restart.later(waiting, &self.settings);
        self.clamp_focus(amount, false);
    }

    fn apply(&mut self, action: Action, amount: f64, host: &mut dyn OverlayHost) {
        match action {
            Action::ToggleSheet => {
                if self.sheet_open {
                    self.close_sheet(amount);
                } else {
                    self.open_from_menu(amount, host);
                }
            }
            Action::CycleHud => {
                let requested = HudMode::from_value(self.settings.get(SettingId::PerfHud));
                self.edit(SettingId::PerfHud, requested.next().value(), amount, host);
            }
            Action::Device(_) => {}
            _ if !self.sheet_open => {}
            Action::Hover { x, y } => {
                self.focus_visible = false;
                self.hover_at(x, y);
            }
            Action::Click { .. } => self.focus_visible = false,
            _ => {
                self.hover = None;
                self.focus_visible = true;
            }
        }
        match action {
            Action::ToggleSheet | Action::CycleHud | Action::Device(_) | Action::Hover { .. } => {}
            _ if !self.sheet_open => {}
            Action::Nav(folder) => self.nav(folder, amount, host),
            Action::Scroll(notches) => self.scroll(notches, amount),
            Action::Activate if self.typing => self.typing = false,
            Action::Activate => {
                if self.tab == Tab::Achievements {
                    if self.focus == 0 {
                        self.set_ach_filter(self.ach_filter.step(1), amount);
                    } else if self.focus >= self.ach_ctrl_base()
                        && self.focus < self.ach_ctrl_base() + ACH_CTRL_COUNT
                    {
                        let index = self.focus - self.ach_ctrl_base();
                        self.ach_step_control(index, 1, true, amount, host);
                    } else if self.exit_game_focused() {
                        self.exit_game(amount, host);
                    } else if self.bundle_focused() {
                        self.request_bug_bundle(amount, host);
                    } else if self.export_focused() {
                        self.export_preset(amount, host);
                    }
                } else {
                    match self.focused() {
                        Some(identifier) => self.step(identifier, 1, true, amount, host),
                        None if self.exit_game_focused() => self.exit_game(amount, host),
                        None if self.bundle_focused() => {
                            self.request_bug_bundle(amount, host);
                        }
                        None if self.export_focused() => self.export_preset(amount, host),
                        None if self.restart_banner_visible() => self.later(amount),
                        None => {}
                    }
                }
            }
            Action::Back if self.typing || self.found.is_some() => self.end_search(amount),
            Action::Back => self.close_sheet(amount),
            Action::Search => {
                if self.tab == Tab::Achievements {
                    self.set_tab(Tab::Graphics, amount);
                }
                self.typing = true;
            }
            Action::Type(c) => self.type_query(c, amount),
            Action::PrevTab => self.step_tab(-1, amount),
            Action::NextTab => self.step_tab(1, amount),
            Action::FixOrUndo => {
                if self.truth().first_fix().is_some() {
                    self.auto_fix(amount, host);
                } else if self.undo_available() {
                    self.undo_fix(amount, host);
                }
            }
            Action::ToggleMode => {
                let following = match self.view_mode {
                    ViewMode::Simple => ViewMode::Advanced,
                    ViewMode::Advanced => ViewMode::Simple,
                };
                self.set_view_mode(following, amount);
            }
            Action::Click { x, y, displayed } => self.click(x, y, displayed, amount, host),
        }
    }

    fn nav(&mut self, folder: Dir, amount: f64, host: &mut dyn OverlayHost) {
        let slots = self.focus_slots();
        match folder {
            Dir::Up if slots > 0 => self.set_focus((self.focus + slots - 1) % slots, amount, false),
            Dir::Down if slots > 0 => self.set_focus((self.focus + 1) % slots, amount, false),
            Dir::Right if self.export_focused() => {
                self.set_focus(self.bundle_slot(), amount, false)
            }
            Dir::Right if self.bundle_focused() => {
                self.set_focus(self.exit_game_slot(), amount, false)
            }
            Dir::Left if self.exit_game_focused() => {
                self.set_focus(self.bundle_slot(), amount, false)
            }
            Dir::Left if self.bundle_focused() => self.set_focus(self.export_slot(), amount, false),
            Dir::Left | Dir::Right => {
                let delta = if folder == Dir::Left { -1 } else { 1 };
                if self.tab == Tab::Achievements {
                    if self.focus == 0 {
                        self.set_ach_filter(self.ach_filter.step(delta), amount);
                    } else if self.focus >= self.ach_ctrl_base()
                        && self.focus < self.ach_ctrl_base() + ACH_CTRL_COUNT
                    {
                        let index = self.focus - self.ach_ctrl_base();
                        if index < 5 {
                            self.ach_step_control(index, delta, index != 2, amount, host);
                        }
                    }
                } else if let Some(identifier) = self.focused() {
                    self.step(
                        identifier,
                        delta,
                        identifier.spec().control != Control::Slider,
                        amount,
                        host,
                    );
                }
            }
            _ => {}
        }
    }

    fn hit(&self, x: f32, y: f32, displayed: Stamp) -> Option<Hit> {
        let shown = self
            .presented
            .filter(|this_presented| this_presented.stamp == displayed)?;
        self.hits
            .iter()
            .zip(self.hit_layout)
            .find(|(this_hit, layout)| this_hit.stamp() == displayed && *layout == self.layout)
            .and_then(|(m, _)| m.test(x, y, displayed, shown.drawn_mask))
    }

    fn hover_at(&mut self, x: f32, y: f32) {
        let row_end = node::ROW_BASE + SETTING_COUNT as u32;
        self.hover = self
            .presented
            .and_then(|this_presented| self.hit(x, y, this_presented.stamp))
            .filter(|hit| (node::ROW_BASE..row_end).contains(&hit.node))
            .map(|hit| SettingId::ALL[(hit.node - node::ROW_BASE) as usize])
            .and_then(|identifier| {
                self.rows()
                    .as_slice()
                    .iter()
                    .position(|&item| item == identifier)
            });
    }

    pub fn hovered(&self) -> Option<SettingId> {
        self.hover
            .and_then(|this_hover| self.rows().as_slice().get(this_hover).copied())
    }

    pub fn focus_ring_visible(&self) -> bool {
        self.focus_visible
    }

    pub fn fps_delta(&self) -> Option<f32> {
        let statistics = self.telemetry.stats();
        self.fps_base
            .filter(|(_, location)| self.now - location >= DELTA_SETTLE_S && statistics.samples > 0)
            .map(|(base, _)| statistics.fps - base)
    }

    fn click(&mut self, x: f32, y: f32, displayed: Stamp, amount: f64, host: &mut dyn OverlayHost) {
        if !self.sheet_open {
            return;
        }
        let Some(hit) = self.hit(x, y, displayed) else {
            return;
        };
        let row_end = node::ROW_BASE + SETTING_COUNT as u32;
        let tab_end = node::TAB_BASE + Tab::ALL.len() as u32;
        match hit.node {
            node::SCRIM => self.close_sheet(amount),
            node::MODE_SIMPLE => self.set_view_mode(ViewMode::Simple, amount),
            node::MODE_ADVANCED => self.set_view_mode(ViewMode::Advanced, amount),
            node::FIX if self.truth().first_fix().is_some() => self.auto_fix(amount, host),
            node::LATER if self.restart_banner_visible() => self.later(amount),
            node::UNDO if self.undo_available() => self.undo_fix(amount, host),
            node::EXPORT => self.export_preset(amount, host),
            node::BUG_BUNDLE => {
                self.request_bug_bundle(amount, host);
            }
            node::EXIT_GAME => self.exit_game(amount, host),
            node::ACH_FILTER_ALL => {
                self.set_focus(0, amount, false);
                self.set_ach_filter(AchievementFilter::All, amount);
            }
            node::ACH_FILTER_UNLOCKED => {
                self.set_focus(0, amount, false);
                self.set_ach_filter(AchievementFilter::Unlocked, amount);
            }
            node::ACH_FILTER_LOCKED => {
                self.set_focus(0, amount, false);
                self.set_ach_filter(AchievementFilter::Locked, amount);
            }
            node::ACH_CTRL_TOASTS => {
                self.set_focus(self.ach_ctrl_base(), amount, false);
                let delta = if hit.part == Part::StepLeft { -1 } else { 1 };
                self.ach_step_control(0, delta, true, amount, host);
            }
            node::ACH_CTRL_SOUND => {
                self.set_focus(self.ach_ctrl_base() + 1, amount, false);
                self.ach_step_control(1, 1, true, amount, host);
            }
            node::ACH_CTRL_VOLUME => {
                self.set_focus(self.ach_ctrl_base() + 2, amount, false);
                match hit.part {
                    Part::StepLeft => self.ach_step_control(2, -1, false, amount, host),
                    Part::StepRight => self.ach_step_control(2, 1, false, amount, host),
                    _ => self.ach_step_control(2, 1, true, amount, host),
                }
            }
            node::ACH_CTRL_POSITION => {
                self.set_focus(self.ach_ctrl_base() + 3, amount, false);
                let delta = if hit.part == Part::StepLeft { -1 } else { 1 };
                self.ach_step_control(3, delta, true, amount, host);
            }
            node::ACH_CTRL_SECRETS => {
                self.set_focus(self.ach_ctrl_base() + 4, amount, false);
                self.ach_step_control(4, 1, true, amount, host);
            }
            node::ACH_CTRL_TEST_TOAST => {
                self.set_focus(self.ach_ctrl_base() + 5, amount, false);
                self.ach_step_control(5, 1, true, amount, host);
            }
            this_node
                if (node::ACH_ROW_BASE..node::ACH_ROW_BASE + MAX_ACHIEVEMENTS as u32)
                    .contains(&this_node) =>
            {
                let row_index = (this_node - node::ACH_ROW_BASE) as usize;
                if row_index < self.ach_filtered_count() {
                    self.set_focus(1 + row_index, amount, false);
                }
            }
            this_node if (node::TAB_BASE..tab_end).contains(&this_node) => {
                let tab = Tab::ALL[(this_node - node::TAB_BASE) as usize];
                self.set_tab(tab, amount);
            }
            this_node if (node::ROW_BASE..row_end).contains(&this_node) => {
                let identifier = SettingId::ALL[(this_node - node::ROW_BASE) as usize];
                let Some(i) = self
                    .rows()
                    .as_slice()
                    .iter()
                    .position(|&item| item == identifier)
                else {
                    return;
                };
                self.set_focus(i, amount, false);
                match hit.part {
                    Part::StepLeft => self.step(identifier, -1, false, amount, host),
                    Part::StepRight => self.step(identifier, 1, false, amount, host),
                    Part::Toggle => self.step(identifier, 1, true, amount, host),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn boot_hint_pending(&self) -> bool {
        !self.hint_shown
            && self.pause == GamePauseState::Playing
            && self.live(SettingId::BootHint) == value::ON
    }

    /// Includes timers that can be armed while there is nothing to draw.
    pub fn needs_tick(&self) -> bool {
        !self.is_idle() || self.boot_hint_pending() || self.input.pending_deadline().is_some()
    }

    pub fn is_idle(&self) -> bool {
        let this_now = self.now;
        if !self.prewarm.idle(this_now) {
            return false;
        }
        if self.prewarm_only {
            return true;
        }
        !self.sheet_open
            && self.sheet.resting_at(0.0, this_now)
            && (self.hud_hidden || self.hud_vis.resting_at(0.0, this_now))
            && !self.hint.active(this_now)
            && !self.notice.active(this_now)
            && !self.ach_toast.active(this_now)
            && self.bundle_since.is_none()
    }

    fn flash_level(&self, setting_id: SettingId) -> f32 {
        let age = self.now - self.flash[setting_id.index()];
        if (0.0..FLASH_CUTOFF_S).contains(&age) {
            (-age / FLASH_DECAY_S).exp() as f32
        } else {
            0.0
        }
    }

    pub fn set_hud_hidden(&mut self, hidden: bool) {
        self.hud_hidden = hidden;
    }

    pub fn set_prewarm(&mut self, summary: PrewarmReport, amount: f64) {
        let t = amount.max(self.now);
        self.now = t;
        let instant = self.reduce_motion();
        self.prewarm.set(summary, t, instant);
    }

    pub fn set_prewarm_titles(&mut self, compiling: &str, loading: &str) {
        self.prewarm.set_titles(compiling, loading);
    }

    pub fn set_prewarm_only(&mut self, only: bool) {
        self.prewarm_only = only;
    }

    pub fn prewarm_report(&self) -> PrewarmReport {
        self.prewarm.latest()
    }

    pub fn prewarm_visible(&self) -> bool {
        !self.prewarm.idle(self.now)
    }

    pub fn view(&self) -> View {
        let this_now = self.now;
        let waiting = self.pending_restart();
        let mut spark = [0.0; SPARK_FRAMES];
        let spark_n = if self.settings.get(SettingId::PerfOverlayStyle) == value::PERF_STYLE_CLASSIC
        {
            self.telemetry.spark(&mut spark)
        } else {
            0
        };
        View {
            t: this_now,
            reduce_motion: self.reduce_motion(),
            settings: self.settings,
            effective: self.effective,
            locked: self.locked,
            lock_reasons: self.lock_reasons,
            clamped: self.clamped,
            display: self.display,
            sheet: if self.prewarm_only {
                0.0
            } else {
                self.sheet.value(this_now)
            },
            sheet_open: self.sheet_open && !self.prewarm_only,
            native_pause: self.pause == GamePauseState::NativePauseMenu,
            exit_confirm: self.exit_confirm,
            tab: self.tab,
            tab_pos: self.tab_pos.value(this_now),
            mode: self.view_mode,
            mode_pos: self.mode.value(this_now),
            rows: self.rows(),
            hover: self.hover,
            focus_visible: self.focus_visible,
            fps_delta: self.fps_delta(),
            focus: self.focus,
            focus_y: self.focus_y.value(this_now),
            flash: SettingId::ALL.map(|everything| self.flash_level(everything)),
            truth: self.truth(),
            saved_presets: self.saved_presets,
            custom_labels: self.custom_labels,
            query: self.query,
            searching: self.typing,
            pending: waiting,
            banner: self.restart_banner_visible(),
            spark,
            spark_n,
            hud_vis: if self.hud_hidden || self.prewarm_only {
                0.0
            } else {
                self.hud_vis.value(this_now).clamp(0.0, 1.0)
            },
            hud_morph: self.hud_morph.value(this_now),
            stats: self.telemetry.stats(),
            status: self.status,
            hint: if self.prewarm_only {
                0.0
            } else {
                self.hint.level(this_now)
            },
            notice: if self.prewarm_only {
                0.0
            } else {
                self.notice.level(this_now)
            },
            notice_kind: self.notice.kind,
            undo_live: self.undo_available(),
            fixed: self.fixed,
            device: self.device(),
            prewarm: self.prewarm.view(this_now, self.reduce_motion()),
            achievements_enabled: self.achievements_enabled(),
            ach_filter: self.ach_filter,
            ach_scroll_px: self.ach_scroll_px,
            ach_scroll_manual: self.ach_scroll_manual,
            ach_toast: self.ach_toast.current,
            ach_toast_level: if self.prewarm_only {
                0.0
            } else {
                self.ach_toast.level(this_now)
            },
            footer_slot_base: self.footer_slot_base(),
        }
    }

    pub fn build(
        &mut self,
        packet: &mut FramePacket,
        contents: &mut TextSystem,
        specification: OutputSpec,
        revision: u64,
    ) -> Result<u32, PacketError> {
        check_spec(specification)?;
        if self.last_spec != Some(specification) {
            self.last_spec = Some(specification);
            self.relayout();
        }
        packet.reset(specification, revision);
        let mut error = None;
        if !self.is_idle() {
            contents.set_scale(ui_scale(specification.width, specification.height));
            let resource_view = self.view();
            let mut painter = Painter::new(packet, contents);
            paint::overlay_with_achievements(
                &mut painter,
                &resource_view,
                Some(&self.achievements),
            );
            error = painter
                .error()
                .or((painter.depth() != 0).then_some(PacketError::ClipDepth));
        }
        packet.finish();
        packet.set_atlas_generation(contents.atlas().generation());
        if let Some(this_error) = error {
            return Err(this_error);
        }
        packet.validate(specification)?;
        let slot = self.free_hit_slot();
        let retained = &mut self.hits[slot];
        retained.reset(packet.hits().stamp());
        self.hit_layout[slot] = 0;
        for item in packet.hits().iter() {
            retained.set_slot(item.slot);
            retained.push(item.node, item.part, item.rect, item.clip)?;
        }
        self.hit_layout[slot] = self.layout;
        self.latest_hits = slot;
        self.next_hits = (slot + 1) % HIT_HISTORY;
        Ok(packet.slot_mask())
    }

    fn free_hit_slot(&self) -> usize {
        let on_screen = |number: usize| {
            self.hit_layout[number] != 0
                && self
                    .presented
                    .is_some_and(|this_presented| this_presented.stamp == self.hits[number].stamp())
        };
        (0..HIT_HISTORY)
            .map(|index| (self.next_hits + index) % HIT_HISTORY)
            .find(|&item| !on_screen(item))
            .unwrap_or(self.next_hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::BundleNotice;
    use crate::input::{InputKind, Key, PadButton, PadFamily, Verdict};
    use crate::showcase::{RecordingHost, display_4k};
    use crate::truth::Status;
    use velo_settings_core::pipeline::{GpuVendor, NvidiaArch, PipelineIntent, SystemCaps};
    use velo_ui::hits::Hit;
    use velo_ui::primitives::{Kind, Rect, Shape};

    const SPEC: OutputSpec = OutputSpec::new(1920, 1080, 1);
    const SPEC_4K: OutputSpec = OutputSpec::new(3840, 2160, 1);

    struct Rig {
        shell: OverlayShell,
        host: RecordingHost,
        packet: FramePacket,
        text: TextSystem,
        revision: u64,
        t: f64,
        spec: OutputSpec,
    }

    impl Rig {
        fn with_spec(boot: Settings, specification: OutputSpec) -> Self {
            Self {
                shell: OverlayShell::new(boot, display_4k(), 0.0),
                host: RecordingHost::default(),
                packet: FramePacket::with_capacity(),
                text: TextSystem::new(),
                revision: 0,
                t: 0.0,
                spec: specification,
            }
        }

        fn new(boot: Settings) -> Self {
            Self::with_spec(boot, SPEC)
        }

        fn quiet_boot() -> Settings {
            Settings::defaults()
                .with(SettingId::BootHint, value::OFF)
                .with(SettingId::PerfHud, value::HUD_OFF)
        }

        fn quiet() -> Self {
            Self::new(Self::quiet_boot())
        }

        fn advance(&mut self, dt: f64) {
            self.t += dt;
            self.shell.tick(self.t, &mut self.host);
        }

        fn build_unpresented(&mut self) -> u32 {
            self.revision += 1;
            self.shell
                .build(&mut self.packet, &mut self.text, self.spec, self.revision)
                .expect("packet")
        }

        fn build(&mut self) -> u32 {
            let bit_mask = self.build_unpresented();
            self.shell.presented(self.packet.stamp(), bit_mask);
            bit_mask
        }

        fn key(&mut self, lookup_key: Key) -> Verdict {
            let press_result = self.press(lookup_key, true);
            self.press(lookup_key, false);
            press_result
        }

        fn press(&mut self, lookup_key: Key, down: bool) -> Verdict {
            self.send(InputKind::Key {
                key: lookup_key,
                down,
            })
            .verdict
        }

        fn pad(&mut self, button: PadButton) {
            for down in [true, false] {
                self.pad_edge(button, down);
            }
        }

        fn pad_edge(&mut self, button: PadButton, down: bool) -> Verdict {
            self.send(InputKind::Pad {
                button,
                down,
                family: PadFamily::Xbox,
            })
            .verdict
        }

        fn send(&mut self, category: InputKind) -> Routed {
            self.shell.handle(
                InputEvent {
                    t: self.t,
                    kind: category,
                },
                &mut self.host,
            )
        }

        fn row_hit(&self, setting_id: SettingId, piece: Part) -> Rect {
            let node = node::ROW_BASE + setting_id.index() as u32;
            self.shell
                .hit_map()
                .iter()
                .find(|item| item.node == node && item.part == piece)
                .unwrap_or_else(|| panic!("no {piece:?} hit for {setting_id:?}"))
                .rect
        }

        fn hit_center(&self, node: u32, piece: Option<Part>) -> (f32, f32) {
            let hit_map_result = self
                .shell
                .hit_map()
                .iter()
                .find(|item| {
                    item.node == node && piece.is_none_or(|this_part| item.part == this_part)
                })
                .unwrap_or_else(|| panic!("no hit for node {node}"));
            (
                hit_map_result.rect.x + hit_map_result.rect.w * 0.5,
                hit_map_result.rect.y + hit_map_result.rect.h * 0.5,
            )
        }

        fn arrows(&self, setting_id: SettingId) -> ((f32, f32), (f32, f32)) {
            let table_row = self.row_hit(setting_id, Part::Label);
            let center = |shape: Shape| {
                let located: Vec<(f32, f32)> = self
                    .packet
                    .quads()
                    .iter()
                    .filter(|item| item.kind() == Kind::Solid && item.shape == shape as u8)
                    .map(|item| {
                        (
                            (item.rect[0] + item.rect[2]) * 0.5,
                            (item.rect[1] + item.rect[3]) * 0.5,
                        )
                    })
                    .filter(|&(item, this_item)| table_row.contains(item, this_item))
                    .collect();
                assert_eq!(located.len(), 1, "{setting_id:?} {shape:?}: {located:?}");
                located[0]
            };
            (center(Shape::TriangleLeft), center(Shape::TriangleRight))
        }

        fn click(&mut self, location: (f32, f32), displayed: Stamp) -> Verdict {
            let pointer_result = self.pointer(location, displayed, true);
            self.pointer(location, displayed, false);
            pointer_result
        }

        fn pointer(&mut self, location: (f32, f32), displayed: Stamp, down: bool) -> Verdict {
            self.send(InputKind::PointerButton {
                x: location.0,
                y: location.1,
                down,
                displayed,
            })
            .verdict
        }

        fn focus(&mut self, setting_id: SettingId) {
            if !self.shell.rows().as_slice().contains(&setting_id) {
                self.shell.set_tab(setting_id.spec().home, self.t);
            }
            let position_result = self
                .shell
                .rows()
                .as_slice()
                .iter()
                .position(|&item| item == setting_id)
                .unwrap_or_else(|| panic!("{setting_id:?} is not on {:?}", self.shell.tab()));
            self.shell.set_focus(position_result, self.t, true);
        }

        fn open_settled(&mut self) -> Stamp {
            self.key(Key::F10);
            self.advance(1.0);
            self.build();
            self.packet.stamp()
        }

        fn assert_closed_gate(&mut self) {
            assert!(self.shell.is_idle());
            assert_eq!(self.build(), 0);
            assert!(self.packet.quads().is_empty());
            assert!(self.packet.glass().is_empty());
            assert!(self.packet.hits().is_empty());
            assert!(self.shell.hit_map().is_empty());
        }
    }

    fn typed(rig: &mut Rig, contents: &str) {
        for byte in contents.bytes() {
            rig.key(match byte {
                b'm' => Key::M,
                b'x' => Key::X,
                this_byte => Key::Other(this_byte.to_ascii_uppercase()),
            });
        }
    }

    #[test]
    fn raw_engine_rows_list_only_while_raw_engine_tweaks_is_on() {
        let mut quiet_result = Rig::quiet();
        quiet_result.open_settled();
        quiet_result.key(Key::M);
        quiet_result.focus(SettingId::RawTweaks);
        assert!(
            !quiet_result
                .shell
                .rows()
                .as_slice()
                .iter()
                .any(|identifier| identifier.is_raw())
        );
        quiet_result.key(Key::Enter);
        assert!(quiet_result.shell.settings().is_on(SettingId::RawTweaks));
        assert_eq!(
            quiet_result.host.applied.last(),
            Some(&(SettingId::RawTweaks, value::ON, When::Now))
        );
        let raw_value = quiet_result
            .shell
            .rows()
            .as_slice()
            .iter()
            .filter(|identifier| identifier.is_raw())
            .count();
        assert_eq!(
            raw_value,
            velo_settings_core::registry::RAW_BLOCK_REGISTRY.len()
        );
        quiet_result.key(Key::Enter);
        assert!(
            !quiet_result
                .shell
                .rows()
                .as_slice()
                .iter()
                .any(|identifier| identifier.is_raw())
        );
    }

    #[test]
    fn slash_search_lists_rows_from_every_tab_and_tier_and_escape_clears_before_closing() {
        let mut quiet_result = Rig::quiet();
        quiet_result.open_settled();
        let chosen_mode = quiet_result.shell.view_mode();
        quiet_result.key(Key::Other(0xBF));
        typed(&mut quiet_result, "water");
        assert_eq!(quiet_result.shell.view().query.as_str(), "water");
        assert!(quiet_result.shell.view().searching);
        assert_eq!(
            quiet_result.shell.view_mode(),
            chosen_mode,
            "typing never toggles the view"
        );
        let table_rows = quiet_result.shell.rows();
        for identifier in [SettingId::WaterQuality, SettingId::WaterDisturberOrder] {
            assert!(
                table_rows.as_slice().contains(&identifier),
                "{identifier:?} in {:?}",
                table_rows.as_slice()
            );
        }
        assert!(
            !table_rows
                .as_slice()
                .iter()
                .any(|table_row| table_row.is_raw()),
            "raw rows wait for Raw Engine Tweaks"
        );
        quiet_result.key(Key::Other(BACKSPACE));
        assert_eq!(quiet_result.shell.view().query.as_str(), "wate");
        quiet_result.key(Key::Enter);
        assert!(!quiet_result.shell.view().searching);
        assert_eq!(quiet_result.shell.view().query.as_str(), "wate");
        quiet_result.key(Key::Escape);
        assert!(
            quiet_result.shell.view().sheet_open,
            "the first Esc only clears the search"
        );
        assert_eq!(quiet_result.shell.view().query.as_str(), "");
        assert_eq!(
            quiet_result.shell.rows(),
            Rows::for_view(
                quiet_result.shell.tab(),
                chosen_mode == ViewMode::Advanced,
                false
            )
        );
        quiet_result.key(Key::Escape);
        assert!(!quiet_result.shell.view().sheet_open);
    }

    #[test]
    fn beer_rr_shows_the_combo_and_preserves_an_existing_rt_mode() {
        for (initial, selected) in [
            (value::RT_STOCK, value::RT_CRISP),
            (value::RT_MAX, value::RT_MAX),
        ] {
            let mut rig = Rig::new(Rig::quiet_boot().with(SettingId::RtQuality, initial));
            rig.open_settled();
            rig.focus(SettingId::RrRaw);
            rig.host.holds.extend([
                (SettingId::Upscaler, value::UPSCALER_DLSS_RR),
                (SettingId::RayReconstruction, value::ON),
                (SettingId::RtQuality, selected),
            ]);

            for expected in [value::ON, value::OFF] {
                rig.key(if expected == value::ON {
                    Key::Right
                } else {
                    Key::Left
                });
                let settings = rig.shell.settings();
                assert_eq!(settings.get(SettingId::RrRaw), expected);
                assert_eq!(settings.get(SettingId::Upscaler), value::UPSCALER_DLSS_RR);
                assert_eq!(settings.get(SettingId::RayReconstruction), value::ON);
                assert_eq!(settings.get(SettingId::RtQuality), selected);
                if expected == value::ON {
                    assert_eq!(rig.host.toasts.last(), Some(&ToastKind::BeerRrEnabled));
                }
            }
            assert_eq!(
                rig.host.persisted,
                [
                    (SettingId::RrRaw, value::ON),
                    (SettingId::RrRaw, value::OFF)
                ],
            );
        }
    }

    #[test]
    fn search_reaches_raw_engine_fields_once_raw_engine_tweaks_is_on() {
        let mut rig = Rig::new(Rig::quiet_boot().with(SettingId::RawTweaks, value::ON));
        rig.open_settled();
        rig.key(Key::Other(0xBF));
        typed(&mut rig, "mirror");
        assert!(
            rig.shell
                .rows()
                .as_slice()
                .contains(&SettingId::RawMirrorQuality),
            "{:?}",
            rig.shell.rows().as_slice()
        );
    }

    #[test]
    fn the_graphics_preset_steps_over_empty_saved_slots_and_shows_saved_names() {
        let mut quiet_result = Rig::quiet();
        quiet_result.host.saved = [Some("Mine"), None, Some("Theirs"), None];
        quiet_result.open_settled();
        quiet_result.focus(SettingId::GraphicsPreset);
        let mut visited = Vec::new();
        for _ in 0..8 {
            quiet_result.key(Key::Right);
            visited.push(quiet_result.shell.settings().get(SettingId::GraphicsPreset));
        }
        assert_eq!(visited, [1, 2, 3, 4, 5, 6, 8, 0]);
        assert_eq!(
            quiet_result.shell.view().saved_presets[2]
                .map(|name| name.as_str().to_owned())
                .as_deref(),
            Some("Theirs")
        );
        quiet_result.key(Key::Left);
        assert_eq!(
            quiet_result.shell.settings().get(SettingId::GraphicsPreset),
            8
        );
    }

    #[test]
    fn any_edit_reads_the_preset_back_so_a_broken_template_shows_custom() {
        let mut rig = Rig::new(Rig::quiet_boot().with(SettingId::GraphicsPreset, 2));
        rig.open_settled();
        rig.host.holds.push((SettingId::GraphicsPreset, 0));
        rig.focus(SettingId::Upscaler);
        rig.key(Key::Right);
        assert_eq!(rig.shell.settings().get(SettingId::GraphicsPreset), 0);
    }

    #[test]
    fn loading_a_template_takes_every_value_the_host_now_holds() {
        let mut quiet_result = Rig::quiet();
        quiet_result.open_settled();
        assert_ne!(
            quiet_result.shell.settings().get(SettingId::Upscaler),
            value::UPSCALER_OFF
        );
        let loaded = quiet_result
            .shell
            .settings()
            .with(SettingId::GraphicsPreset, 1)
            .with(SettingId::Upscaler, value::UPSCALER_OFF);
        quiet_result.host.held = Some(loaded);
        quiet_result.focus(SettingId::GraphicsPreset);
        quiet_result.key(Key::Right);
        assert_eq!(
            quiet_result.host.persisted.last(),
            Some(&(SettingId::GraphicsPreset, 1))
        );
        assert_eq!(*quiet_result.shell.settings(), loaded);
    }

    #[test]
    fn the_closed_gate_is_empty_before_and_after_a_full_open_close_cycle() {
        let mut quiet_result = Rig::quiet();
        quiet_result.advance(0.016);
        quiet_result.assert_closed_gate();
        quiet_result.key(Key::F10);
        quiet_result.advance(0.3);
        assert_ne!(quiet_result.build(), 0);
        assert!(!quiet_result.packet.glass().is_empty());
        quiet_result.key(Key::F9);
        quiet_result.advance(0.3);
        quiet_result.build();
        quiet_result.key(Key::Escape);
        quiet_result.key(Key::F9);
        quiet_result.key(Key::F9);
        assert_eq!(quiet_result.shell.hud_mode(), HudMode::Off);
        quiet_result.advance(0.05);
        assert!(!quiet_result.shell.is_idle());
        quiet_result.advance(3.0);
        quiet_result.assert_closed_gate();
    }

    #[test]
    fn keyboard_and_pad_wrap_focus_but_wheel_stops_at_the_edge() {
        let mut quiet_result = Rig::quiet();
        quiet_result.open_settled();
        quiet_result.shell.set_focus(0, quiet_result.t, true);
        quiet_result.shell.scroll(1, quiet_result.t);
        assert_eq!(quiet_result.shell.focus, 0);
        quiet_result.key(Key::Up);
        assert_eq!(
            quiet_result.shell.focus,
            quiet_result.shell.exit_game_slot()
        );
        quiet_result.key(Key::Down);
        assert_eq!(quiet_result.shell.focus, 0);
        quiet_result.pad(PadButton::DpadUp);
        assert_eq!(
            quiet_result.shell.focus,
            quiet_result.shell.focus_slots() - 1
        );
        quiet_result.pad(PadButton::DpadDown);
        assert_eq!(quiet_result.shell.focus, 0);
    }

    #[test]
    fn arrows_cycle_choices_and_stop_at_both_slider_ends() {
        for identifier in [SettingId::Refresh, SettingId::Sharpening] {
            let latest = identifier.spec().options.len() as u16 - 1;
            for (begin, lookup_key, wrapped) in [(0, Key::Left, latest), (latest, Key::Right, 0)] {
                let mut rig = Rig::new(Rig::quiet_boot().with(identifier, begin));
                rig.open_settled();
                rig.focus(identifier);
                rig.key(lookup_key);
                let expected = if identifier.spec().control == Control::Slider {
                    begin
                } else {
                    wrapped
                };
                assert_eq!(
                    rig.shell.settings.get(identifier),
                    expected,
                    "{identifier:?} {lookup_key:?}"
                );
            }
        }
    }

    #[test]
    fn fresh_settings_show_the_compact_hud() {
        let mut rig = Rig::new(Settings::defaults());
        assert_eq!(rig.shell.hud_mode(), HudMode::Compact);
        assert_ne!(rig.build() & velo_ui::primitives::SLOT_CORNER, 0);
    }

    #[test]
    fn the_boot_hint_shows_once_and_fades_at_four_seconds() {
        let mut rig = Rig::new(Settings::defaults().with(SettingId::PerfHud, value::HUD_OFF));
        rig.shell.set_pause_state(GamePauseState::Loading, 0.0);
        assert!(!rig.shell.needs_tick());
        rig.shell.set_pause_state(GamePauseState::Playing, 0.0);
        assert!(rig.shell.is_idle() && rig.shell.needs_tick());
        rig.advance(0.016);
        assert!(rig.shell.hint_visible());
        assert!(rig.shell.needs_tick());
        assert_eq!(rig.host.toasts, vec![ToastKind::BootHint]);
        rig.advance(3.9);
        assert!(rig.shell.hint_visible());
        assert_eq!(rig.build(), velo_ui::primitives::SLOT_TOP);
        rig.advance(0.2);
        assert!(!rig.shell.hint_visible());
        assert_eq!(rig.shell.toast_state(), ToastState::Visible);
        rig.advance(2.0);
        assert_eq!(rig.shell.toast_state(), ToastState::Hidden);
        rig.shell.set_pause_state(GamePauseState::Loading, rig.t);
        rig.shell.set_pause_state(GamePauseState::Playing, rig.t);
        rig.advance(0.5);
        assert!(!rig.shell.hint_visible());
        assert_eq!(rig.host.toasts.len(), 1);
        assert!(!rig.shell.needs_tick());
        rig.assert_closed_gate();
    }

    #[test]
    fn a_closed_sheet_ticks_until_a_notice_finishes_fading() {
        let mut quiet_result = Rig::quiet();
        assert!(!quiet_result.shell.needs_tick());
        quiet_result.shell.notify(
            ToastKind::Undone,
            1.0,
            quiet_result.t,
            &mut quiet_result.host,
        );
        assert!(quiet_result.shell.needs_tick());
        quiet_result.advance(0.5);
        assert_eq!(quiet_result.shell.toast_state(), ToastState::Visible);
        quiet_result.advance(0.6);
        assert!(quiet_result.shell.needs_tick());
        quiet_result.advance(3.0);
        assert_eq!(quiet_result.shell.toast_state(), ToastState::Hidden);
        assert!(!quiet_result.shell.needs_tick());
    }

    #[test]
    fn the_native_pause_menu_takes_over_from_the_sheet_without_a_panel() {
        let mut quiet_result = Rig::quiet();
        quiet_result.key(Key::F10);
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Open);
        quiet_result
            .shell
            .set_pause_state(GamePauseState::NativePauseMenu, quiet_result.t);
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Closed);
        quiet_result.advance(1.5);
        assert_eq!(quiet_result.build(), 0);
        assert_eq!(quiet_result.key(Key::Escape), Verdict::Pass);
        assert_eq!(quiet_result.key(Key::Enter), Verdict::Pass);
        quiet_result.key(Key::F10);
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Open);
        quiet_result
            .shell
            .set_pause_state(GamePauseState::Cutscene, quiet_result.t);
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Closed);
        assert_eq!(quiet_result.key(Key::F10), Verdict::Pass);
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Closed);
    }

    #[test]
    fn f10_opens_the_fallback_and_esc_and_b_return_to_native_pause() {
        let mut quiet_result = Rig::quiet();
        quiet_result
            .shell
            .set_pause_state(GamePauseState::NativePauseMenu, quiet_result.t);
        quiet_result.advance(2.0);
        assert_eq!(quiet_result.build(), 0);
        let displayed = quiet_result.packet.stamp();
        assert_eq!(quiet_result.click((5.0, 5.0), displayed), Verdict::Pass);
        assert_eq!(quiet_result.key(Key::F10), Verdict::Consume);
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Open);
        assert_eq!(
            quiet_result.shell.pause_state(),
            GamePauseState::NativePauseMenu
        );
        assert!(quiet_result.shell.view().native_pause);
        assert_eq!(quiet_result.shell.tab(), Tab::Graphics);
        assert_eq!(quiet_result.key(Key::Escape), Verdict::Consume);
        assert_eq!(quiet_result.key(Key::F10), Verdict::Consume);
        quiet_result.pad(PadButton::B);
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Closed);
        quiet_result.key(Key::F10);
        quiet_result.send(InputKind::FocusLost);
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Closed);
    }

    #[test]
    fn screenshot_completion_toasts_with_the_sheet_closed() {
        use crate::{host::ScreenshotNotice, line::Line};

        let mut quiet_result = Rig::quiet();
        let notice = ScreenshotNotice::Saved(Line::format(format_args!("screenshots/example.png")));
        quiet_result.host.shot_done = Some(notice);
        quiet_result.advance(0.2);
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Closed);
        assert_eq!(
            quiet_result.shell.view().notice_kind,
            ToastKind::Screenshot(notice)
        );
        assert_eq!(quiet_result.host.toasts, [ToastKind::Screenshot(notice)]);
        quiet_result.advance(bundle::TOAST_S + 1.0);
        quiet_result.assert_closed_gate();
    }

    #[test]
    fn the_pause_menu_chord_hands_the_forwarded_select_release_back_to_the_game() {
        let mut quiet_result = Rig::quiet();
        quiet_result
            .shell
            .set_pause_state(GamePauseState::NativePauseMenu, quiet_result.t);
        assert_eq!(
            quiet_result.pad_edge(PadButton::Select, true),
            Verdict::Pass
        );
        quiet_result.t += 0.05;
        assert_eq!(
            quiet_result.pad_edge(PadButton::Start, true),
            Verdict::Consume
        );
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Open);
        quiet_result.t += 0.2;
        assert_eq!(
            quiet_result.pad_edge(PadButton::Select, false),
            Verdict::Pass
        );
        assert_eq!(
            quiet_result.pad_edge(PadButton::Start, false),
            Verdict::Consume
        );
        assert!(!quiet_result.shell.input().game_holds_anything());
    }

    #[test]
    fn f9_cycles_the_hud_through_the_single_write_path() {
        let mut quiet_result = Rig::quiet();
        let mut visited = Vec::new();
        for _ in 0..3 {
            quiet_result.key(Key::F9);
            visited.push(quiet_result.shell.hud_mode());
        }
        assert_eq!(visited, [HudMode::Compact, HudMode::Expanded, HudMode::Off]);
        let writes: Vec<_> = quiet_result
            .host
            .applied
            .iter()
            .filter(|this_applied| this_applied.0 == SettingId::PerfHud)
            .map(|this_applied| this_applied.1)
            .collect();
        assert_eq!(writes, [1, 2, 0]);
        assert_eq!(quiet_result.host.persisted.len(), 3);
    }

    #[test]
    fn auto_fix_repairs_flashes_and_undo_restores_through_the_host() {
        let boot = Rig::quiet_boot()
            .with(SettingId::RayReconstruction, value::ON)
            .with(SettingId::Upscaler, 1);
        let mut rig = Rig::new(boot);
        rig.key(Key::F10);
        assert_eq!(
            rig.shell.truth().first().map(|(f, _)| f),
            Some(Feature::RayReconstruction)
        );
        rig.key(Key::X);
        assert!(rig.shell.truth().is_empty());
        assert_eq!(
            rig.shell.settings().get(SettingId::Upscaler),
            value::UPSCALER_DLSS
        );
        assert_eq!(
            rig.shell.settings().get(SettingId::RayReconstruction),
            value::ON
        );
        assert!(rig.shell.flash_level(SettingId::Upscaler) > 0.99);
        assert!(rig.shell.undo_available());
        assert_eq!(rig.host.toasts, vec![ToastKind::AutoFixed]);
        rig.advance(0.5);
        assert!(rig.shell.flash_level(SettingId::Upscaler) < 0.3);
        rig.key(Key::X);
        assert_eq!(
            rig.shell.truth().first().map(|(f, _)| f),
            Some(Feature::RayReconstruction)
        );
        assert_eq!(rig.host.undone, vec![vec![(SettingId::Upscaler, 1)]]);
        assert_eq!(
            rig.host.toasts,
            vec![ToastKind::AutoFixed, ToastKind::Undone]
        );
        assert!(!rig.shell.undo_available());
    }

    #[test]
    fn auto_fix_clears_every_blocked_feature_in_one_press() {
        let boot = Rig::quiet_boot()
            .with(SettingId::RayReconstruction, value::ON)
            .with(SettingId::Upscaler, 1)
            .with(SettingId::Hdr, value::ON);
        let mut rig = Rig::new(boot);
        rig.host.caps = Some(SystemCaps {
            hdr_capable: false,
            ..crate::showcase::rtx_50_caps()
        });
        rig.key(Key::F10);
        assert_eq!(rig.shell.truth().count(), 2);
        rig.key(Key::X);
        assert!(rig.shell.truth().is_empty());
        assert_eq!(rig.shell.settings().get(SettingId::Hdr), value::OFF);
        rig.key(Key::X);
        assert_eq!(rig.shell.truth().count(), 2);
        assert_eq!(rig.shell.settings(), &boot);
    }

    #[test]
    fn an_adjusted_feature_shows_a_card_without_a_fix_and_x_stays_undo_only() {
        let boot = Rig::quiet_boot()
            .with(SettingId::Vsync, value::ON)
            .with(SettingId::FrameGen, value::FG_3X);
        let mut rig = Rig::new(boot);
        rig.host.caps = Some(SystemCaps {
            refresh_hz: Some(60),
            ..crate::showcase::rtx_50_caps()
        });
        rig.open_settled();
        let truth = rig.shell.truth();
        assert!(
            matches!(truth.status(Feature::FrameGen), Status::Adjusted(_)),
            "{truth:?}"
        );
        assert_eq!(truth.first_fix(), None);
        assert!(truth.involves(SettingId::FrameGen));
        rig.build();
        assert!(rig.packet.hits().iter().all(|item| item.node != node::FIX));
        rig.key(Key::X);
        assert_eq!(rig.shell.settings(), &boot);
        assert!(rig.host.persisted.is_empty());
    }

    #[test]
    fn without_a_host_pipeline_no_feature_is_flagged() {
        let boot = Rig::quiet_boot()
            .with(SettingId::RayReconstruction, value::ON)
            .with(SettingId::Upscaler, 1);
        let mut rig = Rig::new(boot);
        rig.host.no_pipeline = true;
        rig.key(Key::F10);
        assert!(rig.shell.truth().is_empty());
        rig.key(Key::X);
        assert_eq!(rig.shell.settings(), &boot);
    }

    #[test]
    fn a_locked_row_keeps_its_feature_flagged_but_offers_no_fix() {
        let boot = Rig::quiet_boot()
            .with(SettingId::RayReconstruction, value::ON)
            .with(SettingId::Upscaler, 1)
            .with(SettingId::Reflex, 0);
        let mut rig = Rig::new(boot);
        rig.host.caps = Some(SystemCaps {
            gpu_vendor: GpuVendor::Amd,
            nvidia_arch: NvidiaArch::None,
            ..crate::showcase::rtx_50_caps()
        });
        rig.host.fixed = vec![SettingId::RayReconstruction];
        rig.host.intent = Some(PipelineIntent {
            ray_reconstruction: true,
            ..PipelineIntent::default()
        });
        rig.key(Key::F10);
        let truth = rig.shell.truth();
        assert!(
            matches!(
                truth.status(Feature::RayReconstruction),
                Status::Blocked { fix: None, .. }
            ),
            "{truth:?}"
        );
        rig.key(Key::X);
        assert_eq!(rig.shell.settings(), &boot);
    }

    #[test]
    fn a_manual_edit_after_auto_fix_retires_the_undo_and_keeps_the_toast_honest() {
        let boot = Rig::quiet_boot()
            .with(SettingId::FrameGen, value::FG_2X)
            .with(SettingId::StreamlineFg, 1);
        let mut rig = Rig::new(boot);
        rig.key(Key::F10);
        rig.key(Key::X);
        assert_eq!(rig.shell.settings().get(SettingId::FrameGen), value::FG_OFF);
        assert!(rig.shell.undo_available());
        rig.focus(SettingId::FrameGen);
        rig.key(Key::Right);
        assert_eq!(rig.shell.settings().get(SettingId::FrameGen), value::FG_2X);
        assert!(!rig.shell.undo_available());
        assert!(!rig.shell.view().undo_live);
        let undone = rig.host.undone.len();
        rig.key(Key::X);
        assert_eq!(rig.shell.settings().get(SettingId::FrameGen), value::FG_OFF);
        assert_eq!(rig.host.undone.len(), undone);
        let view_result = rig.shell.view();
        assert_eq!(view_result.notice_kind, ToastKind::AutoFixed);
        assert_eq!(
            view_result.fixed.get(0),
            Some((SettingId::FrameGen, value::FG_2X, value::FG_OFF))
        );
    }

    #[test]
    fn closing_the_sheet_hides_undo_and_x_reaches_the_game() {
        let boot = Rig::quiet_boot()
            .with(SettingId::RayReconstruction, value::ON)
            .with(SettingId::Upscaler, 1);
        let mut rig = Rig::new(boot);
        rig.key(Key::F10);
        rig.key(Key::X);
        assert!(rig.shell.undo_available());
        rig.key(Key::Escape);
        assert_eq!(rig.shell.sheet_state(), SheetState::Closed);
        assert!(!rig.shell.undo_available());
        assert!(!rig.shell.view().undo_live);
        assert_eq!(rig.key(Key::X), Verdict::Pass);
        assert!(rig.host.undone.is_empty());
        assert_eq!(
            rig.shell.settings().get(SettingId::Upscaler),
            value::UPSCALER_DLSS
        );
    }

    #[test]
    fn the_restart_banner_tracks_running_values_and_respects_later() {
        let mut quiet_result = Rig::quiet();
        quiet_result.key(Key::F10);
        quiet_result.shell.set_tab(Tab::DisplayHdr, quiet_result.t);
        quiet_result.focus(SettingId::RtQuality);
        quiet_result.key(Key::Right);
        assert_eq!(quiet_result.shell.pending_restart().count(), 1);
        assert!(quiet_result.shell.restart_banner_visible());
        quiet_result.key(Key::Left);
        assert!(quiet_result.shell.pending_restart().is_empty());
        assert!(!quiet_result.shell.restart_banner_visible());
        quiet_result.key(Key::Right);
        quiet_result.advance(0.5);
        quiet_result.build();
        let later = quiet_result.hit_center(node::LATER, None);
        let timestamp = quiet_result.packet.stamp();
        quiet_result.click(later, timestamp);
        assert!(!quiet_result.shell.restart_banner_visible());
        assert_eq!(quiet_result.shell.pending_restart().count(), 1);
    }

    #[test]
    fn a_host_that_cannot_apply_live_downgrades_the_badge_and_counts_as_a_restart() {
        let mut quiet_result = Rig::quiet();
        quiet_result.host.force_restart = Some(SettingId::Hdr);
        quiet_result.key(Key::F10);
        quiet_result.shell.set_tab(Tab::DisplayHdr, quiet_result.t);
        quiet_result.focus(SettingId::Hdr);
        quiet_result.key(Key::Enter);
        assert_eq!(quiet_result.shell.effective(SettingId::Hdr), When::Start);
        assert!(
            quiet_result
                .shell
                .pending_restart()
                .contains(SettingId::Hdr)
        );
    }

    #[test]
    fn a_live_value_put_back_to_boot_is_pending_once_the_host_downgrades_it() {
        let boot = Rig::quiet_boot().with(SettingId::Sharpening, 1);
        let mut rig = Rig::new(boot);
        rig.key(Key::F10);
        rig.focus(SettingId::Sharpening);
        rig.key(Key::Right);
        assert_eq!(rig.shell.settings().get(SettingId::Sharpening), 2);
        assert_eq!(rig.shell.effective(SettingId::Sharpening), When::Now);
        assert!(rig.shell.pending_restart().is_empty());
        rig.host.force_restart = Some(SettingId::Sharpening);
        rig.key(Key::Left);
        assert_eq!(rig.shell.settings().get(SettingId::Sharpening), 1);
        assert_eq!(rig.shell.effective(SettingId::Sharpening), When::Start);
        assert_eq!(rig.shell.pending_restart().count(), 1);
        assert!(rig.shell.pending_restart().contains(SettingId::Sharpening));
        assert!(rig.shell.restart_banner_visible());
    }

    #[test]
    fn a_host_apply_error_rolls_back_persists_nothing_and_says_so() {
        let mut quiet_result = Rig::quiet();
        quiet_result.key(Key::F10);
        quiet_result.focus(SettingId::Sharpening);
        let earlier = *quiet_result.shell.settings();
        quiet_result.host.fail_apply = Some(SettingId::Sharpening);
        quiet_result.key(Key::Right);
        assert_eq!(quiet_result.shell.settings(), &earlier);
        assert!(quiet_result.host.applied.is_empty());
        assert!(quiet_result.host.persisted.is_empty());
        assert!(quiet_result.shell.pending_restart().is_empty());
        assert_eq!(
            quiet_result.host.toasts,
            vec![ToastKind::ApplyFailed(SettingId::Sharpening)]
        );
        assert_eq!(
            quiet_result.shell.view().notice_kind,
            ToastKind::ApplyFailed(SettingId::Sharpening)
        );
    }

    #[test]
    fn a_failed_auto_fix_keeps_the_conflict_and_offers_no_undo() {
        let boot = Rig::quiet_boot()
            .with(SettingId::RayReconstruction, value::ON)
            .with(SettingId::Upscaler, 1);
        let mut rig = Rig::new(boot);
        rig.host.fail_apply = Some(SettingId::Upscaler);
        rig.key(Key::F10);
        rig.key(Key::X);
        assert_eq!(
            rig.shell.truth().first().map(|(f, _)| f),
            Some(Feature::RayReconstruction)
        );
        assert!(!rig.shell.undo_available());
        assert!(rig.host.persisted.is_empty());
        assert_eq!(
            rig.host.toasts,
            vec![ToastKind::ApplyFailed(SettingId::Upscaler)]
        );
    }

    #[test]
    fn a_persist_error_keeps_the_live_value_and_never_claims_it_was_saved() {
        let mut quiet_result = Rig::quiet();
        quiet_result.key(Key::F10);
        quiet_result.focus(SettingId::Sharpening);
        quiet_result.host.fail_persist = Some(SettingId::Sharpening);
        quiet_result.key(Key::Right);
        assert_eq!(quiet_result.shell.settings().get(SettingId::Sharpening), 1);
        assert_eq!(quiet_result.host.applied.len(), 1);
        assert!(quiet_result.host.persisted.is_empty());
        assert_eq!(
            quiet_result.host.toasts,
            vec![ToastKind::SaveFailed(SettingId::Sharpening)]
        );
        assert_eq!(
            quiet_result.shell.view().notice_kind,
            ToastKind::SaveFailed(SettingId::Sharpening)
        );
        quiet_result.advance(0.3);
        quiet_result.build();
        assert!(quiet_result.shell.toast_state() == ToastState::Visible);
    }

    #[test]
    fn a_hud_change_the_host_defers_to_restart_has_no_live_effect() {
        let mut quiet_result = Rig::quiet();
        quiet_result.host.force_restart = Some(SettingId::PerfHud);
        quiet_result.key(Key::F9);
        assert_eq!(
            quiet_result.shell.settings().get(SettingId::PerfHud),
            value::HUD_COMPACT
        );
        assert_eq!(quiet_result.shell.hud_mode(), HudMode::Off);
        assert!(
            quiet_result
                .shell
                .pending_restart()
                .contains(SettingId::PerfHud)
        );
        quiet_result.advance(1.0);
        assert_eq!(quiet_result.shell.view().hud_vis, 0.0);
        assert!(quiet_result.shell.is_idle());
        assert_eq!(quiet_result.build(), 0);
    }

    #[test]
    fn f9_after_a_deferred_hud_change_cycles_from_the_requested_mode() {
        let mut quiet_result = Rig::quiet();
        quiet_result.host.force_restart = Some(SettingId::PerfHud);
        let mut requested = Vec::new();
        for _ in 0..3 {
            quiet_result.key(Key::F9);
            requested.push(quiet_result.shell.settings().get(SettingId::PerfHud));
            assert_eq!(quiet_result.shell.hud_mode(), HudMode::Off);
        }
        assert_eq!(
            requested,
            [value::HUD_COMPACT, value::HUD_EXPANDED, value::HUD_OFF]
        );
        let writes: Vec<_> = quiet_result
            .host
            .applied
            .iter()
            .filter(|this_applied| this_applied.0 == SettingId::PerfHud)
            .map(|this_applied| this_applied.1)
            .collect();
        assert_eq!(writes, [1, 2, 0]);
    }

    #[test]
    fn reduce_motion_snaps_hud_visibility_and_morph_without_animating() {
        let boot = Rig::quiet_boot()
            .with(SettingId::ReduceMotion, value::ON)
            .with(SettingId::PerfHud, value::HUD_OFF);
        let mut rig = Rig::new(boot);
        rig.shell.set_hud_mode(value::HUD_COMPACT, 1.0);
        let view_result = rig.shell.view();
        assert_eq!(view_result.hud_vis, 1.0);
        assert_eq!(view_result.hud_morph, 0.0);

        rig.shell.set_hud_mode(value::HUD_EXPANDED, 1.0);
        let view_result = rig.shell.view();
        assert_eq!(view_result.hud_vis, 1.0);
        assert_eq!(view_result.hud_morph, 1.0);

        rig.shell.set_hud_mode(value::HUD_OFF, 1.0);
        assert_eq!(rig.shell.view().hud_vis, 0.0);
    }

    #[test]
    fn a_sheet_the_renderer_did_not_draw_never_receives_clicks() {
        use velo_ui::primitives::{SLOT_CORNER, SLOT_MIDDLE};
        let boot = Rig::quiet_boot().with(SettingId::PerfHud, value::HUD_COMPACT);
        let mut rig = Rig::new(boot);
        rig.key(Key::F10);
        rig.advance(1.0);
        let assembled = rig.build_unpresented();
        assert_eq!(
            assembled & (SLOT_MIDDLE | SLOT_CORNER),
            SLOT_MIDDLE | SLOT_CORNER
        );
        let displayed = rig.packet.stamp();
        let sharpening = SettingId::Sharpening;
        let location = rig.hit_center(
            node::ROW_BASE + sharpening.index() as u32,
            Some(Part::StepRight),
        );
        let earlier = *rig.shell.settings();
        let focus = rig.shell.focused();
        let calls = rig.host.calls();
        rig.shell.presented(displayed, SLOT_CORNER);
        assert_eq!(rig.click(location, displayed), Verdict::Consume);
        assert_eq!(rig.shell.settings(), &earlier);
        assert_eq!(rig.shell.focused(), focus);
        assert_eq!(rig.host.calls(), calls);
        assert!(rig.shell.view().sheet_open);
        rig.shell.presented(displayed, SLOT_MIDDLE | SLOT_CORNER);
        rig.click(location, displayed);
        assert_eq!(
            rig.shell.settings().get(sharpening),
            earlier.get(sharpening) + 1
        );
    }

    #[test]
    fn the_painted_arrows_step_and_the_label_and_value_only_focus_at_1x_and_2x() {
        #[derive(Clone, Copy, Debug)]
        enum Arrow {
            Left,
            Right,
        }
        let cases = [
            (
                SettingId::Upscaler,
                value::UPSCALER_DLSS,
                [(Arrow::Right, 1), (Arrow::Left, 0), (Arrow::Left, 0)],
            ),
            (
                SettingId::RtQuality,
                5,
                [(Arrow::Left, 4), (Arrow::Right, 5), (Arrow::Right, 5)],
            ),
        ];
        for specification in [SPEC, SPEC_4K] {
            let factor = specification.width as f32 / 1920.0;
            for (identifier, begin, steps) in cases {
                let mut with_spec_result =
                    Rig::with_spec(Rig::quiet_boot().with(identifier, begin), specification);
                with_spec_result.open_settled();
                with_spec_result
                    .shell
                    .set_tab(identifier.spec().home, with_spec_result.t);
                with_spec_result.focus(SettingId::Sharpening);
                with_spec_result.build();
                let timestamp = with_spec_result.packet.stamp();
                let label = with_spec_result.row_hit(identifier, Part::Label);
                let ((lx, cy), (rx, _)) = with_spec_result.arrows(identifier);
                let calls = with_spec_result.host.calls();
                let earlier = *with_spec_result.shell.settings();
                with_spec_result.click((label.x + 40.0 * factor, cy), timestamp);
                assert_eq!(
                    with_spec_result.shell.focused(),
                    Some(identifier),
                    "{specification:?} {identifier:?} label"
                );
                assert_eq!(with_spec_result.shell.settings(), &earlier);
                assert_eq!(with_spec_result.host.calls(), calls);
                with_spec_result.focus(SettingId::Sharpening);
                with_spec_result.build();
                let timestamp = with_spec_result.packet.stamp();
                with_spec_result.click(((lx + rx) * 0.5, cy), timestamp);
                assert_eq!(
                    with_spec_result.shell.focused(),
                    Some(identifier),
                    "{specification:?} {identifier:?} value"
                );
                assert_eq!(with_spec_result.shell.settings(), &earlier);
                assert_eq!(with_spec_result.host.calls(), calls);
                for (arrow, expected) in steps {
                    with_spec_result.build();
                    let timestamp = with_spec_result.packet.stamp();
                    let (left, right) = with_spec_result.arrows(identifier);
                    let location = match arrow {
                        Arrow::Left => left,
                        Arrow::Right => right,
                    };
                    let was = with_spec_result.shell.settings().get(identifier);
                    let writes = with_spec_result.host.applied.len();
                    with_spec_result.click(location, timestamp);
                    assert_eq!(
                        with_spec_result.shell.settings().get(identifier),
                        expected,
                        "{specification:?} {identifier:?} {arrow:?} at {location:?}"
                    );
                    assert_eq!(
                        with_spec_result.host.applied.len() - writes,
                        usize::from(expected != was)
                    );
                }
            }
        }
    }

    #[test]
    fn toggles_flip_from_their_track() {
        let mut quiet_result = Rig::quiet();
        quiet_result.shell.set_tab(Tab::DisplayHdr, quiet_result.t);
        let timestamp = quiet_result.open_settled();
        let enabled = quiet_result.shell.settings().is_on(SettingId::Hdr);
        quiet_result.click(
            quiet_result.hit_center(
                node::ROW_BASE + SettingId::Hdr.index() as u32,
                Some(Part::Toggle),
            ),
            timestamp,
        );
        assert_eq!(
            quiet_result.shell.settings().is_on(SettingId::Hdr),
            !enabled
        );
    }

    #[test]
    fn clicks_resolve_only_against_the_frame_that_was_presented() {
        let mut quiet_result = Rig::quiet();
        let displayed = quiet_result.open_settled();
        let sharpening = SettingId::Sharpening;
        let location = quiet_result.hit_center(
            node::ROW_BASE + sharpening.index() as u32,
            Some(Part::StepRight),
        );
        let begin = quiet_result.shell.settings().get(sharpening);
        quiet_result.advance(0.016);
        quiet_result.build_unpresented();
        let queued = quiet_result.packet.stamp();
        quiet_result.click(location, queued);
        assert_eq!(quiet_result.shell.settings().get(sharpening), begin);
        quiet_result.click(location, displayed);
        assert_eq!(quiet_result.shell.settings().get(sharpening), begin + 1);
        for _ in 0..HIT_HISTORY + 2 {
            quiet_result.advance(0.016);
            quiet_result.build_unpresented();
        }
        quiet_result.click(location, displayed);
        assert_eq!(quiet_result.shell.settings().get(sharpening), begin + 2);
        let stale = Stamp {
            epoch: displayed.epoch,
            revision: displayed.revision.wrapping_sub(5),
        };
        quiet_result.click(location, stale);
        assert_eq!(quiet_result.shell.settings().get(sharpening), begin + 2);
    }

    #[test]
    fn an_old_sharpening_click_after_switching_to_controls_changes_nothing() {
        let mut quiet_result = Rig::quiet();
        let quick = quiet_result.open_settled();
        let sharpening = SettingId::Sharpening;
        let location = quiet_result.hit_center(
            node::ROW_BASE + sharpening.index() as u32,
            Some(Part::StepRight),
        );
        let earlier = *quiet_result.shell.settings();
        quiet_result.shell.set_tab(Tab::Controls, quiet_result.t);
        let focus = quiet_result.shell.focused();
        let calls = quiet_result.host.calls();
        quiet_result.click(location, quick);
        quiet_result.build();
        quiet_result.click(location, quick);
        assert_eq!(quiet_result.shell.settings(), &earlier);
        assert_eq!(quiet_result.host.calls(), calls);
        assert_eq!(quiet_result.shell.tab(), Tab::Controls);
        assert_eq!(quiet_result.shell.focused(), focus);
    }

    #[test]
    fn a_row_hidden_by_the_active_tab_is_never_stepped_from_a_current_map() {
        let mut quiet_result = Rig::quiet();
        let quick = quiet_result.open_settled();
        let sharpening = SettingId::Sharpening;
        let location = quiet_result.hit_center(
            node::ROW_BASE + sharpening.index() as u32,
            Some(Part::StepRight),
        );
        let earlier = *quiet_result.shell.settings();
        quiet_result.shell.tab = Tab::Controls;
        let calls = quiet_result.host.calls();
        quiet_result.click(location, quick);
        assert_eq!(quiet_result.shell.settings(), &earlier);
        assert_eq!(quiet_result.host.calls(), calls);
    }

    #[test]
    fn a_click_from_before_a_mode_switch_changes_nothing() {
        let mut quiet_result = Rig::quiet();
        quiet_result.shell.set_tab(Tab::Graphics, quiet_result.t);
        let simple = quiet_result.open_settled();
        let framegen = SettingId::FrameGen;
        let location = quiet_result.hit_center(
            node::ROW_BASE + framegen.index() as u32,
            Some(Part::StepRight),
        );
        let earlier = *quiet_result.shell.settings();
        quiet_result.key(Key::M);
        assert_eq!(quiet_result.shell.view_mode(), ViewMode::Advanced);
        let calls = quiet_result.host.calls();
        quiet_result.click(location, simple);
        assert_eq!(quiet_result.shell.settings(), &earlier);
        assert_eq!(quiet_result.host.calls(), calls);
    }

    #[test]
    fn a_click_from_before_a_resize_changes_nothing() {
        let mut quiet_result = Rig::quiet();
        let small = quiet_result.open_settled();
        let sharpening = SettingId::Sharpening;
        let location = quiet_result.hit_center(
            node::ROW_BASE + sharpening.index() as u32,
            Some(Part::StepRight),
        );
        let earlier = *quiet_result.shell.settings();
        quiet_result.spec = OutputSpec::new(2560, 1440, 2);
        quiet_result.build_unpresented();
        quiet_result.click(location, small);
        assert_eq!(quiet_result.shell.settings(), &earlier);
        assert_eq!(quiet_result.host.calls(), 0);
    }

    #[test]
    fn a_click_on_a_closed_sheet_reaches_the_game_and_changes_nothing() {
        let mut quiet_result = Rig::quiet();
        let open = quiet_result.open_settled();
        let sharpening = SettingId::Sharpening;
        let location = quiet_result.hit_center(
            node::ROW_BASE + sharpening.index() as u32,
            Some(Part::StepRight),
        );
        let earlier = *quiet_result.shell.settings();
        quiet_result.key(Key::Escape);
        assert_eq!(quiet_result.click(location, open), Verdict::Pass);
        assert_eq!(quiet_result.shell.settings(), &earlier);
        assert_eq!(quiet_result.host.calls(), 0);
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Closed);
    }

    #[test]
    fn clicking_the_dimmed_game_closes_the_sheet() {
        let mut quiet_result = Rig::quiet();
        let timestamp = quiet_result.open_settled();
        quiet_result.click((40.0, 500.0), timestamp);
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Closed);
    }

    fn held_right_then(later: impl FnOnce(&mut Rig)) -> usize {
        let mut quiet_result = Rig::quiet();
        quiet_result.key(Key::F10);
        quiet_result.focus(SettingId::Sharpening);
        quiet_result.press(Key::Right, true);
        assert_eq!(quiet_result.host.applied.len(), 1);
        assert!(quiet_result.shell.input().repeating());
        later(&mut quiet_result);
        let writes = quiet_result.host.applied.len();
        for _ in 0..10 {
            quiet_result.advance(0.1);
        }
        quiet_result.host.applied.len() - writes
    }

    #[test]
    fn focus_loss_stops_a_held_repeat() {
        assert_eq!(
            held_right_then(|r| {
                r.send(InputKind::FocusLost);
            }),
            0
        );
    }

    #[test]
    fn closing_and_reopening_the_sheet_stops_a_held_repeat() {
        assert_eq!(
            held_right_then(|r| {
                r.key(Key::F10);
                r.key(Key::F10);
                assert_eq!(r.shell.sheet_state(), SheetState::Open);
            }),
            0
        );
    }

    #[test]
    fn a_tab_switch_stops_a_held_repeat() {
        assert_eq!(
            held_right_then(|r| {
                r.shell.set_tab(Tab::Graphics.step(1), r.t);
                r.focus(SettingId::FrameGen);
            }),
            0
        );
    }

    #[test]
    fn a_held_repeat_keeps_going_without_an_interruption() {
        assert!(held_right_then(|_| {}) > 0);
    }

    #[test]
    fn a_pause_change_stops_a_held_repeat_even_when_the_sheet_stays_open() {
        let mut quiet_result = Rig::quiet();
        quiet_result
            .shell
            .set_pause_state(GamePauseState::NativePauseMenu, quiet_result.t);
        quiet_result.key(Key::F10);
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Open);
        quiet_result.focus(SettingId::Sharpening);
        quiet_result.press(Key::Right, true);
        quiet_result
            .shell
            .set_pause_state(GamePauseState::Playing, quiet_result.t);
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Open);
        let writes = quiet_result.host.applied.len();
        for _ in 0..10 {
            quiet_result.advance(0.1);
        }
        assert_eq!(quiet_result.host.applied.len(), writes);
    }

    #[test]
    fn a_controller_disconnect_stops_a_held_dpad_repeat() {
        let mut quiet_result = Rig::quiet();
        quiet_result.key(Key::F10);
        quiet_result.focus(SettingId::Sharpening);
        quiet_result.pad_edge(PadButton::DpadRight, true);
        quiet_result.send(InputKind::ControllerDisconnected);
        let writes = quiet_result.host.applied.len();
        for _ in 0..10 {
            quiet_result.advance(0.1);
        }
        assert_eq!(quiet_result.host.applied.len(), writes);
    }

    #[test]
    fn simple_and_advanced_keep_the_focused_setting() {
        let mut quiet_result = Rig::quiet();
        quiet_result.key(Key::F10);
        assert_eq!(quiet_result.shell.tab(), Tab::Graphics);
        quiet_result.focus(SettingId::FrameGen);
        quiet_result.pad(PadButton::Y);
        assert_eq!(quiet_result.shell.view_mode(), ViewMode::Advanced);
        assert_eq!(quiet_result.shell.focused(), Some(SettingId::FrameGen));
        quiet_result.key(Key::M);
        assert_eq!(quiet_result.shell.view_mode(), ViewMode::Simple);
        assert_eq!(quiet_result.shell.focused(), Some(SettingId::FrameGen));
    }

    #[test]
    fn reduce_motion_snaps_focus_but_keeps_the_sheet_fade() {
        let boot = Rig::quiet_boot().with(SettingId::ReduceMotion, value::ON);
        let mut rig = Rig::new(boot);
        rig.key(Key::F10);
        rig.key(Key::Down);
        assert_eq!(rig.shell.view().focus_y, ROW_H);
        rig.advance(0.05);
        let view_result = rig.shell.view();
        assert!(view_result.sheet > 0.0 && view_result.sheet < 1.0);
        assert!(view_result.reduce_motion);
    }

    fn frames(rig: &mut Rig, millis: f32) {
        for _ in 0..crate::telemetry::SPARK_FRAMES {
            rig.shell.push_frame_sample(FrameSample {
                frame_ms: millis,
                gpu_ms: Some(millis * 0.8),
                cpu_ms: 0.0,
            });
        }
    }

    #[test]
    fn hovering_a_row_marks_it_at_once_and_leaving_the_rows_clears_it() {
        let mut quiet_result = Rig::quiet();
        quiet_result.open_settled();
        let upscaler = SettingId::Upscaler;
        let index = quiet_result
            .shell
            .rows()
            .as_slice()
            .iter()
            .position(|&item| item == upscaler)
            .expect("on the tab");
        let (x, y) =
            quiet_result.hit_center(node::ROW_BASE + upscaler.index() as u32, Some(Part::Label));
        quiet_result.send(InputKind::PointerMove { x, y });
        assert_eq!(quiet_result.shell.hovered(), Some(upscaler));
        assert_eq!(
            quiet_result.shell.view().hover,
            Some(index),
            "no fade-in: the very next view has it"
        );
        quiet_result.send(InputKind::PointerMove { x: 40.0, y: 500.0 });
        assert_eq!(quiet_result.shell.hovered(), None);
    }

    #[test]
    fn pointer_motion_hides_the_ring_and_keys_or_pads_take_the_hover_away() {
        let mut quiet_result = Rig::quiet();
        quiet_result.open_settled();
        let (x, y) = quiet_result.hit_center(
            node::ROW_BASE + SettingId::Upscaler.index() as u32,
            Some(Part::Label),
        );
        quiet_result.send(InputKind::PointerMove { x, y });
        assert!(
            !quiet_result.shell.focus_ring_visible(),
            "the mouse is now in charge"
        );
        assert_eq!(quiet_result.shell.view().hover, Some(0));
        quiet_result.key(Key::Down);
        assert!(quiet_result.shell.focus_ring_visible());
        assert_eq!(quiet_result.shell.hovered(), None);
        assert_eq!(
            quiet_result.shell.view().explained(),
            quiet_result.shell.focused()
        );
        quiet_result.send(InputKind::PointerMove { x, y });
        assert_eq!(quiet_result.shell.hovered(), Some(SettingId::Upscaler));
        quiet_result.pad(PadButton::DpadDown);
        assert!(quiet_result.shell.focus_ring_visible());
        assert_eq!(quiet_result.shell.view().hover, None);
    }

    #[test]
    fn restart_badges_start_from_the_host_timing_not_the_catalog() {
        let mut quiet_result = Rig::quiet();
        let glyphs = SettingId::Prompts;
        assert_eq!(quiet_result.shell.effective(SettingId::Hdr), When::Start);
        quiet_result.host.timing = vec![(SettingId::FrameGen, When::Start), (glyphs, When::Start)];
        assert_eq!(
            quiet_result.shell.effective(SettingId::FrameGen),
            When::Reset
        );
        quiet_result.shell.adopt_timing(&quiet_result.host);
        assert_eq!(
            quiet_result.shell.effective(SettingId::FrameGen),
            When::Start
        );
        assert_eq!(quiet_result.shell.effective(glyphs), When::Start);
        assert_eq!(
            quiet_result.shell.view().effective[glyphs.index()],
            When::Start
        );
        assert_eq!(
            quiet_result.shell.effective(SettingId::Sharpening),
            When::Now
        );
        quiet_result.key(Key::F10);
        quiet_result.shell.set_tab(Tab::Controls, quiet_result.t);
        quiet_result.focus(glyphs);
        quiet_result.key(Key::Right);
        assert_eq!(
            quiet_result.host.applied.last(),
            Some(&(glyphs, 1, When::Start))
        );
        assert!(quiet_result.shell.pending_restart().contains(glyphs));
    }

    #[test]
    fn leaving_dlss_rr_refreshes_the_ray_reconstruction_row_from_the_host() {
        let boot = Rig::quiet_boot().with(SettingId::RayReconstruction, value::ON);
        let mut rig = Rig::new(boot);
        rig.host.holds = vec![(SettingId::RayReconstruction, value::OFF)];
        rig.key(Key::F10);
        rig.shell.set_tab(Tab::Graphics, rig.t);
        rig.focus(SettingId::Upscaler);
        rig.key(Key::Right);
        assert_eq!(rig.shell.settings().get(SettingId::Upscaler), 1);
        assert_eq!(
            rig.shell.settings().get(SettingId::RayReconstruction),
            value::OFF
        );
        assert!(rig.shell.truth().is_empty());
        assert!(rig.shell.pending_restart().is_empty());
        assert!(
            rig.host
                .applied
                .iter()
                .all(|this_applied| this_applied.0 != SettingId::RayReconstruction)
        );
    }

    #[test]
    fn an_unknown_saved_choice_is_kept_until_the_player_edits_that_row() {
        let boot = Rig::quiet_boot().with_unknown(SettingId::Refresh);
        let mut rig = Rig::new(boot);
        rig.key(Key::F10);
        rig.shell.set_tab(Tab::DisplayHdr, rig.t);
        rig.focus(SettingId::Sharpening);
        rig.key(Key::Right);
        assert!(
            rig.host
                .applied
                .iter()
                .all(|this_applied| this_applied.0 != SettingId::Refresh)
        );
        assert!(
            rig.host
                .persisted
                .iter()
                .all(|this_persisted| this_persisted.0 != SettingId::Refresh)
        );
        assert_eq!(rig.shell.settings().label(SettingId::Refresh), "Custom");
        rig.focus(SettingId::Refresh);
        rig.key(Key::Right);
        assert_eq!(
            rig.host.persisted.last(),
            Some(&(SettingId::Refresh, value::FPS_UNLIMITED))
        );
        assert_eq!(rig.shell.settings().label(SettingId::Refresh), "Unlimited");
    }

    #[test]
    fn export_preset_writes_a_file_by_click_and_pad_and_keeps_the_box_open() {
        let mut r = Rig::quiet();
        let timestamp = r.open_settled();
        let location = r.hit_center(node::EXPORT, Some(Part::Button));
        r.click(location, timestamp);
        assert_eq!(r.host.exports, 1);
        assert_eq!(r.shell.sheet_state(), SheetState::Open);
        assert!(matches!(
            r.host.toasts.last(),
            Some(ToastKind::PresetExported(_))
        ));

        for _ in 0..r.shell.rows().len() {
            r.pad(PadButton::DpadDown);
        }
        assert!(r.shell.export_focused());
        r.pad(PadButton::A);
        assert_eq!(r.host.exports, 2);

        r.host.refuse_export = true;
        r.pad(PadButton::A);
        assert_eq!(r.host.toasts.last(), Some(&ToastKind::ExportFailed));
        assert_eq!(r.shell.sheet_state(), SheetState::Open);
        assert!(r.host.applied.is_empty() && r.host.persisted.is_empty());
    }

    #[test]
    fn shift_f10_toggles_the_drawer_like_f10() {
        let mut quiet_result = Rig::quiet();
        quiet_result.open_settled();
        assert_eq!(quiet_result.key(Key::ShiftF10), Verdict::Consume);
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Closed);
        assert_eq!(quiet_result.host.exports, 0);
    }

    #[test]
    fn a_row_fixed_at_launch_is_drawn_locked_and_never_changes() {
        let streamlinefg = SettingId::StreamlineFg;
        let actionable = |rig: &Rig| {
            let table_row = node::ROW_BASE + streamlinefg.index() as u32;
            rig.shell.hit_map().iter().any(|h| {
                h.node == table_row
                    && matches!(h.part, Part::Toggle | Part::StepLeft | Part::StepRight)
            })
        };
        let mut free = Rig::quiet();
        free.open_settled();
        free.shell.set_tab(Tab::Graphics, free.t);
        free.build();
        assert!(actionable(&free));

        let mut quiet_result = Rig::quiet();
        quiet_result.host.fixed = vec![streamlinefg];
        quiet_result.open_settled();
        quiet_result.shell.set_tab(Tab::Graphics, quiet_result.t);
        quiet_result.build();
        let timestamp = quiet_result.packet.stamp();
        assert!(!actionable(&quiet_result));
        let earlier = *quiet_result.shell.settings();
        quiet_result.focus(streamlinefg);
        for lookup_key in [Key::Enter, Key::Right, Key::Left] {
            quiet_result.key(lookup_key);
        }
        let table_row = quiet_result.row_hit(streamlinefg, Part::Label);
        quiet_result.click(
            (
                table_row.x + table_row.w * 0.5,
                table_row.y + table_row.h * 0.5,
            ),
            timestamp,
        );
        assert_eq!(*quiet_result.shell.settings(), earlier);
        assert!(quiet_result.host.applied.is_empty() && quiet_result.host.persisted.is_empty());
    }

    #[test]
    fn close_and_release_input_leave_nothing_held_for_the_overlay() {
        let mut quiet_result = Rig::quiet();
        quiet_result.open_settled();
        assert_eq!(quiet_result.press(Key::Down, true), Verdict::Consume);
        assert_eq!(
            quiet_result.pad_edge(PadButton::DpadDown, true),
            Verdict::Consume
        );
        quiet_result.shell.close(quiet_result.t);
        let replays = quiet_result.shell.release_input();
        assert!(replays.is_empty());
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Closed);
        assert_eq!(quiet_result.shell.input().key_owner(Key::Down), None);
        assert_eq!(
            quiet_result.shell.input().pad_owner(PadButton::DpadDown),
            None
        );
        assert!(!quiet_result.shell.input().repeating());
        assert_eq!(quiet_result.press(Key::Down, false), Verdict::Pass);
        assert_eq!(
            quiet_result.pad_edge(PadButton::DpadDown, false),
            Verdict::Pass
        );
    }

    #[test]
    fn the_focus_ring_shows_for_keys_and_pads_and_hides_after_a_click() {
        let mut quiet_result = Rig::quiet();
        let timestamp = quiet_result.open_settled();
        assert!(
            quiet_result.shell.focus_ring_visible(),
            "opened from the keyboard"
        );
        let location = quiet_result.hit_center(
            node::ROW_BASE + SettingId::Sharpening.index() as u32,
            Some(Part::StepRight),
        );
        quiet_result.click(location, timestamp);
        assert!(
            !quiet_result.shell.focus_ring_visible(),
            "a mouse click hides the ring"
        );
        quiet_result.key(Key::Down);
        assert!(quiet_result.shell.focus_ring_visible());
        quiet_result.click(location, quiet_result.packet.stamp());
        quiet_result.pad(PadButton::DpadDown);
        assert!(quiet_result.shell.focus_ring_visible());
        quiet_result.click(location, quiet_result.packet.stamp());
        quiet_result.key(Key::Tab);
        assert!(
            quiet_result.shell.focus_ring_visible(),
            "a tab switch by key shows it on the new tab"
        );
    }

    #[test]
    fn a_live_change_shows_the_frame_rate_it_gained_or_lost_once_it_settles() {
        let mut quiet_result = Rig::quiet();
        frames(&mut quiet_result, 1000.0 / 60.0);
        quiet_result.open_settled();
        quiet_result.focus(SettingId::Sharpening);
        quiet_result.key(Key::Right);
        assert_eq!(
            quiet_result.shell.fps_delta(),
            None,
            "nothing until the new frames have settled"
        );
        frames(&mut quiet_result, 1000.0 / 80.0);
        quiet_result.advance(DELTA_SETTLE_S + 0.1);
        let gained = quiet_result
            .shell
            .fps_delta()
            .expect("a delta once settled");
        assert!((gained - 20.0).abs() < 0.5, "{gained}");
        assert_eq!(quiet_result.shell.view().fps_delta, Some(gained));

        quiet_result.key(Key::Right);
        frames(&mut quiet_result, 1000.0 / 75.0);
        quiet_result.advance(DELTA_SETTLE_S + 0.1);
        let lost = quiet_result
            .shell
            .fps_delta()
            .expect("a new baseline at each live change");
        assert!((lost + 5.0).abs() < 0.5, "{lost}");

        quiet_result.key(Key::F10);
        assert_eq!(
            quiet_result.shell.fps_delta(),
            None,
            "closing forgets the baseline"
        );
    }

    #[test]
    fn a_restart_only_change_takes_no_frame_rate_baseline() {
        let mut quiet_result = Rig::quiet();
        frames(&mut quiet_result, 1000.0 / 60.0);
        quiet_result.open_settled();
        quiet_result.shell.set_tab(Tab::DisplayHdr, quiet_result.t);
        quiet_result.focus(SettingId::RtQuality);
        quiet_result.key(Key::Right);
        assert_eq!(
            quiet_result.shell.effective(SettingId::RtQuality),
            When::Start
        );
        frames(&mut quiet_result, 1000.0 / 90.0);
        quiet_result.advance(DELTA_SETTLE_S + 0.1);
        assert_eq!(quiet_result.shell.fps_delta(), None);
    }

    #[test]
    fn the_open_settings_leave_most_of_the_game_undimmed() {
        let mut quiet_result = Rig::quiet();
        quiet_result.open_settled();
        let left = SPEC.width as f32 * 0.68;
        for item in quiet_result.packet.quads() {
            assert!(
                item.rect[0] >= left,
                "a quad reaches into the game at {:?}",
                item.rect
            );
        }
        for item in quiet_result.packet.glass() {
            assert!(
                item.rect[0] as f32 >= left,
                "glass reaches into the game at {:?}",
                item.rect
            );
        }
    }

    #[test]
    fn out_of_range_viewports_are_rejected_before_any_cast() {
        let mut quiet_result = Rig::quiet();
        quiet_result.key(Key::F10);
        quiet_result.advance(1.0);
        for (w, h) in [
            (0, 1080),
            (1920, 0),
            (MAX_OUTPUT_DIM + 1, 1080),
            (1920, MAX_OUTPUT_DIM + 1),
            (u32::MAX, u32::MAX),
            (1 << 31, 1 << 31),
        ] {
            let specification = OutputSpec::new(w, h, 9);
            let actual = quiet_result.shell.build(
                &mut quiet_result.packet,
                &mut quiet_result.text,
                specification,
                1,
            );
            let expected = if w == 0 || h == 0 {
                PacketError::ZeroOutput
            } else {
                PacketError::OutputTooLarge {
                    width: w,
                    height: h,
                }
            };
            assert_eq!(actual, Err(expected), "{w}x{h}");
        }
        let edge = OutputSpec::new(MAX_OUTPUT_DIM, 1, 10);
        assert!(
            quiet_result
                .shell
                .build(&mut quiet_result.packet, &mut quiet_result.text, edge, 2)
                .is_ok()
        );
    }

    #[test]
    fn every_overlay_state_builds_inside_packet_limits_at_4k() {
        let specification = SPEC_4K;
        let mut contents = TextSystem::new();
        let mut packet = FramePacket::with_capacity();
        for (name, mut shell) in crate::showcase::states(specification).unwrap() {
            let bit_mask = shell
                .build(&mut packet, &mut contents, specification, 1)
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert_ne!(bit_mask, 0, "{name}");
            let counts = packet.validate(specification).unwrap();
            assert!(counts.glass <= velo_ui::primitives::MAX_GLASS, "{name}");
            let replacement = contents.atlas().replacement_uv();
            for item in packet.quads() {
                if item.kind() == Kind::Glyph {
                    assert_ne!(
                        item.uv, replacement,
                        "{name}: a glyph is missing from the font"
                    );
                }
            }
            for item in packet.glass() {
                let this_rect = Rect::new(
                    item.rect[0] as f32,
                    item.rect[1] as f32,
                    (item.rect[2] - item.rect[0]) as f32,
                    (item.rect[3] - item.rect[1]) as f32,
                );
                assert!(
                    this_rect.w > 0.0
                        && this_rect.h > 0.0
                        && this_rect.right() <= 3840.0
                        && this_rect.bottom() <= 2160.0
                );
            }
        }
    }

    fn row_label(rig: &Rig, setting_id: SettingId) -> Option<Hit> {
        let node = node::ROW_BASE + setting_id.index() as u32;
        rig.shell
            .hit_map()
            .iter()
            .find(|item| item.node == node && item.part == Part::Label)
            .copied()
    }

    fn shows_whole(hit: &Hit) -> bool {
        hit.rect.y >= hit.clip.y && hit.rect.bottom() <= hit.clip.bottom()
    }

    #[test]
    fn the_bundle_button_asks_the_host_once_and_its_toast_runs_its_course() {
        let mut quiet_result = Rig::quiet();
        let timestamp = quiet_result.open_settled();
        let location = quiet_result.hit_center(node::BUG_BUNDLE, Some(Part::Button));
        quiet_result.click(location, timestamp);
        assert_eq!(quiet_result.host.bundles, 1);
        assert_eq!(
            quiet_result.host.toasts.last(),
            Some(&ToastKind::BundleCapturing)
        );
        assert_eq!(
            quiet_result.shell.view().notice_kind,
            ToastKind::BundleCapturing
        );
        quiet_result.advance(1.0);
        assert_eq!(
            quiet_result.shell.view().notice_kind,
            ToastKind::BundleCapturing
        );

        let stored = BundleNotice::saved("bug-repro-20261215-192500.zip");
        quiet_result.host.bundle_done = Some(stored);
        quiet_result.advance(0.05);
        assert_eq!(
            quiet_result.shell.view().notice_kind,
            ToastKind::Bundle(stored)
        );
        assert_eq!(
            quiet_result.host.toasts.last(),
            Some(&ToastKind::Bundle(stored))
        );
        quiet_result.key(Key::F10);
        quiet_result.advance(bundle::TOAST_S - 1.0);
        assert!(!quiet_result.shell.is_idle());
        quiet_result.advance(3.0);
        quiet_result.assert_closed_gate();
        assert_eq!(quiet_result.host.bundles, 1);
    }

    #[test]
    fn a_short_notice_over_capturing_keeps_the_bundle_polled_after_the_sheet_closes() {
        let mut quiet_result = Rig::quiet();
        quiet_result.key(Key::F10);
        assert!(
            quiet_result
                .shell
                .request_bug_bundle(quiet_result.t, &mut quiet_result.host)
        );
        quiet_result.focus(SettingId::Sharpening);
        quiet_result.host.fail_apply = Some(SettingId::Sharpening);
        quiet_result.key(Key::Right);
        assert_eq!(
            quiet_result.shell.view().notice_kind,
            ToastKind::ApplyFailed(SettingId::Sharpening)
        );
        quiet_result.key(Key::F10);
        quiet_result.advance(FAILED_SECONDS + 2.0);
        assert_eq!(quiet_result.shell.view().notice, 0.0);
        assert!(
            !quiet_result.shell.is_idle(),
            "the bundle is still waited on"
        );
        let stored = BundleNotice::saved("bug-repro-20261215-192500.zip");
        quiet_result.host.bundle_done = Some(stored);
        quiet_result.advance(0.05);
        assert_eq!(
            quiet_result.shell.view().notice_kind,
            ToastKind::Bundle(stored)
        );
        quiet_result.advance(bundle::TOAST_S + 1.0);
        quiet_result.assert_closed_gate();
    }

    #[test]
    fn giving_up_on_a_bundle_takes_down_only_its_own_notice() {
        let mut quiet_result = Rig::quiet();
        quiet_result.key(Key::F10);
        assert!(
            quiet_result
                .shell
                .request_bug_bundle(quiet_result.t, &mut quiet_result.host)
        );
        quiet_result.focus(SettingId::Sharpening);
        quiet_result.advance(bundle::GIVE_UP_S - 1.0);
        quiet_result.host.fail_apply = Some(SettingId::Sharpening);
        quiet_result.key(Key::Right);
        quiet_result.advance(1.5);
        assert_eq!(
            quiet_result.shell.view().notice_kind,
            ToastKind::ApplyFailed(SettingId::Sharpening)
        );
        assert!(
            quiet_result.shell.view().notice > 0.0,
            "the failure toast runs its course"
        );

        let mut quiet_result = Rig::quiet();
        assert!(
            quiet_result
                .shell
                .request_bug_bundle(quiet_result.t, &mut quiet_result.host)
        );
        quiet_result.advance(bundle::GIVE_UP_S + 0.5);
        quiet_result.advance(1.0);
        assert_eq!(quiet_result.shell.view().notice, 0.0);
        quiet_result.assert_closed_gate();
    }

    #[test]
    fn reopening_the_sheet_moves_focus_off_the_bundle_button() {
        let mut quiet_result = Rig::quiet();
        quiet_result.open_settled();
        let table_rows = quiet_result.shell.rows().as_slice().to_vec();
        for _ in 0..table_rows.len() {
            quiet_result.key(Key::Down);
        }
        quiet_result.key(Key::Right);
        assert!(quiet_result.shell.bundle_focused());
        quiet_result.key(Key::F10);
        quiet_result.advance(1.0);
        quiet_result.open_settled();
        assert!(!quiet_result.shell.bundle_focused());
        assert_eq!(quiet_result.shell.focused(), table_rows.first().copied());
        quiet_result.key(Key::Enter);
        assert_eq!(
            quiet_result.host.bundles, 0,
            "a reopen and Enter never starts a bundle"
        );
    }

    #[test]
    fn the_export_and_bundle_buttons_sit_side_by_side_for_keys_and_pads() {
        let mut quiet_result = Rig::quiet();
        quiet_result.open_settled();
        let table_rows = quiet_result.shell.rows().as_slice().to_vec();
        for _ in 0..table_rows.len() {
            quiet_result.key(Key::Down);
        }
        assert!(quiet_result.shell.export_focused());
        quiet_result.key(Key::Right);
        assert!(quiet_result.shell.bundle_focused() && !quiet_result.shell.export_focused());
        quiet_result.key(Key::Enter);
        assert_eq!(quiet_result.host.bundles, 1);
        quiet_result.advance(bundle::COOLDOWN_S);
        quiet_result.pad(PadButton::A);
        assert_eq!(quiet_result.host.bundles, 2);
        quiet_result.key(Key::Right);
        assert!(quiet_result.shell.exit_game_focused());
        quiet_result.key(Key::Right);
        assert!(quiet_result.shell.exit_game_focused());
        quiet_result.key(Key::Left);
        assert!(quiet_result.shell.bundle_focused());
        quiet_result.key(Key::Left);
        assert!(quiet_result.shell.export_focused());
        assert_eq!(quiet_result.host.exports, 0);
        quiet_result.key(Key::Up);
        assert_eq!(quiet_result.shell.focused(), table_rows.last().copied());
    }

    #[test]
    fn a_bundle_asked_for_in_play_toasts_and_then_leaves_the_closed_gate_empty() {
        let mut quiet_result = Rig::quiet();
        quiet_result.advance(0.016);
        quiet_result.assert_closed_gate();
        assert!(
            quiet_result
                .shell
                .request_bug_bundle(quiet_result.t, &mut quiet_result.host)
        );
        assert_eq!(quiet_result.shell.sheet_state(), SheetState::Closed);
        quiet_result.advance(0.3);
        assert_ne!(quiet_result.build(), 0);
        assert!(quiet_result.packet.hits().is_empty() && quiet_result.shell.hit_map().is_empty());
        quiet_result.host.bundle_done = Some(BundleNotice::failed());
        quiet_result.advance(0.05);
        assert_eq!(
            quiet_result.shell.view().notice_kind,
            ToastKind::Bundle(BundleNotice::failed())
        );
        quiet_result.advance(bundle::TOAST_S + 1.0);
        quiet_result.assert_closed_gate();
    }

    #[test]
    fn a_refused_or_silent_bundle_never_leaves_a_toast_hanging() {
        let mut quiet_result = Rig::quiet();
        quiet_result.advance(0.016);
        quiet_result.host.refuse_bundle = true;
        assert!(
            !quiet_result
                .shell
                .request_bug_bundle(quiet_result.t, &mut quiet_result.host)
        );
        assert!(quiet_result.host.toasts.is_empty());
        quiet_result.assert_closed_gate();

        quiet_result.host.refuse_bundle = false;
        assert!(
            quiet_result
                .shell
                .request_bug_bundle(quiet_result.t, &mut quiet_result.host)
        );
        quiet_result.advance(bundle::GIVE_UP_S - 1.0);
        assert!(!quiet_result.shell.is_idle());
        quiet_result.advance(2.0);
        quiet_result.advance(2.0);
        quiet_result.assert_closed_gate();
        quiet_result.host.bundle_done = Some(BundleNotice::saved("late.zip"));
        quiet_result.advance(0.1);
        quiet_result.assert_closed_gate();
    }

    #[test]
    fn the_wheel_moves_focus_through_the_rows_and_stops_at_either_end() {
        let mut quiet_result = Rig::quiet();
        quiet_result.open_settled();
        let table_rows = quiet_result.shell.rows().as_slice().to_vec();
        quiet_result.send(InputKind::Wheel { notches: -3 });
        assert_eq!(quiet_result.shell.focused(), Some(table_rows[3]));
        quiet_result.send(InputKind::Wheel { notches: -100 });
        assert_eq!(quiet_result.shell.focused(), table_rows.last().copied());
        quiet_result.send(InputKind::Wheel { notches: 2 });
        assert_eq!(
            quiet_result.shell.focused(),
            Some(table_rows[table_rows.len() - 3])
        );
        quiet_result.send(InputKind::Wheel { notches: 100 });
        assert_eq!(quiet_result.shell.focused(), Some(table_rows[0]));
    }

    #[test]
    fn every_focused_row_shows_whole_with_its_blurb_at_1080p_1440p_and_4k() {
        for specification in [SPEC, OutputSpec::new(2560, 1440, 1), SPEC_4K] {
            let mut with_spec_result = Rig::with_spec(Rig::quiet_boot(), specification);
            with_spec_result.open_settled();
            for tab in Tab::ALL.into_iter().filter(|&tab| tab != Tab::Achievements) {
                with_spec_result.shell.set_tab(tab, with_spec_result.t);
                let table_rows = with_spec_result.shell.rows().as_slice().to_vec();
                assert!(!table_rows.is_empty(), "{tab:?}");
                for &focus in &table_rows {
                    with_spec_result.focus(focus);
                    with_spec_result.advance(1.0);
                    with_spec_result.build();
                    assert_eq!(
                        with_spec_result.shell.view().explained(),
                        Some(focus),
                        "{specification:?}"
                    );
                    assert!(
                        row_label(&with_spec_result, focus)
                            .is_some_and(|value| shows_whole(&value)),
                        "{specification:?} {tab:?}: {focus:?} is cut off"
                    );
                }
            }
        }
    }

    #[test]
    fn rows_that_overflow_scroll_to_keep_the_focused_one_whole() {
        let boot = Rig::quiet_boot()
            .with(SettingId::RayReconstruction, value::ON)
            .with(SettingId::Upscaler, 1);
        let mut rig = Rig::new(boot);
        rig.open_settled();
        assert!(!rig.shell.truth().is_empty());
        let table_rows = rig.shell.rows().as_slice().to_vec();
        let (first, latest) = (table_rows[0], table_rows[table_rows.len() - 1]);
        rig.focus(latest);
        rig.advance(1.0);
        rig.build();
        assert!(row_label(&rig, latest).is_some_and(|this_value| shows_whole(&this_value)));
        assert!(
            row_label(&rig, first).is_none_or(|this_value| !shows_whole(&this_value)),
            "ten rows, the blurb and the conflict card overflow at 1080p"
        );
        let (cut, h) = table_rows
            .iter()
            .find_map(|&table_row| {
                row_label(&rig, table_row)
                    .filter(|item| !shows_whole(item))
                    .map(|item| (table_row, item))
            })
            .expect("a row half scrolled out");
        let timestamp = rig.packet.stamp();
        let above = (h.rect.x + 8.0, (h.rect.y + h.clip.y) * 0.5);
        assert!(h.rect.contains(above.0, above.1) && !h.clip.contains(above.0, above.1));
        let hit = rig
            .shell
            .hit_map()
            .test(above.0, above.1, timestamp, u32::MAX);
        assert!(
            hit.is_none_or(|x| x.node != h.node),
            "{cut:?} takes a click outside its view"
        );
        rig.focus(first);
        rig.advance(1.0);
        rig.build();
        assert!(row_label(&rig, first).is_some_and(|this_value| shows_whole(&this_value)));
        assert!(row_label(&rig, latest).is_none_or(|this_value| !shows_whole(&this_value)));
    }

    #[test]
    fn v070_exit_game_clamped_and_dlss_rr_dimming_work_in_quick_panel() {
        use crate::settings::row_disabled_reason;

        // DLSS-RR dimming: RrMode disabled when not RR, DlssPreset disabled under RR.
        let mut defaults_result = Settings::defaults();
        defaults_result.set(SettingId::Upscaler, value::UPSCALER_DLSS);
        defaults_result.set(SettingId::RayReconstruction, value::OFF);
        assert_eq!(
            row_disabled_reason(&defaults_result, SettingId::RrMode),
            Some("Needs DLSS RR")
        );
        assert_eq!(
            row_disabled_reason(&defaults_result, SettingId::DlssPreset),
            None
        );

        defaults_result.set(SettingId::Upscaler, value::UPSCALER_DLSS_RR);
        assert_eq!(
            row_disabled_reason(&defaults_result, SettingId::RrMode),
            None
        );
        assert_eq!(
            row_disabled_reason(&defaults_result, SettingId::DlssPreset),
            Some("DLSS only")
        );

        // Clamped bitmask propagated from host to view, and Exit Game activates host.exit_game().
        let mut quiet_result = Rig::quiet();
        quiet_result.host.clamped = vec![SettingId::RtQuality];
        quiet_result.open_settled();
        assert!(
            quiet_result
                .shell
                .view()
                .clamped
                .contains(SettingId::RtQuality)
        );
        assert!(
            !quiet_result
                .shell
                .view()
                .clamped
                .contains(SettingId::Upscaler)
        );

        // Unchanged Start setting is NOT pending restart; changing it marks it pending.
        assert!(
            !quiet_result
                .shell
                .pending_restart()
                .contains(SettingId::Hdr)
        );
        quiet_result.shell.set_tab(Tab::DisplayHdr, quiet_result.t);
        quiet_result.focus(SettingId::Hdr);
        quiet_result.key(Key::Right);
        assert!(
            quiet_result
                .shell
                .pending_restart()
                .contains(SettingId::Hdr)
        );

        // Navigate to Exit Game footer button and press Enter.
        quiet_result
            .shell
            .set_focus(quiet_result.shell.exit_game_slot(), quiet_result.t, true);
        assert!(quiet_result.shell.exit_game_focused());
        quiet_result.key(Key::Enter);
        assert!(quiet_result.shell.view().exit_confirm);
        assert_eq!(quiet_result.host.exits, 0);
        quiet_result.key(Key::Enter);
        assert_eq!(quiet_result.host.exits, 1);
    }

    #[test]
    fn achievement_toasts_queue_fifo_and_animate_sequentially() {
        use crate::achievements::{AchievementNotice, AchievementTier, AchievementToastPosition};
        use crate::line::Line;

        let mut quiet_result = Rig::quiet();
        let achievement_notice = AchievementNotice {
            id: 1,
            title: Line::format(format_args!("Keys Arrival")),
            subtitle: Line::format(format_args!("Achievement Unlocked · 10G")),
            gamerscore: 10,
            tier: AchievementTier::Bronze,
            secret: false,
            progress_only: false,
            position: AchievementToastPosition::TopCenter,
        };
        let n2 = AchievementNotice {
            id: 1000,
            title: Line::format(format_args!("King of Leonida")),
            subtitle: Line::format(format_args!("All Achievements Unlocked · Mythic")),
            gamerscore: 0,
            tier: AchievementTier::Mythic,
            secret: false,
            progress_only: false,
            position: AchievementToastPosition::BottomRight,
        };
        quiet_result.host.ach_toasts.push(achievement_notice);
        quiet_result.host.ach_toasts.push(n2);

        quiet_result.advance(0.05);
        assert_eq!(
            quiet_result.shell.achievement_toast(),
            Some(achievement_notice)
        );
        assert!(!quiet_result.shell.is_idle());
        assert_eq!(quiet_result.shell.toast_state(), ToastState::Visible);
        quiet_result.advance(1.0 / 60.0);
        assert!(quiet_result.build() != 0);

        // Hold across 4.5s + fade out -> second toast advances cleanly in FIFO order.
        for _ in 0..360 {
            quiet_result.advance(1.0 / 60.0);
            if quiet_result.shell.achievement_toast() == Some(n2) {
                break;
            }
        }
        assert_eq!(quiet_result.shell.achievement_toast(), Some(n2));
        quiet_result.advance(1.0 / 60.0);
        assert!(quiet_result.build() != 0);

        // Let second toast finish and settle back to idle.
        for _ in 0..420 {
            quiet_result.advance(1.0 / 60.0);
        }
        assert_eq!(quiet_result.shell.achievement_toast(), None);
        assert!(quiet_result.shell.is_idle());
    }

    #[test]
    fn achievements_tab_respects_enabled_filters_settings_and_test_toast() {
        use crate::achievements::{
            AchievementFilter, AchievementRowView, AchievementSettingsView, AchievementTier,
            AchievementToastPosition, AchievementToastsMode, AchievementsSnapshot,
        };
        use crate::line::Line;

        let mut snapshot = AchievementsSnapshot::default();
        snapshot.settings = AchievementSettingsView {
            enabled: true,
            toasts: AchievementToastsMode::Auto,
            sound: true,
            volume: 50,
            position: AchievementToastPosition::TopCenter,
            hide_secrets: true,
            progress_toasts: false,
        };
        snapshot.unlocked_base = 1;
        snapshot.total_base = 54;
        snapshot.earned_gamerscore = 10;
        snapshot.total_gamerscore = 1000;
        snapshot.external_mod = Line::format(format_args!("Achievements.dll"));
        snapshot.rows[0] = AchievementRowView {
            id: 1,
            title: Line::format(format_args!("Keys Arrival")),
            description: Line::format(format_args!("Complete the opening story sequence.")),
            gamerscore: 10,
            tier: AchievementTier::Bronze,
            percent: 100,
            max_value: 1,
            hidden: true,
            imported: false,
            unlocked_date: Line::format(format_args!("2026-12-17")),
        };
        snapshot.rows[1] = AchievementRowView {
            id: 14,
            title: Line::format(format_args!("Daredevil Circuit")),
            description: Line::format(format_args!("Complete all 250 stunt challenges.")),
            gamerscore: 40,
            tier: AchievementTier::Silver,
            percent: 48,
            max_value: 250,
            hidden: false,
            imported: false,
            unlocked_date: Line::new(),
        };
        snapshot.rows[2] = AchievementRowView {
            id: 12,
            title: Line::format(format_args!("Sunset Over Vice")),
            description: Line::format(format_args!("Complete the main story finale.")),
            gamerscore: 100,
            tier: AchievementTier::Gold,
            percent: 0,
            max_value: 1,
            hidden: true,
            imported: false,
            unlocked_date: Line::new(),
        };
        snapshot.len = 3;

        let mut quiet_result = Rig::quiet();
        quiet_result.host.achievements = Some(snapshot);
        quiet_result.open_settled();
        quiet_result
            .shell
            .open_achievements_tab(quiet_result.t, &quiet_result.host);
        assert_eq!(quiet_result.shell.tab(), Tab::Achievements);
        quiet_result.build();

        // Filter bar starts at focus 0: Right cycles All -> Unlocked -> Locked -> All.
        assert_eq!(
            quiet_result.shell.achievement_filter(),
            AchievementFilter::All
        );
        quiet_result.pad(PadButton::DpadRight);
        assert_eq!(
            quiet_result.shell.achievement_filter(),
            AchievementFilter::Unlocked
        );
        quiet_result.pad(PadButton::DpadRight);
        assert_eq!(
            quiet_result.shell.achievement_filter(),
            AchievementFilter::Locked
        );
        quiet_result.pad(PadButton::DpadRight);
        assert_eq!(
            quiet_result.shell.achievement_filter(),
            AchievementFilter::All
        );

        // Navigate down past 3 rows into settings strip: Toasts, Sound, Volume, Position, Secrets, Test Toast.
        for _ in 0..4 {
            quiet_result.pad(PadButton::DpadDown);
        }
        // Toasts: Auto -> On
        quiet_result.pad(PadButton::DpadRight);
        assert_eq!(
            quiet_result.host.ach_settings_saved.last().unwrap().toasts,
            AchievementToastsMode::On
        );
        // Sound: On -> Off
        quiet_result.pad(PadButton::DpadDown);
        quiet_result.pad(PadButton::A);
        assert!(!quiet_result.host.ach_settings_saved.last().unwrap().sound);
        // Volume: 50 -> 60
        quiet_result.pad(PadButton::DpadDown);
        quiet_result.pad(PadButton::DpadRight);
        assert_eq!(
            quiet_result.host.ach_settings_saved.last().unwrap().volume,
            60
        );
        // Position: TopCenter -> BottomCenter
        quiet_result.pad(PadButton::DpadDown);
        quiet_result.pad(PadButton::DpadRight);
        assert_eq!(
            quiet_result
                .host
                .ach_settings_saved
                .last()
                .unwrap()
                .position,
            AchievementToastPosition::BottomCenter
        );
        // Hide Secrets: true -> false
        quiet_result.pad(PadButton::DpadDown);
        quiet_result.pad(PadButton::A);
        assert!(
            !quiet_result
                .host
                .ach_settings_saved
                .last()
                .unwrap()
                .hide_secrets
        );
        // Test Toast button
        quiet_result.pad(PadButton::DpadDown);
        quiet_result.pad(PadButton::A);
        assert_eq!(quiet_result.host.ach_test_toasts, 1);
        assert!(quiet_result.shell.achievement_toast().is_some());
        assert!(quiet_result.build() != 0);

        // When disabled, Achievements tab is hidden and skipped by LB/RB.
        quiet_result
            .host
            .achievements
            .as_mut()
            .unwrap()
            .settings
            .enabled = false;
        quiet_result.shell.close(quiet_result.t);
        quiet_result.open_settled();
        assert!(!quiet_result.shell.achievements_enabled());
        assert_ne!(quiet_result.shell.tab(), Tab::Achievements);
        for _ in 0..Tab::ALL.len() {
            quiet_result.pad(PadButton::Rb);
            assert_ne!(quiet_result.shell.tab(), Tab::Achievements);
        }

        // Toggling the F10 master Achievements switch re-enables and disables the tab live.
        quiet_result
            .host
            .achievements
            .as_mut()
            .unwrap()
            .settings
            .enabled = true;
        quiet_result.shell.set_tab(Tab::Controls, quiet_result.t);
        quiet_result.focus(SettingId::Achievements);
        quiet_result.key(Key::Enter); // default ON -> OFF
        assert_eq!(
            quiet_result.host.persisted.last(),
            Some(&(SettingId::Achievements, value::OFF))
        );
        assert!(!quiet_result.shell.achievements_enabled());
        quiet_result.key(Key::Enter); // OFF -> ON
        assert_eq!(
            quiet_result.host.persisted.last(),
            Some(&(SettingId::Achievements, value::ON))
        );
        assert!(quiet_result.shell.achievements_enabled());
    }
}
