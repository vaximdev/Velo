//! PlayStation pads read straight from HID: the PS4's DualShock 4 (both
//! revisions and Sony's wireless adapter) and the PS5's DualSense and
//! DualSense Edge. They are not XInput devices, so without a remapper (Steam
//! Input, DS4Windows) XInput never lists them. Reports can be USB or
//! Bluetooth. A scan thread looks for new pads every [`SCAN`]; each pad has a
//! reader thread that keeps its latest state until the pad goes away, and
//! sends the pad the motor speeds the title last asked for. By default XInput
//! has priority over HID, since a remapper can present the same pad twice.
//!
//! Unset, `VELO_DS_TRIGGERS` defaults to on when a PlayStation controller is
//! detected (forwarding the title's PS5 adaptive-trigger effects, light bar, R2
//! vehicle notch and PS5 rumble curve); set `0` to turn them off.
//!
//! The DualShock 4 reading and the rumble reports (both pads, with the CRC
//! that Bluetooth output reports carry) are ported from
//! FrancescoGelosoEterea/VIscosity, commit d8db7a0 (`gameinput/hid.rs`, by
//! marquezini), GPL-3.0 like this crate. Its report layouts are the ones
//! Linux's `hid-playstation` and `hid-sony` drivers read and write. This
//! reader opens Sony's pads only; other HID pads are [`super::generic`]'s.

use super::Feedback;
use super::ps5_trigger;
use super::touchpad::Finger;
use super::touchpad::Fingers;
use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};
use std::array;
use std::env;
use std::sync::atomic::AtomicU8;

const SONY: u16 = 0x054C;
/// The DualShock 4 wireless adapter: a USB device that sends the USB
/// reports of the pad paired with it, and reports while no pad is.
const DONGLE: u16 = 0x0BA0;

/// The pads we read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sony {
    DualShock4,
    DualSense,
}

impl Sony {
    /// The pad with this vendor and product id, `None` for anything else.
    pub(super) fn of(vendor: u16, product: u16) -> Option<Sony> {
        match (vendor, product) {
            // Both revisions, and the wireless adapter.
            (SONY, 0x05C4 | 0x09CC | DONGLE) => Some(Sony::DualShock4),
            // DualSense and DualSense Edge (PSVR2 Sense 0x0E45 / 0x0E46 are explicitly excluded).
            (SONY, 0x0CE6 | 0x0DF2) => Some(Sony::DualSense),
            _ => None,
        }
    }

    /// The calibration feature report: asking for it switches a pad on
    /// Bluetooth from its short reports to the full ones.
    #[cfg(windows)]
    fn full_reports_feature(self) -> u8 {
        match self {
            Sony::DualShock4 => 0x02,
            Sony::DualSense => 0x05,
        }
    }

    /// The feature report with the pad's Bluetooth address at 1..7: the
    /// DualSense's on both transports, the DualShock 4's over USB only.
    #[cfg(windows)]
    fn pairing_feature(self) -> u8 {
        match self {
            Sony::DualShock4 => 0x12,
            Sony::DualSense => 0x09,
        }
    }

    #[cfg(windows)]
    fn name(self) -> &'static str {
        match self {
            Sony::DualShock4 => "DualShock 4",
            Sony::DualSense => "DualSense",
        }
    }
}

/// One DualSense adaptive-trigger effect: the eleven bytes Sony's output
/// report carries (mode, then ten parameters).
pub(super) type Trigger = [u8; 11];

/// The latest effect on each trigger. Zero mode means no active effect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Triggers {
    pub left: Trigger,
    pub right: Trigger,
}

/// Real adaptive-trigger & lightbar presets as the title's PlayStation version sets them
/// (its control settings), for the 1.0.2.1 build.
pub(super) mod title_presets {
    use super::{Trigger, encode_multi_position};

    /// 10-zone `Strength` curves (`0` = disabled, `1..=8` = resistance level).
    pub const RIFLE_SHOTGUN_SNIPER: [u8; 10] = [1, 1, 1, 1, 1, 1, 1, 2, 2, 1];
    pub const VEH_BRAKE_HEAVY: [u8; 10] = [0, 0, 0, 2, 3, 5, 5, 3, 2, 2];

    /// Lightbar RGB colors from `<Category>lightEffects</Category>`.
    pub const LIGHTBAR_MAGENTA: [u8; 3] = [0xF3, 0x30, 0xD9];
    pub const LIGHTBAR_RED: [u8; 3] = [0xFF, 0x00, 0x00];
    pub const LIGHTBAR_AMBER: [u8; 3] = [0x94, 0x4F, 0x00];
    pub const LIGHTBAR_WHITE: [u8; 3] = [0xFF, 0xFF, 0xFF];

    pub fn resistance(strengths: [u8; 10]) -> Trigger {
        encode_multi_position(0x21, strengths, 0)
    }
}

/// `VELO_DS_TRIGGERS` parsed setting (whitespace-trimmed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TriggerSetting {
    Off,
    Auto,
    ForceOn,
    Test,
    Demo,
}

fn parse_trigger_setting(contents: Option<&str>) -> TriggerSetting {
    let Some(value) = contents.map(str::trim) else {
        return TriggerSetting::Auto;
    };
    if value.is_empty() {
        return TriggerSetting::Auto;
    }
    if value == "0"
        || value.eq_ignore_ascii_case("off")
        || value.eq_ignore_ascii_case("false")
        || value.eq_ignore_ascii_case("no")
    {
        return TriggerSetting::Off;
    }
    match value {
        "1" => TriggerSetting::ForceOn,
        "2" => TriggerSetting::Test,
        "3" => TriggerSetting::Demo,
        _ if value.eq_ignore_ascii_case("on")
            || value.eq_ignore_ascii_case("true")
            || value.eq_ignore_ascii_case("yes") =>
        {
            TriggerSetting::ForceOn
        }
        _ => TriggerSetting::Auto,
    }
}

static LIVE_TRIGGERS: AtomicU8 = AtomicU8::new(2);

#[cfg(windows)]
pub(crate) fn set_adaptive_triggers(enabled: bool) {
    LIVE_TRIGGERS.store(u8::from(enabled), std::sync::atomic::Ordering::Release);
    if !enabled {
        clear_effects();
    }
    sync_active_hooks();
}

fn trigger_setting() -> TriggerSetting {
    match LIVE_TRIGGERS.load(std::sync::atomic::Ordering::Acquire) {
        0 => return TriggerSetting::Off,
        1 => return TriggerSetting::Auto,
        _ => {}
    }
    static SETTING: std::sync::LazyLock<TriggerSetting> = std::sync::LazyLock::new(|| {
        parse_trigger_setting(env::var("VELO_DS_TRIGGERS").ok().as_deref())
    });
    *SETTING
}

/// Trimmed boolean flag parser (`1`/`on`/`true`/`yes`).
pub(super) fn parse_flag(contents: Option<&str>) -> bool {
    contents.map(str::trim).is_some_and(|value| {
        value == "1"
            || value.eq_ignore_ascii_case("on")
            || value.eq_ignore_ascii_case("true")
            || value.eq_ignore_ascii_case("yes")
    })
}

pub(super) fn env_flag(name: &str) -> bool {
    parse_flag(env::var(name).ok().as_deref())
}

