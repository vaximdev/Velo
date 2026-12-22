//! AMD FSR in place of the title's FidelityFX upscaler: the second answer
//! of [`crate::dlss`], whose four entry points pass a context made for FSR
//! here. The title's descriptions are FidelityFX's public API, the same
//! structures AMD's PC runtime takes ([`crate::ffx`]), so FSR is the title's
//! own calls passed on with what names the console replaced by the host's:
//! the backend description, the command list and the resources.
//!
//! The runtime picks the newest upscaler the card has (FSR 4 on the AMD
//! cards that have it, else FSR 3.1); [`version`] says which.
//!
//! The third answer of [`crate::dlss`], DittoSR, is the same path on its
//! own runtime ([`ffx::Library::Ditto`]): a context remembers the runtime
//! that made it, and its queries and dispatches go to that one.
//!
//! AMD's documents ask that every input be readable by a compute shader
//! when the dispatch is recorded, and the output writable
//! (`super-resolution-upscaler.md`, "Input resources"). A title texture's
//! host texture is driven by enhanced barriers alone (`crate::barriers`),
//! and is in the layout the title's barriers leave it in: the state the
//! title states in the description. So each resource is stated as the
//! title states it where that holds the read or unordered access the
//! runtime needs; one stated without (the title's reactive and
//! transparency masks, left as its mask pass wrote them,
//! `gctx_ffx_dispatch_pass_q`) is moved for the
//! dispatch and back by a transition of the title's kind
//! ([`crate::barriers::title_transition`]). Not known, the SDK having no
//! backend source: whether the runtime records barriers of its own on what
//! it is handed.

use crate::barriers;
use crate::cardzones;
use crate::cardzones::AFTER_UPSCALER;
use crate::dlss;
use crate::dlssfg;
use crate::dlssfg::Dispatched;
use crate::host;
use crate::list;
use crate::mv_flicker;
use crate::resource;
use crate::sharpen;
use std::array;
use std::env;
use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::Interface;

use crate::ffx::{self, Header};
use crate::object::This;

/// `ffxCreateContextDescUpscale`.
#[repr(C)]
#[derive(Clone, Copy)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    message: Option<Message>,
}

/// `ffxCreateContextDescUpscaleVersion`: the version of the headers the
/// descriptions' layout is from.
#[repr(C)]
struct UpscaleVersion {
    header: Header,
    version: u32,
}

/// `ffxApiMessage`.
type Message = unsafe extern "C" fn(kind: u32, text: *const u16);

/// `ffxDispatchDescUpscale` (its booleans as bytes, as the title writes
/// them).
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    /// Colour, depth, motion vectors, exposure, reactive, transparency and
    /// composition, output.
    resources: [ffx::Resource; 7],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    render: [u32; 2],
    upscale: [u32; 2],
    sharpen: u8,
    sharpness: f32,
    frame_ms: f32,
    pre_exposure: f32,
    reset: u8,
    planes: [f32; 2],
    fov: f32,
    meters: f32,
    flags: u32,
}

const _: () = {
    assert!(mem::size_of::<ffx::Resource>() == 0x30);
    assert!(mem::size_of::<CreateUpscale>() == 0x30);
    assert!(std::mem::offset_of!(DispatchUpscale, jitter) == 0x168);
    assert!(std::mem::offset_of!(DispatchUpscale, sharpness) == 0x18C);
    assert!(std::mem::offset_of!(DispatchUpscale, reset) == 0x198);
    assert!(mem::size_of::<DispatchUpscale>() == 0x1B0);
};

const OUTPUT: usize = 6;
/// The inputs the dispatch cannot do without: colour, depth, motion
/// vectors.
const REQUIRED: [usize; 3] = [0, 1, 2];

/// `FFX_UPSCALE_ENABLE_*` create flags the frame generation is told.
const HDR: u32 = 1 << 0;
const DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const MV_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;

/// FSR's optional automatic exposure adjustment.
const AUTO_EXPOSURE: u32 = 1 << 5;

static WITHOUT_AUTO_EXPOSURE: OnceLock<bool> = OnceLock::new();
static PRE_EXPOSURE: OnceLock<Option<f32>> = OnceLock::new();

