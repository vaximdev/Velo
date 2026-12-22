//! Static samplers given to NVIDIA's Windows driver in one order in every run.
//!
//! The driver gives each distinct static sampler a place in a table of the
//! device's when a root signature with it is made, first come first served,
//! and a compiled pipeline holds its samplers' places. So does its cached
//! blob (`super::blobs`), and the driver takes the blob in a later run
//! whatever the places are then: the pipeline samples through other samplers,
//! with no error. The pipeline workers' order differs from run to run, so a
//! first start was right and the next ones showed blocky shadows and dark
//! skin.
//!
//! Measured on an RTX 5080, driver 617.42: a compute pipeline loaded from its
//! blob read 0.800 for 0.500 with one to thirty other samplers made before
//! its own, and 0.500 with its samplers made first in a fixed order.
//!
//! So the title's samplers ([`TITLE`]) are made right after the device, in
//! the table's order, and kept ([`prime`]). The places are part of a blob's
//! name ([`places`]): blobs written before this are not read.
//!
//! Deterministic static sampler order across native D3D12 and Wine (GPL-3.0-or-later).

use crate::host;
use std::env;
use std::process;
use std::slice;
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use velo_shader::emit::{SamplerWords as Words, StaticSampler, TITLE_SAMPLERS as TITLE};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
};

/// Distinct 16x-promoted forms of the anisotropic entries in [`TITLE`]
/// (`TITLE[10]`, `TITLE[14]`, `TITLE[16]`/`TITLE[17]`, `TITLE[18]`), primed
/// immediately after [`TITLE`] at places `27..31` only when
/// `VELO_ANISO_16` is latched for this run. Assigning separate places isolates
/// promoted blobs (affected pipelines recompile once on
/// first run, then hit cache with zero per-run fallback). Append only.
const TITLE_ANISO16: [Words; 4] = [
    [0x55, 0x1, 0x1, 0x1, 0x0, 0x10, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x4, 0x4, 0x4, 0x0, 0x10, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x3, 0x3, 0x3, 0x0, 0x10, 0x1, 0x0, 0x0, 0x41400000],
    [
        0x55, 0x1, 0x1, 0x1, 0xbfc00000, 0x10, 0x1, 0x0, 0x0, 0x41400000,
    ],
];

fn seeded_at(place: usize, seeded_length: usize) -> Option<&'static Words> {
    if place >= seeded_length {
        return None;
    }
    TITLE.get(place).or_else(|| {
        place
            .checked_sub(TITLE.len())
            .and_then(|value| TITLE_ANISO16.get(value))
    })
}

/// The samplers made, by place, and their root signatures: kept, so that the
/// driver keeps the places.
struct Made {
    samplers: Vec<Words>,
    seeded_len: usize,
    _roots: Vec<ID3D12RootSignature>,
}

// SAFETY: D3D12 objects are free-threaded; these are only held.
unsafe impl Send for Made {}

/// Set by [`prime`] where the order matters (NVIDIA, native Windows).
static MADE: OnceLock<Mutex<Made>> = OnceLock::new();

pub(crate) fn parse_aniso16(value: Option<&str>) -> bool {
    value.is_none_or(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

pub(crate) fn aniso16_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_aniso16(env::var("VELO_ANISO_16").ok().as_deref()))
}

pub(super) fn seed_samplers(prime_aniso16: bool) -> Vec<Words> {
    if prime_aniso16 {
        TITLE.iter().chain(&TITLE_ANISO16).copied().collect()
    } else {
        TITLE.to_vec()
    }
}

/// Makes the title's samplers in their order. Called right after the device
/// is made, before anything else has a static sampler.
pub(crate) fn prime(device: &ID3D12Device) {
    if host::on_wine() || !nvidia(device) {
        return;
    }
    let seeded = seed_samplers(aniso16_enabled());
    let seeded_length = seeded.len();
    let mut roots = Vec::with_capacity(seeded_length);
    for w in &seeded {
        match root_with(device, w) {
            Ok(root) => roots.push(root),
            Err(e) => {
                // The places after it would be off: [`places`] then names
                // every blob for this run alone.
                tracing::warn!(error = %e, sampler = ?w, "static samplers: one was refused, pipelines with any are not kept");
                let _ = MADE.set(Mutex::new(Made {
                    samplers: Vec::new(),
                    seeded_len: 0,
                    _roots: roots,
                }));
                return;
            }
        }
    }
    tracing::info!(
        samplers = roots.len(),
        "static samplers: made first, in a fixed order (NVIDIA)"
    );
    let _ = MADE.set(Mutex::new(Made {
        samplers: seeded,
        seeded_len: seeded_length,
        _roots: roots,
    }));
}

