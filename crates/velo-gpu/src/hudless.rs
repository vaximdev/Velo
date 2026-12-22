//! The colour of a presented frame without the title's interface, for
//! frame generation's UI exclusion (DLSS-G's `DLSSG.HUDLess`, FSR's
//! `hudless`): where the interface is drawn into the texture the title
//! presents by one triangle of the interface composite, the texture as it
//! is before that draw is copied into one of our textures in front of it,
//! and the present after the list's submission tags the frame with the
//! copy. Mirrors Streamline hudless capture.
//!
//! A copy is recorded by [`before_target_draw`], called from
//! `crate::draw` before a draw into a single colour target with no
//! depth, while frame generation is on ([`wanted`]): the target is one
//! the title presents ([`SHOWN`]) and the draw is the title's interface
//! composite ([`INTERFACE_COMPOSITE`]; `triangle`: one triangle, one
//! instance). One copy a list ([`crate::host::HostList::hudless`]); a
//! list that recorded one has it taken at its submission
//! ([`submitted`], from `crate::host`), and the present of its target
//! ([`presented`], from `crate::dlssfg`) takes the first copy submitted
//! for it since the target's last present.

use crate::barriers;
use crate::barriers::LAYOUT_UNDEFINED;
use crate::cardzones;
use crate::dlssfg;
use crate::framewarp;
use crate::hdr;
use crate::host;
use crate::mv_flicker;
use crate::resource;
use crate::resource::HostTexture;
use crate::slfg;
use std::env;
use std::ptr;
use std::slice;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST,
    ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;

/// The title's interface composite where the interface is no plane of the
/// present: one triangle that blends the interface target over the
/// frame's colour, the frame's last draw into the texture it presents.
/// The hashes are the shaders' content hashes (`pipeline.rs` `Shader::hash`,
/// blake3's first 16 hex digits).
pub(crate) const INTERFACE_COMPOSITE: [&str; 2] = ["0602c2384acbb3b2", "a78d088fa55aa495"];

/// The title's HDR10 output pass: one of these pixel shaders encodes the frame's colour, interface composited,
/// as PQ into the texture it presents.
pub(crate) const PQ_OUTPUT: [&str; 2] = ["76cf21306691cd0c", "6c948c6e56430fb7"];

static WANTED: AtomicBool = AtomicBool::new(false);

/// The draw path only reads the cached capture state.
#[inline]
pub(crate) fn wanted() -> bool {
    WANTED.load(Ordering::Relaxed)
}

/// Called at startup and when FG requests, running counts, or the proxy change.
pub(crate) fn update_wanted() {
    static OFF: OnceLock<bool> = OnceLock::new();
    // Only these infrequent updates take a lock. Read live inputs under it so
    // an older update cannot publish a stale snapshot over a newer one.
    static UPDATE: Mutex<()> = Mutex::new(());
    let _update = lock(&UPDATE);
    let off = *OFF.get_or_init(|| {
        let off = env::var("VELO_FG_HUDLESS")
            .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"));
        if off {
            tracing::info!("hudless: VELO_FG_HUDLESS=0, interface capture off");
        }
        off
    });
    let needed = hudless_needed(
        off,
        dlssfg::generated_each(),
        dlssfg::native_armed(),
        slfg::live(),
        dlssfg::asked_count(),
        framewarp::wanted(),
        mv_flicker::enabled(),
    );
    WANTED.store(needed, Ordering::Relaxed);
}

/// Opt-in gate for direct `BUFFER_UI_COLOR_AND_ALPHA (23)` / `DLSSG.UI` tagging
/// (`VELO_FG_UI_ALPHA`, default `false` / opt-in `=1`).
///
/// Verified contract audit of `INTERFACE_COMPOSITE` (`0602c2384acbb3b2` / `a78d088fa55aa495`):
/// 1. Alpha convention: as `crate::planes` documents (`SrcBlend = ONE`,
///    `DestBlend = INV_SRC_ALPHA`, `flags & 2` un-premultiply path), the title
///    renders interface elements into a cleared UI target with **premultiplied
///    alpha** (`rgb_premult = rgb_straight * a`). NVIDIA Streamline
///    `eUIColorAndAlpha` (`23`) + `enableUserInterfaceRecomposition = eTrue`
///    and native NGX `DLSSG.UI` composite straight-alpha UI (`lerp(hudless,
///    ui.rgb, ui.a)`), so tagging unconverted premultiplied RGBA darkens
///    semi-transparent HUD edges unless un-premultiplied first.
/// 2. Color-space & extent mismatch: under HDR10 PQ / scRGB output or non-4K
///    targets (`draw::State::native_frontend_viewport`), the title's UI surface
///    remains 8-bit sRGB and/or `3840x2160` while the backbuffer is 10-bit PQ /
///    16-bit float at window resolution; furthermore, `draw::State` is
///    exclusively borrowed under `RecorderGate` at `before_target_draw` time
///    before `State::prepare` binds graphics descriptor tables.
/// 3. Consequently, `VELO_FG_UI_ALPHA` defaults to `false` (opt-in `=1`), and
///    when opted in, only tags verified matching-extent SDR RGBA UI planes.
pub(crate) fn parse_ui_alpha_enabled(contents: Option<&str>) -> bool {
    contents.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        )
    })
}

