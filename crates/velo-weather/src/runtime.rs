//! Each tick: look at the game, let the brain decide, do it.

use crate::hook;
use std::collections::HashMap;
use std::sync::Mutex;

#[cfg(not(test))]
use windows_sys::Win32::System::SystemInformation::GetTickCount64 as uptime_ms;

use crate::Settings;
use crate::brain::{self, Act, Holder, Kind, Look, Season, SpellKind};
#[cfg(test)]
use crate::game::fake::uptime_ms;
use crate::game::{self, Natives, bool_arg, f32_arg, id, u32_arg};

/// A line only development mode writes (diagnostics builds, `VELO_WEATHER_DEV`).
macro_rules! dlog {
    ($self:ident, $($a:tt)*) => {
        if $self.dev() {
            tracing::debug!($($a)*)
        }
    };
}

/// The story-mission controller script: loaded while a story mission runs.
const MISSION_CONTROLLER: u32 = 0xB63F_E7D7;
const MISSION_CHECK_MS: u64 = 500;
const DATA_CHECK_MS: u64 = 1_000;
/// In a fair spell, how often the season is checked (a mission may have changed it).
const FAIR_SEASON_CHECK_MS: u64 = 10_000;
/// Development fast clock: in-game minutes per real second (an in-game hour in 60 s).
#[cfg(feature = "diagnostics")]
const FAST_MINUTES_PER_SECOND: u64 = 1;
/// The game's own transition runs this much longer than the brain's blend, so the hold lands while
/// it is still (just) running: the weather never falls back to the old one in between.
const TRANSITION_STRETCH: f32 = 1.03;

/// Development tour: the rain and storm types, each blended to and held for a while, with the rain
/// that reaches the camera measured.
#[cfg(feature = "diagnostics")]
const TOUR: &[&str] = &[
    "am_drizzle",
    "am_shower",
    "am_rain",
    "am_heavyrain",
    "am_thunder",
    "am_thunder_lightning",
    "am_thunder_storm",
    "am_tropical_storm",
    "am_hurricane",
    "am_rain_su",
    "am_heavyrain_su",
    "am_thunder_storm_su",
    "am_thunder_storm_au",
    "am_tropical_storm_au",
];
#[cfg(feature = "diagnostics")]
const TOUR_BLEND_MS: u64 = 15_000;
#[cfg(feature = "diagnostics")]
const TOUR_HOLD_MS: u64 = 45_000;

/// The development tour's progress.
#[cfg(feature = "diagnostics")]
struct Tour {
    step: usize,
    /// When this type's blend started (game timer ms).
    started: u64,
    held: bool,
    samples: Vec<f32>,
    results: Vec<(String, f32, f32)>,
}

/// Development state: the keys' last states, the status and rain lines, the tour.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct DevState {
    keys_down: [bool; 5],
    last_status: u64,
    last_weather_logged: (u32, u32),
    last_rain_logged: f32,
    tour: Option<Tour>,
}

pub struct Runtime {
    pub cfg: Settings,
    pub n: Natives,
    pub eng: game::Engine,
    seed: u64,
    possible: bool,
    pub weather: Option<brain::Engine>,
    pub index: HashMap<Kind, i32>,
    /// The season fair spells put the game on: the chapter reached's.
    fair_season: Option<Season>,
    data_ready: bool,
    last_data_check: u64,
    hold_by_engine: bool,
    clear_by_engine: bool,
    last_mission_check: u64,
    in_mission: bool,
    mission_known: bool,
    last_fair_check: u64,
    last_idle: Option<brain::Idle>,
    last_spell: Option<(SpellKind, i64)>,
    ticks: u64,
    first_tick_logged: bool,
    bad_from_logged: bool,
    checked_from: Option<(u32, bool)>,
    next_flash: u64,
    #[cfg(feature = "diagnostics")]
    dev_state: DevState,
}

static RT: Mutex<Option<Runtime>> = Mutex::new(None);

fn hours(minimum: i64) -> String {
    format!("{}h{:02}", minimum.max(0) / 60, minimum.max(0) % 60)
}

impl Runtime {
    pub fn new(
        config: Settings,
        natives: Natives,
        mut eng: game::Engine,
        random_seed: u64,
    ) -> Runtime {
        eng.faults = natives.faults.clone();
        Runtime {
            cfg: config,
            n: natives,
            eng,
            seed: random_seed,
            possible: false,
            weather: None,
            index: HashMap::new(),
            fair_season: None,
            data_ready: false,
            last_data_check: 0,
            hold_by_engine: false,
            clear_by_engine: false,
            last_mission_check: 0,
            in_mission: false,
            mission_known: false,
            last_fair_check: 0,
            last_idle: None,
            last_spell: None,
            ticks: 0,
            first_tick_logged: false,
            bad_from_logged: false,
            checked_from: None,
            next_flash: 0,
            #[cfg(feature = "diagnostics")]
            dev_state: DevState {
                last_rain_logged: -1.0,
                ..DevState::default()
            },
        }
    }

    /// Development mode (only in a diagnostics build).
    fn dev(&self) -> bool {
        #[cfg(feature = "diagnostics")]
        return self.cfg.dev.on;
        #[cfg(not(feature = "diagnostics"))]
        false
    }

    /// The development fast clock.
    fn fast(&self) -> bool {
        #[cfg(feature = "diagnostics")]
        return self.cfg.dev.on && self.cfg.dev.fast;
        #[cfg(not(feature = "diagnostics"))]
        false
    }

