//! Native HDR tone mapping and grading before the interface (GPL-3.0-or-later;
//! RenoDX's RenoDRT by clshortfuse, MIT). Runtime shader joins and custom
//! overrides read 32 dwords at `b13 space50` ([`LAYER_CONSTANTS_REGISTER`])
//! through a root CBV added by `crate::pipeline::host` and filled per draw
//! by `crate::draw`.
//!
//! The settings: `VELO_HDR_TONEMAP` (`renodrt` default, `aces`, `dice`,
//! `reinhard`, `vanilla`: the game's own curve with the grading, `off`: the
//! game's picture untouched), `VELO_HDR_PEAK_NITS` (0 or unset: the display's
//! peak as Windows reports it, `VELO_HDR_MAX_NITS` where set), and the grading
//! (`VELO_HDR_EXPOSURE`, `_HIGHLIGHTS`, `_SHADOWS`, `_CONTRAST`,
//! `_SATURATION`, `_HIGHLIGHT_SATURATION`, `_BLOWOUT`, `_FLARE`,
//! `_HUE_CORRECTION`, `_GRADE_STRENGTH`, `_VIGNETTE`; for `renodx`, RenoDX's own RenoDRT: `_WHITE_CLIP`,
//! `_GAMMA_CORRECTION` (none, 2.2, 2.4), `_HUE_PROCESSOR` (oklab, ictcp, dtucs), `_PER_CHANNEL`), and the scene's paper
//! white `VELO_HDR_GAME_NITS` (203; the HUD's is `VELO_HDR_PAPER_WHITE`). They change
//! at any time ([`set`], the F10 menu); the shaders read them at their next
//! draw. Only where the game draws in HDR do they do anything: the shaders
//! test its HDR flag. `VELO_VIGNETTE=0` starts the screen vignette at zero
//! in both output modes. The F10 vignette field can change it in HDR.

use crate::hdr;
use crate::hdrshot;
use std::env;
use std::sync::Once;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use velo_shader::emit;

/// The register and space of the layer's constants in a replacement.
pub(crate) const LAYER_CONSTANTS_REGISTER: u32 = 13;
pub(crate) const LAYER_CONSTANTS_SPACE: u32 = 50;
/// Their size in dwords.
pub(crate) const LAYER_CONSTANTS_DWORDS: u32 = 32;

/// The dwords, as the shaders' `RenoDXConfig` lays them out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Field {
    /// 0 the game's own curve, 1 RenoDRT, 2 ACES, 3 DICE, 4 Reinhard.
    ToneMapper = 0,
    PeakNits = 1,
    GameNits = 2,
    /// The view heap's slot for a list word with bit 31 set (the layer's
    /// heap view, as the translation names it).
    HeapViewSlot = 3,
    Exposure = 4,
    Highlights = 5,
    Shadows = 6,
    Contrast = 7,
    Saturation = 8,
    HighlightSaturation = 9,
    Blowout = 10,
    Flare = 11,
    HueCorrection = 12,
    GradeStrength = 13,
    Vignette = 14,
    /// Above 0.5: on.
    Flags = 15,
    /// RenoDX's own (tone mapper 5): RenoDRT's white clip (100).
    WhiteClip = 16,
    /// 0 none, 1 sRGB to 2.2, 2 sRGB to 2.4.
    GammaCorrection = 17,
    /// 0 OKLab, 1 ICtCp, 2 darktable UCS.
    HueProcessor = 18,
    /// Above 0.5: per channel.
    PerChannel = 19,
    /// RenoDX's upgrade (tone mappers 5 and 6): its per-channel corrections of the game's graded
    /// colour toward the scene (`renodx::draw::ApplyPerChannelCorrection`), 0 to 1.
    BlowoutRestoration = 20,
    SaturationCorrection = 21,
    GradeHueCorrection = 22,
    /// Above 0.5: RenoDX's upgrade (`UpgradeToneMap` against a neutral RenoDRT to the LUT's own peak);
    /// else composite LUT2 decompression, for an A/B.
    RenoDxUpgrade = 23,
    /// The HDR10 output's dither where the game's own is off, in 10-bit steps (`VELO_HDR_DITHER`, 1; 0 none).
    Dither = 24,
    VignetteOverride = 25,
}

/// The heap view's slot the translation names for a list word with bit 31
/// set (the joined HDR composite site, "Bounds").
const HEAP_VIEW_SLOT: u32 = 606_783;