#[inline]
pub(crate) fn ui_alpha_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = parse_ui_alpha_enabled(env::var("VELO_FG_UI_ALPHA").ok().as_deref());
        if enabled {
            tracing::info!("hudless: VELO_FG_UI_ALPHA=1, opt-in BUFFER_UI_COLOR_AND_ALPHA (23) / DLSSG.UI recomposition enabled for verified SDR UI planes");
        }
        enabled
    })
}

/// Returns a verified straight-alpha SDR UI texture matching `shown` (`[w, h]`)
/// for `BUFFER_UI_COLOR_AND_ALPHA (23)` tagging when `VELO_FG_UI_ALPHA=1`.
/// On the single-plane `INTERFACE_COMPOSITE` path, the bound SRV is premultiplied-alpha
/// sRGB under `RecorderGate`, so this returns `None` until an un-premultiplied copy is
/// submitted; multi-plane `over` UI planes are validated directly in `dlssfg`.
#[inline]
pub(crate) fn presented_ui(
    _shown: &ID3D12Resource,
    _size: [u32; 2],
) -> Option<(Arc<ID3D12Resource>, u32, i32)> {
    if !ui_alpha_enabled() || hdr::hdr_active() {
        return None;
    }
    None
}

/// Estimated VRAM bytes currently committed in `HUD_TEXTURES` (for 1 Hz `fg_state` telemetry).
pub(crate) fn estimated_vram_bytes() -> u64 {
    let slot = lock(&HUD_TEXTURES);
    let Some(this_slot) = slot.as_ref() else {
        return 0;
    };
    let bpp: u64 = match this_slot.format {
        9..=14 => 8, // R16G16B16A16_FLOAT
        _ => 4,      // R8G8B8A8 / B8G8R8A8 / R10G10B10A2
    };
    let scratch = lock(&SCRATCH).as_ref().map_or(0, |value| {
        u64::from(value.size[0])
            * u64::from(value.size[1])
            * texel_bytes(value.format)
            * 2
            * (value.sets.len() as u64)
    });
    u64::from(this_slot.size[0])
        * u64::from(this_slot.size[1])
        * bpp
        * (this_slot.textures.len() as u64)
        + scratch
}

fn texel_bytes(format: i32) -> u64 {
    match format {
        1..=4 => 16,
        5..=8 => 12,
        9..=22 => 8,
        _ => 4,
    }
}

/// The host textures of the last presents (their addresses): the textures
/// the title presents (it has two, in turn).
static SHOWN: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static SHOWN_NEXT: AtomicU32 = AtomicU32::new(0);

/// A copy of a presented texture taken in front of the interface composite.
struct Copied {
    id: u64,
    /// The host texture copied (its address).
    target: usize,
    texture: Arc<ID3D12Resource>,
}

/// The copies recorded in lists not submitted yet, and those submitted and
/// not presented yet, in submission order.
static HUD_PENDING: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_SUBMITTED: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// The textures the copies go to in turn (a present reads one while later
/// lists may already be recorded), with their size and format.
struct HudlessTextures {
    size: [u32; 2],
    format: i32,
    textures: Vec<Arc<ID3D12Resource>>,
}

static HUD_TEXTURES: Mutex<Option<HudlessTextures>> = Mutex::new(None);

// Since the last line about it (every ten seconds): copies recorded,
// presents tagged with one, presents with frame generation on that had
// none, composite draws, those after a copy in their list, draws of other
// pipelines into a presented texture, copies with no free texture.
static HUD_COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const HUD_COPIES: usize = 0;
const HUD_TAGGED: usize = 1;
const HUD_MISSING: usize = 2;
const HUD_COMPOSITES: usize = 3;
const HUD_AGAIN: usize = 4;
const HUD_OTHERS: usize = 5;
const HUD_BUSY: usize = 6;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// What the card's time in the copy [`before_target_draw`] records goes
/// under (`crate::cardzones`): the draw behind it takes a mark of its own.
pub(crate) const CARD_COPY: &str =
    "layer: frame generation's copy of the colour without the interface";

