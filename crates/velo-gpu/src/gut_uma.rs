//! Live unified-memory gutting (`VELO_GUT_UMA`: off by default, `1`/`on`, `strict`, or `filemap`): the title's GPU-only
//! Heap 0/2 resource memory is served by [`crate::reverse_va`] in video memory at `CPU_VA == GPU_VA` above 4 GiB, and the
//! pinned buffer is that range's only copy. CPU-visible memory stays with the title's heaps; only `filemap` also maps
//! CPU-read memory, and CPU-write-only memory is never mapped.

use crate::host;
use crate::shadow::Shadow;
use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::ffi::c_void;
use std::ptr;
use std::sync::Once;
use std::sync::RwLockReadGuard;
use std::sync::RwLockWriteGuard;
use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
    fence,
};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::thread;
use std::thread::Builder;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};

use crate::reverse_va::{self, Allocation, Backing, CpuAccessClass, Request, ReverseVa};
use crate::slot_census::{NOT_TITLE, title_offset};

/// The smallest allocation served; smaller ones stay with the title's heaps.
pub const MIN_ROUTED: u64 = 64 << 10;
const PERIOD: Duration = Duration::from_secs(15);
const TICK: Duration = Duration::from_millis(4);
const SEEN: usize = 1024;
const PROBES: usize = 32;
const RING: usize = 256;
const SPANS: usize = 8192;
const CLAIMED: u64 = 1;
const MIB: u64 = 1 << 20;

/// What `VELO_GUT_UMA` asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Off,
    On,
    Strict,
    Filemap,
}

impl Mode {
    fn code(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::On => 1,
            Self::Strict => 2,
            Self::Filemap => 3,
        }
    }

    fn of_code(code: u8) -> Self {
        match code {
            1 => Self::On,
            2 => Self::Strict,
            3 => Self::Filemap,
            _ => Self::Off,
        }
    }
}

/// The mode a `VELO_GUT_UMA` value names; anything unrecognised is off.
pub fn parse(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some("1" | "on" | "true" | "yes") => Mode::On,
        Some("strict") => Mode::Strict,
        Some("filemap") => Mode::Filemap,
        _ => Mode::Off,
    }
}

static MODE: OnceLock<Mode> = OnceLock::new();

/// The mode `VELO_GUT_UMA` asked for, read once.
pub fn mode() -> Mode {
    *MODE.get_or_init(|| parse(env::var("VELO_GUT_UMA").ok().as_deref()))
}

/// Whether `VELO_GUT_UMA` asked for gutting in either mode.
pub fn on() -> bool {
    mode() != Mode::Off
}

/// Why an allocation stays with the title's heaps.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Declined {
    Off,
    Small,
    Aligned,
    CpuVisible,
}

/// The pinning request for a title allocation, or why it stays with the title's heaps: GPU-only memory, and CPU-read
/// memory under `filemap`, keeps `K = 0` above 4 GiB and below 2^40, so the title's addresses are the GPU's.
pub fn route(
    chosen_mode: Mode,
    cpu_access: u8,
    size: u64,
    alignment: u64,
) -> Result<Request, Declined> {
    if chosen_mode == Mode::Off {
        return Err(Declined::Off);
    }
    if size < MIN_ROUTED {
        return Err(Declined::Small);
    }
    if alignment > reverse_va::ALIGN {
        return Err(Declined::Aligned);
    }
    let class = CpuAccessClass::of(cpu_access);
    match (chosen_mode, class) {
        (_, CpuAccessClass::GpuOnly) | (Mode::Filemap, CpuAccessClass::CpuRead) => {}
        _ => return Err(Declined::CpuVisible),
    }
    Ok(Request {
        require_k0: true,
        limit_40_bit: true,
        above_4gib: true,
        ..Request::new(class, size)
    })
}

/// The counters behind the summary line.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Counters {
    pub default_bytes: u64,
    pub filemap_bytes: u64,
    pub gpu_upload_bytes: u64,
    pub upload_bytes: u64,
    pub legacy_fallback_bytes: u64,
    pub cpu_visible_kept_bytes: u64,
    pub shadow_bypassed_bytes: u64,
    pub shadow_refresh_skipped: u64,
    pub write_watch_skipped: u64,
    pub mirror_skipped: u64,
    pub veh_promotions: u64,
    pub promoted_bytes: u64,
    pub promoted_copies: u64,
    pub taken_skips: u64,
    pub taken_skipped_bytes: u64,
    pub strict_faults: u64,
    pub live: u64,
    pub retiring: u64,
}

const DEFAULT_BYTES: usize = 0;
const FILEMAP_BYTES: usize = 1;
const GPU_UPLOAD_BYTES: usize = 2;
const UPLOAD_BYTES: usize = 3;
const LEGACY_BYTES: usize = 4;
const SHADOW_BYPASSED: usize = 5;
const REFRESH_SKIPPED: usize = 6;
const WATCH_SKIPPED: usize = 7;
const MIRROR_SKIPPED: usize = 8;
const PROMOTIONS: usize = 9;
const STRICT_FAULTS: usize = 10;
const CPU_VISIBLE_KEPT: usize = 11;
const PROMOTED_BYTES: usize = 12;
const PROMOTED_COPIES: usize = 13;
static COUNTS: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];

fn add(which: usize, number: u64) {
    COUNTS[which].fetch_add(number, Relaxed);
}

/// Everything counted since the process started.
pub fn counters() -> Counters {
    let callback = |number: usize| COUNTS[number].load(Relaxed);
    Counters {
        default_bytes: callback(DEFAULT_BYTES),
        filemap_bytes: callback(FILEMAP_BYTES),
        gpu_upload_bytes: callback(GPU_UPLOAD_BYTES),
        upload_bytes: callback(UPLOAD_BYTES),
        legacy_fallback_bytes: callback(LEGACY_BYTES),
        cpu_visible_kept_bytes: callback(CPU_VISIBLE_KEPT),
        shadow_bypassed_bytes: callback(SHADOW_BYPASSED),
        shadow_refresh_skipped: callback(REFRESH_SKIPPED),
        write_watch_skipped: callback(WATCH_SKIPPED),
        mirror_skipped: callback(MIRROR_SKIPPED),
        veh_promotions: callback(PROMOTIONS),
        promoted_bytes: callback(PROMOTED_BYTES),
        promoted_copies: callback(PROMOTED_COPIES),
        taken_skips: reverse_va::taken_skipped().0,
        taken_skipped_bytes: reverse_va::taken_skipped().1,
        strict_faults: callback(STRICT_FAULTS),
        live: ranges().len() as u64,
        retiring: RETIRING.len() as u64,
    }
}

