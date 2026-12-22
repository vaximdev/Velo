pub(crate) mod distance;
pub(crate) mod energy;
pub(crate) mod guides;
pub(crate) mod hit;
pub(crate) mod indirect;
pub(crate) mod layers;
pub mod state;

use crate::barriers;
use crate::barriers::ACCESS_COPY_SOURCE;
use crate::barriers::ACCESS_UNORDERED_ACCESS;
use crate::barriers::Texture;
use crate::dlss;
use crate::host;
use crate::queue;
use crate::regions;
use crate::resource;
use crate::rrhit;
use crate::rt;
pub use state::{ArmReport, TitleMode, arm, armed, frame_token, issue_token, requested, wanted};
use std::mem;
use std::mem::ManuallyDrop;
use std::ptr;
use std::slice;

use crate::descriptor::View;
use crate::host::HostList;
use crate::object::This;
use crate::resource::HostTexture;
use guides::surfaces;
use state::{BootFrame, Fault, HostPass, PerToken, Producer, Role, Sight, Taint, Token};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

pub(crate) type Lookup<'a> = &'a dyn Fn(usize, u64) -> Option<View>;

type Slot = (usize, u64);

const FRAME: Slot = (0, 1032);
const FRAME_BYTES: usize = 0x194;
const FRAME_VALUE: usize = 0x180;
const SCALES: Slot = (0, 176);
const EXPOSURE: Slot = (0, 688);
const DEPTH: Slot = (0, 752);
const RAYS: Slot = (1, 136);
const SAMPLES: Slot = (1, 48);
const MATERIAL: Slot = (1, 96);
const OUTPUTS: [Slot; 2] = [(1, 120), (1, 136)];
const LAYER_SAMPLES: Slot = (1, 72);
const LAYER_OWNERS: Slot = (1, 40);
// The layer shaders select separate linear and packed store paths (320 and
// 352 bits into table 1). A route may leave its unused UAV unset.
const LAYER_OUTPUTS: [Slot; 2] = [(1, 80), (1, 88)];
const OUTPUT_REFUSALS: [&str; 4] = [
    "the first opaque output is not bound",
    "the second opaque output is not bound",
    "the first layer output is not bound",
    "the second layer output is not bound",
];
const COMPUTE_TRACE: [Slot; 3] = [(1, 16), (1, 32), (1, 88)];
const DRAWN_TRACE: [Slot; 3] = [(1, 8), (1, 32), (1, 96)];
const TRACE_VERTEX: u64 = 0x66d4_8483_2187_660b;
const TRACE_PIXEL: [u64; 2] = [0xb0b1_3939_3368_8a5a, 0x791a_92af_b55b_daf6];
const TRACES_KEPT: usize = 8;
const READBACKS_KEPT: usize = 8;

pub(crate) const SIBLING_ABSENT: &str = "sibling_absent";
const FRAME_UNREADABLE: &str = "the frame constants are unreadable";

struct Traced {
    frame: u64,
    distance: Arc<HostTexture>,
    owners: Arc<HostTexture>,
}

struct BootView {
    generation: u64,
    depth: ID3D12Resource,
    render: [u32; 2],
    grid: [u32; 2],
    distance: ID3D12Resource,
    owners: ID3D12Resource,
    stamp: ID3D12Resource,
    clock: ID3D12Resource,
    captures: Vec<BootCapture>,
}

struct BootCapture {
    frame: BootFrame,
    pair: [Arc<HostTexture>; 2],
    camera: Option<hit::Camera>,
}

impl BootView {
    fn reserve(&mut self, frame: BootFrame, pair: [Arc<HostTexture>; 2]) -> bool {
        if let Some(capture) = self.captures.iter().find(|capture| capture.frame == frame) {
            return Arc::ptr_eq(&capture.pair[0], &pair[0])
                && Arc::ptr_eq(&capture.pair[1], &pair[1]);
        }
        self.captures
            .retain(|capture| capture.frame.sequence.saturating_add(8) >= frame.sequence);
        self.captures.push(BootCapture {
            frame,
            pair,
            camera: None,
        });
        true
    }
}

struct Seen {
    rays: PerToken<Result<Arc<HostTexture>, &'static str>>,
    boot_prepass_rays: Option<(BootFrame, Arc<HostTexture>, [u32; 2])>,
    boot_rays: Option<(u64, [u32; 2], ID3D12Resource)>,
    boot_views: Vec<BootView>,
    traces: Vec<Traced>,
    readbacks: Vec<energy::WordReadback>,
}

impl Seen {
    fn take_boot_prepass_rays(
        &mut self,
        frame: BootFrame,
    ) -> Option<(BootFrame, Arc<HostTexture>, [u32; 2])> {
        if self
            .boot_prepass_rays
            .as_ref()
            .is_some_and(|(waiting, _, _)| *waiting == frame)
        {
            self.boot_prepass_rays.take()
        } else {
            None
        }
    }
}

static SEEN: Mutex<Seen> = Mutex::new(Seen {
    rays: PerToken::new(),
    boot_prepass_rays: None,
    boot_rays: None,
    boot_views: Vec::new(),
    traces: Vec::new(),
    readbacks: Vec::new(),
});
static PREPARED: AtomicBool = AtomicBool::new(false);
static EVAL_RAW: AtomicBool = AtomicBool::new(false);
static OTHER_VIEWS: AtomicU64 = AtomicU64::new(0);
static BLOCKS: AtomicU64 = AtomicU64::new(0);

fn seen() -> MutexGuard<'static, Seen> {
    SEEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn said(number: u64) -> bool {
    number <= 8 || number.is_power_of_two()
}

fn blocked(why: &'static str) {
    let n = BLOCKS.fetch_add(1, Relaxed) + 1;
    if said(n) {
        tracing::warn!("VELO_RR_RAW_BLOCKED n={n} why=\"{why}\"");
    }
}

fn blocked_output(why: &'static str, (table, dword): Slot, detail: &'static str) {
    // Throttle the same reason independently from failures at other stages.
    static OUTPUT_BLOCKS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    let index = [OUTPUTS, LAYER_OUTPUTS]
        .into_iter()
        .flatten()
        .position(|slot| slot == (table, dword))
        .unwrap();
    let total = OUTPUT_BLOCKS[index].fetch_add(1, Relaxed) + 1;
    let n = BLOCKS.fetch_add(1, Relaxed) + 1;
    if said(total) {
        tracing::warn!(
            "VELO_RR_RAW_BLOCKED n={n} why=\"{why}\" table={table} dword={dword} detail=\"{detail}\""
        );
    }
}

#[derive(Clone)]
struct Bound {
    copy: Arc<HostTexture>,
    words: Option<Arc<[u32; 10]>>,
    title: This,
}

impl Bound {
    fn resource(&self) -> &ID3D12Resource {
        &self.copy.texture
    }

    fn format(&self) -> DXGI_FORMAT {
        self.words
            .as_ref()
            .map(|data_words| DXGI_FORMAT(resource::pc_format(data_words[0]) as i32))
            .filter(|&format| format != DXGI_FORMAT_UNKNOWN)
            .unwrap_or_else(|| unsafe { self.copy.texture.GetDesc() }.Format)
    }

    fn srv(&self) -> Option<D3D12_SHADER_RESOURCE_VIEW_DESC> {
        self.words.as_deref().map(|data_words| {
            let mut data_words = *data_words;
            data_words[0] = resource::pc_format(data_words[0]);
            unsafe {
                ptr::from_ref(&data_words)
                    .cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>()
                    .read_unaligned()
            }
        })
    }

    fn target(&self) -> energy::PackedTarget<'_> {
        energy::PackedTarget {
            resource: self.resource(),
            format: self.format(),
        }
    }

    fn into_input(
        mut self,
        host_copy: impl FnOnce(This) -> Option<Arc<HostTexture>>,
    ) -> Result<Self, &'static str> {
        require_own(&self.copy)?;
        if let Some(producer) = resource::alias_of(self.title) {
            let duplicate = host_copy(producer).ok_or("raw reflection alias has no live source")?;
            require_own(&duplicate)?;
            use crate::resource::family;
            let resource_view = self.format().0 as u32;
            let format = unsafe { duplicate.texture.GetDesc() }.Format.0 as u32;
            // A typed producer needs an explicit cast list even for its own format family.
            let typeless = family(format) == format && family(format + 1) == format;
            if resource_view != format
                && !duplicate.casts().contains(&resource_view)
                && !(typeless && family(resource_view) == format)
            {
                return Err("raw reflection alias view format is incompatible with its producer");
            }
            self.copy = duplicate;
            self.title = producer;
        }
        Ok(self)
    }
}

pub(super) const SHARED_BINDING: &str = "a raw reflection binding lies in shared pool memory";

pub(super) fn require_own(duplicate: &HostTexture) -> Result<(), &'static str> {
    if duplicate.pooled() {
        Err(SHARED_BINDING)
    } else {
        Ok(())
    }
}

fn bound(lookup: Lookup<'_>, slot: Slot) -> Option<Bound> {
    texture(lookup(slot.0, slot.1)?)
}

fn texture(resource_view: View) -> Option<Bound> {
    let (resource, data_words) = match resource_view {
        View::Shader(resource, data_words) => (resource, data_words),
        View::Unordered(resource, _, data_words) => (resource, data_words),
        _ => return None,
    };
    let title = resource as This;
    Some(Bound {
        copy: resource::host_copy(title)?,
        words: data_words,
        title,
    })
}

fn input(lookup: Lookup<'_>, slot: Slot, missing: &'static str) -> Result<Bound, &'static str> {
    bound(lookup, slot)
        .ok_or(missing)?
        .into_input(resource::host_copy)
}

fn output(
    host_list: &HostList,
    lookup: Lookup<'_>,
    slot: Slot,
    transition: bool,
) -> Result<(Bound, u32), &'static str> {
    lookup(slot.0, slot.1)
        .ok_or("descriptor missing")
        .and_then(|resource_view| output_view(host_list, resource_view, texture, transition))
}