pub(super) fn places_in(
    created: &mut Vec<Words>,
    seeded_length: usize,
    samplers: &[StaticSampler],
    mut on_new: impl FnMut(&Words),
) -> (Vec<u8>, bool) {
    let mut name = b"sampler places".to_vec();
    let mut run_own = false;
    for sampler in samplers {
        let w = words(sampler);
        let place = created
            .iter()
            .position(|this_created| *this_created == w)
            .unwrap_or_else(|| {
                on_new(&w);
                created.push(w);
                created.len() - 1
            });
        name.extend((place as u32).to_le_bytes());
        if seeded_at(place, seeded_length) != Some(&w) {
            name.extend(run().to_le_bytes());
            run_own = true;
        }
    }
    (name, run_own)
}

/// What the name of a blob takes besides its root signature: the places of
/// its samplers. Empty without samplers and where the order does not matter.
/// For a sampler not in the primed seed table the place is this run's own, and
/// so is the name: a later run never reads the blob. Call before the root
/// signature is made.
pub(crate) fn places(device: &ID3D12Device, samplers: &[StaticSampler]) -> Vec<u8> {
    let Some(created) = MADE.get().filter(|_| !samplers.is_empty()) else {
        return Vec::new();
    };
    let mut created = created
        .lock()
        .unwrap_or_else(|this_error| this_error.into_inner());
    let Made {
        samplers: made_samplers,
        seeded_len: seeded_length,
        _roots: roots,
    } = &mut *created;
    let seeded_length = *seeded_length;
    let (name, run_own) = places_in(made_samplers, seeded_length, samplers, |w| {
        tracing::warn!(sampler = ?w, "static samplers: one not in the list, its pipelines are compiled at every start");
        match root_with(device, w) {
            Ok(root) => roots.push(root),
            Err(e) => tracing::warn!(error = %e, "static samplers: refused"),
        }
    });
    if run_own {
        RUN_OWN.set(true);
    }
    name
}

thread_local! {
    /// A name [`places`] made on this thread since [`take_run_own`] holds
    /// this run's own number.
    static RUN_OWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a name [`places`] made on this thread since the last call holds
/// this run's own number: its blob is never read in a later run, which must
/// not pass the pipeline over for it (`super::manifest`).
pub(crate) fn take_run_own() -> bool {
    RUN_OWN.replace(false)
}

/// What [`places`] puts in this run's names, for the identity of the
/// pipelines' warm manifest (`super::manifest`): nothing where the order does
/// not matter, the places of [`TITLE`] when [`prime`] made it whole, or this
/// run's own places when it refused one.
pub(crate) fn identity() -> &'static [u8] {
    let Some(created) = MADE.get() else {
        return b"unordered";
    };
    let created = created.lock().unwrap_or_else(|error| error.into_inner());
    if created.seeded_len < TITLE.len() || !created.samplers.starts_with(&TITLE) {
        b"this run's places"
    } else if created.seeded_len > TITLE.len() {
        b"title places aniso16"
    } else {
        b"title places"
    }
}

/// A number of this run's own.
fn run() -> u128 {
    static RUN: OnceLock<u128> = OnceLock::new();
    *RUN.get_or_init(|| {
        UNIX_EPOCH.elapsed().map_or(0, |value| value.as_nanos()) ^ u128::from(process::id()) << 96
    })
}

fn nvidia(device: &ID3D12Device) -> bool {
    // SAFETY: plain calls on live objects.
    unsafe {
        CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|value| value.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid()))
            .and_then(|value| value.GetDesc1())
            .is_ok_and(|value| value.VendorId == 0x10de)
    }
}