/// The `gut_uma:` status line logged every 15 seconds and at shutdown.
pub fn summary_line(counters: &Counters) -> String {
    let mib = |number: u64| number as f64 / MIB as f64;
    format!(
        "gut_uma: default_mib={:.1} filemap_mib={:.1} gpu_upload_mib={:.1} legacy_fallback_mib={:.1} cpu_visible_kept_mib={:.1} \
         shadow_bypassed_mib={:.1} write_watch_skipped={} veh_promotions={} promoted_mib={:.1} promoted_copies={} taken_skips={} taken_skipped_mib={:.1} upload_mib={:.1} shadow_refresh_skipped={} mirror_skipped={} strict_faults={} \
         live={} retiring={}",
        mib(counters.default_bytes),
        mib(counters.filemap_bytes),
        mib(counters.gpu_upload_bytes),
        mib(counters.legacy_fallback_bytes),
        mib(counters.cpu_visible_kept_bytes),
        mib(counters.shadow_bypassed_bytes),
        counters.write_watch_skipped,
        counters.veh_promotions,
        mib(counters.promoted_bytes),
        counters.promoted_copies,
        counters.taken_skips,
        mib(counters.taken_skipped_bytes),
        mib(counters.upload_bytes),
        counters.shadow_refresh_skipped,
        counters.mirror_skipped,
        counters.strict_faults,
        counters.live,
        counters.retiring,
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Gate {
    slot: usize,
    generation: u64,
}

struct Span {
    seq: AtomicU64,
    lo: AtomicU64,
    hi: AtomicU64,
    gate: AtomicU64,
}

impl Span {
    #[allow(clippy::declare_interior_mutable_const)]
    const EMPTY: Self = Self {
        seq: AtomicU64::new(0),
        lo: AtomicU64::new(0),
        hi: AtomicU64::new(0),
        gate: AtomicU64::new(0),
    };

    fn write(&self, change: impl FnOnce(&Self)) {
        self.seq.fetch_add(1, Relaxed);
        fence(Release);
        change(self);
        self.seq.fetch_add(1, Release);
    }

    fn snap(&self) -> Option<(u64, u64, u64)> {
        let earlier = self.seq.load(Acquire);
        if earlier & 1 != 0 {
            return None;
        }
        let visited = (
            self.lo.load(Relaxed),
            self.hi.load(Relaxed),
            self.gate.load(Relaxed),
        );
        fence(Acquire);
        (self.seq.load(Relaxed) == earlier).then_some(visited)
    }
}

struct Spans {
    spans: [Span; SPANS],
    high: AtomicUsize,
    generations: AtomicU64,
}

impl Spans {
    const fn new() -> Self {
        Self {
            spans: [Span::EMPTY; SPANS],
            high: AtomicUsize::new(0),
            generations: AtomicU64::new(0),
        }
    }

    fn note(&self, low: u64, hi: u64) -> Option<Gate> {
        let slot = self.spans.iter().position(|span| {
            span.lo
                .compare_exchange(0, CLAIMED, AcqRel, Acquire)
                .is_ok()
        })?;
        let generation = self.generations.fetch_add(1, Relaxed) + 1;
        self.high.fetch_max(slot + 1, AcqRel);
        self.spans[slot].write(|s| {
            s.hi.store(hi, Relaxed);
            s.gate.store(generation << 1, Relaxed);
            s.lo.store(low, Relaxed);
        });
        Some(Gate { slot, generation })
    }

    fn forget(&self, gate: Gate) {
        let span = &self.spans[gate.slot];
        span.write(|s| {
            s.hi.store(0, Relaxed);
            s.gate.store(0, Relaxed);
        });
        span.lo.store(0, Release);
    }

    fn find(&self, address: u64) -> Option<(u64, u64, Gate)> {
        self.spans[..self.high.load(Acquire)]
            .iter()
            .enumerate()
            .find_map(|(slot, s)| {
                let (low, hi, gate) = s.snap()?;
                (low <= address && address < hi).then_some((
                    low,
                    hi,
                    Gate {
                        slot,
                        generation: gate >> 1,
                    },
                ))
            })
    }

    fn demoted(&self, gate: Gate) -> bool {
        self.spans[gate.slot].gate.load(Acquire) == gate.generation << 1 | 1
    }

    fn demote(&self, gate: Gate) -> bool {
        let alive = gate.generation << 1;
        self.spans[gate.slot]
            .gate
            .compare_exchange(alive, alive | 1, AcqRel, Acquire)
            .is_ok()
    }
}

static SPAN_TABLE: Spans = Spans::new();
static STALE: AtomicBool = AtomicBool::new(false);

struct Pinned(Allocation);

unsafe impl Send for Pinned {}
unsafe impl Sync for Pinned {}

/// A teardown step of a released range, in the order taken.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    UnregisterVeh,
    ReleasePin,
}

#[cfg(test)]
thread_local! {
    static STEPS: std::cell::RefCell<Vec<Step>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn step(this_step: Step) {
    STEPS.with(|v| v.borrow_mut().push(this_step));
}

#[cfg(not(test))]
fn step(_: Step) {}

type Pin = Box<dyn std::any::Any + Send + Sync>;

struct Held {
    gate: Option<Gate>,
    pin: Option<Pin>,
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(gate) = self.gate {
            SPAN_TABLE.forget(gate);
            step(Step::UnregisterVeh);
        }
        if self.pin.take().is_some() {
            step(Step::ReleasePin);
        }
    }
}

struct Entry {
    at: u64,
    size: u64,
    gate: Option<Gate>,
    settled: AtomicBool,
    copy: Mutex<Option<Arc<Shadow>>>,
    promoted: Mutex<Option<Arc<Shadow>>>,
    held: Arc<Held>,
}

impl Entry {
    fn pinned(&self) -> Option<&Allocation> {
        self.held
            .pin
            .as_deref()?
            .downcast_ref::<Pinned>()
            .map(|item| &item.0)
    }

    fn resource(&self) -> Option<ID3D12Resource> {
        self.pinned()?.resource().cloned()
    }

    fn covers(&self, location: u64, finish: u64) -> bool {
        self.at <= location && finish <= self.at + self.size
    }

    fn live(&self) -> bool {
        !self
            .gate
            .is_some_and(|this_gate| SPAN_TABLE.demoted(this_gate))
    }
}

static RANGES: RwLock<BTreeMap<u64, Arc<Entry>>> = RwLock::new(BTreeMap::new());
static ANY: AtomicBool = AtomicBool::new(false);

fn ranges() -> RwLockReadGuard<'static, BTreeMap<u64, Arc<Entry>>> {
    RANGES.read().unwrap_or_else(|error| error.into_inner())
}

fn ranges_mut() -> RwLockWriteGuard<'static, BTreeMap<u64, Arc<Entry>>> {
    RANGES.write().unwrap_or_else(|error| error.into_inner())
}

fn holding(location: u64, finish: u64) -> Option<Arc<Entry>> {
    ranges()
        .range(..=location)
        .next_back()
        .map(|(_, e)| e)
        .filter(|item| item.covers(location, finish))
        .cloned()
}

fn insert(record: Entry) {
    let mut mapping = ranges_mut();
    mapping.insert(record.at, Arc::new(record));
    ANY.store(true, Release);
}

fn remove(location: u64) -> Option<Arc<Entry>> {
    let mut mapping = ranges_mut();
    let record = mapping.remove(&location);
    ANY.store(!mapping.is_empty(), Release);
    record
}

/// Whether any range is served now; a single atomic load for the hot paths.
pub fn any() -> bool {
    ANY.load(Acquire)
}

/// Whether `[at, at + len)` lies wholly inside a served range that has not gone back to the legacy mirror.
pub fn owns(location: usize, length: usize) -> bool {
    if !any() {
        return false;
    }
    let Some(finish) = (location as u64).checked_add(length.max(1) as u64) else {
        return false;
    };
    holding(location as u64, finish).is_some_and(|value| value.live())
}

/// Whether `[at, at + len)` lies wholly inside a served GPU-only range: no CPU pages back it, so only the card can copy
/// to or from it.
pub fn card_only(location: usize, length: usize) -> bool {
    if !any() {
        return false;
    }
    let Some(finish) = (location as u64).checked_add(length.max(1) as u64) else {
        return false;
    };
    holding(location as u64, finish).is_some_and(|value| value.gate.is_some() && value.live())
}

/// In place of `xmem_cache_writeback_range(address, len)` over a served range, or over any range that meets a served
/// GPU-only one: 0 with nothing written back, since the pinned buffer is the range's only copy and a GPU-only range has
/// no CPU lines; none elsewhere.
pub fn written_back(address: usize, length: usize) -> Option<u64> {
    let finish = (address as u64).saturating_add(length.max(1) as u64);
    if !owns(address, length) && !meets_card(address as u64, finish) {
        return None;
    }
    mirror_skipped();
    Some(0)
}

pub(crate) fn overlaps_range(location: u64, finish: u64) -> bool {
    any()
        && ranges()
            .range(..finish)
            .next_back()
            .is_some_and(|(_, e)| e.at + e.size > location)
}

fn meets_card(location: u64, finish: u64) -> bool {
    any()
        && ranges()
            .range(..finish)
            .rev()
            .take_while(|(_, e)| e.at + e.size > location)
            .any(|(_, e)| e.gate.is_some() && e.live())
}

pub(crate) fn without_owned(spans: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let retained: Vec<(usize, usize)> = spans
        .iter()
        .copied()
        .filter(|&(begin, finish)| !owns(begin, finish.saturating_sub(begin)))
        .collect();
    add(WATCH_SKIPPED, (spans.len() - retained.len()) as u64);
    retained
}

pub(crate) fn refresh_skipped() {
    add(REFRESH_SKIPPED, 1);
}

/// Counts a title write-back announcement inside a served range that no mirror needs.
pub fn mirror_skipped() {
    add(MIRROR_SKIPPED, 1);
}

pub(crate) fn copy_for(address: u64, length: u64) -> Option<Arc<Shadow>> {
    if !any() {
        return None;
    }
    let record = holding(address, address.checked_add(length.max(1))?)?;
    if !record.live() {
        return promoted_copy(&record);
    }
    let mut slot = record
        .copy
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(duplicate) = slot.as_ref() {
        return Some(duplicate.clone());
    }
    let duplicate = Arc::new(Shadow::gut_copy(
        record.resource()?,
        record.at,
        record.size,
        record.held.clone(),
    ));
    add(SHADOW_BYPASSED, record.size);
    *slot = Some(duplicate.clone());
    Some(duplicate)
}

pub(crate) fn existing_copy(address: u64) -> Option<Arc<Shadow>> {
    if !any() {
        return None;
    }
    let record = holding(address, address.checked_add(1)?)?;
    let slot = if record.live() {
        &record.copy
    } else {
        &record.promoted
    };
    let duplicate = slot
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    duplicate
}

fn promoted_copy(record: &Entry) -> Option<Arc<Shadow>> {
    let mut slot = record
        .promoted
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(duplicate) = slot.as_ref() {
        return Some(duplicate.clone());
    }
    let duplicate = Arc::new(Shadow::promoted_copy(record.at, record.size)?);
    add(PROMOTED_COPIES, 1);
    *slot = Some(duplicate.clone());
    Some(duplicate)
}

fn settle() {
    if !STALE.swap(false, AcqRel) {
        return;
    }
    let demoted: Vec<Arc<Entry>> = ranges()
        .values()
        .filter(|item| !item.live() && !item.settled.swap(true, AcqRel))
        .cloned()
        .collect();
    for record in demoted {
        let duplicate = record
            .copy
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        drop(duplicate);
        crate::descriptor::stage::changed(record.at, record.at + record.size);
    }
}

