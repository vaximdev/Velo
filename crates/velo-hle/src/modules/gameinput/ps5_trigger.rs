//! The PS5 build's trigger effects as the title builds them, and the
//! DualSense's 11 bytes for each. The kinds and their values (bytes from the
//! object's +0x10) are the PS5 handler's; the encodings are the pad's own.
//! DualSense adaptive trigger effect encoding (GPL-3.0-or-later).

/// A trigger effect, as the title describes it (the PS5 build's modes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Trigger {
    Off,
    /// Resistance from `position` (0-9) on, `strength` 1-8.
    Feedback {
        position: u8,
        strength: u8,
    },
    /// Resistance between `start` (2-7) and `end` (start+1..=8) that gives way.
    Weapon {
        start: u8,
        end: u8,
        strength: u8,
    },
    /// Vibration from `position` (0-9) on.
    Vibration {
        position: u8,
        amplitude: u8,
        frequency: u8,
    },
    /// Resistance per zone, 0-8 each.
    MultiFeedback([u8; 10]),
    /// Vibration per zone, amplitude 0-8 each, at `frequency` Hz.
    MultiVibration {
        frequency: u8,
        amplitudes: [u8; 10],
    },
    /// Resistance rising (or falling) from `start` to `end`.
    Slope {
        start: u8,
        end: u8,
        start_strength: u8,
        end_strength: u8,
    },
}

/// The controller's 11 bytes for `effect`.
pub(super) fn encode(effect: Trigger) -> [u8; 11] {
    let mut output = [0u8; 11];
    let zones = |raw_bytes: &mut [u8; 11], chosen_mode: u8, strengths: &[u8; 10]| {
        let (mut active, mut force) = (0u16, 0u32);
        for (index, &this_strength) in strengths.iter().enumerate() {
            if this_strength > 0 {
                active |= 1 << index;
                force |= u32::from((this_strength.min(8) - 1) & 7) << (3 * index);
            }
        }
        if active == 0 {
            raw_bytes[0] = 0x05;
            return;
        }
        raw_bytes[0] = chosen_mode;
        raw_bytes[1..3].copy_from_slice(&active.to_le_bytes());
        raw_bytes[3..7].copy_from_slice(&force.to_le_bytes());
    };
    match effect {
        Trigger::Off => output[0] = 0x05,
        Trigger::Feedback { position, strength } => {
            let mut s = [0u8; 10];
            for item in s.iter_mut().skip(usize::from(position.min(9))) {
                *item = strength;
            }
            zones(&mut output, 0x21, &s);
        }
        Trigger::Weapon {
            start: begin,
            end: finish,
            strength,
        } => {
            let (begin, finish) = (begin.clamp(2, 7), finish.clamp(begin.clamp(2, 7) + 1, 8));
            if strength == 0 {
                output[0] = 0x05;
            } else {
                let bit_mask: u16 = (1 << begin) | (1 << finish);
                output[0] = 0x25;
                output[1..3].copy_from_slice(&bit_mask.to_le_bytes());
                output[3] = (strength.min(8) - 1) & 7;
            }
        }
        Trigger::Vibration {
            position,
            amplitude,
            frequency,
        } => {
            let mut s = [0u8; 10];
            for item in s.iter_mut().skip(usize::from(position.min(9))) {
                *item = amplitude;
            }
            if frequency == 0 {
                output[0] = 0x05;
            } else {
                zones(&mut output, 0x26, &s);
                if output[0] == 0x26 {
                    output[9] = frequency;
                }
            }
        }
        Trigger::MultiFeedback(multi_feedback) => zones(&mut output, 0x21, &multi_feedback),
        Trigger::MultiVibration {
            frequency,
            amplitudes,
        } => {
            if frequency == 0 {
                output[0] = 0x05;
            } else {
                zones(&mut output, 0x26, &amplitudes);
                if output[0] == 0x26 {
                    output[9] = frequency;
                }
            }
        }
        Trigger::Slope {
            start: begin,
            end: finish,
            start_strength,
            end_strength,
        } => {
            let (begin, finish) = (begin.min(8), finish.clamp(begin.min(8) + 1, 9));
            let slope =
                (f32::from(end_strength) - f32::from(start_strength)) / f32::from(finish - begin);
            let mut s = [0u8; 10];
            for (index, z) in s.iter_mut().enumerate() {
                let i = index as u8;
                if i >= begin {
                    *z = if i <= finish {
                        (f32::from(start_strength) + slope * f32::from(i - begin)).round() as u8
                    } else {
                        end_strength
                    };
                }
            }
            zones(&mut output, 0x21, &s);
        }
    }
    output
}