fn opaque_output(
    host_list: &HostList,
    lookup: Lookup<'_>,
    index: usize,
) -> Result<Bound, &'static str> {
    let slot = OUTPUTS[index];
    let reason = OUTPUT_REFUSALS[index];
    output(host_list, lookup, slot, false)
        .map(|(target, _)| target)
        .map_err(|detail| {
            if detail == SHARED_BINDING {
                return detail;
            }
            blocked_output(reason, slot, detail);
            reason
        })
}

fn output_view(
    host_list: &HostList,
    resource_view: View,
    resolve: impl FnOnce(View) -> Option<Bound>,
    transition: bool,
) -> Result<(Bound, u32), &'static str> {
    match &resource_view {
        View::Unordered(0, _, _) => return Err("null UAV"),
        View::Unordered(_, counter, _) if *counter != 0 => return Err("UAV has a counter"),
        View::Unordered(_, _, _) => {}
        View::Placed(true, _, _) => return Err("placed UAV has no native texture binding"),
        View::Shader(..) | View::Placed(false, ..) => return Err("descriptor is an SRV"),
        _ => return Err("descriptor is not a texture UAV"),
    }
    let target = resolve(resource_view).ok_or("UAV has no host texture")?;
    require_own(&target.copy)?;
    if resource::alias_of(target.title).is_some() {
        return Err("UAV resolves to a separate alias copy");
    }
    let descriptor = unsafe { target.resource().GetDesc() };
    if descriptor.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || descriptor.DepthOrArraySize != 1
        || descriptor.SampleDesc.Count != 1
    {
        return Err("UAV is not a single-sampled non-array 2D texture");
    }
    if !descriptor
        .Flags
        .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
    {
        return Err("host texture lacks ALLOW_UNORDERED_ACCESS");
    }
    if let Some(data_words) = target.words.as_deref() {
        let resource_view = unsafe {
            ptr::from_ref(data_words)
                .cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>()
                .read_unaligned()
        };
        if resource_view.ViewDimension != D3D12_UAV_DIMENSION_TEXTURE2D {
            return Err("UAV dimension is not Texture2D");
        }
        let piece = unsafe { resource_view.Anonymous.Texture2D };
        if piece.MipSlice != 0 || piece.PlaneSlice != 0 {
            return Err("UAV does not select mip and plane zero");
        }
    }
    let layout = if transition {
        surfaces::ordered_layout0(host_list, &target.copy)
            .or_else(|| host_list.guide_layout_of_now(&target.copy, 0))
            .ok_or("UAV layout is untracked")?
    } else {
        host_list
            .guide_layout_of_now(&target.copy, 0)
            .ok_or("UAV layout is untracked")?
    };
    if layout == crate::barriers::LAYOUT_UNDEFINED {
        return Err("UAV layout is UNDEFINED");
    }
    if !transition && !barriers::holds(layout, ACCESS_UNORDERED_ACCESS) {
        return Err("UAV layout does not allow unordered access");
    }
    Ok((target, layout))
}

fn constant_range(resource_view: &View) -> Option<(u64, u64)> {
    match resource_view {
        View::Constant(address, size) => Some((*address, u64::from(*size))),
        resource_view => crate::descriptor::host::buffer_range(resource_view),
    }
}

fn read_constants<const N: usize>(address: u64, size: u64) -> Option<[u8; N]> {
    let address = usize::try_from(address).ok()?;
    address.checked_add(N)?;
    if address == 0 || size < N as u64 || regions::touches_taken(address, N) {
        return None;
    }
    let mut raw_bytes = [0; N];
    host::read_into(address as *const u8, &mut raw_bytes).then_some(raw_bytes)
}

fn constants<const N: usize>(resource_view: Option<View>) -> Option<[u8; N]> {
    let (address, size) = constant_range(&resource_view?)?;
    read_constants(address, size)
}

pub(crate) enum ConstantSlice<const N: usize> {
    Cpu([u8; N]),
    Gpu { buffer: ID3D12Resource, offset: u64 },
}

impl<const N: usize> ConstantSlice<N> {
    pub(crate) fn gpu(&self) -> Option<energy::BufferSlice<'_>> {
        match self {
            Self::Gpu {
                buffer,
                offset: displacement,
            } => Some(energy::BufferSlice {
                resource: buffer,
                offset: *displacement,
                size: N as u32,
            }),
            Self::Cpu(_) => None,
        }
    }

    fn energy<const M: usize>(&self, offsets: [usize; M]) -> energy::Constants<'_, [f32; M]> {
        match self {
            Self::Cpu(raw_bytes) => {
                energy::Constants::Cpu(offsets.map(|location| float(raw_bytes, location)))
            }
            Self::Gpu {
                buffer,
                offset: displacement,
            } => energy::Constants::Gpu(energy::BufferSlice {
                resource: buffer,
                offset: *displacement,
                size: N as u32,
            }),
        }
    }
}

/// Reads a bound constant range where the title's shader reads it. The GPU resource
/// and refresh belong to the consuming list, including on deferred-list boots.
pub(crate) fn resolve_gpu_constant_slice<const N: usize>(
    host_list: &HostList,
    view: Option<View>,
) -> Option<ConstantSlice<N>> {
    let view = view?;
    let (address, size) = constant_range(&view)?;
    let length = u64::from(u32::try_from(N).ok()?);
    if address == 0 || length == 0 || size < length || !length.is_multiple_of(4) {
        return None;
    }
    let finish = address.checked_add(length)?;
    let claimed = regions::touches_taken(usize::try_from(address).ok()?, N);
    let shadow = match view {
        View::Constant(..) if claimed => crate::shadow::find_ahead(address, length),
        View::Constant(..) => crate::shadow::peek_existing(address, length),
        _ => crate::descriptor::host::buffer_copy(&view)
            .filter(|(_, base, raw_bytes)| *base == address && *raw_bytes >= length)
            .map(|(duplicate, _, _)| duplicate.shared()),
    };
    let card_written = host::late() && host::flights_write(address as usize, finish as usize);
    if let Some(shadow) = shadow
        && (!claimed || shadow.only_held())
        && (claimed || shadow.only_held() || card_written || !matches!(view, View::Constant(..)))
    {
        use crate::askwhy::{Ask, Who};
        let displacement = shadow.offset_in(address)?;
        if !displacement.is_multiple_of(4) || shadow.left(address) < length {
            return None;
        }
        shadow.refresh(
            host_list,
            address,
            length,
            Ask::sized(Who::TableCbv, length),
        );
        // The host constants scratch path orders preceding in-flight GPU writes.
        let desc = unsafe { shadow.buffer.GetDesc() };
        let (buffer, displacement) = if (card_written && !shadow.writes_stay())
            || desc
                .Flags
                .contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
        {
            host_list.card_constants_at(&shadow, address, length)?
        } else {
            (shadow.buffer.clone(), displacement)
        };
        host_list.keep(&buffer);
        return Some(ConstantSlice::Gpu {
            buffer,
            offset: displacement,
        });
    }
    if claimed || card_written {
        return None;
    }
    read_constants(address, size).map(ConstantSlice::Cpu)
}

fn snapshot_water_bias(
    host_list: &HostList,
    source: energy::BufferSlice<'_>,
) -> Option<ID3D12Resource> {
    let size = surfaces::BIAS_BYTES as u64;
    energy::validate_slice(&source, size as u32).ok()?;
    let host = host::host()?;
    let buffer = hit::make_buffer(
        &host.device,
        size,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COMMON,
    )
    .ok()?;
    barriers::flush(host_list);
    barriers::card_copy_before(host_list, Some(source.resource), &buffer, false);
    // SAFETY: the validated source range and the dedicated destination are kept by the list.
    unsafe {
        host_list
            .list
            .CopyBufferRegion(&buffer, 0, source.resource, source.offset, size)
    };
    barriers::card_copy_after(host_list, Some(source.resource), &buffer);
    host_list.mark_work();
    host_list.keep(source.resource);
    host_list.keep(&buffer);
    Some(buffer)
}

fn stable_texture(extent: [u32; 2], format: DXGI_FORMAT) -> Result<ID3D12Resource, &'static str> {
    energy::check_extent(extent)?;
    let host = host::host().ok_or("no host device for raw reflections")?;
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(extent[0]),
        Height: extent[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        ..Default::default()
    };
    let mut resource = None;
    // SAFETY: the descriptor describes a single-sampled texture with a typed format.
    unsafe {
        host.device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &descriptor,
            energy::GUIDES_READ,
            None,
            &mut resource,
        )
    }
    .map_err(|_| "creating a raw reflection texture failed")?;
    resource.ok_or("creating a raw reflection texture returned no resource")
}

/// Leaves the reserved texture in its read state between submitted lists.
fn copy_to_stable(
    host_list: &HostList,
    duplicate: &Arc<HostTexture>,
    target: &ID3D12Resource,
    extent: [u32; 2],
    format: DXGI_FORMAT,
) -> Result<(), &'static str> {
    hit::list2(&host_list.list)?;
    let resource = &duplicate.texture;
    energy::check_texture(resource, extent, format)?;
    barriers::flush(host_list);
    let layout = host_list
        .guide_layout_of_now(duplicate, 0)
        .filter(|layout| *layout != crate::barriers::LAYOUT_UNDEFINED)
        .ok_or("raw reflection copy source layout is unknown")?;
    let bracket = (!barriers::holds(layout, ACCESS_COPY_SOURCE))
        .then(|| barriers::around(resource, [0; 6], layout, ACCESS_COPY_SOURCE));
    if let Some([enter, _]) = bracket.as_ref() {
        barriers::record_textures7(&host_list.list7, slice::from_ref(enter));
    }
    let location = |resource: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: borrowed interface is retained by the list before returning.
        pResource: ManuallyDrop::new(Some(unsafe { mem::transmute_copy(resource) })),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    };
    let region = D3D12_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: extent[0],
        bottom: extent[1],
        back: 1,
    };
    let read = energy::GUIDES_READ;
    let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST;
    // SAFETY: both textures cover the same region, with copy-compatible formats.
    unsafe {
        host_list
            .list
            .ResourceBarrier(&[host::transition(target, read, copy_dest)]);
        host_list.list.CopyTextureRegion(
            &location(target),
            0,
            0,
            0,
            &location(resource),
            Some(&region),
        );
        host_list
            .list
            .ResourceBarrier(&[host::transition(target, copy_dest, read)]);
    }
    if let Some([_, back]) = bracket.as_ref() {
        barriers::record_textures7(&host_list.list7, slice::from_ref(back));
    }
    host_list.mark_work();
    host_list.hold(Box::new(duplicate.clone()));
    host_list.keep(target);
    Ok(())
}

