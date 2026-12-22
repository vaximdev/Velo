use crate::dlssfg;
use crate::pacing;
use crate::pacing::Refresh;
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};

static WINDOW: AtomicUsize = AtomicUsize::new(0);

#[inline(never)]
pub(crate) fn note_window(window: usize) {
    if pacing::active() {
        WINDOW.store(window, Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reading {
    Exact(Refresh),
    Estimated(Refresh),
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Keep,
    Publish(Refresh, bool),
    Clear,
}

const FIRST_RETRY_TICKS: u64 = 30;
const MOST_RETRY_TICKS: u64 = 1800;

#[derive(Debug, Default)]
struct Tracker {
    output: Option<(usize, u64)>,
    settled: bool,
    tick: u64,
    retry_at: u64,
    backoff: u64,
    stale: bool,
}

impl Tracker {
    const fn new() -> Self {
        Self {
            output: None,
            settled: false,
            tick: 0,
            retry_at: 0,
            backoff: 0,
            stale: false,
        }
    }

    fn on_tick(&mut self, output: (usize, u64), resolve: &mut dyn FnMut(usize) -> Reading) -> Step {
        self.tick += 1;
        if output.0 == 0 {
            return Step::Keep;
        }
        if self.output != Some(output) {
            self.output = Some(output);
            self.settled = false;
            self.backoff = 0;
            self.retry_at = 0;
            self.stale = true;
        }
        if self.settled || self.tick < self.retry_at {
            return Step::Keep;
        }
        let reading = resolve(output.0);
        self.settled = matches!(reading, Reading::Exact(_));
        if !self.settled {
            self.backoff = (self.backoff * 2).clamp(FIRST_RETRY_TICKS, MOST_RETRY_TICKS);
            self.retry_at = self.tick + self.backoff;
        }
        let stale = mem::replace(&mut self.stale, false);
        match reading {
            Reading::Exact(exact) => Step::Publish(exact, true),
            Reading::Estimated(estimated) => Step::Publish(estimated, false),
            Reading::Failed if stale => Step::Clear,
            Reading::Failed => Step::Keep,
        }
    }
}

static TRACKER: Mutex<Tracker> = Mutex::new(Tracker::new());

pub(crate) fn on_tick() {
    let output = (WINDOW.load(Relaxed), dlssfg::display_revision());
    let mut tracker = TRACKER.lock().unwrap_or_else(PoisonError::into_inner);
    step(&mut tracker, output, &mut resolve);
}

fn step(tracker: &mut Tracker, output: (usize, u64), resolve: &mut dyn FnMut(usize) -> Reading) {
    let earlier = pacing::refresh().zip(Some(pacing::refresh_exact()));
    match tracker.on_tick(output, resolve) {
        Step::Publish(refresh, exact) if earlier != Some((refresh, exact)) => {
            pacing::observe_refresh(Some(refresh), exact);
            tracing::info!(
                num = refresh.num,
                den = refresh.den,
                source = if exact {
                    "display_config"
                } else {
                    "display_settings_estimate"
                },
                "fg_cap: output refresh"
            );
        }
        Step::Clear if earlier.is_some() => {
            pacing::observe_refresh(None, true);
            tracing::warn!(
                "fg_cap: the output changed and its refresh could not be read; the cap waits for a reading"
            );
        }
        _ => {}
    }
}

pub(crate) fn exact_refresh(window: usize) -> Option<Refresh> {
    static READ: Mutex<Option<((usize, u64), Option<Refresh>)>> = Mutex::new(None);
    let output = (window, dlssfg::display_revision());
    let mut read = READ.lock().unwrap_or_else(PoisonError::into_inner);
    match *read {
        Some((visited, refresh)) if visited == output => refresh,
        _ => {
            let refresh = monitor_device(window).and_then(|device| display_config_refresh(&device));
            *read = Some((output, refresh));
            refresh
        }
    }
}

fn resolve(window: usize) -> Reading {
    let Some(device) = monitor_device(window) else {
        return Reading::Failed;
    };
    if let Some(r) = display_config_refresh(&device) {
        return Reading::Exact(r);
    }
    display_settings_refresh(&device).map_or(Reading::Failed, Reading::Estimated)
}

fn monitor_device(window: usize) -> Option<[u16; 32]> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
    };
    let mut monitorinfoexw = MONITORINFOEXW::default();
    monitorinfoexw.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let known = unsafe {
        GetMonitorInfoW(
            MonitorFromWindow(HWND(window as *mut _), MONITOR_DEFAULTTONEAREST),
            ptr::from_mut(&mut monitorinfoexw).cast::<MONITORINFO>(),
        )
    };
    known.as_bool().then_some(monitorinfoexw.szDevice)
}

fn same_device(first: &[u16; 32], second: &[u16; 32]) -> bool {
    let finish = |n: &[u16; 32]| n.iter().position(|&item| item == 0).unwrap_or(n.len());
    let (left, right) = (&first[..finish(first)], &second[..finish(second)]);
    left.len() == right.len()
        && left.iter().zip(right).all(|(x, y)| {
            char::from_u32(u32::from(*x)).map(|item| item.to_ascii_lowercase())
                == char::from_u32(u32::from(*y)).map(|item| item.to_ascii_lowercase())
        })
}

fn display_config_refresh(device: &[u16; 32]) -> Option<Refresh> {
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
        QueryDisplayConfig,
    };
    let (mut paths_length, mut modes_length) = (0u32, 0u32);
    unsafe {
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths_length, &mut modes_length)
            .is_err()
        {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); paths_length as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); modes_length as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut paths_length,
            paths.as_mut_ptr(),
            &mut modes_length,
            modes.as_mut_ptr(),
            None,
        )
        .is_err()
        {
            return None;
        }
        paths.truncate(paths_length as usize);
        paths.iter().find_map(|file_path| {
            let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: file_path.sourceInfo.adapterId,
                    id: file_path.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo((&raw mut name).cast()) != 0
                || !same_device(&name.viewGdiDeviceName, device)
            {
                return None;
            }
            let rate = file_path.targetInfo.refreshRate;
            rational(rate.Numerator, rate.Denominator)
        })
    }
}

