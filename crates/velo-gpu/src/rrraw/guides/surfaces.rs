use crate::resource;
use crate::rrhit::GpuCamera;
use crate::rrraw;
use crate::texture;
use std::cell::Cell;
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::barriers;
use crate::descriptor::View;
use crate::host::HostList;
use crate::object::This;
use crate::resource::HostTexture;

use super::super::distance::depth_view;
use super::super::energy::{
    BufferSlice, Constants, WriteView, check_texture, texture_desc, validate_slice,
};
use super::super::hit::Camera;
use super::super::state;
use super::{glass, ray_views, water};

pub(crate) type Slot = (usize, u64);
pub(crate) type Lookup<'a> = &'a dyn Fn(usize, u64) -> Option<View>;

pub(crate) const FRAME: Slot = (0, 1032);
pub(crate) const WATER_SURFACE: Slot = (1, 72);
pub(crate) const WATER_DEPTH: Slot = (1, 24);
pub(crate) const WATER_HIT: Slot = (1, 120);
pub(crate) const WATER_OWNERS: Slot = (1, 40);
pub(crate) const GLASS_LAYER: Slot = (0, 936);
pub(crate) const GLASS_DISTANCE: Slot = (1, 16);
pub(crate) const GLASS_OWNERS: Slot = (1, 40);
pub(crate) const BIAS_BYTES: usize = water::BIAS_AT as usize + 4;

const FRAMES_KEPT: usize = 8;
const SURFACE_FORMATS: &[DXGI_FORMAT] =
    &[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_TYPELESS];
const DEPTH_FORMATS: &[DXGI_FORMAT] = &[
    DXGI_FORMAT_R32_FLOAT,
    DXGI_FORMAT_R32_TYPELESS,
    DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
    DXGI_FORMAT_R32G8X24_TYPELESS,
];
const RAY_FORMATS: &[DXGI_FORMAT] = &[DXGI_FORMAT_R16G16_FLOAT];
const OWNER_FORMATS: &[DXGI_FORMAT] = &[DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32_TYPELESS];
const LAYER_FORMATS: &[DXGI_FORMAT] = &[DXGI_FORMAT_R32G32_UINT, DXGI_FORMAT_R32G32_TYPELESS];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GuidePolicy {
    Off,
    Surfaces,
}

pub(crate) fn boot_guide_policy(raw_value: bool, setting: Option<&str>) -> GuidePolicy {
    if raw_value
        && setting
            .and_then(state::parse_guides)
            .unwrap_or(state::Knobs::BOOT.guides)
    {
        GuidePolicy::Surfaces
    } else {
        GuidePolicy::Off
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Shader,
    Unordered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Alias {
    None,
    Live,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Use {
    Read,
    Write,
}

#[derive(Clone)]
pub(crate) struct TitleView {
    copy: Arc<HostTexture>,
    kind: Kind,
    counter: bool,
    words: Option<Arc<[u32; 10]>>,
    alias: Alias,
}

impl TitleView {
    pub(crate) fn bound(
        host_list: &HostList,
        resource_view: Option<View>,
        used_by_title: bool,
    ) -> Option<Self> {
        let (resource, category, counter, data_words) = match resource_view? {
            View::Shader(resource, data_words) => (resource, Kind::Shader, false, data_words),
            View::Unordered(resource, counter, data_words) => {
                (resource, Kind::Unordered, counter != 0, data_words)
            }
            _ => return None,
        };
        let current = resource as This;
        let duplicate = resource::host_copy(current)?;
        let alias = match resource::alias_of(current) {
            None => Alias::None,
            Some(_) if used_by_title => Alias::Live,
            Some(source)
                if category == Kind::Shader && texture::alias(host_list, current, source) =>
            {
                Alias::Live
            }
            Some(_) => Alias::Stale,
        };
        Some(Self {
            copy: duplicate,
            kind: category,
            counter,
            words: data_words,
            alias,
        })
    }

    pub(crate) fn of_copy(duplicate: Arc<HostTexture>, category: Kind) -> Self {
        Self {
            copy: duplicate,
            kind: category,
            counter: false,
            words: None,
            alias: Alias::None,
        }
    }

    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.copy.texture
    }

    pub(crate) fn kind(&self) -> Kind {
        self.kind
    }

    fn shape(&self, dxgi_format: DXGI_FORMAT) -> (DXGI_FORMAT, bool, u32, u32) {
        let Some(data_words) = self.words.as_deref() else {
            return (dxgi_format, true, 0, 0);
        };
        let mut data_words = *data_words;
        data_words[0] = resource::pc_format(data_words[0]);
        let typed = |format: DXGI_FORMAT| {
            if format == DXGI_FORMAT_UNKNOWN {
                dxgi_format
            } else {
                format
            }
        };
        match self.kind {
            Kind::Shader => {
                let descriptor = unsafe {
                    ptr::from_ref(&data_words)
                        .cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>()
                        .read_unaligned()
                };
                if descriptor.ViewDimension != D3D12_SRV_DIMENSION_TEXTURE2D {
                    return (typed(descriptor.Format), false, 0, 0);
                }
                let texture = unsafe { descriptor.Anonymous.Texture2D };
                (
                    typed(descriptor.Format),
                    texture.MipLevels != 0,
                    texture.MostDetailedMip,
                    texture.PlaneSlice,
                )
            }
            Kind::Unordered => {
                let descriptor = unsafe {
                    ptr::from_ref(&data_words)
                        .cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>()
                        .read_unaligned()
                };
                if descriptor.ViewDimension != D3D12_UAV_DIMENSION_TEXTURE2D {
                    return (typed(descriptor.Format), false, 0, 0);
                }
                let texture = unsafe { descriptor.Anonymous.Texture2D };
                (
                    typed(descriptor.Format),
                    true,
                    texture.MipSlice,
                    texture.PlaneSlice,
                )
            }
        }
    }

    fn facts<'a>(
        &self,
        host_list: &HostList,
        usage: Use,
        formats: &'a [DXGI_FORMAT],
        extent: [u32; 2],
    ) -> Facts<'a> {
        let descriptor = unsafe { self.copy.texture.GetDesc() };
        let (format, view_plain, mip_level, plane) = self.shape(descriptor.Format);
        Facts {
            id: self.copy.texture.as_raw() as usize,
            usage,
            kind: self.kind,
            counter: self.counter,
            alias: self.alias,
            plain: view_plain
                && descriptor.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && descriptor.DepthOrArraySize == 1
                && descriptor.SampleDesc.Count == 1,
            mip: mip_level,
            plane,
            format,
            formats,
            size: [
                u32::try_from(descriptor.Width).unwrap_or(u32::MAX),
                descriptor.Height,
            ],
            extent,
            writable: descriptor
                .Flags
                .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            layout: PREFIX_LAYOUTS.with(|prefix| {
                let prefix = prefix.borrow();
                if self.copy.pooled() {
                    None
                } else if let Some(prefix) = prefix.as_ref() {
                    host_list.layout_from(&self.copy, 0, prefix_layout0(prefix, &self.copy))
                } else {
                    host_list.guide_layout_of_now(&self.copy, 0)
                }
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Facts<'a> {
    pub id: usize,
    pub usage: Use,
    pub kind: Kind,
    pub counter: bool,
    pub alias: Alias,
    pub plain: bool,
    pub mip: u32,
    pub plane: u32,
    pub format: DXGI_FORMAT,
    pub formats: &'a [DXGI_FORMAT],
    pub size: [u32; 2],
    pub extent: [u32; 2],
    pub writable: bool,
    pub layout: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    pub subject: usize,
    pub usage: Use,
    pub before: u32,
}

fn check_view(known_facts: &Facts<'_>) -> Result<(), &'static str> {
    if known_facts.alias == Alias::Stale {
        return Err("a raw reflection surface is a placed view whose alias is not resolved");
    }
    if known_facts.counter {
        return Err("a raw reflection surface view carries a counter");
    }
    if known_facts.usage == Use::Write && known_facts.kind != Kind::Unordered {
        return Err("a raw reflection surface is written through a shader-resource view");
    }
    if known_facts.usage == Use::Write && !known_facts.writable {
        return Err("a raw reflection surface does not allow unordered access");
    }
    if !known_facts.plain || known_facts.mip != 0 || known_facts.plane != 0 {
        return Err("a raw reflection surface view is not mip zero and plane zero of a 2D texture");
    }
    if !known_facts.formats.contains(&known_facts.format) {
        return Err("a raw reflection surface view has an unexpected format");
    }
    if known_facts.extent.contains(&0)
        || known_facts.size[0] < known_facts.extent[0]
        || known_facts.size[1] < known_facts.extent[1]
    {
        return Err("a raw reflection surface is smaller than the active extent");
    }
    Ok(())
}

fn held(layout: u32, usage: Use) -> bool {
    match usage {
        Use::Read => barriers::holds(layout, barriers::ACCESS_SHADER_RESOURCE),
        Use::Write => barriers::holds(layout, barriers::ACCESS_UNORDERED_ACCESS),
    }
}

pub(crate) fn plan_access(subjects: &[Facts<'_>]) -> Result<Vec<Step>, &'static str> {
    let mut steps = Vec::new();
    for (subject, known_facts) in subjects.iter().enumerate() {
        check_view(known_facts)?;
        let mut earlier = subjects[..subject]
            .iter()
            .filter(|another| another.id == known_facts.id);
        if let Some(another) = earlier.next() {
            if another.usage != known_facts.usage {
                return Err("a raw reflection surface is both read and written by one pass");
            }
            if known_facts.usage == Use::Write {
                return Err("a raw reflection surface is written twice by one pass");
            }
            continue;
        }
        let before = match known_facts.layout {
            None | Some(barriers::LAYOUT_UNDEFINED) => {
                return Err("a raw reflection surface has no defined layout");
            }
            Some(layout) => layout,
        };
        if !held(before, known_facts.usage) {
            steps.push(Step {
                subject,
                usage: known_facts.usage,
                before,
            });
        }
    }
    Ok(steps)
}

pub(crate) fn bracket(
    texture: &ID3D12Resource,
    usage: Use,
    earlier: u32,
) -> [barriers::Texture; 2] {
    let [mut enter, mut leave] =
        barriers::around(texture, [0; 6], earlier, barriers::ACCESS_SHADER_RESOURCE);
    if usage == Use::Write {
        enter.layout[1] = barriers::LAYOUT_UNORDERED_ACCESS;
        enter.access[1] = barriers::ACCESS_UNORDERED_ACCESS;
        leave.layout[0] = barriers::LAYOUT_UNORDERED_ACCESS;
        leave.access[0] = barriers::ACCESS_UNORDERED_ACCESS;
    }
    [enter, leave]
}

#[derive(Clone, Copy)]
pub(crate) struct Request<'a> {
    pub view: &'a TitleView,
    pub usage: Use,
    pub formats: &'a [DXGI_FORMAT],
    pub extent: [u32; 2],
}

impl<'a> Request<'a> {
    fn read(resource_view: &'a TitleView, formats: &'a [DXGI_FORMAT], extent: [u32; 2]) -> Self {
        Self {
            view: resource_view,
            usage: Use::Read,
            formats,
            extent,
        }
    }

    fn facts(&self, host_list: &HostList) -> Facts<'a> {
        self.view
            .facts(host_list, self.usage, self.formats, self.extent)
    }
}

pub(crate) struct Access<'a> {
    list: &'a HostList,
    back: Vec<barriers::Texture>,
}

impl Access<'_> {
    pub(crate) fn transitions(&self) -> usize {
        self.back.len()
    }
}

impl Drop for Access<'_> {
    fn drop(&mut self) {
        barriers::record_textures7(&self.list.list7, &self.back);
    }
}

fn planned(
    host_list: &HostList,
    requests: &[Request<'_>],
) -> Result<Vec<[barriers::Texture; 2]>, &'static str> {
    for request in requests {
        rrraw::require_own(&request.view.copy)?;
    }
    let known_facts: Vec<Facts<'_>> = requests
        .iter()
        .map(|request| request.facts(host_list))
        .collect();
    let steps = plan_access(&known_facts)?;
    Ok(steps
        .into_iter()
        .map(|step| {
            bracket(
                requests[step.subject].view.resource(),
                step.usage,
                step.before,
            )
        })
        .collect())
}

fn entered(host_list: &HostList, pairs: Vec<[barriers::Texture; 2]>) -> Access<'_> {
    let (destination, back): (Vec<_>, Vec<_>) = pairs
        .into_iter()
        .map(|[enter, leave]| (enter, leave))
        .unzip();
    if !destination.is_empty() {
        host_list.mark_work();
        barriers::record_textures7(&host_list.list7, &destination);
    }
    Access {
        list: host_list,
        back,
    }
}

pub(crate) fn access<'a>(
    host_list: &'a HostList,
    requests: &[Request<'_>],
) -> Result<Access<'a>, &'static str> {
    barriers::flush(host_list);
    let pairs = planned(host_list, requests)?;
    Ok(entered(host_list, pairs))
}

#[derive(Clone)]
pub(crate) enum Bias {
    Cpu(f32),
    Gpu { buffer: ID3D12Resource, offset: u64 },
}

impl Bias {
    pub(crate) fn of_bytes(raw_bytes: &[u8]) -> Option<Self> {
        let location = water::BIAS_AT as usize;
        let data_word = raw_bytes.get(location..location + 4)?;
        Some(Self::Cpu(f32::from_le_bytes([
            data_word[0],
            data_word[1],
            data_word[2],
            data_word[3],
        ])))
    }

    pub(crate) fn of_slice(slice: BufferSlice<'_>) -> Option<Self> {
        validate_slice(&slice, BIAS_BYTES as u32).ok()?;
        Some(Self::Gpu {
            buffer: slice.resource.clone(),
            offset: slice.offset,
        })
    }

    fn constants(&self) -> Constants<'_, f32> {
        match self {
            Self::Cpu(value) => Constants::Cpu(*value),
            Self::Gpu {
                buffer,
                offset: displacement,
            } => Constants::Gpu(BufferSlice {
                resource: buffer,
                offset: *displacement,
                size: BIAS_BYTES as u32,
            }),
        }
    }
}

