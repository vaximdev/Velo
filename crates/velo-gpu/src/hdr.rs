//! HDR10 presentation (`VELO_HDR=1`): queries the host display's HDR luminance
//! via `IDXGIOutput6::GetDesc1` for `XDisplayTryEnableHdrMode` and configures
//! the swap chain color space (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
//!
//! HDR10 / ST 2084 display helpers and PQ transfer tests (GPL-3.0-or-later).

use std::env;
use std::mem;
use std::ptr;
use std::slice;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use velo_shader::emit::hdr_join;

use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
    DXGI_FORMAT, DXGI_FORMAT_R10G10B10A2_UNORM,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_HDR_METADATA_HDR10, DXGI_HDR_METADATA_TYPE_HDR10, DXGI_OUTPUT_DESC1,
    IDXGIFactory1, IDXGIOutput6, IDXGISwapChain3, IDXGISwapChain4,
};
use windows::core::Interface;

static HDR_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct Settings {
    output: bool,
    tonemap: bool,
    join: bool,
    vignette_off: bool,
    vignette_hook: bool,
}

fn settings() -> &'static Settings {
    static SETTINGS: OnceLock<Settings> = OnceLock::new();
    SETTINGS.get_or_init(|| {
        let get = |name| env::var(name).ok();
        let settings = settings_from(
            get("VELO_HDR").as_deref(),
            get("VELO_HDR_TONEMAP").as_deref(),
            get("VELO_HDR_JOIN").as_deref(),
            get("VELO_VIGNETTE").as_deref(),
            get("VELO_NO_VIGNETTE").as_deref(),
            get("VELO_HDR_VIGNETTE").as_deref(),
        );
        let vignette_hook = vignette_hook(
            settings.vignette_off,
            get("VELO_VIGNETTE_RUNTIME").as_deref(),
        );
        hdr_join::set(settings.join, vignette_hook);
        Settings {
            vignette_hook,
            ..settings
        }
    })
}

fn vignette_hook(vignette_off: bool, runtime: Option<&str>) -> bool {
    vignette_off || runtime.is_none() || runtime.and_then(parse_bool_flag) == Some(true)
}

fn vignette_switchable(settings: &Settings) -> bool {
    settings.join || settings.vignette_hook
}

