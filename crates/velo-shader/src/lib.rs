//! Xbox Series shaders to host shaders.
//!
//! An Xbox Series shader is a standard DXBC container ([`dxbc`]). Its `DXIL`
//! part ([`dxil`]) may carry Xbox additions around the LLVM bitcode: an
//! `XDAT` table before it indexing blobs after it, among them `xbop`
//! (compiler options) and the zlib-compressed GFX10 code. The bitcode may use
//! console-only intrinsics, so the GFX10 code is translated in general.

pub mod bvh;
pub mod det;
pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod gfx10;
pub mod io;
pub mod ir;
pub mod native;
pub mod resource;
pub mod spill;
pub mod structure;
mod tile_alloc;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, native_programs,
};
use std::thread::LocalKey;

// Adapted from hodenbaer's #1505 (bbc4959765855a2c1938f800e5d4c37eae6aa3af).
/// Pipeline workers catch translation panics and reuse the thread. Restore
/// each temporary mode on unwind too, before another shader can inherit it.
pub(crate) fn with_translation_setting<T: Copy + 'static, R>(
    lookup_key: &'static LocalKey<std::cell::Cell<T>>,
    value: T,
    callback: impl FnOnce() -> R,
) -> R {
    struct Restore<'a, T: Copy>(&'a std::cell::Cell<T>, T);
    impl<T: Copy> Drop for Restore<'_, T> {
        fn drop(&mut self) {
            self.0.set(self.1);
        }
    }

    lookup_key.with(|cell| {
        let _restore = Restore(cell, cell.replace(value));
        callback()
    })
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    /// Valid code the translator cannot handle yet: an opcode name or a construct.
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}

include!(concat!(env!("OUT_DIR"), "/translator_digest.rs"));

/// The translator's own sources under `src/`, normalized into [`TRANSLATOR_DIGEST`]: what a
/// translation kept on disk is keyed by (`velo-gpu` `shader_cache`).
pub fn sources() -> &'static [&'static str] {
    SOURCE_LIST
}

/// Sources reached only by programs a gate in [`emit::rules_for`] admits: each one's
/// [`SCOPED_DIGESTS`] entry keys only those programs.
pub fn scoped_sources() -> &'static [&'static str] {
    SCOPED_SOURCE_LIST
}

/// The rules by hash tables, keyed by their values per program ([`emit::rules_for`]).
pub fn data_sources() -> &'static [&'static str] {
    DATA_SOURCE_LIST
}

/// Test-only and host-only sources that no translation runs.
pub fn aux_sources() -> &'static [&'static str] {
    AUX_SOURCE_LIST
}