struct Retiring<T> {
    queue: Mutex<VecDeque<(u64, T)>>,
}

impl<T> Retiring<T> {
    const fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
        }
    }

    fn push(&self, timestamp: u64, item: T) {
        self.queue
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push_back((timestamp, item));
    }

    fn take_finished(&self, finished: u64) -> Vec<T> {
        let mut queue = self.queue.lock().unwrap_or_else(|error| error.into_inner());
        let mut done = Vec::new();
        let mut retained = VecDeque::with_capacity(queue.len());
        for (timestamp, item) in queue.drain(..) {
            if timestamp <= finished {
                done.push(item)
            } else {
                retained.push_back((timestamp, item))
            }
        }
        *queue = retained;
        done
    }

    fn len(&self) -> usize {
        self.queue
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }
}

static RETIRING: Retiring<Arc<Entry>> = Retiring::new();

fn retire(finished: u64) {
    let done = RETIRING.take_finished(finished);
    drop(done);
}

fn release_at(location: u64, started: u64, finished: u64) -> bool {
    let Some(record) = remove(location) else {
        return false;
    };
    crate::descriptor::stage::changed(record.at, record.at + record.size);
    RETIRING.push(started, record);
    retire(finished);
    true
}

struct SeenRips {
    rips: [AtomicU64; SEEN],
    full: AtomicU64,
}

impl SeenRips {
    const fn new() -> Self {
        Self {
            rips: [const { AtomicU64::new(0) }; SEEN],
            full: AtomicU64::new(0),
        }
    }

    fn first(&self, rip: u64) -> bool {
        let lookup_key = rip.max(1);
        let digest = lookup_key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40;
        for probe in 0..PROBES {
            let slot = &self.rips[(digest as usize + probe) % SEEN];
            match slot.compare_exchange(0, lookup_key, AcqRel, Acquire) {
                Ok(_) => return true,
                Err(retained) if retained == lookup_key => return false,
                Err(_) => {}
            }
        }
        self.full.fetch_add(1, Relaxed);
        false
    }
}

static SEEN_RIPS: SeenRips = SeenRips::new();

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Fault {
    rip: u64,
    rva: u64,
    offset: u64,
    size: u64,
    write: bool,
    promoted: bool,
}

struct Faults {
    slots: [[AtomicU64; 5]; RING],
    head: AtomicU64,
    drained: Mutex<u64>,
}

impl Faults {
    const fn new() -> Self {
        Self {
            slots: [const { [const { AtomicU64::new(0) }; 5] }; RING],
            head: AtomicU64::new(0),
            drained: Mutex::new(0),
        }
    }

    fn push(&self, fault: Fault) {
        let add = self.head.fetch_add(1, AcqRel);
        let slot = &self.slots[add as usize % RING];
        slot[0].store(fault.rip, Relaxed);
        slot[1].store(fault.rva, Relaxed);
        slot[2].store(fault.offset, Relaxed);
        slot[3].store(fault.size, Relaxed);
        slot[4].store(
            u64::from(fault.write) | u64::from(fault.promoted) << 1 | (add + 1) << 2,
            Release,
        );
    }

    fn drain(&self) -> Vec<Fault> {
        let mut drained = self
            .drained
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let head = self.head.load(Acquire);
        let origin = (*drained).max(head.saturating_sub(RING as u64));
        let mut output = Vec::new();
        for index in origin..head {
            let slot = &self.slots[index as usize % RING];
            let bit_pattern = slot[4].load(Acquire);
            if bit_pattern >> 2 != index + 1 {
                continue;
            }
            output.push(Fault {
                rip: slot[0].load(Relaxed),
                rva: slot[1].load(Relaxed),
                offset: slot[2].load(Relaxed),
                size: slot[3].load(Relaxed),
                write: bit_pattern & 1 != 0,
                promoted: bit_pattern & 2 != 0,
            });
        }
        *drained = head;
        output
    }
}

static FAULTS: Faults = Faults::new();

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Verdict {
    Pass,
    Promoted,
    Audit,
}

fn commit(low: u64, high: u64) -> bool {
    !unsafe {
        VirtualAlloc(
            low as *const c_void,
            (high - low) as usize,
            MEM_COMMIT,
            PAGE_READWRITE,
        )
    }
    .is_null()
}

fn on_access(chosen_mode: Mode, address: u64, rip: u64, write: bool) -> Verdict {
    if chosen_mode == Mode::Off {
        return Verdict::Pass;
    }
    let Some((low, high, gate)) = SPAN_TABLE.find(address) else {
        return Verdict::Pass;
    };
    let first = SEEN_RIPS.first(rip);
    let fault = |promoted| Fault {
        rip,
        rva: title_offset(rip as usize),
        offset: address - low,
        size: high - low,
        write,
        promoted,
    };
    if chosen_mode == Mode::Strict {
        add(STRICT_FAULTS, 1);
        FAULTS.push(fault(false));
        return Verdict::Audit;
    }
    if !commit(low, high) {
        return Verdict::Pass;
    }
    promote(gate, high - low);
    if first {
        FAULTS.push(fault(true));
    }
    Verdict::Promoted
}

fn promote(gate: Gate, raw_bytes: u64) -> bool {
    if !SPAN_TABLE.demote(gate) {
        return false;
    }
    add(PROMOTIONS, 1);
    add(PROMOTED_BYTES, raw_bytes);
    crate::descriptor::stage::buffers_moved();
    STALE.store(true, Release);
    true
}

static HANDLER_MODE: AtomicU8 = AtomicU8::new(0);

fn install(chosen_mode: Mode) {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_fault(exception_pointers: *mut EXCEPTION_POINTERS) -> i32 {
        const EXECUTE: usize = 8;
        let r = unsafe { &*(*exception_pointers).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || r.NumberParameters < 2
            || r.ExceptionInformation[0] == EXECUTE
        {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let rip = unsafe { (*(*exception_pointers).ContextRecord).Rip };
        let chosen_mode = Mode::of_code(HANDLER_MODE.load(Acquire));
        match on_access(
            chosen_mode,
            r.ExceptionInformation[1] as u64,
            rip,
            r.ExceptionInformation[0] != 0,
        ) {
            Verdict::Promoted => EXCEPTION_CONTINUE_EXECUTION,
            Verdict::Pass | Verdict::Audit => EXCEPTION_CONTINUE_SEARCH,
        }
    }
    HANDLER_MODE.store(chosen_mode.code(), Release);
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(0, Some(on_fault));
    });
}

/// Installs the handler behind GPU-only ranges when gutting is on; called before the crash reporter adds its own, so a
/// CPU touch of such a range is answered before that handler reports it.
pub fn arm() {
    let chosen_mode = mode();
    if chosen_mode != Mode::Off {
        install(chosen_mode);
    }
}

fn log_faults() {
    for f in FAULTS.drain() {
        let site = if f.rva & NOT_TITLE != 0 {
            "layer"
        } else {
            "title"
        };
        tracing::warn!(
            rip = format_args!("{:#x}", f.rip),
            rva = format_args!("{:#x}", f.rva & !NOT_TITLE),
            site,
            module = %module_of(f.rip),
            offset = format_args!("{:#x}", f.offset),
            size = f.size,
            write = f.write,
            promoted = f.promoted,
            class = "gpu-only",
            "gut_uma: CPU touch of a GPU-only pinned range"
        );
    }
}

fn module_of(address: u64) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut module = ptr::null_mut();
    let flag_bits =
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    if unsafe { GetModuleHandleExW(flag_bits, address as *const u16, &mut module) } == 0 {
        return String::new();
    }
    let mut file_path = [0u16; 260];
    let length =
        unsafe { GetModuleFileNameW(module, file_path.as_mut_ptr(), file_path.len() as u32) }
            as usize;
    let file_path = String::from_utf16_lossy(&file_path[..length.min(file_path.len())]);
    let name = file_path.rsplit(['\\', '/']).next().unwrap_or_default();
    format!("{name}+{:#x}", address - module as u64)
}

fn served_class(backing: Backing) -> usize {
    match backing {
        Backing::ReservedPin | Backing::CommittedPin => DEFAULT_BYTES,
        Backing::PinnedFileMapping => FILEMAP_BYTES,
        Backing::GpuUpload => GPU_UPLOAD_BYTES,
        Backing::Upload => UPLOAD_BYTES,
    }
}

fn register(allocation: Allocation, chosen_mode: Mode) -> u64 {
    let (location, size, backing) = (allocation.gpu_va(), allocation.size(), allocation.backing());
    let gate = if allocation.cpu().is_none() {
        install(chosen_mode);
        let Some(gate) = SPAN_TABLE.note(location, location + size) else {
            add(LEGACY_BYTES, size);
            return 0;
        };
        Some(gate)
    } else {
        None
    };
    add(served_class(backing), size);
    insert(Entry {
        at: location,
        size,
        gate,
        settled: AtomicBool::new(false),
        copy: Mutex::new(None),
        promoted: Mutex::new(None),
        held: Arc::new(Held {
            gate,
            pin: Some(Box::new(Pinned(allocation))),
        }),
    });
    location
}

