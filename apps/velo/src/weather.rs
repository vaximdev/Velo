//! Dynamic weather progression and seasonal schedule fixes, installed before
//! the title runs (`velo_game::hooks::Weather`).
//!
//! Community weather-transition fix (GPL-3.0-or-later); the
//! hooks here are rebased onto this tree's build table.
//!
//! All seasonal weather equivalences and cycle/subseason hashes are discovered
//! at runtime from the title's own loaded in-memory `SetEntry` / `CycleEntry` /
//! `DayPattern` tables — no title data tables or asset strings are embedded.
//!
//! One weather choice, `VELO_WEATHER=off|fix|varied` ([`choice`]): `off` is
//! the game's own weather, which follows the story chapters, and nothing here
//! or in `velo_weather` is installed; `fix` is these fixes; `varied` is the
//! built-in varied weather (`velo_weather`, ported from Beer 0.13.0). Never
//! both: they drive the same weather and would fight. Unset or empty,
//! `VELO_WEATHER_FIX` decides as it always did.
//!
//! The fixes are installed only when chosen and this build has a weather hook
//! table (`velo_game::hooks::Hooks::weather`). They are not installed, and no
//! state of theirs is armed, otherwise.

use crate::rain;
use std::env;
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use velo_game::hooks;
use velo_weather::Settings;

use velo_game::hooks::{Function, Weather};

const MAX_WEATHER_TYPES: usize = 256;
const MAX_SUBSEASONS: usize = 8;

const POST_MISSION_GRACE_SEC: f32 = 15.0;
const POST_SAVE_GRACE_SEC: f32 = 30.0;
const FREEROAM_TIMEOUT_SEC: f32 = 120.0;
const RECENT_WINDOW: Duration = Duration::from_secs(600);
const CLOCK_RUNNING_WINDOW: Duration = Duration::from_secs(5);

struct At {
    w: Weather,
    base: usize,
}

static AT: OnceLock<At> = OnceLock::new();

pub fn installed() -> bool {
    AT.get().is_some()
}

fn at() -> &'static At {
    AT.get().expect("weather hooks installed before title runs")
}

// Original trampolines populated by `velo_loader::detour`.
static ORIG_CLEAR_WEATHER_PERSIST: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESET_WEATHER_OVERRIDES: AtomicUsize = AtomicUsize::new(0);
static ORIG_FIND_WEATHER_IN_SEASON: AtomicUsize = AtomicUsize::new(0);
static ORIG_HANDOFF_TO_DYNAMIC: AtomicUsize = AtomicUsize::new(0);
static ORIG_EVAL_OFFSET_HOURS: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_PREV_DAY_PATTERN: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_DYNAMIC: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_OVERTIME: AtomicUsize = AtomicUsize::new(0);
static ORIG_WEATHER_CLOCK_SAVE: AtomicUsize = AtomicUsize::new(0);
static ORIG_WEATHER_CLOCK_LOAD: AtomicUsize = AtomicUsize::new(0);

// Runtime equivalence map built once from the title's loaded `DayPattern` tables.
struct RuntimeSeasonMap {
    /// Generic (`arr_a`) index for a given seasonal (`arr_b`) index, or `-1`.
    b_to_a: [i16; MAX_WEATHER_TYPES],
    /// Seasonal (`arr_b`) index for `(generic_idx, subseason_rank)`, or `-1`.
    a_to_b: [[i16; MAX_SUBSEASONS]; MAX_WEATHER_TYPES],
    /// Whether a weather type appears in any of the four seasonal schedules (`arr_a` or `arr_b`).
    in_schedule: [bool; MAX_WEATHER_TYPES],
    /// True once at least one seasonal `DayPattern` entry populated `in_schedule`.
    any_populated: bool,
}

impl RuntimeSeasonMap {
    /// Returns true when `type_idx` is a valid weather type absent from all four
    /// normal seasonal schedules (e.g. scripted hurricane / chapter weather).
    fn is_scripted_only_weather(&self, type_index: i32) -> bool {
        if !self.any_populated || type_index < 0 {
            return false;
        }
        let index = type_index as usize;
        index < MAX_WEATHER_TYPES && !self.in_schedule[index]
    }
}

static SEASON_MAP: OnceLock<RuntimeSeasonMap> = OnceLock::new();

// Diagnostic counters (logged at powers of two / milestones).
static DAY0_WRAPS_FIXED: AtomicU32 = AtomicU32::new(0);

// Game-thread state.
static PENDING_SEASON_SYNC: AtomicBool = AtomicBool::new(true);
/// Tracks a weather type whose overtime persistence was explicitly cancelled via
/// `CLEAR_WEATHER_TYPE_PERSIST` mid-transition, or `-1` when none was cleared.
static EXPLICIT_OVER_CLEAR: AtomicI32 = AtomicI32::new(-1);

struct WatchdogState {
    last_story_rank: i32,
    prev_on_mission: u8,
    prev_active_presets: u32,
    mission_ended_at: Option<Instant>,
    last_save_at: Option<Instant>,
    last_clock_sec_key: i32,
    last_clock_adv_at: Option<Instant>,
    last_tick_at: Option<Instant>,
    lock_accum_sec: f32,
    tracked_lock_type: i32,
    tracked_frozen: u8,
}

impl Default for WatchdogState {
    fn default() -> Self {
        Self {
            last_story_rank: -2,
            prev_on_mission: 0,
            prev_active_presets: 0,
            mission_ended_at: None,
            last_save_at: None,
            last_clock_sec_key: -1,
            last_clock_adv_at: None,
            last_tick_at: None,
            lock_accum_sec: 0.0,
            tracked_lock_type: -2,
            tracked_frozen: 0,
        }
    }
}

static WATCHDOG: OnceLock<Mutex<WatchdogState>> = OnceLock::new();

fn watchdog() -> &'static Mutex<WatchdogState> {
    WATCHDOG.get_or_init(|| Mutex::new(WatchdogState::default()))
}