    /// What this build allows (before the game's data is loaded). `false`: nothing to do.
    pub fn prepare(&mut self) -> bool {
        self.hold_by_engine = self.eng.reset_forced_fn.is_some()
            && self.eng.set_now_persist_fn.is_some()
            && self.eng.index_fn.is_some();
        self.clear_by_engine = self.eng.clear_persist_fn.is_some();
        let can_step =
            self.n.has(id::SET_CURR_WEATHER_STATE) && self.n.has(id::GET_CURR_WEATHER_STATE);
        let can_hold = self.hold_by_engine || self.n.has(id::SET_WEATHER_TYPE);
        let can_clear = self.clear_by_engine || self.n.has(id::CLEAR_WEATHER_TYPE_PERSIST);
        // The game's blend stores the weather indices unchecked: every weather must be checked first.
        let can_check = self.eng.index_fn.is_some();
        let can_clock = [
            id::GET_CLOCK_MINUTES,
            id::GET_CLOCK_HOURS,
            id::GET_CLOCK_DAY_OF_MONTH,
            id::GET_CLOCK_MONTH,
            id::GET_CLOCK_YEAR,
        ]
        .iter()
        .all(|&item| self.n.has(item));
        tracing::info!(
            "weather: holding the weather: {}; letting go: {}; who holds it: {}; weathers checkable: {}; game clock: {}",
            if self.n.has(id::SET_WEATHER_TYPE) {
                "script command"
            } else if can_hold {
                "engine"
            } else {
                "NOT POSSIBLE"
            },
            if self.n.has(id::CLEAR_WEATHER_TYPE_PERSIST) {
                "script command"
            } else if can_clear {
                "engine"
            } else {
                "NOT POSSIBLE"
            },
            if self.eng.persist.is_some() {
                "readable"
            } else {
                "not readable"
            },
            if can_check { "yes" } else { "no" },
            if can_clock {
                "readable"
            } else {
                "NOT READABLE"
            },
        );
        if !self.n.has(id::SET_SEASON_AND_CYCLE)
            || !self.n.has(id::GET_SEASON)
            || !self.n.has(id::GET_SEASON_CYCLE)
        {
            tracing::info!(
                "weather: season commands missing: fair spells use whatever season the game is on"
            );
        }
        if self.eng.threads.is_none() {
            tracing::warn!(
                "weather: story missions can't be told apart in this build: the varied weather changes the weather in missions too"
            );
        }
        self.possible = can_step && can_hold && can_clear && can_check && can_clock;
        if self.possible {
            tracing::info!(
                "weather: spells: {}% fair (the game's own weather for the chapter reached), the rest unsettled; spells of {} to {} in-game hours; variance {}; hurricanes {}{}",
                self.cfg.fair_share,
                self.cfg.spell_hours.0,
                self.cfg.spell_hours.1,
                self.cfg.variance.name(),
                if self.cfg.hurricanes { "on" } else { "off" },
                if self.fast() {
                    "; DEVELOPMENT FAST CLOCK: an in-game hour lasts 60 real seconds for the spells"
                } else {
                    ""
                }
            );
        } else {
            tracing::warn!(
                "weather: the varied weather can't run in this build (a command or engine function it needs is missing)"
            );
        }
        self.possible
    }

    fn season(&mut self) -> (u32, u32) {
        // SAFETY: no arguments.
        unsafe {
            (
                self.n.u32(id::GET_SEASON, &[]).unwrap_or(0),
                self.n.u32(id::GET_SEASON_CYCLE, &[]).unwrap_or(0),
            )
        }
    }

    /// Once the game's weather data is loaded: which weathers it has; the brain starts.
    fn resolve_data(&mut self, current_time: u64) {
        if self.data_ready
            || current_time.wrapping_sub(self.last_data_check) < DATA_CHECK_MS
                && self.last_data_check != 0
        {
            return;
        }
        self.last_data_check = current_time.max(1);
        let types = self.eng.weather_types();
        if types.is_empty()
            || self.eng.weather_index(Kind::Sunny.hash()).is_none()
                && self.eng.weather_index(Kind::Clear.hash()).is_none()
        {
            return; // not loaded yet
        }
        let (season, cycle) = self.season();
        if season == 0 && self.n.has(id::GET_SEASON) {
            return; // the season isn't loaded yet either
        }
        self.data_ready = true;
        tracing::info!(
            "weather: the game's weather is loaded: {} types",
            types.len()
        );
        if self.dev() {
            let names: Vec<String> = types
                .iter()
                .map(|&this_types| format!("{} ({this_types:#010x})", brain::hash_name(this_types)))
                .collect();
            dlog!(
                self,
                "weather: the game's weather types: {}",
                names.join(", ")
            );
            let table = self.eng.season_table();
            if !table.is_empty() {
                let list: Vec<String> = table
                    .iter()
                    .map(|(s, cycles)| {
                        format!(
                            "{} [{}]",
                            brain::season_name(*s, 0).split(' ').next().unwrap_or("?"),
                            cycles
                                .iter()
                                .map(|this_cycle| format!("{this_cycle:#010x}"))
                                .collect::<Vec<_>>()
                                .join(" ")
                        )
                    })
                    .collect();
                dlog!(
                    self,
                    "weather: the game's seasons and their cycles: {}",
                    list.join("; ")
                );
            }
            #[cfg(feature = "diagnostics")]
            self.log_sky_presets();
        }
        // Fair spells: the season of the chapter the save has reached (the game's own weather for
        // where you are in the story).
        self.fair_season = self.chapter_season(season, cycle);
        tracing::info!(
            "weather: the save is on {} ({season:#010x}/{cycle:#010x}); fair spells use {}",
            brain::season_name(season, cycle),
            self.fair_season
                .map_or("the game's season as it is (no chapter reached yet)", |s| s
                    .name)
        );
        self.ensure_fair_season();
        let mut available = Vec::new();
        for item in Kind::ALL {
            if let Some(i) = self.eng.weather_index(item.hash()) {
                self.index.insert(item, i);
                available.push(item);
            }
        }
        let missing: Vec<&str> = Kind::ALL
            .iter()
            .filter(|this_all| !available.contains(this_all))
            .map(|this_all| this_all.name())
            .collect();
        tracing::info!(
            "weather: weathers the spells can use: {}{}",
            available
                .iter()
                .map(|k| k.name())
                .collect::<Vec<_>>()
                .join(", "),
            if missing.is_empty() {
                String::new()
            } else {
                format!("; not in this game: {}", missing.join(", "))
            }
        );
        if available
            .iter()
            .filter(|this_available| !this_available.is_fair())
            .count()
            >= 3
        {
            let tuning = brain::Tuning::new(
                self.cfg.variance,
                self.cfg.hurricanes,
                self.cfg.fair_share,
                self.cfg.spell_hours,
                self.fast(),
            );
            #[allow(unused_mut)]
            let mut engine = brain::Engine::new(tuning, self.seed, available);
            #[cfg(feature = "diagnostics")]
            if let Some(k) = self.cfg.dev.force {
                if engine.available.contains(&k) {
                    engine.forced = Some(k);
                    tracing::info!(
                        "weather: force = {}: holding it all the time instead of the spells",
                        k.name()
                    );
                } else {
                    tracing::info!(
                        "weather: force = {}: not in this game, the spells run instead",
                        k.name()
                    );
                }
            }
            self.weather = Some(engine);
            tracing::info!("weather: spells running");
            #[cfg(feature = "diagnostics")]
            if self.cfg.dev.on && self.cfg.dev.tour && self.eng.rain.is_some() {
                self.dev_state.tour = Some(Tour {
                    step: 0,
                    started: 0,
                    held: false,
                    samples: Vec::new(),
                    results: Vec::new(),
                });
                tracing::info!(
                    "weather: TOUR: {} rain and storm types, each blended to and held {} s while the rain at the camera is measured (about {} minutes). Stay outside in free roam. The spells start after it.",
                    TOUR.len(),
                    TOUR_HOLD_MS / 1000,
                    (TOUR.len() as u64 * (TOUR_BLEND_MS + TOUR_HOLD_MS)).div_ceil(60_000)
                );
            }
        } else {
            tracing::warn!("weather: spells OFF (fewer than three usable weathers)");
        }
    }