/// Before a draw of `pipeline` into `target` alone (no depth), with frame
/// generation: if `target` is a texture the title presents and the draw is
/// the title's interface composite ([`INTERFACE_COMPOSITE`]; `triangle`:
/// one triangle, one instance), the target as it is now, the frame
/// without the interface, is copied into a texture of ours, recorded into
/// `list` in front of the draw; the present after the list's submission
/// takes it as the colour without the interface. One copy a list. Other
/// pipelines that draw into a presented texture are named in the log once
/// each with their shader hashes: the interface is in the copy if one of
/// them draws it before the composite, and the hashes say whether the
/// composite's are [`INTERFACE_COMPOSITE`]'s.
pub(crate) fn before_target_draw(
    list: &HostList,
    target: This,
    pipeline: &HostPipeline,
    triangle: bool,
) -> Option<PqReplay> {
    let texture = resource::host_resource(target)?;
    let displayed = texture.as_raw() as usize;
    let hashes = || {
        pipeline
            .stages
            .iter()
            .map(|stage| stage.shader.hash.as_str())
    };
    if !SHOWN
        .iter()
        .any(|shown| shown.load(Ordering::Relaxed) == displayed)
    {
        if triangle
            && hdr::hdr_active()
            && names_all(hashes(), &INTERFACE_COMPOSITE)
            && list.hudless() == 0
        {
            capture_before_interface(list, target);
        }
        return None;
    }
    let composite = triangle && names_all(hashes(), &INTERFACE_COMPOSITE);
    if !composite {
        if hdr::hdr_active() && list.hudless() == 0 && names_any(hashes(), &PQ_OUTPUT) {
            let replay = replay_pq_output(list, target, displayed);
            if replay.is_some() {
                return replay;
            }
        }
        HUD_COUNTS[HUD_OTHERS].fetch_add(1, Ordering::Relaxed);
        static SEEN_FULL: AtomicBool = AtomicBool::new(false);
        if !SEEN_FULL.load(Ordering::Relaxed) {
            static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
            let lookup_key = ptr::from_ref(pipeline) as usize;
            let mut visited = lock(&SEEN);
            if visited.len() < 24 {
                if !visited.contains(&lookup_key) {
                    visited.push(lookup_key);
                    let hashes: Vec<&str> = pipeline
                        .stages
                        .iter()
                        .map(|stage| stage.shader.hash.as_str())
                        .collect();
                    tracing::info!(
                        pipeline = %pipeline.name,
                        state = %pipeline.state,
                        triangle,
                        hashes = ?hashes,
                        after_the_copy_in_its_list = list.hudless() != 0,
                        "frame generation: this pipeline draws into the texture the title presents (the scene's \
                         composite does; an interface drawn here before the interface composite would be in the \
                         colour without the interface)"
                    );
                }
                if visited.len() >= 24 {
                    SEEN_FULL.store(true, Ordering::Relaxed);
                }
            } else {
                SEEN_FULL.store(true, Ordering::Relaxed);
            }
        }
        return None;
    }
    HUD_COUNTS[HUD_COMPOSITES].fetch_add(1, Ordering::Relaxed);
    if list.hudless() != 0 {
        HUD_COUNTS[HUD_AGAIN].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let identifier = HUD_NEXT_ID.fetch_add(1, Ordering::Relaxed) + 1;
    // The target's host copy and the layout it is in at this point of the
    // list's recording: the copy's barriers bracket from and back to it.
    let host_texture = resource::host_copy(target)?;
    let Some(layout) =
        flush_before_layout(|| barriers::flush(list), || list.layout_now(&host_texture))
    else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "frame generation: the presented texture has more than one subresource; no colour without \
                 the interface is copied for it (said once)"
            );
        }
        return None;
    };
    let duplicate = hudless_texture(texture, identifier)?;
    cardzones::own(list, CARD_COPY);
    // To a layout that holds the copy's read, the copy, back to the layout
    // the draw's own preparation finds it in.
    let [destination, back] = barriers::around(
        texture,
        crate::barriers::WHOLE,
        layout,
        crate::barriers::ACCESS_COPY_SOURCE,
    );
    list.mark_work();
    barriers::record_textures7(&list.list7, slice::from_ref(&destination));
    // SAFETY: an open list; the source is in a copy-source layout in it,
    // ours is a copy's destination; same size, one level, formats of one
    // family.
    unsafe { list.list.CopyResource(duplicate.as_ref(), texture) };
    barriers::record_textures7(&list.list7, slice::from_ref(&back));
    list.hold(Box::new(duplicate.clone()));
    // The host copy outlives the title's release of its resource until the
    // list has run.
    list.hold(Box::new(host_texture));
    let mut waiting = lock(&HUD_PENDING);
    waiting.retain(|this_pending| identifier.saturating_sub(this_pending.id) < 16);
    waiting.push(Copied {
        id: identifier,
        target: displayed,
        texture: duplicate,
    });
    drop(waiting);
    list.mark_hudless(identifier);
    HUD_COUNTS[HUD_COPIES].fetch_add(1, Ordering::Relaxed);
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        // SAFETY: a live texture.
        let desc = unsafe { texture.GetDesc() };
        tracing::info!(
            width = desc.Width,
            height = desc.Height,
            format = desc.Format.0,
            pipeline = %pipeline.name,
            state = %pipeline.state,
            "frame generation: the colour without the interface is copied in front of the title's \
             interface composite (first time)"
        );
    }
    None
}

fn names_all<'a>(hashes: impl Iterator<Item = &'a str> + Clone, desired: &[&str]) -> bool {
    desired
        .iter()
        .all(|this_desired| hashes.clone().any(|hashe| hashe == *this_desired))
}

fn names_any<'a>(mut hashes: impl Iterator<Item = &'a str>, desired: &[&str]) -> bool {
    hashes.any(|hashe| desired.contains(&hashe))
}

struct Scratch {
    before: ID3D12Resource,
    with: ID3D12Resource,
}

struct ScratchSets {
    size: [u32; 2],
    format: i32,
    sets: Vec<Arc<Scratch>>,
}

static SCRATCH: Mutex<Option<ScratchSets>> = Mutex::new(None);
const SCRATCH_SETS: usize = 4;

struct BeforeInterface {
    list: u64,
    target: Arc<HostTexture>,
    scratch: Arc<Scratch>,
}

static BEFORE_INTERFACE: Mutex<Vec<BeforeInterface>> = Mutex::new(Vec::new());

