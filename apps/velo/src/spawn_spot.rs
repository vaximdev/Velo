//! Built-in native `state/spawn_spot.json` capture for `Ctrl+F12` Mini-PIX bundles.
//!
//! Zero external `spawn_spot.dll` required:
//! - Reads live `Viewports` 4x4 camera matrix + FOV/near/far (`crate::hooks::latest_camera()`).
//! - Reads `WeatherGlobals` clock/weather/season/transition (verified `1.0.2.1` offsets, works even
//!   when `VELO_WEATHER_FIX=0`).
//! - Installs a boot-time `velo_loader::detour` on `1.0.2.1` `PLAYER_PED_ID` (strictly gated on
//!   the `1.0.2.1` BLAKE3 hash + 14-byte prologue check, before any title thread starts). When idle,
//!   overhead is a single relaxed `AtomicBool` load (~1 ns) before jumping to the original handler.

use crate::bench_route;
use crate::hooks;
use crate::mods::DeferredMods;
use std::env;
use std::ffi::{OsStr, c_void};
use std::fmt::Write;
use std::mem;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use velo_core::flight;
use velo_gpu::bug_bundle;
use velo_gpu::overlay::ingame;
use velo_gpu::qa_remote;
use velo_hle::dlssfg::Camera;

use velo_game::hooks::WeatherGlobals;

/// Verified Series X `1.0.2.1` title BLAKE3 hash.
pub const BUILD_1021_BLAKE3: &str =
    "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// First 14 bytes of `PLAYER_PED_ID` in `1.0.2.1` (verified against `spawn-spot-mod`).
const PED_PROLOGUE_14: [u8; 14] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xce,
];
/// First 7 bytes (`push rsi; push rdi; push rbx; sub rsp, 0x30`), displaced by `velo_loader::detour`
/// strictly before `cmp dword ptr [rcx + 0x10], 0` so flags are completely untouched.
const PED_DISPLACED_7: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30];

#[derive(Clone, Copy)]
pub(crate) struct Native {
    pub(crate) rva: usize,
    pub(crate) cells: usize,
}

pub(crate) const PLAYER_PED_ID: Native = Native {
    rva: 0x4504480,
    cells: 0,
};
const DOES_ENTITY_EXIST: Native = Native {
    rva: 0x3C07510,
    cells: 2,
};
const GET_VEHICLE_PED_IS_USING: Native = Native {
    rva: 0x4BF5050,
    cells: 3,
};
const GET_ENTITY_COORDS: Native = Native {
    rva: 0x3C09D00,
    cells: 3,
};
const GET_ENTITY_HEADING: Native = Native {
    rva: 0x3C09ED0,
    cells: 2,
};
const GET_GAMEPLAY_CAM_ROT: Native = Native {
    rva: 0x3CD1FC0,
    cells: 1,
};
const GET_GAMEPLAY_CAM_RELATIVE_PITCH: Native = Native {
    rva: 0x3CD1F60,
    cells: 0,
};
const GET_GAMEPLAY_CAM_RELATIVE_HEADING: Native = Native {
    rva: 0x3CD1F00,
    cells: 0,
};
const GET_INTERIOR_FROM_ENTITY: Native = Native {
    rva: 0x3E85E00,
    cells: 2,
};
const GET_INTERIOR_AT_COORDS: Native = Native {
    rva: 0x3E85D40,
    cells: 2,
};
const IS_VALID_INTERIOR: Native = Native {
    rva: 0x3E8C660,
    cells: 1,
};
const GET_ROOM_KEY_FROM_ENTITY: Native = Native {
    rva: 0x3E876E0,
    cells: 2,
};
const GET_CLOCK_HOURS: Native = Native {
    rva: 0x3CD0E10,
    cells: 0,
};
const GET_CLOCK_MINUTES: Native = Native {
    rva: 0x3CD0E60,
    cells: 0,
};
const GET_CLOCK_SECONDS: Native = Native {
    rva: 0x3CD0F00,
    cells: 0,
};

