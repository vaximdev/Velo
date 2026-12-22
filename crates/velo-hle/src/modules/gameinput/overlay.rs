use super::lock;
use crate::mousehook;
use crate::settings;
use crate::settings::OverlaySettings;
use std::env;
use std::mem;
use std::sync::{Mutex, Once};

use velo_gpu::overlay::ingame;
use velo_ingame_ui::input::{InputKind, Key, PadButton, PadFamily, STICK_DEADZONE, STICK_PRESS};
use velo_ingame_ui::{GamePauseState, InputEvent, Replays, Routed, Verdict};

use super::{
    A, B, DOWN, KeyState, LEFT, LEFT_SHOULDER, MENU, PADS, PadState, RIGHT, RIGHT_SHOULDER, UP,
    VIEW, X, Y,
};

const SHIFTS: [u8; 3] = [0x10, 0xA0, 0xA1];

pub(super) fn shift_held(keys: &[KeyState]) -> bool {
    keys.iter()
        .any(|lookup_key| SHIFTS.contains(&lookup_key.virtual_key))
}

const TAB: u8 = 0x09;
const F10: u8 = 0x79;
const CHORD: u32 = MENU | VIEW;
const BUTTONS: [(u32, PadButton); 12] = [
    // Route Select (VIEW) before Start (MENU) so simultaneous Start+Select on the
    // same poll defers Select and immediately reclaims it when Start arrives.
    (VIEW, PadButton::Select),
    (MENU, PadButton::Start),
    (UP, PadButton::DpadUp),
    (DOWN, PadButton::DpadDown),
    (LEFT, PadButton::DpadLeft),
    (RIGHT, PadButton::DpadRight),
    (A, PadButton::A),
    (B, PadButton::B),
    (X, PadButton::X),
    (Y, PadButton::Y),
    (LEFT_SHOULDER, PadButton::Lb),
    (RIGHT_SHOULDER, PadButton::Rb),
];

pub(super) trait Router {
    fn route(&mut self, ev: InputEvent) -> Option<Routed>;
    fn tick(&mut self) -> Replays;
    fn set_pause(&mut self, pause: GamePauseState);
    fn chord_enabled(&self) -> bool;
    fn sheet_open(&self) -> bool;
    fn now(&self) -> f64;
}

pub(super) struct Live;

impl Router for Live {
    fn route(&mut self, input_event: InputEvent) -> Option<Routed> {
        ingame::route(input_event)
    }

    fn tick(&mut self) -> Replays {
        ingame::tick()
    }

    fn set_pause(&mut self, pause: GamePauseState) {
        ingame::set_pause(pause);
    }

    fn chord_enabled(&self) -> bool {
        ingame::chord_enabled()
    }

    fn sheet_open(&self) -> bool {
        ingame::is_open()
    }

    fn now(&self) -> f64 {
        ingame::now()
    }
}

pub(super) struct Bridge {
    keys: [bool; 256],
    any_key_down: bool,
    back_tab: bool,
    shift_f10: bool,
    masked_keys: [bool; 256],
    pads: [u32; PADS],
    present: [bool; PADS],
    masked: [u32; PADS],
    replay: [u32; PADS],
    owner: Option<usize>,
    sticks: [(f32, f32); PADS],
    pause: Option<GamePauseState>,
    focused: bool,
    pointer_at: Option<(f32, f32)>,
    pointer_left: bool,
}

impl Default for Bridge {
    fn default() -> Self {
        Self {
            keys: [false; 256],
            any_key_down: false,
            back_tab: false,
            shift_f10: false,
            masked_keys: [false; 256],
            pads: [0; PADS],
            present: [false; PADS],
            masked: [0; PADS],
            replay: [0; PADS],
            owner: None,
            sticks: [(0.0, 0.0); PADS],
            pause: None,
            focused: true,
            pointer_at: None,
            pointer_left: false,
        }
    }
}

fn key_of(vk: u8, back_tab: bool, shift_f10: bool) -> Key {
    match vk {
        0x78 => Key::F9,
        F10 if shift_f10 => Key::ShiftF10,
        F10 => Key::F10,
        0x26 => Key::Up,
        0x28 => Key::Down,
        0x25 => Key::Left,
        0x27 => Key::Right,
        0x0D => Key::Enter,
        0x1B => Key::Escape,
        TAB if back_tab => Key::BackTab,
        TAB => Key::Tab,
        0x4D => Key::M,
        0x58 => Key::X,
        another => Key::Other(another),
    }
}

fn bit_of(button: PadButton) -> u32 {
    BUTTONS
        .iter()
        .find(|(_, b)| *b == button)
        .map_or(0, |(bit, _)| *bit)
}