#[derive(Clone)]
struct WaterPrepass {
    surface: TitleView,
    depth: TitleView,
    hit: TitleView,
    bias: Bias,
}

#[derive(Clone)]
struct GlassResolve {
    layer: TitleView,
    distance: TitleView,
    owners: Option<TitleView>,
}

#[derive(Clone, Default)]
pub(crate) struct Held {
    water: Option<WaterPrepass>,
    water_owners: Option<TitleView>,
    glass: Option<GlassResolve>,
    water_seen: bool,
    water_owners_seen: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameKey {
    Boot { generation: u64, sequence: u64 },
    Legacy(u64),
}

static RENDER_SEQUENCE: AtomicU64 = AtomicU64::new(1);
thread_local! {
    static TRANSLATING: Cell<Option<FrameKey>> = const { Cell::new(None) };
    static SUBMITTED: Cell<Option<FrameKey>> = const { Cell::new(None) };
    static PREFIX_LAYOUTS: std::cell::RefCell<Option<Arc<PrefixLayouts>>> = const { std::cell::RefCell::new(None) };
    static LOCAL: std::cell::RefCell<Option<Arc<Mutex<Held>>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn render_frame_begins() {
    if state::boot_mode() {
        RENDER_SEQUENCE.fetch_add(1, Relaxed);
    }
}

pub(crate) fn render_key() -> Option<FrameKey> {
    state::boot_surfaces().then(|| FrameKey::Boot {
        generation: state::boot_generation(),
        sequence: RENDER_SEQUENCE.load(Relaxed),
    })
}

pub(crate) fn capture_key() -> Option<FrameKey> {
    SUBMITTED
        .get()
        .or_else(|| TRANSLATING.get())
        .or_else(render_key)
}

pub(crate) type PrefixLayouts = Vec<(Arc<HostTexture>, Option<u32>)>;

fn prefix_layout0(layouts: &PrefixLayouts, duplicate: &Arc<HostTexture>) -> Option<u32> {
    layouts
        .iter()
        .find(|(resource_view, _)| Arc::ptr_eq(resource_view, duplicate))
        .and_then(|(_, layout)| *layout)
}

pub(in crate::rrraw) fn ordered_layout0(
    host_list: &HostList,
    duplicate: &Arc<HostTexture>,
) -> Option<u32> {
    let prefix = PREFIX_LAYOUTS.with(|layouts| {
        layouts
            .borrow()
            .as_ref()
            .and_then(|layouts| prefix_layout0(layouts, duplicate))
    });
    host_list.ordered_layout0(duplicate, prefix)
}

pub(crate) fn submitted<T>(
    lookup_key: FrameKey,
    layouts: Arc<PrefixLayouts>,
    run: impl FnOnce() -> T,
) -> T {
    let previous_key = SUBMITTED.replace(Some(lookup_key));
    let previous_layouts = PREFIX_LAYOUTS.replace(Some(layouts));
    let result = run();
    PREFIX_LAYOUTS.replace(previous_layouts);
    SUBMITTED.set(previous_key);
    result
}

pub(crate) fn prefix_views(frame: FrameKey) -> PrefixLayouts {
    let frames = frames();
    let Some((_, retained)) = frames.iter().find(|(lookup_key, _)| *lookup_key == frame) else {
        return Vec::new();
    };
    retained
        .views()
        .into_iter()
        .filter(|resource_view| !resource_view.copy.pooled())
        .map(|resource_view| (resource_view.copy.clone(), None))
        .collect()
}

pub(crate) fn translating<T>(
    lookup_key: Option<FrameKey>,
    captures: Option<Arc<Mutex<Held>>>,
    translate: impl FnOnce() -> T,
) -> T {
    let previous = TRANSLATING.replace(lookup_key);
    let local = LOCAL.replace(captures);
    let result = translate();
    LOCAL.replace(local);
    TRANSLATING.set(previous);
    result
}

impl FrameKey {
    pub(crate) fn submitted(self, sequence: u64) -> Self {
        match self {
            Self::Boot { generation, .. } => Self::Boot {
                generation,
                sequence,
            },
            Self::Legacy(_) => self,
        }
    }

    fn current(self) -> bool {
        match self {
            Self::Boot { generation, .. } => generation == state::boot_generation(),
            Self::Legacy(_) => true,
        }
    }
}

static FRAMES: Mutex<Vec<(FrameKey, Held)>> = Mutex::new(Vec::new());

fn frames() -> MutexGuard<'static, Vec<(FrameKey, Held)>> {
    FRAMES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn held_of(frames: &mut Vec<(FrameKey, Held)>, frame: FrameKey) -> &mut Held {
    let location = match frames
        .iter()
        .position(|(lookup_key, _)| *lookup_key == frame)
    {
        Some(location) => location,
        None => {
            if frames.len() == FRAMES_KEPT {
                let (_, retained) = frames.remove(0);
                retained.note_unused();
            }
            frames.push((frame, Held::default()));
            frames.len() - 1
        }
    };
    &mut frames[location].1
}

fn captured(frame: FrameKey, update: impl FnOnce(&mut Held)) {
    if let Some(local) = LOCAL.with(|local| local.borrow().clone()) {
        update(&mut local.lock().unwrap_or_else(|error| error.into_inner()));
    } else {
        update(held_of(&mut frames(), frame));
    }
}

impl Held {
    fn merge(&mut self, later: Self) {
        if later.water_seen {
            WATER_SUPERSEDED.fetch_add(u64::from(self.water.is_some()), Relaxed);
            self.water = later.water;
            self.water_seen = true;
        }
        if later.water_owners_seen {
            self.water_owners = later.water_owners;
            self.water_owners_seen = true;
        }
        if later.glass.is_some() {
            GLASS_SUPERSEDED.fetch_add(u64::from(self.glass.is_some()), Relaxed);
            self.glass = later.glass;
        }
    }

    fn is_empty(&self) -> bool {
        !self.water_seen && !self.water_owners_seen && self.glass.is_none()
    }

    fn note_unused(&self) {
        WATER_UNUSED.fetch_add(u64::from(self.water.is_some()), Relaxed);
        GLASS_UNUSED.fetch_add(u64::from(self.glass.is_some()), Relaxed);
    }

    fn views(&self) -> Vec<&TitleView> {
        let mut views = Vec::new();
        if let Some(water) = &self.water {
            views.extend([&water.surface, &water.depth, &water.hit]);
        }
        views.extend(self.water_owners.as_ref());
        if let Some(glass) = &self.glass {
            views.extend([&glass.layer, &glass.distance]);
            views.extend(glass.owners.as_ref());
        }
        views
    }
}

pub(crate) fn publish(frame: FrameKey, captures: &Mutex<Held>) {
    let captures = mem::take(&mut *captures.lock().unwrap_or_else(|error| error.into_inner()));
    if !frame.current() {
        captures.note_unused();
    } else if !captures.is_empty() {
        held_of(&mut frames(), frame).merge(captures);
    }
}

fn view_of(
    host_list: &HostList,
    lookup: Lookup<'_>,
    slot: Slot,
    category: Kind,
) -> Option<TitleView> {
    TitleView::bound(host_list, lookup(slot.0, slot.1), true)
        .filter(|resource_view| resource_view.kind == category)
}

pub(crate) fn captures(program: u64) -> bool {
    matches!(
        program,
        state::WATER | state::WATER_SSR | state::WATER_RESOLVE | state::ALPHA_RESOLVE
    )
}

pub(crate) fn note(
    host_list: &HostList,
    frame: FrameKey,
    program: u64,
    lookup: Lookup<'_>,
    bias: impl FnOnce() -> Option<Bias>,
) -> bool {
    note_views(
        frame,
        program,
        |slot, category| view_of(host_list, lookup, slot, category),
        bias,
    )
}

fn note_views(
    frame: FrameKey,
    program: u64,
    resource_view: impl Fn(Slot, Kind) -> Option<TitleView>,
    bias: impl FnOnce() -> Option<Bias>,
) -> bool {
    if !frame.current() {
        return false;
    }
    match program {
        state::WATER | state::WATER_SSR => {
            let (Some(surface), Some(depth), Some(hit)) = (
                resource_view(WATER_SURFACE, Kind::Shader),
                resource_view(WATER_DEPTH, Kind::Shader),
                resource_view(WATER_HIT, Kind::Unordered),
            ) else {
                return false;
            };
            let Some(bias) = bias() else {
                captured(frame, |retained| {
                    retained.merge(Held {
                        water_seen: true,
                        ..Held::default()
                    });
                });
                dropped(
                    &WATER_DROPPED,
                    "water",
                    "the roughness bias has no retained backing",
                );
                return false;
            };
            captured(frame, |retained| {
                retained.merge(Held {
                    water: Some(WaterPrepass {
                        surface,
                        depth,
                        hit,
                        bias,
                    }),
                    water_seen: true,
                    ..Held::default()
                });
            });
            WATER_CAPTURED.fetch_add(1, Relaxed);
            true
        }
        state::WATER_RESOLVE => {
            let owners = resource_view(WATER_OWNERS, Kind::Shader);
            let noted = owners.is_some();
            captured(frame, |retained| {
                retained.water_owners_seen = true;
                retained.water_owners = owners;
            });
            noted
        }
        state::ALPHA_RESOLVE => {
            let (Some(layer), Some(distance)) = (
                resource_view(GLASS_LAYER, Kind::Shader),
                resource_view(GLASS_DISTANCE, Kind::Shader),
            ) else {
                return false;
            };
            let owners = resource_view(GLASS_OWNERS, Kind::Shader);
            captured(frame, |retained| {
                retained.merge(Held {
                    glass: Some(GlassResolve {
                        layer,
                        distance,
                        owners,
                    }),
                    ..Held::default()
                });
            });
            GLASS_CAPTURED.fetch_add(1, Relaxed);
            true
        }
        _ => false,
    }
}

fn lookup_frame(frames: &mut Vec<(FrameKey, Held)>, frame: FrameKey, consume: bool) -> Held {
    let Some(location) = frames
        .iter()
        .position(|(lookup_key, _)| *lookup_key == frame)
    else {
        return Held::default();
    };
    if consume {
        frames.remove(location).1
    } else {
        frames[location].1.clone()
    }
}

pub(crate) fn take(frame: FrameKey) -> Held {
    if !frame.current() {
        return Held::default();
    }
    let mut retained = lookup_frame(&mut frames(), frame, false);
    LOCAL.with(|local| {
        if let Some(local) = local.borrow().as_ref() {
            retained.merge(
                local
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone(),
            );
        }
    });
    retained
}

/// A Beer evaluate consumes only the submitted app frame (or earlier passes of
/// its own list). Captures after this evaluate cannot be charged to it.
pub(crate) fn take_for_eval(frame: FrameKey) -> Held {
    if matches!(frame, FrameKey::Legacy(_)) {
        return take(frame);
    }
    if !frame.current() {
        RING_MISS.fetch_add(1, Relaxed);
        return Held::default();
    }
    let mut retained = lookup_frame(&mut frames(), frame, true);
    LOCAL.with(|local| {
        if let Some(local) = local.borrow().as_ref() {
            retained.merge(mem::take(
                &mut *local.lock().unwrap_or_else(|error| error.into_inner()),
            ));
        }
    });
    if retained.is_empty() {
        RING_MISS.fetch_add(1, Relaxed);
    }
    retained
}

pub(crate) fn clear() {
    let mut frames = frames();
    for (_, retained) in frames.drain(..) {
        retained.note_unused();
    }
}

pub(crate) fn note_predicated_capture() {
    PREDICATED_CAPTURES.fetch_add(1, Relaxed);
}

#[cfg(test)]
pub(crate) fn test_owners_copy() -> Arc<HostTexture> {
    let texture = super::super::stable_texture([2, 2], DXGI_FORMAT_R32_UINT).unwrap();
    Arc::new(HostTexture::new_for_test(texture, barriers::LAYOUT_COMMON))
}

#[cfg(test)]
pub(crate) fn test_capture_owners(lookup_key: FrameKey) {
    captured(lookup_key, |retained| {
        retained.water_owners_seen = true;
        retained.water_owners = Some(TitleView::of_copy(test_owners_copy(), Kind::Shader));
    });
}

#[cfg(test)]
pub(crate) fn test_has_owners(lookup_key: FrameKey) -> bool {
    take(lookup_key).water_owners.is_some()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub water_captured: u64,
    pub glass_captured: u64,
    pub water_recorded: u64,
    pub glass_recorded: u64,
    pub water_dropped: u64,
    pub glass_dropped: u64,
    pub owners_dropped: u64,
    pub water_no_owners: u64,
    pub glass_no_owners: u64,
    pub water_unused: u64,
    pub glass_unused: u64,
    pub water_superseded: u64,
    pub glass_superseded: u64,
    pub ring_miss: u64,
    pub predicated_captures: u64,
}

static WATER_CAPTURED: AtomicU64 = AtomicU64::new(0);
static GLASS_CAPTURED: AtomicU64 = AtomicU64::new(0);
static WATER: AtomicU64 = AtomicU64::new(0);
static GLASS: AtomicU64 = AtomicU64::new(0);
static WATER_DROPPED: AtomicU64 = AtomicU64::new(0);
static GLASS_DROPPED: AtomicU64 = AtomicU64::new(0);
static OWNERS_DROPPED: AtomicU64 = AtomicU64::new(0);

static WATER_NO_OWNERS: AtomicU64 = AtomicU64::new(0);
static GLASS_NO_OWNERS: AtomicU64 = AtomicU64::new(0);
static WATER_UNUSED: AtomicU64 = AtomicU64::new(0);
static GLASS_UNUSED: AtomicU64 = AtomicU64::new(0);
static WATER_SUPERSEDED: AtomicU64 = AtomicU64::new(0);
static GLASS_SUPERSEDED: AtomicU64 = AtomicU64::new(0);
static RING_MISS: AtomicU64 = AtomicU64::new(0);
static PREDICATED_CAPTURES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn counts() -> Counts {
    Counts {
        water_captured: WATER_CAPTURED.load(Relaxed),
        glass_captured: GLASS_CAPTURED.load(Relaxed),
        water_recorded: WATER.load(Relaxed),
        glass_recorded: GLASS.load(Relaxed),
        water_dropped: WATER_DROPPED.load(Relaxed),
        glass_dropped: GLASS_DROPPED.load(Relaxed),
        owners_dropped: OWNERS_DROPPED.load(Relaxed),
        water_no_owners: WATER_NO_OWNERS.load(Relaxed),
        glass_no_owners: GLASS_NO_OWNERS.load(Relaxed),
        water_unused: WATER_UNUSED.load(Relaxed),
        glass_unused: GLASS_UNUSED.load(Relaxed),
        water_superseded: WATER_SUPERSEDED.load(Relaxed),
        glass_superseded: GLASS_SUPERSEDED.load(Relaxed),
        ring_miss: RING_MISS.load(Relaxed),
        predicated_captures: PREDICATED_CAPTURES.load(Relaxed),
    }
}

fn said(number: u64) -> bool {
    number <= 8 || number.is_power_of_two()
}

fn dropped(counter: &AtomicU64, layer: &str, why: &'static str) {
    let n = counter.fetch_add(1, Relaxed) + 1;
    if said(n) {
        tracing::warn!("VELO_RR_RAW_SURFACE_DROPPED layer={layer} n={n} why=\"{why}\"");
    }
}

pub(crate) fn note_recorded(water: bool, glass: bool) {
    if water {
        recorded(&WATER, "water");
    }
    if glass {
        recorded(&GLASS, "glass");
    }
}

fn recorded(counter: &AtomicU64, layer: &str) {
    if counter.fetch_add(1, Relaxed) == 0 {
        tracing::info!("VELO_RR_RAW_SURFACE layer={layer} first=1");
    }
}

pub(crate) struct Scene<'a> {
    pub depth: &'a ID3D12Resource,
    pub render: [u32; 2],
    pub grid: [u32; 2],
    pub diffuse_albedo: &'a ID3D12Resource,
    pub policy: GuidePolicy,
}

pub(crate) struct Layers<'a> {
    pub water: Option<water::Inputs<'a>>,
    pub glass: Option<glass::Inputs<'a>>,
    access: Access<'a>,
}