    #[cfg(feature = "diagnostics")]
    fn log_sky_presets(&self) {
        let presets = self.eng.sky_presets();
        let mut groups: Vec<(usize, Vec<String>)> = Vec::new();
        for (index, (h, p)) in presets.iter().enumerate() {
            let label = format!("#{index} {}", brain::hash_name(*h));
            match groups.iter_mut().find(|(gp, _)| gp == p) {
                Some((_, v)) => v.push(label),
                None => groups.push((*p, vec![label])),
            }
        }
        let rain_preset = presets.get(36).map(|this_preset| this_preset.1);
        tracing::debug!(
            "weather: sky presets: {} weather types share {} presets",
            presets.len(),
            groups.len()
        );
        for (gi, (p, v)) in groups.iter().enumerate() {
            tracing::debug!(
                "weather:   preset {gi}{}: {}",
                if Some(*p) == rain_preset {
                    " (am_rain's)"
                } else {
                    ""
                },
                v.join(", ")
            );
        }
    }

    // --- Reading the game --------------------------------------------------------------------------

    fn now_ms(&mut self) -> u64 {
        // SAFETY: on the tick (a game script thread); no arguments.
        match unsafe { self.n.u32(id::GET_GAME_TIMER, &[]) } {
            Some(t) => t as u64,
            // SAFETY: plain query.
            None => unsafe { uptime_ms() },
        }
    }

    /// In-game minutes, and the hour. With the development fast clock, minutes run 1 per real
    /// second (from the game timer) instead.
    fn clock(&mut self, now_millis: u64) -> (i64, u32) {
        // SAFETY: no arguments.
        let (y, mo, d, h, mi) = unsafe {
            (
                self.n.u32(id::GET_CLOCK_YEAR, &[]).unwrap_or(0),
                self.n.u32(id::GET_CLOCK_MONTH, &[]).unwrap_or(0),
                self.n.u32(id::GET_CLOCK_DAY_OF_MONTH, &[]).unwrap_or(0),
                self.n.u32(id::GET_CLOCK_HOURS, &[]).unwrap_or(12).min(23),
                self.n.u32(id::GET_CLOCK_MINUTES, &[]).unwrap_or(0).min(59),
            )
        };
        #[cfg(feature = "diagnostics")]
        if self.fast() {
            return ((now_millis / 1000 * FAST_MINUTES_PER_SECOND) as i64, h);
        }
        let _ = now_millis;
        (brain::clock_minutes(y, mo, d, h, mi), h)
    }

    fn weather_state(&mut self) -> (u32, u32, f32) {
        let mut output = [0u64; 3];
        let p = output.as_mut_ptr() as u64;
        // SAFETY: three writable slots of ours (the command writes 4 bytes through each).
        let call_result = unsafe { self.n.call(id::GET_CURR_WEATHER_STATE, &[p, p + 8, p + 16]) };
        if call_result.is_none() {
            return (0, 0, 0.0);
        }
        (
            output[0] as u32,
            output[1] as u32,
            f32::from_bits(output[2] as u32),
        )
    }

    fn quiet(&mut self) -> bool {
        // SAFETY: no arguments.
        unsafe {
            self.n.bool(id::IS_SCREEN_FADED_OUT).unwrap_or(false)
                || self
                    .n
                    .bool(id::GET_IS_LOADING_SCREEN_ACTIVE)
                    .unwrap_or(false)
                || self
                    .n
                    .bool(id::IS_PLAYER_SWITCH_IN_PROGRESS)
                    .unwrap_or(false)
        }
    }