fn display_settings_refresh(device: &[u16; 32]) -> Option<Refresh> {
    use windows_sys::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
    };
    let mut chosen_mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let read =
        unsafe { EnumDisplaySettingsW(device.as_ptr(), ENUM_CURRENT_SETTINGS, &mut chosen_mode) };
    (read != 0 && chosen_mode.dmDisplayFrequency > 1)
        .then(|| Refresh::hz(chosen_mode.dmDisplayFrequency))
}

fn rational(number: u32, den: u32) -> Option<Refresh> {
    (number != 0 && den != 0 && number / den > 1).then_some(Refresh { num: number, den })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    fn script(readings: Vec<Reading>) -> (impl FnMut(usize) -> Reading, Rc<Cell<usize>>) {
        let calls = Rc::new(Cell::new(0));
        let visited = calls.clone();
        (
            move |_| {
                let get_result = visited.get();
                visited.set(get_result + 1);
                readings.get(get_result).copied().unwrap_or(Reading::Failed)
            },
            calls,
        )
    }

    const NTSC: Refresh = Refresh {
        num: 144_000,
        den: 1001,
    };

    #[test]
    fn an_exact_rate_is_read_once_per_window_and_display_change() {
        let (mut resolve, calls) =
            script(vec![Reading::Exact(NTSC), Reading::Exact(Refresh::hz(120))]);
        let mut tracker = Tracker::new();
        assert_eq!(tracker.on_tick((0, 0), &mut resolve), Step::Keep);
        assert_eq!(
            tracker.on_tick((7, 0), &mut resolve),
            Step::Publish(NTSC, true)
        );
        for _ in 0..500 {
            assert_eq!(tracker.on_tick((7, 0), &mut resolve), Step::Keep);
        }
        assert_eq!(calls.get(), 1);
        assert_eq!(
            tracker.on_tick((7, 1), &mut resolve),
            Step::Publish(Refresh::hz(120), true)
        );
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn a_transient_failure_is_retried_and_an_estimate_is_labeled_until_the_exact_rate_arrives() {
        let (mut resolve, calls) = script(vec![
            Reading::Failed,
            Reading::Estimated(Refresh::hz(144)),
            Reading::Exact(NTSC),
        ]);
        let mut tracker = Tracker::new();
        assert_eq!(tracker.on_tick((7, 0), &mut resolve), Step::Clear);
        let mut actual = Vec::new();
        for _ in 0..(FIRST_RETRY_TICKS * 4) {
            match tracker.on_tick((7, 0), &mut resolve) {
                Step::Keep => {}
                step => actual.push(step),
            }
        }
        assert_eq!(
            actual,
            [
                Step::Publish(Refresh::hz(144), false),
                Step::Publish(NTSC, true)
            ]
        );
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn a_changed_output_that_cannot_be_read_clears_the_published_rate_until_a_reading_returns() {
        let _one = crate::pacing::testing::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        crate::pacing::testing::reset();
        let (mut resolve, calls) = script(vec![
            Reading::Exact(Refresh::hz(240)),
            Reading::Failed,
            Reading::Failed,
            Reading::Exact(Refresh::hz(60)),
        ]);
        let mut tracker = Tracker::new();
        step(&mut tracker, (7, 0), &mut resolve);
        assert_eq!(
            (crate::pacing::refresh(), crate::pacing::refresh_exact()),
            (Some(Refresh::hz(240)), true)
        );
        step(&mut tracker, (7, 1), &mut resolve);
        assert_eq!(crate::pacing::refresh(), None);
        let mut visited = Vec::new();
        for _ in 0..(FIRST_RETRY_TICKS * 3) {
            step(&mut tracker, (7, 1), &mut resolve);
            visited.push(crate::pacing::refresh());
        }
        assert_eq!(calls.get(), 4);
        assert!(
            visited
                .iter()
                .take_while(|this_visited| this_visited.is_none())
                .count()
                >= usize::try_from(FIRST_RETRY_TICKS).unwrap()
        );
        assert_eq!(visited.last().copied().flatten(), Some(Refresh::hz(60)));
        assert!(crate::pacing::refresh_exact());
        crate::pacing::testing::reset();
    }

    #[test]
    fn retries_back_off_but_never_stop() {
        let (mut resolve, calls) = script(Vec::new());
        let mut tracker = Tracker::new();
        for _ in 0..(MOST_RETRY_TICKS * 4) {
            tracker.on_tick((7, 0), &mut resolve);
        }
        let early = calls.get();
        assert!(early > 3 && early < 16, "{early} reads");
        for _ in 0..(MOST_RETRY_TICKS * 4) {
            tracker.on_tick((7, 0), &mut resolve);
        }
        assert_eq!(calls.get(), early + 4);
    }

    #[test]
    fn device_names_match_without_case_and_rates_need_a_real_ratio() {
        let mut first = [0u16; 32];
        let mut second = [0u16; 32];
        for (index, c) in r"\\.\DISPLAY1".encode_utf16().enumerate() {
            first[index] = c;
        }
        for (index, c) in r"\\.\display1".encode_utf16().enumerate() {
            second[index] = c;
        }
        assert!(same_device(&first, &second));
        second[11] = u16::from(b'2');
        assert!(!same_device(&first, &second));
        assert_eq!(rational(144_000, 1001), Some(NTSC));
        assert_eq!(rational(0, 1), None);
        assert_eq!(rational(60, 0), None);
        assert_eq!(rational(1, 1), None);
    }
}