static SPOT_CAPTURE_ARMED: AtomicBool = AtomicBool::new(false);
static ORIG_PLAYER_PED_ID: AtomicUsize = AtomicUsize::new(0);
static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
static WEATHER_GLOBALS: OnceLock<(WeatherGlobals, usize)> = OnceLock::new();
static LAST_PED_SPOT: Mutex<Option<PedSpot>> = Mutex::new(None);
static DETOUR_INSTALLED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PedSpot {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub heading: f32,
    pub cam_pitch: Option<f32>,
    pub cam_yaw: Option<f32>,
    pub interior_id: i32,
    pub room_key: u32,
    pub in_interior: bool,
    pub in_vehicle: bool,
    pub hour: Option<i32>,
    pub minute: Option<i32>,
    pub second: Option<i32>,
}

#[derive(Clone, Debug, Default)]
pub struct WeatherState {
    pub active_cycle_idx: i32,
    pub active_season_idx: i32,
    pub force_type_idx: i32,
    pub override_type_idx: i32,
    pub script_trans_prev: i32,
    pub script_trans_next: i32,
    pub transition_frac: f32,
    pub freeze_weather: bool,
    pub clock_hms: Option<[i32; 3]>,
}

#[repr(C)]
struct NativeContext {
    args: *mut u64,
    ret: *mut u64,
    argc: i32,
    retc: i32,
}

#[repr(align(16))]
struct Cells([u64; 16]);

type NativeFn = unsafe extern "system" fn(*mut c_void);

pub(crate) unsafe fn call_native(
    base: usize,
    native: Native,
    arguments: &[u64],
) -> Option<[u64; 4]> {
    if base == 0 || native.cells != arguments.len() || arguments.len() > 16 {
        return None;
    }
    let address = if native.rva == PLAYER_PED_ID.rva {
        ORIG_PLAYER_PED_ID.load(Ordering::Acquire)
    } else {
        base.checked_add(native.rva)?
    };
    if address == 0 {
        return None;
    }
    let mut in_cells = Cells([0; 16]);
    in_cells.0[..arguments.len()].copy_from_slice(arguments);
    let mut out_cells = Cells([0; 16]);
    let mut context = NativeContext {
        args: in_cells.0.as_mut_ptr(),
        ret: out_cells.0.as_mut_ptr(),
        argc: arguments.len() as i32,
        retc: 4,
    };
    // SAFETY: verified 1.0.2.1 read-only script native handler called on the script thread inside PLAYER_PED_ID.
    let native_fn: NativeFn = unsafe { mem::transmute(address) };
    unsafe { native_fn((&raw mut context).cast()) };
    Some([
        out_cells.0[0],
        out_cells.0[1],
        out_cells.0[2],
        out_cells.0[3],
    ])
}

pub(crate) fn float_bits(amount: f32) -> u64 {
    u64::from(amount.to_bits())
}

pub(crate) fn from_vector(cells: [u64; 4]) -> [f32; 3] {
    [cells[0] as u32, (cells[0] >> 32) as u32, cells[1] as u32].map(f32::from_bits)
}

pub(crate) fn vector_cells([x, y, z]: [f32; 3]) -> [u64; 2] {
    [float_bits(x) | (float_bits(y) << 32), float_bits(z)]
}

fn angle_delta(yaw: f32, heading: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    (yaw - heading + PI).rem_euclid(TAU) - PI
}