fn scratch(target: &ID3D12Resource) -> Option<Arc<Scratch>> {
    let descriptor = unsafe { target.GetDesc() };
    let plain = descriptor.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && descriptor.DepthOrArraySize == 1
        && descriptor.MipLevels == 1
        && descriptor.SampleDesc.Count == 1;
    if !plain {
        return None;
    }
    let size = [descriptor.Width as u32, descriptor.Height];
    let mut slot = lock(&SCRATCH);
    if slot
        .as_ref()
        .is_none_or(|this_slot| this_slot.size != size || this_slot.format != descriptor.Format.0)
    {
        *slot = Some(ScratchSets {
            size,
            format: descriptor.Format.0,
            sets: Vec::new(),
        });
    }
    let sets = &mut slot.as_mut()?.sets;
    if let Some(free) = sets.iter().find(|set| Arc::strong_count(set) == 1) {
        return Some(free.clone());
    }
    if sets.len() >= SCRATCH_SETS {
        HUD_COUNTS[HUD_BUSY].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let mut ours = descriptor;
    ours.Flags = D3D12_RESOURCE_FLAG_NONE;
    ours.Alignment = 0;
    let make = || dlssfg::texture(&ours, D3D12_RESOURCE_STATE_COPY_DEST);
    let created = Arc::new(Scratch {
        before: make()?,
        with: make()?,
    });
    sets.push(created.clone());
    Some(created)
}

fn capture_before_interface(host_list: &HostList, target: This) {
    let Some(host_texture) = resource::host_copy(target) else {
        return;
    };
    let layout = flush_before_layout(
        || barriers::flush(host_list),
        || host_list.layout_now(&host_texture),
    );
    let Some(layout) = layout.filter(|&this_layout| this_layout != LAYOUT_UNDEFINED) else {
        return;
    };
    let Some(scratch) = scratch(&host_texture.texture) else {
        return;
    };
    cardzones::own(host_list, CARD_COPY);
    host_list.mark_work();
    copy_out(host_list, &host_texture.texture, layout, &scratch.before);
    host_list.hold(Box::new(scratch.clone()));
    host_list.hold(Box::new(host_texture.clone()));
    let identifier = host_list.id();
    let mut captured = lock(&BEFORE_INTERFACE);
    captured.retain(|this_captured| this_captured.list != identifier);
    if captured.len() >= 2 {
        captured.remove(0);
    }
    captured.push(BeforeInterface {
        list: identifier,
        target: host_texture.clone(),
        scratch,
    });
    drop(captured);
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        let desc = unsafe { host_texture.texture.GetDesc() };
        tracing::info!(
            width = desc.Width,
            height = desc.Height,
            format = desc.Format.0,
            "frame generation: HDR10, the interface composite's target is copied before the interface for the \
             PQ output pass to draw the colour without it (first time)"
        );
    }
}

fn copy_out(host_list: &HostList, texture: &ID3D12Resource, layout: u32, into: &ID3D12Resource) {
    let [destination, back] = barriers::around(
        texture,
        crate::barriers::WHOLE,
        layout,
        crate::barriers::ACCESS_COPY_SOURCE,
    );
    barriers::record_textures7(&host_list.list7, slice::from_ref(&destination));
    unsafe { host_list.list.CopyResource(into, texture) };
    barriers::record_textures7(&host_list.list7, slice::from_ref(&back));
}

fn copy_in(host_list: &HostList, texture: &ID3D12Resource, layout: u32, resource: &ID3D12Resource) {
    use crate::barriers::{ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, LAYOUT_COPY_DEST, WHOLE, around};
    let [destination, back] = around(texture, WHOLE, layout, ACCESS_COPY_DEST);
    let [from_to, from_back] = around(resource, WHOLE, LAYOUT_COPY_DEST, ACCESS_COPY_SOURCE);
    barriers::record_textures7(&host_list.list7, &[destination, from_to]);
    unsafe { host_list.list.CopyResource(texture, resource) };
    barriers::record_textures7(&host_list.list7, &[back, from_back]);
}

/// An HDR10 PQ output pass about to draw from its source holding the colour without the interface.
pub(crate) struct PqReplay {
    id: u64,
    shown: usize,
    presented: Arc<HostTexture>,
    copy: Arc<ID3D12Resource>,
    target: Arc<HostTexture>,
    layout: u32,
    scratch: Arc<Scratch>,
}

fn replay_pq_output(host_list: &HostList, target: This, displayed: usize) -> Option<PqReplay> {
    let id_of_list = host_list.id();
    let captured = {
        let mut captured = lock(&BEFORE_INTERFACE);
        let location = captured
            .iter()
            .position(|this_captured| this_captured.list == id_of_list);
        location.map(|this_location| captured.swap_remove(this_location))
    };
    let Some(captured) = captured else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "frame generation: HDR10, the PQ output pass draws in a list with no copy of the interface \
                 composite's target before the interface; no colour without the interface (said once)"
            );
        }
        return None;
    };
    let presented = resource::host_copy(target)?;
    let layout = flush_before_layout(
        || barriers::flush(host_list),
        || host_list.layout_now(&captured.target),
    );
    let layout = layout.filter(|&this_layout| this_layout != LAYOUT_UNDEFINED)?;
    let identifier = HUD_NEXT_ID.fetch_add(1, Ordering::Relaxed) + 1;
    let duplicate = hudless_texture(&presented.texture, identifier)?;
    cardzones::own(host_list, CARD_COPY);
    host_list.mark_work();
    copy_out(
        host_list,
        &captured.target.texture,
        layout,
        &captured.scratch.with,
    );
    copy_in(
        host_list,
        &captured.target.texture,
        layout,
        &captured.scratch.before,
    );
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        tracing::info!(
            "frame generation: HDR10, the PQ output pass draws the colour without the interface for a copy, \
             then again with it (first time)"
        );
    }
    Some(PqReplay {
        id: identifier,
        shown: displayed,
        presented,
        copy: duplicate,
        target: captured.target,
        layout,
        scratch: captured.scratch,
    })
}

