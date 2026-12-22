use crate::rtultra;
use crate::rtultra::SPATIAL;
use crate::rtultra::SpatialCells;
use crate::settings;
use std::env;
use std::mem;
use std::ptr;
use std::slice;
use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{Relaxed, Release},
};
use std::sync::{Mutex, MutexGuard, OnceLock};
use velo_gpu::cardmem;
use velo_gpu::dlss::DLSS_RR;
use velo_gpu::rrraw::ArmReport;
use velo_loader::callhook;
use velo_loader::callhook::Regs;

const REFL_FRAME: usize = 0x0876_E1A0;
const REFL_FRAME_PUBLISHED: usize = 0x0876_E1F0;
const REFL_HISTORY_VALID: usize = 0x0876_E1D0;
const REFL_CUT: usize = 0x06B4_E038;
const SR_UPSCALE: usize = 0x06B4_DF58;
const SR_SPATIAL: usize = 0x06B4_E030;
const SR_DENOISE: usize = 0x06B4_DF28;
const GI_TIER: usize = 0x06B4_DEF4;
const QUALITY_ROW_0: usize = 0x06B4_D760;
const QUALITY_ROW_STRIDE: usize = 0x100;
const ROW_GRID: usize = 0x20;
const TRACE_INPUT: i32 = 0x0AB4_B8BC;
const TRACE_ONE: i32 = 0x05FC_6ED8;
const STUB_ROOM: usize = 48;
const FRAME_MASK_GETTER: usize = 0x0520_53D0;
const FRAME_HOOK_TARGET: usize = 0x0202_E660;
const PROBE_FRAMES: u32 = 400;
const SPARSE_EVERY: u32 = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitleMode {
    Off,
    Beer,
    Hooks,
    Full,
}

impl TitleMode {
    fn name(self) -> &'static str {
        match self {
            TitleMode::Off => "off",
            TitleMode::Beer => "beer",
            TitleMode::Hooks => "hooks",
            TitleMode::Full => "full",
        }
    }
}

pub(crate) fn parse_title_mode(value: Option<&str>) -> TitleMode {
    match value
        .map(|this_value| this_value.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("" | "0" | "off") => TitleMode::Off,
        Some("beer") => TitleMode::Beer,
        Some("hooks") => TitleMode::Hooks,
        Some("full") => TitleMode::Full,
        Some(other) => {
            tracing::warn!("VELO_RR_RAW_TITLE={other}: expected beer, hooks or full; leaving off");
            TitleMode::Off
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeMode {
    Off,
    Dense,
    Sparse,
}

pub(crate) fn parse_probe_mode(value: Option<&str>) -> ProbeMode {
    match value
        .map(|this_value| this_value.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("" | "0" | "off") => ProbeMode::Off,
        Some("1" | "dense") => ProbeMode::Dense,
        Some("sparse") => ProbeMode::Sparse,
        Some(other) => {
            tracing::warn!("VELO_RR_RAW_PROBE={other}: expected 1 or sparse; leaving off");
            ProbeMode::Off
        }
    }
}

/// The reflection probe asked for at boot by `VELO_RR_RAW_PROBE`.
pub fn probe_mode() -> ProbeMode {
    static MODE: OnceLock<ProbeMode> = OnceLock::new();
    *MODE.get_or_init(|| parse_probe_mode(env::var("VELO_RR_RAW_PROBE").ok().as_deref()))
}

/// The raw reflection title mode asked for at boot by `VELO_RR_RAW_TITLE`.
pub fn title_mode() -> TitleMode {
    static MODE: OnceLock<TitleMode> = OnceLock::new();
    *MODE.get_or_init(|| parse_title_mode(env::var("VELO_RR_RAW_TITLE").ok().as_deref()))
}

pub(crate) fn boot_mode(
    title: TitleMode,
    requested: bool,
    backend: Result<(), &'static str>,
) -> Result<TitleMode, &'static str> {
    match (requested, backend) {
        (false, _) => Err("rr_raw_unset"),
        (true, Err(reason)) => Err(reason),
        (true, Ok(())) => Ok(asked_mode(title)),
    }
}

pub(crate) fn startup_backend(boot_upscaler: Option<u32>) -> Result<(), &'static str> {
    use velo_gpu::dlss;
    backend_for(boot_upscaler, || {
        dlss::effective_upscaler() == dlss::DLSS_RR && dlss::answers()
    })?;
    if cardmem::share_pool() {
        Err("alias_pool_shared")
    } else {
        Ok(())
    }
}

pub(crate) fn backend_for(
    boot_upscaler: Option<u32>,
    rr_there: impl FnOnce() -> bool,
) -> Result<(), &'static str> {
    if boot_upscaler != Some(DLSS_RR) {
        Err("boot_upscaler_not_rr")
    } else if !rr_there() {
        Err("rr_not_there")
    } else {
        Ok(())
    }
}

fn asked_mode(title: TitleMode) -> TitleMode {
    if title == TitleMode::Off {
        TitleMode::Beer
    } else {
        title
    }
}

