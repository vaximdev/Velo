use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::Instant;

use velo_game::prompts::Style;
use velo_hle::modules::gameinput::{self, LastInput};

const HOLD_MS: u64 = 400;
const LOOK_BITS: u32 = 8;
const LOOK_MASK: u64 = (1 << LOOK_BITS) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    Live,
    Pinned(Style),
    Stock,
}

pub(crate) fn selection(contents: Option<&str>) -> Selection {
    let raw_value = contents.map(|value| value.trim().to_ascii_lowercase());
    match raw_value.as_deref() {
        Some("xbox") => Selection::Stock,
        Some("steam" | "steamdeck" | "sc") => Selection::Pinned(Style::Steam),
        Some("playstation" | "ps" | "ps4" | "ps5" | "dualsense") => {
            Selection::Pinned(Style::PlayStation)
        }
        Some("keys" | "keycaps" | "keyboard" | "kb" | "kbm" | "mnk") => {
            Selection::Pinned(Style::KeyCaps)
        }
        _ => Selection::Live,
    }
}

fn look_of(input: LastInput) -> Option<Style> {
    match input {
        LastInput::KeyboardMouse => Some(Style::KeyCaps),
        LastInput::Pad => None,
        LastInput::PlayStationPad => Some(Style::PlayStation),
        LastInput::SteamPad => Some(Style::Steam),
    }
}

const fn look_code(look: Option<Style>) -> u8 {
    match look {
        None => 0,
        Some(Style::KeyCaps) => 1,
        Some(Style::PlayStation) => 2,
        Some(Style::Steam) => 3,
    }
}

const fn look_from_code(code: u8) -> Option<Style> {
    match code {
        1 => Some(Style::KeyCaps),
        2 => Some(Style::PlayStation),
        3 => Some(Style::Steam),
        _ => None,
    }
}

struct Debounce {
    shown: AtomicU8,
    pending: AtomicU64,
}

impl Debounce {
    const fn new() -> Self {
        Self {
            shown: AtomicU8::new(0),
            pending: AtomicU64::new(0),
        }
    }

    fn start(&self, look: Option<Style>) {
        self.shown.store(look_code(look), Ordering::Relaxed);
        self.pending.store(0, Ordering::Release);
    }

    fn note(&self, look: Option<Style>, now_millis: u64) {
        let since = now_millis.min(u64::MAX >> LOOK_BITS) << LOOK_BITS;
        self.pending
            .store(since | u64::from(look_code(look) + 1), Ordering::Release);
    }

    fn pick(&self, now_millis: u64) -> Option<Style> {
        let waiting = self.pending.load(Ordering::Acquire);
        let option = u8::try_from(waiting & LOOK_MASK).unwrap_or(0);
        if option != 0 && now_millis.saturating_sub(waiting >> LOOK_BITS) >= HOLD_MS {
            self.shown.store(option - 1, Ordering::Relaxed);
        }
        look_from_code(self.shown.load(Ordering::Relaxed))
    }
}

static DEBOUNCE: Debounce = Debounce::new();
static EPOCH: OnceLock<Instant> = OnceLock::new();

