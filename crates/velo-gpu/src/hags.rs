use crate::tdr;
use std::mem;
use windows::Win32::Foundation::LUID;
use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMLUID, D3DKMT_QUERYADAPTERINFO, D3DKMT_WDDM_2_7_CAPS,
    D3DKMTCloseAdapter, D3DKMTOpenAdapterFromLuid, D3DKMTQueryAdapterInfo,
    KMTQAITYPE_WDDM_2_7_CAPS,
};
use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32;
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;

const HW_SCH_ENABLED: u32 = 1 << 1;
const MODE_OFF: u32 = 1;
const MODE_ON: u32 = 2;
const FIRST_WINDOWS_11_BUILD: u32 = 22000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hags {
    Running,
    AwaitingRestart,
    Off,
    SetOn,
    Windows11Default,
}

impl Hags {
    pub(crate) fn of(adapter: LUID) -> Self {
        resolve(
            running_on(adapter),
            tdr::dword("HwSchMode"),
            windows_build(),
        )
    }

    pub(crate) fn disabled_hint(self) -> &'static str {
        match self {
            Hags::Running => {
                " (Windows runs Hardware-accelerated GPU scheduling on this GPU, yet Streamline reads it off; \
                 update the NVIDIA driver and Streamline's files)"
            }
            Hags::AwaitingRestart => {
                " (Hardware-accelerated GPU scheduling is turned on in Windows' graphics settings and starts \
                 after Windows restarts)"
            }
            Hags::Off => {
                " (turn on Hardware-accelerated GPU scheduling in Windows' graphics settings, then restart Windows)"
            }
            Hags::SetOn | Hags::Windows11Default => {
                " (Windows' graphics settings have Hardware-accelerated GPU scheduling on; restart Windows if it \
                 was just turned on)"
            }
        }
    }
}

/// Whether Windows is set to run hardware-accelerated GPU scheduling, read before any device exists.
pub fn scheduling_requested() -> bool {
    matches!(
        resolve(None, crate::tdr::dword("HwSchMode"), windows_build()),
        Hags::SetOn | Hags::Windows11Default
    )
}

fn resolve(running: Option<bool>, chosen_mode: Option<u32>, build: u32) -> Hags {
    match (running, chosen_mode) {
        (Some(true), _) => Hags::Running,
        (Some(false), Some(MODE_ON)) => Hags::AwaitingRestart,
        (Some(false), _) => Hags::Off,
        (None, Some(MODE_ON)) => Hags::SetOn,
        (None, Some(0 | MODE_OFF)) => Hags::Off,
        (None, _) if build >= FIRST_WINDOWS_11_BUILD => Hags::Windows11Default,
        (None, _) => Hags::Off,
    }
}

fn enabled_in(capabilities: u32) -> bool {
    capabilities & HW_SCH_ENABLED != 0
}

fn running_on(adapter: LUID) -> Option<bool> {
    let mut open = D3DKMT_OPENADAPTERFROMLUID {
        AdapterLuid: Win32::Foundation::LUID {
            LowPart: adapter.LowPart,
            HighPart: adapter.HighPart,
        },
        hAdapter: 0,
    };
    if unsafe { D3DKMTOpenAdapterFromLuid(&mut open) } < 0 {
        return None;
    }
    let mut capabilities = D3DKMT_WDDM_2_7_CAPS::default();
    let mut query = D3DKMT_QUERYADAPTERINFO {
        hAdapter: open.hAdapter,
        Type: KMTQAITYPE_WDDM_2_7_CAPS,
        pPrivateDriverData: (&raw mut capabilities).cast(),
        PrivateDriverDataSize: size_of::<D3DKMT_WDDM_2_7_CAPS>() as u32,
    };
    let status = unsafe { D3DKMTQueryAdapterInfo(&mut query) };
    unsafe {
        D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
            hAdapter: open.hAdapter,
        })
    };
    (status >= 0).then(|| enabled_in(unsafe { capabilities.Anonymous.Value }))
}

