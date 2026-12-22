//! A title bar that follows the Windows dark/light system theme.
//!
//! `VELO_DARK_TITLE`: unset or `auto` follows the system theme, `1` is always
//! dark, `0` leaves the window alone. Windows dark title-bar helper (GPL-3.0-or-later).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Auto,
    Dark,
    Off,
}

impl Mode {
    fn parse(contents: Option<&str>) -> Mode {
        match contents.map(str::trim) {
            Some("1") => Mode::Dark,
            Some("0") => Mode::Off,
            _ => Mode::Auto,
        }
    }
}

fn wants_dark(chosen_mode: Mode, apps_use_light_theme: Option<u32>) -> Option<bool> {
    match chosen_mode {
        Mode::Off => None,
        Mode::Dark => Some(true),
        Mode::Auto => Some(apps_use_light_theme == Some(0)),
    }
}

#[cfg(windows)]
pub(crate) use imp::{apply, apply_for_setting};

#[cfg(windows)]
mod imp {
    use super::*;
    use std::env;
    use std::ptr;
    use std::slice;
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    use windows_sys::core::w;

    fn apps_use_light_theme() -> Option<u32> {
        let mut value = 0u32;
        let mut size = 4u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                ptr::null_mut(),
                std::ptr::addr_of_mut!(value).cast(),
                &mut size,
            )
        };
        (status == 0).then_some(value)
    }

    pub(crate) fn apply(window: HWND) {
        let setting = env::var("VELO_DARK_TITLE").ok();
        let Some(dark) = wants_dark(Mode::parse(setting.as_deref()), apps_use_light_theme()) else {
            return;
        };
        let value = i32::from(dark);
        let succeeded = unsafe {
            let set = |attribute: u32| {
                DwmSetWindowAttribute(window, attribute, std::ptr::addr_of!(value).cast(), 4) >= 0
            };
            set(DWMWA_USE_IMMERSIVE_DARK_MODE as u32) || set(19)
        };
        if !succeeded {
            return;
        }
        unsafe {
            wm::SetWindowPos(
                window,
                ptr::null_mut(),
                0,
                0,
                0,
                0,
                wm::SWP_FRAMECHANGED
                    | wm::SWP_NOMOVE
                    | wm::SWP_NOSIZE
                    | wm::SWP_NOZORDER
                    | wm::SWP_NOACTIVATE,
            );
        }
        tracing::debug!(dark, "title bar theme applied");
    }

    pub(crate) fn apply_for_setting(window: HWND, lparam: LPARAM) {
        if lparam == 0 {
            return;
        }
        let pointer = lparam as *const u16;
        let mut length = 0usize;
        unsafe {
            while length < 64 && *pointer.add(length) != 0 {
                length += 1;
            }
            let slice = slice::from_raw_parts(pointer, length);
            if slice.iter().copied().eq("ImmersiveColorSet".encode_utf16()) {
                apply(window);
            }
        }
    }
}
