//! Skipping the title's Bink movies (`VELO_SKIP_BINK`). The title's own
//! Bink DLL stays loaded and opens every movie as before, but a movie that is
//! skipped is put on its last frame before its first one is shown and no
//! frame of it is decoded, so the title's own end-of-movie check ends it at
//! once. Off unless asked for: `1` skips pre-world startup logos and the 4K
//! intro only (never in-world TV broadcasts once the intro or 3D world has
//! started), `all` skips looping movies too (menu backgrounds, which then stay
//! dark). `VELO_SKIP_INTRO=1` skips only the first movie when its size and
//! length match the 4K intro ([`INTRO`]).
//!
//! Wrapped exports take the movie handle first and at most three integer or
//! pointer arguments, so wrappers forward all four argument registers
//! unchanged. `BinkRegisterFrameBuffers` is also forwarded and inspected
//! (fail-closed) so any skipped movie's Y/Cr/Cb planes are filled with neutral
//! broadcast black (`Y=16, Cr=128, Cb=128`) rather than zeroed `(0,0,0)` green.
//! Each movie is looked at once, on the first of these calls for it, when
//! its looping flag is final (`BinkSetWillLoop` may change it after opening).
//!
//! Imports bound by the loader are wrapped ([`SkipMovies`]): those of the
//! executable and its DLLs at startup (beneath the FidelityFX interposer,
//! which only looks at its own DLL), and those of DLLs the title loads
//! later; a Bink export looked up with `GetProcAddress` is not.
//!
//! Written by C-GDev (fork PR 613, 75fe122c; the idea from XCL PR #1053,
//! standalone loader implementation, GPL-3.0-or-later);
//! the `VICTORY_` switches renamed `VELO_` for this tree.

use std::collections::HashMap;
use std::env;
use std::ffi::OsStr;
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::Instant;
use velo_core::flight;
use velo_core::flight::RecorderMode;

use velo_loader::{ImportResolver, Provenance, Resolution};
use velo_pe::ImportSymbol;

/// Which movies are skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Mode {
    Off,
    /// Movies that play once.
    NotLooping,
    All,
    /// Only the intro.
    Intro,
    /// Pass every movie through while recording per-call microsecond telemetry.
    Observe,
}

/// The intro's width, height and frame count; the title's other movies are
/// 1920x1080.
const INTRO: (u32, u32, u32) = (3840, 2160, 450);
/// Whether the first movie has been looked at ([`Mode::Intro`]).
static FIRST_SEEN: AtomicBool = AtomicBool::new(false);
/// Whether the startup 4K intro has already been seen under [`Mode::NotLooping`].
/// Once the intro (or 3D world entry) has passed, later non-looping movies are
/// in-world TV shows/commercials and must not be skipped.
static INTRO_SEEN: AtomicBool = AtomicBool::new(false);

/// Limited-range YCbCr neutral broadcast black (Y=16, Cb=128, Cr=128).
/// Zero-filled YUV buffers (0, 0, 0) decode to solid bright green in RGB.
const YUV_BLACK_Y: u8 = 16;
const YUV_BLACK_CHROMA: u8 = 128;
const MAX_FRAME_SETS: usize = 3;
const MAX_PLANE_BYTES: usize = 64 << 20;

#[repr(C)]
#[derive(Clone, Copy)]
struct BinkPlane {
    buffer: *mut u8,
    allocate: u32,
    buffer_pitch: u32,
}
const _: () = assert!(mem::size_of::<BinkPlane>() == 16);
const _: () = assert!(std::mem::offset_of!(BinkPlane, allocate) == 8);
const _: () = assert!(std::mem::offset_of!(BinkPlane, buffer_pitch) == 12);

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct BinkFramePlaneSet {
    y_plane: BinkPlane,
    cr_plane: BinkPlane,
    cb_plane: BinkPlane,
    a_plane: BinkPlane,
    h_plane: BinkPlane,
}
const _: () = assert!(mem::size_of::<BinkFramePlaneSet>() == 80);

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct BinkFrameBuffersHeader {
    total_frames: i32,
    ya_buffer_width: u32,
    ya_buffer_height: u32,
    crcb_buffer_width: u32,
    crcb_buffer_height: u32,
    frame_num: u32,
}
const _: () = assert!(mem::size_of::<BinkFrameBuffersHeader>() == 24);
const _: () = assert!(std::mem::offset_of!(BinkFrameBuffersHeader, frame_num) == 20);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlaneFill {
    ptr: usize,
    len: usize,
    value: u8,
}

fn parse_mode(value: Option<&OsStr>) -> Mode {
    let Some(value) = value.and_then(OsStr::to_str) else {
        return Mode::Off;
    };
    match value.trim() {
        "" | "0" => Mode::Off,
        "1" => Mode::NotLooping,
        v if v.eq_ignore_ascii_case("all") => Mode::All,
        v => {
            tracing::warn!(value = v, "VELO_SKIP_BINK: expected 1 or all; not skipping");
            Mode::Off
        }
    }
}

/// The start of the player's movie structure (`HBINK` points at it).
#[repr(C)]
#[allow(dead_code)] // the layout; not every field is read
struct Movie {
    width: u32,
    height: u32,
    frames: u32,
    /// The frame shown now, from 1.
    frame_num: u32,
    last_frame_num: u32,
    frame_rate: u32,
    frame_rate_div: u32,
    read_error: u32,
    open_flags: u32,
}
const _: () = assert!(std::mem::offset_of!(Movie, open_flags) == 0x20);