fn parse_bool_flag(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn settings_from(
    header: Option<&str>,
    tonemap: Option<&str>,
    join: Option<&str>,
    vignette: Option<&str>,
    no_vignette: Option<&str>,
    header_vignette: Option<&str>,
) -> Settings {
    let output = header.is_some_and(asked_on);
    let tonemap = output
        && !tonemap.is_some_and(|this_tonemap| this_tonemap.trim().eq_ignore_ascii_case("off"));
    let join = tonemap && !join.is_some_and(|this_join| this_join.trim() == "0");
    let vignette_off = match vignette.and_then(parse_bool_flag) {
        Some(false) => true,
        Some(true) => false,
        None => {
            no_vignette.and_then(parse_bool_flag) == Some(true)
                || header_vignette.and_then(|this_header_vignette| {
                    this_header_vignette.trim().parse::<f32>().ok()
                }) == Some(0.0)
        }
    };
    Settings {
        output,
        tonemap,
        join,
        vignette_off,
        vignette_hook: vignette_off,
    }
}

/// Whether HDR10 output was opted in via the launch settings.
pub fn hdr_enabled() -> bool {
    settings().output
}

pub(crate) fn tonemap_enabled() -> bool {
    settings().tonemap
}

pub(crate) fn vignette_off() -> bool {
    settings().vignette_off
}

pub(crate) fn vignette_switchable_at_runtime() -> bool {
    vignette_switchable(settings())
}

/// Whether a `VELO_HDR` value asks for HDR10: `1`, the spaces around it
/// left out (a cmd line's `set VELO_HDR=1 && ...` leaves `1 `, which kept
/// HDR off with nothing said), as `VELO_HDR_PAPER_WHITE` is read.
fn asked_on(value: &str) -> bool {
    value.trim() == "1"
}

/// Whether the swap chain is currently presenting in HDR10 (PQ / BT.2020).
pub fn hdr_active() -> bool {
    HDR_ACTIVE.load(Ordering::Relaxed)
}

/// SDR UI paper white brightness in nits on an HDR10 output (`VELO_HDR_PAPER_WHITE`, 40..=1000, default 150;
/// changed at any time by [`set_paper_white`], the HDR Calibration screen).
pub fn paper_white() -> f32 {
    let set = PAPER_WHITE_SET.load(Ordering::Relaxed);
    if set != 0 {
        return f32::from_bits(set);
    }
    static NITS: OnceLock<f32> = OnceLock::new();
    *NITS.get_or_init(|| {
        env::var("VELO_HDR_PAPER_WHITE")
            .ok()
            .and_then(|value| value.trim().parse::<f32>().ok())
            .filter(|item| item.is_finite())
            .unwrap_or(150.0)
            .clamp(40.0, 1000.0)
    })
}

static PAPER_WHITE_SET: AtomicU32 = AtomicU32::new(0);

/// The HUD's paper white from now on (40 to 1000 nits), the next frame's.
pub fn set_paper_white(nits: f32) {
    if nits.is_finite() {
        PAPER_WHITE_SET.store(nits.clamp(40.0, 1000.0).to_bits(), Ordering::Relaxed);
    }
}

/// Sentinel for `PEAK_NITS_SET` when the user explicitly clears peak nits back to auto/EDID.
const PEAK_NITS_AUTO: u32 = u32::MAX;
static PEAK_NITS_SET: AtomicU32 = AtomicU32::new(0);

/// Updates the HDR display peak luminance override reported by [`display_info`]
/// (e.g. when `settings.ini` `hdr_peak_nits` or F10 peak slider runs at startup/runtime).
/// `Some(n)` with `n > 0` sets an explicit peak in `100..=10000` nits; `Some(0.0)` switches
/// to auto (EDID / `VELO_HDR_MAX_NITS`); `None` reverts to launch environment variables.
pub fn set_peak_nits(nits: Option<f32>) {
    store_peak(&PEAK_NITS_SET, &METADATA_GENERATION, peak_raw(nits));
}

fn peak_raw(nits: Option<f32>) -> u32 {
    match nits {
        Some(this_nits) if this_nits.is_finite() && this_nits > 0.0 => {
            this_nits.clamp(100.0, 10_000.0).to_bits()
        }
        Some(this_nits) if this_nits == 0.0 => PEAK_NITS_AUTO,
        _ => 0,
    }
}

static METADATA_GENERATION: AtomicU64 = AtomicU64::new(0);
static METADATA_APPLIED: AtomicU64 = AtomicU64::new(0);

fn store_peak(peak: &AtomicU32, generation: &AtomicU64, raw_value: u32) {
    if peak.swap(raw_value, Ordering::Relaxed) != raw_value {
        generation.fetch_add(1, Ordering::Relaxed);
    }
}

fn pending_metadata(generation: &AtomicU64, applied: &AtomicU64) -> Option<u64> {
    let current_time = generation.load(Ordering::Relaxed);
    (applied.load(Ordering::Relaxed) != current_time).then_some(current_time)
}

pub(crate) fn refresh_metadata_if_needed(swap_chain: &IDXGISwapChain3) {
    let Some(generation) = pending_metadata(&METADATA_GENERATION, &METADATA_APPLIED) else {
        return;
    };
    if hdr_active() && set_metadata(swap_chain) {
        tracing::info!(
            peak_nits = display_info().map(|[_, max, _]| max),
            "swap chain: HDR10 metadata sent again for the changed peak"
        );
    }
    METADATA_APPLIED.store(generation, Ordering::Relaxed);
}

fn set_metadata(swap_chain: &IDXGISwapChain3) -> bool {
    let (Some(details), Ok(sc4)) = (display_info(), swap_chain.cast::<IDXGISwapChain4>()) else {
        return false;
    };
    let metadata_result = metadata(details);
    // SAFETY: our live swap chain; the struct's own bytes (plain integers).
    let set = unsafe {
        let raw_bytes = slice::from_raw_parts(
            ptr::from_ref(&metadata_result).cast::<u8>(),
            mem::size_of_val(&metadata_result),
        );
        sc4.SetHDRMetaData(DXGI_HDR_METADATA_TYPE_HDR10, Some(raw_bytes))
    };
    if let Err(e) = &set {
        tracing::debug!(error = %e, "swap chain: HDR10 metadata not set");
    }
    set.is_ok()
}

fn parse_peak_env(value: Option<&str>) -> Option<f32> {
    value
        .and_then(|this_value| this_value.trim().parse::<f32>().ok())
        .filter(|item| item.is_finite() && *item > 0.0)
        .map(|item| item.clamp(100.0, 10_000.0))
}

fn resolve_peak_override(
    runtime_raw: u32,
    peak_nits_environment: Option<f32>,
    maximum_nits_environment: Option<f32>,
) -> Option<f32> {
    if runtime_raw == PEAK_NITS_AUTO {
        return maximum_nits_environment;
    }
    if runtime_raw != 0 {
        return Some(f32::from_bits(runtime_raw));
    }
    peak_nits_environment.or(maximum_nits_environment)
}

fn apply_peak_override(raw_value: [f32; 3], override_maximum: Option<f32>) -> [f32; 3] {
    let [minimum, mut maximum, mut maximum_full] = raw_value;
    if let Some(this_override_maximum) = override_maximum {
        maximum = this_override_maximum;
        maximum_full = maximum_full.min(this_override_maximum);
    }
    [minimum, maximum, maximum_full]
}

/// SMPTE ST 2084's constants, written as the standard writes them.
const PQ_M1: f64 = 2610.0 / 16384.0;
const PQ_M2: f64 = 2523.0 / 4096.0 * 128.0;
const PQ_C1: f64 = 3424.0 / 4096.0;
const PQ_C2: f64 = 2413.0 / 4096.0 * 32.0;
const PQ_C3: f64 = 2392.0 / 4096.0 * 32.0;

/// Linear BT.709 to linear BT.2020 (rows applied to a column r, g, b); the
/// planes shader carries the same seven digits.
const P709_TO_P2020: [[f64; 3]; 3] = [
    [0.6274039, 0.3292830, 0.0433131],
    [0.0690973, 0.9195404, 0.0113623],
    [0.0163914, 0.0880133, 0.8955953],
];

/// SMPTE ST 2084 inverse EOTF: nits (0 to 10000) to the 0 to 1 PQ signal.
pub(crate) fn pq_encode(nits: f64) -> f64 {
    let y = if nits.is_finite() {
        nits.clamp(0.0, 10000.0) / 10000.0
    } else {
        0.0
    };
    let powf_result = y.powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * powf_result) / (1.0 + PQ_C3 * powf_result)).powf(PQ_M2)
}