fn place(
    reverse_va: &ReverseVa,
    chosen_mode: Mode,
    routed: Result<Request, Declined>,
    size: u64,
) -> u64 {
    let request = match routed {
        Ok(request) => request,
        Err(Declined::Off) => return 0,
        Err(Declined::CpuVisible) => {
            add(CPU_VISIBLE_KEPT, size);
            return 0;
        }
        Err(_) => {
            add(LEGACY_BYTES, size);
            return 0;
        }
    };
    match reverse_va.allocate(&request) {
        Ok(a) if a.k0() => register(a, chosen_mode),
        Ok(_) => {
            add(LEGACY_BYTES, size);
            0
        }
        Err(e) => {
            add(LEGACY_BYTES, size);
            static WARNED: AtomicU64 = AtomicU64::new(0);
            if WARNED.fetch_add(1, Relaxed) < 8 {
                tracing::warn!(class = ?request.class, size, error = %e, "gut_uma: not pinned, left to the title's heap");
            }
            0
        }
    }
}

struct Bridge {
    va: ReverseVa,
}

unsafe impl Send for Bridge {}
unsafe impl Sync for Bridge {}

static BRIDGE: OnceLock<Bridge> = OnceLock::new();

fn bridge() -> Option<&'static Bridge> {
    if let Some(b) = BRIDGE.get() {
        return Some(b);
    }
    let reverse_va = ReverseVa::new(&host::made_host()?.device)?;
    let (blocks, bytes) = reverse_va.block_low_4gib();
    tracing::info!(
        blocks,
        mib = bytes / MIB,
        "gut_uma: GPU address space below 4 GiB held by reserved buffers, no memory committed"
    );
    let bridge = BRIDGE.get_or_init(|| Bridge { va: reverse_va });
    start_status();
    Some(bridge)
}

fn start_status() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        tracing::info!(mode = ?mode(), "gut_uma: on");
        let _ = Builder::new().name("gut uma".into()).spawn(|| {
            let mut said = Instant::now();
            loop {
                thread::sleep(TICK);
                settle();
                if said.elapsed() >= PERIOD {
                    said = Instant::now();
                    log_faults();
                    retire(host::finished());
                    tracing::info!("{}", summary_line(&counters()));
                }
            }
        });
    });
}

/// Keeps served ranges out of the low-4 GiB span reserved for the title's `ADDRESS_32BIT` memory (`(start, bytes)`), or out
/// of the whole low 4 GiB when none could be reserved; nothing when gutting is off.
pub fn protect_low_4gib(reserved: Option<(u64, u64)>) {
    if on() {
        let (location, length) = kept_out_of(reserved);
        reverse_va::keep_out(location, length);
    }
}

fn kept_out_of(reserved: Option<(u64, u64)>) -> (u64, u64) {
    reserved.unwrap_or((0, reverse_va::LOW_4GIB))
}

/// Replaces a Heap 0/2 allocation for `velo_recomp::mem`: the address of a pinned range, or 0 to leave it to the
/// title's heap.
pub extern "system" fn title_place(
    size: u64,
    alignment: u64,
    cpu_access: u8,
    _heap_bits: u8,
) -> u64 {
    let chosen_mode = mode();
    if chosen_mode == Mode::Off {
        return 0;
    }
    settle();
    let Some(bridge) = bridge() else {
        add(LEGACY_BYTES, size);
        return 0;
    };
    retire(host::finished());
    place(
        &bridge.va,
        chosen_mode,
        route(chosen_mode, cpu_access, size, alignment),
        size,
    )
}

/// Replaces a Heap 0/2 free for `velo_recomp::mem`: 1 if `at` was served here and is released once the submissions
/// already started have finished, 0 to leave it to the title's heap.
pub extern "system" fn title_release(location: u64) -> u8 {
    if !any() {
        return 0;
    }
    settle();
    u8::from(release_at(location, host::started(), host::finished()))
}