fn parse_without_auto_exposure(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn without_auto_exposure() -> bool {
    *WITHOUT_AUTO_EXPOSURE.get_or_init(|| {
        parse_without_auto_exposure(env::var("VELO_FSR_AUTO_EXPOSURE").ok().as_deref())
    })
}

fn parse_pre_exposure(value: Option<&str>) -> Option<f32> {
    value?
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
}

fn pre_exposure_override() -> Option<f32> {
    *PRE_EXPOSURE
        .get_or_init(|| parse_pre_exposure(env::var("VELO_FSR_PRE_EXPOSURE").ok().as_deref()))
}

/// Each runtime's answer ([`ffx::Library`]), at the first ask.
static PREPARED: [OnceLock<Result<String, String>>; 2] = [const { OnceLock::new() }; 2];

/// Makes a runtime ready ([`crate::ffx::prepare`]) and checks that it
/// offers an upscaler on the host device. Ok: the line to print; Err: why
/// it is not used.
pub fn prepare(library: ffx::Library) -> Result<String, String> {
    PREPARED[library as usize]
        .get_or_init(|| {
            let text_line = ffx::prepare(library)?;
            if ffx::versions(library, ffx::CREATE_UPSCALE).is_empty() {
                return Err(format!(
                    "the FidelityFX runtime offers no upscaler on this device ({text_line})"
                ));
            }
            Ok(text_line)
        })
        .clone()
}

/// The runtime can answer: [`prepare`] found it and an upscaler.
pub fn ready(library: ffx::Library) -> bool {
    PREPARED[library as usize].get().is_some_and(Result::is_ok)
}

/// The version the last context made runs, as the runtime names it.
static RUNNING: [Mutex<Option<String>>; 2] = [const { Mutex::new(None) }; 2];

/// The version that answers: the one the last context made runs, else the
/// newest the runtime offers (the one it picks).
pub fn version(library: ffx::Library) -> Option<String> {
    let running = RUNNING[library as usize]
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    running.or_else(|| {
        if ready(library) {
            ffx::versions(library, ffx::CREATE_UPSCALE)
                .into_iter()
                .next()
                .map(|item| item.1)
        } else {
            None
        }
    })
}

/// The runtime's context. Destroyed when the last share goes: the title's
/// context's, and each host list's that recorded a dispatch of it
/// ([`crate::host::HostList::hold`]), let go once it has run: the runtime
/// releases its resources at once.
struct Runtime {
    /// The runtime that made it.
    library: ffx::Library,
    /// One caller at a time (`crate::ffx::Api`).
    context: Mutex<Upscaler>,
}

// Only a successful dispatch can consume a pending reset. Keep it per
// context and order it with dispatch under the existing runtime lock.
struct Upscaler {
    handle: ffx::Context,
    gap: bool,
}

impl Upscaler {
    fn record(
        &mut self,
        requested: bool,
        dispatch: impl FnOnce(&mut ffx::Context, bool) -> u32,
    ) -> (u32, bool) {
        let reset = requested || self.gap;
        let result = dispatch(&mut self.handle, reset);
        self.gap = result != ffx::OK;
        (result, reset)
    }
}

impl Runtime {
    fn missed(&self) {
        self.context
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .gap = true;
    }
}

// SAFETY: the runtime's handle, used under its lock.
unsafe impl Send for Runtime {}
// SAFETY: as above.
unsafe impl Sync for Runtime {}

impl Drop for Runtime {
    fn drop(&mut self) {
        let Some(api) = ffx::api(self.library) else {
            return;
        };
        let context = self
            .context
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        // SAFETY: a context the runtime made, used by nothing still to run.
        let result = unsafe { (api.destroy)(&mut context.handle, ptr::null()) };
        if result != ffx::OK {
            tracing::warn!(
                result,
                upscaler = self.library.name(),
                "upscaler: a FidelityFX context could not be destroyed"
            );
        }
        DESTROYED.fetch_add(1, Relaxed);
    }
}

/// The FSR side of a context the title made: the runtime's, if it made one.
pub(crate) struct Context {
    runtime: Option<Arc<Runtime>>,
}

/// Since the start: contexts made and destroyed, and refused.
static CREATED: AtomicU64 = AtomicU64::new(0);
static DESTROYED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
/// Since the last report: dispatches recorded, failed, and with nothing
/// recorded (no host list, resource or context).
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

/// The runtime's messages, the first 50.
unsafe extern "C" fn message(kind: u32, text: *const u16) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if text.is_null() || SAID.fetch_add(1, Relaxed) >= 50 {
        return;
    }
    let mut length = 0;
    // SAFETY: the runtime passes a terminated string, valid for the call.
    while unsafe { text.add(length).read() } != 0 {
        length += 1;
    }
    // SAFETY: `len` characters, read above.
    let text = String::from_utf16_lossy(unsafe { slice::from_raw_parts(text, length) });
    let kind = if kind == 0 { "error" } else { "warning" };
    tracing::warn!(
        kind,
        "upscaler: the FidelityFX runtime says: {}",
        text.trim_end()
    );
}

