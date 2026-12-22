//! Frame generation between the title's presented frames, by one of two
//! generators: NVIDIA's DLSS frame generation, or AMD's FSR frame
//! generation ([`crate::fsrfg`]). How many frames are generated to each of
//! the title's (none, or one to five: 2x to 6x) and by which
//! generator are asked for at any time ([`ask`], [`ask_generator`], from the
//! layer's settings: at the start and from its menu), within what the
//! generator offers ([`offered`]: DLSS up to five, FSR one); off until
//! asked. Unless one is named, DLSS generates where NGX offers frame
//! generation, else FSR where AMD's runtime does. Either generator works
//! with either of the layer's upscalers: both answer the title's upscaler
//! dispatch, which gives frame generation its inputs.
//!
//! DittoSR's generator ([`Generator::Ditto`]) is the FSR path
//! ([`crate::fsrfg`]) on DittoSR's runtime ([`crate::ffx::Library::Ditto`]),
//! one frame to each of the title's. It is named, never the default.
//!
//! DLSS's feature is NGX's frame generation, made and evaluated through the
//! same core the upscaler uses ([`crate::dlss`]); nothing of NVIDIA's is
//! linked. FSR's context is made and driven through AMD's runtime
//! ([`crate::ffx`]). Both write into the same pictures of ours, and need
//! the same three things of each of the title's frames:
//!
//! - its depth and motion vectors, which the title names in its upscaler
//!   dispatch and may write again before its present: [`dispatched`] copies
//!   them, in the title's list where the dispatch stands, into textures of
//!   ours;
//! - its camera, read from the title's viewport record at the same point
//!   (through what `apps/velo` set with [`set_camera_source`]);
//! - its final picture, which is what the title presents: [`present`].
//!
//! The title records a frame's dispatch, submits its lists and presents on
//! different threads, and it records the next frame while this one is still
//! to be presented; so what [`dispatched`] gathers waits by title list until
//! that list is submitted ([`submitted`], on the thread that also presents).
//!
//! At a present the frames between the last picture and this one are
//! generated on a list of ours. The first can be shown at once if the
//! previous real picture already had its slot. Our [`pacer`] shows the
//! rest, including the title's own picture, at even steps.
//! The title's present call never waits for any of it.
//!
//! Where the title presents more planes than its picture (`crate::planes`:
//! its interface, of another size), frames are generated from the picture
//! alone, at its own size. The other planes are copied into textures of
//! ours at the present, since the title draws into its own again before
//! the last of the frame's pictures is shown, and every picture shown is
//! drawn over the window with those copies blended over it: the generated
//! ones carry the interface of the frame they lead up to, and no interface
//! goes through the generation.
//!
//! A count asked for is taken at the title's next present ([`switch`]),
//! the one point where nothing of ours is between two of its frames but
//! what still waits to be shown of the last, which every present catches
//! up with:
//!
//! - on: the presenting side ([`Presenting`]) is made there and the pacer
//!   started; inputs gathered before are let go, so the first frame
//!   generated to is one whose dispatch was copied after; the feature is
//!   made at the first frame with inputs;
//! - off: what waits of the last frame is caught up with, our lists are
//!   waited for, and the presenting side, the feature, our pictures and
//!   input copies are released; the title's presents go the plain way, as
//!   in a run that never had frame generation;
//! - from one count to another: the feature stays, since the count is
//!   given to it with each evaluation (`DLSSG.MultiFrameCount`), not at its
//!   making; our pictures are made again for the new count and its next
//!   evaluation starts anew;
//! - from one generator to the other: the other's feature is made at the
//!   next frame with inputs, and the one before goes once the lists that
//!   named it have run; the generation starts anew.
//!
//! A generator given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why; unless one is named, the other generates if it
//! can. A feature a generator refuses to make is not asked of it again
//! for the same picture, render size and flags; it steps aside meanwhile,
//! and the other does not take over.

use crate::barriers;
use crate::barriers::ACCESS_COPY_SOURCE;
use crate::bug_bundle;
use crate::bug_bundle::BurstCopy;
use crate::bug_bundle::BurstFrameFence;
use crate::cardzones;
use crate::dlss;
use crate::ffx;
use crate::ffx::CREATE_FRAMEGENERATION;
use crate::ffx::Library;
use crate::flicker;
use crate::fsrfg;
use crate::hdr;
use crate::host::OwnRun;
use crate::hostmem;
use crate::hostmem::Pool;
use crate::hudless;
use crate::list;
use crate::mfg;
use crate::mini_pix;
use crate::mini_pix::OpKind;
use crate::mv_flicker;
use crate::mv_flicker::PresentTicket;
use crate::mv_flicker::WatchdogInputs;
use crate::mvfg;
use crate::mvfg::Frame;
use crate::mvfg::MOST;
use crate::overlay;
use crate::overlay::ingame;
use crate::overlay::ingame::BackBuffer;
use crate::overlay::ingame::Queue;
use crate::overlay::ingame::Sent;
use crate::pacing;
use crate::planes;
use crate::present_queue;
use crate::present_queue::PresentQueue;
use crate::qa_remote;
use crate::queues::GRAPHICS;
use crate::reflex;
use crate::reflex::AsyncKind;
use crate::residency;
use crate::residency::Priority;
use crate::resource;
use crate::resource::HostTexture;
use crate::rrraw::hit;
use crate::slfg;
use crate::slfg::abi::Constants;
use crate::slfg::abi::FgStateSnapshot;
use crate::xefg;
use std::any;
use std::collections::VecDeque;
use std::env;
use std::ffi::CStr;
use std::ffi::OsString;
use std::ffi::c_void;
use std::fmt::Arguments;
use std::fs;
use std::hint;
use std::mem;
use std::path::Path;
use std::ptr;
use std::sync::TryLockError;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::thread;
use std::thread::Builder;
use std::time::{Duration, Instant};
use velo_core::flight;
use velo_core::i18n;
use windows_sys::Win32;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12CommandAllocator,
    ID3D12CommandList, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::core::Interface;

use crate::dlss::{Map, Params, init_result_text, result_text, succeeded};
use crate::framewarp;
use crate::host::{Host, HostList, transition};
use crate::object::This;

/// `NVSDK_NGX_Feature_FrameGeneration`.
const NGX_FEATURE_FRAME_GENERATION: i32 = 11;

/// The most frames generated to one of the title's (a 6x rate).
const MOST_GENERATED: u32 = 5;

/// The state our input copies are in between the lists that use them.
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The state our pictures (the kept frame and the generated ones) are in
/// between the lists that use them: the two they are shown from, a copy
/// where a picture has the window's size and nothing lies over it, a draw
/// where not.
pub(crate) const PICTURE_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
    D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0,
);

/// The state our copies of the planes over the picture are in between the
/// lists that use them: the one they are drawn from.
const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

/// Evaluations that fail in a row before a generator is given up for the
/// run.
const FAILURES_TO_GIVE_UP: u32 = 8;

/// The frames FSR generates to one of the title's: the one between two of
/// them (`frame-interpolation.md`).
const FSR_MOST: u32 = 1;

/// What generates the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    /// NVIDIA's, through NGX.
    Dlss,
    /// AMD's, through its FidelityFX runtime ([`crate::fsrfg`]).
    Fsr,
    /// The layer's own, from the title's motion vectors ([`crate::mvfg`]).
    Mvfg,
    /// DittoSR's, through its runtime, on the same path as AMD's.
    Ditto,
}

impl Generator {
    const ALL: [Generator; 4] = [
        Generator::Dlss,
        Generator::Fsr,
        Generator::Mvfg,
        Generator::Ditto,
    ];

    fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
            Generator::Mvfg => "MVFG",
            Generator::Ditto => "DittoSR",
        }
    }

    /// The FidelityFX runtime of a generator on the FSR path.
    fn library(self) -> Library {
        match self {
            Generator::Ditto => Library::Ditto,
            _ => Library::Amd,
        }
    }
}

/// The count last given to [`ask`].
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The generator last given to [`ask_generator`]: 1 DLSS, 2 FSR, 3 MVFG,
/// 4 DittoSR, 0 the default (legacy 5 Skodar aliases 1 DLSS / unified Streamline).
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

static AWAITED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// [`prepare`]'s findings by generator: the raw hardware/driver most frames
/// each generates to one of the title's, or why it is not there.
/// (`crate::mfg::effective_max_generated` is applied dynamically so late
/// `nvngx_dlssg.dll` loads on Ada/Blackwell are never frozen at 2x.)
static OFFERED: [OnceLock<Result<u32, String>>; 4] = [const { OnceLock::new() }; 4];

/// The versions of FSR frame generation AMD's runtime offers on the card,
/// newest first; and the one it runs for the last context made.
static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

/// Why a generator was given up for the run, once it was.
static GAVE_UP: [OnceLock<String>; 4] = [const { OnceLock::new() }; 4];

/// Frame generation does without [`prepare`] only where the layer does not
/// answer the title's upscaler.
const NO_UPSCALER: &str = "the layer does not answer the title's upscaler, and the frame's depth and motion vectors come from its dispatch";

#[allow(dead_code)]
const NO_CAMERA_HOOK: &str = "no hook for this build (the title's viewport records): no camera";

/// `generator` can generate in this run.
fn can(generator: Generator) -> bool {
    GAVE_UP[generator.index()].get().is_none()
        && matches!(OFFERED[generator.index()].get(), Some(Ok(_)))
}

/// The most frames `generator` can generate to one of the title's, or why
/// it cannot in this run.
fn offered_by(generator: Generator) -> Result<u32, String> {
    if let Some(reason) = GAVE_UP[generator.index()].get() {
        return Err(format!("given up for the rest of the run: {reason}"));
    }
    let raw_value = OFFERED[generator.index()]
        .get()
        .cloned()
        .unwrap_or_else(|| Err(NO_UPSCALER.to_owned()))?;
    Ok(match generator {
        Generator::Dlss => mfg::effective_max_generated(raw_value).clamp(1, MOST_GENERATED),
        _ => raw_value,
    })
}

/// The generator [`ask_generator`] named; unless it named one, DLSS where it
/// can generate, else FSR where it can.
pub fn chosen() -> Generator {
    match ASKED_GENERATOR.load(Relaxed) {
        1 => Generator::Dlss,
        2 => Generator::Fsr,
        3 => Generator::Mvfg,
        4 => Generator::Ditto,
        _ if !can(Generator::Dlss) && can(Generator::Fsr) => Generator::Fsr,
        _ => Generator::Dlss,
    }
}

/// DLSS-G can switch on live only when the swap chain has the configured backend.
pub fn needs_streamline_restart(proxied: bool) -> bool {
    chosen() == Generator::Dlss && !xefg::presents() && slfg::dlss_edit_needs_restart(proxied)
}

pub fn generator_crosses_presenter(proxied: bool, which: Option<u32>) -> bool {
    crosses_presenter(proxied, generator_code(which))
}

fn crosses_presenter(proxied: bool, generator: u32) -> bool {
    proxied && !dlss_generator_eligible(generator)
}

pub fn await_generator(which: Option<u32>) {
    AWAITED_GENERATOR.store(generator_code(which), Relaxed);
}

pub fn generator_awaits_restart(proxied: bool) -> bool {
    awaits_restart(
        proxied,
        AWAITED_GENERATOR.load(Relaxed),
        ASKED_GENERATOR.load(Relaxed),
    )
}

fn awaits_restart(proxied: bool, awaited: u32, requested: u32) -> bool {
    awaited != 0 || crosses_presenter(proxied, requested)
}

fn generator_code(which: Option<u32>) -> u32 {
    match which {
        Some(this_which @ (1..=4)) => this_which,
        // Legacy `skodar` (choice 5) aliases unified Streamline DLSS-G (`Generator::Dlss`).
        Some(5) => 1,
        // Intel XeSS FG (choice 6) owns the swap chain via `crate::xefg` and is distinct from DLSS.
        Some(6) => 6,
        _ => 0,
    }
}

/// The generator that generates when frames are asked for, and the most
/// frames it can generate to one of the title's (DLSS 1 to 3, FSR 1); or
/// why there is no frame generation in this run (no upscaler of the
/// layer's, no camera hook, an old driver, no AMD runtime, given up after
/// failures, ...).
pub fn offered() -> Result<(Generator, u32), String> {
    let generator = chosen();
    offered_by(generator)
        .map(|most| (generator, most))
        .map_err(|reason| {
            if ASKED_GENERATOR.load(Relaxed) == 0 {
                let fsr = offered_by(Generator::Fsr).err().unwrap_or_default();
                format!("DLSS: {reason}; FSR: {fsr}")
            } else {
                format!("{}: {reason}", generator.name())
            }
        })
}

/// Asks for `count` frames generated to each of the title's (0: off), from
/// any thread at any time; taken at the title's next present. What will be
/// generated: `count` within what [`offered`] says, 0 where it offers none.
pub fn ask(total: u32) -> u32 {
    let total = total.min(MOST_GENERATED);
    let previous = ASKED.swap(total, Relaxed);
    if xefg::presents() {
        xefg::ask_live(total);
    }
    if previous != total {
        hudless::update_wanted();
        if total == 0 {
            invalidate_inputs(false);
        }
    }
    wanted().1
}

/// Asks for a generator (1 DLSS, 2 FSR, 3 MVFG, 4 DittoSR; legacy 5 Skodar
/// aliases unified Streamline DLSS-G; `None`: the default, DLSS where it can
/// generate, else FSR), from any thread at any time; taken at the title's next
/// present.
pub fn ask_generator(which: Option<u32>) {
    if which == Some(5) {
        static SAID_SKODAR: Once = Once::new();
        SAID_SKODAR.call_once(|| {
            tracing::info!("frame generation: 'skodar' is retired and now aliases the unified Streamline DLSS-G backend");
        });
    }
    let code = generator_code(which);
    AWAITED_GENERATOR.store(0, Relaxed);
    if ASKED_GENERATOR.swap(code, Relaxed) != code {
        invalidate_inputs(true);
    }
}

pub fn dlss_generator_selected() -> bool {
    dlss_generator_eligible(ASKED_GENERATOR.load(Relaxed))
}

pub(crate) fn asked_at_start() -> bool {
    asked() > 0
}

pub(crate) fn asked_of_dlss() -> u32 {
    asked_while(dlss_generator_selected(), asked())
}

fn asked_while(selected: bool, requested: u32) -> u32 {
    if selected { requested } else { 0 }
}

fn dlss_generator_eligible(requested: u32) -> bool {
    requested == 0 || requested == Generator::Dlss as u32 + 1
}

#[cfg(test)]
#[test]
fn only_the_default_or_dlss_generator_takes_streamline_by_default() {
    assert!(dlss_generator_eligible(0));
    for generator in Generator::ALL {
        assert_eq!(
            dlss_generator_eligible(generator as u32 + 1),
            generator == Generator::Dlss,
            "{}",
            generator.name()
        );
    }
}

#[cfg(test)]
#[test]
fn only_a_generator_other_than_dlss_crosses_the_streamline_proxy() {
    for which in [
        None,
        Some(0),
        Some(Generator::Dlss as u32 + 1),
        Some(5),
        Some(7),
    ] {
        assert!(!generator_crosses_presenter(true, which), "{which:?}");
        assert!(!generator_crosses_presenter(false, which), "{which:?}");
    }
    // XeSS FG (choice 6) is distinct from DLSS and crosses the Streamline proxy.
    assert!(generator_crosses_presenter(true, Some(6)));
    assert!(!generator_crosses_presenter(false, Some(6)));
    for generator in Generator::ALL
        .into_iter()
        .filter(|everything| *everything != Generator::Dlss)
    {
        let which = Some(generator as u32 + 1);
        assert!(
            generator_crosses_presenter(true, which),
            "{}",
            generator.name()
        );
        assert!(
            !generator_crosses_presenter(false, which),
            "{}",
            generator.name()
        );
    }
}

#[cfg(test)]
#[test]
fn a_generator_awaits_the_restart_once_named_for_it_or_selected_over_the_proxy() {
    let (dlss, fsr) = (Generator::Dlss as u32 + 1, Generator::Fsr as u32 + 1);
    for proxied in [false, true] {
        assert!(!awaits_restart(proxied, 0, 0));
        assert!(!awaits_restart(proxied, 0, dlss));
        assert!(awaits_restart(proxied, fsr, dlss));
        assert_eq!(awaits_restart(proxied, 0, fsr), proxied);
    }
}

#[cfg(test)]
#[test]
fn streamline_is_asked_for_frames_only_while_dlss_is_the_selected_generator() {
    for requested in 0..=MOST_GENERATED {
        assert_eq!(asked_while(true, requested), requested);
        assert_eq!(asked_while(false, requested), 0);
    }
}

#[cfg(test)]
#[test]
fn streamline_is_asked_for_no_frames_once_another_generator_is_selected() {
    const CHILD: &str = "VELO_TEST_ASKED_OF_DLSS";
    if env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "dlssfg::streamline_is_asked_for_no_frames_once_another_generator_is_selected",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    ASKED.store(2, Relaxed);
    for (generator, of_dlss) in [
        (None, 2),
        (Some(1), 2),
        (Some(2), 0),
        (Some(3), 0),
        (Some(4), 0),
        (Some(5), 2),
        (Some(1), 2),
    ] {
        ask_generator(generator);
        assert_eq!((asked(), asked_of_dlss()), (2, of_dlss), "{generator:?}");
    }
}

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    if xefg::presents() {
        return match xefg::status() {
            Some((version, displayed)) => {
                format!("Intel XeSS {version} {displayed}x generates (chosen at startup); these entries count in a run without it.")
            }
            None => "Intel XeSS frame generation is on (chosen at startup), waiting for the upscaler's frames; these entries count in a run without it.".to_owned(),
        };
    }
    let requested = asked();
    if requested == 0 {
        return String::new();
    }
    if let Some(said) = slfg::status() {
        return said;
    }
    let (generator, most) = match offered() {
        Ok(located) => located,
        Err(reason) => return i18n::format("status.not_there", &[&reason]),
    };
    // The layer's upscaler, whose dispatch gives the inputs: as the title
    // was last told, without fixing what it is told first.
    if !dlss::on() {
        return i18n::text("status.fg_needs_upscaler").to_owned();
    }
    let total = requested.min(most);
    let mut said = if (running(), generated_each()) != (Some(generator), total) {
        i18n::format("status.fg_next_present", &[&generator.name()])
    } else {
        match generator {
            Generator::Dlss => i18n::format("status.fg_dlss_active", &[&total, &(total + 1)]),
            Generator::Fsr => i18n::format(
                "status.fg_fsr_active",
                &[&total, &(total + 1), &fsr_version()],
            ),
            Generator::Mvfg => i18n::format("status.fg_mvfg_active", &[&total, &(total + 1)]),
            Generator::Ditto => i18n::format("status.fg_ditto_active", &[&total, &(total + 1)]),
        }
    };
    if requested > most {
        said.push(' ');
        said.push_str(&i18n::format("status.fg_most", &[&(most + 1)]));
    }
    if generator == Generator::Dlss
        && let Some(note) = mfg::status_note()
    {
        said.push(' ');
        said.push_str(&note);
    }
    said
}

/// The version of FSR frame generation that runs: the one AMD's runtime
/// named for the last context made, else the newest it offers, which it
/// makes unless told otherwise.
fn fsr_version() -> String {
    held(&FSR_RUNS).clone().unwrap_or_else(|| {
        FSR_VERSIONS
            .get()
            .and_then(|this_fsr_version| this_fsr_version.first())
            .map_or_else(|| "?".to_owned(), |value| format!("{value} (offered)"))
    })
}

/// What was asked for.
fn asked() -> u32 {
    ASKED.load(Relaxed)
}

/// The generator asked for, and the count asked for within what it offers.
fn wanted() -> (Generator, u32) {
    let generator = chosen();
    match offered_by(generator) {
        Ok(most) if can(generator) => (generator, asked().min(most)),
        _ => (generator, 0),
    }
}

#[derive(Clone, Copy)]
enum TargetRate {
    Fixed,
    Display,
    Fps(u32),
}

fn rate(contents: &str) -> Option<u32> {
    contents
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|item| (20..=9999).contains(item))
}

fn rate_policy() -> (TargetRate, u32) {
    static POLICY: OnceLock<(TargetRate, u32)> = OnceLock::new();
    *POLICY.get_or_init(|| {
        let target = env::var("VELO_FG_TARGET").unwrap_or_default();
        let target = if target.trim().eq_ignore_ascii_case("auto") {
            TargetRate::Display
        } else {
            rate(&target).map_or(TargetRate::Fixed, TargetRate::Fps)
        };
        let minimum = env::var("VELO_FG_MIN_FPS")
            .ok()
            .as_deref()
            .and_then(rate)
            .unwrap_or(0);
        (target, minimum)
    })
}

static DISPLAY_REVISION: AtomicU64 = AtomicU64::new(0);

/// The presenting window moved or the display configuration changed.
pub fn display_changed() {
    DISPLAY_REVISION.fetch_add(1, Relaxed);
}

pub(crate) fn display_revision() -> u64 {
    DISPLAY_REVISION.load(Relaxed)
}

#[derive(Default)]
pub(crate) struct DisplayCap {
    refresh: Option<u32>,
    output: Option<(usize, u64)>,
}

impl DisplayCap {
    #[inline(never)]
    pub(crate) fn limit(&mut self, swap_chain: &IDXGISwapChain3, generated: u32) -> u32 {
        let (target, min) = rate_policy();
        if pacing::active() {
            return pacing::policy_generated(pacing::request(), pacing::refresh(), generated, min);
        }
        if generated == 0 || (min == 0 && !matches!(target, TargetRate::Fps(_))) {
            return generated;
        }
        let lookup_key = (swap_chain.as_raw() as usize, DISPLAY_REVISION.load(Relaxed));
        self.refresh_if_changed(lookup_key, || display_refresh(swap_chain));
        let cap = self.target();
        let limited = limit_generated(generated, cap, min);
        if limited < generated {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::info!(
                    display_cap_fps = cap,
                    minimum_game_fps = min,
                    requested_multiplier = generated + 1,
                    effective_multiplier = limited + 1,
                    "frame generation: minimum game FPS reduced the multiplier"
                );
            }
        }
        limited
    }

    fn refresh_if_changed(
        &mut self,
        lookup_key: (usize, u64),
        query: impl FnOnce() -> Option<u32>,
    ) {
        if self.output != Some(lookup_key) {
            self.refresh = query();
            self.output = Some(lookup_key);
        }
    }

    pub(crate) fn dynamic_target(&self) -> Option<u32> {
        match rate_policy().0 {
            TargetRate::Fixed => None,
            TargetRate::Display => Some(0), // Streamline detects the monitor's refresh itself.
            TargetRate::Fps(_) => Some(self.target()),
        }
    }

    fn target(&self) -> u32 {
        match rate_policy().0 {
            TargetRate::Fixed | TargetRate::Display => self.refresh.unwrap_or(0),
            TargetRate::Fps(fps) => self.refresh.map_or(fps, |refresh| fps.min(refresh)),
        }
    }
}

fn limit_generated(generated: u32, limit: u32, minimum: u32) -> u32 {
    if limit == 0 || minimum == 0 {
        return generated;
    }
    generated.min((limit / minimum).saturating_sub(1))
}

fn display_refresh(swap_chain: &IDXGISwapChain3) -> Option<u32> {
    use windows_sys::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
    };
    // SAFETY: live swap chain and a DEVMODEW initialized with its size.
    unsafe {
        let output = swap_chain.GetContainingOutput().ok()?.GetDesc().ok()?;
        let mut chosen_mode = DEVMODEW {
            dmSize: mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let read = EnumDisplaySettingsW(
            output.DeviceName.as_ptr(),
            ENUM_CURRENT_SETTINGS,
            &mut chosen_mode,
        );
        (read != 0 && chosen_mode.dmDisplayFrequency > 1).then_some(chosen_mode.dmDisplayFrequency)
    }
}

#[cfg(test)]
#[test]
fn frame_generation_respects_the_base_rate_floor() {
    assert_eq!(limit_generated(5, 224, 60), 2);
    assert_eq!(limit_generated(3, 120, 60), 1);
    assert_eq!(limit_generated(3, 240, 60), 3);
    assert_eq!(limit_generated(3, 60, 0), 3);
    assert_eq!(limit_generated(1, 116, 60), 0);
    assert_eq!(limit_generated(3, 0, 60), 3);
    assert_eq!(limit_generated(3, 116, 0), 3);
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off); changed only by
/// [`switch`], under the lock of [`PRESENTING`], which holds a presenting
/// side exactly while they are not 0.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);
/// True while native FG is configured/armed on `PRESENTING`, even when
/// `GENERATED_EACH` is temporarily paused to `0` on the Map / Pause screen
/// so `wants_inputs()` and `hudless` remain ready for the first returning 3D frame.
static NATIVE_ARMED: AtomicBool = AtomicBool::new(false);

fn set_generated_each(each: u32) -> u32 {
    let previous = GENERATED_EACH.swap(each, Relaxed);
    if previous != each {
        hudless::update_wanted();
    }
    previous
}

/// The frames generated to each of the title's now (0: off).
pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

#[inline]
pub(crate) fn native_armed() -> bool {
    NATIVE_ARMED.load(Relaxed)
}

/// The generator that generates now.
pub fn running() -> Option<Generator> {
    Generator::ALL
        .into_iter()
        .find(|everything| everything.index() as u32 + 1 == RUNNING.load(Relaxed))
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// The title's camera for the frame it is drawing: its camera matrix (rows
/// right, up, back and position in the world; a point of the camera's
/// space times the matrix is the point in the world) and its projection's
/// near and far distance, vertical field of view in degrees and aspect.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub matrix: [[f32; 4]; 4],
    pub near: f32,
    pub far: f32,
    pub fov_degrees: f32,
    pub aspect: f32,
}

static CAMERA_SOURCE: OnceLock<fn() -> Option<Camera>> = OnceLock::new();

#[derive(Clone, Copy)]
pub(crate) struct TitleFrameInputs {
    camera: Option<Camera>,
    late_input: Option<framewarp::Input>,
}

impl TitleFrameInputs {
    pub(crate) fn capture() -> Self {
        Self {
            camera: CAMERA_SOURCE.get().and_then(|read| read()),
            late_input: framewarp::sample(),
        }
    }

    pub(crate) fn replay<T>(self, run: impl FnOnce() -> T) -> T {
        let previous = TITLE_FRAME_INPUTS.replace(Some(self));
        let result = run();
        TITLE_FRAME_INPUTS.set(previous);
        result
    }
}

thread_local! {
    static TITLE_FRAME_INPUTS: std::cell::Cell<Option<TitleFrameInputs>> = const { std::cell::Cell::new(None) };
}

/// Sets what reads the title's camera on the thread that records its
/// upscaler dispatch. Without one no frame is generated.
pub fn set_camera_source(source: fn() -> Option<Camera>) {
    let _ = CAMERA_SOURCE.set(source);
}

/// Asks each generator whether it is there, and keeps the answers for
/// [`offered`]: NGX, once [`crate::dlss::prepare`] made it ready, and AMD's
/// runtime, once [`crate::ffx::prepare`] loaded it. The lines to print:
/// each generator's answer, and what frame generation starts with.
pub fn prepare() -> Vec<String> {
    hudless::update_wanted();
    let mut lines = Vec::new();
    for generator in Generator::ALL {
        let _ = OFFERED[generator.index()].get_or_init(|| match generator {
            Generator::Dlss => available_dlss(),
            Generator::Fsr => available_fsr(),
            Generator::Mvfg => available_mvfg(),
            Generator::Ditto => available_ditto(),
        });
        let located = offered_by(generator);
        let name = generator.name();
        lines.push(match located {
            Ok(most) => format!(
                "frame generation by {name} available: at most {most} generated to each frame of the title ({}x){}",
                most + 1,
                match generator {
                    Generator::Dlss | Generator::Mvfg | Generator::Ditto => String::new(),
                    Generator::Fsr => format!("; versions {}", FSR_VERSIONS.get().map_or(String::new(), |fsr_version| fsr_version.join(", "))),
                }
            ),
            Err(reason) => format!("frame generation by {name} not there: {reason}"),
        });
    }
    let ((generator, begin), requested) = (wanted(), asked());
    let name = generator.name();
    lines.push(format!(
        "frame generation {}; changed in the layer's menu, made at the first present it is on for",
        match begin {
            0 => "off at the start".to_owned(),
            this_begin if this_begin < requested => format!(
                "by {name} at the start, {this_begin} generated to each frame ({}x; asked {}x)",
                this_begin + 1,
                requested + 1
            ),
            this_begin => format!(
                "by {name} at the start, {this_begin} generated to each frame ({}x)",
                this_begin + 1
            ),
        },
    ));
    lines
}

/// The most frames NGX's feature generates to one of the title's, or why
/// it is not there.
fn available_dlss() -> Result<u32, String> {
    let ngx = dlss::ngx().ok_or("NGX is not ready (DLSS's line says why)")?;
    let _held = dlss::lock();
    let mut capabilities = ptr::null_mut();
    // SAFETY: the core's export; it writes the map's pointer.
    let result = unsafe { (ngx.capability)(&mut capabilities) };
    if !succeeded(result) || capabilities.is_null() {
        return Err(format!(
            "NGX gave no capability parameters ({})",
            result_text(result)
        ));
    }
    let mapping = Map {
        params: capabilities,
        layout: ngx.layout,
    };
    let available = mapping.get_i32(c"FrameGeneration.Available");
    let old_driver = mapping.get_i32(c"FrameGeneration.NeedsUpdatedDriver");
    let initial_result = mapping.get_i32(c"FrameGeneration.FeatureInitResult");
    let driver = (
        mapping.get_u32(c"FrameGeneration.MinDriverVersionMajor"),
        mapping.get_u32(c"FrameGeneration.MinDriverVersionMinor"),
    );
    let most = mapping.get_u32(c"DLSSG.MultiFrameCountMax");
    // SAFETY: a map from the capability call, which the caller destroys.
    unsafe { (ngx.destroy)(capabilities) };
    if old_driver.is_some_and(|this_old_driver| this_old_driver != 0) {
        return Err(format!(
            "frame generation needs a newer driver (at least {:?}.{:?})",
            driver.0, driver.1
        ));
    }
    if available != Some(1) {
        let legacy_hint = if matches!(crate::mfg::arch(), crate::mfg::Arch::AmpereTuring)
            && !mfg::external_loaded()
        {
            "; RTX 20/30 lacks hardware DLSS Frame Generation — switch to FSR FG, XeSS FG, MVFG, or enable external MFG Unlocker with Streamline"
        } else {
            ""
        };
        return Err(format!(
            "frame generation is not available (FrameGeneration.Available {available:?}, FeatureInitResult \
             {}; the model nvngx_dlssg.dll is looked for in {}{legacy_hint})",
            init_result_text(initial_result),
            models_place(dlss::model_folder().is_some())
        ));
    }
    if let Some(note) = count_note(most, dlss::model_folder().is_some(), dlssg_version) {
        tracing::info!("{note}");
    }
    mfg::try_unlock_loaded_providers();
    Ok(most.unwrap_or(1).clamp(1, MOST_GENERATED))
}

/// Where NGX looks for the model `nvngx_dlssg.dll`, as a message says it:
/// `folder_named` is whether `VELO_DLSS_PATH` names a model folder
/// (`crate::dlss::model_folder`); without one NGX has the program's own.
fn models_place(folder_named: bool) -> &'static str {
    let named = folder_named;
    if named {
        "the model folder VELO_DLSS_PATH"
    } else {
        "velo.exe's folder, as VELO_DLSS_PATH names no model folder"
    }
}

/// What is said where NGX reports no maximum of generated frames and 1 is
/// taken: `most` is its `DLSSG.MultiFrameCountMax`, none where it has none.
/// Nothing where it reports one. `folder_named` is as for [`models_place`];
/// `dlssg_version` gives what is said of the model's version
/// ([`dlssg_version`]), and is asked only for a note.
fn count_note(
    most: Option<u32>,
    folder_named: bool,
    dlssg_version: impl FnOnce() -> String,
) -> Option<String> {
    most.is_none().then(|| {
        format!(
            "frame generation by DLSS: NGX reports no maximum number of generated frames \
             (DLSSG.MultiFrameCountMax), so at most 1 is generated to each frame of the title (2x)\n  3x and 4x may \
             need a newer nvngx_dlssg.dll in {}; {}",
            models_place(folder_named),
            dlssg_version()
        )
    })
}

/// The file version of a program file (a DLL), as its version resource
/// holds it: major, minor, build and revision. Read from the resource's
/// `VS_FIXEDFILEINFO`, found by its signature with the structure version
/// 1.0 behind it (`verrsrc.h`); the signature alone is also in the code of
/// a file that reads version resources itself.
pub(crate) fn file_version(file: &[u8]) -> Option<[u16; 4]> {
    // The signature, then the structure's version where the whole is sought.
    let begin = [0xFEEF_04BD_u32.to_le_bytes(), 0x0001_0000_u32.to_le_bytes()].concat();
    let location = file.windows(begin.len()).position(|pair| pair == begin)?;
    let u32_at = |location: usize| {
        Some(u32::from_le_bytes(
            file.get(location..location + 4)?.try_into().ok()?,
        ))
    };
    let (most, least) = (u32_at(location + 8)?, u32_at(location + 12)?);
    Some([
        (most >> 16) as u16,
        most as u16,
        (least >> 16) as u16,
        least as u16,
    ])
}

/// What a message says of the version of DLSS frame generation's model,
/// `nvngx_dlssg.dll`: `loaded` is the version of the file the process has
/// loaded by that name, `in_folder` that of the file in the model folder.
/// NGX may load a model from elsewhere (one it downloaded, under a name of
/// its own), so only a loaded file's version is said to be the one in use.
fn dlssg_version_said(loaded: Option<[u16; 4]>, in_folder: Option<[u16; 4]>) -> String {
    let dotted = |v: [u16; 4]| format!("{}.{}.{}.{}", v[0], v[1], v[2], v[3]);
    match (loaded, in_folder) {
        (Some(version), _) => format!("the nvngx_dlssg.dll loaded is version {}", dotted(version)),
        (None, Some(version)) => format!(
            "the nvngx_dlssg.dll in the model folder is version {}; NGX may have loaded another",
            dotted(version)
        ),
        (None, None) => {
            "no nvngx_dlssg.dll is loaded by that name or in the model folder: its version is not known".to_owned()
        }
    }
}