impl<'a> Layers<'a> {
    fn none(host_list: &'a HostList) -> Self {
        Self {
            water: None,
            glass: None,
            access: entered(host_list, Vec::new()),
        }
    }

    pub(crate) fn transitions(&self) -> usize {
        self.access.transitions()
    }
}

fn ray_grid(rays: &ID3D12Resource, render: [u32; 2], hint: [u32; 2]) -> [u32; 2] {
    let descriptor = unsafe { rays.GetDesc() };
    let size = [
        u32::try_from(descriptor.Width).unwrap_or(u32::MAX),
        descriptor.Height,
    ];
    [render, render.map(|this_render| this_render.div_ceil(2))]
        .into_iter()
        .find(|grid| *grid == size)
        .unwrap_or(hint)
}

fn owners_of<'a>(
    host_list: &HostList,
    owners: Option<&'a TitleView>,
    grid: [u32; 2],
    no_owners: &AtomicU64,
) -> Option<Request<'a>> {
    let Some(owners) = owners else {
        no_owners.fetch_add(1, Relaxed);
        return None;
    };
    let request = Request::read(owners, OWNER_FORMATS, grid);
    let known_facts = request.facts(host_list);
    let validation = (known_facts.size[0] >= grid[0] && known_facts.size[1] >= grid[1])
        .then_some(())
        .ok_or("the ray owners do not match the ray grid")
        .and_then(|_| check_texture(owners.resource(), grid, DXGI_FORMAT_R32_UINT))
        .and_then(|_| plan_access(&[known_facts]).map(|_| ()));
    if let Err(reason) = validation {
        dropped(&OWNERS_DROPPED, "owners", reason);
        return None;
    }
    Some(request)
}