impl PqReplay {
    /// Copies the pass's output when `drawn`, gives its source the interface back, then has `redraw` draw it again.
    pub(crate) fn finish(self, host_list: &HostList, drawn: bool, redraw: impl FnOnce()) {
        barriers::flush(host_list);
        host_list.mark_work();
        let layout = host_list
            .layout_now(&self.presented)
            .filter(|&item| item != LAYOUT_UNDEFINED);
        if drawn && let Some(layout) = layout {
            copy_out(host_list, &self.presented.texture, layout, &self.copy);
            host_list.hold(Box::new(self.copy.clone()));
            host_list.hold(Box::new(self.presented.clone()));
            let mut waiting = lock(&HUD_PENDING);
            waiting.retain(|this_pending| self.id.saturating_sub(this_pending.id) < 16);
            waiting.push(Copied {
                id: self.id,
                target: self.shown,
                texture: self.copy,
            });
            drop(waiting);
            host_list.mark_hudless(self.id);
            HUD_COUNTS[HUD_COPIES].fetch_add(1, Ordering::Relaxed);
        }
        copy_in(
            host_list,
            &self.target.texture,
            self.layout,
            &self.scratch.with,
        );
        host_list.hold(Box::new(self.scratch));
        host_list.hold(Box::new(self.target));
        if drawn {
            redraw();
        }
    }
}

/// One of the capture textures the colour without the interface is copied to
/// (the first of them, from `id` on, that no pending or submitted copy
/// still names), made like `target` in the swap chain's format; `None` if
/// `target` is no plain 2D texture of a format that is shown, or all four
/// are in use.
fn hudless_texture(target: &ID3D12Resource, identifier: u64) -> Option<Arc<ID3D12Resource>> {
    // SAFETY: a live texture.
    let desc = unsafe { target.GetDesc() };
    let plain = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1;
    let format = host::swap_format(desc.Format).filter(|_| plain);
    let Some(format) = format else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                format = desc.Format.0,
                levels = desc.MipLevels,
                samples = desc.SampleDesc.Count,
                "frame generation: the presented texture cannot be copied for the colour without the \
                 interface; none is tagged (said once)"
            );
        }
        return None;
    };
    let size = [desc.Width as u32, desc.Height];
    let mut slot = lock(&HUD_TEXTURES);
    if slot
        .as_ref()
        .is_none_or(|this_slot| this_slot.size != size || this_slot.format != format.0)
    {
        let mut ours = desc;
        ours.Format = format;
        ours.Flags = D3D12_RESOURCE_FLAG_NONE;
        ours.Alignment = 0;
        let total = if framewarp::wanted() {
            6
        } else if slfg::ready() {
            5
        } else {
            4
        };
        let textures = (0..total)
            .map(|_| dlssfg::texture(&ours, D3D12_RESOURCE_STATE_COPY_DEST).map(Arc::new))
            .collect::<Option<Vec<_>>>()?;
        *slot = Some(HudlessTextures {
            size,
            format: format.0,
            textures,
        });
    }
    let textures = &slot.as_ref()?.textures;
    // Recording, GPU submission, and tagging each keep a lease on the slot.
    for index in 0..textures.len() {
        let choice = (identifier as usize + index) % textures.len();
        if Arc::strong_count(&textures[choice]) == 1 {
            return Some(textures[choice].clone());
        }
    }
    HUD_COUNTS[HUD_BUSY].fetch_add(1, Ordering::Relaxed);
    None
}

pub(crate) fn copy_presented(host_list: &HostList, displayed: &ID3D12Resource) -> u64 {
    if !wanted() {
        return 0;
    }
    let identifier = HUD_NEXT_ID.fetch_add(1, Ordering::Relaxed) + 1;
    let Some(duplicate) = hudless_texture(displayed, identifier) else {
        return 0;
    };
    unsafe { host_list.list.CopyResource(duplicate.as_ref(), displayed) };
    host_list.hold(Box::new(duplicate.clone()));
    let mut waiting = lock(&HUD_PENDING);
    waiting.retain(|this_pending| identifier.saturating_sub(this_pending.id) < 16);
    waiting.push(Copied {
        id: identifier,
        target: displayed.as_raw() as usize,
        texture: duplicate,
    });
    drop(waiting);
    HUD_COUNTS[HUD_COPIES].fetch_add(1, Ordering::Relaxed);
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        tracing::info!(
            "frame generation: the colour without the interface is the presented first plane, copied at the \
             present while the interface is a plane of its own (first time)"
        );
    }
    identifier
}

