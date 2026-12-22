use super::Opt;
use super::await_start;
use super::choice_pick;
use super::extra;
use super::extra::LockPolicy;
use super::menu_path;
use super::menu_values;
use super::ours;
use super::overlay::Preset;
use super::overlay::StartupSwitches;
use super::velo_config;
use crate::firstperson;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use velo_gpu::overlay::ingame;
use velo_settings_core::toml::VeloDoc;

use velo_game::settings::{Target, When};
use velo_ingame_ui::host::LockReason;

use crate::modules::gameinput::mouse;

use super::{Pick, QUEUED, State, save, state};

#[derive(Default)]
pub(super) struct Store {
    pub(super) lock_policy: LockPolicy,
    pub(super) startup_switches: Option<StartupSwitches>,
    pub(super) edited: BTreeSet<&'static str>,
    pub(super) ephemeral_opts: BTreeSet<&'static str>,
    values: Option<BTreeMap<String, String>>,
    pub(super) preset: Option<Preset>,
    pub(super) canon_doc: OnceCell<VeloDoc>,
    pub(super) canon_edits: BTreeMap<usize, u16>,
    pub(super) templates: OnceCell<Vec<velo_settings_core::presets::Preset>>,
    pub(super) template: Option<u16>,
    pub(super) raw_tweaks: bool,
}

impl Store {
    pub(super) fn at_start() -> Self {
        Self {
            lock_policy: LockPolicy::startup(),
            startup_switches: Some(StartupSwitches::read()),
            ..Self::default()
        }
    }

    pub(super) fn with_preset(self, preset: Option<Preset>) -> Self {
        Self { preset, ..self }
    }
}

/// Whether the menu is shown (the map's mouse stays out of the way while it is).
pub fn is_open() -> bool {
    ingame::is_open()
}

/// F7 held at this poll; a fresh press switches `first_person`.
pub fn first_person_key(retained: bool) {
    static HELD: AtomicBool = AtomicBool::new(false);
    if HELD.swap(retained, Ordering::Relaxed) || !retained {
        return;
    }
    if let Some(s) = state().as_mut() {
        toggle_first_person(s);
    }
}

pub(super) fn opt_lock(current_state: &State, index: usize) -> Option<LockReason> {
    let option = &current_state.opts[index];
    let variable = option.def.env?;
    if option.def.key == "resolution" {
        for alias in ["VELO_NATIVE_OUTPUT", "VELO_NATIVE_SIZE"] {
            if let Some(reason) = current_state
                .store
                .lock_policy
                .reason(alias, extra::launch_seed(alias))
            {
                return Some(reason);
            }
        }
    }
    current_state
        .store
        .lock_policy
        .reason(variable, option.env.is_some())
}

fn values(current_state: &State) -> BTreeMap<String, String> {
    current_state
        .store
        .values
        .clone()
        .unwrap_or_else(|| menu_values(&current_state.path))
}

/// A value of the menu's own file.
pub(super) fn value(current_state: &State, lookup_key: &str) -> Option<String> {
    match &current_state.store.values {
        Some(this_values) => this_values.get(lookup_key).cloned(),
        None => menu_values(&current_state.path).remove(lookup_key),
    }
}

/// A value of the menu's own file set (`None`: taken out) and the file written.
pub(super) fn set_value(current_state: &mut State, lookup_key: &str, contents: Option<&str>) {
    if let Err(error) = write_value(current_state, lookup_key, contents) {
        println!("settings       layer key {lookup_key} not written ({error})");
    }
}

pub(super) fn set_cached_value(
    current_state: &mut State,
    lookup_key: &str,
    contents: Option<&str>,
) {
    let mut values_result = values(current_state);
    match contents {
        Some(destination) => values_result.insert(lookup_key.to_owned(), destination.to_owned()),
        None => values_result.remove(lookup_key),
    };
    current_state.store.values = Some(values_result);
}

