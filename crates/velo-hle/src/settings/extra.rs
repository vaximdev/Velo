//! The new look's rows for what the layer reads at its start from
//! elsewhere than the settings file: the start options kept in the menu's
//! own file (read by `velo run` before the title starts, the environment
//! and the command line going first), the mouse and camera lines of
//! `controls.ini` (read by `crate::modules::gameinput`), and NVIDIA's
//! shader heap (read at the start, set by `velo nv-profile` as
//! Administrator).

use super::dof_enabled;
use super::rain_fix_enabled;
use super::set_dof_enabled;
use super::set_rain_fix_enabled;
use crate::modules::gameinput;
use std::env;
use std::fs;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::sync::OnceLock;
use velo_core::i18n;
use velo_gpu::overlay::panels;
use velo_gpu::overlay::perf;
use velo_gpu::overlay::perf::Size;
use velo_gpu::overlay::perf::Style;

use velo_ingame_ui::host::LockReason;

use super::State;
use super::store;

/// Where a start option is kept.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Store {
    /// The menu's own file, by its key.
    Menu,
    /// `controls.ini`, by its key.
    Controls,
}

/// A row the layer takes at its next start.
pub(super) struct Start {
    pub(super) key: &'static str,
    pub(super) store: Store,
    /// Its values as kept and the message key of each one's name (or the
    /// name itself when it has no key); the first is the default.
    pub(super) values: &'static [(&'static str, &'static str)],
    /// The variable or option of the command line that goes first.
    pub(super) first: Option<&'static str>,
}

const OFF_ON: &[(&str, &str)] = &[("0", "menu.choice.off"), ("1", "menu.choice.on")];
const ON_OFF: &[(&str, &str)] = &[("1", "menu.choice.on"), ("0", "menu.choice.off")];

