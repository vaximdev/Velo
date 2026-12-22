use velo_ingame_ui::input::PadButton;
use velo_ingame_ui::settings::value;
use velo_ingame_ui::showcase::{RecordingHost, display_4k};
use velo_ingame_ui::{
    GamePauseState, InputEvent, OverlayShell, Replays, Routed, SettingId, Settings, SheetState,
};

use super::super::{A, B, DOWN, KeyState, MENU, PADS, PadState, RIGHT_SHOULDER, VIEW};
use super::{Bridge, Router};

struct Rig {
    shell: OverlayShell,
    host: RecordingHost,
    t: f64,
    bench: bool,
}

impl Router for Rig {
    fn route(&mut self, input_event: InputEvent) -> Option<Routed> {
        Some(self.shell.handle(input_event, &mut self.host))
    }

    fn tick(&mut self) -> Replays {
        self.shell.tick(self.t, &mut self.host)
    }

    fn set_pause(&mut self, pause: GamePauseState) {
        self.shell.set_pause_state(pause, self.t);
    }

    fn chord_enabled(&self) -> bool {
        !self.bench && self.shell.settings().is_on(SettingId::PadChord)
    }

    fn sheet_open(&self) -> bool {
        self.shell.sheet_state() == SheetState::Open
    }

    fn now(&self) -> f64 {
        self.t
    }
}

struct Game {
    rig: Rig,
    bridge: Bridge,
    pause: GamePauseState,
}

impl Game {
    fn new(pause: GamePauseState, chord: bool) -> Self {
        Self::booted(pause, chord, false)
    }

    fn booted(pause: GamePauseState, chord: bool, bench: bool) -> Self {
        let boot = Settings::defaults()
            .with(SettingId::BootHint, value::OFF)
            .with(SettingId::PadChord, u16::from(chord));
        let rig = Rig {
            shell: OverlayShell::new(boot, display_4k(), 0.0),
            host: RecordingHost::default(),
            t: 0.0,
            bench,
        };
        Self {
            rig,
            bridge: Bridge::default(),
            pause,
        }
    }

    fn tap(&mut self, amount: f64, retained: u32, button: u32) -> f64 {
        self.game_buttons(amount, retained | button);
        self.game_buttons(amount + 0.05, retained);
        amount + 0.1
    }

    fn flip_pad_chord(&mut self, mut amount: f64, retained: u32) -> f64 {
        while self.rig.shell.tab() != SettingId::PadChord.spec().home {
            assert!(amount < 50.0, "RB reaches the chord row's tab");
            amount = self.tap(amount, retained, RIGHT_SHOULDER);
        }
        while self.rig.shell.focused() != Some(SettingId::PadChord) {
            assert!(amount < 50.0, "Down reaches the chord row");
            amount = self.tap(amount, retained, DOWN);
        }
        self.tap(amount, retained, A)
    }

    fn chord_on(&self) -> bool {
        self.rig.shell.settings().is_on(SettingId::PadChord)
    }

    fn poll(&mut self, amount: f64, buttons: u32, vks: &[u8]) -> (u32, Vec<u8>) {
        let (pads, keys) = self.poll_pads(amount, &[Some(buttons)], vks);
        (pads[0].unwrap_or(0), keys)
    }

    fn poll_pads(
        &mut self,
        amount: f64,
        retained: &[Option<u32>],
        vks: &[u8],
    ) -> ([Option<u32>; PADS], Vec<u8>) {
        self.rig.t = amount;
        let mut pads = pads_of(retained);
        let mut keys = keys_of(vks);
        self.bridge
            .poll(&mut self.rig, &mut pads, &keys, self.pause, true);
        self.bridge.filter_keys(&mut keys);
        (
            pads.map(|padding| padding.map(|this_padding| this_padding.buttons)),
            keys.iter()
                .map(|lookup_key| lookup_key.virtual_key)
                .collect(),
        )
    }

    fn game_buttons(&mut self, amount: f64, buttons: u32) -> u32 {
        self.poll(amount, buttons, &[]).0
    }

    fn open(&self) -> bool {
        self.rig.shell.sheet_state() == SheetState::Open
    }
}

fn pads_of(retained: &[Option<u32>]) -> [Option<PadState>; PADS] {
    let mut pads: [Option<PadState>; PADS] = [None; PADS];
    for (slot, buttons) in retained.iter().enumerate() {
        pads[slot] = buttons.map(|buttons| PadState {
            buttons,
            ..PadState::default()
        });
    }
    pads
}