/// The trigger effect of `kind` with the values `v` (the object from +0x10),
/// `None` for a kind that is not a trigger's.
pub(super) fn decode(category: i32, raw_bytes: &[u8; 16]) -> Option<Trigger> {
    Some(match category {
        2 => Trigger::Off,
        3 => Trigger::Feedback {
            position: raw_bytes[0],
            strength: raw_bytes[1],
        },
        4 => Trigger::Weapon {
            start: raw_bytes[0],
            end: raw_bytes[1],
            strength: raw_bytes[2],
        },
        5 => Trigger::Vibration {
            position: raw_bytes[0],
            amplitude: raw_bytes[1],
            frequency: raw_bytes[2],
        },
        7 => Trigger::MultiFeedback(raw_bytes[..10].try_into().unwrap()),
        8 => Trigger::Slope {
            start: raw_bytes[0],
            end: raw_bytes[1],
            start_strength: raw_bytes[2],
            end_strength: raw_bytes[3],
        },
        9 => Trigger::MultiVibration {
            frequency: raw_bytes[0],
            amplitudes: raw_bytes[1..11].try_into().unwrap(),
        },
        _ => return None,
    })
}

/// How strongly the trigger effects are felt (`VELO_DS_TRIGGER_STRENGTH`): the resistance and vibration of each active
/// zone scaled, every active zone kept at 1 or more on `Medium` and `Weak`, and released on `Off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Intensity {
    Strong,
    Medium,
    Weak,
    Off,
    Percent(u8),
}

impl Intensity {
    /// The value of `VELO_DS_TRIGGER_STRENGTH`, trimmed, any case: `strong` (and unset), `medium` (`mid`),
    /// `weak` (`low`), `off` (`0`, `false`, `none`); `None` for another word.
    pub(super) fn parse(contents: Option<&str>) -> Option<Self> {
        let Some(value) = contents.map(str::trim) else {
            return Some(Self::Strong);
        };
        let is = |data_words: &[&str]| {
            data_words
                .iter()
                .any(|data_word| value.eq_ignore_ascii_case(data_word))
        };
        if is(&["off", "0", "false", "none"]) {
            Some(Self::Off)
        } else if is(&["weak", "low"]) {
            Some(Self::Weak)
        } else if is(&["medium", "mid"]) {
            Some(Self::Medium)
        } else if is(&["strong", "", "100"]) {
            Some(Self::Strong)
        } else {
            value
                .parse::<u8>()
                .ok()
                .filter(|item| (1..100).contains(item))
                .map(Self::Percent)
        }
    }

    fn scale_strength(self, strength: u8) -> u8 {
        let clamp_result = strength.clamp(1, 8);
        match self {
            Self::Strong => clamp_result,
            Self::Medium => ((u16::from(clamp_result) * 2 + 1) / 3).clamp(1, 8) as u8,
            Self::Weak => ((u16::from(clamp_result) + 1) / 3).clamp(1, 8) as u8,
            Self::Off => 0,
            Self::Percent(percent) => {
                ((u16::from(clamp_result) * u16::from(percent) + 50) / 100).clamp(1, 8) as u8
            }
        }
    }
}