fn boot_rays(frame: BootFrame, extent: [u32; 2]) -> Result<ID3D12Resource, &'static str> {
    let mut visited = seen();
    if frame.generation != state::boot_generation() {
        return Err("the ray words belong to a retired render generation");
    }
    if let Some((generation, size, rays)) = &visited.boot_rays
        && *generation == frame.generation
        && *size == extent
    {
        return Ok(rays.clone());
    }
    let rays = stable_texture(extent, DXGI_FORMAT_R32_UINT)?;
    visited.boot_rays = Some((frame.generation, extent, rays.clone()));
    Ok(rays)
}

fn word(raw_bytes: &[u8], location: usize) -> u32 {
    u32::from_le_bytes([
        raw_bytes[location],
        raw_bytes[location + 1],
        raw_bytes[location + 2],
        raw_bytes[location + 3],
    ])
}

fn float(raw_bytes: &[u8], location: usize) -> f32 {
    f32::from_bits(word(raw_bytes, location))
}

fn frame_constants(lookup: Lookup<'_>) -> Option<[u8; FRAME_BYTES]> {
    constants(lookup(FRAME.0, FRAME.1))
}

fn frame_value(lookup: Lookup<'_>) -> Option<u32> {
    frame_constants(lookup).map(|raw_bytes| word(&raw_bytes, FRAME_VALUE))
}

fn live_render() -> Result<[u32; 2], &'static str> {
    if state::boot_mode() {
        return dlss::raw_render().ok_or("no live render size");
    }
    dlss::live_sizes()
        .map(|(render, _)| render)
        .ok_or("no live render size")
}

fn trace_grid(render: [u32; 2]) -> [u32; 2] {
    if rrhit::full_res_reflections() {
        render
    } else {
        render.map(|this_render| this_render.div_ceil(2))
    }
}

fn asked() -> bool {
    state::decision().0
}

fn sighted(observed: Option<u32>, sight: Sight) -> Token {
    if observed.is_some() {
        return state::note_sight(observed, sight);
    }
    blocked(FRAME_UNREADABLE);
    state::note_sight(None, Sight::Blocked);
    Token::STOCK
}

fn token_at(observed: Option<u32>) -> Token {
    let token = state::token_of(observed);
    if token.issued && observed == Some(token.title_frame) {
        token
    } else {
        Token::STOCK
    }
}

fn refuse(token: Token, reason: &'static str) {
    if token.raw {
        state::taint(Taint::Refused(reason));
    } else {
        if !OUTPUT_REFUSALS.contains(&reason) {
            blocked(reason);
        }
        state::note_sight(Some(token.title_frame), Sight::Blocked);
    }
}

/// The token one of the five programs binds under: found by the frame value in its own scene constants, stock, counted and tainting a raw frame when that value is missing or unexplained. The dither declares no frame constants: it is bound by the value its table holds when a token explains it, else by the newest two tokens.
pub(crate) fn bind_token(program: u64, lookup: Lookup<'_>) -> Token {
    if let Some(frame) = state::boot_frame() {
        return frame.token;
    }
    if program == state::MATERIAL {
        return state::bind_dither(frame_value(lookup));
    }
    let value = frame_value(lookup);
    if value.is_none() {
        blocked(FRAME_UNREADABLE);
    }
    state::bind(program, value)
}

fn surface_capture_frame(
    boot: Option<BootFrame>,
    lookup: Lookup<'_>,
) -> Option<surfaces::FrameKey> {
    let token = boot.map_or_else(|| token_at(frame_value(lookup)), |frame| frame.token);
    if !token.raw || !token.knobs.guides {
        return None;
    }
    match boot {
        Some(_) => surfaces::capture_key(),
        None => Some(surfaces::FrameKey::Legacy(state::frame_of(token))),
    }
}

/// Runs what the raw chain owes after a title compute dispatch of `program`; true when a host pass was recorded and the title's state must be set again.
pub(crate) fn dispatched(
    host_list: &HostList,
    program: u64,
    lookup: Lookup<'_>,
    boot: Option<BootFrame>,
) -> bool {
    let Some(role) = state::role_of(program) else {
        return false;
    };
    if surfaces::captures(program)
        && let Some(lookup_key) = surface_capture_frame(boot, lookup)
    {
        if indirect::condition().is_some() {
            // A zero-count indirect dispatch does not produce readable guides.
            surfaces::note_predicated_capture();
        } else {
            surfaces::note(host_list, lookup_key, program, lookup, || {
                let (slot, dwords) = surfaces::FRAME;
                match resolve_gpu_constant_slice::<{ surfaces::BIAS_BYTES }>(
                    host_list,
                    lookup(slot, dwords),
                )? {
                    ConstantSlice::Cpu(raw_bytes) => surfaces::Bias::of_bytes(&raw_bytes),
                    gpu => {
                        let backing = gpu.gpu()?;
                        let buffer = snapshot_water_bias(host_list, backing)?;
                        surfaces::Bias::of_slice(energy::BufferSlice {
                            resource: &buffer,
                            offset: 0,
                            size: surfaces::BIAS_BYTES as u32,
                        })
                    }
                }
            });
        }
    }
    if let Some(frame) = boot {
        return boot_dispatched(host_list, frame, role, lookup);
    }
    match role {
        Role::Sibling | Role::Cull => false,
        Role::Prepass => {
            rays_seen(lookup);
            false
        }
        Role::Resolve => resolved(host_list, lookup),
        Role::Water => layered(host_list, layers::Layer::Water, lookup),
        Role::Alpha => layered(host_list, layers::Layer::Alpha, lookup),
        Role::StockOnly => {
            sighted(frame_value(lookup), Sight::StockOnly);
            false
        }
        Role::SsrVariant => {
            sighted(frame_value(lookup), Sight::SsrVariant);
            false
        }
        Role::ComputeForm => {
            sighted(frame_value(lookup), Sight::ComputeForm);
            false
        }
        Role::ComputeTrace => {
            let token = sighted(frame_value(lookup), Sight::ComputeForm);
            if token.raw || (token.issued && asked()) {
                capture(host_list, lookup, COMPUTE_TRACE, None, token);
            }
            false
        }
    }
}

fn boot_dispatched(host_list: &HostList, frame: BootFrame, role: Role, lookup: Lookup<'_>) -> bool {
    let token = frame.token;
    let recorded = match role {
        Role::Prepass => {
            if let Err(reason) =
                live_render().and_then(|render| remember_boot_prepass(frame, render, lookup))
            {
                blocked(reason);
                state::boot_refused(frame, reason);
            }
            return false;
        }
        Role::Cull => {
            let waiting = seen().take_boot_prepass_rays(frame);
            if let Some((_, rays, grid)) = waiting {
                let save = || {
                    let target = boot_rays(frame, grid)?;
                    copy_to_stable(host_list, &rays, &target, grid, DXGI_FORMAT_R32_UINT)
                };
                match save() {
                    Ok(()) => state::boot_producer(host_list, frame, Producer::Rays),
                    Err(reason) => {
                        blocked(reason);
                        state::boot_refused(frame, reason);
                    }
                }
            }
            return false;
        }
        Role::Resolve => boot_opaque(host_list, frame, || {
            opaque(host_list, lookup, token, Some(frame))
        }),
        Role::Water | Role::Alpha => {
            let layer = if role == Role::Water {
                layers::Layer::Water
            } else {
                layers::Layer::Alpha
            };
            boot_layer(host_list, frame, layer, layer_bindings(host_list, lookup))
        }
        Role::ComputeTrace => {
            boot_trace(host_list, frame, lookup, COMPUTE_TRACE, None);
            return false;
        }
        Role::Sibling | Role::ComputeForm => return false,
        Role::StockOnly | Role::SsrVariant => {
            // Some stock programs run for secondary views. The primary energy/hit stamps
            // determine whether this evaluate consumed a complete raw view.
            return false;
        }
    };
    if let Err(reason) = recorded {
        if !OUTPUT_REFUSALS.contains(&reason) {
            blocked(reason);
        }
        if role != Role::Resolve && reason == SHARED_BINDING {
            state::boot_refused(frame, reason);
        }
        return false;
    }
    true
}

fn remember_boot_prepass(
    frame: BootFrame,
    render: [u32; 2],
    lookup: Lookup<'_>,
) -> Result<(), &'static str> {
    let grid = trace_grid(render);
    let rays = input(lookup, RAYS, "the opaque ray words are unavailable")?;
    // Cull rewrites the ray words in place. Keep the source until that dispatch.
    seen().boot_prepass_rays = Some((frame, rays.copy, grid));
    Ok(())
}

fn rays_seen(lookup: Lookup<'_>) {
    let token = token_at(frame_value(lookup));
    if !token.issued || !(token.raw || asked()) {
        return;
    }
    if let Some(rays) = bound(lookup, RAYS) {
        let rays = rays
            .into_input(resource::host_copy)
            .map(|binding| binding.copy);
        seen().rays.put(token, rays);
    }
}

struct Opaque {
    samples: Bound,
    rays: ID3D12Resource,
    title_rays: Option<Arc<HostTexture>>,
    material: Bound,
    exposure: Bound,
    outputs: [Bound; 2],
    scales: ConstantSlice<8>,
    frame: ConstantSlice<FRAME_BYTES>,
    extent: [u32; 2],
}