static VALUES: [AtomicU32; LAYER_CONSTANTS_DWORDS as usize] =
    [const { AtomicU32::new(0) }; LAYER_CONSTANTS_DWORDS as usize];
/// The values the start gave (the variables'), for a setting put back to its default.
static DEFAULTS: [AtomicU32; LAYER_CONSTANTS_DWORDS as usize] =
    [const { AtomicU32::new(0) }; LAYER_CONSTANTS_DWORDS as usize];
static PEAK_GIVEN_AT_START: AtomicBool = AtomicBool::new(false);
/// The peak was given (not the display's).
static PEAK_GIVEN: AtomicBool = AtomicBool::new(false);
/// Non-peak HDR brightness multiplier (`VELO_HDR_BRIGHTNESS`, default `1.0`, clamped `0.25..=4.0`),
/// composed onto `Field::Exposure` at CBV upload so HDR400 displays can lift midtones without
/// changing `PeakNits` or altering `Field::Exposure` independently.
static BRIGHTNESS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static BRIGHTNESS_DEFAULT: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static STARTED: Once = Once::new();

fn env_f32(name: &str) -> Option<f32> {
    env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|item| item.is_finite())
}

/// The tone mapper's number for a name (`renodrt`, `aces`, `dice`,
/// `reinhard`, `vanilla`); `off` and unknown names: `None` with `off` true.
pub fn tone_mapper_of(name: &str) -> Option<f32> {
    match name.trim().to_ascii_lowercase().as_str() {
        // Unset (RC8.2): the game's own curve and grade, so HDR starts with the game's look.
        "vanilla" | "native" | "game" | "default" | "" => Some(0.0),
        "renodrt" | "reference" => Some(1.0),
        "aces" => Some(2.0),
        "dice" | "neutral" => Some(3.0),
        "reinhard" => Some(4.0),
        // clshortfuse/renodx's own RenoDRT and grading (its shader library, `shaders/hdr/renodx`).
        "renodx" | "renodx-renodrt" => Some(5.0),
        // RenoDX's PsychoV-22 (the perceptual preset), with RenoDX's upgrade.
        "psychov" | "psychov-22" | "renodx-psychov" => Some(6.0),
        _ => None,
    }
}

fn put(field: Field, value: f32) {
    VALUES[field as usize].store(value.to_bits(), Relaxed);
}

fn get(field: Field) -> f32 {
    f32::from_bits(VALUES[field as usize].load(Relaxed))
}