    fn check_mission(&mut self, current_time: u64) {
        if current_time.wrapping_sub(self.last_mission_check) < MISSION_CHECK_MS
            && self.last_mission_check != 0
        {
            return;
        }
        self.last_mission_check = current_time.max(1);
        let Some(scripts) = self.eng.running_scripts() else {
            if self.mission_known {
                tracing::warn!(
                    "weather: the script table stopped being readable: missions can't be told apart now"
                );
            }
            self.mission_known = false;
            self.in_mission = false;
            return;
        };
        if !self.mission_known {
            tracing::info!(
                "weather: script table readable: {} scripts running",
                scripts.len()
            );
        }
        self.mission_known = true;
        let m = scripts.contains(&MISSION_CONTROLLER);
        if m != self.in_mission {
            tracing::info!(
                "weather: {}",
                if m {
                    "story mission started: the mission's weather plays"
                } else {
                    "story mission over"
                }
            );
        }
        self.in_mission = m;
    }

    fn holder(&self) -> Holder {
        let Some(p) = self.eng.persisting() else {
            return Holder::Unknown;
        };
        if p < 0 {
            return Holder::Nobody;
        }
        let retained = self.weather.as_ref().and_then(|w| w.held);
        match retained.and_then(|this_retained| self.index.get(&this_retained)) {
            Some(&i) if i == p => Holder::Us,
            _ => Holder::Other,
        }
    }

    // --- Doing ----------------------------------------------------------------------------------------

    fn release(&mut self) {
        // The game's own command first: it finds where the natural cycle should be, blends there
        // and then clears the hold. The engine call (an abrupt clear) is the fallback.
        let by_command =
            // SAFETY: no arguments.
            self.n.has(id::CLEAR_WEATHER_TYPE_PERSIST) && unsafe { self.n.call(id::CLEAR_WEATHER_TYPE_PERSIST, &[]) }.is_some();
        if !by_command && self.clear_by_engine {
            self.eng.clear();
        }
    }

    /// Starts the game's own transition to weather `hash` over `secs` (a hash the game has).
    fn transition(&mut self, digest: u32, seconds: f32) {
        // SAFETY: (u32 weather, bool now, bool hold, bool blend, f32 seconds, bool flags, bool):
        // with blend and seconds, the game's forced transition to the type.
        unsafe {
            self.n.call(
                id::SET_WEATHER_TYPE,
                &[
                    u32_arg(digest),
                    bool_arg(false),
                    bool_arg(false),
                    bool_arg(true),
                    f32_arg(seconds.max(0.5)),
                    bool_arg(false),
                    bool_arg(false),
                ],
            )
        };
    }

    /// Holds weather `hash` now (a hash the game has).
    fn hold_hash(&mut self, digest: u32) {
        // SAFETY: (u32 weather, bool now, bool hold, bool blend, f32 seconds, bool flags, bool).
        unsafe {
            self.n.call(
                id::SET_WEATHER_TYPE,
                &[
                    u32_arg(digest),
                    bool_arg(true),
                    bool_arg(true),
                    bool_arg(false),
                    f32_arg(0.0),
                    bool_arg(false),
                    bool_arg(false),
                ],
            )
        };
    }