fn now_ms() -> u64 {
    u64::try_from(EPOCH.get_or_init(Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn on_input(input: LastInput) {
    DEBOUNCE.note(look_of(input), now_ms());
}

pub(crate) fn follow_inputs(
    at_start: Option<Style>,
) -> impl Fn() -> Option<Style> + Send + Sync + 'static {
    DEBOUNCE.start(gameinput::last_input().map_or(at_start, look_of));
    gameinput::set_input_source_hook(on_input);
    || DEBOUNCE.pick(now_ms())
}

#[cfg(test)]
mod tests {
    use velo_game::prompts::Style;
    use velo_hle::modules::gameinput::LastInput;

    use super::{Debounce, HOLD_MS, Selection, look_of, selection};

    const FRAME_MS: u64 = 16;

    #[test]
    fn unset_auto_or_unknown_follows_the_last_device() {
        for raw_value in [
            None,
            Some("auto"),
            Some(" AUTO "),
            Some(""),
            Some("anything"),
        ] {
            assert_eq!(selection(raw_value), Selection::Live, "{raw_value:?}");
        }
    }

    #[test]
    fn a_named_look_pins_it() {
        assert_eq!(selection(Some("xbox")), Selection::Stock);
        assert_eq!(selection(Some(" Xbox ")), Selection::Stock);
        for raw_value in ["steam", "steamdeck", "sc"] {
            assert_eq!(selection(Some(raw_value)), Selection::Pinned(Style::Steam));
        }
        for raw_value in ["playstation", "ps", "ps4", "ps5", "PS5", "dualsense"] {
            assert_eq!(
                selection(Some(raw_value)),
                Selection::Pinned(Style::PlayStation),
                "{raw_value}"
            );
        }
        for raw_value in ["keys", "keycaps", "keyboard", "kb", "kbm", "mnk", "KBM"] {
            assert_eq!(
                selection(Some(raw_value)),
                Selection::Pinned(Style::KeyCaps),
                "{raw_value}"
            );
        }
    }

    #[test]
    fn each_device_shows_its_own_look() {
        assert_eq!(look_of(LastInput::KeyboardMouse), Some(Style::KeyCaps));
        assert_eq!(look_of(LastInput::Pad), None);
        assert_eq!(look_of(LastInput::PlayStationPad), Some(Style::PlayStation));
        assert_eq!(look_of(LastInput::SteamPad), Some(Style::Steam));
    }

    #[test]
    fn the_look_starts_as_given_until_a_device_is_used() {
        let debounce = Debounce::new();
        debounce.start(Some(Style::PlayStation));

        assert_eq!(debounce.pick(0), Some(Style::PlayStation));
        assert_eq!(debounce.pick(60_000), Some(Style::PlayStation));
    }

    #[test]
    fn a_device_kept_in_use_for_the_hold_switches_the_look() {
        let debounce = Debounce::new();
        debounce.start(None);
        let steps = [
            (1_000, Some(Style::KeyCaps)),
            (5_000, Some(Style::PlayStation)),
            (9_000, None),
            (11_000, Some(Style::Steam)),
            (13_000, Some(Style::KeyCaps)),
        ];
        let mut displayed = None;

        for (location, look) in steps {
            debounce.note(look, location);
            assert_eq!(
                debounce.pick(location + HOLD_MS - 1),
                displayed,
                "before the hold at {location}"
            );
            assert_eq!(
                debounce.pick(location + HOLD_MS),
                look,
                "after the hold at {location}"
            );
            displayed = look;
        }
    }

    #[test]
    fn stick_and_mouse_moving_together_keep_the_current_look() {
        for (displayed, another) in [
            (None, Some(Style::KeyCaps)),
            (Some(Style::KeyCaps), None),
            (Some(Style::PlayStation), Some(Style::KeyCaps)),
        ] {
            let debounce = Debounce::new();
            debounce.start(displayed);
            for frame in 0..300 {
                let location = frame * FRAME_MS;
                debounce.note(if frame % 2 == 0 { another } else { displayed }, location);
                assert_eq!(debounce.pick(location), displayed, "frame {frame}");
            }
        }
    }

    #[test]
    fn a_blip_shorter_than_the_hold_leaves_the_look() {
        let debounce = Debounce::new();
        debounce.start(Some(Style::KeyCaps));

        debounce.note(None, 1_000);
        assert_eq!(debounce.pick(1_000 + HOLD_MS - 1), Some(Style::KeyCaps));
        debounce.note(Some(Style::KeyCaps), 1_000 + HOLD_MS - 1);

        assert_eq!(debounce.pick(60_000), Some(Style::KeyCaps));
    }
}