/// Read the initial settings from the environment.
fn start() {
    STARTED.call_once(|| {
        let mapper = env::var("VELO_HDR_TONEMAP").unwrap_or_default();
        put(Field::ToneMapper, tone_mapper_of(&mapper).unwrap_or(0.0));
        let peak = env_f32("VELO_HDR_PEAK_NITS").filter(|&item| item > 0.0);
        PEAK_GIVEN.store(peak.is_some(), Relaxed);
        put(
            Field::PeakNits,
            peak.unwrap_or(1000.0).clamp(100.0, 10000.0),
        );
        put(
            Field::GameNits,
            env_f32("VELO_HDR_GAME_NITS")
                .unwrap_or(203.0)
                .clamp(40.0, 1000.0),
        );
        VALUES[Field::HeapViewSlot as usize].store(HEAP_VIEW_SLOT, Relaxed);
        for (field, name, default, low, high) in [
            (Field::Exposure, "VELO_HDR_EXPOSURE", 1.0, 0.05, 8.0),
            (Field::Highlights, "VELO_HDR_HIGHLIGHTS", 1.0, 0.0, 4.0),
            (Field::Shadows, "VELO_HDR_SHADOWS", 1.0, 0.0, 4.0),
            (Field::Contrast, "VELO_HDR_CONTRAST", 1.0, 0.0, 4.0),
            (Field::Saturation, "VELO_HDR_SATURATION", 1.0, 0.0, 4.0),
            (
                Field::HighlightSaturation,
                "VELO_HDR_HIGHLIGHT_SATURATION",
                1.0,
                0.0,
                4.0,
            ),
            (Field::Blowout, "VELO_HDR_BLOWOUT", 0.0, 0.0, 1.0),
            (Field::Flare, "VELO_HDR_FLARE", 0.0, 0.0, 1.0),
            (
                Field::HueCorrection,
                "VELO_HDR_HUE_CORRECTION",
                1.0,
                0.0,
                1.0,
            ),
            (
                Field::GradeStrength,
                "VELO_HDR_GRADE_STRENGTH",
                1.0,
                0.0,
                2.0,
            ),
        ] {
            put(field, env_f32(name).unwrap_or(default).clamp(low, high));
        }
        let vignette_off = vignette_off();
        put(Field::VignetteOverride, f32::from(vignette_off));
        put(
            Field::Vignette,
            initial_vignette(vignette_off, env_f32("VELO_HDR_VIGNETTE")),
        );
        put(
            Field::WhiteClip,
            env_f32("VELO_HDR_WHITE_CLIP")
                .unwrap_or(100.0)
                .clamp(1.0, 500.0),
        );
        let gamma = env::var("VELO_HDR_GAMMA_CORRECTION").unwrap_or_default();
        put(
            Field::GammaCorrection,
            match gamma.trim() {
                "2.2" | "1" => 1.0,
                "2.4" | "2" => 2.0,
                _ => 0.0,
            },
        );
        let hue = env::var("VELO_HDR_HUE_PROCESSOR").unwrap_or_default();
        put(
            Field::HueProcessor,
            match hue.trim().to_ascii_lowercase().as_str() {
                "ictcp" | "1" => 1.0,
                "dtucs" | "darktable" | "2" => 2.0,
                _ => 0.0,
            },
        );
        put(
            Field::PerChannel,
            if env::var("VELO_HDR_PER_CHANNEL").is_ok_and(|this_value| this_value.trim() == "1") {
                1.0
            } else {
                0.0
            },
        );
        // RenoDX's upgrade, neutral by default (11 Dec: nothing moved from the game's grade): no blowout
        // restoration, the graded saturation kept, and no hue pull.
        for (field, name, default) in [
            (
                Field::BlowoutRestoration,
                "VELO_HDR_BLOWOUT_RESTORATION",
                0.0,
            ),
            (
                Field::SaturationCorrection,
                "VELO_HDR_SATURATION_CORRECTION",
                1.0,
            ),
            (
                Field::GradeHueCorrection,
                "VELO_HDR_GRADE_HUE_CORRECTION",
                0.0,
            ),
        ] {
            put(field, env_f32(name).unwrap_or(default).clamp(0.0, 1.0));
        }
        put(
            Field::Dither,
            env_f32("VELO_HDR_DITHER").unwrap_or(1.0).clamp(0.0, 4.0),
        );
        put(
            Field::RenoDxUpgrade,
            if env::var("VELO_HDR_RENODX_UPGRADE").is_ok_and(|v| matches!(v.trim(), "0" | "off")) {
                0.0
            } else {
                1.0
            },
        );
        put(Field::Flags, if wanted() { 1.0 } else { 0.0 });
        let brightness = env_f32("VELO_HDR_BRIGHTNESS")
            .unwrap_or(1.0)
            .clamp(0.25, 4.0);
        BRIGHTNESS.store(brightness.to_bits(), Relaxed);
        BRIGHTNESS_DEFAULT.store(brightness.to_bits(), Relaxed);
        if let Some(this_peak) = peak {
            hdr::set_peak_nits(Some(this_peak));
        }
        for (this_default, value) in DEFAULTS.iter().zip(&VALUES) {
            this_default.store(value.load(Relaxed), Relaxed);
        }
        PEAK_GIVEN_AT_START.store(peak.is_some(), Relaxed);
        tracing::info!(
            on = wanted(),
            tone_mapper = get(Field::ToneMapper),
            peak_nits = if peak.is_some() {
                format!("{}", get(Field::PeakNits))
            } else {
                "the display's".to_owned()
            },
            "HDR tone mapping before the interface (RenoDX): settings"
        );
    });
}

pub(crate) fn wanted() -> bool {
    hdr::tonemap_enabled()
}

fn initial_vignette(off: bool, header_strength: Option<f32>) -> f32 {
    if off {
        0.0
    } else {
        header_strength.unwrap_or(1.0).clamp(0.0, 2.0)
    }
}

/// Whether screen vignette starts disabled.
pub fn vignette_off() -> bool {
    hdr::vignette_off()
}

pub fn vignette_switchable_at_runtime() -> bool {
    hdr::vignette_switchable_at_runtime()
}

/// Current runtime screen vignette strength (0.0 = removed, 1.0 = vanilla).
pub fn vignette_strength() -> f32 {
    start();
    get(Field::Vignette)
}

/// Enables or disables the screen vignette at runtime (SDR and HDR, even with tone mapping off).
pub fn set_vignette_off(off: bool) {
    start();
    if off {
        put(Field::Vignette, 0.0);
        put(Field::VignetteOverride, 1.0);
    } else {
        put(Field::Vignette, 1.0);
        put(Field::VignetteOverride, 0.0);
    }
}