fn check_read(
    host_list: &HostList,
    request: Request<'_>,
    no_layout: &'static str,
) -> Result<(), &'static str> {
    plan_access(&[request.facts(host_list)])
        .map(|_| ())
        .map_err(|reason| {
            if reason == "a raw reflection surface has no defined layout" {
                no_layout
            } else {
                reason
            }
        })
}

fn water_layer<'a>(
    host_list: &HostList,
    noted: &'a WaterPrepass,
    owners: Option<&'a TitleView>,
    scene: &Scene<'a>,
) -> Result<(water::Inputs<'a>, Vec<Request<'a>>), &'static str> {
    water::prepare()?;
    let render = scene.render;
    let grid = ray_grid(noted.hit.resource(), render, scene.grid);
    texture_desc(noted.surface.resource(), render)?;
    depth_view(noted.depth.resource(), render)?;
    depth_view(scene.depth, render)?;
    ray_views(noted.hit.resource(), None, render, grid)?;
    let roughness_bias = noted.bias.constants();
    if let Constants::Gpu(slice) = &roughness_bias {
        validate_slice(slice, BIAS_BYTES as u32)?;
    }
    let mut requests = vec![
        Request::read(&noted.surface, SURFACE_FORMATS, render),
        Request::read(&noted.depth, DEPTH_FORMATS, render),
        Request::read(&noted.hit, RAY_FORMATS, grid),
    ];
    for (request, site) in requests.iter().copied().zip([
        "water surface has no defined layout",
        "water depth has no defined layout",
        "water distance has no defined layout",
    ]) {
        check_read(host_list, request, site)?;
    }
    let owners = owners_of(host_list, owners, grid, &WATER_NO_OWNERS);
    requests.extend(owners);
    let inputs = water::Inputs {
        surface: noted.surface.resource(),
        surface_depth: noted.depth.resource(),
        scene_depth: scene.depth,
        distance: noted.hit.resource(),
        owners: owners.map(|request| request.view.resource()),
        grid,
        roughness_bias,
    };
    Ok((inputs, requests))
}

fn glass_layer<'a>(
    host_list: &HostList,
    noted: &'a GlassResolve,
    scene: &Scene<'a>,
) -> Result<(glass::Inputs<'a>, Vec<Request<'a>>), &'static str> {
    glass::prepare()?;
    let render = scene.render;
    let grid = ray_grid(noted.distance.resource(), render, scene.grid);
    texture_desc(noted.layer.resource(), render)?;
    depth_view(scene.depth, render)?;
    ray_views(noted.distance.resource(), None, render, grid)?;
    WriteView::texture(scene.diffuse_albedo, render, DXGI_FORMAT_R16G16B16A16_FLOAT)?;
    let mut requests = vec![
        Request::read(&noted.layer, LAYER_FORMATS, render),
        Request::read(&noted.distance, RAY_FORMATS, grid),
    ];
    for (request, site) in requests.iter().copied().zip([
        "glass layer has no defined layout",
        "glass distance has no defined layout",
    ]) {
        check_read(host_list, request, site)?;
    }
    let owners = owners_of(host_list, noted.owners.as_ref(), grid, &GLASS_NO_OWNERS);
    requests.extend(owners);
    let inputs = glass::Inputs {
        layer: noted.layer.resource(),
        scene_depth: scene.depth,
        distance: noted.distance.resource(),
        owners: owners.map(|request| request.view.resource()),
        grid,
        diffuse_albedo: scene.diffuse_albedo,
    };
    Ok((inputs, requests))
}

