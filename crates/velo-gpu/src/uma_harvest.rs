//! Who touches the title memory of GPU-only buffers, by fault (`VELO_UMA_HARVEST=1`),
//! and whether its writes come inside a lock's write window (`VELO_WRITE_WINDOW_CHECK=1`).

use std::cell::Cell;
use std::env;
use std::fs::OpenOptions;
use std::hint;
use std::io::Write as _;
use std::mem;
use std::path::PathBuf;
use std::ptr;
use std::sync::Once;
use std::sync::atomic;
use std::sync::atomic::{
    AtomicU8, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
    fence,
};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::thread::Builder;
use std::time::Duration;

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, PAGE_READONLY,
    PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect, VirtualQuery,
};

use crate::slot_census::{NOT_TITLE, title_offset};

const PAGE: usize = 4096;
const RANGES: usize = 4096;
const RING: usize = 4096;
const SEEN: usize = 8192;
const PROBES: usize = 64;
const RESERVED: usize = usize::MAX;
const NO_FUNCTION: u64 = u64::MAX;
const CONTROL_TAG: u32 = 0xC0DE_0001;
const UNCOMMITTED: u32 = 0;
const PERIOD: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Mode {
    harvest: bool,
    window: bool,
}

impl Mode {
    fn from_switches(harvest: bool, window: bool) -> Option<Self> {
        (harvest || window).then_some(Self { harvest, window })
    }

    fn armed(self) -> u32 {
        if self.harvest {
            PAGE_NOACCESS
        } else {
            PAGE_READONLY
        }
    }
}

fn switch(name: &str) -> bool {
    env::var(name).is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true" | "yes"))
}

static MODE: OnceLock<Option<Mode>> = OnceLock::new();

fn mode() -> Option<Mode> {
    *MODE.get_or_init(|| {
        Mode::from_switches(
            switch("VELO_UMA_HARVEST"),
            switch("VELO_WRITE_WINDOW_CHECK"),
        )
    })
}

/// Whether `VELO_UMA_HARVEST` or `VELO_WRITE_WINDOW_CHECK` asked for the harvest (read once).
pub fn on() -> bool {
    mode().is_some()
}

struct Range {
    seq: AtomicU64,
    start: AtomicUsize,
    lo: AtomicUsize,
    hi: AtomicUsize,
    tag: AtomicU32,
    armed: AtomicU32,
    old: AtomicU32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct RangeSnap {
    start: usize,
    lo: usize,
    hi: usize,
    tag: u32,
    armed: u32,
    old: u32,
}

impl RangeSnap {
    fn live(&self) -> bool {
        !matches!(self.start, 0 | RESERVED)
    }

    fn covers(&self, location: usize) -> bool {
        self.live() && self.lo <= location && location < self.hi
    }
}

impl Range {
    #[allow(clippy::declare_interior_mutable_const)]
    const EMPTY: Self = Self {
        seq: AtomicU64::new(0),
        start: AtomicUsize::new(0),
        lo: AtomicUsize::new(0),
        hi: AtomicUsize::new(0),
        tag: AtomicU32::new(0),
        armed: AtomicU32::new(0),
        old: AtomicU32::new(0),
    };

    fn write(&self, change: impl FnOnce(&Self)) {
        self.seq.fetch_add(1, Relaxed);
        fence(Release);
        change(self);
        self.seq.fetch_add(1, Release);
    }

    fn fill(&self, range_snap: RangeSnap) {
        self.write(|r| {
            r.lo.store(range_snap.lo, Relaxed);
            r.hi.store(range_snap.hi, Relaxed);
            r.tag.store(range_snap.tag, Relaxed);
            r.armed.store(range_snap.armed, Relaxed);
            r.old.store(range_snap.old, Relaxed);
            r.start.store(range_snap.start, Relaxed);
        });
    }

    fn clear(&self) {
        self.write(|r| r.start.store(0, Relaxed));
    }

    fn snap(&self) -> RangeSnap {
        loop {
            let earlier = self.seq.load(Acquire);
            if earlier & 1 == 0 {
                let range_snap = RangeSnap {
                    start: self.start.load(Relaxed),
                    lo: self.lo.load(Relaxed),
                    hi: self.hi.load(Relaxed),
                    tag: self.tag.load(Relaxed),
                    armed: self.armed.load(Relaxed),
                    old: self.old.load(Relaxed),
                };
                fence(Acquire);
                if self.seq.load(Relaxed) == earlier {
                    return range_snap;
                }
            }
            hint::spin_loop();
        }
    }
}

struct Registry {
    ranges: [Range; RANGES],
    high: AtomicUsize,
}

static REGISTRY_LOCK: Mutex<()> = Mutex::new(());

fn registry_held() -> MutexGuard<'static, ()> {
    REGISTRY_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

impl Registry {
    const fn new() -> Self {
        Self {
            ranges: [Range::EMPTY; RANGES],
            high: AtomicUsize::new(0),
        }
    }