/// Captures read-only player ped coordinates, heading, camera angles, interior/room_key, and clock
/// on the live script thread right after `PLAYER_PED_ID` runs.
#[cold]
#[inline(never)]
unsafe fn capture_on_script_thread(base: usize) -> Option<PedSpot> {
    let ped_cells = unsafe { call_native(base, PLAYER_PED_ID, &[]) }?;
    let ped = [ped_cells[0], ped_cells[1]];
    if ped == [0, 0] {
        return None;
    }
    let exists = unsafe { call_native(base, DOES_ENTITY_EXIST, &ped) }?[0] as u32 != 0;
    if !exists {
        return None;
    }
    let veh = unsafe { call_native(base, GET_VEHICLE_PED_IS_USING, &[ped[0], ped[1], 0]) }
        .is_some_and(|value| [value[0], value[1]] != [0, 0]);
    let [x, y, z] =
        from_vector(unsafe { call_native(base, GET_ENTITY_COORDS, &[ped[0], ped[1], 0]) }?);
    let heading = f32::from_bits(unsafe { call_native(base, GET_ENTITY_HEADING, &ped) }?[0] as u32);
    if ![x, y, z, heading].into_iter().all(f32::is_finite) {
        return None;
    }
    let cam = unsafe { call_native(base, GET_GAMEPLAY_CAM_ROT, &[2]) }.map(from_vector);
    let fallback_yaw = cam.map(|this_cam| angle_delta(this_cam[2], heading));
    let read_angle = |native: Native, fallback: Option<f32>| -> Option<f32> {
        unsafe { call_native(base, native, &[]) }
            .map(|item| f32::from_bits(item[0] as u32))
            .filter(|item| item.is_finite())
            .or_else(|| fallback.filter(|this_fallback| this_fallback.is_finite()))
    };
    let cam_yaw = read_angle(GET_GAMEPLAY_CAM_RELATIVE_HEADING, fallback_yaw);
    let cam_pitch = read_angle(
        GET_GAMEPLAY_CAM_RELATIVE_PITCH,
        cam.map(|this_cam| this_cam[0]),
    );
    let mut interior_id = unsafe { call_native(base, GET_INTERIOR_FROM_ENTITY, &ped) }
        .map_or(0, |value| value[0] as i32);
    if interior_id == 0
        && let Some(r) =
            unsafe { call_native(base, GET_INTERIOR_AT_COORDS, &vector_cells([x, y, z])) }
    {
        let cand = r[0] as i32;
        if cand != 0
            && unsafe { call_native(base, IS_VALID_INTERIOR, &[cand as u64]) }
                .is_some_and(|value| value[0] as u32 != 0)
        {
            interior_id = cand;
        }
    }
    let room_key = unsafe { call_native(base, GET_ROOM_KEY_FROM_ENTITY, &ped) }
        .map_or(0, |value| value[0] as u32);
    let hour = unsafe { call_native(base, GET_CLOCK_HOURS, &[]) }.map(|item| item[0] as i32);
    let minute = unsafe { call_native(base, GET_CLOCK_MINUTES, &[]) }.map(|item| item[0] as i32);
    let second = unsafe { call_native(base, GET_CLOCK_SECONDS, &[]) }.map(|item| item[0] as i32);

    Some(PedSpot {
        x,
        y,
        z,
        heading,
        cam_pitch,
        cam_yaw,
        interior_id,
        room_key,
        in_interior: interior_id != 0,
        in_vehicle: veh,
        hour,
        minute,
        second,
    })
}

static QA_PED_LAST_QPC: AtomicU64 = AtomicU64::new(0);
static QA_PED_POLLING: AtomicBool = AtomicBool::new(false);
const QA_PED_POLL_US: u64 = 200_000;

#[cold]
#[inline(never)]
unsafe fn publish_qa_remote_ped(base: usize, now_qpc: u64) {
    if let Some(spot) = unsafe { capture_on_script_thread(base) } {
        qa_remote::set_ped_state(
            spot.x,
            spot.y,
            spot.z,
            spot.heading,
            spot.in_vehicle,
            spot.interior_id.max(0) as u32,
            spot.room_key,
        );
        if let (Some(h), Some(m), Some(s)) = (spot.hour, spot.minute, spot.second) {
            qa_remote::set_clock(h.max(0) as u32, m.max(0) as u32, s.max(0) as u32);
        }
    } else if let Some(weather_globals) = read_weather_globals()
        && let Some([h, m, s]) = weather_globals.clock_hms
    {
        qa_remote::set_clock(h.max(0) as u32, m.max(0) as u32, s.max(0) as u32);
    }
    if let Some(cam) = hooks::latest_camera() {
        qa_remote::publish_camera_pos(
            cam.matrix[3][0],
            cam.matrix[3][1],
            cam.matrix[3][2],
            cam.fov_degrees,
            now_qpc,
        );
    }
}