fn opaque(
    host_list: &HostList,
    lookup: Lookup<'_>,
    token: Token,
    boot: Option<BootFrame>,
) -> Result<Opaque, &'static str> {
    let samples = input(lookup, SAMPLES, "the opaque samples are not bound")?;
    let material = input(lookup, MATERIAL, "the material guide is not bound")?;
    let exposure = input(lookup, EXPOSURE, "the exposure is not bound")?;
    let outputs = [
        opaque_output(host_list, lookup, 0)?,
        opaque_output(host_list, lookup, 1)?,
    ];
    let extent = live_render()?;
    let (rays, title_rays) = if let Some(boot) = boot {
        boot_opaque_rays(host_list, boot, extent)?
    } else {
        let rays = seen()
            .rays
            .get(token)
            .cloned()
            .ok_or("the ray words of this frame were not seen")??;
        (rays.texture.clone(), Some(rays))
    };
    let scales = resolve_gpu_constant_slice(host_list, lookup(SCALES.0, SCALES.1))
        .ok_or("the energy scale constants have no usable backing")?;
    let frame = resolve_gpu_constant_slice(host_list, lookup(FRAME.0, FRAME.1))
        .ok_or("the frame constants have no usable backing")?;
    Ok(Opaque {
        samples,
        rays,
        title_rays,
        material,
        exposure,
        outputs,
        scales,
        frame,
        extent,
    })
}

fn boot_opaque_rays(
    host_list: &HostList,
    frame: BootFrame,
    extent: [u32; 2],
) -> Result<(ID3D12Resource, Option<Arc<HostTexture>>), &'static str> {
    hit::list2(&host_list.list)?;
    let waiting = seen().take_boot_prepass_rays(frame);
    if let Some((_, rays, _)) = waiting {
        require_own(&rays)?;
        state::boot_producer(host_list, frame, Producer::Rays);
        Ok((rays.texture.clone(), Some(rays)))
    } else {
        Ok((boot_rays(frame, trace_grid(extent))?, None))
    }
}

struct Readable<'a> {
    list: &'a HostList,
    back: Vec<Texture>,
}

impl Drop for Readable<'_> {
    fn drop(&mut self) {
        barriers::record_textures7(&self.list.list7, &self.back);
    }
}

/// Brackets reads of already validated own-memory inputs.
fn readable<'a, 'tex>(
    host_list: &'a HostList,
    reads: impl IntoIterator<Item = &'tex Arc<HostTexture>>,
) -> Result<Readable<'a>, &'static str> {
    barriers::flush(host_list);
    let mut finished: Vec<*const HostTexture> = Vec::new();
    let (mut destination, mut back) = (Vec::new(), Vec::new());
    for duplicate in reads {
        if finished.contains(&Arc::as_ptr(duplicate)) {
            continue;
        }
        finished.push(Arc::as_ptr(duplicate));
        match host_list.guide_layout_of_now(duplicate, 0) {
            None => {}
            Some(crate::barriers::LAYOUT_UNDEFINED) => {
                return Err("a raw reflection input has no defined layout");
            }
            Some(layout) if barriers::holds(layout, crate::barriers::ACCESS_SHADER_RESOURCE) => {}
            Some(layout) => {
                let [enter, leave] = barriers::around(
                    &duplicate.texture,
                    [0; 6],
                    layout,
                    crate::barriers::ACCESS_SHADER_RESOURCE,
                );
                destination.push(enter);
                back.push(leave);
            }
        }
    }
    if !destination.is_empty() {
        host_list.mark_work();
        barriers::record_textures7(&host_list.list7, &destination);
    }
    Ok(Readable {
        list: host_list,
        back,
    })
}

fn record_energy(
    host_list: &HostList,
    token: Token,
    opaque: &Opaque,
    boot: Option<BootFrame>,
) -> Result<(), &'static str> {
    let reads = [
        &opaque.samples.copy,
        &opaque.material.copy,
        &opaque.exposure.copy,
    ];
    let _readable = readable(host_list, reads.into_iter().chain(&opaque.title_rays))?;
    let fault = state::fault();
    let ray_grid = trace_grid(opaque.extent);
    let readback = energy::record(
        host_list,
        energy::Inputs {
            samples: opaque.samples.resource(),
            rays: &opaque.rays,
            ray_grid,
            material: opaque.material.resource(),
            material_srv: opaque.material.srv(),
            exposure: opaque.exposure.resource(),
            exposure_srv: opaque.exposure.srv(),
        },
        [opaque.outputs[0].target(), opaque.outputs[1].target()],
        opaque.extent,
        energy::Params {
            scales: opaque.scales.energy([0, 4]),
            frame: opaque.frame.energy([0x190, 0x90, 0x74]),
            keep_mask: token.knobs.keep,
            force_unit_factor: unit_factor(fault),
            tint: tint(fault),
        },
        state::words_asked().then(|| u64::from(token.serial)),
    )?;
    if let Some(frame) = boot {
        state::boot_producer(host_list, frame, Producer::Energy);
    } else {
        state::note_energy();
    }
    if let Some(readback) = readback {
        let mut visited = seen();
        if visited.readbacks.len() >= READBACKS_KEPT {
            visited.readbacks.remove(0);
        }
        visited.readbacks.push(readback);
    }
    Ok(())
}

fn boot_opaque(
    host_list: &HostList,
    frame: BootFrame,
    bindings: impl FnOnce() -> Result<Opaque, &'static str>,
) -> Result<(), &'static str> {
    let result =
        bindings().and_then(|opaque| record_energy(host_list, frame.token, &opaque, Some(frame)));
    if let Err(reason) = result {
        state::boot_refused(frame, reason);
    }
    result
}

fn resolved(host_list: &HostList, lookup: Lookup<'_>) -> bool {
    let Some(value) = frame_value(lookup) else {
        state::forget_resolve();
        sighted(None, Sight::Resolve);
        return false;
    };
    let token = token_at(Some(value));
    if !token.issued || !(token.raw || asked()) {
        state::resolved(value, true);
        return false;
    }
    let result = opaque(host_list, lookup, token, None).and_then(|bindings| {
        if token.raw {
            record_energy(host_list, token, &bindings, None)?;
        }
        Ok(())
    });
    match result {
        Ok(()) => {
            state::resolved(value, true);
            token.raw
        }
        Err(reason) => {
            if !OUTPUT_REFUSALS.contains(&reason) {
                blocked(reason);
            }
            state::resolved(value, false);
            false
        }
    }
}

struct Layered {
    samples: Bound,
    owners: Bound,
    outputs: [(Bound, u32); 2],
    extent: [u32; 2],
}

fn layer_outputs(
    results: [Result<(Bound, u32), &'static str>; 2],
) -> Result<[(Bound, u32); 2], &'static str> {
    match results {
        [Err(SHARED_BINDING), _] | [_, Err(SHARED_BINDING)] => Err(SHARED_BINDING),
        [Ok(first), Ok(second)] => Ok([first, second]),
        [Ok(only), Err(_)] | [Err(_), Ok(only)] => Ok([only.clone(), only]),
        [Err(first), Err(second)] => {
            blocked_output(OUTPUT_REFUSALS[2], LAYER_OUTPUTS[0], first);
            blocked_output(OUTPUT_REFUSALS[3], LAYER_OUTPUTS[1], second);
            Err(OUTPUT_REFUSALS[2])
        }
    }
}

fn layer_bindings(host_list: &HostList, lookup: Lookup<'_>) -> Result<Layered, &'static str> {
    let outputs = LAYER_OUTPUTS.map(|slot| {
        let (target, layout) = output(host_list, lookup, slot, true)?;
        if target.format() != DXGI_FORMAT_R32_UINT {
            return Err("UAV does not hold packed R32_UINT reflection color");
        }
        Ok((target, layout))
    });
    let outputs = layer_outputs(outputs)?;
    let samples = input(lookup, LAYER_SAMPLES, "the layer samples are not bound")?;
    let owners = input(lookup, LAYER_OWNERS, "the layer owners are not bound")?;
    Ok(Layered {
        samples,
        owners,
        outputs,
        extent: live_render()?,
    })
}

fn record_layer(
    host_list: &HostList,
    layer: layers::Layer,
    token: Token,
    layered: &Layered,
) -> Result<(), &'static str> {
    let [(first, _), (second, _)] = &layered.outputs;
    if [first, second].iter().any(|output| {
        output.resource() == layered.samples.resource()
            || output.resource() == layered.owners.resource()
    }) {
        return Err("a layer output aliases a layer input");
    }
    let pass = layers::plan(
        layer,
        layers::Inputs {
            samples: layered.samples.resource(),
            sample_format: layered.samples.format(),
            sample_srv: layered.samples.srv(),
            owners: layered.owners.resource(),
            owner_srv: layered.owners.srv(),
        },
        [first.target(), second.target()],
        layered.extent,
        token.knobs.keep,
        tint(state::fault()),
    )?;
    let _readable = readable(host_list, [&layered.samples.copy, &layered.owners.copy])?;
    let (destination, back): (Vec<_>, Vec<_>) = layered
        .outputs
        .iter()
        .enumerate()
        .filter_map(|(index, (target, layout))| {
            let same = index == 1 && first.resource() == second.resource();
            (!same && !barriers::holds(*layout, ACCESS_UNORDERED_ACCESS))
                .then(|| surfaces::bracket(target.resource(), surfaces::Use::Write, *layout))
        })
        .map(|[enter, leave]| (enter, leave))
        .unzip();
    barriers::record_textures7(&host_list.list7, &destination);
    pass.record(host_list);
    barriers::record_textures7(&host_list.list7, &back);
    Ok(())
}

fn boot_layer(
    host_list: &HostList,
    frame: BootFrame,
    layer: layers::Layer,
    bindings: Result<Layered, &'static str>,
) -> Result<(), &'static str> {
    let result =
        bindings.and_then(|bindings| record_layer(host_list, layer, frame.token, &bindings));
    state::boot_producer(
        host_list,
        frame,
        Producer::Layer {
            recorded: result.is_ok(),
        },
    );
    result
}

fn layered(host_list: &HostList, layer: layers::Layer, lookup: Lookup<'_>) -> bool {
    let token = sighted(frame_value(lookup), Sight::Sibling);
    if !token.issued || !(token.raw || asked()) {
        return false;
    }
    let bindings = match layer_bindings(host_list, lookup) {
        Ok(bindings) => bindings,
        Err(reason) => {
            refuse(token, reason);
            return false;
        }
    };
    if !token.raw {
        return false;
    }
    match record_layer(host_list, layer, token, &bindings) {
        Ok(()) => state::note_layer(),
        Err(reason) => state::taint(Taint::Refused(reason)),
    }
    true
}