/// `open_flags`: the movie starts over after its last frame.
const WILL_LOOP: u32 = 0x80;

/// The wrapped exports, in the order of [`WRAPPERS`].
const NAMES: [&str; 10] = [
    "BinkClose",
    "BinkWait",
    "BinkShouldSkip",
    "BinkDoFrame",
    "BinkDoFrameAsync",
    "BinkDoFrameAsyncMulti",
    "BinkDoFrameAsyncWait",
    "BinkNextFrame",
    "BinkGoto",
    "BinkRegisterFrameBuffers",
];
const CLOSE: usize = 0;
const REGISTER_FRAME_BUFFERS: usize = 9;

type Export = extern "system" fn(*mut Movie, usize, usize, usize) -> usize;

const WRAPPERS: [Export; 10] = [
    close,
    wait,
    should_skip,
    do_frame,
    do_frame_async,
    do_frame_async_multi,
    do_frame_async_wait,
    next_frame,
    goto,
    register_frame_buffers,
];

/// The DLL's own address of each wrapped export (0 until bound).
static ORIGINALS: [AtomicUsize; 10] = [const { AtomicUsize::new(0) }; 10];
/// The [`Mode`] the wrappers were bound with.
static MODE: AtomicU8 = AtomicU8::new(Mode::Off as u8);
/// Per-handle state protected by a single lock so `BinkRegisterFrameBuffers`,
/// `classify`, and `BinkClose` cannot race or trigger lock-order inversions.
#[derive(Default)]
struct MovieState {
    skipped: Option<bool>,
    planes: Vec<PlaneFill>,
    filled: bool,
}

/// Open movies seen so far (`RwLock` avoids exclusive contention across
/// concurrent Bink billboard threads on the already-classified fast path).
static MOVIES: OnceLock<RwLock<HashMap<usize, MovieState>>> = OnceLock::new();

fn movies() -> &'static RwLock<HashMap<usize, MovieState>> {
    MOVIES.get_or_init(|| RwLock::new(HashMap::new()))
}

#[derive(Clone, Copy)]
struct MovieInfo {
    width: u32,
    height: u32,
    frames: u32,
    looping: bool,
}

fn should_skip_movie(
    chosen_mode: Mode,
    movie_details: MovieInfo,
    first_seen: &AtomicBool,
    intro_seen: &AtomicBool,
    world_entered: bool,
) -> bool {
    if movie_details.frames == 0 {
        return false;
    }
    match chosen_mode {
        Mode::Off | Mode::Observe => false,
        Mode::Intro => {
            let first = !first_seen.swap(true, Ordering::Relaxed);
            first
                && (
                    movie_details.width,
                    movie_details.height,
                    movie_details.frames,
                ) == INTRO
        }
        Mode::NotLooping => {
            // Restrict `movies = once` / `VELO_SKIP_BINK=1` to pre-world startup
            // logos and the 4K intro only; never skip in-world TV broadcasts.
            if movie_details.looping || world_entered || intro_seen.load(Ordering::Relaxed) {
                return false;
            }
            if (
                movie_details.width,
                movie_details.height,
                movie_details.frames,
            ) == INTRO
            {
                intro_seen.store(true, Ordering::Relaxed);
            }
            true
        }
        Mode::All => true,
    }
}

fn mode_from_u8(raw_value: u8) -> Mode {
    match raw_value {
        x if x == Mode::NotLooping as u8 => Mode::NotLooping,
        x if x == Mode::All as u8 => Mode::All,
        x if x == Mode::Intro as u8 => Mode::Intro,
        x if x == Mode::Observe as u8 => Mode::Observe,
        _ => Mode::Off,
    }
}