/// Every start option, by its key in `LAYOUT` (`+key`).
pub(super) const STARTS: &[Start] = &[
    Start {
        key: "vehicle_auto_center",
        store: Store::Controls,
        values: &[
            ("1", "menu.choice.on"),
            ("auto", "menu.choice.auto"),
            ("0", "menu.choice.off"),
        ],
        first: Some("VELO_VEHICLE_AUTO_CENTER"),
    },
    Start {
        key: "sensitivity",
        store: Store::Controls,
        values: &[
            ("1", "1"),
            ("0.25", "0.25"),
            ("0.5", "0.5"),
            ("0.75", "0.75"),
            ("1.25", "1.25"),
            ("1.5", "1.5"),
            ("2", "2"),
            ("3", "3"),
        ],
        first: Some("VELO_MOUSE_SENS"),
    },
    Start {
        key: "invert_y",
        store: Store::Controls,
        values: OFF_ON,
        first: Some("VELO_MOUSE_INVERT_Y"),
    },
    Start {
        key: "wheel_invert",
        store: Store::Controls,
        values: OFF_ON,
        first: Some("VELO_WHEEL_SCROLL_INVERT"),
    },
    Start {
        key: "controls",
        store: Store::Menu,
        values: &[
            ("auto", "menu.choice.auto"),
            ("mnk", "look.controls.mnk"),
            ("pad", "look.controls.pad"),
        ],
        first: Some("VELO_CONTROLS"),
    },
    Start {
        key: "prompts",
        store: Store::Menu,
        values: &[
            ("auto", "menu.choice.auto"),
            ("xbox", "Xbox"),
            ("playstation", "PlayStation"),
            ("keys", "look.prompts.keys"),
        ],
        first: Some("VELO_PROMPTS"),
    },
    Start {
        key: "ds_triggers",
        store: Store::Menu,
        values: &[
            ("auto", "menu.choice.auto"),
            ("1", "menu.choice.on"),
            ("0", "menu.choice.off"),
        ],
        first: Some("VELO_DS_TRIGGERS"),
    },
    Start {
        key: "mfg_unlocker",
        store: Store::Menu,
        values: &[
            ("auto", "menu.choice.auto"),
            ("1", "menu.choice.on"),
            ("0", "menu.choice.off"),
        ],
        first: Some("VELO_MFG_UNLOCKER"),
    },
    Start {
        key: "fg_backend",
        store: Store::Menu,
        values: &[
            ("ngx", "look.fg_backend.velo"),
            ("streamline", "Streamline"),
        ],
        first: Some("VELO_FG_BACKEND"),
    },
    Start {
        key: "perf_overlay",
        store: Store::Menu,
        values: &[
            ("0", "menu.choice.off"),
            ("mini", "look.perf.small"),
            ("1", "look.perf.medium"),
        ],
        first: Some("VELO_PERF_OVERLAY"),
    },
    Start {
        key: "advisor",
        store: Store::Menu,
        values: ON_OFF,
        first: Some("VELO_NO_ADVISOR"),
    },
    Start {
        key: "panel_shown",
        store: Store::Menu,
        values: &[
            ("0", "menu.choice.off"),
            ("mini", "look.perf.small"),
            ("1", "look.perf.medium"),
        ],
        first: None,
    },
    Start {
        key: "panel_scale",
        store: Store::Menu,
        values: &[
            ("50", "50%"),
            ("60", "60%"),
            ("70", "70%"),
            ("80", "80%"),
            ("90", "90%"),
            ("100", "100%"),
            ("110", "110%"),
            ("120", "120%"),
            ("130", "130%"),
            ("140", "140%"),
            ("150", "150%"),
        ],
        first: Some("VELO_PANEL_SCALE"),
    },
    Start {
        key: "perf_overlay_style",
        store: Store::Menu,
        values: &[
            ("modern", "look.perf_style.modern"),
            ("classic", "look.perf_style.classic"),
        ],
        first: Some("VELO_PERF_OVERLAY_STYLE"),
    },
    Start {
        key: "panel_corner",
        store: Store::Menu,
        values: &[
            ("top-right", "look.corner.top_right"),
            ("top-center", "look.corner.top_center"),
            ("top-left", "look.corner.top_left"),
            ("bottom-right", "look.corner.bottom_right"),
            ("bottom-left", "look.corner.bottom_left"),
        ],
        first: Some("VELO_PANEL_CORNER"),
    },
    Start {
        key: "shader_toast",
        store: Store::Menu,
        values: ON_OFF,
        first: Some("VELO_SHADER_TOAST"),
    },
    Start {
        key: "panel_opacity",
        store: Store::Menu,
        values: &[
            ("50", "50%"),
            ("0", "0%"),
            ("25", "25%"),
            ("75", "75%"),
            ("100", "100%"),
        ],
        first: Some("VELO_PANEL_OPACITY"),
    },
    Start {
        key: "panel_color",
        store: Store::Menu,
        values: &[
            ("black", "look.color.black"),
            ("plum", "look.color.plum"),
            ("graphite", "look.color.graphite"),
            ("navy", "look.color.navy"),
            ("petrol", "look.color.petrol"),
            ("forest", "look.color.forest"),
            ("wine", "look.color.wine"),
            ("violet", "look.color.violet"),
            ("brown", "look.color.brown"),
            ("midnight", "look.color.midnight"),
        ],
        first: Some("VELO_PANEL_COLOR"),
    },
    Start {
        key: "panel_small_detail",
        store: Store::Menu,
        values: ON_OFF,
        first: Some("VELO_PANEL_SMALL_DETAIL"),
    },
    Start {
        key: "display_mode",
        store: Store::Menu,
        values: &[
            ("windowed", "look.display.windowed"),
            ("borderless", "look.display.borderless"),
        ],
        first: Some("VELO_DISPLAY_MODE"),
    },
    Start {
        key: "stretch",
        store: Store::Menu,
        values: OFF_ON,
        first: Some("VELO_STRETCH"),
    },
    Start {
        key: "stream_budget",
        store: Store::Menu,
        values: &[
            ("", "menu.value.default"),
            ("2000", "2000 MB"),
            ("3000", "3000 MB"),
            ("4000", "4000 MB"),
            ("5000", "5000 MB"),
            ("6000", "6000 MB"),
        ],
        first: Some("--stream-budget"),
    },
    Start {
        key: "card_budget",
        store: Store::Menu,
        values: &[
            ("", "menu.value.default"),
            ("4096", "4096 MB"),
            ("6144", "6144 MB"),
            ("8192", "8192 MB"),
            ("10240", "10240 MB"),
            ("12288", "12288 MB"),
        ],
        first: Some("--card-budget"),
    },
    Start {
        key: "mixed_input",
        store: Store::Menu,
        values: &[("on", "menu.choice.on"), ("off", "menu.choice.off")],
        first: Some("VELO_MIXED_INPUT"),
    },
    Start {
        key: "depth_of_field",
        store: Store::Menu,
        values: &[("on", "menu.choice.on"), ("off", "menu.choice.off")],
        first: None,
    },
    Start {
        key: "aim_vignette",
        store: Store::Menu,
        values: &[("on", "menu.choice.on"), ("off", "menu.choice.off")],
        first: Some("VELO_AIM_VIGNETTE"),
    },
    Start {
        key: "weather_fix",
        store: Store::Menu,
        values: ON_OFF,
        first: Some("VELO_WEATHER_FIX"),
    },
    Start {
        key: "rain_fix",
        store: Store::Menu,
        values: ON_OFF,
        first: None,
    },
];

