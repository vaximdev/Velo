//! The monitor the game is shown on (`VELO_MONITOR`, the launcher's
//! *Monitor*): Windows' device name of a display (`\\.\DISPLAY2`), or its
//! number in primary-first order (1, 2, ...); unset or `primary`: the primary
//! monitor. The window opens in its middle (borderless then covers it),
//! `match_monitor` takes its physical pixel size, and the frame cap's `auto`
//! takes its refresh.

use std::env;
use std::iter;
use std::mem;
use std::ptr;
use std::sync::OnceLock;

use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::core::BOOL;

/// A monitor: its device name, desktop rect, physical pixel mode, and primary flag.
#[derive(Clone, Debug)]
pub(crate) struct Monitor {
    pub(crate) device: String,
    pub(crate) area: RECT,
    pub(crate) physical: (u32, u32),
    pub(crate) primary: bool,
}

fn physical_size_for_device(device_utf16: &[u16], fallback: RECT) -> (u32, u32) {
    use windows_sys::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
    };

    // SAFETY: `DEVMODEW` is a plain C struct; `dmSize` is initialized before the Win32 call.
    let mut chosen_mode: DEVMODEW = unsafe { mem::zeroed() };
    chosen_mode.dmSize = size_of::<DEVMODEW>() as u16;
    // SAFETY: `device_utf16` is NUL-terminated UTF-16 and `mode` is validly sized.
    let succeeded = unsafe {
        EnumDisplaySettingsW(
            device_utf16.as_ptr(),
            ENUM_CURRENT_SETTINGS,
            &mut chosen_mode,
        )
    } != 0;
    if succeeded && chosen_mode.dmPelsWidth > 0 && chosen_mode.dmPelsHeight > 0 {
        return (chosen_mode.dmPelsWidth, chosen_mode.dmPelsHeight);
    }
    (
        (fallback.right - fallback.left).max(0) as u32,
        (fallback.bottom - fallback.top).max(0) as u32,
    )
}

/// Orders monitors primary-first, then ascending by device name (matching the launcher).
fn sort_monitors(monitors: &mut [Monitor]) {
    monitors.sort_by(|first, second| {
        second.primary.cmp(&first.primary).then_with(|| {
            first
                .device
                .to_ascii_lowercase()
                .cmp(&second.device.to_ascii_lowercase())
        })
    });
}

/// Every monitor, sorted primary-first then by device name.
fn all() -> Vec<Monitor> {
    unsafe extern "system" fn each(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        // SAFETY: `list` is the Vec passed below, alive for the call.
        let list = unsafe { &mut *(lparam.0 as *mut Vec<Monitor>) };
        let mut monitorinfoexw = MONITORINFOEXW::default();
        monitorinfoexw.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: a structure of the size it names.
        if unsafe {
            GetMonitorInfoW(
                monitor,
                ptr::from_mut(&mut monitorinfoexw).cast::<MONITORINFO>(),
            )
        }
        .as_bool()
        {
            let length = monitorinfoexw
                .szDevice
                .iter()
                .position(|&item| item == 0)
                .unwrap_or(monitorinfoexw.szDevice.len());
            let mut wide = Vec::with_capacity(length + 1);
            wide.extend_from_slice(&monitorinfoexw.szDevice[..length]);
            wide.push(0);
            let area = monitorinfoexw.monitorInfo.rcMonitor;
            let physical = physical_size_for_device(&wide, area);
            list.push(Monitor {
                device: String::from_utf16_lossy(&monitorinfoexw.szDevice[..length]),
                area,
                physical,
                primary: monitorinfoexw.monitorInfo.dwFlags & 1 != 0,
            });
        }
        BOOL(1)
    }
    let mut monitors: Vec<Monitor> = Vec::new();
    // SAFETY: the callback writes only into `list`, which outlives the call.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(each),
            LPARAM(ptr::from_mut(&mut monitors) as isize),
        );
    }
    sort_monitors(&mut monitors);
    monitors
}

/// The monitor asked for ([`VELO_MONITOR`]); `None`: the primary one (or
/// one asked for that is not there, said once).
pub(crate) fn chosen() -> Option<&'static Monitor> {
    static CHOSEN: OnceLock<Option<Monitor>> = OnceLock::new();
    CHOSEN
        .get_or_init(|| {
            let asked = env::var("VELO_MONITOR").unwrap_or_default();
            let asked = asked.trim();
            if asked.is_empty() || asked.eq_ignore_ascii_case("primary") {
                return None;
            }
            let monitors = all();
            let located = match asked.parse::<usize>() {
                Ok(n) if n >= 1 => monitors.get(n - 1).cloned(),
                _ => monitors.iter().find(|monitor| monitor.device.eq_ignore_ascii_case(asked)).cloned(),
            };
            match &located {
                Some(m) => tracing::info!(
                    asked,
                    device = %m.device,
                    area = format_args!("{}x{} at {},{}", m.area.right - m.area.left, m.area.bottom - m.area.top, m.area.left, m.area.top),
                    physical = format_args!("{}x{}", m.physical.0, m.physical.1),
                    primary = m.primary,
                    "monitor: the game is shown on this one (VELO_MONITOR)"
                ),
                None => tracing::warn!(
                    asked,
                    there = ?monitors.iter().map(|m| m.device.as_str()).collect::<Vec<_>>(),
                    "monitor: no such monitor (VELO_MONITOR); the primary one is used"
                ),
            }
            located
        })
        .as_ref()
}

/// Physical pixel resolution `(width, height)` of the chosen monitor (or primary),
/// queried DPI-independently via `EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS)`.
pub fn chosen_physical_size() -> Option<(u32, u32)> {
    if let Some(m) = chosen() {
        return (m.physical.0 > 0 && m.physical.1 > 0).then_some(m.physical);
    }
    all()
        .into_iter()
        .next()
        .map(|item| item.physical)
        .filter(|&(item, this_item)| item > 0 && this_item > 0)
}