unsafe extern "system" fn player_ped_id_detour(context: *mut c_void) {
    let initial = ORIG_PLAYER_PED_ID.load(Ordering::Relaxed);
    if initial != 0 {
        let native_fn: NativeFn = unsafe { mem::transmute(initial) };
        unsafe { native_fn(context) };
    }
    // Skip negative-argc native ID probes (`cmp dword [rcx+10h], 0; js cold`).
    if context.is_null() || unsafe { (*(context as *const NativeContext)).argc } < 0 {
        return;
    }
    // Single relaxed load when idle (~1 ns); only captures when `Ctrl+F12` arms the flag.
    if SPOT_CAPTURE_ARMED.load(Ordering::Relaxed)
        && SPOT_CAPTURE_ARMED.swap(false, Ordering::AcqRel)
    {
        let base = TITLE_BASE.load(Ordering::Acquire);
        if base != 0
            && let Some(spot) = unsafe { capture_on_script_thread(base) }
        {
            *LAST_PED_SPOT
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(spot);
        }
    }
    if bench_route::active() {
        let base = TITLE_BASE.load(Ordering::Acquire);
        if base != 0 {
            bench_route::on_script_tick(base);
        }
    }
    if qa_remote::enabled() {
        let now_qpc = flight::qpc_now();
        let previous = QA_PED_LAST_QPC.load(Ordering::Relaxed);
        let due = previous == 0
            || flight::qpc_to_us(now_qpc.saturating_sub(previous), flight::qpc_freq())
                >= QA_PED_POLL_US;
        if due
            && QA_PED_POLLING
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
        {
            QA_PED_LAST_QPC.store(now_qpc, Ordering::Relaxed);
            let base = TITLE_BASE.load(Ordering::Acquire);
            if base != 0 {
                unsafe { publish_qa_remote_ped(base, now_qpc) };
            }
            QA_PED_POLLING.store(false, Ordering::Release);
        }
    }
}

const STANDALONE_MOD: &str = "spawn_spot.dll";

fn spawn_spot_hook_disabled(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "on" | "yes"
    )
}

fn should_install_ped_detour(
    bench_mode: bool,
    opt_out: bool,
    auto_warp: Option<&OsStr>,
    standalone_mod: bool,
) -> bool {
    !bench_mode && !opt_out && !auto_warp.is_some_and(|value| !value.is_empty()) && !standalone_mod
}

fn standalone_mod_loaded() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        // SAFETY: The macro supplies a NUL-terminated UTF-16 name. We only test for presence.
        !unsafe { GetModuleHandleW(windows_sys::w!("spawn_spot.dll")) }.is_null()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn ped_detour_allowed(deferred_mods: &DeferredMods) -> bool {
    // Bench mode depends only on the keys, including when the values are empty.
    let bench_mode = ingame::bench_mode(env::vars_os().filter_map(|(lookup_key, _)| {
        lookup_key
            .into_string()
            .ok()
            .map(|lookup_key| (lookup_key, String::new()))
    }));
    let opt_out =
        env::var("VELO_NO_SPAWN_SPOT_HOOK").is_ok_and(|value| spawn_spot_hook_disabled(&value));
    let auto_warp = env::var_os("VELO_SPAWN_SPOT");
    // Title-patching mods are planned before run() and loaded after the engine's image writes.
    let standalone_mod = standalone_mod_loaded() || deferred_mods.contains_library(STANDALONE_MOD);
    let install =
        should_install_ped_detour(bench_mode, opt_out, auto_warp.as_deref(), standalone_mod);
    if !install {
        tracing::info!(
            bench_mode,
            VELO_NO_SPAWN_SPOT_HOOK = opt_out,
            VELO_SPAWN_SPOT = auto_warp.is_some_and(|value| !value.is_empty()),
            spawn_spot_dll = standalone_mod,
            "spawn_spot: PLAYER_PED_ID detour yielded"
        );
    }
    install
}