/// [`dlssg_version_said`] of this process and its model folder; the
/// folder's file is read only where none is loaded.
fn dlssg_version() -> String {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    const FILE: &str = "nvngx_dlssg.dll";
    let loaded = || {
        let name: Vec<u16> = FILE.encode_utf16().chain(Some(0)).collect();
        // SAFETY: a terminated name.
        let module = unsafe { GetModuleHandleW(name.as_ptr()) };
        if module.is_null() {
            return None;
        }
        let mut file_path = [0u16; 1024];
        // SAFETY: a module's handle and a buffer of the length given.
        let length =
            unsafe { GetModuleFileNameW(module, file_path.as_mut_ptr(), file_path.len() as u32) }
                as usize;
        // The whole buffer: a path cut short.
        let file_path = file_path
            .get(..length)
            .filter(|item| !item.is_empty() && item.len() < 1024)?;
        file_version(&fs::read(OsString::from_wide(file_path)).ok()?)
    };
    let in_folder = || {
        for folder in dlss::model_folders() {
            if let Ok(raw_bytes) = fs::read(Path::new(&folder).join(FILE)) {
                if let Some(v) = file_version(&raw_bytes) {
                    return Some(v);
                }
            }
        }
        None
    };
    let loaded = loaded();
    let in_folder = if loaded.is_none() { in_folder() } else { None };
    dlssg_version_said(loaded, in_folder)
}

#[cfg(test)]
mod dlssg_version_tests {
    use super::{count_note, dlssg_version, dlssg_version_said, file_version, models_place};

    /// A `VS_FIXEDFILEINFO` up to its file version.
    fn fixed(structure: u32, version: [u16; 4]) -> Vec<u8> {
        let [major, minor, build, revision] = version.map(u32::from);
        [
            0xFEEF_04BD,
            structure,
            (major << 16) | minor,
            (build << 16) | revision,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()
    }

    #[test]
    fn a_file_version_is_read_from_the_version_resource() {
        let mut file = vec![0x4D, 0x5A, 0x90, 0x00, 0x03];
        file.extend(fixed(0x0001_0000, [310, 2, 1, 0]));
        file.extend([0u8; 16]);
        assert_eq!(file_version(&file), Some([310, 2, 1, 0]));
    }

    /// The driver's `nvngx_dlssg.dll` 310.2.1 has the signature three times
    /// in its code before its resource, each with other bytes behind it.
    #[test]
    fn the_signature_in_code_before_the_resource_is_passed_over() {
        let mut file = fixed(0x00D8_850F, [442, 0, 18432, 0]);
        file.extend([0xCC; 3]);
        file.extend(fixed(0x0001_0000, [310, 9, 16, 0]));
        assert_eq!(file_version(&file), Some([310, 9, 16, 0]));
    }

    #[test]
    fn a_file_without_a_version_resource_has_no_version() {
        assert_eq!(file_version(b"MZ, and nothing of a version"), None);
        assert_eq!(file_version(&fixed(0x00D8_850F, [442, 0, 18432, 0])), None);
        // The resource cut short of its version.
        assert_eq!(
            file_version(&fixed(0x0001_0000, [310, 2, 1, 0])[..12]),
            None
        );
        assert_eq!(file_version(&[]), None);
    }

    #[test]
    fn the_loaded_file_is_the_one_whose_version_is_said_to_be_in_use() {
        let said = dlssg_version_said(Some([310, 2, 1, 0]), Some([310, 9, 16, 0]));
        assert_eq!(said, "the nvngx_dlssg.dll loaded is version 310.2.1.0");
    }

    #[test]
    fn the_folders_file_is_not_said_to_be_the_one_in_use() {
        let said = dlssg_version_said(None, Some([310, 9, 16, 0]));
        assert_eq!(
            said,
            "the nvngx_dlssg.dll in the model folder is version 310.9.16.0; NGX may have loaded another"
        );
    }

    #[test]
    fn no_file_found_is_said_so() {
        let said = dlssg_version_said(None, None);
        assert_eq!(
            said,
            "no nvngx_dlssg.dll is loaded by that name or in the model folder: its version is not known"
        );
    }

    /// Whatever this process and its environment have, one of the three is said.
    #[test]
    fn something_is_said_of_this_process() {
        let said = dlssg_version();
        assert!(said.contains("nvngx_dlssg.dll"), "{said}");
    }

    #[test]
    fn a_missing_most_count_is_noted_with_the_models_version() {
        let note = count_note(None, true, || {
            "the nvngx_dlssg.dll loaded is version 310.2.1.0".to_owned()
        })
        .expect("a note");
        assert!(
            note.contains("at most 1 is generated to each frame of the title (2x)"),
            "{note}"
        );
        assert!(note.starts_with("frame generation by DLSS: "), "{note}");
        assert!(note.contains("DLSSG.MultiFrameCountMax"), "{note}");
        assert!(
            note.contains("3x and 4x may need a newer nvngx_dlssg.dll"),
            "{note}"
        );
        assert!(
            note.ends_with(
                "in the model folder VELO_DLSS_PATH; the nvngx_dlssg.dll loaded is version 310.2.1.0"
            ),
            "{note}"
        );
    }

    #[test]
    fn without_a_model_folder_the_note_names_the_programs_own() {
        let note =
            count_note(None, false, || "its version is not known".to_owned()).expect("a note");
        assert!(
            note.ends_with(
                "nvngx_dlssg.dll in velo.exe's folder, as VELO_DLSS_PATH names no model folder; its version is not known"
            ),
            "{note}"
        );
        assert!(!note.contains("the model folder VELO_DLSS_PATH"), "{note}");
    }

    #[test]
    fn the_models_place_is_the_folder_named_or_the_programs_own() {
        assert_eq!(models_place(true), "the model folder VELO_DLSS_PATH");
        assert_eq!(
            models_place(false),
            "velo.exe's folder, as VELO_DLSS_PATH names no model folder"
        );
    }

    #[test]
    fn a_most_count_ngx_reports_is_not_noted_and_no_file_is_read() {
        for most in [1, 3] {
            assert_eq!(
                count_note(Some(most), true, || panic!("the version was asked for")),
                None
            );
            assert_eq!(
                count_note(Some(most), false, || panic!("the version was asked for")),
                None
            );
        }
    }
}

/// The most frames FSR generates to one of the title's, or why it is not
/// there: AMD's runtime, and a version of its frame generation for the card.
/// The layer's own generator needs only the frame's inputs, which come with the title's upscaler dispatch.
fn available_mvfg() -> Result<u32, String> {
    Ok(MOST)
}

fn available_fsr() -> Result<u32, String> {
    let amd = Library::Amd;
    ffx::prepare(amd)
        .map_err(|reason| format!("AMD's FidelityFX runtime is not there: {reason}"))?;
    let versions: Vec<String> = ffx::versions(amd, CREATE_FRAMEGENERATION)
        .into_iter()
        .map(|(_, name)| name)
        .collect();
    if versions.is_empty() {
        return Err("AMD's FidelityFX runtime offers no frame generation on this card".to_owned());
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

/// The most frames DittoSR generates to one of the title's, or why it is
/// not there: its runtime. It lists no frame generation versions; whether
/// it makes a context (its ini's `frame_gen=1`) is found when one is made.
fn available_ditto() -> Result<u32, String> {
    ffx::prepare(Library::Ditto).map_err(|reason| format!("DittoSR is not there: {reason}"))?;
    Ok(FSR_MOST)
}

/// What the layer's answer to the title's upscaler dispatch (DLSS's or
/// FSR's) knows of the frame.
pub(crate) struct Dispatched {
    /// The title's depth and motion vector textures.
    pub depth: This,
    pub vectors: This,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// As passed to the upscaler, in render pixels.
    pub jitter: [f32; 2],
    pub reset: bool,
    /// The two plane distances of the description (the title swaps them
    /// when its depth is inverted) and its vertical field of view, radians.
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    pub vectors_at_output: bool,
    pub synced_view: Option<View>,
}

/// Our copies of a frame's depth and motion vectors. Whoever names them in
/// a list holds a share until the list has run.
struct InputCopies {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    /// Width, height and format of the title's two textures.
    made_for: [(u64, u32, i32); 2],
}

/// A frame's inputs, from its dispatch to its present.
struct Inputs {
    copies: Arc<InputCopies>,
    render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    jitter: [f32; 2],
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    camera: Option<Camera>,
    synced_view: Option<View>,
    late_input: Option<framewarp::Input>,
}

/// Copy-slot pool for depth + motion vectors (`COPY_SLOTS = 12` matches Vodka
/// headroom for record-ahead lists, submitted inputs, and Streamline/pacer holds).
const COPY_SLOTS: usize = 12;
static COPIES: Mutex<VecDeque<Arc<InputCopies>>> = Mutex::new(VecDeque::new());

// Deferred retirement and capture epochs (ported from Vodka #2918 / 0e53bc9).
// `PENDING` serializes queue changes and publication; `COPIES` never nests with
// `PENDING`. A recorder thread may outlive an FG toggle-off or generator switch.
static INPUT_EPOCH: AtomicU64 = AtomicU64::new(0);
static CAPTURE_DIRTY: AtomicBool = AtomicBool::new(false);
static TRIM: AtomicBool = AtomicBool::new(false);

fn current_inputs<'a, T>(
    lock: &'a Mutex<T>,
    epoch: &AtomicU64,
    captured: u64,
) -> Option<MutexGuard<'a, T>> {
    let lock_guard = held(lock);
    (epoch.load(Acquire) == captured).then_some(lock_guard)
}

#[derive(Debug, PartialEq, Eq)]
enum Publication {
    Stale,
    Accepted,
}

fn publish_current<T>(
    lock: &Mutex<T>,
    epoch: &AtomicU64,
    captured: u64,
    demand: impl FnOnce() -> bool,
    publish: impl FnOnce(&mut T),
) -> Publication {
    let Some(mut lock_guard) = current_inputs(lock, epoch, captured) else {
        return Publication::Stale;
    };
    if !demand() {
        return Publication::Stale;
    }
    publish(&mut lock_guard);
    Publication::Accepted
}

fn shared_inputs() -> bool {
    xefg::presents() || framewarp::wanted() || mv_flicker::enabled()
}

fn keep_inputs(boundary: bool, active: bool, shared: bool, requested: u32) -> bool {
    active || shared || (!boundary && requested != 0)
}

/// Invalidates in-flight/pending input capture across an FG toggle-off,
/// generator boundary, or resize: bumps `INPUT_EPOCH` (`Release`) so stale
/// pre-toggle recorder submissions never publish inputs after toggle-off, clears
/// `PENDING`/`SUBMITTED`, and arms lazy `COPIES` trimming.
pub(crate) fn invalidate_inputs(boundary: bool) {
    let mut waiting = held(&PENDING);
    let active = generated_each() != 0 || native_armed();
    let requested = asked();
    if keep_inputs(boundary, active, shared_inputs(), requested) {
        return;
    }
    if !CAPTURE_DIRTY.swap(false, Acquire) && !boundary {
        return;
    }
    INPUT_EPOCH.fetch_add(1, Release);
    let previous = mem::take(&mut *waiting);
    PENDING_ANY.store(false, Relaxed);
    let submitted = held(&SUBMITTED).take();
    held(&SL_EARLIER).take();
    WATCHDOG_RESET_PENDING.store(true, Release);
    TRIM.store(true, Release);
    drop(waiting);
    drop((previous, submitted));
}

fn trim_copies<T: Send + 'static>(
    pool: &Mutex<VecDeque<Arc<T>>>,
    retry: &AtomicBool,
    idle: impl FnOnce() -> bool,
    retire_fn: impl FnOnce(Vec<Arc<T>>),
) {
    let mut lock_guard = match pool.try_lock() {
        Ok(lock_guard) => lock_guard,
        Err(TryLockError::WouldBlock) => return,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
    };
    if !idle() {
        return;
    }
    let mut detached = Vec::new();
    let mut retained = VecDeque::with_capacity(lock_guard.len());
    while let Some(pair) = lock_guard.pop_front() {
        if Arc::strong_count(&pair) == 1 {
            detached.push(pair);
        } else {
            retained.push_back(pair);
        }
    }
    *lock_guard = retained;
    retry.store(!lock_guard.is_empty(), Release);
    drop(lock_guard);
    if !detached.is_empty() {
        retire_fn(detached);
    }
}

/// Lazily trims idle `COPIES` textures (retiring them cleanly off-lock via
/// `host::retire`) whenever FG stays off and no shared consumer wants inputs.
pub(crate) fn clean_idle_inputs() {
    if generated_each() != 0 || native_armed() || shared_inputs() || asked() != 0 {
        return;
    }
    if CAPTURE_DIRTY.load(Acquire) {
        invalidate_inputs(false);
    }
    if TRIM.load(Acquire) {
        let epoch = INPUT_EPOCH.load(Acquire);
        trim_copies(
            &COPIES,
            &TRIM,
            || INPUT_EPOCH.load(Acquire) == epoch && !wants_inputs() && asked() == 0,
            |detached| crate::host::retire(detached),
        );
    }
}

fn format_bytes_per_pixel(format: i32) -> u64 {
    match format {
        1..=4 => 16,            // R32G32B32A32
        9..=22 => 8,            // R16G16B16A16 / R32G32 / D32_FLOAT_S8X24
        33..=38 | 39..=47 => 4, // R16G16 / D32_FLOAT / R32_FLOAT / D24S8
        53..=59 => 2,           // R16 / D16
        _ => 4,                 // R8G8B8A8 / B8G8R8A8 / R10G10B10A2
    }
}

/// Estimated VRAM bytes held in `COPIES` for 1 Hz `fg_state` telemetry.
pub(crate) fn input_copies_vram_bytes() -> u64 {
    let set = held(&COPIES);
    set.iter()
        .map(|this_set| {
            this_set
                .made_for
                .iter()
                .map(|&(item, this_item, format)| {
                    item.saturating_mul(u64::from(this_item))
                        .saturating_mul(format_bytes_per_pixel(format))
                })
                .sum::<u64>()
        })
        .sum()
}

/// Inputs by the title list their dispatch was recorded into, until that
/// list is submitted; `None` records an explicit missed upscale on that list.
static PENDING: Mutex<Vec<(usize, Option<Inputs>)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

/// The last submitted dispatch, until present. `Some(None)` is an explicit
/// miss: a recovery before that same present cannot reuse pre-miss history.
static SUBMITTED: Mutex<Option<Option<Inputs>>> = Mutex::new(None);
static SUBMITTED_GEN: AtomicU64 = AtomicU64::new(0);
/// Tracks whether any newly submitted frame (or missed upscale / invalidation) carried a reset
/// since the last watchdog observation, independent of `carry_reset` on `SUBMITTED` (which stays
/// sticky when FG is off and nobody calls `take_submitted()`).
static WATCHDOG_RESET_PENDING: AtomicBool = AtomicBool::new(false);

fn watchdog_inputs_from(inputs: &Inputs, submit_gen: u64, reset: bool) -> WatchdogInputs {
    WatchdogInputs {
        depth: inputs.copies.depth.clone(),
        vectors: inputs.copies.vectors.clone(),
        hold: inputs.copies.clone(),
        render: inputs.render,
        vectors_size: inputs.vectors_size,
        vectors_scale: inputs.vectors_scale,
        planes: inputs.planes,
        depth_inverted: inputs.depth_inverted,
        reset,
        submit_gen,
    }
}

fn note_watchdog_submitted_reset(incoming_reset: bool) {
    if incoming_reset {
        WATCHDOG_RESET_PENDING.store(true, Release);
    }
}

fn take_watchdog_reset() -> bool {
    WATCHDOG_RESET_PENDING.swap(false, std::sync::atomic::Ordering::AcqRel)
}

/// Non-destructively peeks the most recently submitted depth + motion-vector inputs for
/// `crate::mv_flicker` without ever consuming `SUBMITTED`.
pub(crate) fn peek_submitted_for_watchdog() -> Option<WatchdogInputs> {
    let lock_guard = held(&SUBMITTED);
    let inputs = lock_guard.as_ref()?.as_ref()?;
    let submit_gen = SUBMITTED_GEN.load(Acquire);
    let reset = take_watchdog_reset();
    Some(watchdog_inputs_from(inputs, submit_gen, reset))
}

fn take_submitted() -> Option<Inputs> {
    held(&SUBMITTED).take().flatten()
}

/// `None` means a missed dispatch or no earlier dispatch. A failed copy or
/// missed upscale, like an explicit cut, breaks continuity even if a later
/// dispatch supplies usable resources.
fn carry_reset<T>(
    previous: Option<&mut Option<T>>,
    following: &mut Option<T>,
    reset: impl Fn(&mut T) -> &mut bool,
) {
    if let (Some(prior), Some(input)) = (previous, following) {
        *reset(input) |= prior.as_mut().is_none_or(|earlier| *reset(earlier));
    }
}

fn wants_inputs() -> bool {
    generated_each() != 0 || ((native_armed() || slfg::live()) && asked() != 0) || shared_inputs()
}

fn capture_epoch() -> Option<u64> {
    let epoch = INPUT_EPOCH.load(Acquire);
    if !wants_inputs() {
        return None;
    }
    CAPTURE_DIRTY.store(true, Release);
    Some(epoch)
}

// Since the last report.
/// By generator ([`Generator::index`]).
static GENERATED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// By generator.
static FAILED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
/// Since the start; by generator.
static FEATURES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static COPIES_MADE: AtomicU64 = AtomicU64::new(0);
static COPIES_REFUSED: AtomicU64 = AtomicU64::new(0);

enum Pooled<T> {
    Reused(Arc<T>),
    Room,
    Full,
}

fn take_pooled<T>(
    set: &mut VecDeque<Arc<T>>,
    limit: usize,
    fits: impl Fn(&T) -> bool,
) -> Pooled<T> {
    set.retain(|this_set| fits(this_set) || Arc::strong_count(this_set) > 1);
    if let Some(index) = set
        .iter()
        .position(|this_set| fits(this_set) && Arc::strong_count(this_set) == 1)
        && let Some(copies) = set.remove(index)
    {
        set.push_back(copies.clone());
        return Pooled::Reused(copies);
    }
    if set.len() >= limit {
        Pooled::Full
    } else {
        Pooled::Room
    }
}

fn copies_refused(limit: usize) {
    COPIES_REFUSED.fetch_add(1, Relaxed);
    static SAID: Once = Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            limit,
            "frame generation: every copy of depth and motion vectors is still in flight, so this frame goes without generated frames"
        );
    });
}

fn describe(texture: &ID3D12Resource) -> (D3D12_RESOURCE_DESC, (u64, u32, i32)) {
    // SAFETY: a live resource.
    let descriptor = unsafe { texture.GetDesc() };
    (
        descriptor,
        (descriptor.Width, descriptor.Height, descriptor.Format.0),
    )
}

/// A texture of ours like `desc`, in `state`.
pub(crate) fn texture(
    desc: &D3D12_RESOURCE_DESC,
    current_state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut created: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe {
        host.device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            desc,
            current_state,
            None,
            &mut created,
        )
    } {
        Ok(()) => created.inspect(|this_created| {
            hostmem::committed(Pool::FrameGen, &heap, this_created);
            residency::set_resource(&host.device, this_created, Priority::Critical);
        }),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture of ours could not be made (said once)"
                );
            }
            None
        }
    }
}

/// Our copies for a depth and a motion vector texture of the title: the
/// ones there are if they fit, else new ones.
fn input_copies(
    epoch: u64,
    depth: &ID3D12Resource,
    vectors: &ID3D12Resource,
) -> Option<Arc<InputCopies>> {
    let (depth_descriptor, depth_key) = describe(depth);
    let (vectors_descriptor, vectors_key) = describe(vectors);
    let mut set = current_inputs(&COPIES, &INPUT_EPOCH, epoch)?;
    if !wants_inputs() {
        return None;
    }
    // Arm lazy trim before reusing or allocating so a toggle-off always reclaims idle slots.
    TRIM.store(true, Release);
    let keys = [depth_key, vectors_key];
    match take_pooled(&mut set, COPY_SLOTS, |c| c.made_for == keys) {
        Pooled::Reused(copies) => return Some(copies),
        Pooled::Full => {
            copies_refused(COPY_SLOTS);
            return None;
        }
        Pooled::Room => {}
    }
    // As the title's, less what only its own use needs: a copy is written
    // by copies and read by the feature.
    let like = |mut descriptor: D3D12_RESOURCE_DESC| {
        descriptor.Alignment = 0;
        descriptor.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        descriptor
    };
    let created = Arc::new(InputCopies {
        depth: texture(&like(depth_descriptor), INPUT_REST)?,
        vectors: texture(&like(vectors_descriptor), INPUT_REST)?,
        made_for: [depth_key, vectors_key],
    });
    COPIES_MADE.fetch_add(1, Relaxed);
    tracing::debug!(
        depth = format_args!("{}x{} format {}", depth_key.0, depth_key.1, depth_key.2),
        motion_vectors = format_args!(
            "{}x{} format {}",
            vectors_key.0, vectors_key.1, vectors_key.2
        ),
        "frame generation: copies of the frame's depth and motion vectors made"
    );
    set.push_back(created.clone());
    Some(created)
}

/// What the card's time in [`dispatched`]'s copies goes under
/// (`crate::cardzones`).
pub(crate) const CARD_INPUTS: &str = "layer: frame generation's copies of depth and motion vectors";

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: the frame's depth and motion vectors are copied where the
/// dispatch stands, and its camera is read.
pub(crate) fn dispatched(host_list: &HostList, title_list: This, this_dispatched: &Dispatched) {
    // Streamline (`crate::slfg`) and Intel XeSS FG (`crate::xefg`) tag the same copies.
    let Some(epoch) = capture_epoch() else {
        return;
    };
    let _zone = velo_tracy::zone!("frame generation: copy the frame's inputs");
    let (Some(depth), Some(vectors)) = (
        resource::host_resource(this_dispatched.depth),
        resource::host_resource(this_dispatched.vectors),
    ) else {
        pending_input(epoch, title_list, None);
        return;
    };
    let Some(copies) = input_copies(epoch, depth, vectors) else {
        pending_input(epoch, title_list, None);
        return;
    };
    const COPY_SOURCE: u32 = 0x800;
    list::uses(host_list, this_dispatched.depth, COPY_SOURCE);
    list::uses(host_list, this_dispatched.vectors, COPY_SOURCE);
    barriers::flush(host_list);
    cardzones::own(host_list, CARD_INPUTS);
    host_list.mark_work();
    // SAFETY: an open host list; the title's two textures in the layouts
    // it hands them to its upscaler in, which shaders read and so a copy
    // may (`crate::barriers`); our two, which every list leaves in their
    // state of rest.
    unsafe {
        host_list.list.ResourceBarrier(&[
            transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        host_list.list.CopyResource(&copies.depth, depth);
        host_list.list.CopyResource(&copies.vectors, vectors);
        host_list.list.ResourceBarrier(&[
            transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
        ]);
    }
    host_list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    if mini_pix::active() {
        mini_pix::push_list_op(
            host_list.id(),
            OpKind::FgInputs {
                depth: this_dispatched.depth as u64,
                mv: this_dispatched.vectors as u64,
                hudless: 0,
                reactive: false,
                depth_use_class_before: COPY_SOURCE,
                depth_use_class_after: COPY_SOURCE,
            },
        );
    }
    let inputs = Inputs {
        copies,
        render: this_dispatched.render,
        vectors_size: if this_dispatched.vectors_at_output {
            this_dispatched.upscale
        } else {
            this_dispatched.render
        },
        vectors_scale: this_dispatched.vectors_scale,
        jitter: this_dispatched.jitter,
        reset: this_dispatched.reset,
        planes: this_dispatched.planes,
        fov: this_dispatched.fov,
        depth_inverted: this_dispatched.depth_inverted,
        vectors_jittered: this_dispatched.vectors_jittered,
        vectors_at_output: this_dispatched.vectors_at_output,
        synced_view: this_dispatched.synced_view,
        camera: TITLE_FRAME_INPUTS.get().map_or_else(
            || CAMERA_SOURCE.get().and_then(|read| read()),
            |inputs| inputs.camera,
        ),
        late_input: TITLE_FRAME_INPUTS
            .get()
            .map_or_else(framewarp::sample, |inputs| inputs.late_input),
    };
    pending_input(epoch, title_list, Some(inputs));
}

/// Replaces inputs from an earlier dispatch on `title_list` with a miss marker,
/// clearing the submitted slot only if the list actually reaches submission.
pub(crate) fn missed_upscale(title_list: Option<This>) {
    if let Some(title_list) = title_list
        && let Some(epoch) = capture_epoch()
    {
        pending_input(epoch, title_list, None);
    }
}

fn pending_input(epoch: u64, title_list: This, mut inputs: Option<Inputs>) {
    let lookup_key = if title_list.is_null() {
        0
    } else {
        list::submitted_key(title_list) as usize
    };
    if lookup_key == 0 {
        return;
    }
    publish_current(&PENDING, &INPUT_EPOCH, epoch, wants_inputs, |waiting| {
        CAPTURE_DIRTY.store(true, Release);
        let prior = waiting
            .iter_mut()
            .find(|(k, _)| *k == lookup_key)
            .map(|(_, item)| item);
        carry_reset(prior, &mut inputs, |i| &mut i.reset);
        record_pending(waiting, lookup_key, inputs);
        PENDING_ANY.store(true, Relaxed);
    });
}

fn record_pending<T>(waiting: &mut Vec<(usize, Option<T>)>, lookup_key: usize, inputs: Option<T>) {
    waiting.retain(|(k, _)| *k != lookup_key);
    if waiting.len() >= 8 {
        waiting.remove(0);
        UNSUBMITTED.fetch_add(1, Relaxed);
    }
    waiting.push((lookup_key, inputs));
}

fn take_pending<T>(waiting: &mut Vec<(usize, T)>, list: usize) -> Option<T> {
    let index = waiting
        .iter()
        .position(|(lookup_key, _)| *lookup_key == list)?;
    Some(waiting.remove(index).1)
}

/// The title discards this recording on list reset or destruction. Inputs
/// already moved to SUBMITTED still belong to the upcoming present.
pub(crate) fn discard_recording(current: This) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut waiting = held(&PENDING);
    let _ = take_pending(&mut waiting, current as usize);
    PENDING_ANY.store(!waiting.is_empty(), Relaxed);
}

/// The title submits `lists`, in this order, on the thread that presents:
/// on the card's queue now, or held by their queue and run by the next
/// present at the latest (`crate::queue::release_held`).
pub(crate) fn submitted(lists: &[This]) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut waiting = held(&PENDING);
    for &list in lists {
        if let Some(mut inputs) = take_pending(&mut waiting, list as usize) {
            let incoming_reset = inputs
                .as_ref()
                .map_or(true, |this_inputs| this_inputs.reset);
            note_watchdog_submitted_reset(incoming_reset);
            let mut submitted = held(&SUBMITTED);
            // A dispatch (or miss) no present took: its reset still counts.
            carry_reset(submitted.as_mut(), &mut inputs, |i| &mut i.reset);
            *submitted = Some(inputs);
            SUBMITTED_GEN.fetch_add(1, Release);
        }
    }
    PENDING_ANY.store(!waiting.is_empty(), Relaxed);
}

/// What XeSS frame generation ([`crate::xefg`]) takes of the frame the title presents next.
pub(crate) struct XefgInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    pub(crate) render: [u32; 2],
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) depth_inverted: bool,
    pub(crate) vectors_jittered: bool,
    pub(crate) vectors_at_output: bool,
    pub(crate) camera: Option<([[f32; 4]; 4], [[f32; 4]; 4])>,
    /// Keeps the pooled `Arc<InputCopies>` strong count > 1 while XeSS-FG
    /// holds and reads the tagged depth/MV copies.
    pub(crate) keep: Arc<dyn any::Any + Send + Sync>,
}

/// The inputs of the last frame submitted, taken. Our copies rest in [`INPUT_REST`] between lists.
pub(crate) fn take_for_xefg() -> Option<XefgInputs> {
    take_submitted().map(xefg_inputs)
}

fn xefg_inputs(inputs: Inputs) -> XefgInputs {
    let camera = inputs
        .camera
        .as_ref()
        .and_then(|this_camera| View::of(this_camera, &inputs))
        .map(|item| (single(&item.from_world), single(&item.to_clip)));
    let depth = inputs.copies.depth.clone();
    let vectors = inputs.copies.vectors.clone();
    let keep: Arc<dyn any::Any + Send + Sync> = inputs.copies;
    XefgInputs {
        depth,
        vectors,
        render: inputs.render,
        vectors_size: inputs.vectors_size,
        vectors_scale: inputs.vectors_scale,
        jitter: inputs.jitter,
        reset: inputs.reset,
        depth_inverted: inputs.depth_inverted,
        vectors_jittered: inputs.vectors_jittered,
        vectors_at_output: inputs.vectors_at_output,
        camera,
        keep,
    }
}

/// The state our input copies rest in between lists.
pub(crate) const XEFG_INPUT_STATE: D3D12_RESOURCE_STATES = INPUT_REST;

#[cfg(test)]
#[test]
fn a_discarded_recording_has_no_inputs_when_its_list_is_reused() {
    let mut waiting = vec![(1, "discarded recording"), (2, "another list")];
    assert_eq!(take_pending(&mut waiting, 1), Some("discarded recording"));
    assert_eq!(take_pending(&mut waiting, 1), None);
    assert_eq!(take_pending(&mut waiting, 2), Some("another list"));
}

#[cfg(test)]
#[test]
fn missed_upscale_carries_reset_into_subsequent_recovery() {
    let mut prior: Option<Option<bool>> = Some(None);
    let mut following: Option<bool> = Some(false);
    carry_reset(prior.as_mut(), &mut following, |r| r);
    assert_eq!(following, Some(true));

    // A non-reset prior does not force a reset.
    let mut prior_ok: Option<Option<bool>> = Some(Some(false));
    let mut next_ok: Option<bool> = Some(false);
    carry_reset(prior_ok.as_mut(), &mut next_ok, |r| r);
    assert_eq!(next_ok, Some(false));
}

pub(crate) type M4 = [[f64; 4]; 4];

fn mul(first: &M4, second: &M4) -> M4 {
    let mut output = [[0.0; 4]; 4];
    for (index, table_row) in output.iter_mut().enumerate() {
        for (this_index, v) in table_row.iter_mut().enumerate() {
            *v = (0..4)
                .map(|item| first[index][item] * second[item][this_index])
                .sum();
        }
    }
    output
}

pub(crate) fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|table_row| table_row.map(|this_table_row| this_table_row as f32))
}

/// Upper bound on far-plane distance passed to DLSS-G when a title uses an
/// infinite or very large far plane (`f32::INFINITY` / `f32::MAX`).
const FAR_LIMIT: f64 = 1e30;

/// Left-handed row-vector perspective (`+X` right, `+Y` up, `+Z` forward),
/// matching NVIDIA NGX DLSS-G and Streamline (`sl::Constants`) conventions.
/// Depth maps to `[0, 1]` (or `[1, 0]` when `depth_inverted` is true).
pub(crate) fn perspective_lh(
    near: f64,
    far: f64,
    fov: f64,
    aspect: f64,
    depth_inverted: bool,
) -> Option<(M4, M4, f32)> {
    if !(near.is_finite()
        && !far.is_nan()
        && near > 0.0
        && near < far.min(FAR_LIMIT)
        && fov.is_finite()
        && fov > 0.01
        && fov < 3.1
        && aspect.is_finite()
        && aspect > 0.1
        && aspect < 10.0)
    {
        return None;
    }
    let sy = 1.0 / (fov * 0.5).tan();
    let sx = sy / aspect;
    let (left, right) = match (far >= FAR_LIMIT, depth_inverted) {
        (false, false) => (far / (far - near), -near * far / (far - near)),
        (false, true) => (-near / (far - near), near * far / (far - near)),
        (true, false) => (1.0, -near),
        (true, true) => (0.0, near),
    };
    let to_clip = [
        [sx, 0.0, 0.0, 0.0],
        [0.0, sy, 0.0, 0.0],
        [0.0, 0.0, left, 1.0],
        [0.0, 0.0, right, 0.0],
    ];
    let from_clip = [
        [1.0 / sx, 0.0, 0.0, 0.0],
        [0.0, 1.0 / sy, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0 / right],
        [0.0, 0.0, 1.0, -left / right],
    ];
    if !to_clip
        .iter()
        .chain(&from_clip)
        .flatten()
        .all(|item| item.is_finite())
    {
        return None;
    }
    Some((to_clip, from_clip, far.min(FAR_LIMIT) as f32))
}

/// A camera as the feature wants it: left-handed view space (`+X` right, `+Y`
/// up, `+Z` forward), row vectors standing to the left of each matrix
/// (translation in the fourth row).
#[derive(Clone, Copy)]
pub(crate) struct View {
    /// Camera space (`+Z` forward) to the world, and back.
    pub(crate) to_world: M4,
    pub(crate) from_world: M4,
    /// Camera space (`+Z` forward) to clip space without jitter, and back.
    pub(crate) to_clip: M4,
    pub(crate) from_clip: M4,
    pub(crate) near: f32,
    pub(crate) far: f32,
    /// Radians.
    pub(crate) fov: f32,
    pub(crate) aspect: f32,
    pub(crate) synced: bool,
}

impl View {
    /// From the title's camera, if it is one: finite, its axes of length
    /// one and at right angles, and its projection the one the dispatch
    /// names. Converts the title's right-handed camera basis (`-Z` forward)
    /// into DLSS-G's left-handed view space (`+Z` forward) so `to_clip`,
    /// `from_clip`, `clip_to_prev_clip`, and `axes()` all agree.
    fn of(camera: &Camera, inputs: &Inputs) -> Option<View> {
        Self::of_parts(camera, inputs.planes, inputs.fov, inputs.depth_inverted)
    }

