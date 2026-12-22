use super::super::by_hash;
use crate::with_translation_setting;
use std::cell::Cell;
use std::env;
use std::sync::OnceLock;

/// The twenty RTShadowTrace32HQ / RTShadowTrace32TemporalHQ programs of the sun's ray-traced shadows.
pub const PROGRAMS: [u64; 20] = [
    0x1250_dc06_56b3_c091,
    0x2219_25bf_9ed4_e06e,
    0x22f3_f0f7_4693_bff9,
    0x43ce_3255_529b_200a,
    0x534b_3645_dd34_4ab2,
    0x693d_1d78_7d4a_22eb,
    0x7ec1_22fc_9eed_f367,
    0x8137_8347_8ebb_80e6,
    0x8816_46f6_29ed_5b13,
    0x9701_445d_b7a7_e2f9,
    0x9ad3_5778_22ed_8af2,
    0xa41f_0b55_3a07_e79d,
    0xa96b_b7e1_9625_fc8d,
    0xb1e1_f8b5_8b12_a8bb,
    0xc2d3_fdef_fa83_9418,
    0xd50c_03da_6d93_5d87,
    0xe9c3_9e7e_fe3c_508d,
    0xf656_e96a_62bb_116b,
    0xfb51_5ca9_5d69_4c18,
    0xffd9_788b_a9fe_c033,
];

/// Whether `hash` names one of [`PROGRAMS`].
pub fn is_sun_program(digest: u64) -> bool {
    PROGRAMS.binary_search(&digest).is_ok()
}

pub(crate) const LEAF_LOD_SCALE: f32 = 0.004_625;
pub(crate) const NO_TEST_KINDS: u32 = 0x3_C000;
pub(crate) const SEE_THROUGH_NEVER: u32 = 1 << 9;
pub(crate) const TWO_SIDED: u32 = 1 << 8;
pub(crate) const KIND_BITS: u32 = 7;
pub(crate) const LEAF_KIND: u32 = 3;
pub(crate) const THRESHOLD_AT: u32 = 84;

/// The eight full-rate sun programs whose temporal cap, blur width and noise RR takes raw.
pub const RR_PROGRAMS: [u64; 8] = [
    0x1250_dc06_56b3_c091,
    0x43ce_3255_529b_200a,
    0x534b_3645_dd34_4ab2,
    0x8137_8347_8ebb_80e6,
    0x8816_46f6_29ed_5b13,
    0xb1e1_f8b5_8b12_a8bb,
    0xe9c3_9e7e_fe3c_508d,
    0xfb51_5ca9_5d69_4c18,
];

/// The user-data kind of the word that is [`RR_ON`] while ray reconstruction takes the frame.
pub const USER_SUN_RR: u32 = 0x110;
/// The user-data kind of the frame seed of the sun's white noise under ray reconstruction.
pub const USER_SUN_SEED: u32 = 0x111;
/// The [`USER_SUN_RR`] word while ray reconstruction takes the frame.
pub const RR_ON: u32 = 0x5252_3173;

pub(crate) const NOISE_TEXELS: u32 = 0x1_ffff;
const XXH_PRIME2: u32 = 2_246_822_519;
const XXH_PRIME3: u32 = 3_266_489_917;
const XXH_PRIME4: u32 = 668_265_263;
const XXH_PRIME5: u32 = 374_761_393;

pub(crate) enum WordOp {
    Add,
    Mul,
    Shl,
    LShr,
    Or,
    Xor,
    And,
}

pub(crate) trait Words {
    type W: Copy;
    fn word(&mut self, k: u32) -> Self::W;
    fn op(&mut self, op: WordOp, a: Self::W, b: Self::W) -> Self::W;

    fn with(&mut self, op: WordOp, a: Self::W, k: u32) -> Self::W {
        let k = self.word(k);
        self.op(op, a, k)
    }
}