/// Validates a `BINKFRAMEBUFFERS` struct against `movie` and extracts safe
/// `(buffer, byte_len, fill_byte)` slices for Y, Cr, and Cb planes. Fails closed
/// (`None`) on any unexpected dimension, frame count, pointer floor, or pitch.
unsafe fn extract_plane_fills(
    movie: *const Movie,
    set_pointer: *const u8,
) -> Option<Vec<PlaneFill>> {
    if movie.is_null() || set_pointer.is_null() {
        return None;
    }
    // SAFETY: caller passes valid Bink handle and BINKFRAMEBUFFERS pointer.
    let (mw, mh) = unsafe { ((*movie).width, (*movie).height) };
    if mw == 0 || mh == 0 || mw > 8192 || mh > 4320 {
        return None;
    }
    // SAFETY: header sits at the first 24 bytes of BINKFRAMEBUFFERS.
    let header = unsafe {
        set_pointer
            .cast::<BinkFrameBuffersHeader>()
            .read_unaligned()
    };
    if header.total_frames <= 0 || (header.total_frames as usize) > MAX_FRAME_SETS {
        return None;
    }
    if header.ya_buffer_width < mw
        || header.ya_buffer_width > mw.saturating_add(256)
        || header.ya_buffer_height < mh
        || header.ya_buffer_height > mh.saturating_add(256)
    {
        return None;
    }
    let minimum_cw = (mw / 2).max(1);
    let minimum_ch = (mh / 2).max(1);
    if header.crcb_buffer_width < minimum_cw
        || header.crcb_buffer_width > header.ya_buffer_width
        || header.crcb_buffer_height < minimum_ch
        || header.crcb_buffer_height > header.ya_buffer_height
    {
        return None;
    }
    // SAFETY: Frames[] immediately follows the 24-byte BinkFrameBuffersHeader (verified by VideoPlanes).
    let sets_base = unsafe { set_pointer.add(mem::size_of::<BinkFrameBuffersHeader>()) };
    let mut fills = Vec::new();
    for index in 0..(header.total_frames as usize) {
        // SAFETY: `idx < total_frames <= MAX_FRAME_SETS`.
        let unaligned = unsafe {
            sets_base
                .add(index * mem::size_of::<BinkFramePlaneSet>())
                .cast::<BinkFramePlaneSet>()
                .read_unaligned()
        };
        for (plane, minimum_w, h, value) in [
            (
                unaligned.y_plane,
                header.ya_buffer_width,
                header.ya_buffer_height,
                YUV_BLACK_Y,
            ),
            (
                unaligned.cr_plane,
                header.crcb_buffer_width,
                header.crcb_buffer_height,
                YUV_BLACK_CHROMA,
            ),
            (
                unaligned.cb_plane,
                header.crcb_buffer_width,
                header.crcb_buffer_height,
                YUV_BLACK_CHROMA,
            ),
        ] {
            if plane.allocate == 0 || plane.buffer.is_null() {
                continue;
            }
            // Guard against non-pointer small integers (first 64 KiB is never mapped on Windows).
            if (plane.buffer as usize) < 0x10000 {
                return None;
            }
            if plane.buffer_pitch < minimum_w || plane.buffer_pitch > minimum_w.saturating_mul(4) {
                return None;
            }
            let length = (plane.buffer_pitch as usize).checked_mul(h as usize)?;
            if length == 0 || length > MAX_PLANE_BYTES {
                return None;
            }
            fills.push(PlaneFill {
                ptr: plane.buffer as usize,
                len: length,
                value,
            });
        }
    }
    (!fills.is_empty()).then_some(fills)
}

fn fill_planes(fills: &[PlaneFill]) {
    for fill in fills {
        // SAFETY: validated Bink CPU plane buffer registered for an open movie,
        // written while holding the `MOVIES` lock so `BinkClose` cannot finish
        // and let the caller free the buffers until the fill completes.
        unsafe {
            ptr::write_bytes(fill.ptr as *mut u8, fill.value, fill.len);
        }
    }
}

fn mode_from_env(
    skip_bink: Option<&OsStr>,
    skip_intro: Option<&str>,
    bink_telemetry: Option<&str>,
    flight_recorder: Option<&str>,
) -> Mode {
    let mut chosen_mode = parse_mode(skip_bink);
    if chosen_mode == Mode::Off
        && skip_intro.is_some_and(|this_skip_intro| this_skip_intro.trim() == "1")
    {
        chosen_mode = Mode::Intro;
    }
    let flight_on = flight::parse_mode(flight_recorder) != RecorderMode::Off;
    let telem_on = bink_telemetry
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"));
    if chosen_mode == Mode::Off && (flight_on || telem_on) {
        chosen_mode = Mode::Observe;
    }
    chosen_mode
}

/// The address an import of `dll!name` found at `address` is bound to:
/// a wrapper when movies are skipped (or telemetry/flight-recorder is active)
/// and this is one of [`NAMES`] from the Bink DLL, otherwise `address`.
pub fn wrap(library: &str, name: &str, address: usize) -> usize {
    static FROM_ENV: OnceLock<Mode> = OnceLock::new();
    let chosen_mode = *FROM_ENV.get_or_init(|| {
        // Parse env vars directly rather than reading `flight::enabled()`, because PE
        // import binding runs before `velo_core::flight::init()`.
        let mode = mode_from_env(
            env::var_os("VELO_SKIP_BINK").as_deref(),
            env::var("VELO_SKIP_INTRO").ok().as_deref(),
            env::var("VELO_BINK_TELEMETRY").ok().as_deref(),
            env::var("VELO_FLIGHT_RECORDER").ok().as_deref(),
        );
        match mode {
            Mode::Off => {}
            Mode::Observe => tracing::info!("Bink wrapper active in observe-only telemetry mode"),
            _ => tracing::info!(?mode, "Bink movies are skipped"),
        }
        mode
    });
    wrap_with(chosen_mode, library, name, address)
}

fn wrap_with(chosen_mode: Mode, dll: &str, name: &str, address: usize) -> usize {
    let is_bink = dll
        .get(..4)
        .is_some_and(|begin| begin.eq_ignore_ascii_case("bink"));
    if chosen_mode == Mode::Off || !is_bink || address == 0 {
        return address;
    }
    let Some(i) = NAMES.iter().position(|&this_name| this_name == name) else {
        return address;
    };
    // One Bink DLL: the wrappers call the first one's exports.
    let first = ORIGINALS[i].compare_exchange(0, address, Ordering::AcqRel, Ordering::Acquire);
    if first.is_err_and(|bound| bound != address) {
        tracing::warn!(dll, name, "a second Bink DLL: its movies are not skipped");
        return address;
    }
    MODE.store(chosen_mode as u8, Ordering::Relaxed);
    WRAPPERS[i] as usize
}