/// The version description in the chain of the title's creation, if it has
/// one.
fn title_version(descriptor: *const u8) -> Option<u32> {
    // SAFETY: the title's description, its header first.
    let mut following = unsafe { descriptor.cast::<Header>().read_unaligned() }.next;
    // (The title chains two: its console backend's and the version.)
    for _ in 0..8 {
        if following.is_null() {
            return None;
        }
        // SAFETY: a description of the title's chain.
        let header = unsafe { following.read_unaligned() };
        if header.kind == ffx::CREATE_UPSCALE_VERSION {
            // SAFETY: `ffxCreateContextDescUpscaleVersion`.
            return Some(unsafe { following.cast::<UpscaleVersion>().read_unaligned() }.version);
        }
        following = header.next;
    }
    None
}

/// The title's `ffxCreateContextDescUpscale` made on the PC runtime: its
/// flags and sizes, its version description, the host device's backend in
/// place of its console's, and a message callback of ours (the title gives
/// none). Returns the context and the runtime's result; a refused context
/// has no runtime, and its dispatches record nothing.
pub(crate) fn create(library: ffx::Library, descriptor: *const u8) -> (Context, u32) {
    let _zone = velo_tracy::zone!("upscaler: FidelityFX context");
    let name = library.name();
    // SAFETY: the title's description of this type.
    let title = unsafe { descriptor.cast::<CreateUpscale>().read_unaligned() };
    let refused = |why: &str, result: u32| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::error!(
            result,
            "{name}: the title's upscaler context was not made: {why}; its dispatches record nothing and the output \
             keeps what it had"
        );
        (
            Context { runtime: None },
            if result == ffx::OK {
                ffx::ERROR
            } else {
                result
            },
        )
    };
    let Some(api) = ffx::api(library) else {
        return refused("no FidelityFX runtime", ffx::ERROR);
    };
    if ffx::device_removed() {
        return refused("the host device is removed", ffx::ERROR);
    }
    let Some(mut backend) = ffx::backend() else {
        return refused("no host device", ffx::ERROR);
    };
    let version = title_version(descriptor);
    let mut version_descriptor = UpscaleVersion {
        header: Header::new(ffx::CREATE_UPSCALE_VERSION),
        version: version.unwrap_or(0),
    };
    let flags = if library == ffx::Library::Amd && without_auto_exposure() {
        title.flags & !AUTO_EXPOSURE
    } else {
        title.flags
    };
    let offered = if library == ffx::Library::Amd {
        ffx::versions(library, ffx::CREATE_UPSCALE)
    } else {
        Vec::new()
    };
    let mut context: ffx::Context = ptr::null_mut();
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the upscaler's FidelityFX context is made");
    let mut result = ffx::ERROR;
    // FSR 3.1 fallback where the runtime's default pick (e.g. FSR 4) is refused.
    for pick in ffx::attempts(&offered, None) {
        let mut over = ffx::OverrideVersion {
            header: Header::new(ffx::OVERRIDE_VERSION),
            version_id: pick.unwrap_or(0),
        };
        let mut later: *mut Header = if pick.is_some() {
            &mut over.header
        } else {
            ptr::null_mut()
        };
        if version.is_some() {
            version_descriptor.header.next = later;
            later = &mut version_descriptor.header;
        }
        backend.header.next = later;
        let mut create = CreateUpscale {
            header: Header {
                kind: ffx::CREATE_UPSCALE,
                next: &mut backend.header,
            },
            flags,
            max_render: title.max_render,
            max_upscale: title.max_upscale,
            message: Some(message as Message),
        };
        context = ptr::null_mut();
        // SAFETY: the runtime's call with a chain of our descriptions, alive
        // for the call.
        result = unsafe { (api.create)(&mut context, &mut create.header, ptr::null()) };
        if result == ffx::OK && !context.is_null() {
            break;
        }
        tracing::warn!(result, version = ?pick, "{name}: the runtime refused this upscaler version");
    }
    memory("right after the upscaler's FidelityFX context is made");
    if result != ffx::OK || context.is_null() {
        return refused("the runtime refused it", result);
    }
    CREATED.fetch_add(1, Relaxed);
    let running = ffx::provider(library, &mut context);
    tracing::info!(
        flags = format_args!("{flags:#x}"),
        title_flags = format_args!("{:#x}", title.flags),
        auto_exposure = flags & AUTO_EXPOSURE != 0,
        pre_exposure = if library == ffx::Library::Amd {
            pre_exposure_override()
        } else {
            None
        },
        max_render = format_args!("{}x{}", title.max_render[0], title.max_render[1]),
        max_upscale = format_args!("{}x{}", title.max_upscale[0], title.max_upscale[1]),
        headers = version.map_or("none".to_owned(), |v| format!(
            "{}.{}.{}",
            v >> 22,
            (v >> 12) & 0x3FF,
            v & 0xFFF
        )),
        runs = running.as_deref().unwrap_or("?"),
        "{name}: the title's upscaler context made"
    );
    *RUNNING[library as usize]
        .lock()
        .unwrap_or_else(|this_error| this_error.into_inner()) = running;
    let upscaler = Upscaler {
        handle: context,
        gap: false,
    };
    (
        Context {
            runtime: Some(Arc::new(Runtime {
                library,
                context: Mutex::new(upscaler),
            })),
        },
        ffx::OK,
    )
}