/// An SDR colour (8-bit, gamma 2.2, BT.709) as an R10G10B10A2 word on an
/// HDR10 output: BT.2020 in PQ, its white at `white` nits. Our F10/F3
/// panels written as plain 10-bit codes showed white at 10,000 nits.
pub(crate) fn pq_word([r, g, b]: [u8; 3], white: f32) -> u32 {
    let lin = [r, g, b].map(|item| (f64::from(item) / 255.0).powf(2.2));
    let code = |table_row: &[f64; 3]| {
        let l = table_row[0] * lin[0] + table_row[1] * lin[1] + table_row[2] * lin[2];
        (pq_encode(l * f64::from(white)) * 1023.0).round() as u32
    };
    let [cr, cg, cb] = P709_TO_P2020.each_ref().map(code);
    cr | cg << 10 | cb << 20 | 3 << 30
}

/// The display to go by: the first output (of any card) in HDR, else the
/// first. Only card 0's first output was asked, so a second monitor in HDR,
/// or a monitor on the CPU's graphics, left HDR off.
fn output_desc() -> Option<DXGI_OUTPUT_DESC1> {
    let mut everything = Vec::new();
    // SAFETY: DXGI calls on interfaces we own.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        for index in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(index) else {
                break;
            };
            for this_index in 0.. {
                let Ok(output) = adapter.EnumOutputs(this_index) else {
                    break;
                };
                everything.extend(
                    output
                        .cast::<IDXGIOutput6>()
                        .ok()
                        .and_then(|o6| o6.GetDesc1().ok()),
                );
            }
        }
    }
    let picked = pick_output(&everything, |d| {
        d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
    })?;
    Some(everything[picked])
}