fn keys_of(vks: &[u8]) -> Vec<KeyState> {
    vks.iter()
        .map(|&virtual_key| KeyState {
            scan_code: 0,
            code_point: 0,
            virtual_key,
            dead_key: false,
        })
        .collect()
}

#[test]
fn focus_sampling_is_idle_until_an_open_sheet_or_input_needs_it() {
    let mut game = Game::new(GamePauseState::Playing, true);
    let idle = pads_of(&[Some(0)]);
    assert!(!game.bridge.needs_focus(false, true, &[], &idle));
    assert!(game.bridge.needs_focus(true, true, &[], &idle));
    assert!(
        game.bridge
            .needs_focus(false, true, &keys_of(&[0x41]), &idle)
    );
    assert!(
        game.bridge
            .needs_focus(false, true, &[], &pads_of(&[Some(MENU)]))
    );
    for chord_button in [MENU, VIEW, MENU | VIEW] {
        assert!(
            !game
                .bridge
                .needs_focus(false, false, &[], &pads_of(&[Some(chord_button)])),
            "with the chord off Start and Select never ask for focus"
        );
    }
    assert!(
        game.bridge
            .needs_focus(false, false, &[], &pads_of(&[Some(A)]))
    );

    game.poll(1.0, 0, &[0x41]);
    assert!(
        game.bridge.needs_focus(false, true, &[], &idle),
        "the last key release still needs routing"
    );
    game.poll(1.1, 0, &[]);
    assert!(!game.bridge.needs_focus(false, true, &[], &idle));

    game.game_buttons(2.0, MENU);
    assert!(
        game.bridge.needs_focus(false, true, &[], &pads_of(&[None])),
        "the owner can disconnect"
    );
    game.game_buttons(2.1, 0);
    assert!(!game.bridge.needs_focus(false, true, &[], &idle));
}

#[test]
fn with_the_chord_off_by_default_start_and_select_reach_the_game_in_the_same_poll() {
    assert!(
        Settings::defaults().is_on(SettingId::PadChord),
        "PadChord stays on by default in catalog"
    );
    for pause in [
        GamePauseState::Playing,
        GamePauseState::NativePauseMenu,
        GamePauseState::Frontend,
    ] {
        let mut booted_result = Game::booted(pause, false, false);
        assert!(!booted_result.chord_on(), "the chord is off when disabled");
        assert_eq!(
            booted_result.game_buttons(1.00, MENU),
            MENU,
            "{pause:?}: Start is not held back"
        );
        assert_eq!(
            booted_result.game_buttons(1.05, MENU | VIEW),
            MENU | VIEW,
            "{pause:?}: Start+Select is the game's"
        );
        assert!(!booted_result.open(), "{pause:?}: and opens nothing");
        assert_eq!(
            booted_result.game_buttons(1.10, 0),
            0,
            "{pause:?}: nothing is replayed"
        );
        assert_eq!(
            booted_result.game_buttons(2.00, VIEW),
            VIEW,
            "{pause:?}: Select alone opens the map at once"
        );
        assert_eq!(
            booted_result.game_buttons(2.05, 0),
            0,
            "{pause:?}: and is not replayed after release"
        );
        assert_eq!(booted_result.game_buttons(2.50, 0), 0);
        assert!(
            booted_result.bridge.owner.is_none() && booted_result.bridge.masked == [0; PADS],
            "{pause:?}: nothing is claimed or masked"
        );
        let input = booted_result.rig.shell.input();
        assert!(
            input.pending_deadline().is_none(),
            "{pause:?}: nothing waits in the overlay"
        );
        assert!(
            input.pad_owner(PadButton::Start).is_none()
                && input.pad_owner(PadButton::Select).is_none(),
            "{pause:?}: the overlay never saw them"
        );
    }
}