/// `ffxQuery` on an FSR context: the jitter phase count, jitter offset and
/// memory queries passed to the runtime on its context, with no chain (each
/// is a header, plain values and out pointers into the title's memory).
/// None: not passed (no runtime context, or another query), for
/// [`crate::dlss::query`] to answer.
pub(crate) fn query(ctx: &Context, descriptor: *mut u8) -> Option<u32> {
    let runtime = ctx.runtime.as_ref()?;
    let api = ffx::api(runtime.library)?;
    // SAFETY: the title's description, its header first.
    let category = unsafe { descriptor.cast::<Header>().read_unaligned() }.kind;
    let size = match category {
        ffx::QUERY_UPSCALE_JITTER_PHASE_COUNT => 0x20,
        ffx::QUERY_UPSCALE_JITTER_OFFSET => 0x28,
        ffx::QUERY_UPSCALE_GPU_MEMORY => 0x18,
        _ => return None,
    };
    let mut duplicate = [0u64; 5];
    // SAFETY: the title's description of `size` bytes, into ours of 40.
    unsafe {
        ptr::copy_nonoverlapping(
            descriptor.cast_const(),
            duplicate.as_mut_ptr().cast::<u8>(),
            size,
        )
    };
    duplicate[1] = 0;
    let mut context = runtime
        .context
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // SAFETY: the runtime's context and a description of the type it names.
    Some(unsafe { (api.query)(&mut context.handle, duplicate.as_mut_ptr().cast()) })
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result,
            "upscaler (FidelityFX): a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// What the card's time in a dispatch of `library`'s upscaler goes under
/// (`crate::cardzones`).
pub(crate) fn card_name(library: ffx::Library) -> &'static str {
    match library {
        ffx::Library::Amd => "layer: FSR upscaling",
        ffx::Library::Ditto => "layer: DittoSR upscaling",
    }
}