pub(super) fn write_value(
    current_state: &mut State,
    lookup_key: &str,
    destination: Option<&str>,
) -> io::Result<()> {
    set_cached_value(current_state, lookup_key, destination);
    if let Some(velo_path) = velo_config::active_path() {
        return velo_config::update_atomic(&velo_path, |document| {
            velo_config::set_menu_value(document, lookup_key, destination);
        });
    }
    let contents: String = current_state
        .store
        .values
        .iter()
        .flatten()
        .map(|(k, x)| format!("{k} = {x}\n"))
        .collect();
    save(&menu_path(&current_state.path), &contents)
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start.
pub(super) fn change(current_state: &mut State, number: usize, choice: Pick) {
    let option = &current_state.opts[number];
    if opt_lock(current_state, number).is_some()
        || (option.env.is_none() && option.wanted == choice)
    {
        return;
    }
    let (was, definition) = (option.text(option.wanted), option.def);
    let when = apply_pick(current_state, number, choice);
    let stored = match persist_pick(current_state, number) {
        Ok(()) => format!("written to {}", current_state.path.display()),
        Err(error) => format!("not written to {} ({error})", current_state.path.display()),
    };
    let when = match when {
        When::Now if !definition.target.in_block() => "at once, by the layer".to_owned(),
        When::Reset if !definition.target.in_block() => {
            "at the title's frame reset, which the layer asks for".to_owned()
        }
        When::Now => "at once".to_owned(),
        When::Reset => "at once, by the title's frame reset".to_owned(),
        When::Start(reason) => format!("at the next start ({reason})"),
    };
    println!(
        "settings       {} {} -> {}, {when}; {stored}",
        definition.key,
        was,
        current_state.opts[number].text(choice)
    );
}

fn first_person_opt(current_state: &State) -> Option<usize> {
    current_state
        .opts
        .iter()
        .position(|option| option.def.target == Target::FirstPerson)
}

pub(super) fn toggle_first_person(current_state: &mut State) {
    if let Some(o) = first_person_opt(current_state) {
        change(current_state, o, Some(usize::from(!firstperson::on())));
    }
}

/// Controller camera-shortcut toggle: switches first-person for the current
/// session only so tapping a pad shortcut never writes `first_person = true`
/// into `velo.toml` / `settings.ini` for the next launch.
pub(super) fn toggle_first_person_session(current_state: &mut State) {
    let Some(o) = first_person_opt(current_state) else {
        return;
    };
    if opt_lock(current_state, o).is_some() {
        return;
    }
    let was = current_state.opts[o].text(current_state.opts[o].wanted);
    let destination = Some(usize::from(!firstperson::on()));
    let _ = apply_pick(current_state, o, destination);
    println!(
        "settings       pad: {} {} -> {}, session only (not written)",
        current_state.opts[o].def.key,
        was,
        current_state.opts[o].text(destination)
    );
}

pub(super) fn apply_pick(current_state: &mut State, number: usize, choice: Pick) -> When {
    if opt_lock(current_state, number).is_some() {
        return current_state.opts[number].when(current_state.live);
    }
    release_seed(&mut current_state.opts[number]);
    let option = &mut current_state.opts[number];
    let definition = option.def;
    option.wanted = choice;
    let when = option.when(current_state.live);
    match when {
        When::Now | When::Reset if !definition.target.in_block() => {
            option.running = choice;
            option.launch_value = None;
            ours(
                definition.target,
                choice.map(|this_pick| definition.choices[this_pick].value),
            );
        }
        When::Now | When::Reset => {
            option.launch_value = None;
            option.queued = Some(choice);
            QUEUED.store(true, Ordering::Release);
        }
        When::Start(_) => await_start(definition, choice),
    }
    if definition.key == SYNC_INTERVAL && !matches!(when, When::Start(_)) {
        velo_gpu::set_sync_interval(live_sync_interval(
            choice.map(|this_pick| definition.choices[this_pick].value),
        ));
    }
    when
}

pub(super) const SYNC_INTERVAL: &str = "sync_interval";

#[cfg(test)]
pub(super) static GPU_SYNC_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(super) fn live_sync_interval(refreshes: Option<f64>) -> Option<u32> {
    refreshes
        .filter(|refreshe| refreshe.is_finite() && *refreshe >= 1.0)
        .map(|refreshe| refreshe.min(4.0) as u32)
}

/// Applies an exact continuous numeric value (e.g. `frame_rate = 90`, `hdr_peak_nits = 1234`,
/// `hdr_game_nits = 240`) that may fall off F10's discrete stops.
pub(super) fn apply_continuous(current_state: &mut State, number: usize, value: f64) -> When {
    if opt_lock(current_state, number).is_some() {
        return current_state.opts[number].when(current_state.live);
    }
    release_seed(&mut current_state.opts[number]);
    let option = &mut current_state.opts[number];
    let definition = option.def;
    let exact_pick = if definition.key == "frame_rate" {
        definition
            .choices
            .iter()
            .position(|choice| choice.text != "unlimited" && (choice.value - value).abs() < 1e-4)
    } else {
        choice_pick(definition, value)
    };
    option.wanted = exact_pick;
    let when = option.when(current_state.live);
    match when {
        When::Now | When::Reset if !definition.target.in_block() => {
            option.running = exact_pick;
            option.launch_value = if exact_pick.is_none() {
                Some(value)
            } else {
                None
            };
            ours(definition.target, Some(value));
        }
        When::Now | When::Reset => {
            option.launch_value = if exact_pick.is_none() {
                Some(value)
            } else {
                None
            };
            option.queued = Some(exact_pick);
            QUEUED.store(true, Ordering::Release);
        }
        When::Start(_) => await_start(definition, exact_pick),
    }
    when
}

pub(super) fn persist_pick(current_state: &mut State, number: usize) -> io::Result<()> {
    persist_picks(current_state, &[number])
}

pub(super) fn release_seed(option: &mut Opt) {
    if let Some((_, value)) = option.env.take() {
        option.launch_value = Some(value);
        option.running = choice_pick(option.def, value);
    }
}

pub(super) fn persist_picks(current_state: &mut State, picks: &[usize]) -> io::Result<()> {
    let choices = picks.iter().map(|&choice| {
        let option = &current_state.opts[choice];
        let unset = if option.def.key == "resolution" {
            "match_monitor"
        } else {
            "default"
        };
        let contents = option
            .wanted
            .map_or(unset, |this_wanted| option.def.choices[this_wanted].text);
        (option.def, contents)
    });
    for (definition, contents) in choices.clone() {
        current_state
            .file
            .set(definition.key, contents, definition.page);
    }
    if let Some(velo_path) = velo_config::active_path() {
        return velo_config::update_atomic(&velo_path, |document| {
            for (definition, contents) in choices {
                velo_config::set_game_setting(document, definition.key, contents);
            }
        });
    }
    save(&current_state.path, &current_state.file.text())
}

/// Value to persist for `mixed_input` in `settings.ini` (`None` clears the key
/// when matching the controls-mode default: `on` in Auto/Mnk, `off` in Pad).
pub(super) fn persisted_mixed_input_value(
    enabled: bool,
    chosen_mode: mouse::ControlsMode,
) -> Option<&'static str> {
    let default_on = chosen_mode != mouse::ControlsMode::Pad;
    if enabled == default_on {
        None
    } else if enabled {
        Some("on")
    } else {
        Some("off")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_input_persists_explicit_on_in_pad_mode_and_off_in_auto_mnk() {
        use mouse::ControlsMode::{Auto, Mnk, Pad};

        assert_eq!(persisted_mixed_input_value(true, Auto), None);
        assert_eq!(persisted_mixed_input_value(false, Auto), Some("off"));
        assert_eq!(persisted_mixed_input_value(true, Mnk), None);
        assert_eq!(persisted_mixed_input_value(false, Mnk), Some("off"));
        assert_eq!(persisted_mixed_input_value(true, Pad), Some("on"));
        assert_eq!(persisted_mixed_input_value(false, Pad), None);
        assert_eq!(super::super::parse_dof_value("on"), Some(true));
        assert_eq!(super::super::parse_dof_value("off"), Some(false));
    }

    #[test]
    fn pad_first_person_toggle_is_session_only_and_does_not_persist() {
        let _guard = crate::firstperson::TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        crate::firstperson::set(false);

        let mut probe = super::super::MenuProbe::new();
        let folder =
            std::env::temp_dir().join(format!("velo-fp-session-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file_path = folder.join("settings.ini");
        probe.0.path = file_path.clone();

        let fp_index = first_person_opt(&probe.0).expect("first_person option");

        toggle_first_person_session(&mut probe.0);
        assert!(crate::firstperson::on());
        assert_eq!(probe.0.opts[fp_index].wanted, Some(1));
        assert_eq!(probe.0.opts[fp_index].running, Some(1));
        assert!(
            !file_path.exists(),
            "session-only toggle must not write settings file"
        );
        assert!(!probe.0.file.text().contains("first_person"));

        toggle_first_person_session(&mut probe.0);
        assert!(!crate::firstperson::on());
        assert_eq!(probe.0.opts[fp_index].wanted, Some(0));
        assert!(
            !file_path.exists(),
            "session-only toggle off must not write settings file"
        );

        let _ = std::fs::remove_dir_all(&folder);
    }
}