/// Calls the DLL's own export `i`.
fn forward(
    number: usize,
    movie: *mut Movie,
    this_number: usize,
    inner_number: usize,
    c: usize,
) -> usize {
    let address = ORIGINALS[number].load(Ordering::Acquire);
    // SAFETY: only a wrapper calls this, and a wrapper is only bound once
    // its original is stored; every wrapped export has this shape (see the
    // module comment).
    let initial: Export = unsafe { mem::transmute::<usize, Export>(address) };
    initial(movie, this_number, inner_number, c)
}

/// Category of wrapped Bink export for low-overhead duration telemetry.
#[derive(Clone, Copy)]
enum CallKind {
    Wait,
    Decode,
}

/// Whether `movie` is skipped, deciding it the first time; returns `(skip, first_sighting)`.
/// A skipped movie is (kept) on its last frame. Never holds the map lock across logging.
fn classify(movie: *mut Movie) -> (bool, bool) {
    if movie.is_null() {
        return (false, false);
    }
    let lookup_key = movie as usize;
    // Fast read-shared path for already-classified movie handles.
    let cached = movies()
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .get(&lookup_key)
        .and_then(|current_state| current_state.skipped);
    let (skip, first_sighting, log_details) = match cached {
        Some(skip) => (skip, false, None),
        None => {
            let mut mapping = movies().write().unwrap_or_else(|error| error.into_inner());
            if let Some(skip) = mapping
                .get(&lookup_key)
                .and_then(|current_state| current_state.skipped)
            {
                (skip, false, None)
            } else {
                // SAFETY: the title passes the handle the DLL opened; it points at
                // the movie structure, which starts with `Movie`.
                let this_movie = unsafe { &*movie };
                let (width, height, frames) =
                    (this_movie.width, this_movie.height, this_movie.frames);
                let looping = this_movie.open_flags & WILL_LOOP != 0;
                let chosen_mode = mode_from_u8(MODE.load(Ordering::Relaxed));
                let skip = should_skip_movie(
                    chosen_mode,
                    MovieInfo {
                        width,
                        height,
                        frames,
                        looping,
                    },
                    &FIRST_SEEN,
                    &INTRO_SEEN,
                    velo_gpu::world_entered(),
                );
                if skip {
                    // SAFETY: as above; set under write lock before publishing to other threads.
                    unsafe {
                        (*movie).frame_num = frames;
                        (*movie).last_frame_num = frames;
                    }
                }
                let record = mapping.entry(lookup_key).or_default();
                record.skipped = Some(skip);
                if skip && !record.filled && !record.planes.is_empty() {
                    fill_planes(&record.planes);
                    record.filled = true;
                }
                drop(mapping);
                (skip, true, Some((width, height, frames, looping)))
            }
        }
    };
    if let Some((width, height, frames, looping)) = log_details {
        // Emit first-sighting log strictly outside `MOVIES` lock so concurrent
        // Bink billboards and decoder threads never stall on log I/O.
        tracing::info!(width, height, frames, looping, skip, "Bink movie");
    }
    if skip && !first_sighting {
        // SAFETY: as above; the title reads these fields, the DLL does not
        // run for this movie any more (except to close it).
        unsafe {
            let frames = (*movie).frames;
            (*movie).frame_num = frames;
            (*movie).last_frame_num = frames;
        }
    }
    (skip, first_sighting)
}

extern "system" fn register_frame_buffers(
    movie: *mut Movie,
    set: usize,
    number: usize,
    this_number: usize,
) -> usize {
    let result = forward(REGISTER_FRAME_BUFFERS, movie, set, number, this_number);
    if matches!(
        mode_from_u8(MODE.load(Ordering::Relaxed)),
        Mode::Off | Mode::Observe
    ) {
        return result;
    }
    if !movie.is_null() && set != 0 {
        // SAFETY: title passed valid Bink movie and BINKFRAMEBUFFERS struct.
        if let Some(fills) = unsafe { extract_plane_fills(movie, set as *const u8) } {
            let lookup_key = movie as usize;
            let mut mapping = movies().write().unwrap_or_else(|error| error.into_inner());
            let record = mapping.entry(lookup_key).or_default();
            record.planes = fills;
            if record.skipped == Some(true) {
                fill_planes(&record.planes);
                record.filled = true;
            }
        }
    }
    result
}

extern "system" fn close(
    movie: *mut Movie,
    number: usize,
    this_number: usize,
    inner_number: usize,
) -> usize {
    if !movie.is_null() {
        movies()
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&(movie as usize));
    }
    forward(CLOSE, movie, number, this_number, inner_number)
}

/// Generates the wrapper of export `$i` (in [`NAMES`]): it answers
/// `$skipped` for a skipped movie and calls the DLL for any other, recording
/// per-call duration telemetry into `velo_core::flight`.
macro_rules! wrapper {
    ($name:ident, $i:literal, $skipped:expr, $kind:expr) => {
        extern "system" fn $name(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
            let (skip, first_sighting) = classify(movie);
            if skip {
                if first_sighting {
                    velo_core::flight::record_bink_init(0);
                }
                return $skipped;
            }
            let began = Instant::now();
            let result = forward($i, movie, a, b, c);
            let us = began.elapsed().as_micros() as u64;
            if first_sighting {
                velo_core::flight::record_bink_init(us);
            } else {
                match $kind {
                    CallKind::Wait => velo_core::flight::record_bink_wait(us),
                    CallKind::Decode => velo_core::flight::record_bink_decode(us),
                }
            }
            result
        }
    };
}