/// The switches the translation of a shader reads (`VELO_...`): part of
/// what a kept translation was made with.
pub const SWITCHES: &[&str] = &[
    "VELO_ABI_WIDE_LOADS",
    "VELO_BLACKWELL_REG_OPT",
    "VELO_BLACKWELL_REG_TABLE",
    "VELO_BOUNDED_LOOPS",
    "VELO_E3_DEMAND_SINK",
    "VELO_E3_FMAD_CONTRACT",
    "VELO_E3_LOAD_VEC_WIDE",
    "VELO_E3_MESH_FOLD_DYN",
    "VELO_E3_NATIVE_F16_EXT",
    "VELO_E3_UNIFORM_VIEWID",
    "VELO_EXEC_CLEANUP",
    "VELO_W32_PRESSURE_HOIST",
    "VELO_LEGACY_MUL_ZERO_SIGN",
    "VELO_W32_PRESSURE_V2",
    "VELO_NV_UNIFORM_SIZE_VIEW",
    "VELO_F16_SSA",
    "VELO_FLM_FMAD",
    "VELO_W32_CBV_REMAT",
    "VELO_LANE_GUARD_DEMAND",
    "VELO_W4_BYTE_LOOP",
    "VELO_W4_EARLY_COUNTS",
    "VELO_MESH_GUARD_MERGE",
    "VELO_W4_TABLE_SPAN",
    "VELO_W4_CLIFF",
    "VELO_CS_PROMO_CAP",
    "VELO_CS_SPACE4_MIN_INSTS",
    "VELO_GFX_ULDC_PS_S2_CAP",
    "VELO_GFX_ULDC_S3",
    "VELO_PS_SPACE4",
    "VELO_PS_SPACE4_MAX_INPUTS",
    "VELO_STATIC_VIEW_PROMO",
    "VELO_CS_CANON_ROOT",
    "VELO_CS_S23_SINGLE_BANK",
    "VELO_CS_SINGLE_ROOT",
    "VELO_FLAT_TABLE_ULDC",
    "VELO_GFX_STATIC_SAMPLER_ROOT",
    "VELO_HOST_NATIVE_16BIT",
    "VELO_PROMO_CBV_ULDC",
    "VELO_PROMO_WINDOW",
    "VELO_QUAD_BRANCHES",
    "VELO_ULDC_COMPUTE_ONLY",
    "VELO_BVH_FENCES",
    "VELO_COHERENT_VIEWS",
    "VELO_F1_FAST_SCAN",
    "VELO_F16_NATIVE",
    "VELO_FAST_FP",
    "VELO_FIXED_LDS_STORES",
    "VELO_FLM3",
    "VELO_FLM3_FAST",
    "VELO_FOLD_PHI_FORWARDERS",
    "VELO_FORWARD_RAW_LANES",
    "VELO_GFX_REG_OPT",
    "VELO_HAIR_SHADOWS",
    "VELO_HEAP_FIRST_LANE",
    "VELO_HOST_FLOAT",
    "VELO_INTERP_HIGH_HALF",
    "VELO_LICM_CBUF",
    "VELO_LIGHTING_GATES",
    "VELO_LOOP_LIGHTING_GATES",
    "VELO_LOOP_REPORT",
    "VELO_MATERIAL_READS",
    "VELO_MESH_EDGE_FLAGS",
    "VELO_MESH_EXACT",
    "VELO_NATIVE_F16",
    "VELO_NEXTGEN_CODEGEN",
    "VELO_NO_LIVE_QUADS",
    "VELO_OPT_ACTIVE",
    "VELO_OPT_BISECT",
    "VELO_PIXEL_WAVE_SKIP",
    "VELO_RR_RT_BLEND",
    "VELO_RT_NVAPI_NATIVE",
    "VELO_RT_SKIP_PROCEDURAL",
    "VELO_SHADER_D2",
    "VELO_SHADER_DENSE_USER_DATA",
    "VELO_SHADER_LOOP_LIMIT",
    "VELO_SHADER_OPT",
    "VELO_SHADER_SINK_LCA",
    "VELO_SHADER_TUNE_JSON",
    "VELO_SINK_CERTAIN_LOADS",
    "VELO_SITES_LOCAL",
    "VELO_SITES_LOCAL_ONLY",
    "VELO_SM120_PICKS",
    "VELO_SOFTWARE_RT",
    "VELO_SUN_LEAF_ALPHA",
    "VELO_SUN_LEAF_LOD_SCALE",
    "VELO_SUN_LEAF_MIP0",
    "VELO_SUN_RR",
    "VELO_TILED_SHADOWS",
    "VELO_TILED_SHADOWS_OPEN",
    "VELO_TILE_ALLOC_PATCH",
    "VELO_TILE_BALANCE_CLAMP",
    "VELO_UNREAD_QUERY_STATE_DROP",
    "VELO_USE_RECOMPUTE",
    "VELO_191ECAED_WAVE32",
    "VELO_WAVEC_BARRIERS",
    "VELO_WAVEC_OPT",
    "VELO_WAVE_FAST_SKIP",
    "VELO_WAVE_SCALAR_TESTS",
    "VELO_WIDE_JOINS_ANY_GROUP",
    "VELO_WRITE_ONLY_LDS_STRIP",
];