#[test]
fn with_the_chord_off_f10_opens_the_sheet_and_the_pad_still_drives_it() {
    let mut game = Game::new(GamePauseState::Playing, false);
    game.poll(1.0, 0, &[0x79]);
    game.poll(1.05, 0, &[]);
    assert!(game.open(), "F10 opens the sheet");
    let tab = game.rig.shell.tab();
    let tap_result = game.tap(1.1, 0, RIGHT_SHOULDER);
    assert_ne!(game.rig.shell.tab(), tab, "RB changes tab");
    let focus = game.rig.shell.focused();
    let tap_result = game.tap(tap_result, 0, DOWN);
    assert_ne!(game.rig.shell.focused(), focus, "Down moves the focus");
    assert_eq!(
        game.game_buttons(tap_result, MENU),
        0,
        "Start pressed into the open sheet is the overlay's"
    );
    assert_eq!(game.game_buttons(tap_result + 0.05, 0), 0);
    assert_eq!(
        game.game_buttons(tap_result + 0.1, B),
        0,
        "B closes the sheet"
    );
    assert_eq!(game.game_buttons(tap_result + 0.15, 0), 0);
    assert!(!game.open());
    assert_eq!(
        game.game_buttons(tap_result + 0.2, MENU),
        MENU,
        "after closing, Start is the game's at once"
    );
    assert_eq!(game.game_buttons(tap_result + 0.25, 0), 0);
}

#[test]
fn the_controls_toggle_turns_the_chord_on_and_off_live() {
    let mut game = Game::new(GamePauseState::Playing, false);
    game.poll(1.0, 0, &[0x79]);
    game.poll(1.05, 0, &[]);
    let flip_pad_chord_result = game.flip_pad_chord(1.1, 0);
    assert!(game.chord_on(), "A on the row turns the chord on");
    assert_eq!(
        game.rig.host.persisted.last(),
        Some(&(SettingId::PadChord, value::ON))
    );
    let tap_result = game.tap(flip_pad_chord_result, 0, B);
    assert!(!game.open());

    assert_eq!(
        game.game_buttons(tap_result, MENU),
        MENU,
        "solo Start passes immediately with 0 ms lag even with chord on"
    );
    assert_eq!(game.game_buttons(tap_result + 0.05, 0), 0);
    assert_eq!(
        game.game_buttons(tap_result + 0.1, MENU | VIEW),
        0,
        "simultaneous Start+Select suppresses both buttons"
    );
    assert!(
        game.open(),
        "Start+Select opens the sheet without a restart"
    );
    assert_eq!(game.game_buttons(tap_result + 0.15, 0), 0);

    let flip_pad_chord_result = game.flip_pad_chord(tap_result + 0.2, 0);
    assert!(!game.chord_on(), "A again turns it off");
    let tap_result = game.tap(flip_pad_chord_result, 0, B);
    assert!(!game.open());
    assert_eq!(
        game.game_buttons(tap_result, MENU),
        MENU,
        "Start is the game's again at once"
    );
    assert_eq!(
        game.game_buttons(tap_result + 0.05, MENU | VIEW),
        MENU | VIEW
    );
    assert!(!game.open());
    assert_eq!(game.game_buttons(tap_result + 0.1, 0), 0);
}

#[test]
fn start_held_while_the_chord_is_turned_off_is_released_and_never_sticks() {
    let mut game = Game::new(GamePauseState::Playing, true);
    game.poll(1.0, 0, &[0x79]);
    game.poll(1.05, 0, &[]);
    assert_eq!(
        game.game_buttons(1.1, MENU),
        0,
        "Start pressed into the open sheet is the overlay's"
    );
    let flip_pad_chord_result = game.flip_pad_chord(1.2, MENU);
    assert!(!game.chord_on());
    let tap_result = game.tap(flip_pad_chord_result, MENU, B);
    assert!(!game.open());
    assert_eq!(
        game.game_buttons(tap_result, MENU),
        0,
        "the held Start stays the overlay's until released"
    );
    assert_eq!(game.game_buttons(tap_result + 0.05, 0), 0);
    assert_eq!(
        game.game_buttons(tap_result + 0.1, MENU),
        MENU,
        "the next Start reaches the game"
    );
    assert_eq!(game.game_buttons(tap_result + 0.15, 0), 0);
    assert!(game.bridge.owner.is_none() && game.bridge.masked == [0; PADS]);
}

#[test]
fn a_lone_start_while_playing_passes_immediately_and_select_replays_after_window() {
    let mut game = Game::new(GamePauseState::Playing, true);
    assert_eq!(
        game.game_buttons(1.00, MENU),
        MENU,
        "solo Start reaches the game on the exact same poll"
    );
    assert_eq!(
        game.game_buttons(1.10, MENU),
        MENU,
        "and stays held while held"
    );
    assert_eq!(game.game_buttons(1.20, 0), 0, "released with the button");

    assert_eq!(
        game.game_buttons(2.00, VIEW),
        0,
        "Select waits up to 80 ms for Start"
    );
    assert_eq!(game.game_buttons(2.05, VIEW), 0);
    assert_eq!(
        game.game_buttons(2.10, VIEW),
        VIEW,
        "Select is handed back once the 80 ms window passes"
    );
    assert_eq!(game.game_buttons(2.20, 0), 0);

    assert_eq!(game.game_buttons(3.00, VIEW), 0);
    assert_eq!(
        game.game_buttons(3.04, 0),
        VIEW,
        "a quick Select tap is replayed immediately on release"
    );
    assert_eq!(game.game_buttons(3.10, 0), 0, "and is not left held");
    assert!(!game.open());
}