    fn insert(
        &self,
        begin: usize,
        low: usize,
        hi: usize,
        marker: u32,
        armed: u32,
        previous: u32,
    ) -> bool {
        for (index, span) in self.ranges.iter().enumerate() {
            if span
                .start
                .compare_exchange(0, RESERVED, AcqRel, Acquire)
                .is_ok()
            {
                self.high.fetch_max(index + 1, AcqRel);
                span.fill(RangeSnap {
                    start: begin,
                    lo: low,
                    hi,
                    tag: marker,
                    armed,
                    old: previous,
                });
                return true;
            }
        }
        false
    }

    fn live(&self) -> impl Iterator<Item = &Range> {
        self.ranges[..self.high.load(Acquire)]
            .iter()
            .filter(|r| !matches!(r.start.load(Acquire), 0 | RESERVED))
    }

    fn find(&self, location: usize) -> Option<RangeSnap> {
        self.ranges[..self.high.load(Acquire)]
            .iter()
            .map(Range::snap)
            .find(|item| item.covers(location))
    }

    fn starting(&self, begin: usize) -> Option<&Range> {
        self.live().find(|item| item.start.load(Acquire) == begin)
    }
}

struct Seen {
    rips: [AtomicU64; SEEN],
    tags: [AtomicU32; SEEN],
    state: [AtomicU8; SEEN],
    full: AtomicU64,
}

impl Seen {
    const fn new() -> Self {
        Self {
            rips: [const { AtomicU64::new(0) }; SEEN],
            tags: [const { AtomicU32::new(0) }; SEEN],
            state: [const { AtomicU8::new(0) }; SEEN],
            full: AtomicU64::new(0),
        }
    }