const TYPED_SWITCHES: &[&str] = &[
    "VELO_BVH_FENCES",
    "VELO_COHERENT_VIEWS",
    "VELO_CS_PROMO_CAP",
    "VELO_F1_FAST_SCAN",
    "VELO_FIXED_LDS_STORES",
    "VELO_HAIR_SHADOWS",
    "VELO_HEAP_FIRST_LANE",
    "VELO_HOST_FLOAT",
    "VELO_NO_LIVE_QUADS",
    "VELO_RR_RT_BLEND",
    "VELO_RT_NVAPI_NATIVE",
    "VELO_RT_SKIP_PROCEDURAL",
    "VELO_SHADER_DENSE_USER_DATA",
    "VELO_SHADER_LOOP_LIMIT",
    "VELO_SHADER_OPT",
    "VELO_SHADER_TUNE_JSON",
    "VELO_SITES_LOCAL",
    "VELO_SITES_LOCAL_ONLY",
    "VELO_SOFTWARE_RT",
    "VELO_SUN_LEAF_ALPHA",
    "VELO_SUN_LEAF_LOD_SCALE",
    "VELO_SUN_LEAF_MIP0",
    "VELO_SUN_RR",
    "VELO_TILED_SHADOWS_OPEN",
    "VELO_UNREAD_QUERY_STATE_DROP",
    "VELO_WAVE_SCALAR_TESTS",
    "VELO_WIDE_JOINS_ANY_GROUP",
    "VELO_WRITE_ONLY_LDS_STRIP",
];