#[test]
fn pause_then_sheet_then_a_lone_start_goes_straight_back_to_the_pause_menu() {
    let mut game = Game::new(GamePauseState::NativePauseMenu, true);
    assert_eq!(
        game.game_buttons(1.00, MENU),
        MENU,
        "in the pause menu a lone Start is not held back"
    );
    assert_eq!(
        game.game_buttons(1.05, MENU | VIEW),
        MENU,
        "Select joining makes the chord"
    );
    assert!(
        game.open(),
        "Start+Select over the pause menu opens the sheet"
    );
    assert_eq!(
        game.game_buttons(1.30, 0),
        0,
        "nothing of the chord reaches the game after release"
    );

    assert_eq!(
        game.game_buttons(1.50, B),
        0,
        "B closes the sheet and is the overlay's"
    );
    assert_eq!(game.game_buttons(1.60, 0), 0);
    assert!(!game.open());

    assert_eq!(
        game.game_buttons(2.00, MENU),
        MENU,
        "a lone Start goes to the pause menu at once"
    );
    assert_eq!(game.game_buttons(2.05, 0), 0, "and nothing is left held");
    assert!(!game.open());
}

#[test]
fn the_chord_while_playing_opens_the_sheet_and_the_game_sees_neither_button() {
    let mut game = Game::new(GamePauseState::Playing, true);
    assert_eq!(game.game_buttons(1.00, VIEW), 0);
    assert_eq!(game.game_buttons(1.05, MENU | VIEW), 0);
    assert!(game.open());
    assert_eq!(
        game.game_buttons(1.40, MENU | VIEW),
        0,
        "held chord buttons stay the overlay's"
    );
    assert_eq!(game.game_buttons(1.50, 0), 0);
    assert_eq!(
        game.game_buttons(2.00, MENU),
        0,
        "Start while the sheet is open is the overlay's"
    );
    assert_eq!(game.game_buttons(2.30, 0), 0);
    assert!(game.open());
}

#[test]
fn f10_toggles_the_sheet_and_keys_held_into_a_close_stay_masked_until_released() {
    let mut game = Game::new(GamePauseState::Playing, true);
    let (_, keys) = game.poll(1.0, 0, &[0x79]);
    assert!(keys.is_empty(), "F10 is the overlay's");
    assert!(game.open());
    let (_, keys) = game.poll(1.1, 0, &[0x79, 0x41]);
    assert!(
        keys.is_empty(),
        "keys typed into the open sheet are the overlay's"
    );
    let (_, keys) = game.poll(1.2, 0, &[0x41]);
    assert!(keys.is_empty());
    game.poll(1.3, 0, &[0x41, 0x79]);
    assert!(!game.open(), "F10 again closes it");
    let (_, keys) = game.poll(1.4, 0, &[0x41]);
    assert!(
        keys.is_empty(),
        "a key pressed into the sheet stays masked while held"
    );
    let (_, keys) = game.poll(1.5, 0, &[]);
    assert!(keys.is_empty());
    let (_, keys) = game.poll(1.6, 0, &[0x41]);
    assert_eq!(keys, [0x41], "once released, the next press is the game's");
}

#[test]
fn a_bench_run_passes_start_untouched() {
    let mut booted_result = Game::booted(GamePauseState::Playing, true, true);
    assert!(booted_result.chord_on(), "even with the chord saved on");
    assert_eq!(
        booted_result.game_buttons(1.00, MENU),
        MENU,
        "no chord wait under a bench run"
    );
    assert_eq!(booted_result.game_buttons(1.05, MENU | VIEW), MENU | VIEW);
    assert!(!booted_result.open());
    assert_eq!(booted_result.game_buttons(1.10, 0), 0);
}