/// Refresh rate in Hz of the chosen monitor (or primary), as `EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS)`
/// reports it; `None` when it cannot be read.
pub fn chosen_refresh_hz() -> Option<u32> {
    use windows_sys::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
    };

    let device = match chosen() {
        Some(m) => m.device.clone(),
        None => all().into_iter().next()?.device,
    };
    let wide: Vec<u16> = device.encode_utf16().chain(iter::once(0)).collect();
    let mut chosen_mode: DEVMODEW = unsafe { mem::zeroed() };
    chosen_mode.dmSize = size_of::<DEVMODEW>() as u16;
    let succeeded =
        unsafe { EnumDisplaySettingsW(wide.as_ptr(), ENUM_CURRENT_SETTINGS, &mut chosen_mode) }
            != 0;
    (succeeded && chosen_mode.dmDisplayFrequency > 1).then_some(chosen_mode.dmDisplayFrequency)
}

/// Clamps a monitor's physical pixel resolution for `display.resolution = "match_monitor"`:
/// - Native 16:10 outputs (`2560x1600` and `1920x1200`) pass through on Series X (`!series_s`),
///   while other 16:10 sizes (`2880x1800 -> 2560x1440`, `3840x2400 -> 3840x2160`) and `series_s`
///   clamp to the largest inscribed standard 16:9 mode.
/// - On `series_s`, never leaks ultrawide (`w * 9 > h * 16`): clamps to the largest inscribed
///   standard 16:9 mode at or below `2560x1440`.
pub fn clamp_match_monitor(w: u32, h: u32, series_s: bool) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (w, h);
    }
    if !series_s && matches!((w, h), (2560, 1600) | (1920, 1200)) {
        return (w, h);
    }
    const STANDARD_16_9: [(u32, u32); 5] = [
        (3840, 2160),
        (2560, 1440),
        (1920, 1080),
        (1664, 936),
        (1280, 720),
    ];
    let is_16_10 = u64::from(w) * 10 == u64::from(h) * 16;
    let is_uw = u64::from(w) * 9 > u64::from(h) * 16;
    if is_16_10 || (series_s && is_uw) {
        let cap_w = if series_s && is_uw { w.min(2560) } else { w };
        let cap_h = if series_s && is_uw { h.min(1440) } else { h };
        if let Some(&chosen_mode) = STANDARD_16_9
            .iter()
            .find(|&&(mw, mh)| mw <= cap_w && mh <= cap_h)
        {
            return chosen_mode;
        }
        return (1280, 720);
    }
    (w, h)
}

/// The GDI device of the monitor the game shows on (`\\.\DISPLAY1`): the one asked for, else the primary.
pub(crate) fn device_for_hdr() -> String {
    if let Some(m) = chosen() {
        return m.device.clone();
    }
    all()
        .into_iter()
        .find(|item| item.primary)
        .map(|item| item.device)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(device: &str, primary: bool, physical: (u32, u32)) -> Monitor {
        Monitor {
            device: device.to_owned(),
            area: RECT {
                left: 0,
                top: 0,
                right: physical.0 as i32,
                bottom: physical.1 as i32,
            },
            physical,
            primary,
        }
    }

    #[test]
    fn sort_monitors_places_primary_first_then_orders_by_device_name() {
        let mut list = vec![
            mk(r"\\.\DISPLAY3", false, (1920, 1080)),
            mk(r"\\.\DISPLAY2", true, (2560, 1440)),
            mk(r"\\.\DISPLAY1", false, (3840, 2160)),
        ];
        sort_monitors(&mut list);
        let names: Vec<&str> = list
            .iter()
            .map(|this_list| this_list.device.as_str())
            .collect();
        assert_eq!(names, [r"\\.\DISPLAY2", r"\\.\DISPLAY1", r"\\.\DISPLAY3"]);
    }

    #[test]
    fn clamp_match_monitor_matches_launcher_16_10_and_series_s_ultrawide_rules() {
        // 16:9 passes through verbatim (including 1440p under Series X so 4K presets stay 1440p).
        assert_eq!(clamp_match_monitor(2560, 1440, false), (2560, 1440));
        assert_eq!(clamp_match_monitor(1920, 1080, false), (1920, 1080));
        assert_eq!(clamp_match_monitor(3840, 2160, false), (3840, 2160));
        // Native 16:10 (2560x1600, 1920x1200) pass through on Series X; other 16:10 & Series S clamp to 16:9.
        assert_eq!(clamp_match_monitor(1920, 1200, false), (1920, 1200));
        assert_eq!(clamp_match_monitor(2560, 1600, false), (2560, 1600));
        assert_eq!(clamp_match_monitor(1920, 1200, true), (1920, 1080));
        assert_eq!(clamp_match_monitor(2560, 1600, true), (2560, 1440));
        assert_eq!(clamp_match_monitor(2880, 1800, false), (2560, 1440));
        assert_eq!(clamp_match_monitor(3840, 2400, false), (3840, 2160));
        assert_eq!(clamp_match_monitor(1280, 800, true), (1280, 720));
        // Ultrawide passes through on Series X, but clamps to <= 2560x1440 16:9 on Series S.
        assert_eq!(clamp_match_monitor(3440, 1440, false), (3440, 1440));
        assert_eq!(clamp_match_monitor(5120, 1440, false), (5120, 1440));
        assert_eq!(clamp_match_monitor(3440, 1440, true), (2560, 1440));
        assert_eq!(clamp_match_monitor(5120, 1440, true), (2560, 1440));
        assert_eq!(clamp_match_monitor(2560, 1080, true), (1920, 1080));
    }
}