fn kept<'a, T>(
    planned: Result<(T, Vec<Request<'a>>), &'static str>,
    requests: &mut Vec<Request<'a>>,
    counter: &AtomicU64,
    layer: &str,
) -> Option<T> {
    match planned {
        Ok((inputs, reads)) => {
            requests.extend(reads);
            Some(inputs)
        }
        Err(reason) => {
            dropped(counter, layer, reason);
            None
        }
    }
}

impl Held {
    pub(crate) fn layers<'a>(&'a self, host_list: &'a HostList, scene: Scene<'a>) -> Layers<'a> {
        if scene.policy == GuidePolicy::Off || (self.water.is_none() && self.glass.is_none()) {
            return Layers::none(host_list);
        }
        barriers::flush(host_list);
        let mut requests = Vec::new();
        let water = self.water.as_ref().and_then(|noted| {
            let layer = water_layer(host_list, noted, self.water_owners.as_ref(), &scene);
            kept(layer, &mut requests, &WATER_DROPPED, "water")
        });
        let glass = self.glass.as_ref().and_then(|noted| {
            let layer = glass_layer(host_list, noted, &scene);
            kept(layer, &mut requests, &GLASS_DROPPED, "glass")
        });
        let pairs = match planned(host_list, &requests) {
            Ok(pairs) => pairs,
            Err(reason) => {
                if water.is_some() {
                    dropped(&WATER_DROPPED, "water", reason);
                }
                if glass.is_some() {
                    dropped(&GLASS_DROPPED, "glass", reason);
                }
                return Layers::none(host_list);
            }
        };
        Layers {
            water,
            glass,
            access: entered(host_list, pairs),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Position,
    Offset,
}

pub(crate) fn jitter_retained(camera: &Camera, render: [u32; 2], title_jitter: [f32; 2]) -> bool {
    let traced = camera.jitter_pixels(render);
    (0..2).all(|axis| (traced[axis] - title_jitter[axis]).abs() <= 0.015)
}