fn parse_bool_token(contents: &str) -> Option<bool> {
    match contents.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn parse_env_or_opt_effective(
    contents: &str,
    opt_active: &str,
    opt_name: &str,
    default: bool,
) -> Option<Vec<u8>> {
    let opt_value = emit::parse_opt_active_flag_default(opt_active, opt_name, default);
    let effective = parse_bool_token(contents).unwrap_or(opt_value);
    (effective != opt_value).then(|| {
        if effective {
            b"1".to_vec()
        } else {
            b"0".to_vec()
        }
    })
}

fn normalize_switch_value(
    name: &str,
    raw_os: std::ffi::OsString,
    opt_active: &str,
) -> Option<Vec<u8>> {
    let raw_value = match raw_os.into_string() {
        Ok(string) => string,
        // Non-UTF-8 values cannot match ASCII tokens; preserve raw bytes conservatively.
        Err(initial) => return Some(initial.into_encoded_bytes()),
    };
    let trimmed = raw_value.trim();
    match name {
        // Default-ON switches accepting `0|off|false|no` (case-sensitive trim in readers).
        "VELO_BOUNDED_LOOPS"
        | "VELO_F16_NATIVE"
        | "VELO_NATIVE_F16"
        | "VELO_SHADER_D2"
        | "VELO_SHADER_SINK_LCA" => {
            matches!(trimmed, "0" | "off" | "false" | "no").then(|| b"0".to_vec())
        }
        // Default-ON switches with case-insensitive `parse_bool_env` / `static_sampler_root_from`.
        "VELO_CS_S23_SINGLE_BANK" | "VELO_CS_SINGLE_ROOT" | "VELO_GFX_STATIC_SAMPLER_ROOT" => {
            matches!(
                trimmed.to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
            .then(|| b"0".to_vec())
        }
        // Default-OFF switch using `parse_bool_env(..., false)`.
        "VELO_CS_CANON_ROOT" | "VELO_QUAD_BRANCHES" => matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
        .then(|| b"1".to_vec()),
        // Default-ON switches disabled only by exact `"0"`.
        "VELO_TILE_ALLOC_PATCH" | "VELO_TILE_BALANCE_CLAMP" => {
            (raw_value == "0").then(|| b"0".to_vec())
        }
        // `VELO_FLM3` defaults to `!W14-FINITE-LEGACY-MUL` (ON when `VELO_OPT_ACTIVE` leaves it off).
        "VELO_FLM3" => {
            if trimmed.is_empty() {
                return None;
            }
            let default_on =
                !emit::parse_opt_active_flag_default(opt_active, "W14-FINITE-LEGACY-MUL", false);
            let enabled = !matches!(
                trimmed.to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            );
            (enabled != default_on).then(|| {
                if enabled {
                    b"1".to_vec()
                } else {
                    b"0".to_vec()
                }
            })
        }
        // `VELO_E3_DEMAND_SINK` is default OFF, but explicit `0|off|false|no` ALSO suppresses
        // `STATIC_TUNE_TABLE` and `w4_cliff`, so `0` must stay distinct from unset.
        "VELO_E3_DEMAND_SINK" => match parse_bool_token(trimmed) {
            Some(true) => Some(b"1".to_vec()),
            Some(false) => Some(b"0".to_vec()),
            None => None,
        },
        // `parse_env_or_opt_flag` switches (default ON).
        "VELO_E3_FMAD_CONTRACT" => {
            parse_env_or_opt_effective(&raw_value, opt_active, "E3-FMAD-CONTRACT", true)
        }
        "VELO_E3_MESH_FOLD_DYN" => {
            parse_env_or_opt_effective(&raw_value, opt_active, "E3-MESH-FOLD-DYN", true)
        }
        "VELO_E3_NATIVE_F16_EXT" => {
            parse_env_or_opt_effective(&raw_value, opt_active, "E3-NATIVE-F16-EXT", true)
        }
        "VELO_W32_PRESSURE_HOIST" => {
            parse_env_or_opt_effective(&raw_value, opt_active, "W32-PRESSURE-HOIST", true)
        }
        "VELO_W32_PRESSURE_V2" => {
            parse_env_or_opt_effective(&raw_value, opt_active, "W32-PRESSURE-V2", true)
        }
        "VELO_GFX_ULDC_S3" => {
            parse_env_or_opt_effective(&raw_value, opt_active, "E3-GFX-ULDC-S3", true)
        }
        // `parse_env_or_opt_flag` switches (default OFF).
        "VELO_E3_LOAD_VEC_WIDE" => {
            parse_env_or_opt_effective(&raw_value, opt_active, "E3-LOAD-VEC-WIDE", false)
        }
        "VELO_E3_UNIFORM_VIEWID" => {
            parse_env_or_opt_effective(&raw_value, opt_active, "E3-UNIFORM-VIEWID", false)
        }
        "VELO_LEGACY_MUL_ZERO_SIGN" => {
            parse_env_or_opt_effective(&raw_value, opt_active, "LEGACY-MUL-ZERO-SIGN", false)
        }
        "VELO_NV_UNIFORM_SIZE_VIEW" => {
            parse_env_or_opt_effective(&raw_value, opt_active, "NV-UNIFORM-SIZE-VIEW", false)
        }
        "VELO_F16_SSA" => parse_env_or_opt_effective(&raw_value, opt_active, "F16-SSA", false),
        "VELO_FLM_FMAD" => parse_env_or_opt_effective(&raw_value, opt_active, "FLM-FMAD", false),
        "VELO_W32_CBV_REMAT" => {
            parse_env_or_opt_effective(&raw_value, opt_active, "W32-CBV-REMAT", false)
        }
        // `w4_switch!` switches: default OFF, enabled only by exact `1|on|true`.
        "VELO_W4_BYTE_LOOP"
        | "VELO_W4_EARLY_COUNTS"
        | "VELO_MESH_GUARD_MERGE"
        | "VELO_W4_TABLE_SPAN"
        | "VELO_W4_CLIFF" => matches!(trimmed, "1" | "on" | "true").then(|| b"1".to_vec()),
        // `VELO_MESH_EDGE_FLAGS`: default OFF, enabled only by exact `"1"`.
        "VELO_MESH_EDGE_FLAGS" => (raw_value == "1").then(|| b"1".to_vec()),
        // `VELO_LOOP_REPORT`: default OFF, `"0"` is equivalent to unset.
        "VELO_LOOP_REPORT" => (raw_value != "0").then(|| b"1".to_vec()),
        // `VELO_LICM_CBUF`: `u32`, default `1`.
        "VELO_LICM_CBUF" => {
            let level = trimmed.parse::<u32>().unwrap_or(1);
            (level != 1).then(|| level.to_string().into_bytes())
        }
        "VELO_GFX_ULDC_PS_S2_CAP" => trimmed
            .parse::<u8>()
            .ok()
            .map(|limit| limit.min(4).to_string().into_bytes()),
        // `VELO_INTERP_HIGH_HALF`: default `Live` (`""|"1"|"on"` or unknown), `"0"|"off"` -> Off, `"report"` -> Report.
        "VELO_INTERP_HIGH_HALF" => match trimmed.to_ascii_lowercase().as_str() {
            "0" | "off" => Some(b"0".to_vec()),
            "report" => Some(b"report".to_vec()),
            _ => None,
        },
        // `VELO_MESH_EXACT`: default `Live` (`""|"1"|"on"`), `"report"`, `"verify"`, else Off.
        "VELO_MESH_EXACT" => match trimmed.to_ascii_lowercase().as_str() {
            "" | "1" | "on" => None,
            "report" => Some(b"report".to_vec()),
            "verify" => Some(b"verify".to_vec()),
            _ => Some(b"0".to_vec()),
        },
        // `VELO_BLACKWELL_REG_OPT`: default OFF (`""|"0"|"off"|"false"|"no"|"stock"`), `"auto"|"1"|"on"|"true"|"yes"` -> `"auto"`.
        "VELO_BLACKWELL_REG_OPT" => match trimmed.to_ascii_lowercase().as_str() {
            "" | "0" | "off" | "false" | "no" | "stock" => None,
            "auto" | "1" | "on" | "true" | "yes" => Some(b"auto".to_vec()),
            ascii_lowercase => Some(ascii_lowercase.as_bytes().to_vec()),
        },
        // Non-boolean / token / path switches keep their raw value.
        _ => Some(raw_value.into_bytes()),
    }
}

/// The set [`SWITCHES`] a kept translation is keyed by, normalized by each reader's
/// effective behavior so setting a boolean/default switch to its own default (`1`/`on`/`true`
/// for default-ON, `0`/`off`/`false` for default-OFF) produces the exact same key as unset.
pub fn switch_values(
    variable: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<(&'static str, Vec<u8>)> {
    let opt_active = variable("VELO_OPT_ACTIVE")
        .and_then(|this_value| this_value.into_string().ok())
        .unwrap_or_default();
    SWITCHES
        .iter()
        .filter(|name| !TYPED_SWITCHES.contains(name))
        .filter_map(|&name| {
            let value = variable(name)?;
            let normalized = normalize_switch_value(name, value, &opt_active)?;
            Some((name, normalized))
        })
        .collect()
}

#[cfg(test)]
mod switch_tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::ffi::OsString;

    fn values(set: &[(&str, &str)]) -> Vec<(&'static str, Vec<u8>)> {
        let environment: BTreeMap<String, OsString> = set
            .iter()
            .map(|(k, v)| ((*k).to_owned(), OsString::from(v)))
            .collect();
        switch_values(|name| environment.get(name).cloned())
    }

    #[test]
    fn typed_switches_are_switches() {
        for name in TYPED_SWITCHES {
            assert!(SWITCHES.contains(name), "{name}");
        }
    }

    #[test]
    fn unset_and_default_typed_switches_key_alike_and_raw_ones_key_by_value() {
        assert!(values(&[]).is_empty());
        for name in TYPED_SWITCHES {
            assert!(values(&[(name, "1")]).is_empty(), "{name}");
        }
        // Default-ON switches set to their default (`1`/`on`/`true`/`yes`) key identically to unset.
        for default_on in [
            "VELO_FLM3",
            "VELO_CS_S23_SINGLE_BANK",
            "VELO_CS_SINGLE_ROOT",
            "VELO_SHADER_D2",
            "VELO_W32_PRESSURE_HOIST",
            "VELO_SHADER_SINK_LCA",
        ] {
            for spelling in ["1", "on", "true", "yes"] {
                assert!(
                    values(&[(default_on, spelling)]).is_empty(),
                    "{default_on}={spelling} must normalize to unset"
                );
            }
            assert_eq!(
                values(&[(default_on, "0")]),
                [(default_on, b"0".to_vec())],
                "{default_on}=0 must produce canonical off key"
            );
            assert_eq!(
                values(&[(default_on, "off")]),
                values(&[(default_on, "0")]),
                "{default_on}=off must match =0"
            );
        }
        assert!(values(&[("VELO_FLM3", "")]).is_empty());
        assert_eq!(values(&[("VELO_NOT_A_SWITCH", "1")]), values(&[]));
        for dense in ["0", "1", "off"] {
            assert!(
                values(&[("VELO_SHADER_DENSE_USER_DATA", dense)]).is_empty(),
                "{dense}"
            );
        }
        // Only non-default values appear in switch_values.
        let both = values(&[("VELO_SHADER_SINK_LCA", "0"), ("VELO_CS_SINGLE_ROOT", "1")]);
        assert_eq!(both, [("VELO_SHADER_SINK_LCA", b"0".to_vec())]);
        let both_off = values(&[("VELO_SHADER_SINK_LCA", "0"), ("VELO_CS_SINGLE_ROOT", "0")]);
        assert_eq!(
            both_off,
            [
                ("VELO_CS_SINGLE_ROOT", b"0".to_vec()),
                ("VELO_SHADER_SINK_LCA", b"0".to_vec())
            ]
        );
    }

    #[test]
    fn host_dependent_ps_space2_cap_keys_every_explicit_cap_apart_from_unset() {
        let name = "VELO_GFX_ULDC_PS_S2_CAP";
        for (raw_value, lookup_key) in [("0", "0"), ("4", "4"), (" 2 ", "2"), ("9", "4")] {
            assert_eq!(
                values(&[(name, raw_value)]),
                [(name, lookup_key.as_bytes().to_vec())],
                "{name}={raw_value:?}"
            );
        }
        assert!(values(&[(name, "")]).is_empty());
        assert!(values(&[(name, "auto")]).is_empty());
    }
}

#[cfg(test)]
mod translation_setting_tests {
    use std::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    thread_local! {
        static TEST_SETTING: Cell<u32> = const { Cell::new(7) };
    }

    #[test]
    fn with_translation_setting_restores_on_return_and_unwind() {
        assert_eq!(TEST_SETTING.get(), 7);
        let output = crate::with_translation_setting(&TEST_SETTING, 42, || {
            assert_eq!(TEST_SETTING.get(), 42);
            let nested = catch_unwind(AssertUnwindSafe(|| {
                crate::with_translation_setting(&TEST_SETTING, 99, || {
                    assert_eq!(TEST_SETTING.get(), 99);
                    panic!("unwind inside nested setting");
                });
            }));
            assert!(nested.is_err());
            assert_eq!(TEST_SETTING.get(), 42);
            123
        });
        assert_eq!(output, 123);
        assert_eq!(TEST_SETTING.get(), 7);
    }

    #[test]
    fn ir_translation_settings_restore_on_unwind() {
        assert!(!crate::ir::stall_guard_off());
        assert!(!crate::ir::gone_on());
        assert!(!crate::ir::loops_open());

        let catch_unwind_result = catch_unwind(AssertUnwindSafe(|| {
            crate::ir::without_stall_guard(|| {
                assert!(crate::ir::stall_guard_off());
                crate::ir::note_still_wide();
                panic!("stall guard unwind");
            })
        }));
        assert!(catch_unwind_result.is_err());
        assert!(!crate::ir::stall_guard_off());
        let (_, wide_after) = crate::ir::without_stall_guard(|| ());
        assert!(!wide_after);

        let catch_unwind_result = catch_unwind(AssertUnwindSafe(|| {
            crate::ir::with_gone(true, || {
                assert!(crate::ir::gone_on());
                panic!("gone unwind");
            })
        }));
        assert!(catch_unwind_result.is_err());
        assert!(!crate::ir::gone_on());

        let catch_unwind_result = catch_unwind(AssertUnwindSafe(|| {
            crate::ir::with_loops_open(true, || {
                assert!(crate::ir::loops_open());
                panic!("loops_open unwind");
            })
        }));
        assert!(catch_unwind_result.is_err());
        assert!(!crate::ir::loops_open());
    }
}