fn windows_build() -> u32 {
    let mut osversioninfow: OSVERSIONINFOW = unsafe { mem::zeroed() };
    osversioninfow.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
    if unsafe { RtlGetVersion(&mut osversioninfow) } < 0 {
        return 0;
    }
    osversioninfow.dwBuildNumber
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOWS_10: u32 = 19045;
    const WINDOWS_11_24H2: u32 = 26100;

    #[test]
    fn the_adapters_running_state_wins_over_the_setting() {
        for chosen_mode in [None, Some(0), Some(1), Some(2)] {
            for build in [WINDOWS_10, WINDOWS_11_24H2] {
                assert_eq!(
                    resolve(Some(true), chosen_mode, build),
                    Hags::Running,
                    "{chosen_mode:?} {build}"
                );
            }
        }
        for build in [WINDOWS_10, WINDOWS_11_24H2] {
            assert_eq!(resolve(Some(false), None, build), Hags::Off);
            assert_eq!(resolve(Some(false), Some(1), build), Hags::Off);
            assert_eq!(resolve(Some(false), Some(0), build), Hags::Off);
            assert_eq!(resolve(Some(false), Some(2), build), Hags::AwaitingRestart);
        }
    }

    #[test]
    fn a_missing_hw_sch_mode_is_on_from_windows_11_when_the_adapter_cannot_be_asked() {
        assert_eq!(resolve(None, None, WINDOWS_11_24H2), Hags::Windows11Default);
        assert_eq!(
            resolve(None, None, FIRST_WINDOWS_11_BUILD),
            Hags::Windows11Default
        );
        assert_eq!(resolve(None, None, FIRST_WINDOWS_11_BUILD - 1), Hags::Off);
        assert_eq!(resolve(None, None, WINDOWS_10), Hags::Off);
        assert_eq!(resolve(None, None, 0), Hags::Off);
    }

    #[test]
    fn an_explicit_hw_sch_mode_decides_when_the_adapter_cannot_be_asked() {
        for build in [WINDOWS_10, WINDOWS_11_24H2] {
            assert_eq!(resolve(None, Some(2), build), Hags::SetOn);
            assert_eq!(resolve(None, Some(1), build), Hags::Off);
            assert_eq!(resolve(None, Some(0), build), Hags::Off);
        }
        assert_eq!(
            resolve(None, Some(7), WINDOWS_11_24H2),
            Hags::Windows11Default
        );
        assert_eq!(resolve(None, Some(7), WINDOWS_10), Hags::Off);
    }

    #[test]
    fn only_the_hw_sch_enabled_bit_counts_as_running() {
        assert!(enabled_in(0b0010));
        assert!(enabled_in(0b0011));
        assert!(enabled_in(u32::MAX));
        assert!(!enabled_in(0));
        assert!(!enabled_in(0b0001));
        assert!(!enabled_in(0b0100));
        assert!(!enabled_in(0b1101));
    }

    #[test]
    fn the_hint_names_the_state_windows_is_in() {
        assert!(Hags::Off.disabled_hint().contains("turn on"));
        assert!(
            Hags::AwaitingRestart
                .disabled_hint()
                .contains("after Windows restarts")
        );
        for running in [
            Hags::Running,
            Hags::SetOn,
            Hags::Windows11Default,
            Hags::AwaitingRestart,
        ] {
            assert!(!running.disabled_hint().contains("turn on"), "{running:?}");
        }
    }

    #[test]
    fn asking_this_machines_default_adapter_does_not_fail() {
        let adapter = unsafe {
            windows::Win32::Graphics::Dxgi::CreateDXGIFactory1::<
                windows::Win32::Graphics::Dxgi::IDXGIFactory1,
            >()
        }
        .and_then(|value| unsafe { value.EnumAdapters1(0) })
        .and_then(|value| unsafe { value.GetDesc1() })
        .map(|item| item.AdapterLuid);
        if let Ok(luid) = adapter {
            let _ = Hags::of(luid);
        }
        let _ = Hags::of(LUID {
            LowPart: u32::MAX,
            HighPart: i32::MAX,
        });
    }
}