/// Constant-buffer slot and byte offset of the 212-byte radial-falloff + screen-edge
/// gradient block neutralized at draw/dispatch time when Vignette (Dark Edges) is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VignetteCbTarget {
    pub(crate) table_slot: u8,
    pub(crate) entry_idx: u32,
    pub(crate) patch_start: usize,
}

/// Whether the runtime screen vignette ("Dark Edges") setting is currently off (`<= 0.001`).
#[inline]
pub(crate) fn vignette_off_now() -> bool {
    vignette_strength() <= 0.001
}

/// Whether `shader_hash` is one of the 12 `PS_Composite*_97148495` variants and
/// the runtime screen vignette setting is currently off (`<= 0.001`).
#[inline]
#[allow(dead_code)]
pub(crate) fn composite_vignette_off(shader_hash: &str) -> bool {
    vignette_off_now() && COMPOSITE_VARIANTS.contains(&shader_hash)
}

/// Returns the constant-buffer override target for every shader that evaluates the
/// PostFX screen-edge gradient & radial falloff block (all 12 `PS_Composite*_97148495`
/// variants, the 4 alternate/late composite variants, and
/// `CS_ComputeLuminanceBilateralGrid_fd055897` which builds the local-exposure grid).
///
/// Neutralizing both the local-exposure bilateral grid and the PostFX composite keeps
/// grid luminance lookups synchronized so disabling Vignette never produces tile-sized
/// sky/cloud/water/silhouette blocks (`#260`–`#280`), with zero shader recompilation.
pub(crate) fn vignette_cb_target(shader_hash: &str) -> Option<VignetteCbTarget> {
    if COMPOSITE_VARIANTS.contains(&shader_hash) {
        Some(VignetteCbTarget {
            table_slot: 1,
            entry_idx: 0x540 / 32,
            patch_start: 592,
        })
    } else if shader_hash == BILATERAL_GRID_SHADER {
        Some(VignetteCbTarget {
            table_slot: 1,
            entry_idx: 0x80 / 32,
            patch_start: 16,
        })
    } else if LATE_COMPOSITE_ENTRY9.contains(&shader_hash) {
        Some(VignetteCbTarget {
            table_slot: 1,
            entry_idx: 0x120 / 32,
            patch_start: 592,
        })
    } else if LATE_COMPOSITE_ENTRY10.contains(&shader_hash) {
        Some(VignetteCbTarget {
            table_slot: 1,
            entry_idx: 0x140 / 32,
            patch_start: 592,
        })
    } else {
        None
    }
}

/// Local-exposure luminance bilateral grid compute shader
/// (`BilateralGrid:CS_ComputeLuminanceBilateralGrid_fd055897`), whose CB at Table 1 + 0x80
/// (entry 4) stores the identical 212-byte radial-falloff + screen-edge gradient block at
/// `[16..228)` (`0x10..0xE4`, offset `-576` from `PS_Composite` CB4 `[592..804)`).
pub(crate) const BILATERAL_GRID_SHADER: &str = "fd46520032208bed";

/// Alternate/late PostFX composite variants sharing the exact `CB4[592..804)` layout at
/// Table 1 + 0x120 (entry 9) and Table 1 + 0x140 (entry 10).
pub(crate) const LATE_COMPOSITE_ENTRY9: &[&str] = &["82d44f765c54eb89", "2ec90dde3a54bd61"];
pub(crate) const LATE_COMPOSITE_ENTRY10: &[&str] = &["1965252b040ab7a1", "6866a329e6c04b06"];

/// Composite variants with both vignette masks. The HDR output helpers are separate.
pub(crate) const COMPOSITE_VARIANTS: &[&str] = &[
    "04162eaed327d750",
    "0d516ef9c316e80e",
    "21da915f3071c7a5",
    "31d25b75128c30a0",
    "5970ee6dbc47ec61",
    "6318f669e4f17d65",
    "7a5b7c591df68abf",
    "7c649c422f6208e4",
    "7e423c68e6346a24",
    "be9c4e3519c1360a",
    "bfd618d6a92d6fbd",
    "edc1d860ca8cdb6f",
];

