//! Windows HDR switched on for the game (`VELO_HDR=1`, the launcher's HDR on) on the monitor it shows on
//! (`VELO_MONITOR`, else the primary), when that monitor can show HDR and Windows has it off; switched off
//! again when the game ends ([`restore`]), only if this run turned it on. `VELO_HDR_AUTO=0`: left as it is.
//! After RHI's HDR Auto-Toggle (RankFTW/RHI, GPL-3.0; its `HdrAutoToggle`); written here against Windows'
//! display-config calls.

use crate::monitor;
use std::env;
use std::ptr;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Luid {
    low: u32,
    high: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Header {
    kind: u32,
    size: u32,
    adapter: Luid,
    id: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PathInfo {
    source_adapter: Luid,
    source_id: u32,
    source_mode: u32,
    source_flags: u32,
    target_adapter: Luid,
    target_id: u32,
    target_rest: [u32; 9],
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ModeInfo {
    bytes: [u32; 16],
}

#[repr(C)]
struct ColorInfo {
    header: Header,
    value: u32,
    encoding: u32,
    bits: u32,
}

#[repr(C)]
struct ColorState {
    header: Header,
    value: u32,
}

#[repr(C)]
struct SourceName {
    header: Header,
    name: [u16; 32],
}

const QDC_ONLY_ACTIVE_PATHS: u32 = 2;
const GET_SOURCE_NAME: u32 = 1;
const GET_ADVANCED_COLOR_INFO: u32 = 9;
const SET_ADVANCED_COLOR_STATE: u32 = 10;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDisplayConfigBufferSizes(flags: u32, paths: *mut u32, modes: *mut u32) -> i32;
    fn QueryDisplayConfig(
        flags: u32,
        paths: *mut u32,
        path: *mut PathInfo,
        modes: *mut u32,
        mode: *mut ModeInfo,
        topology: *mut u32,
    ) -> i32;
    fn DisplayConfigGetDeviceInfo(packet: *mut Header) -> i32;
    fn DisplayConfigSetDeviceInfo(packet: *const Header) -> i32;
}

/// The target this run switched HDR on for (to switch it off at the end).
static TURNED_ON: Mutex<Option<(Luid, u32)>> = Mutex::new(None);

/// The active display path whose source is the GDI device `device` (`\\.\DISPLAY1`): its target.
fn target_of(device: &str) -> Option<(Luid, u32)> {
    let (mut np, mut nm) = (0u32, 0u32);
    // SAFETY: Windows' own calls with buffers of the sizes it gives.
    unsafe {
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != 0 {
            return None;
        }
        let mut paths = vec![
            PathInfo {
                source_adapter: Luid::default(),
                source_id: 0,
                source_mode: 0,
                source_flags: 0,
                target_adapter: Luid::default(),
                target_id: 0,
                target_rest: [0; 9],
                flags: 0
            };
            np as usize
        ];
        let mut modes = vec![ModeInfo { bytes: [0; 16] }; nm as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut np,
            paths.as_mut_ptr(),
            &mut nm,
            modes.as_mut_ptr(),
            ptr::null_mut(),
        ) != 0
        {
            return None;
        }
        for item in &paths[..np as usize] {
            let mut source_name = SourceName {
                header: Header {
                    kind: GET_SOURCE_NAME,
                    size: size_of::<SourceName>() as u32,
                    adapter: item.source_adapter,
                    id: item.source_id,
                },
                name: [0; 32],
            };
            if DisplayConfigGetDeviceInfo(&mut source_name.header) != 0 {
                continue;
            }
            let finish = source_name
                .name
                .iter()
                .position(|&this_name| this_name == 0)
                .unwrap_or(32);
            if String::from_utf16_lossy(&source_name.name[..finish]).eq_ignore_ascii_case(device) {
                return Some((item.target_adapter, item.target_id));
            }
        }
    }
    None
}

/// (supported, on) of HDR on a target.
fn state(t: (Luid, u32)) -> Option<(bool, bool)> {
    let mut color_details = ColorInfo {
        header: Header {
            kind: GET_ADVANCED_COLOR_INFO,
            size: size_of::<ColorInfo>() as u32,
            adapter: t.0,
            id: t.1,
        },
        value: 0,
        encoding: 0,
        bits: 0,
    };
    // SAFETY: a packet of the size it says.
    (unsafe { DisplayConfigGetDeviceInfo(&mut color_details.header) } == 0)
        .then_some((color_details.value & 1 != 0, color_details.value & 2 != 0))
}

fn set(t: (Luid, u32), enabled: bool) -> bool {
    let color_state = ColorState {
        header: Header {
            kind: SET_ADVANCED_COLOR_STATE,
            size: size_of::<ColorState>() as u32,
            adapter: t.0,
            id: t.1,
        },
        value: u32::from(enabled),
    };
    // SAFETY: a packet of the size it says.
    unsafe { DisplayConfigSetDeviceInfo(&color_state.header) == 0 }
}

/// At the start, before the swap chain is made: Windows HDR on for the game's monitor if the game is to
/// show HDR, the monitor can, and it is off.
pub fn start() {
    let header = env::var("VELO_HDR").is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true"));
    if !header || env::var("VELO_HDR_AUTO").is_ok_and(|value| value.trim() == "0") {
        return;
    }
    let device = monitor::device_for_hdr();
    let Some(t) = target_of(&device) else {
        tracing::info!(
            device,
            "HDR auto-toggle: the monitor's display path not found; Windows HDR left as it is"
        );
        return;
    };
    match state(t) {
        Some((true, false)) => {
            if set(t, true) {
                *TURNED_ON.lock().unwrap_or_else(|error| error.into_inner()) = Some(t);
                tracing::info!(
                    device,
                    "HDR auto-toggle: Windows HDR switched on for the game (off again when it ends; VELO_HDR_AUTO=0 leaves it)"
                );
                // The display takes a moment to change mode.
                thread::sleep(Duration::from_millis(1500));
            } else {
                tracing::warn!(device, "HDR auto-toggle: Windows refused to switch HDR on");
            }
        }
        Some((false, _)) => tracing::info!(
            device,
            "HDR auto-toggle: this monitor cannot show HDR; the game runs in SDR"
        ),
        Some((true, true)) => tracing::info!(device, "HDR auto-toggle: Windows HDR already on"),
        None => tracing::info!(device, "HDR auto-toggle: the monitor's HDR state not read"),
    }
}

/// At the end: Windows HDR off again if [`start`] switched it on.
pub fn restore() {
    if let Some(turned_on) = TURNED_ON
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
    {
        let _ = set(turned_on, false);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn layouts() {
        assert_eq!(size_of::<super::Header>(), 20);
        assert_eq!(size_of::<super::PathInfo>(), 72);
        assert_eq!(size_of::<super::ModeInfo>(), 64);
        assert_eq!(size_of::<super::ColorInfo>(), 32);
        assert_eq!(size_of::<super::ColorState>(), 24);
        assert_eq!(size_of::<super::SourceName>(), 84);
    }
}