    pub(crate) fn of_parts(
        camera: &Camera,
        planes: [f32; 2],
        dispatch_fov: f32,
        depth_inverted: bool,
    ) -> Option<View> {
        let this_matrix = camera.matrix;
        let axis = |number: usize| {
            [
                f64::from(this_matrix[number][0]),
                f64::from(this_matrix[number][1]),
                f64::from(this_matrix[number][2]),
            ]
        };
        let (right, up, back, location) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |first: [f64; 3], second: [f64; 3]| {
            first[0] * second[0] + first[1] * second[1] + first[2] * second[2]
        };
        let everything = [right, up, back, location];
        if !everything.iter().flatten().all(|item| item.is_finite()) {
            return None;
        }
        let unit = |first: [f64; 3]| (dot(first, first) - 1.0).abs() < 0.02;
        let square = |first: [f64; 3], second: [f64; 3]| dot(first, second).abs() < 0.02;
        if !(unit(right)
            && unit(up)
            && unit(back)
            && square(right, up)
            && square(up, back)
            && square(back, right))
        {
            return None;
        }
        // Whichever way round the record has them (the title swaps the
        // dispatch's two when its depth is inverted).
        if camera.near.is_nan() || camera.far.is_nan() || planes.iter().any(|plane| plane.is_nan())
        {
            return None;
        }
        let (near, far) = (
            f64::from(camera.near.min(camera.far)),
            f64::from(camera.near.max(camera.far)),
        );
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        let (least, most) = (
            f64::from(planes[0].min(planes[1])),
            f64::from(planes[0].max(planes[1])),
        );
        let close = |amount: f64, this_amount: f64| {
            (amount >= FAR_LIMIT && this_amount >= FAR_LIMIT)
                || (amount - this_amount).abs() <= 1e-3 * amount.abs().max(this_amount.abs())
        };
        if !(close(near, least) && close(far, most) && close(fov, f64::from(dispatch_fov))) {
            return None;
        }
        let (to_clip, from_clip, far_clamped) =
            perspective_lh(near, far, fov, aspect, depth_inverted)?;
        // Convert the title's `-Z` forward basis into DLSS-G's `+Z` forward LH view space.
        let forward = [-back[0], -back[1], -back[2]];
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [forward[0], forward[1], forward[2], 0.0],
            [location[0], location[1], location[2], 1.0],
        ];
        // The inverse of an orthonormal basis and translation.
        let from_world = [
            [right[0], up[0], forward[0], 0.0],
            [right[1], up[1], forward[1], 0.0],
            [right[2], up[2], forward[2], 0.0],
            [
                -dot(location, right),
                -dot(location, up),
                -dot(location, forward),
                1.0,
            ],
        ];
        Some(View {
            to_world,
            from_world,
            to_clip,
            from_clip,
            near: near as f32,
            far: far_clamped,
            fov: fov as f32,
            aspect: aspect as f32,
            synced: false,
        })
    }

    /// Validate the CBV lens against the actual upscale, then retain its
    /// verified unjittered projection and world eye without a rounded view
    /// translation. H negates view Z for both the pose and the projection.
    pub(crate) fn synced(
        camera: &crate::rrraw::hit::Camera,
        planes: [f32; 2],
        fov: f32,
        render: [u32; 2],
        depth_inverted: bool,
        title_jitter: [f32; 2],
    ) -> Option<Self> {
        fn reject(check: &'static str, detail: Arguments<'_>) -> Option<View> {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(check, detail = %detail, "VELO_FG_CAMERA=synced rejected CBV camera (said once)");
            }
            None
        }

        if render.contains(&0)
            || planes.iter().any(|plane| plane.is_nan())
            || !fov.is_finite()
            || !camera
                .view_to_world
                .iter()
                .flatten()
                .all(|item| item.is_finite())
            || !camera
                .world_to_view
                .iter()
                .flatten()
                .all(|item| item.is_finite())
            || !camera
                .position
                .iter()
                .all(|this_position| this_position.is_finite())
            || !camera
                .projection
                .iter()
                .flatten()
                .all(|item| item.is_finite())
            || !camera
                .jitter
                .iter()
                .all(|this_jitter| this_jitter.is_finite())
        {
            return reject(
                "nonfinite",
                format_args!("render={render:?} planes={planes:?} fov={fov}"),
            );
        }
        let cam_jitter = camera.jitter_pixels(render);
        if !hit::jitter_matches(cam_jitter, title_jitter) {
            return reject(
                "jitter",
                format_args!("actual={cam_jitter:?} expected={title_jitter:?} render={render:?}"),
            );
        }
        let mut projection = camera.projection.map(|table_row| table_row.map(f64::from));
        projection[2] = projection[2].map(|item| -item);
        let (sx, sy, left, right) = (
            projection[0][0],
            projection[1][1],
            projection[2][2],
            projection[3][2],
        );
        let render_aspect = f64::from(render[0]) / f64::from(render[1]);
        let cam_aspect = if sx > 0.0 && sy > 0.0 {
            sy / sx
        } else {
            f64::NAN
        };
        if !(cam_aspect.is_finite() && cam_aspect > 0.1 && cam_aspect < 10.0)
            || (cam_aspect - render_aspect).abs() > 0.03 * render_aspect
        {
            return reject(
                "aspect",
                format_args!(
                    "actual={cam_aspect:.6} expected={render_aspect:.6} sx={sx:.6} sy={sy:.6} render={render:?}"
                ),
            );
        }
        let near = f64::from(planes[0].min(planes[1]));
        let far = f64::from(planes[0].max(planes[1]));
        let Some((expected, _, far_clamped)) =
            perspective_lh(near, far, f64::from(fov), cam_aspect, depth_inverted)
        else {
            return reject(
                "nonfinite",
                format_args!(
                    "perspective_lh rejected near={near} far={far} fov={fov} aspect={cam_aspect:.6}"
                ),
            );
        };
        let (expected_sx, expected_sy) = (expected[0][0], expected[1][1]);
        if (sx - expected_sx).abs() > 1e-3 * expected_sx.abs()
            || (sy - expected_sy).abs() > 1e-3 * expected_sy.abs()
        {
            return reject(
                "sy",
                format_args!(
                    "actual=({sx:.6}, {sy:.6}) expected=({expected_sx:.6}, {expected_sy:.6}) fov={fov:.6} aspect={cam_aspect:.6}"
                ),
            );
        }
        if (projection[2][3] - 1.0).abs() > 1e-5 || projection[3][3].abs() > 1e-5 {
            return reject(
                "offdiag",
                format_args!(
                    "p[2][3]={} (expected 1.0) p[3][3]={} (expected 0.0)",
                    projection[2][3], projection[3][3]
                ),
            );
        }
        for (r, table_row) in projection.iter().enumerate() {
            for (c, &actual) in table_row.iter().enumerate() {
                if matches!((r, c), (0, 0) | (1, 1) | (2, 2) | (2, 3) | (3, 2) | (3, 3)) {
                    continue;
                }
                if actual.abs() > 1e-4 {
                    return reject("offdiag", format_args!("p[{r}][{c}]={actual} expected=0.0"));
                }
            }
        }
        let (expected_a, expected_b) = (expected[2][2], expected[3][2]);
        let b_ok = right.abs() > 1e-12 && (right - expected_b).abs() <= 1e-3 * expected_b.abs();
        let a_matches_expected = (left - expected_a).abs() <= 1e-3 * expected_a.abs().max(1e-3);
        let a_matches_infinite_rz =
            depth_inverted && left.abs() <= 1e-4 && (right - near).abs() <= 1e-3 * near;
        if !b_ok || !(a_matches_expected || a_matches_infinite_rz) {
            return reject(
                "depth",
                format_args!(
                    "actual=(a={left:.6e}, b={right:.6e}) expected=(a={expected_a:.6e}, b={expected_b:.6e}) near={near:.6e} far={far:.6e} inv={depth_inverted}"
                ),
            );
        }
        let from_clip = [
            [1.0 / sx, 0.0, 0.0, 0.0],
            [0.0, 1.0 / sy, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0 / right],
            [0.0, 0.0, 1.0, -left / right],
        ];
        if !from_clip.iter().flatten().all(|item| item.is_finite()) {
            return reject(
                "nonfinite",
                format_args!("from_clip nonfinite sx={sx} sy={sy} a={left} b={right}"),
            );
        }
        let mut to_world = camera
            .view_to_world
            .map(|table_row| table_row.map(f64::from));
        to_world[2] = to_world[2].map(|item| -item);
        to_world[3][..3].copy_from_slice(&camera.position.map(f64::from));
        let mut from_world = camera
            .world_to_view
            .map(|table_row| table_row.map(f64::from));
        for table_row in &mut from_world[..3] {
            table_row[2] = -table_row[2];
        }
        for index in 0..3 {
            from_world[3][index] = -(0..3)
                .map(|this_index| to_world[3][this_index] * from_world[this_index][index])
                .sum::<f64>();
        }
        Some(View {
            to_world,
            from_world,
            to_clip: projection,
            from_clip,
            near: near as f32,
            far: far_clamped,
            fov,
            aspect: cam_aspect as f32,
            synced: true,
        })
    }

    /// This camera's clip space to `other`'s.
    pub(crate) fn clip_to_clip_of(&self, resource_view: &View) -> M4 {
        if self.synced && resource_view.synced {
            let mut to_world = self.to_world;
            let mut from_world = resource_view.from_world;
            for axis in 0..3 {
                to_world[3][axis] -= resource_view.to_world[3][axis];
                from_world[3][axis] = 0.0;
            }
            return mul(
                &mul(&self.from_clip, &mul(&to_world, &from_world)),
                &resource_view.to_clip,
            );
        }
        mul(
            &mul(
                &mul(&self.from_clip, &self.to_world),
                &resource_view.from_world,
            ),
            &resource_view.to_clip,
        )
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    pub(crate) fn axes(&self) -> [[f32; 3]; 4] {
        let table_row = |number: usize| [0, 1, 2].map(|item| self.to_world[number][item] as f32);
        [table_row(0), table_row(1), table_row(2), table_row(3)]
    }
}

/// World-to-view and unjittered view-to-clip matrices (row-major, row vectors) for DLSS Ray
/// Reconstruction (`crate::dlss`), or `None` if no matching camera record is available.
pub(crate) fn camera_matrices(
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
) -> Option<[[[f32; 4]; 4]; 2]> {
    let camera = TITLE_FRAME_INPUTS.get().map_or_else(
        || CAMERA_SOURCE.get().and_then(|read| read()),
        |inputs| inputs.camera,
    )?;
    let resource_view = View::of_parts(&camera, planes, fov, depth_inverted)?;
    Some([
        single(&resource_view.from_world),
        single(&resource_view.to_clip),
    ])
}

struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
}

/// The pictures of ours a frame goes through: the title's own, kept until
/// it is shown, and the generated ones; and our copies of the planes the
/// title lays over its picture, each with the format it is read in.
struct Pictures {
    kept: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    over: Vec<(ID3D12Resource, DXGI_FORMAT)>,
    made_for: (u32, u32, i32),
    /// Width, height and format of each of the title's planes over it.
    over_for: Vec<(u64, u32, i32)>,
}

/// What a generator's feature is made for: one is made again when any of
/// it changes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    generator: Generator,
    /// The pictures' width, height and format.
    picture: (u32, u32, i32),
    render: [u32; 2],
    /// FSR's creation flags ([`crate::fsrfg::flags`]); 0 for DLSS.
    flags: u32,
}

/// A generator's feature: NGX's, or AMD's context.
struct Feature {
    of: Of,
    made_for: Made,
}

enum Of {
    Ngx(NgxFeature),
    Fsr(fsrfg::Context),
    Mvfg(mvfg::Context),
}

/// NGX's feature and the map it is evaluated with.
struct NgxFeature {
    handle: usize,
    params: usize,
}

static NGX_FEATURE_VRAM_BYTES: AtomicU64 = AtomicU64::new(0);
static LAST_NGX_ERROR: AtomicU32 = AtomicU32::new(0);
static NATIVE_TAG_DROPS: AtomicU64 = AtomicU64::new(0);
static NATIVE_REARMS: AtomicU64 = AtomicU64::new(0);