/// `ffxDispatch` on an FSR context: the title's description recorded by the
/// runtime into the title's host list where the dispatch stands, with the
/// host list and host resources in place of the title's (each described as
/// the host texture is, the runtime's views being made of it), and the
/// layer's sharpening ([`crate::sharpen`]; the title asks none).
struct PreparedResources<T> {
    host: [Option<T>; 7],
    /// Transitions to undo after `api.dispatch`: `(slot, from_legacy, to_legacy)`.
    moved: Vec<(usize, u32, u32)>,
    /// `FfxApiResourceState` reported to FidelityFX for each slot.
    stated: [u32; 7],
}

/// Prepares the 7 FidelityFX upscale slots in sound barrier order:
/// - Non-alias resources needing a layout change transition before `resolve`
///   (`list::uses`), matching `dlss::reactive_input`.
/// - Format-aliased inputs resolve first while their untracked placed host
///   copy sits in `LAYOUT_COMMON`, then transition strictly `COMMON (0) ->
///   COMPUTE_READ (0x40)` (never using the producer's title state) and report
///   `STATE_COMPUTE_READ` so FidelityFX issues no legacy barriers on them.
fn prepare_dispatch_resources<T>(
    named: [usize; 7],
    title_states: [u32; 7],
    is_alias: [bool; 7],
    has_host_side: impl Fn(usize) -> bool,
    mut transition: impl FnMut(usize, u32, u32),
    mut resolve: impl FnMut(usize) -> Option<T>,
) -> PreparedResources<T> {
    let needs = |number: usize| {
        if number == OUTPUT {
            ffx::STATE_UNORDERED_ACCESS
        } else {
            ffx::STATE_COMPUTE_READ
        }
    };
    let mut host: [Option<T>; 7] = array::from_fn(|_| None);
    let mut moved: Vec<(usize, u32, u32)> = Vec::new();
    let mut stated = title_states;

    for index in 0..7 {
        if is_alias[index] {
            continue;
        }
        let need = needs(index);
        if has_host_side(index) && title_states[index] & need == 0 {
            let origin = ffx::legacy_state(title_states[index]);
            let destination = ffx::legacy_state(need);
            if !moved
                .iter()
                .any(|&(item, _, _)| named[item] == named[index])
            {
                transition(index, origin, destination);
                moved.push((index, origin, destination));
            }
            stated[index] = need;
        }
        host[index] = resolve(index);
    }

    for index in 0..7 {
        if !is_alias[index] {
            continue;
        }
        host[index] = resolve(index);
        if host[index].is_some() {
            let need = needs(index);
            let destination = ffx::legacy_state(need);
            if !moved
                .iter()
                .any(|&(item, _, _)| named[item] == named[index])
            {
                transition(index, 0, destination);
                moved.push((index, 0, destination));
            }
            stated[index] = need;
        }
    }

    PreparedResources {
        host,
        moved,
        stated,
    }
}