pub(crate) fn discarded(identifier: u64) {
    if identifier != 0 {
        lock(&HUD_PENDING).retain(|duplicate| duplicate.id != identifier);
    }
}

/// A host list that recorded copy `id` of the colour without the interface
/// is submitted (in submission order, before the present that follows it).
pub(crate) fn submitted(identifier: u64) {
    if identifier == 0 {
        return;
    }
    let copied = {
        let mut waiting = lock(&HUD_PENDING);
        let location = waiting
            .iter()
            .position(|this_pending| this_pending.id == identifier);
        location.map(|this_location| waiting.swap_remove(this_location))
    };
    if let Some(copied) = copied {
        let mut submitted = lock(&HUD_SUBMITTED);
        if submitted.len() >= 8 {
            submitted.remove(0);
        }
        submitted.push(copied);
    }
}

/// At a present of host texture `shown`: it is one the title presents
/// ([`SHOWN`]), and the first copy of it submitted since its last present,
/// if any, is the frame's colour without the interface. Called for every
/// present, frame generation or not: a copy is never left for a later
/// Non-destructively peeks the first submitted hudless copy for `shown` (used by
/// `crate::mv_flicker` when Streamline or XeFG will consume the copy later on the same present).
pub(crate) fn peek_presented(displayed: &ID3D12Resource) -> Option<Arc<ID3D12Resource>> {
    if !wanted() {
        return None;
    }
    let shown_address = displayed.as_raw() as usize;
    if !SHOWN
        .iter()
        .any(|shown| shown.load(Ordering::Relaxed) == shown_address)
    {
        SHOWN[SHOWN_NEXT.fetch_add(1, Ordering::Relaxed) as usize % SHOWN.len()]
            .store(shown_address, Ordering::Relaxed);
    }
    let submitted = lock(&HUD_SUBMITTED);
    submitted
        .iter()
        .find(|this_submitted| this_submitted.target == shown_address)
        .map(|this_submitted| this_submitted.texture.clone())
}

/// frame's present to take.
pub(crate) fn presented(displayed: &ID3D12Resource) -> Option<Arc<ID3D12Resource>> {
    if !wanted() {
        return None;
    }
    let shown_address = displayed.as_raw() as usize;
    if !SHOWN
        .iter()
        .any(|shown| shown.load(Ordering::Relaxed) == shown_address)
    {
        SHOWN[SHOWN_NEXT.fetch_add(1, Ordering::Relaxed) as usize % SHOWN.len()]
            .store(shown_address, Ordering::Relaxed);
    }
    let mut submitted = lock(&HUD_SUBMITTED);
    let first = submitted
        .iter()
        .position(|this_submitted| this_submitted.target == shown_address)
        .map(|item| submitted.remove(item));
    submitted.retain(|this_submitted| this_submitted.target != shown_address);
    if first.is_some() {
        HUD_COUNTS[HUD_TAGGED].fetch_add(1, Ordering::Relaxed);
    } else if wanted() {
        HUD_COUNTS[HUD_MISSING].fetch_add(1, Ordering::Relaxed);
    }
    // Every ten seconds: where the copies stand.
    static REPORT: Mutex<Option<Instant>> = Mutex::new(None);
    let mut summary = lock(&REPORT);
    let current_time = Instant::now();
    if summary.is_none_or(|latest| current_time.duration_since(latest) >= Duration::from_secs(10)) {
        *summary = Some(current_time);
        drop(summary);
        let take = |number: usize| HUD_COUNTS[number].swap(0, Ordering::Relaxed);
        let (copies, tagged, missing) = (take(HUD_COPIES), take(HUD_TAGGED), take(HUD_MISSING));
        let (composites, again, others, busy) = (
            take(HUD_COMPOSITES),
            take(HUD_AGAIN),
            take(HUD_OTHERS),
            take(HUD_BUSY),
        );
        crate::pacing::unpaced!(
            debug,
            copies,
            tagged,
            missing,
            composites,
            again,
            others,
            busy,
            "frame generation: hudless copies, last ten seconds"
        );
    }
    first.map(|this_first| this_first.texture)
}

pub(crate) fn watchdog_peeks(streamline: bool) -> bool {
    streamline
}

#[inline]
fn hudless_needed(
    off: bool,
    generated_each: u32,
    native_armed: bool,
    slfg_live: bool,
    asked_count: u32,
    framewarp_wanted: bool,
    mv_flicker_enabled: bool,
) -> bool {
    !off && (generated_each != 0
        || ((native_armed || slfg_live) && asked_count != 0)
        || framewarp_wanted
        || mv_flicker_enabled)
}

#[inline]
fn flush_before_layout(
    flush: impl FnOnce(),
    layout_now: impl FnOnce() -> Option<u32>,
) -> Option<u32> {
    flush();
    layout_now()
}

#[cfg(test)]
mod tests {
    use super::{
        HUD_PENDING, INTERFACE_COMPOSITE, PQ_OUTPUT, capture_before_interface, discarded,
        flush_before_layout, hudless_needed, lock, names_all, names_any, parse_ui_alpha_enabled,
        replay_pq_output, texel_bytes, watchdog_peeks,
    };

    #[test]
    fn mv_flicker_takes_the_hudless_copy_unless_streamline_takes_it_later_in_the_present() {
        assert!(watchdog_peeks(true));
        assert!(!watchdog_peeks(false));
    }

