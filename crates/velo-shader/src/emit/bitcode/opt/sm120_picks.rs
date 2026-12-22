use crate::emit;
use crate::emit::by_hash::tune_table::{LicmMode, SinkLcaMode};
use std::env;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::emit) enum Pick {
    Stock,
    Unsunk,
    UnsunkUnhoisted,
}

pub(in crate::emit) const UNSUNK_TAG: u64 = 0x534d_3132_3055_4e53;
pub(in crate::emit) const UNSUNK_UNHOISTED_TAG: u64 = 0x534d_3132_3055_4e48;

const PICKS: &[(u64, Pick)] = &[
    (0x6d7f_e774_5ab9_c6d8, Pick::Unsunk),
    (0xa1bf_269d_5b19_f025, Pick::Unsunk),
    (0xc418_3d3c_bee2_8e8e, Pick::UnsunkUnhoisted),
    (0xf0c9_1b4d_2578_f5bf, Pick::Unsunk),
];

impl Pick {
    pub(in crate::emit) fn of(digest: u64) -> Self {
        picked(digest, measured_host(), switched_on())
    }

    pub(in crate::emit) fn tag(self) -> Option<u64> {
        match self {
            Self::Stock => None,
            Self::Unsunk => Some(UNSUNK_TAG),
            Self::UnsunkUnhoisted => Some(UNSUNK_UNHOISTED_TAG),
        }
    }

    pub(in crate::emit) fn sinks_to_lca(
        self,
        tuned: Option<SinkLcaMode>,
        switched_on: bool,
    ) -> bool {
        match tuned {
            Some(SinkLcaMode::Off) => false,
            Some(SinkLcaMode::CbvOnly | SinkLcaMode::Full) => true,
            None => switched_on && self == Self::Stock,
        }
    }

    pub(in crate::emit) fn hoists(self, tuned: Option<LicmMode>) -> bool {
        match tuned {
            Some(LicmMode::Off) => false,
            Some(LicmMode::PureOnly | LicmMode::GuaranteedReads) => true,
            None => self != Self::UnsunkUnhoisted,
        }
    }
}

fn picked(digest: u64, measured_host: bool, switched_on: bool) -> Pick {
    if !(measured_host && switched_on) {
        return Pick::Stock;
    }
    PICKS
        .binary_search_by_key(&digest, |&(listed, _)| listed)
        .map_or(Pick::Stock, |location| PICKS[location].1)
}

fn measured_host() -> bool {
    emit::host_nvidia_windows()
        && emit::host_nvidia()
        && emit::lower::host_max_wave() == 32
        && emit::HOST_BLACKWELL.load(Ordering::Relaxed)
}

fn switched_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| reads_on(env::var("VELO_SM120_PICKS").ok().as_deref()))
}

fn reads_on(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim), Some("0" | "false" | "off" | "no"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Pick; 3] = [Pick::Stock, Pick::Unsunk, Pick::UnsunkUnhoisted];

    #[test]
    fn the_table_is_sorted_and_lists_only_real_picks() {
        assert!(PICKS.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert!(PICKS.iter().all(|&(_, pick)| pick != Pick::Stock));
    }

    #[test]
    fn each_measured_shader_gets_its_own_pick() {
        assert_eq!(picked(0x6d7f_e774_5ab9_c6d8, true, true), Pick::Unsunk);
        assert_eq!(picked(0xa1bf_269d_5b19_f025, true, true), Pick::Unsunk);
        assert_eq!(
            picked(0xc418_3d3c_bee2_8e8e, true, true),
            Pick::UnsunkUnhoisted
        );
        assert_eq!(picked(0xf0c9_1b4d_2578_f5bf, true, true), Pick::Unsunk);
        assert_eq!(PICKS.len(), 4);
    }

    #[test]
    fn a_shader_off_the_table_stays_stock() {
        for digest in [
            0,
            0x6d7f_e774,
            0x6d7f_e774_5ab9_c6d9,
            0x1369_8681_2880_cead,
            u64::MAX,
        ] {
            assert_eq!(picked(digest, true, true), Pick::Stock, "{digest:#018x}");
        }
    }

    #[test]
    fn a_listed_shader_is_picked_only_on_the_measured_host_with_the_switch_on() {
        for &(digest, _) in PICKS {
            assert_eq!(picked(digest, false, true), Pick::Stock);
            assert_eq!(picked(digest, true, false), Pick::Stock);
            assert_eq!(picked(digest, false, false), Pick::Stock);
        }
    }

    #[test]
    fn the_switch_reads_on_until_it_is_spelled_off() {
        for enabled in [
            None,
            Some(""),
            Some("1"),
            Some("on"),
            Some("true"),
            Some("2"),
        ] {
            assert!(reads_on(enabled), "{enabled:?}");
        }
        for off in ["0", "false", "off", "no", " 0 ", "off\n"] {
            assert!(!reads_on(Some(off)), "{off:?}");
        }
    }

    #[test]
    fn every_real_pick_is_keyed_apart() {
        assert_eq!(Pick::Stock.tag(), None);
        assert_eq!(Pick::Unsunk.tag(), Some(UNSUNK_TAG));
        assert_eq!(Pick::UnsunkUnhoisted.tag(), Some(UNSUNK_UNHOISTED_TAG));
        assert_ne!(UNSUNK_TAG, UNSUNK_UNHOISTED_TAG);
    }

    #[test]
    fn a_tuned_sink_mode_decides_before_the_switch_and_the_pick() {
        for choice in ALL {
            for switched_on in [false, true] {
                assert!(!choice.sinks_to_lca(Some(SinkLcaMode::Off), switched_on));
                assert!(choice.sinks_to_lca(Some(SinkLcaMode::CbvOnly), switched_on));
                assert!(choice.sinks_to_lca(Some(SinkLcaMode::Full), switched_on));
            }
        }
    }

    #[test]
    fn an_untuned_shader_sinks_with_the_switch_on_unless_its_pick_stays_unsunk() {
        assert!(Pick::Stock.sinks_to_lca(None, true));
        assert!(!Pick::Unsunk.sinks_to_lca(None, true));
        assert!(!Pick::UnsunkUnhoisted.sinks_to_lca(None, true));
        for choice in ALL {
            assert!(!choice.sinks_to_lca(None, false));
        }
    }

    #[test]
    fn a_tuned_hoist_mode_decides_before_the_pick() {
        for choice in ALL {
            assert!(!choice.hoists(Some(LicmMode::Off)));
            assert!(choice.hoists(Some(LicmMode::PureOnly)));
            assert!(choice.hoists(Some(LicmMode::GuaranteedReads)));
        }
    }

    #[test]
    fn an_untuned_shader_hoists_unless_its_pick_stays_unhoisted() {
        assert!(Pick::Stock.hoists(None));
        assert!(Pick::Unsunk.hoists(None));
        assert!(!Pick::UnsunkUnhoisted.hoists(None));
    }
}