pub(super) fn start(lookup_key: &str) -> Option<usize> {
    STARTS
        .iter()
        .position(|this_start| this_start.key == lookup_key)
}

/// A value's name as shown.
pub(super) fn name(contents: &'static str) -> &'static str {
    i18n::lookup(contents).unwrap_or(contents)
}

/// The `controls.ini` the layer reads: the first of its places that is
/// there (as `crate::modules::gameinput` looks), else one beside velo.exe.
fn controls_path() -> PathBuf {
    let mut places = Vec::new();
    if let Ok(p) = env::var("VELO_CONTROLS_INI")
        && !p.trim().is_empty()
    {
        places.push(PathBuf::from(p.trim()));
    }
    let executable = env::current_exe().ok();
    if let Some(root) = executable
        .as_deref()
        .and_then(|this_executable| this_executable.parent())
        .and_then(|value| value.parent())
    {
        places.push(root.join("controls.ini"));
        if let Ok(entries) = fs::read_dir(root.join("data")) {
            let mut folders: Vec<PathBuf> = entries
                .flatten()
                .map(|item| item.path())
                .filter(|item| {
                    item.is_dir()
                        && item
                            .file_name()
                            .and_then(|value| value.to_str())
                            .is_some_and(|value| {
                                value.len() == 8
                                    && value.bytes().all(|byte| byte.is_ascii_hexdigit())
                            })
                })
                .collect();
            folders.sort();
            for folder in folders {
                places.push(folder.join("controls.ini"));
            }
        }
    }
    let beside = executable
        .as_deref()
        .and_then(|this_executable| this_executable.parent())
        .map(|item| item.join("controls.ini"));
    places.extend(beside.clone());
    if let Ok(cwd) = env::current_dir() {
        places.push(cwd.join("controls.ini"));
    }
    places
        .into_iter()
        .find(|place| place.is_file())
        .or(beside)
        .unwrap_or_else(|| PathBuf::from("controls.ini"))
}

fn controls_value(lookup_key: &str) -> Option<String> {
    let contents = fs::read_to_string(controls_path()).ok()?;
    contents.lines().find_map(|text_line| {
        let trim_result = text_line.split([';', '#']).next()?.trim();
        let (k, v) = trim_result.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case(lookup_key)
            .then(|| v.trim().to_owned())
    })
}

/// `key = to` in `controls.ini`, its other lines kept.
fn set_controls_value(lookup_key: &str, contents: &str) -> io::Result<()> {
    set_controls_value_at(&controls_path(), lookup_key, contents)
}

/// `key = to` in the `controls.ini` at `path`, decoded as the game reads it
/// (UTF-16 or a code page too). A file that is there but cannot be read is
/// left as it is: written from nothing, it would lose every other line.
fn set_controls_value_at(path: &Path, lookup_key: &str, destination: &str) -> io::Result<()> {
    let contents = match fs::read(path) {
        Ok(raw_bytes) => crate::modules::gameinput::mouse::decode_controls(&raw_bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => {
            tracing::warn!(path = %path.display(), %e, "controls.ini not read, so not written");
            return Err(e);
        }
    };
    let mut located = false;
    let mut texts: Vec<String> = contents
        .lines()
        .map(|text_line| {
            let map_result = text_line
                .split([';', '#'])
                .next()
                .unwrap_or("")
                .split_once('=')
                .map(|(k, _)| k.trim().to_owned());
            if map_result.is_some_and(|value| value.eq_ignore_ascii_case(lookup_key)) {
                located = true;
                format!("{lookup_key} = {destination}")
            } else {
                text_line.to_owned()
            }
        })
        .collect();
    if !located {
        texts.push(format!("{lookup_key} = {destination}"));
    }
    fs::write(path, texts.join("\r\n") + "\r\n")
}

/// The index of a start option's value as kept (0, the default, when not kept).
pub(super) fn current(current_state: &State, number: usize) -> usize {
    let begin = &STARTS[number];
    if begin.key == "panel_shown" {
        // (What shows now: F9 changes it too.)
        return perf::size() as usize;
    }
    if begin.key == "mixed_input" {
        if let Some(stored) = store::value(current_state, begin.key)
            && let Some(index) = begin
                .values
                .iter()
                .position(|(v, _)| v.eq_ignore_ascii_case(&stored))
        {
            return index;
        }
        return usize::from(!gameinput::mixed_input_enabled());
    }
    if begin.key == "depth_of_field" {
        return usize::from(!dof_enabled());
    }
    if begin.key == "rain_fix" {
        return usize::from(!rain_fix_enabled());
    }
    if begin.store == Store::Controls {
        use crate::modules::gameinput::mouse;
        return match begin.key {
            "vehicle_auto_center" => {
                let expected = mouse::vehicle_auto_center_mode().ini_value();
                begin
                    .values
                    .iter()
                    .position(|(v, _)| *v == expected)
                    .unwrap_or(0)
            }
            "sensitivity" => {
                let cur = mouse::look_sensitivity();
                begin
                    .values
                    .iter()
                    .enumerate()
                    .filter_map(|(index, (v, _))| {
                        v.parse::<f32>()
                            .ok()
                            .map(|item| (index, (item - cur).abs()))
                    })
                    .min_by(|first, second| first.1.total_cmp(&second.1))
                    .map_or(0, |(index, _)| index)
            }
            "invert_y" => usize::from(mouse::look_invert_y()),
            "wheel_invert" => usize::from(mouse::wheel_invert()),
            _ => controls_value(begin.key)
                .and_then(|this_value| begin.values.iter().position(|(v, _)| *v == this_value))
                .unwrap_or_else(|| default_of(begin)),
        };
    }
    let retained = store::value(current_state, begin.key);
    retained
        .and_then(|this_retained| begin.values.iter().position(|(v, _)| *v == this_retained))
        .unwrap_or_else(|| default_of(begin))
}

/// The value an option has when the file has none: the first, but for the panels' size, whose
/// default (100 %) is in the middle so that smaller sizes come before it.
fn default_of(begin: &Start) -> usize {
    if begin.key == "panel_scale" {
        begin
            .values
            .iter()
            .position(|(v, _)| *v == "100")
            .unwrap_or(0)
    } else {
        0
    }
}

pub(super) fn wire_default(o: &Start) -> Option<&'static str> {
    if matches!(o.key, "mixed_input" | "panel_shown") {
        return None;
    }
    Some(o.values[default_of(o)].0).filter(|item| !item.is_empty())
}

pub(super) fn variable(begin: &Start) -> Option<&'static str> {
    match begin.first {
        _ if begin.key == "depth_of_field" => Some("VELO_DOF"),
        _ if begin.key == "rain_fix" => Some("VELO_RAIN_FIX"),
        Some(first) if !first.starts_with("--") => Some(first),
        _ => None,
    }
}