pub(crate) fn dispatch(
    ctx: &Context,
    context_flags: u32,
    descriptor: *const u8,
    title_list: This,
    force_reset_gen: u64,
) -> u32 {
    let _zone = velo_tracy::zone!("upscaler: FSR dispatch");
    // SAFETY: the title's description of this type.
    let title = unsafe { descriptor.cast::<DispatchUpscale>().read_unaligned() };
    let mut code = ffx::ERROR;
    let mut ran = false;
    list::with_state(title_list, |list, current_state| {
        ran = true;
        // A refused context can still receive dispatches. Resolve the list
        // first so its miss is attached to the correct deferred recording.
        let Some(runtime) = ctx.runtime.as_ref() else {
            SKIPPED.fetch_add(1, Relaxed);
            dlssfg::missed_upscale(Some(title_list));
            return;
        };
        let Some(api) = ffx::api(runtime.library) else {
            runtime.missed();
            SKIPPED.fetch_add(1, Relaxed);
            dlssfg::missed_upscale(Some(title_list));
            return;
        };
        // Time the dispatch as its own zone in the `VELO_CARD_TIMES` sums.
        cardzones::own(list, "layer: upscaler (FSR)");
        let named = title
            .resources
            .map(|this_resource| this_resource.resource as This);
        let aliases: [Option<This>; 7] = array::from_fn(|i| {
            (i != OUTPUT)
                .then(|| resource::alias_of(named[i]))
                .flatten()
        });
        let prepared = prepare_dispatch_resources(
            named.map(|this_named| this_named as usize),
            title.resources.map(|this_resource| this_resource.state),
            aliases.map(|aliase| aliase.is_some()),
            |i| !named[i].is_null() && resource::host_side(named[i]).is_some(),
            |i, origin, destination| {
                barriers::title_transition(list, named[i] as usize, u32::MAX, origin, destination)
            },
            |i| match i {
                OUTPUT => dlss::output_resource(list, named[i]),
                _ => dlss::resolved_input(list, named[i], aliases[i]),
            },
        );
        let missing: Vec<usize> = REQUIRED
            .into_iter()
            .chain([OUTPUT])
            .filter(|&item| prepared.host[item].is_none())
            .collect();
        let mut result = None;
        if missing.is_empty() {
            let mut this_title = title;
            this_title.header.next = ptr::null_mut();
            this_title.command_list = list.list.as_raw();
            for (index, resource) in this_title.resources.iter_mut().enumerate() {
                *resource = match prepared.host[index] {
                    Some(h) => ffx::resource(h, prepared.stated[index]),
                    None => ffx::Resource::NONE,
                };
            }
            cardzones::own(list, card_name(runtime.library));
            let sharpness = sharpen::strength();
            this_title.sharpen = u8::from(sharpness > 0.0);
            this_title.sharpness = sharpness;
            if runtime.library == ffx::Library::Amd
                && let Some(pre_exposure) = pre_exposure_override()
            {
                this_title.pre_exposure = pre_exposure;
            }
            barriers::flush(list);
            let mut context = runtime
                .context
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            result = Some(context.record(
                title.reset != 0 || force_reset_gen != 0,
                |raw_handle, reset| {
                    this_title.reset = u8::from(reset);
                    // SAFETY: the runtime's context, an open host list and live host resources.
                    list.foreign(|| unsafe { (api.dispatch)(raw_handle, &this_title.header) })
                },
            ));
        } else {
            runtime.missed();
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    missing = ?missing,
                    "upscaler (FidelityFX): a dispatch recorded nothing; a resource the title named (by its place: colour 0, depth 1, \
                     motion vectors 2, output 6) has no host copy, and the output keeps what it had (said once; counted)"
                );
            }
        }
        if mv_flicker::enabled() && matches!(result, Some((ffx::OK, _))) {
            mv_flicker::inspect_hdr(
                list,
                current_state,
                prepared.host[0],
                prepared.host[OUTPUT],
                title.render,
                title.upscale,
                context_flags & HDR != 0,
            );
        }
        for &(item, origin, destination) in prepared.moved.iter().rev() {
            barriers::title_transition(list, named[item] as usize, u32::MAX, destination, origin);
        }
        let Some((result, reset)) = result else {
            dlssfg::missed_upscale(Some(title_list));
            cardzones::own(list, AFTER_UPSCALER);
            return;
        };
        // The runtime left the list in a state of its own.
        current_state.after_foreign(list);
        // The list's run needs the context: destroyed only after it.
        list.hold(Box::new(runtime.clone()));
        if result != ffx::OK {
            dlssfg::missed_upscale(Some(title_list));
            once_failed("dispatching", result);
            cardzones::own(list, AFTER_UPSCALER);
            return;
        }
        EVALUATED.fetch_add(1, Relaxed);
        if reset {
            dlss::note_fsr_reset(force_reset_gen);
        }
        code = ffx::OK;
        // The frame's depth, motion vectors and camera, for the frame
        // generated at its present.
        dlssfg::dispatched(
            list,
            title_list,
            &Dispatched {
                depth: named[1],
                vectors: named[2],
                render: title.render,
                upscale: title.upscale,
                vectors_scale: title.vectors_scale,
                jitter: title.jitter,
                reset,
                planes: title.planes,
                fov: title.fov,
                depth_inverted: context_flags & DEPTH_INVERTED != 0,
                vectors_jittered: context_flags & MV_JITTERED != 0,
                vectors_at_output: context_flags & DISPLAY_RESOLUTION_MV != 0,
                synced_view: None,
            },
        );
        cardzones::own(list, AFTER_UPSCALER);
    });
    if !ran {
        if let Some(runtime) = &ctx.runtime {
            runtime.missed();
        }
        dlssfg::missed_upscale(None);
        SKIPPED.fetch_add(1, Relaxed);
    }
    code
}