/// An encoded 11-byte trigger effect (`0x21` feedback, `0x25` weapon, `0x26` vibration) scaled by
/// `intensity`: `Strong` leaves it as it is, `Off` gives `[0; 11]` (the pad loop then releases an active
/// trigger with `0x05`), `Medium` and `Weak` scale each active zone's strength 1-8 and keep it 1 or more, so an
/// active effect never ends at 0.
pub(super) fn scale_encoded(mut effect: [u8; 11], intensity: Intensity) -> [u8; 11] {
    if intensity == Intensity::Strong || effect[0] == 0 {
        return effect;
    }
    if intensity == Intensity::Off {
        return [0u8; 11];
    }
    match effect[0] {
        0x21 | 0x26 => {
            let active = u16::from_le_bytes([effect[1], effect[2]]);
            let packed = u32::from_le_bytes([effect[3], effect[4], effect[5], effect[6]]);
            let mut scaled = 0u32;
            for zone in 0..10 {
                if active & (1u16 << zone) != 0 {
                    let s = (((packed >> (3 * zone)) & 7) as u8) + 1;
                    let following = intensity.scale_strength(s);
                    scaled |= u32::from(following.saturating_sub(1) & 7) << (3 * zone);
                }
            }
            effect[3..7].copy_from_slice(&scaled.to_le_bytes());
        }
        0x25 => {
            let s = (effect[3] & 7) + 1;
            effect[3] = intensity.scale_strength(s).saturating_sub(1) & 7;
        }
        _ => {}
    }
    effect
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_intensity_scales_resistance_and_vibration_without_changing_zones() {
        use Intensity::{Medium, Off, Strong, Weak};
        assert_eq!(Intensity::parse(None), Some(Strong));
        assert_eq!(Intensity::parse(Some(" MEDIUM ")), Some(Medium));
        assert_eq!(Intensity::parse(Some("weak")), Some(Weak));
        assert_eq!(Intensity::parse(Some("off")), Some(Off));
        assert_eq!(Intensity::parse(Some("invalid")), None);

        let feedback = encode(Trigger::MultiFeedback([8, 1, 0, 0, 0, 0, 0, 0, 0, 0]));
        let vibration = encode(Trigger::Vibration {
            position: 8,
            amplitude: 8,
            frequency: 30,
        });
        for effect in [feedback, vibration] {
            assert_eq!(scale_encoded(effect, Strong), effect);
            assert_eq!(scale_encoded(effect, Off), [0; 11]);
            assert_eq!(scale_encoded(effect, Medium)[..3], effect[..3]);
            assert_eq!(scale_encoded(effect, Weak)[7..], effect[7..]);
        }
        assert_eq!(scale_encoded(feedback, Medium)[3], 4);
        assert_eq!(scale_encoded(feedback, Weak)[3], 2);
        let weapon = encode(Trigger::Weapon {
            start: 2,
            end: 6,
            strength: 8,
        });
        assert_eq!(scale_encoded(weapon, Weak)[..4], [0x25, 0x44, 0, 2]);
    }

    #[test]
    fn trigger_strength_accepts_the_launcher_percentages() {
        assert_eq!(Intensity::parse(Some("0")), Some(Intensity::Off));
        assert_eq!(Intensity::parse(Some(" 100 ")), Some(Intensity::Strong));
        assert_eq!(Intensity::parse(Some("50")), Some(Intensity::Percent(50)));
        assert_eq!(Intensity::parse(Some("1")), Some(Intensity::Percent(1)));
        assert_eq!(Intensity::parse(Some("101")), None);
        assert_eq!(Intensity::parse(Some("-5")), None);
        let feedback = encode(Trigger::MultiFeedback([8, 1, 0, 0, 0, 0, 0, 0, 0, 0]));
        let weapon = encode(Trigger::Weapon {
            start: 2,
            end: 6,
            strength: 8,
        });
        assert_eq!(scale_encoded(feedback, Intensity::Percent(50))[3], 3);
        assert_eq!(
            scale_encoded(weapon, Intensity::Percent(50))[..4],
            [0x25, 0x44, 0, 3]
        );
        assert_eq!(
            scale_encoded(weapon, Intensity::Percent(1))[..4],
            [0x25, 0x44, 0, 0]
        );
        assert_eq!(
            scale_encoded(weapon, Intensity::Percent(99))[..4],
            weapon[..4]
        );
        assert_eq!(
            scale_encoded(feedback, Intensity::Percent(50))[..3],
            feedback[..3]
        );
    }

    #[test]
    fn trigger_encodings() {
        assert_eq!(encode(Trigger::Off), [5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // Weapon from 2 to 6 at full strength: the bytes tested on a pad.
        assert_eq!(
            encode(Trigger::Weapon {
                start: 2,
                end: 6,
                strength: 8
            }),
            [0x25, 0x44, 0x00, 0x07, 0, 0, 0, 0, 0, 0, 0]
        );
        // Vibration from zone 4, amplitude 8, 30 Hz: zones 4-9, 7 in each.
        let encode_result = encode(Trigger::Vibration {
            position: 4,
            amplitude: 8,
            frequency: 30,
        });
        let force: u32 = (4..10).map(|index| 7u32 << (3 * index)).sum();
        assert_eq!(encode_result[..3], [0x26, 0xf0, 0x03]);
        assert_eq!(
            u32::from_le_bytes(encode_result[3..7].try_into().unwrap()),
            force
        );
        assert_eq!(encode_result[9], 30);
        // Feedback from zone 5 at strength 3.
        let result = encode(Trigger::Feedback {
            position: 5,
            strength: 3,
        });
        assert_eq!(result[0], 0x21);
        assert_eq!(u16::from_le_bytes([result[1], result[2]]), 0b11_1110_0000);
        assert_eq!(
            u32::from_le_bytes(result[3..7].try_into().unwrap()),
            (5..10).map(|index| 2u32 << (3 * index)).sum()
        );
        // Per zone, as the title's multi-position effects send it.
        let outcome = encode(Trigger::MultiFeedback([0, 0, 0, 0, 0, 0, 2, 3, 2, 2]));
        assert_eq!(u16::from_le_bytes([outcome[1], outcome[2]]), 0b11_1100_0000);
        assert_eq!(encode(Trigger::MultiFeedback([0; 10]))[0], 0x05);
        // Vibration per zone: zones 7 and 8 at amplitudes 2 and 8, 40 Hz.
        let mv = encode(Trigger::MultiVibration {
            frequency: 40,
            amplitudes: [0, 0, 0, 0, 0, 0, 0, 2, 8, 0],
        });
        assert_eq!(mv[..3], [0x26, 0x80, 0x01]);
        assert_eq!(
            u32::from_le_bytes(mv[3..7].try_into().unwrap()),
            (1 << 21) | (7 << 24)
        );
        assert_eq!(mv[9], 40);
        assert_eq!(
            encode(Trigger::MultiVibration {
                frequency: 0,
                amplitudes: [8; 10]
            })[0],
            0x05
        );
        // A slope from 1 to 8 over zones 0-7.
        let s = encode(Trigger::Slope {
            start: 0,
            end: 7,
            start_strength: 1,
            end_strength: 8,
        });
        assert_eq!(u16::from_le_bytes([s[1], s[2]]), 0x3ff);
        assert_eq!(s[3] & 7, 0);
    }

    #[test]
    fn title_kinds_decode() {
        let mut v = [0u8; 16];
        v[..3].copy_from_slice(&[2, 6, 8]);
        assert_eq!(
            decode(4, &v),
            Some(Trigger::Weapon {
                start: 2,
                end: 6,
                strength: 8
            })
        );
        let mut mv = [0u8; 16];
        mv[0] = 30;
        mv[8] = 4;
        mv[9] = 8;
        assert_eq!(
            decode(9, &mv),
            Some(Trigger::MultiVibration {
                frequency: 30,
                amplitudes: [0, 0, 0, 0, 0, 0, 0, 4, 8, 0]
            })
        );
        assert_eq!(decode(2, &v), Some(Trigger::Off));
        assert_eq!(decode(0, &v), None);
    }
}