fn routed_bits(chord: bool) -> u32 {
    BUTTONS
        .iter()
        .map(|(bit, _)| *bit)
        .filter(|bit| chord || bit & CHORD == 0)
        .fold(0, |everything, bit| everything | bit)
}

fn stick_past(stick: (f32, f32), reach: f32) -> bool {
    stick.0.hypot(stick.1) >= reach
}

impl Bridge {
    pub(super) fn seeded(pads: &[Option<PadState>; PADS], keys: &[KeyState]) -> Self {
        let mut bridge = Self {
            any_key_down: !keys.is_empty(),
            ..Self::default()
        };
        for lookup_key in keys {
            bridge.keys[usize::from(lookup_key.virtual_key)] = true;
        }
        for (slot, padding) in pads.iter().enumerate() {
            if let Some(padding) = padding {
                bridge.present[slot] = true;
                bridge.pads[slot] = padding.buttons;
                bridge.sticks[slot] = (padding.left_x, padding.left_y);
            }
        }
        bridge
    }

    fn needs_focus(
        &self,
        open: bool,
        chord: bool,
        keys: &[KeyState],
        pads: &[Option<PadState>; PADS],
    ) -> bool {
        open || self.any_key_down
            || !keys.is_empty()
            || self.owner.is_some()
            || pads.iter().flatten().any(|padding| {
                padding.buttons & routed_bits(chord) != 0
                    || stick_past((padding.left_x, padding.left_y), STICK_PRESS)
            })
    }

    pub(super) fn poll(
        &mut self,
        router: &mut impl Router,
        pads: &mut [Option<PadState>; PADS],
        keys: &[KeyState],
        pause: GamePauseState,
        focused: bool,
    ) {
        if self.pause != Some(pause) {
            self.pause = Some(pause);
            router.set_pause(pause);
        }
        if self.focused && !focused {
            router.route(InputEvent::focus_lost(router.now()));
        }
        self.focused = focused;
        self.keys(router, keys);
        let ticked = router.tick();
        self.replayed(&ticked);
        for slot in 0..PADS {
            self.pad(router, slot, pads[slot].as_mut());
        }
    }

    fn keys(&mut self, router: &mut impl Router, keys: &[KeyState]) {
        if keys.is_empty() && !self.any_key_down {
            return;
        }
        let mut current_time = [false; 256];
        for this_key in keys.iter() {
            current_time[usize::from(this_key.virtual_key)] = true;
        }
        let shift = shift_held(keys);
        for index in 0..=u8::MAX {
            let i = usize::from(index);
            if current_time[i] == self.keys[i] {
                continue;
            }
            let down = current_time[i];
            if down && index == TAB {
                self.back_tab = shift;
            }
            if down && index == F10 {
                self.shift_f10 = shift;
            }
            let lookup_key = key_of(index, self.back_tab, self.shift_f10);
            let input_event = InputEvent {
                t: router.now(),
                kind: InputKind::Key {
                    key: lookup_key,
                    down,
                },
            };
            let verdict = router.route(input_event).map(|item| item.verdict);
            self.masked_keys[i] =
                down && verdict.is_some_and(|this_verdict| this_verdict != Verdict::Pass);
        }
        self.keys = current_time;
        self.any_key_down = !keys.is_empty();
    }

    fn filter_keys(&self, keys: &mut Vec<KeyState>) {
        keys.retain(|lookup_key| !self.masked_keys[usize::from(lookup_key.virtual_key)]);
    }

    fn replayed(&mut self, replays: &Replays) {
        let Some(holder) = self.owner else {
            return;
        };
        for this_replay in replays.as_slice() {
            let bit = bit_of(this_replay.button);
            self.replay[holder] |= bit;
            self.masked[holder] &= !bit;
        }
    }

    fn pad(&mut self, router: &mut impl Router, slot: usize, padding: Option<&mut PadState>) {
        let Some(padding) = padding else {
            if mem::take(&mut self.present[slot]) && self.owner == Some(slot) {
                self.owner = None;
                router.route(InputEvent::controller_disconnected(router.now()));
            }
            self.pads[slot] = 0;
            self.masked[slot] = 0;
            self.replay[slot] = 0;
            self.sticks[slot] = (0.0, 0.0);
            return;
        };
        self.present[slot] = true;
        let routed = routed_bits(router.chord_enabled() || router.sheet_open())
            | (self.masked[slot] & CHORD);
        let was = self.pads[slot];
        let stick = (padding.left_x, padding.left_y);
        let claimed = self.owner.is_none()
            && (padding.buttons & !was & routed != 0 || stick_past(stick, STICK_PRESS));
        if claimed {
            self.owner = Some(slot);
        }
        if self.owner == Some(slot) {
            self.route_pad(router, slot, padding.buttons, routed, claimed, stick);
        }
        self.pads[slot] = padding.buttons;
        self.sticks[slot] = stick;
        padding.buttons =
            (padding.buttons & !self.masked[slot]) | mem::take(&mut self.replay[slot]);
        if self.owner == Some(slot)
            && self.pads[slot] & routed == 0
            && self.masked[slot] == 0
            && !stick_past(stick, STICK_DEADZONE)
        {
            self.owner = None;
        }
    }

