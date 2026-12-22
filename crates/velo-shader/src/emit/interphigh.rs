//! `VELO_INTERP_HIGH_HALF`: 16-bit pixel interpolation (`v_interp_p2_f16`)
//! into the HIGH half of its destination register.
//!
//! The VOP3 form carries op_sel in bits 11 to 14 of its first dword; bit 14
//! (op_sel[3]) is the destination half of a 16-bit result, as for every
//! other 16-bit VOP3 operation (`write_half`). Distinct from the attribute
//! half the instruction reads (`high`, bit 8 of its first source field,
//! `Operand::Attr::high`), which the lowering already honours. Without this
//! fix, the lowering wrote the low half regardless of op_sel[3] and ignored
//! clamp and output modifier.
//!
//! Default: `1` (live). Set `VELO_INTERP_HIGH_HALF=0` (or `off`) to revert to
//! legacy low-half lowering, or `report` to count without changing output.

use crate::det::HashSet;
use std::collections::BTreeMap;
use std::env;
use std::sync::Mutex;
use std::sync::OnceLock;

use crate::gfx10::Fields;
use crate::ir::Program;
use crate::native::HwStage;

/// The mode of [`interp_high_half`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterpHigh {
    Off,
    Report,
    Live,
}

impl InterpHigh {
    pub fn name(self) -> &'static str {
        match self {
            InterpHigh::Off => "0",
            InterpHigh::Report => "report",
            InterpHigh::Live => "1",
        }
    }
}

/// Parses `VELO_INTERP_HIGH_HALF` (default `Live` when unset; `0`/`off` disables).
fn parse(contents: Option<&str>) -> (InterpHigh, Option<String>) {
    let Some(this_text) = contents else {
        return (InterpHigh::Live, None);
    };
    let ascii_lowercase = this_text.trim().to_ascii_lowercase();
    match ascii_lowercase.as_str() {
        "" | "1" | "on" => (InterpHigh::Live, None),
        "0" | "off" => (InterpHigh::Off, None),
        "report" => (InterpHigh::Report, None),
        _ => (InterpHigh::Live, Some(ascii_lowercase)),
    }
}

pub fn interp_high_half_setting() -> (InterpHigh, Option<&'static str>) {
    static SET: OnceLock<(InterpHigh, Option<&'static str>)> = OnceLock::new();
    *SET.get_or_init(|| {
        let variable_os_result = env::var_os("VELO_INTERP_HIGH_HALF");
        let (chosen_mode, unknown) = parse(
            variable_os_result
                .as_ref()
                .map(|item| item.to_string_lossy())
                .as_deref(),
        );
        (
            chosen_mode,
            unknown.map(|this_unknown| &*Box::leak(this_unknown.into_boxed_str())),
        )
    })
}

/// The mode translations run in (`VELO_INTERP_HIGH_HALF`, part of the
/// shader cache's key, `crate::SWITCHES`).
pub fn interp_high_half() -> InterpHigh {
    interp_high_half_setting().0
}

#[derive(Default, Clone, Copy)]
struct Counts {
    p2_f16: u64,
    dst_high: u64,
    clamp: u64,
    omod: u64,
    attr_high: u64,
    programs: u64,
    programs_high: u64,
}

struct Tally {
    by_stage: BTreeMap<HwStage, Counts>,
    seen: HashSet<u64>,
}

static TALLY: Mutex<Option<Tally>> = Mutex::new(None);

/// Scans program `p` (hash `hash`, of `stage`) once when `report` mode is active.
pub(super) fn scan(digest: u64, stage: HwStage, program: &Program) {
    if interp_high_half() != InterpHigh::Report {
        return;
    }
    let mut tally = TALLY.lock().unwrap_or_else(|error| error.into_inner());
    let or_insert_with = tally.get_or_insert_with(|| Tally {
        by_stage: BTreeMap::new(),
        seen: HashSet::default(),
    });
    if !or_insert_with.seen.insert(digest) {
        return;
    }
    let mut counts = Counts {
        programs: 1,
        ..Counts::default()
    };
    for instruction in program.blocks.iter().flat_map(|block| &block.insts) {
        if instruction.name() != "v_interp_p2_f16" {
            continue;
        }
        let Fields::Valu(v) = &instruction.fields else {
            continue;
        };
        counts.p2_f16 += 1;
        counts.dst_high += u64::from(v.opsel >> 3 & 1 != 0);
        counts.clamp += u64::from(v.clamp);
        counts.omod += u64::from(v.omod != 0);
        counts.attr_high += u64::from(matches!(
            v.src.first(),
            Some(crate::gfx10::Operand::Attr { high: true, .. })
        ));
    }
    counts.programs_high = u64::from(counts.dst_high > 0);
    let or_default_result = or_insert_with.by_stage.entry(stage).or_default();
    or_default_result.p2_f16 += counts.p2_f16;
    or_default_result.dst_high += counts.dst_high;
    or_default_result.clamp += counts.clamp;
    or_default_result.omod += counts.omod;
    or_default_result.attr_high += counts.attr_high;
    or_default_result.programs += counts.programs;
    or_default_result.programs_high += counts.programs_high;
}

pub fn summary() -> Option<String> {
    let chosen_mode = interp_high_half();
    if chosen_mode != InterpHigh::Report {
        return None;
    }
    let tally = TALLY.lock().unwrap_or_else(|error| error.into_inner());
    let stages: Vec<String> = tally
        .as_ref()
        .map(|this_tally| {
            this_tally.by_stage
                .iter()
                .map(|(stage, c)| {
                    format!(
                        "{stage:?}: programs {} (with a high-half write {}), v_interp_p2_f16 {}: op_sel[3] high half {}, \
                         clamp {}, omod {}, attribute high half read {}",
                        c.programs, c.programs_high, c.p2_f16, c.dst_high, c.clamp, c.omod, c.attr_high
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    Some(format!(
        "interp high half (VELO_INTERP_HIGH_HALF={}): {}",
        chosen_mode.name(),
        if stages.is_empty() {
            "none yet".to_owned()
        } else {
            stages.join("; ")
        }
    ))
}

#[cfg(test)]
mod tests {
    use super::{InterpHigh, parse};

    #[test]
    fn the_switch_defaults_live_and_parses_overrides() {
        assert_eq!(parse(None).0, InterpHigh::Live);
        assert_eq!(parse(Some("0")).0, InterpHigh::Off);
        assert_eq!(parse(Some("off")).0, InterpHigh::Off);
        assert_eq!(parse(Some(" Report ")).0, InterpHigh::Report);
        assert_eq!(parse(Some("1")).0, InterpHigh::Live);
        let (chosen_mode, unknown) = parse(Some("yes"));
        assert_eq!(chosen_mode, InterpHigh::Live);
        assert_eq!(unknown.as_deref(), Some("yes"));
    }
}