pub(crate) fn xxhash32<T: Words>(word_result: &mut T, data_words: [T::W; 3]) -> T::W {
    let mut result = word_result.word(XXH_PRIME5.wrapping_add(12));
    for this_word in data_words {
        let mixed = word_result.with(WordOp::Mul, this_word, XXH_PRIME3);
        result = word_result.op(WordOp::Add, result, mixed);
        let left = word_result.with(WordOp::Shl, result, 17);
        let right = word_result.with(WordOp::LShr, result, 15);
        let turned = word_result.op(WordOp::Or, left, right);
        result = word_result.with(WordOp::Mul, turned, XXH_PRIME4);
    }
    for (shift, prime) in [(15, Some(XXH_PRIME2)), (13, Some(XXH_PRIME3)), (16, None)] {
        let down = word_result.with(WordOp::LShr, result, shift);
        result = word_result.op(WordOp::Xor, result, down);
        if let Some(this_prime) = prime {
            result = word_result.with(WordOp::Mul, result, this_prime);
        }
    }
    result
}

pub(crate) fn raw_noise<T: Words>(
    t: &mut T,
    x: T::W,
    y: T::W,
    random_seed: T::W,
    index: T::W,
) -> T::W {
    let drawn = xxhash32(t, [x, y, random_seed]);
    let drawn = t.with(WordOp::And, drawn, NOISE_TEXELS);
    let remainder = t.with(WordOp::And, index, !NOISE_TEXELS);
    t.op(WordOp::Or, drawn, remainder)
}

/// The sun shadow switches: `VELO_SUN_LEAF_ALPHA`, `VELO_SUN_LEAF_MIP0`, `VELO_SUN_LEAF_LOD_SCALE`, `VELO_SUN_RR`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub leaf_alpha: bool,
    pub leaf_mip0: bool,
    pub leaf_lod_scale: f32,
    pub rr: bool,
}

impl Settings {
    /// What an unset environment gives.
    pub const DEFAULT: Self = Self {
        leaf_alpha: false,
        leaf_mip0: false,
        leaf_lod_scale: LEAF_LOD_SCALE,
        rr: true,
    };

    /// The settings `var` names, each unset or unreadable value at its default.
    pub fn from_vars(variable: impl Fn(&str) -> Option<String>) -> Self {
        let flag = |name: &str, default: bool| match variable(name)
            .map(|item| item.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("1" | "on" | "true" | "yes") => true,
            Some("0" | "off" | "false" | "no") => false,
            _ => default,
        };
        let factor = variable("VELO_SUN_LEAF_LOD_SCALE")
            .and_then(|value| value.trim().parse::<f32>().ok())
            .filter(|item| item.is_finite() && *item > 0.0)
            .unwrap_or(LEAF_LOD_SCALE);
        Self {
            leaf_alpha: flag("VELO_SUN_LEAF_ALPHA", false),
            leaf_mip0: flag("VELO_SUN_LEAF_MIP0", false),
            leaf_lod_scale: factor,
            rr: flag("VELO_SUN_RR", true),
        }
    }

    pub(crate) fn words(self) -> Vec<u32> {
        if !self.leaf_alpha {
            return vec![0];
        }
        vec![
            1,
            u32::from(self.leaf_mip0),
            if self.leaf_mip0 {
                0
            } else {
                self.leaf_lod_scale.to_bits()
            },
        ]
    }
}

thread_local! {
    static OVERRIDE: Cell<Option<Settings>> = const { Cell::new(None) };
}

/// The settings on this thread: those of [`with_settings`] inside it, else the environment's.
pub fn settings() -> Settings {
    static ENV: OnceLock<Settings> = OnceLock::new();
    OVERRIDE
        .get()
        .unwrap_or_else(|| *ENV.get_or_init(|| Settings::from_vars(|n| env::var(n).ok())))
}

/// Runs `f` with `s` in place of the environment's settings on this thread.
pub fn with_settings<R>(settings: Settings, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&OVERRIDE, Some(settings), callback)
}

pub(crate) fn rules(digest: u64) -> Option<Vec<u32>> {
    let settings_result = settings();
    let raw_value = is_rr_program(digest) && settings_result.rr;
    (is_sun_program(digest) && (settings_result.leaf_alpha || raw_value)).then(|| {
        let mut data_words = settings_result.words();
        if is_rr_program(digest) {
            data_words.push(u32::from(raw_value));
        }
        data_words
    })
}