/// Installs the read-only `WeatherGlobals` table and boot-time `PLAYER_PED_ID` detour (build 1.0.2.1 only)
/// before any title thread starts, and registers our native provider with `velo_gpu::bug_bundle`.
pub fn install(blake3_hex: &str, base: usize, deferred_mods: &DeferredMods) {
    bench_route::init();
    if let Some(w) = velo_game::hooks::hooks(blake3_hex).and_then(|value| value.weather) {
        let _ = WEATHER_GLOBALS.set((w.globals, base));
    }
    let route_needs_detour = bench_route::active();
    if blake3_hex == BUILD_1021_BLAKE3
        && base != 0
        && (route_needs_detour || ped_detour_allowed(deferred_mods))
    {
        TITLE_BASE.store(base, Ordering::Release);
        let target = base + PLAYER_PED_ID.rva;
        // Verify full 14-byte prologue before displacing the first 7 bytes.
        // SAFETY: mapped title code image at boot before title threads run.
        let prologue_ok = unsafe {
            slice::from_raw_parts(target as *const u8, PED_PROLOGUE_14.len()) == PED_PROLOGUE_14
        };
        if prologue_ok {
            // SAFETY: single-threaded boot before title starts; 7-byte prologue has no RIP-relative operands.
            match unsafe {
                velo_loader::detour(
                    target,
                    &PED_DISPLACED_7,
                    &[],
                    player_ped_id_detour as *const () as usize,
                    &ORIG_PLAYER_PED_ID,
                )
            } {
                Ok(()) => {
                    DETOUR_INSTALLED.store(true, Ordering::Release);
                    tracing::debug!(
                        target = format_args!("{target:#x}"),
                        "spawn_spot: native PLAYER_PED_ID capture hook installed"
                    );
                }
                Err(e) => {
                    tracing::debug!(error = %e, "spawn_spot: PLAYER_PED_ID detour skipped");
                }
            }
        } else {
            tracing::debug!(
                "spawn_spot: PLAYER_PED_ID prologue mismatch; falling back to camera+weather / mods/spawn_spot.json"
            );
        }
    }
    if route_needs_detour && !DETOUR_INSTALLED.load(Ordering::Acquire) {
        bench_route::mark_error("PLAYER_PED_ID detour unavailable on this build");
    }
    bug_bundle::set_spawn_spot_provider(capture_for_bundle);
}

fn read_weather_globals() -> Option<WeatherState> {
    let &(get_result, base) = WEATHER_GLOBALS.get()?;
    if base == 0 {
        return None;
    }
    // SAFETY: verified 1.0.2.1 global offsets in mapped title image (read-only volatile loads).
    unsafe {
        let active_cycle_index =
            ((base + get_result.active_cycle_idx) as *const i32).read_volatile();
        let active_season_index =
            ((base + get_result.active_season_idx) as *const i32).read_volatile();
        let force_type_index = ((base + get_result.force_type_idx) as *const i32).read_volatile();
        let override_type_index =
            ((base + get_result.override_type_idx) as *const i32).read_volatile();
        let script_trans_previous =
            ((base + get_result.script_trans_prev) as *const i32).read_volatile();
        let script_trans_next =
            ((base + get_result.script_trans_next) as *const i32).read_volatile();
        let transition_frac = ((base + get_result.transition_frac) as *const f32).read_volatile();
        let freeze_weather = ((base + get_result.freeze_weather) as *const u8).read_volatile() != 0;
        let volatile = ((base + get_result.clock) as *const i32).read_volatile();
        let this_volatile = ((base + get_result.clock + 4) as *const i32).read_volatile();
        let read_volatile_result = ((base + get_result.clock + 8) as *const i32).read_volatile();
        let clock_hms = ((0..24).contains(&volatile)
            && (0..60).contains(&this_volatile)
            && (0..60).contains(&read_volatile_result))
        .then_some([volatile, this_volatile, read_volatile_result]);
        Some(WeatherState {
            active_cycle_idx: active_cycle_index,
            active_season_idx: active_season_index,
            force_type_idx: force_type_index,
            override_type_idx: override_type_index,
            script_trans_prev: script_trans_previous,
            script_trans_next,
            transition_frac: if transition_frac.is_finite() {
                transition_frac
            } else {
                0.0
            },
            freeze_weather,
            clock_hms,
        })
    }
}