impl Drop for NgxFeature {
    fn drop(&mut self) {
        NGX_FEATURE_VRAM_BYTES.store(0, Relaxed);
        let Some(ngx) = dlss::ngx() else {
            return;
        };
        let _held = dlss::lock();
        // SAFETY: a handle and a map from the core; every list of ours that
        // evaluated the feature has run ([`Presenting::retire`], or waited
        // for when frame generation goes off: [`switch`]).
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = %result_text(result), "DLSS frame generation: the feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Shown {
    Generated(usize),
    Kept,
}

impl Shown {
    fn nth(self, latest: u32) -> u32 {
        match self {
            Shown::Generated(generated) => generated as u32,
            Shown::Kept => latest,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Waiting {
    slot: usize,
    shown: Shown,
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Cadence {
    due: Option<Instant>,
    shown: Option<Instant>,
}

const SLOTS: usize = 2;
const MADE_POLL: Duration = Duration::from_micros(250);
const FORCED_GAP: Duration = Duration::from_micros(1_500);

fn cadence_due(
    cadence: Cadence,
    created: Instant,
    nth: u32,
    last: u32,
    step: Duration,
    instant: Instant,
) -> Instant {
    let floor = step * 3 / 4;
    let ideal = created + step * nth;
    let paced = cadence.due.map_or(ideal, |due| {
        let lagging = (due + step).saturating_duration_since(ideal) > step / 2;
        due + if lagging { step * 7 / 8 } else { step }
    });
    let latest = instant
        .checked_sub(floor * last.saturating_sub(nth))
        .unwrap_or(instant);
    let later = cadence.shown.map_or(created, |displayed| displayed + floor);
    paced.min(latest).max(created).max(later)
}

fn forced_at(cadence: Cadence, current_time: Instant) -> Instant {
    cadence.shown.map_or(current_time, |displayed| {
        (displayed + FORCED_GAP).max(current_time)
    })
}

fn reuse_by(present: Instant, interval: Duration, step: Duration) -> Instant {
    present + interval * 2 - step / 4
}

struct Batch {
    pictures: Arc<Pictures>,
    eval: u64,
    reflex_frame: u64,
    present: u64,
    last: u32,
    step: Duration,
    by: Instant,
    made: Option<Instant>,
    warp: Option<WarpBatch>,
    read: u64,
}

struct WarpBatch {
    motion: framewarp::Motion,
    copies: Arc<InputCopies>,
    depth_inverted: bool,
    generated: u32,
}

/// Everything the presenting side has, under one lock: the thread that
/// presents the title's frames and [`pacer`] take turns.
/// Outcome of submitting one of [`Presenting`]'s command lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunOutcome {
    /// Submitted and fence signalled cleanly.
    Submitted,
    /// Not submitted (recording returned false, or pre-execute failure).
    NotSubmitted,
    /// `ExecuteCommandLists` ran, but `Signal()` failed; the allocator/list is
    /// quarantined and callers MUST retain all referenced resource leases until
    /// the executing queue is proven drained.
    SignalFailed,
}

impl RunOutcome {
    fn submitted(self) -> bool {
        self == Self::Submitted
    }
}

struct Presenting {
    swap_chain: IDXGISwapChain3,
    /// Swap-chain-bound dedicated `PresentQueue` (`None` when swap chain is owned by `GRAPHICS`).
    present_queue: Option<Arc<PresentQueue>>,
    /// The size and format of the swap chain's buffers.
    window: ([u32; 2], DXGI_FORMAT),
    fence: ID3D12Fence,
    /// The value last signalled behind a list of ours (shared monotonically
    /// across `GRAPHICS` eval/prepare and `PresentQueue` show/warp lists).
    sent: u64,
    /// Queue-local completion fence used strictly on `GRAPHICS` for quarantine
    /// recovery so `wait()` NEVER signals or rewinds the shared `fence`.
    graphics_drain_fence: ID3D12Fence,
    graphics_drain_sent: u64,
    shown_fence: ID3D12Fence,
    shown_sent: u64,
    shown_lists: Vec<OwnList>,
    warp_read: u64,
    /// Set if `ExecuteCommandLists` ran on `GRAPHICS` and `Signal()` failed.
    quarantined_graphics: bool,
    /// Set if `ExecuteCommandLists` ran on `PresentQueue` and `Signal()` failed.
    quarantined_present_queue: bool,
    lists: Vec<OwnList>,
    /// Submitted lists whose post-execute `Signal()` failed; held alive and
    /// never reused until a proven queue-local drain completes.
    quarantined_lists: Vec<OwnList>,
    /// Resources (Warp input leases, title textures, panels, old Warp contexts)
    /// held alive until the executing queue is proven drained.
    quarantined_objects: Vec<Box<dyn any::Any + Send>>,
    pictures: [Option<Arc<Pictures>>; SLOTS],
    batches: [Option<Batch>; SLOTS],
    next_slot: usize,
    cadence: Cadence,
    feature: Option<Arc<Feature>>,
    /// What a feature that could not be made was asked for: not asked again.
    refused: Option<Made>,
    retiring: Vec<(u64, u64, Box<dyn any::Any + Send>)>,
    waiting: VecDeque<Waiting>,
    /// The title's last present, and the time between its presents.
    last: Option<Instant>,
    interval: Duration,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    /// True if `earlier` came from a real title camera record (false = `View::projection_only`).
    earlier_has_camera: bool,
    /// Active configured multiplier/generator from `switch()`, preserved across Map-screen pauses.
    configured_each: u32,
    configured_generator: Option<Generator>,
    /// Consecutive frames lacking 3D upscaler inputs while native FG is armed.
    untagged_streak: u32,
    /// True while `GENERATED_EACH` is paused to `0` during Map / Pause screens.
    paused_no_inputs: bool,
    warp: Option<framewarp::Context>,
    warp_earlier: Option<framewarp::Stamp>,
    warp_omega: [f64; 2],
    was_bare: bool,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: bool,
    /// The time between the title's last two presents.
    step: Duration,
    failures: u32,
    /// True after a single transient `0xBAD0_0002` (`PlatformError`) evaluation
    /// triggered a clean NGX feature recreate with `DLSSG.Reset = 1`.
    platform_error_retried: bool,
}

// SAFETY: host objects that are free-threaded (a swap chain, a fence, lists
// used by whoever holds the lock) and plain values.
unsafe impl Send for Presenting {}
// SAFETY: two integers that name NGX objects, used under `crate::dlss::lock`.
unsafe impl Send for NgxFeature {}
// SAFETY: as above.
unsafe impl Sync for NgxFeature {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);
/// Set when a native FG toggle-off drain timed out and kept `PRESENTING` alive
/// so subsequent presents retry retirement without waiting for a resize.
static PENDING_RETIRE: AtomicBool = AtomicBool::new(false);

/// Told when [`Presenting::waiting`] gains a picture.
static WAITING: Condvar = Condvar::new();
static PACER_WAKE: OnceLock<usize> = OnceLock::new();

const DEFAULT_FG_SPIN_US: u64 = 750;
const MAX_FG_SPIN_US: u64 = 3000;

fn parse_fg_spin_us(contents: Option<&str>) -> u64 {
    contents
        .and_then(|this_text| this_text.trim().parse::<u64>().ok())
        .map_or(DEFAULT_FG_SPIN_US, |micros| micros.min(MAX_FG_SPIN_US))
}

fn fg_spin_margin() -> Duration {
    static MARGIN: OnceLock<Duration> = OnceLock::new();
    *MARGIN.get_or_init(|| {
        let raw_value = env::var("VELO_FG_SPIN_US").ok();
        let us = parse_fg_spin_us(raw_value.as_deref());
        if raw_value.is_some() {
            tracing::info!(
                spin_us = us,
                "frame generation pacer: spin tail configured (VELO_FG_SPIN_US)"
            );
        }
        Duration::from_micros(us)
    })
}

struct PacerTimer(Win32::Foundation::HANDLE);

impl PacerTimer {
    fn new() -> Option<Self> {
        use windows_sys::Win32::System::Threading::*;
        // SAFETY: unnamed, auto-reset timer without custom security attributes.
        let raw_handle = unsafe {
            CreateWaitableTimerExW(
                ptr::null(),
                ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        (!raw_handle.is_null()).then_some(Self(raw_handle))
    }

    fn wait(&self, deadline: Instant, wake: usize) {
        use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{
            INFINITE, SetWaitableTimer, WaitForMultipleObjects,
        };
        let duration = deadline.saturating_duration_since(Instant::now());
        let spin = fg_spin_margin();
        let sleep = duration.saturating_sub(spin);
        if !sleep.is_zero() {
            let ticks = -((sleep.as_nanos() / 100).max(1) as i64);
            // SAFETY: the relative due time and both handles remain valid for the wait.
            unsafe {
                if SetWaitableTimer(self.0, &ticks, 0, None, ptr::null(), 0) == 0 {
                    thread::sleep(sleep);
                } else if WaitForMultipleObjects(2, [self.0, wake as HANDLE].as_ptr(), 0, INFINITE)
                    != WAIT_OBJECT_0
                {
                    return;
                }
            }
        }
        // Instant is backed by QPC on Windows.
        while Instant::now() < deadline {
            hint::spin_loop();
        }
    }
}

impl Drop for PacerTimer {
    fn drop(&mut self) {
        // SAFETY: this is the timer's only owner.
        unsafe { Win32::Foundation::CloseHandle(self.0) };
    }
}

// A generated picture requires HUD compositing whenever a warp batch was
// prepared. If its descriptor slot is busy, keep the next real flip in order.
fn skip_paced_picture(shown: Shown, warp_batch: bool, has_output: bool) -> bool {
    matches!(shown, Shown::Generated(_)) && warp_batch && !has_output
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BackStep {
    Copy,
    Stretch,
    Layers,
    Panel,
    Ingame,
    Marker,
}

#[derive(Clone, Copy, Debug)]
struct BackWork {
    copy: bool,
    stretch: bool,
    layered: bool,
    panel: bool,
    marker: bool,
}

fn back_plan(workload: BackWork) -> impl Iterator<Item = (BackStep, D3D12_RESOURCE_STATES)> {
    let mut current_state = D3D12_RESOURCE_STATE_PRESENT;
    [
        (
            workload.copy,
            BackStep::Copy,
            Some(D3D12_RESOURCE_STATE_COPY_DEST),
        ),
        (
            workload.stretch,
            BackStep::Stretch,
            Some(D3D12_RESOURCE_STATE_RENDER_TARGET),
        ),
        (
            workload.layered,
            BackStep::Layers,
            Some(D3D12_RESOURCE_STATE_RENDER_TARGET),
        ),
        (
            workload.panel,
            BackStep::Panel,
            Some(D3D12_RESOURCE_STATE_COPY_DEST),
        ),
        (true, BackStep::Ingame, None),
        (
            workload.marker,
            BackStep::Marker,
            Some(D3D12_RESOURCE_STATE_RENDER_TARGET),
        ),
    ]
    .into_iter()
    .filter(|(desired, ..)| *desired)
    .map(move |(_, step, needs)| {
        current_state = needs.unwrap_or(current_state);
        (step, current_state)
    })
}

#[cfg(test)]
mod back_plan_tests {
    use super::{BackStep, BackWork, back_plan};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT,
        D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATES,
    };

    fn work(duplicate: bool, stretch: bool, layered: bool, panel: bool) -> BackWork {
        BackWork {
            copy: duplicate,
            stretch,
            layered,
            panel,
            marker: false,
        }
    }

    fn ingame_state(back_work: BackWork) -> D3D12_RESOURCE_STATES {
        let chosen_plan: Vec<_> = back_plan(back_work).collect();
        assert_eq!(
            chosen_plan
                .iter()
                .filter(|this_plan| this_plan.0 == BackStep::Ingame)
                .count(),
            1,
            "{back_work:?}"
        );
        let ingame = chosen_plan
            .iter()
            .position(|this_plan| this_plan.0 == BackStep::Ingame)
            .expect("ingame step");
        assert_eq!(
            ingame,
            chosen_plan.len() - 1 - usize::from(back_work.marker),
            "{back_work:?}"
        );
        chosen_plan[ingame].1
    }

    #[test]
    fn the_overlay_is_told_the_state_each_fg_path_leaves_the_buffer_in() {
        let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let target = D3D12_RESOURCE_STATE_RENDER_TARGET;
        let present = D3D12_RESOURCE_STATE_PRESENT;
        assert_eq!(
            ingame_state(work(true, false, false, false)),
            copy_dest,
            "a whole-picture copy"
        );
        assert_eq!(
            ingame_state(work(false, true, false, false)),
            target,
            "a stretched picture"
        );
        assert_eq!(
            ingame_state(work(false, false, false, false)),
            present,
            "a direct warp"
        );
        assert_eq!(
            ingame_state(work(false, false, true, false)),
            target,
            "a direct warp under planes"
        );
        assert_eq!(
            ingame_state(work(true, false, true, false)),
            target,
            "a copy under planes"
        );
        assert_eq!(
            ingame_state(work(false, true, true, false)),
            target,
            "a stretch under planes"
        );
        for (duplicate, stretch, layered) in [
            (true, false, false),
            (false, true, false),
            (false, false, false),
            (false, false, true),
        ] {
            assert_eq!(
                ingame_state(work(duplicate, stretch, layered, true)),
                copy_dest,
                "the legacy panel last"
            );
        }
    }

    #[test]
    fn every_step_runs_in_the_state_it_needs_and_in_order() {
        for bit_pattern in 0..16u8 {
            let w = work(
                bit_pattern & 1 != 0,
                bit_pattern & 2 != 0,
                bit_pattern & 4 != 0,
                bit_pattern & 8 != 0,
            );
            let chosen_plan: Vec<_> = back_plan(w).collect();
            let desired = [w.copy, w.stretch, w.layered, w.panel, true];
            let steps = [
                BackStep::Copy,
                BackStep::Stretch,
                BackStep::Layers,
                BackStep::Panel,
                BackStep::Ingame,
            ];
            let expected: Vec<_> = steps
                .iter()
                .zip(desired)
                .filter(|(_, enabled)| *enabled)
                .map(|(this_step, _)| *this_step)
                .collect();
            assert_eq!(
                chosen_plan
                    .iter()
                    .map(|this_plan| this_plan.0)
                    .collect::<Vec<_>>(),
                expected,
                "{w:?}"
            );
            for (step, location) in &chosen_plan {
                match step {
                    BackStep::Copy | BackStep::Panel => {
                        assert_eq!(*location, D3D12_RESOURCE_STATE_COPY_DEST, "{w:?}")
                    }
                    BackStep::Stretch | BackStep::Layers => {
                        assert_eq!(*location, D3D12_RESOURCE_STATE_RENDER_TARGET, "{w:?}")
                    }
                    BackStep::Ingame => {}
                    BackStep::Marker => {
                        assert_eq!(*location, D3D12_RESOURCE_STATE_RENDER_TARGET, "{w:?}")
                    }
                }
            }
            let earlier = chosen_plan
                .iter()
                .rev()
                .nth(1)
                .map_or(D3D12_RESOURCE_STATE_PRESENT, |value| value.1);
            assert_eq!(ingame_state(w), earlier, "{w:?}");
        }
    }

    #[test]
    fn the_present_marker_is_painted_last_as_a_render_target_on_every_fg_path() {
        for bit_pattern in 0..16u8 {
            let unmarked = work(
                bit_pattern & 1 != 0,
                bit_pattern & 2 != 0,
                bit_pattern & 4 != 0,
                bit_pattern & 8 != 0,
            );
            assert!(
                back_plan(unmarked).all(|(step, _)| step != BackStep::Marker),
                "{unmarked:?}"
            );
            let marked = BackWork {
                marker: true,
                ..unmarked
            };
            let chosen_plan: Vec<_> = back_plan(marked).collect();
            assert_eq!(
                chosen_plan.last(),
                Some(&(BackStep::Marker, D3D12_RESOURCE_STATE_RENDER_TARGET)),
                "{marked:?}"
            );
            assert_eq!(
                chosen_plan
                    .iter()
                    .filter(|this_plan| this_plan.0 == BackStep::Marker)
                    .count(),
                1,
                "{marked:?}"
            );
            assert_eq!(
                chosen_plan[..chosen_plan.len() - 1]
                    .iter()
                    .map(|item| item.0)
                    .collect::<Vec<_>>(),
                back_plan(unmarked).map(|item| item.0).collect::<Vec<_>>(),
                "{marked:?}"
            );
            assert_eq!(ingame_state(marked), ingame_state(unmarked), "{marked:?}");
        }
    }
}

#[cfg(test)]
#[test]
fn missing_warp_slot_drops_only_the_generated_picture() {
    assert!(skip_paced_picture(Shown::Generated(0), true, false));
    assert!(!skip_paced_picture(Shown::Kept, true, false));
    assert!(!skip_paced_picture(Shown::Generated(0), false, false));
    assert!(!skip_paced_picture(Shown::Generated(0), true, true));
}

#[cfg(test)]
#[test]
fn output_refresh_is_reused_until_the_display_or_swap_chain_changes() {
    let mut limit = DisplayCap::default();
    limit.refresh_if_changed((1, 0), || Some(120));
    limit.refresh_if_changed((1, 0), || panic!("same output revision"));
    assert_eq!(limit.refresh, Some(120));
    limit.refresh_if_changed((1, 1), || Some(144));
    assert_eq!(limit.refresh, Some(144));
    limit.refresh_if_changed((2, 1), || None);
    assert_eq!(limit.refresh, None);
}

fn wake_pacer() {
    WAITING.notify_one();
    if let Some(&wake) = PACER_WAKE.get().filter(|&&wake| wake != 0) {
        // SAFETY: a process-lifetime auto-reset event.
        unsafe { Win32::System::Threading::SetEvent(wake as _) };
    }
}

fn own_list(host: &Host) -> windows::core::Result<OwnList> {
    unsafe {
        let allocator: ID3D12CommandAllocator = host
            .device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList =
            host.device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
        list.Close()?;
        Ok(OwnList {
            allocator,
            list,
            sent: 0,
        })
    }
}

fn reflex_frame_or_active(frame: u64) -> u64 {
    if frame != 0 {
        frame
    } else {
        reflex::active_present_frame()
    }
}

impl Presenting {
    fn new(
        host: &Host,
        swap_chain: &IDXGISwapChain3,
        present_queue: Option<Arc<PresentQueue>>,
        window: ([u32; 2], DXGI_FORMAT),
    ) -> Option<Presenting> {
        // SAFETY: plain object creation.
        let fence = unsafe {
            host.device
                .CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE)
        }
        .ok()?;
        let graphics_drain_fence = unsafe {
            host.device
                .CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE)
        }
        .ok()?;
        let shown_fence = unsafe {
            host.device
                .CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE)
        }
        .ok()?;
        Some(Presenting {
            swap_chain: swap_chain.clone(),
            present_queue,
            window,
            fence,
            sent: 0,
            graphics_drain_fence,
            graphics_drain_sent: 0,
            shown_fence,
            shown_sent: 0,
            shown_lists: Vec::new(),
            warp_read: 0,
            quarantined_graphics: false,
            quarantined_present_queue: false,
            lists: Vec::new(),
            quarantined_lists: Vec::new(),
            quarantined_objects: Vec::new(),
            pictures: [None, None],
            batches: [None, None],
            next_slot: 0,
            cadence: Cadence::default(),
            feature: None,
            refused: None,
            retiring: Vec::new(),
            waiting: VecDeque::new(),
            last: None,
            interval: Duration::from_micros(33_333),
            earlier: None,
            earlier_has_camera: false,
            configured_each: 0,
            configured_generator: None,
            untagged_streak: 0,
            paused_no_inputs: false,
            warp: None,
            warp_earlier: None,
            warp_omega: [0.0; 2],
            was_bare: false,
            anew: true,
            step: Duration::from_micros(33_333),
            failures: 0,
            platform_error_retried: false,
        })
    }

    fn is_quarantined(&self) -> bool {
        self.quarantined_graphics || self.quarantined_present_queue
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has), runs it on the graphics queue and
    /// signals our fence behind it. A rejected recording is closed without
    /// being submitted. If `Signal()` fails after `ExecuteCommandLists`, the
    /// submitted allocator/list is quarantined instead of reused and
    /// [`RunOutcome::SignalFailed`] is returned so callers quarantine input leases.
    #[inline(never)]
    fn run(
        &mut self,
        host: &Host,
        after_shown: u64,
        record: impl FnOnce(&ID3D12GraphicsCommandList) -> bool,
    ) -> RunOutcome {
        if self.is_quarantined() {
            return RunOutcome::NotSubmitted;
        }
        let Some((finished, _)) = self.collect() else {
            return RunOutcome::NotSubmitted;
        };
        let index = match self
            .lists
            .iter()
            .position(|this_list| this_list.sent <= finished)
        {
            Some(i) => i,
            None => match own_list(host) {
                Ok(list) => {
                    self.lists.push(list);
                    self.lists.len() - 1
                }
                Err(e) => {
                    crate::pacing::unpaced!(warn, error = %e, "frame generation: no host list");
                    return RunOutcome::NotSubmitted;
                }
            },
        };
        let has_pq = self.present_queue.is_some();
        let following = self.sent + 1;
        // SAFETY: the list's last run has finished; `record` records into
        // an open list; the list is closed before it runs.
        let prepared = unsafe {
            let owned = &mut self.lists[index];
            (|| -> windows::core::Result<bool> {
                owned.allocator.Reset()?;
                owned.list.Reset(&owned.allocator, None)?;
                let submit = record(&owned.list);
                owned.list.Close()?;
                if submit && has_pq && after_shown != 0 {
                    host.with_queue(GRAPHICS, |g| g.Wait(&self.shown_fence, after_shown))?;
                }
                Ok(submit)
            })()
        };
        match prepared {
            Ok(false) => RunOutcome::NotSubmitted,
            Err(e) => {
                crate::pacing::unpaced!(warn, error = %e, "frame generation: a list of ours did not run");
                RunOutcome::NotSubmitted
            }
            Ok(true) => {
                let run_outcome = host.with_graphics_queue(|| {
                    host.run_own(&self.lists[index].list, &self.fence, following)
                });
                match run_outcome {
                    OwnRun::Submitted => {
                        self.sent = following;
                        self.lists[index].sent = following;
                        RunOutcome::Submitted
                    }
                    OwnRun::NotSubmitted(e) => {
                        crate::pacing::unpaced!(warn, error = %e, "frame generation: a list of ours did not submit");
                        RunOutcome::NotSubmitted
                    }
                    OwnRun::SignalFailed(e) => {
                        crate::pacing::unpaced!(
                            warn,
                            error = %e,
                            "frame generation: GRAPHICS fence signal failed after execute; quarantining list and leases until drain"
                        );
                        let bad = self.lists.swap_remove(index);
                        self.quarantined_lists.push(bad);
                        self.quarantined_graphics = true;
                        RunOutcome::SignalFailed
                    }
                }
            }
        }
    }

    fn collect(&mut self) -> Option<(u64, u64)> {
        let (finished, displayed) = unsafe {
            (
                self.fence.GetCompletedValue(),
                self.shown_fence.GetCompletedValue(),
            )
        };
        if finished == u64::MAX || displayed == u64::MAX {
            return None;
        }
        self.retiring
            .retain(|(value, shown_value, _)| *value > finished || *shown_value > displayed);
        Some((finished, displayed))
    }

    fn run_on_present_queue(
        &mut self,
        host: &Host,
        eval: u64,
        frame_id: u64,
        record: impl FnOnce(&ID3D12GraphicsCommandList) -> bool,
    ) -> RunOutcome {
        if self.is_quarantined() {
            return RunOutcome::NotSubmitted;
        }
        let Some(pq) = self.present_queue.clone() else {
            return RunOutcome::NotSubmitted;
        };
        if pq.is_quarantined() {
            return RunOutcome::NotSubmitted;
        }
        let Some((_, shown_finished)) = self.collect() else {
            return RunOutcome::NotSubmitted;
        };
        let index = match self
            .shown_lists
            .iter()
            .position(|shown_list| shown_list.sent <= shown_finished)
        {
            Some(i) => i,
            None => match own_list(host) {
                Ok(list) => {
                    self.shown_lists.push(list);
                    self.shown_lists.len() - 1
                }
                Err(e) => {
                    crate::pacing::unpaced!(warn, error = %e, "frame generation: no PresentQueue list");
                    return RunOutcome::NotSubmitted;
                }
            },
        };
        let queue = pq.queue();
        let following = self.shown_sent + 1;
        let prepared = unsafe {
            let shown_list = &mut self.shown_lists[index];
            (|| -> windows::core::Result<Option<ID3D12CommandList>> {
                shown_list.allocator.Reset()?;
                shown_list.list.Reset(&shown_list.allocator, None)?;
                let submit = record(&shown_list.list);
                shown_list.list.Close()?;
                if !submit {
                    return Ok(None);
                }
                let command: ID3D12CommandList = shown_list.list.cast()?;
                if eval != 0 {
                    queue.Wait(&self.fence, eval)?;
                }
                Ok(Some(command))
            })()
        };
        match prepared {
            Ok(None) => RunOutcome::NotSubmitted,
            Err(e) => {
                crate::pacing::unpaced!(warn, error = %e, "frame generation: PresentQueue list did not submit");
                RunOutcome::NotSubmitted
            }
            Ok(Some(command)) => {
                if frame_id != 0 {
                    reflex::async_frame_marker(
                        queue,
                        frame_id,
                        AsyncKind::OutOfBandRenderSubmitStart,
                    );
                }
                // SAFETY: closed, validated command list submitted on the owning queue.
                unsafe { queue.ExecuteCommandLists(&[Some(command)]) };
                if frame_id != 0 {
                    reflex::async_frame_marker(
                        queue,
                        frame_id,
                        AsyncKind::OutOfBandRenderSubmitEnd,
                    );
                }
                // SAFETY: monotonic signal behind the submitted list on the owning queue.
                let signature = unsafe { queue.Signal(&self.shown_fence, following) };
                match signature {
                    Ok(()) => {
                        self.shown_sent = following;
                        self.shown_lists[index].sent = following;
                        RunOutcome::Submitted
                    }
                    Err(e) => {
                        crate::pacing::unpaced!(
                            warn,
                            error = %e,
                            "frame generation: PresentQueue fence signal failed after execute; quarantining list and leases until drain"
                        );
                        let bad = self.shown_lists.swap_remove(index);
                        self.quarantined_lists.push(bad);
                        self.quarantined_present_queue = true;
                        RunOutcome::SignalFailed
                    }
                }
            }
        }
    }

    /// Keeps `thing` until the list of ours run last has finished.
    fn retire(&mut self, thing: Box<dyn any::Any + Send>) {
        self.retiring.push((self.sent, self.shown_sent, thing));
    }

    /// Retires `thing` normally on [`RunOutcome::Submitted`], or holds it in
    /// `quarantined_objects` on [`RunOutcome::SignalFailed`] so live GPU inputs
    /// cannot be recycled while an untracked list still reads them.
    fn hold_for_run(&mut self, outcome: RunOutcome, thing: Box<dyn any::Any + Send>) {
        match outcome {
            RunOutcome::Submitted => self.retire(thing),
            RunOutcome::SignalFailed => self.quarantined_objects.push(thing),
            RunOutcome::NotSubmitted => {}
        }
    }

    fn show(&mut self, host: &Host, slot: usize, displayed: Shown) {
        if self.is_quarantined() {
            return;
        }
        self.copy_and_present(host, slot, displayed);
    }

    fn release(&mut self, host: &Host, which: impl Fn(&Presenting, Waiting) -> bool) {
        let waiting = mem::take(&mut self.waiting);
        let (released, retained): (VecDeque<_>, VecDeque<_>) = waiting
            .into_iter()
            .partition(|this_waiting| which(self, *this_waiting));
        self.waiting = retained;
        for item in released {
            match item.shown {
                Shown::Generated(_) => {
                    DROPPED.fetch_add(1, Relaxed);
                }
                Shown::Kept => {
                    LATE.fetch_add(1, Relaxed);
                    let location = forced_at(self.cadence, Instant::now());
                    while Instant::now() < location {
                        hint::spin_loop();
                    }
                    self.show_now(host, item.slot);
                }
            }
        }
    }

    fn next_due(&mut self) -> Option<Option<Instant>> {
        let front = *self.waiting.front()?;
        let Some(batch) = self.batches[front.slot].as_mut() else {
            return Some(Some(Instant::now()));
        };
        let created = match batch.made {
            Some(created) => created,
            None => {
                let completed = unsafe { self.fence.GetCompletedValue() };
                if completed != u64::MAX && completed < batch.eval {
                    return Some(None);
                }
                *batch.made.insert(Instant::now())
            }
        };
        Some(Some(cadence_due(
            self.cadence,
            created,
            front.shown.nth(batch.last),
            batch.last,
            batch.step,
            batch.by,
        )))
    }

    fn show_now(&mut self, host: &Host, slot: usize) {
        self.show(host, slot, Shown::Kept);
        let current_time = Instant::now();
        self.cadence = Cadence {
            due: Some(current_time),
            shown: Some(current_time),
        };
    }

    fn release_all(&mut self, host: &Host) {
        self.release(host, |_, _| true);
    }

    fn drop_waiting(&mut self) {
        DROPPED.fetch_add(self.waiting.len() as u64, Relaxed);
        self.waiting.clear();
    }

    fn queue_batch(&mut self, slot: usize, generated: u32) {
        for index in 0..generated {
            self.waiting.push_back(Waiting {
                slot,
                shown: Shown::Generated(index as usize),
            });
        }
        self.waiting.push_back(Waiting {
            slot,
            shown: Shown::Kept,
        });
    }

    fn pictures_bytes(&self) -> u64 {
        self.pictures
            .iter()
            .flatten()
            .map(|item| pictures_vram_bytes(item))
            .sum()
    }

    fn copy_and_present(&mut self, host: &Host, slot: usize, displayed: Shown) {
        let Some(batch) = self.batches[slot].as_mut() else {
            return;
        };
        let pictures = batch.pictures.clone();
        let (eval, frame_id, present) = (
            batch.eval,
            reflex_frame_or_active(batch.reflex_frame),
            batch.present,
        );
        let warp_batch = batch.warp.take();
        let source = match displayed {
            Shown::Kept => &pictures.kept,
            Shown::Generated(this_generated) => &pictures.generated[this_generated],
        };
        // SAFETY: our swap chain.
        let buffer = unsafe {
            let index = self.swap_chain.GetCurrentBackBufferIndex();
            self.swap_chain.GetBuffer::<ID3D12Resource>(index)
        };
        let Ok(buffer) = buffer else {
            self.restore_warp(slot, warp_batch);
            return;
        };
        let own_pq = self.present_queue.clone();
        let has_pq = own_pq.is_some();
        let on_present_queue = has_pq && !present_queue::fallback_forced();
        // When the swap chain lives on PresentQueue and `fallback` routes FG lists
        // onto GRAPHICS, render strictly into `staging` (NEVER the DXGI back buffer!)
        // and verify `before_copy` + `staging` BEFORE recording any GPU work.
        let staged = if let Some(owned) = own_pq.as_deref()
            && !on_present_queue
        {
            if !host.with_queue(GRAPHICS, |g| owned.before_copy(g)) {
                crate::pacing::unpaced!(
                    warn,
                    "frame generation: skipping show (PresentQueue before_copy failed or quarantined)"
                );
                self.restore_warp(slot, warp_batch);
                return;
            }
            let Some(staging) = owned.staging(&host.device, &buffer) else {
                crate::pacing::unpaced!(
                    warn,
                    "frame generation: skipping show (staging allocation failed for PresentQueue fallback)"
                );
                self.restore_warp(slot, warp_batch);
                return;
            };
            Some(staging)
        } else {
            None
        };
        let back = staged.clone().unwrap_or_else(|| buffer.clone());
        let (size, format) = self.window;
        // Copied where it has the window's size, drawn stretched where not.
        let entire = [pictures.made_for.0, pictures.made_for.1] == size
            && !planes::exposure_active()
            && planes::aspect_viewport(size).is_none();
        // The layer's panel over the picture, if one shows: its buffer.
        let mut panel = None;
        let mut ingame = None;
        let queue = match &own_pq {
            Some(pq) if on_present_queue => Queue::Present(pq),
            _ => Queue::Graphics,
        };
        let mut warp = self.warp.take();
        let completed = unsafe {
            framewarp::Due {
                graphics: self.fence.GetCompletedValue(),
                shown: self.shown_fence.GetCompletedValue(),
            }
        };
        if completed.graphics == u64::MAX || completed.shown == u64::MAX {
            self.warp = warp;
            self.restore_warp(slot, warp_batch);
            return;
        }
        let fence = [
            completed,
            show_due(on_present_queue, self.sent, self.shown_sent),
        ];
        let mut record = |list: &ID3D12GraphicsCommandList| {
            let mut current_state = D3D12_RESOURCE_STATE_PRESENT;
            let destination = |current_state: &mut D3D12_RESOURCE_STATES,
                               following: D3D12_RESOURCE_STATES| {
                if *current_state != following {
                    // SAFETY: an open list of ours and the swap chain's
                    // current buffer, in the state the list left it in.
                    unsafe {
                        list.ResourceBarrier(&[transition(&back, *current_state, following)])
                    };
                    *current_state = following;
                }
            };
            // SAFETY: an open list of ours, the swap chain's current buffer
            // and textures of ours in their states of rest.
            unsafe {
                let warped = warp
                    .as_mut()
                    .zip(warp_batch.as_ref())
                    .and_then(|(warp, batch)| {
                        let (generated, fraction) = match displayed {
                            Shown::Kept => (None, 1.0),
                            Shown::Generated(this_generated) => (
                                Some(source),
                                (this_generated + 1) as f64 / (f64::from(batch.generated) + 1.0),
                            ),
                        };
                        warp.record(
                            host,
                            list,
                            fence,
                            &pictures.kept,
                            generated,
                            &batch.copies.depth,
                            &batch.motion,
                            fraction,
                            batch.depth_inverted,
                            entire.then_some(&back),
                        )
                    });
                if skip_paced_picture(displayed, warp_batch.is_some(), warped.is_some()) {
                    DROPPED.fetch_add(1, Relaxed);
                    return false;
                }
                let direct = matches!(warped, Some(framewarp::Output::Back));
                let (source, viewed) = match warped {
                    Some(framewarp::Output::Texture(output, format)) => (output, format),
                    _ => (source, DXGI_FORMAT(pictures.made_for.2)),
                };
                let duplicate = entire && viewed == format;
                ingame::update_back_buffer(format);
                let chosen_plan = back_plan(BackWork {
                    copy: duplicate && !direct,
                    stretch: !duplicate && !direct,
                    layered: !pictures.over.is_empty(),
                    panel: overlay::shown(),
                    marker: flicker::marker_enabled(),
                });
                for (step, location) in chosen_plan {
                    destination(&mut current_state, location);
                    match step {
                        BackStep::Copy => list.CopyResource(&back, source),
                        BackStep::Stretch => {
                            planes::record(host, list, &back, size, format, source, viewed, false);
                        }
                        BackStep::Layers => {
                            for (plane, viewed) in &pictures.over {
                                planes::record(
                                    host, list, &back, size, format, plane, *viewed, true,
                                );
                            }
                        }
                        BackStep::Panel => {
                            panel = overlay::record(host, list, &back, format, size[0], size[1])
                        }
                        BackStep::Ingame => {
                            let tracked = BackBuffer {
                                hdr: hdr::hdr_active(),
                                resource: &back,
                                format,
                                width: size[0],
                                height: size[1],
                                state: current_state,
                            };
                            ingame = ingame::record(host, list, tracked, queue);
                        }
                        BackStep::Marker => {
                            flicker::marker(host, list, &back, size[0], size[1], present)
                        }
                    }
                }
                destination(&mut current_state, D3D12_RESOURCE_STATE_PRESENT);
            }
            true
        };
        let run_outcome = if on_present_queue {
            self.run_on_present_queue(host, eval, frame_id, &mut record)
        } else {
            self.run(host, 0, &mut record)
        };
        if let Some(waiting) = ingame.take() {
            let dispatched = match run_outcome {
                RunOutcome::Submitted => Sent::Submitted,
                RunOutcome::NotSubmitted => Sent::NotSubmitted,
                RunOutcome::SignalFailed => Sent::Unfenced,
            };
            ingame::finish(host, Some(waiting), dispatched);
        }
        // Retain all submitted resources (Warp depth/MV copies, pictures, panel,
        // staging, and back buffer) on BOTH Submitted and SignalFailed so input
        // pools cannot recycle live resources while an untracked list reads them.
        if run_outcome != RunOutcome::NotSubmitted {
            let warp_copies = warp_batch.as_ref().map(|batch| batch.copies.clone());
            self.hold_for_run(
                run_outcome,
                Box::new((
                    pictures.clone(),
                    warp_copies,
                    panel,
                    staged.clone(),
                    buffer.clone(),
                )),
            );
        }
        self.warp = warp;
        let warped = warp_batch.is_some();
        self.restore_warp(slot, warp_batch);
        if !run_outcome.submitted() {
            return;
        }
        if on_present_queue {
            if let Some(batch) = self.batches[slot].as_mut() {
                batch.read = self.shown_sent;
            }
            if warped {
                self.warp_read = self.shown_sent;
            }
        }
        self.present(
            host,
            on_present_queue,
            frame_id,
            staged.map(|this_staged| (buffer, this_staged)),
        );
    }

    fn restore_warp(&mut self, slot: usize, warp: Option<WarpBatch>) {
        if let Some(batch) = self.batches[slot].as_mut() {
            batch.warp = warp;
        }
    }

    fn present(
        &self,
        host: &Host,
        on_present_queue: bool,
        frame_id: u64,
        staged: Option<(ID3D12Resource, ID3D12Resource)>,
    ) -> bool {
        let _zone = velo_tracy::zone!("frame generation: swap chain Present");
        let (sync_interval, flag_bits) =
            paced_present_sync_and_flags(crate::host::present_sync_and_flags(false));
        if let Some(owned) = self.present_queue.as_deref() {
            let turn = owned.present();
            if !on_present_queue {
                let Some((buffer, staging)) = staged.as_ref() else {
                    crate::pacing::unpaced!(
                        warn,
                        "frame generation: refusing Present on PresentQueue swap chain without staging"
                    );
                    return false;
                };
                let copied = host.with_queue(GRAPHICS, |g| {
                    turn.copy_to_back_for(frame_id, &host.device, g, buffer, staging)
                });
                if !copied {
                    crate::pacing::unpaced!(
                        warn,
                        "frame generation: skipping Present after failed staging->backbuffer copy"
                    );
                    return false;
                }
            }
            // SAFETY: current buffer was written on PresentQueue (either directly or via copy_to_back_for).
            let status_code = turn.present_swap_chain_for(frame_id, || unsafe {
                self.swap_chain.Present(sync_interval, flag_bits)
            });
            crate::host::presented(status_code);
            ingame::frame_presented_with(1);
            turn.presented();
            PRESENTED.fetch_add(1, Relaxed);
            return true;
        }
        // SAFETY: the swap chain is owned by GRAPHICS and the current buffer was written there;
        // `with_present` serializes Present calls without stalling graphics queue submissions (#100).
        let status_code =
            host.with_present(|| unsafe { self.swap_chain.Present(sync_interval, flag_bits) });
        crate::host::presented(status_code);
        ingame::frame_presented_with(1);
        PRESENTED.fetch_add(1, Relaxed);
        true
    }

    /// Waits until every list of ours has run, returning an explicit
    /// [`crate::present_queue::DrainOutcome`]. Never treats `u64::MAX`
    /// (device removal) as completion, and recovers quarantined queues strictly
    /// via queue-local fences (`graphics_drain_fence` on `GRAPHICS`,
    /// `PresentQueue::idle` on `PresentQueue`) without ever signalling or
    /// rewinding the shared `self.fence`.
    fn wait(&mut self, host: Option<&Host>) -> crate::present_queue::DrainOutcome {
        use crate::present_queue::{DrainOutcome, classify_drain};
        // 1. Drain the shared fence up to `self.sent` (read-only on `self.fence`).
        let until = Instant::now() + Duration::from_secs(2);
        // SAFETY: our fence.
        let mut completed = unsafe { self.fence.GetCompletedValue() };
        while completed != u64::MAX && completed < self.sent && Instant::now() < until {
            thread::sleep(Duration::from_micros(200));
            completed = unsafe { self.fence.GetCompletedValue() };
        }
        let mut displayed = unsafe { self.shown_fence.GetCompletedValue() };
        while displayed != u64::MAX && displayed < self.shown_sent && Instant::now() < until {
            thread::sleep(Duration::from_micros(200));
            displayed = unsafe { self.shown_fence.GetCompletedValue() };
        }
        let own_outcome = classify_drain(true, completed, self.sent).combine(classify_drain(
            true,
            displayed,
            self.shown_sent,
        ));

        // 2. If GRAPHICS had an untracked post-execute Signal failure, drain it
        //    using the dedicated GRAPHICS-local `graphics_drain_fence`.
        let graphics_outcome = if self.quarantined_graphics {
            // SAFETY: our queue-local fence.
            let g_initial = unsafe { self.graphics_drain_fence.GetCompletedValue() };
            if g_initial == u64::MAX {
                DrainOutcome::DeviceRemoved
            } else if let Some(host) = host {
                let target = self.graphics_drain_sent + 1;
                let signalled = host
                    .with_queue(GRAPHICS, |g| unsafe {
                        g.Signal(&self.graphics_drain_fence, target)
                    })
                    .is_ok();
                if signalled {
                    self.graphics_drain_sent = target;
                    let g_until = Instant::now() + Duration::from_secs(2);
                    let mut g_done = unsafe { self.graphics_drain_fence.GetCompletedValue() };
                    while g_done != u64::MAX && g_done < target && Instant::now() < g_until {
                        thread::sleep(Duration::from_micros(200));
                        g_done = unsafe { self.graphics_drain_fence.GetCompletedValue() };
                    }
                    classify_drain(true, g_done, target)
                } else {
                    classify_drain(
                        false,
                        unsafe { self.graphics_drain_fence.GetCompletedValue() },
                        target,
                    )
                }
            } else {
                DrainOutcome::TimedOut
            }
        } else {
            DrainOutcome::Drained
        };

        // 3. Drain PresentQueue using its own queue-local `idle` fence (covers
        //    both normal queued presents and `quarantined_present_queue`).
        let pq_outcome = match self.present_queue.as_deref() {
            Some(this_present_queue) => this_present_queue.idle(),
            None if self.quarantined_present_queue => DrainOutcome::TimedOut,
            None => DrainOutcome::Drained,
        };

        let outcome = own_outcome.combine(graphics_outcome).combine(pq_outcome);
        if outcome == DrainOutcome::Drained {
            self.retiring.clear();
            self.quarantined_lists.clear();
            self.quarantined_objects.clear();
            self.quarantined_graphics = false;
            self.quarantined_present_queue = false;
        }
        outcome
    }

    /// Our pictures for a frame of this size and format, with `count`
    /// generated ones, and our copies for the planes `over` it.
    #[inline(never)]
    fn pictures_for(
        &mut self,
        slot: usize,
        size: [u32; 2],
        format: DXGI_FORMAT,
        total: usize,
        over: &[Over],
    ) -> Option<Arc<Pictures>> {
        let lookup_key = (size[0], size[1], format.0);
        let (over_descriptors, over_for): (Vec<_>, Vec<_>) =
            over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        if let Some(picture) = self.pictures[slot].as_ref().filter(|picture| {
            picture.made_for == lookup_key
                && picture.generated.len() >= total
                && picture.generated.len() <= MOST_GENERATED as usize
                && picture.over_for == over_for
        }) {
            return Some(picture.clone());
        }
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let retained = texture(&descriptor, PICTURE_REST)?;
        let generated = (0..total)
            .map(|_| texture(&descriptor, PICTURE_REST))
            .collect::<Option<Vec<_>>>()?;
        // As the title's, less what only its own use needs: a copy is
        // written by copies and read by the draw.
        let over = over_descriptors
            .into_iter()
            .zip(over)
            .map(|(mut descriptor, plane)| {
                descriptor.Alignment = 0;
                descriptor.Flags = D3D12_RESOURCE_FLAG_NONE;
                Some((texture(&descriptor, OVER_REST)?, plane.1))
            })
            .collect::<Option<Vec<_>>>()?;
        let created = Arc::new(Pictures {
            kept: retained,
            generated,
            over,
            made_for: lookup_key,
            over_for,
        });
        if let Some(previous) = self.pictures[slot].replace(created.clone()) {
            self.retire(Box::new(previous));
        }
        Some(created)
    }
}

/// Paced sub-frame presents (`Presenting::present`) are already timed by
/// `PacerTimer`; honoring `VELO_VSYNC=1` (`sync_interval > 0`) per sub-frame
/// double-blocks on VBlank and halves base FPS on 60 Hz displays.
#[inline]
const fn paced_present_sync_and_flags(
    (_sync_interval, flag_bits): (u32, windows::Win32::Graphics::Dxgi::DXGI_PRESENT),
) -> (u32, windows::Win32::Graphics::Dxgi::DXGI_PRESENT) {
    (0, flag_bits)
}

const fn show_due(on_present_queue: bool, dispatched: u64, shown_sent: u64) -> framewarp::Due {
    if on_present_queue {
        framewarp::Due {
            graphics: 0,
            shown: shown_sent + 1,
        }
    } else {
        framewarp::Due {
            graphics: dispatched + 1,
            shown: 0,
        }
    }
}

fn pictures_vram_bytes(pictures: &Pictures) -> u64 {
    let pic_bytes = u64::from(pictures.made_for.0)
        .saturating_mul(u64::from(pictures.made_for.1))
        .saturating_mul(format_bytes_per_pixel(pictures.made_for.2))
        .saturating_mul(1 + pictures.generated.len() as u64);
    let over_bytes: u64 = pictures
        .over_for
        .iter()
        .map(|&(item, this_item, format)| {
            item.saturating_mul(u64::from(this_item))
                .saturating_mul(format_bytes_per_pixel(format))
        })
        .sum();
    pic_bytes.saturating_add(over_bytes)
}

/// Makes the feature `made` names (NGX's on `list`).
#[inline(never)]
fn make_feature(list: &ID3D12GraphicsCommandList, made: Made) -> Result<Feature, MakeFailed> {
    let _zone = velo_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    // (What the feature takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let host = crate::host::host();
    let earlier = host.map_or([None; 2], |host| host.feature_video_memory());
    let local_vram_before = host
        .and_then(|this_host| this_host.video_memory_segments()[0])
        .map(|item| item[1]);
    let of = match made.generator {
        Generator::Dlss => make_ngx(list, picture, render).map(Of::Ngx),
        generator @ (Generator::Fsr | Generator::Ditto) => match fsrfg::Context::make(
            generator.library(),
            [picture.0, picture.1],
            DXGI_FORMAT(picture.2),
            render,
            made.flags,
        ) {
            Ok(context) => Ok(Of::Fsr(context)),
            Err(why) => {
                tracing::error!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{}x{}", render[0], render[1]),
                    flags = format_args!("{:#x}", made.flags),
                    "{} frame generation: {why}; the title's frames are presented as they are",
                    generator.name()
                );
                Err(MakeFailed::Refused)
            }
        },
        Generator::Mvfg => {
            match mvfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render) {
                Ok(context) => Ok(Of::Mvfg(context)),
                Err(why) => {
                    tracing::error!(
                        picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                        render = format_args!("{}x{}", render[0], render[1]),
                        "MVFG frame generation: {why}; the title's frames are presented as they are"
                    );
                    Err(MakeFailed::Refused)
                }
            }
        }
    };
    if let Some(host) = host {
        host.log_feature_video_memory("frame_generation", earlier);
    }
    let of = of?;
    if matches!(&of, Of::Ngx(_)) {
        let local_vram_after = host
            .and_then(|this_host| this_host.video_memory_segments()[0])
            .map(|item| item[1]);
        let measured = local_vram_before
            .zip(local_vram_after)
            .map_or(0, |(right, left)| left.saturating_sub(right));
        NGX_FEATURE_VRAM_BYTES.store(measured, Relaxed);
    }
    FEATURES[made.generator.index()].fetch_add(1, Relaxed);
    match &of {
        Of::Ngx(_) => tracing::info!(
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            generated_each = generated_each(),
            "DLSS frame generation: feature made"
        ),
        Of::Fsr(context) => {
            if made.generator == Generator::Fsr {
                *held(&FSR_RUNS) = Some(context.provider.clone());
            }
            tracing::info!(
                picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                render = format_args!("{}x{}", render[0], render[1]),
                flags = format_args!("{:#x}", made.flags),
                version = %context.provider,
                card_memory_mb = context.memory / (1 << 20),
                "{} frame generation: context made",
                made.generator.name()
            );
        }
        Of::Mvfg(context) => tracing::info!(
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            card_memory_mb = (context.memory + context.history_memory()) / (1 << 20),
            generated_each = generated_each(),
            "MVFG frame generation: context made"
        ),
    }
    Ok(Feature { of, made_for: made })
}

/// Makes NGX's feature on `list` for pictures of `picture` and inputs of
/// `render`.
#[inline(never)]
fn make_ngx(
    list: &ID3D12GraphicsCommandList,
    picture: (u32, u32, i32),
    render: [u32; 2],
) -> Result<NgxFeature, MakeFailed> {
    let ngx = dlss::ngx().ok_or(MakeFailed::Refused)?;
    let _held = dlss::lock();
    let mut parameters = ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut parameters) };
    if !succeeded(result) || parameters.is_null() {
        tracing::error!(result = %result_text(result), "DLSS frame generation: no parameter map");
        return Err(MakeFailed::Refused);
    }
    let mapping = Map {
        params: parameters,
        layout: ngx.layout,
    };
    mapping.set_u32(c"CreationNodeMask", 1);
    mapping.set_u32(c"VisibilityNodeMask", 1);
    mapping.set_i32(c"FreeMemOnReleaseFeature", 1);
    mapping.set_u32(c"Width", picture.0);
    mapping.set_u32(c"Height", picture.1);
    mapping.set_u32(c"DLSSG.BackbufferFormat", picture.2 as u32);
    mapping.set_u32(c"DLSSG.InternalWidth", render[0]);
    mapping.set_u32(c"DLSSG.InternalHeight", render[1]);
    mapping.set_u32(c"DLSSG.DynamicResolution", 1);
    mfg::try_unlock_loaded_providers();
    let mut raw_handle = ptr::null_mut();
    // SAFETY: an open list of ours, a map of the core's and its out pointer.
    let result = unsafe {
        (ngx.create)(
            list.as_raw(),
            NGX_FEATURE_FRAME_GENERATION,
            parameters,
            &mut raw_handle,
        )
    };
    mfg::try_unlock_loaded_providers();
    if !succeeded(result) || raw_handle.is_null() {
        LAST_NGX_ERROR.store(
            if !succeeded(result) {
                result
            } else {
                NGX_FAIL_PLATFORM_ERROR
            },
            Relaxed,
        );
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(parameters) };
        tracing::error!(
            result = %result_text(result),
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            "DLSS frame generation: the feature could not be made; the title's frames are presented as they are"
        );
        if result == NGX_FAIL_PLATFORM_ERROR {
            tracing::warn!(
                result = %result_text(result),
                "DLSS frame generation: NGX returned 0xbad00002 (PlatformError); {PLATFORM_ERROR_HINT}"
            );
            let failed = platform_create_failure(PLATFORM_CREATE_FAILS.fetch_add(1, Relaxed) + 1);
            if failed == MakeFailed::Refused {
                give_up(
                    Generator::Dlss,
                    format_args!("NGX would not make the feature ({})", result_text(result)),
                    || Some(PLATFORM_ERROR_HINT.to_owned()),
                );
            }
            return Err(failed);
        } else if refused_at_any_size(result) {
            give_up(
                Generator::Dlss,
                format_args!("NGX would not make the feature ({})", result_text(result)),
                || {
                    to_try(
                        Generator::Dlss,
                        dlss::model_folder().is_some(),
                        dlssg_version,
                    )
                },
            );
        }
        return Err(MakeFailed::Refused);
    }
    PLATFORM_CREATE_FAILS.store(0, Relaxed);
    LAST_NGX_ERROR.store(0, Relaxed);
    Ok(NgxFeature {
        handle: raw_handle as usize,
        params: parameters as usize,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MakeFailed {
    Refused,
    Transient,
}

fn platform_create_failure(consecutive: u32) -> MakeFailed {
    if repeated_platform_create_failure(consecutive) {
        MakeFailed::Refused
    } else {
        MakeFailed::Transient
    }
}

fn remember_refusal(rejected: &mut Option<Made>, desired: Made, failed: MakeFailed) {
    if failed == MakeFailed::Refused {
        *rejected = Some(desired);
    }
}

const NGX_FAIL_PLATFORM_ERROR: u32 = 0xBAD0_0002;
const PLATFORM_ERROR_HINT: &str = "check Windows Hardware-Accelerated GPU Scheduling (HAGS) is enabled and no conflicting overlay/hook is intercepting NvAPI/D3D12";
static PLATFORM_CREATE_FAILS: AtomicU32 = AtomicU32::new(0);

#[inline]
fn repeated_platform_create_failure(consecutive: u32) -> bool {
    consecutive >= 2
}

#[inline]
fn should_recreate_on_eval_platform_error(result: Option<u32>, already_retried: bool) -> bool {
    result == Some(NGX_FAIL_PLATFORM_ERROR) && !already_retried
}

/// Whether NGX's `result` for making the frame generation feature says this
/// system cannot run it at any size or format (`FeatureNotSupported`,
/// `FeatureNotFound`): then it is given up for the run, where other refusals
/// are kept for the pictures they were for, as other ones may be made.
fn refused_at_any_size(result: u32) -> bool {
    matches!(result, 0xBAD0_0001 | 0xBAD0_0004)
}

/// What one of NGX's evaluations is told, besides its index.
struct Evaluation<'a> {
    feature: &'a NgxFeature,
    pictures: &'a Pictures,
    inputs: &'a Inputs,
    view: &'a View,
    clip_to_earlier: [[f32; 4]; 4],
    earlier_to_clip: [[f32; 4]; 4],
    reset: bool,
    count: u32,
    input_picture: &'a ID3D12Resource,
    /// Optional separate HUD-less tag for NGX's own recomposition.
    hudless: Option<&'a ID3D12Resource>,
    /// Optional verified straight-alpha SDR UI plane (`VELO_FG_UI_ALPHA=1`).
    ui: Option<&'a ID3D12Resource>,
}

/// NGX DLSS-G takes screen-normalized motion vectors and render-pixel jitter.
fn ngx_motion_params(
    vectors_scale: [f32; 2],
    vectors_size: [u32; 2],
    jitter: [f32; 2],
) -> [(&'static CStr, f32); 4] {
    let [mvec_x, mvec_y] = streamline_mvec_scale(vectors_scale, vectors_size);
    [
        (c"DLSSG.JitterOffsetX", jitter[0]),
        (c"DLSSG.JitterOffsetY", jitter[1]),
        (c"DLSSG.MvecScaleX", mvec_x),
        (c"DLSSG.MvecScaleY", mvec_y),
    ]
}

/// RGB10 carries PQ only when the swap chain is presenting HDR10.
fn ngx_color_buffers_hdr(format: DXGI_FORMAT, header_active: bool) -> bool {
    format == DXGI_FORMAT_R16G16B16A16_FLOAT
        || (format == DXGI_FORMAT_R10G10B10A2_UNORM && header_active)
}

#[cfg(test)]
#[test]
fn ngx_color_buffers_hdr_distinguishes_hdr10_from_sdr_rgb10() {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

    assert!(ngx_color_buffers_hdr(DXGI_FORMAT_R10G10B10A2_UNORM, true));
    assert!(!ngx_color_buffers_hdr(DXGI_FORMAT_R10G10B10A2_UNORM, false));
    assert!(ngx_color_buffers_hdr(DXGI_FORMAT_R16G16B16A16_FLOAT, false));
    assert!(ngx_color_buffers_hdr(DXGI_FORMAT_R16G16B16A16_FLOAT, true));
    assert!(!ngx_color_buffers_hdr(DXGI_FORMAT_R8G8B8A8_UNORM, true));
    assert!(!ngx_color_buffers_hdr(DXGI_FORMAT_R8G8B8A8_UNORM, false));
}

/// Evaluates NGX's generated frame `index` (from 1) on `list`; the result
/// code.
fn evaluate(list: &ID3D12GraphicsCommandList, evaluation: &Evaluation, index: u32) -> u32 {
    let Some(ngx) = dlss::ngx() else {
        return 0xBAD0_0000;
    };
    let mapping = Map {
        params: evaluation.feature.params as *mut Params,
        layout: ngx.layout,
    };
    let (inputs, resource_view) = (evaluation.inputs, evaluation.view);
    let to_clip = single(&resource_view.to_clip);
    let from_clip = single(&resource_view.from_clip);
    let identity = single(&[
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]);
    let [right, up, forward, location] = resource_view.axes();
    let _held = dlss::lock();
    mapping.set_resource(c"DLSSG.Backbuffer", evaluation.input_picture.as_raw());
    mapping.set_resource(c"DLSSG.MVecs", inputs.copies.vectors.as_raw());
    mapping.set_resource(c"DLSSG.Depth", inputs.copies.depth.as_raw());
    mapping.set_resource(
        c"DLSSG.HUDLess",
        evaluation.hudless.map_or(ptr::null_mut(), |this_hudless| {
            this_hudless.as_raw() as *mut c_void
        }),
    );
    mapping.set_resource(
        c"DLSSG.UI",
        evaluation.ui.map_or(ptr::null_mut(), |this_value| {
            this_value.as_raw() as *mut c_void
        }),
    );
    mapping.set_resource(c"DLSSG.UIAlpha", ptr::null_mut());
    mapping.set_resource(c"DLSSG.BidirectionalDistortionField", ptr::null_mut());
    mapping.set_resource(
        c"DLSSG.OutputInterpolated",
        evaluation.pictures.generated[index as usize - 1].as_raw(),
    );
    mapping.set_resource(c"DLSSG.OutputReal", ptr::null_mut());
    mapping.set_resource(c"DLSSG.OutputDisableInterpolation", ptr::null_mut());
    mapping.set_u32(c"DLSSG.MultiFrameCount", evaluation.count);
    mapping.set_u32(c"DLSSG.MultiFrameIndex", index);
    mapping.set_pointer(c"DLSSG.CameraViewToClip", to_clip.as_ptr().cast());
    mapping.set_pointer(c"DLSSG.ClipToCameraView", from_clip.as_ptr().cast());
    mapping.set_pointer(c"DLSSG.ClipToLensClip", identity.as_ptr().cast());
    mapping.set_pointer(
        c"DLSSG.ClipToPrevClip",
        evaluation.clip_to_earlier.as_ptr().cast(),
    );
    mapping.set_pointer(
        c"DLSSG.PrevClipToClip",
        evaluation.earlier_to_clip.as_ptr().cast(),
    );
    for (name, value) in ngx_motion_params(inputs.vectors_scale, inputs.vectors_size, inputs.jitter)
    {
        mapping.set_f32(name, value);
    }
    mapping.set_f32(c"DLSSG.CameraPinholeOffsetX", 0.0);
    mapping.set_f32(c"DLSSG.CameraPinholeOffsetY", 0.0);
    for (names, v) in [
        (
            [
                c"DLSSG.CameraPosX",
                c"DLSSG.CameraPosY",
                c"DLSSG.CameraPosZ",
            ],
            location,
        ),
        (
            [c"DLSSG.CameraUpX", c"DLSSG.CameraUpY", c"DLSSG.CameraUpZ"],
            up,
        ),
        (
            [
                c"DLSSG.CameraRightX",
                c"DLSSG.CameraRightY",
                c"DLSSG.CameraRightZ",
            ],
            right,
        ),
        (
            [
                c"DLSSG.CameraFwdX",
                c"DLSSG.CameraFwdY",
                c"DLSSG.CameraFwdZ",
            ],
            forward,
        ),
    ] {
        for (name, value) in names.into_iter().zip(v) {
            mapping.set_f32(name, value);
        }
    }
    mapping.set_f32(c"DLSSG.CameraNear", resource_view.near);
    mapping.set_f32(c"DLSSG.CameraFar", resource_view.far);
    mapping.set_f32(c"DLSSG.CameraFOV", resource_view.fov);
    mapping.set_f32(c"DLSSG.CameraAspectRatio", resource_view.aspect);
    mapping.set_u32(
        c"DLSSG.ColorBuffersHDR",
        u32::from(ngx_color_buffers_hdr(
            DXGI_FORMAT(evaluation.pictures.made_for.2),
            hdr::hdr_active(),
        )),
    );
    mapping.set_u32(c"DLSSG.DepthInverted", u32::from(inputs.depth_inverted));
    mapping.set_u32(c"DLSSG.CameraMotionIncluded", 1);
    mapping.set_u32(c"DLSSG.Reset", u32::from(evaluation.reset && index == 1));
    mapping.set_u32(c"DLSSG.NotRenderingGameFrames", 0);
    mapping.set_u32(c"DLSSG.OrthoProjection", 0);
    mapping.set_u32(c"DLSSG.MvecDilated", 0);
    mapping.set_u32(c"DLSSG.MvecJittered", u32::from(inputs.vectors_jittered));
    mapping.set_u32(c"DLSSG.MenuDetectionEnabled", 0);
    // The title's textures may be larger than the part a frame uses.
    for (base, size, consumed) in [
        (
            [c"DLSSG.MVecsSubrectBaseX", c"DLSSG.MVecsSubrectBaseY"],
            [c"DLSSG.MVecsSubrectWidth", c"DLSSG.MVecsSubrectHeight"],
            inputs.vectors_size,
        ),
        (
            [c"DLSSG.DepthSubrectBaseX", c"DLSSG.DepthSubrectBaseY"],
            [c"DLSSG.DepthSubrectWidth", c"DLSSG.DepthSubrectHeight"],
            inputs.render,
        ),
    ] {
        mapping.set_u32(base[0], 0);
        mapping.set_u32(base[1], 0);
        mapping.set_u32(size[0], consumed[0]);
        mapping.set_u32(size[1], consumed[1]);
    }
    // SAFETY: an open list of ours, a live feature and its map; the
    // matrices the map points to live until the call returns.
    unsafe {
        (ngx.evaluate)(
            list.as_raw(),
            evaluation.feature.handle as *const c_void,
            mapping.params,
            ptr::null(),
        )
    }
}

/// Why a generation failed where NGX's evaluation returned the failure
/// `result`.
fn evaluation_failure(result: u32) -> String {
    format!("an evaluation returned {}", result_text(result))
}

#[cfg(test)]
#[test]
fn a_failed_evaluation_names_its_result() {
    assert!(
        evaluation_failure(0xBAD0_0005)
            .starts_with("an evaluation returned 0xbad00005 (InvalidParameter: ")
    );
}

#[test]
fn a_first_create_time_platform_error_is_retried_and_the_second_disables() {
    let desired = Made {
        generator: Generator::Dlss,
        picture: (2560, 1440, 24),
        render: [1707, 960],
        flags: 0,
    };
    let mut rejected = None;
    remember_refusal(&mut rejected, desired, platform_create_failure(1));
    assert_eq!(
        rejected, None,
        "one transient 0xbad00002 leaves the size and format free to retry"
    );
    remember_refusal(&mut rejected, desired, platform_create_failure(2));
    assert_eq!(
        rejected,
        Some(desired),
        "the second in a row is the clean disable"
    );
    let mut none = None;
    remember_refusal(&mut none, desired, MakeFailed::Refused);
    assert_eq!(none, Some(desired));
}

#[test]
fn ngx_platform_error_recreates_once_and_disables_on_repeated_create_failure() {
    assert!(!repeated_platform_create_failure(1));
    assert!(repeated_platform_create_failure(2));
    assert!(should_recreate_on_eval_platform_error(
        Some(NGX_FAIL_PLATFORM_ERROR),
        false
    ));
    assert!(!should_recreate_on_eval_platform_error(
        Some(NGX_FAIL_PLATFORM_ERROR),
        true
    ));
    assert!(!should_recreate_on_eval_platform_error(
        Some(0xBAD0_0005),
        false
    ));
    assert!(!should_recreate_on_eval_platform_error(None, false));
}

/// A plane the title lays over its picture (a title texture's host copy)
/// and the format it is read in.
pub(crate) type Over<'a> = (&'a HostTexture, DXGI_FORMAT);

/// `generator` goes off at the title's next present ([`switch`]) and stays
/// off: what failed would fail again.
///
/// `to_try` gives what the player can do about it, if anything; it is asked
/// only where this is the call that gives the generator up.
#[inline(never)]
fn give_up(generator: Generator, why: Arguments, to_try: impl FnOnce() -> Option<String>) {
    let why = why.to_string();
    if GAVE_UP[generator.index()].set(why.clone()).is_ok() {
        let named = ASKED_GENERATOR.load(Relaxed) != 0;
        tracing::error!(
            "{}",
            give_up_line(generator, &why, named, to_try().as_deref())
        );
    }
}

/// The line that says `generator` is given up for the run: why, what
/// follows (`named`: a generator was asked for by name, so no other takes
/// over) and, on a line of its own, what to try.
fn give_up_line(generator: Generator, reason: &str, named: bool, to_try: Option<&str>) -> String {
    let later = if named {
        "the title's frames are presented as they are"
    } else {
        "the other generator takes over where it can"
    };
    let to_try = to_try.map_or(String::new(), |subject| format!("\n  to try: {subject}"));
    format!(
        "{} frame generation is off for the rest of the run: {reason}; {later}{to_try}",
        generator.name()
    )
}

/// Whether a generator is given up for the run, now that `failures` of its
/// generations failed in a row.
fn gives_up(failures: u32) -> bool {
    failures >= FAILURES_TO_GIVE_UP
}

/// Why a generator is given up after failures in a row, the last of them
/// for `why`.
fn failures_in_a_row(reason: &str) -> String {
    format!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {reason}")
}

/// What a player can try once `generator` is given up after failed
/// generations: for DLSS, whose failures are NGX's refusals, another model
/// or another generator. `folder_named` is as for [`models_place`];
/// `dlssg_version` gives what is said of the model's version
/// ([`dlssg_version`]), and is asked only for DLSS.
fn to_try(
    generator: Generator,
    folder_named: bool,
    dlssg_version: impl FnOnce() -> String,
) -> Option<String> {
    (generator == Generator::Dlss).then(|| {
        format!(
            "another version of nvngx_dlssg.dll in {} ({}), or another generator: \
             VELO_FRAME_GENERATOR=fsr, mvfg or ditto, or the layer's menu (with none named, FSR takes over where it \
             can)",
            models_place(folder_named),
            dlssg_version()
        )
    })
}

#[cfg(test)]
mod give_up_tests {
    use super::{
        FAILURES_TO_GIVE_UP, Generator, failures_in_a_row, give_up_line, gives_up, to_try,
    };

    #[test]
    fn a_generator_is_given_up_at_the_eighth_failure_in_a_row() {
        assert_eq!(FAILURES_TO_GIVE_UP, 8);
        assert!((0..8).all(|failures| !gives_up(failures)));
        assert!(gives_up(8) && gives_up(9));
    }

    #[test]
    fn the_reason_names_the_count_and_the_last_failure() {
        let reason =
            failures_in_a_row("an evaluation returned 0xbad00005 (InvalidParameter: a parameter)");
        assert_eq!(
            reason,
            "8 generations failed in a row, the last: an evaluation returned 0xbad00005 (InvalidParameter: a parameter)"
        );
    }

    #[test]
    fn what_to_try_is_said_for_dlss_with_the_models_version_and_the_other_generators() {
        let said = to_try(Generator::Dlss, true, || {
            "the nvngx_dlssg.dll loaded is version 310.2.1.0".to_owned()
        })
        .expect("advice");
        assert!(
            said.starts_with(
                "another version of nvngx_dlssg.dll in the model folder VELO_DLSS_PATH (the nvngx_dlssg.dll loaded \
                 is version 310.2.1.0), or another generator"
            ),
            "{said}"
        );
        assert!(
            said.contains("with none named, FSR takes over where it can"),
            "{said}"
        );
        assert!(
            said.contains("VELO_FRAME_GENERATOR=fsr, mvfg or ditto"),
            "{said}"
        );
    }

    #[test]
    fn without_a_model_folder_what_to_try_names_the_programs_own() {
        let said = to_try(Generator::Dlss, false, || {
            "its version is not known".to_owned()
        })
        .expect("advice");
        assert!(
            said.starts_with(
                "another version of nvngx_dlssg.dll in velo.exe's folder, as VELO_DLSS_PATH names no model folder (its \
                 version is not known), or another generator"
            ),
            "{said}"
        );
    }

    #[test]
    fn nothing_to_try_is_said_for_the_other_generators_and_no_file_is_read() {
        for generator in [Generator::Fsr, Generator::Mvfg, Generator::Ditto] {
            assert_eq!(
                to_try(generator, true, || panic!("the version was asked for")),
                None,
                "{generator:?}"
            );
        }
    }

    #[test]
    fn the_line_says_the_generator_why_and_what_follows() {
        assert_eq!(
            give_up_line(Generator::Fsr, "no fence", false, None),
            "FSR frame generation is off for the rest of the run: no fence; the other generator takes over where it can"
        );
        assert_eq!(
            give_up_line(Generator::Dlss, "no fence", true, None),
            "DLSS frame generation is off for the rest of the run: no fence; the title's frames are presented as they are"
        );
    }

    #[test]
    fn what_to_try_is_on_a_second_indented_line() {
        let text_line = give_up_line(
            Generator::Dlss,
            "8 failed, the last: 0xbad00005",
            true,
            Some("another model"),
        );
        let lines: Vec<&str> = text_line.lines().collect();
        assert_eq!(lines.len(), 2, "{text_line}");
        assert!(
            lines[0].contains("0xbad00005") && lines[0].ends_with("presented as they are"),
            "{text_line}"
        );
        assert_eq!(lines[1], "  to try: another model");
    }
}

/// Inputs gathered so far are let go: no present takes them.
fn forget_inputs() {
    invalidate_inputs(true);
    clean_idle_inputs();
}

fn parse_native_tag_drop_grace(contents: Option<&str>) -> u32 {
    contents
        .and_then(|this_text| this_text.trim().parse::<u32>().ok())
        .map_or(2, |value| value.min(8))
}

fn native_tag_drop_grace() -> u32 {
    static GRACE: OnceLock<u32> = OnceLock::new();
    *GRACE.get_or_init(|| {
        parse_native_tag_drop_grace(env::var("VELO_SL_TAG_DROP_GRACE").ok().as_deref())
    })
}

/// Pure Map / Pause screen state transition for native FG:
/// - While 3D upscaler dispatches arrive (`has_inputs == true`), keeps `paused = false`
///   and publishes `configured_each`.
/// - When 3D dispatches stop (`has_inputs == false`) for `> grace_frames`, pauses
///   `GENERATED_EACH -> 0` (so `reflex.rs` never caps the 1x Map Screen at `refresh / M`
///   `5–7 FPS`) while retaining `PRESENTING`, `p.feature`, and `NATIVE_ARMED = true`.
const fn step_native_map_pause(
    currently_paused: bool,
    configured_each: u32,
    has_inputs: bool,
    untagged_streak: u32,
    grace_frames: u32,
) -> (bool, u32, u32) {
    if configured_each == 0 {
        return (false, 0, 0);
    }
    if has_inputs {
        return (false, 0, configured_each);
    }
    let next_streak = untagged_streak.saturating_add(1);
    let paused = currently_paused || next_streak > grace_frames;
    let published = if paused { 0 } else { configured_each };
    (paused, next_streak, published)
}

/// Returns the backing depth allocation extent `[w, h]` (clamped `>= render`) so
/// Dynamic Resolution Scaling (DRS) subrect variations evaluate via
/// `DLSSG.DynamicResolution = 1` + `DepthSubrectWidth/Height` without recreating
/// an ~800 MB `NgxFeature` every frame.
const fn backing_render_extent(render: [u32; 2], depth_made_for: (u64, u32, i32)) -> [u32; 2] {
    let bw = if depth_made_for.0 > u32::MAX as u64 {
        u32::MAX
    } else {
        depth_made_for.0 as u32
    };
    let w = if bw > render[0] { bw } else { render[0] };
    let h = if depth_made_for.1 > render[1] {
        depth_made_for.1
    } else {
        render[1]
    };
    [w, h]
}

fn ngx_status_token(code: u32) -> String {
    match code {
        0 | 1 => "ok".to_owned(),
        0xBAD0_0001 => "FeatureNotSupported(0xbad00001)".to_owned(),
        0xBAD0_0002 => "PlatformError(0xbad00002)".to_owned(),
        0xBAD0_0003 => "FeatureAlreadyExists(0xbad00003)".to_owned(),
        0xBAD0_0004 => "FeatureNotFound(0xbad00004)".to_owned(),
        0xBAD0_0005 => "InvalidParameter(0xbad00005)".to_owned(),
        0xBAD0_0006 => "ScratchBufferTooSmall(0xbad00006)".to_owned(),
        0xBAD0_0007 => "NotInitialized(0xbad00007)".to_owned(),
        0xBAD0_0008 | 0xBAD0_000E => format!("UnsupportedFormat(0x{code:08x})"),
        0xBAD0_0009 => "RWFlagMissing(0xbad00009)".to_owned(),
        0xBAD0_000A => "MissingInput(0xbad0000a)".to_owned(),
        0xBAD0_000B => "UnableToInitializeFeature(0xbad0000b)".to_owned(),
        0xBAD0_000C => "OutOfDate(0xbad0000c)".to_owned(),
        0xBAD0_000D => "OutOfGPUMemory(0xbad0000d)".to_owned(),
        _ => format!("NgxError(0x{code:08x})"),
    }
}

static NATIVE_FG_WIN_REAL: AtomicU64 = AtomicU64::new(0);
static NATIVE_FG_WIN_PLAIN: AtomicU64 = AtomicU64::new(0);
static NATIVE_FG_LAST_PRESENTED: AtomicU64 = AtomicU64::new(0);
static NATIVE_FG_STATE_TICK: Mutex<Option<Instant>> = Mutex::new(None);

fn maybe_emit_native_fg_state(
    generator: Generator,
    asked_raw: u32,
    active_each: u32,
    paused_no_inputs: bool,
    pictures_bytes: u64,
) {
    if asked_raw == 0 && active_each == 0 {
        return;
    }
    let current_time = Instant::now();
    let due = {
        let mut lock_guard = held(&NATIVE_FG_STATE_TICK);
        match *lock_guard {
            None => {
                *lock_guard = Some(current_time);
                false
            }
            Some(latest)
                if current_time.saturating_duration_since(latest) >= Duration::from_secs(1) =>
            {
                *lock_guard = Some(current_time);
                true
            }
            Some(_) => false,
        }
    };
    if !due {
        return;
    }
    let real = NATIVE_FG_WIN_REAL.swap(0, Relaxed);
    let plain = NATIVE_FG_WIN_PLAIN.swap(0, Relaxed);
    let current_presented = PRESENTED.load(Relaxed);
    let previous_presented = NATIVE_FG_LAST_PRESENTED.swap(current_presented, Relaxed);
    if real == 0 {
        return;
    }
    let paced_delta = current_presented.saturating_sub(previous_presented);
    let total_presented = paced_delta.saturating_add(plain).max(real);
    let backend = match generator {
        Generator::Dlss => "ngx",
        Generator::Fsr => "fsr",
        Generator::Mvfg => "mvfg",
        Generator::Ditto => "ditto",
    };
    let last_error = if generator == Generator::Dlss {
        LAST_NGX_ERROR.load(Relaxed)
    } else {
        0
    };
    let status_owned;
    let status_text = if last_error != 0 && !succeeded(last_error) {
        status_owned = ngx_status_token(last_error);
        status_owned.as_str()
    } else if GAVE_UP[generator.index()].get().is_some() {
        "given_up"
    } else if paused_no_inputs {
        "paused_no_inputs"
    } else if active_each > 0 {
        "ok"
    } else {
        "off"
    };
    let effective_mult =
        if !paused_no_inputs && active_each > 0 && (last_error == 0 || succeeded(last_error)) {
            active_each + 1
        } else {
            1
        };
    let vram_bytes = NGX_FEATURE_VRAM_BYTES
        .load(Relaxed)
        .saturating_add(pictures_bytes)
        .saturating_add(input_copies_vram_bytes())
        .saturating_add(hudless::estimated_vram_bytes());
    let snap = FgStateSnapshot {
        backend,
        req_mult: if asked_raw > 0 { asked_raw + 1 } else { 1 },
        eff_mult: effective_mult,
        presented_per_real: (total_presented as f64) / (real as f64),
        status: status_text,
        vram_est_mib: vram_bytes / (1024 * 1024),
        tag_drops: NATIVE_TAG_DROPS.load(Relaxed),
        watchdog_rearms: NATIVE_REARMS.load(Relaxed),
    };
    tracing::info!("{}", crate::slfg::abi::format_fg_state_line(&snap));
}

/// Takes up `wanted`, the generator and count asked for, at this present
/// of the title's where they are not the ones in use (the module's comment
/// says what each change does); the count in use after.
#[inline(never)]
fn switch(
    presenting: &mut Option<Presenting>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    present_queue: Option<&Arc<PresentQueue>>,
    window: ([u32; 2], DXGI_FORMAT),
    (generator, wanted): (Generator, u32),
) -> u32 {
    let warp = framewarp::wanted();
    if wanted == 0 && !warp {
        if presenting.is_none() && generated_each() == 0 && !native_armed() {
            return 0;
        }
    } else if !PENDING_RETIRE.load(Relaxed)
        && let Some(this_presenting) = presenting.as_ref()
        && this_presenting.configured_each == wanted
        && (wanted == 0 || this_presenting.configured_generator == Some(generator))
    {
        return wanted;
    }
    if wanted == 0 && !warp {
        if let Some(this_presenting) = presenting.as_mut() {
            this_presenting.release_all(host);
            let drain = this_presenting.wait(Some(host));
            if drain == crate::present_queue::DrainOutcome::Drained {
                *presenting = None;
                PENDING_RETIRE.store(false, Relaxed);
            } else {
                PENDING_RETIRE.store(true, Relaxed);
                crate::pacing::unpaced!(
                    warn,
                    ?drain,
                    "frame generation: keeping GPU presenter resources alive after non-drained toggle-off; will retry retirement"
                );
            }
        } else {
            PENDING_RETIRE.store(false, Relaxed);
        }
        NATIVE_ARMED.store(false, Relaxed);
        NGX_FEATURE_VRAM_BYTES.store(0, Relaxed);
        LAST_NGX_ERROR.store(0, Relaxed);
        set_generated_each(0);
        RUNNING.store(0, Relaxed);
        forget_inputs();
        crate::pacing::unpaced!(
            info,
            "frame generation: off; the title's frames are presented as they are"
        );
        return 0;
    }
    // Defense-in-depth: if an earlier toggle-off drain is still pending, never
    // cancel PENDING_RETIRE or reuse an undrained/quarantined presenter.
    if PENDING_RETIRE.load(Relaxed) {
        if let Some(this_presenting) = presenting.as_mut() {
            if this_presenting.wait(Some(host)) == crate::present_queue::DrainOutcome::Drained {
                *presenting = None;
                PENDING_RETIRE.store(false, Relaxed);
            } else {
                crate::pacing::unpaced!(
                    warn,
                    "frame generation: deferring activation until prior presenter drains"
                );
                return 0;
            }
        } else {
            PENDING_RETIRE.store(false, Relaxed);
        }
    }
    match presenting {
        Some(this_presenting) => {
            this_presenting.anew = true;
            this_presenting.earlier = None;
            this_presenting.earlier_has_camera = false;
            this_presenting.failures = 0;
            this_presenting.configured_each = wanted;
            this_presenting.configured_generator = (wanted != 0).then_some(generator);
            this_presenting.untagged_streak = 0;
            this_presenting.paused_no_inputs = false;
        }
        None => {
            // Of frames before it was on, and maybe of one long before.
            forget_inputs();
            let Some(mut created) =
                Presenting::new(host, swap_chain, present_queue.cloned(), window)
            else {
                give_up(generator, format_args!("no fence"), || None);
                return 0;
            };
            created.configured_each = wanted;
            created.configured_generator = (wanted != 0).then_some(generator);
            *presenting = Some(created);
            static PACER: Once = Once::new();
            PACER.call_once(|| {
                let _ = Builder::new().name("velo-frame-pacer".into()).spawn(pacer);
            });
        }
    }
    NATIVE_ARMED.store(wanted != 0, Relaxed);
    set_generated_each(wanted);
    RUNNING.store(
        if wanted == 0 {
            0
        } else {
            generator.index() as u32 + 1
        },
        Relaxed,
    );
    crate::pacing::unpaced!(
        info,
        generated_each = wanted,
        "{} frame generation: on, {wanted} generated to each frame of the title ({}x)",
        generator.name(),
        wanted + 1
    );
    wanted
}

/// The title presents `shown` (a title texture's host copy of `size`)
/// with the planes `over` it, in a window of `window`; `format` is the
/// swap chain's, which fits `shown`. True: its picture is shown by us,
/// after the frames generated before it. False: the caller presents it as
/// it always did (`plain`: it has to, the frame is read back at once), and
/// nothing of ours waits to be shown.
#[inline(never)]
pub(crate) fn present(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    present_queue: Option<&Arc<PresentQueue>>,
    displayed: &HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    bundle: (u64, u32),
    title_frame: u64,
) -> bool {
    let ours = present_frame(
        host,
        swap_chain,
        present_queue,
        displayed,
        over,
        size,
        window,
        format,
        plain,
        bundle,
        title_frame,
    );
    if !ours {
        flush_carried(host, swap_chain);
    }
    ours
}

pub(crate) fn flush_carried(host: &Host, swap_chain: &IDXGISwapChain3) {
    let mut presenting = held(&PRESENTING);
    let Some(this_presenting) = presenting.as_mut() else {
        return;
    };
    if this_presenting.swap_chain == *swap_chain {
        this_presenting.release_all(host);
    } else {
        this_presenting.drop_waiting();
    }
}

fn present_frame(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    present_queue: Option<&Arc<PresentQueue>>,
    displayed: &HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    bundle: (u64, u32),
    title_frame: u64,
) -> bool {
    // The frame's colour without the interface: this present's texture joins the
    // ring of textures the title presents, and the first copy submitted for it
    // since its last present, if any, is it (`crate::hudless`). Consumed
    // here whether or not this frame is generated: a copy of an earlier
    // frame's composite is never taken for a later one's.
    if xefg::presents() {
        // Intel's swap chain generates (`crate::xefg`): one generator at a time.
        return false;
    }
    // Retry draining & retiring a presenter kept alive by a prior timed-out toggle-off.
    // If drain still times out, keep PENDING_RETIRE set and defer any re-activation
    // instead of falling through to switch() on an undrained/quarantined presenter.
    if PENDING_RETIRE.load(Relaxed) {
        let mut presenting = held(&PRESENTING);
        match presenting.as_mut() {
            Some(this_presenting) => {
                if this_presenting.wait(Some(host)) == crate::present_queue::DrainOutcome::Drained {
                    *presenting = None;
                    PENDING_RETIRE.store(false, Relaxed);
                } else {
                    return false;
                }
            }
            None => PENDING_RETIRE.store(false, Relaxed),
        }
    }
    let warp_wanted = framewarp::wanted();
    // Do NOT return early while native FG is armed (`native_armed()`, e.g. paused on Map Screen).
    if asked() == 0 && generated_each() == 0 && !native_armed() && !warp_wanted {
        clean_idle_inputs();
        return false;
    }
    let hudless = hudless::presented(&displayed.texture);
    let asked_raw = asked();
    let (generator, total) = wanted();
    static CAP: Mutex<Option<DisplayCap>> = Mutex::new(None);
    let target = if total == 0 {
        (generator, 0)
    } else {
        let mut cap_guard = held(&CAP);
        let cap = cap_guard.get_or_insert_with(DisplayCap::default);
        let limited = cap.limit(swap_chain, total);
        (generator, limited)
    };
    if target.1 == 0 && generated_each() == 0 && !native_armed() && !warp_wanted {
        clean_idle_inputs();
        return false;
    }
    let mut presenting = held(&PRESENTING);
    let _zone = velo_tracy::zone!("frame generation: present");
    let each = switch(
        &mut presenting,
        host,
        swap_chain,
        present_queue,
        (window, format),
        target,
    );
    if each == 0 && !warp_wanted {
        if asked_raw > 0 {
            NATIVE_FG_WIN_REAL.fetch_add(1, Relaxed);
            NATIVE_FG_WIN_PLAIN.fetch_add(1, Relaxed);
            drop(presenting);
            maybe_emit_native_fg_state(target.0, asked_raw, 0, false, 0);
        }
        return false;
    }
    let generator = target.0;
    let Some(this_presenting) = presenting.as_mut() else {
        return false;
    };
    if this_presenting.swap_chain != *swap_chain {
        this_presenting.drop_waiting();
        this_presenting.swap_chain = swap_chain.clone();
        this_presenting.present_queue = present_queue.cloned();
    }
    let current_time = Instant::now();
    this_presenting.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    NATIVE_FG_WIN_REAL.fetch_add(1, Relaxed);
    if let Some(latest) = this_presenting.last.replace(current_time) {
        this_presenting.step = current_time.duration_since(latest);
        // 75/25 EMA (ported from AMER v5.2.3): smooths single-frame spikes so
        // generated frame spacing stays steady (`j95` reduction).
        this_presenting.interval = smooth_interval(this_presenting.interval, this_presenting.step);
    }
    let inputs = take_submitted();
    let current_pic_bytes = this_presenting.pictures_bytes();
    // Why this frame is presented as it is, if it is.
    let aside = |this_presenting: &mut Presenting, counter: &AtomicU64| {
        this_presenting.release_all(host);
        counter.fetch_add(1, Relaxed);
        NATIVE_FG_WIN_PLAIN.fetch_add(1, Relaxed);
        this_presenting.anew = true;
        this_presenting.earlier = None;
        this_presenting.earlier_has_camera = false;
        this_presenting.warp_earlier = None;
        for batch in this_presenting.batches.iter_mut().flatten() {
            batch.warp = None;
        }
        if let Some(warp) = &mut this_presenting.warp {
            warp.invalidate();
        }
        if warp_wanted {
            framewarp::idle();
        }
        false
    };
    if plain {
        let out = aside(this_presenting, &STEPPED_ASIDE);
        let paused = this_presenting.paused_no_inputs;
        drop(presenting);
        maybe_emit_native_fg_state(generator, asked_raw, each, paused, current_pic_bytes);
        return out;
    }
    let Some(inputs) = inputs else {
        if each > 0 {
            NATIVE_TAG_DROPS.fetch_add(1, Relaxed);
            let (paused, next_streak, _) = step_native_map_pause(
                this_presenting.paused_no_inputs,
                each,
                false,
                this_presenting.untagged_streak,
                native_tag_drop_grace(),
            );
            this_presenting.untagged_streak = next_streak;
            if paused && !this_presenting.paused_no_inputs {
                this_presenting.paused_no_inputs = true;
                set_generated_each(0);
                pacing::note_requested(0);
                pacing::note_accepted(0, false);
            }
        }
        let out = aside(this_presenting, &NO_INPUTS);
        let paused = this_presenting.paused_no_inputs;
        drop(presenting);
        maybe_emit_native_fg_state(generator, asked_raw, each, paused, current_pic_bytes);
        return out;
    };
    let gap = inputs_gap();
    let title_view = inputs
        .camera
        .as_ref()
        .and_then(|camera| View::of(camera, &inputs));
    let Some(PresentViews {
        fg_view: resource_view,
        has_real_camera,
        warp_view,
    }) = select_present_views(
        title_view,
        inputs.synced_view,
        || {
            View::projection_only(
                inputs.planes,
                inputs.fov,
                inputs.render,
                inputs.depth_inverted,
            )
        },
        fg_camera_mode(),
    )
    else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                camera = ?inputs.camera,
                planes = ?inputs.planes,
                fov = inputs.fov,
                "frame generation: neither the title's viewport record nor the upscaler dispatch yielded a valid projection; such frames are presented as they are (said once; counted)"
            );
        }
        if each > 0 {
            NATIVE_TAG_DROPS.fetch_add(1, Relaxed);
            let (paused, next_streak, _) = step_native_map_pause(
                this_presenting.paused_no_inputs,
                each,
                false,
                this_presenting.untagged_streak,
                native_tag_drop_grace(),
            );
            this_presenting.untagged_streak = next_streak;
            if paused && !this_presenting.paused_no_inputs {
                this_presenting.paused_no_inputs = true;
                set_generated_each(0);
                pacing::note_requested(0);
                pacing::note_accepted(0, false);
            }
        }
        let out = aside(this_presenting, &NO_CAMERA);
        let paused = this_presenting.paused_no_inputs;
        drop(presenting);
        maybe_emit_native_fg_state(generator, asked_raw, each, paused, current_pic_bytes);
        return out;
    };
    if this_presenting.untagged_streak != 0 || this_presenting.paused_no_inputs {
        this_presenting.untagged_streak = 0;
        if this_presenting.paused_no_inputs {
            this_presenting.paused_no_inputs = false;
            this_presenting.anew = true;
            this_presenting.earlier = None;
            set_generated_each(each);
        }
    }
    if has_real_camera != this_presenting.earlier_has_camera {
        this_presenting.anew = true;
        this_presenting.earlier = None;
    }
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                camera = ?inputs.camera,
                has_real_camera,
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                motion_vectors = format_args!("{}x{} scale {} {}", inputs.vectors_size[0], inputs.vectors_size[1], inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter = format_args!("{} {}", inputs.jitter[0], inputs.jitter[1]),
                depth_inverted = inputs.depth_inverted,
                picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                window = format_args!("{}x{}", window[0], window[1]),
                planes_over = over.len(),
                "frame generation: the first frame with inputs"
            );
        }
    }
    let failed = &FAILED[generator.index()];
    let picture = (size[0], size[1], format.0);
    let feature_render = match generator {
        Generator::Dlss => backing_render_extent(inputs.render, inputs.copies.made_for[0]),
        _ => inputs.render,
    };
    let desired = Made {
        generator,
        picture,
        render: feature_render,
        flags: match generator {
            Generator::Dlss | Generator::Mvfg => 0,
            Generator::Fsr | Generator::Ditto => fsrfg::flags(
                inputs.depth_inverted,
                inputs.vectors_jittered,
                inputs.vectors_at_output,
                format,
            ),
        },
    };
    if each > 0 && this_presenting.refused == Some(desired) {
        let out = aside(this_presenting, failed);
        drop(presenting);
        maybe_emit_native_fg_state(generator, asked_raw, each, false, current_pic_bytes);
        return out;
    }
    let slot = this_presenting.next_slot;
    this_presenting.release(host, |p, w| {
        w.slot == slot
            || p.batches[w.slot]
                .as_ref()
                .is_some_and(|this_batch| this_batch.warp.is_some())
    });
    for batch in this_presenting.batches.iter_mut().flatten() {
        batch.warp = None;
    }
    let Some(pictures) = this_presenting.pictures_for(slot, size, format, each as usize, over)
    else {
        give_up(
            generator,
            format_args!("no textures for the generated frames"),
            || None,
        );
        let out = aside(this_presenting, failed);
        drop(presenting);
        maybe_emit_native_fg_state(generator, asked_raw, each, false, current_pic_bytes);
        return out;
    };
    let pic_bytes = this_presenting.pictures_bytes();
    let motion = inputs.late_input.map(|input| {
        let current = framewarp::Stamp {
            view: warp_view,
            input,
        };
        let prior = this_presenting.warp_earlier.replace(current);
        framewarp::Motion::new(
            prior.unwrap_or(current),
            current,
            &mut this_presenting.warp_omega,
            inputs.reset || prior.is_none(),
        )
    });
    let warp_allowed = each == 0 || framewarp::with_fg();
    if warp_wanted && !warp_allowed {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                "Reflex 2 Frame Warp: bypassed while Frame Generation is active (VELO_FRAME_WARP_WITH_FG=0)"
            );
        }
    }
    let warp_camera =
        motion.filter(|this_motion| warp_allowed && this_motion.current.input.gameplay);
    let warp_uses_kept = hudless.is_none() && !over.is_empty();
    let warp_source = hudless
        .as_deref()
        .or_else(|| warp_uses_kept.then_some(&pictures.kept));
    let warp_fits = warp_source.filter(|color| {
        // SAFETY: a reference to the captured texture.
        let descriptor = unsafe { color.GetDesc() };
        descriptor.Width == u64::from(size[0])
            && descriptor.Height == size[1]
            && Some(descriptor.Format) == crate::host::swap_format(format)
    });
    let warp_capture = warp_camera.and(warp_fits);
    let mut warp = this_presenting.warp.take();
    if warp_capture.is_some()
        || (warp_wanted && warp_allowed && warp_fits.is_some() && warp.is_none())
    {
        // SAFETY: depth is a live copy referenced by inputs.
        let depth = unsafe { inputs.copies.depth.GetDesc().Format };
        if warp
            .as_ref()
            .is_none_or(|warp| !warp.matches(size, format, inputs.render, depth))
        {
            let can_replace = if let Some(old_warp) = warp.take() {
                let drain = this_presenting.wait(Some(host));
                if drain == crate::present_queue::DrainOutcome::Drained {
                    drop(old_warp);
                    true
                } else {
                    tracing::warn!(
                        ?drain,
                        "frame warp: keeping prior Warp context alive after non-drained resize/recreate"
                    );
                    this_presenting.quarantined_objects.push(Box::new(old_warp));
                    false
                }
            } else {
                true
            };
            if can_replace {
                warp = framewarp::Context::new(host, size, format, inputs.render, depth);
            }
        }
    }
    if warp_capture.is_none() {
        if let Some(warp) = &mut warp {
            warp.invalidate();
        }
        if each == 0 {
            this_presenting.warp = warp;
            let out = aside(this_presenting, &STEPPED_ASIDE);
            drop(presenting);
            maybe_emit_native_fg_state(generator, asked_raw, each, false, pic_bytes);
            return out;
        }
    }
    let base_reset =
        this_presenting.anew || inputs.reset || this_presenting.earlier.is_none() || gap;
    let earlier = this_presenting.earlier.filter(|_| has_real_camera);
    let mut feature = this_presenting
        .feature
        .clone()
        .filter(|this_feature| each != 0 && this_feature.made_for == desired);
    // Drain and release any superseded `NgxFeature` BEFORE creating the replacement
    // so two ~800 MB NGX heaps never overlap in VRAM (`FreeMemOnReleaseFeature = 1`).
    if each != 0 && feature.is_none() && this_presenting.feature.is_some() {
        let drain = this_presenting.wait(Some(host));
        if drain == crate::present_queue::DrainOutcome::Drained {
            this_presenting.feature = None;
        } else if let Some(previous) = this_presenting.feature.take() {
            this_presenting.quarantined_objects.push(Box::new(previous));
        }
    }
    let mut created = None;
    // Why the generation failed, if it did.
    let mut failure: Option<String> = None;
    let mut ngx_eval_error: Option<u32> = None;
    let swap_chain = this_presenting.swap_chain.as_raw();
    let frame_millis = this_presenting.step.as_secs_f32() * 1000.0;
    // The colour without the interface is only wanted where the interface is no
    // plane of the present ([`crate::hudless`]).
    let ordinary_hudless = hudless.as_deref().filter(|_| over.is_empty());
    let opt_ui_plane = (!bare_used_allows_no_ui(warp_wanted)
        && hudless::ui_alpha_enabled()
        && !hdr::hdr_active()
        && pictures.over.len() == 1
        && pictures
            .over_for
            .first()
            .is_some_and(|&(w, this_value, _)| w == u64::from(size[0]) && this_value == size[1]))
    .then(|| &pictures.over[0].0);
    let fence = unsafe {
        [
            framewarp::Due {
                graphics: this_presenting.fence.GetCompletedValue(),
                shown: this_presenting.shown_fence.GetCompletedValue(),
            },
            framewarp::Due {
                graphics: this_presenting.sent + 1,
                shown: 0,
            },
        ]
    };
    let was_bare = this_presenting.was_bare;
    let mut bare_used = false;
    let mut prepared = false;
    let mut reset = base_reset;
    let generated_slice = &pictures.generated[..each as usize];
    let mut burst_copy: Option<BurstCopy> = None;
    let mut mvf_ticket: Option<PresentTicket> = None;
    let mvf_submit_gen = SUBMITTED_GEN.load(Acquire);
    let mvf_present_sequence = qa_remote::present_seq().wrapping_add(1);
    let slot_read = this_presenting.batches[slot]
        .as_ref()
        .map_or(0, |this_batch| this_batch.read);
    let after_shown = slot_read.max(this_presenting.warp_read);
    let run_outcome = this_presenting.run(host, after_shown, |list| {
        if each != 0 && feature.is_none() {
            created = Some(make_feature(list, desired).map(Arc::new));
            feature = created.clone().and_then(Result::ok);
            reset |= feature.is_some();
        }
        // SAFETY: an open list of ours; the title's textures, read where
        // the layouts they have hold a copy's read or bracketed to where
        // one does (`crate::barriers::bracket`); our pictures and copies in
        // their states of rest, which they are left in.
        unsafe {
            let (mut read, mut unread) = barriers::bracket(displayed, ACCESS_COPY_SOURCE);
            for plane in over {
                let (there, origin) = barriers::bracket(plane.0, ACCESS_COPY_SOURCE);
                read.extend(there);
                unread.extend(origin);
            }
            barriers::record_textures(list, &read);
            list.ResourceBarrier(&[transition(&pictures.kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyResource(&pictures.kept, &displayed.texture);
            if bundle.0 != 0 {
                burst_copy = bug_bundle::record_burst_copy(&host.device, list, &displayed.texture);
            }
            for ((ours, _), plane) in pictures.over.iter().zip(over) {
                list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.CopyResource(ours, &plane.0.texture);
                list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
            }
            barriers::record_textures(list, &unread);
            list.ResourceBarrier(&[transition(
                &pictures.kept,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            if let Some(((warp, capture), motion)) = warp.as_mut().zip(warp_capture).zip(warp_camera.as_ref()) {
                let captured_state = if warp_uses_kept {
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                } else {
                    D3D12_RESOURCE_STATE_COPY_DEST
                };
                prepared = warp.prepare(host, list, fence, capture, captured_state, &pictures.kept, &inputs.copies.depth, motion, inputs.depth_inverted);
            }
            bare_used = prepared;
            reset |= bare_used != was_bare;
            let hudless = if bare_used {
                if warp_uses_kept { None } else { warp_capture }
            } else {
                ordinary_hudless
            };
            let ui_for_eval = if bare_used { None } else { opt_ui_plane };
            if let Some(feature) = &feature {
                let to_write: Vec<_> = generated_slice
                    .iter()
                    .map(|this_generated_slice| transition(this_generated_slice, PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
                    .collect();
                list.ResourceBarrier(&to_write);
                // The colour without the interface, read by the evaluation
                // (ours, a copy's destination at rest).
                if let Some(hudless) = hudless {
                    list.ResourceBarrier(&[transition(
                        hudless,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    )]);
                }
                if let Some(ui_texture) = ui_for_eval {
                    list.ResourceBarrier(&[transition(
                        ui_texture,
                        OVER_REST,
                        D3D12_RESOURCE_STATES(
                            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0
                                | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0,
                        ),
                    )]);
                }
                match &feature.of {
                    Of::Ngx(ngx) => {
                        let [clip_to_earlier, earlier_to_clip] = fg_reprojection(&resource_view, earlier.as_ref(), reset);
                        let evaluation = Evaluation {
                            feature: ngx,
                            pictures: &pictures,
                            inputs: &inputs,
                            view: &resource_view,
                            clip_to_earlier,
                            earlier_to_clip,
                            reset,
                            count: each,
                            hudless: if bare_used { None } else { hudless },
                            ui: ui_for_eval,
                            input_picture: if bare_used { hudless.unwrap_or(&pictures.kept) } else { &pictures.kept },
                        };
                        for index in 1..=each {
                            let result = evaluate(list, &evaluation, index);
                            if !succeeded(result) {
                                ngx_eval_error = Some(result);
                                LAST_NGX_ERROR.store(result, Relaxed);
                                failure = Some(evaluation_failure(result));
                                break;
                            }
                        }
                    }
                    Of::Fsr(context) => {
                        // DittoSR's generation ignores the picture without the
                        // interface its configuration names, and moves all it is
                        // given: it is given that picture, and the interface is
                        // put back over its frame, unmoved ([`crate::mvfg::interface`]).
                        let bare = hudless.filter(|this_hudless| {
                            context.library() == Library::Ditto && mvfg::interface_ready() && {
                                let (left, b) = (this_hudless.GetDesc(), pictures.kept.GetDesc());
                                (left.Width, left.Height, left.Format) == (b.Width, b.Height, b.Format)
                            }
                        });
                        let [right, up, forward, position] = resource_view.axes();
                        let frame = crate::fsrfg::Frame {
                            swap_chain,
                            depth: &inputs.copies.depth,
                            vectors: &inputs.copies.vectors,
                            picture: if bare_used { hudless.unwrap_or(&pictures.kept) } else { bare.unwrap_or(&pictures.kept) },
                            output: &generated_slice[0],
                            size,
                            format,
                            render: inputs.render,
                            jitter: inputs.jitter,
                            vectors_scale: inputs.vectors_scale,
                            planes: inputs.planes,
                            fov: inputs.fov,
                            frame_ms: frame_millis,
                            reset,
                            position,
                            up,
                            right,
                            forward,
                            hudless: if bare_used { None } else { hudless },
                        };
                        failure = context.generate(list, &frame).err();
                        if let (false, None, Some(bare)) = (bare_used, &failure, bare) {
                            let generated = &generated_slice[..1];
                            if let Err(why) = mvfg::interface(list, &pictures.kept, bare, generated, size, format) {
                                static SAID: AtomicBool = AtomicBool::new(false);
                                if !SAID.swap(true, Relaxed) {
                                    tracing::warn!("DittoSR frame generation: the interface not put back ({why})");
                                }
                            }
                        }
                    }
                    Of::Mvfg(context) => {
                        let frame = Frame {
                            depth: &inputs.copies.depth,
                            vectors: &inputs.copies.vectors,
                            picture: if bare_used { hudless.unwrap_or(&pictures.kept) } else { &pictures.kept },
                            outputs: generated_slice,
                            size,
                            format,
                            render: inputs.vectors_size,
                            vectors_scale: inputs.vectors_scale,
                            planes: inputs.planes,
                            depth_inverted: inputs.depth_inverted,
                            reset,
                        };
                        failure = context.generate(list, &frame).err();
                    }
                }
                let to_show: Vec<_> = generated_slice
                    .iter()
                    .map(|this_generated_slice| transition(this_generated_slice, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, PICTURE_REST))
                    .collect();
                list.ResourceBarrier(&to_show);
                if let Some(ui_texture) = ui_for_eval {
                    list.ResourceBarrier(&[transition(
                        ui_texture,
                        D3D12_RESOURCE_STATES(
                            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0
                                | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0,
                        ),
                        OVER_REST,
                    )]);
                }
                if let Some(hudless) = hudless {
                    list.ResourceBarrier(&[transition(
                        hudless,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                }
            }
            if mv_flicker::enabled() {
                let mvf_in = watchdog_inputs_from(&inputs, mvf_submit_gen, inputs.reset | take_watchdog_reset());
                let (mvf_color, mvf_state, mvf_format) = if let Some(this_ordinary_hudless) = ordinary_hudless {
                    let hd = this_ordinary_hudless.GetDesc();
                    if hd.Width == u64::from(size[0]) && hd.Height == size[1] {
                        (this_ordinary_hudless, D3D12_RESOURCE_STATE_COPY_DEST, hd.Format)
                    } else {
                        (&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, format)
                    }
                } else {
                    (&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, format)
                };
                mvf_ticket = mv_flicker::record_present(
                    host,
                    list,
                    mvf_color,
                    mvf_state,
                    size,
                    mvf_format,
                    title_frame,
                    mvf_present_sequence,
                    Some(&mvf_in),
                );
            }
            list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)]);
        }
        true
    });
    if run_outcome.submitted() {
        mv_flicker::commit_direct_fence(
            mvf_ticket,
            this_presenting.fence.clone(),
            this_presenting.sent,
        );
    } else {
        mv_flicker::abort_ticket(mvf_ticket);
    }
    mv_flicker::drain_completed(crate::host::finished());
    // What the list names, until it has run.
    if !prepared && let Some(warp) = warp.as_mut() {
        warp.invalidate();
    }
    let ran = run_outcome.submitted();
    this_presenting.warp = warp;
    this_presenting.was_bare = ran && bare_used;
    let warp_batch = (ran && prepared)
        .then_some(warp_camera)
        .flatten()
        .map(|motion| WarpBatch {
            motion,
            copies: inputs.copies.clone(),
            depth_inverted: inputs.depth_inverted,
            generated: each,
        });
    if warp_wanted && warp_batch.is_none() {
        framewarp::idle();
    }
    let replaced_history = match feature.as_deref().map(|this_feature| &this_feature.of) {
        Some(Of::Mvfg(context)) => context.take_replaced(),
        _ => Vec::new(),
    };
    if !replaced_history.is_empty() {
        if run_outcome == RunOutcome::SignalFailed {
            this_presenting
                .quarantined_objects
                .push(Box::new(replaced_history));
        } else {
            this_presenting.retire(Box::new(replaced_history));
        }
    }
    if run_outcome != RunOutcome::NotSubmitted {
        let over_textures: Vec<ID3D12Resource> = over
            .iter()
            .map(|(plane, _)| plane.texture.clone())
            .collect();
        this_presenting.hold_for_run(
            run_outcome,
            Box::new((
                pictures.clone(),
                inputs.copies.clone(),
                feature.clone(),
                hudless.clone(),
                displayed.texture.clone(),
                over_textures,
            )),
        );
    }
    match created {
        Some(Ok(updated)) => {
            if let Some(previous) = this_presenting.feature.replace(updated) {
                if run_outcome == RunOutcome::SignalFailed {
                    this_presenting.quarantined_objects.push(Box::new(previous));
                } else {
                    this_presenting.retire(Box::new(previous));
                }
            }
        }
        Some(Err(failed)) => remember_refusal(&mut this_presenting.refused, desired, failed),
        None => {}
    }
    if ran {
        let step = this_presenting.interval / (each + 1);
        this_presenting.batches[slot] = Some(Batch {
            pictures: pictures.clone(),
            eval: this_presenting.sent,
            reflex_frame: reflex::active_present_frame(),
            present: title_frame,
            last: each,
            step,
            by: reuse_by(current_time, this_presenting.interval, step),
            made: None,
            warp: warp_batch,
            read: slot_read,
        });
        this_presenting.next_slot = (slot + 1) % SLOTS;
        if let Some(duplicate) = burst_copy.take() {
            bug_bundle::submit_burst_frame(
                bundle.0,
                bundle.1,
                duplicate,
                BurstFrameFence::Direct {
                    fence: this_presenting.fence.clone(),
                    value: this_presenting.sent,
                },
                title_frame,
                true,
            );
        }
    } else {
        quarantine_unfenced(
            run_outcome,
            burst_copy.take(),
            &mut this_presenting.quarantined_objects,
        );
        // Nothing of ours ran: the caller's copy shows the frame.
        give_up(
            generator,
            format_args!("a list of ours did not run"),
            || None,
        );
        let out = aside(this_presenting, failed);
        drop(presenting);
        maybe_emit_native_fg_state(generator, asked_raw, each, false, pic_bytes);
        return out;
    }
    flight::note_present_call();
    if each == 0 {
        this_presenting.earlier = Some(resource_view);
        this_presenting.earlier_has_camera = has_real_camera;
        this_presenting.release_all(host);
        this_presenting.show_now(host, slot);
        drop(presenting);
        maybe_emit_native_fg_state(generator, asked_raw, 0, false, pic_bytes);
        return true;
    }
    if feature.is_none() || failure.is_some() {
        failed.fetch_add(1, Relaxed);
        if let Some(why) = failure {
            if should_recreate_on_eval_platform_error(
                ngx_eval_error,
                this_presenting.platform_error_retried,
            ) {
                this_presenting.platform_error_retried = true;
                NATIVE_REARMS.fetch_add(1, Relaxed);
                if let Some(previous) = this_presenting.feature.take() {
                    this_presenting.retire(Box::new(previous));
                }
                this_presenting.refused = None;
                tracing::warn!(
                    "DLSS frame generation: {why}; recreating NGX feature once with DLSSG.Reset=1 ({PLATFORM_ERROR_HINT})"
                );
            } else {
                static SAID: [AtomicBool; 5] = [const { AtomicBool::new(false) }; 5];
                if !SAID[generator.index()].swap(true, Relaxed) {
                    tracing::error!(
                        "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                        generator.name()
                    );
                }
                this_presenting.failures += 1;
                if gives_up(this_presenting.failures) {
                    give_up(
                        generator,
                        format_args!("{}", failures_in_a_row(&why)),
                        || {
                            if ngx_eval_error == Some(NGX_FAIL_PLATFORM_ERROR) {
                                Some(PLATFORM_ERROR_HINT.to_owned())
                            } else {
                                to_try(generator, dlss::model_folder().is_some(), dlssg_version)
                            }
                        },
                    );
                }
            }
        }
        // The title's picture is in ours: shown from there, once.
        this_presenting.anew = true;
        this_presenting.earlier = None;
        this_presenting.earlier_has_camera = false;
        this_presenting.release_all(host);
        this_presenting.show_now(host, slot);
        drop(presenting);
        maybe_emit_native_fg_state(generator, asked_raw, each, false, pic_bytes);
        return true;
    }
    LAST_NGX_ERROR.store(0, Relaxed);
    this_presenting.failures = 0;
    this_presenting.platform_error_retried = false;
    this_presenting.anew = false;
    this_presenting.earlier = Some(resource_view);
    this_presenting.earlier_has_camera = has_real_camera;
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    this_presenting.queue_batch(slot, each);
    drop(presenting);
    wake_pacer();
    maybe_emit_native_fg_state(generator, asked_raw, each, false, pic_bytes);
    true
}

#[inline]
fn bare_used_allows_no_ui(warp_wanted: bool) -> bool {
    warp_wanted && framewarp::with_fg()
}

/// The swap chain's buffers are about to be made again (or its window replaced):
/// drains all FG, Frame Warp, Skodar helper, and dedicated `PresentQueue` work
/// before releasing GPU resources. Returns [`crate::present_queue::DrainOutcome`];
/// on `TimedOut`, pending GPU/Warp resources stay alive so callers can defer
/// `ResizeBuffers` / teardown safely. When `replacing_window` is true and drain
/// succeeds, drops `PRESENTING` and `SKODAR_SIDE` so no stale swap-chain COM ref
/// outlives the old presenter.
#[inline(never)]
pub(crate) fn before_resize(
    host: &Host,
    pq: Option<&PresentQueue>,
    replacing_window: bool,
) -> crate::present_queue::DrainOutcome {
    use crate::present_queue::DrainOutcome;
    display_changed();
    invalidate_inputs(true);
    reflex::provider_reset();
    let mut overall = DrainOutcome::Drained;
    let fg = drain_outside_lock(
        &PRESENTING,
        |p| {
            p.drop_waiting();
            p.cadence = Cadence::default();
            p.anew = true;
            p.earlier = None;
            // Wait on BOTH FG fence and dedicated PresentQueue BEFORE touching
            // `p.warp`, `p.warp_batch`, or `p.warp_earlier`!
            let mut fg_drain = p.wait(Some(host));
            if let Some(owned) = pq
                && p.present_queue
                    .as_deref()
                    .is_none_or(|bound| !ptr::eq(bound, owned))
            {
                fg_drain = fg_drain.combine(owned.idle());
            }
            if fg_drain == DrainOutcome::Drained {
                for batch in p.batches.iter_mut().flatten() {
                    batch.warp = None;
                }
                p.warp_earlier = None;
                p.warp = None;
            }
            fg_drain
        },
        replacing_window,
        park_presenting,
    );
    if let Some(fg_drain) = fg {
        overall = overall.combine(fg_drain);
        if overall == DrainOutcome::Drained && replacing_window {
            PENDING_RETIRE.store(false, Relaxed);
        }
        return overall;
    }
    if let Some(owned) = pq {
        overall = overall.combine(owned.idle());
    }
    overall
}

fn park_presenting(newer: &mut Presenting, older: Presenting) {
    newer.quarantined_objects.push(Box::new(older));
}

fn drain_outside_lock<T>(
    slot: &Mutex<Option<T>>,
    drain: impl FnOnce(&mut T) -> crate::present_queue::DrainOutcome,
    release_when_drained: bool,
    park: impl FnOnce(&mut T, T),
) -> Option<crate::present_queue::DrainOutcome> {
    let mut claimed = held(slot).take()?;
    let outcome = drain(&mut claimed);
    let drained = outcome == crate::present_queue::DrainOutcome::Drained;
    if drained && release_when_drained {
        drop(claimed);
        return Some(outcome);
    }
    let mut lock_guard = held(slot);
    match lock_guard.as_mut() {
        None => *lock_guard = Some(claimed),
        Some(newer) if !drained => park(newer, claimed),
        Some(_) => {
            drop(lock_guard);
            drop(claimed);
        }
    }
    Some(outcome)
}

/// Clamps a measured title frame step before smoothing into `Presenting::interval`.
fn clamp_step(step: Duration) -> Duration {
    step.clamp(Duration::from_millis(4), Duration::from_millis(160))
}

/// 75/25 EMA smoothing of the title frame interval (`(previous * 3 + step) / 4`).
fn smooth_interval(previous: Duration, step: Duration) -> Duration {
    (previous * 3 + clamp_step(step)) / 4
}

/// The thread that shows the pictures that wait, each at its time.
/// Condvar fallback wait used when `PacerTimer` creation is unavailable.
///
/// ALWAYS releases `mutex` (via `condvar.wait_timeout`, unlocked spin-tail, or
/// explicit unlock+yield) so anchor polling (`allow_spin == false`) and
/// changed deadlines can NEVER busy-loop while holding `PRESENTING`.
fn wait_without_timer<'a, T>(
    mutex: &'a Mutex<T>,
    condvar: &Condvar,
    lock_guard: MutexGuard<'a, T>,
    deadline: Instant,
    spin_margin: Duration,
    allow_spin: bool,
    still_target: impl Fn(&T) -> bool,
) -> MutexGuard<'a, T> {
    let rem = deadline.saturating_duration_since(Instant::now());
    if !allow_spin {
        // Anchor polling (e.g. now + 500 us): never subtract spin_margin, and
        // always release the mutex even if `rem` is already zero.
        return if !rem.is_zero() {
            condvar
                .wait_timeout(lock_guard, rem)
                .unwrap_or_else(|error| error.into_inner())
                .0
        } else {
            drop(lock_guard);
            thread::yield_now();
            mutex.lock().unwrap_or_else(|error| error.into_inner())
        };
    }
    let sleep_for = rem.saturating_sub(spin_margin);
    let mut released = false;
    let lock_guard = if !sleep_for.is_zero() {
        released = true;
        condvar
            .wait_timeout(lock_guard, sleep_for)
            .unwrap_or_else(|error| error.into_inner())
            .0
    } else {
        lock_guard
    };
    let current_time = Instant::now();
    if current_time < deadline {
        if !spin_margin.is_zero() && still_target(&lock_guard) {
            drop(lock_guard);
            while Instant::now() < deadline {
                hint::spin_loop();
            }
            return mutex.lock().unwrap_or_else(|error| error.into_inner());
        }
        return condvar
            .wait_timeout(lock_guard, deadline.saturating_duration_since(current_time))
            .unwrap_or_else(|error| error.into_inner())
            .0;
    }
    if !released {
        drop(lock_guard);
        thread::yield_now();
        return mutex.lock().unwrap_or_else(|error| error.into_inner());
    }
    lock_guard
}

#[test]
fn condvar_fallback_anchor_poll_always_releases_presenter_mutex() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    let mutex = Mutex::new(Some(Instant::now() + Duration::from_secs(10)));
    let condvar = Condvar::new();
    let acquired = AtomicBool::new(false);
    let entered = AtomicBool::new(false);

    thread::scope(|scope| {
        let this_mutex = &mutex;
        let this_condvar = &condvar;
        let acq = &acquired;
        let ent = &entered;
        let waiter = scope.spawn(move || {
            let mut this_this_mutex = this_mutex.lock().unwrap();
            ent.store(true, SeqCst);
            for _ in 0..8 {
                let anchor_deadline = Instant::now() + Duration::from_micros(500);
                this_this_mutex = wait_without_timer(
                    this_mutex,
                    this_condvar,
                    this_this_mutex,
                    anchor_deadline,
                    Duration::from_micros(750),
                    false,
                    |front| *front == Some(anchor_deadline),
                );
                if acq.load(SeqCst) {
                    break;
                }
            }
        });
        while !entered.load(SeqCst) {
            thread::yield_now();
        }
        let _title = mutex.lock().unwrap();
        acquired.store(true, SeqCst);
        drop(_title);
        condvar.notify_one();
        waiter.join().unwrap();
    });
    assert!(acquired.load(SeqCst));

    let this_mutex = mutex.lock().unwrap();
    let stale_deadline = Instant::now() + Duration::from_micros(200);
    let _g2 = wait_without_timer(
        &mutex,
        &condvar,
        this_mutex,
        stale_deadline,
        Duration::from_micros(750),
        true,
        |front| *front == Some(stale_deadline),
    );
}

fn pacer() {
    crate::host::frame_thread();
    // HIGHEST (+2): matches `velo-rawinput` and stays above `velo-heap-ahead`
    // (+1) and normal/wake-boosted worker threads so the half-frame fence check
    // and `Shown::Kept` flip are never jittered by background work.
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
        };
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let Some(host) = crate::host::host() else {
        return;
    };
    let wake = *PACER_WAKE.get_or_init(|| {
        // SAFETY: unnamed, initially unsignaled auto-reset event, owned for the process lifetime.
        unsafe { Win32::System::Threading::CreateEventW(ptr::null(), 0, 0, ptr::null()) as usize }
    });
    let timer = (wake != 0).then(PacerTimer::new).flatten();
    let wait = |lock_guard: MutexGuard<'static, Option<Presenting>>,
                deadline: Instant,
                allow_spin: bool| {
        if let Some(timer) = &timer {
            drop(lock_guard);
            timer.wait(deadline, wake);
            held(&PRESENTING)
        } else {
            wait_without_timer(
                &PRESENTING,
                &WAITING,
                lock_guard,
                deadline,
                fg_spin_margin(),
                allow_spin,
                |current_state| {
                    current_state
                        .as_ref()
                        .is_some_and(|this_state| !this_state.waiting.is_empty())
                },
            )
        }
    };
    let mut presenting = held(&PRESENTING);
    loop {
        let following = presenting.as_mut().and_then(Presenting::next_due);
        presenting = match following {
            None => WAITING
                .wait(presenting)
                .unwrap_or_else(|error| error.into_inner()),
            Some(None) => wait(presenting, Instant::now() + MADE_POLL, false),
            Some(Some(location)) if location > Instant::now() => wait(presenting, location, true),
            Some(Some(location)) => {
                if let Some(this_presenting) = presenting.as_mut()
                    && let Some(w) = this_presenting.waiting.pop_front()
                {
                    let _zone = velo_tracy::zone!("frame generation: show a waiting picture");
                    this_presenting.show(host, w.slot, w.shown);
                    this_presenting.cadence = Cadence {
                        due: Some(location),
                        shown: Some(Instant::now()),
                    };
                }
                presenting
            }
        };
    }
}

/// The report's line (diagnostics builds): what was counted since the last;
/// none for a stretch it was off all through.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST)
        .replace(Instant::now())
        .map_or(0.0, |latest| latest.elapsed().as_secs_f64());
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0 {
        return;
    }
    let take = |atomic_u64: &AtomicU64| atomic_u64.swap(0, Relaxed) as f64;
    let per_second = |amount: f64| if seconds > 0.0 { amount / seconds } else { 0.0 };
    let [dlss, fsr, mvfg, ditto] = Generator::ALL.map(|everything| everything.index());
    for (name, index) in [("MVFG", mvfg), ("DittoSR", ditto)] {
        tracing::debug!(
            "  frame generation by {name}: per second {:.1} frames generated; per frame of the title {:.2} failed; \
             since the start {} contexts made",
            per_second(take(&GENERATED[index])),
            take(&FAILED[index]) / frames,
            FEATURES[index].load(Relaxed),
        );
    }
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS and {:.1} by FSR, {:.1} presented by \
         it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are \
         for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and \
         {:.2} with FSR (generation, feature or list), {:.2} resets, {:.2} of its own pictures shown late (the \
         next frame was there), {:.2} generated pictures let go; {} inputs of lists never submitted; since the \
         start {} DLSS features and {} FSR contexts made, {} input copy pairs, {} refused with every pair in flight",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES[dlss].load(Relaxed),
        FEATURES[fsr].load(Relaxed),
        COPIES_MADE.load(Relaxed),
        COPIES_REFUSED.load(Relaxed),
    );
}

/// The frames asked to be generated to each of the title's (0 off, up to
/// five), for Streamline's frame generation (`crate::slfg`), which says
/// itself what the card gives.
pub fn asked_count() -> u32 {
    asked()
}

/// A frame's inputs for Streamline's frame generation: the copies of its
/// depth and motion vectors and what its constants are made of.
pub(crate) struct ForStreamline {
    pub depth: ID3D12Resource,
    pub vectors: ID3D12Resource,
    pub depth_format: i32,
    pub vectors_format: i32,
    pub render: [u32; 2],
    pub vectors_size: [u32; 2],
    /// Whether the camera came from the title's viewport record (else a
    /// projection of the dispatch's planes and field of view, the camera's
    /// motion left to the motion vectors).
    pub camera: bool,
    pub history: StreamlineHistory,
    earlier: Option<View>,
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    reset: bool,
    depth_inverted: bool,
    vectors_jittered: bool,
    /// Held until a later present (the copies the tags name).
    pub keep: Box<dyn any::Any + Send>,
}

const GAP_FLOOR_US: u64 = 100_000;

static LAST_INPUTS_US: AtomicU64 = AtomicU64::new(0);
static USUAL_US: AtomicU64 = AtomicU64::new(0);
static GAP_RESETS: AtomicU64 = AtomicU64::new(0);

fn history_gap(latest: &AtomicU64, usual: &AtomicU64, now_us: u64) -> Option<u64> {
    let now_us = now_us.max(1);
    let earlier = latest.swap(now_us, Relaxed);
    if earlier == 0 {
        return None;
    }
    let interval = now_us.saturating_sub(earlier);
    let typical = usual.load(Relaxed);
    if interval > GAP_FLOOR_US.max(typical.saturating_mul(3)) {
        return Some(interval);
    }
    usual.store(
        if typical == 0 {
            interval
        } else {
            (typical * 7 + interval) / 8
        },
        Relaxed,
    );
    None
}

fn inputs_gap() -> bool {
    let Some(gap_us) = history_gap(&LAST_INPUTS_US, &USUAL_US, crate::host::now_us()) else {
        return false;
    };
    if GAP_RESETS.fetch_add(1, Relaxed) < 8 {
        tracing::info!(
            gap_ms = gap_us / 1000,
            usual_ms = USUAL_US.load(Relaxed) / 1000,
            "frame generation: history starts anew after a hitch, menu or load between frames with inputs (said 8 times at most)"
        );
    }
    true
}

/// The view of the last frame given to Streamline, and whether it was the
/// title's camera.
static SL_EARLIER: Mutex<Option<(View, bool)>> = Mutex::new(None);

struct PresentViews {
    /// View passed to Frame Generation (projection-only by default, or the
    /// title's real camera when `VELO_FG_CAMERA=real`).
    fg_view: View,
    /// True iff `fg_view` came from the title's real camera record.
    has_real_camera: bool,
    /// View passed to Reflex 2 Frame Warp (always prefers the real title camera
    /// pose even when FG defaults to projection-only).
    warp_view: View,
}

fn select_present_views(
    title_view: Option<View>,
    synced_view: Option<View>,
    projection_only: impl FnOnce() -> Option<View>,
    chosen_mode: FgCameraMode,
) -> Option<PresentViews> {
    let recorded = chosen_mode.view(synced_view, || title_view);
    let has_real_camera = recorded.is_some();
    if let (FgCameraMode::Synced, Some(fg_view)) = (chosen_mode, recorded) {
        let warp_view = title_view.or_else(projection_only)?;
        return Some(PresentViews {
            fg_view,
            has_real_camera,
            warp_view,
        });
    }
    let fg_view = recorded.or_else(projection_only)?;
    let warp_view = title_view.unwrap_or(fg_view);
    Some(PresentViews {
        fg_view,
        has_real_camera,
        warp_view,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FgCameraMode {
    Projection,
    Synced,
    Real,
}

impl FgCameraMode {
    fn view(self, gpu: Option<View>, cpu: impl FnOnce() -> Option<View>) -> Option<View> {
        match self {
            Self::Projection => None,
            Self::Synced => gpu,
            Self::Real => cpu(),
        }
    }
}

fn parse_fg_camera_mode(contents: Option<&str>) -> FgCameraMode {
    match contents
        .map(|this_text| this_text.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("synced" | "gpu") => FgCameraMode::Synced,
        Some("real" | "camera" | "1" | "on" | "true") => FgCameraMode::Real,
        _ => FgCameraMode::Projection,
    }
}

fn fg_camera_mode() -> FgCameraMode {
    static MODE: OnceLock<FgCameraMode> = OnceLock::new();
    *MODE.get_or_init(|| parse_fg_camera_mode(env::var("VELO_FG_CAMERA").ok().as_deref()))
}

pub(crate) fn wants_synced_camera() -> bool {
    fg_camera_mode() == FgCameraMode::Synced && wants_inputs()
}

pub(crate) fn note_synced_camera(hit: bool) {
    static HITS: AtomicU64 = AtomicU64::new(0);
    static MISSES: AtomicU64 = AtomicU64::new(0);
    let (hits, fallback) = if hit {
        (HITS.fetch_add(1, Relaxed) + 1, MISSES.load(Relaxed))
    } else {
        (HITS.load(Relaxed), MISSES.fetch_add(1, Relaxed) + 1)
    };
    let total = hits + fallback;
    if total == 1 || total.is_multiple_of(600) {
        tracing::info!(hits, fallback, "VELO_FG_CAMERA=synced");
    }
}

impl View {
    /// No camera record: the camera at the origin looking down `+Z`
    /// (left-handed), with the dispatch's planes, field of view and render
    /// size's aspect.
    pub(crate) fn projection_only(
        planes: [f32; 2],
        fov: f32,
        render: [u32; 2],
        depth_inverted: bool,
    ) -> Option<View> {
        if planes.iter().any(|plane| plane.is_nan()) || render.contains(&0) {
            return None;
        }
        let near = f64::from(planes[0].min(planes[1]));
        let far = f64::from(planes[0].max(planes[1]));
        let aspect = f64::from(render[0]) / f64::from(render[1]);
        let (to_clip, from_clip, far_clamped) =
            perspective_lh(near, far, f64::from(fov), aspect, depth_inverted)?;
        let identity = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        Some(View {
            to_world: identity,
            from_world: identity,
            to_clip,
            from_clip,
            near: near as f32,
            far: far_clamped,
            fov,
            aspect: aspect as f32,
            synced: false,
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct StreamlineHistory {
    view: View,
    camera: bool,
    epoch: u64,
}

impl StreamlineHistory {
    pub(crate) fn commit(self) {
        if let Some(mut slot) = current_inputs(&SL_EARLIER, &INPUT_EPOCH, self.epoch) {
            *slot = Some((self.view, self.camera));
        }
    }
}

fn take_streamline_frame<T>(
    submitted: &Mutex<Option<Option<T>>>,
    earlier: &Mutex<Option<(View, bool)>>,
) -> (Option<T>, Option<(View, bool)>) {
    let inputs = held(submitted).take().flatten();
    let previous = held(earlier).take();
    (inputs, previous)
}

fn eligible_streamline_earlier(
    previous: Option<(View, bool)>,
    camera: bool,
    reset: bool,
) -> Option<View> {
    previous
        .filter(|&(_, was)| !reset && was == camera)
        .map(|(resource_view, _)| resource_view)
}

const FG_IDENTITY: [[f32; 4]; 4] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

fn fg_reprojection(
    resource_view: &View,
    earlier: Option<&View>,
    reset: bool,
) -> [[[f32; 4]; 4]; 2] {
    match earlier.filter(|_| !reset) {
        Some(earlier) => [
            single(&resource_view.clip_to_clip_of(earlier)),
            single(&earlier.clip_to_clip_of(resource_view)),
        ],
        None => [FG_IDENTITY; 2],
    }
}

/// The inputs of the frame last submitted, taken (each frame's once), for
/// Streamline's frame generation. Always consumes the submitted frame even
/// while generation is off so stale inputs do not leak across toggles.
pub(crate) fn for_streamline(enabled: bool) -> Option<ForStreamline> {
    let epoch = INPUT_EPOCH.load(Acquire);
    // Taking the old view makes a dropped candidate equivalent to a gap.
    let (inputs, previous) = take_streamline_frame(&SUBMITTED, &SL_EARLIER);
    let inputs = inputs.filter(|_| enabled && INPUT_EPOCH.load(Acquire) == epoch)?;
    let gap = inputs_gap();
    for (size, (width, height, _)) in [inputs.render, inputs.vectors_size]
        .into_iter()
        .zip(inputs.copies.made_for)
    {
        if size.contains(&0) || u64::from(size[0]) > width || size[1] > height {
            return None;
        }
    }
    if !inputs
        .jitter
        .iter()
        .chain(&inputs.vectors_scale)
        .all(|item| item.is_finite())
    {
        return None;
    }
    let recorded = fg_camera_mode().view(inputs.synced_view, || {
        inputs
            .camera
            .as_ref()
            .and_then(|camera| View::of(camera, &inputs))
    });
    let camera = recorded.is_some();
    let Some(resource_view) = recorded.or_else(|| {
        View::projection_only(
            inputs.planes,
            inputs.fov,
            inputs.render,
            inputs.depth_inverted,
        )
    }) else {
        NO_CAMERA.fetch_add(1, Relaxed);
        return None;
    };
    let earlier = eligible_streamline_earlier(previous, camera, inputs.reset || gap);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    Some(ForStreamline {
        depth: inputs.copies.depth.clone(),
        vectors: inputs.copies.vectors.clone(),
        depth_format: inputs.copies.made_for[0].2,
        vectors_format: inputs.copies.made_for[1].2,
        render: inputs.render,
        vectors_size: inputs.vectors_size,
        camera,
        history: StreamlineHistory {
            view: resource_view,
            camera,
            epoch,
        },
        earlier,
        jitter: inputs.jitter,
        vectors_scale: inputs.vectors_scale,
        reset: inputs.reset || gap || earlier.is_none(),
        depth_inverted: inputs.depth_inverted,
        vectors_jittered: inputs.vectors_jittered,
        keep: Box::new(inputs.copies.clone()),
    })
}

impl ForStreamline {
    /// Streamline's common constants of the frame in exact left-handed
    /// row-vector layout: projection-only with identity clip-to-clip matrices
    /// by default (`VELO_FG_CAMERA=projection`, leaving camera motion to the
    /// motion vectors), or real per-frame camera transforms + clip-to-clip
    /// reprojection when opted in via `VELO_FG_CAMERA=real` and the title's
    /// camera is available, with clean history resets across resolution or
    /// mode changes.
    pub(crate) fn constants(&self, reset_history: bool) -> Constants {
        use crate::slfg::abi;
        let resource_view = &self.history.view;
        let [right, up, forward, location] = resource_view.axes();
        let reset = self.reset || reset_history;
        let earlier = self.earlier.as_ref().filter(|_| self.camera);
        let [clip_to_previous, previous_to_clip] = fg_reprojection(resource_view, earlier, reset);
        abi::Constants {
            base: abi::BaseStructure::new(abi::CONSTANTS, 2),
            camera_view_to_clip: single(&resource_view.to_clip),
            clip_to_camera_view: single(&resource_view.from_clip),
            clip_to_lens_clip: FG_IDENTITY,
            clip_to_prev_clip: clip_to_previous,
            prev_clip_to_clip: previous_to_clip,
            jitter_offset: self.jitter,
            mvec_scale: streamline_mvec_scale(self.vectors_scale, self.vectors_size),
            camera_pinhole_offset: [0.0, 0.0],
            camera_pos: location,
            camera_up: up,
            camera_right: right,
            camera_fwd: forward,
            camera_near: resource_view.near,
            camera_far: resource_view.far,
            camera_fov: resource_view.fov,
            camera_aspect_ratio: resource_view.aspect,
            motion_vectors_invalid_value: f32::MAX, // Streamline's INVALID_FLOAT.
            depth_inverted: abi::boolean(self.depth_inverted),
            camera_motion_included: abi::TRUE,
            motion_vectors_3d: abi::FALSE,
            reset: abi::boolean(reset),
            orthographic_projection: abi::FALSE,
            motion_vectors_dilated: abi::FALSE,
            motion_vectors_jittered: abi::boolean(self.vectors_jittered),
            min_relative_linear_depth_object_separation: 40.0,
        }
    }
}

#[cfg(test)]
mod camera_math_tests {
    use super::{M4, View, mul, ngx_motion_params, perspective_lh};
    use std::array;

    use super::{FG_IDENTITY, FgCameraMode, fg_reprojection, select_present_views, single};

    #[test]
    fn synced_uses_the_gpu_view_and_reprojects_a_relative_eye_at_5000_metres() {
        let planes = [0.15, 5000.0];
        let render = [2560, 1440];
        let projection = View::projection_only(planes, 1.0, render, true).unwrap();
        let mut rh_projection = single(&projection.to_clip);
        rh_projection[2] = rh_projection[2].map(|item| -item);
        let (s, c) = 0.37_f32.sin_cos();
        let rh_inverse = [
            [c, 0.0, -s, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [s, 0.0, c, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let rh_rotation = array::from_fn(|r| array::from_fn(|c| rh_inverse[c][r]));
        let mut camera = crate::rrraw::hit::Camera {
            world_to_view: rh_rotation,
            view_to_world: rh_inverse,
            position: [5000.0, 0.0, 0.0],
            projection: rh_projection,
            jitter: [0.0; 2],
        };
        let previous = View::synced(&camera, planes, 1.0, render, true, [0.0; 2]).unwrap();
        camera.position[0] = f32::from_bits(5000.0f32.to_bits() + 1);
        let current = View::synced(&camera, planes, 1.0, render, true, [0.0; 2]).unwrap();
        let picked = select_present_views(
            None,
            Some(current),
            || Some(projection),
            FgCameraMode::Synced,
        )
        .unwrap();
        assert_eq!(picked.fg_view.axes()[3], camera.position);
        assert_eq!(picked.fg_view.axes()[2], [-s, 0.0, -c]);
        assert_eq!(picked.warp_view.axes(), projection.axes());

        let relative = f64::from(camera.position[0]) - 5000.0;
        let expected = current.to_clip[0][0] * relative * f64::from(c) / current.to_clip[3][2];
        let to_previous = current.clip_to_clip_of(&previous);
        let from_previous = previous.clip_to_clip_of(&current);
        assert!((to_previous[2][0] - expected).abs() < 1e-12);
        assert!((from_previous[2][0] + expected).abs() < 1e-12);
        for (index, table_row) in mul(&to_previous, &from_previous).iter().enumerate() {
            for (column, &value) in table_row.iter().enumerate() {
                assert!((value - f64::from(FG_IDENTITY[index][column])).abs() < 1e-6);
            }
        }
        assert!(View::synced(&camera, planes, 1.0, render, true, [0.25, 0.0]).is_none());

        let missing = select_present_views(
            Some(previous),
            None,
            || Some(projection),
            FgCameraMode::Synced,
        )
        .unwrap();
        assert!(!missing.has_real_camera);
        assert_eq!(missing.fg_view.axes(), projection.axes());
        let earlier = super::eligible_streamline_earlier(
            Some((current, true)),
            missing.has_real_camera,
            false,
        );
        assert!(earlier.is_none());
        assert_eq!(
            fg_reprojection(&missing.fg_view, earlier.as_ref(), true),
            [FG_IDENTITY; 2]
        );
        let steady =
            super::eligible_streamline_earlier(Some((missing.fg_view, false)), false, false);
        assert!(steady.is_some(), "continuous fallback does not reset again");
    }

    fn test_rh_camera_with_projection(lh_projection: M4) -> crate::rrraw::hit::Camera {
        let mut rh_projection = single(&lh_projection);
        rh_projection[2] = rh_projection[2].map(|item| -item);
        let (s, c) = 0.25_f32.sin_cos();
        let rh_inverse = [
            [c, 0.0, -s, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [s, 0.0, c, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let rh_rotation = array::from_fn(|r| array::from_fn(|column| rh_inverse[column][r]));
        crate::rrraw::hit::Camera {
            world_to_view: rh_rotation,
            view_to_world: rh_inverse,
            position: [123.0, 45.0, -67.0],
            projection: rh_projection,
            jitter: [0.0; 2],
        }
    }

    #[test]
    fn synced_accepts_4k_balanced_rounded_render_size_with_16_9_cbv() {
        let planes = [0.15, 5000.0];
        let fov = 1.0;
        let render = [2224, 1248];
        let true_aspect = 16.0 / 9.0;
        let (lh_proj, _, _) =
            perspective_lh(0.15, 5000.0, f64::from(fov), true_aspect, true).unwrap();
        let camera = test_rh_camera_with_projection(lh_proj);
        let resource_view = View::synced(&camera, planes, fov, render, true, [0.0; 2])
            .expect("2224x1248 16:9 CBV must pass");
        assert!(resource_view.synced);
        assert!((resource_view.aspect - (16.0_f32 / 9.0)).abs() < 1e-5);
        for (index, table_row) in mul(&resource_view.to_clip, &resource_view.from_clip)
            .iter()
            .enumerate()
        {
            for (this_index, &value) in table_row.iter().enumerate() {
                assert!((value - f64::from(FG_IDENTITY[index][this_index])).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn synced_accepts_1440p_balanced_with_small_offdiagonal_noise() {
        let planes = [0.15, 5000.0];
        let fov = 1.0;
        let render = [1488, 832];
        let true_aspect = 16.0 / 9.0;
        let (lh_proj, _, _) =
            perspective_lh(0.15, 5000.0, f64::from(fov), true_aspect, true).unwrap();
        let mut camera = test_rh_camera_with_projection(lh_proj);
        camera.projection[0][1] = 1e-7;
        camera.projection[1][0] = -1e-7;
        camera.projection[2][0] = 1e-7;
        camera.projection[3][1] = -1e-7;
        let resource_view = View::synced(&camera, planes, fov, render, true, [0.0; 2])
            .expect("1488x832 16:9 CBV with 1e-7 off-diagonal noise must pass");
        assert!(resource_view.synced);
        assert!((resource_view.aspect - (16.0_f32 / 9.0)).abs() < 1e-5);

        camera.projection[0][1] = 1e-2;
        assert!(View::synced(&camera, planes, fov, render, true, [0.0; 2]).is_none());
    }

    #[test]
    fn synced_accepts_infinite_reversed_z_cbv_with_finite_dlss_planes() {
        let planes = [0.15, 10000.0];
        let fov = 1.0;
        let render = [2224, 1248];
        let true_aspect = 16.0 / 9.0;
        let (lh_inf_proj, _, _) =
            perspective_lh(0.15, f64::INFINITY, f64::from(fov), true_aspect, true).unwrap();
        assert_eq!(lh_inf_proj[2][2], 0.0);
        assert_eq!(lh_inf_proj[3][2], 0.15);
        let camera = test_rh_camera_with_projection(lh_inf_proj);
        let resource_view = View::synced(&camera, planes, fov, render, true, [0.0; 2])
            .expect("infinite reversed-Z CBV with finite planes must pass");
        assert!(resource_view.synced);
        assert_eq!(resource_view.to_clip[2][2], 0.0);
        assert!((resource_view.to_clip[3][2] - 0.15).abs() < 1e-6);
        for (index, table_row) in mul(&resource_view.to_clip, &resource_view.from_clip)
            .iter()
            .enumerate()
        {
            for (this_index, &value) in table_row.iter().enumerate() {
                assert!((value - f64::from(FG_IDENTITY[index][this_index])).abs() < 1e-6);
            }
        }
        // Standard-Z dispatch must still reject a reversed-Z CBV.
        assert!(View::synced(&camera, planes, fov, render, false, [0.0; 2]).is_none());
    }

    #[test]
    fn synced_rejects_wrong_aspect_and_mismatched_jitter() {
        let planes = [0.15, 5000.0];
        let fov = 1.0;
        let render = [2224, 1248];
        // 1:1 shadow/reflection cube camera vs 16:9 render size.
        let (cube_proj, _, _) = perspective_lh(0.15, 5000.0, f64::from(fov), 1.0, true).unwrap();
        let cube_camera = test_rh_camera_with_projection(cube_proj);
        assert!(View::synced(&cube_camera, planes, fov, render, true, [0.0; 2]).is_none());

        // Valid 16:9 camera with mismatched jitter.
        let (main_proj, _, _) =
            perspective_lh(0.15, 5000.0, f64::from(fov), 16.0 / 9.0, true).unwrap();
        let main_camera = test_rh_camera_with_projection(main_proj);
        assert!(View::synced(&main_camera, planes, fov, render, true, [0.25, 0.0]).is_none());

        // Valid 16:9 camera with mismatched FOV.
        assert!(View::synced(&main_camera, planes, 1.2, render, true, [0.0; 2]).is_none());
    }

    #[test]
    fn ngx_motion_params_normalize_scale_and_keep_pixel_jitter() {
        let size = [2560, 1440];
        let jitter = [0.25, -0.375];
        assert_eq!(
            ngx_motion_params([2560.0, 1440.0], size, jitter),
            [
                (c"DLSSG.JitterOffsetX", 0.25),
                (c"DLSSG.JitterOffsetY", -0.375),
                (c"DLSSG.MvecScaleX", 1.0),
                (c"DLSSG.MvecScaleY", 1.0),
            ]
        );
        assert_eq!(
            ngx_motion_params([-1280.0, 720.0], size, jitter).map(|(_, value)| value),
            [0.25, -0.375, -0.5, 0.5,]
        );
    }

    fn mul_vec(v: [f64; 4], m: &M4) -> [f64; 4] {
        [0, 1, 2, 3].map(|item| (0..4).map(|index| v[index] * m[index][item]).sum())
    }

    #[test]
    fn perspective_lh_maps_positive_z_depth_and_inverts_cleanly() {
        let near = 0.2;
        let aspect = 2560.0 / 1440.0;
        for far in [900.0, f64::INFINITY, f64::from(f32::MAX)] {
            for inverted in [false, true] {
                let (to_clip, from_clip, far_clamped) =
                    perspective_lh(near, far, 1.0, aspect, inverted).expect("valid lh projection");
                assert!(far_clamped.is_finite());
                assert_eq!(
                    to_clip[2][3], 1.0,
                    "LH row-vector projection must set w = +z"
                );
                assert_eq!(
                    from_clip[3][2], 1.0,
                    "LH inverse projection must reconstruct +z"
                );
                let depth = |z: f64| to_clip[2][2] + to_clip[3][2] / z;
                let near_ndc = if inverted { 1.0 } else { 0.0 };
                assert!((depth(near) - near_ndc).abs() < 1e-9);
                assert!((depth(far) - (1.0 - near_ndc)).abs() < 1e-9);
                // Unproject a mid-depth point and verify +Z forward sign.
                let z_mid = 10.0;
                let clip = mul_vec([0.0, 0.0, z_mid, 1.0], &to_clip);
                let ndc = [clip[0] / clip[3], clip[1] / clip[3], clip[2] / clip[3], 1.0];
                let unproj = mul_vec(ndc, &from_clip);
                let view_z = unproj[2] / unproj[3];
                assert!(
                    (view_z - z_mid).abs() < 1e-6,
                    "expected +10.0, got {view_z}"
                );
                // Exact matrix inverse.
                let identifier = mul(&to_clip, &from_clip);
                for (index, table_row) in identifier.iter().enumerate() {
                    for (this_index, &v) in table_row.iter().enumerate() {
                        assert!((v - f64::from(index == this_index)).abs() < 1e-9);
                    }
                }
            }
        }
    }

    #[test]
    fn lh_real_camera_reprojects_world_point_across_rotation_and_translation() {
        let make_view = |yaw: f64, position: [f64; 3]| {
            let (s, c) = yaw.sin_cos();
            let right = [c, 0.0, -s];
            let up = [0.0, 1.0, 0.0];
            let forward = [s, 0.0, c];
            let dot = |first: [f64; 3], second: [f64; 3]| {
                first[0] * second[0] + first[1] * second[1] + first[2] * second[2]
            };
            let to_world = [
                [right[0], right[1], right[2], 0.0],
                [up[0], up[1], up[2], 0.0],
                [forward[0], forward[1], forward[2], 0.0],
                [position[0], position[1], position[2], 1.0],
            ];
            let from_world = [
                [right[0], up[0], forward[0], 0.0],
                [right[1], up[1], forward[1], 0.0],
                [right[2], up[2], forward[2], 0.0],
                [
                    -dot(position, right),
                    -dot(position, up),
                    -dot(position, forward),
                    1.0,
                ],
            ];
            let (to_clip, from_clip, far) =
                perspective_lh(0.15, 5000.0, 1.0, 16.0 / 9.0, true).unwrap();
            View {
                to_world,
                from_world,
                to_clip,
                from_clip,
                near: 0.15,
                far,
                fov: 1.0,
                aspect: 16.0 / 9.0,
                synced: false,
            }
        };
        let previous = make_view(0.0, [0.0, 2.0, 0.0]);
        let curr = make_view(0.12, [0.5, 2.1, 0.8]);
        let world_pt = [3.0, 1.5, 18.0, 1.0];
        let project = |resource_view: &View| {
            let mul_vec_result = mul_vec(
                mul_vec(world_pt, &resource_view.from_world),
                &resource_view.to_clip,
            );
            [
                mul_vec_result[0] / mul_vec_result[3],
                mul_vec_result[1] / mul_vec_result[3],
                mul_vec_result[2] / mul_vec_result[3],
            ]
        };
        let previous_ndc = project(&previous);
        let curr_ndc = project(&curr);
        let reproj = mul_vec(
            [curr_ndc[0], curr_ndc[1], curr_ndc[2], 1.0],
            &curr.clip_to_clip_of(&previous),
        );
        let reproj_ndc = [
            reproj[0] / reproj[3],
            reproj[1] / reproj[3],
            reproj[2] / reproj[3],
        ];
        for index in 0..3 {
            assert!(
                (reproj_ndc[index] - previous_ndc[index]).abs() < 1e-6,
                "axis {index}: {reproj_ndc:?} vs {previous_ndc:?}"
            );
        }
    }
}

#[cfg(test)]
mod pacing_tests {
    use super::{
        Cadence, Duration, Instant, MADE_POLL, SLOTS, Shown, VecDeque, cadence_due, clamp_step,
        forced_at, reuse_by, smooth_interval,
    };
    use std::mem;

    const INTERVAL: Duration = Duration::from_micros(14_080);
    const FRAMES: usize = 400;

    fn us(number: u64) -> Duration {
        Duration::from_micros(number)
    }

    struct Noise(u64);

    impl Noise {
        fn below(&mut self, bound: u64) -> Duration {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            us(self.0 % bound.max(1))
        }
    }

    struct Replay {
        t0: Instant,
        presents: Vec<Instant>,
        made: Vec<Instant>,
    }

    fn replay() -> Replay {
        let t0 = Instant::now();
        let mut noise = Noise(0x9e37_79b9_7f4a_7c15);
        let mut presents = Vec::with_capacity(FRAMES);
        let mut created: Vec<Instant> = Vec::with_capacity(FRAMES);
        for index in 0..FRAMES {
            let present = t0 + INTERVAL * index as u32 + noise.below(300);
            let eval = if index == 10 {
                us(22_000)
            } else {
                us(13_800) + noise.below(700) + noise.below(200)
            };
            let finished = created.last().map_or(present + eval, |&previous| {
                (present + eval).max(previous + us(500))
            });
            presents.push(present);
            created.push(finished);
        }
        Replay {
            t0,
            presents,
            made: created,
        }
    }

    struct Flips {
        noise: Noise,
        copy: Duration,
        free: Instant,
        at: Vec<Instant>,
    }

    impl Flips {
        fn new(instant: Instant, post_warp: bool) -> Self {
            Flips {
                noise: Noise(0x2545_f491_4f6c_dd1d),
                copy: us(if post_warp { 850 } else { 450 }),
                free: instant,
                at: Vec::new(),
            }
        }

        fn copy_after(&mut self, instant: Instant) {
            let location = instant + self.noise.below(200);
            let finished = location.max(self.free) + self.copy + self.noise.below(450);
            self.free = finished;
            self.at.push(finished);
        }
    }

    struct Batch {
        made: Instant,
        seen: Option<Instant>,
        last: u32,
        step: Duration,
        by: Instant,
    }

    struct Paced {
        flips: Flips,
        clock: Instant,
        cadence: Cadence,
        batches: Vec<Batch>,
        waiting: VecDeque<(usize, Shown)>,
        dropped_generated: u64,
        kept_shown: u64,
        forced: u64,
    }

    impl Paced {
        fn seen(&self, created: Instant, instant: Instant) -> Instant {
            let ticks = created
                .saturating_duration_since(instant)
                .as_nanos()
                .div_ceil(MADE_POLL.as_nanos());
            (instant + MADE_POLL * ticks as u32).max(self.clock)
        }

        fn pace_until(&mut self, until: Instant, instant: Instant) {
            while let Some(&(index, displayed)) = self.waiting.front() {
                let visited = match self.batches[index].seen {
                    Some(visited) => visited,
                    None => {
                        let visited = self.seen(self.batches[index].made, instant);
                        if visited >= until {
                            return;
                        }
                        *self.batches[index].seen.insert(visited)
                    }
                };
                let batch = &self.batches[index];
                let due = cadence_due(
                    self.cadence,
                    visited,
                    displayed.nth(batch.last),
                    batch.last,
                    batch.step,
                    batch.by,
                );
                let location = due.max(self.clock);
                if location >= until {
                    return;
                }
                self.clock = location;
                self.waiting.pop_front();
                self.show(displayed, location);
                self.cadence = Cadence {
                    due: Some(due),
                    shown: Some(location),
                };
            }
        }

        fn show(&mut self, displayed: Shown, instant: Instant) {
            self.flips.copy_after(instant);
            self.kept_shown += u64::from(displayed == Shown::Kept);
        }

        fn release(&mut self, index: usize, current_time: Instant) {
            let waiting = mem::take(&mut self.waiting);
            let (released, retained): (VecDeque<_>, VecDeque<_>) =
                waiting.into_iter().partition(|&(item, _)| item == index);
            self.waiting = retained;
            for (_, displayed) in released {
                if displayed == Shown::Kept {
                    self.forced += 1;
                    let location = forced_at(self.cadence, current_time);
                    self.show(displayed, location);
                    self.cadence = Cadence {
                        due: Some(location),
                        shown: Some(location),
                    };
                } else {
                    self.dropped_generated += 1;
                }
            }
        }
    }

    struct Outcome {
        flips: Vec<Instant>,
        dropped_generated: u64,
        dropped_kept: u64,
        forced: u64,
    }

    fn paced(replay: &Replay, each: u32, post_warp: bool) -> Outcome {
        let mut this_paced = Paced {
            flips: Flips::new(replay.t0, post_warp),
            clock: replay.t0,
            cadence: Cadence::default(),
            batches: Vec::with_capacity(FRAMES),
            waiting: VecDeque::new(),
            dropped_generated: 0,
            kept_shown: 0,
            forced: 0,
        };
        let mut interval = INTERVAL;
        let mut latest: Option<Instant> = None;
        for (this_index, (&current_time, &created)) in
            replay.presents.iter().zip(&replay.made).enumerate()
        {
            this_paced.pace_until(current_time, replay.t0);
            this_paced.clock = current_time;
            if let Some(latest) = latest.replace(current_time) {
                interval = smooth_interval(interval, current_time - latest);
            }
            if post_warp {
                while let Some(&(index, _)) = this_paced.waiting.front() {
                    this_paced.release(index, current_time);
                }
            } else if this_index >= SLOTS {
                this_paced.release(this_index - SLOTS, current_time);
            }
            let step = interval / (each + 1);
            this_paced.batches.push(Batch {
                made: created,
                seen: None,
                last: each,
                step,
                by: reuse_by(current_time, interval, step),
            });
            this_paced
                .waiting
                .extend((0..each as usize).map(|item| (this_index, Shown::Generated(item))));
            this_paced.waiting.push_back((this_index, Shown::Kept));
        }
        let pending_kept = this_paced
            .waiting
            .iter()
            .filter(|(_, displayed)| *displayed == Shown::Kept)
            .count() as u64;
        let mut flips = this_paced.flips.at;
        flips.sort();
        Outcome {
            flips,
            dropped_generated: this_paced.dropped_generated,
            dropped_kept: FRAMES as u64 - this_paced.kept_shown - pending_kept,
            forced: this_paced.forced,
        }
    }

    fn from_title_present(replay: &Replay, each: u32, post_warp: bool) -> Outcome {
        let mut flips = Flips::new(replay.t0, post_warp);
        let mut interval = INTERVAL;
        let mut latest: Option<Instant> = None;
        for (&current_time, &created) in replay.presents.iter().zip(&replay.made) {
            if let Some(latest) = latest.replace(current_time) {
                interval = smooth_interval(interval, current_time - latest);
            }
            let step = interval / (each + 1);
            for nth in 0..=each {
                flips.copy_after((current_time + step * nth).max(created));
            }
        }
        let mut flips = flips.at;
        flips.sort();
        Outcome {
            flips,
            dropped_generated: 0,
            dropped_kept: 0,
            forced: 0,
        }
    }

    #[derive(Debug)]
    struct Metrics {
        m_eff: f64,
        alternation: f64,
        bursts: usize,
        tail: f64,
    }

    fn metrics(replay: &Replay, flips: &[Instant]) -> Metrics {
        let (begin, finish) = (replay.presents[4], replay.presents[FRAMES - 3]);
        let displayed: Vec<Instant> = flips
            .iter()
            .copied()
            .filter(|flip| *flip >= begin && *flip < finish)
            .collect();
        let gaps: Vec<f64> = displayed
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).as_secs_f64() * 1e3)
            .collect();
        let mut alternations: Vec<f64> = gaps
            .windows(2)
            .map(|pair| (pair[0] - pair[1]).abs() / (pair[0] + pair[1]))
            .collect();
        alternations.sort_by(f64::total_cmp);
        let mut sorted = gaps.clone();
        sorted.sort_by(f64::total_cmp);
        let p50 = sorted[sorted.len() / 2];
        let p99 = sorted[(sorted.len() * 99 / 100).min(sorted.len() - 1)];
        Metrics {
            m_eff: displayed.len() as f64 / (FRAMES - 3 - 4) as f64,
            alternation: alternations[alternations.len() / 2],
            bursts: gaps.iter().filter(|gap| **gap < 1.0).count(),
            tail: p99 / p50,
        }
    }

    fn meets_the_bar(each: u32, metrics: &Metrics) -> bool {
        let floor = [1.98, 2.95, 3.90][each as usize - 1];
        metrics.m_eff >= floor
            && metrics.bursts == 0
            && (each != 1 || metrics.alternation <= 0.05)
            && metrics.tail <= 1.25
    }

    #[test]
    fn full_gpu_load_with_a_hitch_paces_every_multiplier_evenly() {
        let replay_result = replay();
        for each in [1u32, 2, 3] {
            let output = paced(&replay_result, each, false);
            let metrics_result = metrics(&replay_result, &output.flips);
            println!(
                "{}x: {metrics_result:?} dropped_generated={} dropped_kept={} forced={}",
                each + 1,
                output.dropped_generated,
                output.dropped_kept,
                output.forced
            );
            assert!(
                meets_the_bar(each, &metrics_result),
                "{}x: {metrics_result:?}",
                each + 1
            );
            assert_eq!(output.dropped_kept, 0, "{}x", each + 1);
            assert!(
                output.forced <= 2,
                "{}x: forced={}",
                each + 1,
                output.forced
            );
        }
    }

    #[test]
    fn warped_batches_let_go_at_the_next_present_still_show_every_real_frame() {
        let replay_result = replay();
        for each in [1u32, 2, 3] {
            let output = paced(&replay_result, each, true);
            let metrics_result = metrics(&replay_result, &output.flips);
            println!(
                "{}x post_warp: {metrics_result:?} dropped_generated={} dropped_kept={} forced={}",
                each + 1,
                output.dropped_generated,
                output.dropped_kept,
                output.forced
            );
            assert_eq!(output.dropped_kept, 0, "{}x post_warp", each + 1);
            assert!(
                metrics_result.m_eff >= 1.0,
                "{}x post_warp: {metrics_result:?}",
                each + 1
            );
        }
    }

    #[test]
    fn copies_scheduled_from_the_title_present_fail_the_same_bar() {
        let replay_result = replay();
        for post_warp in [false, true] {
            for each in [1u32, 2, 3] {
                let metrics_result = metrics(
                    &replay_result,
                    &from_title_present(&replay_result, each, post_warp).flips,
                );
                println!(
                    "{}x post_warp={post_warp} from the title present: {metrics_result:?}",
                    each + 1
                );
                assert!(
                    !meets_the_bar(each, &metrics_result),
                    "{}x post_warp={post_warp}: {metrics_result:?}",
                    each + 1
                );
            }
        }
    }

    #[test]
    fn a_picture_is_never_due_before_it_is_made() {
        let created = Instant::now() + us(20_000);
        let step = us(7_000);
        assert_eq!(
            cadence_due(Cadence::default(), created, 0, 1, step, created + step * 4),
            created
        );
        let behind = Cadence {
            due: Some(created - step * 2),
            shown: Some(created - step * 2),
        };
        assert_eq!(
            cadence_due(behind, created, 1, 1, step, created + step * 4),
            created
        );
    }

    #[test]
    fn consecutive_flips_keep_three_quarters_of_a_step_apart() {
        let created = Instant::now() + us(20_000);
        let step = us(8_000);
        let late = Cadence {
            due: Some(created - step),
            shown: Some(created + step / 2),
        };
        assert_eq!(
            cadence_due(late, created, 0, 1, step, created + step * 4),
            created + step / 2 + step * 3 / 4
        );
    }

    #[test]
    fn a_lagging_cadence_recentres_by_an_eighth_of_a_step() {
        let created = Instant::now() + us(20_000);
        let step = us(8_000);
        let ahead = Cadence {
            due: Some(created + step),
            shown: Some(created + step),
        };
        assert_eq!(
            cadence_due(ahead, created, 0, 1, step, created + step * 8),
            created + step * 15 / 8
        );
        let on_time = Cadence {
            due: Some(created),
            shown: Some(created),
        };
        assert_eq!(
            cadence_due(on_time, created, 1, 1, step, created + step * 8),
            created + step
        );
    }

    #[test]
    fn the_reuse_deadline_compresses_the_remaining_pictures() {
        let created = Instant::now() + us(20_000);
        let step = us(8_000);
        let floor = step * 3 / 4;
        let on_time = Cadence {
            due: Some(created),
            shown: Some(created - step),
        };
        let by = created + step / 2 + floor;
        assert_eq!(
            cadence_due(on_time, created, 1, 2, step, by),
            created + step / 2
        );
        assert_eq!(
            cadence_due(on_time, created, 1, 2, step, created + step * 8),
            created + step
        );
    }

    #[test]
    fn a_forced_picture_waits_out_a_short_gap_only() {
        let current_time = Instant::now() + us(20_000);
        assert_eq!(forced_at(Cadence::default(), current_time), current_time);
        assert_eq!(
            forced_at(
                Cadence {
                    due: None,
                    shown: Some(current_time - us(500))
                },
                current_time
            ),
            current_time + us(1_000)
        );
        assert_eq!(
            forced_at(
                Cadence {
                    due: None,
                    shown: Some(current_time - us(5_000))
                },
                current_time
            ),
            current_time
        );
    }

    #[test]
    fn a_slot_is_reused_a_quarter_step_before_two_intervals_pass() {
        let current_time = Instant::now();
        assert_eq!(
            reuse_by(current_time, us(14_000), us(7_000)),
            current_time + us(28_000) - us(1_750)
        );
    }

    #[test]
    fn clamp_step_bounds_low_fps_and_spikes() {
        assert_eq!(
            clamp_step(Duration::from_millis(1)),
            Duration::from_millis(4)
        );
        assert_eq!(
            clamp_step(Duration::from_micros(33_333)),
            Duration::from_micros(33_333)
        );
        assert_eq!(
            clamp_step(Duration::from_micros(66_667)),
            Duration::from_micros(66_667)
        );
        assert_eq!(
            clamp_step(Duration::from_millis(120)),
            Duration::from_millis(120)
        );
        assert_eq!(
            clamp_step(Duration::from_millis(250)),
            Duration::from_millis(160)
        );
    }
}

#[cfg(test)]
#[test]
fn ema_75_25_damps_single_frame_spike_and_settles_quickly() {
    let steady = Duration::from_micros(33_300);
    let spike = Duration::from_millis(90);
    let after_spike = smooth_interval(steady, spike);
    // (33.3 * 3 + 90) / 4 = 47.475 ms (vs 61.65 ms under 50/50 EMA)
    assert!(
        after_spike >= Duration::from_micros(47_400)
            && after_spike <= Duration::from_micros(47_600),
        "expected ~47.475 ms, got {after_spike:?}"
    );
    let mut current = after_spike;
    for _ in 0..8 {
        current = smooth_interval(current, steady);
    }
    let delta = current.abs_diff(steady);
    assert!(
        delta < Duration::from_millis(2),
        "75/25 EMA must decay smoothly back toward steady interval (got {current:?})"
    );
}

#[cfg(test)]
#[test]
fn fg_spin_us_parses_default_and_clamps_range() {
    assert_eq!(parse_fg_spin_us(None), 750);
    assert_eq!(parse_fg_spin_us(Some("")), 750);
    assert_eq!(parse_fg_spin_us(Some("bad")), 750);
    assert_eq!(parse_fg_spin_us(Some("0")), 0);
    assert_eq!(parse_fg_spin_us(Some("1200")), 1200);
    assert_eq!(parse_fg_spin_us(Some("3000")), 3000);
    assert_eq!(parse_fg_spin_us(Some("9999")), 3000);
}

/// Streamline `mvecScale` from FidelityFX pixel-space motion-vector scale and
/// motion-vector dimensions: matches `skodar.rs` by returning `1.0` (rather than
/// `1.0 / vectors_size[i]`) when `vectors_scale[i] == 0.0`.
fn streamline_mvec_scale(vectors_scale: [f32; 2], vectors_size: [u32; 2]) -> [f32; 2] {
    [0, 1].map(|item| {
        if vectors_scale[item] == 0.0 {
            1.0
        } else {
            vectors_scale[item] / vectors_size[item].max(1) as f32
        }
    })
}

#[cfg(test)]
#[test]
fn streamline_mvec_scale_returns_one_when_vectors_scale_is_zero() {
    assert_eq!(streamline_mvec_scale([0.0, 0.0], [2560, 1440]), [1.0, 1.0]);
    assert_eq!(
        streamline_mvec_scale([0.0, -720.0], [1920, 1080]),
        [1.0, -720.0 / 1080.0]
    );
    assert_eq!(
        streamline_mvec_scale([1920.0, 1080.0], [1920, 1080]),
        [1.0, 1.0]
    );
    assert_eq!(streamline_mvec_scale([0.0, 0.0], [0, 0]), [1.0, 1.0]);
}

#[cfg(test)]
#[test]
fn streamline_clears_earlier_view_on_rejection_and_drop() {
    let resource_view = View::projection_only([0.1, 100.0], 1.0, [1920, 1080], false).unwrap();
    let earlier = Mutex::new(Some((resource_view, true)));
    let submitted = Mutex::new(Some(Some(())));

    // Valid capture, rejected token or tags: the candidate never commits.
    let (input, previous) = take_streamline_frame(&submitted, &earlier);
    assert!(input.is_some() && previous.is_some());
    assert!(earlier.lock().unwrap().is_none());

    // Next frame carries an explicit missed-upscale marker.
    *submitted.lock().unwrap() = Some(None);
    let (input, previous) = take_streamline_frame(&submitted, &earlier);
    assert!(input.is_none() && previous.is_none());

    *submitted.lock().unwrap() = Some(Some(()));
    let (input, previous) = take_streamline_frame(&submitted, &earlier);
    assert!(input.is_some());
    assert!(eligible_streamline_earlier(previous, true, false).is_none());
}

#[cfg(test)]
#[test]
fn fg_reprojection_is_exact_identity_on_reset_and_reciprocal_in_steady_history() {
    let previous = View::projection_only([0.1, 100.0], 1.0, [1920, 1080], false).unwrap();
    let current = View::projection_only([0.2, 200.0], 1.1, [1920, 1080], false).unwrap();
    for (base_reset, force_reset, recreated) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        assert_eq!(
            fg_reprojection(
                &current,
                Some(&previous),
                base_reset || force_reset || recreated
            ),
            [FG_IDENTITY; 2],
        );
    }
    let [forward, reverse] = fg_reprojection(&current, Some(&previous), false);
    assert_eq!(forward, single(&current.clip_to_clip_of(&previous)));
    assert_eq!(reverse, single(&previous.clip_to_clip_of(&current)));
    assert_ne!(forward, reverse);
    assert_ne!(forward, FG_IDENTITY);
}

#[cfg(test)]
#[test]
fn streamline_resets_once_on_camera_kind_change_during_continuous_projection_fallback() {
    let resource_view = View::projection_only([0.1, 100.0], 1.0, [1920, 1080], false).unwrap();
    assert!(eligible_streamline_earlier(Some((resource_view, true)), false, false).is_none());
    assert!(eligible_streamline_earlier(Some((resource_view, false)), false, false).is_some());
    assert_eq!(
        fg_reprojection(&resource_view, None, false),
        [FG_IDENTITY; 2]
    );
    assert!(eligible_streamline_earlier(Some((resource_view, false)), true, false).is_none());
    assert!(eligible_streamline_earlier(Some((resource_view, true)), true, false).is_some());
    assert!(eligible_streamline_earlier(Some((resource_view, true)), true, true).is_none());
}

#[cfg(test)]
#[test]
fn a_frame_long_after_the_last_and_three_usual_intervals_starts_history_anew() {
    let (latest, usual) = (AtomicU64::new(0), AtomicU64::new(0));
    assert_eq!(history_gap(&latest, &usual, 0), None);
    let mut current_time = 0;
    for _ in 0..32 {
        current_time += 40_000;
        assert_eq!(history_gap(&latest, &usual, current_time), None);
    }
    assert!(
        (39_000..=41_000).contains(&usual.load(Relaxed)),
        "{}",
        usual.load(Relaxed)
    );
    current_time += 119_000;
    assert_eq!(history_gap(&latest, &usual, current_time), None);
    let earlier = usual.load(Relaxed);
    current_time += 200_000;
    assert_eq!(history_gap(&latest, &usual, current_time), Some(200_000));
    assert_eq!(usual.load(Relaxed), earlier);
    current_time += 40_000;
    assert_eq!(history_gap(&latest, &usual, current_time), None);
    let (latest, usual) = (AtomicU64::new(0), AtomicU64::new(0));
    let mut current_time = 1;
    for _ in 0..64 {
        current_time += 8_000;
        history_gap(&latest, &usual, current_time);
    }
    current_time += 90_000;
    assert_eq!(history_gap(&latest, &usual, current_time), None);
    current_time += 101_000;
    assert_eq!(history_gap(&latest, &usual, current_time), Some(101_000));
}

#[cfg(test)]
#[test]
fn streamline_history_survives_steady_frames_and_restarts_once_on_a_hitch_or_camera_change() {
    let view_a = View::projection_only([0.1, 100.0], 1.0, [1920, 1080], false).unwrap();
    let view_b = View::projection_only([0.1, 200.0], 1.1, [1920, 1080], false).unwrap();
    let (latest, usual) = (AtomicU64::new(1), AtomicU64::new(16_000));
    let mut slot: Option<(View, bool)> = None;
    let step =
        |slot: &mut Option<(View, bool)>, resource_view: View, camera: bool, current_time: u64| {
            let gap = history_gap(&latest, &usual, current_time).is_some();
            let earlier = eligible_streamline_earlier(slot.take(), camera, gap);
            *slot = Some((resource_view, camera)); // This fixture accepts every frame.
            earlier
        };
    assert!(step(&mut slot, view_a, false, 16_001).is_none());
    assert!(step(&mut slot, view_b, false, 32_001).is_some_and(|value| value.fov == view_a.fov));
    assert!(step(&mut slot, view_a, false, 48_001).is_some_and(|value| value.fov == view_b.fov));
    assert!(step(&mut slot, view_b, false, 248_001).is_none());
    assert!(step(&mut slot, view_a, false, 264_001).is_some_and(|value| value.fov == view_b.fov));
    assert!(step(&mut slot, view_b, true, 280_001).is_none());
    assert!(step(&mut slot, view_a, true, 296_001).is_some_and(|value| value.fov == view_b.fov));
    assert!(step(&mut slot, view_b, false, 312_001).is_none());
    assert!(step(&mut slot, view_a, false, 328_001).is_some_and(|value| value.fov == view_b.fov));
}

#[cfg(test)]
mod xefg_keep_tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_STATE_COMMON,
        D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12CreateDevice, ID3D12Device,
    };

    fn buffer(device: &ID3D12Device) -> ID3D12Resource {
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 256,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut created: Option<ID3D12Resource> = None;
        unsafe {
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_NONE,
                &descriptor,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut created,
            )
        }
        .expect("a buffer");
        created.expect("a buffer")
    }

    fn submitted(copies: Arc<InputCopies>) -> Inputs {
        Inputs {
            copies,
            render: [1, 1],
            vectors_size: [1, 1],
            vectors_scale: [1.0, 1.0],
            jitter: [0.0, 0.0],
            reset: false,
            planes: [0.1, 1000.0],
            fov: 60.0,
            depth_inverted: false,
            vectors_jittered: false,
            vectors_at_output: false,
            camera: None,
            synced_view: None,
            late_input: None,
        }
    }

    #[test]
    fn xess_inputs_keep_their_pooled_copies_until_released() {
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.expect("a device");
        let device = device.expect("a device");
        let copies = Arc::new(InputCopies {
            depth: buffer(&device),
            vectors: buffer(&device),
            made_for: [(256, 1, 0); 2],
        });
        let XefgInputs {
            depth,
            vectors,
            keep,
            ..
        } = xefg_inputs(submitted(copies.clone()));
        drop((depth, vectors));
        assert!(
            Arc::strong_count(&copies) > 1,
            "a copy the present still reads must not look free to the pool"
        );
        assert!(
            keep.downcast_ref::<InputCopies>()
                .is_some_and(|retained| std::ptr::eq(retained, Arc::as_ptr(&copies)))
        );
        drop(keep);
        assert_eq!(Arc::strong_count(&copies), 1);
    }

    #[test]
    fn parse_fg_camera_mode_defaults_to_projection_and_supports_gpu_and_cpu() {
        for off in [
            None,
            Some(""),
            Some("   "),
            Some("projection"),
            Some("PROJECTION"),
            Some("static"),
            Some("identity"),
            Some("0"),
            Some("off"),
            Some("false"),
            Some("unknown"),
        ] {
            assert_eq!(
                parse_fg_camera_mode(off),
                FgCameraMode::Projection,
                "{off:?}"
            );
        }
        for enabled in [
            Some("real"),
            Some("REAL"),
            Some(" camera "),
            Some("1"),
            Some("on"),
            Some("true"),
            Some(" True "),
        ] {
            assert_eq!(
                parse_fg_camera_mode(enabled),
                FgCameraMode::Real,
                "{enabled:?}"
            );
        }
        for gpu in ["synced", " GPU "] {
            assert_eq!(parse_fg_camera_mode(Some(gpu)), FgCameraMode::Synced);
        }
    }

    #[test]
    fn streamline_constants_projection_only_uses_identity_reprojection_and_origin_pose() {
        use crate::slfg::abi;

        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.expect("a device");
        let device = device.expect("a device");

        let resource_view = View::projection_only([0.15, 5000.0], 1.0, [2560, 1440], true)
            .expect("projection_only view");
        let earlier =
            View::projection_only([0.15, 2500.0], 1.1, [2560, 1440], true).expect("earlier view");
        let frame = ForStreamline {
            depth: buffer(&device),
            vectors: buffer(&device),
            depth_format: 0,
            vectors_format: 0,
            render: [2560, 1440],
            vectors_size: [2560, 1440],
            camera: false,
            history: StreamlineHistory {
                view: resource_view,
                camera: false,
                epoch: 0,
            },
            earlier: Some(earlier),
            jitter: [0.25, -0.5],
            vectors_scale: [2560.0, 1440.0],
            reset: false,
            depth_inverted: true,
            vectors_jittered: false,
            keep: Box::new(()),
        };

        let constants_result = frame.constants(false);
        let identity = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        assert_eq!(constants_result.clip_to_prev_clip, identity);
        assert_eq!(constants_result.prev_clip_to_clip, identity);
        assert_eq!(constants_result.camera_pos, [0.0, 0.0, 0.0]);
        assert_eq!(constants_result.camera_right, [1.0, 0.0, 0.0]);
        assert_eq!(constants_result.camera_up, [0.0, 1.0, 0.0]);
        assert_eq!(constants_result.camera_fwd, [0.0, 0.0, 1.0]);
        assert_ne!(constants_result.camera_view_to_clip, identity);
        assert_ne!(constants_result.clip_to_camera_view, identity);
        assert_eq!(
            constants_result.camera_view_to_clip,
            single(&resource_view.to_clip)
        );
        assert_eq!(
            constants_result.clip_to_camera_view,
            single(&resource_view.from_clip)
        );
        assert!((constants_result.camera_near - 0.15).abs() < 1e-6);
        assert!((constants_result.camera_far - 5000.0).abs() < 1e-3);
        assert!((constants_result.camera_fov - 1.0).abs() < 1e-6);
        assert!((constants_result.camera_aspect_ratio - (2560.0 / 1440.0)).abs() < 1e-5);
        assert_eq!(constants_result.camera_motion_included, abi::TRUE);

        let mut real = frame;
        real.camera = true;
        assert_ne!(real.constants(false).clip_to_prev_clip, FG_IDENTITY);
        let forced = real.constants(true);
        assert_eq!(forced.reset, abi::TRUE);
        assert_eq!(
            [forced.clip_to_prev_clip, forced.prev_clip_to_clip],
            [FG_IDENTITY; 2]
        );
        real.reset = true;
        let base = real.constants(false);
        assert_eq!(base.reset, abi::TRUE);
        assert_eq!(
            [base.clip_to_prev_clip, base.prev_clip_to_clip],
            [FG_IDENTITY; 2]
        );
    }

    #[test]
    fn select_present_views_keeps_real_camera_for_frame_warp_when_fg_is_projection_only() {
        let proj = View::projection_only([0.15, 5000.0], 1.0, [2560, 1440], true)
            .expect("projection_only view");
        let camera = Camera {
            matrix: [
                [0.0, 0.0, -1.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [1.0, 0.0, 0.0, 0.0],
                [12.5, 3.25, -44.0, 1.0],
            ],
            fov_degrees: 1.0f32.to_degrees(),
            aspect: 2560.0 / 1440.0,
            near: 0.15,
            far: 5000.0,
        };
        let real = View::of_parts(&camera, [0.15, 5000.0], 1.0, true).expect("real camera view");

        // Default mode (use_camera == false): FG gets projection-only while Frame Warp keeps real title camera.
        let split = select_present_views(Some(real), None, || Some(proj), FgCameraMode::Projection)
            .expect("split views");
        assert!(!split.has_real_camera);
        assert_eq!(
            split.fg_view.axes(),
            [
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 0.0]
            ]
        );
        assert_eq!(split.warp_view.axes(), real.axes());
        assert_eq!(split.warp_view.axes()[3], [12.5, 3.25, -44.0]);

        // Opt-in mode (use_camera == true): both FG and Frame Warp get real title camera.
        let opted_in = select_present_views(
            Some(real),
            None,
            || unreachable!("projection fallback unused"),
            FgCameraMode::Real,
        )
        .expect("opt-in views");
        assert!(opted_in.has_real_camera);
        assert_eq!(opted_in.fg_view.axes(), real.axes());
        assert_eq!(opted_in.warp_view.axes(), real.axes());

        // Missing title camera: both fall back to projection-only.
        let fallback = select_present_views(None, None, || Some(proj), FgCameraMode::Projection)
            .expect("fallback views");
        assert!(!fallback.has_real_camera);
        assert_eq!(fallback.fg_view.axes(), proj.axes());
        assert_eq!(fallback.warp_view.axes(), proj.axes());
    }
}

fn quarantine_unfenced<T: any::Any + Send>(
    outcome: RunOutcome,
    retained: Option<T>,
    quarantined: &mut Vec<Box<dyn any::Any + Send>>,
) {
    if outcome == RunOutcome::SignalFailed
        && let Some(retained) = retained
    {
        quarantined.push(Box::new(retained));
    }
}

#[cfg(test)]
mod unfenced_readback_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    struct Slot(Arc<AtomicBool>);

    impl Drop for Slot {
        fn drop(&mut self) {
            self.0.store(false, SeqCst);
        }
    }

    #[test]
    fn a_readback_behind_a_failed_signal_stays_quarantined_with_its_slot_busy() {
        let busy = Arc::new(AtomicBool::new(true));
        let mut quarantined: Vec<Box<dyn std::any::Any + Send>> = Vec::new();
        quarantine_unfenced(
            RunOutcome::SignalFailed,
            Some(Slot(busy.clone())),
            &mut quarantined,
        );
        assert_eq!(quarantined.len(), 1);
        assert!(busy.load(SeqCst));
        quarantined.clear();
        assert!(!busy.load(SeqCst));

        let unsent = Arc::new(AtomicBool::new(true));
        quarantine_unfenced(
            RunOutcome::NotSubmitted,
            Some(Slot(unsent.clone())),
            &mut quarantined,
        );
        assert!(quarantined.is_empty());
        assert!(
            !unsent.load(SeqCst),
            "a list that never ran frees its slot at once"
        );
    }
}

#[cfg(test)]
mod resize_drain_tests {
    use super::*;
    use crate::present_queue::DrainOutcome;
    use std::sync::atomic::AtomicUsize;

    struct Fake {
        id: u32,
        parked: Vec<Fake>,
        dropped: Arc<AtomicUsize>,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Relaxed);
        }
    }

    fn fake(identifier: u32, discarded: &Arc<AtomicUsize>) -> Fake {
        Fake {
            id: identifier,
            parked: Vec::new(),
            dropped: discarded.clone(),
        }
    }

    fn park(newer: &mut Fake, older: Fake) {
        newer.parked.push(older);
    }

    #[test]
    fn the_drain_runs_with_the_slot_unlocked() {
        let discarded = Arc::new(AtomicUsize::new(0));
        let slot = Mutex::new(Some(fake(1, &discarded)));
        let outcome = drain_outside_lock(
            &slot,
            |p| {
                let free = slot
                    .try_lock()
                    .expect("the slot is not held while draining");
                assert!(free.is_none());
                assert_eq!(p.id, 1);
                DrainOutcome::Drained
            },
            false,
            park,
        );
        assert_eq!(outcome, Some(DrainOutcome::Drained));
        assert_eq!(held(&slot).as_ref().map(|item| item.id), Some(1));
        assert_eq!(discarded.load(Relaxed), 0);
    }

    #[test]
    fn a_drained_presenter_is_released_outside_the_lock_when_replacing() {
        let discarded = Arc::new(AtomicUsize::new(0));
        let slot = Mutex::new(Some(fake(1, &discarded)));
        assert_eq!(
            drain_outside_lock(&slot, |_| DrainOutcome::Drained, true, park),
            Some(DrainOutcome::Drained)
        );
        assert!(held(&slot).is_none());
        assert_eq!(discarded.load(Relaxed), 1);
    }

    #[test]
    fn an_undrained_presenter_is_never_released() {
        let discarded = Arc::new(AtomicUsize::new(0));
        let slot = Mutex::new(Some(fake(1, &discarded)));
        for timed_out in [DrainOutcome::TimedOut, DrainOutcome::DeviceRemoved] {
            assert_eq!(
                drain_outside_lock(&slot, |_| timed_out, true, park),
                Some(timed_out)
            );
            assert_eq!(held(&slot).as_ref().map(|item| item.id), Some(1));
        }
        assert_eq!(discarded.load(Relaxed), 0);
    }

    #[test]
    fn a_presenter_made_meanwhile_keeps_the_slot_and_parks_an_undrained_one() {
        let discarded = Arc::new(AtomicUsize::new(0));
        let slot = Mutex::new(Some(fake(1, &discarded)));
        let outcome = drain_outside_lock(
            &slot,
            |_| {
                *held(&slot) = Some(fake(2, &discarded));
                DrainOutcome::TimedOut
            },
            false,
            park,
        );
        assert_eq!(outcome, Some(DrainOutcome::TimedOut));
        let lock_guard = held(&slot);
        let newer = lock_guard.as_ref().unwrap();
        assert_eq!(
            (newer.id, newer.parked.len(), newer.parked[0].id),
            (2, 1, 1)
        );
        assert_eq!(discarded.load(Relaxed), 0);
        drop(lock_guard);

        let slot = Mutex::new(Some(fake(3, &discarded)));
        drain_outside_lock(
            &slot,
            |_| {
                *held(&slot) = Some(fake(4, &discarded));
                DrainOutcome::Drained
            },
            false,
            park,
        );
        assert_eq!(
            held(&slot)
                .as_ref()
                .map(|item| (item.id, item.parked.len())),
            Some((4, 0))
        );
        assert_eq!(discarded.load(Relaxed), 1, "a drained one is simply let go");
    }

    #[test]
    fn an_empty_slot_drains_nothing() {
        let slot: Mutex<Option<Fake>> = Mutex::new(None);
        assert_eq!(
            drain_outside_lock(&slot, |_| panic!("nothing to drain"), true, park),
            None
        );
    }

    #[test]
    fn native_pacer_forces_sync_interval_zero_while_preserving_present_flags() {
        use windows::Win32::Graphics::Dxgi::{DXGI_PRESENT, DXGI_PRESENT_ALLOW_TEARING};
        assert_eq!(
            super::paced_present_sync_and_flags((1, DXGI_PRESENT(0))),
            (0, DXGI_PRESENT(0)),
            "paced sub-frames must force sync_interval = 0 even when VELO_VSYNC=1"
        );
        assert_eq!(
            super::paced_present_sync_and_flags((2, DXGI_PRESENT_ALLOW_TEARING)),
            (0, DXGI_PRESENT_ALLOW_TEARING),
        );
    }

    #[test]
    fn frame_warp_show_slot_retires_on_the_queue_that_ran_the_show() {
        use crate::framewarp::Due;
        let present = super::show_due(true, 40, 9);
        assert_eq!(
            present,
            Due {
                graphics: 0,
                shown: 10
            }
        );
        assert!(!present.reached_by(Due {
            graphics: 41,
            shown: 9
        }));
        assert!(present.reached_by(Due {
            graphics: 0,
            shown: 10
        }));
        let fallback = super::show_due(false, 40, 9);
        assert_eq!(
            fallback,
            Due {
                graphics: 41,
                shown: 0
            }
        );
        assert!(!fallback.reached_by(Due {
            graphics: 40,
            shown: 10
        }));
        assert!(fallback.reached_by(Due {
            graphics: 41,
            shown: 9
        }));
        let switched = Due {
            graphics: 41,
            shown: 9,
        };
        assert!(!present.reached_by(switched));
    }

    #[test]
    fn native_map_screen_pauses_generated_each_after_grace_and_resumes_without_thrash() {
        let grace = 2;
        let configured = 3; // 4x MFG
        let (mut paused, mut streak) = (false, 0u32);

        // Transient 1-2 frame drop holds configured count (no cap thrash).
        let (p1, s1, pub1) = super::step_native_map_pause(paused, configured, false, streak, grace);
        assert_eq!((p1, s1, pub1), (false, 1, 3));
        (paused, streak) = (p1, s1);

        let (p2, s2, pub2) = super::step_native_map_pause(paused, configured, false, streak, grace);
        assert_eq!((p2, s2, pub2), (false, 2, 3));
        (paused, streak) = (p2, s2);

        // Frame 3 on Map / Pause screen pauses published generated_each -> 0 so Reflex
        // does not cap 1x Map Screen at refresh / 4 (5-7 FPS)!
        let (p3, s3, pub3) = super::step_native_map_pause(paused, configured, false, streak, grace);
        assert_eq!((p3, s3, pub3), (true, 3, 0));
        (paused, streak) = (p3, s3);

        // Subsequent Map frames stay stably paused with zero toggle thrash.
        let (p4, s4, pub4) = super::step_native_map_pause(paused, configured, false, streak, grace);
        assert_eq!((p4, s4, pub4), (true, 4, 0));
        (paused, streak) = (p4, s4);

        // First returning 3D upscaler frame resumes configured 4x immediately.
        let (p5, s5, pub5) = super::step_native_map_pause(paused, configured, true, streak, grace);
        assert_eq!((p5, s5, pub5), (false, 0, 3));
    }

    #[test]
    fn backing_render_extent_stabilizes_ngx_feature_key_across_drs_subrects() {
        let backing_1440p = (2560u64, 1440u32, 41i32);
        assert_eq!(
            super::backing_render_extent([2560, 1440], backing_1440p),
            [2560, 1440]
        );
        assert_eq!(
            super::backing_render_extent([2176, 1224], backing_1440p),
            [2560, 1440]
        );
        assert_eq!(
            super::backing_render_extent([1707, 960], backing_1440p),
            [2560, 1440]
        );
    }

    fn run_frames_in_flight(
        limit: usize,
        in_flight: usize,
        frames: usize,
    ) -> (usize, usize, usize) {
        use std::collections::VecDeque;
        use std::sync::Arc;

        let mut pool: VecDeque<Arc<u32>> = VecDeque::new();
        let mut retained: VecDeque<Arc<u32>> = VecDeque::new();
        let (mut rejected, mut overwritten, mut created) = (0, 0, 0);
        for _ in 0..frames {
            while retained.len() >= in_flight {
                retained.pop_front();
            }
            let copies = match super::take_pooled(&mut pool, limit, |&lookup_key| lookup_key == 7) {
                super::Pooled::Reused(copies) => copies,
                super::Pooled::Full => {
                    rejected += 1;
                    continue;
                }
                super::Pooled::Room => {
                    created += 1;
                    let copies = Arc::new(7);
                    pool.push_back(copies.clone());
                    copies
                }
            };
            overwritten += retained
                .iter()
                .filter(|this_retained| Arc::ptr_eq(this_retained, &copies))
                .count();
            assert!(pool.len() <= limit);
            retained.push_back(copies);
        }
        (rejected, overwritten, created)
    }

    #[test]
    fn twelve_copy_slots_hold_every_frame_in_flight_without_refusing_or_overwriting() {
        assert_eq!(super::COPY_SLOTS, 12);
        let limit = super::COPY_SLOTS;
        for in_flight in 3..=limit {
            let (rejected, overwritten, created) =
                run_frames_in_flight(limit, in_flight, 4 * limit);
            assert_eq!(
                (rejected, overwritten),
                (0, 0),
                "{in_flight} in flight of {limit}"
            );
            assert_eq!(created, in_flight, "{in_flight} in flight of {limit}");
        }
        let (rejected, overwritten, _) = run_frames_in_flight(4, 5, 16);
        assert!(
            rejected > 0,
            "the old 4-pair pool must refuse 5 frames in flight"
        );
        assert_eq!(overwritten, 0);
    }

    #[test]
    fn input_epoch_rejects_stale_publications_and_lazy_trim_reclaims_idle_copies() {
        use std::collections::VecDeque;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
        use std::sync::{Arc, Mutex};

        // 1. Stale pre-toggle recorder submissions are rejected after epoch bump.
        let epoch = AtomicU64::new(7);
        let waiting = Mutex::new(Vec::<u32>::new());
        assert_eq!(
            super::publish_current(&waiting, &epoch, 7, || true, |v| v.push(1)),
            super::Publication::Accepted
        );
        epoch.fetch_add(1, Release);
        assert_eq!(
            super::publish_current(&waiting, &epoch, 7, || true, |v| v.push(2)),
            super::Publication::Stale
        );
        assert_eq!(
            super::publish_current(&waiting, &epoch, 8, || false, |v| v.push(3)),
            super::Publication::Stale
        );
        assert_eq!(*waiting.lock().unwrap(), vec![1]);

        // 2. Lazy COPIES trim detaches only idle slots (strong_count == 1) and keeps retry armed while busy.
        let pool = Mutex::new(VecDeque::new());
        let retry = AtomicBool::new(true);
        let busy = Arc::new(10u32);
        let idle = Arc::new(20u32);
        {
            let mut this_pool = pool.lock().unwrap();
            this_pool.push_back(busy.clone());
            this_pool.push_back(idle);
        }
        let mut retired = Vec::new();
        super::trim_copies(&pool, &retry, || true, |d| retired.extend(d));
        assert_eq!(retired.len(), 1);
        assert_eq!(*retired[0], 20);
        assert!(
            retry.load(Acquire),
            "busy slot still in pool must keep retry armed"
        );
        assert_eq!(pool.lock().unwrap().len(), 1);

        // Once the in-flight list finishes (drops `busy`), the next trim reclaims it and clears retry.
        drop(busy);
        retired.clear();
        super::trim_copies(&pool, &retry, || true, |d| retired.extend(d));
        assert_eq!(retired.len(), 1);
        assert_eq!(*retired[0], 10);
        assert!(!retry.load(Acquire), "empty pool clears retry");
        assert!(pool.lock().unwrap().is_empty());
    }

    #[test]
    fn ngx_status_token_and_fg_state_line_have_zero_whitespace_in_status() {
        let ok_tok = super::ngx_status_token(1);
        assert_eq!(ok_tok, "ok");
        let error_tok = super::ngx_status_token(super::NGX_FAIL_PLATFORM_ERROR);
        assert_eq!(error_tok, "PlatformError(0xbad00002)");
        assert!(!error_tok.contains(' '));
        let text_line =
            crate::slfg::abi::format_fg_state_line(&crate::slfg::abi::FgStateSnapshot {
                backend: "ngx",
                req_mult: 4,
                eff_mult: 1,
                presented_per_real: 1.0,
                status: &error_tok,
                vram_est_mib: 612,
                tag_drops: 5,
                watchdog_rearms: 1,
            });
        assert_eq!(
            text_line,
            "fg_state backend=ngx req_mult=4 eff_mult=1 presented_per_real=1.00 status=PlatformError(0xbad00002) vram_est_mib=612 tag_drops=5 watchdog_rearms=1"
        );
    }

    #[test]
    fn watchdog_reset_pending_clears_after_peek_even_without_fg_take() {
        WATCHDOG_RESET_PENDING.store(false, Release);
        note_watchdog_submitted_reset(true);
        assert!(take_watchdog_reset());
        note_watchdog_submitted_reset(false);
        assert!(!take_watchdog_reset());
        note_watchdog_submitted_reset(true);
        note_watchdog_submitted_reset(false);
        assert!(take_watchdog_reset());
        assert!(!take_watchdog_reset());
    }
}

/// Live frame-generation counter snapshot for `state/runtime_truth.json`.
pub(crate) fn counters_json() -> String {
    format!(
        "{{\"title_frames\": {}, \"stepped_aside\": {}, \"no_inputs\": {}, \"no_camera\": {}, \"resets\": {}, \"inputs_copied\": {}}}",
        TITLE_FRAMES.load(Relaxed),
        STEPPED_ASIDE.load(Relaxed),
        NO_INPUTS.load(Relaxed),
        NO_CAMERA.load(Relaxed),
        RESETS.load(Relaxed),
        COPIED.load(Relaxed),
    )
}

pub(crate) fn inputs_copied_count() -> u64 {
    COPIED.load(Relaxed)
}