fn with_boot_view<T>(
    frame: BootFrame,
    depth: &ID3D12Resource,
    render: [u32; 2],
    callback: impl FnOnce(&mut BootView) -> T,
) -> Result<T, &'static str> {
    let mut visited = seen();
    let grid = trace_grid(render);
    if frame.generation != state::boot_generation() {
        return Err("the trace belongs to a retired render generation");
    }
    visited
        .boot_views
        .retain(|resource_view| resource_view.generation == frame.generation);
    let index = match visited.boot_views.iter().position(|resource_view| {
        resource_view.depth == *depth
            && resource_view.render == render
            && resource_view.grid == grid
    }) {
        Some(index) => index,
        None => {
            if visited.boot_views.len() >= 4 {
                return Err("too many raw reflection depth routes");
            }
            let host = host::host().ok_or("no host device for raw reflection trace")?;
            visited.boot_views.push(BootView {
                generation: frame.generation,
                depth: depth.clone(),
                render,
                grid,
                distance: stable_texture(grid, DXGI_FORMAT_R16G16_FLOAT)?,
                owners: stable_texture(grid, DXGI_FORMAT_R32_UINT)?,
                stamp: hit::boot_stamp(&host.device)?,
                clock: hit::clock()?,
                captures: Vec::new(),
            });
            visited.boot_views.len() - 1
        }
    };
    Ok(callback(&mut visited.boot_views[index]))
}

fn matches_viewport(render: [u32; 2], viewport: [f32; 4]) -> bool {
    let [x, y, w, h] = viewport;
    x == 0.0
        && y == 0.0
        && w.is_finite()
        && h.is_finite()
        && [w, h].map(|item| item.round() as u32) == render
}

fn boot_trace(
    host_list: &HostList,
    frame: BootFrame,
    lookup: Lookup<'_>,
    slots: [Slot; 3],
    viewport: Option<[f32; 4]>,
) {
    let capture = || {
        let render = live_render()?;
        if viewport.is_some_and(|viewport| !matches_viewport(render, viewport)) {
            return Ok(());
        }
        let grid = trace_grid(render);
        let depth = bound(lookup, DEPTH).ok_or("the trace depth is not bound")?;
        require_own(&depth.copy)?;
        distance::depth_view(depth.resource(), render)?;
        let distance = input(lookup, slots[0], "the trace distance is not bound")?;
        let owners = input(lookup, slots[1], "the trace owners are not bound")?;
        energy::check_texture(distance.resource(), grid, DXGI_FORMAT_R16G16_FLOAT)?;
        energy::check_texture(owners.resource(), grid, DXGI_FORMAT_R32_UINT)?;
        let camera = constants::<480>(lookup(slots[2].0, slots[2].1))
            .and_then(|raw_bytes| hit::Camera::of_bytes(&raw_bytes))
            .ok_or("the raw trace camera is unavailable")?;
        let pair = [distance.copy.clone(), owners.copy.clone()];
        let reserved = with_boot_view(frame, depth.resource(), render, |resource_view| {
            resource_view.reserve(frame, pair).then(|| {
                (
                    resource_view.distance.clone(),
                    resource_view.owners.clone(),
                    resource_view.stamp.clone(),
                    resource_view.clock.clone(),
                )
            })
        })?;
        let Some((hit, data_words, timestamp, clock)) = reserved else {
            return Ok(());
        };
        // The GPU may execute this producer before an evaluate that recorded first.
        let resource_view = hit::View {
            frame: frame.sequence,
            depth_serial: depth.resource().as_raw() as u64,
            render,
        };
        let stored = (|| {
            copy_to_stable(
                host_list,
                &distance.copy,
                &hit,
                grid,
                DXGI_FORMAT_R16G16_FLOAT,
            )?;
            copy_to_stable(
                host_list,
                &owners.copy,
                &data_words,
                grid,
                DXGI_FORMAT_R32_UINT,
            )?;
            hit::mark_boot(
                host_list,
                &timestamp,
                &clock,
                camera,
                resource_view,
                state::fault() == Some(Fault::Stamp),
            )?;
            host_list.hold(Box::new(depth.copy.clone()));
            Ok::<(), &'static str>(())
        })();
        with_boot_view(frame, depth.resource(), render, |resource_view| {
            if stored.is_ok() {
                if let Some(capture) = resource_view
                    .captures
                    .iter_mut()
                    .find(|capture| capture.frame == frame)
                {
                    capture.camera = Some(camera);
                }
            } else {
                resource_view
                    .captures
                    .retain(|capture| capture.frame != frame || capture.camera.is_some());
            }
        })?;
        stored?;
        Ok::<(), &'static str>(())
    };
    if let Err(reason) = capture() {
        // A secondary draw with a missing descriptor cannot revoke a valid primary capture.
        blocked(reason);
        if reason == SHARED_BINDING {
            state::boot_refused(frame, reason);
        }
    }
}

pub(crate) fn boot_trace_camera(
    frame: BootFrame,
    depth: &ID3D12Resource,
    render: [u32; 2],
    jitter: [f32; 2],
) -> Option<hit::Camera> {
    let visited = seen();
    let camera = visited
        .boot_views
        .iter()
        .find(|resource_view| {
            resource_view.generation == frame.generation
                && resource_view.depth == *depth
                && resource_view.render == render
        })?
        .captures
        .iter()
        .find(|capture| capture.frame == frame)?
        .camera?;
    hit::jitter_matches(camera.jitter_pixels(render), jitter).then_some(camera)
}

pub(crate) fn boot_hit_trace(
    frame: BootFrame,
    depth: &ID3D12Resource,
    render: [u32; 2],
    camera: hit::Camera,
) -> Result<hit::Matched, &'static str> {
    distance::depth_view(depth, render)?;
    with_boot_view(frame, depth, render, |resource_view| hit::Matched {
        distance: resource_view.distance.clone(),
        owners: resource_view.owners.clone(),
        grid: resource_view.grid,
        camera,
        view: hit::View {
            frame: frame.sequence,
            depth_serial: depth.as_raw() as u64,
            render,
        },
        stamp: resource_view.stamp.clone(),
        clock: resource_view.clock.clone(),
    })
}

fn traced(
    host_list: &HostList,
    lookup: Lookup<'_>,
    slots: [Slot; 3],
    viewport: Option<[f32; 2]>,
    token: Token,
) -> Result<(), &'static str> {
    let render = live_render()?;
    if let Some(drawn) = viewport.map(|size| size.map(|this_size| this_size.round() as u32))
        && drawn != render
    {
        let n = OTHER_VIEWS.fetch_add(1, Relaxed) + 1;
        if said(n) {
            tracing::info!(
                "VELO_RR_RAW_TRACE_OTHER_VIEW n={n} viewport={}x{} render={}x{}",
                drawn[0],
                drawn[1],
                render[0],
                render[1]
            );
        }
        return Ok(());
    }
    let distance = bound(lookup, slots[0]).ok_or("the trace distance is not bound")?;
    let owners = bound(lookup, slots[1]).ok_or("the trace owners are not bound")?;
    let camera = constants::<480>(lookup(slots[2].0, slots[2].1))
        .ok_or("the trace view constants are unreadable")?;
    let depth = bound(lookup, DEPTH).ok_or("the trace depth is not bound")?;
    for binding in [&distance, &owners, &depth] {
        require_own(&binding.copy)?;
    }
    let frame = state::frame_of(token);
    let depth_serial = depth.resource().as_raw() as u64;
    let resource_view = match viewport {
        Some(viewport) => hit::View::from_drawn_viewport(frame, depth_serial, viewport)?,
        None => hit::View {
            frame,
            depth_serial,
            render,
        },
    };
    if !token.raw {
        return Ok(());
    }
    hit::note(
        host_list,
        resource_view,
        trace_grid(render),
        distance.resource(),
        owners.resource(),
        &camera,
        state::fault() == Some(Fault::Stamp),
    )?;
    let mut visited = seen();
    if visited.traces.len() >= TRACES_KEPT {
        visited.traces.remove(0);
    }
    visited.traces.push(Traced {
        frame,
        distance: distance.copy,
        owners: owners.copy,
    });
    Ok(())
}

fn capture(
    host_list: &HostList,
    lookup: Lookup<'_>,
    slots: [Slot; 3],
    viewport: Option<[f32; 2]>,
    token: Token,
) {
    if let Err(reason) = traced(host_list, lookup, slots, viewport, token) {
        blocked(reason);
    }
}

/// Whether a pipeline with these stage programs is the drawn form of the reflection trace.
pub(crate) fn trace_stages(mut programs: impl Iterator<Item = u64> + Clone) -> bool {
    programs.clone().any(|program| program == TRACE_VERTEX)
        && programs.any(|program| TRACE_PIXEL.contains(&program))
}

/// Notes the drawn form of the trace for the frame whose constants it carries; a draw at another extent than the render size is another view and is left alone.
pub(crate) fn trace_drawn(host_list: &HostList, viewport: Option<[f32; 4]>, lookup: Lookup<'_>) {
    let Some(viewport) = viewport else { return };
    if let Some(frame) = state::boot_frame() {
        boot_trace(host_list, frame, lookup, DRAWN_TRACE, Some(viewport));
        return;
    }
    let [x, y, w, h] = viewport;
    if x != 0.0 || y != 0.0 {
        return;
    }
    let viewport = Some([w, h]);
    let token = match frame_value(lookup) {
        Some(value) => token_at(Some(value)),
        None => sighted(None, Sight::Sibling),
    };
    if viewport.is_none() || !token.issued || !(token.raw || asked()) {
        return;
    }
    capture(host_list, lookup, DRAWN_TRACE, viewport, token);
}