    fn first(&self, rip: u64, marker: u32) -> bool {
        let digest =
            (rip ^ u64::from(marker).rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32;
        for probe in 0..PROBES {
            let i = (digest as usize + probe) % SEEN;
            loop {
                match self.state[i].load(Acquire) {
                    0 => {
                        if self.state[i]
                            .compare_exchange(0, 1, AcqRel, Acquire)
                            .is_ok()
                        {
                            self.rips[i].store(rip, Relaxed);
                            self.tags[i].store(marker, Relaxed);
                            self.state[i].store(2, Release);
                            return true;
                        }
                    }
                    1 => hint::spin_loop(),
                    _ => break,
                }
            }
            if self.rips[i].load(Relaxed) == rip && self.tags[i].load(Relaxed) == marker {
                return false;
            }
        }
        self.full.fetch_add(1, Relaxed);
        false
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Fault {
    rip: u64,
    func: u64,
    offset: u64,
    tag: u32,
    write: bool,
    window: bool,
    first: bool,
}

impl Fault {
    fn packed(&self) -> u64 {
        u64::from(self.tag)
            | u64::from(self.write) << 32
            | u64::from(self.window) << 33
            | u64::from(self.first) << 34
    }

    fn unpacked(rip: u64, function: u64, displacement: u64, packed: u64) -> Self {
        Self {
            rip,
            func: function,
            offset: displacement,
            tag: packed as u32,
            write: packed >> 32 & 1 != 0,
            window: packed >> 33 & 1 != 0,
            first: packed >> 34 & 1 != 0,
        }
    }

    fn json(&self) -> String {
        let function = if self.func == NO_FUNCTION {
            "null".to_string()
        } else {
            offset_json(self.func)
        };
        format!(
            "{{\"rip_rva\":{},\"func_rva\":{},\"is_write\":{},\"fault_offset\":{},\"alloc_tag\":\"{:#010x}\",\"bind\":\"{:#x}\",\"mem_flags\":\"{:#x}\",\"open_window\":{},\"first\":{},\"control\":{}}}",
            offset_json(self.rip),
            function,
            self.write,
            self.offset,
            self.tag,
            self.tag >> 16,
            self.tag & 0xffff,
            self.window,
            self.first,
            self.tag == CONTROL_TAG,
        )
    }
}

fn offset_json(displacement: u64) -> String {
    if displacement & NOT_TITLE == 0 {
        format!("\"{displacement:#x}\"")
    } else {
        format!("\"outside:{:#x}\"", displacement & (NOT_TITLE - 1))
    }
}

struct Slot {
    seq: AtomicU64,
    rip: AtomicU64,
    func: AtomicU64,
    offset: AtomicU64,
    packed: AtomicU64,
}

impl Slot {
    #[allow(clippy::declare_interior_mutable_const)]
    const EMPTY: Self = Self {
        seq: AtomicU64::new(0),
        rip: AtomicU64::new(0),
        func: AtomicU64::new(0),
        offset: AtomicU64::new(0),
        packed: AtomicU64::new(0),
    };
}

struct Ring {
    slots: [Slot; RING],
    head: AtomicU64,
    read: AtomicU64,
    dropped: AtomicU64,
}

impl Ring {
    const fn new() -> Self {
        Self {
            slots: [Slot::EMPTY; RING],
            head: AtomicU64::new(0),
            read: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    fn push(&self, fault: Fault) {
        let add = self.head.fetch_add(1, AcqRel);
        let slot = &self.slots[add as usize % RING];
        slot.seq.store(0, Release);
        slot.rip.store(fault.rip, Relaxed);
        slot.func.store(fault.func, Relaxed);
        slot.offset.store(fault.offset, Relaxed);
        slot.packed.store(fault.packed(), Relaxed);
        slot.seq.store(add + 1, Release);
    }

    fn drain(&self, faults: &mut Vec<Fault>) {
        let head = self.head.load(Acquire);
        let mut load_result = self.read.load(Relaxed);
        if head - load_result > RING as u64 {
            self.dropped
                .fetch_add(head - load_result - RING as u64, Relaxed);
            load_result = head - RING as u64;
        }
        while load_result < head {
            let slot = &self.slots[load_result as usize % RING];
            let sequence = slot.seq.load(Acquire);
            if sequence < load_result + 1 {
                break;
            }
            let unpacked_result = Fault::unpacked(
                slot.rip.load(Relaxed),
                slot.func.load(Relaxed),
                slot.offset.load(Relaxed),
                slot.packed.load(Relaxed),
            );
            atomic::fence(Acquire);
            if sequence == load_result + 1 && slot.seq.load(Relaxed) == load_result + 1 {
                faults.push(unpacked_result);
            } else {
                self.dropped.fetch_add(1, Relaxed);
            }
            load_result += 1;
        }
        self.read.store(load_result, Relaxed);
    }
}

static REGISTRY: Registry = Registry::new();
static SEEN_FAULTS: Seen = Seen::new();
static FAULTS: Ring = Ring::new();
static CONTROL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static STARTED: OnceLock<()> = OnceLock::new();
static FLUSHING: Mutex<()> = Mutex::new(());

thread_local! {
    static WINDOWS: Cell<u32> = const { Cell::new(0) };
}

pub(crate) fn window_opened() {
    WINDOWS.with(|w| w.set(w.get().saturating_add(1)));
}

fn close_window() {
    WINDOWS.with(|w| w.set(w.get().saturating_sub(1)));
}

fn window_open() -> bool {
    WINDOWS.try_with(|w| w.get() > 0).unwrap_or(false)
}

/// Whether a lock's write window is open on this thread.
pub fn has_open_window() -> bool {
    window_open()
}

/// A write window over `[at, at + len)` closed on this thread (an unlock).
pub fn window_closed(location: usize, length: usize) {
    close_in(&REGISTRY, mode(), location, length);
}

fn close_in(register: &Registry, chosen_mode: Option<Mode>, location: usize, length: usize) {
    let Some(chosen_mode) = chosen_mode else {
        return;
    };
    close_window();
    if chosen_mode.window {
        rearm(register, location, length);
    }
}

/// The title published `ranges` as final in one call (the pager write-back `0x50f75c0`): with the window check on every
/// tracked page of every range is armed again; no lock opened a window for them, so no window on this thread closes.
pub fn ranges_published(spans: &[(usize, usize)]) {
    publish_in(&REGISTRY, mode(), spans);
}

fn publish_in(register: &Registry, chosen_mode: Option<Mode>, spans: &[(usize, usize)]) {
    if chosen_mode.is_some_and(|this_mode| this_mode.window) {
        for &(location, length) in spans {
            rearm(register, location, length);
        }
    }
}

fn protect(location: usize, length: usize, protection: u32) -> Option<u32> {
    let mut previous = 0;
    (unsafe { VirtualProtect(location as *const _, length, protection, &mut previous) } != 0)
        .then_some(previous)
}

fn protection(location: usize) -> Option<u32> {
    let mut information: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
    let n = unsafe {
        VirtualQuery(
            location as *const _,
            &mut information,
            size_of_val(&information),
        )
    };
    (n != 0 && information.State == MEM_COMMIT).then_some(information.Protect)
}

fn full_pages(begin: usize, length: usize) -> Option<(usize, usize)> {
    let low = begin.checked_add(PAGE - 1)? & !(PAGE - 1);
    let high = begin.checked_add(length)? & !(PAGE - 1);
    (low < high).then_some((low, high))
}

fn read_write(protection: u32) -> bool {
    protection & 0xff == PAGE_READWRITE
}

fn track_in(
    register: &Registry,
    chosen_mode: Mode,
    begin: usize,
    length: usize,
    marker: u32,
) -> bool {
    let Some((low, high)) = full_pages(begin, length) else {
        return false;
    };
    let _held = registry_held();
    let Some(previous) = protection(low).filter(|&item| read_write(item)) else {
        return false;
    };
    let armed = chosen_mode.armed();
    if !register.insert(begin, low, high, marker, armed, previous) {
        return false;
    }
    if protect(low, high - low, armed).is_none() {
        if let Some(r) = register.starting(begin) {
            r.clear();
        }
        return false;
    }
    true
}

fn register_in(register: &Registry, location: usize, length: usize, marker: u32) -> bool {
    let Some(finish) = location.checked_add(length).filter(|_| length > 0) else {
        return false;
    };
    let Some(high) = finish.checked_add(PAGE - 1).map(|item| item & !(PAGE - 1)) else {
        return false;
    };
    let _held = registry_held();
    register.insert(
        location,
        location & !(PAGE - 1),
        high,
        marker,
        UNCOMMITTED,
        UNCOMMITTED,
    )
}

fn untrack_in(register: &Registry, begin: usize) -> bool {
    let _held = registry_held();
    let Some(r) = register.starting(begin) else {
        return false;
    };
    let (low, high) = (r.lo.load(Relaxed), r.hi.load(Relaxed));
    if r.armed.load(Relaxed) != UNCOMMITTED {
        protect(low, high - low, r.old.load(Relaxed));
    }
    r.clear();
    true
}

fn rearm(register: &Registry, location: usize, length: usize) {
    let _held = registry_held();
    let origin = location & !(PAGE - 1);
    let destination = location
        .saturating_add(length.max(1))
        .saturating_add(PAGE - 1)
        & !(PAGE - 1);
    for item in register
        .live()
        .filter(|item| item.armed.load(Relaxed) != UNCOMMITTED)
    {
        let low = item.lo.load(Relaxed).max(origin);
        let high = item.hi.load(Relaxed).min(destination);
        if low < high {
            protect(low, high - low, item.armed.load(Relaxed));
        }
    }
}

/// Records every CPU touch of `[at, at + len)`, a reserve-only range with no pages behind it
/// (`crate::reverse_va` GPU-only pins at `CPU_VA == GPU_VA`): the fault is noted and passed on, never resumed here.
pub fn register_range(location: usize, length: usize, marker: u32) -> bool {
    if !on() {
        return false;
    }
    start();
    register_in(&REGISTRY, location, length, marker)
}

/// Stops recording the range [`register_range`] took at `at`.
pub fn unregister_range(location: usize) -> bool {
    on() && untrack_in(&REGISTRY, location)
}

pub(crate) fn taken(location: usize, length: usize, marker: u32) {
    let Some(chosen_mode) = mode() else { return };
    start();
    track_in(&REGISTRY, chosen_mode, location, length, marker);
}

pub(crate) fn untaken(location: usize) {
    if on() {
        untrack_in(&REGISTRY, location);
    }
}

fn function_of(rip: u64) -> u64 {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlLookupFunctionEntry;
    let mut base = 0u64;
    let record = unsafe { RtlLookupFunctionEntry(rip, &mut base, ptr::null_mut()) };
    if record.is_null() {
        return NO_FUNCTION;
    }
    let begin = unsafe { (*record).BeginAddress };
    title_offset((base + u64::from(begin)) as usize)
}

fn note(range_snap: &RangeSnap, location: usize, rip: u64, write: bool) {
    let rip_image_offset = title_offset(rip as usize);
    let marker = range_snap.tag;
    let window = window_open();
    if marker == CONTROL_TAG {
        CONTROL[usize::from(window)].fetch_add(1, AcqRel);
    }
    FAULTS.push(Fault {
        rip: rip_image_offset,
        func: function_of(rip),
        offset: location.wrapping_sub(range_snap.start) as u64,
        tag: marker,
        write,
        window,
        first: SEEN_FAULTS.first(rip_image_offset, marker),
    });
}

fn install() {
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
        let location = r.ExceptionInformation[1];
        let Some(span) = REGISTRY.find(location) else {
            return EXCEPTION_CONTINUE_SEARCH;
        };
        let page = location & !(PAGE - 1);
        let armed = span.armed;
        if armed == UNCOMMITTED {
            let rip = unsafe { (*(*exception_pointers).ContextRecord).Rip };
            note(&span, location, rip, r.ExceptionInformation[0] != 0);
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let previous = span.old;
        let Some(was) = protect(page, PAGE, previous) else {
            return EXCEPTION_CONTINUE_SEARCH;
        };
        if was == previous {
            return if read_write(previous) {
                EXCEPTION_CONTINUE_EXECUTION
            } else {
                EXCEPTION_CONTINUE_SEARCH
            };
        }
        if was != armed {
            protect(page, PAGE, was);
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let rip = unsafe { (*(*exception_pointers).ContextRecord).Rip };
        note(&span, location, rip, r.ExceptionInformation[0] != 0);
        EXCEPTION_CONTINUE_EXECUTION
    }
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_fault));
    });
}

fn control(chosen_mode: Mode) -> bool {
    install();
    let page = unsafe { VirtualAlloc(ptr::null(), PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }
        as usize;
    if page == 0 {
        return false;
    }
    let retained = WINDOWS.with(|w| w.replace(0));
    let earlier = [CONTROL[0].load(Acquire), CONTROL[1].load(Acquire)];
    let tracked = track_in(&REGISTRY, chosen_mode, page, PAGE, CONTROL_TAG);
    if tracked {
        unsafe { ptr::write_volatile((page + 8) as *mut u8, 1) };
        window_opened();
        rearm(&REGISTRY, page, PAGE);
        unsafe { ptr::write_volatile((page + 16) as *mut u8, 2) };
        close_window();
        untrack_in(&REGISTRY, page);
    }
    WINDOWS.with(|w| w.set(retained));
    let later = [CONTROL[0].load(Acquire), CONTROL[1].load(Acquire)];
    unsafe { VirtualFree(page as *mut _, 0, MEM_RELEASE) };
    tracked && later[0] - earlier[0] == 1 && later[1] - earlier[1] == 1
}

fn out_path() -> PathBuf {
    if let Some(p) = env::var_os("VELO_UMA_HARVEST_OUT").filter(|item| !item.is_empty()) {
        return PathBuf::from(p);
    }
    env::var_os("VELO_DATA_DIR")
        .filter(|item| !item.is_empty())
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("uma_harvest.jsonl")
}

fn flush() {
    let _flushing = FLUSHING.lock().unwrap_or_else(|error| error.into_inner());
    let mut faults = Vec::new();
    FAULTS.drain(&mut faults);
    for f in faults
        .iter()
        .filter(|fault| fault.first && fault.tag != CONTROL_TAG)
    {
        tracing::info!(
            rip_rva = %offset_json(f.rip),
            write = f.write,
            alloc_tag = format_args!("{:#010x}", f.tag),
            open_window = f.window,
            "uma harvest: first touch of a GPU-only buffer from this site"
        );
    }
    if faults.is_empty() {
        return;
    }
    let contents: String = faults.iter().map(|fault| fault.json() + "\n").collect();
    let path = out_path();
    let stored = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut file| file.write_all(contents.as_bytes()));
    if stored.is_err() {
        tracing::warn!(path = %path.display(), "uma harvest: could not write");
    }
}

/// Installs the fault handler, runs its positive control and starts the flusher, when asked for.
pub fn start() {
    let Some(mode) = mode() else { return };
    STARTED.get_or_init(|| {
        let passed = control(mode);
        if passed {
            tracing::info!(
                harvest = mode.harvest,
                window_check = mode.window,
                "uma harvest: on, control passed"
            );
        } else {
            tracing::warn!(
                harvest = mode.harvest,
                window_check = mode.window,
                "uma harvest: control FAILED"
            );
        }
        let _ = Builder::new().name("uma harvest".into()).spawn(|| {
            loop {
                thread::sleep(PERIOD);
                flush();
            }
        });
    });
}

/// Appends what is left to `uma_harvest.jsonl`, when the harvest ran.
pub fn finish() {
    if STARTED.get().is_some() {
        flush();
        tracing::info!(
            faults = FAULTS.head.load(Relaxed),
            dropped = FAULTS.dropped.load(Relaxed),
            seen_full = SEEN_FAULTS.full.load(Relaxed),
            tracked = REGISTRY.live().count(),
            "uma harvest: written"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn a_fault_finds_its_range_only_on_the_full_pages_it_covers() {
        static REG: Registry = Registry::new();
        assert_eq!(full_pages(0x1_0010, 0x3000), Some((0x1_1000, 0x1_3000)));
        assert_eq!(full_pages(0x1_0010, 0x1000), None);
        assert!(REG.insert(
            0x1_0010,
            0x1_1000,
            0x1_3000,
            7,
            PAGE_READONLY,
            PAGE_READWRITE
        ));
        assert!(REG.insert(
            0x8_0000,
            0x8_0000,
            0x8_1000,
            9,
            PAGE_NOACCESS,
            PAGE_READWRITE
        ));
        assert!(REG.find(0x1_0fff).is_none());
        assert_eq!(REG.find(0x1_1000).map(|r| r.tag), Some(7));
        assert_eq!(REG.find(0x1_2fff).map(|r| r.tag), Some(7));
        assert!(REG.find(0x1_3000).is_none());
        assert!(read_write(PAGE_READWRITE | 0x400));
        assert!(!read_write(PAGE_READONLY));
        assert!(!read_write(PAGE_NOACCESS));
        assert_eq!(REG.find(0x8_0abc).map(|r| r.tag), Some(9));
        REG.starting(0x1_0010).unwrap().clear();
        assert!(REG.find(0x1_1000).is_none());
        assert!(REG.insert(
            0x2_0000,
            0x2_0000,
            0x2_2000,
            11,
            PAGE_READONLY,
            PAGE_READWRITE
        ));
        assert_eq!(REG.find(0x2_1000).map(|r| r.tag), Some(11));
        assert_eq!(REG.live().count(), 2);
    }

    #[test]
    fn each_site_and_allocation_kind_is_first_only_once() {
        static SEEN_HERE: Seen = Seen::new();
        assert!(SEEN_HERE.first(0x4e_8abe, 0x80_0001));
        assert!(!SEEN_HERE.first(0x4e_8abe, 0x80_0001));
        assert!(SEEN_HERE.first(0x4e_8abe, 0x80_0002));
        assert!(SEEN_HERE.first(NOT_TITLE | 0x1234, 0x80_0001));
        assert!(!SEEN_HERE.first(NOT_TITLE | 0x1234, 0x80_0001));
        assert_eq!(SEEN_HERE.full.load(Relaxed), 0);
    }

    #[test]
    fn windows_nest_per_thread_and_extra_closes_do_not_underflow() {
        assert!(!window_open());
        window_opened();
        window_opened();
        close_window();
        assert!(window_open());
        assert!(!std::thread::spawn(window_open).join().unwrap());
        close_window();
        assert!(!window_open());
        close_window();
        window_opened();
        assert!(window_open());
        close_window();
        assert!(!window_open());
    }

    #[test]
    fn the_ring_hands_back_faults_in_order_and_counts_what_it_lost() {
        static R: Ring = Ring::new();
        let fault = |number: u64| Fault {
            rip: number,
            func: NO_FUNCTION,
            offset: number * 8,
            tag: 3,
            write: number % 2 == 0,
            window: false,
            first: number == 0,
        };
        for index in 0..3 {
            R.push(fault(index));
        }
        let mut output = Vec::new();
        R.drain(&mut output);
        assert_eq!(output, (0..3).map(fault).collect::<Vec<_>>());
        for index in 0..RING as u64 + 5 {
            R.push(fault(index));
        }
        output.clear();
        R.drain(&mut output);
        assert_eq!(output.len(), RING);
        assert_eq!(output[0], fault(5));
        assert_eq!(R.dropped.load(Relaxed), 5);
        assert!(output[0].json().contains("\"fault_offset\":40"));
        assert!(output[0].json().contains("\"func_rva\":null"));
    }

    fn committed_page() -> usize {
        let page =
            unsafe { VirtualAlloc(ptr::null(), PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }
                as usize;
        assert_ne!(page, 0);
        page
    }

    fn protections(pages: [usize; 3]) -> [Option<u32>; 3] {
        pages.map(|page| protection(page).map(|item| item & 0xff))
    }

    #[test]
    fn a_pager_publish_arms_every_range_again_only_when_the_check_is_on_and_leaves_lock_windows_open()
     {
        static REG: Registry = Registry::new();
        let window = Mode {
            harvest: false,
            window: true,
        };
        let pages = [committed_page(), committed_page(), committed_page()];
        for &item in &pages[..2] {
            assert!(track_in(&REG, window, item, PAGE, 0x50F7_0001));
        }
        let promote = || {
            for &item in &pages[..2] {
                assert!(protect(item, PAGE, PAGE_READWRITE).is_some());
            }
        };
        let published = [(pages[0], PAGE), (pages[1] + 100, 8), (pages[2], PAGE)];
        let retained = WINDOWS.with(|w| w.replace(0));

        promote();
        window_opened();
        window_opened();
        publish_in(&REG, None, &published);
        assert_eq!(protections(pages), [Some(PAGE_READWRITE); 3]);
        assert_eq!(WINDOWS.with(Cell::get), 2);

        publish_in(&REG, Some(window), &published);
        assert_eq!(
            protections(pages),
            [
                Some(PAGE_READONLY),
                Some(PAGE_READONLY),
                Some(PAGE_READWRITE)
            ]
        );
        assert_eq!(WINDOWS.with(Cell::get), 2);

        promote();
        publish_in(
            &REG,
            Some(Mode {
                harvest: true,
                window: false,
            }),
            &published,
        );
        assert_eq!(protections(pages), [Some(PAGE_READWRITE); 3]);
        assert_eq!(WINDOWS.with(Cell::get), 2);

        WINDOWS.with(|w| w.set(retained));
        for page in pages {
            untrack_in(&REG, page);
            unsafe { VirtualFree(page as *mut _, 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn a_touch_of_a_reserve_only_range_is_noted_and_passed_on_and_an_unregistered_one_is_not() {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
            EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
        };
        const TAG: u32 = 0x0EED_0001;
        static TARGET: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn commit_last(exception_pointers: *mut EXCEPTION_POINTERS) -> i32 {
            let r = unsafe { &*(*exception_pointers).ExceptionRecord };
            let base = TARGET.load(Acquire);
            let location = if r.NumberParameters >= 2 {
                r.ExceptionInformation[1]
            } else {
                0
            };
            if base == 0 || location < base || location >= base + 2 * PAGE {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let page = location & !(PAGE - 1);
            if unsafe { VirtualAlloc(page as *const _, PAGE, MEM_COMMIT, PAGE_READWRITE) }.is_null()
            {
                EXCEPTION_CONTINUE_SEARCH
            } else {
                EXCEPTION_CONTINUE_EXECUTION
            }
        }
        let noted = || {
            FAULTS
                .slots
                .iter()
                .filter(|slot| {
                    slot.seq.load(Acquire) != 0 && slot.packed.load(Relaxed) as u32 == TAG
                })
                .map(|slot| {
                    Fault::unpacked(
                        slot.rip.load(Relaxed),
                        slot.func.load(Relaxed),
                        slot.offset.load(Relaxed),
                        slot.packed.load(Relaxed),
                    )
                })
                .collect::<Vec<_>>()
        };
        install();
        let base =
            unsafe { VirtualAlloc(ptr::null(), 2 * PAGE, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(base, 0);
        TARGET.store(base, Release);
        let latest = unsafe { AddVectoredExceptionHandler(0, Some(commit_last)) };
        assert!(!latest.is_null());
        assert!(register_in(&REGISTRY, base + PAGE, PAGE, TAG));
        assert!(!register_in(&REGISTRY, base, 0, TAG));
        rearm(&REGISTRY, base, 2 * PAGE);
        assert!(noted().is_empty());

        unsafe { ptr::write_volatile((base + 24) as *mut u8, 1) };
        assert!(
            noted().is_empty(),
            "a page nobody registered is not the harvest's"
        );
        unsafe { ptr::write_volatile((base + PAGE + 24) as *mut u8, 2) };
        let table_rows = noted();
        assert_eq!(table_rows.len(), 1, "{table_rows:?}");
        assert!(
            table_rows[0].write && table_rows[0].offset == 24 && table_rows[0].func != NO_FUNCTION,
            "{table_rows:?}"
        );
        assert_eq!(
            unsafe {
                [
                    ptr::read_volatile((base + 24) as *const u8),
                    ptr::read_volatile((base + PAGE + 24) as *const u8),
                ]
            },
            [1, 2]
        );

        assert!(untrack_in(&REGISTRY, base + PAGE));
        assert!(REGISTRY.find(base + PAGE + 24).is_none());
        TARGET.store(0, Release);
        unsafe {
            RemoveVectoredExceptionHandler(latest);
            VirtualFree(base as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn an_unannounced_write_is_caught_and_an_announced_one_is_not_mistaken_for_it() {
        assert!(control(Mode {
            harvest: false,
            window: true
        }));
        assert!(control(Mode {
            harvest: true,
            window: false
        }));
        let mut output = Vec::new();
        FAULTS.drain(&mut output);
        let control_rows: Vec<_> = output
            .iter()
            .filter(|this_output| this_output.tag == CONTROL_TAG)
            .collect();
        assert_eq!(control_rows.len(), 4);
        assert!(
            control_rows
                .iter()
                .all(|control_row| control_row.write && control_row.func != NO_FUNCTION),
            "{control_rows:?}"
        );
        assert_eq!(
            control_rows
                .iter()
                .map(|control_row| (control_row.offset, control_row.window))
                .collect::<Vec<_>>(),
            [(8, false), (16, true), (8, false), (16, true)]
        );
    }

    #[test]
    fn a_write_back_inside_a_lock_window_keeps_the_window_open_until_the_unlock() {
        const TAG: u32 = 0x4E4B_0001;
        let window = Mode {
            harvest: false,
            window: true,
        };
        let noted = || {
            let mut table_rows: Vec<_> = FAULTS
                .slots
                .iter()
                .filter(|slot| {
                    slot.seq.load(Acquire) != 0 && slot.packed.load(Relaxed) as u32 == TAG
                })
                .map(|slot| {
                    Fault::unpacked(
                        slot.rip.load(Relaxed),
                        slot.func.load(Relaxed),
                        slot.offset.load(Relaxed),
                        slot.packed.load(Relaxed),
                    )
                })
                .map(|item| (item.offset, item.window))
                .collect();
            table_rows.sort_unstable();
            table_rows
        };
        install();
        let page = committed_page();
        let retained = WINDOWS.with(|w| w.replace(0));
        assert!(track_in(&REGISTRY, window, page, PAGE, TAG));

        window_opened();
        unsafe { ptr::write_volatile((page + 8) as *mut u8, 1) };
        publish_in(&REGISTRY, Some(window), &[(page + 0x40, 0x80)]);
        assert!(has_open_window());
        assert_eq!(
            protection(page).map(|item| item & 0xff),
            Some(PAGE_READONLY)
        );
        unsafe { ptr::write_volatile((page + 16) as *mut u8, 2) };
        assert!(has_open_window());
        close_in(&REGISTRY, Some(window), page, PAGE);
        assert!(!has_open_window());
        unsafe { ptr::write_volatile((page + 24) as *mut u8, 3) };

        assert_eq!(noted(), [(8, true), (16, true), (24, false)]);
        assert!(untrack_in(&REGISTRY, page));
        WINDOWS.with(|w| w.set(retained));
        unsafe { VirtualFree(page as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn a_lookup_waits_out_a_range_being_rewritten_and_never_hands_it_back_half_done() {
        static REG: Registry = Registry::new();
        const OLD: usize = 0x10_0000;
        const NEW: usize = 0x20_0000;
        assert!(REG.insert(OLD, OLD, OLD + PAGE, 1, UNCOMMITTED, UNCOMMITTED));
        let starting_result = REG.starting(OLD).unwrap();
        starting_result.seq.fetch_add(1, Relaxed);
        fence(Release);
        starting_result.tag.store(2, Relaxed);
        let asking = std::sync::atomic::AtomicBool::new(false);
        let visited = std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                asking.store(true, Release);
                REG.find(OLD + 8)
            });
            while !asking.load(Acquire) {
                std::hint::spin_loop();
            }
            std::thread::sleep(Duration::from_millis(50));
            starting_result.lo.store(NEW, Relaxed);
            starting_result.hi.store(NEW + PAGE, Relaxed);
            starting_result.start.store(NEW, Relaxed);
            starting_result.seq.fetch_add(1, Release);
            reader.join().unwrap()
        });
        assert_eq!(visited, None);
        assert_eq!(
            REG.find(NEW + 8),
            Some(RangeSnap {
                start: NEW,
                lo: NEW,
                hi: NEW + PAGE,
                tag: 2,
                armed: UNCOMMITTED,
                old: UNCOMMITTED
            })
        );
    }

    #[test]
    fn a_snapshot_of_a_range_rewritten_over_and_over_is_always_one_whole_version() {
        const WRITES: usize = 500_000;
        let span = Range::EMPTY;
        let versions = [
            RangeSnap {
                start: 0x10_0010,
                lo: 0x10_1000,
                hi: 0x10_3000,
                tag: 0xA,
                armed: PAGE_READONLY,
                old: PAGE_READWRITE,
            },
            RangeSnap {
                start: 0x70_0000,
                lo: 0x70_0000,
                hi: 0x70_8000,
                tag: 0xB,
                armed: UNCOMMITTED,
                old: UNCOMMITTED,
            },
        ];
        span.fill(versions[0]);
        let finished = std::sync::atomic::AtomicBool::new(false);
        let torn = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while !finished.load(Acquire) {
                        if !versions.contains(&span.snap()) {
                            torn.fetch_add(1, Relaxed);
                        }
                    }
                });
            }
            for index in 0..WRITES {
                span.fill(versions[index % 2]);
            }
            finished.store(true, Release);
        });
        assert_eq!(torn.load(Relaxed), 0);
        assert_eq!(span.seq.load(Relaxed), 2 * (WRITES as u64 + 1));
    }

    #[test]
    fn concurrent_tracking_rearming_and_lookups_never_tear_a_range_or_leave_an_untracked_page_armed()
     {
        static REG: Registry = Registry::new();
        const OWNERS: usize = 3;
        const PAGES: usize = 4;
        const ROUNDS: usize = 600;
        const FLIPPERS: usize = 2;
        const FLIPS: usize = 200_000;
        let window = Mode {
            harvest: false,
            window: true,
        };
        let span = OWNERS * PAGES * PAGE;
        let lookups = OWNERS * PAGES + 2 * FLIPPERS;
        let base =
            unsafe { VirtualAlloc(ptr::null(), span, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }
                as usize;
        assert_ne!(base, 0);
        let tracked_tag = |begin: usize| ((begin >> 12) as u32) << 1;
        let registered_tag = |begin: usize| tracked_tag(begin) | 1;
        let entire = |range_snap: &RangeSnap| {
            let shaped = range_snap.start % PAGE == 0
                && (base..base + lookups * PAGE).contains(&range_snap.start)
                && range_snap.lo == range_snap.start
                && range_snap.hi == range_snap.start + PAGE;
            let tracked = range_snap.armed == PAGE_READONLY
                && range_snap.tag == tracked_tag(range_snap.start)
                && read_write(range_snap.old);
            let registered = range_snap.armed == UNCOMMITTED
                && range_snap.tag == registered_tag(range_snap.start)
                && range_snap.old == UNCOMMITTED;
            shaped && (tracked || registered)
        };
        let finished = std::sync::atomic::AtomicBool::new(false);
        let torn = AtomicUsize::new(0);
        let looked = AtomicUsize::new(0);
        let downgraded = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    while !finished.load(Acquire) {
                        rearm(&REG, base, span);
                    }
                });
            }
            for reader in 0..6 {
                let (finished, torn, looked, entire) = (&finished, &torn, &looked, &entire);
                scope.spawn(move || {
                    let mut this_reader = reader;
                    while !finished.load(Acquire) {
                        let location =
                            base + (this_reader % lookups) * PAGE + (this_reader * 40) % PAGE;
                        if let Some(register) = REG.find(location) {
                            looked.fetch_add(1, Relaxed);
                            if !entire(&register) || !(register.lo..register.hi).contains(&location)
                            {
                                torn.fetch_add(1, Relaxed);
                            }
                        }
                        this_reader += 1;
                    }
                });
            }
            let flippers = (0..FLIPPERS).map(|flipper| {
                scope.spawn(move || {
                    let pages = [0, 1].map(|item| base + span + (2 * flipper + item) * PAGE);
                    for index in 0..FLIPS {
                        let page = pages[index % 2];
                        assert!(register_in(&REG, page, PAGE, registered_tag(page)));
                        assert!(untrack_in(&REG, page));
                    }
                })
            });
            let owners: Vec<_> = (0..OWNERS)
                .map(|holder| {
                    let downgraded = &downgraded;
                    scope.spawn(move || {
                        let pages: Vec<usize> = (0..PAGES)
                            .map(|index| base + (holder * PAGES + index) * PAGE)
                            .collect();
                        for _ in 0..ROUNDS {
                            for &page in &pages {
                                if !track_in(&REG, window, page, PAGE, tracked_tag(page)) {
                                    downgraded.fetch_add(1, Relaxed);
                                    protect(page, PAGE, PAGE_READWRITE);
                                    continue;
                                }
                                assert!(untrack_in(&REG, page));
                                if !protection(page).is_some_and(read_write) {
                                    downgraded.fetch_add(1, Relaxed);
                                }
                                assert!(register_in(&REG, page, PAGE, registered_tag(page)));
                                assert!(untrack_in(&REG, page));
                            }
                        }
                    })
                })
                .chain(flippers)
                .collect();
            let joined: Vec<_> = owners
                .into_iter()
                .map(|this_owner| this_owner.join())
                .collect();
            finished.store(true, Release);
            for item in joined {
                if let Err(panic) = item {
                    std::panic::resume_unwind(panic);
                }
            }
        });
        let stale: Vec<_> = (0..OWNERS * PAGES)
            .map(|index| base + index * PAGE)
            .filter(|&item| !protection(item).is_some_and(read_write))
            .collect();
        assert_eq!(REG.live().count(), 0);
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
        assert!(looked.load(Relaxed) > 0);
        assert_eq!(
            (torn.load(Relaxed), downgraded.load(Relaxed), stale.len()),
            (0, 0, 0),
            "looked {}",
            looked.load(Relaxed)
        );
    }
}
