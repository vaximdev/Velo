//! Live per-call parity for `VELO_SGA_RECORD=check` and `VELO_SGA_STEP3=check`.
//!
//! Each wrapped title entry forecasts the commands its native body would record, runs the title's
//! own body with the command list's function table tapped, and compares the forecast with what the
//! title recorded through slot calls and inline packets. The title's result is always the one returned.
//! The `VELO_SGA_STEP4B=check` entries call the device instead of a list and are heard through the
//! device tap of `sga_device_tap`.

use super::bridge;
use std::cell::RefCell;
use std::mem;
use std::ops::Range;
use std::slice;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
use std::sync::{Mutex, OnceLock, PoisonError, RwLock};

use super::sga_device_tap;
use super::sga_record::{
    Baked, ContextClass, Drift, FlushEnv, Memory, Named, ParityError, ProcessMemory, RecordCmd,
    RootHeaders, RootStage, STEP2_TARGETS, SlotCall, Wire, compare_all, ctx_field,
    decode_cached_resource, decode_ia_state, decode_indirect_item, flush_compute_state,
    flush_root_args, list_field, list_slot, parse_packets, plan_draw, single_indirect, title_rva,
};
use super::sga_step3::{self, Step3Cmd, Step3Kind};
use super::sga_step4::{self, Step4Cmd, Step4Target};
use super::sga_step4b;

const STEP2_COUNT: usize = 22;
const STEP3_COUNT: usize = 6;
const STEP4_COUNT: usize = 17;
const STEP4B_COUNT: usize = 21;

pub const SITE_COUNT: usize = STEP2_COUNT + STEP3_COUNT + STEP4_COUNT + STEP4B_COUNT;

pub(crate) const STEP2_SITES: Range<usize> = 0..STEP2_COUNT;
pub(crate) const STEP3_SITES: Range<usize> = STEP2_COUNT..STEP2_COUNT + STEP3_COUNT;
pub(crate) const STEP4_SITES: Range<usize> = STEP3_SITES.end..STEP3_SITES.end + STEP4_COUNT;
pub(crate) const STEP4B_SITES: Range<usize> = STEP4_SITES.end..SITE_COUNT;

const MAX_STREAM_BYTES: usize = 1 << 20;
const ROOT_HEADER_COUNT: usize = 128;
const SUMMARY_FROM: u64 = 4096;

fn device_kind(site: usize) -> Option<sga_step4b::Step4bKind> {
    STEP4B_SITES
        .contains(&site)
        .then(|| sga_step4b::NATIVE_TARGETS[site - STEP4B_SITES.start].kind)
}

fn baked(site: usize) -> &'static Baked {
    if STEP4B_SITES.contains(&site) {
        return &sga_step4b::NATIVE_TARGETS[site - STEP4B_SITES.start].baked;
    }
    match Probe::of(site) {
        Probe::Step3(step3) => &sga_step3::NATIVE_TARGETS[step3].baked,
        Probe::Step4(step4) => &sga_step4::NATIVE_TARGETS[step4].baked,
        _ => &STEP2_TARGETS[site].baked,
    }
}