/// Whether a PlayStation pad is currently connected (initialized from
/// [`present`] at startup and updated dynamically by the HID scan/reader
/// threads when pads connect or disconnect after launch).
static CONNECTED_NOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set when the process is exiting so every open pad sends a trigger release
/// (`0x05`) and motor stop `(0, 0)` before termination.
static RELEASING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the startup trigger/notch/rumble hooks should be placed (active
/// immediately if a pad is present or forced on, otherwise in standby until a
/// PlayStation pad connects). `false` when `VELO_DS_TRIGGERS=0`, or in auto
/// mode when `VELO_DUALSENSE=0`.
pub(super) fn hooks_enabled() -> bool {
    match trigger_setting() {
        TriggerSetting::ForceOn | TriggerSetting::Test | TriggerSetting::Demo => true,
        TriggerSetting::Off | TriggerSetting::Auto => {
            #[cfg(windows)]
            {
                mode() != Mode::Off
            }
            #[cfg(not(windows))]
            {
                false
            }
        }
    }
}

/// `VELO_DS_TRIGGERS=0`: disable adaptive triggers, title light bar, R2 notch and PS5 rumble curve.
/// `VELO_DS_TRIGGERS=1`: forward the title's DualSense effects & trigger rumble (default when a PlayStation controller is connected, including pads connected after launch).
/// `VELO_DS_TRIGGERS=2`: fixed strong feedback test on both triggers.
/// `VELO_DS_TRIGGERS=3`: the title's PlayStation preset demo (left = brake curve, right = rifle break).
pub(super) fn enabled() -> bool {
    use std::sync::atomic::Ordering;
    match trigger_setting() {
        TriggerSetting::Off => false,
        TriggerSetting::ForceOn | TriggerSetting::Test | TriggerSetting::Demo => true,
        TriggerSetting::Auto => {
            #[cfg(windows)]
            {
                mode() != Mode::Off && CONNECTED_NOW.load(Ordering::Acquire)
            }
            #[cfg(not(windows))]
            {
                false
            }
        }
    }
}

/// Whether a PlayStation pad is open now, without listing HID devices.
pub(super) fn connected() -> bool {
    #[cfg(windows)]
    {
        mode() != Mode::Off && CONNECTED_NOW.load(std::sync::atomic::Ordering::Acquire)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(windows)]
fn sync_active_hooks() {
    let active = enabled();
    velo_loader::vehicle_notch::set_active(active);
    velo_loader::ps5_rumble::set_active(active);
}

pub(super) fn clear_triggers() {
    *HOOKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Triggers::default();
    *LEVELS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Triggers::default();
}

fn clear_effects() {
    clear_triggers();
    *TITLE_LIGHTBAR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// Optional DualSense lightbar override via `VELO_DS_LIGHTBAR`
/// (`#RRGGBB`, `RRGGBB`, `red`, `amber`, `magenta`, `white`).
pub(super) fn configured_lightbar() -> Option<[u8; 3]> {
    static LIGHTBAR: std::sync::LazyLock<Option<[u8; 3]>> = std::sync::LazyLock::new(|| {
        let raw_value = env::var("VELO_DS_LIGHTBAR").ok()?;
        parse_lightbar_color(&raw_value)
    });
    *LIGHTBAR
}

fn parse_lightbar_color(contents: &str) -> Option<[u8; 3]> {
    let trim_result = contents.trim();
    if trim_result.eq_ignore_ascii_case("off") {
        return Some([0, 0, 0]);
    }
    if trim_result.eq_ignore_ascii_case("red") {
        return Some(title_presets::LIGHTBAR_RED);
    }
    if trim_result.eq_ignore_ascii_case("amber") || trim_result.eq_ignore_ascii_case("orange") {
        return Some(title_presets::LIGHTBAR_AMBER);
    }
    if trim_result.eq_ignore_ascii_case("magenta") || trim_result.eq_ignore_ascii_case("pink") {
        return Some(title_presets::LIGHTBAR_MAGENTA);
    }
    if trim_result.eq_ignore_ascii_case("white") {
        return Some(title_presets::LIGHTBAR_WHITE);
    }
    let hex = trim_result.strip_prefix('#').unwrap_or(trim_result);
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

/// A strong vibration on both triggers: full force on every zone. It stays
/// until the process ends, so a pad that takes it is easy to tell from one
/// that does not.
fn test_effect() -> Triggers {
    Triggers {
        left: zone_effect(0x21, 7, 0),
        right: zone_effect(0x21, 7, 0),
    }
}

/// Sends real the title's own PlayStation presets (left = heavy brake curve, right = rifle break).
fn title_demo_effect() -> Triggers {
    Triggers {
        left: title_presets::resistance(title_presets::VEH_BRAKE_HEAVY),
        right: title_presets::resistance(title_presets::RIFLE_SHOTGUN_SNIPER),
    }
}

/// Cleanly disables an adaptive trigger motor (DualSense mode `0x05`).
pub(super) const fn effect_off() -> Trigger {
    [0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
}

/// Encodes a 10-zone `Strength` array (`0` = zone inactive, `1..=8` = force)
/// into DualSense's 11-byte multi-position payload (`0x21` Feedback,
/// `0x25` Weapon, or `0x26` Vibration with `frequency_hz` at byte 9).
pub(super) fn encode_multi_position(
    chosen_mode: u8,
    strengths: [u8; 10],
    frequency_hz: u8,
) -> Trigger {
    let mut effect = [0u8; 11];
    let mut bit_mask = 0u16;
    let mut packed = 0u32;
    for (zone, &strength) in strengths.iter().enumerate() {
        if strength == 0 {
            continue;
        }
        bit_mask |= 1u16 << zone;
        let force = u32::from(strength.min(8) - 1);
        packed |= force << (3 * zone);
    }
    if bit_mask == 0 {
        return effect_off();
    }
    effect[0] = chosen_mode;
    effect[1] = (bit_mask & 0xFF) as u8;
    effect[2] = ((bit_mask >> 8) & 0x03) as u8;
    effect[3..7].copy_from_slice(&packed.to_le_bytes());
    effect[9] = frequency_hz;
    effect
}

/// Sony's uniform zone-bitmask form across all 10 zones (`force` in `0..=7`).
fn zone_effect(chosen_mode: u8, force: u8, frequency: u8) -> Trigger {
    let mut effect = [0u8; 11];
    effect[0] = chosen_mode;
    effect[1] = 0xFF; // zones 0..7
    effect[2] = 0x03; // zones 8..9
    let force = u32::from(force.min(7));
    let mut bit_pattern = 0u32;
    for zone in 0..10 {
        bit_pattern |= force << (3 * zone);
    }
    effect[3..7].copy_from_slice(&bit_pattern.to_le_bytes());
    effect[9] = frequency;
    effect
}

static HOOKED: std::sync::Mutex<Triggers> = std::sync::Mutex::new(Triggers {
    left: [0; 11],
    right: [0; 11],
});
static LEVELS: std::sync::Mutex<Triggers> = std::sync::Mutex::new(Triggers {
    left: [0; 11],
    right: [0; 11],
});

fn lock_triggers(slot: &'static std::sync::Mutex<Triggers>) -> Triggers {
    *slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The effects to send: the title's own effects (from the hook) when it
/// built any this frame, otherwise the trigger levels GameInput's
/// `SetRumble` carries.
pub(super) fn triggers() -> Triggers {
    if RELEASING.load(std::sync::atomic::Ordering::Acquire)
        || !Feedback::current().enabled()
        || !enabled()
    {
        return Triggers::default();
    }
    match trigger_setting() {
        TriggerSetting::Test => return test_effect(),
        TriggerSetting::Demo => return title_demo_effect(),
        _ => {}
    }
    use super::ps5_trigger::Intensity;

    static INTENSITY: std::sync::LazyLock<Intensity> = std::sync::LazyLock::new(|| {
        let value = env::var("VELO_DS_TRIGGER_STRENGTH").ok();
        Intensity::parse(value.as_deref()).unwrap_or_else(|| {
            tracing::warn!(value = value.as_deref().unwrap_or_default(), "VELO_DS_TRIGGER_STRENGTH: expected strong, medium, weak, off or 0-100; using strong");
            Intensity::Strong
        })
    });
    let effects = per_trigger(lock_triggers(&HOOKED), lock_triggers(&LEVELS));
    Triggers {
        left: ps5_trigger::scale_encoded(effects.left, *INTENSITY),
        right: ps5_trigger::scale_encoded(effects.right, *INTENSITY),
    }
}

/// Each trigger's effect: the title's own (from the hook) when it has one on
/// that trigger, else the level `SetRumble` carries for it. The title keeps
/// an effect until it changes or releases it, so an effect on one trigger
/// must not hide the other trigger's level.
fn per_trigger(assembled: Triggers, levels: Triggers) -> Triggers {
    let choice = |trigger: Trigger, level: Trigger| if trigger[0] != 0 { trigger } else { level };
    Triggers {
        left: choice(assembled.left, levels.left),
        right: choice(assembled.right, levels.right),
    }
}

/// Resolves the hardware report triggers from the previous sent state and the
/// newly desired state: if a previously active trigger (`mode != 0 && mode != 0x05`)
/// drops to zero, emit `effect_off()` (`0x05`) so the hardware releases it.
pub(super) fn resolve_trigger_transition(dispatched: Triggers, desired: Triggers) -> Triggers {
    let transition = |previous: Trigger, following: Trigger| -> Trigger {
        if following[0] != 0 {
            following
        } else if previous[0] != 0 && previous[0] != 0x05 {
            effect_off()
        } else {
            [0u8; 11]
        }
    };
    Triggers {
        left: transition(dispatched.left, desired.left),
        right: transition(dispatched.right, desired.right),
    }
}

/// The title's trigger levels from `SetRumble` (`params[2]`, `params[3]`).
pub(super) fn set_levels(feedback: Feedback, left: f32, right: f32) {
    if RELEASING.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let mut levels = LEVELS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !feedback.allows() {
        return;
    }
    *levels = Triggers {
        left: vibration(left),
        right: vibration(right),
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TriggerRumble {
    Vibrate,
    Wall,
    Off,
}

fn parse_trigger_rumble(contents: Option<&str>) -> TriggerRumble {
    let Some(value) = contents.map(str::trim) else {
        return TriggerRumble::Vibrate;
    };
    if value.eq_ignore_ascii_case("wall") {
        TriggerRumble::Wall
    } else if ["0", "off", "false", "none"]
        .iter()
        .any(|item| value.eq_ignore_ascii_case(item))
    {
        TriggerRumble::Off
    } else {
        TriggerRumble::Vibrate
    }
}

fn trigger_rumble() -> TriggerRumble {
    static RUMBLE: std::sync::LazyLock<TriggerRumble> = std::sync::LazyLock::new(|| {
        parse_trigger_rumble(env::var("VELO_DS_TRIGGER_RUMBLE").ok().as_deref())
    });
    *RUMBLE
}

/// Maps a scalar trigger rumble level (`0.0..=1.0`) to DualSense adaptive-trigger
/// vibration (`0x26`) with dynamic frequency (`28..=80` Hz), or `0x21` rigid wall
/// when `VELO_DS_TRIGGER_RUMBLE=wall`.
fn vibration(level: f32) -> Trigger {
    vibration_for_mode(level, trigger_rumble())
}

fn vibration_for_mode(level: f32, rumble: TriggerRumble) -> Trigger {
    if level <= 0.0 || rumble == TriggerRumble::Off {
        return [0u8; 11];
    }
    let clamped = level.clamp(0.0, 1.0);
    let force = (clamped * 7.0).round() as u8;
    // Preserve #875: never emit all-zones-enabled mode 0x26/0x21 with packed
    // force=0, which DualSense latches as resistance level 1.
    if force == 0 {
        return [0u8; 11];
    }
    if rumble == TriggerRumble::Wall {
        zone_effect(0x21, force, 0)
    } else {
        let freq = (28.0 + clamped * 52.0).round() as u8;
        zone_effect(0x26, force, freq)
    }
}

/// Where the title's `pad` class apply lives in the 1.0.2.1 image, and the
/// vtable slot that holds it (also the base vtable's slot 22).
#[cfg(windows)]
const APPLY_RVA: usize = 0xc16250;
#[cfg(windows)]
const APPLY_SLOT_RVA: usize = 0x65f1cf0;
/// Upper bound on the mapped image, for validating pointers the title passes.
#[cfg(windows)]
const IMAGE_MAX: usize = 0xb06c200;

/// The light bar colour the title's own effects asked for last (target 4 of
/// its effect objects: type 1 sets the colour from the bytes at +0x10, type 2
/// puts the default back), as the PS5 build shows it (police lights and the
/// like). `None`: the pad's
/// own colour, or `VELO_DS_LIGHTBAR`'s.
static TITLE_LIGHTBAR: std::sync::Mutex<Option<[u8; 3]>> = std::sync::Mutex::new(None);

/// The light bar to show: `VELO_DS_LIGHTBAR` when set, else the title's.
pub(super) fn lightbar() -> Option<[u8; 3]> {
    configured_lightbar().or_else(|| {
        *TITLE_LIGHTBAR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    })
}

/// The colour the PS5 build puts back with a type 2 effect on the light bar.
const LIGHTBAR_DEFAULT: [u8; 3] = [0, 0, 0x40];

/// Points the title's pad apply at [`apply_hook`], which forwards the effects
/// it builds and then runs the original, and installs the PS5 R2 vehicle notch
/// and rumble curve. Placed unless `VELO_DS_TRIGGERS=0` (or `VELO_DUALSENSE=0`
/// in auto mode), and only when the slot still holds the expected function.
/// Hooks activate automatically when a PlayStation pad is present at startup or
/// connects later, leaving Xbox controllers untouched while none is connected.
#[cfg(windows)]
pub(super) fn install_hook() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    CONNECTED_NOW.store(present(), Ordering::Release);
    if !hooks_enabled() {
        tracing::debug!("adaptive triggers: disabled (VELO_DS_TRIGGERS=0 or VELO_DUALSENSE=0)");
        return;
    }
    let active = enabled();
    let Some(base) = crate::runtime::main_image() else {
        return;
    };
    let size = crate::runtime::image_size(base);
    if APPLY_SLOT_RVA + std::mem::size_of::<usize>() > size {
        return;
    }
    let slot = (base + APPLY_SLOT_RVA) as *mut usize;
    let initial = base + APPLY_RVA;
    // SAFETY: the slot is in the mapped image's read-only data.
    if unsafe { std::ptr::read_volatile(slot) } != initial {
        tracing::debug!("adaptive triggers: the pad apply slot is not this build's");
        return;
    }
    let mut previous = 0;
    // SAFETY: the slot is inside the mapped image.
    if unsafe {
        VirtualProtect(
            slot.cast(),
            std::mem::size_of::<usize>(),
            PAGE_READWRITE,
            &mut previous,
        )
    } == 0
    {
        tracing::warn!("adaptive triggers: could not make the pad apply slot writable");
        return;
    }
    // SAFETY: writable now, and the original is called before it is replaced.
    unsafe { std::ptr::write_volatile(slot, apply_hook as *const () as usize) };
    // SAFETY: restore the page's protection.
    unsafe {
        VirtualProtect(
            slot.cast(),
            std::mem::size_of::<usize>(),
            previous,
            &mut previous,
        )
    };
    ORIGINAL.store(initial, Ordering::Release);
    if active {
        tracing::info!("adaptive triggers: forwarding the title's DualSense effects");
    } else {
        tracing::info!(
            "adaptive triggers: hooks ready in standby (will activate automatically when a PlayStation pad connects; VELO_DS_TRIGGERS=0 disables)"
        );
    }
    let log = env_flag("VELO_PAD_EFFECTS_LOG");
    // SAFETY: `base` is the mapped title image (`size` bytes) and title
    // code is not running yet.
    unsafe {
        velo_loader::vehicle_notch::install(base, size, log, active);
        velo_loader::ps5_rumble::install(base, size, active);
    }
}

#[cfg(windows)]
static ORIGINAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(windows)]
unsafe extern "system" fn apply_hook(
    padding: *mut std::ffi::c_void,
    list: *const std::ffi::c_void,
) -> u8 {
    use std::sync::atomic::Ordering;
    velo_loader::vehicle_notch::set_pad(padding as usize);
    let initial = ORIGINAL.load(Ordering::Acquire);
    if initial == 0 {
        return 0;
    }
    // SAFETY: the slot held this function until [`install_hook`] replaced it.
    let initial: unsafe extern "system" fn(*mut std::ffi::c_void, *const std::ffi::c_void) -> u8 =
        unsafe { std::mem::transmute(initial) };
    // SAFETY: forwarded from the title's call.
    let result = unsafe { initial(padding, list) };
    if enabled()
        && !RELEASING.load(Ordering::Acquire)
        && let Some(base) = crate::runtime::main_image()
    {
        let feedback = Feedback::current();
        // SAFETY: the list is the title's, and `capture` checks every pointer.
        unsafe { capture(base, list, feedback) };
    }
    result
}

/// Logs each effect kind and target the first time the title sends it.
#[cfg(windows)]
fn note_target(ty: i32, target: u32) {
    static SEEN: std::sync::Mutex<Vec<(i32, u32)>> = std::sync::Mutex::new(Vec::new());
    let mut visited = SEEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if visited.len() < 64 && !visited.contains(&(ty, target)) {
        visited.push((ty, target));
        tracing::info!(
            kind = ty,
            target,
            "adaptive triggers: first effect of this kind for this target (0/1 motors, 2 L2, 3 R2, 4 light bar)"
        );
    }
}

/// Reads the effect objects the title built and keeps the last one of each
/// trigger. The list is `{ pointer, count }` at `list`.
#[cfg(windows)]
unsafe fn capture(base: usize, list: *const std::ffi::c_void, feedback: Feedback) {
    // The title sends an effect when it changes, not every frame: a trigger
    // keeps its effect until the title sends another or releases it.
    if list.is_null() {
        return;
    }
    // SAFETY: the title passes this layout.
    let objects =
        unsafe { std::ptr::read_unaligned(list.cast::<*const *const std::ffi::c_void>()) };
    let total = unsafe { std::ptr::read_unaligned((list as *const u8).add(8).cast::<u32>()) };
    if objects.is_null() || total == 0 || total > 64 {
        return;
    }
    let in_image = |address: usize, size: usize| {
        address >= base && address.saturating_add(size) <= base.saturating_add(IMAGE_MAX)
    };
    let mut located = lock_triggers(&HOOKED);
    for index in 0..total as usize {
        // SAFETY: checked pointer array.
        let object = unsafe { std::ptr::read_unaligned(objects.add(index)) };
        // The objects are heap allocations; only their vtable and getter
        // have to be in the title image.
        if object.is_null() {
            continue;
        }
        // SAFETY: the object starts with its vtable.
        let vtable = unsafe { std::ptr::read_unaligned(object.cast::<usize>()) };
        if !in_image(vtable, 16) {
            continue;
        }
        // SAFETY: the type getter is the object's second vtable method.
        let getter = unsafe { std::ptr::read_unaligned((vtable as *const usize).add(1)) };
        if !in_image(getter, 1) {
            continue;
        }
        let getter: unsafe extern "system" fn(*const std::ffi::c_void) -> i32 =
            unsafe { std::mem::transmute(getter) };
        // SAFETY: a method of this object's vtable.
        let type_id = unsafe { getter(object) };
        // SAFETY: the object has its target at +8 and its values from +0x10.
        let target =
            unsafe { std::ptr::read_unaligned((object as *const u8).add(8).cast::<u32>()) };
        let values =
            unsafe { std::ptr::read_unaligned((object as *const u8).add(0x10).cast::<[u8; 16]>()) };
        note_target(type_id, target);
        // Targets: 0 and 1 the rumble motors (they reach the pad as rumble
        // already), 2 L2, 3 R2, 4 the light bar.
        if target == 4 {
            let colour = match type_id {
                1 => Some([values[0], values[1], values[2]]),
                2 => Some(LIGHTBAR_DEFAULT),
                _ => None,
            };
            if let Some(colour) = colour {
                *TITLE_LIGHTBAR
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(colour);
            }
            continue;
        }
        if !feedback.enabled() {
            continue;
        }
        let slot = match target {
            2 => &mut located.left,
            3 => &mut located.right,
            _ => continue,
        };
        let Some(effect) = ps5_trigger::decode(type_id, &values) else {
            continue;
        };
        // A release is no effect: the pad loop sends the pad its release.
        let raw_bytes = ps5_trigger::encode(effect);
        *slot = if raw_bytes[0] == 0x05 {
            [0; 11]
        } else {
            raw_bytes
        };
    }
    if feedback.enabled() {
        let mut hooked = HOOKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if feedback.allows() {
            *hooked = located;
        }
    }
}

/// The D-pad hat (low nibble of the first button byte): 0 up, clockwise in
/// eighths, 8 and above centred.
fn hat(value: u8) -> u32 {
    match value & 0xF {
        0 => UP,
        1 => UP | RIGHT,
        2 => RIGHT,
        3 => RIGHT | DOWN,
        4 => DOWN,
        5 => DOWN | LEFT,
        6 => LEFT,
        7 => LEFT | UP,
        _ => 0,
    }
}

/// Face buttons in the first button byte, the rest in the second and third
/// (the PS button and the mute button have no console pad button). Both pads
/// lay the three bytes out alike; the DualShock 4's Share is the
/// DualSense's Create.
const BUTTONS: [(usize, u8, u32); 11] = [
    (0, 0x10, X), // square
    (0, 0x20, A), // cross
    (0, 0x40, B), // circle
    (0, 0x80, Y), // triangle
    (1, 0x01, LEFT_SHOULDER),
    (1, 0x02, RIGHT_SHOULDER),
    (1, 0x10, VIEW), // create
    (1, 0x20, MENU), // options
    (1, 0x40, LEFT_STICK),
    (1, 0x80, RIGHT_STICK),
    (2, 0x02, VIEW), // touchpad click
];

/// The pad in one input report, `None` for a report of another kind.
/// `bluetooth`: the pad is connected over Bluetooth, where the DualSense's
/// full report is 0x31 (one byte further in) and 0x01 is the short report
/// the pad sends before it was asked for the full one. The DualShock 4's
/// 0x01 is the same report over USB and Bluetooth (buttons before the
/// triggers, as in the DualSense's short one), and its full Bluetooth report
/// 0x11 is that two bytes further in; 0x11 is never a USB report, so it
/// needs no transport.
pub(super) fn parse(padding: Sony, summary: &[u8], bluetooth: bool) -> Option<PadState> {
    // Offsets of the sticks (LX LY RX RY), the triggers (L2 R2) and the
    // three button bytes.
    let (sticks, triggers, buttons) = match (padding, summary.first()?, bluetooth) {
        (Sony::DualSense, 0x01, false) => (1, 5, 8),
        (Sony::DualSense, 0x31, true) => (2, 6, 9),
        (Sony::DualSense, 0x01, true) => (1, 8, 5),
        (Sony::DualShock4, 0x01, _) => (1, 8, 5),
        (Sony::DualShock4, 0x11, _) => (3, 10, 7),
        _ => return None,
    };
    if summary.len() < sticks + 4 || summary.len() < triggers + 2 || summary.len() < buttons + 3 {
        return None;
    }
    let raw_bytes = &summary[buttons..buttons + 3];
    // 0 to 255 with 128 centred; down is positive on the pad, up here.
    let axis = |number: u8| ((f32::from(number) - 127.5) / 127.5).clamp(-1.0, 1.0);
    Some(PadState {
        buttons: BUTTONS
            .iter()
            .filter(|&&(byte, bit_mask, _)| raw_bytes[byte] & bit_mask != 0)
            .fold(hat(raw_bytes[0]), |everything, &(_, _, bit)| {
                everything | bit
            }),
        left_trigger: f32::from(summary[triggers]) / 255.0,
        right_trigger: f32::from(summary[triggers + 1]) / 255.0,
        left_x: axis(summary[sticks]),
        left_y: -axis(summary[sticks + 1]),
        right_x: axis(summary[sticks + 2]),
        right_y: -axis(summary[sticks + 3]),
    })
}

/// Capacitive contacts are independent of the mechanical touchpad/VIEW click.
fn touchpad(category: Sony, summary: &[u8], bluetooth: bool) -> Fingers {
    let location = match (category, summary.first(), bluetooth) {
        (Sony::DualSense, Some(0x01), false) => 33,
        (Sony::DualSense, Some(0x31), true) => 34,
        _ => return [None; 2],
    };
    let Some(contacts) = summary.get(location..location + 8) else {
        return [None; 2];
    };
    array::from_fn(|finger| {
        let [identifier, x, xy, y] = contacts[finger * 4..finger * 4 + 4].try_into().unwrap();
        if identifier & 0x80 != 0 {
            return None;
        }
        let x = u16::from(x) | (u16::from(xy & 0x0f) << 8);
        let y = u16::from(xy >> 4) | (u16::from(y) << 4);
        Some(Finger {
            id: identifier & 0x7f,
            at: [
                (f32::from(x) / 1919.0).min(1.0),
                (f32::from(y) / 1079.0).min(1.0),
            ],
        })
    })
}

/// The Bluetooth address in a pairing feature report (0x09, the address at
/// 1..7 on both transports), `None` when it is too short or all zeros.
fn mac(pairing: &[u8]) -> Option<[u8; 6]> {
    let mac: [u8; 6] = pairing.get(1..7)?.try_into().ok()?;
    (mac != [0; 6]).then_some(mac)
}

/// The Bluetooth address in the serial number Windows gives a Bluetooth HID
/// device (twelve hex digits, the first byte first as the address is
/// written; separators allowed), in the pairing report's order (last byte
/// first), `None` for anything else. A DualShock 4 on Bluetooth has no
/// pairing report to ask, and without the address its USB twin is not
/// recognised: only that is lost when this reads nothing.
fn serial_mac(serial: &str) -> Option<[u8; 6]> {
    let digits: Vec<u8> = serial
        .bytes()
        .filter(|c| !matches!(c, b':' | b'-'))
        .map(|this_byte| char::from(this_byte).to_digit(16).map(|digit| digit as u8))
        .collect::<Option<_>>()?;
    if digits.len() != 12 {
        return None;
    }
    let mut mac = [0u8; 6];
    // Last byte first.
    for (byte, pair) in mac.iter_mut().rev().zip(digits.chunks(2)) {
        *byte = pair[0] << 4 | pair[1];
    }
    (mac != [0; 6]).then_some(mac)
}

/// The DualShock 4 adapter's report while no pad is paired with it: bit 2
/// of byte 31 of its 64-byte USB report, which a pad (wired or through the
/// adapter) leaves clear (as Linux's `hid-sony` reads it).
fn dongle_empty(summary: &[u8]) -> bool {
    summary.len() >= 64 && summary[0] == 0x01 && summary[31] & 0x04 != 0
}

/// CRC-32 (IEEE) as Sony's Bluetooth output reports carry it.
fn crc32(pieces: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for byte in pieces.iter().flat_map(|piece| piece.iter()) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// The output report that sets the motors (`low` the left, heavy one;
/// `high` the right, light one) and, on a DualSense, the adaptive-trigger
/// effects in `triggers`. Over Bluetooth the report is 78 bytes ending in
/// its CRC (seeded with 0xA2, the HID output header). Windows takes a write
/// as long as the device's longest output report (`length`, 547 bytes for
/// these pads over Bluetooth), so the report is padded with zeros to that
/// after the CRC, which stays at 74.
#[cfg(test)]
pub(super) fn rumble_report(
    padding: Sony,
    bluetooth: bool,
    length: usize,
    low: u16,
    high: u16,
    triggers: Triggers,
) -> Vec<u8> {
    rumble_report_with_lightbar(padding, bluetooth, length, low, high, triggers, None)
}

pub(super) fn rumble_report_with_lightbar(
    padding: Sony,
    bluetooth: bool,
    length: usize,
    low: u16,
    high: u16,
    triggers: Triggers,
    lightbar: Option<[u8; 3]>,
) -> Vec<u8> {
    output_report(
        padding,
        bluetooth,
        length,
        Some((low, high)),
        triggers,
        lightbar,
    )
}

/// The output report as [`rumble_report_with_lightbar`] builds it; with
/// `motors` `None` (haptics streaming) a DualSense report leaves the
/// compatible-vibration and haptics-select bits clear and its motors still,
/// so the pad stays in haptics mode and plays its actuators and speaker.
pub(super) fn output_report(
    padding: Sony,
    bluetooth: bool,
    length: usize,
    motors: Option<(u16, u16)>,
    triggers: Triggers,
    lightbar: Option<[u8; 3]>,
) -> Vec<u8> {
    let haptics_mode = padding == Sony::DualSense && motors.is_none();
    let (low, high) = motors.unwrap_or_default();
    let (low, high) = ((low >> 8) as u8, (high >> 8) as u8);
    let minimum_usb = if padding == Sony::DualSense && lightbar.is_some() {
        48
    } else {
        32
    };
    let mut r = vec![
        0u8;
        if bluetooth {
            78
        } else {
            length.max(minimum_usb)
        }
    ];
    // Where the part both transports share (flags, then the motors) starts.
    let common = match (padding, bluetooth) {
        (Sony::DualSense, false) => {
            r[0] = 0x02;
            1
        }
        (Sony::DualSense, true) => {
            r[0] = 0x31;
            r[1] = 0x00; // sequence 0
            r[2] = 0x10; // the tag Sony's driver sends
            3
        }
        (Sony::DualShock4, false) => {
            r[0] = 0x05;
            1
        }
        (Sony::DualShock4, true) => {
            r[0] = 0x11;
            r[1] = 0xC0; // a HID report, with a CRC
            3
        }
    };
    // DualSense: compatible vibration and haptics select, plus the triggers
    // that carry an effect. DualShock 4: motors, plus RGB light bar when set.
    r[common] = match padding {
        Sony::DualSense if haptics_mode => 0x00,
        Sony::DualSense => 0x03,
        Sony::DualShock4 => 0x01,
    };
    let motors = match padding {
        Sony::DualSense => common + 2,
        Sony::DualShock4 => common + 3,
    };
    r[motors] = high;
    r[motors + 1] = low;
    match padding {
        Sony::DualSense => {
            if triggers.right[0] != 0 {
                r[common] |= 0x04;
                r[common + 10..common + 21].copy_from_slice(&triggers.right);
            }
            if triggers.left[0] != 0 {
                r[common] |= 0x08;
                r[common + 21..common + 32].copy_from_slice(&triggers.left);
            }
            if let Some([red, green, blue]) = lightbar
                && r.len() > common + 46
            {
                // DS_OUTPUT_VALID_FLAG1_LIGHTBAR_CONTROL_ENABLE (0x04)
                r[common + 1] |= 0x04;
                r[common + 38] |= 0x02; // lightbar setup enable
                r[common + 41] = 0x02; // enable LEDs immediately
                r[common + 44] = red;
                r[common + 45] = green;
                r[common + 46] = blue;
            }
        }
        Sony::DualShock4 => {
            if let Some([red, green, blue]) = lightbar
                && r.len() > common + 7
            {
                // DS4_OUTPUT_VALID_FLAG0_LED (0x02): RGB at common+5..=common+7
                // (USB bytes 6..=8, Bluetooth bytes 8..=10).
                r[common] |= 0x02;
                r[common + 5] = red;
                r[common + 6] = green;
                r[common + 7] = blue;
            }
        }
    }
    if bluetooth {
        let crc = crc32(&[&[0xA2], &r[..74]]);
        r[74..].copy_from_slice(&crc.to_le_bytes());
        r.resize(length.max(78), 0);
    }
    r
}

/// Signed actuator samples in one Bluetooth haptics report: 32 stereo frames
/// at 3 kHz, left first.
pub(super) const HAPTICS_SAMPLES: usize = 64;

/// The Bluetooth DualSense haptics report (0x32, 142 bytes ending in its
/// CRC): a control packet with a running `counter`, then the samples; padded
/// to `length`. The layout is Sdore's SAxense research.
pub(super) fn haptics_report(
    counter: u8,
    samples: &[i8; HAPTICS_SAMPLES],
    length: usize,
) -> Vec<u8> {
    let mut r = vec![0u8; 142];
    r[0] = 0x32;
    r[1] = counter << 4;
    r[2..11].copy_from_slice(&[0x91, 7, 0xFE, 0, 0, 0, 0, 0xFF, counter]);
    r[11] = 0x92;
    r[12] = HAPTICS_SAMPLES as u8;
    for (destination, &sample) in r[13..].iter_mut().zip(samples) {
        *destination = sample as u8;
    }
    let crc = crc32(&[&[0xA2], &r[..138]]);
    r[138..142].copy_from_slice(&crc.to_le_bytes());
    r.resize(length.max(142), 0);
    r
}

/// Builds the shutdown output report sent when the game exits: stops both
/// rumble motors, explicitly releases both DualSense adaptive triggers (`0x05`),
/// and optionally restores the default light bar colour if the title changed it.
pub(super) fn release_report(
    padding: Sony,
    bluetooth: bool,
    length: usize,
    reset_lightbar: bool,
) -> Vec<u8> {
    rumble_report_with_lightbar(
        padding,
        bluetooth,
        length,
        0,
        0,
        Triggers {
            left: effect_off(),
            right: effect_off(),
        },
        reset_lightbar.then_some(LIGHTBAR_DEFAULT),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AudioPath {
    Jack,
    Speaker,
}

pub(super) fn audio_path(speaker_live: bool, headphones: bool) -> AudioPath {
    if speaker_live && !headphones {
        AudioPath::Speaker
    } else {
        AudioPath::Jack
    }
}

/// Whether a wired DualSense should receive an explicit audio-path output report.
/// Starts with `sent = None` so the first report always sets the controller's hardware
/// audio path (forcing `AudioPath::Jack` when `VELO_DS_SPEAKER=0`, even if a previous
/// session left the pad routed to its internal speaker — #163).
pub(super) fn should_send_audio_path(
    wired_dualsense: bool,
    dispatched: Option<AudioPath>,
    desired: AudioPath,
) -> bool {
    wired_dualsense && dispatched != Some(desired)
}

pub(super) fn with_audio_path(
    summary: &mut [u8],
    padding: Sony,
    bluetooth: bool,
    file_path: AudioPath,
) {
    const COMMON: usize = 1;
    const VOLUME: usize = COMMON + 5;
    const CONTROL: usize = COMMON + 7;
    const CONTROL2: usize = COMMON + 37;
    const AUDIO_CONTROL_ENABLE: u8 = 0x80;
    const SPEAKER_VOLUME_ENABLE: u8 = 0x20;
    const AUDIO_CONTROL2_ENABLE: u8 = 0x80;
    const SPEAKER_VOLUME: u8 = 0x64;
    const SPEAKER_OUTPUT_PATH: u8 = 3 << 4;
    const SPEAKER_PREAMP: u8 = 0x02;
    if padding != Sony::DualSense || bluetooth || summary.first() != Some(&0x02) {
        return;
    }
    if summary.len() <= CONTROL2 {
        return;
    }
    summary[COMMON] |= AUDIO_CONTROL_ENABLE;
    match file_path {
        AudioPath::Speaker => {
            summary[COMMON] |= SPEAKER_VOLUME_ENABLE;
            summary[VOLUME] = SPEAKER_VOLUME;
            summary[CONTROL] = SPEAKER_OUTPUT_PATH;
            summary[COMMON + 1] |= AUDIO_CONTROL2_ENABLE;
            summary[CONTROL2] = SPEAKER_PREAMP;
        }
        AudioPath::Jack => summary[CONTROL] = 0,
    }
}

pub(super) fn headphones_in(padding: Sony, summary: &[u8], bluetooth: bool) -> bool {
    let location = match (padding, summary.first(), bluetooth) {
        (Sony::DualSense, Some(0x01), false) => 54,
        (Sony::DualSense, Some(0x31), true) => 55,
        _ => return false,
    };
    summary
        .get(location)
        .is_some_and(|status| status & 0x01 != 0)
}

#[cfg(windows)]
pub(super) use host::{BluetoothHaptics, fingers, hid_paths, pads, rumble, stop_rumble};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    Auto,
    Both,
}

fn parse_dualsense_mode(contents: Option<&str>) -> Mode {
    let Some(value) = contents.map(str::trim) else {
        return Mode::Auto;
    };
    if value == "0"
        || value.eq_ignore_ascii_case("off")
        || value.eq_ignore_ascii_case("false")
        || value.eq_ignore_ascii_case("no")
    {
        return Mode::Off;
    }
    if value == "1" {
        return Mode::Both;
    }
    Mode::Auto
}

/// `VELO_DUALSENSE`, named before the DualShock 4 was read and kept for
/// both: 0 reads no PlayStation pad, 1 reads them beside XInput's pads, and
/// anything else only while XInput lists none.
#[cfg(windows)]
pub(super) fn mode() -> Mode {
    static MODE: std::sync::LazyLock<Mode> = std::sync::LazyLock::new(|| {
        parse_dualsense_mode(env::var("VELO_DUALSENSE").ok().as_deref())
    });
    *MODE
}

/// Whether a PlayStation pad (DualSense, DualSense Edge or DualShock 4) is
/// connected, read from the HID device paths alone, without opening one:
/// the runner draws PlayStation prompts at the start when it is (unless
/// `VELO_PROMPTS=xbox`).
/// None with `VELO_DUALSENSE=0`, which reads no PlayStation pad.
#[cfg(windows)]
pub(super) fn present() -> bool {
    mode() != Mode::Off
        && hid_paths()
            .iter()
            .any(|file_path| in_path(&String::from_utf16_lossy(file_path)).is_some())
}

/// The PlayStation pad a HID device path names by its vendor and product
/// id: `vid_054c&pid_0ce6` on USB, `vid&0002054c_pid&0ce6` on Bluetooth.
pub(super) fn in_path(file_path: &str) -> Option<Sony> {
    let file_path = file_path.to_ascii_lowercase();
    let hex = |lookup_key: &str| -> Option<u16> {
        let location = file_path.find(lookup_key)? + lookup_key.len();
        u16::from_str_radix(file_path.get(location..location + 4)?, 16).ok()
    };
    let vendor = hex("vid_").or_else(|| hex("vid&0002"))?;
    let product = hex("pid_").or_else(|| hex("pid&"))?;
    Sony::of(vendor, product)
}

/// XInput does not identify the corresponding physical HID device. Prefer
/// it in automatic mode. If both sources are requested, retain the slot of
/// every connected HID pad unless that slot has been claimed by XInput.
#[cfg(test)]
pub(super) fn slots(
    chosen_mode: Mode,
    mut xinput: [Option<PadState>; super::PADS],
    assigned: &mut [Option<u64>; super::PADS],
    hid: impl FnOnce() -> Vec<(u64, PadState)>,
) -> [Option<PadState>; super::PADS] {
    if chosen_mode == Mode::Off || chosen_mode == Mode::Auto && xinput.iter().any(Option::is_some) {
        assigned.fill(None);
        return xinput;
    }
    let pads = hid();
    for (slot, holder) in xinput.iter_mut().zip(assigned.iter_mut()) {
        if slot.is_none()
            && let Some((_, current_state)) = pads
                .iter()
                .find(|(identifier, _)| Some(*identifier) == *holder)
        {
            *slot = Some(*current_state);
        } else {
            *holder = None;
        }
    }
    for (identifier, current_state) in pads {
        if assigned.contains(&Some(identifier)) {
            continue;
        }
        let Some(slot) = xinput.iter().position(Option::is_none) else {
            break;
        };
        xinput[slot] = Some(current_state);
        assigned[slot] = Some(identifier);
    }
    xinput
}

#[cfg(windows)]
mod host {
    use super::super::haptics;
    use super::super::touchpad::Fingers;
    use std::mem;
    use std::ptr;
    use std::slice;
    use std::sync::MutexGuard;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Condvar, LazyLock, Mutex, PoisonError};
    use std::thread;
    use std::thread::Builder;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    };
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData,
        HidD_GetAttributes, HidD_GetFeature, HidD_GetHidGuid, HidD_GetPreparsedData,
        HidD_GetSerialNumberString, HidP_GetCaps,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::IO::{
        CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
    };
    use windows_sys::Win32::System::Threading::CreateEventW;

    use super::{
        AudioPath, CONNECTED_NOW, DONGLE, PadState, RELEASING, SONY, Sony, Triggers, audio_path,
        clear_effects, dongle_empty, effect_off, enabled, headphones_in, lightbar, mac,
        output_report, parse, release_report, resolve_trigger_transition,
        rumble_report_with_lightbar, serial_mac, should_send_audio_path, sync_active_hooks,
        touchpad, triggers, with_audio_path,
    };

    /// How often to look for newly connected pads.
    const SCAN: Duration = Duration::from_secs(2);

    /// A pad in full-report mode sends reports all the time (hundreds a
    /// second); this long without one and we ask it whether it is still
    /// there. Over Bluetooth Windows can keep the device after the pad is
    /// switched off or out of range, and a read then waits for ever.
    const QUIET_MS: u32 = 500;

    /// The longest a reader waits for a rumble report to go out before it
    /// gives up on it and reads on.
    const WRITE_MS: u32 = 100;

    struct Pad {
        /// This connection's: a pad that reconnects gets a new one.
        id: u64,
        /// The open HID handle (`HANDLE` as `usize`); valid while listed in [`PADS`].
        handle: usize,
        path: Vec<u16>,
        /// The pad's Bluetooth address, the same over USB and Bluetooth:
        /// one pad seen through both is opened once.
        mac: Option<[u8; 6]>,
        /// `None` until the first report, and while the pad is silent.
        state: Option<PadState>,
        fingers: Fingers,
        /// The motor speeds (low, high) the title asked for last; the
        /// reader sends them when they change.
        rumble: (u16, u16),
        /// Set by the reader once it leaves the read loop to send its final
        /// exit release report, so a retry cancel cannot abort that write.
        releasing: bool,
        bluetooth_dualsense: bool,
    }

    /// The open pads, in the order they were found.
    static PADS: Mutex<Vec<Pad>> = Mutex::new(Vec::new());
    /// Notified whenever a pad reader finishes releasing and leaves [`PADS`].
    static RELEASED: Condvar = Condvar::new();

    fn lock() -> MutexGuard<'static, Vec<Pad>> {
        PADS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Paths found to be a pad already open over its other transport, with
    /// its address: not opened again on every scan (two feature reports
    /// and a log line each time) while that pad stays open.
    static TWINS: Mutex<Vec<(Vec<u16>, [u8; 6])>> = Mutex::new(Vec::new());

    /// The open pads' latest states with their connection ids, oldest
    /// connection first, without the pads that are silent or yet to report;
    /// the first call starts looking for them.
    pub(in super::super) fn pads() -> Vec<(u64, PadState)> {
        static STARTED: LazyLock<()> = LazyLock::new(|| {
            thread::spawn(|| {
                while !RELEASING.load(Ordering::Acquire) {
                    scan();
                    thread::sleep(SCAN);
                }
            });
        });
        LazyLock::force(&STARTED);
        lock()
            .iter()
            .filter_map(|padding| Some((padding.id, padding.state?)))
            .collect()
    }

    pub(in super::super) fn fingers(identifier: u64) -> Fingers {
        lock()
            .iter()
            .find(|padding| padding.id == identifier && padding.state.is_some())
            .map_or([None; 2], |padding| padding.fingers)
    }

    /// Asks pad `id` (a connection id from [`pads`]) to run its motors at
    /// these speeds; its reader sends them with the next report. A pad that
    /// went away is ignored.
    pub(in super::super) fn rumble(identifier: u64, low: u16, high: u16) {
        if let Some(padding) = lock().iter_mut().find(|padding| padding.id == identifier) {
            padding.rumble = (low, high);
        }
    }

    /// Stops rumble motors and releases DualSense adaptive triggers (`0x05`) on
    /// every open PlayStation pad before the process exits (#718, #875). Safe
    /// and idempotent when called repeatedly or before the PlayStation HID
    /// backend was ever initialized (does not start the scan thread). Cancels
    /// pending HID reads so each reader writes its release report immediately,
    /// and waits up to 250 ms for the writes to finish.
    pub(in super::super) fn stop_rumble() -> bool {
        RELEASING.store(true, Ordering::Release);
        CONNECTED_NOW.store(false, Ordering::Release);
        sync_active_hooks();
        clear_effects();
        let deadline = Instant::now() + Duration::from_millis(250);
        let mut pads = lock();
        if pads.is_empty() {
            return false;
        }
        let cancel_waiting = |pads: &mut Vec<Pad>| {
            for padding in pads.iter_mut() {
                padding.rumble = (0, 0);
                if !padding.releasing {
                    // SAFETY: `pad.handle` stays open until `read` removes it from `PADS`.
                    unsafe { CancelIoEx(padding.handle as HANDLE, ptr::null()) };
                }
            }
        };
        cancel_waiting(&mut pads);
        while !pads.is_empty() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let step = left.min(Duration::from_millis(50));
            let (lock_guard, wait_result) = RELEASED
                .wait_timeout(pads, step)
                .unwrap_or_else(PoisonError::into_inner);
            pads = lock_guard;
            if wait_result.timed_out() && !pads.is_empty() {
                // Covers a reader that entered `ReadFile` just after the first cancel.
                cancel_waiting(&mut pads);
            }
        }
        true
    }

    /// Removes pad `id` from [`PADS`], updates [`CONNECTED_NOW`], wakes any
    /// waiting [`stop_rumble`] call, and deactivates PS5-only hooks when no
    /// PlayStation pad remains connected.
    pub(super) fn on_pad_disconnected(identifier: u64) {
        let any_open = {
            let mut pads = lock();
            pads.retain(|padding| padding.id != identifier);
            let any = !pads.is_empty();
            CONNECTED_NOW.store(any, Ordering::Release);
            RELEASED.notify_all();
            any
        };
        if !any_open {
            sync_active_hooks();
            if !enabled() {
                clear_effects();
            }
        }
    }

    #[cfg(test)]
    pub(super) fn insert_test_pad(identifier: u64, releasing: bool) {
        lock().push(Pad {
            id: identifier,
            handle: 0,
            path: Vec::new(),
            mac: None,
            state: None,
            fingers: [None; 2],
            rumble: (0x8000, 0x4000),
            releasing,
            bluetooth_dualsense: false,
        });
        CONNECTED_NOW.store(true, Ordering::Release);
        sync_active_hooks();
    }

    /// Windows sizes each report buffer for its top-level HID collection.
    /// The calibration and pairing reports use the same feature buffer; an
    /// output report is written as long as `output`, 0 when the pad
    /// declares none (then it does not rumble).
    struct Reports {
        input: Vec<u8>,
        feature: Vec<u8>,
        output: usize,
    }

    impl Reports {
        fn for_device(raw_handle: HANDLE) -> Option<Self> {
            let mut payload = 0;
            // SAFETY: the device is open and the output is writable.
            if !unsafe { HidD_GetPreparsedData(raw_handle, &mut payload) } {
                return None;
            }
            let mut capabilities = HIDP_CAPS::default();
            // SAFETY: `data` was obtained above and is released after its last use.
            let status = unsafe { HidP_GetCaps(payload, &mut capabilities) };
            unsafe { HidD_FreePreparsedData(payload) };
            if status != HIDP_STATUS_SUCCESS
                || capabilities.InputReportByteLength == 0
                || capabilities.FeatureReportByteLength == 0
            {
                return None;
            }
            Some(Self {
                input: vec![0; usize::from(capabilities.InputReportByteLength)],
                feature: vec![0; usize::from(capabilities.FeatureReportByteLength)],
                output: usize::from(capabilities.OutputReportByteLength),
            })
        }
    }

    /// Feature report `id` into `buffer` (its first byte), `false` when the
    /// pad did not answer. A round trip to the pad, so over Bluetooth it also
    /// tells whether the pad is still there.
    fn feature(raw_handle: HANDLE, identifier: u8, buffer: &mut [u8]) -> bool {
        buffer.fill(0);
        buffer[0] = identifier;
        // SAFETY: the buffer is as long as we say.
        unsafe { HidD_GetFeature(raw_handle, buffer.as_mut_ptr().cast(), buffer.len() as u32) }
    }

    /// Asks for the calibration report: it switches a pad on Bluetooth to
    /// full reports (DualSense 0x31, DualShock 4 0x11), again after it
    /// reconnected; over USB it changes nothing. `false` when the pad did
    /// not answer.
    fn full_reports(raw_handle: HANDLE, padding: Sony, buffer: &mut [u8]) -> bool {
        feature(raw_handle, padding.full_reports_feature(), buffer)
    }

    /// The pad's Bluetooth address, `None` when it does not tell: from its
    /// pairing report, or for a DualShock 4 on Bluetooth (no pairing report
    /// there) from the serial number Windows gives the device.
    fn address(
        raw_handle: HANDLE,
        padding: Sony,
        bluetooth: bool,
        buffer: &mut [u8],
    ) -> Option<[u8; 6]> {
        if padding == Sony::DualShock4 && bluetooth {
            let mut serial = [0u16; 128];
            // SAFETY: the buffer is as long as we say, in bytes.
            let succeeded = unsafe {
                HidD_GetSerialNumberString(
                    raw_handle,
                    serial.as_mut_ptr().cast(),
                    size_of_val(&serial) as u32,
                )
            };
            let finish = serial
                .iter()
                .position(|&this_serial| this_serial == 0)
                .unwrap_or(serial.len());
            return succeeded
                .then(|| serial_mac(&String::from_utf16_lossy(&serial[..finish])))
                .flatten();
        }
        feature(raw_handle, padding.pairing_feature(), buffer)
            .then(|| mac(buffer))
            .flatten()
    }

    /// Writes one output report, waiting at most [`WRITE_MS`] for it;
    /// `false` when it did not go out (the reader then notices a pad that
    /// went away on its own).
    fn write(raw_handle: HANDLE, event: HANDLE, summary: &[u8]) -> bool {
        // SAFETY: plain data; only the event is set.
        let mut overlapped: OVERLAPPED = unsafe { mem::zeroed() };
        overlapped.hEvent = event;
        let mut put = 0;
        // SAFETY: the report and `overlapped` outlive the write: every way
        // out below waits for it to end first.
        let started = unsafe {
            WriteFile(
                raw_handle,
                summary.as_ptr(),
                summary.len() as u32,
                ptr::null_mut(),
                &mut overlapped,
            )
        };
        // SAFETY: plain query.
        if started == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
            return false;
        }
        // SAFETY: the write started above.
        if unsafe { GetOverlappedResultEx(raw_handle, &overlapped, &mut put, WRITE_MS, 0) } != 0 {
            return true;
        }
        // SAFETY: cancel the write and wait for it to end, so nothing reads
        // the report once we return.
        unsafe {
            CancelIoEx(raw_handle, &overlapped);
            GetOverlappedResult(raw_handle, &overlapped, &mut put, 1);
        }
        false
    }

    /// A Bluetooth DualSense's own write handle for haptics reports, apart
    /// from its reader's.
    pub(in super::super) struct BluetoothHaptics {
        id: u64,
        handle: HANDLE,
        event: HANDLE,
        length: usize,
    }

    impl BluetoothHaptics {
        /// The first open Bluetooth DualSense, opened again for writing.
        pub(in super::super) fn open() -> Option<BluetoothHaptics> {
            if RELEASING.load(Ordering::Acquire) {
                return None;
            }
            let (identifier, file_path) = lock()
                .iter()
                .find(|padding| padding.bluetooth_dualsense && !padding.releasing)
                .map(|padding| (padding.id, padding.path.clone()))?;
            let (raw_handle, reports, _, _) = open(&file_path)?;
            let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
            if event.is_null() || reports.output == 0 {
                unsafe {
                    if !event.is_null() {
                        CloseHandle(event);
                    }
                    CloseHandle(raw_handle);
                }
                return None;
            }
            Some(BluetoothHaptics {
                id: identifier,
                handle: raw_handle,
                event,
                length: reports.output,
            })
        }

        pub(in super::super) fn length(&self) -> usize {
            self.length
        }

        pub(in super::super) fn send(&self, summary: &[u8]) -> bool {
            write(self.handle, self.event, summary)
        }

        pub(in super::super) fn connected(&self) -> bool {
            !RELEASING.load(Ordering::Acquire)
                && lock()
                    .iter()
                    .any(|padding| padding.id == self.id && !padding.releasing)
        }
    }

    impl Drop for BluetoothHaptics {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.event);
                CloseHandle(self.handle);
            }
        }
    }

    /// Opens the pads not open yet, each with a reader thread.
    fn scan() {
        if RELEASING.load(Ordering::Acquire) {
            return;
        }
        let paths = hid_paths();
        {
            let pads = lock();
            // A twin whose pad went away is opened again: over USB, say,
            // after the Bluetooth link dropped with the cable still in.
            TWINS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|(file_path, mac)| {
                    paths.contains(file_path)
                        && pads.iter().any(|padding| padding.mac == Some(*mac))
                });
        }
        for path in paths {
            if RELEASING.load(Ordering::Acquire) {
                return;
            }
            // Cheap filter before opening anything: Sony's vendor id is in
            // the path, as `vid_054c` (USB) or `vid&0002054c` (Bluetooth).
            let lower = String::from_utf16_lossy(&path).to_ascii_lowercase();
            if !lower.contains("054c") {
                continue;
            }
            if lock().iter().any(|padding| padding.path == path)
                || TWINS
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .any(|(twin, _)| *twin == path)
            {
                continue;
            }
            let Some((raw_handle, mut reports, pad, dongle)) = open(&path) else {
                continue;
            };
            // The Bluetooth HID service in the path; reports longer than USB's
            // 64 bytes are Bluetooth's too.
            let bluetooth = lower.contains("{00001124-") || reports.input.len() > 64;
            let link = Link {
                pad,
                dongle,
                bluetooth,
            };
            let name = pad.name();
            // A paired pad that is switched off can still be listed over
            // Bluetooth, and the DualShock 4 adapter without a pad: it does
            // not answer.
            if !full_reports(raw_handle, pad, &mut reports.feature) {
                tracing::debug!(path = %lower, pad = name, "PlayStation pad listed but not answering");
                // SAFETY: just opened, nothing else has it.
                unsafe { CloseHandle(raw_handle) };
                continue;
            }
            let mac = address(raw_handle, pad, bluetooth, &mut reports.feature);
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let raw_value = raw_handle as usize;
            let identifier = {
                let mut pads = lock();
                if RELEASING.load(Ordering::Acquire) {
                    None
                } else {
                    let twin = mac.is_some() && pads.iter().any(|padding| padding.mac == mac);
                    (!twin).then(|| {
                        let add = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                        pads.push(Pad {
                            id: add,
                            handle: raw_value,
                            path: path.clone(),
                            mac,
                            state: None,
                            fingers: [None; 2],
                            rumble: (0, 0),
                            releasing: false,
                            bluetooth_dualsense: pad == Sony::DualSense
                                && bluetooth
                                && reports.output > 0,
                        });
                        add
                    })
                }
            };
            let Some(identifier) = identifier else {
                if !RELEASING.load(Ordering::Acquire) {
                    tracing::info!(path = %lower, pad = name, bluetooth, "PlayStation pad already open over the other transport");
                    if let Some(mac) = mac {
                        TWINS
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push((path, mac));
                    }
                }
                // SAFETY: just opened, nothing else has it.
                unsafe { CloseHandle(raw_handle) };
                continue;
            };
            tracing::info!(path = %lower, pad = name, bluetooth, "PlayStation pad connected");
            let was_connected = CONNECTED_NOW.swap(true, Ordering::AcqRel);
            sync_active_hooks();
            haptics::on_playstation_connected();
            if !was_connected && enabled() {
                tracing::info!(
                    "PlayStation pad active: DualSense adaptive triggers, light bar, R2 notch, and PS5 rumble curve enabled"
                );
            }
            if let Err(error) = Builder::new()
                .name("PlayStation pad reader".into())
                .spawn(move || read(raw_value as HANDLE, identifier, link, reports))
            {
                on_pad_disconnected(identifier);
                // SAFETY: just opened, and no reader has it.
                unsafe { CloseHandle(raw_handle) };
                tracing::warn!(%error, "could not start a PlayStation pad reader");
            }
        }
        // If a paired-but-asleep Bluetooth pad was listed at startup without
        // answering, keep `CONNECTED_NOW` synced to actually open pads so Xbox
        // controllers keep their stock rumble curve while no PS pad is awake.
        let any_open = !lock().is_empty();
        if CONNECTED_NOW.swap(any_open, Ordering::AcqRel) != any_open {
            sync_active_hooks();
        }
    }

    /// What a reader needs to know about its pad.
    #[derive(Clone, Copy)]
    struct Link {
        pad: Sony,
        /// The DualShock 4 adapter, which reports while no pad is paired.
        dongle: bool,
        bluetooth: bool,
    }

    /// Reads reports until the pad goes away, then forgets it. Between
    /// reports it sends the pad the motor speeds the title asked for, when
    /// they changed: here rather than on the title's thread, which a write
    /// to a pad that went quiet would hold up.
    fn read(raw_handle: HANDLE, identifier: u64, link: Link, mut reports: Reports) {
        let Link {
            pad: kind,
            dongle,
            bluetooth,
        } = link;
        // Sets the state, and tells the motor speeds the title wants.
        let set = |current_state: Option<PadState>, fingers| {
            super::super::host::late_hid(identifier, current_state.as_ref());
            lock()
                .iter_mut()
                .find(|padding| padding.id == identifier)
                .map(|padding| {
                    padding.state = current_state;
                    padding.fingers = fingers;
                    padding.rumble
                })
        };
        // SAFETY: unnamed manual-reset events; no security attributes.
        let (event, wrote) = unsafe {
            (
                CreateEventW(ptr::null(), 1, 0, ptr::null()),
                CreateEventW(ptr::null(), 1, 0, ptr::null()),
            )
        };
        // The speeds and effects the pad was sent last (a new connection's
        // motors are still) and the ones the title wants.
        let (mut dispatched, mut desired) = ((0, 0), (0, 0));
        // A pad keeps the last trigger effect it was sent (a run that ended,
        // or crashed, with one set leaves it stiff); as if one were set, so
        // the first report releases both triggers.
        let mut sent_triggers = Triggers {
            left: [0xFF; 11],
            right: [0xFF; 11],
        };
        let mut sent_lightbar: Option<[u8; 3]> = None;
        let mut sent_path: Option<AudioPath> = None;
        let mut sent_haptics_mode: Option<bool> = None;
        let mut headphones = false;
        let wired_dualsense = kind == Sony::DualSense && !bluetooth;
        let mut write_failed = false;
        // Clear any leftover adaptive-trigger resistance from a previous
        // session before the title sets new effects (#1285).
        release_adaptive_triggers(raw_handle, wrote, kind, bluetooth, reports.output);
        let why = 'pad: loop {
            if RELEASING.load(Ordering::Acquire) {
                break 'pad "exiting";
            }
            if event.is_null() {
                break 'pad "no event";
            }
            let wanted_triggers = triggers();
            let lightbar = lightbar();
            let need_lightbar = lightbar.is_some() && lightbar != sent_lightbar;
            let wanted_path = if wired_dualsense {
                audio_path(haptics::speaker_live(), headphones)
            } else {
                AudioPath::Jack
            };
            let need_path = should_send_audio_path(wired_dualsense, sent_path, wanted_path);
            let haptics_mode = kind == Sony::DualSense && haptics::streaming(bluetooth);
            if haptics_mode {
                haptics::set_motors(desired);
            } else if sent_haptics_mode == Some(true) {
                haptics::set_motors((0, 0));
            }
            let need_mode = sent_haptics_mode != Some(haptics_mode);
            if (desired != dispatched
                || wanted_triggers != sent_triggers
                || need_lightbar
                || need_path
                || need_mode)
                && reports.output > 0
                && !wrote.is_null()
            {
                let outgoing_triggers = resolve_trigger_transition(sent_triggers, wanted_triggers);
                dispatched = desired;
                sent_triggers = wanted_triggers;
                sent_lightbar = lightbar;
                sent_haptics_mode = Some(haptics_mode);
                let mut summary = output_report(
                    kind,
                    bluetooth,
                    reports.output,
                    (!haptics_mode).then_some(desired),
                    outgoing_triggers,
                    lightbar,
                );
                if need_path {
                    with_audio_path(&mut summary, kind, bluetooth, wanted_path);
                    sent_path = Some(wanted_path);
                    tracing::info!(
                        speaker = wanted_path == AudioPath::Speaker,
                        headphones,
                        "PlayStation pad audio: channels 1 and 2 to the {}",
                        match wanted_path {
                            AudioPath::Speaker => "speaker",
                            AudioPath::Jack => "headphone jack",
                        }
                    );
                }
                if !write(raw_handle, wrote, &summary)
                    && !write_failed
                    && !RELEASING.load(Ordering::Acquire)
                {
                    write_failed = true;
                    tracing::info!(
                        pad = kind.name(),
                        bluetooth,
                        "a PlayStation pad rumble report did not go out"
                    );
                }
            }
            if RELEASING.load(Ordering::Acquire) {
                break 'pad "exiting";
            }
            // SAFETY: plain data; only the event is set.
            let mut overlapped: OVERLAPPED = unsafe { mem::zeroed() };
            overlapped.hEvent = event;
            let mut actual = 0;
            // SAFETY: the buffer and `overlapped` outlive the read: every way
            // out below waits for it to end first.
            let started = unsafe {
                ReadFile(
                    raw_handle,
                    reports.input.as_mut_ptr(),
                    reports.input.len() as u32,
                    ptr::null_mut(),
                    &mut overlapped,
                )
            };
            // SAFETY: plain query.
            if started == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
                break 'pad if RELEASING.load(Ordering::Acquire) {
                    "exiting"
                } else {
                    "read failed"
                };
            }
            loop {
                // SAFETY: the read started above.
                let finished = unsafe {
                    GetOverlappedResultEx(raw_handle, &overlapped, &mut actual, QUIET_MS, 0)
                };
                if finished != 0 {
                    if actual == 0 {
                        break 'pad "read nothing";
                    }
                    break;
                }
                // SAFETY: plain query.
                if unsafe { GetLastError() } != WAIT_TIMEOUT {
                    break 'pad if RELEASING.load(Ordering::Acquire) {
                        "exiting"
                    } else {
                        "read failed"
                    };
                }
                if RELEASING.load(Ordering::Acquire) {
                    // SAFETY: cancel the read and wait for it to end before leaving.
                    unsafe {
                        CancelIoEx(raw_handle, &overlapped);
                        GetOverlappedResult(raw_handle, &overlapped, &mut actual, 1);
                    }
                    break 'pad "exiting";
                }
                // Silent: whatever was held is not held any more, and the
                // pad may be gone without the read failing.
                set(None, [None; 2]);
                if !full_reports(raw_handle, kind, &mut reports.feature) {
                    // SAFETY: cancel the read and wait for it to end, so
                    // nothing writes into the input buffer once we return.
                    unsafe {
                        CancelIoEx(raw_handle, &overlapped);
                        GetOverlappedResult(raw_handle, &overlapped, &mut actual, 1);
                    }
                    break 'pad "not answering";
                }
            }
            let summary = &reports.input[..actual as usize];
            if wired_dualsense {
                headphones = headphones_in(kind, summary, bluetooth);
            }
            // The adapter without a pad: nothing held, and no pad listed.
            let current_state = if dongle && dongle_empty(summary) {
                Some(None)
            } else {
                parse(kind, summary, bluetooth).map(Some)
            };
            if let Some(current_state) = current_state
                && let Some(requested) = set(current_state, touchpad(kind, summary, bluetooth))
            {
                desired = requested;
            }
        };
        if sent_haptics_mode == Some(true) {
            haptics::set_motors((0, 0));
        }
        if RELEASING.load(Ordering::Acquire) {
            if let Some(padding) = lock().iter_mut().find(|padding| padding.id == identifier) {
                padding.releasing = true;
            }
            if reports.output > 0 && !wrote.is_null() {
                let mut summary =
                    release_report(kind, bluetooth, reports.output, sent_lightbar.is_some());
                if wired_dualsense && sent_path != Some(AudioPath::Jack) {
                    with_audio_path(&mut summary, kind, bluetooth, AudioPath::Jack);
                }
                let _ = write(raw_handle, wrote, &summary);
            }
        }
        tracing::info!(
            why,
            pad = kind.name(),
            bluetooth,
            "PlayStation pad disconnected"
        );
        // Release adaptive triggers before closing the HID handle so resistance
        // does not stick until the pad is power-cycled (#1285).
        release_adaptive_triggers(raw_handle, wrote, kind, bluetooth, reports.output);
        on_pad_disconnected(identifier);
        // SAFETY: ours, and nothing uses them any more.
        unsafe {
            for event in [event, wrote] {
                if !event.is_null() {
                    CloseHandle(event);
                }
            }
            CloseHandle(raw_handle);
        }
    }

    /// Writes DualSense `effect_off` (mode `0x05`) on both triggers. No-op for
    /// DualShock 4 or when output reports / write event are unavailable.
    fn release_adaptive_triggers(
        raw_handle: HANDLE,
        wrote: HANDLE,
        kind: Sony,
        bluetooth: bool,
        output_length: usize,
    ) {
        if kind != Sony::DualSense || output_length == 0 || wrote.is_null() {
            return;
        }
        let off = Triggers {
            left: effect_off(),
            right: effect_off(),
        };
        let summary = rumble_report_with_lightbar(kind, bluetooth, output_length, 0, 0, off, None);
        if !write(raw_handle, wrote, &summary) {
            tracing::debug!(
                pad = kind.name(),
                bluetooth,
                "DualSense adaptive-trigger release report did not go out"
            );
        }
    }

    /// The pad at `path` opened for reading and writing, which pad it is and
    /// whether it is the DualShock 4 adapter; `None` when it is something
    /// else or cannot be opened.
    fn open(file_path: &[u16]) -> Option<(HANDLE, Reports, Sony, bool)> {
        let mut name = file_path.to_vec();
        name.push(0);
        // SAFETY: a terminated path; no security attributes or template.
        let raw_handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                ptr::null_mut(),
            )
        };
        if raw_handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut attributes = HIDD_ATTRIBUTES {
            Size: size_of::<HIDD_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        // SAFETY: an open device and room for its attributes.
        let ours = unsafe { HidD_GetAttributes(raw_handle, &mut attributes) }
            .then(|| Sony::of(attributes.VendorID, attributes.ProductID))
            .flatten();
        if let Some(padding) = ours
            && let Some(reports) = Reports::for_device(raw_handle)
        {
            let dongle = attributes.VendorID == SONY && attributes.ProductID == DONGLE;
            return Some((raw_handle, reports, padding, dongle));
        }
        // SAFETY: just opened.
        unsafe { CloseHandle(raw_handle) };
        None
    }

    /// The device paths of the HID devices present, without terminators
    /// (also [`super::super::generic`]'s scan).
    pub(in super::super) fn hid_paths() -> Vec<Vec<u16>> {
        let mut paths = Vec::new();
        // SAFETY: plain queries into buffers we own; the list is destroyed
        // before returning.
        unsafe {
            let mut guid = mem::zeroed();
            HidD_GetHidGuid(&mut guid);
            let set = SetupDiGetClassDevsW(
                &guid,
                ptr::null(),
                ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            );
            if set == INVALID_HANDLE_VALUE as isize {
                return paths;
            }
            for index in 0.. {
                let mut interface = SP_DEVICE_INTERFACE_DATA {
                    cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                    ..mem::zeroed()
                };
                if SetupDiEnumDeviceInterfaces(set, ptr::null(), &guid, index, &mut interface) == 0
                {
                    break;
                }
                let mut size = 0;
                SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &interface,
                    ptr::null_mut(),
                    0,
                    &mut size,
                    ptr::null_mut(),
                );
                if size == 0 {
                    continue;
                }
                // u64s keep the detail's alignment.
                let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
                let detail = buffer
                    .as_mut_ptr()
                    .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
                (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &interface,
                    detail,
                    size,
                    ptr::null_mut(),
                    ptr::null_mut(),
                ) == 0
                {
                    continue;
                }
                let begin = std::ptr::addr_of!((*detail).DevicePath).cast::<u16>();
                let space_left = (size as usize
                    - std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath))
                    / 2;
                let wide = slice::from_raw_parts(begin, space_left);
                let finish = wide
                    .iter()
                    .position(|&this_wide| this_wide == 0)
                    .unwrap_or(space_left);
                paths.push(wide[..finish].to_vec());
            }
            SetupDiDestroyDeviceInfoList(set);
        }
        paths
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_speaker_path_report_selects_the_pad_speaker_like_linux() {
        use super::{AudioPath, Sony, release_report, with_audio_path};
        let mut release_report_result = release_report(Sony::DualSense, false, 48, false);
        let earlier = release_report_result.clone();
        with_audio_path(
            &mut release_report_result,
            Sony::DualSense,
            false,
            AudioPath::Speaker,
        );
        assert_eq!(release_report_result[1], earlier[1] | 0x80 | 0x20);
        assert_eq!(release_report_result[1 + 5], 0x64);
        assert_eq!(release_report_result[1 + 7], 0x30);
        assert_eq!(release_report_result[2], earlier[2] | 0x80);
        assert_eq!(release_report_result[1 + 37], 0x02);
        assert_eq!(&release_report_result[3..5], &earlier[3..5]);
        assert_eq!(&release_report_result[11..33], &earlier[11..33]);
    }

    #[test]
    fn the_jack_path_report_puts_the_pad_back_to_its_default() {
        use super::{AudioPath, Sony, release_report, with_audio_path};
        let mut back = release_report(Sony::DualSense, false, 48, false);
        with_audio_path(&mut back, Sony::DualSense, false, AudioPath::Jack);
        assert_eq!(back[1] & 0x80, 0x80);
        assert_eq!(back[1] & 0x20, 0);
        assert_eq!(back[1 + 7], 0);
        assert_eq!(back[2] & 0x80, 0);
    }

    #[test]
    fn only_a_wired_dualsense_report_gets_an_audio_path() {
        use super::{AudioPath, Sony, release_report, with_audio_path};
        for (padding, bluetooth, length) in [
            (Sony::DualSense, true, 78),
            (Sony::DualShock4, false, 32),
            (Sony::DualShock4, true, 78),
        ] {
            let earlier = release_report(padding, bluetooth, length, false);
            let mut this_earlier = earlier.clone();
            with_audio_path(&mut this_earlier, padding, bluetooth, AudioPath::Speaker);
            assert_eq!(this_earlier, earlier, "{padding:?} bluetooth={bluetooth}");
        }
        let mut short = vec![0x02; 32];
        with_audio_path(&mut short, Sony::DualSense, false, AudioPath::Speaker);
        assert_eq!(short, vec![0x02; 32]);
    }

    #[test]
    fn headphones_in_the_pad_keep_its_jack() {
        use super::{AudioPath, Sony, audio_path, headphones_in};
        let mut usb = vec![0u8; 64];
        usb[0] = 0x01;
        assert!(!headphones_in(Sony::DualSense, &usb, false));
        usb[54] = 0x01;
        assert!(headphones_in(Sony::DualSense, &usb, false));
        let mut bt = vec![0u8; 78];
        bt[0] = 0x31;
        bt[55] = 0x03;
        assert!(headphones_in(Sony::DualSense, &bt, true));
        assert!(!headphones_in(Sony::DualShock4, &usb, false));
        assert!(!headphones_in(Sony::DualSense, &usb[..40], false));
        assert_eq!(audio_path(true, false), AudioPath::Speaker);
        assert_eq!(audio_path(true, true), AudioPath::Jack);
        assert_eq!(audio_path(false, false), AudioPath::Jack);
    }

    /// An effect the title keeps on one trigger leaves the other trigger
    /// to `SetRumble`'s level; a trigger with an effect of its own keeps it.
    #[test]
    fn an_effect_on_one_trigger_leaves_the_other_to_its_level() {
        use super::{Triggers, per_trigger};
        let mut weapon = [0u8; 11];
        weapon[..4].copy_from_slice(&[0x25, 0x44, 0x00, 0x07]);
        let mut level = [0u8; 11];
        level[0] = 0x26;
        level[9] = 40;
        let assembled = Triggers {
            left: [0; 11],
            right: weapon,
        };
        let levels = Triggers {
            left: level,
            right: level,
        };
        assert_eq!(
            per_trigger(assembled, levels),
            Triggers {
                left: level,
                right: weapon
            }
        );
        assert_eq!(
            per_trigger(Triggers::default(), levels),
            levels,
            "no effect: the levels"
        );
        assert_eq!(
            per_trigger(assembled, Triggers::default()),
            assembled,
            "no level: the effects"
        );
    }

    #[test]
    fn a_playstation_pad_is_found_by_its_device_path() {
        use super::{Sony, in_path};
        let usb = r"\\?\HID#VID_054C&PID_0CE6&MI_03#8&1a2b3c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let bluetooth = r"\\?\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0ce6#9&2b3c4d&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let edge = r"\\?\HID#VID_054C&PID_0DF2#7&aa&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let ds4 = r"\\?\HID#VID_054C&PID_09CC#7&bb&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let xbox =
            r"\\?\HID#VID_045E&PID_0B13&IG_00#7&cc&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let sony_other =
            r"\\?\HID#VID_054C&PID_1234#7&dd&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(in_path(usb), Some(Sony::DualSense));
        assert_eq!(in_path(bluetooth), Some(Sony::DualSense));
        assert_eq!(in_path(edge), Some(Sony::DualSense));
        assert_eq!(in_path(ds4), Some(Sony::DualShock4));
        assert_eq!(in_path(xbox), None);
        assert_eq!(in_path(sony_other), None);
        // Sony headphones share the vendor id: not a pad.
        let headphones = r"\\?\hid#{0000111e-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0d58#a&2&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(in_path(headphones), None);
        assert_eq!(in_path("no ids here"), None);
    }

    use super::*;

    #[test]
    fn automatic_input_prefers_the_remapper_in_any_slot_and_falls_back_to_hid() {
        let physical = PadState {
            buttons: A,
            ..PadState::default()
        };
        let remapped = PadState {
            buttons: Y,
            ..PadState::default()
        };
        let mut assigned = [None; super::super::PADS];
        let none = [None; super::super::PADS];
        let xinput = [None, None, Some(remapped), None];

        assert_eq!(
            slots(Mode::Auto, none, &mut assigned, || vec![(1, physical)])[0],
            Some(physical)
        );
        assert_eq!(
            slots(Mode::Auto, xinput, &mut assigned, || panic!(
                "HID not needed"
            )),
            xinput
        );
        assert_eq!(
            slots(Mode::Off, none, &mut assigned, || panic!("HID disabled")),
            none
        );
        assert_eq!(
            slots(Mode::Auto, none, &mut assigned, || vec![(2, physical)])[0],
            Some(physical)
        );
    }

    #[test]
    fn a_surviving_hid_pad_keeps_its_slot_through_disconnect_and_reconnect() {
        let padding_state = PadState {
            buttons: A,
            ..PadState::default()
        };
        let this_padding_state = PadState {
            buttons: B,
            ..PadState::default()
        };
        let x = PadState {
            buttons: X,
            ..PadState::default()
        };
        let xinput = [None, Some(x), None, None];
        let mut assigned = [None; super::super::PADS];
        assert_eq!(
            slots(Mode::Both, xinput, &mut assigned, || vec![
                (7, padding_state),
                (8, this_padding_state)
            ]),
            [Some(padding_state), Some(x), Some(this_padding_state), None]
        );
        assert_eq!(
            slots(Mode::Both, xinput, &mut assigned, || vec![(
                8,
                this_padding_state
            )]),
            [None, Some(x), Some(this_padding_state), None]
        );
        assert_eq!(
            slots(Mode::Both, xinput, &mut assigned, || vec![
                (8, this_padding_state),
                (9, padding_state)
            ]),
            [Some(padding_state), Some(x), Some(this_padding_state), None]
        );
    }

    #[test]
    fn the_pairing_report_holds_the_address() {
        let mut pairing = [0u8; 20];
        pairing[0] = 0x09;
        pairing[1..7].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(mac(&pairing), Some([1, 2, 3, 4, 5, 6]));
        // a pad that answered with nothing cannot be told apart
        assert_eq!(mac(&[0x09; 1]), None);
        assert_eq!(mac(&[0x09, 0, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn dualsense_contacts_decode_on_usb_and_bluetooth_without_clicks() {
        let expected = Some(crate::modules::gameinput::touchpad::Finger {
            id: 0x24,
            at: [0x650 as f32 / 1919.0, 0x305 as f32 / 1079.0],
        });
        for (bluetooth, identifier, displacement) in [(false, 0x01, 33), (true, 0x31, 34)] {
            let mut summary = [0; 78];
            summary[0] = identifier;
            summary[displacement..displacement + 8]
                .copy_from_slice(&[0x24, 0x50, 0x56, 0x30, 0x80, 0, 0, 0]);
            assert_eq!(
                touchpad(Sony::DualSense, &summary, bluetooth),
                [expected, None]
            );
            summary[displacement + 4] = 0x42;
            assert_eq!(
                touchpad(Sony::DualSense, &summary, bluetooth)[1]
                    .unwrap()
                    .id,
                0x42
            );
            assert_eq!(
                touchpad(Sony::DualSense, &summary[..displacement + 7], bluetooth),
                [None; 2]
            );
        }
        assert_eq!(touchpad(Sony::DualSense, &[0x01; 64], true), [None; 2]);
    }

    #[test]
    fn a_usb_report_reads_as_a_pad() {
        let mut summary = [0u8; 64];
        summary[0] = 0x01;
        summary[1..5].copy_from_slice(&[0, 255, 128, 128]); // left stick: left, down
        summary[5] = 255; // L2
        summary[8] = 0x20 | 2; // cross, D-pad right
        summary[9] = 0x20 | 0x01; // options, L1
        let padding = parse(Sony::DualSense, &summary, false).unwrap();
        assert_eq!(padding.buttons, A | RIGHT | MENU | LEFT_SHOULDER);
        assert_eq!(
            (padding.left_x, padding.left_y, padding.left_trigger),
            (-1.0, -1.0, 1.0)
        );
        assert!(padding.right_x.abs() < 0.01 && padding.right_y.abs() < 0.01);
    }

    #[test]
    fn bluetooth_reports_read_one_byte_further_in() {
        let mut summary = [0u8; 78];
        summary[0] = 0x31;
        summary[2..6].copy_from_slice(&[128, 0, 255, 128]); // left up, right right
        summary[7] = 255; // R2
        summary[9] = 0x80 | 8; // triangle, D-pad centred
        let padding = parse(Sony::DualSense, &summary, true).unwrap();
        assert_eq!(padding.buttons, Y);
        assert_eq!(
            (padding.left_y, padding.right_x, padding.right_trigger),
            (1.0, 1.0, 1.0)
        );
        // the same bytes over USB are not a pad report
        assert_eq!(parse(Sony::DualSense, &summary, false), None);
    }

    #[test]
    fn the_short_bluetooth_report_reads_too() {
        let mut summary = [0u8; 78];
        summary[0] = 0x01;
        summary[1..5].copy_from_slice(&[128; 4]);
        summary[5] = 0x40 | 4; // circle, D-pad down
        summary[7] = 0x02; // touchpad click
        summary[8] = 128; // L2 halfway
        let padding = parse(Sony::DualSense, &summary, true).unwrap();
        assert_eq!(padding.buttons, B | DOWN | VIEW);
        assert!((padding.left_trigger - 0.5).abs() < 0.01);
    }

    // Ported from VIscosity's hid.rs tests (commit d8db7a0), adapted to
    // this reader: sticks centre at 127.5 here, so 128 reads as nearly 0.

    /// A DualSense USB report: sticks, triggers, counter, three button
    /// bytes, the rest zero.
    fn dualsense_usb(sticks: [u8; 4], triggers: [u8; 2], buttons: [u8; 3]) -> Vec<u8> {
        let mut r = vec![0u8; 64];
        r[0] = 0x01;
        r[1..5].copy_from_slice(&sticks);
        r[5..7].copy_from_slice(&triggers);
        r[8..11].copy_from_slice(&buttons);
        r
    }

    fn at_rest(amount: f32) -> bool {
        amount.abs() < 0.01
    }

    #[test]
    fn a_dualsense_on_usb_reads_as_a_console_pad() {
        // Cross, R1, Options, D-pad down-left; left stick fully up and
        // left, right stick at rest, L2 full.
        let dualsense_usb_result =
            dualsense_usb([0, 0, 128, 128], [255, 0], [0x20 | 5, 0x02 | 0x20, 0]);
        let padding = parse(Sony::DualSense, &dualsense_usb_result, false).unwrap();
        assert_eq!(padding.buttons, A | RIGHT_SHOULDER | MENU | DOWN | LEFT);
        assert_eq!((padding.left_x, padding.left_y), (-1.0, 1.0));
        assert!(at_rest(padding.right_x) && at_rest(padding.right_y));
        assert_eq!((padding.left_trigger, padding.right_trigger), (1.0, 0.0));
    }

    #[test]
    fn a_dualsense_on_bluetooth_reads_in_both_report_forms() {
        // The full report: the USB layout one byte later.
        let usb = dualsense_usb([255, 255, 0, 255], [0, 128], [0x80 | 8, 0x40, 0x02]);
        let mut full = vec![0x31, 0x00];
        full.extend(&usb[1..]);
        full.resize(78, 0);
        let padding = parse(Sony::DualSense, &full, true).unwrap();
        assert_eq!(padding, parse(Sony::DualSense, &usb, false).unwrap());
        assert_eq!(padding.buttons, Y | LEFT_STICK | VIEW);
        assert_eq!(
            (
                padding.left_x,
                padding.left_y,
                padding.right_x,
                padding.right_y
            ),
            (1.0, -1.0, -1.0, -1.0)
        );
        // The short report before the full ones are asked for: buttons
        // before triggers.
        let short = [0x01, 128, 128, 128, 128, 0x10, 0x01, 0, 0, 255];
        let padding = parse(Sony::DualSense, &short, true).unwrap();
        assert_eq!(padding.buttons, X | UP | LEFT_SHOULDER);
        assert_eq!(padding.right_trigger, 1.0);
    }

    #[test]
    fn a_dualshock_4_reads_on_usb_and_bluetooth() {
        let mut usb = vec![0u8; 64];
        usb[0] = 0x01;
        usb[1..5].copy_from_slice(&[128, 128, 255, 0]);
        usb[5] = 0x40 | 2; // circle, D-pad right
        usb[6] = 0x10 | 0x80; // share, R3
        usb[7] = 0x02; // touchpad click
        usb[8] = 0;
        usb[9] = 255;
        let padding = parse(Sony::DualShock4, &usb, false).unwrap();
        assert_eq!(padding.buttons, B | RIGHT | VIEW | RIGHT_STICK);
        assert_eq!(
            (padding.right_x, padding.right_y, padding.right_trigger),
            (1.0, 1.0, 1.0)
        );
        assert!(at_rest(padding.left_x) && at_rest(padding.left_y) && padding.left_trigger == 0.0);
        // The same 0x01 report on Bluetooth, before the full ones: the 10
        // bytes the pad sends then.
        assert_eq!(parse(Sony::DualShock4, &usb[..10], true), Some(padding));
        // The full Bluetooth report: two bytes further in.
        let mut bt = vec![0x11, 0xC0, 0x00];
        bt.extend(&usb[1..]);
        bt.resize(547, 0);
        assert_eq!(parse(Sony::DualShock4, &bt, true), Some(padding));
        // Reports that are not input state, or too short.
        assert_eq!(parse(Sony::DualShock4, &[0x05, 0, 0], false), None);
        assert_eq!(parse(Sony::DualShock4, &usb[..9], false), None);
        assert_eq!(parse(Sony::DualSense, &[], false), None);
        // A DualShock 4 report is not a DualSense's, nor the other way.
        assert_eq!(parse(Sony::DualSense, &bt, true), None);
        assert_eq!(parse(Sony::DualShock4, &[0x31; 78], true), None);
    }

    #[test]
    fn the_adapter_without_a_pad_reads_as_no_pad() {
        let mut summary = [0u8; 64];
        summary[0] = 0x01;
        assert!(!dongle_empty(&summary));
        summary[31] = 0x04;
        assert!(dongle_empty(&summary));
        // only the 64-byte USB report says so
        assert!(!dongle_empty(&summary[..32]));
    }

    #[test]
    fn a_bluetooth_serial_number_holds_the_address_last_byte_first() {
        let pairing = Some([0x56, 0x34, 0x12, 0xEF, 0xCD, 0xAB]);
        assert_eq!(serial_mac("abcdef123456"), pairing);
        assert_eq!(serial_mac("AB:CD:EF:12:34:56"), pairing);
        assert_eq!(serial_mac("ab-cd-ef-12-34-56"), pairing);
        assert_eq!(serial_mac("000000000000"), None);
        assert_eq!(serial_mac("abcdef12345"), None);
        assert_eq!(serial_mac("abcdef1234567"), None);
        assert_eq!(serial_mac("Wireless Controller"), None);
        assert_eq!(serial_mac(""), None);
    }

    #[test]
    fn the_crc_is_ieee_crc_32() {
        assert_eq!(crc32(&[b"1234", b"56789"]), 0xCBF4_3926);
    }

    #[test]
    fn rumble_reports_put_the_motors_where_sony_reads_them() {
        let rumble_report_result = rumble_report(
            Sony::DualSense,
            false,
            48,
            0xFF00,
            0x8000,
            Triggers::default(),
        );
        assert_eq!(rumble_report_result.len(), 48);
        assert_eq!(&rumble_report_result[..5], &[0x02, 0x03, 0x00, 0x80, 0xFF]);
        let rumble_report_result = rumble_report(
            Sony::DualShock4,
            false,
            32,
            0x1000,
            0x2000,
            Triggers::default(),
        );
        assert_eq!(rumble_report_result.len(), 32);
        assert_eq!(
            &rumble_report_result[..6],
            &[0x05, 0x01, 0x00, 0x00, 0x20, 0x10]
        );
        // Over Bluetooth the CRC ends the 78-byte report however long the
        // write is.
        for padding in [Sony::DualSense, Sony::DualShock4] {
            for length in [78, 547] {
                let rumble_report_result =
                    rumble_report(padding, true, length, 0xFFFF, 0, Triggers::default());
                assert_eq!(rumble_report_result.len(), length);
                let crc = crc32(&[&[0xA2], &rumble_report_result[..74]]);
                assert_eq!(&rumble_report_result[74..78], &crc.to_le_bytes());
                assert!(rumble_report_result[78..].iter().all(|&item| item == 0));
            }
        }
        let rumble_report_result =
            rumble_report(Sony::DualSense, true, 547, 0xFFFF, 0, Triggers::default());
        assert_eq!(
            &rumble_report_result[..7],
            &[0x31, 0x00, 0x10, 0x03, 0x00, 0x00, 0xFF]
        );
        let rumble_report_result =
            rumble_report(Sony::DualShock4, true, 547, 0xFFFF, 0, Triggers::default());
        assert_eq!(
            &rumble_report_result[..8],
            &[0x11, 0xC0, 0x00, 0x01, 0x00, 0x00, 0x00, 0xFF]
        );
    }

    #[test]
    fn haptics_mode_reports_leave_rumble_emulation_and_keep_triggers_and_lightbar() {
        let triggers = Triggers {
            right: [0x26, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
            left: [0x21, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0],
        };
        let usb = output_report(Sony::DualSense, false, 48, None, triggers, Some([3, 5, 7]));
        assert_eq!(&usb[..5], &[0x02, 0x0C, 0x04, 0x00, 0x00]);
        assert_eq!(&usb[11..22], &triggers.right);
        assert_eq!(&usb[22..33], &triggers.left);
        assert_eq!(&usb[45..48], &[3, 5, 7]);
        let rumble = output_report(
            Sony::DualSense,
            false,
            48,
            Some((0xFF00, 0x8000)),
            triggers,
            None,
        );
        assert_eq!(&rumble[..5], &[0x02, 0x0F, 0x00, 0x80, 0xFF]);
        let bt = output_report(Sony::DualSense, true, 547, None, Triggers::default(), None);
        assert_eq!(&bt[..7], &[0x31, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00]);
        assert_eq!(&bt[74..78], &crc32(&[&[0xA2], &bt[..74]]).to_le_bytes());
        let ds4 = output_report(Sony::DualShock4, false, 32, None, Triggers::default(), None);
        assert_eq!(ds4[1], 0x01);
    }

    #[test]
    fn the_bluetooth_haptics_report_frames_its_samples_and_crc() {
        let samples: [i8; HAPTICS_SAMPLES] = std::array::from_fn(|i| i as i8 - 32);
        let haptics_report_result = haptics_report(0x1A, &samples, 547);
        assert_eq!(haptics_report_result.len(), 547);
        assert_eq!(haptics_report_result[0], 0x32);
        assert_eq!(haptics_report_result[1], 0xA0);
        assert_eq!(
            &haptics_report_result[2..13],
            &[0x91, 7, 0xFE, 0, 0, 0, 0, 0xFF, 0x1A, 0x92, 64]
        );
        assert!(
            haptics_report_result[13..77]
                .iter()
                .zip(samples)
                .all(|(&byte, sample)| byte == sample as u8)
        );
        assert!(haptics_report_result[77..138].iter().all(|&item| item == 0));
        assert_eq!(
            &haptics_report_result[138..142],
            &crc32(&[&[0xA2], &haptics_report_result[..138]]).to_le_bytes()
        );
        assert!(haptics_report_result[142..].iter().all(|&item| item == 0));
        assert_eq!(haptics_report(0, &samples, 0).len(), 142);
    }

    #[test]
    fn dualsense_reports_carry_trigger_effects() {
        let triggers = Triggers {
            right: [0x06, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
            left: [0x03, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20],
        };
        let rumble_report_result = rumble_report(Sony::DualSense, false, 48, 0, 0, triggers);
        assert_eq!(rumble_report_result[1], 0x03 | 0x04 | 0x08);
        assert_eq!(&rumble_report_result[11..22], &triggers.right);
        assert_eq!(&rumble_report_result[22..33], &triggers.left);

        // Bluetooth moves the shared part three bytes in, so the effects do
        // too.
        let rumble_report_result = rumble_report(Sony::DualSense, true, 547, 0, 0, triggers);
        assert_eq!(rumble_report_result[3], 0x03 | 0x04 | 0x08);
        assert_eq!(&rumble_report_result[13..24], &triggers.right);
        assert_eq!(&rumble_report_result[24..35], &triggers.left);

        // The DualShock 4 has no adaptive triggers; only the motors.
        let rumble_report_result = rumble_report(Sony::DualShock4, false, 32, 0, 0, triggers);
        assert_eq!(rumble_report_result[1], 0x01);
        assert!(rumble_report_result[2..].iter().all(|&item| item == 0));
    }

    #[test]
    fn trigger_levels_use_the_vibration_form_and_release_cleanly() {
        let effective = vibration(1.0);
        assert_eq!(effective[0], 0x26);
        assert_eq!(&effective[1..3], &[0xFF, 0x03]);
        assert_eq!(&effective[3..7], &[0xFF, 0xFF, 0xFF, 0x3F]);
        assert_eq!(effective[9], 80);
        assert_eq!(vibration(0.0), [0u8; 11]);

        let active = Triggers {
            left: effective,
            right: [0u8; 11],
        };
        let released = resolve_trigger_transition(active, Triggers::default());
        assert_eq!(released.left, effect_off());
        assert_eq!(released.right, [0u8; 11]);
    }

    #[test]
    fn title_presets_encode_multi_position_and_lightbar() {
        let pistol = title_presets::resistance([1, 1, 1, 1, 1, 1, 1, 1, 2, 1]);
        assert_eq!(pistol[0], 0x21);
        assert_eq!(&pistol[1..3], &[0xFF, 0x03]);
        // Zone 8 has strength 2 (encoded 1), others have strength 1 (encoded 0).
        let packed = u32::from_le_bytes(pistol[3..7].try_into().unwrap());
        assert_eq!((packed >> (3 * 8)) & 0x7, 1);
        assert_eq!((packed >> (3 * 7)) & 0x7, 0);

        let brake = title_presets::resistance(title_presets::VEH_BRAKE_HEAVY);
        assert_eq!(brake[0], 0x21);
        // Zones 0..=2 disabled (0), zones 3..=9 enabled -> 0b11_1111_1000 = 0x03F8.
        assert_eq!(&brake[1..3], &[0xF8, 0x03]);

        let usb = rumble_report_with_lightbar(
            Sony::DualSense,
            false,
            48,
            0,
            0,
            Triggers::default(),
            Some(title_presets::LIGHTBAR_MAGENTA),
        );
        assert_eq!(usb[2] & 0x04, 0x04);
        assert_eq!(&usb[45..48], &[0xF3, 0x30, 0xD9]);

        let bt = rumble_report_with_lightbar(
            Sony::DualSense,
            true,
            547,
            0,
            0,
            Triggers::default(),
            Some(title_presets::LIGHTBAR_RED),
        );
        assert_eq!(bt[4] & 0x04, 0x04);
        assert_eq!(&bt[47..50], &[0xFF, 0x00, 0x00]);
    }

    #[test]
    fn dualshock4_lightbar_report_sets_rgb_over_usb_and_bluetooth_and_resets_on_exit() {
        // USB report 0x05: flags at [1] (0x01 rumble | 0x02 LED = 0x03), RGB at [6..9].
        let usb = rumble_report_with_lightbar(
            Sony::DualShock4,
            false,
            32,
            0x8000,
            0x4000,
            Triggers::default(),
            Some(title_presets::LIGHTBAR_MAGENTA),
        );
        assert_eq!(usb[0], 0x05);
        assert_eq!(usb[1], 0x03);
        assert_eq!((usb[4], usb[5]), (0x40, 0x80));
        assert_eq!(&usb[6..9], &title_presets::LIGHTBAR_MAGENTA);

        // Bluetooth report 0x11: flags at [3] (0x03), RGB at [8..11], valid CRC-32 at [74..78].
        let bt = rumble_report_with_lightbar(
            Sony::DualShock4,
            true,
            547,
            0x2000,
            0x1000,
            Triggers::default(),
            Some(title_presets::LIGHTBAR_RED),
        );
        assert_eq!(bt[0], 0x11);
        assert_eq!(bt[1], 0xC0);
        assert_eq!(bt[3], 0x03);
        assert_eq!((bt[6], bt[7]), (0x10, 0x20));
        assert_eq!(&bt[8..11], &title_presets::LIGHTBAR_RED);
        let crc = crc32(&[&[0xA2], &bt[..74]]);
        assert_eq!(&bt[74..78], &crc.to_le_bytes());

        // Exit release with reset_lightbar = true restores default PlayStation blue.
        let reset_usb = release_report(Sony::DualShock4, false, 32, true);
        assert_eq!(reset_usb[1], 0x03);
        assert_eq!((reset_usb[4], reset_usb[5]), (0, 0));
        assert_eq!(&reset_usb[6..9], &LIGHTBAR_DEFAULT);

        // Without a lightbar colour, LED flag stays clear (0x01).
        let no_led = rumble_report(Sony::DualShock4, false, 32, 0x8000, 0, Triggers::default());
        assert_eq!(no_led[1], 0x01);
        assert_eq!(&no_led[6..9], &[0, 0, 0]);
    }

    #[test]
    fn sony_pads_are_known_by_vendor_and_product() {
        assert_eq!(Sony::of(0x054C, 0x0CE6), Some(Sony::DualSense));
        assert_eq!(Sony::of(0x054C, 0x0DF2), Some(Sony::DualSense));
        assert_eq!(Sony::of(0x054C, 0x05C4), Some(Sony::DualShock4));
        assert_eq!(Sony::of(0x054C, 0x09CC), Some(Sony::DualShock4));
        assert_eq!(Sony::of(0x054C, 0x0BA0), Some(Sony::DualShock4));
        assert_eq!(Sony::of(0x054C, 0x0268), None); // DualShock 3
        assert_eq!(Sony::of(0x045E, 0x0B12), None);
    }

    #[test]
    fn env_parsers_trim_cmd_trailing_spaces() {
        // Windows cmd `set VAR=0 && ...` leaves a trailing space on the value.
        assert_eq!(parse_trigger_setting(None), TriggerSetting::Auto);
        assert_eq!(parse_trigger_setting(Some("")), TriggerSetting::Auto);
        assert_eq!(parse_trigger_setting(Some("   ")), TriggerSetting::Auto);
        assert_eq!(parse_trigger_setting(Some("0")), TriggerSetting::Off);
        assert_eq!(parse_trigger_setting(Some("0 ")), TriggerSetting::Off);
        assert_eq!(parse_trigger_setting(Some(" off ")), TriggerSetting::Off);
        assert_eq!(parse_trigger_setting(Some("FALSE")), TriggerSetting::Off);
        assert_eq!(parse_trigger_setting(Some("1 ")), TriggerSetting::ForceOn);
        assert_eq!(
            parse_trigger_setting(Some(" true ")),
            TriggerSetting::ForceOn
        );
        assert_eq!(parse_trigger_setting(Some("2 ")), TriggerSetting::Test);
        assert_eq!(parse_trigger_setting(Some(" 3 ")), TriggerSetting::Demo);

        assert_eq!(parse_dualsense_mode(None), Mode::Auto);
        assert_eq!(parse_dualsense_mode(Some("0 ")), Mode::Off);
        assert_eq!(parse_dualsense_mode(Some(" off ")), Mode::Off);
        assert_eq!(parse_dualsense_mode(Some("1 ")), Mode::Both);

        assert!(parse_flag(Some("1")));
        assert!(parse_flag(Some("1 ")));
        assert!(parse_flag(Some(" true ")));
        assert!(!parse_flag(Some("0 ")));
        assert!(!parse_flag(None));

        assert_eq!(parse_trigger_rumble(Some("wall")), TriggerRumble::Wall);
        assert_eq!(parse_trigger_rumble(Some("wall ")), TriggerRumble::Wall);
        assert_eq!(parse_trigger_rumble(Some(" WALL ")), TriggerRumble::Wall);
        assert_eq!(parse_trigger_rumble(Some("0 ")), TriggerRumble::Off);
        assert_eq!(parse_trigger_rumble(Some("1")), TriggerRumble::Vibrate);
        assert_eq!(parse_trigger_rumble(None), TriggerRumble::Vibrate);

        let wall = vibration_for_mode(1.0, TriggerRumble::Wall);
        assert_eq!(wall[0], 0x21);
        assert_eq!(wall[9], 0);
        assert_eq!(vibration_for_mode(1.0, TriggerRumble::Off), [0u8; 11]);
        let vib = vibration_for_mode(1.0, TriggerRumble::Vibrate);
        assert_eq!(vib[0], 0x26);
        assert_eq!(vib[9], 80);
    }

    #[cfg(windows)]
    #[test]
    fn runtime_trigger_choice_can_go_from_off_to_standby() {
        let previous = LIVE_TRIGGERS.load(std::sync::atomic::Ordering::Acquire);
        set_adaptive_triggers(false);
        assert!(!enabled());
        set_adaptive_triggers(true);
        assert_eq!(trigger_setting(), TriggerSetting::Auto);
        LIVE_TRIGGERS.store(previous, std::sync::atomic::Ordering::Release);
        sync_active_hooks();
    }

    #[test]
    fn exit_release_report_releases_both_triggers_and_stops_motors() {
        let usb = release_report(Sony::DualSense, false, 48, false);
        assert_eq!(usb[0], 0x02);
        assert_eq!(usb[1], 0x03 | 0x04 | 0x08);
        assert_eq!(usb[2] & 0x04, 0); // lightbar untouched
        assert_eq!((usb[3], usb[4]), (0, 0)); // motors off
        assert_eq!(&usb[11..22], &effect_off()); // R2 off (0x05)
        assert_eq!(&usb[22..33], &effect_off()); // L2 off (0x05)

        let bt = release_report(Sony::DualSense, true, 547, true);
        assert_eq!(bt[0], 0x31);
        assert_eq!(bt[3], 0x03 | 0x04 | 0x08);
        assert_eq!(bt[4] & 0x04, 0x04); // lightbar reset requested
        assert_eq!((bt[5], bt[6]), (0, 0));
        assert_eq!(&bt[13..24], &effect_off());
        assert_eq!(&bt[24..35], &effect_off());
        assert_eq!(&bt[47..50], &LIGHTBAR_DEFAULT);
        let crc = crc32(&[&[0xA2], &bt[..74]]);
        assert_eq!(&bt[74..78], &crc.to_le_bytes());

        let ds4 = release_report(Sony::DualShock4, false, 32, false);
        assert_eq!(&ds4[..6], &[0x05, 0x01, 0x00, 0x00, 0x00, 0x00]);
    }

    /// With a pad connected: sends the fixed test effect (feedback on the
    /// right trigger, a weapon stop on the left) for a few seconds. A pad that
    /// takes it is easy to tell from one that does not.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a pad: cargo test -p velo-hle connected_playstation_triggers -- --ignored --nocapture"]
    fn connected_playstation_triggers() {
        use std::time::{Duration, Instant};
        // `test_mode` is read once, and nothing else has asked yet.
        // SAFETY: this test runs by itself; no other thread reads the environment.
        unsafe { std::env::set_var("VELO_DS_TRIGGERS", "2") };
        let located = Instant::now();
        while pads().is_empty() && located.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(100));
        }
        eprintln!("sending the fixed trigger effect for 8 seconds");
        std::thread::sleep(Duration::from_secs(8));
    }

    #[test]
    fn zero_strength_vibration_releases_trigger_off() {
        // #875: mode 0x26 with strength 0 must emit effect_off (0x05), not an
        // all-zones-enabled payload with force=0 (which DualSense latches stiff).
        let zero_vib =
            super::super::ps5_trigger::encode(super::super::ps5_trigger::Trigger::Vibration {
                position: 0,
                amplitude: 0,
                frequency: 40,
            });
        assert_eq!(zero_vib, effect_off());
        // Sub-threshold scalar rumble rounding to force=0 must not emit mode 0x26/0x21.
        assert_eq!(vibration_for_mode(0.05, TriggerRumble::Vibrate), [0u8; 11]);
        assert_eq!(vibration_for_mode(0.05, TriggerRumble::Wall), [0u8; 11]);
        let active = Triggers {
            left: [0; 11],
            right: vibration(0.5),
        };
        let released = resolve_trigger_transition(active, Triggers::default());
        assert_eq!(released.right, effect_off());
    }

    #[test]
    fn lightbar_color_parser_supports_off_and_named_presets() {
        assert_eq!(parse_lightbar_color("off"), Some([0, 0, 0]));
        assert_eq!(parse_lightbar_color(" OFF "), Some([0, 0, 0]));
        assert_eq!(parse_lightbar_color("#FF0080"), Some([0xFF, 0x00, 0x80]));
        assert_eq!(
            parse_lightbar_color("red "),
            Some(title_presets::LIGHTBAR_RED)
        );
        assert_eq!(parse_lightbar_color("invalid"), None);
    }

    #[test]
    fn dualsense_menu_rows_reach_the_pad_as_saved() {
        use super::super::ps5_trigger::Intensity;
        use crate::settings::velo_config::{StartupEnv, VeloDocument, build_startup_plan};
        let exported = |controls: &str| {
            let document = VeloDocument::parse(&format!("[controls]\n{controls}"));
            build_startup_plan(&document, false).resolve(|_| false)
        };
        let variable = |changes: &[StartupEnv], name: &str| {
            changes.iter().find_map(|change| match change {
                StartupEnv::Menu(variable, value) if *variable == name => Some(value.clone()),
                _ => None,
            })
        };
        let off =
            exported("ds_trigger_strength = 0\nds_trigger_rumble = false\nds_lightbar = false\n");
        assert_eq!(
            Intensity::parse(variable(&off, "VELO_DS_TRIGGER_STRENGTH").as_deref()),
            Some(Intensity::Off)
        );
        assert_eq!(
            parse_trigger_rumble(variable(&off, "VELO_DS_TRIGGER_RUMBLE").as_deref()),
            TriggerRumble::Off
        );
        assert_eq!(
            variable(&off, "VELO_DS_LIGHTBAR")
                .as_deref()
                .and_then(parse_lightbar_color),
            Some([0, 0, 0])
        );
        let half = exported("ds_trigger_strength = 50\n");
        assert_eq!(
            Intensity::parse(variable(&half, "VELO_DS_TRIGGER_STRENGTH").as_deref()),
            Some(Intensity::Percent(50))
        );
        let enabled =
            exported("ds_trigger_strength = 100\nds_trigger_rumble = true\nds_lightbar = true\n");
        assert_eq!(
            Intensity::parse(variable(&enabled, "VELO_DS_TRIGGER_STRENGTH").as_deref()),
            Some(Intensity::Strong)
        );
        assert_eq!(
            parse_trigger_rumble(variable(&enabled, "VELO_DS_TRIGGER_RUMBLE").as_deref()),
            TriggerRumble::Vibrate
        );
        assert_eq!(variable(&enabled, "VELO_DS_LIGHTBAR"), None);
    }

    #[cfg(windows)]
    #[test]
    fn shutdown_is_idempotent_uninitialized_and_through_disconnect_with_active_trigger() {
        use std::sync::Mutex;
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};

        static LIFECYCLE_LOCK: Mutex<()> = Mutex::new(());
        let _guard = LIFECYCLE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                RELEASING.store(false, Ordering::Release);
                CONNECTED_NOW.store(false, Ordering::Release);
                sync_active_hooks();
                clear_effects();
                super::super::haptics::reset_for_test();
            }
        }
        let _reset = Reset;

        // 1. Repeated shutdown when the PS5 backend was never initialized:
        //    idempotent, returns false, and never spawns the haptics thread.
        super::super::shutdown();
        super::super::shutdown();
        assert!(!super::super::stop_playstation_rumble());
        assert!(!super::super::haptics::player_started_for_test());
        assert_eq!(triggers(), Triggers::default());

        // Reset releasing flag for the active-trigger disconnect & shutdown scenarios.
        RELEASING.store(false, Ordering::Release);
        super::super::haptics::reset_for_test();

        // 2. Pad connects (partial init: state = None) while an adaptive trigger
        //    and dynamic lightbar are active, then disconnects mid-effect.
        let weapon =
            super::super::ps5_trigger::encode(super::super::ps5_trigger::Trigger::Weapon {
                start: 2,
                end: 6,
                strength: 8,
            });
        let active = Triggers {
            left: [0; 11],
            right: weapon,
        };
        host::insert_test_pad(9001, true);
        *HOOKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = active;
        *TITLE_LIGHTBAR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(title_presets::LIGHTBAR_RED);
        assert_eq!(triggers(), active);
        assert_eq!(lightbar(), Some(title_presets::LIGHTBAR_RED));

        host::on_pad_disconnected(9001);
        assert!(!CONNECTED_NOW.load(Ordering::Acquire));
        assert_eq!(triggers(), Triggers::default());
        assert_eq!(lightbar(), None);
        // Any active trigger transitions cleanly to DualSense mode 0x05 (off).
        let transition = resolve_trigger_transition(active, triggers());
        assert_eq!(transition.right, effect_off());

        // Repeated shutdown after disconnect must remain a fast no-op.
        super::super::shutdown();
        super::super::shutdown();
        assert!(!super::super::stop_playstation_rumble());

        // 3. Concurrent disconnect during shutdown while a trigger is active
        //    (e.g. host_gpu_failed + PadReleaseGuard unwinding simultaneously):
        //    first shutdown wakes promptly on disconnect, second is a no-op.
        RELEASING.store(false, Ordering::Release);
        super::super::haptics::reset_for_test();
        host::insert_test_pad(9002, true);
        *HOOKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = active;
        let disconnector = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(15));
            let relative = release_report(Sony::DualSense, false, 48, true);
            assert_eq!(&relative[11..22], &effect_off());
            assert_eq!(&relative[22..33], &effect_off());
            host::on_pad_disconnected(9002);
        });
        let started = Instant::now();
        assert!(stop_rumble());
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "shutdown should wake promptly when the pad finishes releasing"
        );
        disconnector.join().unwrap();
        // Second and third shutdown calls (e.g. PadReleaseGuard drop) are idempotent.
        super::super::shutdown();
        assert!(!stop_rumble());
        // Late `set_levels` during shutdown must not repopulate trigger state.
        set_levels(super::super::Feedback::current(), 1.0, 1.0);
        assert_eq!(triggers(), Triggers::default());
    }

    /// With a pad connected: rumbles each PlayStation pad for a second, then
    /// prints every change of state for `VELO_PAD_SECONDS` (default 20).
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a pad: cargo test -p velo-hle connected_playstation_pads -- --ignored --nocapture"]
    fn connected_playstation_pads() {
        use std::time::{Duration, Instant};
        let located = Instant::now();
        while pads().is_empty() && located.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(100));
        }
        let ids: Vec<u64> = pads().iter().map(|&(identifier, _)| identifier).collect();
        eprintln!("PlayStation pads: {ids:?}");
        for &identifier in &ids {
            rumble(identifier, 0xFFFF, 0x8000);
        }
        std::thread::sleep(Duration::from_secs(1));
        for &identifier in &ids {
            rumble(identifier, 0, 0);
        }
        let seconds = std::env::var("VELO_PAD_SECONDS")
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(20);
        let finish = Instant::now() + Duration::from_secs(seconds);
        let mut latest = Vec::new();
        while Instant::now() < finish {
            let current_time = pads();
            if current_time != latest {
                for (identifier, padding) in &current_time {
                    eprintln!(
                        "pad {identifier}: buttons {:#06x} lt {:.2} rt {:.2} left ({:.2}, {:.2}) right ({:.2}, {:.2})",
                        padding.buttons,
                        padding.left_trigger,
                        padding.right_trigger,
                        padding.left_x,
                        padding.left_y,
                        padding.right_x,
                        padding.right_y
                    );
                }
                latest = current_time;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    #[test]
    fn psvr2_sense_pids_are_rejected_on_usb_and_bluetooth() {
        use super::{SONY, Sony, in_path};
        // PSVR2 Sense left (0x0E45) and right (0x0E46) must never match as DualSense (#140).
        assert_eq!(Sony::of(SONY, 0x0E45), None);
        assert_eq!(Sony::of(SONY, 0x0E46), None);
        for file_path in [
            r"\\?\HID#VID_054C&PID_0E45#8&1a2b3c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}",
            r"\\?\HID#VID_054C&PID_0E46#8&1a2b3c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}",
            r"\\?\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0e45#9&2b3c4d&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}",
            r"\\?\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0e46#9&2b3c4d&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}",
        ] {
            assert_eq!(in_path(file_path), None, "{file_path}");
        }
    }

    #[test]
    fn wired_dualsense_always_sends_initial_jack_audio_path_when_speaker_is_off() {
        use super::{AudioPath, audio_path, should_send_audio_path};
        // When speaker is off (VELO_DS_SPEAKER=0), wanted path is Jack; first report MUST still
        // send Jack so any controller left in Speaker mode is muted (#163).
        let desired = audio_path(false, false);
        assert_eq!(desired, AudioPath::Jack);
        assert!(should_send_audio_path(true, None, desired));
        assert!(!should_send_audio_path(
            true,
            Some(AudioPath::Jack),
            desired
        ));
        assert!(should_send_audio_path(
            true,
            Some(AudioPath::Speaker),
            desired
        ));
        assert!(!should_send_audio_path(false, None, desired));
    }
}