pub(super) fn live(o: &Start) -> bool {
    o.store == Store::Controls
        || o.key.starts_with("panel_")
        || matches!(
            o.key,
            "mixed_input" | "depth_of_field" | "rain_fix" | "display_mode"
        )
}

pub(super) fn kept(begin: &Start) -> bool {
    begin.key != "panel_shown"
}

/// Whether what goes first (the environment, the command line) fixes the option.
pub(super) fn fixed(number: usize) -> bool {
    match STARTS[number].first {
        Some(first) if first.starts_with("--") => {
            env::args().any(|item| item == first || item.starts_with(&format!("{first}=")))
        }
        Some(variable) => fixed_by_user(variable),
        None => false,
    }
}

pub(super) fn is_set_by_menu(variable: &str) -> bool {
    SET_BY_MENU
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .contains(&variable)
}

/// Only keys applied from the raw TOML override table are permanent configuration locks.
static OVERRIDES: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn record_override(variable: &str) {
    let mut keys = OVERRIDES.lock().unwrap_or_else(|error| error.into_inner());
    if !keys
        .iter()
        .any(|lookup_key| lookup_key.eq_ignore_ascii_case(variable))
    {
        keys.push(variable.to_owned());
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct LockPolicy {
    pub(super) benchmark: bool,
    pub(super) launch: bool,
}

impl LockPolicy {
    pub(super) fn startup() -> Self {
        Self {
            benchmark: env::var_os("VELO_BENCH_PROFILE").is_some(),
            launch: env::var("VELO_LOCK_ENV").is_ok_and(|value| value.trim() == "1"),
        }
    }

    pub(super) fn reason(self, variable: &str, seeded: bool) -> Option<LockReason> {
        if explicit_override(variable) {
            Some(LockReason::Override)
        } else if seeded && self.benchmark {
            Some(LockReason::Benchmark)
        } else if seeded && self.launch {
            Some(LockReason::Launch)
        } else {
            None
        }
    }
}

pub(super) fn explicit_override(variable: &str) -> bool {
    OVERRIDES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .any(|overrides| overrides.eq_ignore_ascii_case(variable))
}

pub(super) fn fixed_by_user(variable: &str) -> bool {
    LockPolicy::startup()
        .reason(variable, launch_seed(variable))
        .is_some()
}

pub(super) fn launch_seed(variable: &str) -> bool {
    env::var_os(variable).is_some_and(|value| !value.is_empty()) && !is_set_by_menu(variable)
}

/// The variables `velo run` set from the menu's file (not fixed by the user).
static SET_BY_MENU: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Notes that `var` was set from the menu's file at the start.
pub fn set_by_menu(variable: &'static str) {
    let mut list = SET_BY_MENU
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if !list.contains(&variable) {
        list.push(variable);
    }
}

/// A start option set to its value `to` and kept.
pub(super) fn set(current_state: &mut State, number: usize, destination: usize) -> io::Result<()> {
    let this_start = &STARTS[number];
    if fixed(number) {
        return Ok(());
    }
    let value = this_start.values[destination].0;
    current_state.store.edited.insert(this_start.key);
    if this_start.key == "panel_shown" {
        // At once and not kept: the panel at the start is `perf_overlay`'s.
        perf::set_size(Size::of(destination as u32));
        println!(
            "settings       menu: panel_shown -> {}",
            name(this_start.values[destination].1)
        );
        return Ok(());
    }
    if this_start.key == "mixed_input" {
        let enabled = value == "on";
        let persisted = store::persisted_mixed_input_value(
            enabled,
            crate::modules::gameinput::mouse::controls_mode(),
        );
        store::write_value(current_state, this_start.key, persisted)?;
        gameinput::set_mixed_input_enabled(enabled);
        println!(
            "settings       menu: mixed_input -> {}",
            name(this_start.values[destination].1)
        );
        return Ok(());
    }
    if this_start.key == "depth_of_field" {
        let enabled = value == "on";
        store::set_value(
            current_state,
            this_start.key,
            (destination != default_of(this_start)).then_some(value),
        );
        set_dof_enabled(enabled);
        println!(
            "settings       menu: depth_of_field -> {}",
            name(this_start.values[destination].1)
        );
        return Ok(());
    }
    if this_start.key == "rain_fix" {
        let enabled = value == "1";
        store::set_value(
            current_state,
            this_start.key,
            (destination != default_of(this_start)).then_some(value),
        );
        set_rain_fix_enabled(enabled);
        println!(
            "settings       menu: rain_fix -> {}",
            name(this_start.values[destination].1)
        );
        return Ok(());
    }
    match this_start.store {
        Store::Menu => store::write_value(
            current_state,
            this_start.key,
            (destination != default_of(this_start) && !value.is_empty()).then_some(value),
        )?,
        Store::Controls => {
            use crate::modules::gameinput::mouse;
            let live_resource = match this_start.key {
                "vehicle_auto_center" => mouse::AutoCenterMode::parse(value)
                    .map(mouse::set_vehicle_auto_center_mode)
                    .unwrap_or_else(|| Err(format!("invalid mode: {value}"))),
                "sensitivity" => value
                    .parse::<f32>()
                    .map_err(|error| error.to_string())
                    .and_then(mouse::set_sensitivity),
                "invert_y" => mouse::set_invert_y(value == "1"),
                "wheel_invert" => mouse::set_wheel_invert(value == "1"),
                _ => set_controls_value(this_start.key, value)
                    .map(|()| controls_path())
                    .map_err(|error| error.to_string()),
            };
            match live_resource {
                Ok(_) => {
                    println!(
                        "settings       menu: {} -> {}",
                        this_start.key,
                        name(this_start.values[destination].1)
                    );
                    return Ok(());
                }
                Err(error) => {
                    println!("settings       menu: controls.ini not written ({error})");
                    return Err(io::Error::other(error));
                }
            }
        }
    }
    if this_start.key.starts_with("panel_") {
        // At once: the panels read it at their next painting.
        panels::set(this_start.key, value);
        println!(
            "settings       menu: {} -> {}",
            this_start.key,
            name(this_start.values[destination].1)
        );
        return Ok(());
    }
    if this_start.key == "perf_overlay_style" {
        perf::set_style(Style::from_setting(value));
        println!(
            "settings       menu: perf_overlay_style -> {}",
            name(this_start.values[destination].1)
        );
        return Ok(());
    }
    if this_start.key == "shader_toast" {
        perf::set_shader_toast(value != "0");
        println!(
            "settings       menu: shader_toast -> {}",
            name(this_start.values[destination].1)
        );
        return Ok(());
    }
    if this_start.key == "display_mode" {
        // Also at once, as Alt+Enter does.
        let current_time = velo_gpu::set_borderless(matches!(value, "borderless" | "fullscreen"));
        println!(
            "settings       menu: display_mode -> {}{}",
            name(this_start.values[destination].1),
            if current_time {
                ""
            } else {
                " at the next start"
            }
        );
        return Ok(());
    }
    println!(
        "settings       menu: {} at the next start -> {}",
        this_start.key,
        name(this_start.values[destination].1)
    );
    Ok(())
}

/// Alt+Enter switched the window (`velo_gpu::on_alt_enter`): the display
/// mode is kept as the menu's row keeps it, so the row shows what is on the
/// screen and the next start opens in it. Nothing is kept while the
/// environment or the command line fixes the option, as it goes first at the
/// next start anyway.
pub(super) fn alt_enter_switched(current_state: &mut State, borderless: bool) {
    let Some(i) = STARTS
        .iter()
        .position(|this_start| this_start.key == "display_mode")
    else {
        return;
    };
    if fixed(i) {
        return;
    }
    let this_start = &STARTS[i];
    let desired = if borderless { "borderless" } else { "windowed" };
    let destination = this_start
        .values
        .iter()
        .position(|(v, _)| *v == desired)
        .unwrap_or(0);
    if current(current_state, i) == destination {
        return;
    }
    store::set_value(
        current_state,
        this_start.key,
        (destination != 0).then_some(this_start.values[destination].0),
    );
    println!(
        "settings       Alt+Enter: display_mode -> {} (kept for the next start)",
        name(this_start.values[destination].1)
    );
}

// ---------------------------------------------------------------- restart

/// Starts velo again with the same command line and ends this run. The
/// variables `velo run` set from the menu's file are left out, so the new
/// run reads that file again. False if the new run could not be started.
/// Removes environment variables seeded from the menu/config file so a
/// relaunched child re-reads the file cleanly without locking F10 controls.
pub fn remove_menu_env_on(command: &mut Command) {
    for variable in SET_BY_MENU
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
    {
        command.env_remove(variable);
    }
}

// ------------------------------------------------------------ shader heap

/// The driver profile's heap size, or the driver default if no size is set.
type HeapStatus = Option<Option<u32>>;
static HEAP: Mutex<HeapStatus> = Mutex::new(None);
static READ_HEAP: OnceLock<fn() -> HeapStatus> = OnceLock::new();

/// The startup profile read and the query to use after an elevated write.
pub fn shader_heap_is(status: HeapStatus, read: fn() -> HeapStatus) {
    *HEAP.lock().unwrap_or_else(|error| error.into_inner()) = status;
    let _ = READ_HEAP.set(read);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A start option toggled in a UTF-16 controls.ini (PowerShell 5's `>`)
    /// changes its line and keeps the others, instead of writing a file of
    /// that one line.
    #[test]
    fn a_toggle_in_a_utf16_controls_ini_keeps_its_other_lines() {
        let folder = std::env::temp_dir().join(format!("velo-extra-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        let file_path = folder.join("controls.ini");
        let contents = "jump = E\r\nkeyboard_driving = 0\r\nsensitivity = 2\r\n";
        let mut raw_bytes = vec![0xFF, 0xFE];
        raw_bytes.extend(contents.encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&file_path, raw_bytes).expect("the file written");
        set_controls_value_at(&file_path, "keyboard_driving", "1").expect("written");
        let later = std::fs::read_to_string(&file_path).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(
            later,
            "jump = E\r\nkeyboard_driving = 1\r\nsensitivity = 2\r\n"
        );
    }

    /// A missing controls.ini is made with the one line; one that is there
    /// but cannot be read (here a folder by that name) is not written over.
    #[test]
    fn a_controls_ini_that_cannot_be_read_is_not_written_over() {
        let folder = std::env::temp_dir().join(format!("velo-extra-unread-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("folder.ini")).expect("a scratch folder");
        let missing = folder.join("missing.ini");
        set_controls_value_at(&missing, "keyboard_driving", "1").expect("made");
        let created = std::fs::read_to_string(&missing).unwrap_or_default();
        let rejected = set_controls_value_at(&folder.join("folder.ini"), "keyboard_driving", "1");
        let still_a_folder = folder.join("folder.ini").is_dir();
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(created, "keyboard_driving = 1\r\n");
        assert!(rejected.is_err());
        assert!(still_a_folder);
    }

    /// Alt+Enter keeps the mode it switched to in the menu's file, the way
    /// the menu's row does: borderless written, windowed (the default) taken
    /// out, and a switch to what is already kept writes nothing.
    #[test]
    fn alt_enter_keeps_the_display_mode_for_the_next_start() {
        if fixed(
            STARTS
                .iter()
                .position(|begin| begin.key == "display_mode")
                .expect("display_mode"),
        ) {
            return; // VELO_DISPLAY_MODE set where the tests run: the option is fixed
        }
        let folder =
            std::env::temp_dir().join(format!("velo-extra-alt-enter-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        let mut current_state = State {
            path: folder.join("settings.ini"),
            file: super::super::file::File::parse(""),
            opts: Vec::new(),
            store: super::super::store::Store::default(),
            manager: None,
            live: false,
            applied: false,
        };
        let retained = |current_state: &State| store::value(current_state, "display_mode");
        alt_enter_switched(&mut current_state, true);
        let after_on = retained(&current_state);
        let file_on = std::fs::read_to_string(folder.join("menu_style.ini")).unwrap_or_default();
        alt_enter_switched(&mut current_state, true);
        let after_again = retained(&current_state);
        alt_enter_switched(&mut current_state, false);
        let after_off = retained(&current_state);
        let file_off = std::fs::read_to_string(folder.join("menu_style.ini")).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(after_on.as_deref(), Some("borderless"));
        assert!(file_on.contains("display_mode = borderless"), "{file_on:?}");
        assert_eq!(after_again.as_deref(), Some("borderless"));
        assert_eq!(after_off, None);
        assert!(!file_off.contains("display_mode"), "{file_off:?}");
    }

    #[test]
    fn every_start_option_has_a_default_first_and_distinct_values() {
        for begin in STARTS {
            let mut visited: Vec<&str> = Vec::new();
            for (v, _) in begin.values {
                assert!(!visited.contains(v), "{}: {v} twice", begin.key);
                visited.push(v);
            }
        }
    }
}