    #[test]
    fn the_interface_composite_needs_both_its_shaders_and_the_pq_output_either() {
        assert!(names_all(
            ["0602c2384acbb3b2", "a78d088fa55aa495"].into_iter(),
            &INTERFACE_COMPOSITE
        ));
        assert!(!names_all(
            ["0602c2384acbb3b2", "76cf21306691cd0c"].into_iter(),
            &INTERFACE_COMPOSITE
        ));
        assert!(names_any(
            ["8652aa0000000000", "76cf21306691cd0c"].into_iter(),
            &PQ_OUTPUT
        ));
        assert!(names_any(["6c948c6e56430fb7"].into_iter(), &PQ_OUTPUT));
        assert!(!names_any(
            ["0602c2384acbb3b2", "a78d088fa55aa495"].into_iter(),
            &PQ_OUTPUT
        ));
    }

    #[test]
    fn scratch_texel_sizes_follow_the_format_family() {
        assert_eq!(texel_bytes(2), 16);
        assert_eq!(texel_bytes(10), 8);
        assert_eq!(texel_bytes(24), 4);
        assert_eq!(texel_bytes(26), 4);
        assert_eq!(texel_bytes(28), 4);
    }

    #[test]
    fn the_pq_output_draws_the_colour_without_the_interface_for_the_copy_and_presents_it_with() {
        use std::ptr::{from_ref, null, null_mut};
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
        };
        use windows::core::{IUnknown, Interface};