    /// The development tour, one tick. `true` while it runs (the spells wait).
    #[cfg(feature = "diagnostics")]
    fn tour_tick(&mut self, look: &Look) -> bool {
        let Some(mut tour) = self.dev_state.tour.take() else {
            return false;
        };
        if look.busy || look.quiet {
            self.dev_state.tour = Some(tour);
            return true;
        }
        let rain = self.eng.rain_now().unwrap_or(0.0);
        loop {
            let Some(name) = TOUR.get(tour.step) else {
                let mut this_results = tour.results.clone();
                this_results.sort_by(|first, second| {
                    second
                        .1
                        .partial_cmp(&first.1)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                tracing::info!(
                    "weather: TOUR done. Rain at the camera while held (average / most), wettest first:"
                );
                for (n, avg, max) in &this_results {
                    tracing::info!("weather:   {n:24} {avg:.2} / {max:.2}");
                }
                self.release();
                tracing::info!("weather: TOUR: weather handed back; the spells start now");
                return false;
            };
            let digest = brain::joaat(name);
            if self.eng.weather_index(digest).is_none() {
                tracing::info!("weather: TOUR: {name} is not in this game, skipped");
                tour.step += 1;
                continue;
            }
            if tour.started == 0 {
                tour.started = look.now_ms.max(1);
                tour.held = false;
                tour.samples.clear();
                self.transition(digest, TOUR_BLEND_MS as f32 / 1000.0 * TRANSITION_STRETCH);
                tracing::info!(
                    "weather: TOUR {}/{}: blending to {name}",
                    tour.step + 1,
                    TOUR.len()
                );
                break;
            }
            let age = look.now_ms.saturating_sub(tour.started);
            if !tour.held && age >= TOUR_BLEND_MS {
                self.hold_hash(digest);
                tour.held = true;
            }
            if tour.held {
                tour.samples.push(rain);
            }
            if age >= TOUR_BLEND_MS + TOUR_HOLD_MS {
                let n = tour.samples.len().max(1) as f32;
                let avg = tour.samples.iter().sum::<f32>() / n;
                let max = tour.samples.iter().cloned().fold(0.0f32, f32::max);
                tracing::info!(
                    "weather: TOUR {}/{}: {name}: rain at the camera {avg:.2} on average, {max:.2} at most",
                    tour.step + 1,
                    TOUR.len()
                );
                tour.results.push((name.to_string(), avg, max));
                tour.step += 1;
                tour.started = 0;
                continue;
            }
            break;
        }
        self.dev_state.tour = Some(tour);
        true
    }

    /// Lightning now and then while the brain holds a thundery weather.
    fn lightning(&mut self, look: &Look) {
        let stormy = self
            .weather
            .as_ref()
            .and_then(|w| w.held)
            .is_some_and(|value| value.is_stormy());
        if !stormy || look.busy || look.quiet || !self.n.has(id::FORCE_LIGHTNING_FLASH) {
            self.next_flash = 0;
            return;
        }
        if self.next_flash == 0 {
            self.next_flash =
                look.now_ms + 5_000 + (look.now_ms.wrapping_mul(2_654_435_761) % 20_000);
            return;
        }
        if look.now_ms >= self.next_flash {
            // SAFETY: no arguments.
            unsafe { self.n.call(id::FORCE_LIGHTNING_FLASH, &[]) };
            dlog!(self, "weather: lightning");
            // Every 8 to 40 s.
            self.next_flash =
                look.now_ms + 8_000 + (look.now_ms.wrapping_mul(2_654_435_761) % 32_000);
        }
    }

    /// The season of the chapter the save has reached (`None` before chapter 1).
    fn chapter_season(&mut self, season: u32, cycle: u32) -> Option<Season> {
        let can_read = self.n.has(id::IS_STORY_FLAG_SET);
        let n = &mut self.n;
        let located = brain::chapter_season(
            // SAFETY: (u32 flag) -> bool: the read-only lookup.
            |flag| {
                can_read
                    && unsafe { n.call(id::IS_STORY_FLAG_SET, &[u32_arg(flag)]) }
                        .is_some_and(|value| value[0] & 0xFF != 0)
            },
            season,
            cycle,
        );
        located.map(|(_, s)| s)
    }

    /// Puts the game on the season of the chapter reached, if it isn't on it.
    fn ensure_fair_season(&mut self) {
        let (s0, c0) = self.season();
        if s0 != 0 {
            if let Some(now) = self.chapter_season(s0, c0) {
                if self.fair_season != Some(now) {
                    tracing::info!("weather: chapter season: {}", now.name);
                }
                self.fair_season = Some(now);
            }
        }
        let Some(want) = self.fair_season else { return };
        if !self.n.has(id::SET_SEASON_AND_CYCLE) {
            return;
        }
        let (s, c) = self.season();
        if s == 0 || (s, c) == (want.season, want.cycle) {
            return;
        }
        // SAFETY: (u32 season, u32 cycle): the command the game's own season script uses; a pair
        // the game lacks is looked up and ignored.
        unsafe {
            self.n.call(
                id::SET_SEASON_AND_CYCLE,
                &[u32_arg(want.season), u32_arg(want.cycle)],
            )
        };
        let (ns, nc) = self.season();
        tracing::info!(
            "weather: season: {} -> {}: {}",
            brain::season_name(s, c),
            want.name,
            if (ns, nc) == (want.season, want.cycle) {
                "taken"
            } else {
                "NOT taken"
            }
        );
    }

    fn apply(&mut self, act: Act) {
        match act {
            Act::Nothing => {}
            Act::Step {
                from,
                to,
                t,
                len_ms: length_millis,
            } => {
                let from_ok = match self.checked_from {
                    Some((h, succeeded)) if h == from => succeeded,
                    _ => {
                        let succeeded = from != 0 && self.eng.weather_index(from).is_some();
                        self.checked_from = Some((from, succeeded));
                        succeeded
                    }
                };
                if !from_ok || !self.index.contains_key(&to) {
                    if !self.bad_from_logged {
                        self.bad_from_logged = true;
                        tracing::warn!(
                            "weather: blend skipped: {:#010x} -> {} is not a pair of weathers this game has",
                            from,
                            to.name()
                        );
                    }
                    return;
                }
                if self.n.has(id::SET_WEATHER_TYPE) {
                    // The game runs the transition itself (its forced transition, which runs even
                    // while a weather is held); the hold lands just before it ends.
                    if t == 0.0 {
                        let secs = length_millis as f32 / 1000.0 * TRANSITION_STRETCH;
                        self.transition(to.hash(), secs);
                        tracing::info!(
                            "weather: {} -> {} (the game blends over {:.0} s)",
                            brain::hash_name(from),
                            to.name(),
                            secs
                        );
                    }
                    return;
                }
                if t == 0.0 {
                    tracing::info!(
                        "weather: {} -> {} (blending)",
                        brain::hash_name(from),
                        to.name()
                    );
                }
                // SAFETY: (u32 from, u32 to, f32 blend, bool), both weathers checked above.
                unsafe {
                    self.n.call(
                        id::SET_CURR_WEATHER_STATE,
                        &[
                            u32_arg(from),
                            u32_arg(to.hash()),
                            f32_arg(t),
                            bool_arg(false),
                        ],
                    )
                };
            }
            Act::Hold(k) => {
                // The game's own command first: under the weather lock it resets the forced
                // transition and holds the type now (Weather_SetNowPersist, flags 0). The engine
                // call is the fallback.
                let by_command = self.index.contains_key(&k) && self.n.has(id::SET_WEATHER_TYPE);
                if by_command {
                    self.hold_hash(k.hash());
                }
                if !by_command && self.hold_by_engine {
                    if let Some(&i) = self.index.get(&k) {
                        self.eng.hold(i);
                    }
                }
                tracing::info!("weather: now {} (held)", k.name());
            }
            Act::Release => {
                self.release();
                tracing::info!("weather: handed back to the game");
            }
            Act::Fair { release } => {
                if release {
                    self.release();
                }
                self.ensure_fair_season();
            }
        }
    }

    fn log_spell(&mut self, look: &Look) {
        let Some(w) = self.weather.as_ref() else {
            return;
        };
        let Some(s) = w.spell else { return };
        if self.last_spell == Some((s.kind, s.start_min)) {
            return;
        }
        self.last_spell = Some((s.kind, s.start_min));
        let first = match w.current {
            Some(this_current) if s.kind != SpellKind::Fair => format!(
                ", starting with {} for {}",
                this_current.name(),
                hours(w.current_end_min - look.clock_min)
            ),
            _ => String::new(),
        };
        tracing::info!(
            "weather: spell: {} for {} (in-game){first}",
            s.kind.name(),
            hours(s.end_min - s.start_min)
        );
    }

    #[cfg(feature = "diagnostics")]
    fn keys(&mut self, look: &Look) {
        use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
        use windows_sys::Win32::System::Threading::GetCurrentProcessId;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId,
        };

        // Only while the game is in front.
        // SAFETY: plain window queries.
        let front = unsafe {
            let w = GetForegroundWindow();
            let mut pid = 0u32;
            GetWindowThreadProcessId(w, &mut pid);
            !w.is_null() && pid == GetCurrentProcessId()
        };
        let codes = self.cfg.dev.keys;
        for (index, &code) in codes.iter().enumerate() {
            // SAFETY: a key state query.
            let down = front && unsafe { GetAsyncKeyState(code as i32) } as u16 & 0x8000 != 0;
            let pressed = down && !self.dev_state.keys_down[index];
            self.dev_state.keys_down[index] = down;
            if !pressed {
                continue;
            }
            // SAFETY: a system sound.
            unsafe { MessageBeep(0) };
            if index == 4 {
                self.status(look);
                continue;
            }
            if self.dev_state.tour.is_some() {
                tracing::info!("weather: key: the tour is running");
                continue;
            }
            let storm = self.cfg.dev.storm;
            let Some(w) = self.weather.as_mut() else {
                tracing::info!("weather: key: the spells are not running (yet)");
                continue;
            };
            let (what, act) = match index {
                0 => ("next weather", w.next_now(look)),
                1 => ("storm system", w.storm_now(look, storm)),
                2 => ("new spell", w.new_spell_now(look)),
                _ => {
                    let enabled = !w.on;
                    (
                        if enabled {
                            "varied weather on"
                        } else {
                            "varied weather off (the game's own weather)"
                        },
                        w.set_on(enabled, look),
                    )
                }
            };
            if act == Act::Nothing && index != 3 {
                tracing::info!(
                    "weather: key: {what}: not now ({})",
                    if look.busy {
                        "a story mission runs"
                    } else if look.quiet {
                        "the screen is loading or faded"
                    } else {
                        "switched off"
                    }
                );
            } else {
                tracing::info!("weather: key: {what}");
            }
            self.apply(act);
            self.log_spell(look);
        }
    }

    #[cfg(feature = "diagnostics")]
    fn status(&mut self, l: &Look) {
        let (season, cycle) = self.season();
        let persist = self.eng.persisting();
        let w = self.weather.as_ref();
        tracing::info!(
            "weather: status: rain at the camera {}, game weather {} -> {} ({:.0}%), hour {}, season {} ({season:#010x}/{cycle:#010x}), held index {:?} ({:?}), mission {}, quiet {}, spells {:?}, spell {} ({} left), weather {} ({} left), holding {:?}, {} changes, {} spells, {} ticks, {} faults",
            self.eng
                .rain_now()
                .map_or("-".to_string(), |r| format!("{r:.2}")),
            brain::hash_name(l.from),
            brain::hash_name(l.to),
            l.blend * 100.0,
            l.hour,
            brain::season_name(season, cycle),
            persist,
            l.holder,
            if self.mission_known {
                if l.busy { "yes" } else { "no" }
            } else {
                "unknown"
            },
            l.quiet,
            w.map(|w| w.idle),
            w.and_then(|w| w.spell).map_or("-", |s| s.kind.name()),
            w.and_then(|w| w.spell_left(l)).map_or("-".into(), hours),
            w.and_then(|w| w.current).map_or("-", |k| k.name()),
            w.and_then(|w| w.weather_left(l)).map_or("-".into(), hours),
            w.and_then(|w| w.held).map(|k| k.name()),
            w.map_or(0, |w| w.changes),
            w.map_or(0, |w| w.spells),
            self.ticks,
            self.n.faults.seen()
        );
    }

    /// Development mode's share of a tick: the keys, the status line every 30 s, the game's
    /// weather and the rain at the camera when they change.
    #[cfg(feature = "diagnostics")]
    fn dev_tick(&mut self, look: &Look) {
        if !self.cfg.dev.on {
            return;
        }
        self.keys(look);
        if (look.from, look.to) != self.dev_state.last_weather_logged && look.blend.is_finite() {
            tracing::debug!(
                "weather: game weather: {} -> {} ({:.0}%)",
                brain::hash_name(look.from),
                brain::hash_name(look.to),
                look.blend * 100.0
            );
            self.dev_state.last_weather_logged = (look.from, look.to);
        }
        if look.now_ms.wrapping_sub(self.dev_state.last_status) >= 30_000 {
            self.dev_state.last_status = look.now_ms;
            self.status(look);
        }
        if let Some(r) = self.eng.rain_now() {
            let latest = self.dev_state.last_rain_logged;
            if (r - latest).abs() >= 0.1 || (r == 0.0) != (latest == 0.0) {
                tracing::debug!("weather: rain at the camera: {r:.2}");
                self.dev_state.last_rain_logged = r;
            }
        }
    }

    fn frame(&mut self) {
        self.look_and_act();
        if self.n.faults.spent() {
            hook::stop("20 faults in game calls");
        }
    }

    fn look_and_act(&mut self) {
        self.ticks += 1;
        let current_time = self.now_ms();
        self.resolve_data(current_time);
        self.check_mission(current_time);
        let quiet = self.quiet();
        let (from, to, blend) = self.weather_state();
        let (clock_minimum, hour) = self.clock(current_time);
        let look = Look {
            now_ms: current_time,
            clock_min: clock_minimum,
            busy: self.in_mission,
            quiet,
            from,
            to,
            blend,
            holder: self.holder(),
            hour,
        };

        if !self.first_tick_logged {
            self.first_tick_logged = true;
            tracing::info!(
                "weather: first tick: weather {} -> {} ({:.0}%), hour {hour}",
                brain::hash_name(from),
                brain::hash_name(to),
                blend * 100.0
            );
        }
        #[cfg(feature = "diagnostics")]
        {
            self.dev_tick(&look);
            if self.dev_state.tour.is_some() && self.weather.is_some() && self.tour_tick(&look) {
                return;
            }
        }
        self.lightning(&look);
        let Some(w) = self.weather.as_mut() else {
            return;
        };
        let act = w.tick(&look);
        let idle = w.idle;
        let fair = w
            .spell
            .is_some_and(|this_spell| this_spell.kind == SpellKind::Fair);
        if self.last_idle != Some(idle) {
            tracing::info!(
                "weather: spells {}",
                match idle {
                    brain::Idle::Running => "running",
                    brain::Idle::Busy => "paused for a story mission",
                    brain::Idle::Settling =>
                        "waiting: the mission is over, taking over again shortly",
                    brain::Idle::Off => "off",
                }
            );
            self.last_idle = Some(idle);
        }
        self.apply(act);
        self.log_spell(&look);
        // In a fair spell, keep the game on its fair season (a mission may have changed it).
        if fair
            && idle == brain::Idle::Running
            && !quiet
            && current_time.wrapping_sub(self.last_fair_check) >= FAIR_SEASON_CHECK_MS
        {
            self.last_fair_check = current_time;
            self.ensure_fair_season();
        }
    }
}

pub fn install(runtime: Runtime) {
    *RT.lock().unwrap_or_else(|error| error.into_inner()) = Some(runtime);
}

/// Drops the runtime (the hook did not go in).
pub fn uninstall() {
    *RT.lock().unwrap_or_else(|error| error.into_inner()) = None;
}

/// One tick (from the hook, on a game script thread).
pub fn tick() {
    let mut g = match RT.try_lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if let Some(rt) = g.as_mut() {
        rt.frame();
    }
}

#[cfg(all(test, any(windows, not(feature = "diagnostics"))))]
mod tests {
    use super::*;
    use crate::game::{Engine, Faults, MAX_FAULTS, fake};
    use crate::hook::testing::{Hooked, PED};

