//! Varied weather, built into velo (`VELO_WEATHER=varied`): more, and more varied, weather for the
//! Xbox Series build 1.0.2.1.
//!
//! Ported from Beer 0.13.0 by Foxhound (`crates/beer-weather`, GPL-3.0-or-later), which vendored
//! GPL-3.0-or-later source at its version 0.1.1 and modified it to run inside the host process:
//! velo passes the title's image base once it has mapped it ([`start`]), in place of the
//! original's search of the process's modules; the settings come from velo ([`Settings`]) in
//! place of an `.ini`; it logs through `tracing` in place of a log file of its own; and its tick
//! hook is placed with `velo_loader` in place of a hook library ([`hook`]). [`brain`] (the
//! weather logic, no game calls) is unchanged.
//!
//! The weather comes in **spells**, timed on the game's clock: fair spells (40% of the time) let go,
//! and the game plays its own weather for the chapter the save has reached; unsettled spells are
//! the brain's own weather (clouds to storms, never plain sun). A spell lasts 4 to 48 in-game
//! hours. Story missions keep their own weather.
//!
//! What it does to the title: one detour, on the `PLAYER_PED_ID` script command's handler (the
//! tick). Everything else is the game's own script commands, bound by their ids, and reads and
//! calls at verified sites ([`game::SITES`]), each checked byte for byte and left alone (with the
//! feature that needs it) when it does not match. Every call into the game is guarded
//! (`guard.c`): a fault is logged, not a crash, and after 20 the varied weather stops itself.
//!
//! Development mode (a fast clock, keys, a status line and a detailed log, the tour of the rain
//! types, a forced weather) exists only in the `diagnostics` build ([`Dev`]).

#![cfg_attr(not(windows), allow(dead_code))]

pub mod brain;
pub mod game;
pub mod hook;
mod runtime;

use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32;

pub use brain::{Kind, Variance};

/// The version of the vendored source.
pub const UPSTREAM_VERSION: &str = "0.1.1";

/// What the varied weather does. The defaults are the original's.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Percent of the time in fair spells (the game's own weather for the chapter reached).
    pub fair_share: u64,
    /// In-game hours a spell lasts (min, max).
    pub spell_hours: (u64, u64),
    pub variance: Variance,
    /// A rare hurricane in storm systems.
    pub hurricanes: bool,
    /// Development mode.
    #[cfg(feature = "diagnostics")]
    pub dev: Dev,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            fair_share: 40,
            spell_hours: (4, 48),
            variance: Variance::High,
            hurricanes: true,
            #[cfg(feature = "diagnostics")]
            dev: Dev::default(),
        }
    }
}

/// Development mode, diagnostics builds only (`VELO_WEATHER_DEV`, `VELO_WEATHER_FORCE`).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Debug, PartialEq)]
pub struct Dev {
    /// Keys, a status line every 30 s and the detailed log.
    pub on: bool,
    /// The spells' timing on a fast clock: an in-game hour lasts 60 real seconds.
    pub fast: bool,
    /// First a tour of the rain and storm types, measuring the rain at the camera.
    pub tour: bool,
    /// One weather all the time instead of the spells.
    pub force: Option<Kind>,
    /// Keys (virtual-key codes): next weather, storm system, new spell, on/off, status line.
    pub keys: [u32; 5],
    /// What the storm key starts with.
    pub storm: Kind,
}

#[cfg(feature = "diagnostics")]
impl Default for Dev {
    fn default() -> Self {
        Dev {
            on: false,
            fast: true,
            tour: false,
            force: None,
            // Page Up, Page Down, Home, End, Delete.
            keys: [0x21, 0x22, 0x24, 0x23, 0x2E],
            storm: Kind::TropicalStorm,
        }
    }
}

#[cfg(feature = "diagnostics")]
impl Dev {
    /// `VELO_WEATHER_DEV`: a comma-separated list of `1` (development mode on), `tour` (on, with
    /// the tour first) and `real` (on, timed on the game's own clock); anything else, or unset, is
    /// off. `VELO_WEATHER_FORCE`: a weather name (`Hurricane`, `Tropical storm`, `Rain`...) held
    /// all the time; `none` or unset for the spells.
    pub fn parse(device: Option<&str>, force: Option<&str>) -> Dev {
        let mut this_device = Dev::default();
        for data_word in device
            .unwrap_or("")
            .split(',')
            .map(|item| item.trim().to_ascii_lowercase())
        {
            match data_word.as_str() {
                "1" | "on" | "true" | "yes" => this_device.on = true,
                "tour" => (this_device.on, this_device.tour) = (true, true),
                "real" => (this_device.on, this_device.fast) = (true, false),
                _ => {}
            }
        }
        this_device.force = force.and_then(Kind::parse);
        this_device
    }
}