/// The FSR part of the upscaler's report line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |atomic_u64: &AtomicU64| atomic_u64.swap(0, Relaxed) as f64 / frames;
    format!(
        "FidelityFX (FSR, DittoSR) {:.2} dispatched, {:.2} failed, {:.2} with nothing recorded (no host list, resource or context); since \
         the start {} contexts made, {} destroyed, {} refused",
        per(&EVALUATED),
        per(&FAILED),
        per(&SKIPPED),
        CREATED.load(Relaxed),
        DESTROYED.load(Relaxed),
        REFUSED.load(Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::{Mutex, Runtime, Upscaler, ffx, parse_pre_exposure, parse_without_auto_exposure};
    use std::mem::ManuallyDrop;
    use std::ptr;

    fn test_runtime() -> ManuallyDrop<Runtime> {
        ManuallyDrop::new(Runtime {
            library: ffx::Library::Amd,
            context: Mutex::new(Upscaler {
                handle: ptr::null_mut(),
                gap: false,
            }),
        })
    }

    fn test_step(runtime: &Runtime, requested: bool, result: u32) -> bool {
        let mut observed = None;
        let (code, reset) = runtime
            .context
            .lock()
            .unwrap()
            .record(requested, |_, flag| {
                observed = Some(flag);
                result
            });
        assert_eq!(code, result);
        assert_eq!(observed, Some(reset));
        reset
    }

    #[test]
    fn only_a_successful_dispatch_consumes_a_gap() {
        let test_runtime_result = test_runtime();
        let result = test_runtime();
        assert!(!test_step(&test_runtime_result, false, ffx::OK));
        test_runtime_result.missed();
        assert!(!test_step(&result, false, ffx::OK));
        assert!(test_step(&test_runtime_result, false, ffx::ERROR));
        assert!(test_step(&test_runtime_result, false, ffx::ERROR));
        assert!(test_step(&test_runtime_result, false, ffx::OK));
        assert!(!test_step(&test_runtime_result, false, ffx::OK));
        assert!(!test_step(&test_runtime_result, false, ffx::ERROR));
        assert!(test_step(&test_runtime_result, false, ffx::OK));
        assert!(test_step(&test_runtime_result, true, ffx::OK));
        assert!(!test_step(&test_runtime_result, false, ffx::OK));
    }

    #[test]
    fn a_failed_title_reset_is_retried_on_the_next_success() {
        let context = test_runtime();
        assert!(test_step(&context, true, ffx::ERROR));
        assert!(test_step(&context, false, ffx::OK));
        assert!(!test_step(&context, false, ffx::OK));
    }

    #[test]
    fn auto_exposure_override_only_disables_explicitly() {
        assert!(!parse_without_auto_exposure(None));
        assert!(!parse_without_auto_exposure(Some("1")));
        assert!(!parse_without_auto_exposure(Some("on")));
        assert!(!parse_without_auto_exposure(Some(" true ")));
        assert!(parse_without_auto_exposure(Some("0")));
        assert!(parse_without_auto_exposure(Some(" off ")));
        assert!(parse_without_auto_exposure(Some("FALSE")));
        assert!(parse_without_auto_exposure(Some("no")));
    }

    #[test]
    fn pre_exposure_override_accepts_only_positive_finite_floats() {
        assert_eq!(parse_pre_exposure(None), None);
        assert_eq!(parse_pre_exposure(Some("0.25")), Some(0.25));
        assert_eq!(parse_pre_exposure(Some(" 1.0 ")), Some(1.0));
        assert_eq!(parse_pre_exposure(Some("0")), None);
        assert_eq!(parse_pre_exposure(Some("-0.25")), None);
        assert_eq!(parse_pre_exposure(Some("NaN")), None);
        assert_eq!(parse_pre_exposure(Some("inf")), None);
        assert_eq!(parse_pre_exposure(Some("invalid")), None);
    }

    #[test]
    fn prepare_dispatch_resources_orders_non_alias_and_isolates_alias_common_barriers() {
        use super::{OUTPUT, prepare_dispatch_resources};

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Event {
            Transition(usize, u32, u32),
            Resolve(usize),
        }
        use Event::*;

        let named = [10, 11, 12, 0, 14, 15, 16];
        // slot 0: aliased colour in RENDER_TARGET (1 << 8)
        // slot 1: non-alias depth already COMPUTE_READ (1 << 2)
        // slot 2: non-alias motion vectors in UNORDERED_ACCESS (1 << 1)
        // slot 3: null exposure
        // slot 4: aliased reactive mask in COMPUTE_READ (1 << 2) — still COMMON on placed copy
        // slot 5: aliased transparency mask with missing host copy
        // slot 6: output in RENDER_TARGET (1 << 8)
        let states = [
            1 << 8,
            ffx::STATE_COMPUTE_READ,
            ffx::STATE_UNORDERED_ACCESS,
            0,
            ffx::STATE_COMPUTE_READ,
            1 << 8,
            1 << 8,
        ];
        let aliases = [true, false, false, false, true, true, false];
        let events = std::cell::RefCell::new(Vec::new());

        let prepared = prepare_dispatch_resources(
            named,
            states,
            aliases,
            |i| named[i] != 0 && i != 5,
            |i, origin, destination| events.borrow_mut().push(Transition(i, origin, destination)),
            |i| {
                events.borrow_mut().push(Resolve(i));
                (named[i] != 0 && i != 5).then_some(named[i])
            },
        );

        assert_eq!(
            events.into_inner(),
            vec![
                // Pass 1 (non-aliases): transition precedes resolve
                Resolve(1),
                Transition(2, 0x8, 0x40),
                Resolve(2),
                Resolve(3),
                Transition(OUTPUT, 0x4, 0x8),
                Resolve(OUTPUT),
                // Pass 2 (aliases): resolve precedes COMMON (0) -> COMPUTE_READ (0x40)
                Resolve(0),
                Transition(0, 0, 0x40),
                Resolve(4),
                Transition(4, 0, 0x40),
                Resolve(5),
            ]
        );
        assert_eq!(
            prepared.moved,
            vec![
                (2, 0x8, 0x40),
                (OUTPUT, 0x4, 0x8),
                (0, 0, 0x40),
                (4, 0, 0x40)
            ]
        );
        assert_eq!(prepared.stated[0], ffx::STATE_COMPUTE_READ);
        assert_eq!(prepared.stated[1], ffx::STATE_COMPUTE_READ);
        assert_eq!(prepared.stated[2], ffx::STATE_COMPUTE_READ);
        assert_eq!(prepared.stated[4], ffx::STATE_COMPUTE_READ);
        assert_eq!(prepared.stated[OUTPUT], ffx::STATE_UNORDERED_ACCESS);
    }

    #[test]
    fn prepare_dispatch_resources_deduplicates_identical_resource_transitions() {
        use super::prepare_dispatch_resources;

        let named = [20, 20, 30, 30, 0, 0, 40];
        let states = [
            1 << 8,
            1 << 8,
            1 << 8,
            1 << 8,
            0,
            0,
            ffx::STATE_UNORDERED_ACCESS,
        ];
        let aliases = [false, false, true, true, false, false, false];
        let mut transitions = Vec::new();

        let prepared = prepare_dispatch_resources(
            named,
            states,
            aliases,
            |i| named[i] != 0,
            |i, origin, destination| transitions.push((i, origin, destination)),
            |i| (named[i] != 0).then_some(named[i]),
        );

        assert_eq!(transitions, vec![(0, 0x4, 0x40), (2, 0, 0x40)]);
        assert_eq!(prepared.moved, vec![(0, 0x4, 0x40), (2, 0, 0x40)]);
        assert_eq!(prepared.stated[0], ffx::STATE_COMPUTE_READ);
        assert_eq!(prepared.stated[1], ffx::STATE_COMPUTE_READ);
        assert_eq!(prepared.stated[2], ffx::STATE_COMPUTE_READ);
        assert_eq!(prepared.stated[3], ffx::STATE_COMPUTE_READ);
    }
}