    fn route_pad(
        &mut self,
        router: &mut impl Router,
        slot: usize,
        buttons: u32,
        routed: u32,
        claimed: bool,
        stick: (f32, f32),
    ) {
        let family = PadFamily::Xbox;
        let was = self.pads[slot];
        for (bit, button) in BUTTONS {
            let down = buttons & bit != 0;
            if bit & routed == 0 || down == (was & bit != 0) {
                continue;
            }
            let input_event = InputEvent {
                t: router.now(),
                kind: InputKind::Pad {
                    button,
                    down,
                    family,
                },
            };
            let Some(routed) = router.route(input_event) else {
                continue;
            };
            self.replayed(&routed.replays);
            if !down {
                self.masked[slot] &= !bit;
            } else if routed.verdict != Verdict::Pass {
                self.masked[slot] |= bit;
            }
        }
        if claimed || stick != self.sticks[slot] {
            router.route(InputEvent {
                t: router.now(),
                kind: InputKind::Stick {
                    x: stick.0,
                    y: stick.1,
                    family,
                },
            });
        }
    }
}

static BRIDGE: Mutex<Option<Bridge>> = Mutex::new(None);

/// Hands one poll of the host's input to the in-game overlay, which takes
/// what is its own out of `pads` and `keys` and preserves the host reads
/// when input passes to the full menu.
pub(super) fn frame(pads: &mut [Option<PadState>; PADS], keys: &mut Vec<KeyState>) -> bool {
    mousehook::sync_menu_fg_pause();
    static INSTALL: Once = Once::new();
    if !INSTALL.is_completed() && !settings::overlay_ready() {
        return false;
    }
    INSTALL.call_once(|| {
        let bench = ingame::bench_mode(env::vars());
        let stored = settings::overlay_boot();
        ingame::install(Box::new(OverlaySettings), stored, bench);
    });
    let pause = mousehook::pause_state();
    ingame::note_screen(pause);
    let mut retained = lock(&BRIDGE);
    if !ingame::usable() {
        if retained.take().is_some() {
            if pause == GamePauseState::Loading {
                ingame::set_pause(pause);
            }
            ingame::release_input();
        }
        return false;
    }
    let bridge = retained.get_or_insert_with(|| Bridge::seeded(pads, keys));
    let focused = if bridge.needs_focus(ingame::is_open(), ingame::chord_enabled(), keys, pads) {
        focused()
    } else {
        bridge.focused
    };
    bridge.poll(&mut Live, pads, keys, pause, focused);
    pointer(bridge, focused);
    bridge.filter_keys(keys);
    true
}

#[cfg(windows)]
fn focused() -> bool {
    super::mouse::game_window_focused()
}

#[cfg(not(windows))]
fn focused() -> bool {
    true
}

#[cfg(windows)]
fn pointer(bridge: &mut Bridge, focused: bool) {
    let notches = super::mouse::overlay_wheel_notches(ingame::is_open());
    if focused && notches != 0 {
        ingame::route_wheel(notches);
    }
    let sampled = (focused && ingame::is_open())
        .then(super::mouse::overlay_pointer)
        .flatten();
    let Some(this_sampled) = sampled else {
        bridge.pointer_at = None;
        bridge.pointer_left = false;
        return;
    };
    let location = (this_sampled.x, this_sampled.y);
    let Some(was) = bridge.pointer_at.replace(location) else {
        bridge.pointer_left = this_sampled.left;
        return;
    };
    if was != location {
        ingame::route_pointer(this_sampled.x, this_sampled.y, this_sampled.client, None);
    }
    if bridge.pointer_left != this_sampled.left {
        bridge.pointer_left = this_sampled.left;
        ingame::route_pointer(
            this_sampled.x,
            this_sampled.y,
            this_sampled.client,
            Some(this_sampled.left),
        );
    }
}

#[cfg(not(windows))]
fn pointer(_: &mut Bridge, _: bool) {}

#[cfg(test)]
mod tests;