pub(crate) fn eye_origin_from_hint(camera: &Camera, hint: &[[f32; 4]; 4]) -> Option<Origin> {
    let error = |origin| {
        let position = match origin {
            Origin::Position => camera.position,
            Origin::Offset => camera.position.map(|location| -location),
        };
        let ours =
            GpuCamera::from_rh_pose(camera.world_to_view, position, [0.0; 2])?.world_to_view_lh;
        if !hint.iter().flatten().all(|value| value.is_finite()) {
            return None;
        }
        let rotation = (0..3)
            .flat_map(|index| {
                (0..3).map(move |this_index| {
                    (ours[index][this_index] - hint[index][this_index]).abs()
                })
            })
            .fold(0.0f32, f32::max);
        let translation = (0..3)
            .map(|index| (ours[3][index] - hint[3][index]).abs())
            .fold(0.0f32, f32::max);
        (rotation <= 1e-2 && translation.is_finite()).then_some(translation)
    };
    let position = error(Origin::Position)?;
    let displacement = error(Origin::Offset)?;
    let (best, least, most) = if position <= displacement {
        (Origin::Position, position, displacement)
    } else {
        (Origin::Offset, displacement, position)
    };
    (most > 0.5 && least <= 0.05 && least * 4.0 < most).then_some(best)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rrraw::energy::{
        GUIDES_READ,
        tests::{Fixture, READ},
    };
    use std::array;

    const SHADER_RESOURCE: u32 = D3D12_BARRIER_LAYOUT_SHADER_RESOURCE.0 as u32;
    const COMMON: u32 = barriers::LAYOUT_COMMON;
    const UNORDERED: u32 = barriers::LAYOUT_UNORDERED_ACCESS;

    fn facts(identifier: usize, usage: Use, layout: u32) -> Facts<'static> {
        Facts {
            id: identifier,
            usage,
            kind: match usage {
                Use::Read => Kind::Shader,
                Use::Write => Kind::Unordered,
            },
            counter: false,
            alias: Alias::None,
            plain: true,
            mip: 0,
            plane: 0,
            format: DXGI_FORMAT_R16G16_FLOAT,
            formats: RAY_FORMATS,
            size: [8, 4],
            extent: [8, 4],
            writable: true,
            layout: Some(layout),
        }
    }

    #[test]
    fn rrraw_surfaces_ordered_layout_uses_a_proven_prefix_and_keeps_discards() {
        let host = crate::host::host().unwrap();
        let producer = host.new_list().unwrap();
        let evaluate = host.new_list().unwrap();
        let resource = crate::rrraw::stable_texture([8, 4], DXGI_FORMAT_R16G16_FLOAT).unwrap();
        let duplicate = Arc::new(HostTexture::new_for_test(
            resource,
            barriers::LAYOUT_UNDEFINED,
        ));
        let resource_view = TitleView::of_copy(duplicate.clone(), Kind::Shader);
        let record = |host_list: &HostList, earlier, later| {
            let [mut barrier, _] = barriers::around(
                resource_view.resource(),
                [0; 6],
                earlier,
                barriers::ACCESS_SHADER_RESOURCE,
            );
            barrier.layout[1] = later;
            host_list.stated_all(
                std::slice::from_ref(&duplicate),
                &[barrier],
                &[(0, false)],
                false,
            );
        };
        record(&producer, barriers::LAYOUT_UNDEFINED, SHADER_RESOURCE);
        let mut prefix = vec![(duplicate.clone(), None)];
        producer.raw_surface_prefix_layouts(&mut prefix);
        assert_eq!(prefix[0].1, Some(SHADER_RESOURCE));
        let lookup_key = FrameKey::Legacy(1);
        let request = Request::read(&resource_view, RAY_FORMATS, [8, 4]);
        submitted(lookup_key, Arc::new(prefix.clone()), || {
            assert_eq!(request.facts(&evaluate).layout, Some(SHADER_RESOURCE));
        });
        record(&producer, SHADER_RESOURCE, barriers::LAYOUT_UNDEFINED);
        producer.raw_surface_prefix_layouts(&mut prefix);
        submitted(lookup_key, Arc::new(prefix), || {
            assert_eq!(
                request.facts(&evaluate).layout,
                Some(barriers::LAYOUT_UNDEFINED)
            );
            assert!(plan_access(&[request.facts(&evaluate)]).is_err());
        });
        producer.close();
        evaluate.close();
    }

    #[test]
    fn rrraw_pooled_surface_refuses_even_with_local_use() {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let resource = crate::rrraw::stable_texture([8, 4], DXGI_FORMAT_R16G16_FLOAT).unwrap();
        let duplicate = Arc::new(HostTexture::new_pooled_for_test(resource, SHADER_RESOURCE));
        list.uses(
            std::ptr::null_mut(),
            &duplicate,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 as u32,
        );
        let resource_view = TitleView::of_copy(duplicate, Kind::Shader);
        let request = Request::read(&resource_view, RAY_FORMATS, [8, 4]);
        assert!(matches!(
            planned(&list, &[request]),
            Err(crate::rrraw::SHARED_BINDING)
        ));
        list.close();
    }

    #[test]
    fn rrraw_surfaces_policy_is_on_for_raw_boots_unless_switched_off() {
        assert_eq!(boot_guide_policy(true, None), GuidePolicy::Surfaces);
        assert_eq!(
            boot_guide_policy(true, Some("surfaces")),
            GuidePolicy::Surfaces
        );
        for setting in [" OFF ", "none", "0", "false"] {
            assert_eq!(boot_guide_policy(true, Some(setting)), GuidePolicy::Off);
        }
        assert_eq!(boot_guide_policy(false, None), GuidePolicy::Off);
        assert_eq!(boot_guide_policy(false, Some("surfaces")), GuidePolicy::Off);
    }

    #[test]
    fn rrraw_surfaces_access_plan_moves_only_what_the_layout_does_not_hold() {
        let subjects = [
            facts(1, Use::Read, SHADER_RESOURCE),
            facts(2, Use::Read, UNORDERED),
            facts(3, Use::Write, SHADER_RESOURCE),
            facts(4, Use::Write, UNORDERED),
            facts(
                5,
                Use::Write,
                D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS.0 as u32,
            ),
            facts(6, Use::Read, COMMON),
            facts(2, Use::Read, UNORDERED),
        ];
        assert_eq!(
            plan_access(&subjects).unwrap(),
            [
                Step {
                    subject: 1,
                    usage: Use::Read,
                    before: UNORDERED
                },
                Step {
                    subject: 2,
                    usage: Use::Write,
                    before: SHADER_RESOURCE
                },
            ],
        );
    }

    #[test]
    fn rrraw_surfaces_access_plan_refuses_each_unsafe_view() {
        let fine = facts(1, Use::Write, SHADER_RESOURCE);
        assert!(plan_access(&[fine]).is_ok());
        let rejected = |known_facts: Facts<'_>| plan_access(&[known_facts]).unwrap_err();
        assert_eq!(
            rejected(Facts {
                alias: Alias::Stale,
                ..fine
            }),
            "a raw reflection surface is a placed view whose alias is not resolved",
        );
        assert!(
            plan_access(&[Facts {
                alias: Alias::Live,
                ..fine
            }])
            .is_ok()
        );
        assert_eq!(
            rejected(Facts {
                counter: true,
                ..fine
            }),
            "a raw reflection surface view carries a counter",
        );
        assert_eq!(
            rejected(Facts {
                kind: Kind::Shader,
                ..fine
            }),
            "a raw reflection surface is written through a shader-resource view",
        );
        assert_eq!(
            rejected(Facts {
                writable: false,
                ..fine
            }),
            "a raw reflection surface does not allow unordered access",
        );
        for odd in [
            Facts { mip: 1, ..fine },
            Facts { plane: 1, ..fine },
            Facts {
                plain: false,
                ..fine
            },
        ] {
            assert_eq!(
                rejected(odd),
                "a raw reflection surface view is not mip zero and plane zero of a 2D texture",
            );
        }
        assert_eq!(
            rejected(Facts {
                format: DXGI_FORMAT_R16G16_UNORM,
                ..fine
            }),
            "a raw reflection surface view has an unexpected format",
        );
        assert_eq!(
            rejected(Facts {
                size: [8, 3],
                ..fine
            }),
            "a raw reflection surface is smaller than the active extent",
        );
        assert!(
            plan_access(&[Facts {
                size: [16, 8],
                ..fine
            }])
            .is_ok()
        );
        for unknown in [None, Some(barriers::LAYOUT_UNDEFINED)] {
            assert_eq!(
                rejected(Facts {
                    layout: unknown,
                    ..fine
                }),
                "a raw reflection surface has no defined layout",
            );
        }
        let read = facts(1, Use::Read, SHADER_RESOURCE);
        assert_eq!(
            plan_access(&[read, fine]).unwrap_err(),
            "a raw reflection surface is both read and written by one pass",
        );
        assert_eq!(
            plan_access(&[fine, read]).unwrap_err(),
            "a raw reflection surface is both read and written by one pass",
        );
        assert_eq!(
            plan_access(&[fine, fine]).unwrap_err(),
            "a raw reflection surface is written twice by one pass",
        );
        assert!(plan_access(&[read, Facts { id: 2, ..fine }]).is_ok());
    }

    #[test]
    fn rrraw_surfaces_bracket_enters_unordered_access_and_restores_the_exact_layout() {
        let mut test_setup = Fixture::new();
        let texture = test_setup.texture([1, 1], DXGI_FORMAT_R32_UINT, 4, &[0; 4], READ, true);
        let [enter, leave] = bracket(&texture, Use::Write, SHADER_RESOURCE);
        assert_eq!(enter.layout, [SHADER_RESOURCE, UNORDERED]);
        assert_eq!(
            enter.access,
            [
                barriers::ACCESS_SHADER_RESOURCE,
                barriers::ACCESS_UNORDERED_ACCESS
            ],
        );
        assert_eq!(leave.layout, [UNORDERED, SHADER_RESOURCE]);
        assert_eq!(
            leave.access,
            [
                barriers::ACCESS_UNORDERED_ACCESS,
                barriers::ACCESS_SHADER_RESOURCE
            ],
        );
        assert_eq!(enter.sync[1], barriers::SYNC_ALL_SHADING);
        assert_eq!(leave.sync, [barriers::SYNC_ALL_SHADING; 2]);
        assert_eq!(enter.sub, [0; 6]);
        assert_eq!(enter.resource(), texture.as_raw());
        assert_eq!(leave.resource(), texture.as_raw());
        let naive = barriers::around(
            &texture,
            [0; 6],
            SHADER_RESOURCE,
            barriers::ACCESS_UNORDERED_ACCESS,
        );
        assert_eq!(naive[0].layout[1], barriers::LAYOUT_COPY_SOURCE);
        let [enter, leave] = bracket(&texture, Use::Read, UNORDERED);
        assert_eq!(enter.layout, [UNORDERED, SHADER_RESOURCE]);
        assert_eq!(enter.access[1], barriers::ACCESS_SHADER_RESOURCE);
        assert_eq!(leave.layout, [SHADER_RESOURCE, UNORDERED]);
        assert_eq!(
            leave.access,
            [
                barriers::ACCESS_SHADER_RESOURCE,
                barriers::ACCESS_UNORDERED_ACCESS
            ],
        );
    }

    struct Title {
        texture: ID3D12Resource,
        view: TitleView,
    }

    fn title(
        test_setup: &mut Fixture,
        size: [u32; 2],
        format: DXGI_FORMAT,
        bpp: usize,
        layout: u32,
        category: Kind,
    ) -> Title {
        let raw_bytes = vec![0; size[0] as usize * size[1] as usize * bpp];
        let texture = test_setup.texture(
            size,
            format,
            bpp,
            &raw_bytes,
            READ,
            category == Kind::Unordered,
        );
        let duplicate = Arc::new(HostTexture::new_for_test(texture.clone(), layout));
        Title {
            texture,
            view: TitleView::of_copy(duplicate, category),
        }
    }

    struct Stage {
        held: Held,
        depth: ID3D12Resource,
        albedo: ID3D12Resource,
        hit: ID3D12Resource,
        glass_owners: ID3D12Resource,
    }

    fn stage(
        test_setup: &mut Fixture,
        surface_format: DXGI_FORMAT,
        owners_size: [u32; 2],
    ) -> Stage {
        let render = [4, 2];
        let surface_bpp = if surface_format == DXGI_FORMAT_R8G8B8A8_UNORM {
            4
        } else {
            8
        };
        let surface = title(
            test_setup,
            render,
            surface_format,
            surface_bpp,
            SHADER_RESOURCE,
            Kind::Shader,
        );
        let water_depth = title(
            test_setup,
            render,
            DXGI_FORMAT_R32_FLOAT,
            4,
            SHADER_RESOURCE,
            Kind::Shader,
        );
        let hit = title(
            test_setup,
            [2, 1],
            DXGI_FORMAT_R16G16_FLOAT,
            4,
            UNORDERED,
            Kind::Unordered,
        );
        let layer = title(
            test_setup,
            render,
            DXGI_FORMAT_R32G32_UINT,
            8,
            SHADER_RESOURCE,
            Kind::Shader,
        );
        let distance = title(
            test_setup,
            render,
            DXGI_FORMAT_R16G16_FLOAT,
            4,
            COMMON,
            Kind::Shader,
        );
        let owners = title(
            test_setup,
            owners_size,
            DXGI_FORMAT_R32_UINT,
            4,
            SHADER_RESOURCE,
            Kind::Shader,
        );
        let depth = test_setup.texture(render, DXGI_FORMAT_R32_FLOAT, 4, &[0; 32], READ, false);
        let albedo = test_setup.texture(
            render,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            8,
            &[0; 64],
            GUIDES_READ,
            true,
        );
        Stage {
            held: Held {
                water: Some(WaterPrepass {
                    surface: surface.view,
                    depth: water_depth.view,
                    hit: hit.view,
                    bias: Bias::Cpu(0.25),
                }),
                water_owners: None,
                glass: Some(GlassResolve {
                    layer: layer.view,
                    distance: distance.view,
                    owners: Some(owners.view),
                }),
                water_seen: true,
                water_owners_seen: true,
            },
            depth,
            albedo,
            hit: hit.texture,
            glass_owners: owners.texture,
        }
    }

    fn scene(stage: &Stage, policy: GuidePolicy) -> Scene<'_> {
        Scene {
            depth: &stage.depth,
            render: [4, 2],
            grid: [4, 2],
            diffuse_albedo: &stage.albedo,
            policy,
        }
    }

    #[test]
    fn rrraw_surfaces_layers_bracket_only_the_title_texture_left_in_unordered_access() {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut on_device_result = Fixture::on_device(host.device.clone());
        let stage = stage(&mut on_device_result, DXGI_FORMAT_R8G8B8A8_UNORM, [4, 2]);
        let off = stage.held.layers(&list, scene(&stage, GuidePolicy::Off));
        assert!(off.water.is_none() && off.glass.is_none());
        drop(off);
        assert!(list.untouched(), "a switched-off guide stack recorded work");
        let layers = stage
            .held
            .layers(&list, scene(&stage, GuidePolicy::Surfaces));
        let water = layers.water.as_ref().expect("the water layer was dropped");
        let glass = layers.glass.as_ref().expect("the glass layer was dropped");
        assert_eq!(water.grid, [2, 1]);
        assert!(water.distance == &stage.hit);
        assert!(water.scene_depth == &stage.depth && glass.scene_depth == &stage.depth);
        assert!(matches!(water.roughness_bias, Constants::Cpu(bias) if bias == 0.25));
        assert_eq!(glass.grid, [4, 2]);
        assert!(glass.owners == Some(&stage.glass_owners));
        assert_eq!(layers.transitions(), 1);
        assert!(!list.untouched());
        drop(layers);
        list.close();
    }

    #[test]
    fn rrraw_surfaces_layers_drop_a_bad_layer_and_mismatched_owners_without_failing() {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut on_device_result = Fixture::on_device(host.device.clone());
        let earlier = counts();
        let stage = stage(&mut on_device_result, DXGI_FORMAT_R32G32_UINT, [3, 2]);
        let layers = stage
            .held
            .layers(&list, scene(&stage, GuidePolicy::Surfaces));
        assert!(
            layers.water.is_none(),
            "a water surface of the wrong format was kept"
        );
        let glass = layers.glass.as_ref().expect("the glass layer was dropped");
        assert!(glass.owners.is_none(), "owners of another grid were kept");
        assert_eq!(layers.transitions(), 0);
        let later = counts();
        assert!(later.water_dropped > earlier.water_dropped);
        assert!(later.owners_dropped > earlier.owners_dropped);
        drop(layers);
        list.close();
    }

    #[test]
    fn rrraw_surfaces_boot_sequence_records_the_captured_water_and_glass() {
        // The real chain reserves a slot in the process-wide stamp feedback ring.
        // Keep the synthetic GPU submission and its deferred hook in a child process.
        const CASE: &str = "VELO_TEST_RR_RAW_SURFACE_SEQUENCE";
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

        use crate::rrraw::{
            boot_hit_trace,
            energy::tests::{bytes_u16, bytes_u32},
            record_surface_chain, surface_capture_frame,
        };

        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut on_device_result = Fixture::on_device(host.device.clone());
        let render = [4, 2];
        let mut source = |format, raw_bytes: &[u8], category| {
            let texture = on_device_result.texture(
                render,
                format,
                raw_bytes.len() / 8,
                raw_bytes,
                READ,
                category == Kind::Unordered,
            );
            TitleView::of_copy(
                Arc::new(HostTexture::new_for_test(texture, SHADER_RESOURCE)),
                category,
            )
        };
        let wet = [0xff, 0xf7, 0xbf, 31];
        let surface = source(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            &[wet, [0; 4], wet, [0; 4]].repeat(2).concat(),
            Kind::Shader,
        );
        let water_depth = source(
            DXGI_FORMAT_R32_FLOAT,
            &bytes_u32([0.8f32.to_bits(); 8]),
            Kind::Shader,
        );
        let water_hit = source(
            DXGI_FORMAT_R16G16_FLOAT,
            &bytes_u16([0x4000, 0].repeat(8)),
            Kind::Unordered,
        );
        let pane = [0x0f7f_fbff, 0.8f32.to_bits()];
        let glass_layer = source(
            DXGI_FORMAT_R32G32_UINT,
            &bytes_u32([[0; 2], pane, pane, [0; 2]].repeat(2).concat()),
            Kind::Shader,
        );
        let glass_hit = source(
            DXGI_FORMAT_R16G16_FLOAT,
            &bytes_u16([0x4400, 0].repeat(8)),
            Kind::Shader,
        );

        let token = state::Token {
            title_frame: 23,
            serial: 17,
            raw: true,
            issued: true,
            knobs: state::Knobs::BOOT,
        };
        let frame = state::BootFrame {
            sequence: 70_001,
            generation: state::boot_generation(),
            id: 17,
            token,
        };
        let lookup_key = FrameKey::Boot {
            generation: frame.generation,
            sequence: frame.sequence,
        };
        // Bind the producer's key before translation. Evaluate can obtain the
        // same key while the preceding present advances the submission counter.
        let captured = translating(Some(lookup_key), None, || {
            surface_capture_frame(Some(frame), &|_, _| {
                panic!("Beer must not read the title frame")
            })
        });
        assert_eq!(captured, Some(lookup_key));
        assert!(take(lookup_key).water.is_none());
        assert!(note_views(
            lookup_key,
            state::WATER_SSR,
            |slot, _| match slot {
                WATER_SURFACE => Some(surface.clone()),
                WATER_DEPTH => Some(water_depth.clone()),
                WATER_HIT => Some(water_hit.clone()),
                _ => None,
            },
            || Some(Bias::Cpu(0.0))
        ));
        assert!(note_views(
            lookup_key,
            state::ALPHA_RESOLVE,
            |slot, _| match slot {
                GLASS_LAYER => Some(glass_layer.clone()),
                GLASS_DISTANCE => Some(glass_hit.clone()),
                _ => None,
            },
            || panic!("glass has no water bias")
        ));
        for wrong in [
            FrameKey::Legacy(u64::from(token.serial)),
            FrameKey::Legacy(u64::from(token.title_frame)),
            FrameKey::Boot {
                generation: frame.generation + 1,
                sequence: frame.sequence,
            },
            FrameKey::Boot {
                generation: frame.generation,
                sequence: frame.sequence + 1,
            },
        ] {
            let retained = take(wrong);
            assert!(retained.water.is_none() && retained.glass.is_none());
        }

        let depth = on_device_result.texture(
            render,
            DXGI_FORMAT_R32_FLOAT,
            4,
            &bytes_u32([0.5f32.to_bits(); 8]),
            READ,
            false,
        );
        let guide = |test_setup: &mut Fixture, data_word| {
            test_setup.texture(
                render,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                8,
                &bytes_u16([data_word; 32]),
                GUIDES_READ,
                true,
            )
        };
        let albedo = guide(&mut on_device_result, 0x3c00);
        let specular = guide(&mut on_device_result, 0);
        let normals = guide(&mut on_device_result, 0);
        let hit = on_device_result.texture(
            render,
            DXGI_FORMAT_R16_FLOAT,
            2,
            &[0; 16],
            GUIDES_READ,
            true,
        );
        let targets = super::super::Targets {
            specular: &specular,
            normals: &normals,
            hit: &hit,
        };
        let prior_present = crate::queue::presented();
        crate::queue::record_present_for_test();
        assert_eq!(crate::queue::presented(), prior_present + 1);
        let evaluated = state::BootFrame {
            sequence: frame.sequence + 1,
            ..frame
        };
        let trace =
            boot_hit_trace(evaluated, &depth, render, super::super::tests::camera()).unwrap();
        record_surface_chain(
            &list,
            &trace,
            &depth,
            &albedo,
            targets,
            [0.0; 2],
            token,
            Some(lookup_key),
        )
        .unwrap();
        let upload = std::mem::replace(&mut on_device_result.list, list.list.clone());
        let read = on_device_result.read(&hit, 2, GUIDES_READ);
        on_device_result.run_lists(&[&upload, &on_device_result.list]);
        let distances = read.u16_words();
        assert_eq!(distances[0], 0x4000, "water-only pixel");
        assert_eq!(distances[1], 0x4400, "glass-only pixel");
        assert_eq!(
            distances[2], 0x4400,
            "glass runs after water on the same pixel"
        );
        frames().retain(|(frame, _)| *frame != lookup_key);
    }

    #[test]
    fn rrraw_surfaces_hold_each_frame_apart_and_forget_the_oldest() {
        let base = 0x5afe_0000_0000u64;
        for frame in 0..=FRAMES_KEPT as u64 {
            held_of(&mut frames(), FrameKey::Legacy(base + frame)).water_owners = None;
        }
        let retained: Vec<u64> = frames()
            .iter()
            .filter_map(|(lookup_key, _)| match lookup_key {
                FrameKey::Legacy(lookup_key)
                    if (base..=base + FRAMES_KEPT as u64).contains(lookup_key) =>
                {
                    Some(*lookup_key)
                }
                _ => None,
            })
            .collect();
        assert!(!retained.contains(&base));
        assert!(retained.contains(&(base + FRAMES_KEPT as u64)));
        let absent = take(FrameKey::Legacy(base));
        assert!(absent.water.is_none() && absent.glass.is_none());
    }

    #[test]
    fn rrraw_surfaces_bias_reads_the_frame_word_or_keeps_the_card_slice() {
        let mut bytes = [0u8; BIAS_BYTES];
        bytes[0x264..].copy_from_slice(&0.375f32.to_le_bytes());
        assert!(matches!(Bias::of_bytes(&bytes), Some(Bias::Cpu(bias)) if bias == 0.375));
        assert!(Bias::of_bytes(&bytes[..BIAS_BYTES - 1]).is_none());
        let test_setup = Fixture::new();
        let buffer = buffer(&test_setup.device, 0x400);
        let slice = |displacement, size| BufferSlice {
            resource: &buffer,
            offset: displacement,
            size,
        };
        let kept = Bias::of_slice(slice(0x100, BIAS_BYTES as u32)).unwrap();
        assert!(matches!(
            kept.constants(),
            Constants::Gpu(BufferSlice {
                offset: 0x100,
                size: 0x268,
                ..
            })
        ));
        assert!(Bias::of_slice(slice(0x100, 0x264)).is_none());
        assert!(Bias::of_slice(slice(0x102, BIAS_BYTES as u32)).is_none());
        assert!(Bias::of_slice(slice(0x200, BIAS_BYTES as u32)).is_none());
    }

    fn buffer(device: &ID3D12Device, raw_bytes: u64) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: raw_bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        let mut resource = None;
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &descriptor,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut resource,
                )
                .unwrap();
        }
        resource.unwrap()
    }

    const NEAR: f32 = 0.25;
    const FAR: f32 = 4000.0;
    const EYE: [f32; 3] = [123.5, -67.25, 9.0];

    fn trace_camera(position: [f32; 3], jitter: [f32; 2]) -> Camera {
        let (yaw, pitch) = (0.7f32, -0.3f32);
        let right = [yaw.cos(), yaw.sin(), 0.0];
        let back = [
            -yaw.sin() * pitch.cos(),
            yaw.cos() * pitch.cos(),
            pitch.sin(),
        ];
        let up = [
            back[1] * right[2] - back[2] * right[1],
            back[2] * right[0] - back[0] * right[2],
            back[0] * right[1] - back[1] * right[0],
        ];
        let view_to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let world_to_view: [[f32; 4]; 4] =
            array::from_fn(|r| array::from_fn(|c| view_to_world[c][r]));
        let (left, b) = (NEAR / (FAR - NEAR), NEAR * FAR / (FAR - NEAR));
        let projection = [
            [1.2, 0.0, 0.0, 0.0],
            [0.0, 2.1333334, 0.0, 0.0],
            [0.0, 0.0, left, -1.0],
            [0.0, 0.0, b, 0.0],
        ];
        let mut data_words = [0u32; 120];
        for (location, matrix) in [(0, world_to_view), (16, projection), (32, view_to_world)] {
            for (index, value) in matrix.into_iter().flatten().enumerate() {
                data_words[location + index] = value.to_bits();
            }
        }
        for (data_word, location) in data_words[48..51].iter_mut().zip(position) {
            *data_word = (-location).to_bits();
        }
        data_words[24] = jitter[0].to_bits();
        data_words[25] = jitter[1].to_bits();
        let raw_bytes: [u8; 480] = array::from_fn(|i| data_words[i / 4].to_le_bytes()[i % 4]);
        Camera::of_bytes(&raw_bytes).unwrap()
    }

    fn row_times(v: [f32; 4], m: &[[f32; 4]; 4]) -> [f32; 4] {
        array::from_fn(|c| (0..4).map(|index| v[index] * m[index][c]).sum())
    }

    fn fov() -> f32 {
        2.0 * (1.0f32 / 2.1333334).atan()
    }

    #[test]
    fn rrraw_trace_camera_matches_a_moving_viewport_pose() {
        let planes = [NEAR, FAR];
        for position in [EYE, EYE.map(|eye| eye + 1.5)] {
            let camera = trace_camera(position, [0.0; 2]);
            assert_eq!(camera.position, position);
            let mut matrix = camera.view_to_world;
            matrix[3] = [position[0], position[1], position[2], 1.0];
            let viewport = crate::dlssfg::Camera {
                matrix,
                near: NEAR,
                far: FAR,
                fov_degrees: fov().to_degrees(),
                aspect: camera.projection[1][1] / camera.projection[0][0],
            };
            let viewport = crate::dlssfg::View::of_parts(&viewport, planes, fov(), true).unwrap();
            let [world_to_view, view_to_clip] =
                crate::dlss::raw_trace_camera_matrices(camera, [1920, 1080], planes, fov(), true)
                    .unwrap();
            let as_f32 =
                |matrix: [[f64; 4]; 4]| matrix.map(|table_row| table_row.map(|value| value as f32));
            assert_eq!(world_to_view, as_f32(viewport.from_world));
            assert_eq!(
                eye_origin_from_hint(&camera, &as_f32(viewport.from_world)),
                Some(Origin::Position)
            );
            for (ours, theirs) in view_to_clip
                .iter()
                .flatten()
                .zip(as_f32(viewport.to_clip).iter().flatten())
            {
                assert!((ours - theirs).abs() <= 2e-7);
            }
            assert!(
                crate::dlss::raw_trace_camera_matrices(camera, [1920, 1080], planes, fov(), false)
                    .is_none()
            );
        }
    }

    #[test]
    fn rrraw_trace_camera_projects_a_known_world_point_like_the_title() {
        let camera = trace_camera(EYE, [0.0; 2]);
        let [world_to_view, view_to_clip] =
            crate::dlss::raw_trace_camera_matrices(camera, [1920, 1080], [NEAR, FAR], fov(), true)
                .unwrap();
        let [right, up, back, _] = camera.view_to_world;
        let location = |along: f32, across: f32, above: f32| -> [f32; 4] {
            array::from_fn(|i| {
                if i == 3 {
                    1.0
                } else {
                    EYE[i] - back[i] * along + right[i] * across + up[i] * above
                }
            })
        };
        let ndc = |clip: [f32; 4]| [clip[0] / clip[3], clip[1] / clip[3], clip[2] / clip[3]];
        for (along, across, above) in [(NEAR, 0.0, 0.0), (10.0, 3.0, -2.0), (FAR, 0.0, 0.0)] {
            let world = location(along, across, above);
            let resource_view = row_times(world, &world_to_view);
            assert!(
                (resource_view[2] - along).abs() <= along * 1e-3 + 2e-3,
                "{resource_view:?}"
            );
            let ours = ndc(row_times(resource_view, &view_to_clip));
            let relative = [world[0] - EYE[0], world[1] - EYE[1], world[2] - EYE[2], 0.0];
            let mut title_view = row_times(relative, &camera.world_to_view);
            title_view[3] = 1.0;
            assert!((title_view[2] + along).abs() <= along * 1e-3 + 2e-3);
            let theirs = ndc(row_times(title_view, &camera.projection));
            for axis in 0..3 {
                assert!(
                    (ours[axis] - theirs[axis]).abs() <= 2e-3,
                    "{ours:?} vs {theirs:?}"
                );
            }
        }
        let depth = |along: f32| {
            let resource_view = row_times(location(along, 0.0, 0.0), &world_to_view);
            ndc(row_times(resource_view, &view_to_clip))[2]
        };
        assert!((depth(NEAR) - 1.0).abs() <= 2e-3);
        assert!(depth(FAR).abs() <= 2e-3);
        assert!(depth(1.0) > depth(2.0));
    }

    #[test]
    fn rrraw_trace_camera_keeps_the_title_jitter_and_rejects_its_negation() {
        let render = [1920, 1080];
        let camera = trace_camera(EYE, [0.25 / 960.0, -0.125 / 540.0]);
        let title_jitter = [-0.25, -0.125];
        assert!(jitter_retained(&camera, render, title_jitter));
        assert!(!jitter_retained(
            &camera,
            render,
            title_jitter.map(|this_title_jitter| -this_title_jitter)
        ));
        assert!(!jitter_retained(&camera, render, [-0.25, 0.125]));
    }

    #[test]
    fn rrraw_trace_camera_origin_is_settled_by_a_viewport_pose_away_from_the_origin() {
        let camera = trace_camera(EYE, [0.0; 2]);
        let matrix = |position| {
            crate::rrhit::GpuCamera::from_rh_pose(camera.world_to_view, position, [0.0; 2])
                .unwrap()
                .world_to_view_lh
        };
        let as_position = matrix(EYE);
        let as_offset = matrix(EYE.map(|eye| -eye));
        assert_eq!(
            eye_origin_from_hint(&camera, &as_position),
            Some(Origin::Position)
        );
        assert_eq!(
            eye_origin_from_hint(&camera, &as_offset),
            Some(Origin::Offset)
        );
        let near_eye = [0.01, 0.0, -0.02];
        let near_origin = trace_camera(near_eye, [0.0; 2]);
        assert_eq!(eye_origin_from_hint(&near_origin, &matrix(near_eye)), None);
        let mut turned = as_position;
        turned[0][0] += 0.1;
        assert_eq!(eye_origin_from_hint(&camera, &turned), None);
    }
}