// ---------------------------------------------------------------------------
// Title binary layouts (verified against build b99f876b)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DateTime {
    weekday: i32,
    day: i32,    // 1..=31
    month: i32,  // 0..=11
    year: i32,   // >= 1970
    hour: i32,   // 0..=23
    minute: i32, // 0..=59
    second: i32, // 0..=59
    ms: i32,     // 0..=999
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SeasonDayState {
    cycle_idx: u32,
    season_idx: u32,
    day_idx: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WeatherEvalOut {
    prev_type: u32,
    next_type: u32,
    interp: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CycleEntry {
    hash: u32,
    day_of_year: i32,
    days: *const u32,
    count: u16,
    capacity: u16,
    _pad: [u8; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SetEntry {
    hash: u32,
    _pad0: u32,
    cycles: *const CycleEntry,
    count: u16,
    capacity: u16,
    _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DayPattern {
    _header: [u8; 16],
    arr_a: *const u32,
    count_a: u16,
    _cap_a: u16,
    _pad_a: u32,
    arr_b: *const u32,
    count_b: u16,
    _cap_b: u16,
    _pad_b: u32,
    cum_times: *const f32,
    count_t: u16,
    _cap_t: u16,
    _pad_t: u32,
    _tail: [u8; 16],
}

const _: () = assert!(mem::size_of::<DateTime>() == 32);
const _: () = assert!(mem::size_of::<CycleEntry>() == 40);
const _: () = assert!(mem::size_of::<SetEntry>() == 24);
const _: () = assert!(mem::size_of::<DayPattern>() == 80);

// ---------------------------------------------------------------------------
// Memory & title call helpers
// ---------------------------------------------------------------------------

/// # Safety
/// `addr` must be readable for `T`.
unsafe fn get<T: Copy>(address: usize) -> T {
    unsafe { (address as *const T).read_unaligned() }
}

/// # Safety
/// `addr` must be writable for `T`.
unsafe fn put<T>(address: usize, value: T) {
    unsafe { (address as *mut T).write_unaligned(value) }
}

impl At {
    fn g(&self, image_offset: usize) -> usize {
        self.base + image_offset
    }

    fn f(&self, image_offset: usize) -> usize {
        self.base + image_offset
    }

    unsafe fn lock_mutex(&self) {
        let transmute_result: extern "system" fn(usize) =
            unsafe { mem::transmute(self.f(self.w.calls.lock_mutex)) };
        transmute_result(self.g(self.w.globals.script_mutex));
    }

    unsafe fn unlock_mutex(&self) {
        let transmute_result: extern "system" fn(usize) =
            unsafe { mem::transmute(self.f(self.w.calls.unlock_mutex)) };
        transmute_result(self.g(self.w.globals.script_mutex));
    }

    unsafe fn lock_weather_mutex(&self) {
        let transmute_result: extern "system" fn(usize) =
            unsafe { mem::transmute(self.f(self.w.calls.lock_mutex)) };
        transmute_result(self.g(self.w.globals.weather_mutex));
    }

    unsafe fn unlock_weather_mutex(&self) {
        let transmute_result: extern "system" fn(usize) =
            unsafe { mem::transmute(self.f(self.w.calls.unlock_mutex)) };
        transmute_result(self.g(self.w.globals.weather_mutex));
    }

    unsafe fn condition_is_active(&self, digest: u32) -> bool {
        let transmute_result: extern "system" fn(u32) -> u8 =
            unsafe { mem::transmute(self.f(self.w.calls.condition_is_active)) };
        transmute_result(digest) != 0
    }

    unsafe fn get_ms_per_game_min(&self) -> i32 {
        let transmute_result: extern "system" fn() -> i32 =
            unsafe { mem::transmute(self.f(self.w.calls.get_ms_per_game_min)) };
        transmute_result()
    }

    unsafe fn eval_dynamic_at_date(
        &self,
        date_time: *mut DateTime,
        season_day_state: *mut SeasonDayState,
        weather_eval_out: *mut WeatherEvalOut,
    ) {
        let transmute_result: extern "system" fn(
            *mut DateTime,
            *mut SeasonDayState,
            *mut WeatherEvalOut,
        ) -> u64 = unsafe { mem::transmute(self.f(self.w.calls.eval_dynamic_at_date)) };
        transmute_result(date_time, season_day_state, weather_eval_out);
    }

    unsafe fn set_weather_cycle_season(&self, cycle_hash: u32, season_hash: u32) {
        let transmute_result: extern "system" fn(u32, u32) =
            unsafe { mem::transmute(self.f(self.w.calls.set_weather_cycle_season)) };
        transmute_result(cycle_hash, season_hash);
    }

    unsafe fn clear_forced_weather(&self) {
        let transmute_result: extern "system" fn() -> u64 =
            unsafe { mem::transmute(self.f(self.w.calls.clear_forced_weather)) };
        transmute_result();
    }

    unsafe fn start_overtime_weather(&self, type_index: u32, dur_sec: f32, persist_after: u8) {
        let transmute_result: extern "system" fn(u32, f32, u8) =
            unsafe { mem::transmute(self.f(self.w.calls.start_overtime_weather)) };
        transmute_result(type_index, dur_sec, persist_after);
    }

    unsafe fn find_segment_end_time(
        &self,
        current_state: *const SeasonDayState,
        frac_day: f32,
    ) -> f32 {
        let transmute_result: extern "system" fn(*const SeasonDayState, f32) -> f32 =
            unsafe { mem::transmute(self.f(self.w.calls.find_segment_end_time)) };
        transmute_result(current_state, frac_day)
    }

    unsafe fn find_segment_start_time(
        &self,
        current_state: *const SeasonDayState,
        frac_day: f32,
    ) -> f32 {
        let transmute_result: extern "system" fn(*const SeasonDayState, f32) -> f32 =
            unsafe { mem::transmute(self.f(self.w.calls.find_segment_start_time)) };
        transmute_result(current_state, frac_day)
    }

    unsafe fn get_time_scale_for_tod(&self, frac_day: f32) -> f32 {
        let transmute_result: extern "system" fn(f32) -> f32 =
            unsafe { mem::transmute(self.f(self.w.calls.get_time_scale_for_tod)) };
        transmute_result(frac_day)
    }

    unsafe fn frac_day_to_hms(&self, frac_day: f32, h: *mut u32, m: *mut u32, s: *mut u32) {
        let transmute_result: extern "system" fn(f32, *mut u32, *mut u32, *mut u32) =
            unsafe { mem::transmute(self.f(self.w.calls.frac_day_to_hms)) };
        transmute_result(frac_day, h, m, s);
    }

    unsafe fn diff_seconds(
        &self,
        date_time: *const DateTime,
        this_date_time: *const DateTime,
    ) -> i32 {
        let transmute_result: extern "system" fn(*const DateTime, *const DateTime) -> i32 =
            unsafe { mem::transmute(self.f(self.w.calls.diff_seconds)) };
        transmute_result(date_time, this_date_time)
    }

    unsafe fn add_seconds(&self, date_time: *mut DateTime, seconds: i32) {
        let transmute_result: extern "system" fn(*mut DateTime, i32) -> u64 =
            unsafe { mem::transmute(self.f(self.w.calls.add_seconds)) };
        transmute_result(date_time, seconds);
    }

    unsafe fn add_days(&self, date_time: *mut DateTime, days: i32) {
        let transmute_result: extern "system" fn(*mut DateTime, i32) -> u64 =
            unsafe { mem::transmute(self.f(self.w.calls.add_days)) };
        transmute_result(date_time, days);
    }

    unsafe fn epoch_seconds(&self, date_time: *const DateTime, epoch_year: u32) -> i32 {
        let transmute_result: extern "system" fn(*const DateTime, u32) -> i32 =
            unsafe { mem::transmute(self.f(self.w.calls.epoch_seconds)) };
        transmute_result(date_time, epoch_year)
    }

    unsafe fn days_since_year(&self, date_time: *const DateTime, epoch_year: u32) -> i32 {
        let transmute_result: extern "system" fn(*const DateTime, u32) -> i32 =
            unsafe { mem::transmute(self.f(self.w.calls.days_since_year)) };
        transmute_result(date_time, epoch_year)
    }
}

fn time_of_day_fraction(date_time: &DateTime) -> f32 {
    let h = date_time.hour as f32
        + (date_time.minute as f32) / 60.0
        + (date_time.second as f32) / 3600.0
        + (date_time.ms as f32) / 3_600_000.0;
    h / 24.0
}

fn clock_is_valid(date_time: &DateTime) -> bool {
    (1970..2600).contains(&date_time.year)
        && (0..12).contains(&date_time.month)
        && (1..=31).contains(&date_time.day)
        && (0..24).contains(&date_time.hour)
        && (0..60).contains(&date_time.minute)
        && (0..60).contains(&date_time.second)
}

unsafe fn weather_tables_ready(t: &At) -> bool {
    let this_globals = &t.w.globals;
    let set_count = unsafe { get::<u16>(t.g(this_globals.weather_set_count)) };
    let pat_count = unsafe { get::<u16>(t.g(this_globals.day_patterns_count)) };
    let sets = unsafe { get::<*const SetEntry>(t.g(this_globals.weather_sets_ptr)) };
    let pats = unsafe { get::<*const DayPattern>(t.g(this_globals.day_patterns_ptr)) };
    if set_count < 4 || pat_count == 0 || sets.is_null() || pats.is_null() {
        return false;
    }
    let ci = unsafe { get::<u32>(t.g(this_globals.active_cycle_idx)) };
    let si = unsafe { get::<u32>(t.g(this_globals.active_season_idx)) };
    if ci >= u32::from(set_count) {
        return false;
    }
    let set = unsafe { *sets.add(ci as usize) };
    if set.cycles.is_null() || si >= u32::from(set.count) {
        return false;
    }
    let cyc = unsafe { *set.cycles.add(si as usize) };
    !cyc.days.is_null() && cyc.count > 0
}

unsafe fn get_active_preset_count(t: &At) -> u32 {
    let mgr = unsafe { get::<usize>(t.g(t.w.globals.atmos_preset_mgr_ptr)) };
    if mgr == 0 {
        return 0;
    }
    unsafe { get::<u32>(mgr + 4) }
}

/// Builds the generic <-> seasonal weather equivalence map once from the
/// title's loaded in-memory `DayPattern` `arr_a` / `arr_b` pairs.
unsafe fn ensure_season_map(t: &At) -> &'static RuntimeSeasonMap {
    SEASON_MAP.get_or_init(|| {
        let mut runtime_season_map = RuntimeSeasonMap {
            b_to_a: [-1; MAX_WEATHER_TYPES],
            a_to_b: [[-1; MAX_SUBSEASONS]; MAX_WEATHER_TYPES],
            in_schedule: [false; MAX_WEATHER_TYPES],
            any_populated: false,
        };
        let this_globals = &t.w.globals;
        let set_count = unsafe { get::<u16>(t.g(this_globals.weather_set_count)) }.min(4);
        let pat_count = usize::from(unsafe { get::<u16>(t.g(this_globals.day_patterns_count)) });
        let sets = unsafe { get::<*const SetEntry>(t.g(this_globals.weather_sets_ptr)) };
        let pats = unsafe { get::<*const DayPattern>(t.g(this_globals.day_patterns_ptr)) };
        if sets.is_null() || pats.is_null() || pat_count == 0 {
            return runtime_season_map;
        }
        for index in 0..usize::from(set_count) {
            let set = unsafe { *sets.add(index) };
            if set.cycles.is_null() {
                continue;
            }
            let sub_count = usize::from(set.count).min(2);
            for si in 0..sub_count {
                let rank = index * 2 + si;
                if rank >= MAX_SUBSEASONS {
                    continue;
                }
                let cyc = unsafe { *set.cycles.add(si) };
                if cyc.days.is_null() {
                    continue;
                }
                for this_index in 0..usize::from(cyc.count) {
                    let pat_index = unsafe { *cyc.days.add(this_index) } as usize;
                    if pat_index >= pat_count {
                        continue;
                    }
                    let pat = unsafe { *pats.add(pat_index) };
                    if !pat.arr_a.is_null() {
                        for item in 0..usize::from(pat.count_a) {
                            let first = unsafe { *pat.arr_a.add(item) } as usize;
                            if first < MAX_WEATHER_TYPES {
                                runtime_season_map.in_schedule[first] = true;
                                runtime_season_map.any_populated = true;
                            }
                        }
                    }
                    if !pat.arr_b.is_null() {
                        for item in 0..usize::from(pat.count_b) {
                            let second = unsafe { *pat.arr_b.add(item) } as usize;
                            if second < MAX_WEATHER_TYPES {
                                runtime_season_map.in_schedule[second] = true;
                                runtime_season_map.any_populated = true;
                            }
                        }
                    }
                    if pat.arr_a.is_null() || pat.arr_b.is_null() {
                        continue;
                    }
                    let n = usize::from(pat.count_a.min(pat.count_b));
                    for item in 0..n {
                        let first = unsafe { *pat.arr_a.add(item) } as usize;
                        let second = unsafe { *pat.arr_b.add(item) } as usize;
                        if first < MAX_WEATHER_TYPES && second < MAX_WEATHER_TYPES {
                            if runtime_season_map.b_to_a[second] < 0 {
                                runtime_season_map.b_to_a[second] = first as i16;
                            }
                            if runtime_season_map.a_to_b[first][rank] < 0 {
                                runtime_season_map.a_to_b[first][rank] = second as i16;
                            }
                        }
                    }
                }
            }
        }
        runtime_season_map
    })
}

unsafe fn is_scripted_only_weather(t: &At, type_index: i32) -> bool {
    if type_index < 0 || !unsafe { weather_tables_ready(t) } {
        return false;
    }
    unsafe { ensure_season_map(t) }.is_scripted_only_weather(type_index)
}

#[inline]
fn is_mission_or_preset_active(on_mission: u8, active_presets: u32) -> bool {
    on_mission != 0 || active_presets > 0
}

/// Matches `FUN_142371b40`'s exact completion threshold.
#[inline]
fn overtime_will_complete(over_rem_millis: f32, dur_millis: f32, dt: f32) -> bool {
    let next_rem = over_rem_millis - 1000.0 * dt;
    let ratio = next_rem / dur_millis;
    let interp = if ratio < 0.0 {
        1.0
    } else {
        1.0 - ratio.min(1.0)
    };
    interp >= 1.0
}

/// Whether an overtime transition started with `bPersist=0` (exposed by Fix 1)
/// should still persist on completion because a mission, atmosphere preset, or
/// scripted-only non-seasonal weather (e.g. hurricane) owns it and no script
/// explicitly called `CLEAR_WEATHER_TYPE_PERSIST` mid-transition.
#[inline]
fn should_preserve_overtime_as_persist(
    on_mission: u8,
    active_presets: u32,
    relative_pending: u8,
    pers_before: u8,
    over_type: i32,
    is_scripted_only: bool,
    explicitly_cleared: bool,
) -> bool {
    relative_pending == 0
        && pers_before == 0
        && over_type >= 0
        && !explicitly_cleared
        && (is_mission_or_preset_active(on_mission, active_presets) || is_scripted_only)
}

/// Whether Fix 2b may force a dynamic fallback after `handoff_to_dynamic(type_idx, 0)`
/// left `force_type_idx` set. Blocked while a mission, atmosphere preset, or
/// scripted-only non-seasonal weather is active so we never start a 45 s sunny
/// overtime on top of scripted mission/preset weather.
#[inline]
fn should_fallback_unmapped_handoff(
    allow_fallback: u8,
    force: i32,
    over: i32,
    on_mission: u8,
    active_presets: u32,
    is_scripted_only: bool,
) -> bool {
    allow_fallback == 0
        && force >= 0
        && over == -1
        && !is_mission_or_preset_active(on_mission, active_presets)
        && !is_scripted_only
}

/// Whether Fix 5 (`_RESET_WEATHER_OVERRIDES`) may clear residual lock/freeze state.
#[inline]
fn should_reset_overrides_run(on_mission: u8, active_presets: u32) -> bool {
    !is_mission_or_preset_active(on_mission, active_presets)
}

/// Whether Fix 6 may switch the active weather cycle/subseason to `story_min_rank`.
/// Skips special non-seasonal cycle sets (`cur_ci >= 4`), explicit weather overrides,
/// missions, atmosphere presets, and active locks/transitions.
#[inline]
#[allow(clippy::too_many_arguments)]
fn should_sync_season(
    current_ci: u32,
    override_type: i32,
    on_mission: u8,
    active_presets: u32,
    force_type: i32,
    frozen: u8,
    over_type: i32,
    script_trans_active: bool,
) -> bool {
    current_ci < 4
        && override_type < 0
        && !is_mission_or_preset_active(on_mission, active_presets)
        && force_type < 0
        && frozen == 0
        && over_type == -1
        && !script_trans_active
}

/// Free-roam orphaned-lock watchdog policy (Fix 7). Returns `Some((grace_sec, reason))`
/// when the watchdog should accumulate time toward releasing a stuck lock, or `None`
/// when the current weather state is legitimately owned (mission, preset, special
/// cycle `cur_ci >= 4`, release/transition in flight, or scripted-only non-seasonal
/// weather without a recent mission/preset end).
#[inline]
#[allow(clippy::too_many_arguments)]
fn watchdog_policy(
    current_ci: u32,
    on_mission: u8,
    active_presets: u32,
    release_in_flight: bool,
    script_trans_active: bool,
    force_type: i32,
    frozen: u8,
    is_scripted_only_lock: bool,
    recent_mission: bool,
    recent_save: bool,
) -> Option<(f32, &'static str)> {
    let has_lock = force_type >= 0 || frozen != 0;
    if !has_lock
        || current_ci >= 4
        || is_mission_or_preset_active(on_mission, active_presets)
        || release_in_flight
        || script_trans_active
    {
        return None;
    }
    if is_scripted_only_lock && !recent_mission {
        return None;
    }
    if recent_mission {
        Some((POST_MISSION_GRACE_SEC, "post-mission grace elapsed"))
    } else if recent_save {
        Some((POST_SAVE_GRACE_SEC, "post-save grace elapsed"))
    } else {
        Some((FREEROAM_TIMEOUT_SEC, "free-roam timeout elapsed"))
    }
}

/// Scans the active subseason's generic `arr_a` slots directly for `type_idx`.
unsafe fn find_in_season_array_a(
    t: &At,
    type_index: i32,
    out_day_off: *mut i32,
    out_time_off: *mut f32,
) -> bool {
    if type_index < 0
        || out_day_off.is_null()
        || out_time_off.is_null()
        || !unsafe { weather_tables_ready(t) }
    {
        return false;
    }
    let this_globals = &t.w.globals;
    let ci = unsafe { get::<u32>(t.g(this_globals.active_cycle_idx)) } as usize;
    let si = unsafe { get::<u32>(t.g(this_globals.active_season_idx)) } as usize;
    let sets = unsafe { get::<*const SetEntry>(t.g(this_globals.weather_sets_ptr)) };
    let pats = unsafe { get::<*const DayPattern>(t.g(this_globals.day_patterns_ptr)) };
    let pat_count = usize::from(unsafe { get::<u16>(t.g(this_globals.day_patterns_count)) });
    let cyc = unsafe { *(*sets.add(ci)).cycles.add(si) };
    let number_days = u32::from(cyc.count);
    if number_days == 0 {
        return false;
    }

    let clk = unsafe { get::<DateTime>(t.g(this_globals.clock)) };
    if !clock_is_valid(&clk) {
        return false;
    }
    let raw_days = unsafe { t.days_since_year(&clk, 1970) }.max(0);
    let base_index = (raw_days as u32) % number_days;
    let current_frac = time_of_day_fraction(&clk);

    for index in 0..number_days {
        let idx = ((base_index + index) % number_days) as usize;
        let pat_index = unsafe { *cyc.days.add(idx) } as usize;
        if pat_index >= pat_count {
            continue;
        }
        let pat = unsafe { *pats.add(pat_index) };
        if pat.arr_a.is_null()
            || pat.cum_times.is_null()
            || pat.count_a == 0
            || pat.count_t < pat.count_a
        {
            continue;
        }
        let mut located = false;
        let mut best_time = 0.0f32;
        let mut best_distance = 2.0f32;
        for this_index in 0..usize::from(pat.count_a) {
            if unsafe { *pat.arr_a.add(this_index) } as i32 == type_index {
                let frac = unsafe { *pat.cum_times.add(this_index) };
                let distance = (frac - current_frac).abs();
                if distance < best_distance {
                    best_distance = distance;
                    best_time = frac;
                    located = true;
                }
            }
        }
        if located {
            let mut difference = best_time - current_frac;
            if difference.abs() < 0.01 {
                difference = 0.0;
            }
            unsafe {
                *out_day_off = index as i32;
                *out_time_off = difference;
            }
            return true;
        }
    }
    false
}

unsafe fn query_story_min_rank(t: &At) -> i32 {
    let this_globals = &t.w.globals;
    let slots = unsafe { get::<u32>(t.g(this_globals.story_cond_slots)) };
    let table = unsafe { get::<usize>(t.g(this_globals.story_cond_table_ptr)) };
    if slots == 0 || table == 0 {
        return 0;
    }
    for &(condition_hash, ci, si) in &t.w.story_stages {
        if unsafe { t.condition_is_active(condition_hash) } {
            return (ci * 2 + si) as i32;
        }
    }
    0
}

// ---------------------------------------------------------------------------
// Detour implementations
// ---------------------------------------------------------------------------

/// Fix 2a: Season-suffix / runtime `DayPattern` lookup + non-negative `day_offset`.
extern "system" fn hook_find_weather_in_season(
    type_idx: i32,
    out_day_off: *mut i32,
    out_time_off: *mut f32,
) -> u8 {
    let at_result = at();
    let initial: extern "system" fn(i32, *mut i32, *mut f32) -> u8 =
        unsafe { mem::transmute(ORIG_FIND_WEATHER_IN_SEASON.load(Ordering::Acquire)) };
    let mut succeeded = initial(type_idx, out_day_off, out_time_off);

    unsafe {
        if succeeded == 0 && weather_tables_ready(at_result) {
            let this_globals = &at_result.w.globals;
            let ci = get::<u32>(at_result.g(this_globals.active_cycle_idx)) as usize;
            let si = get::<u32>(at_result.g(this_globals.active_season_idx)) as usize;
            let rank = ci * 2 + si;

            // 1. Direct scan of the active subseason's generic `arr_a` slots.
            if find_in_season_array_a(at_result, type_idx, out_day_off, out_time_off) {
                succeeded = 1;
                tracing::debug!(
                    "weather: matched type #{type_idx} via active subseason arr_a (cycle={ci}, sub={si})"
                );
            }

            // 2. Runtime equivalence graph across loaded `DayPattern` tables.
            if succeeded == 0
                && type_idx >= 0
                && (type_idx as usize) < MAX_WEATHER_TYPES
                && rank < MAX_SUBSEASONS
            {
                let mapping = ensure_season_map(at_result);
                let mut candidate = i32::from(mapping.a_to_b[type_idx as usize][rank]);
                if candidate < 0 {
                    let canon = mapping.b_to_a[type_idx as usize];
                    if canon >= 0 && (canon as usize) < MAX_WEATHER_TYPES {
                        candidate = i32::from(mapping.a_to_b[canon as usize][rank]);
                        if candidate < 0
                            && find_in_season_array_a(
                                at_result,
                                i32::from(canon),
                                out_day_off,
                                out_time_off,
                            )
                        {
                            succeeded = 1;
                            tracing::debug!(
                                "weather: remapped type #{type_idx} via canonical #{canon} in arr_a (cycle={ci}, sub={si})"
                            );
                        }
                    }
                }
                if succeeded == 0 && candidate >= 0 && candidate != type_idx {
                    succeeded = initial(candidate, out_day_off, out_time_off);
                    if succeeded != 0 {
                        tracing::debug!(
                            "weather: remapped type #{type_idx} -> #{candidate} (cycle={ci}, sub={si})"
                        );
                    }
                }
            }
        }

        // Keep `*out_day_off >= 0` so negative offsets never push 1970-01-XX
        // into 1969 inside `days_since_year(..., 1970)`.
        if succeeded != 0
            && !out_day_off.is_null()
            && !out_time_off.is_null()
            && weather_tables_ready(at_result)
        {
            let this_globals = &at_result.w.globals;
            let ci = get::<u32>(at_result.g(this_globals.active_cycle_idx)) as usize;
            let si = get::<u32>(at_result.g(this_globals.active_season_idx)) as usize;
            let sets = get::<*const SetEntry>(at_result.g(this_globals.weather_sets_ptr));
            let number_days = i32::from((*(*sets.add(ci)).cycles.add(si)).count);
            if number_days > 0 {
                let mut day_off = *out_day_off;
                while day_off < 0 {
                    day_off += number_days;
                }
                let clk = get::<DateTime>(at_result.g(this_globals.clock));
                let raw_days = at_result.days_since_year(&clk, 1970);
                if raw_days + day_off <= 0 && *out_time_off < 0.0 {
                    day_off += number_days;
                }
                *out_day_off = day_off;
            }
        }
    }
    succeeded
}

/// Fix 2b: Never leave `force_type_idx` stuck when `allow_fallback == 0` fails lookup
/// in free roam, while preserving active mission, atmosphere preset, and scripted-only
/// (e.g. hurricane) weather transitions.
extern "system" fn hook_handoff_to_dynamic(type_idx: i32, allow_fallback: u8) {
    let at_result = at();
    let initial: extern "system" fn(i32, u8) =
        unsafe { mem::transmute(ORIG_HANDOFF_TO_DYNAMIC.load(Ordering::Acquire)) };
    initial(type_idx, allow_fallback);

    unsafe {
        let this_globals = &at_result.w.globals;
        let force = get::<i32>(at_result.g(this_globals.force_type_idx));
        let over = get::<i32>(at_result.g(this_globals.over_type_idx));
        let on_mission = get::<u8>(at_result.g(this_globals.on_mission_flag));
        let active_presets = get_active_preset_count(at_result);
        let scripted_only = is_scripted_only_weather(at_result, type_idx)
            || is_scripted_only_weather(at_result, force);
        if should_fallback_unmapped_handoff(
            allow_fallback,
            force,
            over,
            on_mission,
            active_presets,
            scripted_only,
        ) {
            tracing::debug!(
                "weather: unmapped handoff for type #{type_idx}, falling back to dynamic"
            );
            initial(type_idx, 1);
            if get::<i32>(at_result.g(this_globals.force_type_idx)) >= 0
                && get::<i32>(at_result.g(this_globals.over_type_idx)) == -1
            {
                at_result.clear_forced_weather();
            }
        }
    }
}

/// Fix 2c: Also clear `persist_after_over` when `CLEAR_WEATHER_TYPE_PERSIST`
/// runs mid-overtime transition, and record the explicit clear so mission/scripted
/// overtime preservation respects it.
extern "system" fn hook_clear_weather_persist() {
    let at_result = at();
    unsafe {
        let this_globals = &at_result.w.globals;
        let force = get::<i32>(at_result.g(this_globals.force_type_idx));
        let over = get::<i32>(at_result.g(this_globals.over_type_idx));
        let pers_after = get::<u8>(at_result.g(this_globals.persist_after_over));
        if over != -1 {
            EXPLICIT_OVER_CLEAR.store(over, Ordering::Release);
        }
        if force < 0 && over != -1 && pers_after == 1 {
            put::<u8>(at_result.g(this_globals.persist_after_over), 0);
            tracing::debug!("weather: cleared mid-overtime persist flag for type #{over}");
        }
    }
    let initial: extern "system" fn() =
        unsafe { mem::transmute(ORIG_CLEAR_WEATHER_PERSIST.load(Ordering::Acquire)) };
    initial();
}

/// Fix 5: Implement `_RESET_WEATHER_OVERRIDES` (empty lock/unlock stub in this build),
/// without clobbering active mission or atmosphere-preset weather.
extern "system" fn hook_reset_weather_overrides(context: usize) -> i64 {
    let at_result = at();
    let initial: extern "system" fn(usize) -> i64 =
        unsafe { mem::transmute(ORIG_RESET_WEATHER_OVERRIDES.load(Ordering::Acquire)) };
    let result = initial(context);
    if context == 0 {
        return result;
    }

    unsafe {
        // Negative arg count at ctx+16 is a native-ID discovery query, not a script call.
        let argument_count = get::<i32>(context + 16);
        if argument_count < 0 {
            return result;
        }
        at_result.lock_mutex();
        let this_globals = &at_result.w.globals;
        let on_mission = get::<u8>(at_result.g(this_globals.on_mission_flag));
        let active_presets = get_active_preset_count(at_result);
        if should_reset_overrides_run(on_mission, active_presets) {
            let force = get::<i32>(at_result.g(this_globals.force_type_idx));
            let over = get::<i32>(at_result.g(this_globals.over_type_idx));
            let freeze = get::<u8>(at_result.g(this_globals.freeze_weather));
            let pers_after = get::<u8>(at_result.g(this_globals.persist_after_over));
            if force >= 0 || freeze != 0 || (over != -1 && pers_after == 1) {
                put::<u8>(at_result.g(this_globals.freeze_weather), 0);
                if over != -1 && pers_after == 1 {
                    put::<u8>(at_result.g(this_globals.persist_after_over), 0);
                }
                hook_clear_weather_persist();
                if get::<i32>(at_result.g(this_globals.force_type_idx)) >= 0
                    && get::<i32>(at_result.g(this_globals.over_type_idx)) == -1
                {
                    at_result.clear_forced_weather();
                }
                tracing::debug!("weather: _RESET_WEATHER_OVERRIDES cleared residual lock/freeze");
            }
        }
        at_result.unlock_mutex();
    }
    result
}

/// Fix 4: Fix unsigned `(day_idx - 1) % num_days` wraparound on day 0.
extern "system" fn hook_get_prev_day_pattern(current_state: *const SeasonDayState) -> usize {
    let at_result = at();
    let initial: extern "system" fn(*const SeasonDayState) -> usize =
        unsafe { mem::transmute(ORIG_GET_PREV_DAY_PATTERN.load(Ordering::Acquire)) };
    if current_state.is_null() || !unsafe { weather_tables_ready(at_result) } {
        return initial(current_state);
    }

    unsafe {
        let this_globals = &at_result.w.globals;
        let this_state = *current_state;
        let set_count = get::<u16>(at_result.g(this_globals.weather_set_count));
        if this_state.cycle_idx >= u32::from(set_count) {
            return initial(current_state);
        }
        let sets = get::<*const SetEntry>(at_result.g(this_globals.weather_sets_ptr));
        let set = *sets.add(this_state.cycle_idx as usize);
        if set.cycles.is_null() || this_state.season_idx >= u32::from(set.count) {
            return initial(current_state);
        }
        let cyc = *set.cycles.add(this_state.season_idx as usize);
        let number_days = u32::from(cyc.count);
        if cyc.days.is_null() || number_days == 0 {
            return initial(current_state);
        }

        if this_state.day_idx == 0 {
            let n = DAY0_WRAPS_FIXED.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 1 || n.is_power_of_two() {
                tracing::debug!("weather: day-0 previous-day wraparound prevented ({n}x)");
            }
        }
        let previous_index = (this_state.day_idx + number_days - 1) % number_days;
        let pat_index = *cyc.days.add(previous_index as usize) as usize;
        let pat_count = usize::from(get::<u16>(at_result.g(this_globals.day_patterns_count)));
        if pat_index >= pat_count {
            return initial(current_state);
        }
        let pat_base = get::<usize>(at_result.g(this_globals.day_patterns_ptr));
        pat_base + pat_index * mem::size_of::<DayPattern>()
    }
}

/// Fix 3c: Align forecast/check queries with `time_offset`.
extern "system" fn hook_eval_offset_hours(hours_ahead: f32, weather_eval_out: *mut WeatherEvalOut) {
    let at_result = at();
    let time_off_hours = unsafe { get::<f32>(at_result.g(at_result.w.globals.time_offset)) } * 24.0;
    let initial: extern "system" fn(f32, *mut WeatherEvalOut) =
        unsafe { mem::transmute(ORIG_EVAL_OFFSET_HOURS.load(Ordering::Acquire)) };
    initial(hours_ahead + time_off_hours, weather_eval_out);
}

/// Fix 3a: Align Stage-2 overtime release probe and `hold_until_epoch_sec` to
/// the shifted `(clock + day_offset + time_offset)` domain.
extern "system" fn hook_update_overtime(allow_complete: u8) -> u8 {
    let t = at();
    let initial: extern "system" fn(u8) -> u8 =
        unsafe { mem::transmute(ORIG_UPDATE_OVERTIME.load(Ordering::Acquire)) };

    unsafe {
        let g = &t.w.globals;
        let over_before = get::<i32>(t.g(g.over_type_idx));
        if over_before == -1 {
            EXPLICIT_OVER_CLEAR.store(-1, Ordering::Release);
            return 0;
        }
        let saved_clear = EXPLICIT_OVER_CLEAR.load(Ordering::Acquire);
        if saved_clear != -1 && saved_clear != over_before {
            EXPLICIT_OVER_CLEAR.store(-1, Ordering::Release);
        }

        // Guard against 0/0 NaN if duration <= 0 or NaN.
        let mut dur_millis = get::<f32>(t.g(g.over_dur_ms));
        if !(dur_millis > 0.0) {
            dur_millis = 1.0;
            put::<f32>(t.g(g.over_dur_ms), dur_millis);
            put::<f32>(t.g(g.over_rem_ms), 0.0);
        }

        let pers_before = get::<u8>(t.g(g.persist_after_over));
        let relative_pending_before = get::<u8>(t.g(g.release_pending));
        let dt = get::<f32>(t.g(g.frame_dt));
        let rem_before = get::<f32>(t.g(g.over_rem_ms));

        if allow_complete == 0 || relative_pending_before != 1 {
            let on_mission = get::<u8>(t.g(g.on_mission_flag));
            let active_presets = get_active_preset_count(t);
            let scripted_only = is_scripted_only_weather(t, over_before);
            let explicitly_cleared = EXPLICIT_OVER_CLEAR.load(Ordering::Acquire) == over_before;

            // Preserve scripted mission/preset/hurricane overtime transitions whose
            // caller passed `bPersist=0` (exposed by Fix 1): promoting `persist_after_over`
            // on the completing tick lets vanilla lock the target weather instead of
            // dropping it back to sunny seasonal weather.
            let promoted_persist = allow_complete != 0
                && overtime_will_complete(rem_before, dur_millis, dt)
                && should_preserve_overtime_as_persist(
                    on_mission,
                    active_presets,
                    relative_pending_before,
                    pers_before,
                    over_before,
                    scripted_only,
                    explicitly_cleared,
                );
            if promoted_persist {
                put::<u8>(t.g(g.persist_after_over), 1);
            }

            let finished = initial(allow_complete);
            if finished != 0 {
                EXPLICIT_OVER_CLEAR.store(-1, Ordering::Release);
                if promoted_persist {
                    tracing::debug!(
                        "weather: preserved scripted/mission overtime type #{over_before} as persistent"
                    );
                }
            } else if promoted_persist {
                put::<u8>(t.g(g.persist_after_over), 0);
            }

            // Fix 2b (overtime completion path): if Stage 1 finished with
            // persist_after_over == 0 and HandoffToDynamic(over_before, 0)
            // left force_type_idx set, release smoothly now that over_type_idx is -1
            // (free roam + seasonal weather only).
            if finished != 0
                && !promoted_persist
                && allow_complete != 0
                && relative_pending_before == 0
                && pers_before == 0
            {
                let force_after = get::<i32>(t.g(g.force_type_idx));
                let over_after = get::<i32>(t.g(g.over_type_idx));
                let scripted_after = scripted_only || is_scripted_only_weather(t, force_after);
                if should_fallback_unmapped_handoff(
                    0,
                    force_after,
                    over_after,
                    on_mission,
                    active_presets,
                    scripted_after,
                ) {
                    let handoff: extern "system" fn(i32, u8) =
                        mem::transmute(ORIG_HANDOFF_TO_DYNAMIC.load(Ordering::Acquire));
                    handoff(over_before, 1);
                    if get::<i32>(t.g(g.force_type_idx)) >= 0
                        && get::<i32>(t.g(g.over_type_idx)) == -1
                    {
                        t.clear_forced_weather();
                    }
                    tracing::debug!(
                        "weather: released unmapped overtime handoff for type #{over_before}"
                    );
                }
            }
            return finished;
        }

        // Match the title's exact completion threshold (`FUN_142371b40`).
        if !overtime_will_complete(rem_before, dur_millis, dt) {
            return initial(allow_complete);
        }

        // Let the title finish Stage 1 cleanly without running its mismatched Stage-2 block.
        let rel_dur = get::<f32>(t.g(g.release_dur));
        put::<u8>(t.g(g.release_pending), 0);
        let finished = initial(allow_complete);
        if finished == 0 {
            put::<u8>(t.g(g.release_pending), 1);
            return 0;
        }
        EXPLICIT_OVER_CLEAR.store(-1, Ordering::Release);

        let current_clock = get::<DateTime>(t.g(g.clock));
        if !clock_is_valid(&current_clock) {
            return 1;
        }

        let mut millis_per_minimum = t.get_ms_per_game_min();
        if millis_per_minimum <= 0 {
            millis_per_minimum = 5000;
        }
        let base_game_sec = (rel_dur * 60_000.0) / (millis_per_minimum as f32);
        let mut current_scale = get::<f32>(t.g(g.clock_time_scale));
        if current_scale <= 0.0 {
            current_scale = 1.0;
        }

        let day_off = get::<i32>(t.g(g.day_offset));
        let time_off = get::<f32>(t.g(g.time_offset));
        let time_off_sec = (time_off * 86_400.0) as i32;

        let mut probe = current_clock;
        t.add_seconds(&mut probe, (current_scale * base_game_sec) as i32);
        let future_scale = t.get_time_scale_for_tod(time_of_day_fraction(&probe));
        if future_scale > current_scale {
            probe = current_clock;
            t.add_seconds(&mut probe, (future_scale * base_game_sec) as i32);
        }

        // Include `time_offset` before probing dynamic weather.
        t.add_seconds(&mut probe, time_off_sec);
        let mut probe_copy = probe;
        let mut sd_state = SeasonDayState::default();
        let mut eval_out = WeatherEvalOut::default();
        t.eval_dynamic_at_date(&mut probe_copy, &mut sd_state, &mut eval_out);

        t.start_overtime_weather(eval_out.next_type, rel_dur, 0);
        put::<u8>(t.g(g.release_pending), 0);
        put::<i32>(t.g(g.hold_until_epoch_sec), 0);

        if eval_out.interp < 1.0 {
            let shifted_frac = time_of_day_fraction(&probe_copy);
            let seg_end = t.find_segment_end_time(&sd_state, shifted_frac);
            let seg_start = t.find_segment_start_time(&sd_state, shifted_frac);
            let trans_frac = get::<f32>(t.g(g.transition_frac));
            let hold_frac = (seg_start + trans_frac * (seg_end - seg_start)).clamp(0.0, 0.9999);

            let (mut h, mut m, mut s) = (0u32, 0u32, 0u32);
            t.frac_day_to_hms(hold_frac, &mut h, &mut m, &mut s);

            // Compute `hold_until` in the same shifted clock domain as expiry checks.
            let mut shifted_now = current_clock;
            t.add_days(&mut shifted_now, day_off);
            t.add_seconds(&mut shifted_now, time_off_sec);

            let mut hold_date = shifted_now;
            hold_date.hour = h.min(23) as i32;
            hold_date.minute = m.min(59) as i32;
            hold_date.second = s.min(59) as i32;
            hold_date.ms = 0;

            if t.diff_seconds(&shifted_now, &hold_date) < 0 {
                t.add_days(&mut hold_date, 1);
            }
            put::<i32>(
                t.g(g.hold_until_epoch_sec),
                t.epoch_seconds(&hold_date, 1970),
            );
        }

        tracing::debug!(
            "weather: synced Stage-2 release -> type #{} (rel={rel_dur:.0}s, hold={})",
            eval_out.next_type,
            get::<i32>(t.g(g.hold_until_epoch_sec))
        );
    }
    1
}

extern "system" fn hook_weather_clock_save(save_buffer: usize) -> i64 {
    let initial: extern "system" fn(usize) -> i64 =
        unsafe { mem::transmute(ORIG_WEATHER_CLOCK_SAVE.load(Ordering::Acquire)) };
    let result = initial(save_buffer);
    if let Ok(mut wd) = watchdog().lock() {
        wd.last_save_at = Some(Instant::now());
    }
    result
}

extern "system" fn hook_weather_clock_load(save_buffer: usize) -> u64 {
    let initial: extern "system" fn(usize) -> u64 =
        unsafe { mem::transmute(ORIG_WEATHER_CLOCK_LOAD.load(Ordering::Acquire)) };
    let result = initial(save_buffer);
    PENDING_SEASON_SYNC.store(true, Ordering::Release);
    EXPLICIT_OVER_CLEAR.store(-1, Ordering::Release);
    if let Ok(mut wd) = watchdog().lock() {
        wd.lock_accum_sec = 0.0;
        wd.mission_ended_at = None;
    }
    result
}

unsafe fn release_weather_lock_on_game_thread(t: &At, reason: &str) {
    unsafe {
        t.lock_mutex();
        let this_globals = &t.w.globals;
        let old_force = get::<i32>(t.g(this_globals.force_type_idx));
        let old_freeze = get::<u8>(t.g(this_globals.freeze_weather));

        put::<u8>(t.g(this_globals.freeze_weather), 0);
        put::<i32>(t.g(this_globals.override_type_idx), -1);
        put::<u8>(t.g(this_globals.release_pending), 0);
        if get::<i32>(t.g(this_globals.over_type_idx)) != -1
            && get::<u8>(t.g(this_globals.persist_after_over)) == 1
        {
            put::<u8>(t.g(this_globals.persist_after_over), 0);
        }
        if get::<i32>(t.g(this_globals.force_type_idx)) >= 0 {
            hook_clear_weather_persist();
            if get::<i32>(t.g(this_globals.force_type_idx)) >= 0
                && get::<i32>(t.g(this_globals.over_type_idx)) == -1
            {
                t.clear_forced_weather();
            }
        }
        t.unlock_mutex();
        tracing::info!(
            "weather: released orphaned lock (force=#{old_force}, frozen={old_freeze}) — {reason}"
        );
    }
}

unsafe fn sync_season_on_game_thread(t: &At, target_rank: i32) {
    if !(0..MAX_SUBSEASONS as i32).contains(&target_rank) {
        return;
    }
    let dst_ci = (target_rank as usize) / 2;
    let dst_si = (target_rank as usize) % 2;
    unsafe {
        let this_globals = &t.w.globals;
        let set_count = usize::from(get::<u16>(t.g(this_globals.weather_set_count)));
        let sets = get::<*const SetEntry>(t.g(this_globals.weather_sets_ptr));
        if sets.is_null() || dst_ci >= set_count {
            return;
        }
        let set = *sets.add(dst_ci);
        if set.cycles.is_null() || dst_si >= usize::from(set.count) {
            return;
        }
        let cyc = *set.cycles.add(dst_si);
        let cur_ci = get::<u32>(t.g(this_globals.active_cycle_idx));
        let cur_si = get::<u32>(t.g(this_globals.active_season_idx));

        t.lock_weather_mutex();
        t.set_weather_cycle_season(set.hash, cyc.hash);
        t.unlock_weather_mutex();
        tracing::info!(
            "weather: synced season ({cur_ci}, {cur_si}) -> ({dst_ci}, {dst_si}) (DOY {})",
            cyc.day_of_year
        );
    }
}

/// Fix 3b (stale hold timer), Fix 6 (monotonic season sync), and Fix 7
/// (free-roam orphaned-lock watchdog).
extern "system" fn hook_update_dynamic() {
    let at_result = at();

    // Fix 3b: Clear expired or mismatched hold timer before dynamic evaluation.
    unsafe {
        let this_globals = &at_result.w.globals;
        let hold = get::<i32>(at_result.g(this_globals.hold_until_epoch_sec));
        if hold > 0 {
            let clk = get::<DateTime>(at_result.g(this_globals.clock));
            if clock_is_valid(&clk) {
                let mut shifted = clk;
                let day_off = get::<i32>(at_result.g(this_globals.day_offset));
                let time_off = get::<f32>(at_result.g(this_globals.time_offset));
                at_result.add_days(&mut shifted, day_off);
                at_result.add_seconds(&mut shifted, (time_off * 86_400.0) as i32);
                let now_sec = i64::from(at_result.epoch_seconds(&shifted, 1970));
                let hold64 = i64::from(hold);
                if hold64 < now_sec || hold64 > now_sec + 86_400 {
                    put::<i32>(at_result.g(this_globals.hold_until_epoch_sec), 0);
                    tracing::debug!(
                        "weather: cleared stale/mismatched hold timer ({:+}h)",
                        (hold64 - now_sec) / 3600
                    );
                }
            }
        }
    }

    let initial: extern "system" fn() =
        unsafe { mem::transmute(ORIG_UPDATE_DYNAMIC.load(Ordering::Acquire)) };
    initial();
    // SAFETY: still on the title thread, immediately after its dynamic update.
    unsafe { rain::tick() };

    unsafe {
        if !weather_tables_ready(at_result) {
            return;
        }
        let this_globals = &at_result.w.globals;
        let clk = get::<DateTime>(at_result.g(this_globals.clock));
        if !clock_is_valid(&clk) {
            return;
        }

        // Prime the runtime `DayPattern` map once tables are populated.
        let _ = ensure_season_map(at_result);

        let current_time = Instant::now();
        let on_mission = get::<u8>(at_result.g(this_globals.on_mission_flag));
        let active_presets = get_active_preset_count(at_result);
        let clock_paused = get::<u8>(at_result.g(this_globals.clock_paused_flag));
        let force_type = get::<i32>(at_result.g(this_globals.force_type_idx));
        let over_type = get::<i32>(at_result.g(this_globals.over_type_idx));
        let pers_after = get::<u8>(at_result.g(this_globals.persist_after_over));
        let relative_pending = get::<u8>(at_result.g(this_globals.release_pending));
        let frozen = get::<u8>(at_result.g(this_globals.freeze_weather));
        let override_type = get::<i32>(at_result.g(this_globals.override_type_idx));
        let script_previous = get::<i32>(at_result.g(this_globals.script_trans_prev));
        let script_next = get::<i32>(at_result.g(this_globals.script_trans_next));
        let current_ci = get::<u32>(at_result.g(this_globals.active_cycle_idx));
        let current_si = get::<u32>(at_result.g(this_globals.active_season_idx));
        let current_rank = (current_ci * 2 + current_si) as i32;
        let story_minimum_rank = query_story_min_rank(at_result);
        let is_scripted_only_lock =
            force_type >= 0 && is_scripted_only_weather(at_result, force_type);

        let release_in_flight = relative_pending != 0 || (over_type != -1 && pers_after == 0);
        let script_trans_active = script_previous != -1 && script_next != -1;

        let mut release_reason: Option<&'static str> = None;
        let mut sync_target: Option<i32> = None;

        if let Ok(mut wd) = watchdog().lock() {
            let elapsed_sec = wd
                .last_tick_at
                .map(|previous| {
                    current_time
                        .saturating_duration_since(previous)
                        .as_secs_f32()
                        .min(0.25)
                })
                .unwrap_or(0.0);
            wd.last_tick_at = Some(current_time);

            let sec_key = clk.hour * 3600 + clk.minute * 60 + clk.second;
            if sec_key != wd.last_clock_sec_key {
                wd.last_clock_sec_key = sec_key;
                wd.last_clock_adv_at = Some(current_time);
            }
            let clock_running = clock_paused == 0
                && wd.last_clock_adv_at.is_some_and(|t0| {
                    current_time.saturating_duration_since(t0) < CLOCK_RUNNING_WINDOW
                });

            if (wd.prev_on_mission != 0 && on_mission == 0)
                || (wd.prev_active_presets > 0 && active_presets == 0)
            {
                wd.mission_ended_at = Some(current_time);
                wd.lock_accum_sec = 0.0;
            }
            wd.prev_on_mission = on_mission;
            wd.prev_active_presets = active_presets;

            if story_minimum_rank != wd.last_story_rank {
                if wd.last_story_rank >= 0 && story_minimum_rank > wd.last_story_rank {
                    PENDING_SEASON_SYNC.store(true, Ordering::Release);
                }
                wd.last_story_rank = story_minimum_rank;
            }

            // Fix 6: Monotonic season reconciliation (never demotes subseasons and never
            // overrides special non-seasonal cycle sets or explicit weather overrides).
            if PENDING_SEASON_SYNC.load(Ordering::Acquire) {
                if current_ci < 4 && story_minimum_rank <= current_rank {
                    PENDING_SEASON_SYNC.store(false, Ordering::Release);
                } else if should_sync_season(
                    current_ci,
                    override_type,
                    on_mission,
                    active_presets,
                    force_type,
                    frozen,
                    over_type,
                    script_trans_active,
                ) {
                    PENDING_SEASON_SYNC.store(false, Ordering::Release);
                    sync_target = Some(story_minimum_rank);
                }
            }

            // Fix 7: Free-roam orphaned-lock / freeze watchdog.
            let recent_mission = wd
                .mission_ended_at
                .is_some_and(|t0| current_time.saturating_duration_since(t0) < RECENT_WINDOW);
            let recent_save = wd
                .last_save_at
                .is_some_and(|t0| current_time.saturating_duration_since(t0) < RECENT_WINDOW);
            if let Some((target_sec, reason)) = watchdog_policy(
                current_ci,
                on_mission,
                active_presets,
                release_in_flight,
                script_trans_active,
                force_type,
                frozen,
                is_scripted_only_lock,
                recent_mission,
                recent_save,
            ) {
                if force_type != wd.tracked_lock_type || frozen != wd.tracked_frozen {
                    wd.tracked_lock_type = force_type;
                    wd.tracked_frozen = frozen;
                    wd.lock_accum_sec = 0.0;
                }
                if clock_running {
                    wd.lock_accum_sec += elapsed_sec;
                    if wd.lock_accum_sec >= target_sec {
                        wd.lock_accum_sec = 0.0;
                        wd.tracked_lock_type = -2;
                        wd.tracked_frozen = 0;
                        wd.mission_ended_at = None;
                        release_reason = Some(reason);
                    }
                }
            } else {
                wd.lock_accum_sec = 0.0;
                wd.tracked_lock_type = -2;
                wd.tracked_frozen = 0;
            }
        }

        if let Some(target_rank) = sync_target {
            sync_season_on_game_thread(at_result, target_rank);
        }
        if let Some(reason) = release_reason {
            release_weather_lock_on_game_thread(at_result, reason);
        }
    }
}

// ---------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------

/// Whether `VELO_WEATHER_FIX` (or `VELO_WEATHER`) enables the seasonal dynamic weather fix.
/// Enabled by default; `0`, `off`, or `false` disables it.
fn parse_enabled(value: Option<&str>) -> bool {
    match value.map(str::trim) {
        None | Some("") => true,
        Some(v) => !matches!(
            v.to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        ),
    }
}

/// The weather choice (`VELO_WEATHER`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    /// The game's own weather, untouched.
    Off,
    /// The dynamic weather and season fixes of this module.
    Fix,
    /// The built-in varied weather (`velo_weather`).
    Varied,
}

/// The choice `VELO_WEATHER` (`weather`) makes, any case: `off` (or `0`,
/// `false`, `no`), `fix` or `varied` decide on their own. Unset or empty, and
/// the older `on` / `1` / `true` / `yes`, leave it to `VELO_WEATHER_FIX`
/// (`fix`) as before: [`parse_enabled`] picks `fix`, else `off`. Any other
/// value is read as `on`, with the reason.
fn choice(weather: Option<&str>, fix: Option<&str>) -> (Choice, Option<String>) {
    let legacy = || {
        if parse_enabled(fix) {
            Choice::Fix
        } else {
            Choice::Off
        }
    };
    let Some(w) = weather.map(str::trim).filter(|item| !item.is_empty()) else {
        return (legacy(), None);
    };
    match w.to_ascii_lowercase().as_str() {
        "off" | "0" | "false" | "no" => (Choice::Off, None),
        "fix" => (Choice::Fix, None),
        "varied" => (Choice::Varied, None),
        "on" | "1" | "true" | "yes" => (legacy(), None),
        _ => (
            legacy(),
            Some(format!(
                "VELO_WEATHER={w} is not off, fix or varied: read as on"
            )),
        ),
    }
}

/// `VELO_WEATHER_VARIANCE`: `low`, `medium`, `high` (unset: the default) or
/// `extreme`. Anything else is `high`, with the reason.
fn variance(value: Option<&str>) -> (velo_weather::Variance, Option<String>) {
    let Some(v) = value.map(str::trim).filter(|item| !item.is_empty()) else {
        return (velo_weather::Variance::High, None);
    };
    match velo_weather::Variance::parse(v) {
        Some(x) => (x, None),
        None => (
            velo_weather::Variance::High,
            Some(format!(
                "VELO_WEATHER_VARIANCE={v} is not low, medium, high or extreme: high"
            )),
        ),
    }
}

/// Installs what `VELO_WEATHER` asks for in the mapped image at `base`: the
/// fixes ([`install_fix`]), the varied weather ([`install_varied`]) or
/// nothing. Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let environment = |contents: &str| env::var(contents).ok();
    let (chosen, why) = choice(
        environment("VELO_WEATHER").as_deref(),
        environment("VELO_WEATHER_FIX").as_deref(),
    );
    if let Some(why) = why {
        tracing::warn!("weather: {why}");
    }
    match chosen {
        Choice::Off => tracing::info!(
            "weather: the game's own weather (VELO_WEATHER=off / VELO_WEATHER_FIX=0)"
        ),
        Choice::Fix => install_fix(blake3_hex, base),
        Choice::Varied => install_varied(base),
    }
}

/// Starts the built-in varied weather (`velo_weather`) on the image at `base`,
/// its variance from `VELO_WEATHER_VARIANCE`, everything else its defaults.
fn install_varied(base: usize) {
    let environment = |contents: &str| env::var(contents).ok();
    let (variance, why) = variance(environment("VELO_WEATHER_VARIANCE").as_deref());
    if let Some(why) = why {
        tracing::warn!("weather: {why}");
    }
    let settings = Settings {
        variance,
        #[cfg(feature = "diagnostics")]
        dev: velo_weather::Dev::parse(
            environment("VELO_WEATHER_DEV").as_deref(),
            environment("VELO_WEATHER_FORCE").as_deref(),
        ),
        ..Settings::default()
    };
    match velo_weather::start(base, settings) {
        Ok(()) => tracing::info!("weather: varied weather on, variance {}", variance.name()),
        Err(e) => tracing::warn!(
            "weather: varied weather left off: {}; the game's own weather",
            e.0
        ),
    }
}

/// Atomically places the 1 byte patch + 10 detours; if ANY site fails to patch
/// or detour, rolls back every previously placed site and clears its original
/// trampoline pointer so the title is never left half-patched (review fix on
/// upstream PR #3715).
fn install_all_atomic<FPatch, FDetour, FRestore>(
    w: Weather,
    base: usize,
    detours: &[(&str, Function, usize, &AtomicUsize); 10],
    mut apply_patch: FPatch,
    mut apply_detour: FDetour,
    mut restore_bytes: FRestore,
) -> Result<usize, String>
where
    FPatch: FnMut(usize, &[u8], &[u8]) -> Result<(), String>,
    FDetour: FnMut(usize, &[u8], &[usize], usize, &AtomicUsize) -> Result<(), String>,
    FRestore: FnMut(usize, &[u8]),
{
    // Fix 1: 3-byte surgical patch (`mov r8b, 1` -> `mov r8b, bl`).
    let p = w.overtime_persist_patch;
    apply_patch(base + p.rva, p.old, p.new).map_err(|error| {
        format!(
            "overtime persist patch at title+{:#x} failed: {error}",
            p.rva
        )
    })?;

    let mut placed_detours: Vec<(usize, &'static [u8], &AtomicUsize)> =
        Vec::with_capacity(detours.len());
    for &(name, item, hook, initial) in detours {
        if let Err(error) = apply_detour(
            base + item.rva,
            item.entry,
            item.rip_relative,
            hook,
            initial,
        ) {
            // Roll back in reverse order so the mapped image is restored verbatim.
            for (address, orig_bytes, orig_tramp) in placed_detours.into_iter().rev() {
                restore_bytes(address, orig_bytes);
                orig_tramp.store(0, Ordering::Release);
            }
            restore_bytes(base + p.rva, p.old);
            return Err(format!(
                "{name} at title+{:#x} not detoured: {error}; rolled back all weather hooks",
                item.rva
            ));
        }
        placed_detours.push((base + item.rva, item.entry, initial));
    }

    Ok(1 + placed_detours.len())
}

/// Restores original instructions over a patched/detoured site during rollback.
unsafe fn restore_code_bytes(target: usize, initial: &[u8]) {
    let mut current = vec![0u8; initial.len()];
    // SAFETY: mapped code verified readable at `target`; reading current bytes
    // lets `velo_loader::patch` restore `orig` through `VirtualProtect` + `FlushInstructionCache`.
    unsafe {
        core::ptr::copy_nonoverlapping(target as *const u8, current.as_mut_ptr(), initial.len())
    };
    if current != initial {
        if let Err(e) = unsafe { velo_loader::patch(target, &current, initial) } {
            tracing::error!("weather: rollback at {target:#x} failed: {e}");
        }
    }
}

/// Installs the dynamic weather and season fixes in the mapped image at `base`
/// if this build has a weather hook table (`velo_game::hooks::Hooks::weather`).
/// Call before the title runs.
fn install_fix(blake3_hex: &str, base: usize) {
    let Some(w) = hooks::hooks(blake3_hex).and_then(|value| value.weather) else {
        tracing::debug!("weather: no hook table for this build");
        return;
    };

    // Nothing is placed unless every one of the eleven sites is this build's
    // shape. A partial install leaves the title half-patched, and the fixes
    // that arm state (the season sync, whose `PENDING_SEASON_SYNC` starts set,
    // and the watchdog) would then drive a schedule the missing site was
    // supposed to feed.
    let expected: [(&str, usize, &[u8]); 11] = [
        (
            "overtime_persist_patch",
            w.overtime_persist_patch.rva,
            w.overtime_persist_patch.old,
        ),
        (
            "clear_weather_persist",
            w.clear_weather_persist.rva,
            w.clear_weather_persist.entry,
        ),
        (
            "reset_weather_overrides",
            w.reset_weather_overrides.rva,
            w.reset_weather_overrides.entry,
        ),
        (
            "find_weather_in_season",
            w.find_weather_in_season.rva,
            w.find_weather_in_season.entry,
        ),
        (
            "handoff_to_dynamic",
            w.handoff_to_dynamic.rva,
            w.handoff_to_dynamic.entry,
        ),
        (
            "eval_offset_hours",
            w.eval_offset_hours.rva,
            w.eval_offset_hours.entry,
        ),
        (
            "get_prev_day_pattern",
            w.get_prev_day_pattern.rva,
            w.get_prev_day_pattern.entry,
        ),
        (
            "update_dynamic",
            w.update_dynamic.rva,
            w.update_dynamic.entry,
        ),
        (
            "update_overtime",
            w.update_overtime.rva,
            w.update_overtime.entry,
        ),
        (
            "weather_clock_save",
            w.weather_clock_save.rva,
            w.weather_clock_save.entry,
        ),
        (
            "weather_clock_load",
            w.weather_clock_load.rva,
            w.weather_clock_load.entry,
        ),
    ];
    for (name, rva, want) in expected {
        // SAFETY: the table is for this exact image (its BLAKE3 hash), mapped
        // at `base`, and no title code runs yet.
        let actual = unsafe { core::slice::from_raw_parts((base + rva) as *const u8, want.len()) };
        if actual != want {
            tracing::warn!(
                "weather: title+{rva:#x} ({name}) is not the shape this table has for this build; \
                 the weather fix is left out"
            );
            return;
        }
    }

    let detours: [(&str, Function, usize, &AtomicUsize); 10] = [
        (
            "clear_weather_persist",
            w.clear_weather_persist,
            hook_clear_weather_persist as *const () as usize,
            &ORIG_CLEAR_WEATHER_PERSIST,
        ),
        (
            "reset_weather_overrides",
            w.reset_weather_overrides,
            hook_reset_weather_overrides as *const () as usize,
            &ORIG_RESET_WEATHER_OVERRIDES,
        ),
        (
            "find_weather_in_season",
            w.find_weather_in_season,
            hook_find_weather_in_season as *const () as usize,
            &ORIG_FIND_WEATHER_IN_SEASON,
        ),
        (
            "handoff_to_dynamic",
            w.handoff_to_dynamic,
            hook_handoff_to_dynamic as *const () as usize,
            &ORIG_HANDOFF_TO_DYNAMIC,
        ),
        (
            "eval_offset_hours",
            w.eval_offset_hours,
            hook_eval_offset_hours as *const () as usize,
            &ORIG_EVAL_OFFSET_HOURS,
        ),
        (
            "get_prev_day_pattern",
            w.get_prev_day_pattern,
            hook_get_prev_day_pattern as *const () as usize,
            &ORIG_GET_PREV_DAY_PATTERN,
        ),
        (
            "update_dynamic",
            w.update_dynamic,
            hook_update_dynamic as *const () as usize,
            &ORIG_UPDATE_DYNAMIC,
        ),
        (
            "update_overtime",
            w.update_overtime,
            hook_update_overtime as *const () as usize,
            &ORIG_UPDATE_OVERTIME,
        ),
        (
            "weather_clock_save",
            w.weather_clock_save,
            hook_weather_clock_save as *const () as usize,
            &ORIG_WEATHER_CLOCK_SAVE,
        ),
        (
            "weather_clock_load",
            w.weather_clock_load,
            hook_weather_clock_load as *const () as usize,
            &ORIG_WEATHER_CLOCK_LOAD,
        ),
    ];

    match install_all_atomic(
        w,
        base,
        &detours,
        // SAFETY: all 11 sites were verified above before any title thread runs.
        |address, previous, updated| {
            unsafe { velo_loader::patch(address, previous, updated) }
                .map_err(|error| error.to_string())
        },
        |address, record, rip_relative, hook, initial| {
            unsafe { velo_loader::detour(address, record, rip_relative, hook, initial) }
                .map_err(|error| error.to_string())
        },
        |address, initial| unsafe { restore_code_bytes(address, initial) },
    ) {
        Ok(placed) => {
            // Publish `AT` ONLY after all 11 hooks succeed atomically.
            let _ = AT.set(At { w, base });
            tracing::info!("weather: dynamic weather & season fixes installed ({placed}/11 hooks)");
        }
        Err(why) => {
            tracing::warn!("weather: {why}; weather fix left disabled");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AT, AtomicUsize, Choice, FREEROAM_TIMEOUT_SEC, MAX_SUBSEASONS, MAX_WEATHER_TYPES, Ordering,
        POST_MISSION_GRACE_SEC, POST_SAVE_GRACE_SEC, RuntimeSeasonMap, choice, install_all_atomic,
        overtime_will_complete, parse_enabled, should_fallback_unmapped_handoff,
        should_preserve_overtime_as_persist, should_reset_overrides_run, should_sync_season,
        variance, watchdog_policy,
    };

    /// Weather fixes default ON when unset; explicit 0/off/false/no disables them.
    #[test]
    fn weather_fix_defaults_on_and_allows_opt_out() {
        assert!(parse_enabled(None));
        assert!(parse_enabled(Some("")));
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some(" 1 ")));
        assert!(parse_enabled(Some("true")));
        assert!(parse_enabled(Some("classic")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some("off")));
        assert!(!parse_enabled(Some("OFF")));
        assert!(!parse_enabled(Some("false")));
    }

    /// Unset, `VELO_WEATHER_FIX` decides as before; `off`, `fix` and `varied`
    /// decide on their own and never name both; the older `on` still defers to
    /// `VELO_WEATHER_FIX`.
    #[test]
    fn one_weather_choice_keeps_the_fix_default() {
        assert_eq!(choice(None, None), (Choice::Fix, None));
        assert_eq!(choice(Some(""), None), (Choice::Fix, None));
        assert_eq!(choice(Some(" "), Some("1")), (Choice::Fix, None));
        assert_eq!(choice(None, Some("0")), (Choice::Off, None));
        assert_eq!(choice(None, Some("off")), (Choice::Off, None));
        assert_eq!(choice(Some("on"), None), (Choice::Fix, None));
        assert_eq!(choice(Some("ON"), Some("0")), (Choice::Off, None));
        assert_eq!(choice(Some("1"), Some("1")), (Choice::Fix, None));
        assert_eq!(choice(Some("off"), None), (Choice::Off, None));
        assert_eq!(choice(Some("off"), Some("1")), (Choice::Off, None));
        assert_eq!(choice(Some("0"), None), (Choice::Off, None));
        assert_eq!(choice(Some("false"), Some("1")), (Choice::Off, None));
        assert_eq!(choice(Some("no"), None), (Choice::Off, None));
        assert_eq!(choice(Some("fix"), None), (Choice::Fix, None));
        assert_eq!(choice(Some("Fix"), Some("0")), (Choice::Fix, None));
        assert_eq!(choice(Some("varied"), None), (Choice::Varied, None));
        assert_eq!(choice(Some(" VARIED "), Some("1")), (Choice::Varied, None));
        assert_eq!(choice(Some("varied"), Some("0")), (Choice::Varied, None));
        let (c, reason) = choice(Some("sunny"), None);
        assert_eq!(c, Choice::Fix);
        assert!(reason.is_some());
        let (c, reason) = choice(Some("sunny"), Some("0"));
        assert_eq!(c, Choice::Off);
        assert!(reason.is_some());
    }

    #[test]
    fn variance_defaults_to_high() {
        use velo_weather::Variance;
        assert_eq!(variance(None), (Variance::High, None));
        assert_eq!(variance(Some("")), (Variance::High, None));
        assert_eq!(variance(Some("low")), (Variance::Low, None));
        assert_eq!(variance(Some("MEDIUM")), (Variance::Medium, None));
        assert_eq!(variance(Some(" high ")), (Variance::High, None));
        assert_eq!(variance(Some("extreme")), (Variance::Extreme, None));
        let (v, reason) = variance(Some("wild"));
        assert_eq!(v, Variance::High);
        assert!(reason.is_some());
    }

    /// If any detour fails mid-install, every previously placed patch/detour
    /// must be rolled back verbatim, every trampoline pointer cleared, and `AT`
    /// left unset.
    #[test]
    fn partial_detour_failure_rolls_back_all_sites_and_leaves_at_unset() {
        let w = velo_game::hooks::hooks(
            "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
        )
        .and_then(|value| value.weather)
        .expect("weather hook table");
        let origs: [AtomicUsize; 10] = std::array::from_fn(|_| AtomicUsize::new(0));
        let detours = [
            (
                "clear_weather_persist",
                w.clear_weather_persist,
                1,
                &origs[0],
            ),
            (
                "reset_weather_overrides",
                w.reset_weather_overrides,
                2,
                &origs[1],
            ),
            (
                "find_weather_in_season",
                w.find_weather_in_season,
                3,
                &origs[2],
            ),
            ("handoff_to_dynamic", w.handoff_to_dynamic, 4, &origs[3]),
            ("eval_offset_hours", w.eval_offset_hours, 5, &origs[4]),
            ("get_prev_day_pattern", w.get_prev_day_pattern, 6, &origs[5]),
            ("update_dynamic", w.update_dynamic, 7, &origs[6]),
            ("update_overtime", w.update_overtime, 8, &origs[7]),
            ("weather_clock_save", w.weather_clock_save, 9, &origs[8]),
            ("weather_clock_load", w.weather_clock_load, 10, &origs[9]),
        ];

        let patched: std::cell::RefCell<std::collections::BTreeMap<usize, Vec<u8>>> =
            std::cell::RefCell::new(std::collections::BTreeMap::new());
        let mut detour_calls = 0usize;
        let result = install_all_atomic(
            w,
            0x1000_0000,
            &detours,
            |address, _old, updated| {
                patched.borrow_mut().insert(address, updated.to_vec());
                Ok(())
            },
            |address, record, _rip_rel, _hook, initial| {
                detour_calls += 1;
                if detour_calls == 4 {
                    return Err("injected failure on detour #4".to_owned());
                }
                patched
                    .borrow_mut()
                    .insert(address, vec![0xE9; record.len()]);
                initial.store(0xDEAD_0000 + detour_calls, Ordering::Release);
                Ok(())
            },
            |address, orig_bytes| {
                patched.borrow_mut().insert(address, orig_bytes.to_vec());
            },
        );

        assert!(result.is_err(), "injected failure must fail installation");
        assert!(AT.get().is_none(), "AT must stay unset on failed install");
        let patched = patched.borrow();
        // Byte patch and detours #1..#3 must all have been restored to original bytes.
        assert_eq!(
            patched
                .get(&(0x1000_0000 + w.overtime_persist_patch.rva))
                .map(Vec::as_slice),
            Some(w.overtime_persist_patch.old)
        );
        assert_eq!(
            patched
                .get(&(0x1000_0000 + w.clear_weather_persist.rva))
                .map(Vec::as_slice),
            Some(w.clear_weather_persist.entry)
        );
        assert_eq!(
            patched
                .get(&(0x1000_0000 + w.reset_weather_overrides.rva))
                .map(Vec::as_slice),
            Some(w.reset_weather_overrides.entry)
        );
        assert_eq!(
            patched
                .get(&(0x1000_0000 + w.find_weather_in_season.rva))
                .map(Vec::as_slice),
            Some(w.find_weather_in_season.entry)
        );
        for initial in &origs {
            assert_eq!(
                initial.load(Ordering::Acquire),
                0,
                "all trampoline pointers must be cleared on rollback"
            );
        }
    }

    /// Scripted hurricane/mission overtime transitions started with `bPersist=0`
    /// must be promoted back to persistent on completion unless explicitly cleared.
    #[test]
    fn hurricane_and_mission_overtime_preserved_unless_explicitly_cleared() {
        // Active mission with bPersist=0 (Fix 1) preserves even seasonal weather.
        assert!(should_preserve_overtime_as_persist(
            1, 0, 0, 0, 12, false, false
        ));
        // Active atmosphere preset preserves hurricane weather even if on_mission == 0.
        assert!(should_preserve_overtime_as_persist(
            0, 1, 0, 0, 42, true, false
        ));
        // Scripted-only non-seasonal weather (e.g. hurricane) is preserved even outside mission flag.
        assert!(should_preserve_overtime_as_persist(
            0, 0, 0, 0, 42, true, false
        ));
        // Explicit CLEAR_WEATHER_TYPE_PERSIST mid-overtime always wins.
        assert!(!should_preserve_overtime_as_persist(
            1, 1, 0, 0, 42, true, true
        ));
        // Release Stage-2 transitions (`rel_pending == 1`) or already-persistent transitions stay untouched.
        assert!(!should_preserve_overtime_as_persist(
            1, 0, 1, 0, 42, true, false
        ));
        assert!(!should_preserve_overtime_as_persist(
            1, 0, 0, 1, 42, true, false
        ));
        // Normal free-roam seasonal overtime with bPersist=0 is NOT forced persistent.
        assert!(!should_preserve_overtime_as_persist(
            0, 0, 0, 0, 5, false, false
        ));
    }

    #[test]
    fn overtime_completion_matches_title_threshold() {
        assert!(!overtime_will_complete(1000.0, 5000.0, 0.016));
        assert!(overtime_will_complete(16.0, 5000.0, 0.016));
        assert!(overtime_will_complete(10.0, 5000.0, 0.016));
        assert!(overtime_will_complete(0.0, 1.0, 0.0));
    }

    /// Unmapped `handoff_to_dynamic(type_idx, 0)` (called by Atmosphere Preset Manager
    /// before applying a preset) must never spawn a rogue 45 s sunny overtime during
    /// missions, presets, or scripted-only hurricane weather.
    #[test]
    fn handoff_fallback_respects_missions_presets_and_scripted_weather() {
        assert!(should_fallback_unmapped_handoff(0, 7, -1, 0, 0, false));
        assert!(!should_fallback_unmapped_handoff(0, 7, -1, 1, 0, false));
        assert!(!should_fallback_unmapped_handoff(0, 7, -1, 0, 2, false));
        assert!(!should_fallback_unmapped_handoff(0, 42, -1, 0, 0, true));
        assert!(!should_fallback_unmapped_handoff(1, 7, -1, 0, 0, false));
        assert!(!should_fallback_unmapped_handoff(0, -1, -1, 0, 0, false));
        assert!(!should_fallback_unmapped_handoff(0, 7, 3, 0, 0, false));
    }

    /// `_RESET_WEATHER_OVERRIDES` (Fix 5) skips clearing during active missions or presets.
    #[test]
    fn reset_overrides_skips_active_mission_or_preset() {
        assert!(should_reset_overrides_run(0, 0));
        assert!(!should_reset_overrides_run(1, 0));
        assert!(!should_reset_overrides_run(0, 1));
    }

    /// Season sync (Fix 6) skips special non-seasonal cycle sets (`cur_ci >= 4`) and
    /// explicit weather overrides (`override_type >= 0`).
    #[test]
    fn season_sync_guards_special_cycles_and_overrides() {
        assert!(should_sync_season(1, -1, 0, 0, -1, 0, -1, false));
        assert!(!should_sync_season(4, -1, 0, 0, -1, 0, -1, false));
        assert!(!should_sync_season(1, 15, 0, 0, -1, 0, -1, false));
        assert!(!should_sync_season(1, -1, 1, 0, -1, 0, -1, false));
        assert!(!should_sync_season(1, -1, 0, 1, -1, 0, -1, false));
        assert!(!should_sync_season(1, -1, 0, 0, 3, 0, -1, false));
        assert!(!should_sync_season(1, -1, 0, 0, -1, 1, -1, false));
        assert!(!should_sync_season(1, -1, 0, 0, -1, 0, 4, false));
        assert!(!should_sync_season(1, -1, 0, 0, -1, 0, -1, true));
    }

    /// Watchdog (Fix 7) protects hurricane/scripted-only weather and special cycles,
    /// while still releasing orphaned seasonal locks or post-mission leftovers.
    #[test]
    fn watchdog_protects_scripted_hurricane_but_releases_orphans() {
        // Active mission, preset, or special cycle >= 4: never release.
        assert_eq!(
            watchdog_policy(1, 1, 0, false, false, 42, 0, true, false, false),
            None
        );
        assert_eq!(
            watchdog_policy(1, 0, 1, false, false, 42, 0, true, false, false),
            None
        );
        assert_eq!(
            watchdog_policy(4, 0, 0, false, false, 42, 0, true, true, false),
            None
        );
        // Scripted-only hurricane in free roam without a recent mission end: protected.
        assert_eq!(
            watchdog_policy(1, 0, 0, false, false, 42, 0, true, false, false),
            None
        );
        assert_eq!(
            watchdog_policy(1, 0, 0, false, false, 42, 0, true, false, true),
            None
        );
        // Scripted-only lock left behind right after a mission/preset ended: 15 s grace.
        assert_eq!(
            watchdog_policy(1, 0, 0, false, false, 42, 0, true, true, false),
            Some((POST_MISSION_GRACE_SEC, "post-mission grace elapsed"))
        );
        // Seasonal orphaned lock in free roam / after save: normal timers apply.
        assert_eq!(
            watchdog_policy(1, 0, 0, false, false, 5, 0, false, false, true),
            Some((POST_SAVE_GRACE_SEC, "post-save grace elapsed"))
        );
        assert_eq!(
            watchdog_policy(1, 0, 0, false, false, 5, 0, false, false, false),
            Some((FREEROAM_TIMEOUT_SEC, "free-roam timeout elapsed"))
        );
    }

    #[test]
    fn season_map_distinguishes_seasonal_and_scripted_only_weather() {
        let mut runtime_season_map = RuntimeSeasonMap {
            b_to_a: [-1; MAX_WEATHER_TYPES],
            a_to_b: [[-1; MAX_SUBSEASONS]; MAX_WEATHER_TYPES],
            in_schedule: [false; MAX_WEATHER_TYPES],
            any_populated: false,
        };
        // Unpopulated map never falsely flags weather as scripted-only.
        assert!(!runtime_season_map.is_scripted_only_weather(42));
        runtime_season_map.in_schedule[3] = true;
        runtime_season_map.any_populated = true;
        assert!(!runtime_season_map.is_scripted_only_weather(3));
        assert!(runtime_season_map.is_scripted_only_weather(42));
        assert!(!runtime_season_map.is_scripted_only_weather(-1));
        assert!(!runtime_season_map.is_scripted_only_weather(MAX_WEATHER_TYPES as i32));
    }
}