fn gpu_mode(chosen_mode: TitleMode) -> velo_gpu::rrraw::TitleMode {
    match chosen_mode {
        TitleMode::Beer => velo_gpu::rrraw::TitleMode::Beer,
        TitleMode::Full => velo_gpu::rrraw::TitleMode::Full,
        TitleMode::Off | TitleMode::Hooks => velo_gpu::rrraw::TitleMode::Hooks,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    Check,
    Write(&'static [u8]),
    FrameHook,
    TraceStub,
    CutStub,
    SpatialStub,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Site {
    pub(crate) name: &'static str,
    pub(crate) beer_site: u8,
    pub(crate) rva: usize,
    pub(crate) expect: &'static [u8],
    pub(crate) place: Place,
}

const HALF_GRID: &[u8] = &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0];
const FULL_GRID: &[u8] = &[0; 12];

pub(crate) const BEER_SITES: [Site; 7] = [
    Site {
        name: "upscale_store",
        beer_site: 1,
        rva: 0x015E_B674,
        expect: &[0x0f, 0x97, 0x05, 0xdd, 0x28, 0x56, 0x05],
        place: Place::Write(&[0xc6, 0x05, 0xdd, 0x28, 0x56, 0x05, 0x00]),
    },
    Site {
        name: "spatial_store",
        beer_site: 2,
        rva: 0x01EE_D726,
        expect: &[0x8b, 0x8d, 0x38, 0x01, 0x00, 0x00],
        place: Place::Write(&[0x31, 0xc9, 0x0f, 0x1f, 0x40, 0x00]),
    },
    Site {
        name: "cut_each_frame",
        beer_site: 3,
        rva: 0x0022_AF09,
        expect: &[0x0f, 0x84, 0x03, 0x01, 0x00, 0x00],
        place: Place::Write(&[0x66, 0x0f, 0x1f, 0x44, 0x00, 0x00]),
    },
    Site {
        name: "grid_low",
        beer_site: 4,
        rva: 0x06B4_D780,
        expect: HALF_GRID,
        place: Place::Write(FULL_GRID),
    },
    Site {
        name: "grid_medium",
        beer_site: 5,
        rva: 0x06B4_D880,
        expect: HALF_GRID,
        place: Place::Write(FULL_GRID),
    },
    Site {
        name: "grid_high",
        beer_site: 6,
        rva: 0x06B4_D980,
        expect: HALF_GRID,
        place: Place::Write(FULL_GRID),
    },
    Site {
        name: "no_screen_space",
        beer_site: 7,
        rva: 0x0359_2879,
        expect: &[0x0f, 0x93, 0xc0],
        place: Place::Write(&[0xb0, 0x00, 0x90]),
    },
];

pub(crate) const ROUTE_SITES: [Site; 7] = [
    Site {
        name: "route_pick",
        beer_site: 0,
        rva: 0x007E_93FB,
        expect: &[
            0x75, 0x09, 0x83, 0x3d, 0x68, 0xf0, 0x3a, 0x07, 0x00, 0x74, 0x28, 0xe8, 0x35, 0xbd,
            0x88, 0xff, 0x8a, 0x0d, 0x5b, 0xf0, 0x3a, 0x07, 0x80, 0xe1, 0x40, 0x80, 0xf9, 0x01,
            0xb9, 0x07, 0x00, 0x00, 0x00, 0x83, 0xd9, 0x00, 0x84, 0xc0, 0xb8, 0x06, 0x00, 0x00,
            0x00, 0x0f, 0x45, 0xc1, 0x48, 0x83, 0xc4, 0x28, 0xc3, 0xe8, 0xcd, 0x3a, 0xef, 0x04,
            0x89, 0x05, 0x33, 0xf0, 0x3a, 0x07, 0xeb, 0xcb,
        ],
        place: Place::Check,
    },
    Site {
        name: "route_caps_fill",
        beer_site: 0,
        rva: 0x056D_CF00,
        expect: &[
            0x56, 0x48, 0x83, 0xec, 0x30, 0x48, 0x8d, 0x74, 0x24, 0x24, 0x48, 0x8d, 0x4c, 0x24,
            0x28, 0xc7, 0x06, 0x00, 0x00, 0x00, 0x00, 0x48, 0x89, 0x31, 0xe8, 0xf3, 0x91, 0x19,
            0xfb, 0x8b, 0x06, 0x48, 0x83, 0xc4, 0x30, 0x5e, 0xc3,
        ],
        place: Place::Check,
    },
    Site {
        name: "route_caps_query",
        beer_site: 0,
        rva: 0x0087_6110,
        expect: &[
            0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce, 0x31, 0xc9, 0xe8, 0x91, 0x32, 0xf7,
            0xff, 0x48, 0x85, 0xc0, 0x74, 0x0d, 0x48, 0x8b, 0x16, 0x4c, 0x8b, 0x00, 0x48, 0x89,
            0xc1, 0x41, 0xff, 0x50, 0x08, 0xb9, 0x01, 0x00, 0x00, 0x00, 0xe8, 0x75, 0x32, 0xf7,
            0xff, 0x48, 0x85, 0xc0, 0x74, 0x0d, 0x48, 0x8b, 0x16, 0x4c, 0x8b, 0x00, 0x48, 0x89,
            0xc1, 0x41, 0xff, 0x50, 0x08, 0xb9, 0x02, 0x00, 0x00, 0x00, 0xe8, 0x59, 0x32, 0xf7,
            0xff, 0x48, 0x85, 0xc0, 0x74, 0x0d, 0x48, 0x8b, 0x16, 0x4c, 0x8b, 0x00, 0x48, 0x89,
            0xc1, 0x41, 0xff, 0x50, 0x08, 0xb9, 0x03, 0x00, 0x00, 0x00, 0xe8, 0x3d, 0x32, 0xf7,
            0xff, 0x48, 0x85, 0xc0, 0x74, 0x0d, 0x48, 0x8b, 0x16, 0x4c, 0x8b, 0x00, 0x48, 0x89,
            0xc1, 0x41, 0xff, 0x50, 0x08, 0xb9, 0x04, 0x00, 0x00, 0x00, 0xe8, 0x21, 0x32, 0xf7,
            0xff, 0x48, 0x85, 0xc0, 0x74, 0x0d, 0x48, 0x8b, 0x16, 0x4c, 0x8b, 0x00, 0x48, 0x89,
            0xc1, 0x41, 0xff, 0x50, 0x08, 0xb9, 0x05, 0x00, 0x00, 0x00, 0xe8, 0x05, 0x32, 0xf7,
            0xff, 0x48, 0x85, 0xc0, 0x74, 0x0d, 0x48, 0x8b, 0x16, 0x4c, 0x8b, 0x00, 0x48, 0x89,
            0xc1, 0x41, 0xff, 0x50, 0x08, 0xb9, 0x06, 0x00, 0x00, 0x00, 0xe8, 0xe9, 0x31, 0xf7,
            0xff, 0x48, 0x85, 0xc0, 0x74, 0x0d, 0x48, 0x8b, 0x16, 0x4c, 0x8b, 0x00, 0x48, 0x89,
            0xc1, 0x41, 0xff, 0x50, 0x08, 0xb9, 0x07, 0x00, 0x00, 0x00, 0xe8, 0xcd, 0x31, 0xf7,
            0xff, 0x48, 0x85, 0xc0, 0x74, 0x15, 0x48, 0x8b, 0x08, 0x48, 0x8b, 0x16, 0x4c, 0x8b,
            0x41, 0x08, 0x48, 0x89, 0xc1, 0x48, 0x83, 0xc4, 0x20, 0x5e, 0x49, 0xff, 0xe0, 0x90,
            0x48, 0x83, 0xc4, 0x20, 0x5e, 0xc3,
        ],
        place: Place::Check,
    },
    Site {
        name: "route_providers",
        beer_site: 0,
        rva: 0x007E_93B0,
        expect: &[
            0x48, 0x83, 0xec, 0x28, 0x83, 0xf9, 0x06, 0x75, 0x11, 0xe8, 0xd2, 0x00, 0x00, 0x00,
            0x48, 0x8d, 0x05, 0x7b, 0xfc, 0x3a, 0x07, 0x48, 0x83, 0xc4, 0x28, 0xc3, 0x83, 0xf9,
            0x07, 0x74, 0x04, 0x31, 0xc0, 0xeb, 0xf2, 0xe8, 0xe8, 0x07, 0xef, 0x04, 0x48, 0x8d,
            0x05, 0x29, 0xfa, 0x3a, 0x07, 0xeb, 0xe4,
        ],
        place: Place::Check,
    },
    Site {
        name: "route_fidelityfx_once",
        beer_site: 0,
        rva: 0x056D_9BC0,
        expect: &[
            0x48, 0x83, 0xec, 0x28, 0x8b, 0x0d, 0x62, 0xef, 0x72, 0x01, 0x65, 0x48, 0x8b, 0x14,
            0x25, 0x58, 0x00, 0x00, 0x00, 0x8b, 0x05, 0x5f, 0xf4, 0x4b, 0x02, 0x48, 0x8b, 0x0c,
            0xca, 0x3b, 0x81, 0x04, 0x00, 0x00, 0x00, 0x7e, 0x2a, 0x48, 0x8d, 0x0d, 0x4c, 0xf4,
            0x4b, 0x02, 0xe8, 0xdb, 0x1c, 0xf0, 0xff, 0x83, 0x3d, 0x40, 0xf4, 0x4b, 0x02, 0xff,
            0x75, 0x15, 0xe8, 0x21, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x0d, 0x32, 0xf4, 0x4b, 0x02,
            0x48, 0x83, 0xc4, 0x28, 0xe9, 0x25, 0x1d, 0xf0, 0xff, 0x90, 0x48, 0x83, 0xc4, 0x28,
            0xc3,
        ],
        place: Place::Check,
    },
    Site {
        name: "route_fidelityfx_made",
        beer_site: 0,
        rva: 0x056D_9C20,
        expect: &[
            0xc5, 0xf8, 0x28, 0x0d, 0x08, 0x9b, 0xa8, 0x00, 0xc5, 0xf8, 0x28, 0x1d, 0x10, 0x9b,
            0xa8, 0x00, 0xc5, 0xf8, 0x28, 0x15, 0x18, 0x9b, 0xa8, 0x00, 0x31, 0xc0, 0xc5, 0xf8,
            0x57, 0xc0, 0x48, 0x8d, 0x0d, 0x0b, 0x6f, 0xc2, 0x00, 0xc7, 0x05, 0xc1, 0xf1, 0x4b,
            0x02, 0x07, 0x00, 0x00, 0x00, 0x48, 0x89, 0x05, 0xce, 0xf1, 0x4b, 0x02, 0xc5, 0xfc,
            0x11, 0x05, 0xde, 0xf1, 0x4b, 0x02, 0xc5, 0xfc, 0x11, 0x05, 0xfa, 0xf1, 0x4b, 0x02,
            0xc5, 0xfc, 0x11, 0x05, 0x0a, 0xf2, 0x4b, 0x02, 0x48, 0x89, 0x0d, 0x93, 0xf1, 0x4b,
            0x02,
        ],
        place: Place::Check,
    },
    Site {
        name: "route_fidelityfx_caps",
        beer_site: 0,
        rva: 0x05EB_E2D0,
        expect: &[0x80, 0x0a, 0x40, 0xc3],
        place: Place::Check,
    },
];

pub(crate) const FRAME_HOOK: Site = Site {
    name: "frame_hook",
    beer_site: 0,
    rva: 0x0022_AEF9,
    expect: &[0xe8, 0x62, 0x37, 0xe0, 0x01],
    place: Place::FrameHook,
};

pub(crate) const TRACE_STUB: Site = Site {
    name: "trace_stub",
    beer_site: 0,
    rva: 0x0359_2869,
    expect: &[
        0xc5, 0xfa, 0x10, 0x05, 0x4b, 0x90, 0x5b, 0x07, 0xc5, 0xf8, 0x2e, 0x05, 0x5f, 0x46, 0xa3,
        0x02, 0x0f, 0x93, 0xc0,
    ],
    place: Place::TraceStub,
};

pub(crate) const CUT_STUB: Site = Site {
    name: "cut_stub",
    beer_site: 0,
    rva: 0x0022_AF02,
    expect: &[0x80, 0x3d, 0x2f, 0x31, 0x92, 0x06, 0x00],
    place: Place::CutStub,
};

pub(crate) const SPATIAL_STUB: Site = Site {
    name: "spatial_stub",
    beer_site: 0,
    rva: 0x01EE_D73E,
    expect: &[0x89, 0x0d, 0xec, 0x08, 0xc6, 0x04],
    place: Place::SpatialStub,
};

pub(crate) const FRAME_PUBLISH: Site = Site {
    name: "frame_publish",
    beer_site: 0,
    rva: 0x0022_AF7F,
    expect: &[
        0xe8, 0x4c, 0xa4, 0xfd, 0x04, 0x8b, 0x0d, 0x16, 0x32, 0x54, 0x08, 0x41, 0xb8, 0xff, 0xff,
        0x00, 0x00, 0xba, 0x3f, 0x00, 0x00, 0x00, 0xc5, 0xf9, 0xef, 0xc0, 0xff, 0xc1, 0x84, 0xc0,
        0x41, 0x0f, 0x45, 0xd0, 0x21, 0xca, 0x80, 0x3d, 0x26, 0x32, 0x54, 0x08, 0x00, 0x89, 0x15,
        0xf0, 0x31, 0x54, 0x08, 0x89, 0x15, 0x3a, 0x32, 0x54, 0x08,
    ],
    place: Place::Check,
};

pub(crate) const FRAME_MASK: Site = Site {
    name: "frame_mask",
    beer_site: 0,
    rva: FRAME_MASK_GETTER,
    expect: &[
        0xe9, 0x0b, 0x00, 0x00, 0x00, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
        0xcc, 0x56, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x05, 0x41, 0x37, 0xc0, 0x01, 0x65, 0x48, 0x8b,
        0x0c, 0x25, 0x58, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x04, 0xc1, 0x80, 0xb8, 0x08, 0x00, 0x00,
        0x00, 0x00, 0x74, 0x5b, 0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00, 0x48, 0x8b,
        0x08, 0x8b, 0x81, 0xd8, 0x12, 0x00, 0x00, 0xa8, 0x06, 0x75, 0x25, 0x8b, 0x15, 0x0f, 0x37,
        0xc0, 0x01, 0x65, 0x4c, 0x8b, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00, 0x49, 0x8b, 0x14, 0xd0,
        0x80, 0xba, 0x08, 0x00, 0x00, 0x00, 0x00, 0x74, 0x30, 0xb9, 0x58, 0x00, 0x00, 0x00, 0xa8,
        0x20, 0x74, 0x05, 0xb9, 0x5c, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x05, 0x70, 0xb8, 0x00, 0x05,
        0x48, 0x63, 0x04, 0x01, 0x48, 0x8d, 0x0d, 0xed, 0x51, 0x45, 0x02, 0x8a, 0x04, 0x08, 0x48,
        0x83, 0xc4, 0x20, 0x5e, 0xc3, 0xe8, 0x33, 0x65, 0x3d, 0x00, 0xeb, 0x9e, 0x48, 0x8d, 0xb1,
        0xd8, 0x12, 0x00, 0x00, 0xe8, 0x25, 0x65, 0x3d, 0x00, 0x8b, 0x06, 0xeb, 0xc0,
    ],
    place: Place::Check,
};

fn checked(site: Site) -> Site {
    Site {
        place: Place::Check,
        ..site
    }
}

pub(crate) fn plan(chosen_mode: TitleMode) -> Vec<Site> {
    match chosen_mode {
        TitleMode::Off => Vec::new(),
        TitleMode::Beer => [ROUTE_SITES.as_slice(), BEER_SITES.as_slice()].concat(),
        TitleMode::Hooks | TitleMode::Full => {
            let [s1, s2, s3, s4, s5, s6, s7] = BEER_SITES;
            let hooked = [
                checked(s2),
                checked(s3),
                checked(s7),
                FRAME_PUBLISH,
                FRAME_MASK,
                s1,
                SPATIAL_STUB,
                CUT_STUB,
                FRAME_HOOK,
                TRACE_STUB,
                s4,
                s5,
                s6,
            ];
            [ROUTE_SITES.as_slice(), hooked.as_slice()].concat()
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ArmOutcome {
    pub(crate) matched: Vec<bool>,
    pub(crate) placed: Vec<bool>,
    pub(crate) ok: bool,
    pub(crate) partly_patched: bool,
    pub(crate) reason: String,
    pub(crate) code: &'static str,
}

impl ArmOutcome {
    fn refused(reason: &'static str) -> Self {
        ArmOutcome {
            matched: Vec::new(),
            placed: Vec::new(),
            ok: false,
            partly_patched: false,
            reason: reason.to_owned(),
            code: reason,
        }
    }

    pub(crate) fn report(&self, chosen_mode: TitleMode, sites: &[Site]) -> ArmReport {
        let in_place = |(site, (&m, &p)): (&Site, (&bool, &bool))| {
            m && site.beer_site > 0 && (self.code != "not_placed" || p)
        };
        let sites_in = sites
            .iter()
            .zip(self.matched.iter().zip(&self.placed))
            .filter(|&pair| in_place(pair))
            .fold(0, |bit_mask, (s, _)| bit_mask | 1 << (s.beer_site - 1));
        let guards_held = sites
            .iter()
            .zip(&self.matched)
            .all(|(site, &m)| m || site.beer_site > 0);
        ArmReport {
            sites: if guards_held { sites_in } else { 0 },
            hooks: if self.ok { self.hooks_mask(sites) } else { 0 },
            title: gpu_mode(chosen_mode),
            reason: self.code,
        }
    }

    pub(crate) fn startup_error(&self) -> Result<(), String> {
        if self.partly_patched {
            return Err(format!(
                "VELO_RR_RAW_TITLE left the title partly patched: {}",
                self.reason
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn sites_mask(&self, sites: &[Site]) -> u8 {
        sites
            .iter()
            .zip(&self.matched)
            .filter(|(site, m)| **m && site.beer_site > 0)
            .fold(0, |bit_mask, (s, _)| bit_mask | 1 << (s.beer_site - 1))
    }

    pub(crate) fn hooks_mask(&self, sites: &[Site]) -> u8 {
        self.placed_mask(sites, Place::FrameHook, Place::TraceStub)
    }

    pub(crate) fn stubs_mask(&self, sites: &[Site]) -> u8 {
        self.placed_mask(sites, Place::CutStub, Place::SpatialStub)
    }

    fn placed_mask(&self, sites: &[Site], first: Place, second: Place) -> u8 {
        sites
            .iter()
            .zip(&self.placed)
            .fold(0, |bit_mask, (s, &positioned)| match positioned {
                true if s.place == first => bit_mask | 1,
                true if s.place == second => bit_mask | 2,
                _ => bit_mask,
            })
    }
}

fn bits(bit_mask: u8, number: u8) -> String {
    (0..number)
        .map(|index| if bit_mask & 1 << index != 0 { '1' } else { '0' })
        .collect()
}

pub(crate) unsafe fn arm_sites(
    sites: &[Site],
    address: impl Fn(usize) -> usize,
    before_tls: impl Fn(usize, &[u8]) -> Vec<u8>,
    mut place: impl FnMut(&Site, usize) -> Result<(), String>,
    mut undo: impl FnMut(&Site, usize, &[u8]) -> Result<(), String>,
) -> ArmOutcome {
    let matched: Vec<bool> = sites
        .iter()
        .map(|site| {
            let location = address(site.rva);
            let alive = unsafe { slice::from_raw_parts(location as *const u8, site.expect.len()) };
            alive == site.expect
                || (site.place == Place::Check && before_tls(location, alive) == site.expect)
        })
        .collect();
    let mut positioned = vec![false; sites.len()];
    if let Some(i) = matched.iter().position(|this_matched| !this_matched) {
        let reason = format!("{}_bytes_differ", sites[i].name);
        return ArmOutcome {
            matched,
            placed: positioned,
            ok: false,
            partly_patched: false,
            reason,
            code: "bytes_differ",
        };
    }
    let mut stored: Vec<Vec<u8>> = Vec::with_capacity(sites.len());
    for (index, site) in sites.iter().enumerate() {
        let location = address(site.rva);
        if let Err(error) = place(site, location) {
            let mut put_back = 0;
            for this_index in (0..index).rev() {
                if undo(
                    &sites[this_index],
                    address(sites[this_index].rva),
                    &stored[this_index],
                )
                .is_ok()
                {
                    positioned[this_index] = false;
                    put_back += 1;
                }
            }
            let reason = format!(
                "{}_not_placed({error})_put_back_{put_back}_of_{index}",
                site.name
            );
            let partly_patched = put_back < index;
            return ArmOutcome {
                matched,
                placed: positioned,
                ok: false,
                partly_patched,
                reason,
                code: "not_placed",
            };
        }
        stored.push(
            unsafe { slice::from_raw_parts(location as *const u8, site.expect.len()) }.to_vec(),
        );
        positioned[index] = true;
    }
    ArmOutcome {
        matched,
        placed: positioned,
        ok: true,
        partly_patched: false,
        reason: "armed".to_owned(),
        code: "ok",
    }
}

pub(crate) fn refusal(
    base: usize,
    settings_hooked: bool,
    reset_hooked: bool,
) -> Option<&'static str> {
    if base == 0 {
        Some("no_image_base")
    } else if !settings_hooked {
        Some("settings_hook_missing")
    } else if !reset_hooked {
        Some("reset_hook_missing")
    } else {
        None
    }
}

pub(crate) unsafe fn arm_title(
    base: usize,
    settings_hooked: bool,
    reset_hooked: bool,
    sites: &[Site],
    address: impl Fn(usize) -> usize,
    before_tls: impl Fn(usize, &[u8]) -> Vec<u8>,
    place: impl FnMut(&Site, usize) -> Result<(), String>,
    undo: impl FnMut(&Site, usize, &[u8]) -> Result<(), String>,
) -> ArmOutcome {
    match refusal(base, settings_hooked, reset_hooked) {
        Some(reason) => ArmOutcome::refused(reason),
        None => unsafe { arm_sites(sites, address, before_tls, place, undo) },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProbeClock {
    start_frame: u32,
    started: bool,
    every: u32,
    calls: u32,
    lines: u32,
    left: Option<u32>,
}

impl ProbeClock {
    pub(crate) const fn new(start_frame: u32) -> Self {
        ProbeClock {
            start_frame,
            started: false,
            every: 1,
            calls: 0,
            lines: 0,
            left: Some(PROBE_FRAMES),
        }
    }

    pub(crate) const fn sparse(start_frame: u32) -> Self {
        ProbeClock {
            start_frame,
            started: false,
            every: SPARSE_EVERY,
            calls: 0,
            lines: 0,
            left: None,
        }
    }

    pub(crate) fn for_mode(chosen_mode: ProbeMode, start_frame: u32) -> Option<Self> {
        match chosen_mode {
            ProbeMode::Off => None,
            ProbeMode::Dense => Some(Self::new(start_frame)),
            ProbeMode::Sparse => Some(Self::sparse(start_frame)),
        }
    }

    pub(crate) fn tick(&mut self, frame: u32) -> Option<u32> {
        if self.done() {
            return None;
        }
        if !self.started {
            if frame == self.start_frame {
                return None;
            }
            self.started = true;
        }
        let due = self.calls % self.every == 0;
        self.calls = self.calls.wrapping_add(1);
        if !due {
            return None;
        }
        self.lines = self.lines.wrapping_add(1);
        if let Some(left) = self.left.as_mut() {
            *left -= 1;
        }
        Some(self.lines)
    }

    pub(crate) fn done(&self) -> bool {
        self.left == Some(0)
    }
}

pub(crate) fn probe_with<'a>(
    probing: &AtomicBool,
    lock: impl FnOnce() -> MutexGuard<'a, Option<ProbeClock>>,
    sample: impl FnOnce() -> ProbeRow,
) -> Option<(u32, ProbeRow)> {
    if !probing.load(Relaxed) {
        return None;
    }
    let mut lock_guard = lock();
    let Some(clock) = lock_guard.as_mut() else {
        probing.store(false, Relaxed);
        return None;
    };
    let table_row = sample();
    let tick_result = clock.tick(table_row.frame);
    if clock.done() {
        probing.store(false, Relaxed);
    }
    tick_result.map(|item| (item, table_row))
}

pub(crate) fn trace_stub(
    base: usize,
    input_image_offset: i32,
    one_image_offset: i32,
    flag: usize,
) -> Vec<u8> {
    let mut code = vec![0x48, 0xb9];
    code.extend((base as u64).to_le_bytes());
    code.extend([0xc5, 0xfa, 0x10, 0x81]);
    code.extend(input_image_offset.to_le_bytes());
    code.extend([0xc5, 0xf8, 0x2e, 0x81]);
    code.extend(one_image_offset.to_le_bytes());
    code.extend([0x0f, 0x93, 0xc0, 0x48, 0xb9]);
    code.extend((flag as u64).to_le_bytes());
    code.extend([0x8a, 0x09, 0xf6, 0xd1, 0x20, 0xc8, 0xc3]);
    code
}

pub(crate) fn cut_stub(cut: usize, requested: usize) -> Vec<u8> {
    let mut code = vec![0x50, 0x48, 0xb8];
    code.extend((requested as u64).to_le_bytes());
    code.extend([0x80, 0x38, 0x00, 0x75, 0x0f, 0x48, 0xb8]);
    code.extend((cut as u64).to_le_bytes());
    code.extend([0x80, 0x38, 0x00, 0x58, 0xc3, 0x58, 0x48, 0x85, 0xe4, 0xc3]);
    code
}

pub(crate) fn relay(destination: usize) -> Vec<u8> {
    let mut code = vec![0xff, 0x25, 0x00, 0x00, 0x00, 0x00];
    code.extend((destination as u64).to_le_bytes());
    code
}

pub(crate) struct FrameState {
    asked: AtomicU8,
    screen_space_off: AtomicU8,
    predicting: AtomicBool,
    predicted: AtomicU32,
    hook_frames: AtomicU32,
    raw_tokens: AtomicU32,
    token_frame: AtomicU32,
    title_upscale: AtomicU32,
    frame_misses: AtomicU32,
    full_true: AtomicU32,
    epoch: AtomicU64,
}

impl FrameState {
    pub(crate) const fn new() -> Self {
        FrameState {
            asked: AtomicU8::new(0),
            screen_space_off: AtomicU8::new(0),
            predicting: AtomicBool::new(false),
            predicted: AtomicU32::new(0),
            hook_frames: AtomicU32::new(0),
            raw_tokens: AtomicU32::new(0),
            token_frame: AtomicU32::new(0),
            title_upscale: AtomicU32::new(0),
            frame_misses: AtomicU32::new(0),
            full_true: AtomicU32::new(0),
            epoch: AtomicU64::new(0),
        }
    }

    fn check_prediction(&self, published: u32) {
        if !self.predicting.swap(true, Relaxed) {
            return;
        }
        let predicted = self.predicted.load(Relaxed);
        if published != predicted {
            let n = self.frame_misses.fetch_add(1, Relaxed) + 1;
            if n <= 8 {
                tracing::info!(
                    "VELO_RR_RAW_FRAME miss n={n} predicted={predicted:#x} published={published:#x}"
                );
            }
        }
    }
}

static ARMED_MODE: AtomicU8 = AtomicU8::new(0);
static BASE: AtomicUsize = AtomicUsize::new(0);
static FRAME: FrameState = FrameState::new();
static MASK_SOURCE: AtomicUsize = AtomicUsize::new(0);
static SPATIAL_PAGE: AtomicUsize = AtomicUsize::new(0);
static CODE_PAGES: AtomicU32 = AtomicU32::new(0);
static PROBE: Mutex<Option<ProbeClock>> = Mutex::new(None);
static PROBING: AtomicBool = AtomicBool::new(false);
static APPLIES: AtomicU32 = AtomicU32::new(0);
static TELEMETRY: AtomicBool = AtomicBool::new(false);
static PICKED: AtomicU32 = AtomicU32::new(0);
static PICK_SAID: AtomicBool = AtomicBool::new(false);

const FIDELITYFX_PICK: u32 = 7;

const MODES: [TitleMode; 4] = [
    TitleMode::Off,
    TitleMode::Beer,
    TitleMode::Hooks,
    TitleMode::Full,
];

fn armed_mode() -> TitleMode {
    MODES[usize::from(ARMED_MODE.load(Relaxed)) % MODES.len()]
}

/// Whether the title's reflection state was put into a raw mode at boot.
pub fn armed() -> bool {
    armed_mode() != TitleMode::Off
}

/// Notes the title's upscaler pick as it was answered; on an armed boot every probe row carries it, and
/// the first pick other than FidelityFX is logged and disarms the host's raw chain for the rest of the boot.
pub fn route_picked(answered: u32) -> bool {
    route_picked_with(answered, hand_to_host);
    armed_mode() != TitleMode::Beer || answered == FIDELITYFX_PICK
}

pub(crate) fn route_picked_with(answered: u32, summary: impl FnOnce(ArmReport)) {
    if !armed() {
        return;
    }
    PICKED.store(answered, Relaxed);
    if answered != FIDELITYFX_PICK && !PICK_SAID.swap(true, Relaxed) {
        let mode = armed_mode();
        tracing::warn!("{}", route_line(mode, answered));
        summary(ArmOutcome::refused("route_not_fidelityfx").report(mode, &[]));
    }
}

pub(crate) fn route_line(chosen_mode: TitleMode, answered: u32) -> String {
    format!(
        "VELO_RR_RAW_ROUTE mode={} pick={answered} reason=not_fidelityfx",
        chosen_mode.name()
    )
}

pub(crate) fn asked() -> bool {
    asked_in(armed_mode(), FRAME.asked.load(Relaxed) != 0)
}

pub(crate) fn asked_in(chosen_mode: TitleMode, frame_asked: bool) -> bool {
    chosen_mode == TitleMode::Beer || frame_asked
}

pub(crate) fn token_for(mode: TitleMode, armed: bool) -> bool {
    armed && matches!(mode, TitleMode::Beer | TitleMode::Hooks)
}

pub(crate) fn next_frame(published: u32, wide: bool) -> u32 {
    published.wrapping_add(1) & if wide { 0xffff } else { 0x3f }
}

fn title_wide_mask() -> bool {
    match MASK_SOURCE.load(Relaxed) {
        0 => false,
        location => {
            let getter: extern "C" fn() -> u8 = unsafe { mem::transmute(location) };
            getter() != 0
        }
    }
}

#[cfg(not(test))]
fn title_token(title_frame: u32) -> (bool, u64) {
    velo_gpu::rrraw::issue_token(title_frame);
    velo_gpu::rrraw::state::decision()
}

#[cfg(test)]
use tests::scripted_token as title_token;

unsafe extern "C" fn on_reflection_frame(_regs: *mut Regs) {
    let hooks = token_for(armed_mode(), armed());
    unsafe {
        frame_with(
            &FRAME,
            &SPATIAL,
            BASE.load(Relaxed),
            hooks,
            title_wide_mask,
            title_token,
        )
    };
}

pub(crate) unsafe fn frame_with(
    current_state: &FrameState,
    cells: &SpatialCells,
    base: usize,
    hooks: bool,
    wide: impl FnOnce() -> bool,
    ask: impl FnOnce(u32) -> (bool, u64),
) {
    let published = unsafe { ((base + REFL_FRAME) as *const u32).read_volatile() };
    current_state.check_prediction(published);
    let frame = next_frame(published, wide());
    current_state.predicted.store(frame, Relaxed);
    let (answer, epoch) = ask(frame);
    current_state.epoch.store(epoch, Relaxed);
    let requested = answer && hooks;
    if answer && !hooks && current_state.full_true.fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            "VELO_RR_RAW_FRAME full_true frame={frame:#x}: a full boot stays stood down on a raw answer"
        );
    }
    unsafe { rtultra::title_decision(cells, base, &current_state.asked, requested) };
    current_state
        .screen_space_off
        .store(u8::from(requested), Release);
    current_state.hook_frames.fetch_add(1, Relaxed);
    current_state
        .raw_tokens
        .fetch_add(u32::from(requested), Relaxed);
    current_state.token_frame.store(frame, Relaxed);
    if unsafe { ((base + SR_UPSCALE) as *const u8).read_volatile() } != 0 {
        current_state.title_upscale.fetch_add(1, Relaxed);
    }
}

fn code_page(code: &[u8]) -> Result<usize, String> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if code.len() > 0x1000 {
        return Err(format!("code_is_{}_bytes", code.len()));
    }
    unsafe {
        let page = VirtualAlloc(
            ptr::null(),
            0x1000,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READWRITE,
        );
        if page.is_null() {
            return Err("no_code_page".to_owned());
        }
        CODE_PAGES.fetch_add(1, Relaxed);
        ptr::copy_nonoverlapping(code.as_ptr(), page.cast::<u8>(), code.len());
        let mut was = 0;
        if VirtualProtect(page, 0x1000, PAGE_EXECUTE_READ, &mut was) == 0 {
            release_page(page as usize);
            return Err("code_page_not_executable".to_owned());
        }
        FlushInstructionCache(GetCurrentProcess(), page, code.len());
        Ok(page as usize)
    }
}

fn release_page(page: usize) {
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
    if page != 0 && unsafe { VirtualFree(page as *mut _, 0, MEM_RELEASE) } != 0 {
        CODE_PAGES.fetch_sub(1, Relaxed);
    }
}

unsafe fn stub_at(site: &Site, location: usize, stub: &[u8]) -> Result<(), String> {
    if stub.len() > STUB_ROOM {
        return Err(format!("{}_is_{}_bytes", site.name, stub.len()));
    }
    unsafe { velo_loader::call_stub(location, site.expect, stub) }
        .map_err(|error| error.to_string())
}

fn place_site(base: usize, site: &Site, location: usize) -> Result<(), String> {
    let requested = FRAME.asked.as_ptr() as usize;
    unsafe {
        match site.place {
            Place::Check => Ok(()),
            Place::Write(write) => {
                velo_loader::patch(location, site.expect, write).map_err(|error| error.to_string())
            }
            Place::FrameHook => {
                callhook::redirect_call(location, base + FRAME_HOOK_TARGET, on_reflection_frame)
                    .map_err(|error| error.to_string())
            }
            Place::TraceStub => stub_at(
                site,
                location,
                &trace_stub(
                    base,
                    TRACE_INPUT,
                    TRACE_ONE,
                    FRAME.screen_space_off.as_ptr() as usize,
                ),
            ),
            Place::CutStub => stub_at(site, location, &cut_stub(base + REFL_CUT, requested)),
            Place::SpatialStub => {
                let page = code_page(&rtultra::spatial_stub(base, &SPATIAL, requested))?;
                let positioned = stub_at(site, location, &relay(page));
                match positioned {
                    Ok(()) => SPATIAL_PAGE.store(page, Relaxed),
                    Err(_) => release_page(page),
                }
                positioned
            }
        }
    }
}

fn undo_site(site: &Site, location: usize, positioned: &[u8]) -> Result<(), String> {
    if site.place == Place::Check {
        return Ok(());
    }
    unsafe { velo_loader::patch(location, positioned, site.expect) }
        .map_err(|error| error.to_string())?;
    if site.place == Place::SpatialStub {
        release_page(SPATIAL_PAGE.swap(0, Relaxed));
    }
    Ok(())
}

const HELD: &str = "grid,upscale_off,reflection_quality_ultra";

pub(crate) fn arm_line(chosen_mode: TitleMode, sites: &[Site], outcome: &ArmOutcome) -> String {
    format!(
        "VELO_RR_RAW_TITLE mode={} ok={} sites={} hooks={} stubs={} held={} reason={}",
        chosen_mode.name(),
        u8::from(outcome.ok),
        bits(outcome.report(chosen_mode, sites).sites, 7),
        bits(outcome.hooks_mask(sites), 2),
        bits(outcome.stubs_mask(sites), 2),
        if outcome.ok { HELD } else { "none" },
        outcome.reason
    )
}

fn log_arm(mode: TitleMode, sites: &[Site], outcome: &ArmOutcome) {
    tracing::info!("{}", arm_line(mode, sites, outcome));
}

/// Puts the title in the mode `VELO_RR_RAW_TITLE` asks for, before title threads start; an error
/// means a failed placement could not be undone and the title must not be started.
pub fn arm_at_boot(base: usize, reset_hooked: bool) -> Result<(), String> {
    arm_asked(
        base,
        asked_at_boot(),
        reset_hooked,
        || startup_backend(settings::boot_upscaler()),
        hand_to_host,
    )
}

fn asked_at_boot() -> Asked {
    Asked {
        title: title_mode(),
        requested: velo_gpu::rrraw::requested(),
        probe: probe_mode(),
    }
}

fn hand_to_host(summary: ArmReport) {
    velo_gpu::rrraw::arm(summary);
}

fn note_telemetry(requested: bool, probe: ProbeMode) {
    if settings_wanted(requested, probe) {
        TELEMETRY.store(true, Relaxed);
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Asked {
    pub(crate) title: TitleMode,
    pub(crate) requested: bool,
    pub(crate) probe: ProbeMode,
}

pub(crate) fn arm_asked(
    base: usize,
    asked: Asked,
    reset_hooked: bool,
    backend: impl FnOnce() -> Result<(), &'static str>,
    summary: impl FnOnce(ArmReport),
) -> Result<(), String> {
    let Asked {
        title,
        requested,
        probe,
    } = asked;
    if base != 0 && probe != ProbeMode::Off {
        BASE.store(base, Relaxed);
        let start_frame = unsafe { ((base + REFL_FRAME) as *const u32).read_volatile() };
        if let Some(clock) = ProbeClock::for_mode(probe, start_frame) {
            *PROBE.lock().unwrap_or_else(|error| error.into_inner()) = Some(clock);
            PROBING.store(true, Relaxed);
        }
    }
    note_telemetry(requested, probe);
    if !requested {
        refuse(title, requested, "rr_raw_unset", summary);
        return Ok(());
    }
    let backend = backend();
    let boot = Boot {
        title,
        requested,
        backend,
        settings_hooked: settings::applied(),
        reset_hooked,
    };
    arm_for(base, boot, summary)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Boot {
    pub(crate) title: TitleMode,
    pub(crate) requested: bool,
    pub(crate) backend: Result<(), &'static str>,
    pub(crate) settings_hooked: bool,
    pub(crate) reset_hooked: bool,
}

pub(crate) fn arm_for(
    base: usize,
    boot: Boot,
    summary: impl FnOnce(ArmReport),
) -> Result<(), String> {
    let chosen_mode = match boot_mode(boot.title, boot.requested, boot.backend) {
        Ok(chosen_mode) => chosen_mode,
        Err(reason) => {
            refuse(boot.title, boot.requested, reason, summary);
            return Ok(());
        }
    };
    let (armed, result) = arm_mode(base, chosen_mode, boot.settings_hooked, boot.reset_hooked);
    summary(armed);
    result
}

fn arm_mode(
    base: usize,
    chosen_mode: TitleMode,
    settings_hooked: bool,
    reset_hooked: bool,
) -> (ArmReport, Result<(), String>) {
    BASE.store(base, Relaxed);
    let sites = plan(chosen_mode);
    let outcome = unsafe {
        arm_title(
            base,
            settings_hooked,
            !hooked_mode(chosen_mode) || reset_hooked,
            &sites,
            |image_offset| base + image_offset,
            velo_loader::title_code_before_tls,
            |s, location| place_site(base, s, location),
            undo_site,
        )
    };
    if outcome.ok {
        if hooked_mode(chosen_mode) {
            MASK_SOURCE.store(base + FRAME_MASK_GETTER, Relaxed);
            unsafe { rtultra::title_switches_armed(&SPATIAL, base) };
        }
        let code = MODES
            .iter()
            .position(|&this_mode| this_mode == chosen_mode)
            .unwrap_or(0);
        ARMED_MODE.store(code as u8, Relaxed);
    }
    log_arm(chosen_mode, &sites, &outcome);
    (outcome.report(chosen_mode, &sites), outcome.startup_error())
}

pub(crate) fn raw_asked(title: TitleMode, requested: bool) -> bool {
    requested || title != TitleMode::Off
}

fn refuse(
    title: TitleMode,
    requested: bool,
    reason: &'static str,
    summary: impl FnOnce(ArmReport),
) {
    if !raw_asked(title, requested) {
        return;
    }
    let chosen_mode = asked_mode(title);
    let outcome = ArmOutcome::refused(reason);
    log_arm(chosen_mode, &[], &outcome);
    if requested {
        summary(outcome.report(chosen_mode, &[]));
    }
}

/// Logs why the title mode asked for by `VELO_RR_RAW_TITLE` was not tried on this boot.
pub fn refuse_at_boot(reason: &'static str) {
    refuse_asked(asked_at_boot(), reason, hand_to_host);
}

fn refuse_asked(asked: Asked, reason: &'static str, summary: impl FnOnce(ArmReport)) {
    let Asked {
        title,
        requested,
        probe,
    } = asked;
    note_telemetry(requested, probe);
    refuse(
        title,
        requested,
        if requested { reason } else { "rr_raw_unset" },
        summary,
    );
}

pub(crate) fn hooked_mode(mode: TitleMode) -> bool {
    matches!(mode, TitleMode::Hooks | TitleMode::Full)
}

pub(crate) unsafe fn on_reset(base: usize) {
    if hooked_mode(armed_mode()) {
        for item in &BEER_SITES[3..6] {
            unsafe { ptr::write_bytes((base + item.rva) as *mut u8, 0, FULL_GRID.len()) };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProbeRow {
    pub(crate) frame: u32,
    pub(crate) published: u32,
    pub(crate) history_valid: u8,
    pub(crate) cut: u8,
    pub(crate) upscale: u8,
    pub(crate) spatial: i32,
    pub(crate) denoise: u8,
    pub(crate) gi_tier: i32,
    pub(crate) grid: Option<[u32; 3]>,
    pub(crate) hook_frames: u32,
    pub(crate) raw_tokens: u32,
    pub(crate) token_frame: u32,
    pub(crate) title_upscale: u32,
    pub(crate) title_spatial: u32,
    pub(crate) asked: u8,
    pub(crate) frame_misses: u32,
    pub(crate) route: u32,
    pub(crate) full_true: u32,
    pub(crate) epoch: u64,
}

pub(crate) fn grid_row(gi_tier: i32) -> Option<usize> {
    usize::try_from(gi_tier)
        .ok()
        .filter(|&item| item <= 3)
        .map(|item| QUALITY_ROW_0 + item * QUALITY_ROW_STRIDE + ROW_GRID)
}

unsafe fn probe_row(base: usize) -> ProbeRow {
    unsafe {
        let callback = |image_offset: usize| ((base + image_offset) as *const u8).read_volatile();
        let this_callback =
            |image_offset: usize| ((base + image_offset) as *const u32).read_volatile();
        let gi_tier = this_callback(GI_TIER) as i32;
        ProbeRow {
            frame: this_callback(REFL_FRAME),
            published: this_callback(REFL_FRAME_PUBLISHED),
            history_valid: callback(REFL_HISTORY_VALID),
            cut: callback(REFL_CUT),
            upscale: callback(SR_UPSCALE),
            spatial: this_callback(SR_SPATIAL) as i32,
            denoise: callback(SR_DENOISE),
            gi_tier,
            grid: grid_row(gi_tier).map(|item| {
                [
                    this_callback(item),
                    this_callback(item + 4),
                    this_callback(item + 8),
                ]
            }),
            hook_frames: FRAME.hook_frames.load(Relaxed),
            raw_tokens: FRAME.raw_tokens.load(Relaxed),
            token_frame: FRAME.token_frame.load(Relaxed),
            title_upscale: FRAME.title_upscale.load(Relaxed),
            title_spatial: SPATIAL.resets.load(Relaxed),
            asked: FRAME.asked.load(Relaxed),
            frame_misses: FRAME.frame_misses.load(Relaxed),
            route: PICKED.load(Relaxed),
            full_true: FRAME.full_true.load(Relaxed),
            epoch: FRAME.epoch.load(Relaxed),
        }
    }
}

pub(crate) fn probe_line(number: u32, table_row: &ProbeRow) -> String {
    let grid = table_row.grid.map_or_else(
        || "none".to_owned(),
        |this_grid| format!("{},{},{}", this_grid[0], this_grid[1], this_grid[2]),
    );
    format!(
        "VELO_RR_RAW_PROBE n={number} frame={:#x} published={:#x} history_valid={} cut={} sr_upscale={} sr_spatial={} sr_denoise={} gi_tier={} grid={grid} hook_frames={} raw_tokens={} token_frame={:#x} title_upscale={} title_spatial={} asked={} frame_misses={} route={} full_true={} epoch={}",
        table_row.frame,
        table_row.published,
        table_row.history_valid,
        table_row.cut,
        table_row.upscale,
        table_row.spatial,
        table_row.denoise,
        table_row.gi_tier,
        table_row.hook_frames,
        table_row.raw_tokens,
        table_row.token_frame,
        table_row.title_upscale,
        table_row.title_spatial,
        table_row.asked,
        table_row.frame_misses,
        table_row.route,
        table_row.full_true,
        table_row.epoch
    )
}

/// Logs one probe line per title frame, from the title's per-frame callback only, for the first
/// frames after the title's reflections start.
pub fn probe() {
    let sampled = probe_with(
        &PROBING,
        || PROBE.lock().unwrap_or_else(|error| error.into_inner()),
        || unsafe { probe_row(BASE.load(Relaxed)) },
    );
    if let Some((n, row)) = sampled {
        tracing::info!("{}", probe_line(n, &row));
    }
}

/// Logs that the probe samples nothing on this boot, when the title's per-frame callback is not placed.
pub fn probe_unavailable(reason: &str) {
    if probe_mode() != ProbeMode::Off {
        tracing::info!("VELO_RR_RAW_PROBE unavailable reason={reason}");
    }
}

pub(crate) fn quality_name(value: Option<f64>) -> String {
    match value {
        None => "none".to_owned(),
        Some(this_value) if this_value == 0.0 => "low".to_owned(),
        Some(this_value) if this_value == 1.0 => "medium".to_owned(),
        Some(this_value) if this_value == 2.0 => "high".to_owned(),
        Some(this_value) if this_value == 3.0 => "ultra".to_owned(),
        Some(this_value) => format!("{this_value}"),
    }
}

pub(crate) fn settings_line(
    apply: u32,
    reflection: Option<f64>,
    gi: Option<f64>,
    gi_tier_word: Option<i32>,
) -> String {
    let data_word = gi_tier_word.map_or_else(|| "none".to_owned(), |w| w.to_string());
    format!(
        "VELO_RR_RAW_SETTINGS apply={apply} reflection_quality={} global_illumination_quality={} gi_tier_word={data_word}",
        quality_name(reflection),
        quality_name(gi)
    )
}

pub(crate) fn settings_wanted(requested: bool, probe: ProbeMode) -> bool {
    requested || probe != ProbeMode::Off
}

pub(crate) fn settings_applied(reflection: Option<f64>, gi: Option<f64>) {
    if !TELEMETRY.load(Relaxed) {
        return;
    }
    let apply = APPLIES.fetch_add(1, Relaxed) + 1;
    let base = BASE.load(Relaxed);
    let word = (base != 0).then(|| unsafe { ((base + GI_TIER) as *const i32).read_volatile() });
    tracing::info!("{}", settings_line(apply, reflection, gi, word));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtultra::SPATIAL;
    use std::fmt;
    use std::mem;
    use std::ptr;
    use std::slice;
    use std::sync::Arc;
    use velo_gpu::rrraw::ArmReport;

    const BEER_TABLE: [(usize, &[u8], &[u8]); 7] = [
        (
            0x15e_b674,
            &[0x0f, 0x97, 0x05, 0xdd, 0x28, 0x56, 0x05],
            &[0xc6, 0x05, 0xdd, 0x28, 0x56, 0x05, 0x00],
        ),
        (
            0x1ee_d726,
            &[0x8b, 0x8d, 0x38, 0x01, 0x00, 0x00],
            &[0x31, 0xc9, 0x0f, 0x1f, 0x40, 0x00],
        ),
        (
            0x22_af09,
            &[0x0f, 0x84, 0x03, 0x01, 0x00, 0x00],
            &[0x66, 0x0f, 0x1f, 0x44, 0x00, 0x00],
        ),
        (0x6b4_d780, &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0], &[0; 12]),
        (0x6b4_d880, &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0], &[0; 12]),
        (0x6b4_d980, &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0], &[0; 12]),
        (0x359_2879, &[0x0f, 0x93, 0xc0], &[0xb0, 0x00, 0x90]),
    ];

    const MARK: u8 = 0xee;

    struct Image {
        bytes: Vec<u8>,
        slots: Vec<(usize, usize)>,
    }

    impl Image {
        fn stock(sites: &[Site]) -> Self {
            let mut raw_bytes = Vec::new();
            let mut slots = Vec::new();
            for site in sites {
                slots.push((site.rva, raw_bytes.len()));
                raw_bytes.extend_from_slice(site.expect);
                raw_bytes.extend_from_slice(&[0xcc; 4]);
            }
            Image {
                bytes: raw_bytes,
                slots,
            }
        }

        fn offset(&self, image_offset: usize) -> usize {
            self.slots
                .iter()
                .find(|(r, _)| *r == image_offset)
                .map(|(_, o)| *o)
                .expect("a site")
        }

        fn arm(&mut self, sites: &[Site], fail: Option<&str>) -> (ArmOutcome, usize) {
            self.arm_title(1, true, true, sites, fail, None)
        }

        fn arm_title(
            &mut self,
            base: usize,
            settings_hooked: bool,
            reset_hooked: bool,
            sites: &[Site],
            fail: Option<&str>,
            fail_undo: Option<&str>,
        ) -> (ArmOutcome, usize) {
            let begin = self.bytes.as_mut_ptr() as usize;
            let slots = self.slots.clone();
            let address = |image_offset: usize| {
                begin
                    + slots
                        .iter()
                        .find(|(r, _)| *r == image_offset)
                        .map(|(_, o)| *o)
                        .expect("a site")
            };
            let mut writes = 0;
            let mut modified = 0;
            let outcome = unsafe {
                arm_title(
                    base,
                    settings_hooked,
                    reset_hooked,
                    sites,
                    &address,
                    |_, alive| alive.to_vec(),
                    |s, location| {
                        if fail == Some(s.name) {
                            return Err("refused".to_owned());
                        }
                        let here = slice::from_raw_parts_mut(location as *mut u8, s.expect.len());
                        match s.place {
                            Place::Check => {}
                            Place::Write(write) => here.copy_from_slice(write),
                            Place::FrameHook
                            | Place::TraceStub
                            | Place::CutStub
                            | Place::SpatialStub => here.fill(MARK),
                        }
                        writes += 1;
                        Ok(())
                    },
                    |s, location, _placed: &[u8]| {
                        if fail_undo == Some(s.name) {
                            return Err("refused".to_owned());
                        }
                        let here = slice::from_raw_parts_mut(location as *mut u8, s.expect.len());
                        here.copy_from_slice(s.expect);
                        modified += 1;
                        Ok(())
                    },
                )
            };
            (outcome, writes + modified)
        }
    }

    fn write_of(site: &Site) -> &'static [u8] {
        match site.place {
            Place::Write(write) => write,
            another => panic!("{} is {another:?}", site.name),
        }
    }

    fn rip_target(site: &Site, finish: usize) -> usize {
        let disp = i32::from_le_bytes(site.expect[finish - 4..finish].try_into().unwrap());
        (site.rva + finish).wrapping_add_signed(disp as isize)
    }

    #[test]
    fn the_frame_publish_guard_ends_on_the_store_the_trace_stub_reads() {
        let n = FRAME_PUBLISH.expect.len();
        assert_eq!(&FRAME_PUBLISH.expect[n - 12..n - 10], &[0x89, 0x15]);
        assert_eq!(rip_target(&FRAME_PUBLISH, n - 6), REFL_FRAME);
        assert_eq!(&FRAME_PUBLISH.expect[n - 6..n - 4], &[0x89, 0x15]);
        assert_eq!(rip_target(&FRAME_PUBLISH, n), REFL_FRAME_PUBLISHED);
    }

    #[test]
    fn the_frame_mask_guard_holds_every_branch_of_the_getter() {
        let e = FRAME_MASK.expect;
        assert_eq!(e[0], 0xe9);
        let mut targets = vec![rip_target(&FRAME_MASK, 5) - FRAME_MASK.rva];
        for at in [0x2f, 0x45, 0x61, 0x6a, 0x91, 0xa1] {
            assert!(matches!(e[at], 0x74 | 0x75 | 0xeb), "{at:#x}");
            targets.push((at + 2).wrapping_add_signed(e[at + 1] as i8 as isize));
        }
        assert_eq!(e[0x8b], 0xc3);
        assert_eq!(e.len(), 0xa3);
        for target in targets {
            assert!(target < e.len(), "{target:#x}");
        }
    }

    #[test]
    fn the_site_table_is_beers_byte_for_byte() {
        assert_eq!(BEER_SITES.len(), BEER_TABLE.len());
        for (index, (this_beer_site, (image_offset, expect, write))) in
            BEER_SITES.iter().zip(BEER_TABLE).enumerate()
        {
            assert_eq!(
                (
                    this_beer_site.rva,
                    this_beer_site.expect,
                    write_of(this_beer_site)
                ),
                (image_offset, expect, write),
                "{}",
                this_beer_site.name
            );
            assert_eq!(
                this_beer_site.expect.len(),
                write.len(),
                "{}",
                this_beer_site.name
            );
            assert_eq!(
                usize::from(this_beer_site.beer_site),
                index + 1,
                "{}",
                this_beer_site.name
            );
        }
        let beer: Vec<Site> = plan(TitleMode::Beer)
            .into_iter()
            .filter(|item| item.beer_site > 0)
            .collect();
        assert_eq!(beer, BEER_SITES.to_vec());
    }

    #[test]
    fn a_stock_image_is_armed_at_every_site() {
        let sites = plan(TitleMode::Beer);
        let mut picture = Image::stock(&sites);
        let (outcome, writes) = picture.arm(&sites, None);
        assert!(outcome.ok, "{}", outcome.reason);
        assert_eq!(outcome.reason, "armed");
        assert_eq!(bits(outcome.sites_mask(&sites), 7), "1111111");
        assert_eq!(outcome.hooks_mask(&sites), 0);
        assert_eq!(writes, sites.len());
        for site in &sites {
            let location = picture.offset(site.rva);
            let current_time = &picture.bytes[location..location + site.expect.len()];
            assert_eq!(
                current_time,
                if site.place == Place::Check {
                    site.expect
                } else {
                    write_of(site)
                },
                "{}",
                site.name
            );
        }
    }

    #[test]
    fn one_flipped_byte_at_any_site_writes_nothing() {
        for chosen_mode in [TitleMode::Beer, TitleMode::Hooks, TitleMode::Full] {
            let sites = plan(chosen_mode);
            for (index, site) in sites.iter().enumerate() {
                let mut picture = Image::stock(&sites);
                let location = picture.offset(site.rva) + site.expect.len() - 1;
                picture.bytes[location] ^= 0x01;
                let earlier = picture.bytes.clone();
                let (outcome, touched) = picture.arm(&sites, None);
                assert!(!outcome.ok, "{chosen_mode:?} {}", site.name);
                assert_eq!(touched, 0, "{chosen_mode:?} {}", site.name);
                assert_eq!(picture.bytes, earlier, "{chosen_mode:?} {}", site.name);
                assert_eq!(
                    outcome
                        .matched
                        .iter()
                        .filter(|this_matched| !**this_matched)
                        .count(),
                    1,
                    "{chosen_mode:?} {}",
                    site.name
                );
                assert!(!outcome.matched[index], "{chosen_mode:?} {}", site.name);
                assert_eq!(outcome.reason, format!("{}_bytes_differ", site.name));
                assert_eq!(outcome.hooks_mask(&sites), 0);
            }
        }
    }

    #[test]
    fn a_failed_placement_puts_back_every_site_already_placed() {
        for chosen_mode in [TitleMode::Beer, TitleMode::Hooks, TitleMode::Full] {
            let sites = plan(chosen_mode);
            for (index, site) in sites.iter().enumerate() {
                let mut picture = Image::stock(&sites);
                let earlier = picture.bytes.clone();
                let (outcome, touched) = picture.arm(&sites, Some(site.name));
                assert!(!outcome.ok, "{chosen_mode:?} {}", site.name);
                assert_eq!(touched, 2 * index, "{chosen_mode:?} {}", site.name);
                assert_eq!(picture.bytes, earlier, "{chosen_mode:?} {}", site.name);
                assert!(
                    outcome.placed.iter().all(|this_placed| !this_placed),
                    "{chosen_mode:?} {}",
                    site.name
                );
                assert_eq!(outcome.hooks_mask(&sites), 0);
                assert!(
                    outcome
                        .reason
                        .ends_with(&format!("_put_back_{index}_of_{index}")),
                    "{}",
                    outcome.reason
                );
                assert_eq!(
                    outcome.startup_error(),
                    Ok(()),
                    "{chosen_mode:?} {}",
                    site.name
                );
            }
        }
    }

    #[test]
    fn a_failed_placement_whose_undo_also_fails_is_a_startup_error() {
        for chosen_mode in [TitleMode::Beer, TitleMode::Hooks, TitleMode::Full] {
            let sites = plan(chosen_mode);
            let stuck_at = sites
                .iter()
                .position(|site| site.place != Place::Check)
                .expect("a placed site");
            let failing_at = sites.len() - 1;
            let (stuck, failing) = (&sites[stuck_at], &sites[failing_at]);
            let mut picture = Image::stock(&sites);
            let (outcome, _) =
                picture.arm_title(1, true, true, &sites, Some(failing.name), Some(stuck.name));
            assert!(!outcome.ok, "{chosen_mode:?}");
            assert!(outcome.partly_patched, "{chosen_mode:?}");
            let expected: Vec<bool> = (0..sites.len()).map(|index| index == stuck_at).collect();
            assert_eq!(outcome.placed, expected, "{chosen_mode:?}");
            assert!(
                outcome
                    .reason
                    .starts_with(&format!("{}_not_placed(refused)", failing.name)),
                "{}",
                outcome.reason
            );
            let tail = format!("_put_back_{}_of_{failing_at}", failing_at - 1);
            assert!(outcome.reason.ends_with(&tail), "{}", outcome.reason);
            let location = picture.offset(stuck.rva);
            assert_ne!(
                &picture.bytes[location..location + stuck.expect.len()],
                stuck.expect,
                "{chosen_mode:?}"
            );
            let error = outcome
                .startup_error()
                .expect_err("a partly patched title must not start");
            assert!(error.contains(&outcome.reason), "{error}");
        }
    }

    #[test]
    fn nothing_is_placed_without_the_settings_hook_the_reset_hook_or_an_image_base() {
        for chosen_mode in [TitleMode::Beer, TitleMode::Hooks, TitleMode::Full] {
            let sites = plan(chosen_mode);
            for (base, settings_hooked, reset_hooked, reason) in [
                (1, false, true, "settings_hook_missing"),
                (1, true, false, "reset_hook_missing"),
                (0, true, true, "no_image_base"),
            ] {
                let mut picture = Image::stock(&sites);
                let earlier = picture.bytes.clone();
                let (outcome, touched) =
                    picture.arm_title(base, settings_hooked, reset_hooked, &sites, None, None);
                assert_eq!(outcome, ArmOutcome::refused(reason), "{chosen_mode:?}");
                assert_eq!(
                    (outcome.sites_mask(&sites), outcome.hooks_mask(&sites)),
                    (0, 0),
                    "{chosen_mode:?}"
                );
                assert_eq!(outcome.stubs_mask(&sites), 0, "{chosen_mode:?}");
                assert_eq!(touched, 0, "{chosen_mode:?} {reason}");
                assert_eq!(picture.bytes, earlier, "{chosen_mode:?} {reason}");
                assert_eq!(outcome.startup_error(), Ok(()), "{chosen_mode:?} {reason}");
            }
        }
        assert_eq!(refusal(1, true, true), None);
    }

    #[test]
    fn the_probe_starts_on_the_first_frame_after_boot() {
        let mut clock = ProbeClock::new(0x10);
        assert_eq!(clock.tick(0x10), None);
        assert_eq!(clock.tick(0x10), None);
        assert_eq!(clock.tick(0x11), Some(1));
        assert_eq!(clock.tick(0x12), Some(2));
    }

    #[test]
    fn a_stalled_counter_is_logged_on_every_call() {
        let mut clock = ProbeClock::new(5);
        assert_eq!(clock.tick(6), Some(1));
        assert_eq!(clock.tick(6), Some(2));
        assert_eq!(clock.tick(6), Some(3));
        assert_eq!(clock.tick(7), Some(4));
    }

    #[test]
    fn the_probe_starts_when_the_counter_wraps() {
        for (begin, following) in [(0x3f, 0), (0xffff, 0), (u32::MAX, 0)] {
            let mut clock = ProbeClock::new(begin);
            assert_eq!(clock.tick(begin), None);
            assert_eq!(clock.tick(following), Some(1), "{begin:#x}");
            assert_eq!(clock.tick(begin), Some(2), "{begin:#x}");
        }
    }

    fn no_lock<'a>() -> MutexGuard<'a, Option<ProbeClock>> {
        panic!("the probe took its lock")
    }

    fn row_at(frame: u32) -> ProbeRow {
        ProbeRow {
            frame,
            published: 0,
            history_valid: 0,
            cut: 0,
            upscale: 0,
            spatial: 0,
            denoise: 0,
            gi_tier: 0,
            grid: None,
            hook_frames: 0,
            raw_tokens: 0,
            token_frame: 0,
            title_upscale: 0,
            title_spatial: 0,
            asked: 0,
            frame_misses: 0,
            route: 0,
            full_true: 0,
            epoch: 0,
        }
    }

    #[test]
    fn an_unset_boot_neither_locks_nor_samples() {
        let probing = AtomicBool::new(false);
        let sampled = probe_with(&probing, no_lock, || panic!("the probe read the title"));
        assert_eq!(sampled, None);
        assert!(!PROBING.load(Relaxed));
    }

    #[test]
    fn the_probe_stops_locking_and_sampling_after_its_last_line() {
        let probing = AtomicBool::new(true);
        let clock = Mutex::new(Some(ProbeClock::new(0)));
        let mut frames = 0;
        for index in 1..=PROBE_FRAMES {
            assert!(probing.load(Relaxed), "{index}");
            let sampled = probe_with(&probing, || clock.lock().unwrap(), || row_at(index));
            assert_eq!(
                sampled.map(|(n, table_row)| (n, table_row.frame)),
                Some((index, index))
            );
            frames += 1;
        }
        assert_eq!(frames, PROBE_FRAMES);
        assert!(!probing.load(Relaxed));
        assert_eq!(
            probe_with(&probing, no_lock, || panic!("the probe read the title")),
            None
        );
    }

    #[test]
    fn the_probe_takes_any_counter_sequence() {
        let mut clock = ProbeClock::new(0x3e);
        let frames = [0x3f, 0x40, 0xea, 0xeb, 0x00, 0x01, 0x3f, 0x00, 0x00];
        for (index, frame) in frames.into_iter().enumerate() {
            assert_eq!(clock.tick(frame), Some(index as u32 + 1), "{frame:#x}");
        }
    }

    #[test]
    fn the_sparse_probe_logs_one_row_every_256_frames_and_never_stops() {
        let mut clock = ProbeClock::sparse(7);
        assert_eq!(clock.tick(7), None);
        let table_rows: Vec<(u32, u32)> = (0..2000u32)
            .filter_map(|index| clock.tick(8 + index).map(|item| (index, item)))
            .collect();
        assert_eq!(
            table_rows,
            (0..8)
                .map(|index| (index * 256, index + 1))
                .collect::<Vec<_>>()
        );
        assert!(!clock.done());
    }

    #[test]
    fn the_probe_switch_is_off_unless_1_or_sparse_is_asked() {
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("off"),
            Some("2"),
            Some("dense?"),
        ] {
            assert_eq!(parse_probe_mode(off), ProbeMode::Off, "{off:?}");
            assert_eq!(ProbeClock::for_mode(parse_probe_mode(off), 0), None);
        }
        assert_eq!(parse_probe_mode(Some("1")), ProbeMode::Dense);
        assert_eq!(parse_probe_mode(Some(" Sparse ")), ProbeMode::Sparse);
        assert_eq!(
            ProbeClock::for_mode(ProbeMode::Dense, 3),
            Some(ProbeClock::new(3))
        );
        assert_eq!(
            ProbeClock::for_mode(ProbeMode::Sparse, 3),
            Some(ProbeClock::sparse(3))
        );
    }

    #[test]
    fn the_settings_line_names_both_qualities_and_the_title_word() {
        assert_eq!(
            settings_line(2, Some(3.0), Some(2.0), Some(1)),
            "VELO_RR_RAW_SETTINGS apply=2 reflection_quality=ultra global_illumination_quality=high gi_tier_word=1"
        );
        assert_eq!(
            settings_line(1, None, Some(0.5), None),
            "VELO_RR_RAW_SETTINGS apply=1 reflection_quality=none global_illumination_quality=0.5 gi_tier_word=none"
        );
    }

    #[test]
    fn the_probe_stops_after_its_frames() {
        let mut clock = ProbeClock::new(0);
        for index in 1..=PROBE_FRAMES {
            assert_eq!(clock.tick(index), Some(index));
        }
        assert_eq!(clock.tick(PROBE_FRAMES + 1), None);
        assert_eq!(clock.tick(0), None);
    }

    #[test]
    fn the_hooked_modes_check_all_seven_sites_and_write_the_upscale_store_grid_hooks_and_stubs() {
        for chosen_mode in [TitleMode::Hooks, TitleMode::Full] {
            let sites = plan(chosen_mode);
            let mut picture = Image::stock(&sites);
            let (outcome, _) = picture.arm(&sites, None);
            assert!(outcome.ok, "{}", outcome.reason);
            assert_eq!(bits(outcome.sites_mask(&sites), 7), "1111111");
            assert_eq!(bits(outcome.hooks_mask(&sites), 2), "11");
            assert_eq!(bits(outcome.stubs_mask(&sites), 2), "11");
            for site in &sites {
                let location = picture.offset(site.rva);
                let current_time = &picture.bytes[location..location + site.expect.len()];
                match site.place {
                    Place::Check => assert_eq!(current_time, site.expect, "{}", site.name),
                    Place::Write(write) => assert_eq!(current_time, write, "{}", site.name),
                    _ => assert!(
                        current_time
                            .iter()
                            .all(|&this_current_time| this_current_time == MARK),
                        "{}",
                        site.name
                    ),
                }
            }
            let order: Vec<Place> = sites
                .iter()
                .map(|site| site.place)
                .filter(|item| *item != Place::Check)
                .collect();
            assert_eq!(
                order,
                [
                    BEER_SITES[0].place,
                    Place::SpatialStub,
                    Place::CutStub,
                    Place::FrameHook,
                    Place::TraceStub,
                    Place::Write(FULL_GRID),
                    Place::Write(FULL_GRID),
                    Place::Write(FULL_GRID)
                ]
            );
            let checked: Vec<u8> = sites
                .iter()
                .filter(|site| site.place == Place::Check && !ROUTE_SITES.contains(site))
                .map(|site| site.beer_site)
                .collect();
            assert_eq!(checked, [2, 3, 7, 0, 0]);
        }
    }

    #[test]
    fn an_unarmed_boot_places_nothing() {
        let _serial = title_guard::serial();
        let sites = plan(TitleMode::Off);
        assert!(sites.is_empty());
        let mut picture = Image::stock(&BEER_SITES);
        let earlier = picture.bytes.clone();
        let (outcome, touched) = picture.arm(&sites, None);
        assert_eq!(
            (
                touched,
                outcome.hooks_mask(&sites),
                outcome.sites_mask(&sites)
            ),
            (0, 0, 0)
        );
        assert_eq!(picture.bytes, earlier);
        assert!(!armed());
        for chosen_mode in [
            TitleMode::Off,
            TitleMode::Beer,
            TitleMode::Hooks,
            TitleMode::Full,
        ] {
            assert!(!token_for(chosen_mode, false), "{chosen_mode:?}");
        }
    }

    #[test]
    fn the_mode_is_off_unless_beer_hooks_or_full_is_asked() {
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("off"),
            Some("hook"),
            Some("1"),
            Some("arm"),
        ] {
            assert_eq!(parse_title_mode(off), TitleMode::Off, "{off:?}");
        }
        assert_eq!(parse_title_mode(Some(" Beer ")), TitleMode::Beer);
        assert_eq!(parse_title_mode(Some("HOOKS")), TitleMode::Hooks);
        assert_eq!(parse_title_mode(Some("full")), TitleMode::Full);
    }

    #[test]
    fn the_stub_reads_what_the_title_region_reads() {
        let this_expect = TRACE_STUB.expect;
        let target = |location: usize, following: usize| {
            let disp = i32::from_le_bytes([
                this_expect[location],
                this_expect[location + 1],
                this_expect[location + 2],
                this_expect[location + 3],
            ]);
            (TRACE_STUB.rva + following) as i64 + i64::from(disp)
        };
        assert_eq!(this_expect.len(), 19);
        assert_eq!(&this_expect[..4], [0xc5, 0xfa, 0x10, 0x05]);
        assert_eq!(target(4, 8), i64::from(TRACE_INPUT));
        assert_eq!(&this_expect[8..12], [0xc5, 0xf8, 0x2e, 0x05]);
        assert_eq!(target(12, 16), i64::from(TRACE_ONE));
        assert_eq!(&this_expect[16..], BEER_SITES[6].expect);
        assert_eq!(TRACE_STUB.rva + 16, BEER_SITES[6].rva);
    }

    #[test]
    fn the_stub_encodes_the_two_loads_setae_and_the_conditional_clear() {
        let base = 0x1122_3344_5566_7788usize;
        let flag = 0x99aa_bbcc_ddee_ff00usize;
        let stub = trace_stub(base, TRACE_INPUT, TRACE_ONE, flag);
        let mut expected = vec![0x48, 0xb9];
        expected.extend(0x1122_3344_5566_7788u64.to_le_bytes());
        expected.extend([0xc5, 0xfa, 0x10, 0x81, 0xbc, 0xb8, 0xb4, 0x0a]);
        expected.extend([0xc5, 0xf8, 0x2e, 0x81, 0xd8, 0x6e, 0xfc, 0x05]);
        expected.extend([0x0f, 0x93, 0xc0, 0x48, 0xb9]);
        expected.extend(0x99aa_bbcc_ddee_ff00u64.to_le_bytes());
        expected.extend([0x8a, 0x09, 0xf6, 0xd1, 0x20, 0xc8, 0xc3]);
        assert_eq!(stub, expected);
        assert_eq!(stub.len(), 46);
        assert!(stub.len() <= STUB_ROOM);
    }

    #[test]
    fn the_stub_runs_and_clears_the_screen_space_pick_only_when_the_flag_is_set() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let mut floats = [0.0f32, 1.0];
        let flag = AtomicU8::new(0);
        let input = floats.as_mut_ptr() as usize;
        let base = input - 64;
        let floats_at = |amount: f32| unsafe { (input as *mut f32).write_volatile(amount) };
        let code = trace_stub(base, 64, 68, flag.as_ptr() as usize);
        unsafe {
            let page = VirtualAlloc(
                ptr::null(),
                4096,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_EXECUTE_READWRITE,
            );
            assert!(!page.is_null());
            ptr::copy_nonoverlapping(code.as_ptr(), page.cast::<u8>(), code.len());
            let run: extern "C" fn() -> u8 = mem::transmute(page);
            for (value, set, expected) in [
                (1.5f32, 0u8, 1u8),
                (1.0, 0, 1),
                (0.5, 0, 0),
                (f32::NAN, 0, 0),
                (1.5, 1, 0),
                (1.0, 1, 0),
                (0.5, 1, 0),
            ] {
                floats_at(value);
                flag.store(set, Relaxed);
                assert_eq!(run(), expected, "{value} {set}");
            }
            VirtualFree(page, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn the_grid_row_follows_the_gi_tier() {
        assert_eq!(grid_row(0), Some(0x06B4_D780));
        assert_eq!(grid_row(1), Some(0x06B4_D880));
        assert_eq!(grid_row(2), Some(0x06B4_D980));
        assert_eq!(grid_row(3), Some(0x06B4_DA80));
        assert_eq!(grid_row(-1), None);
        assert_eq!(grid_row(4), None);
        for (index, s) in BEER_SITES[3..6].iter().enumerate() {
            assert_eq!(grid_row(index as i32), Some(s.rva));
        }
    }

    #[test]
    fn the_probe_line_names_every_field() {
        let table_row = ProbeRow {
            frame: 0x21,
            published: 0x20,
            history_valid: 0,
            cut: 1,
            upscale: 0,
            spatial: 0,
            denoise: 1,
            gi_tier: 2,
            grid: Some([0, 0, 0]),
            hook_frames: 9,
            raw_tokens: 8,
            token_frame: 0x20,
            title_upscale: 1,
            title_spatial: 2,
            asked: 1,
            frame_misses: 3,
            route: 6,
            full_true: 4,
            epoch: 5,
        };
        assert_eq!(
            probe_line(7, &table_row),
            "VELO_RR_RAW_PROBE n=7 frame=0x21 published=0x20 history_valid=0 cut=1 sr_upscale=0 sr_spatial=0 sr_denoise=1 gi_tier=2 grid=0,0,0 hook_frames=9 raw_tokens=8 token_frame=0x20 title_upscale=1 title_spatial=2 asked=1 frame_misses=3 route=6 full_true=4 epoch=5"
        );
        assert!(
            probe_line(
                1,
                &ProbeRow {
                    grid: None,
                    ..table_row
                }
            )
            .contains("grid=none hook_frames")
        );
    }

    struct Code(usize);

    impl Code {
        fn new(stub: &[u8], record: impl FnOnce(usize) -> Vec<u8>) -> Self {
            use windows_sys::Win32::System::Memory::{
                MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
            };
            unsafe {
                let page = VirtualAlloc(
                    ptr::null(),
                    0x1000,
                    MEM_RESERVE | MEM_COMMIT,
                    PAGE_EXECUTE_READWRITE,
                ) as usize;
                assert_ne!(page, 0);
                let location = page + 0x800;
                let record = record(location);
                ptr::copy_nonoverlapping(stub.as_ptr(), location as *mut u8, stub.len());
                ptr::copy_nonoverlapping(record.as_ptr(), page as *mut u8, record.len());
                Code(page)
            }
        }

        fn byte(&self) -> u8 {
            let run: extern "C" fn() -> u8 = unsafe { mem::transmute(self.0) };
            run()
        }

        fn reset(&self, ecx: u32, zero_flag: bool) -> (u32, bool) {
            let run: extern "C" fn(u32, u32) -> u64 = unsafe { mem::transmute(self.0) };
            let output = run(ecx, u32::from(!zero_flag));
            ((output >> 8) as u32, output & 1 != 0)
        }
    }

    impl Drop for Code {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
        }
    }

    const LIVE_LEN: usize = 0x0AB5_0000;
    const CUT_SKIPPED: usize = 0x0022_B012;

    static TOKEN: AtomicU8 = AtomicU8::new(0);
    static EPOCH: AtomicU64 = AtomicU64::new(0);
    static ASKED_FOR: Mutex<Vec<u32>> = Mutex::new(Vec::new());

    pub(super) fn scripted_token(title_frame: u32) -> (bool, u64) {
        ASKED_FOR
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(title_frame);
        (TOKEN.load(Relaxed) != 0, EPOCH.load(Relaxed))
    }

    fn answer(raw_value: bool) {
        if TOKEN.swap(u8::from(raw_value), Relaxed) != u8::from(raw_value) {
            EPOCH.fetch_add(1, Relaxed);
        }
    }

    fn asked_for() -> Vec<u32> {
        ASKED_FOR
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn call_entry(target: usize) -> Vec<u8> {
        let mut code = vec![0x48, 0x83, 0xec, 0x20, 0x49, 0xbb];
        code.extend((target as u64).to_le_bytes());
        code.extend([0x41, 0xff, 0xd3, 0x48, 0x83, 0xc4, 0x20, 0xc3]);
        code
    }

    fn ecx_and_zero_flag_entry(target: usize) -> Vec<u8> {
        let mut code = vec![0x48, 0x83, 0xec, 0x20, 0x85, 0xd2, 0x49, 0xbb];
        code.extend((target as u64).to_le_bytes());
        code.extend([
            0x41, 0xff, 0xd3, 0x0f, 0x94, 0xc0, 0x0f, 0xb6, 0xc0, 0x89, 0xc9, 0x48, 0xc1, 0xe1,
            0x08,
        ]);
        code.extend([0x48, 0x09, 0xc8, 0x48, 0x83, 0xc4, 0x20, 0xc3]);
        code
    }

    fn clear_globals() {
        ARMED_MODE.store(0, Relaxed);
        BASE.store(0, Relaxed);
        MASK_SOURCE.store(0, Relaxed);
        release_page(SPATIAL_PAGE.swap(0, Relaxed));
        FRAME.asked.store(0, Relaxed);
        FRAME.screen_space_off.store(0, Relaxed);
        FRAME.predicting.store(false, Relaxed);
        for total in [
            &FRAME.predicted,
            &FRAME.hook_frames,
            &FRAME.raw_tokens,
            &FRAME.token_frame,
            &FRAME.title_upscale,
            &FRAME.frame_misses,
            &FRAME.full_true,
        ] {
            total.store(0, Relaxed);
        }
        FRAME.epoch.store(0, Relaxed);
        SPATIAL.fresh.store(0, Relaxed);
        SPATIAL.resets.store(0, Relaxed);
        TELEMETRY.store(false, Relaxed);
        PICKED.store(0, Relaxed);
        PICK_SAID.store(false, Relaxed);
        TOKEN.store(0, Relaxed);
        EPOCH.store(0, Relaxed);
        ASKED_FOR
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
    }

    struct Live {
        base: usize,
        _serial: MutexGuard<'static, ()>,
    }

    impl Live {
        fn armed(chosen_mode: TitleMode, spatial: u32) -> Self {
            let alive = Self::stock(chosen_mode, spatial);
            let (summary, result) = arm_mode(alive.base, chosen_mode, true, true);
            assert_eq!(result, Ok(()));
            assert!(summary.complete(), "{summary:?}");
            assert_eq!(armed_mode(), chosen_mode);
            alive.wide(false);
            alive
        }

        fn stock(chosen_mode: TitleMode, spatial: u32) -> Self {
            use windows_sys::Win32::System::Memory::{
                MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
            };
            let serial = title_guard::serial();
            clear_globals();
            let base = unsafe {
                VirtualAlloc(
                    ptr::null(),
                    LIVE_LEN,
                    MEM_RESERVE | MEM_COMMIT,
                    PAGE_EXECUTE_READWRITE,
                )
            } as usize;
            assert_ne!(base, 0);
            let alive = Live {
                base,
                _serial: serial,
            };
            for item in plan(chosen_mode) {
                alive.put(item.rva, item.expect);
            }
            alive.put(FRAME_HOOK_TARGET, &[0xc3]);
            alive.put(FRAME_HOOK.rva + FRAME_HOOK.expect.len(), &[0x90; 4]);
            alive.put(
                BEER_SITES[2].rva + BEER_SITES[2].expect.len(),
                &[0xb0, 0x01, 0xc3],
            );
            alive.put(CUT_SKIPPED, &[0xb0, 0x00, 0xc3]);
            alive.put(SPATIAL_STUB.rva + SPATIAL_STUB.expect.len(), &[0xc3]);
            alive.put(TRACE_STUB.rva + TRACE_STUB.expect.len(), &[0xc3]);
            alive.put(BEER_SITES[0].rva + BEER_SITES[0].expect.len(), &[0xc3]);
            alive.put(TRACE_ONE as usize, &1.0f32.to_le_bytes());
            alive.put(SR_UPSCALE, &[1]);
            alive.put(SR_SPATIAL, &spatial.to_le_bytes());
            alive
        }

        fn put(&self, image_offset: usize, raw_bytes: &[u8]) {
            unsafe {
                ptr::copy_nonoverlapping(
                    raw_bytes.as_ptr(),
                    (self.base + image_offset) as *mut u8,
                    raw_bytes.len(),
                )
            };
        }

        fn word(&self, image_offset: usize) -> u32 {
            unsafe { ((self.base + image_offset) as *const u32).read_volatile() }
        }

        fn byte(&self, image_offset: usize) -> u8 {
            unsafe { ((self.base + image_offset) as *const u8).read_volatile() }
        }

        fn wide(&self, wide: bool) {
            self.put(FRAME_MASK_GETTER + 0x10, &[0xb0, u8::from(wide), 0xc3]);
        }

        fn run(&self, image_offset: usize) -> u8 {
            Code::new(&[], |_| call_entry(self.base + image_offset)).byte()
        }

        fn frame(&self) -> u8 {
            self.run(FRAME_HOOK.rva)
        }

        fn pick(&self, value: f32) -> u8 {
            self.put(TRACE_INPUT as usize, &value.to_le_bytes());
            self.run(TRACE_STUB.rva)
        }

        fn reset(&self, ecx: u32, zero_flag: bool) -> (u32, bool) {
            Code::new(&[], |_| {
                ecx_and_zero_flag_entry(self.base + SPATIAL_STUB.rva)
            })
            .reset(ecx, zero_flag)
        }
    }

    impl Drop for Live {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
            clear_globals();
            unsafe { VirtualFree(self.base as *mut _, 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn a_stood_down_callback_leaves_every_field_at_its_unarmed_value() {
        let alive = Live::armed(TitleMode::Hooks, 4);
        for byte in [0u8, 1] {
            alive.put(REFL_CUT, &[byte]);
            assert_eq!(alive.frame(), byte, "cut {byte}");
        }
        assert_eq!(alive.word(SR_SPATIAL), 4);
        alive.put(SR_SPATIAL, &7u32.to_le_bytes());
        alive.frame();
        assert_eq!(alive.word(SR_SPATIAL), 7);
        for (value, stock) in [(1.5f32, 1u8), (0.5, 0)] {
            assert_eq!(alive.pick(value), stock, "{value}");
        }
        for (ecx, zero_flag) in [(9u32, false), (11, true)] {
            assert_eq!(alive.reset(ecx, zero_flag), (ecx, zero_flag), "{ecx}");
            assert_eq!(alive.word(SR_SPATIAL), ecx);
        }
        assert_eq!(
            (
                FRAME.asked.load(Relaxed),
                FRAME.screen_space_off.load(Relaxed)
            ),
            (0, 0)
        );
        assert_eq!(
            (
                FRAME.hook_frames.load(Relaxed),
                FRAME.raw_tokens.load(Relaxed)
            ),
            (3, 0)
        );
    }

    #[test]
    fn an_asked_callback_writes_every_raw_field() {
        let alive = Live::armed(TitleMode::Hooks, 4);
        answer(true);
        for byte in [0u8, 1] {
            alive.put(REFL_CUT, &[byte]);
            assert_eq!(alive.frame(), 1, "cut {byte}");
        }
        assert_eq!(alive.word(SR_SPATIAL), 0);
        assert_eq!(
            (
                FRAME.asked.load(Relaxed),
                FRAME.screen_space_off.load(Relaxed)
            ),
            (1, 1)
        );
        for value in [1.5f32, 0.5] {
            assert_eq!(alive.pick(value), 0, "{value}");
        }
        for (ecx, zero_flag) in [(9u32, false), (11, true)] {
            alive.put(SR_SPATIAL, &5u32.to_le_bytes());
            assert_eq!(alive.reset(ecx, zero_flag), (0, true), "{ecx}");
            assert_eq!(alive.word(SR_SPATIAL), 0);
        }
        assert_eq!(
            (
                FRAME.hook_frames.load(Relaxed),
                FRAME.raw_tokens.load(Relaxed)
            ),
            (2, 2)
        );
    }

    #[test]
    fn a_full_boot_asks_once_per_callback_and_stays_stood_down_on_a_raw_answer() {
        let alive = Live::armed(TitleMode::Full, 4);
        answer(true);
        for byte in [0u8, 1] {
            alive.put(REFL_CUT, &[byte]);
            assert_eq!(alive.frame(), byte, "cut {byte}");
        }
        assert_eq!(alive.word(SR_SPATIAL), 4);
        assert_eq!(asked_for().len(), 2);
        assert_eq!(
            (FRAME.asked.load(Relaxed), FRAME.raw_tokens.load(Relaxed)),
            (0, 0)
        );
    }

    #[test]
    fn a_full_callback_answered_true_leaves_every_field_stood_down_and_counts_one() {
        let alive = Live::armed(TitleMode::Full, 4);
        answer(true);
        alive.put(REFL_CUT, &[0]);
        assert_eq!(alive.frame(), 0);
        assert_eq!(alive.word(SR_SPATIAL), 4);
        assert_eq!(alive.pick(1.5), 1);
        assert_eq!(alive.reset(9, false), (9, false));
        assert_eq!(
            (
                FRAME.full_true.load(Relaxed),
                FRAME.raw_tokens.load(Relaxed),
                asked_for().len()
            ),
            (1, 0, 1)
        );
        answer(false);
        alive.frame();
        assert_eq!(unsafe { probe_row(alive.base) }.full_true, 1);
    }

    #[test]
    fn each_probe_row_carries_the_epoch_the_host_returned_even_when_the_answer_repeats() {
        let alive = Live::armed(TitleMode::Hooks, 4);
        for (raw_value, epoch) in [(true, 1u64), (true, 4), (false, 9), (false, 9), (true, 10)] {
            TOKEN.store(u8::from(raw_value), Relaxed);
            EPOCH.store(epoch, Relaxed);
            alive.frame();
            let table_row = unsafe { probe_row(alive.base) };
            assert_eq!(
                (table_row.epoch, table_row.asked),
                (epoch, u8::from(raw_value)),
                "{raw_value} {epoch}"
            );
        }
        assert_eq!(FRAME.full_true.load(Relaxed), 0);
    }

    #[test]
    fn each_callback_asks_once_for_the_frame_the_title_will_publish() {
        let alive = Live::armed(TitleMode::Hooks, 0);
        for (published, wide) in [
            (0x3eu32, false),
            (0x3f, false),
            (0x00, true),
            (0x01, true),
            (0xfffe, true),
            (0xffff, true),
        ] {
            alive.put(REFL_FRAME, &published.to_le_bytes());
            alive.wide(wide);
            let earlier = asked_for().len();
            alive.frame();
            assert_eq!(asked_for().len(), earlier + 1, "{published:#x}");
        }
        assert_eq!(asked_for(), [0x3f, 0x00, 0x01, 0x02, 0xffff, 0x0000]);
        assert_eq!(FRAME.frame_misses.load(Relaxed), 1);
        assert_eq!(
            (
                FRAME.hook_frames.load(Relaxed),
                FRAME.token_frame.load(Relaxed)
            ),
            (6, 0)
        );
        assert_eq!(next_frame(0x3f, false), 0);
        assert_eq!(next_frame(0x3f, true), 0x40);
        assert_eq!(next_frame(0xffff, true), 0);
    }

    #[test]
    fn a_raw_then_stock_answer_puts_every_field_back_and_lets_the_tune_land() {
        let alive = Live::armed(TitleMode::Hooks, 4);
        let base = alive.base;
        let tune = || unsafe { crate::rtultra::live_tune::tune(base) };
        tune();
        assert_eq!(alive.word(SR_SPATIAL), 2);
        alive.put(REFL_CUT, &[0]);
        answer(true);
        assert_eq!(alive.frame(), 1);
        assert_eq!(alive.word(SR_SPATIAL), 0);
        tune();
        assert_eq!(alive.word(SR_SPATIAL), 0);
        answer(false);
        assert_eq!(alive.frame(), 0);
        assert_eq!((alive.word(SR_SPATIAL), FRAME.asked.load(Relaxed)), (4, 0));
        tune();
        assert_eq!(alive.word(SR_SPATIAL), 2);
        assert_eq!(SPATIAL.lock.load(Relaxed), 0);
    }

    #[test]
    fn a_tune_restored_while_asked_leaves_every_reflection_field_at_stock_once_the_title_stands_down()
     {
        use crate::rtultra::live_tune;
        let alive = Live::armed(TitleMode::Hooks, 4);
        let base = alive.base;
        live_tune::seed_reflection(base);
        let stock_fields = live_tune::reflection(base);
        let stock = unsafe { live_tune::stock(base) };
        unsafe { live_tune::tune(base) };
        assert_ne!(live_tune::reflection(base), stock_fields);
        assert_eq!(alive.word(SR_SPATIAL), 2);
        alive.put(REFL_CUT, &[0]);
        answer(true);
        assert_eq!(alive.frame(), 1);
        unsafe { live_tune::restore(base, &stock) };
        assert_eq!(alive.word(SR_SPATIAL), 0);
        answer(false);
        assert_eq!(alive.frame(), 0);
        alive.frame();
        assert_eq!(
            (live_tune::reflection(base), alive.word(SR_SPATIAL)),
            (stock_fields, 4)
        );
    }

    #[test]
    fn a_callback_flip_waits_while_a_tune_holds_the_spatial_lock() {
        let alive = Live::armed(TitleMode::Hooks, 4);
        let cells = &SPATIAL;
        answer(true);
        let claimed = cells.taken.load(Relaxed);
        cells.lock.store(1, Relaxed);
        let (retained, cut) = std::thread::scope(|s| {
            let callback = s.spawn(|| alive.frame());
            while cells.taken.load(Relaxed) == claimed {
                std::hint::spin_loop();
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            let retained = (FRAME.asked.load(Relaxed), alive.word(SR_SPATIAL));
            cells.lock.store(0, Release);
            (retained, callback.join().expect("the callback thread"))
        });
        assert_eq!(retained, (0, 4));
        assert_eq!(
            (cut, FRAME.asked.load(Relaxed), alive.word(SR_SPATIAL)),
            (1, 1, 0)
        );
    }

    #[test]
    fn a_reset_between_two_callbacks_cannot_resurrect_a_stale_value() {
        let alive = Live::armed(TitleMode::Hooks, 4);
        answer(true);
        alive.frame();
        assert_eq!(alive.word(SR_SPATIAL), 0);
        assert_eq!(alive.reset(9, false), (0, true));
        assert_eq!(alive.word(SR_SPATIAL), 0);
        answer(false);
        alive.frame();
        assert_eq!(alive.word(SR_SPATIAL), 9);
        let cells = &SPATIAL;
        assert_eq!(
            (cells.resets.load(Relaxed), cells.lock.load(Relaxed)),
            (1, 0)
        );
    }

    #[test]
    fn the_upscale_switch_keeps_the_titles_value_until_the_patched_loader_store_runs() {
        let alive = Live::armed(TitleMode::Hooks, 4);
        assert_eq!(alive.byte(SR_UPSCALE), 1);
        answer(true);
        alive.frame();
        answer(false);
        alive.frame();
        unsafe { on_reset(alive.base) };
        assert_eq!(alive.byte(SR_UPSCALE), 1);
        alive.run(BEER_SITES[0].rva);
        assert_eq!(alive.byte(SR_UPSCALE), 0);
        assert_eq!(FRAME.title_upscale.load(Relaxed), 2);
    }

    #[test]
    fn the_arm_line_names_the_three_values_an_armed_boot_holds() {
        let sites = plan(TitleMode::Hooks);
        let armed = ArmOutcome {
            matched: vec![true; sites.len()],
            placed: vec![true; sites.len()],
            ok: true,
            partly_patched: false,
            reason: "armed".to_owned(),
            code: "ok",
        };
        assert_eq!(
            arm_line(TitleMode::Hooks, &sites, &armed),
            "VELO_RR_RAW_TITLE mode=hooks ok=1 sites=1111111 hooks=11 stubs=11 held=grid,upscale_off,reflection_quality_ultra reason=armed"
        );
        let rejected = arm_line(
            TitleMode::Hooks,
            &[],
            &ArmOutcome::refused("reset_hook_missing"),
        );
        assert!(
            rejected.ends_with(" held=none reason=reset_hook_missing"),
            "{rejected}"
        );
    }

    #[test]
    fn a_rollback_puts_every_site_back_to_its_saved_bytes_and_frees_the_reset_stub_page() {
        let _serial = title_guard::serial();
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const LEN: usize = 0x0880_0000;
        let sites = plan(TitleMode::Hooks);
        let latest = sites[sites.len() - 1].name;
        let current_time = |location: usize, length: usize| {
            unsafe { slice::from_raw_parts(location as *const u8, length) }.to_vec()
        };
        unsafe {
            let base =
                VirtualAlloc(ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) as usize;
            assert_ne!(base, 0);
            for site in &sites {
                ptr::copy_nonoverlapping(
                    site.expect.as_ptr(),
                    (base + site.rva) as *mut u8,
                    site.expect.len(),
                );
            }
            let stored: Vec<Vec<u8>> = sites
                .iter()
                .map(|site| current_time(base + site.rva, site.expect.len()))
                .collect();
            let pages = CODE_PAGES.load(Relaxed);
            let mut page = 0;
            let mut alive = 0;
            let mut modified = 0;
            let outcome = arm_sites(
                &sites,
                |image_offset| base + image_offset,
                |_, alive| alive.to_vec(),
                |s, location| {
                    if s.name == latest {
                        return Err("refused".to_owned());
                    }
                    place_site(base, s, location)?;
                    if s.place == Place::SpatialStub {
                        page = SPATIAL_PAGE.load(Relaxed);
                        alive = CODE_PAGES.load(Relaxed);
                    }
                    modified += usize::from(current_time(location, s.expect.len()) != s.expect);
                    Ok(())
                },
                undo_site,
            );
            assert!(!outcome.ok);
            assert!(!outcome.partly_patched, "{}", outcome.reason);
            let undone = sites.len() - 1;
            assert!(
                outcome
                    .reason
                    .ends_with(&format!("_put_back_{undone}_of_{undone}")),
                "{}",
                outcome.reason
            );
            assert_eq!(modified, 7);
            for (site, stored) in sites.iter().zip(&stored) {
                assert_eq!(
                    &current_time(base + site.rva, site.expect.len()),
                    stored,
                    "{}",
                    site.name
                );
            }
            assert_ne!(page, 0);
            assert_eq!(SPATIAL_PAGE.load(Relaxed), 0);
            assert_eq!((alive, CODE_PAGES.load(Relaxed)), (pages + 1, pages));
            VirtualFree(base as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn a_beer_boot_is_asked_on_every_frame_and_a_hooked_boot_only_when_its_frame_asks() {
        for chosen_mode in [TitleMode::Off, TitleMode::Hooks, TitleMode::Full] {
            assert!(!asked_in(chosen_mode, false), "{chosen_mode:?}");
            assert!(asked_in(chosen_mode, true), "{chosen_mode:?}");
        }
        assert!(asked_in(TitleMode::Beer, false));
    }

    #[test]
    fn undo_puts_back_only_the_bytes_it_placed() {
        let beer_site = BEER_SITES[0];
        let positioned = write_of(&beer_site);
        let mut raw_bytes = positioned.to_vec();
        raw_bytes[0] ^= 0x01;
        let theirs = raw_bytes.clone();
        assert!(undo_site(&beer_site, raw_bytes.as_mut_ptr() as usize, positioned).is_err());
        assert_eq!(raw_bytes, theirs);
        raw_bytes[0] ^= 0x01;
        assert_eq!(
            undo_site(&beer_site, raw_bytes.as_mut_ptr() as usize, positioned),
            Ok(())
        );
        assert_eq!(raw_bytes, beer_site.expect);
    }

    #[test]
    fn an_unset_boot_touches_no_title_memory() {
        let _serial = title_guard::serial();
        clear_globals();
        assert_eq!(
            (title_mode(), probe_mode()),
            (TitleMode::Off, ProbeMode::Off)
        );
        let mock = title_guard::Guarded::new(0x0880_0000);
        mock.guard(0, 0x0880_0000);
        TELEMETRY.store(true, Relaxed);
        assert_eq!(arm_at_boot(mock.base, true), Ok(()));
        refuse_at_boot("not_retail_build");
        assert!(
            TELEMETRY.load(Relaxed),
            "an unset boot wrote the telemetry switch"
        );
        TELEMETRY.store(false, Relaxed);
        assert_eq!(arm_at_boot(mock.base, true), Ok(()));
        refuse_at_boot("not_retail_build");
        probe_unavailable("no_frame_hook");
        unsafe { on_reset(mock.base) };
        probe();
        settings_applied(Some(3.0), Some(2.0));
        assert_eq!(mock.hits(), 0);
        assert!(!armed());
        assert_eq!(BASE.load(Relaxed), 0);
        assert!(!PROBING.load(Relaxed));
        let _ = unsafe { ((mock.base + REFL_FRAME) as *const u32).read_volatile() };
        assert_eq!(mock.hits(), 1);
    }

    fn boot(title: TitleMode, requested: bool, rr_boot: bool) -> Boot {
        let backend = if rr_boot {
            Ok(())
        } else {
            Err("boot_upscaler_not_rr")
        };
        Boot {
            title,
            requested,
            backend,
            settings_hooked: true,
            reset_hooked: true,
        }
    }

    fn asked_at(title: TitleMode, requested: bool, probe: ProbeMode) -> Asked {
        Asked {
            title,
            requested,
            probe,
        }
    }

    #[test]
    fn an_rr_boot_upscaler_the_backend_cannot_answer_places_nothing_and_says_rr_not_there() {
        let _serial = title_guard::serial();
        clear_globals();
        assert_ne!(
            velo_gpu::dlss::effective_upscaler(),
            velo_gpu::dlss::DLSS_RR
        );
        let mock = title_guard::Guarded::new(0x0880_0000);
        mock.guard(0, 0x0880_0000);
        let applies = APPLIES.load(Relaxed);
        let mut reports = Vec::new();
        for title in [TitleMode::Off, TitleMode::Hooks, TitleMode::Beer] {
            let requested = asked_at(title, true, ProbeMode::Off);
            let rr = || startup_backend(Some(velo_gpu::dlss::DLSS_RR));
            assert_eq!(
                arm_asked(mock.base, requested, true, rr, |r| reports.push(r)),
                Ok(()),
                "{title:?}"
            );
        }
        let hooks = velo_gpu::rrraw::TitleMode::Hooks;
        let beer = velo_gpu::rrraw::TitleMode::Beer;
        let not_there = |title| gpu_report(0, 0, title, "rr_not_there");
        assert_eq!(
            reports,
            [not_there(beer), not_there(hooks), not_there(beer)]
        );
        assert_eq!(mock.hits(), 0);
        assert!(!armed());
        assert_eq!(BASE.load(Relaxed), 0);
        assert_eq!(
            startup_backend(Some(velo_gpu::dlss::DLSS)),
            Err("boot_upscaler_not_rr")
        );
        assert_eq!(startup_backend(None), Err("boot_upscaler_not_rr"));
        settings_applied(Some(3.0), Some(2.0));
        assert!(APPLIES.load(Relaxed) > applies);
        TELEMETRY.store(false, Relaxed);
    }

    #[test]
    fn a_title_mode_without_rr_raw_refuses_before_any_settings_read_and_the_settings_callback_stays_silent()
     {
        let _serial = title_guard::serial();
        clear_globals();
        let mock = title_guard::Guarded::new(0x0880_0000);
        mock.guard(0, 0x0880_0000);
        let applies = APPLIES.load(Relaxed);
        let mut reports = Vec::new();
        let mut read = 0;
        for title in [TitleMode::Beer, TitleMode::Hooks, TitleMode::Full] {
            let requested = asked_at(title, false, ProbeMode::Off);
            let backend = || {
                read += 1;
                backend_for(Some(velo_gpu::dlss::DLSS_RR), || true)
            };
            assert_eq!(
                arm_asked(mock.base, requested, true, backend, |r| reports.push(r)),
                Ok(()),
                "{title:?}"
            );
            settings_applied(Some(3.0), Some(2.0));
        }
        assert_eq!(read, 0);
        assert!(reports.is_empty());
        assert_eq!(APPLIES.load(Relaxed), applies);
        assert_eq!(mock.hits(), 0);
        assert!(!armed());
        assert_eq!(
            arm_asked(
                0,
                asked_at(TitleMode::Beer, false, ProbeMode::Sparse),
                true,
                || Ok(()),
                |_| {}
            ),
            Ok(())
        );
        settings_applied(Some(3.0), Some(2.0));
        assert!(APPLIES.load(Relaxed) > applies);
        TELEMETRY.store(false, Relaxed);
    }

    struct Lines(Arc<Mutex<Vec<String>>>);

    impl tracing::Subscriber for Lines {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            struct Text(String);
            impl tracing::field::Visit for Text {
                fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }
            let mut contents = Text(String::new());
            event.record(&mut contents);
            self.0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(contents.0);
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    fn logged(callback: impl FnOnce()) -> Vec<String> {
        let lines = Arc::new(Mutex::new(Vec::new()));
        tracing::subscriber::with_default(Lines(lines.clone()), callback);
        let lines = lines
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        lines
    }

    fn starting<'a>(lines: &'a [String], prefix: &str) -> Vec<&'a str> {
        lines
            .iter()
            .map(String::as_str)
            .filter(|item| item.starts_with(prefix))
            .collect()
    }

    #[test]
    fn every_plan_checks_the_title_bytes_that_route_its_upscaler_pick_to_fidelityfx() {
        const PICK: usize = 0x007E_93F0;
        const PICK_ENTRY: usize = 11;
        const CAPS: usize = 0x07B9_846C;
        const CAPS_FILL: usize = 0x056D_CF00;
        const CAPS_QUERY: usize = 0x0087_6110;
        const PROVIDERS: usize = 0x007E_93B0;
        const FIDELITYFX_ONCE: usize = 0x056D_9BC0;
        const FIDELITYFX_MADE: usize = 0x056D_9C20;
        const FIDELITYFX: usize = 0x07B9_8E08;
        const FIDELITYFX_TABLE: usize = 0x0630_0B50;
        const FIDELITYFX_CAPS: usize = 0x05EB_E2D0;
        for chosen_mode in [TitleMode::Beer, TitleMode::Hooks, TitleMode::Full] {
            assert_eq!(
                plan(chosen_mode)[..ROUTE_SITES.len()],
                ROUTE_SITES,
                "{chosen_mode:?}"
            );
        }
        let location = |site: &Site, disp: usize, following: usize| {
            let from_le_bytes_result =
                i32::from_le_bytes(site.expect[disp..disp + 4].try_into().unwrap());
            (site.rva + following).wrapping_add_signed(from_le_bytes_result as isize)
        };
        let [choice, fill, query, providers, once, created, capabilities] = ROUTE_SITES;
        assert_eq!(choice.rva, PICK + PICK_ENTRY);
        assert_eq!(
            (&choice.expect[2..4], location(&choice, 4, 9)),
            (&[0x83, 0x3d][..], CAPS)
        );
        assert_eq!(
            (choice.expect[11], location(&choice, 12, 16)),
            (0xe8, 0x0007_5140)
        );
        assert_eq!(
            (&choice.expect[16..18], location(&choice, 18, 22)),
            (&[0x8a, 0x0d][..], CAPS)
        );
        assert_eq!(
            &choice.expect[22..33],
            &[
                0x80, 0xe1, 0x40, 0x80, 0xf9, 0x01, 0xb9, 0x07, 0x00, 0x00, 0x00
            ]
        );
        assert_eq!(
            (choice.expect[51], location(&choice, 52, 56)),
            (0xe8, CAPS_FILL)
        );
        assert_eq!(
            (&choice.expect[56..58], location(&choice, 58, 62)),
            (&[0x89, 0x05][..], CAPS)
        );
        assert_eq!(
            (fill.rva, fill.expect[0x18], location(&fill, 0x19, 0x1d)),
            (CAPS_FILL, 0xe8, CAPS_QUERY)
        );
        assert_eq!(query.rva, CAPS_QUERY);
        let seventh = query
            .expect
            .windows(6)
            .position(|pair| pair == [0xb9, 0x07, 0x00, 0x00, 0x00, 0xe8])
            .expect("provider 7");
        assert_eq!(location(&query, seventh + 6, seventh + 10), PROVIDERS);
        let tail = &query.expect[seventh + 10..];
        assert!(
            tail.windows(4).any(|pair| pair == [0x4c, 0x8b, 0x41, 0x08])
                && tail.windows(3).any(|pair| pair == [0x49, 0xff, 0xe0])
        );
        assert_eq!(providers.rva, PROVIDERS);
        assert_eq!(
            (&providers.expect[0x1a..0x1d], providers.expect[0x23]),
            (&[0x83, 0xf9, 0x07][..], 0xe8)
        );
        assert_eq!(
            (
                location(&providers, 0x24, 0x28),
                location(&providers, 0x2b, 0x2f)
            ),
            (FIDELITYFX_ONCE, FIDELITYFX)
        );
        assert_eq!(
            (once.rva, once.expect[0x3a], location(&once, 0x3b, 0x3f)),
            (FIDELITYFX_ONCE, 0xe8, FIDELITYFX_MADE)
        );
        let n = created.expect.len();
        assert_eq!(created.rva, FIDELITYFX_MADE);
        assert_eq!(
            (&created.expect[0x1e..0x21], location(&created, 0x21, 0x25)),
            (&[0x48, 0x8d, 0x0d][..], FIDELITYFX_TABLE)
        );
        assert_eq!(
            (&created.expect[n - 7..n - 4], location(&created, n - 4, n)),
            (&[0x48, 0x89, 0x0d][..], FIDELITYFX)
        );
        assert_eq!(
            (capabilities.rva, capabilities.expect),
            (FIDELITYFX_CAPS, &[0x80, 0x0a, 0x40, 0xc3][..])
        );
    }

    #[test]
    fn an_armed_boot_notes_its_pick_and_disarms_the_host_once_on_the_first_pick_that_is_not_fidelityfx()
     {
        for chosen_mode in [TitleMode::Beer, TitleMode::Hooks, TitleMode::Full] {
            let _serial = title_guard::serial();
            clear_globals();
            let mock = title_guard::Guarded::new(0x0880_0000);
            let mut table_rows = Vec::new();
            let mut reports = Vec::new();
            let lines = logged(|| {
                route_picked_with(6, |r| reports.push(r));
                table_rows.push(unsafe { probe_row(mock.base) }.route);
                let _armed = title_guard::ArmedAs::new(chosen_mode);
                for choice in [7, 7, 6, 7, 6, 0] {
                    route_picked_with(choice, |r| reports.push(r));
                    table_rows.push(unsafe { probe_row(mock.base) }.route);
                }
            });
            assert_eq!(table_rows, [0, 7, 7, 6, 7, 6, 0], "{chosen_mode:?}");
            let text_line = format!(
                "VELO_RR_RAW_ROUTE mode={} pick=6 reason=not_fidelityfx",
                chosen_mode.name()
            );
            assert_eq!(
                starting(&lines, "VELO_RR_RAW_ROUTE"),
                [text_line.as_str()],
                "{chosen_mode:?}"
            );
            assert_eq!(
                reports,
                [gpu_report(
                    0,
                    0,
                    gpu_mode(chosen_mode),
                    "route_not_fidelityfx"
                )],
                "{chosen_mode:?}"
            );
            assert!(!reports[0].complete());
            clear_globals();
        }
    }

    #[test]
    fn a_pick_that_is_not_fidelityfx_disarms_the_hosts_raw_chain_for_the_rest_of_the_boot() {
        const CASE: &str = "VELO_TEST_RR_RAW_ROUTE";
        if std::env::var_os(CASE).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .env("VELO_RR_RAW", "1")
                .env_remove("VELO_RR_RAW_TITLE")
                .env_remove("VELO_RR_RAW_PROBE")
                .env_remove("VELO_RR_RT_BLEND")
                .env(CASE, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed;"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        use velo_gpu::rrraw::{self, state};
        let _serial = title_guard::serial();
        clear_globals();
        let beer = velo_gpu::rrraw::TitleMode::Beer;
        assert!(rrraw::arm(gpu_report(
            rrraw::ArmReport::ALL_SITES,
            0,
            beer,
            "ok"
        )));
        let _armed = title_guard::ArmedAs::new(TitleMode::Beer);
        route_picked(7);
        assert!(rrraw::armed());
        let lines = logged(|| assert!(!route_picked(6)));
        assert!(!rrraw::armed());
        let host = starting(&lines, "VELO_RR_RAW_ARM ok=");
        assert_eq!(host.len(), 1, "{lines:?}");
        assert!(
            host[0].starts_with("VELO_RR_RAW_ARM ok=0 sites=0000000 hooks=00 title=beer "),
            "{}",
            host[0]
        );
        assert!(
            host[0].ends_with(" reason=route_not_fidelityfx"),
            "{}",
            host[0]
        );
        let later = logged(|| assert!(route_picked(7)));
        assert!(starting(&later, "VELO_RR_RAW_ARM").is_empty());
        assert!(!rrraw::armed());
        assert_eq!(rrraw::frame_token(), state::Token::STOCK);
        assert!(!rrraw::issue_token(1));
        assert_eq!(state::decision(), (false, 0));
        assert!(!state::preparing());
        clear_globals();
    }

    #[test]
    fn an_unarmed_boot_hands_the_host_nothing_for_any_pick() {
        let _serial = title_guard::serial();
        clear_globals();
        let mut reports = Vec::new();
        let lines = logged(|| {
            for choice in [6, 0, 7, 6] {
                route_picked_with(choice, |r| reports.push(r));
            }
        });
        assert!(reports.is_empty());
        assert!(starting(&lines, "VELO_RR_RAW_ROUTE").is_empty());
        assert_eq!(PICKED.load(Relaxed), 0);
    }

    #[test]
    fn the_backend_requires_an_active_dlss_rr_upscaler() {
        let dlss_rr = Some(velo_gpu::dlss::DLSS_RR);
        let never = || -> bool { panic!("read past an earlier refusal") };
        assert_eq!(backend_for(None, never), Err("boot_upscaler_not_rr"));
        assert_eq!(
            backend_for(Some(velo_gpu::dlss::DLSS), never),
            Err("boot_upscaler_not_rr")
        );
        assert_eq!(backend_for(dlss_rr, || false), Err("rr_not_there"));
        assert_eq!(backend_for(dlss_rr, || true), Ok(()));
    }

    #[test]
    fn the_route_guard_holds_on_a_title_whose_tls_loads_the_loader_redirected_and_refuses_any_other_change()
     {
        let thunks_after = 0x1000;
        for chosen_mode in [TitleMode::Beer, TitleMode::Hooks, TitleMode::Full] {
            let sites = plan(chosen_mode);
            let mut picture = Image::stock(&sites);
            let begin = picture.bytes.as_mut_ptr() as usize;
            let thunks = begin + picture.bytes.len() + thunks_after;
            let mut log = Vec::new();
            let mut redirected = Vec::new();
            for this_site in &sites {
                let location = picture.offset(this_site.rva);
                let (n, runs) = velo_loader::redirect_loads(
                    &mut picture.bytes[location..location + this_site.expect.len()],
                    begin + location,
                    thunks,
                )
                .unwrap();
                if n > 0 {
                    redirected.push(this_site.name);
                }
                log.extend(runs);
            }
            log.sort_by_key(|this_log| this_log.at);
            let expected: &[&str] = if chosen_mode == TitleMode::Beer {
                &["route_fidelityfx_once"]
            } else {
                &["route_fidelityfx_once", "frame_mask"]
            };
            assert_eq!(redirected, expected, "{chosen_mode:?}");
            let slots = picture.slots.clone();
            let address = |image_offset: usize| {
                begin
                    + slots
                        .iter()
                        .find(|(r, _)| *r == image_offset)
                        .map(|(_, o)| *o)
                        .unwrap()
            };
            let arm = |raw_bytes: &[u8], visited: &dyn Fn(usize, &[u8]) -> Vec<u8>| {
                let earlier = raw_bytes.to_vec();
                let outcome = unsafe {
                    arm_sites(&sites, &address, visited, |_, _| Ok(()), |_, _, _| Ok(()))
                };
                assert_eq!(raw_bytes, earlier);
                outcome
            };
            let on_disk = arm(&picture.bytes, &|_, alive| alive.to_vec());
            assert_eq!(
                on_disk.reason, "route_fidelityfx_once_bytes_differ",
                "{chosen_mode:?}: the guard without the loader's log"
            );
            let loaded =
                |location: usize, alive: &[u8]| velo_loader::before_rewrites(location, alive, &log);
            let outcome = arm(&picture.bytes, &loaded);
            assert!(outcome.ok, "{chosen_mode:?}: {}", outcome.reason);
            assert!(
                outcome.report(chosen_mode, &sites).complete(),
                "{chosen_mode:?}"
            );
            for name in expected {
                let this_sites = sites
                    .iter()
                    .find(|this_site| this_site.name == *name)
                    .unwrap();
                let location = picture.offset(this_sites.rva);
                let tls = log
                    .iter()
                    .find(|this_log| this_log.at >= begin + location)
                    .unwrap()
                    .at
                    - begin;
                for flip in [
                    tls + 1,
                    tls + 6,
                    location + this_sites.expect.len() - 1,
                    location,
                ] {
                    picture.bytes[flip] ^= 0x10;
                    let tampered = arm(&picture.bytes, &loaded);
                    picture.bytes[flip] ^= 0x10;
                    assert!(
                        !tampered.ok,
                        "{chosen_mode:?} {name} +{:#x}",
                        flip - location
                    );
                    assert_eq!(
                        tampered.reason,
                        format!("{name}_bytes_differ"),
                        "{chosen_mode:?} {name} +{:#x}",
                        flip - location
                    );
                    assert_eq!(tampered.report(chosen_mode, &sites).sites, 0);
                }
            }
            for this_site in sites
                .iter()
                .filter(|this_site| this_site.place != Place::Check)
            {
                let location = picture.offset(this_site.rva);
                let mut pretend = picture.bytes.clone();
                pretend[location] ^= 0x10;
                let run = velo_loader::Rewrite {
                    at: begin + location,
                    original: Box::new([picture.bytes[location]]),
                    written: Box::new([pretend[location]]),
                };
                picture.bytes[location] ^= 0x10;
                let mut claimed = log.clone();
                claimed.push(run);
                claimed.sort_by_key(|this_claimed| this_claimed.at);
                let visited = |location: usize, alive: &[u8]| {
                    velo_loader::before_rewrites(location, alive, &claimed)
                };
                let stored = arm(&picture.bytes, &visited);
                picture.bytes[location] ^= 0x10;
                assert_eq!(
                    stored.reason,
                    format!("{}_bytes_differ", this_site.name),
                    "{chosen_mode:?}: a placed site never reads through the log"
                );
            }
        }
    }

    #[test]
    fn the_boot_entries_read_the_environment_and_hand_the_host_their_report() {
        const CASE: &str = "VELO_TEST_RR_RAW_BOOT";
        let Some(case) = std::env::var_os(CASE) else {
            let cases: [(&str, &[(&str, &str)]); 3] = [
                (
                    "arm",
                    &[("VELO_RR_RAW", "1"), ("VELO_RR_RAW_TITLE", "beer")],
                ),
                ("refuse", &[("VELO_RR_RAW", "1")]),
                ("title_only", &[("VELO_RR_RAW_TITLE", "beer")]),
            ];
            for (case, environment) in cases {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        std::thread::current().name().unwrap(),
                        "--nocapture",
                    ])
                    .env_remove("VELO_RR_RAW")
                    .env_remove("VELO_RR_RAW_TITLE")
                    .env_remove("VELO_RR_RAW_PROBE")
                    .envs(environment.iter().copied())
                    .env(CASE, case)
                    .output()
                    .unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(
                    output.status.success() && stdout.contains("1 passed;"),
                    "{case}: {stdout}{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            return;
        };
        let mock = title_guard::Guarded::new(0x0880_0000);
        mock.guard(0, 0x0880_0000);
        let base = mock.base;
        let rejected = |chosen_mode: &str, reason: &str| {
            format!(
                "VELO_RR_RAW_TITLE mode={chosen_mode} ok=0 sites=0000000 hooks=00 stubs=00 held=none reason={reason}"
            )
        };
        let host = |lines: &[String], reason: &str| {
            let host = starting(lines, "VELO_RR_RAW_ARM ok=");
            assert_eq!(host.len(), 1, "{lines:?}");
            assert!(
                host[0].starts_with("VELO_RR_RAW_ARM ok=0 sites=0000000 hooks=00 "),
                "{}",
                host[0]
            );
            assert!(
                host[0].ends_with(&format!(" reason={reason}")),
                "{}",
                host[0]
            );
        };
        match case.to_str() {
            Some("arm") => {
                let lines = logged(|| assert_eq!(arm_at_boot(base, true), Ok(())));
                assert_eq!(
                    starting(&lines, "VELO_RR_RAW_TITLE"),
                    [rejected("beer", "boot_upscaler_not_rr")]
                );
                host(&lines, "boot_upscaler_not_rr");
            }
            Some("refuse") => {
                let lines = logged(|| refuse_at_boot("not_retail_build"));
                assert_eq!(
                    starting(&lines, "VELO_RR_RAW_TITLE"),
                    [rejected("beer", "not_retail_build")]
                );
                host(&lines, "not_retail_build");
            }
            Some("title_only") => {
                let lines = logged(|| refuse_at_boot("not_retail_build"));
                assert_eq!(
                    starting(&lines, "VELO_RR_RAW_TITLE"),
                    [rejected("beer", "rr_raw_unset")]
                );
                assert_eq!(starting(&lines, "VELO_RR_RAW_ARM"), Vec::<&str>::new());
            }
            contents => panic!("{contents:?}"),
        }
        assert_eq!(mock.hits(), 0);
    }

    fn gpu_report(
        sites: u8,
        hooks: u8,
        title: velo_gpu::rrraw::TitleMode,
        reason: &'static str,
    ) -> ArmReport {
        ArmReport {
            sites,
            hooks,
            title,
            reason,
        }
    }

    #[test]
    fn an_unset_rr_raw_or_a_non_rr_boot_places_nothing_and_only_a_requested_boot_reports() {
        let _serial = title_guard::serial();
        clear_globals();
        let mock = title_guard::Guarded::new(0x0880_0000);
        mock.guard(0, 0x0880_0000);
        let mut reports = Vec::new();
        for (title, requested, rr_boot) in [
            (TitleMode::Off, false, true),
            (TitleMode::Off, false, false),
            (TitleMode::Hooks, false, true),
            (TitleMode::Full, false, true),
            (TitleMode::Beer, false, true),
            (TitleMode::Hooks, false, false),
            (TitleMode::Hooks, true, false),
            (TitleMode::Beer, true, false),
        ] {
            assert_eq!(
                arm_for(mock.base, boot(title, requested, rr_boot), |r| reports
                    .push(r)),
                Ok(()),
                "{title:?}"
            );
        }
        assert_eq!(mock.hits(), 0);
        assert!(!armed());
        assert_eq!(BASE.load(Relaxed), 0);
        let hooks = velo_gpu::rrraw::TitleMode::Hooks;
        let beer = velo_gpu::rrraw::TitleMode::Beer;
        assert_eq!(
            reports,
            [
                gpu_report(0, 0, hooks, "boot_upscaler_not_rr"),
                gpu_report(0, 0, beer, "boot_upscaler_not_rr")
            ]
        );
        let rejected = arm_line(TitleMode::Hooks, &[], &ArmOutcome::refused("rr_raw_unset"));
        assert_eq!(
            rejected,
            "VELO_RR_RAW_TITLE mode=hooks ok=0 sites=0000000 hooks=00 stubs=00 held=none reason=rr_raw_unset"
        );
        let _ = unsafe { ((mock.base + SR_UPSCALE) as *const u8).read_volatile() };
        assert_eq!(mock.hits(), 1);
    }

    #[test]
    fn a_shared_pool_refuses_the_raw_title_mode_with_its_reason() {
        let _serial = title_guard::serial();
        clear_globals();
        let mock = title_guard::Guarded::new(0x0880_0000);
        mock.guard(0, 0x0880_0000);
        let mut boot = boot(TitleMode::Beer, true, true);
        boot.backend = Err("alias_pool_shared");
        assert_eq!(
            boot_mode(boot.title, boot.requested, boot.backend),
            Err("alias_pool_shared")
        );
        let mut summary = None;
        assert_eq!(arm_for(mock.base, boot, |r| summary = Some(r)), Ok(()));
        assert_eq!(mock.hits(), 0);
        assert!(!armed());
        let summary = summary.unwrap();
        assert_eq!(
            summary,
            gpu_report(0, 0, velo_gpu::rrraw::TitleMode::Beer, "alias_pool_shared")
        );
        let text_line = arm_line(boot.title, &[], &ArmOutcome::refused(summary.reason));
        assert!(
            text_line.contains("ok=0 sites=0000000")
                && text_line.ends_with("reason=alias_pool_shared")
        );
    }

    #[test]
    fn rr_raw_arms_beer_unless_the_title_mode_names_another_and_only_on_an_rr_boot() {
        for title in [
            TitleMode::Off,
            TitleMode::Beer,
            TitleMode::Hooks,
            TitleMode::Full,
        ] {
            assert_eq!(
                boot_mode(title, false, Ok(())),
                Err("rr_raw_unset"),
                "{title:?}"
            );
            assert!(raw_asked(title, true), "{title:?}");
            assert_eq!(
                raw_asked(title, false),
                title != TitleMode::Off,
                "{title:?}"
            );
        }
        assert_eq!(boot_mode(TitleMode::Off, true, Ok(())), Ok(TitleMode::Beer));
        for title in [TitleMode::Beer, TitleMode::Hooks, TitleMode::Full] {
            assert_eq!(boot_mode(title, true, Ok(())), Ok(title));
        }
        assert_eq!(
            boot_mode(TitleMode::Hooks, true, Err("rr_not_there")),
            Err("rr_not_there")
        );
    }

    #[test]
    fn an_rr_raw_boot_arms_hooks_or_beer_and_hands_a_complete_report_of_that_mode_on() {
        {
            let alive = Live::stock(TitleMode::Hooks, 4);
            let mut reports = Vec::new();
            assert_eq!(
                arm_for(alive.base, boot(TitleMode::Hooks, true, true), |r| reports
                    .push(r)),
                Ok(())
            );
            let complete = gpu_report(0x7f, 0b11, velo_gpu::rrraw::TitleMode::Hooks, "ok");
            assert_eq!(reports, [complete]);
            assert!(complete.complete());
            assert_eq!(armed_mode(), TitleMode::Hooks);
            alive.wide(false);
            answer(true);
            alive.put(REFL_CUT, &[0]);
            assert_eq!(alive.frame(), 1);
            assert_eq!(alive.word(SR_SPATIAL), 0);
        }
        let alive = Live::stock(TitleMode::Beer, 4);
        let mut reports = Vec::new();
        assert_eq!(
            arm_for(alive.base, boot(TitleMode::Beer, true, true), |r| reports
                .push(r)),
            Ok(())
        );
        let complete = gpu_report(0x7f, 0, velo_gpu::rrraw::TitleMode::Beer, "ok");
        assert_eq!(reports, [complete]);
        assert!(complete.complete());
        assert_eq!(armed_mode(), TitleMode::Beer);
        assert!(asked());
        assert_eq!(FRAME.hook_frames.load(Relaxed), 0);
    }

    #[test]
    fn the_arm_report_is_complete_only_when_every_site_and_the_modes_hooks_are_in() {
        let complete = |chosen_mode: TitleMode, outcome: &ArmOutcome, sites: &[Site]| {
            outcome.report(chosen_mode, sites).complete()
        };
        for chosen_mode in [TitleMode::Hooks, TitleMode::Full, TitleMode::Beer] {
            let sites = plan(chosen_mode);
            if chosen_mode != TitleMode::Beer {
                let (outcome, _) = Image::stock(&sites).arm(&sites, None);
                assert!(complete(chosen_mode, &outcome, &sites), "{chosen_mode:?}");
                let summary = outcome.report(chosen_mode, &sites);
                assert_eq!(
                    (summary.sites, summary.hooks, summary.reason),
                    (0x7f, 0b11, "ok"),
                    "{chosen_mode:?}"
                );
            }
            let latest = sites[sites.len() - 1].name;
            let (failed, _) = Image::stock(&sites).arm(&sites, Some(latest));
            assert!(!complete(chosen_mode, &failed, &sites), "{chosen_mode:?}");
            assert_eq!(failed.report(chosen_mode, &sites).reason, "not_placed");
            let first_beer = sites
                .iter()
                .find(|site| site.beer_site > 0)
                .expect("a beer site");
            for flipped in [&sites[0], first_beer] {
                let mut bad = Image::stock(&sites);
                let location = bad.offset(flipped.rva);
                bad.bytes[location] ^= 1;
                let (differ, _) = bad.arm(&sites, None);
                assert!(
                    !complete(chosen_mode, &differ, &sites),
                    "{chosen_mode:?} {}",
                    flipped.name
                );
                assert_eq!(differ.report(chosen_mode, &sites).reason, "bytes_differ");
            }
        }
        assert!(
            !ArmOutcome::refused("no_image_base")
                .report(TitleMode::Beer, &[])
                .complete()
        );
    }
}

#[cfg(test)]
pub(crate) mod title_guard {
    use crate::rtultra::SPATIAL;
    use std::ptr;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};
    use windows_sys::Win32::Foundation::STATUS_GUARD_PAGE_VIOLATION;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_POINTERS,
    };
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_GUARD, PAGE_READWRITE, VirtualAlloc,
        VirtualFree, VirtualProtect,
    };

    struct Slot {
        from: AtomicUsize,
        to: AtomicUsize,
        hits: AtomicU32,
    }

    static SLOTS: [Slot; 8] = [const {
        Slot {
            from: AtomicUsize::new(0),
            to: AtomicUsize::new(0),
            hits: AtomicU32::new(0),
        }
    }; 8];

    unsafe extern "system" fn on_guard(exception_pointers: *mut EXCEPTION_POINTERS) -> i32 {
        let record = unsafe { &*(*exception_pointers).ExceptionRecord };
        if record.ExceptionCode != STATUS_GUARD_PAGE_VIOLATION {
            return 0;
        }
        let location = record.ExceptionInformation[1];
        match SLOTS.iter().find(|this_slot| {
            this_slot.from.load(Relaxed) <= location && location < this_slot.to.load(Relaxed)
        }) {
            Some(slot) => {
                slot.hits.fetch_add(1, Relaxed);
                -1
            }
            None => 0,
        }
    }

    pub(crate) struct Guarded {
        pub(crate) base: usize,
        slot: &'static Slot,
    }

    impl Guarded {
        pub(crate) fn new(length: usize) -> Self {
            static HANDLER: OnceLock<usize> = OnceLock::new();
            HANDLER
                .get_or_init(|| unsafe { AddVectoredExceptionHandler(1, Some(on_guard)) } as usize);
            let base = unsafe {
                VirtualAlloc(
                    ptr::null(),
                    length,
                    MEM_RESERVE | MEM_COMMIT,
                    PAGE_READWRITE,
                )
            } as usize;
            assert_ne!(base, 0);
            let slot = SLOTS
                .iter()
                .find(|this_slot| {
                    this_slot
                        .from
                        .compare_exchange(0, usize::MAX, Relaxed, Relaxed)
                        .is_ok()
                })
                .expect("a free guard slot");
            slot.hits.store(0, Relaxed);
            Guarded { base, slot }
        }

        pub(crate) fn guard(&self, origin: usize, destination: usize) {
            let mut was = 0;
            let succeeded = unsafe {
                VirtualProtect(
                    (self.base + origin) as *const _,
                    destination - origin,
                    PAGE_READWRITE | PAGE_GUARD,
                    &mut was,
                )
            };
            assert_ne!(succeeded, 0);
            self.slot.to.store(self.base + destination, Relaxed);
            self.slot.from.store(self.base + origin, Relaxed);
        }

        pub(crate) fn hits(&self) -> u32 {
            self.slot.hits.load(Relaxed)
        }
    }

    impl Drop for Guarded {
        fn drop(&mut self) {
            self.slot.to.store(0, Relaxed);
            self.slot.from.store(0, Relaxed);
            unsafe { VirtualFree(self.base as *mut _, 0, MEM_RELEASE) };
        }
    }

    pub(crate) fn serial() -> std::sync::MutexGuard<'static, ()> {
        static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        SERIAL.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn raw_state() -> Vec<u64> {
        let frame = &super::FRAME;
        let spatial = &SPATIAL;
        vec![
            u64::from(super::ARMED_MODE.load(Relaxed)),
            super::BASE.load(Relaxed) as u64,
            super::MASK_SOURCE.load(Relaxed) as u64,
            super::SPATIAL_PAGE.load(Relaxed) as u64,
            u64::from(super::CODE_PAGES.load(Relaxed)),
            u64::from(frame.asked.load(Relaxed)),
            u64::from(frame.screen_space_off.load(Relaxed)),
            u64::from(frame.predicting.load(Relaxed)),
            u64::from(frame.predicted.load(Relaxed)),
            u64::from(frame.hook_frames.load(Relaxed)),
            u64::from(frame.raw_tokens.load(Relaxed)),
            u64::from(frame.token_frame.load(Relaxed)),
            u64::from(frame.title_upscale.load(Relaxed)),
            u64::from(frame.frame_misses.load(Relaxed)),
            u64::from(frame.full_true.load(Relaxed)),
            frame.epoch.load(Relaxed),
            u64::from(spatial.lock.load(Relaxed)),
            spatial.fresh.load(Relaxed) as u64,
            u64::from(spatial.resets.load(Relaxed)),
        ]
    }

    pub(crate) struct ArmedAs;

    impl ArmedAs {
        pub(crate) fn new(chosen_mode: super::TitleMode) -> Self {
            let code = super::MODES
                .iter()
                .position(|&this_mode| this_mode == chosen_mode)
                .expect("a title mode");
            super::ARMED_MODE.store(code as u8, Relaxed);
            ArmedAs
        }
    }

    impl Drop for ArmedAs {
        fn drop(&mut self) {
            super::ARMED_MODE.store(0, Relaxed);
        }
    }
}