fn is_rr_program(digest: u64) -> bool {
    RR_PROGRAMS.binary_search(&digest).is_ok()
}

pub(crate) fn raw_sun(digest: u64) -> bool {
    is_rr_program(digest) && settings().rr
}

pub(crate) fn leaf_alpha(digest: u64) -> bool {
    is_sun_program(digest) && settings().leaf_alpha
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Leaf {
    Whole,
    Reject,
    Alpha,
}

#[cfg(test)]
pub(crate) fn leaf(kinds: u32, threshold: f32, front: bool) -> Leaf {
    let entire = kinds & KIND_BITS == LEAF_KIND;
    let tested = kinds & NO_TEST_KINDS == 0 && threshold > 0.0;
    let unseen = kinds & SEE_THROUGH_NEVER != 0 || (!front && kinds & TWO_SIDED == 0);
    match (tested, entire, unseen) {
        (false, ..) => Leaf::Whole,
        (true, false, true) => Leaf::Reject,
        _ => Leaf::Alpha,
    }
}

#[cfg(test)]
pub(crate) fn leaf_kinds(kinds: u32, commit: bool) -> u32 {
    let category = kinds & KIND_BITS;
    let decided = match (commit, category == LEAF_KIND) {
        (true, _) => LEAF_KIND,
        (false, true) => 0,
        (false, false) => category,
    };
    (kinds & !KIND_BITS) | decided
}

#[cfg(test)]
pub(crate) fn leaf_commits(kinds: u32, threshold: f32, front: bool, alpha: f32) -> bool {
    match leaf(kinds, threshold, front) {
        Leaf::Whole => kinds & KIND_BITS == LEAF_KIND,
        Leaf::Reject => false,
        Leaf::Alpha => alpha >= threshold,
    }
}

#[cfg(test)]
pub(crate) fn leaf_lod(factor: f32, amount: f32, width: u32, height: u32) -> f32 {
    let far = (7.0 + (2.0 * factor * amount).log2()).max(0.0);
    let coarsest = ((width.min(height) as f32).log2() - 6.0).max(0.0);
    far.min(coarsest)
}

struct Marks {
    len: usize,
    fnv: u64,
    at: &'static [(usize, u32, u32)],
}

const MARK_SRC1: u32 = 0x1ff << 9;
const ZERO_SRC1: u32 = 0x80 << 9;

const BLOCK_MARKS: &[Marks] = &[
    Marks {
        len: 0xae00,
        fnv: 0xee37b3ae431d9657,
        at: &[
            (0x57dc, 0xd501000f, 0x00012080),
            (0xaca0, 0xd5010001, 0x00012080),
        ],
    },
    Marks {
        len: 0xd140,
        fnv: 0x1256c480d132fe31,
        at: &[
            (0x6928, 0xd5010010, 0x00052080),
            (0xd018, 0xd5010006, 0x00052080),
        ],
    },
    Marks {
        len: 0xdf00,
        fnv: 0xf86b5059a129011c,
        at: &[
            (0x701c, 0xd501000f, 0x00092080),
            (0xddec, 0xd5010005, 0x00052080),
        ],
    },
    Marks {
        len: 0xedc0,
        fnv: 0xa9df78d844ddaaf2,
        at: &[
            (0x7778, 0xd501000f, 0x00012080),
            (0xec50, 0xd5010001, 0x00012080),
        ],
    },
    Marks {
        len: 0xf140,
        fnv: 0x808d68acb3757c51,
        at: &[
            (0x79a0, 0xd501000f, 0x00012080),
            (0xefdc, 0xd5010001, 0x00012080),
        ],
    },
    Marks {
        len: 0xf340,
        fnv: 0x38496aadfa1b744c,
        at: &[
            (0x7a40, 0xd5010012, 0x00092080),
            (0xf1e8, 0xd5010006, 0x00052080),
        ],
    },
    Marks {
        len: 0x13280,
        fnv: 0xab251761357189a0,
        at: &[
            (0x9a00, 0xd501000f, 0x00012080),
            (0x13100, 0xd5010001, 0x00012080),
        ],
    },
    Marks {
        len: 0x152c0,
        fnv: 0x6fe6bd8c19814733,
        at: &[
            (0xa9d8, 0xd5010010, 0x00052080),
            (0x15194, 0xd5010006, 0x00052080),
        ],
    },
    Marks {
        len: 0x15b80,
        fnv: 0x1f308a3ea7245a42,
        at: &[
            (0x7624, 0xd5010012, 0x00012080),
            (0xe8dc, 0xd5010010, 0x00012080),
            (0x15a08, 0xd5010005, 0x00012080),
        ],
    },
    Marks {
        len: 0x160c0,
        fnv: 0x27167c6d216fb805,
        at: &[
            (0xb0e8, 0xd501000f, 0x00092080),
            (0x15fb4, 0xd5010005, 0x00052080),
        ],
    },
    Marks {
        len: 0x17540,
        fnv: 0xd578ede8f7ad5ad9,
        at: &[
            (0xbb38, 0xd5010012, 0x00092080),
            (0x173e0, 0xd5010006, 0x00052080),
        ],
    },
    Marks {
        len: 0x1c180,
        fnv: 0xeea01d780b42dd7c,
        at: &[
            (0x9794, 0xd5010012, 0x00012080),
            (0x12c5c, 0xd5010010, 0x00012080),
            (0x1bfe0, 0xd5010005, 0x00012080),
        ],
    },
    Marks {
        len: 0x1ed80,
        fnv: 0x5ecc721421c2d89e,
        at: &[
            (0xa65c, 0xd5010015, 0x00052080),
            (0x14964, 0xd5010015, 0x00052080),
            (0x1ebf0, 0xd5010006, 0x00052080),
        ],
    },
    Marks {
        len: 0x20280,
        fnv: 0x03a3ecab252245a6,
        at: &[
            (0xad70, 0xd5010017, 0x00092080),
            (0x15798, 0xd5010014, 0x00092080),
            (0x20124, 0xd5010005, 0x00052080),
        ],
    },
    Marks {
        len: 0x21c40,
        fnv: 0x205cd93f8d144bff,
        at: &[
            (0xb63c, 0xd5010012, 0x00012080),
            (0x16974, 0xd5010010, 0x00012080),
            (0x21ac4, 0xd5010005, 0x00012080),
        ],
    },
    Marks {
        len: 0x22040,
        fnv: 0x004d0df516736998,
        at: &[
            (0xb798, 0xd5010016, 0x00092080),
            (0x16b70, 0xd5010013, 0x00092080),
            (0x21eb8, 0xd5010006, 0x00052080),
        ],
    },
    Marks {
        len: 0x286c0,
        fnv: 0x3b3471499ed3667b,
        at: &[
            (0xd8c0, 0xd5010012, 0x00012080),
            (0x1af24, 0xd5010010, 0x00012080),
            (0x284ec, 0xd5010005, 0x00012080),
        ],
    },
    Marks {
        len: 0x37300,
        fnv: 0xe26a19ee883564ca,
        at: &[
            (0x12874, 0xd5010015, 0x00052080),
            (0x24d64, 0xd5010015, 0x00052080),
            (0x37130, 0xd5010006, 0x00052080),
        ],
    },
    Marks {
        len: 0x38840,
        fnv: 0x22d27b65474098e6,
        at: &[
            (0x12f94, 0xd5010017, 0x00092080),
            (0x25b64, 0xd5010014, 0x00092080),
            (0x3866c, 0xd5010005, 0x00052080),
        ],
    },
    Marks {
        len: 0x3a740,
        fnv: 0xb1ff265b9d060f84,
        at: &[
            (0x13a28, 0xd5010016, 0x00092080),
            (0x27040, 0xd5010013, 0x00092080),
            (0x3a550, 0xd5010006, 0x00052080),
        ],
    },
];

#[cfg(test)]
pub(crate) fn body_ordinals(digest: u64) -> std::collections::BTreeSet<u32> {
    let mut first = 0;
    let mut output = std::collections::BTreeSet::new();
    for item in super::table() {
        if item.hash == digest {
            output.extend(
                item.sites
                    .iter()
                    .enumerate()
                    .filter(|(_, site)| site.body.is_some())
                    .map(|(index, _)| first + index as u32),
            );
        }
        first += item.sites.len() as u32;
    }
    output
}

pub(crate) fn patch_code(code: &mut [u8]) {
    if BLOCK_MARKS
        .iter()
        .all(|block_mark| block_mark.len != code.len())
    {
        return;
    }
    let fnv = by_hash::code_key(code);
    let Some(marks) = BLOCK_MARKS
        .iter()
        .find(|block_mark| block_mark.len == code.len() && block_mark.fnv == fnv)
    else {
        return;
    };
    if !settings().leaf_alpha {
        return;
    }
    for &(location, operation, mark) in marks.at {
        let data_word = |number: usize| {
            u32::from_le_bytes(
                code[location + 4 * number..location + 4 * number + 4]
                    .try_into()
                    .expect("a word"),
            )
        };
        if data_word(0) == operation && data_word(1) == mark {
            code[location + 4..location + 8]
                .copy_from_slice(&((mark & !MARK_SRC1) | ZERO_SRC1).to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_sorted_and_distinct() {
        assert!(PROGRAMS.windows(2).all(|w| w[0] < w[1]));
        assert!(PROGRAMS.iter().all(|&h| is_sun_program(h)));
        assert!(!is_sun_program(0x0789_3bfb_77fe_cebb));
    }

    #[test]
    fn settings_parse_their_variables() {
        let of = |pairs: &[(&str, &str)]| {
            let pairs: Vec<(String, String)> = pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            Settings::from_vars(move |n| pairs.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()))
        };
        assert_eq!(of(&[]), Settings::DEFAULT);
        assert!(!of(&[("VELO_SUN_LEAF_ALPHA", "0")]).leaf_alpha);
        assert!(!of(&[("VELO_SUN_LEAF_ALPHA", " Off ")]).leaf_alpha);
        assert!(!of(&[("VELO_SUN_LEAF_ALPHA", "junk")]).leaf_alpha);
        assert!(of(&[("VELO_SUN_LEAF_ALPHA", " On ")]).leaf_alpha);
        assert!(of(&[("VELO_SUN_LEAF_MIP0", "1")]).leaf_mip0);
        assert!(!of(&[("VELO_SUN_RR", "0")]).rr);
        assert_eq!(
            of(&[("VELO_SUN_LEAF_LOD_SCALE", "0.01")]).leaf_lod_scale,
            0.01
        );
        for bad in ["-1", "0", "nan", "inf", "x"] {
            assert_eq!(
                of(&[("VELO_SUN_LEAF_LOD_SCALE", bad)]).leaf_lod_scale,
                LEAF_LOD_SCALE,
                "{bad}"
            );
        }
    }

    #[test]
    fn rule_words_tell_every_setting_apart_and_off_ignores_the_rest() {
        let off = Settings::DEFAULT;
        let settings = Settings {
            leaf_alpha: true,
            ..off
        };
        assert!(!off.leaf_alpha);
        assert_eq!(
            off.words(),
            Settings {
                leaf_mip0: true,
                leaf_lod_scale: 2.0,
                ..off
            }
            .words()
        );
        let data_words = [
            off.words(),
            settings.words(),
            Settings {
                leaf_mip0: true,
                ..settings
            }
            .words(),
            Settings {
                leaf_lod_scale: 0.01,
                ..settings
            }
            .words(),
        ];
        for (index, data_word) in data_words.iter().enumerate() {
            for item in &data_words[index + 1..] {
                assert_ne!(data_word, item);
            }
        }
        assert_eq!(
            Settings {
                leaf_mip0: true,
                ..settings
            }
            .words(),
            Settings {
                leaf_mip0: true,
                leaf_lod_scale: 0.5,
                ..settings
            }
            .words()
        );
    }

    #[test]
    fn overrides_reach_rules_only_for_sun_programs() {
        let settings = Settings {
            leaf_alpha: true,
            ..Settings::DEFAULT
        };
        with_settings(Settings::DEFAULT, || {
            assert_eq!(rules(PROGRAMS[1]), None);
            assert!(!leaf_alpha(PROGRAMS[1]));
        });
        with_settings(settings, || {
            assert_eq!(rules(PROGRAMS[1]), Some(settings.words()));
            assert!(leaf_alpha(PROGRAMS[19]));
            assert_eq!(rules(0x0789_3bfb_77fe_cebb), None);
            assert!(!leaf_alpha(0x0789_3bfb_77fe_cebb));
        });
    }

    #[test]
    fn rr_programs_are_sorted_full_rate_sun_programs_and_take_a_rule_word() {
        assert!(RR_PROGRAMS.windows(2).all(|w| w[0] < w[1]));
        assert!(RR_PROGRAMS.iter().all(|&h| is_sun_program(h)));
        assert!(Settings::DEFAULT.rr);
        let off = Settings {
            rr: false,
            ..Settings::DEFAULT
        };
        let leaf = Settings {
            leaf_alpha: true,
            ..off
        };
        let enabled = with_settings(Settings::DEFAULT, || {
            (
                rules(RR_PROGRAMS[0]),
                rules(PROGRAMS[1]),
                raw_sun(RR_PROGRAMS[7]),
                raw_sun(PROGRAMS[1]),
            )
        });
        let missing = with_settings(off, || {
            (
                rules(RR_PROGRAMS[0]),
                rules(PROGRAMS[1]),
                raw_sun(RR_PROGRAMS[7]),
            )
        });
        let leaf_only = with_settings(leaf, || (rules(RR_PROGRAMS[0]), rules(PROGRAMS[1])));
        assert_eq!(enabled.0, Some(vec![0, 1]));
        assert_eq!((missing.0, missing.1, enabled.1), (None, None, None));
        assert_eq!(leaf_only.0, Some([leaf.words(), vec![0]].concat()));
        assert_eq!(leaf_only.1, Some(leaf.words()));
        assert!(enabled.2 && !enabled.3 && !missing.2);
    }

    struct Plain;

    impl Words for Plain {
        type W = u32;

        fn word(&mut self, number: u32) -> u32 {
            number
        }

        fn op(&mut self, word_operation: WordOp, number: u32, this_number: u32) -> u32 {
            match word_operation {
                WordOp::Add => number.wrapping_add(this_number),
                WordOp::Mul => number.wrapping_mul(this_number),
                WordOp::Shl => number << this_number,
                WordOp::LShr => number >> this_number,
                WordOp::Or => number | this_number,
                WordOp::Xor => number ^ this_number,
                WordOp::And => number & this_number,
            }
        }
    }

    #[test]
    fn xxhash32_matches_the_reference_digests_of_three_little_endian_words() {
        assert_eq!(xxhash32(&mut Plain, [0, 0, 0]), 0x31b8_da82);
        assert_eq!(xxhash32(&mut Plain, [1, 2, 3]), 0x1f57_8c88);
        assert_eq!(xxhash32(&mut Plain, [127, 1000, 0x1_002a]), 0x7db1_9ebb);
    }

    #[test]
    fn raw_noise_draws_the_texel_and_keeps_the_slice_bits() {
        let index = 0xabcd_ef12;
        let drawn = raw_noise(&mut Plain, 127, 1000, 0x1_002a, index);
        assert_eq!(drawn, (0x7db1_9ebb & 131_071) | (index & 4_294_836_224));
        assert_ne!(raw_noise(&mut Plain, 127, 1000, 0x1_002b, index), drawn);
    }

    #[test]
    fn leaf_truth_table() {
        let leaf3 = 3;
        let another = 1;
        for (kinds, threshold, front, expected) in [
            (leaf3, 0.5, true, Leaf::Alpha),
            (leaf3, 0.5, false, Leaf::Alpha),
            (leaf3 | SEE_THROUGH_NEVER, 0.5, true, Leaf::Alpha),
            (leaf3, 0.0, true, Leaf::Whole),
            (leaf3, -1.0, true, Leaf::Whole),
            (leaf3, f32::NAN, true, Leaf::Whole),
            (leaf3 | 0x4000, 0.5, true, Leaf::Whole),
            (leaf3 | 0x2_0000, 0.5, true, Leaf::Whole),
            (another, 0.5, true, Leaf::Alpha),
            (another | SEE_THROUGH_NEVER, 0.5, true, Leaf::Reject),
            (
                another | SEE_THROUGH_NEVER | TWO_SIDED,
                0.5,
                false,
                Leaf::Reject,
            ),
            (another, 0.5, false, Leaf::Reject),
            (another | TWO_SIDED, 0.5, false, Leaf::Alpha),
            (another | 0x8000, 0.5, false, Leaf::Whole),
            (another, 0.0, true, Leaf::Whole),
        ] {
            assert_eq!(
                leaf(kinds, threshold, front),
                expected,
                "{kinds:#x} {threshold} {front}"
            );
        }
    }

    #[test]
    fn commits_follow_the_reference_test() {
        let reference = |kinds: u32, threshold: f32, front: bool, alpha: f32| {
            let entire = kinds & 7 == 3;
            if kinds & 0x3_C000 != 0 || !(0.0 < threshold) {
                return entire;
            }
            if !entire && (kinds & 512 != 0 || (!front && kinds & 256 == 0)) {
                return false;
            }
            alpha >= threshold
        };
        for kinds in [
            0u32, 1, 2, 3, 4, 7, 0x103, 0x203, 0x301, 0x101, 0x201, 0x4003, 0x2_0001, 0x10b,
        ] {
            for threshold in [-0.5f32, 0.0, 0.25, 0.5, f32::NAN] {
                for front in [false, true] {
                    for alpha in [0.0f32, 0.25, 0.49, 0.5, 1.0] {
                        assert_eq!(
                            leaf_commits(kinds, threshold, front, alpha),
                            reference(kinds, threshold, front, alpha),
                            "{kinds:#x} {threshold} {front} {alpha}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn rewritten_kinds_decide_as_the_commit_and_keep_the_other_bits() {
        for kinds in [0u32, 1, 3, 5, 7, 0xffff_fff8, 0x1234_5673, 0x1234_5671] {
            for commit in [false, true] {
                let leaf_kinds_result = leaf_kinds(kinds, commit);
                assert_eq!(leaf_kinds_result & 7 == 3, commit, "{kinds:#x} {commit}");
                assert_eq!(leaf_kinds_result & !7, kinds & !7);
                if !commit && kinds & 7 != 3 {
                    assert_eq!(leaf_kinds_result, kinds);
                }
            }
        }
    }

    #[test]
    fn lod_rises_with_distance_and_stops_at_64_texels() {
        let leaf_lod_scale = LEAF_LOD_SCALE;
        assert_eq!(leaf_lod(leaf_lod_scale, 0.0, 1024, 1024), 0.0);
        assert_eq!(leaf_lod(leaf_lod_scale, 0.5, 1024, 1024), 0.0);
        let near = leaf_lod(leaf_lod_scale, 5.0, 4096, 4096);
        let far = leaf_lod(leaf_lod_scale, 20.0, 4096, 4096);
        assert!((far - near - 2.0).abs() < 1e-4, "{near} {far}");
        assert_eq!(leaf_lod(leaf_lod_scale, 1.0e6, 1024, 512), 3.0);
        assert_eq!(leaf_lod(leaf_lod_scale, 1.0e6, 32, 32), 0.0);
        assert_eq!(leaf_lod(leaf_lod_scale, 1.0e6, 0, 0), 0.0);
    }

    #[test]
    fn marks_are_vop3_cndmasks_of_16_and_patch_to_0() {
        for block_mark in BLOCK_MARKS {
            assert!(!block_mark.at.is_empty());
            for &(location, operation, mark) in block_mark.at {
                assert_eq!(
                    operation >> 16,
                    0xD501,
                    "{:#x} {location:#x}",
                    block_mark.fnv
                );
                assert_eq!(mark & 0x1ff, 0x80, "{:#x} {location:#x}", block_mark.fnv);
                assert_eq!(
                    mark & MARK_SRC1,
                    0x90 << 9,
                    "{:#x} {location:#x}",
                    block_mark.fnv
                );
                assert!(location.is_multiple_of(4) && location + 8 <= block_mark.len);
            }
        }
        assert!(
            BLOCK_MARKS
                .windows(2)
                .all(|w| (w[0].len, w[0].fnv) < (w[1].len, w[1].fnv))
        );
    }
}