/// The constants for a draw of a shader that binds them.
pub(crate) fn constants() -> [u32; LAYER_CONSTANTS_DWORDS as usize] {
    start();
    static FIRST: Once = Once::new();
    FIRST.call_once(|| {
        tracing::info!("HDR tone mapping: a shader draws with the layer's constants (b13 space50)")
    });
    let mut values = VALUES.each_ref().map(|item| item.load(Relaxed));
    values[Field::HeapViewSlot as usize] = emit::heap_view_slot();
    // The display's peak as Windows reports it (with `VELO_HDR_MAX_NITS`),
    // unless one was given.
    if !PEAK_GIVEN.load(Relaxed)
        && let Some([_, maximum, _]) = hdr::display_info()
    {
        values[Field::PeakNits as usize] = maximum.clamp(100.0, 10000.0).to_bits();
    }
    let brightness = f32::from_bits(BRIGHTNESS.load(Relaxed));
    if (brightness - 1.0).abs() > 0.0001 {
        let base_exposure = f32::from_bits(values[Field::Exposure as usize]);
        values[Field::Exposure as usize] = (base_exposure * brightness).clamp(0.05, 8.0).to_bits();
    }
    // An HDR screenshot (`crate::hdrshot`): the scene drawn instead of the picture, for its frames.
    if let Some(t) = hdrshot::tone_mapper() {
        values[Field::ToneMapper as usize] = t.to_bits();
        values[Field::Flags as usize] = 1.0f32.to_bits();
    }
    // Ensure non-vanilla vignette strengths (including 0.0) apply even when HDR tone mapping
    // is toggled off (Flags == 0.0) or in vignette-only SDR mode.
    let vig = f32::from_bits(values[Field::Vignette as usize]);
    if (vig - 1.0).abs() > 0.001 {
        values[Field::VignetteOverride as usize] = 1.0f32.to_bits();
    }
    if !hdr::hdr_enabled() {
        values[Field::Flags as usize] = 0;
    }
    values
}

/// Current non-peak HDR brightness multiplier (`VELO_HDR_BRIGHTNESS`, default `1.0`).
pub fn brightness() -> f32 {
    start();
    f32::from_bits(BRIGHTNESS.load(Relaxed))
}

/// Sets the non-peak HDR brightness multiplier (`0.25..=4.0`, neutral `1.0`); taken at the next draw.
pub fn set_brightness(multiplier: f32) {
    start();
    if multiplier.is_finite() {
        BRIGHTNESS.store(multiplier.clamp(0.25, 4.0).to_bits(), Relaxed);
    }
}

/// Sets the non-peak HDR brightness multiplier, or restores the startup default when `None`.
pub fn ask_brightness(value: Option<f64>) {
    start();
    match value
        .map(|this_value| this_value as f32)
        .filter(|item| item.is_finite())
    {
        Some(v) => BRIGHTNESS.store(v.clamp(0.25, 4.0).to_bits(), Relaxed),
        None => BRIGHTNESS.store(BRIGHTNESS_DEFAULT.load(Relaxed), Relaxed),
    }
}

/// Changes one setting (the F10 menu); taken at the next draw.
pub fn set(field: Field, value: f32) {
    start();
    match field {
        Field::HeapViewSlot => {}
        Field::PeakNits => {
            PEAK_GIVEN.store(value > 0.0, Relaxed);
            if value > 0.0 {
                let clamped = value.clamp(100.0, 10000.0);
                put(field, clamped);
                hdr::set_peak_nits(Some(clamped));
            } else {
                hdr::set_peak_nits(Some(0.0));
            }
        }
        Field::Vignette => {
            let clamped = value.clamp(0.0, 2.0);
            put(Field::Vignette, clamped);
            put(
                Field::VignetteOverride,
                f32::from((clamped - 1.0).abs() > 0.001 || vignette_off()),
            );
        }
        _ => put(field, value),
    }
}

