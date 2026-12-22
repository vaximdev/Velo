//! Turns capacitive DualSense contacts into deltas for the existing map camera.

use super::lock;
use crate::mapmouse;
use crate::settings::velo_config;
use std::env;
use std::mem;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use super::{PADS, PadConnection};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Finger {
    pub(super) id: u8,
    pub(super) at: [f32; 2],
}

pub(super) type Fingers = [Option<Finger>; 2];

#[derive(Debug, PartialEq)]
enum Motion {
    Pan { from: [f32; 2], to: [f32; 2] },
    Pinch(f32),
}

fn motion(fingers: Fingers, updated: Fingers) -> Option<Motion> {
    // Contact IDs prevent a jump when a fresh finger replaces one in the same slot.
    let mut previous = fingers.into_iter().flatten();
    let mut updated = updated.into_iter().flatten();
    let (o, n) = (previous.next()?, updated.next()?);
    match (previous.next(), updated.next()) {
        (None, None) if o.id == n.id && o.at != n.at => Some(Motion::Pan {
            from: o.at,
            to: n.at,
        }),
        (Some(o2), Some(n2))
            if (o.id == n.id && o2.id == n2.id) || (o.id == n2.id && o2.id == n.id) =>
        {
            let distance = |finger: Finger, this_finger: Finger| {
                (finger.at[0] - this_finger.at[0])
                    .hypot((finger.at[1] - this_finger.at[1]) * (1080.0 / 1920.0))
            };
            let earlier = distance(o, o2);
            let later = distance(n, n2);
            if earlier > 0.015 && later > 0.015 && earlier != later {
                Some(Motion::Pinch((later / earlier).ln().clamp(-0.35, 0.35)))
            } else {
                None
            }
        }
        _ => None,
    }
}

// 0: resolve the startup flag, 1: disabled, 2: enabled.
static ENABLED: AtomicU8 = AtomicU8::new(0);

pub(super) fn enabled() -> bool {
    let cached = ENABLED.load(Ordering::Relaxed);
    if cached != 0 {
        return cached == 2;
    }
    let enabled = env::var("VELO_DS_TOUCHPAD_MAP")
        .ok()
        .as_deref()
        .and_then(velo_config::parse_tolerant_bool)
        .unwrap_or(true);
    let initial = if enabled { 2 } else { 1 };
    ENABLED
        .compare_exchange(0, initial, Ordering::Relaxed, Ordering::Relaxed)
        .map_or_else(|updated| updated == 2, |_| initial == 2)
}

pub(super) fn set_enabled(enabled: bool) {
    ENABLED.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
    if !enabled {
        reset();
    }
}

type Contact = (PadConnection, Fingers);
static PREVIOUS: Mutex<Option<Contact>> = Mutex::new(None);

pub(super) fn reset() {
    lock(&PREVIOUS).take();
    mapmouse::clear_touchpad();
}

pub(super) fn poll(contact: Option<Contact>) {
    let old = mem::replace(&mut *lock(&PREVIOUS), contact);
    let (Some((earlier, previous)), Some((current_time, fingers))) = (old, contact) else {
        return;
    };
    if earlier != current_time {
        mapmouse::clear_touchpad();
        return;
    }
    match motion(previous, fingers) {
        Some(Motion::Pan {
            from: origin,
            to: destination,
        }) => mapmouse::touchpad_pan(origin, destination),
        Some(Motion::Pinch(log_ratio)) => mapmouse::touchpad_pinch(log_ratio),
        None => {}
    }
}

/// Choose one device for a gesture. A different connection always starts afresh.
pub(super) fn contact(
    connections: [Option<PadConnection>; PADS],
    hands: [Fingers; PADS],
) -> Option<Contact> {
    connections
        .into_iter()
        .zip(hands)
        .find_map(|(connection, fingers)| {
            fingers
                .iter()
                .any(Option::is_some)
                .then_some((connection?, fingers))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(identifier: u8, x: f32, y: f32) -> Option<Finger> {
        Some(Finger {
            id: identifier,
            at: [x, y],
        })
    }

    #[test]
    fn swipe_uses_only_a_continuing_single_contact() {
        assert_eq!(
            motion([f(1, 0.2, 0.3), None], [None, f(1, 0.4, 0.35)]),
            Some(Motion::Pan {
                from: [0.2, 0.3],
                to: [0.4, 0.35]
            })
        );
        assert_eq!(
            motion([f(1, 0.2, 0.3), None], [f(2, 0.4, 0.35), None]),
            None
        );
        assert_eq!(
            motion([f(1, 0.2, 0.3), None], [f(1, 0.4, 0.35), f(2, 0.6, 0.3)]),
            None
        );
        assert_eq!(
            motion([f(1, 0.2, 0.3), f(2, 0.5, 0.3)], [f(1, 0.4, 0.35), None]),
            None
        );
    }

    #[test]
    fn pinch_uses_distance_regardless_of_slot_order_and_direction() {
        let close = [f(1, 0.35, 0.5), f(2, 0.65, 0.5)];
        let wide = [f(2, 0.7, 0.5), f(1, 0.3, 0.5)];
        let Some(Motion::Pinch(pinch)) = motion(close, wide) else {
            panic!("missing pinch")
        };
        let Some(Motion::Pinch(back)) = motion(wide, close) else {
            panic!("missing reverse pinch")
        };
        assert!((pinch - (4.0_f32 / 3.0).ln()).abs() < 0.0001);
        assert!((pinch + back).abs() < 0.0001);
    }
}