/// Logs the caught CPU touches and the summary line when gutting is on.
pub fn finish() {
    if !on() {
        return;
    }
    settle();
    log_faults();
    retire(host::finished());
    tracing::info!("{}", summary_line(&counters()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::stage;
    use crate::reverse_va::Caps;
    use std::mem;
    use std::ptr;
    use std::sync::MutexGuard;
    use windows::Win32::Graphics::Direct3D12::ID3D12Device;
    use windows_sys::Win32::System::Memory::{
        MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, VirtualFree,
        VirtualQuery,
    };

    static GLOBAL: Mutex<()> = Mutex::new(());

    fn global() -> MutexGuard<'static, ()> {
        let lock_guard = GLOBAL.lock().unwrap_or_else(|error| error.into_inner());
        let left: Vec<u64> = ranges().keys().copied().collect();
        for location in left {
            release_at(location, 0, 0);
        }
        retire(u64::MAX);
        for span in SPAN_TABLE
            .spans
            .iter()
            .filter(|span| span.lo.load(Acquire) != 0)
        {
            span.write(|span| {
                span.hi.store(0, Relaxed);
                span.gate.store(0, Relaxed);
            });
            span.lo.store(0, Release);
        }
        STALE.store(false, Release);
        let _ = steps();
        lock_guard
    }

    fn state(location: u64) -> u32 {
        let mut information: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
        assert_ne!(
            unsafe {
                VirtualQuery(
                    location as *const c_void,
                    &mut information,
                    size_of_val(&information),
                )
            },
            0
        );
        information.State
    }

    fn reserve(size: u64) -> u64 {
        let location =
            unsafe { VirtualAlloc(ptr::null(), size as usize, MEM_RESERVE, PAGE_NOACCESS) } as u64;
        assert_ne!(location, 0);
        location
    }

    fn free(location: u64) {
        assert_ne!(
            unsafe { VirtualFree(location as *mut c_void, 0, MEM_RELEASE) },
            0
        );
    }

    fn entry(location: u64, size: u64, gate: Option<Gate>, pin: Option<Pin>) -> Entry {
        Entry {
            at: location,
            size,
            gate,
            settled: AtomicBool::new(false),
            copy: Mutex::new(None),
            promoted: Mutex::new(None),
            held: Arc::new(Held { gate, pin }),
        }
    }

    fn noted(location: u64) -> bool {
        SPAN_TABLE
            .find(location)
            .is_some_and(|(low, ..)| low == location)
    }

    fn below_40_bit(location: u64, size: u64) -> bool {
        location
            .checked_add(size)
            .is_some_and(|finish| finish <= reverse_va::RT_VA_LIMIT)
    }

    fn pin(reverse_va: &ReverseVa, chosen_mode: Mode, cpu_access: u8, size: u64) -> u64 {
        let routed = route(chosen_mode, cpu_access, size, 256).unwrap();
        place(
            reverse_va,
            chosen_mode,
            Ok(Request {
                limit_40_bit: false,
                ..routed
            }),
            size,
        )
    }

    fn mapped(reverse_va: &ReverseVa, size: u64) -> u64 {
        pin(reverse_va, Mode::Filemap, 2, size)
    }

    fn card_pin(reverse_va: &ReverseVa, size: u64, test: &str) -> Option<u64> {
        let request = Request {
            limit_40_bit: false,
            ..route(Mode::On, 0, size, 256).unwrap()
        };
        match reverse_va.allocate(&request) {
            Ok(a) => {
                drop(a);
                let location = pin(reverse_va, Mode::On, 0, size);
                (location != 0).then_some(location)
            }
            Err(error) => {
                eprintln!(
                    "{test}: this device pins no GPU-only range ({error}), its card leg is left to hardware"
                );
                None
            }
        }
    }

    fn stand_in(reverse_va: &ReverseVa, size: u64) -> (u64, Gate) {
        let request = Request {
            limit_40_bit: false,
            ..route(Mode::Filemap, 2, size, 256).unwrap()
        };
        let allocate_result = reverse_va.allocate(&request).expect("a mapped range");
        let location = allocate_result.gpu_va();
        let gate = SPAN_TABLE.note(location, location + size).unwrap();
        insert(entry(
            location,
            size,
            Some(gate),
            Some(Box::new(Pinned(allocate_result))),
        ));
        (location, gate)
    }

    fn steps() -> Vec<Step> {
        STEPS.with(|v| mem::take(&mut *v.borrow_mut()))
    }

    #[inline(never)]
    fn touch_a(location: u64) -> u32 {
        unsafe { ptr::read_volatile(location as *const u32) }
    }

    #[inline(never)]
    fn touch_b(location: u64) {
        unsafe { ptr::write_volatile(location as *mut u32, 0xD00D) }
    }

    const REBAR: Caps = Caps {
        gpu_upload_heap: true,
        va_bits_per_process: 44,
    };
    const NO_REBAR: Caps = Caps {
        gpu_upload_heap: false,
        va_bits_per_process: 40,
    };

    #[test]
    fn the_switch_is_off_by_default_and_names_on_strict_and_filemap() {
        assert_eq!(parse(None), Mode::Off);
        for off in ["", "0", "off", "false", "STRICT", "2", "FILEMAP", "3"] {
            assert_eq!(parse(Some(off)), Mode::Off, "{off:?}");
        }
        for single in ["1", "on", " true ", "yes"] {
            assert_eq!(parse(Some(single)), Mode::On, "{single:?}");
        }
        assert_eq!(parse(Some(" strict ")), Mode::Strict);
        assert_eq!(parse(Some(" filemap ")), Mode::Filemap);
        for item in [Mode::Off, Mode::On, Mode::Strict, Mode::Filemap] {
            assert_eq!(Mode::of_code(item.code()), item);
        }
        if std::env::var_os("VELO_GUT_UMA").is_none() {
            assert!(!on());
            assert_eq!(title_place(1 << 20, 256, 0, 2), 0);
        }
    }

    #[test]
    fn default_off_leaves_every_path_as_it_was() {
        let _g = global();
        assert!(ranges().is_empty() && !any());
        let earlier = counters();
        let requested = [(0x1_0000_0000usize, 0x1_0001_0000usize), (0x2000, 0x3000)];
        assert_eq!(without_owned(&requested), requested);
        assert!(!owns(0x1_0000_0000, 4096) && !card_only(0x1_0000_0000, 4096));
        assert_eq!(written_back(0x1_0000_0000, 4096), None);
        assert!(copy_for(0x1_0000_0000, 64).is_none());
        assert!(existing_copy(0x1_0000_0000).is_none());
        assert_eq!(title_release(0x1_0000_0000), 0);
        assert_eq!(route(Mode::Off, 3, 1 << 20, 256), Err(Declined::Off));
        assert_eq!(
            on_access(Mode::Off, 0x1_0000_0000, 0x1234, true),
            Verdict::Pass
        );
        assert_eq!(counters(), earlier);
    }

    #[test]
    fn gpu_only_memory_routes_to_video_memory_above_4gib_and_cpu_visible_memory_stays_with_the_title()
     {
        use Backing::*;
        let served = |chosen_mode, cpu_access| {
            route(chosen_mode, cpu_access, MIN_ROUTED + 1, 256)
                .map(|item| reverse_va::plan(&item, REBAR).unwrap().backing)
        };
        for chosen_mode in [Mode::On, Mode::Strict, Mode::Filemap] {
            for capabilities in [REBAR, NO_REBAR] {
                let request = route(chosen_mode, 0, MIN_ROUTED + 1, 256).unwrap();
                assert!(
                    request.limit_40_bit
                        && request.require_k0
                        && request.above_4gib
                        && !request.reserved
                        && !request.address_32bit
                );
                let chosen_plan = reverse_va::plan(&request, capabilities).unwrap();
                assert_eq!(
                    (chosen_plan.backing, chosen_plan.k0, chosen_plan.size),
                    (CommittedPin, true, 2 * reverse_va::ALIGN),
                    "{chosen_mode:?} {capabilities:?}"
                );
                assert!(
                    chosen_plan.limit_40_bit && chosen_plan.above_4gib && !chosen_plan.low_4gib
                );
            }
            assert_eq!(
                served(chosen_mode, 1),
                Err(Declined::CpuVisible),
                "{chosen_mode:?}"
            );
            assert_eq!(
                served(chosen_mode, 3),
                Err(Declined::CpuVisible),
                "{chosen_mode:?}"
            );
        }
        assert_eq!(served(Mode::On, 2), Err(Declined::CpuVisible));
        assert_eq!(served(Mode::Strict, 2), Err(Declined::CpuVisible));
        assert_eq!(served(Mode::Filemap, 2), Ok(PinnedFileMapping));
        assert_eq!(
            route(Mode::On, 0, MIN_ROUTED - 1, 256),
            Err(Declined::Small)
        );
        assert_eq!(
            route(Mode::On, 0, 1 << 20, 2 * reverse_va::ALIGN),
            Err(Declined::Aligned)
        );
        assert!(route(Mode::On, 0, 1 << 20, reverse_va::ALIGN).is_ok());
    }

    #[test]
    fn cpu_write_only_memory_never_routes_to_system_memory_in_any_mode() {
        for chosen_mode in [Mode::Off, Mode::On, Mode::Strict, Mode::Filemap] {
            for cpu_access in 0..=u8::MAX {
                let Ok(request) = route(chosen_mode, cpu_access, 32 << 20, 256) else {
                    continue;
                };
                for capabilities in [REBAR, NO_REBAR] {
                    let backing = reverse_va::plan(&request, capabilities).unwrap().backing;
                    assert!(
                        !(request.class == CpuAccessClass::CpuWriteOnly
                            && backing == Backing::PinnedFileMapping),
                        "{chosen_mode:?} cpu_access={cpu_access:#x} {capabilities:?}"
                    );
                    assert!(
                        matches!(backing, Backing::CommittedPin | Backing::PinnedFileMapping),
                        "{backing:?}"
                    );
                }
            }
            for cpu_access in [1u8, 3, 5, 0x41, 0xFF] {
                assert!(
                    route(chosen_mode, cpu_access, 32 << 20, 256).is_err(),
                    "{chosen_mode:?} {cpu_access:#x}"
                );
            }
        }
    }

    #[test]
    fn cpu_visible_memory_left_to_the_title_is_counted_apart_from_failed_pins() {
        let _g = global();
        let host = crate::host::host().expect("a software D3D12 device");
        let va = ReverseVa::on_device(&host.device);
        let earlier = counters();
        for cpu_access in [1u8, 2, 3] {
            assert_eq!(
                place(
                    &va,
                    Mode::On,
                    route(Mode::On, cpu_access, 4 << 20, 256),
                    4 << 20
                ),
                0
            );
        }
        let later = counters();
        assert_eq!(
            later.cpu_visible_kept_bytes - earlier.cpu_visible_kept_bytes,
            12 << 20
        );
        assert_eq!(later.legacy_fallback_bytes, earlier.legacy_fallback_bytes);
        assert!(ranges().is_empty());
    }

    #[test]
    fn address_32bit_memory_keeps_k0_below_4gib_and_routed_memory_is_not_address_32bit() {
        for class in [
            CpuAccessClass::GpuOnly,
            CpuAccessClass::CpuWriteOnly,
            CpuAccessClass::CpuRead,
            CpuAccessClass::CpuReadWrite,
        ] {
            let low = Request {
                address_32bit: true,
                require_k0: true,
                ..Request::new(class, 185 << 20)
            };
            let chosen_plan = reverse_va::plan(&low, REBAR).unwrap();
            assert!(chosen_plan.k0 && chosen_plan.low_4gib, "{class:?}");
        }
        for cpu_access in [0, 2] {
            let routed = route(Mode::Filemap, cpu_access, 185 << 20, 256).unwrap();
            let chosen_plan = reverse_va::plan(&routed, REBAR).unwrap();
            assert!(!routed.address_32bit && !chosen_plan.low_4gib && chosen_plan.above_4gib);
        }
    }

    #[test]
    fn the_kept_out_span_is_the_reserved_32bit_window_or_the_whole_low_4gib_without_one() {
        assert_eq!(
            kept_out_of(Some((0x0F40_0000, 512 << 20))),
            (0x0F40_0000, 512 << 20)
        );
        assert_eq!(kept_out_of(None), (0, reverse_va::LOW_4GIB));
    }

    #[test]
    fn served_ranges_are_left_out_of_the_write_watch_and_the_mirror_and_counted() {
        let _g = global();
        let location = 0x7_0000_0000u64;
        insert(entry(location, 4 * reverse_va::ALIGN, None, None));
        let earlier = counters();
        let a = location as usize;
        let requested = [
            (a, a + 0x1000),
            (a + 0x3_0000, a + 0x4_0000),
            (0x1000, 0x2000),
            (a + 0x4_0000, a + 0x5_0000),
            (a - 0x1000, a + 1),
        ];
        assert_eq!(
            without_owned(&requested),
            [
                (0x1000, 0x2000),
                (a + 0x4_0000, a + 0x5_0000),
                (a - 0x1000, a + 1)
            ]
        );
        assert!(owns(a + 8, 8) && !owns(a + 0x4_0000, 8) && !owns(a + 0x3_fffc, 8));
        assert!(!card_only(a + 8, 8));
        refresh_skipped();
        refresh_skipped();
        mirror_skipped();
        let later = counters();
        assert_eq!(later.write_watch_skipped - earlier.write_watch_skipped, 2);
        assert_eq!(
            later.shadow_refresh_skipped - earlier.shadow_refresh_skipped,
            2
        );
        assert_eq!(later.mirror_skipped - earlier.mirror_skipped, 1);
        assert!(release_at(location, 0, 0));
        assert!(!release_at(location, 0, 0));
        assert!(!any());
        assert_eq!(without_owned(&requested), requested);
        assert_eq!(counters().write_watch_skipped, later.write_watch_skipped);
    }

    #[test]
    fn a_write_back_over_a_served_range_writes_nothing_back_and_one_outside_is_left_alone() {
        let _g = global();
        let size = 2 * reverse_va::ALIGN;
        let gpu_only = reserve(size);
        let gate = SPAN_TABLE.note(gpu_only, gpu_only + size).unwrap();
        insert(entry(gpu_only, size, Some(gate), None));
        let mapped = 0x7_4000_0000u64;
        insert(entry(mapped, size, None, None));
        let earlier = counters().mirror_skipped;
        assert_eq!(written_back(gpu_only as usize + 64, 4096), Some(0));
        assert_eq!(written_back(mapped as usize, size as usize), Some(0));
        assert_eq!(written_back(mapped as usize + size as usize, 64), None);
        assert_eq!(written_back(mapped as usize + size as usize - 8, 64), None);
        assert_eq!(
            written_back(gpu_only as usize + size as usize - 8, 64),
            Some(0)
        );
        assert_eq!(written_back(gpu_only as usize - 64, 128), Some(0));
        assert_eq!(
            written_back(gpu_only as usize - 64, size as usize + 128),
            Some(0)
        );
        assert_eq!(written_back(gpu_only as usize - 64, 64), None);
        assert_eq!(counters().mirror_skipped - earlier, 5);
        assert!(card_only(gpu_only as usize, 64) && !card_only(mapped as usize, 64));
        assert_eq!(state(gpu_only), MEM_RESERVE);
        for location in [gpu_only, mapped] {
            assert!(release_at(location, 0, 0));
        }
        retire(u64::MAX);
        assert!(!noted(gpu_only));
        free(gpu_only);
    }

    #[test]
    fn a_cpu_touch_of_a_gpu_only_range_is_promoted_and_logged_once_per_instruction() {
        let _g = global();
        install(Mode::On);
        let size = 2 * reverse_va::ALIGN;
        let (single, two) = (reserve(size), reserve(size));
        let gates = [
            SPAN_TABLE.note(single, single + size).unwrap(),
            SPAN_TABLE.note(two, two + size).unwrap(),
        ];
        let _ = FAULTS.drain();
        let earlier = counters();
        let sequence = stage::buffer_seq();
        assert_eq!(touch_a(single + 0x1_0010), 0);
        assert!(SPAN_TABLE.demoted(gates[0]) && !SPAN_TABLE.demoted(gates[1]));
        assert!(stage::buffer_seq() > sequence);
        assert_eq!(state(single), MEM_COMMIT);
        assert_eq!(state(single + reverse_va::ALIGN), MEM_COMMIT);
        assert_eq!(touch_a(two + 8), 0);
        touch_b(two + 16);
        assert_eq!(touch_a(two + 16), 0xD00D);
        let later = counters();
        assert_eq!(later.veh_promotions - earlier.veh_promotions, 2);
        assert_eq!(later.promoted_bytes - earlier.promoted_bytes, 2 * size);
        assert_eq!(later.legacy_fallback_bytes, earlier.legacy_fallback_bytes);
        let faults = FAULTS.drain();
        assert_eq!(faults.len(), 1, "{faults:?}");
        assert_eq!(
            (
                faults[0].offset,
                faults[0].size,
                faults[0].write,
                faults[0].promoted
            ),
            (0x1_0010, size, false, true)
        );
        assert_ne!(faults[0].rva & NOT_TITLE, 0);
        let module = module_of(faults[0].rip);
        assert!(module.contains(".exe+0x"), "{module}");
        assert_eq!(module_of(0x10), "");
        let three = reserve(size);
        let third = SPAN_TABLE.note(three, three + size).unwrap();
        touch_b(three + 4);
        let faults = FAULTS.drain();
        assert_eq!(faults.len(), 1, "{faults:?}");
        assert_eq!((faults[0].offset, faults[0].write), (4, true));
        for (location, gate) in [(single, gates[0]), (two, gates[1]), (three, third)] {
            SPAN_TABLE.forget(gate);
            free(location);
        }
    }

    #[test]
    fn strict_mode_audits_a_touch_and_leaves_the_range_reserved() {
        let _g = global();
        let size = reverse_va::ALIGN;
        let location = reserve(size);
        let gate = SPAN_TABLE.note(location, location + size).unwrap();
        let _ = FAULTS.drain();
        let earlier = counters();
        assert_eq!(
            on_access(Mode::Strict, location + 4, 0x4e_8abe, true),
            Verdict::Audit
        );
        assert_eq!(
            on_access(Mode::Strict, location + 8, 0x4e_8abe, false),
            Verdict::Audit
        );
        assert_eq!(
            on_access(Mode::Strict, location + size, 0x4e_8abe, false),
            Verdict::Pass
        );
        let later = counters();
        assert_eq!(later.strict_faults - earlier.strict_faults, 2);
        assert_eq!(later.veh_promotions, earlier.veh_promotions);
        assert!(!SPAN_TABLE.demoted(gate));
        assert_eq!(state(location), MEM_RESERVE);
        assert_eq!(FAULTS.drain().len(), 2);
        SPAN_TABLE.forget(gate);
        free(location);
    }

    #[test]
    fn the_handler_table_answers_while_one_of_its_slots_is_being_written() {
        let _g = global();
        let (left, right) = (0xA_0000_0000u64, 0xA_1000_0000u64);
        let first = SPAN_TABLE.note(left, left + reverse_va::ALIGN).unwrap();
        let second = SPAN_TABLE.note(right, right + reverse_va::ALIGN).unwrap();
        let mut visited = None;
        SPAN_TABLE.spans[second.slot]
            .write(|_| visited = Some((SPAN_TABLE.find(left + 8), SPAN_TABLE.find(right + 8))));
        let (in_first, in_second) = visited.unwrap();
        assert_eq!(in_first, Some((left, left + reverse_va::ALIGN, first)));
        assert_eq!(in_second, None);
        assert_eq!(
            SPAN_TABLE.find(right + 8),
            Some((right, right + reverse_va::ALIGN, second))
        );
        assert_eq!(SPAN_TABLE.find(right + reverse_va::ALIGN), None);
        SPAN_TABLE.forget(first);
        SPAN_TABLE.forget(second);
        assert!(!noted(left) && !noted(right));
    }

    #[test]
    fn a_stale_fault_cannot_demote_the_range_that_reuses_its_slot() {
        let _g = global();
        let location = 0xA_2000_0000u64;
        let previous = SPAN_TABLE
            .note(location, location + reverse_va::ALIGN)
            .unwrap();
        SPAN_TABLE.forget(previous);
        assert_eq!(SPAN_TABLE.find(location), None);
        let updated = SPAN_TABLE
            .note(location, location + reverse_va::ALIGN)
            .unwrap();
        assert_eq!(updated.slot, previous.slot);
        assert_ne!(updated.generation, previous.generation);
        assert!(!SPAN_TABLE.demote(previous) && !SPAN_TABLE.demoted(updated));
        assert!(
            SPAN_TABLE.demote(updated)
                && SPAN_TABLE.demoted(updated)
                && !SPAN_TABLE.demoted(previous)
        );
        SPAN_TABLE.forget(updated);
    }

    #[test]
    fn a_full_handler_table_leaves_a_gpu_only_allocation_to_the_title() {
        let _g = global();
        let host = crate::host::host().expect("a software D3D12 device");
        let va = ReverseVa::on_device(&host.device);
        let size = 2 * MIN_ROUTED;
        let Some(probe) = card_pin(&va, size, "a_full_handler_table") else {
            return;
        };
        assert!(release_at(probe, 0, 0));
        retire(u64::MAX);
        let base = 0xB_0000_0000u64;
        let mut gates = Vec::new();
        while let Some(gate) = SPAN_TABLE.note(
            base + gates.len() as u64 * size,
            base + (gates.len() as u64 + 1) * size,
        ) {
            gates.push(gate);
        }
        assert_eq!(gates.len(), SPANS);
        let earlier = counters();
        assert_eq!(pin(&va, Mode::On, 0, size), 0);
        assert!(ranges().is_empty());
        assert_eq!(
            counters().legacy_fallback_bytes - earlier.legacy_fallback_bytes,
            size
        );
        for gate in gates {
            SPAN_TABLE.forget(gate);
        }
        let location = pin(&va, Mode::On, 0, size);
        assert_ne!(location, 0, "a GPU-only range pins once the table has room");
        assert!(noted(location) && card_only(location as usize, 64));
        assert!(release_at(location, 0, 0));
        retire(u64::MAX);
        assert!(!noted(location));
    }

    #[test]
    fn a_release_waits_for_its_submission_tells_the_caches_and_forgets_the_handler_before_the_pin_goes()
     {
        let _g = global();
        let location = 0x9_0000_0000u64;
        let missing = Arc::new(AtomicBool::new(false));
        struct Probe(u64, Arc<AtomicBool>);
        impl Drop for Probe {
            fn drop(&mut self) {
                assert!(
                    !noted(self.0),
                    "the handler still knows the range when its pin goes"
                );
                self.1.store(true, Release);
            }
        }
        let gate = SPAN_TABLE
            .note(location, location + reverse_va::ALIGN)
            .unwrap();
        insert(entry(
            location,
            reverse_va::ALIGN,
            Some(gate),
            Some(Box::new(Probe(location, missing.clone()))),
        ));
        let _ = steps();
        let timestamp = stage::seq();
        let earlier = RETIRING.len();
        assert!(!stage::met_since(
            timestamp,
            (location, location + reverse_va::ALIGN)
        ));
        assert!(release_at(location, 7, 6));
        assert!(stage::met_since(timestamp, (location + 64, location + 128)));
        assert!(!owns(location as usize, 1) && noted(location) && !missing.load(Acquire));
        assert_eq!(RETIRING.len(), earlier + 1);
        retire(6);
        assert!(!missing.load(Acquire) && noted(location));
        retire(7);
        assert!(missing.load(Acquire) && !noted(location));
        assert_eq!(RETIRING.len(), earlier);
        assert_eq!(steps(), [Step::UnregisterVeh, Step::ReleasePin]);
    }

    #[test]
    fn a_copy_between_served_ranges_is_made_on_the_card() {
        let _g = global();
        let host = crate::host::host().expect("a software D3D12 device");
        let va = ReverseVa::on_device(&host.device);
        let size = 2 * MIN_ROUTED;
        let (origin, beside) = (mapped(&va, size), mapped(&va, size));
        assert!(origin != 0 && beside != 0, "{origin:#x} {beside:#x}");
        let card = card_pin(&va, size, "a_copy_between_served_ranges")
            .map(|card| (card, mapped(&va, size)));
        assert!(!card_only(origin as usize, 64) && !card_only(beside as usize, 64));
        let pattern: Vec<u8> = (0..size as usize)
            .map(|index| (index * 7 + 3) as u8)
            .collect();
        let mut checked = vec![("between mapped ranges", beside)];
        unsafe {
            ptr::copy_nonoverlapping(pattern.as_ptr(), origin as *mut u8, pattern.len());
            ptr::write_bytes(beside as *mut u8, 0, pattern.len());
        }
        let list = host.new_list().unwrap();
        assert!(crate::list::copy_owned(&list, beside, origin, size));
        if let Some((card, into)) = card {
            assert!(into != 0 && card_only(card as usize, 64));
            unsafe { ptr::write_bytes(into as *mut u8, 0, pattern.len()) };
            assert!(crate::list::copy_owned(&list, card, origin, size));
            assert!(crate::list::copy_owned(&list, into, card, size));
            checked.push(("through the card", into));
        }
        list.close();
        host.execute(&[&list]);
        drop(list);
        for (name, location) in checked {
            let copied =
                unsafe { std::slice::from_raw_parts(location as *const u8, pattern.len()) };
            let wrong = copied
                .iter()
                .zip(&pattern)
                .filter(|(left, right)| left != right)
                .count();
            assert_eq!(
                wrong, 0,
                "bytes that differ from the source after the copy {name}"
            );
        }
        let mut served = vec![origin, beside];
        if let Some((card, into)) = card {
            assert!(
                card_only(card as usize, 64),
                "the card copy needs no CPU touch"
            );
            served.extend([card, into]);
        }
        for location in served {
            assert!(release_at(location, 0, 0));
        }
        retire(u64::MAX);
    }

    #[test]
    fn a_copy_keeps_its_range_alive_past_its_release_and_takes_post_build_sizes() {
        let _g = global();
        let host = crate::host::host().expect("a software D3D12 device");
        let va = ReverseVa::on_device(&host.device);
        let size = 2 * MIN_ROUTED;
        let location = mapped(&va, size);
        assert_ne!(location, 0);
        let duplicate = copy_for(location, 64).expect("a served range's copy");
        assert!(duplicate.gut() && duplicate.owned());
        assert!(
            crate::rt::takes_post_size(&duplicate, location + 8)
                && !crate::rt::takes_post_size(&duplicate, location + size - 4)
        );
        let retained = reverse_va::live();
        let _ = steps();
        assert!(release_at(location, 0, 0));
        retire(u64::MAX);
        assert!(!owns(location as usize, 1) && copy_for(location, 64).is_none());
        assert_eq!(
            reverse_va::live(),
            retained,
            "the copy no longer holds its range"
        );
        assert!(steps().is_empty());
        touch_b(location + 64);
        assert_eq!(touch_a(location + 64), 0xD00D);
        drop(duplicate);
        assert_eq!(steps(), [Step::ReleasePin]);
        assert_ne!(reverse_va::live(), retained);
    }

    #[test]
    fn a_demoted_range_hands_out_its_own_title_memory_copy_and_tells_the_caches() {
        let _g = global();
        let host = crate::host::host().expect("a software D3D12 device");
        let va = ReverseVa::on_device(&host.device);
        let size = 2 * MIN_ROUTED;
        let (location, gate) = stand_in(&va, size);
        assert!(card_only(location as usize, 64));
        let duplicate = copy_for(location, 64).expect("a served range's copy");
        assert!(existing_copy(location).is_some_and(|value| Arc::ptr_eq(&value, &duplicate)));
        let (timestamp, sequence) = (stage::seq(), stage::buffer_seq());
        assert!(!stage::met_since(timestamp, (location, location + size)));
        assert!(promote(gate, size) && !promote(gate, size));
        assert!(!owns(location as usize, 1) && !card_only(location as usize, 1));
        assert!(existing_copy(location).is_none());
        let promoted = copy_for(location, 64).expect("a promoted range's copy");
        assert!(
            !Arc::ptr_eq(&promoted, &duplicate)
                && !promoted.gut()
                && promoted.span() == (location, size)
        );
        assert!(existing_copy(location).is_some_and(|value| Arc::ptr_eq(&value, &promoted)));
        assert!(
            copy_for(location + size - 64, 64).is_some_and(|value| Arc::ptr_eq(&value, &promoted))
        );
        assert!(copy_for(location + size - 64, 128).is_none());
        assert!(stage::buffer_seq() > sequence);
        let holding_result = holding(location, location + 1)
            .expect("a demoted range stays registered until its release");
        assert!(
            holding_result.copy.lock().unwrap().is_some()
                && !stage::met_since(timestamp, (location, location + size))
        );
        settle();
        assert!(holding_result.copy.lock().unwrap().is_none());
        assert!(stage::met_since(timestamp, (location + 64, location + 128)));
        drop((holding_result, duplicate, promoted));
        assert!(release_at(location, 0, 0));
        retire(u64::MAX);
        assert!(!noted(location));
    }

    #[test]
    fn the_retire_queue_lets_go_only_what_is_finished_in_any_order() {
        let retiring: Retiring<u32> = Retiring::new();
        for (timestamp, item) in [(5, 1), (9, 2), (3, 3), (7, 4)] {
            retiring.push(timestamp, item);
        }
        assert!(retiring.take_finished(2).is_empty());
        assert_eq!(retiring.take_finished(5), [1, 3]);
        assert_eq!(retiring.len(), 2);
        assert_eq!(retiring.take_finished(8), [4]);
        assert_eq!(retiring.take_finished(u64::MAX), [2]);
        assert_eq!(retiring.len(), 0);
    }

    #[test]
    fn the_summary_line_names_every_counter() {
        let counters = Counters {
            default_bytes: 3 * MIB,
            filemap_bytes: MIB / 2,
            gpu_upload_bytes: 64 * MIB,
            upload_bytes: 2 * MIB,
            legacy_fallback_bytes: 0,
            cpu_visible_kept_bytes: 11 * MIB,
            shadow_bypassed_bytes: 10 * MIB,
            shadow_refresh_skipped: 4,
            write_watch_skipped: 5,
            mirror_skipped: 6,
            veh_promotions: 7,
            promoted_bytes: 12 * MIB,
            promoted_copies: 13,
            taken_skips: 14,
            taken_skipped_bytes: 15 * MIB,
            strict_faults: 8,
            live: 9,
            retiring: 10,
        };
        assert_eq!(
            summary_line(&counters),
            "gut_uma: default_mib=3.0 filemap_mib=0.5 gpu_upload_mib=64.0 legacy_fallback_mib=0.0 cpu_visible_kept_mib=11.0 \
             shadow_bypassed_mib=10.0 write_watch_skipped=5 veh_promotions=7 promoted_mib=12.0 promoted_copies=13 taken_skips=14 taken_skipped_mib=15.0 upload_mib=2.0 shadow_refresh_skipped=4 mirror_skipped=6 strict_faults=8 \
             live=9 retiring=10"
        );
    }

    #[test]
    fn every_class_round_trips_through_the_bridge_on_the_wine_device() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Direct3D12::D3D12CreateDevice;
        let _g = global();
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }
            .expect("a D3D12 device under the test runner");
        let va = ReverseVa::on_device(&device.unwrap());
        eprintln!(
            "gut_uma wine caps {:?} support {:?} low blocks {:?}",
            va.caps(),
            reverse_va::support(),
            va.block_low_4gib()
        );
        let live_before = reverse_va::live();
        let window = (0x0D00_0000, 0x0300_0000);
        reverse_va::keep_out(window.0, window.1);
        let mut positioned = [0; 2];
        let mut low = 0;
        for size in [2 * MIN_ROUTED, 32 << 20] {
            for (chosen_mode, cpu_access) in [Mode::On, Mode::Filemap]
                .into_iter()
                .flat_map(|item| (0u8..4).map(move |index| (item, index)))
            {
                let Ok(routed) = route(chosen_mode, cpu_access, size, 256) else {
                    let earlier = counters().cpu_visible_kept_bytes;
                    assert_eq!(
                        place(
                            &va,
                            chosen_mode,
                            route(chosen_mode, cpu_access, size, 256),
                            size
                        ),
                        0
                    );
                    assert_eq!(counters().cpu_visible_kept_bytes - earlier, size);
                    assert!(cpu_access != 0 && (chosen_mode, cpu_access) != (Mode::Filemap, 2));
                    continue;
                };
                let passes = [
                    ("as routed", routed),
                    (
                        "without the 2^40 limit",
                        Request {
                            limit_40_bit: false,
                            ..routed
                        },
                    ),
                ];
                for (pass, (how, request)) in passes.into_iter().enumerate() {
                    let earlier = counters();
                    let location = place(&va, chosen_mode, Ok(request), size);
                    let later = counters();
                    if location == 0 {
                        let reason = va
                            .allocate(&request)
                            .err()
                            .map(|item| item.to_string())
                            .unwrap_or_default();
                        eprintln!(
                            "gut_uma wine {size:#x} cpu_access={cpu_access} {how}: left to the title's heap: {reason}"
                        );
                        assert_eq!(
                            later.legacy_fallback_bytes - earlier.legacy_fallback_bytes,
                            size
                        );
                        assert!(ranges().is_empty());
                        continue;
                    }
                    positioned[pass] += 1;
                    let holding_result =
                        holding(location, location + 1).expect("a served range is registered");
                    let pinned = holding_result
                        .pinned()
                        .expect("a served range holds its allocation");
                    let (backing, gpu) = (pinned.backing(), pinned.gpu_va());
                    eprintln!(
                        "gut_uma wine {size:#x} cpu_access={cpu_access} {how}: {backing:?} at {location:#x} gpu {gpu:#x}"
                    );
                    assert_eq!(location, gpu);
                    assert_eq!((holding_result.at, holding_result.size), (location, size));
                    assert!(
                        location + size <= window.0 || location >= window.0 + window.1,
                        "{location:#x} meets the kept-out window"
                    );
                    low += u32::from(location < reverse_va::LOW_4GIB);
                    assert!(!request.limit_40_bit || below_40_bit(location, size));
                    let served = served_class(backing);
                    let was = [
                        earlier.default_bytes,
                        earlier.filemap_bytes,
                        earlier.gpu_upload_bytes,
                        earlier.upload_bytes,
                    ][served];
                    assert_eq!(COUNTS[served].load(Relaxed), was + size);
                    assert_eq!(later.legacy_fallback_bytes, earlier.legacy_fallback_bytes);
                    match backing {
                        Backing::CommittedPin => {
                            assert_eq!(state(location), MEM_RESERVE);
                            assert!(noted(location) && card_only(location as usize, 64));
                        }
                        Backing::PinnedFileMapping => {
                            assert_eq!((chosen_mode, cpu_access), (Mode::Filemap, 2));
                            touch_b(location + 64);
                            assert_eq!(touch_a(location + 64), 0xD00D);
                            assert!(!card_only(location as usize, 64));
                        }
                        another => panic!("{another:?} served cpu_access={cpu_access}"),
                    }
                    assert!(
                        owns(location as usize, 1)
                            && without_owned(&[(location as usize, location as usize + 64)])
                                .is_empty()
                    );
                    assert!(holding_result.resource().is_some());
                    drop(holding_result);
                    assert!(release_at(location, u64::MAX, 0));
                    assert!(!owns(location as usize, 1));
                    retire(u64::MAX);
                    assert!(!noted(location) && ranges().is_empty());
                }
            }
        }
        eprintln!(
            "gut_uma wine: of 6, {} pinned as routed, {} without the 2^40 limit, {low} below 4 GiB",
            positioned[0], positioned[1]
        );
        assert!(
            positioned.iter().sum::<u32>() > 0,
            "nothing pinned on this device at all"
        );
        assert_eq!(low, 0, "a routed range pinned below 4 GiB");
        assert_eq!(reverse_va::live(), live_before);
    }

    #[test]
    fn every_gpu_only_size_up_to_128_mib_pins_k0_above_4gib_once_the_low_gpu_space_is_held() {
        let _g = global();
        let host = crate::host::host().expect("a software D3D12 device");
        let va = ReverseVa::on_device(&host.device);
        let (blocks, raw_bytes) = va.block_low_4gib();
        eprintln!(
            "gut_uma low blocks: {blocks} reserved buffers over {:#x} bytes",
            raw_bytes
        );
        let Some(first) = card_pin(&va, MIB, "every_gpu_only_size_up_to_128_mib") else {
            return;
        };
        assert!(release_at(first, 0, 0));
        retire(u64::MAX);
        let earlier = counters();
        let mut served = Vec::new();
        for mib in [1u64, 2, 4, 8, 16, 32, 42, 64, 96, 128, 1, 16, 42, 64] {
            let size = mib << 20;
            let location = pin(&va, Mode::On, 0, size);
            assert_ne!(location, 0, "{mib} MiB left to the title's heap");
            eprintln!("gut_uma gpu-only {mib} MiB pinned at {location:#x}");
            assert!(
                location >= reverse_va::LOW_4GIB,
                "{mib} MiB at {location:#x}"
            );
            let holding_result =
                holding(location, location + size).expect("a served range is registered");
            assert_eq!(
                holding_result
                    .pinned()
                    .map(|item| (item.backing(), item.gpu_va(), item.k0())),
                Some((Backing::CommittedPin, location, true))
            );
            assert_eq!(state(location), MEM_RESERVE);
            assert!(card_only(location as usize, size as usize));
            assert!(
                crate::watch::dirty_4k_spans(location as usize, size as usize, 0).is_some(),
                "{mib} MiB at {location:#x} is not write-watched"
            );
            served.push((location, size));
        }
        let later = counters();
        assert_eq!(later.legacy_fallback_bytes, earlier.legacy_fallback_bytes);
        assert_eq!(
            later.default_bytes - earlier.default_bytes,
            served.iter().map(|&(_, size)| size).sum::<u64>()
        );
        for (location, _) in served {
            assert!(release_at(location, 0, 0));
        }
        retire(u64::MAX);
    }

    fn watched(size: u64) -> u64 {
        const MEM_WRITE_WATCH: u32 = 0x0020_0000;
        let location = unsafe {
            VirtualAlloc(
                ptr::null(),
                size as usize,
                MEM_RESERVE | MEM_WRITE_WATCH,
                PAGE_NOACCESS,
            )
        } as u64;
        assert_ne!(location, 0);
        location
    }

    #[test]
    fn a_promoted_range_copies_only_the_pages_written_since_its_last_copy() {
        let _g = global();
        install(Mode::On);
        let page = crate::watch::PAGE as u64;
        for (size, displacement) in [(50 << 16, 0x20), (3 << 16, 0)] {
            let location = watched(size);
            let gate = SPAN_TABLE.note(location, location + size).unwrap();
            insert(entry(location, size, Some(gate), None));
            let created = counters().promoted_copies;
            touch_b(location + displacement);
            assert!(SPAN_TABLE.demoted(gate));
            for (origin, length) in [
                (location + 0x100, 0),
                (location, size),
                (location + displacement, size - displacement),
            ] {
                let duplicate =
                    crate::shadow::find(origin, length).expect("a copy of the promoted range");
                assert_eq!(duplicate.span(), (location, size));
                let requested = if length == 0 {
                    location + size - origin
                } else {
                    length
                };
                duplicate.update(origin as usize, requested as usize);
                let again = duplicate.update(origin as usize, requested as usize) as u64;
                assert!(
                    again < page,
                    "size {size:#x}: an unwritten ask at +{:#x} copied {again} bytes again",
                    origin - location
                );
                touch_b(location + size - 0x10);
                let stored = duplicate.update(origin as usize, requested as usize) as u64;
                assert!(
                    stored <= 2 * page,
                    "size {size:#x}: one written page copied {stored} bytes"
                );
                let exact = [(origin as usize, (origin + requested) as usize)];
                duplicate.take_exact(&exact);
                let (_, again, _) = duplicate.take_exact(&exact);
                assert!(
                    (again as u64) < page,
                    "size {size:#x}: an unwritten exact range at +{:#x} copied {again} bytes again",
                    origin - location
                );
                touch_b(location + size - 0x10);
                let (_, stored, _) = duplicate.take_exact(&exact);
                assert!(
                    stored as u64 <= 2 * page,
                    "size {size:#x}: one written page taken exactly copied {stored} bytes"
                );
            }
            assert!(Arc::ptr_eq(
                &existing_copy(location).unwrap(),
                &crate::shadow::find(location, size).unwrap()
            ));
            assert_eq!(counters().promoted_copies - created, 1);
            assert!(release_at(location, 0, 0));
            SPAN_TABLE.forget(gate);
            free(location);
        }
        retire(u64::MAX);
    }
}