/// Which of the displays to go by: the first in HDR, else the first.
fn pick_output<T>(everything: &[T], header: impl Fn(&T) -> bool) -> Option<usize> {
    everything
        .iter()
        .position(header)
        .or((!everything.is_empty()).then_some(0))
}

/// HDR10 static metadata for the swap chain: BT.2020 primaries, D65, and the
/// display's own peak as the content's, so a TV given it does not tone map
/// the picture again (DWM ignores it in a composed window).
fn metadata([minimum, maximum, maximum_full]: [f32; 3]) -> DXGI_HDR_METADATA_HDR10 {
    // Chromaticities in units of 0.00002.
    let xy = |x: f64, y: f64| [(x * 50000.0).round() as u16, (y * 50000.0).round() as u16];
    let nits = |amount: f32| amount.clamp(0.0, 10000.0).round() as u16;
    DXGI_HDR_METADATA_HDR10 {
        RedPrimary: xy(0.708, 0.292),
        GreenPrimary: xy(0.170, 0.797),
        BluePrimary: xy(0.131, 0.046),
        WhitePoint: xy(0.3127, 0.3290),
        MaxMasteringLuminance: maximum.clamp(0.0, 10000.0).round() as u32,
        // In units of 0.0001 nits.
        MinMasteringLuminance: (minimum.clamp(0.0, 1.0) * 10000.0).round() as u32,
        MaxContentLightLevel: nits(maximum),
        MaxFrameAverageLightLevel: nits(maximum_full),
    }
}

/// Host display HDR luminance `[min, max, max_full_frame]` in nits when
/// `VELO_HDR=1` and the Windows display is in HDR mode.
///
/// The raw DXGI EDID query is cached once, while the peak ceiling dynamically honors
/// [`set_peak_nits`] (e.g. `settings.ini` `hdr_peak_nits`), `VELO_HDR_PEAK_NITS`, and
/// `VELO_HDR_MAX_NITS` so `XDisplayTryEnableHdrMode` and `SetHDRMetaData` never stick at
/// a stale Windows EDID ceiling on launch.
pub fn display_info() -> Option<[f32; 3]> {
    static RAW_INFO: OnceLock<Option<[f32; 3]>> = OnceLock::new();
    static ENV_PEAKS: OnceLock<(Option<f32>, Option<f32>)> = OnceLock::new();
    let or_initial = (*RAW_INFO.get_or_init(|| {
        if !hdr_enabled() {
            return None;
        }
        let Some(d) = output_desc() else {
            tracing::warn!("HDR: could not query DXGI output; falling back to SDR");
            return None;
        };
        tracing::info!(
            color_space = d.ColorSpace.0,
            min_nits = d.MinLuminance,
            max_nits = d.MaxLuminance,
            max_full_nits = d.MaxFullFrameLuminance,
            "HDR display output queried via DXGI"
        );
        if d.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
            tracing::warn!(
                color_space = d.ColorSpace.0,
                "HDR: Windows display is not in HDR mode; falling back to SDR"
            );
            return None;
        }
        let minimum = if d.MinLuminance > 0.0 && d.MinLuminance.is_finite() {
            d.MinLuminance
        } else {
            0.001
        };
        let maximum = if d.MaxLuminance > 100.0 && d.MaxLuminance.is_finite() {
            d.MaxLuminance
        } else {
            1000.0
        };
        let maximum_full = if d.MaxFullFrameLuminance > 100.0 && d.MaxFullFrameLuminance.is_finite()
        {
            d.MaxFullFrameLuminance
        } else {
            maximum
        };
        Some([minimum, maximum, maximum_full])
    }))?;
    let &(peak_environment, maximum_environment) = ENV_PEAKS.get_or_init(|| {
        (
            parse_peak_env(env::var("VELO_HDR_PEAK_NITS").ok().as_deref()),
            parse_peak_env(env::var("VELO_HDR_MAX_NITS").ok().as_deref()),
        )
    });
    let override_maximum = resolve_peak_override(
        PEAK_NITS_SET.load(Ordering::Relaxed),
        peak_environment,
        maximum_environment,
    );
    Some(apply_peak_override(or_initial, override_maximum))
}