#[test]
fn a_second_pad_dropping_out_keeps_the_first_pads_select_waiting_and_then_delivered() {
    let mut game = Game::new(GamePauseState::Playing, true);
    assert_eq!(
        game.poll_pads(1.00, &[Some(VIEW), Some(0)], &[]).0[0],
        Some(0),
        "Select waits for a possible Start"
    );
    assert_eq!(
        game.poll_pads(1.04, &[Some(VIEW), None], &[]).0[0],
        Some(0),
        "pad 1 leaving does not drop it"
    );
    assert_eq!(
        game.poll_pads(1.10, &[Some(VIEW), None], &[]).0[0],
        Some(VIEW),
        "pad 0 gets its Select"
    );
    assert_eq!(game.poll_pads(1.15, &[Some(0), None], &[]).0[0], Some(0));

    assert_eq!(
        game.poll_pads(2.00, &[Some(VIEW), Some(0)], &[]).0[0],
        Some(0)
    );
    assert_eq!(game.poll_pads(2.02, &[Some(VIEW), None], &[]).0[0], Some(0));
    assert_eq!(
        game.poll_pads(2.05, &[Some(0), None], &[]).0[0],
        Some(VIEW),
        "a tap is replayed to the pad that made it"
    );
    assert_eq!(game.poll_pads(2.10, &[Some(0), None], &[]).0[0], Some(0));
    assert!(!game.open());
}

#[test]
fn two_pads_never_make_one_chord() {
    let mut game = Game::new(GamePauseState::Playing, true);
    assert_eq!(
        game.poll_pads(1.00, &[Some(VIEW), Some(0)], &[]).0,
        [Some(0), Some(0), None, None]
    );
    let (pads, _) = game.poll_pads(1.05, &[Some(VIEW), Some(MENU)], &[]);
    assert_eq!(
        pads[1],
        Some(MENU),
        "pad 1's Start is the game's while pad 0 owns the overlay"
    );
    assert!(
        !game.open(),
        "Select on one pad and Start on another is no chord"
    );
    assert_eq!(
        game.poll_pads(1.10, &[Some(VIEW), Some(MENU)], &[]).0[0],
        Some(VIEW)
    );
    game.poll_pads(1.15, &[Some(0), Some(0)], &[]);

    game.poll_pads(2.00, &[Some(0), Some(VIEW)], &[]);
    game.poll_pads(2.05, &[Some(0), Some(MENU | VIEW)], &[]);
    assert!(game.open(), "pad 1 alone makes the chord once pad 0 let go");
}

#[test]
fn a_bridge_made_while_input_is_held_fires_nothing_until_it_is_let_go() {
    let mut game = Game::new(GamePauseState::Playing, true);
    game.bridge = Bridge::seeded(&pads_of(&[Some(MENU | VIEW)]), &keys_of(&[0x79]));
    let (pads, keys) = game.poll_pads(1.00, &[Some(MENU | VIEW)], &[0x79]);
    assert!(!game.open(), "a held chord or F10 does not open the sheet");
    assert_eq!((pads[0], keys), (Some(MENU | VIEW), vec![0x79]));
    game.poll_pads(1.10, &[Some(0)], &[]);
    game.poll(1.20, 0, &[0x79]);
    assert!(game.open(), "the next press is the overlay's");
}

#[test]
fn either_shift_key_modifies_f9() {
    for shift in [0x10, 0xA0, 0xA1] {
        assert!(super::shift_held(&keys_of(&[shift, 0x78])));
    }
    assert!(!super::shift_held(&keys_of(&[0x78])));
}

#[test]
fn frontend_start_select_opens_the_sheet_and_f9_cycles_the_hud() {
    let mut game = Game::new(GamePauseState::Frontend, true);
    game.poll(0.0, 0, &[]);
    assert!(game.poll(0.1, 0, &[0x78]).1.is_empty());
    assert_eq!(
        game.rig.shell.settings().get(SettingId::PerfHud),
        value::HUD_EXPANDED
    );
    assert_eq!(game.game_buttons(0.2, MENU | VIEW), 0);
    assert!(game.open());
    assert!(!game.rig.shell.hint_visible());
}

#[test]
fn frontend_f10_opens_the_drawer_and_passes_start_through_when_closed() {
    let mut game = Game::new(GamePauseState::Loading, true);
    game.poll(0.0, 0, &[]);
    game.poll(0.1, 0, &[0x79]);
    assert!(game.open());
    game.poll(0.2, 0, &[]);
    game.poll(0.3, 0, &[0x79]);
    assert!(!game.open());
    assert_eq!(game.game_buttons(0.4, MENU), MENU);
}