    const INDEX_FN: usize = 0x2000;

    fn handler(command: u64) -> usize {
        0x1_0000
            + 0x10
                * id::ALL
                    .iter()
                    .position(|&(bound, _)| bound == command)
                    .unwrap()
    }

    fn runtime(bound: &[u64]) -> (Runtime, Box<[u64; 9]>) {
        let mut types = Box::new([0u64; 9]);
        types[0] = 1;
        types[1] = &types[2] as *const u64 as u64;
        let natives = Natives::new(
            bound
                .iter()
                .map(|&command| (command, handler(command)))
                .collect(),
        );
        let eng = Engine {
            index_fn: Some(INDEX_FN),
            reset_forced_fn: None,
            set_now_persist_fn: None,
            clear_persist_fn: None,
            types: Some((
                &types[0] as *const u64 as usize,
                &types[1] as *const u64 as usize,
            )),
            persist: None,
            threads: None,
            seasons: None,
            rain: None,
            faults: Faults::default(),
        };
        (Runtime::new(Settings::default(), natives, eng, 1), types)
    }

    struct Stage {
        hooked: Hooked,
        faults: Faults,
        _types: Box<[u64; 9]>,
    }

    fn on_stage(
        runtime: Runtime,
        types: Box<[u64; 9]>,
        faulting: &[(usize, u64)],
        answers: &[(usize, u64)],
    ) -> Stage {
        fake::with(|game| {
            *game = fake::Game {
                timer: handler(id::GET_GAME_TIMER),
                answers: answers.iter().copied().collect(),
                faulting: faulting.iter().copied().collect(),
                ..fake::Game::default()
            }
        });
        let faults = runtime.n.faults.clone();
        Stage {
            hooked: Hooked::over(runtime),
            faults,
            _types: types,
        }
    }