/// Callback invoked on the `velo-bug-bundle` background thread when `Ctrl+F12` fires.
fn capture_for_bundle() -> Option<(String, Option<String>)> {
    let ped = if DETOUR_INSTALLED.load(Ordering::Acquire) {
        *LAST_PED_SPOT
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
        SPOT_CAPTURE_ARMED.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_millis(160);
        loop {
            if let Some(spot) = LAST_PED_SPOT
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
            {
                break Some(spot);
            }
            if Instant::now() >= deadline {
                SPOT_CAPTURE_ARMED.store(false, Ordering::Release);
                break None;
            }
            thread::sleep(Duration::from_millis(5));
        }
    } else {
        None
    };

    let camera = hooks::latest_camera();
    let weather = read_weather_globals();

    if ped.is_none() && camera.is_none() && weather.is_none() {
        // Unknown build with no native signals: return None so bug_bundle falls back to mods/spawn_spot.json.
        return None;
    }

    let environment_line = ped.as_ref().map(format_velo_spawn_spot_env);
    let json = format_spawn_spot_json(
        ped.as_ref(),
        camera.as_ref(),
        weather.as_ref(),
        environment_line.as_deref(),
    );
    Some((json, environment_line))
}

/// Exact copy-paste `VELO_SPAWN_SPOT=x,y,z,heading,cam_pitch,room_key_hex` line compatible with `spawn-spot-mod`.
pub fn format_velo_spawn_spot_env(ped: &PedSpot) -> String {
    let pitch = ped.cam_pitch.unwrap_or(0.0);
    format!(
        "VELO_SPAWN_SPOT={:.3},{:.3},{:.3},{:.4},{:.4},0x{:08x}",
        ped.x, ped.y, ped.z, ped.heading, pitch, ped.room_key
    )
}

pub fn format_spawn_spot_json(
    ped: Option<&PedSpot>,
    camera: Option<&Camera>,
    weather: Option<&WeatherState>,
    environment_line: Option<&str>,
) -> String {
    let mut output = String::with_capacity(1024);
    let _ = writeln!(output, "{{");
    let _ = writeln!(output, "  \"source\": \"native\",");
    if let Some(this_ped) = ped {
        let _ = writeln!(output, "  \"ped\": {{");
        let _ = writeln!(
            output,
            "    \"x\": {:.4}, \"y\": {:.4}, \"z\": {:.4},",
            this_ped.x, this_ped.y, this_ped.z
        );
        let _ = writeln!(output, "    \"heading\": {:.5},", this_ped.heading);
        let _ = writeln!(
            output,
            "    \"cam_pitch\": {}, \"cam_yaw\": {},",
            opt_f32(this_ped.cam_pitch),
            opt_f32(this_ped.cam_yaw)
        );
        let _ = writeln!(
            output,
            "    \"interior_id\": {}, \"room_key\": {}, \"room_key_hex\": \"0x{:08x}\", \"in_interior\": {}, \"in_vehicle\": {}",
            this_ped.interior_id,
            this_ped.room_key,
            this_ped.room_key,
            this_ped.in_interior,
            this_ped.in_vehicle
        );
        let _ = writeln!(output, "  }},");
    } else {
        let _ = writeln!(output, "  \"ped\": null,");
    }
    if let Some(this_camera) = camera {
        let _ = writeln!(output, "  \"camera\": {{");
        let _ = write!(output, "    \"matrix\": [");
        for (index, table_row) in this_camera.matrix.iter().enumerate() {
            if index > 0 {
                output.push_str(", ");
            }
            let _ = write!(
                output,
                "[{:.6}, {:.6}, {:.6}, {:.6}]",
                table_row[0], table_row[1], table_row[2], table_row[3]
            );
        }
        let _ = writeln!(output, "],");
        let _ = writeln!(
            output,
            "    \"near\": {:.6}, \"far\": {:.6}, \"fov_degrees\": {:.4}, \"aspect\": {:.6}",
            this_camera.near, this_camera.far, this_camera.fov_degrees, this_camera.aspect
        );
        let _ = writeln!(output, "  }},");
    } else {
        let _ = writeln!(output, "  \"camera\": null,");
    }
    let clock = ped
        .and_then(|this_ped| Some([this_ped.hour?, this_ped.minute?, this_ped.second?]))
        .or_else(|| weather.and_then(|w| w.clock_hms));
    if let Some([h, m, s]) = clock {
        let _ = writeln!(
            output,
            "  \"clock\": {{\"hour\": {h}, \"minute\": {m}, \"second\": {s}, \"formatted\": \"{h:02}:{m:02}:{s:02}\"}},",
        );
    } else {
        let _ = writeln!(output, "  \"clock\": null,");
    }
    if let Some(w) = weather {
        let _ = writeln!(
            output,
            "  \"weather\": {{\"active_cycle_idx\": {}, \"active_season_idx\": {}, \"force_type_idx\": {}, \"override_type_idx\": {}, \"script_trans_prev\": {}, \"script_trans_next\": {}, \"transition_frac\": {:.4}, \"freeze_weather\": {}}},",
            w.active_cycle_idx,
            w.active_season_idx,
            w.force_type_idx,
            w.override_type_idx,
            w.script_trans_prev,
            w.script_trans_next,
            w.transition_frac,
            w.freeze_weather
        );
    } else {
        let _ = writeln!(output, "  \"weather\": null,");
    }
    if let Some(text_line) = environment_line {
        let _ = writeln!(output, "  \"velo_spawn_spot\": \"{text_line}\"");
    } else {
        let _ = writeln!(output, "  \"velo_spawn_spot\": null");
    }
    let _ = writeln!(output, "}}");
    output
}