// No waiting for the frame's time; nothing to skip; decoding done at once
// (a started asynchronous decode is reported started and finished); no
// advancing or seeking off the last frame.
wrapper!(wait, 1, 0, CallKind::Wait);
wrapper!(should_skip, 2, 0, CallKind::Wait);
wrapper!(do_frame, 3, 0, CallKind::Decode);
wrapper!(do_frame_async, 4, 1, CallKind::Decode);
wrapper!(do_frame_async_multi, 5, 1, CallKind::Decode);
wrapper!(do_frame_async_wait, 6, 1, CallKind::Wait);
wrapper!(next_frame, 7, 0, CallKind::Decode);
wrapper!(goto, 8, 0, CallKind::Decode);

/// Resolves through `inner`, binding the title's Bink exports to the
/// wrappers above when `VELO_SKIP_BINK` asks for it.
pub struct SkipMovies<'a> {
    pub inner: &'a dyn ImportResolver,
}

impl ImportResolver for SkipMovies<'_> {
    fn resolve(&self, library: &str, symbol: &ImportSymbol) -> Resolution {
        match (self.inner.resolve(library, symbol), symbol) {
            (
                Resolution::Found {
                    address,
                    provenance: Provenance::Title,
                },
                ImportSymbol::Name { name, .. },
            ) => Resolution::Found {
                address: wrap(library, name, address),
                provenance: Provenance::Title,
            },
            (located, _) => located,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_values() {
        let chosen_mode = |contents: &str| parse_mode(Some(OsStr::new(contents)));
        assert_eq!(parse_mode(None), Mode::Off);
        assert_eq!(chosen_mode(""), Mode::Off);
        assert_eq!(chosen_mode("0"), Mode::Off);
        assert_eq!(chosen_mode("1"), Mode::NotLooping);
        assert_eq!(chosen_mode("all"), Mode::All);
        assert_eq!(chosen_mode(" ALL "), Mode::All);
        assert_eq!(chosen_mode("yes"), Mode::Off);
        // VELO_FLIGHT_RECORDER or VELO_BINK_TELEMETRY activates Observe mode even before flight::init().
        assert_eq!(mode_from_env(None, None, None, None), Mode::Off);
        assert_eq!(mode_from_env(None, None, None, Some("1")), Mode::Observe);
        assert_eq!(mode_from_env(None, None, Some("1"), None), Mode::Observe);
        assert_eq!(mode_from_env(None, Some("1"), None, Some("1")), Mode::Intro);
    }

    #[test]
    fn every_movies_setting_reaches_the_wrapper_as_the_launcher_means_it() {
        use crate::settings::velo_config::{StartupEnv, VeloDocument, build_startup_plan};
        let startup_mode = |movies: &str| {
            let document = VeloDocument::parse(&format!("[graphics]\nmovies = \"{movies}\"\n"));
            let changes = build_startup_plan(&document, false).resolve(|_| false);
            let variable = |name: &str| {
                changes.iter().find_map(|change| match change {
                    StartupEnv::Menu(variable, value) if *variable == name => Some(value.clone()),
                    _ => None,
                })
            };
            let skip_bink = variable("VELO_SKIP_BINK");
            mode_from_env(
                skip_bink.as_deref().map(OsStr::new),
                variable("VELO_SKIP_INTRO").as_deref(),
                None,
                None,
            )
        };
        assert_eq!(startup_mode("all"), Mode::Off);
        assert_eq!(startup_mode("intro"), Mode::Intro);
        assert_eq!(startup_mode("once"), Mode::NotLooping);
        assert_eq!(startup_mode("off"), Mode::All);
    }

    static CALLS: AtomicUsize = AtomicUsize::new(0);
    static CLOSED: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn dll_wait(_: *mut Movie, _: usize, _: usize, _: usize) -> usize {
        CALLS.fetch_add(1, Ordering::Relaxed);
        7
    }
    extern "system" fn dll_next(movie: *mut Movie, _: usize, _: usize, _: usize) -> usize {
        CALLS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the test's own movie.
        unsafe { (*movie).frame_num += 1 };
        0
    }
    extern "system" fn dll_close(_: *mut Movie, _: usize, _: usize, _: usize) -> usize {
        CLOSED.fetch_add(1, Ordering::Relaxed);
        0
    }

    fn movie(frames: u32, open_flags: u32) -> Box<Movie> {
        Box::new(Movie {
            width: 1920,
            height: 1080,
            frames,
            frame_num: 1,
            last_frame_num: 0,
            frame_rate: 30,
            frame_rate_div: 1,
            read_error: 0,
            open_flags,
        })
    }

    // The wrappers' state is global, so all of it in one test.
    #[test]
    fn skips_movies_and_passes_the_rest_through() {
        let bind = |chosen_mode, library: &str, name: &str, export: Export| -> Export {
            let address = wrap_with(chosen_mode, library, name, export as usize);
            // SAFETY: either `f` or a wrapper of the same type.
            unsafe { std::mem::transmute::<usize, Export>(address) }
        };
        let library = "Bink2Scarlett.dll";
        // Off, other DLLs and exports that are not wrapped stay as they are.
        assert_eq!(wrap_with(Mode::Off, library, "BinkWait", 0x1000), 0x1000);
        assert_eq!(wrap_with(Mode::All, "game.dll", "BinkWait", 0x1000), 0x1000);
        assert_eq!(
            wrap_with(Mode::All, library, "BinkGetRects", 0x1000),
            0x1000
        );

        let wait = bind(Mode::NotLooping, library, "BinkWait", dll_wait);
        let following = bind(Mode::NotLooping, library, "BinkNextFrame", dll_next);
        let close = bind(Mode::NotLooping, library, "BinkClose", dll_close);
        let do_async = bind(Mode::NotLooping, library, "BinkDoFrameAsyncMulti", dll_wait);
        assert_ne!(wait as usize, dll_wait as *const () as usize);
        // A second Bink DLL keeps its own exports.
        assert_eq!(
            wrap_with(Mode::NotLooping, "bink2other.dll", "BinkWait", 0x2000),
            0x2000
        );

        // A movie that plays once is on its last frame at its first wait,
        // and stays there; the DLL is not called until it is closed.
        let mut intro = movie(300, 0);
        let intro_pointer: *mut Movie = &mut *intro;
        assert_eq!(wait(intro_pointer, 0, 0, 0), 0);
        assert_eq!((intro.frame_num, intro.last_frame_num), (300, 300));
        assert_eq!(do_async(intro_pointer, 0, 0, 0), 1);
        assert_eq!(following(intro_pointer, 0, 0, 0), 0);
        assert_eq!(intro.frame_num, 300);
        assert_eq!(CALLS.load(Ordering::Relaxed), 0);

        // A looping one plays.
        let mut menu = movie(120, WILL_LOOP);
        let menu_pointer: *mut Movie = &mut *menu;
        assert_eq!(wait(menu_pointer, 0, 0, 0), 7);
        following(menu_pointer, 0, 0, 0);
        assert_eq!(menu.frame_num, 2);
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);

        close(intro_pointer, 0, 0, 0);
        close(menu_pointer, 0, 0, 0);
        assert_eq!(CLOSED.load(Ordering::Relaxed), 2);
        assert!(movies().read().unwrap().is_empty());

        // With `all`, looping movies are skipped too (decided per movie,
        // when it is first seen).
        bind(Mode::All, library, "BinkWait", dll_wait);
        let mut menu = movie(120, WILL_LOOP);
        let menu_pointer: *mut Movie = &mut *menu;
        assert_eq!(wait(menu_pointer, 0, 0, 0), 0);
        assert_eq!(menu.frame_num, 120);
        close(menu_pointer, 0, 0, 0);
        // A null handle (a failed open) goes to the DLL.
        assert_eq!(wait(std::ptr::null_mut(), 0, 0, 0), 7);

        // The intro only: the first movie, when it is the 4K one of 450
        // frames; not another movie, nor a later one like the intro.
        bind(Mode::Intro, library, "BinkWait", dll_wait);
        let intro = || {
            let mut movie_result = movie(450, 0);
            (movie_result.width, movie_result.height) = (3840, 2160);
            movie_result
        };
        let mut first = intro();
        let first_pointer: *mut Movie = &mut *first;
        let mut again = intro();
        let again_pointer: *mut Movie = &mut *again;
        let mut logo = movie(450, 0);
        let logo_pointer: *mut Movie = &mut *logo;
        assert_eq!(wait(first_pointer, 0, 0, 0), 0);
        assert_eq!(first.frame_num, 450);
        assert_eq!(wait(again_pointer, 0, 0, 0), 7);
        assert_eq!(wait(logo_pointer, 0, 0, 0), 7);
        for item in [first_pointer, again_pointer, logo_pointer] {
            close(item, 0, 0, 0);
        }
        // A first movie that is not the intro: nothing is skipped.
        FIRST_SEEN.store(false, Ordering::Relaxed);
        let mut logo = movie(450, 0);
        let logo_pointer: *mut Movie = &mut *logo;
        let mut late = intro();
        let late_pointer: *mut Movie = &mut *late;
        assert_eq!(wait(logo_pointer, 0, 0, 0), 7);
        assert_eq!(wait(late_pointer, 0, 0, 0), 7);
        close(logo_pointer, 0, 0, 0);
        close(late_pointer, 0, 0, 0);

        // Observe mode passes every movie through while recording sightings + call telemetry.
        let before_statistics = velo_core::flight::bink_snapshot();
        bind(Mode::Observe, library, "BinkWait", dll_wait);
        let mut obs = movie(120, 0);
        let obs_pointer: *mut Movie = &mut *obs;
        assert_eq!(wait(obs_pointer, 0, 0, 0), 7);
        assert_eq!(
            obs.frame_num, 1,
            "Observe mode must not skip non-looping movies"
        );
        assert_eq!(following(obs_pointer, 0, 0, 0), 0);
        assert_eq!(obs.frame_num, 2);
        close(obs_pointer, 0, 0, 0);
        assert!(movies().read().unwrap().is_empty());
        let after_statistics = velo_core::flight::bink_snapshot();
        assert!(after_statistics.sightings > before_statistics.sightings);
        assert!(after_statistics.calls > before_statistics.calls);

        // Reset global flags so standalone policy tests start clean.
        FIRST_SEEN.store(false, Ordering::Relaxed);
        INTRO_SEEN.store(false, Ordering::Relaxed);

        // Fix B (#34): `movies = once` (Mode::NotLooping) skips pre-world startup
        // logos + 4K intro, then lets in-world 1080p non-looping TV shows play;
        // any skipped movie fills registered YUV planes with neutral broadcast
        // black (Y=16, Cr=128, Cb=128) instead of (0,0,0) green.
        extern "system" fn dll_register(_: *mut Movie, _: usize, _: usize, _: usize) -> usize {
            0
        }
        let register = bind(
            Mode::NotLooping,
            library,
            "BinkRegisterFrameBuffers",
            dll_register,
        );
        bind(Mode::NotLooping, library, "BinkWait", dll_wait);
        bind(Mode::NotLooping, library, "BinkClose", dll_close);

        #[repr(C)]
        struct TestFrameBuffers {
            hdr: BinkFrameBuffersHeader,
            frames: [BinkFramePlaneSet; 1],
        }
        let make_buffers =
            |w: u32, number: u32, raw_bytes: &mut [u8], bytes: &mut [u8], cb: &mut [u8]| {
                TestFrameBuffers {
                    hdr: BinkFrameBuffersHeader {
                        total_frames: 1,
                        ya_buffer_width: w,
                        ya_buffer_height: number,
                        crcb_buffer_width: w / 2,
                        crcb_buffer_height: number / 2,
                        frame_num: 0,
                    },
                    frames: [BinkFramePlaneSet {
                        y_plane: BinkPlane {
                            buffer: raw_bytes.as_mut_ptr(),
                            allocate: 1,
                            buffer_pitch: w,
                        },
                        cr_plane: BinkPlane {
                            buffer: bytes.as_mut_ptr(),
                            allocate: 1,
                            buffer_pitch: w / 2,
                        },
                        cb_plane: BinkPlane {
                            buffer: cb.as_mut_ptr(),
                            allocate: 1,
                            buffer_pitch: w / 2,
                        },
                        a_plane: BinkPlane {
                            buffer: std::ptr::null_mut(),
                            allocate: 0,
                            buffer_pitch: 0,
                        },
                        h_plane: BinkPlane {
                            buffer: std::ptr::null_mut(),
                            allocate: 0,
                            buffer_pitch: 0,
                        },
                    }],
                }
            };

        // 1. Pre-world 4K intro is skipped and its YUV planes become neutral black (16, 128, 128).
        let mut boot_intro = intro();
        let boot_pointer: *mut Movie = &mut *boot_intro;
        let mut y = vec![0u8; 3840 * 2160];
        let mut cr = vec![0u8; 1920 * 1080];
        let mut cb = vec![0u8; 1920 * 1080];
        let mut buffers = make_buffers(3840, 2160, &mut y, &mut cr, &mut cb);
        register(boot_pointer, (&raw mut buffers) as usize, 0, 0);
        assert_eq!(wait(boot_pointer, 0, 0, 0), 0);
        assert_eq!(boot_intro.frame_num, 450);
        assert!(y.iter().all(|&item| item == YUV_BLACK_Y));
        assert!(cr.iter().all(|&item| item == YUV_BLACK_CHROMA));
        assert!(cb.iter().all(|&item| item == YUV_BLACK_CHROMA));
        close(boot_pointer, 0, 0, 0);
        assert!(movies().read().unwrap().is_empty());

        // 2. Subsequent 1080p non-looping in-world TV broadcast is NOT skipped and its planes stay untouched.
        let mut tv = movie(4108, 0);
        let tv_pointer: *mut Movie = &mut *tv;
        let mut tv_y = vec![42u8; 1920 * 1080];
        let mut tv_cr = vec![99u8; 960 * 540];
        let mut tv_cb = vec![77u8; 960 * 540];
        let mut tv_fb = make_buffers(1920, 1080, &mut tv_y, &mut tv_cr, &mut tv_cb);
        register(tv_pointer, (&raw mut tv_fb) as usize, 0, 0);
        assert_eq!(wait(tv_pointer, 0, 0, 0), 7);
        assert_eq!(tv.frame_num, 1);
        assert!(tv_y.iter().all(|&this_tv_y| this_tv_y == 42));
        assert!(tv_cr.iter().all(|&this_tv_cr| this_tv_cr == 99));
        assert!(tv_cb.iter().all(|&this_tv_cb| this_tv_cb == 77));
        close(tv_pointer, 0, 0, 0);

        // 3. Under `Mode::All`, even a skipped TV fills neutral black (never bright green).
        bind(Mode::All, library, "BinkWait", dll_wait);
        let mut tv_all = movie(150, WILL_LOOP);
        let tv_all_pointer: *mut Movie = &mut *tv_all;
        let mut ay = vec![0u8; 1920 * 1080];
        let mut acr = vec![0u8; 960 * 540];
        let mut acb = vec![0u8; 960 * 540];
        let mut afb = make_buffers(1920, 1080, &mut ay, &mut acr, &mut acb);
        register(tv_all_pointer, (&raw mut afb) as usize, 0, 0);
        assert_eq!(wait(tv_all_pointer, 0, 0, 0), 0);
        assert!(ay.iter().all(|&item| item == YUV_BLACK_Y));
        assert!(acr.iter().all(|&this_acr| this_acr == YUV_BLACK_CHROMA));
        assert!(acb.iter().all(|&this_acb| this_acb == YUV_BLACK_CHROMA));
        close(tv_all_pointer, 0, 0, 0);
        assert!(movies().read().unwrap().is_empty());

        // 3b. Classify-before-register order still fills neutral black cleanly (no race).
        let mut late_register = movie(150, WILL_LOOP);
        let late_pointer: *mut Movie = &mut *late_register;
        let mut ly = vec![0u8; 640 * 360];
        let mut lcr = vec![0u8; 320 * 180];
        let mut lcb = vec![0u8; 320 * 180];
        late_register.width = 640;
        late_register.height = 360;
        let mut lfb = make_buffers(640, 360, &mut ly, &mut lcr, &mut lcb);
        assert_eq!(wait(late_pointer, 0, 0, 0), 0);
        register(late_pointer, (&raw mut lfb) as usize, 0, 0);
        assert!(ly.iter().all(|&item| item == YUV_BLACK_Y));
        assert!(lcr.iter().all(|&this_lcr| this_lcr == YUV_BLACK_CHROMA));
        assert!(lcb.iter().all(|&this_lcb| this_lcb == YUV_BLACK_CHROMA));
        close(late_pointer, 0, 0, 0);
        assert!(movies().read().unwrap().is_empty());

        // 4. Malformed BinkFrameBuffers fails closed without touching plane memory.
        let mut bad_m = movie(100, 0);
        let bad_pointer: *mut Movie = &mut *bad_m;
        let mut sentinel = vec![0xAAu8; 64];
        let mut bad_fb = TestFrameBuffers {
            hdr: BinkFrameBuffersHeader {
                total_frames: 99,
                ya_buffer_width: 1920,
                ya_buffer_height: 1080,
                crcb_buffer_width: 960,
                crcb_buffer_height: 540,
                frame_num: 0,
            },
            frames: [BinkFramePlaneSet {
                y_plane: BinkPlane {
                    buffer: sentinel.as_mut_ptr(),
                    allocate: 1,
                    buffer_pitch: 1920,
                },
                cr_plane: BinkPlane {
                    buffer: std::ptr::null_mut(),
                    allocate: 0,
                    buffer_pitch: 0,
                },
                cb_plane: BinkPlane {
                    buffer: std::ptr::null_mut(),
                    allocate: 0,
                    buffer_pitch: 0,
                },
                a_plane: BinkPlane {
                    buffer: std::ptr::null_mut(),
                    allocate: 0,
                    buffer_pitch: 0,
                },
                h_plane: BinkPlane {
                    buffer: std::ptr::null_mut(),
                    allocate: 0,
                    buffer_pitch: 0,
                },
            }],
        };
        register(bad_pointer, (&raw mut bad_fb) as usize, 0, 0);
        assert_eq!(wait(bad_pointer, 0, 0, 0), 0);
        assert!(sentinel.iter().all(|&this_sentinel| this_sentinel == 0xAA));
        close(bad_pointer, 0, 0, 0);
    }

    #[test]
    fn not_looping_never_skips_in_world_tvs_and_yuv_black_decodes_non_green() {
        let first = AtomicBool::new(false);
        let intro_seen = AtomicBool::new(false);
        let details = |width, height, frames, looping| MovieInfo {
            width,
            height,
            frames,
            looping,
        };
        // Pre-world logo and 4K intro are skipped.
        assert!(should_skip_movie(
            Mode::NotLooping,
            details(1920, 1080, 180, false),
            &first,
            &intro_seen,
            false
        ));
        assert!(!intro_seen.load(Ordering::Relaxed));
        assert!(should_skip_movie(
            Mode::NotLooping,
            details(3840, 2160, 450, false),
            &first,
            &intro_seen,
            false
        ));
        assert!(intro_seen.load(Ordering::Relaxed));
        // After the intro, 1080p non-looping in-world TVs play normally.
        assert!(!should_skip_movie(
            Mode::NotLooping,
            details(1920, 1080, 450, false),
            &first,
            &intro_seen,
            false
        ));
        assert!(!should_skip_movie(
            Mode::NotLooping,
            details(1920, 1080, 4108, false),
            &first,
            &intro_seen,
            true
        ));
        // Even if the intro never ran, entering the 3D world protects in-world TVs.
        let fresh_intro = AtomicBool::new(false);
        assert!(!should_skip_movie(
            Mode::NotLooping,
            details(1920, 1080, 1350, false),
            &first,
            &fresh_intro,
            true
        ));

        // BT.709 limited-range YCbCr -> RGB verification: (0,0,0) is bright green, (16,128,128) is pure black.
        let yuv_to_rgb = |y: u8, cb: u8, cr: u8| -> (f32, f32, f32) {
            let yf = ((y as f32 - 16.0) / 219.0).max(0.0);
            let cbf = (cb as f32 - 128.0) / 224.0;
            let crf = (cr as f32 - 128.0) / 224.0;
            let r = (yf + 1.5748 * crf).clamp(0.0, 1.0);
            let g = (yf - 0.1873 * cbf - 0.4681 * crf).clamp(0.0, 1.0);
            let b = (yf + 1.8556 * cbf).clamp(0.0, 1.0);
            (r, g, b)
        };
        let zeroed = yuv_to_rgb(0, 0, 0);
        assert!(
            zeroed.1 > 0.35 && zeroed.0 == 0.0 && zeroed.2 == 0.0,
            "zeroed YUV decodes bright green: {zeroed:?}"
        );
        let black = yuv_to_rgb(YUV_BLACK_Y, YUV_BLACK_CHROMA, YUV_BLACK_CHROMA);
        assert_eq!(black, (0.0, 0.0, 0.0));
    }
}