/// Configures the swap chain color space for HDR10 when `VELO_HDR=1` is active
/// and the back buffer is 10-bit (`DXGI_FORMAT_R10G10B10A2_UNORM`).
pub(crate) fn apply_swap_chain(swap_chain: &IDXGISwapChain3, format: DXGI_FORMAT) {
    let want_header = display_info().is_some() && format == DXGI_FORMAT_R10G10B10A2_UNORM;
    let cs = if want_header {
        DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
    } else {
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
    };
    let succeeded = unsafe { swap_chain.SetColorSpace1(cs) }.is_ok();
    HDR_ACTIVE.store(want_header && succeeded, Ordering::Relaxed);
    if want_header {
        if succeeded {
            let generation = METADATA_GENERATION.load(Ordering::Relaxed);
            set_metadata(swap_chain);
            METADATA_APPLIED.store(generation, Ordering::Relaxed);
            tracing::info!(
                paper_white = paper_white(),
                "swap chain: HDR10 (DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020) active"
            );
        } else {
            tracing::warn!("swap chain: SetColorSpace1(HDR10) failed; presenting SDR");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_ends_and_order() {
        assert!(pq_encode(0.0) < 1e-5);
        assert!((pq_encode(10000.0) - 1.0).abs() < 1e-9);
        let mut latest = -1.0;
        for item in [0.0, 0.1, 1.0, 80.0, 203.0, 1000.0, 4000.0, 10000.0] {
            let pq_encode_result = pq_encode(item);
            assert!(pq_encode_result > latest);
            latest = pq_encode_result;
        }
        assert_eq!(pq_encode(f64::NAN), pq_encode(0.0));
        assert_eq!(pq_encode(20000.0), pq_encode(10000.0));
    }

    /// SMPTE ST 2084, table values: nits and the 10-bit full range code.
    #[test]
    fn pq_matches_st_2084() {
        for (nits, code) in [
            (80.0, 497),
            (100.0, 520),
            (203.0, 594),
            (400.0, 668),
            (1000.0, 769),
            (10000.0, 1023),
        ] {
            assert_eq!(
                (pq_encode(nits) * 1023.0).round() as u32,
                code,
                "{nits} nits"
            );
        }
        assert!((pq_encode(100.0) - 0.508078).abs() < 2e-6);
        assert!((pq_encode(1000.0) - 0.751827).abs() < 2e-6);
    }

    #[test]
    fn panel_white_is_paper_white_and_black_is_black() {
        let white = pq_word([255, 255, 255], 203.0);
        assert_eq!(white >> 30, 3);
        for channel in [white & 1023, (white >> 10) & 1023, (white >> 20) & 1023] {
            assert_eq!(channel, 594);
        }
        assert_eq!(pq_word([0, 0, 0], 203.0), 3 << 30);
        // Pure BT.709 red stays inside BT.2020: green and blue get a little.
        let red = pq_word([255, 0, 0], 150.0);
        assert!(red & 1023 > (red >> 10) & 1023 && (red >> 10) & 1023 > (red >> 20) & 1023);
    }

    #[test]
    fn the_matrix_keeps_white_white() {
        for table_row in P709_TO_P2020 {
            assert!((table_row.iter().sum::<f64>() - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn an_hdr_display_is_picked_before_the_first() {
        assert_eq!(pick_output(&[false, true, true], |&h| h), Some(1));
        assert_eq!(pick_output(&[false, false], |&h| h), Some(0));
        assert_eq!(pick_output::<bool>(&[], |&h| h), None);
    }

    #[test]
    fn metadata_is_bt2020_d65_at_the_display_peak() {
        let metadata_result = metadata([0.005, 1000.0, 600.0]);
        assert_eq!(metadata_result.RedPrimary, [35400, 14600]);
        assert_eq!(metadata_result.WhitePoint, [15635, 16450]);
        assert_eq!(
            (
                metadata_result.MaxMasteringLuminance,
                metadata_result.MinMasteringLuminance
            ),
            (1000, 50)
        );
        assert_eq!(
            (
                metadata_result.MaxContentLightLevel,
                metadata_result.MaxFrameAverageLightLevel
            ),
            (1000, 600)
        );
    }

    #[test]
    fn output_tonemap_join_and_vignette_follow_the_launch_settings() {
        let sdr = settings_from(None, None, Some("1"), Some("0"), None, None);
        assert!(!sdr.output && !sdr.tonemap && !sdr.join && sdr.vignette_off);
        let header = settings_from(Some(" 1 "), None, None, None, None, None);
        assert!(header.output && header.tonemap && header.join && !header.vignette_off);
        let legacy = settings_from(Some("1"), Some("aces"), Some("0"), None, None, Some("0.0"));
        assert!(legacy.output && legacy.tonemap && !legacy.join && legacy.vignette_off);
        let native = settings_from(Some("1"), Some(" OFF "), Some("1"), None, Some("1"), None);
        assert!(native.output && !native.tonemap && !native.join && native.vignette_off);
        let explicit = settings_from(None, None, None, Some("1"), Some("1"), Some("0"));
        assert!(!explicit.vignette_off);
        for off in ["0", "off", "OFF", " false ", "no"] {
            assert!(
                settings_from(None, None, None, Some(off), None, None).vignette_off,
                "VELO_VIGNETTE={off}"
            );
        }
        for enabled in ["1", "on", "ON", "true", "yes"] {
            assert!(
                !settings_from(None, None, None, Some(enabled), Some("1"), Some("0")).vignette_off,
                "VELO_VIGNETTE={enabled}"
            );
            assert!(
                settings_from(None, None, None, None, Some(enabled), None).vignette_off,
                "VELO_NO_VIGNETTE={enabled}"
            );
        }
    }

    #[test]
    fn the_vignette_hook_is_live_by_default_with_an_explicit_opt_out() {
        let armed = |settings: Settings, runtime: Option<&str>| {
            let vignette_hook = vignette_hook(settings.vignette_off, runtime);
            let settings = Settings {
                vignette_hook,
                ..settings
            };
            (settings.vignette_hook, vignette_switchable(&settings))
        };
        let sdr = || settings_from(None, None, None, None, None, None);
        let sdr_off = || settings_from(None, None, None, Some("0"), None, None);
        let header_native = || settings_from(Some("1"), Some("off"), None, None, None, None);
        let header_native_off =
            || settings_from(Some("1"), Some("off"), None, Some("off"), None, None);
        let header_join = || settings_from(Some("1"), None, None, None, None, None);
        let header_legacy = || settings_from(Some("1"), None, Some("0"), None, None, None);

        assert_eq!(armed(sdr(), None), (true, true));
        assert_eq!(armed(header_native(), None), (true, true));
        assert_eq!(armed(header_legacy(), None), (true, true));
        for unset in ["", "0", "off", "false", "no", "2"] {
            assert_eq!(
                armed(sdr(), Some(unset)),
                (false, false),
                "VELO_VIGNETTE_RUNTIME={unset}"
            );
        }

        for enabled in ["1", " on ", "TRUE", "yes"] {
            let (sdr_start, native_start) = (sdr(), header_native());
            assert!(!sdr_start.vignette_off && !native_start.vignette_off);
            assert_eq!(
                armed(sdr_start, Some(enabled)),
                (true, true),
                "SDR, VELO_VIGNETTE_RUNTIME={enabled}"
            );
            assert_eq!(
                armed(native_start, Some(enabled)),
                (true, true),
                "HDR tone mapping off, VELO_VIGNETTE_RUNTIME={enabled}"
            );
            assert_eq!(armed(header_legacy(), Some(enabled)), (true, true));
        }

        assert_eq!(armed(sdr_off(), None), (true, true));
        assert_eq!(armed(header_native_off(), None), (true, true));
        assert_eq!(armed(sdr_off(), Some("0")), (true, true));

        assert_eq!(armed(header_join(), None), (true, true));
        assert_eq!(armed(header_join(), Some("1")), (true, true));
    }

    #[test]
    fn hdr_is_asked_for_by_1_with_spaces_around_it() {
        // `set VELO_HDR=1 && velo.exe ...` in cmd leaves `1 `.
        for item in ["1", "1 ", " 1", "\t1\r\n"] {
            assert!(asked_on(item), "{item:?} asks for HDR");
        }
        for item in ["", "0", " 0 ", "10", "on"] {
            assert!(!asked_on(item), "{item:?} does not");
        }
    }

    #[test]
    fn metadata_generation_advances_on_a_changed_peak_and_on_return_to_auto_only() {
        let (peak, generation, applied) = (AtomicU32::new(0), AtomicU64::new(0), AtomicU64::new(0));
        assert_eq!(pending_metadata(&generation, &applied), None);

        store_peak(&peak, &generation, peak_raw(None));
        assert_eq!(generation.load(Ordering::Relaxed), 0);

        store_peak(&peak, &generation, peak_raw(Some(600.0)));
        assert_eq!(generation.load(Ordering::Relaxed), 1);
        assert_eq!(pending_metadata(&generation, &applied), Some(1));
        applied.store(1, Ordering::Relaxed);
        assert_eq!(pending_metadata(&generation, &applied), None);

        store_peak(&peak, &generation, peak_raw(Some(600.0)));
        store_peak(&peak, &generation, peak_raw(Some(600.0)));
        assert_eq!(generation.load(Ordering::Relaxed), 1);
        assert_eq!(pending_metadata(&generation, &applied), None);

        store_peak(&peak, &generation, peak_raw(Some(1300.0)));
        assert_eq!(generation.load(Ordering::Relaxed), 2);
        assert_eq!(f32::from_bits(peak.load(Ordering::Relaxed)), 1300.0);

        store_peak(&peak, &generation, peak_raw(Some(0.0)));
        assert_eq!(peak.load(Ordering::Relaxed), PEAK_NITS_AUTO);
        assert_eq!(generation.load(Ordering::Relaxed), 3);
        store_peak(&peak, &generation, peak_raw(Some(0.0)));
        assert_eq!(generation.load(Ordering::Relaxed), 3);

        store_peak(&peak, &generation, peak_raw(None));
        assert_eq!(generation.load(Ordering::Relaxed), 4);
        assert_eq!(pending_metadata(&generation, &applied), Some(4));

        store_peak(&peak, &generation, peak_raw(Some(50.0)));
        store_peak(&peak, &generation, peak_raw(Some(100.0)));
        assert_eq!(generation.load(Ordering::Relaxed), 5);
    }

    #[test]
    fn peak_override_prefers_runtime_then_peak_nits_then_max_nits_over_edid() {
        let edid_600 = [0.001, 600.0, 400.0];
        // Unset runtime + unset env keeps EDID 600.
        assert_eq!(
            apply_peak_override(edid_600, resolve_peak_override(0, None, None)),
            [0.001, 600.0, 400.0]
        );
        // VELO_HDR_MAX_NITS overrides EDID.
        let maximum_only = resolve_peak_override(0, None, parse_peak_env(Some("1000")));
        assert_eq!(
            apply_peak_override(edid_600, maximum_only),
            [0.001, 1000.0, 400.0]
        );
        // VELO_HDR_PEAK_NITS takes precedence over VELO_HDR_MAX_NITS and overrides 600-nit EDID.
        let peak_wins = resolve_peak_override(
            0,
            parse_peak_env(Some("1300")),
            parse_peak_env(Some("1000")),
        );
        assert_eq!(
            apply_peak_override(edid_600, peak_wins),
            [0.001, 1300.0, 400.0]
        );
        // Runtime override (from settings.ini hdr_peak_nits) overrides both env and EDID.
        let rt_wins = resolve_peak_override(
            1400.0f32.to_bits(),
            parse_peak_env(Some("1300")),
            parse_peak_env(Some("1000")),
        );
        assert_eq!(
            apply_peak_override(edid_600, rt_wins),
            [0.001, 1400.0, 400.0]
        );
        // Explicit auto (PEAK_NITS_AUTO) ignores VELO_HDR_PEAK_NITS and falls back to VELO_HDR_MAX_NITS / EDID.
        assert_eq!(
            resolve_peak_override(PEAK_NITS_AUTO, parse_peak_env(Some("1300")), None),
            None
        );
        assert_eq!(
            resolve_peak_override(
                PEAK_NITS_AUTO,
                parse_peak_env(Some("1300")),
                parse_peak_env(Some("1000"))
            ),
            Some(1000.0)
        );
        // Clamping and zero/non-finite rejection.
        assert_eq!(parse_peak_env(Some("0")), None);
        assert_eq!(parse_peak_env(Some("-100")), None);
        assert_eq!(parse_peak_env(Some("NaN")), None);
        assert_eq!(
            apply_peak_override([0.001, 1000.0, 800.0], Some(400.0)),
            [0.001, 400.0, 400.0]
        );
    }
}