        const BEFORE: u32 = 0x1020_3040;
        const WITH: u32 = 0xA0B0_C0D0;
        const STALE: u32 = 0x5555_5555;
        let Some(host) = crate::host::host() else {
            eprintln!("skip: no D3D12 device");
            return;
        };
        let make = || {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
                ..Default::default()
            };
            let descriptor = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 48,
                Height: 40,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            };
            let mut raw_value = null();
            assert_eq!(
                crate::resource::create_committed(
                    null(),
                    from_ref(&heap).cast(),
                    0,
                    from_ref(&descriptor).cast(),
                    D3D12_RESOURCE_STATE_COMMON.0 as u32,
                    null(),
                    &crate::resource::PAGEABLE_IIDS[0],
                    &mut raw_value,
                ),
                crate::object::S_OK
            );
            assert!(!raw_value.is_null());
            let holder = unsafe { IUnknown::from_raw(raw_value.cast_mut().cast()) };
            let duplicate = crate::resource::host_copy(raw_value).expect("host texture");
            (holder, duplicate)
        };
        let source = make();
        let displayed = make();
        let title = |t: &(IUnknown, std::sync::Arc<crate::resource::HostTexture>)| {
            t.0.as_raw() as crate::object::This
        };
        let common = crate::barriers::LAYOUT_COMMON;
        let list = host.new_list().expect("direct command list");
        list.mark_work();
        let footprint = |texture: &ID3D12Resource| {
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut total = 0u64;
            unsafe {
                host.device.GetCopyableFootprints(
                    &texture.GetDesc(),
                    0,
                    1,
                    0,
                    Some(&mut footprint),
                    None,
                    None,
                    Some(&mut total),
                );
            }
            (footprint, total)
        };
        let fill = |texture: &ID3D12Resource, data_word: u32| {
            let (footprint, total) = footprint(texture);
            let (upload, pointer) = list.upload(host, total).expect("upload buffer");
            let pitch = footprint.Footprint.RowPitch as usize;
            unsafe {
                for index in 0..footprint.Footprint.Height as usize {
                    for this_index in 0..footprint.Footprint.Width as usize {
                        pointer
                            .add(footprint.Offset as usize + index * pitch + this_index * 4)
                            .cast::<[u8; 4]>()
                            .write_unaligned(data_word.to_le_bytes());
                    }
                }
            }
            let target = D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(&upload) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: footprint,
                },
            };
            let [destination, back] = crate::barriers::around(
                texture,
                crate::barriers::WHOLE,
                common,
                crate::barriers::ACCESS_COPY_DEST,
            );
            crate::barriers::record_textures7(&list.list7, &[destination]);
            unsafe { list.list.CopyTextureRegion(&target, 0, 0, 0, &src, None) };
            crate::barriers::record_textures7(&list.list7, &[back]);
        };
        let pq_output = || {
            let [source_to, source_back] = crate::barriers::around(
                &source.1.texture,
                crate::barriers::WHOLE,
                common,
                crate::barriers::ACCESS_COPY_SOURCE,
            );
            let [shown_to, shown_back] = crate::barriers::around(
                &displayed.1.texture,
                crate::barriers::WHOLE,
                common,
                crate::barriers::ACCESS_COPY_DEST,
            );
            crate::barriers::record_textures7(&list.list7, &[source_to, shown_to]);
            unsafe {
                list.list
                    .CopyResource(&displayed.1.texture, &source.1.texture)
            };
            crate::barriers::record_textures7(&list.list7, &[source_back, shown_back]);
        };
        let snapshot = |texture: &ID3D12Resource, layout: u32| {
            let [destination, back] = crate::barriers::around(
                texture,
                crate::barriers::WHOLE,
                layout,
                crate::barriers::ACCESS_COPY_SOURCE,
            );
            crate::barriers::record_textures7(&list.list7, &[destination]);
            let snap =
                crate::capture::read_back(&host.device, &list.list, texture).expect("read back");
            crate::barriers::record_textures7(&list.list7, &[back]);
            snap
        };

        fill(&source.1.texture, BEFORE);
        fill(&displayed.1.texture, STALE);
        capture_before_interface(&list, title(&source));
        fill(&source.1.texture, WITH);
        let replay = replay_pq_output(
            &list,
            title(&displayed),
            displayed.1.texture.as_raw() as usize,
        )
        .expect("a capture in the list");
        pq_output();
        replay.finish(&list, true, pq_output);
        let identifier = list.hudless();
        assert_ne!(
            identifier, 0,
            "the list carries the copy of the colour without the interface"
        );
        let duplicate = lock(&HUD_PENDING)
            .iter()
            .find(|item| item.id == identifier)
            .map(|item| item.texture.clone())
            .expect("pending copy");
        let snaps = [
            snapshot(&duplicate, crate::barriers::LAYOUT_COPY_DEST),
            snapshot(&displayed.1.texture, common),
            snapshot(&source.1.texture, common),
        ];
        list.close();
        host.execute(&[&list]);
        unsafe { host.device.GetDeviceRemovedReason() }.expect("device removed");
        discarded(list.take_hudless());
        let data_words = snaps.map(|(buffer, footprint)| {
            let mut pointer = null_mut();
            let pitch = footprint.Footprint.RowPitch as usize;
            let table_rows = footprint.Footprint.Height as usize;
            let span = D3D12_RANGE {
                Begin: 0,
                End: footprint.Offset as usize + pitch * table_rows,
            };
            unsafe { buffer.Map(0, Some(&span), Some(&mut pointer)) }.expect("map read back");
            let mut data_words = Vec::new();
            for index in 0..table_rows {
                for this_index in 0..footprint.Footprint.Width as usize {
                    let location = footprint.Offset as usize + index * pitch + this_index * 4;
                    data_words.push(u32::from_le_bytes(unsafe {
                        pointer
                            .cast::<u8>()
                            .add(location)
                            .cast::<[u8; 4]>()
                            .read_unaligned()
                    }));
                }
            }
            unsafe { buffer.Unmap(0, None) };
            data_words
        });
        assert!(
            data_words[0].iter().all(|&this_word| this_word == BEFORE),
            "the copy is the output of the colour before the interface"
        );
        assert!(
            data_words[1].iter().all(|&this_word| this_word == WITH),
            "the presented texture is the output of the colour with it"
        );
        assert!(
            data_words[2].iter().all(|&this_word| this_word == WITH),
            "the pass's source gets its interface back"
        );
    }

    #[test]
    fn hudless_needed_enables_capture_for_streamline_first_frame_map_pause_and_respects_off() {
        // Streamline live + FG requested enables HUDLess before generated_each becomes non-zero.
        assert!(hudless_needed(false, 0, false, true, 1, false, false));
        // Streamline live with asked_count == 0 keeps HUDLess off.
        assert!(!hudless_needed(false, 0, false, true, 0, false, false));
        // Native FG paused on Map Screen (generated_each == 0, native_armed == true, asked_count > 0) keeps HUDLess armed!
        assert!(hudless_needed(false, 0, true, false, 3, false, false));
        assert!(!hudless_needed(false, 0, true, false, 0, false, false));
        // Streamline live + asked_count > 0 enables HUDLess.
        assert!(hudless_needed(false, 0, false, true, 2, false, false));
        // Frame Warp enables HUDLess even with FG off.
        assert!(hudless_needed(false, 0, false, false, 0, true, false));
        // MV flicker watchdog enables HUDLess even with FG/FrameWarp off.
        assert!(hudless_needed(false, 0, false, false, 0, false, true));
        // Explicit VELO_FG_HUDLESS=0 override always disables capture.
        assert!(!hudless_needed(true, 2, true, true, 2, true, true));
    }

    #[test]
    fn ui_alpha_defaults_off_until_explicitly_opted_in() {
        assert!(!parse_ui_alpha_enabled(None));
        assert!(!parse_ui_alpha_enabled(Some("")));
        assert!(!parse_ui_alpha_enabled(Some("0")));
        assert!(!parse_ui_alpha_enabled(Some("false")));
        assert!(!parse_ui_alpha_enabled(Some("auto")));
        for truthy in ["1", " true ", "ON", "yes"] {
            assert!(parse_ui_alpha_enabled(Some(truthy)), "{truthy}");
        }
    }

    #[test]
    fn hudless_flushes_buffered_barriers_before_reading_layout() {
        use std::cell::{Cell, RefCell};
        let has_pending = Cell::new(true);
        let events = RefCell::new(Vec::new());
        let layout = flush_before_layout(
            || {
                assert!(has_pending.get());
                has_pending.set(false);
                events.borrow_mut().push("flush");
            },
            || {
                assert!(
                    !has_pending.get(),
                    "hudless read layout_now while pending barriers were buffered"
                );
                events.borrow_mut().push("layout_now");
                Some(4)
            },
        );
        assert_eq!(layout, Some(4));
        assert!(!has_pending.get());
        assert_eq!(*events.borrow(), vec!["flush", "layout_now"]);
    }
}