fn opt_f32(v: Option<f32>) -> String {
    v.filter(|item| item.is_finite())
        .map_or_else(|| "null".to_owned(), |x| format!("{x:.5}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_spot_json_and_env_line_match_schema() {
        let ped = PedSpot {
            x: 123.456,
            y: -456.789,
            z: 18.25,
            heading: 1.5708,
            cam_pitch: Some(-0.125),
            cam_yaw: Some(0.25),
            interior_id: 42,
            room_key: 0xdead_beef,
            in_interior: true,
            in_vehicle: false,
            hour: Some(17),
            minute: Some(45),
            second: Some(12),
        };
        let cam = velo_hle::dlssfg::Camera {
            matrix: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [123.456, -456.789, 19.0, 1.0],
            ],
            near: 0.15,
            far: 10000.0,
            fov_degrees: 55.0,
            aspect: 16.0 / 9.0,
        };
        let weather = WeatherState {
            active_cycle_idx: 2,
            active_season_idx: 1,
            force_type_idx: -1,
            override_type_idx: -1,
            script_trans_prev: 3,
            script_trans_next: 5,
            transition_frac: 0.35,
            freeze_weather: false,
            clock_hms: Some([17, 45, 12]),
        };
        let environment_line = format_velo_spawn_spot_env(&ped);
        assert_eq!(
            environment_line,
            "VELO_SPAWN_SPOT=123.456,-456.789,18.250,1.5708,-0.1250,0xdeadbeef"
        );
        let json = format_spawn_spot_json(
            Some(&ped),
            Some(&cam),
            Some(&weather),
            Some(&environment_line),
        );
        assert!(json.contains("\"source\": \"native\""));
        assert!(json.contains("\"room_key_hex\": \"0xdeadbeef\""));
        assert!(json.contains("\"fov_degrees\": 55.0000"));
        assert!(json.contains("\"formatted\": \"17:45:12\""));
        assert!(json.contains("\"transition_frac\": 0.3500"));
        assert!(json.contains("\"velo_spawn_spot\": \"VELO_SPAWN_SPOT=123.456,-456.789,18.250,1.5708,-0.1250,0xdeadbeef\"\n}\n"));
        for private in ["tooling/", "python", "--build"] {
            assert!(
                !json.contains(private),
                "{private} leaked into spawn_spot.json"
            );
        }
        let bare = format_spawn_spot_json(Some(&ped), None, None, None);
        assert!(bare.ends_with("  \"velo_spawn_spot\": null\n}\n"));
        assert!(!bare.contains("tooling/"));
    }

    #[test]
    fn ped_detour_installs_for_interactive_play() {
        assert!(should_install_ped_detour(false, false, None, false));
        assert!(should_install_ped_detour(
            false,
            false,
            Some(OsStr::new("")),
            false
        ));
    }

    #[test]
    fn ped_detour_yields_for_bench_mode() {
        for lookup_key in ["VELO_BENCH_SCENE", "VELO_BENCH_CUSTOM", "VELO_INPUT_SCRIPT"] {
            let bench_mode =
                velo_gpu::overlay::ingame::bench_mode([(lookup_key.to_owned(), String::new())]);
            assert!(
                !should_install_ped_detour(bench_mode, false, None, false),
                "{lookup_key}"
            );
        }
    }

    #[test]
    fn qa_remote_and_bench_route_do_not_trigger_bench_mode_or_block_detour() {
        for lookup_key in ["VELO_QA_REMOTE", "VELO_BENCH_ROUTE"] {
            let bench_mode =
                velo_gpu::overlay::ingame::bench_mode([(lookup_key.to_owned(), String::from("1"))]);
            assert!(!bench_mode, "{lookup_key} must not trigger bench_mode");
            assert!(
                should_install_ped_detour(bench_mode, false, None, false),
                "{lookup_key}"
            );
        }
    }

    #[test]
    fn ped_detour_yields_for_explicit_opt_out() {
        for value in ["1", "true", "on", "yes", " YeS "] {
            assert!(
                !should_install_ped_detour(false, spawn_spot_hook_disabled(value), None, false),
                "{value}"
            );
        }
        for value in ["", "0", "false", "off", "no", "other"] {
            assert!(
                should_install_ped_detour(false, spawn_spot_hook_disabled(value), None, false),
                "{value}"
            );
        }
    }

    #[test]
    fn ped_detour_yields_for_auto_warp() {
        assert!(!should_install_ped_detour(
            false,
            false,
            Some(OsStr::new("1,2,3")),
            false
        ));
    }

    #[test]
    fn ped_detour_yields_for_standalone_mod() {
        assert!(!should_install_ped_detour(false, false, None, true));
    }

    #[test]
    fn unknown_build_does_not_arm_detour() {
        install(
            "0000000000000000000000000000000000000000000000000000000000000000",
            0,
            &crate::mods::DeferredMods::default(),
        );
        assert!(!DETOUR_INSTALLED.load(Ordering::Acquire));
    }

    #[test]
    fn varied_weather_chains_the_ped_detour_and_takes_the_bare_prologue() {
        let target = 0x1_4504_4800u64;
        let mut bare = [0u8; 16];
        bare[..14].copy_from_slice(&PED_PROLOGUE_14);
        let (length, code, shape) =
            velo_weather::hook::moved_entry(&bare, target).expect("bare prologue");
        assert_eq!((length, shape), (PED_DISPLACED_7.len(), "prologue"));
        assert_eq!(&code[..length], &PED_DISPLACED_7);
        assert_eq!(
            u64::from_le_bytes(code[length + 6..length + 14].try_into().unwrap()),
            target + length as u64
        );

        let relay_offset: i32 = -0x1000;
        let mut detoured = bare;
        detoured[0] = 0xE9;
        detoured[1..5].copy_from_slice(&relay_offset.to_le_bytes());
        detoured[5..PED_DISPLACED_7.len()].fill(0xCC);
        let (length, code, shape) =
            velo_weather::hook::moved_entry(&detoured, target).expect("detoured entry");
        assert_eq!((length, shape), (5, "another mod's hook"));
        assert_eq!(
            u64::from_le_bytes(code[6..14].try_into().unwrap()),
            target.wrapping_add_signed(5 + relay_offset as i64)
        );
    }
}