/// The site wrapping the title entry at `rva`.
pub fn site_of(image_offset: usize) -> Option<usize> {
    (0..SITE_COUNT).find(|site| baked(*site).rva == image_offset)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signature {
    Draw,
    DrawIndexed,
    DispatchComputeList,
    DispatchGfxList,
    Mesh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    RootArgs,
    IaState,
    Dispatch(ContextClass),
    ReapplyCached,
    SetCached,
    ComputeState(ContextClass),
    Draw,
    DrawIndexedSingle,
    DrawIndexed,
    DispatchMesh,
    IndirectItem {
        class: ContextClass,
        signature: Signature,
        gated: bool,
    },
    IndirectHeap {
        class: ContextClass,
        signature: Signature,
        gated: bool,
        offset: bool,
    },
    Step3(usize),
    Step4(usize),
}

const fn item(class: ContextClass, signature: Signature, gated: bool) -> Probe {
    Probe::IndirectItem {
        class,
        signature,
        gated,
    }
}

const fn heap(class: ContextClass, signature: Signature, gated: bool) -> Probe {
    Probe::IndirectHeap {
        class,
        signature,
        gated,
        offset: false,
    }
}

const STEP2_PROBES: [Probe; STEP2_COUNT] = [
    Probe::RootArgs,
    Probe::IaState,
    Probe::Dispatch(ContextClass::Gfx),
    Probe::ReapplyCached,
    item(ContextClass::Compute, Signature::DispatchComputeList, false),
    Probe::Draw,
    Probe::Dispatch(ContextClass::Compute),
    Probe::DrawIndexedSingle,
    Probe::SetCached,
    Probe::ComputeState(ContextClass::Gfx),
    Probe::ComputeState(ContextClass::Compute),
    item(ContextClass::Gfx, Signature::DispatchGfxList, false),
    Probe::IndirectHeap {
        class: ContextClass::Gfx,
        signature: Signature::DispatchGfxList,
        gated: false,
        offset: true,
    },
    heap(ContextClass::Compute, Signature::DispatchComputeList, false),
    Probe::DrawIndexed,
    item(ContextClass::Gfx, Signature::Draw, true),
    heap(ContextClass::Gfx, Signature::Draw, true),
    item(ContextClass::Gfx, Signature::DrawIndexed, true),
    heap(ContextClass::Gfx, Signature::DrawIndexed, true),
    item(ContextClass::Gfx, Signature::Mesh, true),
    Probe::DispatchMesh,
    heap(ContextClass::Gfx, Signature::Mesh, true),
];

const ROOT_ARG_SLOTS: [usize; 4] = [
    list_slot::GRAPHICS_ROOT_TABLE,
    list_slot::GRAPHICS_ROOT_CONSTANTS,
    list_slot::GRAPHICS_ROOT_SRV,
    list_slot::GRAPHICS_ROOT_UAV,
];
const COMPUTE_ROOT_ARG_SLOTS: [usize; 4] = [
    list_slot::COMPUTE_ROOT_TABLE,
    list_slot::COMPUTE_ROOT_CONSTANTS,
    list_slot::COMPUTE_ROOT_SRV,
    list_slot::COMPUTE_ROOT_UAV,
];
const IA_STATE_SLOTS: [usize; 4] = [
    list_slot::PRIMITIVE_TOPOLOGY,
    list_slot::INDEX_BUFFER,
    list_slot::VERTEX_BUFFERS,
    list_slot::STENCIL_REF,
];
const COMPUTE_STATE_SLOTS: [usize; 6] = [
    list_slot::PIPELINE_STATE,
    list_slot::COMPUTE_ROOT_SIGNATURE,
    list_slot::COMPUTE_ROOT_TABLE,
    list_slot::COMPUTE_ROOT_CONSTANTS,
    list_slot::COMPUTE_ROOT_SRV,
    list_slot::COMPUTE_ROOT_UAV,
];
const DRAW_SLOTS: [usize; 2] = [list_slot::DRAW_INSTANCED, list_slot::DRAW_INDEXED_INSTANCED];

impl Probe {
    fn of(site: usize) -> Self {
        if STEP4_SITES.contains(&site) {
            Self::Step4(site - STEP4_SITES.start)
        } else if STEP3_SITES.contains(&site) {
            Self::Step3(site - STEP3_SITES.start)
        } else {
            STEP2_PROBES[site]
        }
    }

    fn step4(self) -> Option<&'static Step4Target> {
        match self {
            Self::Step4(step4) => Some(&sga_step4::NATIVE_TARGETS[step4]),
            _ => None,
        }
    }

    fn slots(self) -> &'static [usize] {
        match self {
            Self::RootArgs => &ROOT_ARG_SLOTS,
            Self::IaState => &IA_STATE_SLOTS,
            Self::Dispatch(_) => &[list_slot::DISPATCH],
            Self::ReapplyCached | Self::SetCached => &[list_slot::SHADING_RATE_IMAGE],
            Self::ComputeState(_) => &COMPUTE_STATE_SLOTS,
            Self::Draw => &DRAW_SLOTS,
            Self::DrawIndexedSingle | Self::DrawIndexed => &[list_slot::DRAW_INDEXED_INSTANCED],
            Self::DispatchMesh => &[list_slot::DISPATCH_MESH],
            Self::IndirectItem { .. } | Self::IndirectHeap { .. } => &[list_slot::EXECUTE_INDIRECT],
            Self::Step3(step3) => slice::from_ref(&sga_step3::NATIVE_TARGETS[step3].slot),
            Self::Step4(step4) => sga_step4::NATIVE_TARGETS[step4].kind.slots(),
        }
    }

    fn gated(self) -> bool {
        match self {
            Self::Draw | Self::DrawIndexedSingle | Self::DrawIndexed | Self::DispatchMesh => true,
            Self::IndirectItem { gated, .. } | Self::IndirectHeap { gated, .. } => gated,
            _ => false,
        }
    }

    fn class(self) -> ContextClass {
        match self {
            Self::Dispatch(class)
            | Self::ComputeState(class)
            | Self::IndirectItem { class, .. }
            | Self::IndirectHeap { class, .. } => class,
            Self::Step3(step3) => sga_step3::NATIVE_TARGETS[step3].class,
            _ => ContextClass::Gfx,
        }
    }

    fn has_packets(self) -> bool {
        !matches!(self, Self::Step3(_) | Self::Step4(_))
    }

    fn forecast_goes_stale_on_list_open(self) -> bool {
        matches!(self, Self::RootArgs | Self::IaState | Self::ComputeState(_))
    }

    fn list(self, memory: &dyn Memory, arguments: [u64; 5]) -> usize {
        let first = arguments[0] as usize;
        let in_buffer = || memory.u64(first + sga_step3::buffer_field::COMMAND_LIST) as usize;
        match self {
            Self::Step3(step3) => match sga_step3::NATIVE_TARGETS[step3].kind {
                Step3Kind::Close | Step3Kind::BarrierFlush => in_buffer(),
                Step3Kind::Reset => first,
                Step3Kind::Copy => memory.u64(first + ContextClass::Gfx.command_list()) as usize,
            },
            Self::Step4(step4) => {
                sga_step4::watched_list(memory, &sga_step4::NATIVE_TARGETS[step4], arguments[0])
            }
            probe => memory.u64(first + probe.class().command_list()) as usize,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Globals {
    pub(crate) image: usize,
    pub(crate) signature_draw: usize,
    pub(crate) signature_draw_indexed: usize,
    pub(crate) signature_dispatch_compute_list: usize,
    pub(crate) signature_dispatch_gfx_list: usize,
    pub(crate) signature_mesh: usize,
    pub(crate) indirect_heap_buffer: usize,
    pub(crate) indirect_heap_base: usize,
    pub(crate) step4: sga_step4::Addresses,
    pub(crate) step4b: sga_step4b::Addresses,
}

impl Globals {
    pub(crate) const fn from_image(base: usize) -> Self {
        Self {
            image: base,
            signature_draw: base + title_rva::SIGNATURE_DRAW,
            signature_draw_indexed: base + title_rva::SIGNATURE_DRAW_INDEXED,
            signature_dispatch_compute_list: base + title_rva::SIGNATURE_DISPATCH_COMPUTE_LIST,
            signature_dispatch_gfx_list: base + title_rva::SIGNATURE_DISPATCH_GFX_LIST,
            signature_mesh: base + title_rva::SIGNATURE_MESH,
            indirect_heap_buffer: base + title_rva::INDIRECT_HEAP_BUFFER,
            indirect_heap_base: base + title_rva::INDIRECT_HEAP_BASE,
            step4: sga_step4::Addresses::from_image(base),
            step4b: sga_step4b::Addresses::from_image(base),
        }
    }

    const fn signature(&self, signature: Signature) -> usize {
        match signature {
            Signature::Draw => self.signature_draw,
            Signature::DrawIndexed => self.signature_draw_indexed,
            Signature::DispatchComputeList => self.signature_dispatch_compute_list,
            Signature::DispatchGfxList => self.signature_dispatch_gfx_list,
            Signature::Mesh => self.signature_mesh,
        }
    }
}

static GLOBALS: OnceLock<Globals> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Expected {
    Record(RecordCmd),
    Step3(Step3Cmd),
    Step4(Step4Cmd),
}

impl Expected {
    fn called(&self) -> Named {
        match self {
            Self::Record(command) => command.fields(),
            Self::Step3(command) => command.fields(),
            Self::Step4(command) => command.fields(),
        }
    }

    fn packed(&self, memory: &dyn Memory, picture: usize) -> Option<Named> {
        match self {
            Self::Record(command) => command.wire(memory, picture).map(|wire| wire.fields()),
            Self::Step3(_) | Self::Step4(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Forecast {
    pub(crate) cmds: Vec<Expected>,
    pub(crate) gated: bool,
    pub(crate) fresh: Vec<(usize, usize)>,
}

struct Forecaster<'a> {
    mem: &'a dyn Memory,
    journal: Vec<(usize, u64)>,
    cmds: Vec<RecordCmd>,
    fresh: Vec<(usize, usize)>,
}

impl<'a> Forecaster<'a> {
    fn new(memory: &'a dyn Memory) -> Self {
        Self {
            mem: memory,
            journal: Vec::new(),
            cmds: Vec::new(),
            fresh: Vec::new(),
        }
    }
}

impl FlushEnv for Forecaster<'_> {
    fn u8(&self, address: usize) -> u8 {
        self.mem.u8(address)
    }

    fn u16(&self, address: usize) -> u16 {
        self.mem.u16(address)
    }

    fn u32(&self, address: usize) -> u32 {
        self.mem.u32(address)
    }

    fn u64(&self, address: usize) -> u64 {
        match self
            .journal
            .iter()
            .rev()
            .find(|(location, _)| *location == address)
        {
            Some((_, value)) => *value,
            None => self.mem.u64(address),
        }
    }

    fn set_u64(&mut self, address: usize, value: u64) {
        self.journal.push((address, value));
    }

    fn copy(&mut self, _from: usize, _to: usize, _len: usize) {}

    fn command_list(&mut self, context: usize, class: ContextClass) -> usize {
        self.mem.u64(context + class.command_list()) as usize
    }

    fn pre_bind(&mut self, _ctx: usize, _class: ContextClass) {}

    fn fresh_table(
        &mut self,
        _ctx: usize,
        _class: ContextClass,
        _layout: usize,
        _descriptors: u32,
        cached_at: usize,
    ) -> u64 {
        self.fresh.push((self.cmds.len(), cached_at));
        0
    }

    fn emit(&mut self, _list: usize, command: RecordCmd) {
        self.cmds.push(command);
    }
}

fn heap_indirect(
    globals: &Globals,
    memory: &dyn Memory,
    signature: Signature,
    address: u64,
) -> RecordCmd {
    single_indirect(
        memory.u64(globals.signature(signature)),
        memory.u64(globals.indirect_heap_buffer),
        address.wrapping_sub(memory.u64(globals.indirect_heap_base)),
    )
}

pub(crate) fn forecast(
    globals: &Globals,
    memory: &dyn Memory,
    site: usize,
    args: [u64; 5],
) -> Forecast {
    let probe = Probe::of(site);
    let [first, b, c, d, e] = args;
    let context = first as usize;
    let low = |value: u64| value as u32;
    let mut renewed = Vec::new();
    let mut flushed = |flush: &dyn Fn(&mut Forecaster)| {
        let mut environment = Forecaster::new(memory);
        flush(&mut environment);
        renewed = mem::take(&mut environment.fresh);
        environment.cmds
    };
    let record: Vec<RecordCmd> = match probe {
        Probe::RootArgs => flushed(&|environment| flush_root_args(environment, context, b)),
        Probe::ComputeState(class) => {
            flushed(&|environment| flush_compute_state(environment, context, class))
        }
        Probe::IaState => decode_ia_state(memory, context, b),
        Probe::Dispatch(_) => vec![RecordCmd::Dispatch {
            x: low(b),
            y: low(c),
            z: low(d),
        }],
        Probe::ReapplyCached => {
            let object = memory.u64(context + ctx_field::CACHED_RESOURCE) as usize;
            let bound = object != 0 && memory.u64(context + ContextClass::Gfx.command_list()) != 0;
            bound
                .then(|| decode_cached_resource(memory, object))
                .into_iter()
                .collect()
        }
        Probe::SetCached if memory.u64(context + ctx_field::CACHED_RESOURCE) == b => Vec::new(),
        Probe::SetCached => vec![decode_cached_resource(memory, b as usize)],
        Probe::Draw => vec![
            plan_draw(
                memory.u8(context + ctx_field::TOPOLOGY),
                low(b),
                low(c),
                low(d),
            )
            .cmd,
        ],
        Probe::DrawIndexedSingle => vec![RecordCmd::DrawIndexedInstanced {
            index_count: low(b),
            instance_count: 1,
            start_index: low(c),
            base_vertex: low(d) as i32,
            start_instance: 0,
        }],
        Probe::DrawIndexed => vec![RecordCmd::DrawIndexedInstanced {
            index_count: low(b),
            instance_count: low(c),
            start_index: low(d),
            base_vertex: low(e) as i32,
            start_instance: 0,
        }],
        Probe::DispatchMesh => vec![RecordCmd::DispatchMesh {
            x: low(b),
            y: 1,
            z: 1,
        }],
        Probe::IndirectItem { .. } if b == 0 => Vec::new(),
        Probe::IndirectItem { signature, .. } => {
            let (arguments, displacement) = decode_indirect_item(memory, b as usize, low(c));
            vec![single_indirect(
                memory.u64(globals.signature(signature)),
                arguments,
                displacement,
            )]
        }
        Probe::IndirectHeap {
            signature,
            offset: displacement,
            ..
        } => {
            let address = if displacement {
                b.wrapping_add(low(c) as u64)
            } else {
                b
            };
            vec![heap_indirect(globals, memory, signature, address)]
        }
        Probe::Step3(step3) => {
            let commands =
                sga_step3::forecast(memory, &sga_step3::NATIVE_TARGETS[step3], [first, b]);
            return Forecast {
                cmds: commands.into_iter().map(Expected::Step3).collect(),
                gated: false,
                fresh: renewed,
            };
        }
        Probe::Step4(step4) => {
            let commands = sga_step4::forecast(
                memory,
                &globals.step4,
                &sga_step4::NATIVE_TARGETS[step4],
                [first, b],
            );
            return Forecast {
                cmds: commands.into_iter().map(Expected::Step4).collect(),
                gated: false,
                fresh: renewed,
            };
        }
    };
    Forecast {
        cmds: record.into_iter().map(Expected::Record).collect(),
        gated: probe.gated(),
        fresh: renewed,
    }
}

fn settle(memory: &dyn Memory, context: usize, forecast: Forecast) -> Vec<Expected> {
    if forecast.gated && memory.u64(context + ctx_field::PIPELINE) == 0 {
        return Vec::new();
    }
    let mut commands = forecast.cmds;
    for (index, cached_at) in forecast.fresh {
        if let Some(Expected::Record(RecordCmd::RootDescriptorTable { base, .. })) =
            commands.get_mut(index)
        {
            *base = memory.u64(cached_at);
        }
    }
    commands
}

const TAPPED: [usize; 27] = [
    sga_step3::list_slot::CLOSE,
    list_slot::DRAW_INSTANCED,
    list_slot::DRAW_INDEXED_INSTANCED,
    list_slot::DISPATCH,
    list_slot::PRIMITIVE_TOPOLOGY,
    list_slot::STENCIL_REF,
    list_slot::PIPELINE_STATE,
    list_slot::COMPUTE_ROOT_SIGNATURE,
    list_slot::COMPUTE_ROOT_TABLE,
    list_slot::GRAPHICS_ROOT_TABLE,
    list_slot::COMPUTE_ROOT_CONSTANTS,
    list_slot::GRAPHICS_ROOT_CONSTANTS,
    list_slot::COMPUTE_ROOT_SRV,
    list_slot::GRAPHICS_ROOT_SRV,
    list_slot::COMPUTE_ROOT_UAV,
    list_slot::GRAPHICS_ROOT_UAV,
    list_slot::INDEX_BUFFER,
    list_slot::VERTEX_BUFFERS,
    list_slot::EXECUTE_INDIRECT,
    sga_step3::list_slot::COPY_RESOURCE_X,
    list_slot::SHADING_RATE_IMAGE,
    list_slot::DISPATCH_MESH,
    sga_step3::list_slot::RESET_X,
    sga_step3::list_slot::BARRIER_GROUPS,
    sga_step4::list_slot::SET_DESCRIPTOR_HEAPS,
    sga_step4::list_slot::PACKED_STATE,
    sga_step4::list_slot::PIPELINE_SYNC,
];

pub(crate) type SlotFn = unsafe extern "win64" fn(*mut usize, u64, u64, u64, u64, u64, u64) -> u64;

struct Tap {
    table: usize,
    originals: [usize; TAPPED.len()],
    state: TapState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TapState {
    serial: usize,
    blind: bool,
}

static TAPS: RwLock<Vec<Tap>> = RwLock::new(Vec::new());
static TAP_SERIAL: AtomicUsize = AtomicUsize::new(0);

fn tap_state(table: usize) -> Option<TapState> {
    let taps = TAPS.read().unwrap_or_else(PoisonError::into_inner);
    taps.iter()
        .find(|tap| tap.table == table)
        .map(|tap| tap.state)
}

fn tapped_original(table: usize, index: usize) -> usize {
    let taps = TAPS.read().unwrap_or_else(PoisonError::into_inner);
    taps.iter()
        .find(|tap| tap.table == table)
        .map_or(0, |tap| tap.originals[index])
}

#[cfg(windows)]
static WRITE_ENTRY_LOCK: Mutex<()> = Mutex::new(());

#[cfg(windows)]
pub(crate) unsafe fn write_entry(location: usize, value: usize) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    let _guard = WRITE_ENTRY_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mut previous = 0;
    unsafe {
        if VirtualProtect(
            location as *const _,
            size_of::<usize>(),
            PAGE_READWRITE,
            &mut previous,
        ) == 0
        {
            return false;
        }
        (*(location as *const AtomicUsize)).store(value, Release);
        let _ = VirtualProtect(
            location as *const _,
            size_of::<usize>(),
            previous,
            &mut previous,
        );
    }
    true
}

#[cfg(not(windows))]
pub(crate) unsafe fn write_entry(location: usize, value: usize) -> bool {
    unsafe { (*(location as *const AtomicUsize)).store(value, Release) };
    true
}

unsafe fn tap(table: usize) -> TapState {
    if let Some(current_state) = tap_state(table) {
        return current_state;
    }
    let mut taps = TAPS.write().unwrap_or_else(PoisonError::into_inner);
    if let Some(tap) = taps.iter().find(|tap| tap.table == table) {
        return tap.state;
    }
    let originals = TAPPED.map(|slot| unsafe { ((table + slot) as *const usize).read() });
    let waiting = TapState {
        serial: usize::MAX,
        blind: false,
    };
    taps.push(Tap {
        table,
        originals,
        state: waiting,
    });
    let mut blind = false;
    for (slot, spy) in TAPPED.iter().zip(spies()) {
        blind |= !unsafe { write_entry(table + slot, spy) };
    }
    let current_state = TapState {
        serial: TAP_SERIAL.fetch_add(1, AcqRel) + 1,
        blind,
    };
    if let Some(tap) = taps.last_mut() {
        tap.state = current_state;
    }
    current_state
}

struct Seen {
    list: usize,
    put: usize,
    named: Option<Named>,
}

struct Open {
    slots: &'static [usize],
    seen: Vec<Seen>,
    nested: Vec<(usize, Range<usize>)>,
}

thread_local! {
    static SPANS: RefCell<Vec<Open>> = const { RefCell::new(Vec::new()) };
}

fn observe(list: usize, slot: usize, arguments: [u64; 6]) {
    let _ = SPANS.try_with(|spans| {
        let Ok(mut spans) = spans.try_borrow_mut() else {
            return;
        };
        let Some(open) = spans
            .iter_mut()
            .rev()
            .find(|open| open.slots.contains(&slot))
        else {
            return;
        };
        let memory = unsafe { ProcessMemory::new() };
        let call = SlotCall {
            slot,
            args: arguments,
        };
        let named = match RecordCmd::from_slot_call(&call, &memory) {
            Ok(command) => Some(command.fields()),
            Err(_) => match Step3Cmd::from_slot_call(&call, &memory) {
                Ok(command) => Some(command.fields()),
                Err(_) => Step4Cmd::from_slot_call(&call, &memory)
                    .ok()
                    .map(|command| command.fields()),
            },
        };
        open.seen.push(Seen {
            list,
            put: memory.u64(list + list_field::PUT) as usize,
            named,
        });
    });
}

unsafe extern "win64" fn spy<const INDEX: usize>(
    current: *mut usize,
    number: u64,
    this_number: u64,
    inner_number: u64,
    d: u64,
    e: u64,
    f: u64,
) -> u64 {
    let initial = tapped_original(unsafe { current.read() }, INDEX);
    observe(
        current as usize,
        TAPPED[INDEX],
        [number, this_number, inner_number, d, e, f],
    );
    if initial == 0 {
        return 0;
    }
    unsafe {
        mem::transmute::<usize, SlotFn>(initial)(
            current,
            number,
            this_number,
            inner_number,
            d,
            e,
            f,
        )
    }
}

macro_rules! indexed {
    ($function:ident: $($index:literal)*) => {
        [$($function::<$index> as *const () as usize),*]
    };
}

pub(crate) use indexed;

fn spies() -> [usize; TAPPED.len()] {
    indexed!(spy: 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26)
}

fn open_span(slots: &'static [usize]) {
    let _ = SPANS.try_with(|spans| {
        spans.borrow_mut().push(Open {
            slots,
            seen: Vec::new(),
            nested: Vec::new(),
        })
    });
}

fn close_span(list: usize, stored: Range<usize>) -> Option<Open> {
    SPANS
        .try_with(|spans| {
            let mut spans = spans.borrow_mut();
            let open = spans.pop();
            if let Some(parent) = spans.last_mut().filter(|_| list != 0 && !stored.is_empty()) {
                parent.nested.push((list, stored));
            }
            open
        })
        .ok()
        .flatten()
}

fn wire_slots(wire: &Wire) -> &'static [usize] {
    match wire {
        Wire::PrimitiveTopology { .. } => &[list_slot::PRIMITIVE_TOPOLOGY],
        Wire::StencilRef { .. } => &[list_slot::STENCIL_REF],
        Wire::IndexBuffer { .. } => &[list_slot::INDEX_BUFFER],
        Wire::VertexBuffers { .. } => &[list_slot::VERTEX_BUFFERS],
        Wire::DrawInstanced { .. } => &[list_slot::DRAW_INSTANCED],
        Wire::DrawIndexedInstanced { .. } => &[list_slot::DRAW_INDEXED_INSTANCED],
        Wire::Dispatch { .. } => &[list_slot::DISPATCH],
        Wire::RootArg {
            stage: RootStage::Graphics,
            ..
        } => &ROOT_ARG_SLOTS,
        Wire::RootArg {
            stage: RootStage::Compute,
            ..
        } => &COMPUTE_ROOT_ARG_SLOTS,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Verdict {
    Matched,
    Mismatched(Vec<Drift>),
    Unverified,
}

impl Verdict {
    fn with_state(self, mut current_state: Vec<Drift>) -> Self {
        match self {
            verdict if current_state.is_empty() => verdict,
            Self::Mismatched(mut drifts) => {
                drifts.append(&mut current_state);
                Self::Mismatched(drifts)
            }
            Self::Matched | Self::Unverified => Self::Mismatched(current_state),
        }
    }
}

struct Entry {
    list: usize,
    put: usize,
    serial: usize,
    blind: bool,
}

struct Heard {
    at: usize,
    packet: bool,
    named: Named,
}

fn packets_heard(
    memory: &dyn Memory,
    list: usize,
    stored: Range<usize>,
    open: &Open,
) -> Option<Vec<Heard>> {
    if stored.is_empty() {
        return Some(Vec::new());
    }
    let raw_bytes = unsafe { slice::from_raw_parts(stored.start as *const u8, stored.len()) };
    let packets = parse_packets(raw_bytes).ok()?;
    let headers = RootHeaders::read(memory, list, ROOT_HEADER_COUNT);
    let mut heard = Vec::new();
    let mut location = stored.start;
    for packet in &packets {
        let here = location;
        location += 4 + 4 * packet.payload.len();
        if open
            .nested
            .iter()
            .any(|(nested, span)| *nested == list && span.contains(&here))
        {
            continue;
        }
        match Wire::from_packet(packet, &headers) {
            Ok(wire)
                if wire_slots(&wire)
                    .iter()
                    .any(|slot| open.slots.contains(slot)) =>
            {
                heard.push(Heard {
                    at: here,
                    packet: true,
                    named: wire.fields(),
                });
            }
            Ok(_) | Err(ParityError::UnknownOpcode { .. }) => {}
            Err(_) => return None,
        }
    }
    Some(heard)
}

fn judge(
    globals: &Globals,
    memory: &dyn Memory,
    site: usize,
    arguments: [u64; 5],
    record: &Entry,
    forecast: Forecast,
    open: Open,
) -> Verdict {
    let probe = Probe::of(site);
    if record.blind {
        return Verdict::Unverified;
    }
    let list = if record.list != 0 {
        record.list
    } else {
        probe.list(memory, arguments)
    };
    let mut heard = Vec::new();
    if record.list == 0 && list != 0 {
        let current_state = unsafe { tap(memory.u64(list) as usize) };
        let blind_to_packets = probe.has_packets()
            && memory.u64(list + list_field::PUT) < memory.u64(list + list_field::LIMIT);
        if current_state.blind
            || current_state.serial > record.serial
            || blind_to_packets
            || probe.forecast_goes_stale_on_list_open()
        {
            return Verdict::Unverified;
        }
    } else if list != 0 && probe.has_packets() {
        let finish = memory.u64(list + list_field::PUT) as usize;
        if finish < record.put || finish - record.put > MAX_STREAM_BYTES {
            return Verdict::Unverified;
        }
        match packets_heard(memory, list, record.put..finish, &open) {
            Some(packets) => heard = packets,
            None => return Verdict::Unverified,
        }
    }
    let wrote_packets = !heard.is_empty();
    for visited in open.seen {
        if list != 0 && visited.list != list {
            continue;
        }
        let Some(named) = visited.named else {
            return Verdict::Unverified;
        };
        heard.push(Heard {
            at: visited.put,
            packet: false,
            named,
        });
    }
    heard.sort_by_key(|item| (item.at, item.packet));

    let mut expected = settle(memory, arguments[0] as usize, forecast);
    let unbound_index_buffer = Expected::Record(RecordCmd::IndexBuffer { view: None });
    if wrote_packets
        && !heard
            .iter()
            .any(|item| !item.packet && item.named.0 == "IndexBuffer")
    {
        expected.retain(|command| *command != unbound_index_buffer);
    }
    let native = expected
        .iter()
        .enumerate()
        .map(|(index, command)| match heard.get(index) {
            Some(item) if item.packet => command
                .packed(memory, globals.image)
                .unwrap_or_else(|| command.called()),
            _ => command.called(),
        })
        .collect();
    match compare_all(native, heard.into_iter().map(|item| item.named).collect()) {
        Ok(()) => Verdict::Matched,
        Err(drifts) => Verdict::Mismatched(drifts),
    }
}

struct Counters {
    calls: AtomicU64,
    matched: AtomicU64,
    mismatched: AtomicU64,
    unverified: AtomicU64,
}

impl Counters {
    #[allow(clippy::declare_interior_mutable_const)]
    const ZERO: Self = Self {
        calls: AtomicU64::new(0),
        matched: AtomicU64::new(0),
        mismatched: AtomicU64::new(0),
        unverified: AtomicU64::new(0),
    };
}

static COUNTERS: [Counters; SITE_COUNT] = [Counters::ZERO; SITE_COUNT];
static FIRST_MISMATCH: [Mutex<Option<Vec<Drift>>>; SITE_COUNT] =
    [const { Mutex::new(None) }; SITE_COUNT];
static TRAMPS: [AtomicUsize; SITE_COUNT] = [const { AtomicUsize::new(0) }; SITE_COUNT];

/// One site's counters at a point in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SiteCounts {
    pub calls: u64,
    pub matched: u64,
    pub mismatched: u64,
    pub unverified: u64,
}

/// The counters of `site`.
pub fn counts(site: usize) -> SiteCounts {
    let counters = &COUNTERS[site];
    SiteCounts {
        calls: counters.calls.load(Relaxed),
        matched: counters.matched.load(Relaxed),
        mismatched: counters.mismatched.load(Relaxed),
        unverified: counters.unverified.load(Relaxed),
    }
}

/// The field differences of the first call of `site` whose recording drifted from the title's.
pub fn first_mismatch(site: usize) -> Option<Vec<Drift>> {
    FIRST_MISMATCH[site]
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// The wrapped sites that ran, each as the title entry it wraps and its counters.
pub fn summary() -> Vec<(&'static Baked, SiteCounts)> {
    (0..SITE_COUNT)
        .map(|site| (baked(site), counts(site)))
        .filter(|(_, visited)| visited.calls != 0)
        .collect()
}

static EXIT_SUMMARISED: AtomicBool = AtomicBool::new(false);

fn exit_summary() -> Vec<(&'static Baked, SiteCounts)> {
    if EXIT_SUMMARISED.swap(true, AcqRel) {
        Vec::new()
    } else {
        summary()
    }
}

/// Logs one line per wrapped site that ran.
pub fn log_summary() {
    log_sites(summary());
}

/// Logs the summary on the first exit path that reaches it and nothing on a later one.
pub fn log_exit_summary() {
    log_sites(exit_summary());
}

fn log_sites(sites: Vec<(&'static Baked, SiteCounts)>) {
    for (baked, seen) in sites {
        tracing::info!(
            site = baked.export,
            rva = format_args!("{:#x}", baked.rva),
            calls = seen.calls,
            matched = seen.matched,
            mismatched = seen.mismatched,
            unverified = seen.unverified,
            "sga live check summary"
        );
    }
}

fn count(site: usize, verdict: Verdict) {
    let counters = &COUNTERS[site];
    match verdict {
        Verdict::Matched => counters.matched.fetch_add(1, Relaxed),
        Verdict::Unverified => counters.unverified.fetch_add(1, Relaxed),
        Verdict::Mismatched(drifts) => {
            let mut first = FIRST_MISMATCH[site]
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if first.is_none() {
                let baked = baked(site);
                for drift in &drifts {
                    tracing::warn!(
                        site = baked.export,
                        rva = format_args!("{:#x}", baked.rva),
                        command = drift.command,
                        field = drift.field,
                        element = drift.element,
                        native = format_args!("{:#x}", drift.native),
                        xbox = format_args!("{:#x}", drift.xbox),
                        "sga live check: first mismatch"
                    );
                }
                *first = Some(drifts);
            }
            counters.mismatched.fetch_add(1, Relaxed)
        }
    };
    let calls = counters.calls.fetch_add(1, Relaxed) + 1;
    if calls >= SUMMARY_FROM && calls.is_power_of_two() {
        log_summary();
    }
}

pub(crate) unsafe fn checked(
    site: usize,
    globals: &Globals,
    arguments: [u64; 5],
    initial: impl FnOnce() -> u64,
) -> u64 {
    let memory = unsafe { ProcessMemory::new() };
    let probe = Probe::of(site);
    let list = probe.list(&memory, arguments);
    let mut record = Entry {
        list,
        put: 0,
        serial: TAP_SERIAL.load(Acquire),
        blind: false,
    };
    if list != 0 {
        record.blind = unsafe { tap(memory.u64(list) as usize) }.blind;
        record.put = memory.u64(list + list_field::PUT) as usize;
    }
    let forecast = forecast(globals, &memory, site, arguments);
    let earlier = probe.step4().map(|target| {
        (
            target,
            sga_step4::snapshot(&memory, &globals.step4, target, arguments),
        )
    });
    open_span(probe.slots());
    let result = initial();
    let finish = if list == 0 {
        0
    } else {
        memory.u64(list + list_field::PUT) as usize
    };
    let Some(open) = close_span(list, record.put..finish.max(record.put)) else {
        count(site, Verdict::Unverified);
        return result;
    };
    let current_state = match &earlier {
        Some((target, earlier)) => {
            sga_step4::state_drift(&memory, &globals.step4, target, arguments, earlier, result)
        }
        None => Vec::new(),
    };
    count(
        site,
        judge(globals, &memory, site, arguments, &record, forecast, open).with_state(current_state),
    );
    result
}

pub(crate) unsafe fn checked_device(
    site: usize,
    globals: &Globals,
    arguments: [u64; 6],
    initial: impl FnOnce() -> u64,
) -> u64 {
    let Some(category) = device_kind(site) else {
        return initial();
    };
    let memory = unsafe { ProcessMemory::new() };
    let location = &globals.step4b;
    let hears = unsafe { sga_step4b::tap_device(&memory, location, category) };
    let earlier = sga_step4b::snapshot(&memory, category, arguments);
    sga_device_tap::listen(category.slots(), category.decoder());
    let result = initial();
    let heard = sga_device_tap::heard();
    let returned = category.returned(result);
    let verdict = match (
        sga_step4b::expected(&memory, location, category, arguments, &earlier, result),
        heard,
    ) {
        (Some(effects), Some(heard)) if hears => {
            let calls = match compare_all(effects.calls_through(category.slots()), heard) {
                Ok(()) => Verdict::Matched,
                Err(drifts) => Verdict::Mismatched(drifts),
            };
            calls.with_state(effects.drift(&memory, category.name(), returned))
        }
        (Some(effects), _) => {
            Verdict::Unverified.with_state(effects.drift(&memory, category.name(), returned))
        }
        (None, _) => Verdict::Unverified,
    };
    count(site, verdict);
    result
}

type TitleFn = unsafe extern "win64" fn(u64, u64, u64, u64, u64, u64) -> u64;

unsafe extern "win64" fn runner<const SITE: usize>(
    number: u64,
    this_number: u64,
    inner_number: u64,
    d: u64,
    e: u64,
    f: u64,
) -> u64 {
    let initial =
        bridge::host_original(baked(SITE).rva).unwrap_or_else(|| TRAMPS[SITE].load(Acquire));
    if initial == 0 {
        return 0;
    }
    let initial = unsafe { mem::transmute::<usize, TitleFn>(initial) };
    let title = || unsafe { initial(number, this_number, inner_number, d, e, f) };
    match GLOBALS.get() {
        Some(globals) if STEP4B_SITES.contains(&SITE) => unsafe {
            checked_device(
                SITE,
                globals,
                [number, this_number, inner_number, d, e, f],
                title,
            )
        },
        Some(globals) => unsafe {
            checked(
                SITE,
                globals,
                [number, this_number, inner_number, d, e],
                title,
            )
        },
        None => title(),
    }
}

fn runners() -> [usize; SITE_COUNT] {
    indexed!(
        runner: 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39 40
        41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63 64 65
    )
}

#[cfg(windows)]
pub(crate) unsafe fn install(base: usize, size: usize, sites: Range<usize>) -> usize {
    let _ = GLOBALS.set(Globals::from_image(base));
    let runners = runners();
    let mut installed = 0;
    for site in sites {
        let baked = baked(site);
        if bridge::recomp_owns(baked.rva) {
            tracing::info!(
                site = baked.export,
                rva = format_args!("{:#x}", baked.rva),
                "sga live check: entry already owned, left as it is"
            );
            continue;
        }
        let target = super::FunctionTarget {
            name: baked.export,
            offset: baked.rva,
            prologue: &baked.prologue,
            replacement: runners[site],
        };
        match unsafe { super::install_wrapper(base, size, &target, &TRAMPS[site]) } {
            super::RecompStatus::Done => installed += 1,
            status => {
                tracing::warn!(
                    site = baked.export,
                    rva = format_args!("{:#x}", baked.rva),
                    ?status,
                    "sga live check: wrapper refused"
                );
            }
        }
    }
    installed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sga_record::COMPUTE_CONTEXT_SHIFT;
    use crate::sga_record::{
        DIRTY_INDEX_BUFFER, DIRTY_STENCIL_REF, FORMAT_R16_UINT, IndexBufferView, RootViewKind,
        TOPOLOGY_QUAD_LIST, buffer_field, cached_object, layout_field, packet,
    };
    use crate::sga_step3::{BarrierGroup, COPY_WHOLE_RESOURCE_FLAGS, copied_object};
    use std::mem;

    const TITLE_RESULT: u64 = 0xfeed_f00d;
    const CTX_BYTES: usize = 0x4_8000;
    const COMPUTE_SHIFT: usize = COMPUTE_CONTEXT_SHIFT;

    unsafe extern "win64" fn sink(
        _this: *mut usize,
        _a: u64,
        _b: u64,
        _c: u64,
        _d: u64,
        _e: u64,
        _f: u64,
    ) -> u64 {
        0
    }

    fn block(raw_bytes: usize) -> usize {
        Box::leak(vec![0u64; raw_bytes.div_ceil(8)].into_boxed_slice()).as_mut_ptr() as usize
    }

    fn poke<T>(location: usize, value: T) {
        unsafe { (location as *mut T).write_unaligned(value) }
    }

    fn peek(location: usize) -> u64 {
        unsafe { (location as *const u64).read_unaligned() }
    }

    fn table() -> usize {
        Box::leak(Box::new([sink as *const () as usize; 160])).as_mut_ptr() as usize
    }

    fn list_with_room(table: usize, dwords: usize) -> usize {
        let list = block(0x600);
        let stream = block(0x100);
        poke(list, table as u64);
        poke(list + list_field::PUT, stream as u64);
        poke(list + list_field::LIMIT, (stream + 4 * dwords) as u64);
        list
    }

    fn list() -> usize {
        list_with_room(table(), 0)
    }

    fn ctx(class: ContextClass, list: usize) -> usize {
        let context = block(CTX_BYTES);
        poke(context + class.command_list(), list as u64);
        context
    }

    fn call(list: usize, slot: usize, arguments: &[u64]) -> u64 {
        let mut padded = [0u64; 6];
        padded[..arguments.len()].copy_from_slice(arguments);
        let [left, right, c, d, e, f] = padded;
        unsafe {
            let table = (list as *const usize).read();
            let method = mem::transmute::<usize, SlotFn>(((table + slot) as *const usize).read());
            method(list as *mut usize, left, right, c, d, e, f)
        }
    }

    fn write_packet(list: usize, header: u32, payload: &[u32]) {
        let put = peek(list + list_field::PUT) as usize;
        poke(put, header);
        for (index, dword) in payload.iter().enumerate() {
            poke(put + 4 + 4 * index, *dword);
        }
        poke(list + list_field::PUT, (put + 4 + 4 * payload.len()) as u64);
    }

    const fn header(opcode: u8, dwords: u32) -> u32 {
        (dwords - 1) << 16 | (opcode as u32) << 8
    }

    fn site(image_offset: usize) -> usize {
        site_of(image_offset).unwrap()
    }

    fn list_sites() -> Range<usize> {
        0..STEP4_SITES.end
    }

    fn run_returning(
        site: usize,
        globals: &Globals,
        arguments: &[u64],
        title: impl FnOnce() -> u64,
    ) -> u64 {
        let mut padded = [0u64; 5];
        padded[..arguments.len()].copy_from_slice(arguments);
        unsafe { checked(site, globals, padded, title) }
    }

    fn run(site: usize, globals: &Globals, arguments: &[u64], title: impl FnOnce()) -> u64 {
        run_returning(site, globals, arguments, || {
            title();
            TITLE_RESULT
        })
    }

    fn bound_heaps(main: u64, sampler: u64) -> Globals {
        let wrappers = block(0x100);
        let step4 = sga_step4::Addresses {
            main_heap_wrapper: wrappers,
            sampler_heap_wrapper: wrappers + 0x80,
            ..Default::default()
        };
        poke(wrappers + sga_step4::heap_wrapper::HEAP, main);
        poke(wrappers + 0x80 + sga_step4::heap_wrapper::HEAP, sampler);
        Globals {
            step4,
            ..Globals::default()
        }
    }

    struct LowPageTraps(ProcessMemory);

    impl LowPageTraps {
        fn mapped(address: usize) -> usize {
            assert!(address >= 0x1_0000, "read of unmapped {address:#x}");
            address
        }
    }

    impl Memory for LowPageTraps {
        fn u8(&self, address: usize) -> u8 {
            self.0.u8(Self::mapped(address))
        }

        fn u16(&self, address: usize) -> u16 {
            self.0.u16(Self::mapped(address))
        }

        fn u32(&self, address: usize) -> u32 {
            self.0.u32(Self::mapped(address))
        }

        fn u64(&self, address: usize) -> u64 {
            self.0.u64(Self::mapped(address))
        }
    }

    fn tally(calls: u64, matched: u64, mismatched: u64, unverified: u64) -> SiteCounts {
        SiteCounts {
            calls,
            matched,
            mismatched,
            unverified,
        }
    }

    const fn drift(
        command: usize,
        field: &'static str,
        element: u32,
        native: u64,
        xbox: u64,
    ) -> Drift {
        Drift {
            command,
            field,
            element,
            native,
            xbox,
        }
    }

    #[test]
    fn every_site_has_the_probe_of_its_title_entry() {
        assert_eq!(STEP2_SITES.len(), STEP2_TARGETS.len());
        assert_eq!(STEP3_SITES.len(), sga_step3::NATIVE_TARGETS.len());
        for (site, target) in STEP2_TARGETS.iter().enumerate() {
            assert_eq!(
                Probe::of(site).class(),
                target.class,
                "{:#x}",
                target.baked.rva
            );
            assert_eq!(site_of(target.baked.rva), Some(site));
        }
        for (step3, target) in sga_step3::NATIVE_TARGETS.iter().enumerate() {
            let site = STEP3_SITES.start + step3;
            assert_eq!(site_of(target.baked.rva), Some(site));
            assert_eq!(Probe::of(site).slots(), [target.slot]);
        }
        let probe_at = |image_offset| Probe::of(site(image_offset));
        assert_eq!(probe_at(0x3_2130), Probe::RootArgs);
        assert_eq!(probe_at(0x3_2520), Probe::IaState);
        assert_eq!(probe_at(0x5_75f0), Probe::ReapplyCached);
        assert_eq!(probe_at(0x248_c140), Probe::SetCached);
        assert_eq!(probe_at(0xb_fa70), Probe::Draw);
        assert_eq!(probe_at(0x27_4750), Probe::DrawIndexedSingle);
        assert_eq!(probe_at(0x248_ce00), Probe::DrawIndexed);
        assert_eq!(probe_at(0x555_e640), Probe::DispatchMesh);
        assert_eq!(
            probe_at(0x9_4360),
            item(ContextClass::Compute, Signature::DispatchComputeList, false)
        );
        assert_eq!(
            probe_at(0x248_ca90),
            item(ContextClass::Gfx, Signature::DispatchGfxList, false)
        );
        assert_eq!(
            probe_at(0x248_cd20),
            heap(ContextClass::Compute, Signature::DispatchComputeList, false)
        );
        assert_eq!(
            probe_at(0x248_d000),
            item(ContextClass::Gfx, Signature::Draw, true)
        );
        assert_eq!(
            probe_at(0x248_d1b0),
            heap(ContextClass::Gfx, Signature::Draw, true)
        );
        assert_eq!(
            probe_at(0x248_d350),
            item(ContextClass::Gfx, Signature::DrawIndexed, true)
        );
        assert_eq!(
            probe_at(0x248_d500),
            heap(ContextClass::Gfx, Signature::DrawIndexed, true)
        );
        assert_eq!(
            probe_at(0x4e3_3e10),
            item(ContextClass::Gfx, Signature::Mesh, true)
        );
        assert_eq!(
            probe_at(0x555_e800),
            heap(ContextClass::Gfx, Signature::Mesh, true)
        );
        let every_slot_is_tapped = list_sites().all(|site| {
            Probe::of(site)
                .slots()
                .iter()
                .all(|slot| TAPPED.contains(slot))
        });
        assert!(every_slot_is_tapped);
        assert_eq!(STEP4B_SITES.len(), sga_step4b::NATIVE_TARGETS.len());
        for (step4b, target) in sga_step4b::NATIVE_TARGETS.iter().enumerate() {
            let site = STEP4B_SITES.start + step4b;
            assert_eq!(site_of(target.baked.rva), Some(site));
            assert_eq!(device_kind(site), Some(target.kind));
            assert!(
                target
                    .kind
                    .slots()
                    .iter()
                    .all(|slot| sga_device_tap::TAPPED.contains(slot)),
                "{:#x}",
                target.baked.rva
            );
        }
        assert_eq!((0..STEP4B_SITES.start).find_map(device_kind), None);
    }

    #[test]
    fn a_matching_slot_call_counts_matched_and_the_title_result_is_returned() {
        let site = site(0x5_6a20);
        let list = list();
        let context = ctx(ContextClass::Gfx, list);
        let result = run(
            site,
            &Globals::default(),
            &[context as u64, 3, 4, 5],
            || {
                call(list, list_slot::DISPATCH, &[3, 4, 5]);
            },
        );
        assert_eq!(result, TITLE_RESULT);
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        assert_eq!(first_mismatch(site), None);
    }

    #[test]
    fn a_single_drifted_field_is_counted_and_named_and_the_title_result_still_returned() {
        let site = site(0x13_e340);
        let list = list();
        let context = ctx(ContextClass::Compute, list);
        let result = run(
            site,
            &Globals::default(),
            &[context as u64, 3, 4, 5],
            || {
                call(list, list_slot::DISPATCH, &[3, 4, 6]);
            },
        );
        assert_eq!(result, TITLE_RESULT);
        assert_eq!(counts(site), tally(1, 0, 1, 0));
        assert_eq!(first_mismatch(site), Some(vec![drift(0, "z", 0, 5, 6)]));
        run(
            site,
            &Globals::default(),
            &[context as u64, 3, 4, 5],
            || {
                call(list, list_slot::DISPATCH, &[9, 4, 5]);
            },
        );
        assert_eq!(counts(site), tally(2, 0, 2, 0));
        assert_eq!(first_mismatch(site), Some(vec![drift(0, "z", 0, 5, 6)]));
    }

    #[test]
    fn a_command_the_title_never_recorded_is_a_mismatch() {
        let site = site(0x9_4360);
        let list = list();
        let context = ctx(ContextClass::Compute, list);
        let signature = block(8);
        poke(signature, 0x51_6000u64);
        let globals = Globals {
            signature_dispatch_compute_list: signature,
            ..Globals::default()
        };
        let item = block(0x40);
        poke(item + 0x10, 0x40u16);
        poke(item + 0x14, 0x100u32);
        poke(item + 0x20, 0x9_0000_2000u64);
        let arguments = [context as u64, item as u64, 0x20];
        run(site, &globals, &arguments, || {
            call(
                list,
                list_slot::EXECUTE_INDIRECT,
                &[0x51_6000, 1, 0x9_0000_2000, 0x120, 0, 0],
            );
        });
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        run(site, &globals, &arguments, || {});
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(0, "command_count", 0, 1, 0)])
        );
    }

    #[test]
    fn a_drifted_packet_dword_is_counted_and_named() {
        let site = site(0x27_4750);
        let list = list_with_room(table(), 32);
        let context = ctx(ContextClass::Gfx, list);
        poke(context + ctx_field::PIPELINE, 0x7000u64);
        let arguments = [context as u64, 36, 12, 7];
        let draw = header(packet::DRAW_INDEXED, 5);
        run(site, &Globals::default(), &arguments, || {
            write_packet(list, header(0x99, 2), &[0xdead, 0xbeef]);
            write_packet(list, draw, &[1, 12, 36, 7, 0]);
        });
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        run(site, &Globals::default(), &arguments, || {
            write_packet(list, draw, &[1, 12, 36, 8, 0])
        });
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(0, "base_vertex", 0, 7, 8)])
        );
    }

    #[test]
    fn a_slot_call_keeps_its_place_among_packets() {
        let site = site(0x3_2520);
        let list = list_with_room(table(), 32);
        let context = ctx(ContextClass::Gfx, list);
        let buffer = block(0x40);
        poke(buffer + buffer_field::ELEMENT_COUNT, 100u32);
        poke(buffer + buffer_field::ELEMENT_SIZE, 2u16);
        poke(buffer + buffer_field::GPU_ADDRESS, 0x9000_1000u64);
        poke(context + ctx_field::INDEX_BUFFER, buffer as u64);
        poke(context + ctx_field::STENCIL_REF, 0x80u32);
        let resource_view = block(16);
        poke(
            resource_view,
            IndexBufferView {
                location: 0x9000_1000,
                size: 200,
                format: FORMAT_R16_UINT,
            },
        );
        let arguments = [context as u64, DIRTY_INDEX_BUFFER | DIRTY_STENCIL_REF];
        let stencil = header(packet::STENCIL_REF, 1);
        run(site, &Globals::default(), &arguments, || {
            call(list, list_slot::INDEX_BUFFER, &[resource_view as u64]);
            write_packet(list, stencil, &[0x80]);
        });
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        run(site, &Globals::default(), &arguments, || {
            write_packet(list, stencil, &[0x80]);
            call(list, list_slot::INDEX_BUFFER, &[resource_view as u64]);
        });
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(0, "kind", 0, 0, 0), drift(1, "kind", 0, 0, 0)])
        );
    }

    #[test]
    fn a_list_made_during_the_call_is_unverified_until_its_table_is_tapped() {
        let site = site(0x248_c140);
        let table = table();
        let object = block(0x40);
        poke(object + cached_object::RESOURCE, 0x66_0000u64);
        let set = |context: usize| {
            run(
                site,
                &Globals::default(),
                &[context as u64, object as u64],
                || {
                    let list = list_with_room(table, 0);
                    poke(context + ContextClass::Gfx.command_list(), list as u64);
                    poke(context + ctx_field::CACHED_RESOURCE, object as u64);
                    call(list, list_slot::SHADING_RATE_IMAGE, &[0x66_0000]);
                },
            )
        };
        assert_eq!(set(ctx(ContextClass::Gfx, 0)), TITLE_RESULT);
        assert_eq!(counts(site), tally(1, 0, 0, 1));
        set(ctx(ContextClass::Gfx, 0));
        assert_eq!(counts(site), tally(2, 1, 0, 1));
        let same = ctx(ContextClass::Gfx, list_with_room(table, 0));
        poke(same + ctx_field::CACHED_RESOURCE, object as u64);
        run(
            site,
            &Globals::default(),
            &[same as u64, object as u64],
            || {},
        );
        assert_eq!(counts(site), tally(3, 2, 0, 1));
        assert_eq!(first_mismatch(site), None);
    }

    #[test]
    fn the_cached_resource_is_reapplied_only_onto_a_live_list() {
        let site = site(0x5_75f0);
        let list = list();
        let object = block(0x40);
        poke(object + cached_object::RESOURCE, 0x77_0000u64);
        let bound = ctx(ContextClass::Gfx, list);
        poke(bound + ctx_field::CACHED_RESOURCE, object as u64);
        run(site, &Globals::default(), &[bound as u64], || {
            call(list, list_slot::SHADING_RATE_IMAGE, &[0x77_0000]);
        });
        let listless = ctx(ContextClass::Gfx, 0);
        poke(listless + ctx_field::CACHED_RESOURCE, object as u64);
        run(site, &Globals::default(), &[listless as u64], || {});
        assert_eq!(counts(site), tally(2, 2, 0, 0));
        run(site, &Globals::default(), &[bound as u64], || {
            call(list, list_slot::SHADING_RATE_IMAGE, &[0x77_0001]);
        });
        assert_eq!(counts(site), tally(3, 2, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(0, "resource", 0, 0x77_0000, 0x77_0001)])
        );
    }

    #[test]
    fn a_quad_draw_is_expected_indexed_and_only_with_a_pipeline_bound() {
        let site = site(0xb_fa70);
        let list = list();
        let context = ctx(ContextClass::Gfx, list);
        poke(context + ctx_field::TOPOLOGY, TOPOLOGY_QUAD_LIST);
        let arguments = [context as u64, 8, 2, 40];
        run(site, &Globals::default(), &arguments, || {});
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        poke(context + ctx_field::PIPELINE, 0x7000u64);
        run(site, &Globals::default(), &arguments, || {
            call(list, list_slot::DRAW_INDEXED_INSTANCED, &[18, 2, 0, 40, 0]);
        });
        assert_eq!(counts(site), tally(2, 2, 0, 0));
        run(site, &Globals::default(), &arguments, || {
            call(list, list_slot::DRAW_INSTANCED, &[8, 2, 40, 0]);
        });
        assert_eq!(counts(site), tally(3, 2, 1, 0));
        assert_eq!(first_mismatch(site), Some(vec![drift(0, "kind", 0, 0, 0)]));
    }

    #[test]
    fn a_heap_indirect_dispatch_is_expected_at_its_offset_into_the_heap() {
        let site = site(0x248_cbe0);
        let list = list();
        let context = ctx(ContextClass::Gfx, list);
        let cells = block(24);
        poke(cells, 0x51_7000u64);
        poke(cells + 8, 0x9_0000_0000u64);
        poke(cells + 16, 0x4_0000_0000u64);
        let globals = Globals {
            signature_dispatch_gfx_list: cells,
            indirect_heap_buffer: cells + 8,
            indirect_heap_base: cells + 16,
            ..Globals::default()
        };
        let arguments = [context as u64, 0x4_0000_1000, 0x30];
        run(site, &globals, &arguments, || {
            call(
                list,
                list_slot::EXECUTE_INDIRECT,
                &[0x51_7000, 1, 0x9_0000_0000, 0x1030, 0, 0],
            );
        });
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        run(site, &globals, &arguments, || {
            call(
                list,
                list_slot::EXECUTE_INDIRECT,
                &[0x51_7000, 1, 0x9_0000_0000, 0x1000, 0, 0],
            );
        });
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(0, "arguments_offset", 0, 0x1030, 0x1000)])
        );
    }

    #[test]
    fn a_compute_state_flush_is_forecast_without_touching_the_context() {
        let site = site(0x248_c6b0);
        let list = list();
        let context = ctx(ContextClass::Compute, list);
        let layout = block(0x200);
        let table_layout = block(0x20);
        poke(table_layout + layout_field::TABLE_DESCRIPTORS, 3u16);
        poke(context + ctx_field::COMPUTE_LAYOUT, layout as u64);
        poke(layout + layout_field::COMPUTE_PIPELINE, 0x70_5000u64);
        poke(layout + layout_field::COMPUTE_SIGNATURE, 0x70_6000u64);
        poke(
            layout + layout_field::COMPUTE_TABLE_LAYOUTS,
            table_layout as u64,
        );
        poke(
            layout + layout_field::COMPUTE_TABLE_INDICES,
            [2u8, 0xff, 0xff, 0xff],
        );
        poke(layout + layout_field::COMPUTE_SRV_INDEX, 4u8);
        poke(layout + layout_field::COMPUTE_SRV_COUNT, 1u8);
        poke(layout + layout_field::COMPUTE_CONSTANTS_INDEX, 5u8);
        poke(layout + layout_field::COMPUTE_CONSTANTS_COUNT, 2u8);
        poke(context + ctx_field::PENDING_DIRTY, 1u64);
        poke(context + ctx_field::COMPUTE_ROOT_SRVS, 0x3_0000_1000u64);
        let constants = context + ctx_field::COMPUTE_ROOT_CONSTANTS - COMPUTE_SHIFT;
        poke(constants, [0x11u32, 0x22]);
        let cached_table = context + ctx_field::GFX_CACHED_TABLES - COMPUTE_SHIFT;
        let earlier: Vec<u64> = (0..CTX_BYTES / 8)
            .map(|data_word| peek(context + 8 * data_word))
            .collect();

        let memory = unsafe { ProcessMemory::new() };
        let forecast = forecast(
            &Globals::default(),
            &memory,
            site,
            [context as u64, 0, 0, 0, 0],
        );
        let root = |command: RecordCmd| Expected::Record(command);
        assert_eq!(
            forecast,
            Forecast {
                cmds: vec![
                    root(RecordCmd::PipelineState {
                        pipeline: 0x70_5000
                    }),
                    root(RecordCmd::ComputeRootSignature {
                        signature: 0x70_6000
                    }),
                    root(RecordCmd::RootDescriptorTable {
                        stage: RootStage::Compute,
                        index: 2,
                        base: 0
                    }),
                    root(RecordCmd::RootView {
                        stage: RootStage::Compute,
                        kind: RootViewKind::Srv,
                        index: 4,
                        address: 0x3_0000_1000
                    }),
                    root(RecordCmd::RootConstants {
                        stage: RootStage::Compute,
                        index: 5,
                        values: vec![0x11, 0x22],
                        dest_offset: 0
                    }),
                ],
                gated: false,
                fresh: vec![(2, cached_table)],
            }
        );
        let later: Vec<u64> = (0..CTX_BYTES / 8)
            .map(|data_word| peek(context + 8 * data_word))
            .collect();
        assert_eq!(earlier, later);

        let title = |data_words: [u32; 2]| {
            run(site, &Globals::default(), &[context as u64], || {
                call(list, list_slot::PIPELINE_STATE, &[0x70_5000]);
                call(list, list_slot::COMPUTE_ROOT_SIGNATURE, &[0x70_6000]);
                poke(cached_table, 0xab_c000u64);
                call(list, list_slot::COMPUTE_ROOT_TABLE, &[2, 0xab_c000]);
                call(list, list_slot::COMPUTE_ROOT_SRV, &[4, 0x3_0000_1000]);
                let dispatched = block(8);
                poke(dispatched, data_words);
                call(
                    list,
                    list_slot::COMPUTE_ROOT_CONSTANTS,
                    &[5, 2, dispatched as u64, 0],
                );
            })
        };
        title([0x11, 0x22]);
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        title([0x11, 0x23]);
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(4, "value", 1, 0x22, 0x23)])
        );
    }

    #[test]
    fn a_close_and_the_barrier_flush_inside_it_are_each_judged_on_their_own_calls() {
        let close = site(sga_step3::title_rva::CLOSE_GFX_LIST);
        let flush = site(sga_step3::title_rva::FLUSH_GFX_BARRIERS);
        let list = list();
        let buffer = block(0x1_b200);
        poke(buffer + sga_step3::buffer_field::COMMAND_LIST, list as u64);
        poke(buffer + sga_step3::buffer_field::BARRIER_GROUP_COUNT, 2u32);
        let groups = buffer + sga_step3::buffer_field::BARRIER_GROUPS;
        poke(
            groups,
            [
                BarrierGroup {
                    kind: 1,
                    count: 3,
                    barriers: 0xb000,
                },
                BarrierGroup {
                    kind: 0,
                    count: 1,
                    barriers: 0xb100,
                },
            ],
        );
        let closes = |dispatched: u64| {
            run(close, &Globals::default(), &[buffer as u64], || {
                run(flush, &Globals::default(), &[buffer as u64], || {
                    call(
                        list,
                        sga_step3::list_slot::BARRIER_GROUPS,
                        &[dispatched, groups as u64],
                    );
                });
                call(list, sga_step3::list_slot::CLOSE, &[]);
            })
        };
        assert_eq!(closes(2), TITLE_RESULT);
        assert_eq!(counts(close), tally(1, 1, 0, 0));
        assert_eq!(counts(flush), tally(1, 1, 0, 0));
        closes(1);
        assert_eq!(counts(close), tally(2, 2, 0, 0));
        assert_eq!(counts(flush), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(flush),
            Some(vec![drift(0, "field_count", 0, 7, 4)])
        );
        assert_eq!(first_mismatch(close), None);
    }

    #[test]
    fn a_state_flush_that_opens_its_list_is_unverified_not_mismatched() {
        let stale = [0x3_2130, 0x3_2520, 0x248_c2a0, 0x248_c6b0].map(site);
        let goes_stale: Vec<usize> = list_sites()
            .filter(|site| Probe::of(*site).forecast_goes_stale_on_list_open())
            .collect();
        assert_eq!(goes_stale, stale);

        let table = table();
        unsafe { tap(table) };
        let memory = unsafe { ProcessMemory::new() };
        let opened = |context: usize| {
            let list = list_with_room(table, 0);
            poke(context + ContextClass::Gfx.command_list(), list as u64);
            list
        };

        let compute_state = site(0x248_c2a0);
        let context = ctx(ContextClass::Gfx, 0);
        let layout = block(0x200);
        poke(context + ctx_field::COMPUTE_LAYOUT, layout as u64);
        poke(layout + layout_field::COMPUTE_PIPELINE, 0x70_5000u64);
        poke(layout + layout_field::COMPUTE_SIGNATURE, 0x70_6000u64);
        poke(layout + layout_field::COMPUTE_TABLE_INDICES, [0xffu8; 4]);
        poke(context + ctx_field::PIPELINE, 0x70_5000u64);
        poke(context + ctx_field::COMPUTE_SIGNATURE, 0x70_6000u64);
        let arguments = [context as u64];
        assert_eq!(
            forecast(
                &Globals::default(),
                &memory,
                compute_state,
                [context as u64, 0, 0, 0, 0]
            ),
            Forecast::default()
        );
        let binds = |list: usize| {
            call(list, list_slot::PIPELINE_STATE, &[0x70_5000]);
            call(list, list_slot::COMPUTE_ROOT_SIGNATURE, &[0x70_6000]);
            poke(context + ctx_field::PIPELINE, 0x70_5000u64);
            poke(context + ctx_field::COMPUTE_SIGNATURE, 0x70_6000u64);
        };
        run(compute_state, &Globals::default(), &arguments, || {
            binds(opened(context))
        });
        assert_eq!(counts(compute_state), tally(1, 0, 0, 1));
        let list = peek(context + ContextClass::Gfx.command_list()) as usize;
        run(compute_state, &Globals::default(), &arguments, || {
            binds(list)
        });
        assert_eq!(counts(compute_state), tally(2, 0, 1, 1));
        assert_eq!(
            first_mismatch(compute_state),
            Some(vec![drift(0, "command_count", 0, 0, 2)])
        );
        poke(context + ctx_field::PIPELINE, 0u64);
        poke(context + ctx_field::COMPUTE_SIGNATURE, 0u64);
        run(compute_state, &Globals::default(), &arguments, || {
            binds(list)
        });
        assert_eq!(counts(compute_state), tally(3, 1, 1, 1));

        let root_arguments = site(0x3_2130);
        let context = self::ctx(ContextClass::Gfx, 0);
        let layout = block(0x200);
        poke(context + ctx_field::GFX_PIPELINE_LAYOUT, layout as u64);
        poke(
            layout + layout_field::GFX_TABLE_INDICES,
            [1u8, 0xff, 0xff, 0xff],
        );
        let cached_table = context + ctx_field::GFX_CACHED_TABLES;
        poke(cached_table, 0xab_c000u64);
        let arguments = [context as u64, 0];
        assert_eq!(
            forecast(
                &Globals::default(),
                &memory,
                root_arguments,
                [context as u64, 0, 0, 0, 0]
            ),
            Forecast::default()
        );
        let rebinds = |list: usize| {
            poke(cached_table, 0xcd_e000u64);
            call(list, list_slot::GRAPHICS_ROOT_TABLE, &[1, 0xcd_e000]);
        };
        run(root_arguments, &Globals::default(), &arguments, || {
            rebinds(opened(context))
        });
        assert_eq!(counts(root_arguments), tally(1, 0, 0, 1));
        let list = peek(context + ContextClass::Gfx.command_list()) as usize;
        run(root_arguments, &Globals::default(), &arguments, || {
            rebinds(list)
        });
        assert_eq!(counts(root_arguments), tally(2, 0, 1, 1));
        assert_eq!(
            first_mismatch(root_arguments),
            Some(vec![drift(0, "command_count", 0, 0, 1)])
        );
    }

    #[test]
    fn a_close_that_opens_a_list_only_for_queued_barriers_is_still_judged() {
        let close = site(sga_step3::title_rva::CLOSE_COMPUTE_LIST);
        let flush = site(sga_step3::title_rva::FLUSH_COMPUTE_BARRIERS);
        let table = table();
        unsafe { tap(table) };
        let buffer = block(0x1_b200);
        let open_list = buffer + sga_step3::buffer_field::COMMAND_LIST;
        let queued = buffer + sga_step3::buffer_field::BARRIER_GROUP_COUNT;
        let groups = buffer + sga_step3::buffer_field::BARRIER_GROUPS;
        poke(
            groups,
            BarrierGroup {
                kind: 1,
                count: 3,
                barriers: 0xb000,
            },
        );
        let closes = |closed: bool| {
            poke(queued, 1u32);
            run(close, &Globals::default(), &[buffer as u64], || {
                let list = list_with_room(table, 0);
                run(flush, &Globals::default(), &[buffer as u64], || {
                    poke(open_list, list as u64);
                    call(
                        list,
                        sga_step3::list_slot::BARRIER_GROUPS,
                        &[1, groups as u64],
                    );
                    poke(queued, 0u32);
                });
                if closed {
                    call(list, sga_step3::list_slot::CLOSE, &[]);
                }
                poke(open_list, 0u64);
            })
        };
        assert_eq!(closes(true), TITLE_RESULT);
        assert_eq!(counts(close), tally(1, 1, 0, 0));
        assert_eq!(counts(flush), tally(1, 1, 0, 0));
        closes(false);
        assert_eq!(counts(close), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(close),
            Some(vec![drift(0, "command_count", 0, 1, 0)])
        );
        assert_eq!(counts(flush), tally(2, 2, 0, 0));
        assert_eq!(first_mismatch(flush), None);
    }

    #[test]
    fn a_reset_with_a_drifted_argument_is_counted_and_named() {
        let site = site(sga_step3::title_rva::RESET_LIST);
        let list = list();
        let arguments = [list as u64, 0xa110_c000];
        run(site, &Globals::default(), &arguments, || {
            call(list, sga_step3::list_slot::RESET_X, &[0xa110_c000, 0, 0]);
        });
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        run(site, &Globals::default(), &arguments, || {
            call(list, sga_step3::list_slot::RESET_X, &[0xa110_c000, 1, 0]);
        });
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(0, "pipeline", 0, 0, 1)])
        );
    }

    #[test]
    fn a_whole_resource_copy_with_a_drifted_source_is_counted_and_named() {
        let site = site(sga_step3::title_rva::COPY_WHOLE_RESOURCE);
        let list = list();
        let context = ctx(ContextClass::Gfx, list);
        let storage = block(0x40);
        poke(storage + copied_object::RESOURCE, 0xc0_1000u64);
        let object = block(0x20);
        poke(object + copied_object::STORAGE, storage as u64);
        let arguments = [context as u64, object as u64];
        let flag_bits = COPY_WHOLE_RESOURCE_FLAGS as u64;
        run(site, &Globals::default(), &arguments, || {
            call(
                list,
                sga_step3::list_slot::COPY_RESOURCE_X,
                &[0xc0_1000, 0xc0_1000, flag_bits],
            );
        });
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        run(site, &Globals::default(), &arguments, || {
            call(
                list,
                sga_step3::list_slot::COPY_RESOURCE_X,
                &[0xc0_1000, 0xc0_2000, flag_bits],
            );
        });
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(0, "src", 0, 0xc0_1000, 0xc0_2000)])
        );
    }

    #[test]
    fn every_step_4_entry_is_a_site_with_its_own_runner_and_tapped_slots() {
        use std::collections::BTreeSet;

        assert_eq!(STEP4_SITES.len(), sga_step4::NATIVE_TARGETS.len());
        assert_eq!(
            (STEP4_SITES.start, STEP4_SITES.end, SITE_COUNT),
            (28, 45, 66)
        );
        for (step4, target) in sga_step4::NATIVE_TARGETS.iter().enumerate() {
            let site = STEP4_SITES.start + step4;
            let probe = Probe::of(site);
            assert_eq!(site_of(target.baked.rva), Some(site));
            assert_eq!(probe, Probe::Step4(step4));
            assert_eq!(probe.step4(), Some(target));
            assert_eq!(probe.slots(), target.kind.slots());
            assert_eq!(baked(site), &target.baked);
            assert!(
                !probe.has_packets() && !probe.gated() && !probe.forecast_goes_stale_on_list_open()
            );
        }
        assert!((0..STEP4_SITES.start).all(|site| Probe::of(site).step4().is_none()));
        let distinct = |entries: &[usize]| entries.iter().collect::<BTreeSet<_>>().len();
        assert_eq!(distinct(&runners()), SITE_COUNT);
        assert_eq!(distinct(&spies()), TAPPED.len());
        assert_eq!(distinct(&TAPPED), TAPPED.len());
    }

    #[test]
    fn state_drift_makes_any_verdict_a_mismatch_and_no_drift_leaves_it_alone() {
        let current_state = vec![drift(0, "cursor", 0, 0, 4)];
        let heard = vec![drift(0, "heap", 1, 2, 3)];
        for verdict in [
            Verdict::Matched,
            Verdict::Unverified,
            Verdict::Mismatched(heard.clone()),
        ] {
            assert_eq!(verdict.clone().with_state(Vec::new()), verdict);
        }
        assert_eq!(
            Verdict::Matched.with_state(current_state.clone()),
            Verdict::Mismatched(current_state.clone())
        );
        assert_eq!(
            Verdict::Unverified.with_state(current_state.clone()),
            Verdict::Mismatched(current_state.clone())
        );
        assert_eq!(
            Verdict::Mismatched(heard.clone()).with_state(current_state.clone()),
            Verdict::Mismatched([heard, current_state].concat())
        );
    }

    #[test]
    fn a_heap_rebind_is_judged_on_the_heaps_it_binds_and_the_shadows_it_clears() {
        let site = site(sga_step4::title_rva::GFX_SET_HEAPS);
        let list = list();
        let context = ctx(ContextClass::Gfx, list);
        let buffer = context + ContextClass::Gfx.command_buffer();
        let globals = bound_heaps(0x4ea9_0001, 0x4ea9_0002);
        let shadow = buffer + sga_step4::buffer_field::TABLE_SHADOW + 8;
        let binds = |heaps: Option<[u64; 2]>, left: u64| {
            poke(shadow, 0xdddd_u64);
            run(site, &globals, &[buffer as u64], || {
                if let Some(heaps) = &heaps {
                    call(
                        list,
                        sga_step4::list_slot::SET_DESCRIPTOR_HEAPS,
                        &[2, heaps.as_ptr() as u64],
                    );
                }
                poke(shadow, left);
            })
        };
        assert_eq!(binds(Some([0x4ea9_0001, 0x4ea9_0002]), 0), TITLE_RESULT);
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        binds(Some([0x4ea9_0001, 0x4ea9_0009]), 7);
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        let unbound = drift(0, "heap", 1, 0x4ea9_0002, 0x4ea9_0009);
        assert_eq!(
            first_mismatch(site),
            Some(vec![unbound, drift(0, "table_shadow", 1, 0, 7)])
        );
        binds(Some([0x4ea9_0001, 0x4ea9_0002]), 7);
        assert_eq!(counts(site), tally(3, 1, 2, 0));
        binds(None, 0);
        assert_eq!(counts(site), tally(4, 1, 3, 0));
        poke(
            context + sga_step4::ctx_field::HEAP_STATE,
            sga_step4::HEAP_STATE_KEEPS_HEAPS,
        );
        binds(None, 0);
        assert_eq!(counts(site), tally(5, 2, 3, 0));
        binds(Some([0x4ea9_0001, 0x4ea9_0002]), 0);
        assert_eq!(counts(site), tally(6, 2, 4, 0));
    }

    #[test]
    fn a_packed_state_is_judged_on_the_word_it_sends_and_the_value_it_caches() {
        let site = site(sga_step4::title_rva::SET_PACKED_STATE);
        let list = list();
        let context = ctx(ContextClass::Gfx, list);
        let cached = context + sga_step4::ctx_field::PACKED_STATE;
        let sets = |value: u32, dispatched: Option<u32>, retained: u32| {
            run(
                site,
                &Globals::default(),
                &[context as u64, value as u64],
                || {
                    if let Some(dispatched) = dispatched {
                        let data_words = [1u32, dispatched];
                        call(
                            list,
                            sga_step4::list_slot::PACKED_STATE,
                            &[data_words.as_ptr() as u64],
                        );
                    }
                    poke(cached, retained);
                },
            )
        };
        assert_eq!(
            sets(0xaabb_ccdd, Some(0xaacc_bbdd), 0xaabb_ccdd),
            TITLE_RESULT
        );
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        sets(0xaabb_ccdd, None, 0xaabb_ccdd);
        assert_eq!(counts(site), tally(2, 2, 0, 0));
        sets(0x1122_3344, Some(0x1122_3344), 0x1122_3344);
        assert_eq!(counts(site), tally(3, 2, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(0, "value", 0, 0x1133_2244, 0x1122_3344)])
        );
        sets(5, Some(5), 6);
        assert_eq!(counts(site), tally(4, 2, 2, 0));
        sets(6, None, 6);
        assert_eq!(counts(site), tally(5, 3, 2, 0));
        sets(7, None, 7);
        assert_eq!(counts(site), tally(6, 3, 3, 0));
    }

    #[test]
    fn a_pipeline_sync_is_judged_on_all_four_arguments() {
        let site = site(sga_step4::title_rva::PIPELINE_SYNC);
        let list = list();
        let context = ctx(ContextClass::Gfx, list);
        let syncs = |bit_mask: u64| {
            run(site, &Globals::default(), &[context as u64], || {
                call(
                    list,
                    sga_step4::list_slot::PIPELINE_SYNC,
                    &[0xc280, 0x2_0000, 0, bit_mask],
                );
            })
        };
        assert_eq!(syncs(0xffff_ffff_ff00), TITLE_RESULT);
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        syncs(0xffff_ffff_ff01);
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(
                0,
                "mask",
                0,
                0xffff_ffff_ff00,
                0xffff_ffff_ff01
            )])
        );
        run(site, &Globals::default(), &[context as u64], || {});
        assert_eq!(counts(site), tally(3, 1, 2, 0));
    }

    #[test]
    fn an_entry_that_calls_no_list_method_is_judged_on_the_state_it_leaves_and_keeps_its_own_result()
     {
        let site = site(sga_step4::title_rva::LIST_RING_TAKE);
        let ring = block(0x40);
        let slots = block(0x20) as u64;
        let cursor = ring + sga_step4::list_ring::CURSOR;
        poke(ring + sga_step4::list_ring::SLOTS, slots);
        poke(ring + sga_step4::list_ring::CAPACITY, 4u32);
        let takes = |origin: u32, destination: u32, slot: u64| {
            poke(cursor, origin);
            run_returning(site, &Globals::default(), &[ring as u64, 0, 0], || {
                poke(cursor, destination);
                slot
            })
        };
        assert_eq!(takes(1, 2, slots + 8), slots + 8);
        assert_eq!(takes(3, 0, slots + 24), slots + 24);
        assert_eq!(counts(site), tally(2, 2, 0, 0));
        assert_eq!(takes(3, 4, slots + 24), slots + 24);
        assert_eq!(counts(site), tally(3, 2, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(0, "cursor", 0, 0, 4)])
        );
    }

    #[test]
    fn opening_a_list_and_the_heap_rebind_inside_it_are_each_judged_on_their_own() {
        let open = site(sga_step4::title_rva::ENSURE_COMPUTE_LIST);
        let rebind = site(sga_step4::title_rva::COMPUTE_SET_HEAPS);
        let table = table();
        unsafe { tap(table) };
        let globals = bound_heaps(0x4ea9_0001, 0x4ea9_0002);
        let context = ctx(ContextClass::Compute, 0);
        let buffer = context + ContextClass::Compute.command_buffer();
        let allocator = block(0x30) as u64;
        let opens = |sampler: u64, keeps_allocator: bool| {
            poke(buffer + sga_step4::buffer_field::COMMAND_LIST, 0u64);
            poke(buffer + sga_step4::buffer_field::ALLOCATOR, allocator);
            run(open, &globals, &[buffer as u64], || {
                let list = list_with_room(table, 0);
                let slot = block(8);
                poke(slot, list as u64);
                poke(buffer + sga_step4::buffer_field::LIST_SLOT, slot as u64);
                poke(buffer + sga_step4::buffer_field::COMMAND_LIST, list as u64);
                if !keeps_allocator {
                    poke(buffer + sga_step4::buffer_field::ALLOCATOR, 0u64);
                }
                run(rebind, &globals, &[buffer as u64], || {
                    let heaps = [0x4ea9_0001, sampler];
                    call(
                        list,
                        sga_step4::list_slot::SET_DESCRIPTOR_HEAPS,
                        &[2, heaps.as_ptr() as u64],
                    );
                });
            })
        };
        assert_eq!(opens(0x4ea9_0002, true), TITLE_RESULT);
        assert_eq!(counts(open), tally(1, 1, 0, 0));
        assert_eq!(counts(rebind), tally(1, 1, 0, 0));
        opens(0x4ea9_0003, true);
        assert_eq!(counts(open), tally(2, 2, 0, 0));
        assert_eq!(counts(rebind), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(rebind),
            Some(vec![drift(0, "heap", 1, 0x4ea9_0002, 0x4ea9_0003)])
        );
        opens(0x4ea9_0002, false);
        assert_eq!(counts(open), tally(3, 2, 1, 0));
        assert_eq!(
            first_mismatch(open),
            Some(vec![drift(0, "allocator_kept", 0, 1, 0)])
        );
        assert_eq!(counts(rebind), tally(3, 2, 1, 0));
    }

    #[test]
    fn an_indirect_item_call_without_an_item_forecasts_nothing_and_reads_no_item() {
        let memory = LowPageTraps(unsafe { ProcessMemory::new() });
        let signature = block(8);
        poke(signature, 0x51_6000u64);
        let globals = Globals {
            signature_draw: signature,
            signature_draw_indexed: signature,
            signature_dispatch_compute_list: signature,
            signature_dispatch_gfx_list: signature,
            signature_mesh: signature,
            ..Globals::default()
        };
        let items = [0x9_4360, 0x248_ca90, 0x248_d000, 0x248_d350, 0x4e3_3e10].map(site);
        let item_sites: Vec<usize> = list_sites()
            .filter(|site| matches!(Probe::of(*site), Probe::IndirectItem { .. }))
            .collect();
        assert_eq!(item_sites, items);
        let item = block(0x40);
        poke(item + 0x10, 0x40u16);
        poke(item + 0x14, 0x100u32);
        poke(item + 0x20, 0x9_0000_2000u64);
        for site in items {
            let probe = Probe::of(site);
            let context = ctx(probe.class(), 0) as u64;
            let nothing = Forecast {
                gated: probe.gated(),
                ..Forecast::default()
            };
            assert_eq!(
                forecast(&globals, &memory, site, [context, 0, 0x20, 0, 0]),
                nothing
            );
            assert_eq!(
                forecast(&globals, &memory, site, [context, item as u64, 0x20, 0, 0])
                    .cmds
                    .len(),
                1
            );
        }
    }

    #[test]
    fn the_summary_lists_exactly_the_sites_that_ran_with_their_counters() {
        let site = site(sga_step4::title_rva::FENCE_CREATE);
        let listed = || {
            summary()
                .into_iter()
                .find(|(record, _)| record.rva == sga_step4::title_rva::FENCE_CREATE)
        };
        assert_eq!(listed(), None);
        assert_eq!(
            run_returning(site, &Globals::default(), &[], || 0xfe9c_e000),
            0xfe9c_e000
        );
        run_returning(site, &Globals::default(), &[0x1, 0x3], || 0);
        assert_eq!(listed(), Some((baked(site), tally(2, 2, 0, 0))));
        assert!(summary().iter().all(|(_, visited)| visited.calls != 0));
    }

    #[test]
    fn the_exit_summary_lists_the_sites_that_ran_once_and_nothing_after() {
        let site = site(sga_step4::title_rva::COMPUTE_TABLE_ALLOC);
        let output = block(8);
        poke(output, 0x7ab1_e000u64);
        run_returning(site, &Globals::default(), &[0, output as u64, 4], || {
            0x7ab1_e000
        });
        let first = exit_summary();
        assert!(first.contains(&(baked(site), tally(1, 1, 0, 0))));
        assert!(first.iter().all(|(_, visited)| visited.calls != 0));
        assert!(exit_summary().is_empty());
        assert!(summary().contains(&(baked(site), tally(1, 1, 0, 0))));
    }

    #[test]
    fn a_tapped_table_still_reaches_the_methods_it_held() {
        unsafe extern "win64" fn echo(
            _this: *mut usize,
            number: u64,
            this_number: u64,
            inner_number: u64,
            d: u64,
            e: u64,
            f: u64,
        ) -> u64 {
            number + 2 * this_number + 3 * inner_number + 4 * d + 5 * e + 6 * f
        }
        let table = table();
        for slot in TAPPED {
            poke(table + slot, echo as *const () as usize);
        }
        let list = list_with_room(table, 0);
        assert_eq!(unsafe { tap(table) }, unsafe { tap(table) });
        for slot in TAPPED {
            assert_ne!(peek(table + slot), echo as *const () as u64, "{slot:#x}");
            assert_eq!(call(list, slot, &[1, 2, 3, 4, 5, 6]), 91, "{slot:#x}");
        }
        assert_eq!(peek(table + 0x50), sink as *const () as u64);
    }
    const DEVICE_RESOURCE: u64 = 0x4e50_0000;
    const DEVICE_DESC: u64 = 0xde5c_0000;
    const DEVICE_HANDLE: u64 = 0x4a4d_1e00;
    const SAMPLER_DISTANCE: u64 = 0x40_0000;
    const RAW_FORMAT: usize = 0x27;
    const BUFFER_SHAPE: u64 = 0x1_0001_0000_0001;

    struct Device {
        device: usize,
        globals: Globals,
    }

    fn device(writes_views_itself: bool) -> Device {
        let device = block(0x40);
        let cells = block(0x100);
        poke(device, table() as u64);
        poke(
            device + sga_step4b::device_field::WRITES_VIEWS_ITSELF,
            writes_views_itself as u8,
        );
        poke(cells, device as u64);
        poke(cells + 8, SAMPLER_DISTANCE);
        poke(cells + 0x80, device as u64);
        let step4b = sga_step4b::Addresses {
            device: cells,
            sampler_distance: cells + 8,
            ring_gpu_base: cells + 0x10,
            ring_address_base: cells + 0x18,
            ring_base: cells + 0x20,
            default_views: cells + 0x28,
            placing_device: cells + 0x80,
            remap_base: cells + 0x88,
            remap_len: cells + 0x90,
            remap_to: cells + 0x98,
            buffer_samples: cells + 0xa0,
            pool_count: cells + 0xa8,
            resource_iid: cells + 0xb0,
            format_bits: block(0x200),
            format_layouts: block(0x200),
        };
        poke(step4b.format_bits + 4 * (RAW_FORMAT - 1), 32u32);
        poke(step4b.format_layouts + 4 * (RAW_FORMAT - 1), 22u32);
        Device {
            device,
            globals: Globals {
                step4b,
                ..Globals::default()
            },
        }
    }

    fn no_device() -> Globals {
        let cells = block(0x40);
        let step4b = sga_step4b::Addresses {
            device: cells,
            sampler_distance: cells + 8,
            ..Default::default()
        };
        Globals {
            step4b,
            ..Globals::default()
        }
    }

    fn run_device_returning(
        site: usize,
        globals: &Globals,
        arguments: &[u64],
        title: impl FnOnce() -> u64,
    ) -> u64 {
        let mut padded = [0u64; 6];
        padded[..arguments.len()].copy_from_slice(arguments);
        unsafe { checked_device(site, globals, padded, title) }
    }

    fn run_device(site: usize, globals: &Globals, arguments: &[u64], title: impl FnOnce()) -> u64 {
        run_device_returning(site, globals, arguments, || {
            title();
            TITLE_RESULT
        })
    }

    fn entries(table: usize) -> Vec<u64> {
        (0..160).map(|index| peek(table + 8 * index)).collect()
    }

    #[test]
    fn only_a_device_check_with_a_device_taps_its_table_and_then_exactly_the_tapped_entries() {
        let site = site(sga_step4b::title_rva::DSV_CREATE);
        let Device { device, globals } = device(true);
        let table = peek(device) as usize;
        let untouched = entries(table);
        let resource_view = block(0x40);
        let texture = block(0x60);
        poke(
            resource_view + sga_step4b::target_view::TEXTURE,
            texture as u64,
        );
        let arguments = [resource_view as u64, block(0x20) as u64];
        run_device(site, &no_device(), &arguments, || {});
        assert_eq!(entries(table), untouched);
        assert_eq!(counts(site), tally(1, 0, 0, 1));
        run_device(site, &globals, &arguments, || {});
        let tapped = entries(table);
        let modified: Vec<usize> = (0..160)
            .filter(|index| tapped[*index] != untouched[*index])
            .map(|index| 8 * index)
            .collect();
        assert_eq!(modified, sga_device_tap::TAPPED);
        assert_eq!(counts(site), tally(2, 0, 1, 1));
    }

    #[test]
    fn a_matching_device_call_counts_matched_and_a_single_drifted_argument_is_named() {
        let site = site(sga_step4b::title_rva::SRV_CREATE);
        let Device { device, globals } = device(true);
        let views = |raw_handle: Option<u64>| {
            run_device(
                site,
                &globals,
                &[DEVICE_RESOURCE, DEVICE_DESC, DEVICE_HANDLE],
                || {
                    if let Some(raw_handle) = raw_handle {
                        call(
                            device,
                            sga_device_tap::device_slot::SHADER_RESOURCE_VIEW,
                            &[DEVICE_RESOURCE, DEVICE_DESC, raw_handle],
                        );
                    }
                },
            )
        };
        assert_eq!(views(Some(DEVICE_HANDLE)), TITLE_RESULT);
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        assert_eq!(views(Some(DEVICE_HANDLE + 0x20)), TITLE_RESULT);
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(
                0,
                "handle",
                0,
                DEVICE_HANDLE,
                DEVICE_HANDLE + 0x20
            )])
        );
        views(None);
        assert_eq!(counts(site), tally(3, 1, 2, 0));
        call(
            device,
            sga_device_tap::device_slot::SHADER_RESOURCE_VIEW,
            &[1, 2, 3],
        );
        assert_eq!(counts(site), tally(3, 1, 2, 0));
    }

    #[test]
    fn a_view_made_with_no_device_to_hear_is_unverified_whatever_the_title_did() {
        let site = site(sga_step4b::title_rva::UAV_CREATE);
        let globals = no_device();
        assert_eq!(
            run_device(
                site,
                &globals,
                &[DEVICE_RESOURCE, DEVICE_DESC, DEVICE_HANDLE],
                || {}
            ),
            TITLE_RESULT
        );
        assert_eq!(counts(site), tally(1, 0, 0, 1));
        assert_eq!(first_mismatch(site), None);
    }

    #[test]
    fn a_sampler_and_the_publish_inside_it_are_each_judged_on_their_own_device_call() {
        let sampler = site(sga_step4b::title_rva::SAMPLER_CREATE);
        let publish = site(sga_step4b::title_rva::PUBLISH_RECORD);
        let Device { device, globals } = device(true);
        let copies = |destination: u64| {
            call(
                device,
                sga_device_tap::device_slot::COPY_DESCRIPTORS,
                &[1, destination, DEVICE_HANDLE, 1],
            );
        };
        let makes = |destination: u64| {
            run_device(sampler, &globals, &[DEVICE_DESC, DEVICE_HANDLE], || {
                call(
                    device,
                    sga_device_tap::device_slot::SAMPLER,
                    &[DEVICE_DESC, DEVICE_HANDLE],
                );
                run_device(publish, &globals, &[DEVICE_HANDLE, 1], || {
                    copies(destination)
                });
            })
        };
        assert_eq!(makes(DEVICE_HANDLE + SAMPLER_DISTANCE), TITLE_RESULT);
        assert_eq!(
            (counts(sampler), counts(publish)),
            (tally(1, 1, 0, 0), tally(1, 1, 0, 0))
        );
        makes(DEVICE_HANDLE + 8);
        assert_eq!(
            (counts(sampler), counts(publish)),
            (tally(2, 2, 0, 0), tally(2, 1, 1, 0))
        );
        assert_eq!(
            first_mismatch(publish),
            Some(vec![drift(
                0,
                "to",
                0,
                DEVICE_HANDLE + SAMPLER_DISTANCE,
                DEVICE_HANDLE + 8
            )])
        );
        assert_eq!(first_mismatch(sampler), None);

        run_device(publish, &globals, &[DEVICE_HANDLE, 0], || {});
        assert_eq!(counts(publish), tally(3, 2, 1, 0));
        run_device(publish, &no_device(), &[DEVICE_HANDLE, 0], || {});
        assert_eq!(counts(publish), tally(4, 2, 1, 1));
        run_device(publish, &globals, &[DEVICE_HANDLE, 0], || {
            copies(DEVICE_HANDLE + SAMPLER_DISTANCE)
        });
        assert_eq!(counts(publish), tally(5, 2, 2, 1));
    }

    #[test]
    fn a_target_view_is_judged_on_the_description_it_builds_and_the_handle_it_keeps() {
        let site = site(sga_step4b::title_rva::RTV_CREATE);
        let Device { device, globals } = device(true);
        let resource_view = block(0x40);
        let texture = block(0x60);
        let parameters = block(0x20);
        poke(
            resource_view + sga_step4b::target_view::TEXTURE,
            texture as u64,
        );
        poke(
            texture + sga_step4b::texture_field::RESOURCE,
            DEVICE_RESOURCE,
        );
        poke(texture + sga_step4b::texture_field::KIND, 1u8);
        poke(texture + sga_step4b::texture_field::ARRAY_SIZE, 1u16);
        poke(texture + sga_step4b::texture_field::FORMAT, 0x1cu8);
        poke(parameters, 2u32);
        let makes = |descriptor: [u64; 3], retained: u64| {
            poke(resource_view + sga_step4b::target_view::HANDLE, 0u64);
            run_device(
                site,
                &globals,
                &[resource_view as u64, parameters as u64],
                || {
                    poke(resource_view + sga_step4b::target_view::HANDLE, retained);
                    call(
                        device,
                        sga_device_tap::device_slot::RENDER_TARGET_VIEW,
                        &[DEVICE_RESOURCE, descriptor.as_ptr() as u64, DEVICE_HANDLE],
                    );
                },
            )
        };
        assert_eq!(makes([0x4_0000_001c, 2, 0], DEVICE_HANDLE), TITLE_RESULT);
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        makes([0x4_0000_001c, 3, 0], DEVICE_HANDLE);
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(first_mismatch(site), Some(vec![drift(0, "desc", 1, 2, 3)]));
        makes([0x4_0000_001c, 2, 0], DEVICE_HANDLE + 0x20);
        assert_eq!(counts(site), tally(3, 1, 2, 0));
    }

    struct Slot {
        buffer: u64,
        context: usize,
        record: usize,
        views: usize,
    }

    fn slot(class: ContextClass, index: usize) -> Slot {
        let context = block(0x1_3000);
        let record =
            context + sga_step4b::ctx_field::CBV_RECORDS + index * sga_step4::cbv_record::SIZE;
        let views = block(0x10);
        poke(record + sga_step4::cbv_record::HEADER, 0xdead_5fffu32);
        poke(record + sga_step4::cbv_record::HANDLE, views as u64);
        Slot {
            buffer: (context + class.command_buffer()) as u64,
            context,
            record,
            views,
        }
    }

    impl Slot {
        fn rewrite(&self, total: u32, displacement: u32) {
            poke(self.record + sga_step4b::cbv_slot::COUNT, total);
            poke(self.record + sga_step4::cbv_record::HEADER, 0x5010u16);
            poke(self.record + sga_step4b::cbv_slot::OFFSET, displacement);
            poke(self.record + sga_step4::cbv_record::RESOURCE, 0u64);
        }

        fn mark(&self, index: usize, is_dirty: u64) {
            poke(self.context + sga_step4b::ctx_field::DIRTY, is_dirty);
            poke(
                self.context + sga_step4b::ctx_field::CBV_TABLE + 8 * index,
                self.record as u64,
            );
        }

        fn reset(&self) {
            poke(self.record + sga_step4::cbv_record::HEADER, 0xdead_5fffu32);
            poke(self.context + sga_step4b::ctx_field::DIRTY, 1u64);
        }
    }

    #[test]
    fn a_ring_address_slot_is_judged_on_the_state_it_leaves_and_the_slot_inside_it_on_its_own() {
        const RING_ADDRESS_BASE: u64 = 0x7_0000_0000;
        let outer = site(sga_step4b::title_rva::GFX_CBV_SLOT_AT_RING_ADDRESS);
        let nested = site(sga_step4b::title_rva::GFX_CBV_SLOT_AT);
        let Device { globals, .. } = device(false);
        poke(globals.step4b.ring_address_base, RING_ADDRESS_BASE);
        let slot = slot(ContextClass::Gfx, 5);
        let sets = |is_dirty: u64| {
            slot.reset();
            run_device(
                outer,
                &globals,
                &[slot.buffer, 0x16, RING_ADDRESS_BASE + 0x120, 0x235],
                || {
                    run_device(
                        nested,
                        &globals,
                        &[slot.buffer, 0x16, RING_ADDRESS_BASE, 0x120, 0x235],
                        || {
                            slot.rewrite(0x23, 0x120);
                            poke(
                                slot.views,
                                [
                                    RING_ADDRESS_BASE + 0x120 + 0x10_0000_0000_0000,
                                    0x2_403c_0000_0024,
                                ],
                            );
                            slot.mark(5, is_dirty);
                        },
                    );
                },
            )
        };
        assert_eq!(sets(0x4001), TITLE_RESULT);
        assert_eq!(
            (counts(outer), counts(nested)),
            (tally(1, 1, 0, 0), tally(1, 1, 0, 0))
        );
        sets(0x2001);
        assert_eq!(
            (counts(outer), counts(nested)),
            (tally(2, 1, 1, 0), tally(2, 1, 1, 0))
        );
        assert_eq!(
            first_mismatch(outer),
            Some(vec![drift(0, "dirty", 0, 0x4001, 0x2001)])
        );
        assert_eq!(first_mismatch(nested), first_mismatch(outer));
    }

    #[test]
    fn a_slot_viewed_by_the_device_is_judged_on_the_view_it_asks_for() {
        const BASE: u64 = 0x9_0000_0000;
        let site = site(sga_step4b::title_rva::COMPUTE_CBV_SLOT_AT);
        let Device { device, globals } = device(true);
        let slot = slot(ContextClass::Compute, 3);
        let sets = |size: u32| {
            slot.reset();
            run_device(
                site,
                &globals,
                &[slot.buffer, 0xd, BASE, 0x40, 0x101],
                || {
                    slot.rewrite(0x10, 0x40);
                    slot.mark(3, 0x2001);
                    let descriptor = [BASE + 0x40, size as u64];
                    call(
                        device,
                        sga_device_tap::device_slot::CONSTANT_BUFFER_VIEW,
                        &[descriptor.as_ptr() as u64, slot.views as u64],
                    );
                },
            )
        };
        assert_eq!(sets(0x110), TITLE_RESULT);
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        sets(0x100);
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(0, "size", 0, 0x110, 0x100)])
        );
    }

    #[test]
    fn a_slot_filled_from_data_is_judged_from_the_ring_bytes_the_title_kept_and_the_record_it_returns()
     {
        const RING_BASE: u64 = 0x5_0000_0000;
        const RING_GPU_BASE: u64 = 0x9_0000_0000;
        let site = site(sga_step4b::title_rva::GFX_CBV_SLOT_FROM_DATA);
        let Device { device, globals } = device(true);
        poke(globals.step4b.ring_base, RING_BASE);
        poke(globals.step4b.ring_gpu_base, RING_GPU_BASE);
        let slot = slot(ContextClass::Gfx, 7);
        let fills = |result: u64| {
            slot.reset();
            run_device_returning(site, &globals, &[slot.buffer, 7, 0xda7a, 0x31], || {
                poke(
                    slot.context + sga_step4b::ctx_field::KEPT_CBV + 8 * 7,
                    RING_BASE + 0x480,
                );
                slot.rewrite(3, 0x480);
                let descriptor = [RING_GPU_BASE + 0x480, 0x40];
                call(
                    device,
                    sga_device_tap::device_slot::CONSTANT_BUFFER_VIEW,
                    &[descriptor.as_ptr() as u64, slot.views as u64],
                );
                result
            })
        };
        assert_eq!(fills(slot.record as u64), slot.record as u64);
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        assert_eq!(fills(0), 0);
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(0, "result", 0, slot.record as u64, 0)])
        );
    }

    #[test]
    fn a_default_view_is_judged_on_its_copy_and_a_texture_placed_from_its_info_is_unverified() {
        let site = site(sga_step4b::title_rva::TEXTURE_DEFAULT_VIEW);
        let Device { device, globals } = device(true);
        let texture = block(0x60);
        let record = block(0x20);
        let default_view = block(0x20) as u64;
        poke(texture + sga_step4b::texture_field::KIND, 2u8);
        poke(
            texture + sga_step4b::texture_field::VIEW_RECORD,
            record as u64,
        );
        poke(record + sga_step4b::view_record::HANDLE, DEVICE_HANDLE);
        poke(globals.step4b.default_views + 8 * 2, default_view);
        let views = |origin: u64| {
            run_device(site, &globals, &[texture as u64, 3, 4], || {
                call(
                    device,
                    sga_device_tap::device_slot::COPY_DESCRIPTORS,
                    &[1, DEVICE_HANDLE, origin, 0],
                );
            })
        };
        assert_eq!(views(default_view), TITLE_RESULT);
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        views(default_view + 0x20);
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(0, "from", 0, default_view, default_view + 0x20)])
        );
        poke(texture + sga_step4b::texture_field::PLACED_SIZE, 0x40u32);
        views(default_view + 0x20);
        assert_eq!(counts(site), tally(3, 1, 1, 1));
    }

    #[test]
    fn a_placed_view_is_judged_on_the_descriptions_and_the_handle_it_passes_on() {
        let site = site(sga_step4b::title_rva::PLACED_SRV_CREATE);
        let Device { device, globals } = device(true);
        let places = |raw_handle: u64| {
            run_device(
                site,
                &globals,
                &[DEVICE_RESOURCE, DEVICE_DESC, DEVICE_HANDLE],
                || {
                    call(
                        device,
                        sga_device_tap::device_slot::PLACED_SHADER_RESOURCE_VIEW,
                        &[DEVICE_RESOURCE, DEVICE_DESC, raw_handle],
                    );
                },
            )
        };
        assert_eq!(places(DEVICE_HANDLE), TITLE_RESULT);
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        places(DEVICE_HANDLE + 0x20);
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(
                0,
                "handle",
                0,
                DEVICE_HANDLE,
                DEVICE_HANDLE + 0x20
            )])
        );
    }

    struct Views {
        buffer: u64,
        context: usize,
        record: usize,
    }

    fn views(class: ContextClass, records: usize, index: usize) -> Views {
        let context = block(CTX_BYTES);
        let buffer = context + class.command_buffer();
        let record = buffer + records + index * sga_step4b::view_slot::SIZE;
        poke(record + sga_step4b::view_slot::HANDLE, DEVICE_HANDLE);
        Views {
            buffer: buffer as u64,
            context,
            record,
        }
    }

    #[test]
    fn a_buffer_slot_is_judged_on_the_placed_view_it_describes_and_the_slot_state_it_leaves() {
        let srv = site(sga_step4b::title_rva::GFX_SRV_SLOT_BUFFER_AT);
        let uav = site(sga_step4b::title_rva::COMPUTE_UAV_SLOT_BUFFER_AT);
        let Device { device, globals } = device(true);
        let shader = views(ContextClass::Gfx, sga_step4b::view_slot::SRV_RECORDS, 5);
        let reads = |elements: u64, is_dirty: u64| {
            poke(shader.context + sga_step4b::ctx_field::DIRTY, 1u64);
            run_device(
                srv,
                &globals,
                &[shader.buffer, 0x16, 0x1234, 0x100, 0, 0x27],
                || {
                    poke(
                        shader.context + sga_step4b::ctx_field::SRV_TABLE + 8 * 5,
                        shader.record as u64,
                    );
                    poke(shader.context + sga_step4b::ctx_field::DIRTY, is_dirty);
                    let resource = [1u64, 0, 0x100, BUFFER_SHAPE, 0, 0, 0];
                    let resource_view = [0x1_0000_0027u64, 0x1688, 0, elements, 1, 0x1234, 22, 0];
                    let positioned = [
                        resource.as_ptr() as u64,
                        resource_view.as_ptr() as u64,
                        DEVICE_HANDLE,
                    ];
                    call(
                        device,
                        sga_device_tap::device_slot::PLACED_SHADER_RESOURCE_VIEW,
                        &positioned,
                    );
                },
            )
        };
        assert_eq!(reads(0x40, 5), TITLE_RESULT);
        assert_eq!(counts(srv), tally(1, 1, 0, 0));
        reads(0x41, 5);
        assert_eq!(counts(srv), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(srv),
            Some(vec![drift(0, "view", 3, 0x40, 0x41)])
        );
        reads(0x40, 3);
        assert_eq!(counts(srv), tally(3, 1, 2, 0));

        let unordered = views(ContextClass::Compute, sga_step4b::view_slot::UAV_RECORDS, 5);
        let writes = |address: u64, bound: u64| {
            poke(unordered.context + sga_step4b::ctx_field::DIRTY, 1u64);
            run_device(
                uav,
                &globals,
                &[unordered.buffer, 0x16, 0x1234, 0x100, 8, 0x27],
                || {
                    poke(
                        unordered.context + sga_step4b::ctx_field::UAV_TABLE + 8 * 5,
                        bound,
                    );
                    poke(unordered.context + sga_step4b::ctx_field::DIRTY, 0x41u64);
                    let resource = [1u64, 0, 0x100, BUFFER_SHAPE, 0, 0, 0x2_0004];
                    let resource_view = [0x1_0000_0027u64, 0, 0x8_0000_0020, 0, 0, address, 0, 0];
                    let positioned = [
                        resource.as_ptr() as u64,
                        resource_view.as_ptr() as u64,
                        DEVICE_HANDLE,
                    ];
                    call(
                        device,
                        sga_device_tap::device_slot::PLACED_UNORDERED_ACCESS_VIEW,
                        &positioned,
                    );
                },
            )
        };
        writes(0x1234, unordered.record as u64);
        assert_eq!(counts(uav), tally(1, 1, 0, 0));
        writes(0x1234, 0);
        assert_eq!(counts(uav), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(uav),
            Some(vec![drift(0, "slot", 0, unordered.record as u64, 0)])
        );
        writes(0x1238, unordered.record as u64);
        assert_eq!(counts(uav), tally(3, 1, 2, 0));
    }

    #[test]
    fn a_view_slot_filled_from_data_is_judged_from_the_ring_bytes_the_title_kept() {
        const KEPT: u64 = 0x5_0000_0480;
        let site = site(sga_step4b::title_rva::COMPUTE_SRV_SLOT_FROM_DATA);
        let Device { device, globals } = device(true);
        let slot = views(ContextClass::Compute, sga_step4b::view_slot::SRV_RECORDS, 7);
        let fills = |viewed: u64| {
            run_device_returning(site, &globals, &[slot.buffer, 7, 0xda7a, 0x102], || {
                poke(slot.context + sga_step4b::ctx_field::KEPT_SRV + 8 * 7, KEPT);
                let resource = [1u64, 0, 0x102, BUFFER_SHAPE, 0, 0, 0];
                let resource_view = [0x1_0000_0027u64, 0x1688, 0, 0x40, 1, viewed, 22, 0];
                let positioned = [
                    resource.as_ptr() as u64,
                    resource_view.as_ptr() as u64,
                    DEVICE_HANDLE,
                ];
                call(
                    device,
                    sga_device_tap::device_slot::PLACED_SHADER_RESOURCE_VIEW,
                    &positioned,
                );
                slot.record as u64
            })
        };
        assert_eq!(fills(KEPT), slot.record as u64);
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        fills(KEPT + 0x10);
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(0, "view", 5, KEPT, KEPT + 0x10)])
        );
    }

    #[test]
    fn a_created_buffer_is_judged_on_its_placement_and_what_it_keeps_and_a_failed_one_is_unverified()
     {
        let site = site(sga_step4b::title_rva::BUFFER_CREATE);
        let Device { device, globals } = device(true);
        let buffer = block(0x40);
        poke(buffer + sga_step4b::buffer_field::ELEMENTS, 7u32);
        poke(buffer + sga_step4b::buffer_field::STRIDE, 3u16);
        poke(buffer + sga_step4b::buffer_field::USAGE, 0x208u16);
        let output = (buffer + sga_step4b::buffer_field::RESOURCE) as u64;
        let interface_id = globals.step4b.resource_iid as u64;
        let makes = |current_state: u64, result: u64| {
            poke(buffer + sga_step4b::buffer_field::POOL, 0x08u8);
            run_device_returning(site, &globals, &[buffer as u64], || {
                poke(buffer + sga_step4b::buffer_field::POOL, 0x0cu8);
                poke(buffer + sga_step4b::buffer_field::ADDRESS, 0x1234u64);
                poke(buffer + sga_step4b::buffer_field::VIEW, 0x1234u64);
                let descriptor = [1u64, 0, 21, BUFFER_SHAPE, 0, 0, 0, 0];
                call(
                    device,
                    sga_device_tap::device_slot::PLACED_RESOURCE,
                    &[
                        0x1234,
                        descriptor.as_ptr() as u64,
                        current_state,
                        0,
                        interface_id,
                        output,
                    ],
                );
                result
            })
        };
        assert_eq!(makes(0xffff_ffff, 0xffff_ff01), 0xffff_ff01);
        assert_eq!(counts(site), tally(1, 1, 0, 0));
        makes(0xffff_fffe, 1);
        assert_eq!(counts(site), tally(2, 1, 1, 0));
        assert_eq!(
            first_mismatch(site),
            Some(vec![drift(0, "state", 0, 0xffff_ffff, 0xffff_fffe)])
        );
        makes(0xffff_fffe, 0xffff_ff00);
        assert_eq!(counts(site), tally(3, 1, 1, 1));
        poke(globals.step4b.placing_device, 0u64);
        makes(0xffff_ffff, 1);
        assert_eq!(counts(site), tally(4, 1, 1, 2));
        poke(globals.step4b.placing_device, block(8) as u64);
        makes(0xffff_ffff, 1);
        assert_eq!(counts(site), tally(5, 1, 1, 3));
    }
}