fn prepare() {
    if PREPARED.load(Relaxed) || !state::preparing() {
        return;
    }
    PREPARED.store(true, Relaxed);
    if !rt::own_compaction() {
        state::note_own_compaction_off();
    }
    let created = |pass: HostPass, result: Result<(), &'static str>| {
        if let Err(why) = result {
            tracing::warn!(
                "VELO_RR_RAW_HOST_PASS pass={} refused=\"{why}\"",
                pass.name()
            );
        }
        state::note_host_pso(pass, result.is_ok());
    };
    created(HostPass::Energy, energy::prepare());
    created(HostPass::Water, layers::prepare());
    created(HostPass::Alpha, layers::prepare());
    created(
        HostPass::Distance,
        distance::prepare().and_then(|()| hit::prepare()),
    );
    if state::words_asked()
        && let Err(why) = energy::prepare_counts()
    {
        tracing::warn!("VELO_RR_RAW_WORDS refused=\"{why}\"");
    }
}

fn poll_words() {
    seen().readbacks.retain(|readback| match readback.poll() {
        Ok(Some(counts)) => {
            state::note_words(state::Words {
                serial: counts.serial as u16,
                sentinel: counts.sentinel,
                canon_nan: counts.canon_nan,
            });
            false
        }
        Ok(None) => true,
        Err(_) => false,
    });
}

fn unit_factor(fault: Option<Fault>) -> f32 {
    if fault == Some(Fault::Energy) {
        1.0
    } else {
        0.0
    }
}

fn tint(fault: Option<Fault>) -> f32 {
    if fault == Some(Fault::Tint) { 1.3 } else { 1.0 }
}

const STAMP_POLLS: usize = 16;

fn drain_stamps(
    mut poll: impl FnMut() -> Result<Option<(u64, hit::Stamp)>, (u64, &'static str)>,
    mut summary: impl FnMut(u64, bool, Option<&'static str>),
) {
    for _ in 0..STAMP_POLLS {
        match poll() {
            Ok(None) => return,
            Ok(Some((serial, timestamp))) => {
                summary(serial, timestamp == hit::Stamp::Matched, None)
            }
            Err((serial, reason)) => summary(serial, false, Some(reason)),
        }
    }
}

pub(crate) fn poll_stamps() {
    state::poll_boot_reports();
    drain_stamps(hit::poll_stamp, |serial, matched, lost| {
        if let Some(reason) = lost {
            blocked(reason);
        }
        state::stamped(serial, matched);
    });
}

fn present_armed(host_list: &HostList) {
    prepare();
    poll_stamps();
    poll_words();
    let present = queue::presented();
    if present.is_multiple_of(120) {
        let counts = surfaces::counts();
        tracing::info!(
            present,
            water_captured = counts.water_captured,
            glass_captured = counts.glass_captured,
            water_recorded = counts.water_recorded,
            glass_recorded = counts.glass_recorded,
            water_dropped = counts.water_dropped,
            glass_dropped = counts.glass_dropped,
            owners_dropped = counts.owners_dropped,
            water_no_owners = counts.water_no_owners,
            glass_no_owners = counts.glass_no_owners,
            water_unused = counts.water_unused,
            glass_unused = counts.glass_unused,
            water_superseded = counts.water_superseded,
            glass_superseded = counts.glass_superseded,
            ring_miss = counts.ring_miss,
            predicated_captures = counts.predicated_captures,
            "VELO_RR_RAW_SURFACES"
        );
    }
    let clock = if state::boot_mode() {
        Some(present + 1)
    } else {
        state::clock()
    };
    if let Some(clock) = clock
        && let Err(reason) = hit::present(host_list, clock)
    {
        blocked(reason);
    }
}

fn present_with(armed: bool, run: impl FnOnce()) {
    if armed {
        run();
    }
}

/// The present-time work of an armed boot: host passes are prepared once, late reports are read and the clock of the next frame is written.
pub(crate) fn present(host_list: &HostList) {
    present_with(armed(), || present_armed(host_list));
}

/// The token an upscaler evaluate runs under: the one the opaque resolve of this frame ran under.
pub(crate) fn begin_eval(reconstruction_capable: bool) -> state::Eval {
    if !armed() || state::boot_mode() {
        return state::Eval::STOCK;
    }
    let eval = state::begin_eval(reconstruction_capable);
    EVAL_RAW.store(eval.raw, Relaxed);
    eval
}

/// Reports how the evaluate begun last ended; false means the result must not count as an RR fallback.
pub(crate) fn evaluated(reconstructed: Option<bool>) -> bool {
    state::boot_mode() || state::evaluated(reconstructed)
}

/// Whether the resolve snapshot of the stock hit distance has no reader this frame: the frame being recorded and the last evaluate are both raw.
pub(crate) fn replaces_snapshot() -> bool {
    replaces_hit() && frame_token().raw
}

/// Whether the evaluate being recorded takes its hit distance from the raw chain instead of the resolve snapshot.
pub(crate) fn replaces_hit() -> bool {
    armed() && (state::boot_mode() || EVAL_RAW.load(Relaxed))
}

fn hit_chain(
    host_list: &HostList,
    token: Token,
    depth: &ID3D12Resource,
    diffuse_albedo: &ID3D12Resource,
    targets: guides::Targets<'_>,
    render: [u32; 2],
    jitter: [f32; 2],
) -> Result<(), &'static str> {
    let frame = state::frame_of(token);
    let trace = hit::take(
        hit::View {
            frame,
            depth_serial: depth.as_raw() as u64,
            render,
        },
        jitter,
    )?;
    let copies = seen()
        .traces
        .iter()
        .rev()
        .find(|traced| {
            traced.frame == frame
                && traced.distance.texture == trace.distance
                && traced.owners.texture == trace.owners
        })
        .map(|traced| (traced.distance.clone(), traced.owners.clone()))
        .ok_or("the trace of this frame is no longer held")?;
    let _readable = readable(host_list, [&copies.0, &copies.1])?;
    record_surface_chain(
        host_list,
        &trace,
        depth,
        diffuse_albedo,
        targets,
        jitter,
        token,
        Some(surfaces::FrameKey::Legacy(frame)),
    )
}

/// Records the optional layers with the matched trace's frame key and keeps their
/// title-resource transitions active until all guide passes have been recorded.
pub(crate) fn record_surface_chain(
    host_list: &HostList,
    trace: &hit::Matched,
    depth: &ID3D12Resource,
    diffuse_albedo: &ID3D12Resource,
    targets: guides::Targets<'_>,
    jitter: [f32; 2],
    token: Token,
    lookup_key: Option<surfaces::FrameKey>,
) -> Result<(), &'static str> {
    let render = trace.view.render;
    let surface_guides = token.raw && token.knobs.guides;
    let retained = lookup_key
        .filter(|_| surface_guides)
        .map(surfaces::take_for_eval)
        .unwrap_or_default();
    let policy = if surface_guides {
        surfaces::GuidePolicy::Surfaces
    } else {
        surfaces::GuidePolicy::Off
    };
    let mut layers = retained.layers(
        host_list,
        surfaces::Scene {
            depth,
            render,
            grid: trace.grid,
            diffuse_albedo,
            policy,
        },
    );
    let inputs = ChainInputs {
        water: layers.water.take(),
        glass: layers.glass.take(),
        motion: None,
    };
    let (water, glass) = (inputs.water.is_some(), inputs.glass.is_some());
    let result = record_chain(
        host_list,
        trace,
        depth,
        targets,
        render,
        jitter,
        token.serial,
        inputs,
    );
    drop(layers);
    result.map(|_| surfaces::note_recorded(water, glass))
}

/// Optional surface plans share the same trace, scene depth and output textures.
struct ChainInputs<'a> {
    pub water: Option<guides::water::Inputs<'a>>,
    pub glass: Option<guides::glass::Inputs<'a>>,
    pub motion: Option<guides::ChainMotion<'a>>,
}

fn record_chain<'a>(
    host_list: &HostList,
    trace: &'a hit::Matched,
    depth: &'a ID3D12Resource,
    targets: guides::Targets<'a>,
    render: [u32; 2],
    jitter: [f32; 2],
    serial: u16,
    inputs: ChainInputs<'a>,
) -> Result<guides::ChainOutput<'a>, &'static str> {
    guides::record_chain(
        host_list,
        guides::Chain {
            trace,
            depth,
            targets,
            render,
            jitter,
            serial,
            water: inputs.water,
            glass: inputs.glass,
            motion: inputs.motion,
        },
    )
}

/// Writes the raw hit distance of the evaluated frame into the decode targets; false binds no hit distance and taints the frame.
pub(crate) fn guide_hit(
    host_list: &HostList,
    depth: Option<&ID3D12Resource>,
    diffuse_albedo: &ID3D12Resource,
    targets: guides::Targets<'_>,
    render: [u32; 2],
    jitter: [f32; 2],
) -> bool {
    let token = state::evaluating();
    let stored = match depth {
        Some(depth) if token.raw => hit_chain(
            host_list,
            token,
            depth,
            diffuse_albedo,
            targets,
            render,
            jitter,
        ),
        Some(_) => Err("the evaluated frame is not raw"),
        None => Err("the evaluate has no depth"),
    };
    if let Err(reason) = stored {
        state::taint(Taint::Refused(reason));
    }
    state::note_hit_bound(stored.is_ok());
    stored.is_ok()
}