/// The F10 menu's setting `field` ([`Field`]'s number): `value`, or the
/// start's where `None`. The tone mapper's -1 is off (the game's picture).
pub fn ask(field: u8, value: Option<f64>) {
    start();
    let i = usize::from(field);
    if i > Field::Dither as usize || i == Field::HeapViewSlot as usize {
        return;
    }
    let Some(v) = value
        .map(|this_value| this_value as f32)
        .filter(|item| item.is_finite())
    else {
        VALUES[i].store(DEFAULTS[i].load(Relaxed), Relaxed);
        if i == Field::ToneMapper as usize {
            VALUES[Field::Flags as usize]
                .store(DEFAULTS[Field::Flags as usize].load(Relaxed), Relaxed);
        }
        if i == Field::PeakNits as usize {
            let at_start = PEAK_GIVEN_AT_START.load(Relaxed);
            PEAK_GIVEN.store(at_start, Relaxed);
            let default_peak =
                at_start.then(|| f32::from_bits(DEFAULTS[Field::PeakNits as usize].load(Relaxed)));
            hdr::set_peak_nits(default_peak);
        }
        if i == Field::Vignette as usize {
            VALUES[Field::VignetteOverride as usize].store(
                DEFAULTS[Field::VignetteOverride as usize].load(Relaxed),
                Relaxed,
            );
        }
        return;
    };
    if i == Field::ToneMapper as usize {
        put(Field::Flags, if v < 0.0 { 0.0 } else { 1.0 });
        put(Field::ToneMapper, v.clamp(0.0, 6.0));
        return;
    }
    if i == Field::PeakNits as usize {
        PEAK_GIVEN.store(v > 0.0, Relaxed);
        if v > 0.0 {
            let clamped = v.clamp(100.0, 10000.0);
            put(Field::PeakNits, clamped);
            hdr::set_peak_nits(Some(clamped));
        } else {
            hdr::set_peak_nits(Some(0.0));
        }
        return;
    }
    if i == Field::Vignette as usize {
        let clamped = v.clamp(0.0, 2.0);
        put(Field::Vignette, clamped);
        put(
            Field::VignetteOverride,
            f32::from((clamped - 1.0).abs() > 0.001 || vignette_off()),
        );
        return;
    }
    VALUES[i].store(v.to_bits(), Relaxed);
}

/// For the F10 menu: whether the tone mapping runs in this run, and with what.
pub fn status() -> String {
    if !wanted() {
        return "Not in this run: it needs HDR on (and the tone mapper not off) at the start."
            .to_owned();
    }
    let draws = DRAWS.load(Relaxed);
    let values = constants();
    let peak = f32::from_bits(values[Field::PeakNits as usize]);
    let mapper = [
        "the game's curve",
        "RenoDRT",
        "ACES",
        "DICE",
        "Reinhard",
        "RenoDX (RenoDRT)",
        "RenoDX (PsychoV-22)",
    ]
    .get(get(Field::ToneMapper).round() as usize)
    .copied()
    .unwrap_or("?");
    if get(Field::Flags) < 0.5 {
        return "Off: the game's own picture.".to_owned();
    }
    if draws == 0 {
        return format!("{mapper} to {peak:.0} nits, waiting for the game's HDR picture.");
    }
    let brightness_result = brightness();
    if (brightness_result - 1.0).abs() > 0.001 {
        format!(
            "{mapper} to {peak:.0} nits, paper white {:.0}, brightness {brightness_result:.2}x.",
            f32::from_bits(values[Field::GameNits as usize])
        )
    } else {
        format!(
            "{mapper} to {peak:.0} nits, paper white {:.0}.",
            f32::from_bits(values[Field::GameNits as usize])
        )
    }
}

/// The peak the tone mapper takes highlights to now, in nits (the display's where none is set).
pub fn peak_in_use() -> f32 {
    start();
    f32::from_bits(constants()[Field::PeakNits as usize])
}

/// Explicit user-configured peak brightness in nits when set by `velo.toml`, `settings.ini`,
/// F10, or `VELO_HDR_PEAK_NITS`; `None` when following the display.
pub fn explicit_peak_nits() -> Option<f32> {
    start();
    PEAK_GIVEN.load(Relaxed).then(|| get(Field::PeakNits))
}

/// One setting as it stands (the F10 menu); the peak 0 while it is the display's.
pub fn value(field: Field) -> f32 {
    start();
    if field == Field::PeakNits && !PEAK_GIVEN.load(Relaxed) {
        return 0.0;
    }
    get(field)
}

/// FNV-1a, 64 bits, for shader-container diagnostics.
fn fnv1a64(raw_bytes: &[u8]) -> u64 {
    raw_bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// A container's part `fourcc`, with its 8 header bytes.
fn part_with_header<'a>(raw_bytes: &'a [u8], fourcc: &[u8; 4]) -> Option<&'a [u8]> {
    let data_word = |location: usize| {
        raw_bytes
            .get(location..location + 4)
            .map(|byte| u32::from_le_bytes(byte.try_into().unwrap()) as usize)
    };
    if raw_bytes.get(..4)? != b"DXBC" {
        return None;
    }
    let total = data_word(28)?;
    (0..total.min(64)).find_map(|index| {
        let location = data_word(32 + index * 4)?;
        let length = data_word(location + 4)?;
        (raw_bytes.get(location..location + 4)? == fourcc)
            .then(|| raw_bytes.get(location..location + 8 + length))
            .flatten()
    })
}

