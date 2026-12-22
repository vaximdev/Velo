use velo_ui::primitives::Stamp;

use crate::host::GamePauseState;

pub const CHORD_WINDOW_S: f64 = 0.080;
pub const REPEAT_DELAY_S: f64 = 0.320;
pub const REPEAT_SLOW_S: f64 = 0.095;
pub const REPEAT_FAST_S: f64 = 0.045;
pub const REPEAT_RAMP_S: f64 = 1.2;
pub const STICK_DEADZONE: f32 = 0.30;
pub const STICK_PRESS: f32 = 0.55;
pub const STICK_RELEASE: f32 = 0.40;
const MAX_REPEATS_PER_TICK: u32 = 4;
const NAMED_KEYS: usize = 16;
const OWNER_WORDS: usize = (NAMED_KEYS + 256).div_ceil(64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    F9,
    F10,
    Up,
    Down,
    Left,
    Right,
    Enter,
    Escape,
    Tab,
    BackTab,
    M,
    X,
    ShiftF10,
    Other(u8),
}

impl Key {
    fn index(self) -> usize {
        match self {
            Key::F9 => 0,
            Key::F10 => 1,
            Key::Up => 2,
            Key::Down => 3,
            Key::Left => 4,
            Key::Right => 5,
            Key::Enter => 6,
            Key::Escape => 7,
            Key::Tab => 8,
            Key::BackTab => 9,
            Key::M => 10,
            Key::X => 11,
            Key::ShiftF10 => 12,
            Key::Other(code) => NAMED_KEYS + code as usize,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PadButton {
    Start,
    Select,
    DpadUp,
    DpadDown,
    DpadLeft,
    DpadRight,
    A,
    B,
    X,
    Y,
    Lb,
    Rb,
    Other(u8),
}

impl PadButton {
    fn index(self) -> usize {
        match self {
            PadButton::Start => 0,
            PadButton::Select => 1,
            PadButton::DpadUp => 2,
            PadButton::DpadDown => 3,
            PadButton::DpadLeft => 4,
            PadButton::DpadRight => 5,
            PadButton::A => 6,
            PadButton::B => 7,
            PadButton::X => 8,
            PadButton::Y => 9,
            PadButton::Lb => 10,
            PadButton::Rb => 11,
            PadButton::Other(code) => NAMED_KEYS + code as usize,
        }
    }

    fn partner(self) -> Option<PadButton> {
        match self {
            PadButton::Start => Some(PadButton::Select),
            PadButton::Select => Some(PadButton::Start),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PadFamily {
    Xbox,
    PlayStation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Device {
    Xbox,
    PlayStation,
    Keyboard,
}

impl From<PadFamily> for Device {
    fn from(padding_family: PadFamily) -> Self {
        match padding_family {
            PadFamily::Xbox => Device::Xbox,
            PadFamily::PlayStation => Device::PlayStation,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InputKind {
    Key {
        key: Key,
        down: bool,
    },
    Pad {
        button: PadButton,
        down: bool,
        family: PadFamily,
    },
    Stick {
        x: f32,
        y: f32,
        family: PadFamily,
    },
    PointerMove {
        x: f32,
        y: f32,
    },
    PointerButton {
        x: f32,
        y: f32,
        down: bool,
        displayed: Stamp,
    },
    Wheel {
        notches: i8,
    },
    FocusLost,
    ControllerDisconnected,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputEvent {
    pub t: f64,
    pub kind: InputKind,
}

impl InputEvent {
    pub fn focus_lost(amount: f64) -> Self {
        Self {
            t: amount,
            kind: InputKind::FocusLost,
        }
    }

    pub fn controller_disconnected(amount: f64) -> Self {
        Self {
            t: amount,
            kind: InputKind::ControllerDisconnected,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Consume,
    Defer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    ToggleSheet,
    CycleHud,
    Nav(Dir),
    Activate,
    Back,
    PrevTab,
    NextTab,
    FixOrUndo,
    ToggleMode,
    Scroll(i8),
    Click { x: f32, y: f32, displayed: Stamp },
    Hover { x: f32, y: f32 },
    Device(Device),
    Search,
    Type(u8),
}

/// The backspace byte [`Action::Type`] carries to remove the query's last character.
pub const BACKSPACE: u8 = 0x08;
const SLASH: u8 = 0xBF;

const ACTIONS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Actions {
    buf: [Action; ACTIONS],
    len: usize,
}

impl Default for Actions {
    fn default() -> Self {
        Self {
            buf: [Action::Back; ACTIONS],
            len: 0,
        }
    }
}

impl Actions {
    fn push(&mut self, action: Action) {
        if self.len < ACTIONS {
            self.buf[self.len] = action;
            self.len += 1;
        }
    }

    pub fn as_slice(&self) -> &[Action] {
        &self.buf[..self.len]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Replay {
    pub button: PadButton,
    pub family: PadFamily,
}

pub const REPLAYS: usize = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Replays {
    buf: [Replay; REPLAYS],
    len: usize,
}

impl Default for Replays {
    fn default() -> Self {
        Self {
            buf: [Replay {
                button: PadButton::Other(0),
                family: PadFamily::Xbox,
            }; REPLAYS],
            len: 0,
        }
    }
}

impl Replays {
    fn one(replay: Replay) -> Self {
        let mut output = Self::default();
        output.buf[0] = replay;
        output.len = 1;
        output
    }

    pub fn as_slice(&self) -> &[Replay] {
        &self.buf[..self.len]
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Routed {
    pub verdict: Verdict,
    pub replays: Replays,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RouteCtx {
    pub sheet_open: bool,
    pub pause: GamePauseState,
    pub searching: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Game,
    Overlay,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Owners {
    game: [u64; OWNER_WORDS],
    overlay: [u64; OWNER_WORDS],
}

impl Owners {
    fn mask(number: usize) -> (usize, u64) {
        (number / 64, 1 << (number % 64))
    }

    fn get(&self, number: usize) -> Option<Owner> {
        let (w, b) = Self::mask(number);
        if self.game[w] & b != 0 {
            Some(Owner::Game)
        } else if self.overlay[w] & b != 0 {
            Some(Owner::Overlay)
        } else {
            None
        }
    }

    fn claim(&mut self, number: usize, verdict: Verdict) {
        let (w, b) = Self::mask(number);
        self.game[w] &= !b;
        self.overlay[w] &= !b;
        match verdict {
            Verdict::Pass => self.game[w] |= b,
            Verdict::Consume => self.overlay[w] |= b,
            Verdict::Defer => {}
        }
    }

    fn release(&mut self, number: usize) -> Verdict {
        let holder = self.get(number);
        self.claim(number, Verdict::Defer);
        match holder {
            Some(Owner::Overlay) => Verdict::Consume,
            _ => Verdict::Pass,
        }
    }

    fn game_held(&self) -> bool {
        self.game.iter().any(|&this_game| this_game != 0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Key(Key),
    Pad(PadButton),
    Stick,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Repeat {
    dir: Dir,
    source: Source,
    t_down: f64,
    next: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Pending {
    button: PadButton,
    family: PadFamily,
    t: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InputController {
    device: Device,
    pending: Option<Pending>,
    held: [Option<f64>; 2],
    keys: Owners,
    pads: Owners,
    pointer: Option<Owner>,
    repeat: Option<Repeat>,
    stick: Option<Dir>,
}

impl Default for InputController {
    fn default() -> Self {
        Self::new()
    }
}

pub fn repeat_interval(retained: f64) -> f64 {
    let u = ((retained - REPEAT_DELAY_S) / REPEAT_RAMP_S).clamp(0.0, 1.0);
    let smooth = u * u * (3.0 - 2.0 * u);
    REPEAT_SLOW_S + (REPEAT_FAST_S - REPEAT_SLOW_S) * smooth
}

fn chord_slot(padding_button: PadButton) -> usize {
    match padding_button {
        PadButton::Start => 0,
        _ => 1,
    }
}

fn pad_dir(padding_button: PadButton) -> Option<Dir> {
    match padding_button {
        PadButton::DpadUp => Some(Dir::Up),
        PadButton::DpadDown => Some(Dir::Down),
        PadButton::DpadLeft => Some(Dir::Left),
        PadButton::DpadRight => Some(Dir::Right),
        _ => None,
    }
}

fn typed(lookup_key: Key) -> Option<u8> {
    match lookup_key {
        Key::M => Some(b'm'),
        Key::X => Some(b'x'),
        Key::Other(code @ 0x41..=0x5A) => Some(code.to_ascii_lowercase()),
        Key::Other(code @ (0x30..=0x39 | 0x20 | BACKSPACE)) => Some(code),
        Key::Other(0xBD) => Some(b'-'),
        _ => None,
    }
}

fn key_dir(lookup_key: Key) -> Option<Dir> {
    match lookup_key {
        Key::Up => Some(Dir::Up),
        Key::Down => Some(Dir::Down),
        Key::Left => Some(Dir::Left),
        Key::Right => Some(Dir::Right),
        _ => None,
    }
}

pub fn stick_dir(x: f32, y: f32, current: Option<Dir>) -> Option<Dir> {
    let sqrt_result = (x * x + y * y).sqrt();
    if sqrt_result < STICK_DEADZONE {
        return None;
    }
    let dominant = if x.abs() > y.abs() {
        if x > 0.0 { Dir::Right } else { Dir::Left }
    } else if y > 0.0 {
        Dir::Up
    } else {
        Dir::Down
    };
    match current {
        Some(this_current) if sqrt_result >= STICK_RELEASE && this_current == dominant => {
            Some(this_current)
        }
        _ if sqrt_result >= STICK_PRESS => Some(dominant),
        Some(this_current) if sqrt_result >= STICK_RELEASE => Some(this_current),
        _ => None,
    }
}

fn open_verdict(context: RouteCtx) -> Verdict {
    if context.sheet_open {
        Verdict::Consume
    } else {
        Verdict::Pass
    }
}

impl InputController {
    pub fn new() -> Self {
        Self {
            device: Device::Keyboard,
            pending: None,
            held: [None; 2],
            keys: Owners::default(),
            pads: Owners::default(),
            pointer: None,
            repeat: None,
            stick: None,
        }
    }

    pub fn device(&self) -> Device {
        self.device
    }

    pub fn key_owner(&self, lookup_key: Key) -> Option<Owner> {
        self.keys.get(lookup_key.index())
    }

    pub fn pad_owner(&self, button: PadButton) -> Option<Owner> {
        self.pads.get(button.index())
    }

    pub fn game_holds_anything(&self) -> bool {
        self.keys.game_held() || self.pads.game_held() || self.pointer == Some(Owner::Game)
    }

    pub fn reset_held(&mut self) {
        self.repeat = None;
    }

    pub fn repeating(&self) -> bool {
        self.repeat.is_some()
    }

    fn note_device(&mut self, this_device: Device, actions: &mut Actions) {
        if self.device != this_device {
            self.device = this_device;
            actions.push(Action::Device(this_device));
        }
    }

    fn flush_pending(&mut self) -> Replays {
        match self.pending.take() {
            Some(this_pending) => {
                self.pads.claim(this_pending.button.index(), Verdict::Pass);
                Replays::one(Replay {
                    button: this_pending.button,
                    family: this_pending.family,
                })
            }
            None => Replays::default(),
        }
    }

    fn start_repeat(&mut self, folder: Dir, source: Source, amount: f64) {
        self.repeat = Some(Repeat {
            dir: folder,
            source,
            t_down: amount,
            next: amount + REPEAT_DELAY_S,
        });
    }

    fn stop_repeat(&mut self, source: Source) {
        if self
            .repeat
            .is_some_and(|this_repeat| this_repeat.source == source)
        {
            self.repeat = None;
        }
    }

    fn focus_lost(&mut self) {
        self.reset_held();
        if let Some(this_pending) = self.pending.take() {
            self.pads
                .claim(this_pending.button.index(), Verdict::Consume);
        }
        self.held = [None; 2];
    }

    /// Forgets every held key, button and pointer press and returns a deferred Start or Select to the game.
    pub fn release_all(&mut self) -> Replays {
        let replays = self.flush_pending();
        self.reset_held();
        self.held = [None; 2];
        self.keys = Owners::default();
        self.pads = Owners::default();
        self.pointer = None;
        self.stick = None;
        replays
    }

    fn controller_disconnected(&mut self) {
        self.reset_held();
        self.pending = None;
        self.held = [None; 2];
        self.pads = Owners::default();
        self.stick = None;
    }

    pub fn route(&mut self, input_event: InputEvent, context: RouteCtx) -> (Routed, Actions) {
        let mut actions = Actions::default();
        let mut replays = Replays::default();
        let verdict = match input_event.kind {
            InputKind::Key {
                key: lookup_key,
                down,
            } => {
                self.note_device(Device::Keyboard, &mut actions);
                self.route_key(lookup_key, down, input_event.t, context, &mut actions)
            }
            InputKind::Pad {
                button,
                down,
                family,
            } => {
                self.note_device(family.into(), &mut actions);
                let (v, r) =
                    self.route_pad(button, down, family, input_event.t, context, &mut actions);
                replays = r;
                v
            }
            InputKind::Stick { x, y, family } => {
                if (x * x + y * y).sqrt() >= STICK_DEADZONE {
                    self.note_device(family.into(), &mut actions);
                }
                self.route_stick(x, y, input_event.t, context, &mut actions)
            }
            InputKind::PointerMove { x, y } => {
                self.note_device(Device::Keyboard, &mut actions);
                if context.sheet_open {
                    actions.push(Action::Hover { x, y });
                }
                open_verdict(context)
            }
            InputKind::PointerButton {
                x,
                y,
                down,
                displayed,
            } => {
                self.note_device(Device::Keyboard, &mut actions);
                self.route_pointer(x, y, down, displayed, context, &mut actions)
            }
            InputKind::Wheel { notches } => {
                self.note_device(Device::Keyboard, &mut actions);
                if context.sheet_open && notches != 0 {
                    actions.push(Action::Scroll(notches));
                }
                open_verdict(context)
            }
            InputKind::FocusLost => {
                self.focus_lost();
                Verdict::Pass
            }
            InputKind::ControllerDisconnected => {
                self.controller_disconnected();
                Verdict::Pass
            }
        };
        (Routed { verdict, replays }, actions)
    }

    fn route_pointer(
        &mut self,
        x: f32,
        y: f32,
        down: bool,
        displayed: Stamp,
        context: RouteCtx,
        actions: &mut Actions,
    ) -> Verdict {
        if !down {
            return match self.pointer.take() {
                Some(Owner::Overlay) => Verdict::Consume,
                _ => Verdict::Pass,
            };
        }
        if let Some(Owner::Game) = self.pointer {
            return Verdict::Pass;
        }
        if !context.sheet_open {
            self.pointer = Some(Owner::Game);
            return Verdict::Pass;
        }
        self.pointer = Some(Owner::Overlay);
        actions.push(Action::Click { x, y, displayed });
        Verdict::Consume
    }

    fn route_key(
        &mut self,
        lookup_key: Key,
        down: bool,
        amount: f64,
        context: RouteCtx,
        actions: &mut Actions,
    ) -> Verdict {
        let index_result = lookup_key.index();
        if !down {
            self.stop_repeat(Source::Key(lookup_key));
            return self.keys.release(index_result);
        }
        match self.keys.get(index_result) {
            Some(Owner::Game) => return Verdict::Pass,
            Some(Owner::Overlay) => return Verdict::Consume,
            None => {}
        }
        let press_key_result = self.press_key(lookup_key, amount, context, actions);
        self.keys.claim(index_result, press_key_result);
        press_key_result
    }

    fn press_key(
        &mut self,
        lookup_key: Key,
        amount: f64,
        context: RouteCtx,
        actions: &mut Actions,
    ) -> Verdict {
        match lookup_key {
            Key::F9 => {
                actions.push(Action::CycleHud);
                return Verdict::Consume;
            }
            Key::F10 | Key::ShiftF10 if context.sheet_open || context.pause.allows_sheet() => {
                actions.push(Action::ToggleSheet);
                return Verdict::Consume;
            }
            _ => {}
        }
        if !context.sheet_open {
            return Verdict::Pass;
        }
        if context.searching
            && let Some(c) = typed(lookup_key)
        {
            actions.push(Action::Type(c));
            return Verdict::Consume;
        }
        if lookup_key == Key::Other(SLASH) {
            actions.push(Action::Search);
            return Verdict::Consume;
        }
        if let Some(d) = key_dir(lookup_key) {
            actions.push(Action::Nav(d));
            self.start_repeat(d, Source::Key(lookup_key), amount);
            return Verdict::Consume;
        }
        let action = match lookup_key {
            Key::Enter => Some(Action::Activate),
            Key::Escape => Some(Action::Back),
            Key::Tab => Some(Action::NextTab),
            Key::BackTab => Some(Action::PrevTab),
            Key::M => Some(Action::ToggleMode),
            Key::X => Some(Action::FixOrUndo),
            _ => None,
        };
        if let Some(this_action) = action {
            actions.push(this_action);
        }
        Verdict::Consume
    }

    fn route_pad(
        &mut self,
        button: PadButton,
        down: bool,
        family: PadFamily,
        amount: f64,
        context: RouteCtx,
        actions: &mut Actions,
    ) -> (Verdict, Replays) {
        if !down {
            return self.release_pad(button);
        }
        let index_result = button.index();
        match self.pads.get(index_result) {
            Some(Owner::Game) => return (Verdict::Pass, Replays::default()),
            Some(Owner::Overlay) => return (Verdict::Consume, Replays::default()),
            None if self
                .pending
                .is_some_and(|this_pending| this_pending.button == button) =>
            {
                return (Verdict::Defer, Replays::default());
            }
            None => {}
        }
        let (v, replays) = match button.partner() {
            Some(partner) => {
                self.press_chord_button(button, partner, family, amount, context, actions)
            }
            None => {
                let replays = self.flush_pending();
                (self.press_pad(button, amount, context, actions), replays)
            }
        };
        self.pads.claim(index_result, v);
        (v, replays)
    }

    fn press_pad(
        &mut self,
        button: PadButton,
        amount: f64,
        context: RouteCtx,
        actions: &mut Actions,
    ) -> Verdict {
        if !context.sheet_open {
            return Verdict::Pass;
        }
        if let Some(d) = pad_dir(button) {
            actions.push(Action::Nav(d));
            self.start_repeat(d, Source::Pad(button), amount);
            return Verdict::Consume;
        }
        let action = match button {
            PadButton::A => Some(Action::Activate),
            PadButton::B => Some(Action::Back),
            PadButton::X => Some(Action::FixOrUndo),
            PadButton::Y => Some(Action::ToggleMode),
            PadButton::Lb => Some(Action::PrevTab),
            PadButton::Rb => Some(Action::NextTab),
            _ => None,
        };
        if let Some(this_action) = action {
            actions.push(this_action);
        }
        Verdict::Consume
    }

    fn release_pad(&mut self, button: PadButton) -> (Verdict, Replays) {
        self.stop_repeat(Source::Pad(button));
        if button.partner().is_some() {
            self.held[chord_slot(button)] = None;
        }
        let replays = if self
            .pending
            .is_some_and(|this_pending| this_pending.button == button)
        {
            self.flush_pending()
        } else {
            Replays::default()
        };
        (self.pads.release(button.index()), replays)
    }

    fn press_chord_button(
        &mut self,
        button: PadButton,
        partner: PadButton,
        family: PadFamily,
        amount: f64,
        context: RouteCtx,
        actions: &mut Actions,
    ) -> (Verdict, Replays) {
        let partner_t = self.held[chord_slot(partner)];
        self.held[chord_slot(button)] = Some(amount);
        let chord = match button {
            // Holding Select and pressing Start triggers the chord at any hold duration.
            PadButton::Start => partner_t.is_some(),
            // Pressing Select shortly after Start still triggers if within CHORD_WINDOW_S.
            PadButton::Select => {
                partner_t.is_some_and(|this_partner_t| amount - this_partner_t <= CHORD_WINDOW_S)
            }
            _ => false,
        };
        if context.sheet_open {
            if chord {
                actions.push(Action::ToggleSheet);
            }
            return (Verdict::Consume, self.flush_pending());
        }
        if !context.pause.allows_sheet() || context.pause == GamePauseState::Loading {
            return (Verdict::Pass, self.flush_pending());
        }
        if context.pause == GamePauseState::NativePauseMenu {
            let replays = self.flush_pending();
            if chord {
                actions.push(Action::ToggleSheet);
                return (Verdict::Consume, replays);
            }
            return (Verdict::Pass, replays);
        }
        // Reclaim a pending partner (Select pressed simultaneously or <= CHORD_WINDOW_S ago)
        // so neither button leaks to the game.
        if let Some(this_pending) = self.pending {
            if this_pending.button == partner && amount - this_pending.t <= CHORD_WINDOW_S {
                self.pending = None;
                self.pads.claim(partner.index(), Verdict::Consume);
                actions.push(Action::ToggleSheet);
                return (Verdict::Consume, Replays::default());
            }
        }
        // Partner already held (e.g. Select held > CHORD_WINDOW_S + Start tap): toggle cleanly
        // while keeping the forwarded partner owned by the game for its eventual release.
        if chord {
            let replays = self.flush_pending();
            actions.push(Action::ToggleSheet);
            return (Verdict::Consume, replays);
        }
        // Never defer solo Start: pass straight to the title with 0 ms latency.
        if button == PadButton::Start {
            return (Verdict::Pass, self.flush_pending());
        }
        // Solo Select defers briefly (<= CHORD_WINDOW_S = 80 ms) so simultaneous Start+Select
        // or Select+Start suppresses both buttons cleanly.
        let replays = self.flush_pending();
        self.pending = Some(Pending {
            button,
            family,
            t: amount,
        });
        (Verdict::Defer, replays)
    }

    fn route_stick(
        &mut self,
        x: f32,
        y: f32,
        amount: f64,
        context: RouteCtx,
        actions: &mut Actions,
    ) -> Verdict {
        let following = stick_dir(x, y, self.stick);
        if following != self.stick {
            self.stop_repeat(Source::Stick);
            self.stick = following;
            if let (Some(d), true) = (following, context.sheet_open) {
                actions.push(Action::Nav(d));
                self.start_repeat(d, Source::Stick, amount);
            }
        }
        open_verdict(context)
    }

    pub fn tick(&mut self, amount: f64, context: RouteCtx) -> (Actions, Replays) {
        let mut actions = Actions::default();
        let replays = if self
            .pending
            .is_some_and(|this_pending| amount - this_pending.t > CHORD_WINDOW_S)
        {
            self.flush_pending()
        } else {
            Replays::default()
        };
        if !context.sheet_open {
            self.repeat = None;
            return (actions, replays);
        }
        if let Some(mut this_repeat) = self.repeat {
            let mut fired = 0;
            while this_repeat.next <= amount && fired < MAX_REPEATS_PER_TICK {
                actions.push(Action::Nav(this_repeat.dir));
                this_repeat.next += repeat_interval(this_repeat.next - this_repeat.t_down);
                fired += 1;
            }
            if this_repeat.next <= amount {
                this_repeat.next = amount + repeat_interval(amount - this_repeat.t_down);
            }
            self.repeat = Some(this_repeat);
        }
        (actions, replays)
    }

    pub fn pending_deadline(&self) -> Option<f64> {
        self.pending
            .map(|this_pending| this_pending.t + CHORD_WINDOW_S)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const PLAYING: RouteCtx = RouteCtx {
        sheet_open: false,
        pause: GamePauseState::Playing,
        searching: false,
    };
    const OPEN: RouteCtx = RouteCtx {
        sheet_open: true,
        pause: GamePauseState::Playing,
        searching: false,
    };
    const PAUSED: RouteCtx = RouteCtx {
        sheet_open: false,
        pause: GamePauseState::NativePauseMenu,
        searching: false,
    };

    fn pad(amount: f64, button: PadButton, down: bool) -> InputEvent {
        InputEvent {
            t: amount,
            kind: InputKind::Pad {
                button,
                down,
                family: PadFamily::Xbox,
            },
        }
    }

    fn key(amount: f64, lookup_key: Key, down: bool) -> InputEvent {
        InputEvent {
            t: amount,
            kind: InputKind::Key {
                key: lookup_key,
                down,
            },
        }
    }

    fn pointer(amount: f64, down: bool) -> InputEvent {
        InputEvent {
            t: amount,
            kind: InputKind::PointerButton {
                x: 10.0,
                y: 10.0,
                down,
                displayed: Stamp::default(),
            },
        }
    }

    fn verdict(
        input_controller: &mut InputController,
        input_event: InputEvent,
        context: RouteCtx,
    ) -> Verdict {
        input_controller.route(input_event, context).0.verdict
    }

    fn toggles(actions: &Actions) -> usize {
        actions
            .as_slice()
            .iter()
            .filter(|action| **action == Action::ToggleSheet)
            .count()
    }

    fn replayed(replays: &Replays) -> Vec<PadButton> {
        replays
            .as_slice()
            .iter()
            .map(|replay| replay.button)
            .collect()
    }

    #[test]
    fn solo_start_passes_with_zero_deferral_while_pad_chord_stays_on_by_default() {
        let defaults = crate::settings::Settings::defaults();
        assert!(
            defaults.is_on(crate::settings::SettingId::PadChord),
            "PadChord stays ON by default for Start+Select"
        );
        for context in [PLAYING, PAUSED] {
            let mut input_controller = InputController::new();
            let (r, a) = input_controller.route(pad(1.0, PadButton::Start, true), context);
            assert_eq!(
                r.verdict,
                Verdict::Pass,
                "{context:?}: solo Start must never defer"
            );
            assert!(r.replays.is_empty());
            assert_eq!(toggles(&a), 0);
            assert_eq!(input_controller.pending_deadline(), None);
            let (r_relative, _) =
                input_controller.route(pad(1.05, PadButton::Start, false), context);
            assert_eq!(r_relative.verdict, Verdict::Pass);
            assert!(r_relative.replays.is_empty());
            assert!(!input_controller.game_holds_anything());
        }
    }

    #[test]
    fn chord_opens_cleanly_on_simultaneous_or_select_held_plus_start() {
        // Simultaneous Start+Select (Select routed first at identical timestamp)
        // and Select followed by Start within CHORD_WINDOW_S suppress both buttons.
        for dt in [0.0, 0.05, 0.079] {
            let mut input_controller = InputController::new();
            assert_eq!(
                verdict(
                    &mut input_controller,
                    pad(1.0, PadButton::Select, true),
                    PLAYING
                ),
                Verdict::Defer
            );
            let (r, a) = input_controller.route(pad(1.0 + dt, PadButton::Start, true), PLAYING);
            assert_eq!(r.verdict, Verdict::Consume);
            assert!(r.replays.is_empty());
            assert_eq!(toggles(&a), 1);
            assert!(input_controller.tick(2.0, OPEN).1.is_empty());
            assert_eq!(
                verdict(
                    &mut input_controller,
                    pad(1.3, PadButton::Select, false),
                    OPEN
                ),
                Verdict::Consume
            );
            assert_eq!(
                verdict(
                    &mut input_controller,
                    pad(1.3, PadButton::Start, false),
                    OPEN
                ),
                Verdict::Consume
            );
            assert!(!input_controller.game_holds_anything());
        }

        // Hold Select past CHORD_WINDOW_S, then tap Start while Select stays held.
        let mut input_controller = InputController::new();
        assert_eq!(
            verdict(
                &mut input_controller,
                pad(1.0, PadButton::Select, true),
                PLAYING
            ),
            Verdict::Defer
        );
        let (_, rep) = input_controller.tick(1.081, PLAYING);
        assert_eq!(replayed(&rep), [PadButton::Select]);
        let (r, a) = input_controller.route(pad(1.25, PadButton::Start, true), PLAYING);
        assert_eq!(r.verdict, Verdict::Consume);
        assert_eq!(toggles(&a), 1);
        assert_eq!(
            verdict(
                &mut input_controller,
                pad(1.30, PadButton::Start, false),
                OPEN
            ),
            Verdict::Consume
        );
        assert_eq!(
            verdict(
                &mut input_controller,
                pad(1.35, PadButton::Select, false),
                OPEN
            ),
            Verdict::Pass,
            "forwarded Select still releases to the game"
        );
        assert!(!input_controller.game_holds_anything());
    }

    #[test]
    fn a_late_partner_after_release_is_two_native_presses_not_a_chord() {
        // Start pressed alone passes immediately; Select arriving after CHORD_WINDOW_S defers alone.
        let mut input_controller = InputController::new();
        assert_eq!(
            verdict(
                &mut input_controller,
                pad(1.0, PadButton::Start, true),
                PLAYING
            ),
            Verdict::Pass
        );
        assert_eq!(
            input_controller.pad_owner(PadButton::Start),
            Some(Owner::Game)
        );
        let (r, a) = input_controller.route(pad(1.081, PadButton::Select, true), PLAYING);
        assert_eq!(r.verdict, Verdict::Defer);
        assert_eq!(toggles(&a), 0);

        // Select pressed and released past CHORD_WINDOW_S followed by Start is two native presses.
        let mut input_controller = InputController::new();
        assert_eq!(
            verdict(
                &mut input_controller,
                pad(1.0, PadButton::Select, true),
                PLAYING
            ),
            Verdict::Defer
        );
        let (a, r) = input_controller.tick(1.079, PLAYING);
        assert!(a.as_slice().is_empty() && r.is_empty());
        let (_, r) = input_controller.tick(1.081, PLAYING);
        assert_eq!(replayed(&r), [PadButton::Select]);
        assert_eq!(
            verdict(
                &mut input_controller,
                pad(1.082, PadButton::Select, false),
                PLAYING
            ),
            Verdict::Pass
        );
        let (r, a) = input_controller.route(pad(1.085, PadButton::Start, true), PLAYING);
        assert_eq!(r.verdict, Verdict::Pass);
        assert_eq!(toggles(&a), 0);
    }

    #[test]
    fn a_lone_select_tap_replays_its_press_ahead_of_its_release() {
        let mut input_controller = InputController::new();
        assert_eq!(
            verdict(
                &mut input_controller,
                pad(2.0, PadButton::Select, true),
                PLAYING
            ),
            Verdict::Defer
        );
        let (r, _) = input_controller.route(pad(2.05, PadButton::Select, false), PLAYING);
        assert_eq!(r.verdict, Verdict::Pass);
        assert_eq!(replayed(&r.replays), [PadButton::Select]);
        assert_eq!(input_controller.pending_deadline(), None);
        assert!(input_controller.tick(3.0, PLAYING).1.is_empty());
        assert!(!input_controller.game_holds_anything());
    }

    #[test]
    fn another_button_replays_a_deferred_select_ahead_of_itself() {
        let mut input_controller = InputController::new();
        input_controller.route(pad(0.0, PadButton::Select, true), PLAYING);
        let (r, _) = input_controller.route(pad(0.05, PadButton::A, true), PLAYING);
        assert_eq!(r.verdict, Verdict::Pass);
        assert_eq!(replayed(&r.replays), [PadButton::Select]);
        assert_eq!(
            input_controller.pad_owner(PadButton::Select),
            Some(Owner::Game)
        );
    }

    #[test]
    fn repeated_lone_taps_deliver_start_immediately_and_replay_select_once() {
        let mut input_controller = InputController::new();
        let mut t = 0.0;
        let mut downs = 0;
        for index in 0..32 {
            let b = if index % 2 == 0 {
                PadButton::Start
            } else {
                PadButton::Select
            };
            let (r, _) = input_controller.route(pad(t, b, true), PLAYING);
            if b == PadButton::Start {
                assert_eq!(r.verdict, Verdict::Pass);
                downs += 1;
            } else {
                assert_eq!(r.verdict, Verdict::Defer);
                downs += r.replays.as_slice().len();
            }
            t += 0.3;
            let (_, rep) = input_controller.tick(t, PLAYING);
            downs += rep.as_slice().len();
            let (r, _) = input_controller.route(pad(t, b, false), PLAYING);
            downs += r.replays.as_slice().len();
            assert_eq!(r.verdict, Verdict::Pass);
            t += 0.3;
        }
        assert_eq!(downs, 32);
        assert!(!input_controller.game_holds_anything());
    }

    #[test]
    fn native_pause_menu_input_always_passes_through() {
        let mut input_controller = InputController::new();
        for item in [
            PadButton::Start,
            PadButton::A,
            PadButton::B,
            PadButton::DpadDown,
            PadButton::Lb,
        ] {
            assert_eq!(
                verdict(&mut input_controller, pad(0.0, item, true), PAUSED),
                Verdict::Pass,
                "{item:?}"
            );
            assert_eq!(
                verdict(&mut input_controller, pad(0.5, item, false), PAUSED),
                Verdict::Pass,
                "{item:?}"
            );
        }
        assert_eq!(
            verdict(&mut input_controller, key(1.0, Key::Escape, true), PAUSED),
            Verdict::Pass
        );
        assert_eq!(
            verdict(
                &mut input_controller,
                InputEvent {
                    t: 1.0,
                    kind: InputKind::Stick {
                        x: 0.0,
                        y: -1.0,
                        family: PadFamily::Xbox
                    }
                },
                PAUSED
            ),
            Verdict::Pass
        );
    }

    #[test]
    fn the_pause_menu_chord_returns_the_forwarded_select_release_to_the_game() {
        let mut input_controller = InputController::new();
        assert_eq!(
            verdict(
                &mut input_controller,
                pad(0.0, PadButton::Select, true),
                PAUSED
            ),
            Verdict::Pass
        );
        let (r, a) = input_controller.route(pad(0.1, PadButton::Start, true), PAUSED);
        assert_eq!(r.verdict, Verdict::Consume);
        assert_eq!(toggles(&a), 1);
        assert_eq!(
            verdict(
                &mut input_controller,
                pad(0.3, PadButton::Select, false),
                OPEN
            ),
            Verdict::Pass
        );
        assert_eq!(
            verdict(
                &mut input_controller,
                pad(0.3, PadButton::Start, false),
                OPEN
            ),
            Verdict::Consume
        );
        assert!(!input_controller.game_holds_anything());
    }

    #[test]
    fn a_gameplay_key_held_across_f10_releases_to_the_game() {
        let w = Key::Other(0x57);
        let mut input_controller = InputController::new();
        assert_eq!(
            verdict(&mut input_controller, key(0.0, w, true), PLAYING),
            Verdict::Pass
        );
        assert_eq!(
            verdict(
                &mut input_controller,
                key(0.1, Key::Other(0x41), true),
                PLAYING
            ),
            Verdict::Pass
        );
        let (r, a) = input_controller.route(key(0.2, Key::F10, true), PLAYING);
        assert_eq!((r.verdict, toggles(&a)), (Verdict::Consume, 1));
        assert_eq!(
            verdict(&mut input_controller, key(0.25, w, true), OPEN),
            Verdict::Pass
        );
        assert_eq!(
            verdict(&mut input_controller, key(0.3, w, false), OPEN),
            Verdict::Pass
        );
        assert_eq!(
            verdict(
                &mut input_controller,
                key(0.3, Key::Other(0x41), false),
                OPEN
            ),
            Verdict::Pass
        );
        assert_eq!(
            verdict(
                &mut input_controller,
                key(0.4, Key::Other(0x44), true),
                OPEN
            ),
            Verdict::Consume
        );
        assert_eq!(
            verdict(
                &mut input_controller,
                key(0.5, Key::Other(0x44), false),
                PLAYING
            ),
            Verdict::Consume
        );
        assert!(!input_controller.game_holds_anything());
    }

    #[test]
    fn a_pad_button_and_the_pointer_held_across_the_chord_release_to_the_game() {
        let mut input_controller = InputController::new();
        assert_eq!(
            verdict(&mut input_controller, pad(0.0, PadButton::A, true), PLAYING),
            Verdict::Pass
        );
        assert_eq!(
            verdict(&mut input_controller, pointer(0.0, true), PLAYING),
            Verdict::Pass
        );
        input_controller.route(pad(0.1, PadButton::Select, true), PLAYING);
        let (r, a) = input_controller.route(pad(0.15, PadButton::Start, true), PLAYING);
        assert_eq!((r.verdict, toggles(&a)), (Verdict::Consume, 1));
        assert_eq!(
            verdict(&mut input_controller, pad(0.3, PadButton::A, false), OPEN),
            Verdict::Pass
        );
        assert_eq!(
            verdict(&mut input_controller, pointer(0.3, false), OPEN),
            Verdict::Pass
        );
        assert_eq!(
            verdict(&mut input_controller, pointer(0.4, true), OPEN),
            Verdict::Consume
        );
        assert_eq!(
            verdict(&mut input_controller, pointer(0.5, false), PLAYING),
            Verdict::Consume
        );
        assert!(!input_controller.game_holds_anything());
    }

    #[test]
    fn loading_accepts_f10_but_neither_loading_nor_cutscenes_delay_the_pad() {
        for pause in [GamePauseState::Cutscene, GamePauseState::Loading] {
            let context = RouteCtx {
                sheet_open: false,
                pause,
                searching: false,
            };
            let mut input_controller = InputController::new();
            let (r, a) = input_controller.route(key(0.0, Key::F10, true), context);
            let loading = pause == GamePauseState::Loading;
            assert_eq!(
                r.verdict,
                if loading {
                    Verdict::Consume
                } else {
                    Verdict::Pass
                }
            );
            assert_eq!(toggles(&a), usize::from(loading));
            assert_eq!(
                verdict(
                    &mut input_controller,
                    pad(0.0, PadButton::Start, true),
                    context
                ),
                Verdict::Pass
            );
            let (r, a) = input_controller.route(pad(0.05, PadButton::Select, true), context);
            assert_eq!(r.verdict, Verdict::Pass);
            assert_eq!(toggles(&a), 0);
            let (r, a) = input_controller.route(key(0.0, Key::F9, true), context);
            assert_eq!(r.verdict, Verdict::Consume);
            assert_eq!(a.as_slice().last(), Some(&Action::CycleHud));
        }
    }

    #[test]
    fn f10_toggles_and_its_release_is_swallowed() {
        let mut input_controller = InputController::new();
        let (r, a) = input_controller.route(key(0.0, Key::F10, true), PLAYING);
        assert_eq!((r.verdict, toggles(&a)), (Verdict::Consume, 1));
        assert_eq!(
            verdict(&mut input_controller, key(0.1, Key::F10, false), OPEN),
            Verdict::Consume
        );
        assert_eq!(
            verdict(&mut input_controller, key(0.2, Key::Escape, true), OPEN),
            Verdict::Consume
        );
        assert_eq!(
            verdict(&mut input_controller, key(0.3, Key::Escape, false), PLAYING),
            Verdict::Consume
        );
        assert_eq!(
            verdict(&mut input_controller, key(0.4, Key::Escape, true), PLAYING),
            Verdict::Pass
        );
    }

    #[test]
    fn shift_f10_toggles_the_drawer_like_f10() {
        for context in [PLAYING, OPEN, PAUSED] {
            let mut input_controller = InputController::new();
            let (r, a) = input_controller.route(key(0.0, Key::ShiftF10, true), context);
            assert_eq!(r.verdict, Verdict::Consume);
            assert_eq!(a.as_slice(), &[Action::ToggleSheet]);
            assert_eq!(toggles(&a), 1);
            assert_eq!(
                verdict(
                    &mut input_controller,
                    key(0.1, Key::ShiftF10, false),
                    context
                ),
                Verdict::Consume
            );
        }
        let cutscene = RouteCtx {
            sheet_open: false,
            pause: GamePauseState::Cutscene,
            searching: false,
        };
        let mut input_controller = InputController::new();
        let (r, a) = input_controller.route(key(0.0, Key::ShiftF10, true), cutscene);
        assert_eq!((r.verdict, a.as_slice()), (Verdict::Pass, &[][..]));
    }

    #[test]
    fn release_all_forgets_every_owner_and_returns_a_deferred_select_to_the_game() {
        let mut input_controller = InputController::new();
        assert_eq!(
            verdict(&mut input_controller, key(0.0, Key::Escape, true), OPEN),
            Verdict::Consume
        );
        assert_eq!(
            verdict(&mut input_controller, pointer(0.0, true), OPEN),
            Verdict::Consume
        );
        assert_eq!(
            verdict(&mut input_controller, pad(0.0, PadButton::A, true), OPEN),
            Verdict::Consume
        );
        assert_eq!(
            verdict(
                &mut input_controller,
                pad(0.1, PadButton::Select, true),
                PLAYING
            ),
            Verdict::Defer
        );
        let replays = input_controller.release_all();
        assert_eq!(replayed(&replays), vec![PadButton::Select]);
        assert_eq!(input_controller.key_owner(Key::Escape), None);
        assert_eq!(input_controller.pad_owner(PadButton::A), None);
        assert_eq!(input_controller.pad_owner(PadButton::Select), None);
        assert_eq!(input_controller.pending_deadline(), None);
        assert_eq!(
            verdict(&mut input_controller, key(0.2, Key::Escape, true), PLAYING),
            Verdict::Pass
        );
        assert_eq!(
            verdict(&mut input_controller, pointer(0.2, true), PLAYING),
            Verdict::Pass
        );
        assert!(input_controller.release_all().is_empty());
    }

    #[test]
    fn an_os_repeat_of_a_held_key_is_not_a_new_press() {
        let mut input_controller = InputController::new();
        let (_, a) = input_controller.route(key(0.0, Key::F9, true), PLAYING);
        assert_eq!(a.as_slice().last(), Some(&Action::CycleHud));
        let (r, a) = input_controller.route(key(0.5, Key::F9, true), PLAYING);
        assert_eq!(r.verdict, Verdict::Consume);
        assert!(a.as_slice().is_empty());
    }

    #[test]
    fn hold_to_repeat_accelerates_from_320_ms_through_95_to_45() {
        let mut input_controller = InputController::new();
        let (_, a) = input_controller.route(pad(0.0, PadButton::DpadDown, true), OPEN);
        assert_eq!(
            a.as_slice(),
            &[Action::Device(Device::Xbox), Action::Nav(Dir::Down)]
        );
        let mut times = Vec::new();
        let mut t = 0.0;
        while t < 3.0 {
            t += 1.0 / 1000.0;
            for item in input_controller.tick(t, OPEN).0.as_slice() {
                assert_eq!(*item, Action::Nav(Dir::Down));
                times.push(t);
            }
        }
        assert!((times[0] - 0.320).abs() < 0.0015, "{}", times[0]);
        let first_gap = times[1] - times[0];
        assert!((first_gap - 0.095).abs() < 0.0015, "{first_gap}");
        let last_gap = times[times.len() - 1] - times[times.len() - 2];
        assert!((last_gap - 0.045).abs() < 0.0015, "{last_gap}");
        for pair in times.windows(3) {
            assert!(pair[2] - pair[1] <= pair[1] - pair[0] + 0.0015);
        }
        input_controller.route(pad(3.0, PadButton::DpadDown, false), OPEN);
        assert!(input_controller.tick(4.0, OPEN).0.as_slice().is_empty());
    }

    #[test]
    fn repeat_needs_an_accepted_press() {
        let mut input_controller = InputController::new();
        assert_eq!(
            verdict(
                &mut input_controller,
                pad(0.0, PadButton::DpadDown, true),
                PLAYING
            ),
            Verdict::Pass
        );
        assert!(input_controller.tick(1.0, OPEN).0.as_slice().is_empty());
    }

    #[test]
    fn a_hitch_never_bursts_more_than_four_repeats() {
        let mut input_controller = InputController::new();
        input_controller.route(key(0.0, Key::Down, true), OPEN);
        assert_eq!(input_controller.tick(5.0, OPEN).0.as_slice().len(), 4);
        assert!(input_controller.tick(5.01, OPEN).0.as_slice().is_empty());
    }

    fn navs(
        input_controller: &mut InputController,
        origin: f64,
        ticks: usize,
        context: RouteCtx,
    ) -> usize {
        (1..=ticks)
            .map(|index| {
                input_controller
                    .tick(origin + index as f64 * 0.1, context)
                    .0
                    .as_slice()
                    .len()
            })
            .sum()
    }

    #[test]
    fn focus_loss_and_reset_held_stop_repeat_at_once() {
        for lose in 0..3 {
            let mut input_controller = InputController::new();
            input_controller.route(key(0.0, Key::Right, true), OPEN);
            input_controller.route(pad(0.0, PadButton::Start, true), PLAYING);
            match lose {
                0 => {
                    input_controller.route(InputEvent::focus_lost(0.05), OPEN);
                }
                1 => input_controller.reset_held(),
                _ => {
                    input_controller.route(InputEvent::controller_disconnected(0.05), OPEN);
                }
            }
            assert!(!input_controller.repeating());
            assert_eq!(navs(&mut input_controller, 0.05, 10, OPEN), 0, "{lose}");
            assert_eq!(
                verdict(&mut input_controller, key(2.0, Key::Right, false), OPEN),
                Verdict::Consume
            );
        }
    }

    #[test]
    fn a_deferred_select_lost_to_focus_never_reaches_the_game_on_either_edge() {
        let mut input_controller = InputController::new();
        input_controller.route(pad(0.0, PadButton::Select, true), PLAYING);
        let (r, _) = input_controller.route(InputEvent::focus_lost(0.05), PLAYING);
        assert!(r.replays.is_empty());
        assert!(input_controller.tick(1.0, PLAYING).1.is_empty());
        assert_eq!(
            verdict(
                &mut input_controller,
                pad(1.1, PadButton::Select, false),
                PLAYING
            ),
            Verdict::Consume
        );
        assert!(!input_controller.game_holds_anything());
    }

    #[test]
    fn a_controller_disconnect_drops_stick_and_pad_state_but_keeps_keys() {
        let mut input_controller = InputController::new();
        input_controller.route(key(0.0, Key::Other(0x57), true), PLAYING);
        input_controller.route(pad(0.0, PadButton::A, true), PLAYING);
        let stick = InputEvent {
            t: 0.0,
            kind: InputKind::Stick {
                x: 0.9,
                y: 0.0,
                family: PadFamily::Xbox,
            },
        };
        input_controller.route(stick, OPEN);
        assert!(input_controller.repeating());
        input_controller.route(InputEvent::controller_disconnected(0.1), OPEN);
        assert!(!input_controller.repeating());
        assert_eq!(input_controller.pad_owner(PadButton::A), None);
        assert_eq!(
            input_controller.key_owner(Key::Other(0x57)),
            Some(Owner::Game)
        );
        let (_, a) = input_controller.route(InputEvent { t: 0.2, ..stick }, OPEN);
        assert_eq!(a.as_slice().last(), Some(&Action::Nav(Dir::Right)));
    }

    #[test]
    fn stick_uses_a_radial_deadzone_with_hysteresis() {
        assert_eq!(stick_dir(0.2, 0.2, None), None);
        assert_eq!(stick_dir(0.5, 0.0, None), None);
        assert_eq!(stick_dir(0.6, 0.1, None), Some(Dir::Right));
        assert_eq!(stick_dir(0.45, 0.0, Some(Dir::Right)), Some(Dir::Right));
        assert_eq!(stick_dir(0.35, 0.0, Some(Dir::Right)), None);
        assert_eq!(stick_dir(0.1, -0.9, Some(Dir::Right)), Some(Dir::Down));
        assert_eq!(stick_dir(0.0, 0.7, None), Some(Dir::Up));
    }

    #[test]
    fn the_wheel_scrolls_only_an_open_sheet_and_otherwise_reaches_the_game() {
        let mut input_controller = InputController::new();
        let wheel = |notches| InputEvent {
            t: 0.0,
            kind: InputKind::Wheel { notches },
        };
        let (r, a) = input_controller.route(wheel(-2), OPEN);
        assert_eq!(r.verdict, Verdict::Consume);
        assert!(a.as_slice().contains(&Action::Scroll(-2)));
        let (r, a) = input_controller.route(wheel(1), PLAYING);
        assert_eq!(r.verdict, Verdict::Pass);
        assert!(!a.as_slice().iter().any(|a| matches!(a, Action::Scroll(_))));
        let (_, a) = input_controller.route(wheel(0), OPEN);
        assert!(!a.as_slice().iter().any(|a| matches!(a, Action::Scroll(_))));
    }

    #[test]
    fn the_last_touched_device_drives_prompts() {
        let mut input_controller = InputController::new();
        let (_, a) = input_controller.route(
            InputEvent {
                t: 0.0,
                kind: InputKind::Pad {
                    button: PadButton::A,
                    down: true,
                    family: PadFamily::PlayStation,
                },
            },
            OPEN,
        );
        assert_eq!(a.as_slice()[0], Action::Device(Device::PlayStation));
        let (_, a) = input_controller.route(
            InputEvent {
                t: 0.1,
                kind: InputKind::PointerMove { x: 1.0, y: 1.0 },
            },
            OPEN,
        );
        assert_eq!(
            a.as_slice(),
            &[
                Action::Device(Device::Keyboard),
                Action::Hover { x: 1.0, y: 1.0 }
            ]
        );
        let (_, a) = input_controller.route(
            InputEvent {
                t: 0.2,
                kind: InputKind::Stick {
                    x: 0.1,
                    y: 0.1,
                    family: PadFamily::Xbox,
                },
            },
            OPEN,
        );
        assert!(a.as_slice().is_empty());
        assert_eq!(input_controller.device(), Device::Keyboard);
    }

    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    enum Phys {
        Key(Key),
        Pad(PadButton),
        Pointer,
    }

    #[derive(Default)]
    struct Game {
        held: HashSet<Phys>,
        downs: usize,
    }

    impl Game {
        fn down(&mut self, phys: Phys) {
            assert!(self.held.insert(phys), "{phys:?} pressed twice in the game");
            self.downs += 1;
        }

        fn up(&mut self, phys: Phys) {
            assert!(self.held.remove(&phys), "{phys:?} released without a press");
        }

        fn take(&mut self, replays: &Replays) {
            for replay in replays.as_slice() {
                self.down(Phys::Pad(replay.button));
            }
        }
    }

    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self, number: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) % number as u64) as usize
        }
    }

    #[test]
    fn every_press_the_game_sees_is_released_and_none_is_released_twice() {
        let inputs = [
            Phys::Key(Key::F9),
            Phys::Key(Key::F10),
            Phys::Key(Key::Right),
            Phys::Key(Key::Down),
            Phys::Key(Key::Enter),
            Phys::Key(Key::Escape),
            Phys::Key(Key::X),
            Phys::Key(Key::Other(0x41)),
            Phys::Key(Key::Other(0x57)),
            Phys::Pad(PadButton::Start),
            Phys::Pad(PadButton::Select),
            Phys::Pad(PadButton::DpadRight),
            Phys::Pad(PadButton::A),
            Phys::Pad(PadButton::B),
            Phys::Pad(PadButton::Other(3)),
            Phys::Pointer,
        ];
        let pauses = [
            GamePauseState::Playing,
            GamePauseState::NativePauseMenu,
            GamePauseState::Cutscene,
            GamePauseState::Loading,
        ];
        let mut total_downs = 0;
        for random_seed in 1..=24u64 {
            let mut random = Lcg(random_seed);
            let mut input_controller = InputController::new();
            let mut game = Game::default();
            let mut retained: HashSet<Phys> = HashSet::new();
            let mut context = PLAYING;
            let mut t = 0.0;
            for _ in 0..4000 {
                t += [0.0, 0.01, 0.05, 0.12, 0.2, 0.4][random.next(6)];
                match random.next(40) {
                    0 => {
                        context.pause = pauses[random.next(4)];
                        if context.pause != GamePauseState::Playing {
                            context.sheet_open = false;
                        }
                        input_controller.reset_held();
                        continue;
                    }
                    1 => {
                        input_controller.route(InputEvent::focus_lost(t), context);
                        continue;
                    }
                    2 => {
                        input_controller.route(InputEvent::controller_disconnected(t), context);
                        retained.retain(|p| !matches!(p, Phys::Pad(_)));
                        game.held.retain(|p| !matches!(p, Phys::Pad(_)));
                        continue;
                    }
                    3..=8 => {
                        let (actions, replays) = input_controller.tick(t, context);
                        game.take(&replays);
                        apply(&mut context, &actions);
                        continue;
                    }
                    _ => {}
                }
                let input = inputs[random.next(inputs.len())];
                let down = !retained.contains(&input);
                if down {
                    retained.insert(input);
                } else {
                    retained.remove(&input);
                }
                let category = match input {
                    Phys::Key(lookup_key) => InputKind::Key {
                        key: lookup_key,
                        down,
                    },
                    Phys::Pad(button) => InputKind::Pad {
                        button,
                        down,
                        family: PadFamily::Xbox,
                    },
                    Phys::Pointer => InputKind::PointerButton {
                        x: 0.0,
                        y: 0.0,
                        down,
                        displayed: Stamp::default(),
                    },
                };
                let (routed, actions) =
                    input_controller.route(InputEvent { t, kind: category }, context);
                game.take(&routed.replays);
                if routed.verdict == Verdict::Pass {
                    if down {
                        game.down(input);
                    } else {
                        game.up(input);
                    }
                }
                apply(&mut context, &actions);
            }
            for item in retained.drain() {
                let category = match item {
                    Phys::Key(lookup_key) => InputKind::Key {
                        key: lookup_key,
                        down: false,
                    },
                    Phys::Pad(button) => InputKind::Pad {
                        button,
                        down: false,
                        family: PadFamily::Xbox,
                    },
                    Phys::Pointer => InputKind::PointerButton {
                        x: 0.0,
                        y: 0.0,
                        down: false,
                        displayed: Stamp::default(),
                    },
                };
                let (routed, _) = input_controller.route(InputEvent { t, kind: category }, context);
                game.take(&routed.replays);
                if routed.verdict == Verdict::Pass {
                    game.up(item);
                }
            }
            game.take(&input_controller.tick(t + 1.0, context).1);
            assert!(game.held.is_empty(), "seed {random_seed}: {:?}", game.held);
            assert!(
                !input_controller.game_holds_anything(),
                "seed {random_seed}"
            );
            total_downs += game.downs;
        }
        assert!(total_downs > 1000, "{total_downs}");
    }

    fn apply(context: &mut RouteCtx, actions: &Actions) {
        for action in actions.as_slice() {
            match action {
                Action::ToggleSheet if context.sheet_open => context.sheet_open = false,
                Action::ToggleSheet if context.pause.allows_sheet() => context.sheet_open = true,
                Action::Back if context.sheet_open => context.sheet_open = false,
                _ => {}
            }
        }
    }
}