/// Drops what the chain holds of the title's resources, on the teardown of ray reconstruction.
pub(crate) fn clear() {
    surfaces::clear();
    if !armed() {
        return;
    }
    poll_stamps();
    state::reset_boot_generation();
    hit::clear();
    guides::clear();
    let mut visited = seen();
    visited.rays.clear();
    visited.boot_prepass_rays = None;
    visited.boot_rays = None;
    visited.boot_views.clear();
    visited.traces.clear();
    visited.readbacks.clear();
    EVAL_RAW.store(false, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rrraw_resolve_output_accepts_uav_layouts_and_refuses_srv_layouts_and_counters() {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut test_setup = energy::tests::Fixture::on_device(host.device.clone());
        let texture = test_setup.texture(
            [4, 4],
            DXGI_FORMAT_R32_UINT,
            4,
            &[0; 64],
            energy::GUIDES_READ,
            true,
        );
        let read_only = stable_texture([4, 4], DXGI_FORMAT_R32_UINT).unwrap();
        for (layout, opaque) in [
            (D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS, true),
            (D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS, true),
            (D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, false),
            (D3D12_BARRIER_LAYOUT_COMMON, false),
            (D3D12_BARRIER_LAYOUT_UNDEFINED, false),
        ] {
            let resolve = |_| {
                Some(Bound {
                    copy: Arc::new(HostTexture::new_for_test(texture.clone(), layout.0 as u32)),
                    words: None,
                    title: std::ptr::null(),
                })
            };
            assert_eq!(
                output_view(&list, View::Unordered(1, 0, None), resolve, false).is_ok(),
                opaque
            );
            assert_eq!(
                output_view(&list, View::Unordered(1, 0, None), resolve, true)
                    .map(|(_, layout)| layout),
                if layout == D3D12_BARRIER_LAYOUT_UNDEFINED {
                    Err("UAV layout is UNDEFINED")
                } else {
                    Ok(layout.0 as u32)
                }
            );
            assert_eq!(
                output_view(&list, View::Shader(1, None), resolve, true).err(),
                Some("descriptor is an SRV")
            );
            assert_eq!(
                output_view(&list, View::Unordered(1, 2, None), resolve, true).err(),
                Some("UAV has a counter")
            );
        }
        let forged = |_| {
            Some(Bound {
                copy: Arc::new(HostTexture::new_for_test(
                    read_only,
                    crate::barriers::LAYOUT_COMMON,
                )),
                words: None,
                title: std::ptr::null(),
            })
        };
        assert_eq!(
            output_view(&list, View::Unordered(1, 0, None), forged, true).err(),
            Some("host texture lacks ALLOW_UNORDERED_ACCESS")
        );
        list.close();
    }

    #[test]
    fn rrraw_layer_prefers_local_then_ordered_then_tracked_uav_layout() {
        use crate::barriers::{
            ACCESS_SHADER_RESOURCE, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, around,
        };
        let shader_resource = D3D12_BARRIER_LAYOUT_SHADER_RESOURCE.0 as u32;
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut test_setup = energy::tests::Fixture::on_device(host.device.clone());
        let texture = test_setup.texture(
            [4, 4],
            DXGI_FORMAT_R32_UINT,
            4,
            &[0; 64],
            energy::GUIDES_READ,
            true,
        );
        let duplicate = Arc::new(HostTexture::new_for_test(texture, shader_resource));
        let layout = || {
            output_view(
                &list,
                View::Unordered(1, 0, None),
                |_| {
                    Some(Bound {
                        copy: duplicate.clone(),
                        words: None,
                        title: std::ptr::null(),
                    })
                },
                true,
            )
        };
        assert_eq!(layout().unwrap().1, shader_resource);
        let prefix = Arc::new(vec![(duplicate.clone(), Some(LAYOUT_UNORDERED_ACCESS))]);
        let lookup_key = surfaces::FrameKey::Legacy(1);
        surfaces::submitted(lookup_key, prefix.clone(), || {
            let packed = layout().unwrap();
            assert_eq!(packed.1, LAYOUT_UNORDERED_ACCESS);
            let [left, right] = layer_outputs([Err("descriptor is an SRV"), Ok(packed)]).unwrap();
            assert!(
                Arc::ptr_eq(&left.0.copy, &right.0.copy),
                "write only the packed UAV"
            );
        });

        let [mut barrier, _] = around(
            &duplicate.texture,
            [0; 6],
            shader_resource,
            ACCESS_SHADER_RESOURCE,
        );
        barrier.layout = [LAYOUT_UNORDERED_ACCESS, shader_resource];
        list.stated_all(
            std::slice::from_ref(&duplicate),
            &[barrier],
            &[(0, false)],
            false,
        );
        assert_eq!(layout().unwrap().1, shader_resource);
        surfaces::submitted(lookup_key, prefix.clone(), || {
            assert_eq!(layout().unwrap().1, shader_resource)
        });

        barrier.layout = [shader_resource, LAYOUT_UNDEFINED];
        list.stated_all(
            std::slice::from_ref(&duplicate),
            &[barrier],
            &[(0, false)],
            false,
        );
        surfaces::submitted(lookup_key, prefix, || {
            assert_eq!(layout().err(), Some("UAV layout is UNDEFINED"))
        });
        list.close();
    }

    #[test]
    fn a_pooled_layer_output_refuses_even_with_one_usable_output() {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut test_setup = energy::tests::Fixture::on_device(host.device.clone());
        let resource = test_setup.texture(
            [4, 4],
            DXGI_FORMAT_R32_UINT,
            4,
            &[0; 64],
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            true,
        );
        let target = |pooled| Bound {
            copy: Arc::new(if pooled {
                HostTexture::new_pooled_for_test(
                    resource.clone(),
                    crate::barriers::LAYOUT_UNORDERED_ACCESS,
                )
            } else {
                HostTexture::new_for_test(
                    resource.clone(),
                    crate::barriers::LAYOUT_UNORDERED_ACCESS,
                )
            }),
            words: None,
            title: std::ptr::null(),
        };
        for pooled_slot in LAYER_OUTPUTS {
            let outputs = LAYER_OUTPUTS.map(|slot| {
                output_view(
                    &list,
                    View::Unordered(1, 0, None),
                    |_| Some(target(slot == pooled_slot)),
                    true,
                )
            });
            assert_eq!(layer_outputs(outputs).err(), Some(SHARED_BINDING));
        }
        assert!(list.untouched());
        list.close();
    }

    #[test]
    fn rrraw_resolves_placed_input_to_live_producer_and_refuses_shared_backing() {
        use crate::resource::{
            Memory, placed_view_for_test, release_paging_test_texture, texture_at_address_for_test,
        };

        let extent = [64, 48];
        let memory = Memory::zeroed(1 << 16, 1 << 16).expect("title memory");
        let format = DXGI_FORMAT_R32_UINT.0 as u32;
        let producer = texture_at_address_for_test(memory.address(), format, 4, extent);
        let alias = placed_view_for_test(memory.address(), format, extent);
        assert_eq!(crate::resource::alias_of(alias), Some(producer));

        let producer_copy = crate::resource::host_copy(producer).unwrap();
        let input = texture(View::Shader(alias as usize, None)).unwrap();
        assert!(!Arc::ptr_eq(&input.copy, &producer_copy));
        let resolved = input
            .clone()
            .into_input(crate::resource::host_copy)
            .unwrap();
        assert!(Arc::ptr_eq(&resolved.copy, &producer_copy));
        assert_eq!(resolved.title, producer);

        let pooled = Arc::new(HostTexture::new_pooled_for_test(
            producer_copy.texture.clone(),
            crate::barriers::LAYOUT_UNORDERED_ACCESS,
        ));
        assert_eq!(
            input
                .into_input(|title| {
                    assert_eq!(title, producer);
                    Some(pooled)
                })
                .err(),
            Some(SHARED_BINDING)
        );
        release_paging_test_texture(producer);
        // The title's placed view is retained in its address cache.
        std::mem::forget(memory);
    }

    #[test]
    fn rrraw_refuses_an_alias_view_the_typed_producer_cannot_cast() {
        use crate::resource::{
            Memory, placed_view_for_test, release_paging_test_texture, texture_at_address_for_test,
        };
        let extent = [64, 48];
        let memory = Memory::zeroed(1 << 16, 1 << 16).unwrap();
        let producer =
            texture_at_address_for_test(memory.address(), DXGI_FORMAT_R32_UINT.0 as u32, 4, extent);
        for format in [DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R16G16_FLOAT] {
            let alias = placed_view_for_test(memory.address(), format.0 as u32, extent);
            assert_eq!(crate::resource::alias_of(alias), Some(producer));
            let mut data_words = [0; 10];
            data_words[0] = format.0 as u32;
            assert_eq!(
                input(
                    &|_, _| Some(View::Shader(alias as usize, Some(Arc::new(data_words)))),
                    SAMPLES,
                    "missing"
                )
                .err(),
                Some("raw reflection alias view format is incompatible with its producer")
            );
        }
        release_paging_test_texture(producer);
        // The placed views remain in the address cache.
        std::mem::forget(memory);
    }

    #[test]
    fn rrraw_boot_copies_once_after_cull_and_resolve_uses_live_rays_if_cull_is_skipped() {
        const CASE: &str = "VELO_TEST_RR_RAW_BOOT_RAYS";
        if std::env::var_os(CASE).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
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

        use crate::resource::{Memory, release_paging_test_texture, texture_at_address_for_test};
        let render = [128, 96];
        let grid = trace_grid(render);
        let memory = Memory::zeroed(1 << 16, 1 << 16).unwrap();
        let producer =
            texture_at_address_for_test(memory.address(), DXGI_FORMAT_R32_UINT.0 as u32, 4, grid);
        let source = crate::resource::host_copy(producer).unwrap();
        let lookup = |table, data_word| {
            ((table, data_word) == RAYS).then_some(View::Unordered(producer as usize, 0, None))
        };
        let frame = BootFrame {
            generation: state::boot_generation(),
            sequence: 1,
            id: 1,
            token: Token::STOCK,
        };
        let following = BootFrame {
            sequence: 2,
            id: 2,
            ..frame
        };
        let host = crate::host::host().unwrap();

        remember_boot_prepass(frame, render, &lookup).unwrap();
        assert!(
            seen().boot_rays.is_none(),
            "Prepass keeps only the pending title source"
        );
        let list = host.new_list().unwrap();
        assert!(!boot_dispatched(&list, following, Role::Cull, &forbidden));
        assert!(
            list.untouched(),
            "Cull on another frame leaves the pending source alone"
        );

        let cull = host.new_list().unwrap();
        assert!(!boot_dispatched(&cull, frame, Role::Cull, &forbidden));
        assert!(!cull.untouched(), "the matching Cull records the copy");
        assert!(seen().boot_prepass_rays.is_none());
        let (snapshot, title) = boot_opaque_rays(&cull, frame, render).unwrap();
        assert_ne!(snapshot, source.texture);
        assert!(title.is_none());
        assert!(!boot_dispatched(&list, frame, Role::Cull, &forbidden));
        assert!(list.untouched(), "the second Cull records no work");

        remember_boot_prepass(following, render, &lookup).unwrap();
        let (alive, title) = boot_opaque_rays(&list, following, render).unwrap();
        assert_eq!(alive, source.texture);
        assert!(Arc::ptr_eq(&title.unwrap(), &source));
        assert!(
            seen().boot_prepass_rays.is_none(),
            "Resolve consumes the pending source"
        );
        assert!(!boot_dispatched(&list, following, Role::Cull, &forbidden));
        assert!(
            list.untouched(),
            "Resolve avoids a snapshot when Cull was skipped"
        );
        cull.close();
        list.close();
        release_paging_test_texture(producer);
    }

    #[test]
    fn rrraw_gpu_water_bias_uses_a_dedicated_snapshot() {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let size = surfaces::BIAS_BYTES as u64;
        let source = hit::make_buffer(
            &host.device,
            size,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COMMON,
        )
        .unwrap();
        let (upload, mapped) = host
            .upload_buffer(crate::hostmem::Pool::Bind, size)
            .unwrap();
        let bias_at = size - 4;
        unsafe {
            mapped
                .add(bias_at as usize)
                .cast::<u32>()
                .write_unaligned(0.375f32.to_bits());
            list.list.CopyBufferRegion(&source, 0, &upload, 0, size);
        }
        let snapshot = snapshot_water_bias(
            &list,
            energy::BufferSlice {
                resource: &source,
                offset: 0,
                size: size as u32,
            },
        )
        .unwrap();
        assert_ne!(snapshot, source);
        let readback = hit::make_buffer(
            &host.device,
            4,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )
        .unwrap();
        let barrier = crate::barriers::Buffer::whole(
            [crate::barriers::SYNC_ALL, crate::barriers::SYNC_COPY],
            [
                crate::barriers::ACCESS_SHADER_RESOURCE,
                crate::barriers::ACCESS_COPY_SOURCE,
            ],
            &snapshot,
        );
        crate::barriers::record_buffers(&list, &[barrier]);
        unsafe {
            list.list
                .CopyBufferRegion(&readback, 0, &snapshot, bias_at, 4)
        };
        list.close();
        host.wait_for_t4_test(&[&list]);
        let mut mapped = std::ptr::null_mut();
        unsafe {
            readback
                .Map(
                    0,
                    Some(&D3D12_RANGE { Begin: 0, End: 4 }),
                    Some(&mut mapped),
                )
                .unwrap();
            assert_eq!(mapped.cast::<u32>().read_unaligned(), 0.375f32.to_bits());
            readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }

    #[test]
    fn rrraw_submission_runs_fence_hooks_with_compaction_off() {
        const CASE: &str = "VELO_TEST_RR_RAW_NO_COMPACTION";
        if std::env::var_os(CASE).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .env(CASE, "1")
                .env("VELO_RT_OWN_COMPACTION", "0")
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
        assert!(!crate::rt::own_compaction());
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let called = Arc::new(AtomicBool::new(false));
        let signal = called.clone();
        list.mark_work();
        list.after_signal(move |fence| {
            signal.store(
                fence.queue == crate::queues::GRAPHICS && fence.value != u64::MAX,
                Relaxed,
            );
        });
        list.close();
        host.wait_for_t4_test(&[&list]);
        assert!(called.load(Relaxed));
    }

    fn forbidden(_: usize, _: u64) -> Option<View> {
        panic!("an unarmed boot looked a binding up");
    }

    #[test]
    fn rr_raw_unset_flag_makes_every_wired_entry_a_false_branch() {
        assert!(!armed());
        assert_eq!(state::role_of(state::RESOLVE), None);
        present_with(armed(), || panic!("an unarmed boot ran the present work"));
        assert_eq!(begin_eval(true), state::Eval::STOCK);
        assert!(evaluated(Some(false)));
        assert!(!replaces_hit());
        assert!(!replaces_snapshot());
        clear();
        assert_eq!(PREPARED.load(Relaxed), false);
        assert_eq!(BLOCKS.load(Relaxed), 0);
        assert_eq!(state::evaluating(), Token::STOCK);
        let looked = std::panic::catch_unwind(|| frame_value(&forbidden));
        assert!(
            looked.is_err(),
            "the control: the lookup an armed entry makes does panic here"
        );

        let mut ran = false;
        present_with(true, || ran = true);
        assert!(
            ran,
            "the control: the same call runs the present work when armed"
        );
    }

    #[test]
    fn rr_raw_drawn_trace_is_recognized_by_its_vertex_and_either_pixel_program() {
        for pixel in TRACE_PIXEL {
            assert!(trace_stages([TRACE_VERTEX, pixel].into_iter()));
            assert!(trace_stages([pixel, TRACE_VERTEX].into_iter()));
            assert!(
                !trace_stages([pixel].into_iter()),
                "the control: the pixel program alone is another draw"
            );
        }
        assert!(!trace_stages([TRACE_VERTEX, state::RESOLVE].into_iter()));
        assert!(!trace_stages([TRACE_VERTEX].into_iter()));
    }

    #[test]
    fn rr_raw_fence_delayed_stamp_reports_the_original_serial() {
        use hit::Stamp::{Matched, Mismatched};
        let mut reports = [
            Ok(Some((65_539, Mismatched))),
            Ok(Some((65_540, Matched))),
            Err((65_541, "lost")),
            Ok(None),
            Ok(Some((65_542, Mismatched))),
        ]
        .into_iter();
        let mut verdicts = Vec::new();
        drain_stamps(
            || reports.next().unwrap(),
            |serial, matched, lost| verdicts.push((serial, matched, lost)),
        );
        assert_eq!(
            verdicts,
            [
                (65_539, false, None),
                (65_540, true, None),
                (65_541, false, Some("lost"))
            ]
        );
        let mut total = 0;
        drain_stamps(|| Err((1, "lost")), |_, _, _| total += 1);
        assert_eq!(total, STAMP_POLLS);
    }

    #[test]
    fn rr_raw_taken_constant_range_uses_live_gpu_backing_at_the_bound_offset() {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let title = Box::new([0u32; 512]);
        let address = title.as_ptr() as usize;
        let length = size_of_val(&*title);
        assert!(crate::regions::take(address, length));
        crate::shadow::register(address, address as u64, length as u64);
        struct Registered(usize);
        impl Drop for Registered {
            fn drop(&mut self) {
                crate::regions::untake(self.0);
                crate::shadow::unregister(self.0, self.0 as u64);
            }
        }
        let _registration = Registered(address);
        let resource_view = || Some(View::Constant(address as u64 + 12, 0x340));
        assert!(constants::<FRAME_BYTES>(resource_view()).is_none());
        let frame = resolve_gpu_constant_slice::<FRAME_BYTES>(&list, resource_view()).unwrap();
        assert!(matches!(
            frame.energy([0x190, 0x90, 0x74]),
            energy::Constants::Gpu(_)
        ));
        let slice = frame.gpu().unwrap();
        let backing = crate::shadow::find_ahead(address as u64 + 12, FRAME_BYTES as u64).unwrap();
        assert_eq!(slice.resource, &backing.buffer);
        assert_eq!(
            slice.offset,
            backing.offset_in(address as u64 + 12).unwrap()
        );
        assert_eq!(slice.size, FRAME_BYTES as u32);
        assert!(
            resolve_gpu_constant_slice::<FRAME_BYTES>(
                &list,
                Some(View::Constant(address as u64 + 1, 0x340))
            )
            .is_none()
        );
        assert!(
            resolve_gpu_constant_slice::<FRAME_BYTES>(
                &list,
                Some(View::Constant(address as u64, 8))
            )
            .is_none()
        );
        list.close();
        list.release();
    }

    #[test]
    fn rr_raw_secondary_no_record_does_not_read_descriptors_or_revoke_primary() {
        let render = [2560, 1440];
        let primary = [0.0, 0.0, 2560.0, 1440.0];
        assert!(matches_viewport(render, primary));
        let mut active = Some("primary");
        for viewport in [
            [0.0, 0.0, 1280.0, 720.0],
            [0.0, 4.0, 2560.0, 1440.0],
            [0.0, 0.0, f32::NAN, 1440.0],
        ] {
            if matches_viewport(render, viewport) {
                active = None;
            }
        }
        assert_eq!(active, Some("primary"));
    }

    #[test]
    fn rr_raw_fault_magnitudes_are_the_exact_off_values_without_a_fault() {
        assert_eq!(
            (unit_factor(None).to_bits(), tint(None).to_bits()),
            (0.0f32.to_bits(), 1.0f32.to_bits())
        );
        assert_eq!(
            (unit_factor(Some(Fault::Tint)), tint(Some(Fault::Energy))),
            (0.0, 1.0)
        );
        assert_eq!(
            (unit_factor(Some(Fault::Energy)), tint(Some(Fault::Tint))),
            (1.0, 1.3),
            "the control: each fault moves its own value"
        );
    }

    #[test]
    fn rr_raw_constants_are_read_as_words_and_floats_at_their_offsets() {
        let mut raw_bytes = [0u8; FRAME_BYTES];
        raw_bytes[FRAME_VALUE..FRAME_VALUE + 4].copy_from_slice(&0xdead_beefu32.to_le_bytes());
        raw_bytes[0x190..0x194].copy_from_slice(&1.5f32.to_le_bytes());
        raw_bytes[0x90..0x94].copy_from_slice(&0.25f32.to_le_bytes());
        raw_bytes[0x74..0x78].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(word(&raw_bytes, FRAME_VALUE), 0xdead_beef);
        assert_eq!(
            [float(&raw_bytes, 0x190), float(&raw_bytes, 0x90)],
            [1.5, 0.25]
        );
        assert_eq!(
            float(&raw_bytes, 0x74).to_bits(),
            9,
            "an integer word survives the float carrier bit for bit"
        );
        assert_ne!(
            word(&raw_bytes, FRAME_VALUE - 4),
            0xdead_beef,
            "the control: the neighbouring word is not the frame value"
        );
    }
}