fn words(static_sampler: &StaticSampler) -> Words {
    let [u, v, w] = static_sampler.address;
    [
        static_sampler.filter,
        u,
        v,
        w,
        static_sampler.mip_lod_bias.to_bits(),
        static_sampler.max_anisotropy,
        static_sampler.comparison,
        static_sampler.border,
        static_sampler.min_lod.to_bits(),
        static_sampler.max_lod.to_bits(),
    ]
}

/// A root signature with the one static sampler `w`.
fn root_with(
    device: &ID3D12Device,
    data_words: &Words,
) -> windows::core::Result<ID3D12RootSignature> {
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER(data_words[0] as i32),
        AddressU: D3D12_TEXTURE_ADDRESS_MODE(data_words[1] as i32),
        AddressV: D3D12_TEXTURE_ADDRESS_MODE(data_words[2] as i32),
        AddressW: D3D12_TEXTURE_ADDRESS_MODE(data_words[3] as i32),
        MipLODBias: f32::from_bits(data_words[4]),
        MaxAnisotropy: data_words[5],
        ComparisonFunc: D3D12_COMPARISON_FUNC(data_words[6] as i32),
        BorderColor: D3D12_STATIC_BORDER_COLOR(data_words[7] as i32),
        MinLOD: f32::from_bits(data_words[8]),
        MaxLOD: f32::from_bits(data_words[9]),
        ShaderRegister: 0,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let descriptor = D3D12_ROOT_SIGNATURE_DESC {
        NumStaticSamplers: 1,
        pStaticSamplers: &sampler,
        ..Default::default()
    };
    // SAFETY: the description points at `sampler`, which lives through the
    // call; the blob is read before it is released.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        D3D12SerializeRootSignature(&descriptor, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let raw_bytes =
            slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, raw_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sampler(data_words: &Words) -> StaticSampler {
        StaticSampler {
            filter: data_words[0],
            address: [data_words[1], data_words[2], data_words[3]],
            mip_lod_bias: f32::from_bits(data_words[4]),
            max_anisotropy: data_words[5],
            comparison: data_words[6],
            border: data_words[7],
            min_lod: f32::from_bits(data_words[8]),
            max_lod: f32::from_bits(data_words[9]),
        }
    }

    const SAMPLERS_RS_TITLE: [Words; 27] = [
        [0x15, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x15, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x0, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x14, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x95, 0x4, 0x4, 0x3, 0x0, 0x1, 0x4, 0x2, 0x0, 0x41400000],
        [0x15, 0x4, 0x4, 0x3, 0x0, 0x1, 0x1, 0x2, 0x0, 0x41400000],
        [0x15, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x0, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x95, 0x3, 0x3, 0x3, 0x0, 0x1, 0x4, 0x0, 0x0, 0x41400000],
        [0x14, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x55, 0x1, 0x1, 0x1, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
        [0x0, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x15, 0x3, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x14, 0x1, 0x1, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x55, 0x4, 0x4, 0x4, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
        [0x14, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x55, 0x3, 0x3, 0x3, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
        [0x55, 0x3, 0x3, 0x3, 0x0, 0x8, 0x1, 0x0, 0x0, 0x41400000],
        [
            0x55, 0x1, 0x1, 0x1, 0xbfc00000, 0x2, 0x1, 0x0, 0x0, 0x41400000,
        ],
        [0x15, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x2, 0x0, 0x41400000],
        [
            0x15, 0x1, 0x1, 0x1, 0xbf000000, 0x1, 0x1, 0x0, 0x0, 0x41400000,
        ],
        [0x15, 0x3, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x15, 0x4, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x0, 0x4, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x15, 0x3, 0x3, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x15, 0x2, 0x2, 0x2, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x00, 0x3, 0x3, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    ];

    #[test]
    fn the_shared_title_is_the_one_samplers_rs_primed() {
        assert_eq!(TITLE.len(), 27);
        assert_eq!(TITLE, SAMPLERS_RS_TITLE);
        for (index, title) in TITLE.iter().enumerate() {
            let sampler = StaticSampler::from_d3d12_words(title);
            assert_eq!(words(&sampler), *title, "TITLE[{index}]");
            assert_eq!(sampler.d3d12_words(), *title, "TITLE[{index}]");
            assert_eq!(sampler.title_index(), Some(index as u32), "TITLE[{index}]");
        }
    }

    #[test]
    fn the_titles_samplers_are_distinct() {
        let everything: Vec<_> = TITLE.iter().chain(&TITLE_ANISO16).collect();
        let distinct: std::collections::HashSet<_> = everything.iter().copied().collect();
        assert_eq!(distinct.len(), everything.len());
    }

    #[test]
    fn new_title_samplers_have_stable_places_before_aniso16() {
        let new_samplers = [
            [0x15, 0x2, 0x2, 0x2, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
            [0x00, 0x3, 0x3, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        ];
        for (aniso16, expected_length) in [(false, 27), (true, 31)] {
            let mut created = seed_samplers(aniso16);
            assert_eq!(created.len(), expected_length);
            let samplers = new_samplers.each_ref().map(sampler);
            let (suffix, run_own) = places_in(&mut created, expected_length, &samplers, |_| {
                panic!("unexpected new sampler")
            });
            assert_eq!(
                suffix,
                [
                    b"sampler places".as_slice(),
                    &25u32.to_le_bytes(),
                    &26u32.to_le_bytes()
                ]
                .concat()
            );
            assert!(!run_own);
            assert_eq!(seeded_at(25, expected_length), Some(&new_samplers[0]));
            assert_eq!(seeded_at(26, expected_length), Some(&new_samplers[1]));
            for (place, sampler) in (27..31).zip(&TITLE_ANISO16) {
                assert_eq!(
                    seeded_at(place, expected_length),
                    aniso16.then_some(sampler)
                );
            }
        }
    }

    #[test]
    fn unprimed_title_aniso16_keeps_title_slots_and_marks_16x_run_own() {
        let mut created = seed_samplers(false);
        let seeded_length = created.len();
        assert_eq!(seeded_length, TITLE.len());
        assert_eq!(created.len(), 27);
        assert_eq!(seed_samplers(true).len(), TITLE.len() + TITLE_ANISO16.len());

        for (index, w) in TITLE.iter().enumerate() {
            let (name, run_own) = places_in(&mut created, seeded_length, &[sampler(w)], |_| {
                panic!("unexpected new sampler")
            });
            assert_eq!(
                name,
                [b"sampler places".as_slice(), &(index as u32).to_le_bytes()].concat()
            );
            assert!(!run_own);
        }

        let mut added = 0usize;
        let (prom_places, prom_run_own) = places_in(
            &mut created,
            seeded_length,
            &[sampler(&TITLE_ANISO16[0])],
            |_| added += 1,
        );
        assert_eq!(added, 1);
        assert!(
            prom_run_own,
            "unprimed 16x sampler at slot 27 must carry run() suffix"
        );
        assert_eq!(prom_places.len(), 14 + 4 + 16);
        assert_eq!(created.len(), TITLE.len() + 1);
    }

    /// Needs an NVIDIA card: every listed sampler is accepted and has its
    /// index as its place; one not listed gets a name of this run's own.
    #[test]
    #[ignore = "needs an NVIDIA card"]
    fn places_are_the_lists() {
        let device = &crate::host::host().expect("a device").device;
        if crate::host::on_wine() || !nvidia(device) {
            assert_eq!(identity(), b"unordered");
            eprintln!("not NVIDIA on native Windows, static samplers are not primed; skipped");
            return;
        }
        assert_eq!(identity(), b"title places");
        let _ = take_run_own();
        for (index, w) in TITLE.iter().enumerate() {
            let name = places(device, &[sampler(w)]);
            assert_eq!(
                name,
                [b"sampler places".as_slice(), &(index as u32).to_le_bytes()].concat()
            );
            assert!(!take_run_own(), "a listed sampler's place is every run's");
        }
        let mut another = TITLE[0];
        another[4] = 0.25f32.to_bits();
        let name = places(device, &[sampler(&another)]);
        assert_eq!(name.len(), 14 + 4 + 16);
        assert!(take_run_own(), "one not listed has this run's own");
        assert!(!take_run_own(), "taken");
        assert_eq!(name, places(device, &[sampler(&another)]));
        assert!(take_run_own());
        assert!(places(device, &[]).is_empty());
        assert!(!take_run_own());
        // Samplers made past the list leave the identity as it was.
        assert_eq!(identity(), b"title places");
    }
}