    impl Stage {
        fn ped_calls(&self, total: usize) {
            for _ in 0..total {
                assert_eq!(self.hooked.ped_call(), PED);
            }
        }

        fn calls_made(&self) -> Vec<(usize, u64)> {
            fake::with(|game| game.calls.clone())
        }
    }

    #[test]
    fn a_season_command_that_keeps_faulting_before_the_weather_is_loaded_stops_it_at_twenty_faults()
    {
        let (timer, season, cycle) = (
            handler(id::GET_GAME_TIMER),
            handler(id::GET_SEASON),
            handler(id::GET_SEASON_CYCLE),
        );
        let (rt, types) = runtime(&[id::GET_GAME_TIMER, id::GET_SEASON, id::GET_SEASON_CYCLE]);
        let stage = on_stage(rt, types, &[(season, 0)], &[]);
        let tick = [
            (timer, 0),
            (INDEX_FN, Kind::Sunny.hash() as u64),
            (season, 0),
            (cycle, 0),
        ];

        stage.ped_calls(19);
        assert!(!stage.hooked.stopped());
        assert_eq!(stage.faults.seen(), 19);
        assert_eq!(stage.calls_made(), tick.repeat(19));

        stage.ped_calls(1);
        assert!(stage.hooked.stopped());
        assert_eq!(stage.faults.seen(), MAX_FAULTS);
        let until_stopped = [tick.repeat(19), tick[..3].to_vec()].concat();
        assert_eq!(stage.calls_made(), until_stopped);

        stage.ped_calls(10);
        assert_eq!(stage.calls_made(), until_stopped);
        assert_eq!(stage.faults.seen(), MAX_FAULTS);
        assert_eq!(stage.hooked.forwarded(), 30);
    }