/// Why [`start`] left the varied weather off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotStarted(pub String);

static STARTED: AtomicBool = AtomicBool::new(false);

/// Starts the varied weather on the title image mapped at `base`: binds the script commands,
/// checks the engine sites and detours `PLAYER_PED_ID` for the tick. Call once, after the image
/// is mapped and before the title runs. Nothing is written to the title unless every step before
/// the detour succeeded.
pub fn start(base: usize, settings: Settings) -> Result<(), NotStarted> {
    let fail = |reason: &str| Err(NotStarted(reason.to_owned()));
    if STARTED.swap(true, Ordering::SeqCst) {
        return fail("already started");
    }
    let Some(img) = game::Image::at(base) else {
        return fail("no PE image at the base given");
    };
    tracing::info!(
        "weather: varied weather (vendored {UPSTREAM_VERSION}): image at {:#x}, {} MB, build stamp {}{}",
        img.base,
        img.size >> 20,
        img.build,
        if img.build == game::KNOWN_BUILD {
            " (1.0.2.1)"
        } else {
            " (NOT 1.0.2.1: commands bind by id, engine sites will not match)"
        }
    );
    #[cfg(feature = "diagnostics")]
    if settings.dev.on {
        tracing::info!(
            "weather: DEVELOPMENT MODE: {}keys on (Page Up next weather, Page Down storm, Home new spell, End on/off, Delete status), detailed log{}",
            if settings.dev.fast {
                "fast clock, "
            } else {
                ""
            },
            if settings.dev.tour {
                ", the tour first"
            } else {
                ""
            }
        );
    }

    let natives = game::Natives::new(game::scan_natives(&img));
    tracing::info!("weather: script commands bound: {}", natives.len());
    let missing: Vec<&str> = game::id::ALL
        .iter()
        .filter(|(i, _)| !natives.has(*i))
        .map(|(_, n)| *n)
        .collect();
    if missing.is_empty() {
        tracing::info!(
            "weather: all {} commands the varied weather uses are bound",
            game::id::ALL.len()
        );
    } else {
        tracing::warn!("weather: commands not found: {}", missing.join(", "));
    }
    let Some(target) = natives.handler(game::id::PLAYER_PED_ID) else {
        return fail("PLAYER_PED_ID not found: no way to run on the game's script threads");
    };
    let eng = game::Engine::find(&img);

    // SAFETY: plain queries.
    let random_seed = unsafe {
        Win32::System::SystemInformation::GetTickCount64()
            ^ ((Win32::System::Threading::GetCurrentProcessId() as u64) << 32)
    };
    let mut rt = runtime::Runtime::new(settings, natives, eng, random_seed);
    if !rt.prepare() {
        return fail("nothing the varied weather can do in this build");
    }
    runtime::install(rt);
    if let Err(error) = hook::install(target) {
        runtime::uninstall();
        return Err(NotStarted(format!(
            "the PLAYER_PED_ID hook did not go in: {error}"
        )));
    }
    tracing::info!(
        "weather: varied weather hooked at title+{:#x}: running on the game's script threads from the first frame",
        target - base
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_the_originals() {
        let settings = Settings::default();
        assert_eq!(settings.fair_share, 40);
        assert_eq!(settings.spell_hours, (4, 48));
        assert_eq!(settings.variance, Variance::High);
        assert!(settings.hurricanes);
        #[cfg(feature = "diagnostics")]
        assert!(!settings.dev.on && settings.dev.force.is_none());
    }

    #[test]
    fn variance_names() {
        assert_eq!(Variance::parse("low"), Some(Variance::Low));
        assert_eq!(Variance::parse(" Medium "), Some(Variance::Medium));
        assert_eq!(Variance::parse("HIGH"), Some(Variance::High));
        assert_eq!(Variance::parse("extreme"), Some(Variance::Extreme));
        assert_eq!(Variance::parse("wild"), None);
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn development_switches() {
        assert_eq!(Dev::parse(None, None), Dev::default());
        assert_eq!(Dev::parse(Some("0"), None), Dev::default());
        let parse_result = Dev::parse(Some("1"), Some("Tropical storm"));
        assert!(parse_result.on && parse_result.fast && !parse_result.tour);
        assert_eq!(parse_result.force, Some(Kind::TropicalStorm));
        let parse_result = Dev::parse(Some("tour, real"), Some("none"));
        assert!(parse_result.on && parse_result.tour && !parse_result.fast);
        assert_eq!(parse_result.force, None);
    }
}