/// Log a translated pixel program whose signatures match the composite or output pass.
pub(crate) fn note_translation(hash: &str, dxil: &[u8]) {
    const COMPOSITE: (u64, u64) = (0x4D23_6D99_DDA0_1890, 0xF6A2_D634_682B_DFF1);
    const PQ_OUTPUT: (u64, u64) = (0x1C44_8B4A_D7ED_C44B, 0xF6A2_D634_682B_DFF1);
    let (Some(i), Some(o)) = (
        part_with_header(dxil, b"ISG1"),
        part_with_header(dxil, b"OSG1"),
    ) else {
        return;
    };
    let signature = (fnv1a64(i), fnv1a64(o));
    let what = if signature == COMPOSITE {
        "the final composite"
    } else if signature == PQ_OUTPUT {
        "the PQ output"
    } else {
        return;
    };
    tracing::info!(
        hash,
        size = dxil.len(),
        fnv1a64 = format_args!("{:016x}", fnv1a64(dxil)),
        "HDR tone mapping: pixel program {hash} is {what}"
    );
}

/// Draws of replacements given the constants, since the start (the log).
pub(crate) static DRAWS: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dwords_in_the_shaders_order() {
        assert_eq!(Field::Flags as usize, 15);
        assert!(Field::PerChannel as usize + 1 <= LAYER_CONSTANTS_DWORDS as usize);
        assert_eq!(tone_mapper_of("renodx"), Some(5.0));
        assert_eq!(Field::HeapViewSlot as usize, 3);
        assert_eq!(tone_mapper_of("RenoDRT"), Some(1.0));
        assert_eq!(tone_mapper_of("off"), None);
    }

    #[test]
    fn hdr_brightness_multiplier_scales_exposure_monotonically_without_changing_peak() {
        let previous_exp = value(Field::Exposure);
        let previous_peak = value(Field::PeakNits);
        let previous_b = brightness();

        set(Field::PeakNits, 400.0);
        set(Field::Exposure, 1.0);
        set_brightness(1.0);
        let base = constants();
        assert_eq!(f32::from_bits(base[Field::PeakNits as usize]), 400.0);
        assert_eq!(f32::from_bits(base[Field::Exposure as usize]), 1.0);

        set_brightness(1.5);
        let lifted = constants();
        assert_eq!(f32::from_bits(lifted[Field::PeakNits as usize]), 400.0);
        assert!((f32::from_bits(lifted[Field::Exposure as usize]) - 1.5).abs() < 1e-6);
        // Stored Field::Exposure remains independent of brightness multiplier.
        assert_eq!(value(Field::Exposure), 1.0);

        // Higher brightness is strictly brighter, never inverted.
        set_brightness(2.0);
        let brighter = constants();
        assert!(
            f32::from_bits(brighter[Field::Exposure as usize])
                > f32::from_bits(lifted[Field::Exposure as usize])
        );

        // Clamps safely on extremes and restores default on ask_brightness(None).
        set_brightness(100.0);
        assert_eq!(brightness(), 4.0);
        set_brightness(0.01);
        assert_eq!(brightness(), 0.25);
        ask_brightness(None);
        assert_eq!(brightness(), previous_b);

        set(Field::Exposure, previous_exp);
        if previous_peak > 0.0 {
            set(Field::PeakNits, previous_peak);
        } else {
            ask(Field::PeakNits as u8, None);
        }
    }
}

#[cfg(test)]
mod vignette_tests {
    use super::{Field, ask, constants, initial_vignette, set_vignette_off, vignette_strength};
    use std::sync::Mutex;