    #[test]
    fn a_weather_index_lookup_that_keeps_faulting_stops_the_weather_at_twenty_faults() {
        let timer = handler(id::GET_GAME_TIMER);
        let (sunny, clear) = (Kind::Sunny.hash() as u64, Kind::Clear.hash() as u64);
        let (rt, types) = runtime(&[id::GET_GAME_TIMER]);
        let stage = on_stage(rt, types, &[(INDEX_FN, sunny), (INDEX_FN, clear)], &[]);
        let tick = [(timer, 0), (INDEX_FN, sunny), (INDEX_FN, clear)];

        stage.ped_calls(9);
        assert!(!stage.hooked.stopped());
        assert_eq!(stage.faults.seen(), 18);
        assert_eq!(stage.calls_made(), tick.repeat(9));

        stage.ped_calls(1);
        assert!(stage.hooked.stopped());
        assert_eq!(stage.faults.seen(), MAX_FAULTS);
        assert_eq!(stage.calls_made(), tick.repeat(10));

        stage.ped_calls(10);
        assert_eq!(stage.calls_made(), tick.repeat(10));
        assert_eq!(stage.faults.seen(), MAX_FAULTS);
        assert_eq!(stage.hooked.forwarded(), 20);
    }

    #[test]
    fn command_faults_and_engine_faults_share_the_twenty_and_cut_the_tick_short() {
        let after_the_season = [
            id::GET_SEASON_CYCLE,
            id::IS_SCREEN_FADED_OUT,
            id::GET_IS_LOADING_SCREEN_ACTIVE,
            id::IS_PLAYER_SWITCH_IN_PROGRESS,
            id::GET_CURR_WEATHER_STATE,
            id::GET_CLOCK_YEAR,
            id::GET_CLOCK_MONTH,
            id::GET_CLOCK_DAY_OF_MONTH,
            id::GET_CLOCK_HOURS,
            id::GET_CLOCK_MINUTES,
        ];
        let (timer, season) = (handler(id::GET_GAME_TIMER), handler(id::GET_SEASON));
        let (sunny, clear) = (Kind::Sunny.hash() as u64, Kind::Clear.hash() as u64);
        let (rt, types) = runtime(
            &[
                &[id::GET_GAME_TIMER, id::GET_SEASON][..],
                &after_the_season[..],
            ]
            .concat(),
        );
        let stage = on_stage(rt, types, &[(INDEX_FN, sunny), (season, 0)], &[]);
        let up_to_the_season = [
            (timer, 0),
            (INDEX_FN, sunny),
            (INDEX_FN, clear),
            (season, 0),
        ];
        let tick: Vec<(usize, u64)> = up_to_the_season
            .into_iter()
            .chain(
                after_the_season
                    .iter()
                    .map(|&command| (handler(command), 0)),
            )
            .collect();

        stage.ped_calls(9);
        assert!(!stage.hooked.stopped());
        assert_eq!(stage.faults.seen(), 18);
        assert_eq!(stage.calls_made(), tick.repeat(9));

        stage.ped_calls(1);
        assert!(stage.hooked.stopped());
        assert_eq!(stage.faults.seen(), MAX_FAULTS);
        let until_stopped = [tick.repeat(9), up_to_the_season.to_vec()].concat();
        assert_eq!(stage.calls_made(), until_stopped);
        assert_eq!(
            until_stopped
                .iter()
                .filter(|&&call| call == (INDEX_FN, sunny))
                .count(),
            10
        );
        assert_eq!(
            until_stopped
                .iter()
                .filter(|&&call| call == (season, 0))
                .count(),
            10
        );

        stage.ped_calls(10);
        assert_eq!(stage.calls_made(), until_stopped);
        assert_eq!(stage.faults.seen(), MAX_FAULTS);
        assert_eq!(stage.hooked.forwarded(), 20);
    }

    #[test]
    fn a_game_that_never_faults_keeps_ticking_past_twenty_ticks() {
        let timer = handler(id::GET_GAME_TIMER);
        let (rt, types) = runtime(&[id::GET_GAME_TIMER]);
        let stage = on_stage(rt, types, &[], &[]);

        stage.ped_calls(3 * MAX_FAULTS as usize);
        assert!(!stage.hooked.stopped());
        assert_eq!(stage.faults.seen(), 0);
        assert_eq!(
            stage
                .calls_made()
                .iter()
                .filter(|&&call| call == (timer, 0))
                .count(),
            3 * MAX_FAULTS as usize
        );
        assert_eq!(stage.hooked.forwarded(), 3 * MAX_FAULTS as u64);
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn faults_while_the_tour_waits_stop_the_weather_at_twenty_faults() {
        let (timer, faded, current_state) = (
            handler(id::GET_GAME_TIMER),
            handler(id::IS_SCREEN_FADED_OUT),
            handler(id::GET_CURR_WEATHER_STATE),
        );
        let (mut rt, types) = runtime(&[
            id::GET_GAME_TIMER,
            id::IS_SCREEN_FADED_OUT,
            id::GET_CURR_WEATHER_STATE,
        ]);
        let tuning = brain::Tuning::new(
            rt.cfg.variance,
            rt.cfg.hurricanes,
            rt.cfg.fair_share,
            rt.cfg.spell_hours,
            false,
        );
        rt.weather = Some(brain::Engine::new(tuning, 1, Kind::ALL.to_vec()));
        rt.data_ready = true;
        rt.dev_state.tour = Some(Tour {
            step: 0,
            started: 0,
            held: false,
            samples: Vec::new(),
            results: Vec::new(),
        });
        let stage = on_stage(rt, types, &[(current_state, 0)], &[(faded, 1)]);
        let tick = [(timer, 0), (faded, 0), (current_state, 0)];

        stage.ped_calls(19);
        assert!(!stage.hooked.stopped());
        assert_eq!(stage.faults.seen(), 19);
        assert_eq!(stage.calls_made(), tick.repeat(19));

        stage.ped_calls(1);
        assert!(stage.hooked.stopped());
        assert_eq!(stage.faults.seen(), MAX_FAULTS);
        assert_eq!(stage.calls_made(), tick.repeat(20));

        stage.ped_calls(10);
        assert_eq!(stage.calls_made(), tick.repeat(20));
        assert_eq!(stage.hooked.forwarded(), 30);
    }
}