    #[test]
    fn screen_vignette_sets_startup_strength() {
        assert_eq!(initial_vignette(false, None), 1.0);
        assert_eq!(initial_vignette(false, Some(0.25)), 0.25);
        assert_eq!(initial_vignette(true, None), 0.0);
        assert_eq!(initial_vignette(true, Some(0.25)), 0.0);
    }

    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn runtime_vignette_toggle_sets_override_even_when_tonemap_is_off() {
        let _serial = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
        let previous_tm = super::value(Field::ToneMapper);
        let previous_vig = vignette_strength();
        ask(Field::ToneMapper as u8, Some(-1.0));
        set_vignette_off(true);
        let constants_result = constants();
        assert_eq!(f32::from_bits(constants_result[Field::Flags as usize]), 0.0);
        assert_eq!(
            f32::from_bits(constants_result[Field::Vignette as usize]),
            0.0
        );
        assert_eq!(
            f32::from_bits(constants_result[Field::VignetteOverride as usize]),
            1.0
        );

        set_vignette_off(false);
        let c2 = constants();
        assert_eq!(f32::from_bits(c2[Field::Vignette as usize]), 1.0);
        assert_eq!(f32::from_bits(c2[Field::VignetteOverride as usize]), 0.0);

        ask(Field::Vignette as u8, Some(0.0));
        let c3 = constants();
        assert_eq!(f32::from_bits(c3[Field::Vignette as usize]), 0.0);
        assert_eq!(f32::from_bits(c3[Field::VignetteOverride as usize]), 1.0);

        ask(Field::Vignette as u8, None);
        ask(Field::ToneMapper as u8, Some(f64::from(previous_tm)));
        let _ = previous_vig;
    }

    fn composite_mask(bit_mask: f32, c: &[u32], joined_header_draw: bool) -> f32 {
        let location = |field: Field| f32::from_bits(c[field as usize]);
        let enabled = location(Field::VignetteOverride) > 0.5
            || (joined_header_draw && location(Field::Flags) > 0.5);
        if enabled {
            bit_mask * location(Field::Vignette).clamp(0.0, 1.0)
        } else {
            bit_mask
        }
    }

    #[test]
    fn an_armed_composite_keeps_the_vanilla_mask_until_the_switch_and_follows_it_both_ways() {
        let _serial = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
        let previous_tm = super::value(Field::ToneMapper);
        ask(Field::ToneMapper as u8, Some(-1.0));
        ask(Field::Vignette as u8, Some(1.0));
        set_vignette_off(false);
        let masks = [0.0f32, 0.137, 0.5, 0.731, 1.0];

        let enabled = constants();
        assert_eq!(f32::from_bits(enabled[Field::Flags as usize]), 0.0);
        for bit_mask in masks {
            assert_eq!(
                composite_mask(bit_mask, &enabled, false).to_bits(),
                bit_mask.to_bits(),
                "vignette on, mask {bit_mask}"
            );
        }

        set_vignette_off(true);
        let off = constants();
        for bit_mask in masks {
            assert_eq!(
                composite_mask(bit_mask, &off, false),
                0.0,
                "vignette off, mask {bit_mask}"
            );
        }

        set_vignette_off(false);
        let back = constants();
        for bit_mask in masks {
            assert_eq!(
                composite_mask(bit_mask, &back, false).to_bits(),
                bit_mask.to_bits(),
                "vignette on again, mask {bit_mask}"
            );
        }

        ask(Field::Vignette as u8, None);
        ask(Field::ToneMapper as u8, Some(f64::from(previous_tm)));
    }

    #[test]
    fn vignette_cb_target_covers_composite_bilateral_grid_and_late_composites() {
        use super::{
            BILATERAL_GRID_SHADER, COMPOSITE_VARIANTS, LATE_COMPOSITE_ENTRY9,
            LATE_COMPOSITE_ENTRY10, VignetteCbTarget, vignette_cb_target,
        };
        for &composite_variant in COMPOSITE_VARIANTS {
            assert_eq!(
                vignette_cb_target(composite_variant),
                Some(VignetteCbTarget {
                    table_slot: 1,
                    entry_idx: 42,
                    patch_start: 592
                }),
                "PS_Composite {composite_variant}"
            );
        }
        assert_eq!(
            vignette_cb_target(BILATERAL_GRID_SHADER),
            Some(VignetteCbTarget {
                table_slot: 1,
                entry_idx: 4,
                patch_start: 16
            }),
        );
        for &item in LATE_COMPOSITE_ENTRY9 {
            assert_eq!(
                vignette_cb_target(item),
                Some(VignetteCbTarget {
                    table_slot: 1,
                    entry_idx: 9,
                    patch_start: 592
                }),
                "late composite entry 9 {item}"
            );
        }
        for &item in LATE_COMPOSITE_ENTRY10 {
            assert_eq!(
                vignette_cb_target(item),
                Some(VignetteCbTarget {
                    table_slot: 1,
                    entry_idx: 10,
                    patch_start: 592
                }),
                "late composite entry 10 {item}"
            );
        }
        assert_eq!(vignette_cb_target("0000000000000000"), None);
        assert_eq!(vignette_cb_target("088013d3dd53cab2"), None);
    }
}
