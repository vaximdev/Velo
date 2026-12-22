//! Command allocators and command lists.
//!
//! The title's inlined code writes packets into a list only while its put
//! pointer is below a limit, and calls the list's method otherwise. Our
//! lists keep the pointer and every limit at zero, so every command reaches
//! the table as a call.
//!
//! Each list records onto a host command list as its methods are called
//! (decision 0007); draw state lives in `crate::draw`. Methods not
//! written yet log once with their caller, so a run lists what to do next.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub(crate) mod indirect_drops;
pub(crate) mod v2_bind;

use crate::askwhy::Ask;
use crate::askwhy::Who;
use crate::barriers::ACCESS_COPY_SOURCE;
use crate::barriers::Wait;
use crate::bufobj;
use crate::cardzones;
use crate::cardzones::START;
use crate::descriptor;
use crate::device;
use crate::dlssfg;
use crate::draw::State;
use crate::framewaits;
use crate::framewaits::Then;
use crate::gut_uma;
use crate::heapfeed;
use crate::host::FastSet;
use crate::host::Host;
use crate::host::HostList;
use crate::host::Repeat;
use crate::host::StepFrom;
use crate::hostmem::Pool;
use crate::indirect;
use crate::indirect::RectBatchStats;
use crate::indirect::RectExpandWave;
use crate::mini_pix;
use crate::perf_flags;
use crate::pieces;
use crate::pipeline;
use crate::pipeline::host::ZeroGsRectPolicy;
use crate::query;
use crate::queues;
use crate::queues::WRITE_GPU_CLOCK;
use crate::queues::WRITE_SYSTEM_CLOCK;
use crate::queues::WRITE_VALUE32;
use crate::queues::WRITE_VALUE64;
use crate::queues::WRITE_WAITED;
use crate::regions;
use crate::regions::Refused;
use crate::resource;
use crate::resource::DEPTH_UNORDERED;
use crate::rt;
use crate::shadow;
use crate::signature;
use crate::t4;
use crate::texture;
use crate::uber_guard;
use std::cell::Cell;
use std::cell::UnsafeCell;
use std::env;
use std::ffi::OsStr;
use std::hint;
use std::marker::PhantomData;
use std::mem;
use std::mem::offset_of;
use std::ops;
use std::ptr;
use std::slice;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::Once;
use std::sync::OnceLock;
use std::sync::RwLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::thread::LocalKey;
use std::time::Instant;
use windows::Win32;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOLVE_MODE_AVERAGE, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

use crate::object::{
    self, ALLOCATOR, E_INVALIDARG, HRESULT, Iid, LIST, Object, S_OK, Table, This, guid,
};
use crate::queue::Written;
use crate::resource::PAGEABLE_IIDS;

const ALLOCATOR_IIDS: [Iid; 4] = [
    guid(
        0x6102dee4,
        0xaf59,
        0x4b09,
        [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// The list interfaces up to `ID3D12GraphicsCommandList6` (the table has
/// all their slots): those whose ids are the same as on PC, the console's
/// own List5 and List6 (the title asks for List6), then the
/// device child's.
const LIST_IIDS: [Iid; 10] = [
    guid(
        0x7116d91c,
        0xe7e4,
        0x47ce,
        [0xb8, 0xc6, 0xec, 0x81, 0x68, 0xf4, 0x37, 0xe5],
    ),
    guid(
        0x5b160d0f,
        0xac1b,
        0x4185,
        [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
    ),
    guid(
        0x553103fb,
        0x1fe7,
        0x4557,
        [0xbb, 0x38, 0x94, 0x6d, 0x7d, 0x0e, 0x7c, 0xa7],
    ),
    guid(
        0x38c3e585,
        0xff17,
        0x412c,
        [0x91, 0x50, 0x4f, 0xc6, 0xf9, 0xd7, 0x2a, 0x28],
    ),
    guid(
        0x6fda83a7,
        0xb84c,
        0x4e38,
        [0x9a, 0xc8, 0xc7, 0xbd, 0x22, 0x01, 0x6b, 0x3d],
    ),
    guid(
        0x8754318e,
        0xd3a9,
        0x4541,
        [0x98, 0xcf, 0x64, 0x5b, 0x50, 0xdc, 0x48, 0x74],
    ),
    guid(
        0x55050859,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    guid(
        0xc3827890,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Allocator {
    object: Object,
    kind: u32,
}

/// The layout the title's inlined code reads.
#[repr(C)]
struct List {
    object: Object,
    kind: u32,
    /// The put pointer, then the plain, draw, API and unbiased API limits:
    /// all zero, so every inline check fails.
    put: [u64; 5],
    reserved: [u32; 64],
    /// State the inline code keeps for building packets; unused by us.
    graphics_root_headers: [u32; 128],
    compute_root_headers: [u32; 128],
    pipeline_shadow: [u32; 8],
    /// Newer titles' lists are larger: the title's state flush
    /// (title+0x32786) copies a pipeline's 32 bytes to +0x544..+0x564 and
    /// tests +0x548, so its layout runs past 0x560. Its size is unknown;
    /// this keeps our fields clear of whatever the title writes there.
    newer: [u32; 256],
    /// Ours, after the console layout: memory handed out by
    /// [`allocate_upload`], kept until the list is reset; the host list the
    /// calls record into (decision 0007), whose fused `RecorderGate` also
    /// guards the draw state the title set.
    uploads: Mutex<Vec<Vec<u8>>>,
    host: Option<Box<HostList>>,
    /// The parts of the recording before `host`, in order, each closed: the
    /// list is cut at its waits for memory values ([`cut`]).
    earlier: Vec<Part>,
    /// The waits recorded before the first work of `host`: the queue stands
    /// at them before it runs `host`.
    gate: Vec<ValueWait>,
    /// A submission took the host side since the title last reset the
    /// list; then whether what it took did work besides the title's
    /// pipeline syncs (`crate::host::HostList::untouched`).
    taken: AtomicBool,
    worked: AtomicBool,
    /// The title's waits for earlier work (pipeline sync 0x420) recorded
    /// since its last reset ([`sync_wait`]).
    syncs: AtomicU32,
    /// Queued zero-GS `TOPO(19)` indirect `DRAW` expansions for the currently
    /// open contiguous wave on `host`; sealed into a batched pre-pass `HostList`
    /// inserted in `earlier` strictly before `host` on hazard/close.
    rect_wave: RectExpandWave,
    /// Whether a potential indirect-buffer producer or barrier/copy (including
    /// deferred CPU-side copies that do not mark GPU work) ran on `host` since
    /// the last reset or wave cut.
    rect_wave_dirty: bool,
    /// Deferred call stream front when `VELO_DEFER_LISTS` is active ([`thin`]).
    thin: Mutex<thin::Front>,
}

impl Drop for List {
    fn drop(&mut self) {
        dlssfg::discard_recording(ptr::from_ref(self).cast());
    }
}

/// One part of a title list cut at its waits: the waits the queue stands
/// at, then the host list that runs once they are met.
struct Part {
    waits: Vec<ValueWait>,
    host: Box<HostList>,
}
const _: () = assert!(offset_of!(List, put) == 0x18);
const _: () = assert!(offset_of!(List, pipeline_shadow) + 32 == 0x560);

const OWNER_MODE_DEFAULT: u8 = 0;
const OWNER_MODE_LOG_HANDOFF: u8 = 1;
const OWNER_MODE_STRICT: u8 = 2;

/// Cached `VELO_LIST_OWNER_CELL` mode (`0` = uninit, `1` = default fast,
/// `2` = log-once handoff (`=1`), `3` = strict panic (`=strict`)).
static OWNER_MODE_CACHE: AtomicU8 = AtomicU8::new(0);

#[inline]
fn recorder_owner_mode() -> u8 {
    let cached = OWNER_MODE_CACHE.load(Ordering::Relaxed);
    if cached != 0 {
        return cached - 1;
    }
    init_recorder_owner_mode()
}

#[cold]
#[inline(never)]
fn init_recorder_owner_mode() -> u8 {
    let chosen_mode = match env::var("VELO_LIST_OWNER_CELL").as_deref() {
        Ok("strict") => OWNER_MODE_STRICT,
        Ok("1") => OWNER_MODE_LOG_HANDOFF,
        _ => OWNER_MODE_DEFAULT,
    };
    OWNER_MODE_CACHE.store(chosen_mode + 1, Ordering::Relaxed);
    chosen_mode
}

/// Strictly monotonic non-zero 64-bit thread tag (never `0`, never reused,
/// safe even during thread teardown because `const { Cell::new(0) }` needs no
/// TLS destructor).
#[inline(always)]
pub(crate) fn current_thread_tag() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    thread_local! {
        static TAG: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let identifier = TAG.get();
    if identifier != 0 {
        identifier
    } else {
        init_thread_tag(&TAG, &NEXT)
    }
}

#[cold]
#[inline(never)]
fn init_thread_tag(marker: &'static LocalKey<Cell<u64>>, following: &AtomicU64) -> u64 {
    let add = following.fetch_add(1, Ordering::Relaxed);
    marker.set(add);
    add
}

/// Single-recorder synchronization and borrow gate for a command list's
/// fused host recording state and attached `draw::State`.
///
/// Protocol:
/// - `active_tid == 0`: unlocked; no thread holds any reference to the guarded
///   state or mutates any `Cell` field.
/// - `active_tid == T` (non-zero `current_thread_tag()`): thread `T` owns
///   exclusive access acquired with `Ordering::Acquire`. Only thread `T` may
///   read or write `outer_depth`, `rec_borrow`, `state_borrowed`,
///   `last_recorder`, and the guarded `UnsafeCell` payloads until thread `T`
///   restores `active_tid` to `0` with `Ordering::Release`.
/// - Re-entrant calls on thread `T` observe `active_tid.load(Relaxed) == T`
///   by single-writer program order and skip all atomic RMWs and barriers.
pub(crate) struct RecorderGate {
    active_tid: AtomicU64,
    last_recorder: Cell<u64>,
    outer_depth: Cell<u32>,
    /// `0` = unborrowed, `> 0` = active shared borrows, `-1` = active mutable borrow.
    rec_borrow: Cell<i32>,
    /// `true` while an exclusive `&mut draw::State` borrow is live.
    state_borrowed: Cell<bool>,
    owner_mode: u8,
}

// SAFETY: Every access to the `Cell` fields happens strictly while the calling
// thread holds `active_tid == current_thread_tag()` (Acquire on entry, Release
// on outermost exit).
unsafe impl Sync for RecorderGate {}

impl RecorderGate {
    #[cfg(test)]
    #[inline]
    pub(crate) fn new() -> Self {
        Self::with_mode(recorder_owner_mode())
    }

    pub(crate) const fn with_mode(owner_mode: u8) -> Self {
        Self {
            active_tid: AtomicU64::new(0),
            last_recorder: Cell::new(0),
            outer_depth: Cell::new(0),
            rec_borrow: Cell::new(0),
            state_borrowed: Cell::new(false),
            owner_mode,
        }
    }

    /// Outer COM-entry / batch acquisition: tries an uncontended `0 -> tid`
    /// CAS directly on the hot path, handling re-entry or contention cold.
    #[inline(always)]
    pub(crate) fn enter_outer(&self, recording: bool) -> GateLease<'_> {
        use std::sync::atomic::Ordering::{Acquire, Relaxed};
        let thread_id = current_thread_tag();
        if self
            .active_tid
            .compare_exchange(0, thread_id, Acquire, Relaxed)
            .is_ok()
        {
            self.outer_depth.set(1);
        } else {
            self.enter_outer_slow(thread_id);
        }
        let lease = GateLease {
            gate: self,
            _not_send_sync: PhantomData,
        };
        if recording
            && self.owner_mode != OWNER_MODE_DEFAULT
            && self.last_recorder.get() != thread_id
        {
            self.check_recorder_cold(thread_id);
        }
        lease
    }

    /// Inner helper acquisition: checks `active_tid == tid` first so calls
    /// nested inside an active outer scope perform zero atomic RMWs.
    #[inline(always)]
    pub(crate) fn enter_inner(&self, recording: bool) -> GateLease<'_> {
        use std::sync::atomic::Ordering::Relaxed;
        let thread_id = current_thread_tag();
        if self.active_tid.load(Relaxed) == thread_id {
            let depth = self.outer_depth.get();
            self.outer_depth.set(depth + 1);
        } else {
            self.enter_inner_slow(thread_id);
        }
        let lease = GateLease {
            gate: self,
            _not_send_sync: PhantomData,
        };
        if recording
            && self.owner_mode != OWNER_MODE_DEFAULT
            && self.last_recorder.get() != thread_id
        {
            self.check_recorder_cold(thread_id);
        }
        lease
    }

    fn try_enter_inner(&self, tries: usize) -> Option<GateLease<'_>> {
        use std::sync::atomic::Ordering::{Acquire, Relaxed};
        let thread_id = current_thread_tag();
        let lease = || GateLease {
            gate: self,
            _not_send_sync: PhantomData,
        };
        if self.active_tid.load(Relaxed) == thread_id {
            self.outer_depth.set(self.outer_depth.get() + 1);
            return Some(lease());
        }
        for _ in 0..tries {
            if self
                .active_tid
                .compare_exchange(0, thread_id, Acquire, Relaxed)
                .is_ok()
            {
                self.outer_depth.set(1);
                return Some(lease());
            }
            thread::yield_now();
        }
        None
    }

    #[cold]
    #[inline(never)]
    fn enter_outer_slow(&self, thread_id: u64) {
        if self.active_tid.load(Ordering::Relaxed) == thread_id {
            let depth = self.outer_depth.get();
            self.outer_depth.set(depth + 1);
            return;
        }
        self.acquire_contended_cold(thread_id);
        self.outer_depth.set(1);
    }

    #[cold]
    #[inline(never)]
    fn enter_inner_slow(&self, thread_id: u64) {
        use std::sync::atomic::Ordering::{Acquire, Relaxed};
        if self
            .active_tid
            .compare_exchange(0, thread_id, Acquire, Relaxed)
            .is_err()
        {
            self.acquire_contended_cold(thread_id);
        }
        self.outer_depth.set(1);
    }

    #[cold]
    #[inline(never)]
    fn acquire_contended_cold(&self, thread_id: u64) {
        use std::sync::atomic::Ordering::{Acquire, Relaxed};
        let mut spins = 0u32;
        while self
            .active_tid
            .compare_exchange_weak(0, thread_id, Acquire, Relaxed)
            .is_err()
        {
            if spins < 16 {
                spins += 1;
                hint::spin_loop();
            } else {
                thread::yield_now();
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn check_recorder_cold(&self, tid: u64) {
        let owner = self.last_recorder.get();
        if owner != 0 && owner != tid {
            assert!(
                self.owner_mode != OWNER_MODE_STRICT,
                "command list moved from recorder {owner} to {tid}"
            );
            static FIRST_HANDOFF: Once = Once::new();
            FIRST_HANDOFF.call_once(|| {
                tracing::info!(from = owner, to = tid, "command list recorder handoff");
            });
        }
        self.last_recorder.set(tid);
    }

    #[inline(always)]
    fn clear_owner_locked(&self) {
        self.last_recorder.set(0);
    }

    #[inline(always)]
    fn acquire_rec_mut(&self) {
        if self.rec_borrow.get() != 0 {
            panic_rec_double_borrow();
        }
        self.rec_borrow.set(-1);
    }

    #[inline(always)]
    fn release_rec_mut(&self) {
        self.rec_borrow.set(0);
    }

    #[inline(always)]
    fn acquire_rec_ref(&self) {
        let current = self.rec_borrow.get();
        if current < 0 || current == i32::MAX {
            panic_rec_double_borrow();
        }
        self.rec_borrow.set(current + 1);
    }

    #[inline(always)]
    fn release_rec_ref(&self) {
        self.rec_borrow.set(self.rec_borrow.get() - 1);
    }

    #[inline(always)]
    fn acquire_state_borrow(&self) {
        if self.state_borrowed.get() {
            panic_state_double_borrow();
        }
        self.state_borrowed.set(true);
    }

    #[inline(always)]
    fn release_state_borrow(&self) {
        self.state_borrowed.set(false);
    }
}

#[cold]
#[inline(never)]
fn panic_rec_double_borrow() -> ! {
    panic!("HostList fused recording state is already borrowed")
}

#[cold]
#[inline(never)]
fn panic_state_double_borrow() -> ! {
    panic!("HostList draw::State is already mutably borrowed")
}

/// Outer or nested exclusive lease on a [`RecorderGate`]. Publishes all
/// recorder-local mutations with a single `Release` store when `outer_depth`
/// drops back to `0`.
pub(crate) struct GateLease<'a> {
    gate: &'a RecorderGate,
    /// Keeps leases and all guards built on them strictly `!Send + !Sync` so a
    /// lease can never be dropped on another thread and race on `RecorderGate`
    /// `Cell` fields or release another thread's `active_tid`.
    _not_send_sync: PhantomData<*const ()>,
}

impl Drop for GateLease<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        let following = self.gate.outer_depth.get() - 1;
        self.gate.outer_depth.set(following);
        if following == 0 {
            self.gate.active_tid.store(0, Ordering::Release);
        }
    }
}

struct StateBorrowReset<'a>(&'a RecorderGate, PhantomData<*const ()>);

impl Drop for StateBorrowReset<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        self.0.release_state_borrow();
    }
}

#[cold]
#[inline(never)]
fn init_missing_state<S>(slot: &mut Option<Box<S>>, default_state: fn() -> Box<S>) -> &mut S {
    slot.insert(default_state())
}

/// Fused per-list container holding recorder-mutated host state `R` and the
/// list's attached draw state `Option<Box<S>>` behind a single [`RecorderGate`].
///
/// Disjoint runtime borrow tracking (`rec_borrow` vs `state_borrowed`) allows
/// `&mut S` (held across a COM recording call) and short-lived `&R` / `&mut R`
/// borrows on `HostList` to coexist with zero inner atomics and zero aliasing UB.
pub(crate) struct FusedRecorder<R, S> {
    gate: RecorderGate,
    recording: UnsafeCell<R>,
    state: UnsafeCell<Option<Box<S>>>,
}

// SAFETY: Every access to `recording` and `state` is serialized by `gate`
// (`Acquire`/`Release` on `active_tid`) with disjoint borrow flags.
unsafe impl<R: Send, S: Send> Send for FusedRecorder<R, S> {}
unsafe impl<R: Send, S: Send> Sync for FusedRecorder<R, S> {}

impl<R, S> FusedRecorder<R, S> {
    pub(crate) fn new(recording: R) -> Self {
        Self::with_mode(recording, recorder_owner_mode())
    }

    pub(crate) const fn with_mode(recording: R, owner_mode: u8) -> Self {
        Self {
            gate: RecorderGate::with_mode(owner_mode),
            recording: UnsafeCell::new(recording),
            state: UnsafeCell::new(None),
        }
    }

    #[inline(always)]
    pub(crate) fn recording_scope(&self) -> GateLease<'_> {
        self.gate.enter_outer(true)
    }

    #[inline(always)]
    pub(crate) fn lifecycle_scope(&self) -> GateLease<'_> {
        self.gate.enter_outer(false)
    }

    #[inline(always)]
    pub(crate) fn clear_owner(&self) {
        let _lease = self.gate.enter_inner(false);
        self.gate.clear_owner_locked();
    }

    #[inline(always)]
    pub(crate) fn rec_mut(&self, recording: bool) -> FusedRecMut<'_, R, S> {
        let lease = self.gate.enter_inner(recording);
        self.gate.acquire_rec_mut();
        FusedRecMut {
            fused: self,
            _lease: lease,
        }
    }

    #[inline(always)]
    pub(crate) fn rec_ref(&self, recording: bool) -> FusedRecRef<'_, R, S> {
        let lease = self.gate.enter_inner(recording);
        self.gate.acquire_rec_ref();
        FusedRecRef {
            fused: self,
            _lease: lease,
        }
    }

    pub(crate) fn try_rec_ref(&self, tries: usize) -> Option<FusedRecRef<'_, R, S>> {
        let lease = self.gate.try_enter_inner(tries)?;
        let borrowed = self.gate.rec_borrow.get();
        if borrowed < 0 || borrowed == i32::MAX {
            return None;
        }
        self.gate.acquire_rec_ref();
        Some(FusedRecRef {
            fused: self,
            _lease: lease,
        })
    }

    #[inline(always)]
    pub(crate) fn with_state_recording<T>(
        &self,
        default_state: fn() -> Box<S>,
        callback: impl FnOnce(&mut S) -> T,
    ) -> T {
        let _lease = self.gate.enter_outer(true);
        self.gate.acquire_state_borrow();
        let _release = StateBorrowReset(&self.gate, PhantomData);
        // SAFETY: `_lease` holds exclusive gate ownership on this thread and
        // `acquire_state_borrow` guarantees no other reference to `self.state` exists.
        let slot = unsafe { &mut *self.state.get() };
        let current_state = match slot.as_deref_mut() {
            Some(current_state) => current_state,
            None => init_missing_state(slot, default_state),
        };
        callback(current_state)
    }

    #[inline(always)]
    pub(crate) fn with_state_lifecycle<T>(
        &self,
        callback: impl FnOnce(&mut Option<Box<S>>) -> T,
    ) -> T {
        let _lease = self.gate.enter_inner(false);
        self.gate.acquire_state_borrow();
        let _release = StateBorrowReset(&self.gate, PhantomData);
        // SAFETY: `_lease` holds exclusive gate ownership on this thread and
        // `acquire_state_borrow` guarantees no other reference to `self.state` exists.
        let slot = unsafe { &mut *self.state.get() };
        callback(slot)
    }

    #[cfg(test)]
    pub(crate) fn outer_depth_for_test(&self) -> u32 {
        self.gate.outer_depth.get()
    }

    #[cfg(test)]
    pub(crate) fn active_tid_for_test(&self) -> u64 {
        self.gate.active_tid.load(Ordering::Relaxed)
    }
}

pub(crate) struct FusedRecMut<'a, R, S> {
    fused: &'a FusedRecorder<R, S>,
    _lease: GateLease<'a>,
}

impl<R, S> FusedRecMut<'_, R, S> {
    #[inline(always)]
    pub(crate) fn clear_owner(&mut self) {
        self.fused.gate.clear_owner_locked();
    }
}

impl<R, S> ops::Deref for FusedRecMut<'_, R, S> {
    type Target = R;

    #[inline(always)]
    fn deref(&self) -> &R {
        // SAFETY: exclusive gate lease + exclusive `rec_borrow == -1`.
        unsafe { &*self.fused.recording.get() }
    }
}

impl<R, S> ops::DerefMut for FusedRecMut<'_, R, S> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut R {
        // SAFETY: exclusive gate lease + exclusive `rec_borrow == -1`.
        unsafe { &mut *self.fused.recording.get() }
    }
}

impl<R, S> Drop for FusedRecMut<'_, R, S> {
    #[inline(always)]
    fn drop(&mut self) {
        self.fused.gate.release_rec_mut();
    }
}

pub(crate) struct FusedRecRef<'a, R, S> {
    fused: &'a FusedRecorder<R, S>,
    _lease: GateLease<'a>,
}

impl<R, S> ops::Deref for FusedRecRef<'_, R, S> {
    type Target = R;

    #[inline(always)]
    fn deref(&self) -> &R {
        // SAFETY: exclusive gate lease + shared `rec_borrow > 0`.
        unsafe { &*self.fused.recording.get() }
    }
}

impl<R, S> Drop for FusedRecRef<'_, R, S> {
    #[inline(always)]
    fn drop(&mut self) {
        self.fused.gate.release_rec_ref();
    }
}

/// Draw recording has one owner per Reset. Submit and detach can inspect
/// closed lists on other threads and must use the same exclusive guard.
#[cfg(test)]
pub(crate) struct RecorderCell<T> {
    gate: RecorderGate,
    value: UnsafeCell<T>,
}

// SAFETY: only the holder of `gate` with `rec_borrow == -1` may access `value`.
#[cfg(test)]
unsafe impl<T: Send> Send for RecorderCell<T> {}
#[cfg(test)]
unsafe impl<T: Send> Sync for RecorderCell<T> {}

#[cfg(test)]
impl<T: Default> Default for RecorderCell<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

#[cfg(test)]
impl<T> RecorderCell<T> {
    pub(crate) fn new(value: T) -> Self {
        Self {
            gate: RecorderGate::new(),
            value: UnsafeCell::new(value),
        }
    }

    #[cfg(test)]
    fn owned(value: T, strict: bool) -> Self {
        Self {
            gate: RecorderGate::with_mode(if strict {
                OWNER_MODE_STRICT
            } else {
                OWNER_MODE_LOG_HANDOFF
            }),
            value: UnsafeCell::new(value),
        }
    }

    #[inline(always)]
    pub(crate) fn recording(&self) -> RecorderGuard<'_, T> {
        let lease = self.gate.enter_outer(true);
        self.gate.acquire_rec_mut();
        RecorderGuard {
            cell: self,
            _lease: lease,
        }
    }

    #[inline(always)]
    pub(crate) fn lifecycle(&self) -> RecorderGuard<'_, T> {
        let lease = self.gate.enter_outer(false);
        self.gate.acquire_rec_mut();
        RecorderGuard {
            cell: self,
            _lease: lease,
        }
    }
}

#[cfg(test)]
pub(crate) struct RecorderGuard<'a, T> {
    cell: &'a RecorderCell<T>,
    _lease: GateLease<'a>,
}

#[cfg(test)]
impl<T> RecorderGuard<'_, T> {
    #[inline(always)]
    pub(crate) fn clear_owner(&mut self) {
        self.cell.gate.clear_owner_locked();
    }
}

#[cfg(test)]
impl<T> ops::Deref for RecorderGuard<'_, T> {
    type Target = T;

    #[inline(always)]
    fn deref(&self) -> &T {
        // SAFETY: this guard owns the exclusive gate lease and `rec_borrow == -1`.
        unsafe { &*self.cell.value.get() }
    }
}

#[cfg(test)]
impl<T> ops::DerefMut for RecorderGuard<'_, T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this guard owns the exclusive gate lease and `rec_borrow == -1`.
        unsafe { &mut *self.cell.value.get() }
    }
}

#[cfg(test)]
impl<T> Drop for RecorderGuard<'_, T> {
    #[inline(always)]
    fn drop(&mut self) {
        self.cell.gate.release_rec_mut();
    }
}

#[cfg(test)]
#[test]
fn recorder_cell_checks_recorders_and_allows_explicit_handoff() {
    let cell = RecorderCell::owned(0u32, true);
    *cell.recording() = 7;
    thread::scope(|scope| {
        scope
            .spawn(|| assert_eq!(*cell.lifecycle(), 7))
            .join()
            .unwrap();
        assert!(scope.spawn(|| drop(cell.recording())).join().is_err());
        cell.lifecycle().clear_owner();
        scope.spawn(|| *cell.recording() += 2).join().unwrap();
    });
    assert_eq!(*cell.lifecycle(), 9);
    let permissive = RecorderCell::owned(0u32, false);
    *permissive.recording() = 4;
    thread::scope(|scope| {
        scope.spawn(|| *permissive.recording() += 3).join().unwrap();
    });
    assert_eq!(*permissive.lifecycle(), 7);
}

#[cfg(test)]
#[test]
fn fused_recorder_allows_disjoint_state_and_recording_under_one_outer_guard() {
    let fused: FusedRecorder<Vec<u32>, u32> =
        FusedRecorder::with_mode(Vec::new(), OWNER_MODE_STRICT);
    fused.with_state_lifecycle(|slot| *slot = Some(Box::new(10)));
    assert_eq!(fused.active_tid_for_test(), 0);
    let my_thread_id = current_thread_tag();
    fused.with_state_recording(
        || Box::new(0),
        |current_state| {
            assert_eq!(fused.active_tid_for_test(), my_thread_id);
            assert_eq!(fused.outer_depth_for_test(), 1);
            *current_state += 5;
            {
                let mut record = fused.rec_mut(true);
                assert_eq!(fused.active_tid_for_test(), my_thread_id);
                assert_eq!(fused.outer_depth_for_test(), 2);
                record.push(*current_state);
            }
            assert_eq!(fused.outer_depth_for_test(), 1);
            {
                let r1 = fused.rec_ref(false);
                let r2 = fused.rec_ref(false);
                assert_eq!(fused.outer_depth_for_test(), 3);
                assert_eq!(&*r1, &[15]);
                assert_eq!(&*r2, &[15]);
            }
            assert_eq!(fused.outer_depth_for_test(), 1);
        },
    );
    assert_eq!(fused.active_tid_for_test(), 0);
    assert_eq!(fused.outer_depth_for_test(), 0);
}

#[cfg(test)]
#[test]
fn fused_recorder_detects_double_borrow_without_deadlock_and_unwinds_cleanly() {
    let fused: FusedRecorder<u32, u32> = FusedRecorder::with_mode(1, OWNER_MODE_DEFAULT);
    fused.with_state_lifecycle(|slot| *slot = Some(Box::new(2)));

    // Nested mutable borrow of recording state panics instead of deadlocking/aliasing.
    let double_rec = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _a = fused.rec_mut(true);
        let _b = fused.rec_mut(true);
    }));
    assert!(double_rec.is_err());
    assert_eq!(fused.active_tid_for_test(), 0);
    assert_eq!(fused.outer_depth_for_test(), 0);

    // Shared + mutable borrow conflict on recording state panics and unwinds.
    let ref_then_mut = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _r = fused.rec_ref(false);
        let _m = fused.rec_mut(false);
    }));
    assert!(ref_then_mut.is_err());
    assert_eq!(fused.active_tid_for_test(), 0);

    // Nested borrow of draw::State panics and unwinds cleanly.
    let double_state = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fused.with_state_recording(
            || Box::new(0),
            |_s| {
                fused.with_state_recording(|| Box::new(0), |_| {});
            },
        );
    }));
    assert!(double_state.is_err());
    assert_eq!(fused.active_tid_for_test(), 0);
    assert_eq!(fused.outer_depth_for_test(), 0);

    // Gate remains completely usable after all three panics.
    *fused.rec_mut(false) += 41;
    assert_eq!(*fused.rec_ref(false), 42);
}

#[cfg(test)]
#[test]
fn fused_recorder_guards_are_not_send_or_sync() {
    trait NotSend<A> {
        fn check() {}
    }
    impl<T: ?Sized> NotSend<()> for T {}
    impl<T: ?Sized + Send> NotSend<u8> for T {}

    trait NotSync<A> {
        fn check() {}
    }
    impl<T: ?Sized> NotSync<()> for T {}
    impl<T: ?Sized + Sync> NotSync<u8> for T {}

    // Any type below implementing Send or Sync becomes ambiguous and fails to compile.
    <GateLease<'static> as NotSend<_>>::check();
    <GateLease<'static> as NotSync<_>>::check();
    <StateBorrowReset<'static> as NotSend<_>>::check();
    <StateBorrowReset<'static> as NotSync<_>>::check();
    <FusedRecMut<'static, u32, u32> as NotSend<_>>::check();
    <FusedRecMut<'static, u32, u32> as NotSync<_>>::check();
    <FusedRecRef<'static, u32, u32> as NotSend<_>>::check();
    <FusedRecRef<'static, u32, u32> as NotSync<_>>::check();
    <RecorderGuard<'static, u32> as NotSend<_>>::check();
    <RecorderGuard<'static, u32> as NotSync<_>>::check();
}

#[cfg(test)]
#[test]
fn fused_recorder_close_submit_reset_handoff_and_multithread_exclusion() {
    let fused: FusedRecorder<u64, u64> = FusedRecorder::with_mode(0, OWNER_MODE_STRICT);
    fused.with_state_lifecycle(|slot| *slot = Some(Box::new(0)));

    // Recorder thread records under one outer guard, then publishes on lifecycle close.
    fused.with_state_recording(
        || Box::new(0),
        |s| {
            *s = 100;
            *fused.rec_mut(true) += 7;
        },
    );
    {
        let _close = fused.lifecycle_scope();
        assert_eq!(*fused.rec_ref(false), 7);
    }

    // Foreign submit thread reads published state via lifecycle, rejects recording without reset,
    // then reset clears owner and hands off cleanly to a new recording thread.
    thread::scope(|scope| {
        scope
            .spawn(|| {
                assert_eq!(*fused.rec_ref(false), 7);
                fused.with_state_lifecycle(|slot| assert_eq!(slot.as_deref().copied(), Some(100)));
            })
            .join()
            .unwrap();
        assert!(
            scope
                .spawn(|| {
                    fused.with_state_recording(|| Box::new(0), |_| {});
                })
                .join()
                .is_err()
        );
        {
            let mut record = fused.rec_mut(false);
            *record = 0;
            record.clear_owner();
        }
        scope
            .spawn(|| {
                fused.with_state_recording(
                    || Box::new(0),
                    |s| {
                        *s = 200;
                        *fused.rec_mut(true) = 99;
                    },
                );
            })
            .join()
            .unwrap();
    });
    assert_eq!(*fused.rec_ref(false), 99);

    // Multi-threaded mutual exclusion stress test.
    let shared: FusedRecorder<u64, u64> = FusedRecorder::with_mode(0, OWNER_MODE_DEFAULT);
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..2_000 {
                    let _outer = shared.recording_scope();
                    *shared.rec_mut(true) += 1;
                }
            });
        }
    });
    assert_eq!(*shared.rec_ref(false), 8_000);
    assert_eq!(shared.active_tid_for_test(), 0);
}

/// Direct fast path for `thin` translator replay on a known non-thin back `List`.
#[inline]
fn with_back_state(back: This, callback: impl FnOnce(&HostList, &mut State)) {
    // SAFETY: `back` is a translator-owned back `List`, never a thin front.
    let Some(list) = (unsafe { (*back.cast::<List>()).host.as_deref() }) else {
        return;
    };
    #[cfg(feature = "diagnostics")]
    let started = Instant::now();
    list.with_draw_state_recording(|current_state| callback(list, current_state));
    #[cfg(feature = "diagnostics")]
    crate::copystat::recorded(started);
}

/// Releases `HostList` recorder-thread ownership on explicit handoff between
/// deferred list translator slices.
#[inline]
fn clear_back_owner(back: This) {
    if back.is_null() {
        return;
    }
    // SAFETY: `back` is a translator-owned back `List`.
    let list = unsafe { &*back.cast::<List>() };
    if let Some(host) = list.host.as_deref() {
        host.clear_recorder_owner();
    }
    list.rect_wave.clear_prepass_owner();
}

/// Moves an upload block allocated on a thin front into the back list and
/// registers its address range on the back list's draw state.
#[inline]
fn push_back_upload(back: This, block: Vec<u8>, place: u64, size: u64) {
    // SAFETY: `back` is a translator-owned back `List`.
    let list = unsafe { &*back.cast::<List>() };
    list.uploads
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(block);
    with_back_state(back, |_, s| s.upload_block(place, size));
}

/// Returns an abandoned or completed thin back list's host resources before
/// pooling the shell in `BACKS`.
fn release_back(current: This) {
    // SAFETY: last owner of a closed thin recording's back list.
    let list = unsafe { &mut *current.cast_mut().cast::<List>() };
    list.rect_wave.clear();
    list.rect_wave_dirty = false;
    let earlier = mem::take(&mut list.earlier);
    let gate = mem::take(&mut list.gate);
    let uploads = mem::take(
        &mut *list
            .uploads
            .lock()
            .unwrap_or_else(|error| error.into_inner()),
    );
    let claimed = list.taken.swap(false, Ordering::Relaxed);
    list.worked.store(false, Ordering::Relaxed);
    list.syncs.store(0, Ordering::Relaxed);
    let host = list.host.take();
    if !claimed && let Some(ref this_host) = host {
        this_host.draw_state_tables_done();
        crate::descriptor::host::clear_list_memo(ptr::from_ref(this_host.as_ref()) as usize);
    }
    drop((gate, uploads, earlier, host));
}

/// Runs `f` with the host list and draw state of a title list, if there
/// is a host GPU, under one outer `RecorderGate` guard.
#[inline]
pub(crate) fn with_state(current: This, callback: impl FnOnce(&HostList, &mut State)) {
    let was_front = thin::is_front(current);
    let resolved = if was_front {
        thin::for_external(current)
    } else {
        current
    };
    if resolved.is_null() {
        return;
    }
    // SAFETY: `resolved` is a non-thin `List` (either original or back list).
    let Some(list) = (unsafe { (*resolved.cast::<List>()).host.as_deref() }) else {
        return;
    };
    #[cfg(feature = "diagnostics")]
    let started = Instant::now();
    list.with_draw_state_recording(|current_state| callback(list, current_state));
    #[cfg(feature = "diagnostics")]
    crate::copystat::recorded(started);
    if was_front {
        list.clear_recorder_owner();
    }
}

#[inline]
fn with_state_and_rect_wave(
    current: This,
    use_wave: bool,
    callback: impl FnOnce(&HostList, &mut State, Option<&mut RectExpandWave>),
) {
    if current.is_null() {
        return;
    }
    // SAFETY: the title passes one of our lists while recording on its owner thread.
    let list = unsafe { &mut *current.cast_mut().cast::<List>() };
    let Some(host) = list.host.as_deref() else {
        return;
    };
    let wave = use_wave.then_some(&mut list.rect_wave);
    #[cfg(feature = "diagnostics")]
    let started = Instant::now();
    host.with_draw_state_recording(|current_state| callback(host, current_state, wave));
    #[cfg(feature = "diagnostics")]
    crate::copystat::recorded(started);
}

/// Seals any open contiguous zero-GS `TOPO(19)` indirect rect wave on `this`
/// into its pre-acquired pre-pass `HostList` (one batched compute dispatch +
/// one UAV->INDIRECT barrier) inserted into `list.earlier` strictly before
/// `list.host`. Also discards any armed-but-unused pre-pass list if a draw
/// dropped before enqueueing. No-op (two cheap checks) when idle.
#[inline]
fn seal_rect_wave(current: This) -> Option<RectBatchStats> {
    if current.is_null() {
        return None;
    }
    // SAFETY: the title passes one of our lists while recording on its owner thread.
    let list = unsafe { &mut *current.cast_mut().cast::<List>() };
    if list.rect_wave.is_empty() {
        if list.rect_wave.has_prepass() {
            list.rect_wave.discard_prepass();
        }
        return None;
    }
    seal_rect_wave_slow(list)
}

#[cold]
#[inline(never)]
fn seal_rect_wave_slow(list: &mut List) -> Option<RectBatchStats> {
    let (prepass, jobs) = list.rect_wave.take_sealed();
    if jobs.is_empty() {
        if let Some(unused) = prepass {
            unused.close();
            unused.release();
        }
        return None;
    }
    // Production waves pre-acquire `prepass` in `prepare_rect_wave_if_needed`
    // before opening; `or_else(fresh_list)` covers direct unit-test harnesses.
    let Some(prepass) = prepass.or_else(fresh_list) else {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                jobs = jobs.len(),
                "zero-gs rect batch: could not acquire prepass host list (said once)"
            );
        });
        return None;
    };
    cardzones::own(&prepass, START);
    for task in &jobs {
        task.refresh_on(&prepass);
    }
    let statistics = indirect::record_rect_expand_batch(&prepass, &jobs);
    if statistics.is_none() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                jobs = jobs.len(),
                "zero-gs rect batch: prepass recording failed (said once)"
            );
        });
    }
    prepass.close();
    let waits = mem::take(&mut list.gate);
    list.earlier.push(Part {
        waits,
        host: prepass,
    });
    statistics
}

/// Marks a potential producer, copy, or synchronization hazard on `this`:
/// seals any active zero-GS rect wave (so its pre-pass stays strictly before
/// the current host list) and marks `host` dirty so any later zero-GS rect wave
/// cuts `host` first and reads post-hazard indirect arguments.
///
/// Graphics draws (`draw`, `draw_indexed`, `dispatch_mesh`, non-rect indirect
/// draws) are intentionally not hooked: in D3D12.X any shader UAV write to an
/// indirect buffer must be ordered by a title barrier or sync before an
/// indirect fetch reads it, and every barrier/sync entry is hooked here.
#[inline]
fn note_rect_wave_hazard(current: This) {
    if current.is_null() {
        return;
    }
    // SAFETY: the title passes one of our lists while recording on its owner thread.
    let list = unsafe { &mut *current.cast_mut().cast::<List>() };
    if !list.rect_wave.is_empty() {
        seal_rect_wave_slow(list);
    } else if list.rect_wave.has_prepass() {
        list.rect_wave.discard_prepass();
    }
    list.rect_wave_dirty = true;
}

/// Cuts the current host list into `list.earlier` with all pending barriers
/// flushed and draw-state heap passes settled so a subsequent batched zero-GS
/// rect pre-pass runs strictly after all earlier producers/barriers and before
/// the new consumer host list.
#[cold]
#[inline(never)]
fn cut_for_rect_wave(list: &mut List) -> bool {
    let Some(current) = list.host.as_deref() else {
        return false;
    };
    let Some(renewed) = fresh_list() else {
        return false;
    };
    crate::barriers::flush(current);
    crate::descriptor::host::clear_list_memo(ptr::from_ref(current) as usize);
    let open = query::hand_over(current);
    current.with_draw_state_recording(|s| s.settle_before_close(current));
    current.close();
    if let Some(finished) = list.host.replace(renewed) {
        if let Some(carried) = finished.take_draw_state()
            && let Some(host) = list.host.as_deref()
        {
            host.attach_draw_state(carried);
        }
        let waits = mem::take(&mut list.gate);
        list.earlier.push(Part {
            waits,
            host: finished,
        });
    }
    if let Some(host) = list.host.as_deref() {
        host.with_draw_state_recording(|current_state| {
            current_state.replay(host);
            query::take_over(host, open);
        });
    }
    list.rect_wave_dirty = false;
    true
}

/// Fail-closed gate for opening or continuing a batched zero-GS rect wave:
/// requires the batch PSO to be compiled (`pso_available`) and pre-acquires
/// the wave's pre-pass `HostList` (`acquire_prepass`) BEFORE any draw records
/// an `ExecuteIndirect` against deferred scratch. If either is unavailable,
/// returns `false` so the caller falls back cleanly to inline `expand_rect_mesh`/`expand_rect_draw`.
fn prepare_rect_wave_with_probes(
    list: &mut List,
    pipeline_state_available: impl FnOnce() -> bool,
    acquire_prepass: impl FnOnce() -> Option<Box<HostList>>,
) -> bool {
    let Some(current) = list.host.as_deref() else {
        return false;
    };
    let has_barriers = current.has_pending_barriers.load(Ordering::Relaxed)
        || current.has_deferred_gfx.load(Ordering::Relaxed);
    if list.rect_wave.is_empty() {
        if !pipeline_state_available() {
            list.rect_wave.discard_prepass();
            return false;
        }
        if !list.rect_wave.has_prepass() {
            let Some(prepass) = acquire_prepass() else {
                return false;
            };
            list.rect_wave.arm_prepass(prepass);
        }
        let needs_cut = list.rect_wave_dirty || !current.untouched() || has_barriers;
        if needs_cut && !cut_for_rect_wave(list) {
            list.rect_wave.discard_prepass();
            return false;
        }
        true
    } else if has_barriers {
        // Seal Wave 1 with its already-acquired pre-pass, then fail-closed
        // check PSO + pre-pass availability before opening Wave 2.
        seal_rect_wave_slow(list);
        if !pipeline_state_available() {
            return false;
        }
        let Some(prepass) = acquire_prepass() else {
            return false;
        };
        list.rect_wave.arm_prepass(prepass);
        if !cut_for_rect_wave(list) {
            list.rect_wave.discard_prepass();
            return false;
        }
        true
    } else {
        true
    }
}

/// Ensures `this` is positioned at the start of a clean consumer host list
/// with a pre-acquired pre-pass whenever an incoming indirect `DRAW` will use
/// zero-GS `TOPO(19)` rect expansion (`MeshShader` or `ExpandTriangles`).
/// Returns `true` if `execute_indirect` should enqueue into `list.rect_wave`,
/// or `false` for `VELO_ZERO_GS_RECT=off` / non-rect draws / fail-closed fallback.
fn prepare_rect_wave_if_needed(this: This, category: u32) -> bool {
    if this.is_null()
        || category != 0
        || crate::pipeline::host::zero_gs_rect_policy() == ZeroGsRectPolicy::Off
    {
        return false;
    }
    // SAFETY: the title passes one of our lists while recording on its owner thread.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    if list.kind != 0 {
        return false;
    }
    let Some(current) = list.host.as_deref() else {
        return false;
    };
    let will_expand = current.with_draw_state_recording(|current_state| {
        current_state.will_indirect_rect_expand(category)
    });
    if !will_expand || crate::host::host().is_none() {
        return false;
    }
    prepare_rect_wave_with_probes(list, indirect::rect_batch_available, fresh_list)
}

/// The submission of `lists` has run: each gives its descriptor tables'
/// slots back ([`crate::draw::State::tables_done`]). A list cut at waits
/// keeps them: its state goes with its last part.
pub(crate) fn tables_done(lists: &[This]) {
    for &current in lists {
        if current.is_null() {
            continue;
        }
        // SAFETY: the title passes our lists.
        let list = unsafe { &*current.cast::<List>() };
        if !waits_in(list)
            && let Some(host) = list.host.as_deref()
        {
            host.draw_state_tables_done();
        }
    }
}

/// The host lists a title list was recorded into, as the addresses the
/// host knows them by: its earlier parts, then the one it records in.
#[cfg(feature = "diagnostics")]
pub(crate) fn host_parts(current: This) -> Vec<usize> {
    use windows::core::Interface;
    let current = thin::for_external(current);
    if current.is_null() {
        return Vec::new();
    }
    // SAFETY: the title passes one of our lists, closed: nothing records
    // into it.
    let list = unsafe { &*current.cast::<List>() };
    (list
        .earlier
        .iter()
        .map(|this_earlier| this_earlier.host.as_ref())
        .chain(list.host.as_deref()))
    .map(|item| item.list.as_raw() as usize)
    .collect()
}

/// The host list behind a title list, if there is a host GPU.
pub(crate) fn host_list<'a>(current: This) -> Option<&'a HostList> {
    let current = thin::for_external(current);
    if current.is_null() {
        return None;
    }
    // SAFETY: the title passes one of our lists.
    unsafe { (*current.cast::<List>()).host.as_deref() }
}

/// All the host lists a closed title list was recorded into, in order: its
/// earlier parts (cut at its value writes and waits), then its current
/// one. For a submission that runs them at once, which takes only lists
/// without waits.
pub(crate) fn host_lists_of<'a>(current: This) -> Vec<&'a HostList> {
    let current = thin::for_external(current);
    if current.is_null() {
        return Vec::new();
    }
    // SAFETY: the title passes one of our lists, closed: nothing records
    // into it.
    let list = unsafe { &*current.cast::<List>() };
    list.earlier
        .iter()
        .map(|this_earlier| this_earlier.host.as_ref())
        .chain(list.host.as_deref())
        .collect()
}

/// Runs `f` on the host list and draw state of the title's list `this`, if it is one of
/// ours (its function table is ours) and has a host list: for work of the layer's that a
/// hooked call of the title records in the middle of the list (`crate::rt`).
pub(crate) fn with_recording<R>(
    current: This,
    callback: impl FnOnce(&HostList, &mut State) -> R,
) -> Option<R> {
    let was_front = thin::is_front(current);
    let current = if was_front {
        thin::for_external(current)
    } else {
        current
    };
    if current.is_null() {
        return None;
    }
    // SAFETY: the title passes a command list, ours or not: an object whose first field is
    // its function table.
    let table = unsafe { current.cast::<*const ()>().read() };
    if table != LIST_FUNCTIONS.0.as_ptr().cast() && table != NEWER_LIST_FUNCTIONS.0.as_ptr().cast()
    {
        return None;
    }
    // SAFETY: one of our lists, by its table.
    let list = unsafe { &*current.cast::<List>() };
    let host = list.host.as_deref()?;
    let result = host.with_draw_state_recording(|current_state| callback(host, current_state));
    if was_front {
        host.clear_recorder_owner();
    }
    Some(result)
}

/// Identifies the build producer before allocating a continuation.
pub(crate) fn t4_eligible(current: This) -> bool {
    t4_eligible_for(current, true)
}

/// Identifies a DIRECT RTAS build producer before allocating a continuation.
/// When `require_p78` is `false` (`VELO_ASYNC_BLAS=1` pure dynamic BLAS offload),
/// the P78 shader whitelist is bypassed while keeping every structural list safety check.
pub(crate) fn t4_eligible_for(current: This, require_p78: bool) -> bool {
    use crate::t4::{Reject, rejected};
    let current = thin::for_external(current);
    let Some((p78, split)) = with_recording(current, |host, _| {
        (
            host.t4_p78(),
            host.queries().open() || host.t4_has_split_barrier(),
        )
    }) else {
        return false;
    };
    if require_p78 && !p78 {
        rejected(Reject::Unidentified);
        return false;
    }
    // SAFETY: with_recording checked the function table and this list is recording.
    let list = unsafe { &*current.cast::<List>() };
    if list.kind != 0 {
        rejected(Reject::NotDirect);
        return false;
    }
    if !list.gate.is_empty() {
        rejected(Reject::GateWait);
        return false;
    }
    if split {
        rejected(Reject::QueryOrSplit);
        return false;
    }
    true
}

pub(crate) fn t4_tail() -> Option<Box<HostList>> {
    fresh_list().or_else(|| {
        t4::rejected(crate::t4::Reject::Allocation);
        None
    })
}

/// Keeps independently recorded work before the first conservative barrier
/// in its own DIRECT part so the scheduler can prove what may run beside T4.
fn t4_split_before_barrier(current: This) {
    if !t4::enabled() || !host_list(current).is_some_and(|host| host.t4_split_candidate()) {
        return;
    }
    if let Some(following) = t4_tail() {
        replace_t4_part(current, following);
    }
}

/// Closes the DIRECT producer with its packet, then replays the title
/// state on the DIRECT continuation. No guest query spans the split.
pub(crate) fn finish_t4_build(current: This, continuation: Box<HostList>) {
    let was_front = thin::is_front(current);
    let current = if was_front {
        thin::for_external(current)
    } else {
        current
    };
    if current.is_null() {
        return;
    }
    continuation.t4_continuation();
    replace_t4_part(current, continuation);
    if was_front {
        clear_back_owner(current);
    }
}

fn replace_t4_part(current: This, continuation: Box<HostList>) {
    seal_rect_wave(current);
    // SAFETY: this list is still recording on its owner thread.
    let list = unsafe { &mut *current.cast_mut().cast::<List>() };
    list.rect_wave_dirty = false;
    if let Some(producer) = list.host.as_deref() {
        crate::descriptor::host::clear_list_memo(ptr::from_ref(producer) as usize);
    }
    let producer = list.host.replace(continuation).expect("T4 DIRECT producer");
    producer.with_draw_state_recording(|s| s.settle_before_close(&producer));
    producer.close();
    if let Some(carried) = producer.take_draw_state()
        && let Some(host) = list.host.as_deref()
    {
        host.attach_draw_state(carried);
    }
    let waits = mem::take(&mut list.gate);
    list.earlier.push(Part {
        waits,
        host: producer,
    });
    if let Some(host) = list.host.as_deref() {
        host.with_draw_state_recording(|current_state| current_state.replay(host));
    }
}

/// The host side of a submitted list, taken from it: a queue that waits
/// for a fence runs it later, and the title may reset the list meanwhile.
/// With it go the upload memory and the dynamic descriptor slots its
/// commands name, kept until it has run.
pub(crate) struct Detached {
    host: Box<HostList>,
    _uploads: Vec<Vec<u8>>,
    /// The recording's draw state; none with an earlier part of a list cut
    /// at waits (the state goes with the list's last part).
    _state: Option<Box<State>>,
}

impl Detached {
    pub(crate) fn host(&self) -> &HostList {
        &self.host
    }

    /// Wraps a layer-owned closed host list (e.g. `crate::heapahead`) as a `Detached`.
    pub(crate) fn own(host: Box<HostList>) -> Detached {
        Detached {
            host,
            _uploads: Vec::new(),
            _state: None,
        }
    }
}

/// A host list that has run and waits to be used again, and the bytes of
/// upload memory it keeps.
struct Idle(Box<HostList>, u64);

// SAFETY: D3D12 objects are free-threaded, and an idle list is touched by
// nobody until it is taken out again.
unsafe impl Send for Idle {}

/// Host lists that have run, given back (`crate::host::HostList::release`:
/// closed, holding no allocator): the host side of a list a queue held, or
/// of a part of a list cut at a wait, is taken from the title's list at its
/// submission, and the title's list needs another. Each was made new and
/// thrown away after its run: a hundred a frame in gameplay, each two
/// command allocators and two lists, and for four in ten a budget and an
/// argument buffer (one run: "104 host lists made 21.2 ms" a frame, and the
/// graphics kernel's time to free them).
static IDLE: Mutex<(Vec<Idle>, u64)> = Mutex::new((Vec::new(), 0));

/// The most host lists kept idle, and the most upload memory they may keep
/// between them (a list keeps no scratch chunks over a reset). The count is
/// above what a frame's flights hold at once, not a budget: a list dropped
/// here is made again at the next need, with its prelude's list and its
/// budget and argument buffers, and on Microsoft's runtime each
/// of those is an allocation of the graphics kernel's own, mapped into the
/// card's address space and unmapped again (one run, native Windows, at
/// 128: 45 host lists made a frame, 250 allocations a second, the card
/// running packets 8% of the time; under vkd3d-proton they are pieces of
/// larger allocations and 7 lists a frame were made).
const IDLE_MOST: (usize, u64) = (1024, 256 << 20);

/// Draw states of lists that have run, cleared (`State::clear`), for the
/// title's lists whose state goes with their submission ([`detach`]): a
/// state taken new there grew its vectors and maps again in every
/// recording. At most [`IDLE_MOST`]'s count of them.
// `Box<State>` (~2.8 KB) is the unit moved across `List`, `Detached`, and `SPARE_STATES` without copying.
#[allow(clippy::vec_box)]
static SPARE_STATES: Mutex<Vec<Box<State>>> = Mutex::new(Vec::new());

/// A cleared draw state ([`SPARE_STATES`]), or a new one.
fn spare_state() -> Box<State> {
    SPARE_STATES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .pop()
        .unwrap_or_default()
}

/// A host list that has run and was given back ([`IDLE`]), if one is kept.
fn idle_list() -> Option<Box<HostList>> {
    let mut idle = IDLE.lock().unwrap_or_else(|error| error.into_inner());
    let Idle(list, raw_bytes) = idle.0.pop()?;
    idle.1 -= raw_bytes;
    Some(list)
}

/// A host list open for recording on one of this thread's allocators (for
/// the part after a cut): one that has run, or a new one.
fn fresh_list() -> Option<Box<HostList>> {
    match idle_list() {
        Some(list) => {
            list.open();
            Some(list)
        }
        None => crate::host::host().and_then(|value| value.new_list().ok().map(Box::new)),
    }
}

/// A closed host list on no allocator, for a title list whose host side a
/// submission takes: the title's next call on its list is a reset, which
/// opens it on the thread that records ([`reset`]). One that has run, or a
/// new one.
pub(crate) fn spare_list() -> Option<Box<HostList>> {
    idle_list().or_else(|| {
        crate::host::host().and_then(|value| value.new_closed_list().ok().map(Box::new))
    })
}

thread_local! {
    static RECYCLE_SCRATCH: std::cell::Cell<(
        Vec<Box<crate::draw::State>>,
        Vec<(Box<crate::host::HostList>, u64)>,
    )> = const { std::cell::Cell::new((Vec::new(), Vec::new())) };
}

/// The host sides of lists whose submission has run (submissions are
/// waited for; `ran` names the ones it ran, by their place in `lists`):
/// what they held is let go, as before, and the host lists are given back
/// (their allocators with them) and kept for [`fresh_list`] and
/// [`spare_list`].
#[inline(never)]
pub(crate) fn recycle(lists: Vec<Detached>, ran: &[usize]) {
    if perf_flags::opt_list_reuse() {
        let (mut states, mut to_idle) = RECYCLE_SCRATCH.try_with(|s| s.take()).unwrap_or_default();
        states.clear();
        to_idle.clear();
        let idle_length = IDLE
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .0
            .len();
        let mut projected = idle_length;
        for (
            index,
            Detached {
                host,
                _uploads,
                _state,
            },
        ) in lists.into_iter().enumerate()
        {
            if let Some(mut current_state) = _state {
                current_state.clear();
                states.push(current_state);
            }
            drop(_uploads);
            if !ran.contains(&index) {
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::HostListsNotRun, 1);
                continue;
            }
            if projected >= IDLE_MOST.0 {
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::HostListsOver, 1);
                continue;
            }
            host.release();
            let raw_bytes = host.scratch_kept();
            to_idle.push((host, raw_bytes));
            projected += 1;
        }
        if !states.is_empty() {
            let mut drain = states.drain(..);
            {
                let mut spare = SPARE_STATES
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                while spare.len() < IDLE_MOST.0 {
                    let Some(current_state) = drain.next() else {
                        break;
                    };
                    spare.push(current_state);
                }
            }
            drop(drain);
        }
        if !to_idle.is_empty() {
            #[allow(clippy::vec_box)]
            let mut overflow: Vec<Box<HostList>> = Vec::new();
            {
                let mut idle = IDLE.lock().unwrap_or_else(|error| error.into_inner());
                for (host, raw_bytes) in to_idle.drain(..) {
                    if idle.0.len() < IDLE_MOST.0 && idle.1 + raw_bytes <= IDLE_MOST.1 {
                        idle.0.push(Idle(host, raw_bytes));
                        idle.1 += raw_bytes;
                    } else {
                        overflow.push(host);
                        #[cfg(feature = "diagnostics")]
                        crate::copystat::add(crate::copystat::C::HostListsOver, 1);
                    }
                }
            }
            drop(overflow);
        }
        crate::host::Reuse::reuse(&mut states);
        crate::host::Reuse::reuse(&mut to_idle);
        if states.capacity() > 0 || to_idle.capacity() > 0 {
            let _ = RECYCLE_SCRATCH.try_with(|s| s.set((states, to_idle)));
        }
        return;
    }
    for (
        index,
        Detached {
            host,
            _uploads,
            _state,
        },
    ) in lists.into_iter().enumerate()
    {
        // The descriptor slots and the upload memory its commands named
        // (the state cleared as dropping it did, and kept for another).
        if let Some(mut current_state) = _state {
            current_state.clear();
            let mut spare = SPARE_STATES
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if spare.len() < IDLE_MOST.0 {
                spare.push(current_state);
            }
        }
        drop(_uploads);
        if !ran.contains(&index) {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::HostListsNotRun, 1);
            continue;
        }
        if IDLE
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .0
            .len()
            >= IDLE_MOST.0
        {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::HostListsOver, 1);
            continue;
        }
        // As the title's reset does: what the list kept for its commands
        // goes; and its allocators' leases.
        host.release();
        let raw_bytes = host.scratch_kept();
        let mut idle = IDLE.lock().unwrap_or_else(|error| error.into_inner());
        if idle.0.len() < IDLE_MOST.0 && idle.1 + raw_bytes <= IDLE_MOST.1 {
            idle.0.push(Idle(host, raw_bytes));
            idle.1 += raw_bytes;
        } else {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::HostListsOver, 1);
        }
    }
}

/// A wait for a memory value recorded into list `this`: the list is cut
/// there (`crate::queue`). On the console the queue runs the
/// list up to the wait, stands there until the value is in memory, and
/// runs on; the list's bottom-of-pipe writes before the wait are done by
/// then, and other queues may be waiting for exactly those. So the
/// recording is cut here: the host list so far is closed and kept as a
/// part of its own ([`Part`]), the title's calls record into a new host
/// list from here on, and the wait stands before that one. A submission
/// then gives the queue the parts in order ([`detach_parts`]).
///
/// A wait before any work (the first call after a reset, or a wait right
/// after another) cuts nothing: it joins the waits before the current
/// host list.
///
/// The host list after a wait begins with no barrier: what another queue
/// wrote before the value, ordered on the console by the signal and the
/// wait alone, ran in an earlier `ExecuteCommandLists` call, whose
/// completion orders it (`crate::barriers`, the module header).
///
/// A bottom-of-pipe value write that a queue may wait for ends its host
/// list too ([`end_at_write`]), so that a waiter goes behind what was
/// recorded before the write and nothing after it.
fn cut(this: This, wait: ValueWait) {
    waited_at(&wait);
    if this.is_null() {
        return;
    }
    seal_rect_wave(this);
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time and is not submitted while it records.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(current) = list.host.as_deref() else {
        return;
    };
    if current.untouched() {
        list.gate.push(wait);
        return;
    }
    let Some(renewed) = fresh_list() else {
        // shortcut: without a new host list the wait stands before the part
        // it was recorded in.
        static ONCE: Once = Once::new();
        ONCE.call_once(|| tracing::warn!("command lists: no host list for the part after a wait; the wait moves to the part's start (said once)"));
        list.gate.push(wait);
        return;
    };
    // The title's queries open here go on in the next part.
    let open = query::hand_over(current);
    current.with_draw_state_recording(|s| s.settle_before_close(current));
    current.close();
    static CUTS: AtomicU64 = AtomicU64::new(0);
    if CUTS.fetch_add(1, Ordering::Relaxed) < 4 {
        tracing::debug!(
            parts = list.earlier.len() + 2,
            "command lists: a list is cut at a wait for a memory value"
        );
    }
    if let Some(finished) = list.host.replace(renewed) {
        if let Some(carried) = finished.take_draw_state()
            && let Some(host) = list.host.as_deref()
        {
            host.attach_draw_state(carried);
        }
        let waits = mem::replace(&mut list.gate, vec![wait]);
        list.earlier.push(Part {
            waits,
            host: finished,
        });
        list.rect_wave_dirty = false;
    }
    // What the title set so far, on the new host list.
    if let Some(host) = list.host.as_deref() {
        host.with_draw_state_recording(|current_state| {
            current_state.replay(host);
            query::take_over(host, open);
        });
    }
}

/// The memory value waits have named, as the 8-byte words they read: a
/// bottom-of-pipe value write into one of them ends its host list
/// ([`end_at_write`]). The title waits for values in slots it keeps for
/// the purpose and writes them every frame (its cross-queue fences), so a
/// slot is named by the first frame's waits; a write into a slot no wait
/// has named yet counts when its flight has run, later than its place,
/// never earlier.
static HAS_WAITED: AtomicBool = AtomicBool::new(false);
static WAITED: RwLock<Option<FastSet<u64>>> = RwLock::new(None);

/// Notes the memory `wait` reads ([`WAITED`]).
fn waited_at(wait: &ValueWait) {
    let (address, raw_bytes) = wait.place();
    if address == 0 {
        return;
    }
    let mut waited = WAITED.write().unwrap_or_else(|error| error.into_inner());
    let data_words = waited.get_or_insert_with(Default::default);
    for data_word in (address as u64 & !7..address as u64 + raw_bytes as u64).step_by(8) {
        data_words.insert(data_word);
    }
    HAS_WAITED.store(true, Ordering::Release);
}

/// Whether a value wait has named any of the `bytes` at `address`
/// ([`WAITED`]).
fn waited(address: u64, raw_bytes: usize) -> bool {
    if !HAS_WAITED.load(Ordering::Acquire) {
        return false;
    }
    let waited = WAITED.read().unwrap_or_else(|error| error.into_inner());
    let Some(data_words) = waited.as_ref() else {
        return false;
    };
    (address & !7..address + raw_bytes as u64)
        .step_by(8)
        .any(|data_word| data_words.contains(&data_word))
}

/// A bottom-of-pipe value write into memory a value wait has named
/// ([`WAITED`]), recorded into list `this`: on the console it is made when
/// the work recorded before it in the queue has run, and a queue waiting
/// for it goes on from there, while the work recorded after it runs on.
/// So the host list so far takes the write as its last thing, is closed
/// and kept as a part of its own ([`Part`], with no wait before the part
/// after it), and the title's calls record into a new host list from here
/// on, which takes what the title set so far, as at a wait ([`cut`]). The
/// submission sends the lists in groups, a fence signal behind each list
/// that ends at such a write (`crate::host::Host::submit`), and a queue
/// waiting for the value goes behind that signal.
///
/// With nothing recorded since a part that ended at a write, and no wait
/// between, the write joins that part: nothing lies between the two
/// places. Without a new host list the write stays in the host list it was
/// recorded in and counts when that one has run (said once, counted).
fn end_at_write(this: This, address: u64, stored: Written, raw_bytes: usize) {
    use crate::queues::{WRITE_ENDED, WRITE_JOINED, WRITE_NO_LIST, write};
    seal_rect_wave(this);
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time and is not submitted while it records.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(current) = list.host.as_deref() else {
        return;
    };
    if list.gate.is_empty()
        && current.untouched()
        && let Some(latest) = list.earlier.last()
        && latest.host.ends_at_write()
    {
        defer_write_on(&latest.host, address, stored, raw_bytes);
        write(WRITE_JOINED);
        return;
    }
    defer_write_on(current, address, stored, raw_bytes);
    let Some(renewed) = fresh_list() else {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                "command lists: no host list for the part after a bottom-of-pipe write; it counts when its list has run \
                 (said once)"
            )
        });
        write(WRITE_NO_LIST);
        return;
    };
    // The title's queries open here go on in the next part.
    let open = query::hand_over(current);
    current.with_draw_state_recording(|s| s.settle_before_close(current));
    current.end_at_write();
    current.close();
    static ENDS: AtomicU64 = AtomicU64::new(0);
    if ENDS.fetch_add(1, Ordering::Relaxed) < 4 {
        tracing::debug!(
            parts = list.earlier.len() + 2,
            address = format_args!("{address:#x}"),
            "command lists: a host list ends at a bottom-of-pipe write a queue may wait for"
        );
    }
    if let Some(finished) = list.host.replace(renewed) {
        if let Some(carried) = finished.take_draw_state()
            && let Some(host) = list.host.as_deref()
        {
            host.attach_draw_state(carried);
        }
        let waits = mem::take(&mut list.gate);
        list.earlier.push(Part {
            waits,
            host: finished,
        });
        list.rect_wave_dirty = false;
    }
    // What the title set so far, on the new host list.
    if let Some(host) = list.host.as_deref() {
        host.with_draw_state_recording(|current_state| {
            current_state.replay(host);
            query::take_over(host, open);
        });
    }
    write(WRITE_ENDED);
}

/// Whether title list `list` recorded a wait for a memory value: then a
/// submission gives it to its queue part by part ([`detach_parts`]).
fn waits_in(list: &List) -> bool {
    !list.gate.is_empty()
        || list
            .earlier
            .iter()
            .any(|this_earlier| !this_earlier.waits.is_empty())
}

/// Whether list `this` recorded a wait for a memory value (with waits cut
/// into lists).
pub(crate) fn cut_list(current: This) -> bool {
    if current.is_null() {
        return false;
    }
    // SAFETY: one of our lists, closed and submitted: nothing records
    // into it.
    waits_in(unsafe { &*current.cast::<List>() })
}

/// What a queue is given for submitted lists that were cut at their waits:
/// the waits it stands at, the host lists it runs once they are met, and
/// the order those run in.
pub(crate) type Parts = Vec<(Vec<ValueWait>, Vec<Detached>, Vec<usize>)>;

/// Takes the host sides of the submitted `lists`, part by part ([`cut`]),
/// leaving each list hostless until reset or repeat, as [`detach`] does.
/// What comes back is in the order the queue runs it: a
/// new entry starts at every part that has waits; host lists without
/// waits join the entry before them. The list's upload memory and draw
/// state (its dynamic descriptor slots) go with its last part, which runs
/// last.
/// shortcut: a list the submission names a second time runs again only if
/// it has no wait and its host lists are in the entry being filled;
/// otherwise the second naming is dropped (logged once).
pub(crate) fn detach_parts(lists: &[This]) -> Parts {
    let mut parts: Parts = vec![(Vec::new(), Vec::new(), Vec::new())];
    // The lists taken: where its host lists are (entry, places), or none
    // for a list with a wait.
    let mut visited: Vec<(This, Option<(usize, Vec<usize>)>)> = Vec::new();
    for &current in lists {
        if current.is_null() {
            continue;
        }
        if let Some((_, location)) = visited.iter().find(|(t, _)| *t == current) {
            match location {
                Some((record, places)) if record + 1 == parts.len() => {
                    parts[*record].2.extend_from_slice(places)
                }
                _ => {
                    static ONCE: Once = Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(
                            "command lists: a list named twice by a submission that waits for memory values runs once \
                             (said once)"
                        )
                    });
                }
            }
            continue;
        }
        // SAFETY: one of our lists, closed and submitted: nothing records
        // into it until the title resets it.
        let list = unsafe { &mut *current.cast_mut().cast::<List>() };
        let Some(host) = take_host(list) else {
            continue;
        };
        taking(
            list,
            list.earlier.first().map_or(&host, |piece| &piece.host),
        );
        let earlier = mem::take(&mut list.earlier);
        let gate = mem::take(&mut list.gate);
        let uploads = mem::take(
            &mut *list
                .uploads
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        );
        let current_state = host.take_draw_state();
        let single = gate.is_empty() && earlier.iter().all(|piece| piece.waits.is_empty());
        let mut pieces: Vec<(Vec<ValueWait>, Detached)> = earlier
            .into_iter()
            .map(|piece| {
                (
                    piece.waits,
                    Detached {
                        host: piece.host,
                        _uploads: Vec::new(),
                        _state: None,
                    },
                )
            })
            .collect();
        pieces.push((
            gate,
            Detached {
                host,
                _uploads: uploads,
                _state: current_state,
            },
        ));
        let mut places = Vec::new();
        for (waits, detached) in pieces {
            if !waits.is_empty() {
                parts.push((waits, Vec::new(), Vec::new()));
            }
            let record = parts.len() - 1;
            let (_, claimed, order) = &mut parts[record];
            let place = claimed.len();
            order.push(place);
            claimed.push(detached);
            places.push(place);
        }
        visited.push((current, single.then(|| (parts.len() - 1, places))));
    }
    // (The first entry is empty if the first list begins with a wait.)
    parts.retain(|(_, claimed, _)| !claimed.is_empty());
    parts
}

fn take_host(list: &mut List) -> Option<Box<HostList>> {
    if list.taken.load(Ordering::Relaxed) {
        spare_list()
    } else {
        list.host.take()
    }
}

/// A submission takes `host`, the first host list of title list `list`:
/// it is told what the title's list holds that the host lists do not show
/// ([`crate::host::Repeat`]). A list submitted again with no reset since
/// (the title's setup lists, recorded once) has a host side given back by
/// then, holding nothing (it is not run): what its first submission ran is
/// not run again, but its pipeline syncs are ([`crate::host::Host`]'s
/// submission).
fn taking(list: &List, host: &HostList) {
    use std::sync::atomic::Ordering::Relaxed;
    let again = list.taken.swap(true, Relaxed);
    if !again {
        list.worked.store(!host.untouched(), Relaxed);
    }
    host.mark(Repeat {
        syncs: list.syncs.load(Relaxed) > 0,
        again,
        worked: again && list.worked.load(Relaxed),
    });
}

/// Takes the host sides of submitted lists without waits for memory values
/// (each once, however often the submission names it): what was taken,
/// and which of them run in what order. A list cut at its bottom-of-pipe
/// writes ([`end_at_write`]) gives its parts in order, its upload memory and
/// draw state going with the last.
pub(crate) fn detach(lists: &[This]) -> (Vec<Detached>, Vec<usize>) {
    let mut claimed: Vec<Detached> = Vec::with_capacity(lists.len());
    // Distinct lists taken so far, with their contiguous `start..end` slice in `taken`.
    let mut seen_inline: [(This, usize, usize); 16] = [(ptr::null(), 0, 0); 16];
    let mut seen_length = 0usize;
    let mut seen_spilled: Vec<(This, usize, usize)> = Vec::new();
    let mut order = Vec::with_capacity(lists.len());
    for &current in lists {
        if current.is_null() {
            continue;
        }
        let seen_slice = if !seen_spilled.is_empty() {
            seen_spilled.as_slice()
        } else {
            &seen_inline[..seen_length]
        };
        if let Some(&(_, begin, finish)) = seen_slice.iter().find(|(t, _, _)| *t == current) {
            order.extend(begin..finish);
            continue;
        }
        // SAFETY: one of our lists, closed and submitted: nothing records
        // into it until the title resets it.
        let list = unsafe { &mut *current.cast_mut().cast::<List>() };
        let Some(host) = take_host(list) else {
            continue;
        };
        taking(
            list,
            list.earlier.first().map_or(&host, |piece| &piece.host),
        );
        let earlier = mem::take(&mut list.earlier);
        let uploads = mem::take(
            &mut *list
                .uploads
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        );
        let current_state = host.take_draw_state();
        let first_place = claimed.len();
        for piece in earlier {
            claimed.push(Detached {
                host: piece.host,
                _uploads: Vec::new(),
                _state: None,
            });
        }
        claimed.push(Detached {
            host,
            _uploads: uploads,
            _state: current_state,
        });
        let end_place = claimed.len();
        order.extend(first_place..end_place);
        if !seen_spilled.is_empty() {
            seen_spilled.push((current, first_place, end_place));
        } else if seen_length < seen_inline.len() {
            seen_inline[seen_length] = (current, first_place, end_place);
            seen_length += 1;
        } else {
            seen_spilled.reserve(lists.len());
            seen_spilled.extend_from_slice(&seen_inline);
            seen_spilled.push((current, first_place, end_place));
        }
    }
    (claimed, order)
}

pub(crate) extern "system" fn create_allocator(
    _: This,
    category: u32,
    interface_id: *const Iid,
    current: *mut This,
) -> HRESULT {
    let allocator = Box::new(Allocator {
        object: Object::new(&ALLOCATOR_FUNCTIONS),
        kind: category,
    });
    object::hand_out(ALLOCATOR, allocator, interface_id, &ALLOCATOR_IIDS, current)
}

/// Lists start open, as in D3D12.
pub(crate) extern "system" fn create_list(
    _: This,
    _nodes: u32,
    category: u32,
    allocator: This,
    pipeline: This,
    interface_id: *const Iid,
    current: *mut This,
) -> HRESULT {
    new_list(category, allocator, pipeline, interface_id, current)
}

/// The console's list creation: type, flags, node mask and barrier batch
/// size in a description.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct ListDesc {
    kind: u32,
    flags: u32,
    nodes: u32,
    barrier_batch: u32,
}

pub(crate) extern "system" fn create_list_x(
    _: This,
    desc: *const ListDesc,
    allocator: This,
    pipeline: This,
    interface_id: *const Iid,
    current: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "command lists: console command list made");
    new_list(desc.kind, allocator, pipeline, interface_id, current)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Made {
    Title,
    Front,
    Back,
}

fn back_list_boxed(category: u32) -> Box<List> {
    boxed(category, ptr::null(), Made::Back)
}

fn boxed(category: u32, pipeline: This, created: Made) -> Box<List> {
    let host = match created {
        Made::Title => crate::host::host().and_then(|value| match value.new_list() {
            Ok(list) => {
                let mut current_state = Box::new(State::default());
                current_state.set_pipeline(pipeline);
                list.attach_draw_state(current_state);
                Some(Box::new(list))
            }
            Err(e) => {
                tracing::warn!(error = %e, "command lists: no host command list");
                None
            }
        }),
        Made::Front | Made::Back => None,
    };
    if created == Made::Front {
        thin::activate_fronts();
    }
    Box::new(List {
        object: match (device::newer(), created == Made::Front) {
            (false, false) => Object::new(&LIST_FUNCTIONS),
            (true, false) => Object::new(&NEWER_LIST_FUNCTIONS),
            (false, true) => Object::new(&THIN_FUNCTIONS),
            (true, true) => Object::new(&NEWER_THIN_FUNCTIONS),
        },
        kind: category,
        put: [0; 5],
        reserved: [0; 64],
        graphics_root_headers: [0; 128],
        compute_root_headers: [0; 128],
        pipeline_shadow: [0; 8],
        newer: [0; 256],
        uploads: Default::default(),
        host,
        earlier: Vec::new(),
        gate: Vec::new(),
        taken: AtomicBool::new(false),
        worked: AtomicBool::new(false),
        syncs: AtomicU32::new(0),
        rect_wave: RectExpandWave::default(),
        rect_wave_dirty: false,
        thin: Default::default(),
    })
}

/// `pipeline` is the list's initial pipeline (null: none), bound until the
/// title sets another, as after a reset.
fn new_list(
    kind: u32,
    allocator: This,
    pipeline: This,
    interface_id: *const Iid,
    current: *mut This,
) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    tracing::debug!(kind, "command lists: made");
    if thin::on() {
        let mut list = boxed(kind, pipeline, Made::Front);
        list.thin
            .get_mut()
            .unwrap_or_else(|error| error.into_inner())
            .begin(kind, pipeline);
        return object::hand_out(LIST, list, interface_id, &LIST_IIDS, current);
    }
    object::hand_out(
        LIST,
        boxed(kind, pipeline, Made::Title),
        interface_id,
        &LIST_IIDS,
        current,
    )
}

extern "system" fn allocator_query(
    current: This,
    interface_id: *const Iid,
    output: *mut This,
) -> HRESULT {
    let located = object::is(interface_id, &ALLOCATOR_IIDS).then_some(current);
    object::answer(ALLOCATOR, interface_id, located, output)
}
extern "system" fn allocator_release(current: This) -> u32 {
    object::release_boxed::<Allocator>(current)
}
/// Nothing is recorded, so there is nothing to free.
extern "system" fn allocator_reset(_: This) -> HRESULT {
    S_OK
}

extern "system" fn list_query(
    current: This,
    interface_id: *const Iid,
    output: *mut This,
) -> HRESULT {
    object::answer(
        LIST,
        interface_id,
        object::is(interface_id, &LIST_IIDS).then_some(current),
        output,
    )
}
extern "system" fn list_release(current: This) -> u32 {
    object::release_boxed::<List>(current)
}
extern "system" fn list_type(current: This) -> u32 {
    // SAFETY: `this` is one of our lists.
    unsafe { (*current.cast::<List>()).kind }
}
extern "system" fn close(current: This) -> HRESULT {
    let _zone = velo_tracy::zone!("list: close");
    seal_rect_wave(current);
    if let Some(host) = host_list(current) {
        let _scope = host.lifecycle_scope();
        host.with_draw_state_recording(|s| s.settle_before_close(host));
        host.flush_draw_state_counts();
        crate::descriptor::host::clear_list_memo(ptr::from_ref(host) as usize);
        host.close();
    }
    S_OK
}
extern "system" fn reset(current: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    velo_tracy::title_thread_name("title: records lists");
    let _zone = velo_tracy::zone!("list: reset");
    dlssfg::discard_recording(current);
    // Every submission of the list has run (submissions are waited for).
    // SAFETY: the title passes one of our lists.
    let uploads = unsafe { &(*current.cast::<List>()).uploads };
    uploads
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
    // The parts of a recording that was cut and never submitted go with it
    // (a submission takes the parts it runs).
    // SAFETY: the title passes one of our lists, and neither records
    // into it nor submits it during its reset.
    let list = unsafe { &mut *current.cast_mut().cast::<List>() };
    list.earlier.clear();
    list.gate.clear();
    list.rect_wave.clear();
    list.rect_wave_dirty = false;
    list.taken.store(false, Ordering::Relaxed);
    list.worked.store(false, Ordering::Relaxed);
    list.syncs.store(0, Ordering::Relaxed);
    if list.host.is_none() {
        list.host = spare_list();
    }
    if let Some(host) = list.host.as_deref() {
        #[cfg(feature = "diagnostics")]
        let started = Instant::now();
        crate::descriptor::host::clear_list_memo(ptr::from_ref(host) as usize);
        host.reset();
        cardzones::own(host, START);
        host.reset_draw_state(pipeline, spare_state);
        #[cfg(feature = "diagnostics")]
        crate::copystat::recorded(started);
    }
    S_OK
}

/// A resource barrier as titles pass it: type, flags, then a resource and
/// either a subresource and two states (transition) or a second resource
/// (aliasing). The same layout as the host's.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Barrier {
    kind: u32,
    flags: u32,
    first: This,
    second: u64,
    last: u64,
}

/// The barrier on host resources, or `None` if it names a resource the host
/// GPU does not have (buffers so far), or is a transition of a texture:
/// recorded here as the texture barrier it stands for
/// (`crate::barriers::title_transition`).
fn host_barrier(host_list: &HostList, barrier: &Barrier) -> Option<Barrier> {
    use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
    use windows::core::Interface;
    // A title texture's host texture is named by enhanced barriers alone
    // (`crate::barriers`): a legacy barrier that names one names no
    // resource on the host, which is every resource. A texture of the
    // layer's own (an object at a loaded handle) is named as it is, and
    // retained on `list` so the COM object stays alive until the command
    // list completes on the GPU.
    let host = |current: This| -> Option<Option<ID3D12Resource>> {
        let (duplicate, _) = resource::host_side(current)?;
        Some(
            duplicate
                .rest()
                .is_some()
                .then(|| duplicate.texture.clone()),
        )
    };
    match barrier.kind {
        0 => {
            // A split barrier's first half: its second half transitions.
            const BEGIN_ONLY: u32 = 1;
            if barrier.flags & BEGIN_ONLY != 0 {
                return None;
            }
            if resource::host_side(barrier.first).is_some() {
                let (subresource, earlier) = (barrier.second as u32, (barrier.second >> 32) as u32);
                crate::barriers::title_transition(
                    host_list,
                    barrier.first as usize,
                    subresource,
                    earlier,
                    barrier.last as u32,
                );
            }
            None
        }
        1 => {
            host_list.note_open_picks();
            let first = if barrier.first.is_null() {
                None
            } else {
                host(barrier.first)?
            };
            let second = if barrier.second == 0 {
                None
            } else {
                host(barrier.second as This)?
            };
            let first_pointer = first.as_ref().map_or(ptr::null(), |this_first| {
                this_first.as_raw().cast_const().cast()
            });
            let second_pointer = second
                .as_ref()
                .map_or(0, |this_second| this_second.as_raw() as u64);
            if let Some(ref this_first) = first {
                host_list.keep(this_first);
            }
            if let Some(ref this_second) = second {
                host_list.keep(this_second);
            }
            Some(Barrier {
                first: first_pointer,
                second: second_pointer,
                ..*barrier
            })
        }
        2 => {
            let retained = if barrier.first.is_null() {
                None
            } else {
                // A depth texture's unordered access is its colour twin's
                // (the host gives the depth texture none): the barrier is
                // on the texture shaders write, one of the layer's own.
                match resource::twin_resource(barrier.first) {
                    Some(twin) => Some(twin.clone()),
                    None => host(barrier.first)?,
                }
            };
            let first_pointer = retained.as_ref().map_or(ptr::null(), |this_retained| {
                this_retained.as_raw().cast_const().cast()
            });
            if let Some(ref this_retained) = retained {
                host_list.keep(this_retained);
            }
            Some(Barrier {
                first: first_pointer,
                ..*barrier
            })
        }
        _ => None,
    }
}

/// An unordered access barrier on every resource: earlier shader writes
/// finish before later work reads or writes.
const UAV_BARRIER: Barrier = Barrier {
    kind: 2,
    flags: 0,
    first: ptr::null(),
    second: 0,
    last: 0,
};

/// Returns the console's barrier "actions" (none).
extern "system" fn barrier(current: This, total: u32, barriers: *const Barrier) -> u32 {
    let _zone = velo_tracy::zone_fine!("list: barrier");
    if total > 0 && !barriers.is_null() {
        note_rect_wave_hazard(current);
        t4_split_before_barrier(current);
    }
    if let Some(list) = host_list(current)
        && !barriers.is_null()
    {
        let _scope = list.recording_scope();
        // SAFETY: the title passes `count` barriers.
        let barriers = unsafe { slice::from_raw_parts(barriers, total as usize) };
        let mut inline = [UAV_BARRIER; 8];
        let mut inline_length = 0usize;
        let mut spilled: Vec<Barrier> = Vec::new();
        let mut push_host = |this_barrier: Barrier| {
            if !spilled.is_empty() {
                spilled.push(this_barrier);
            } else if inline_length < inline.len() {
                inline[inline_length] = this_barrier;
                inline_length += 1;
            } else {
                spilled.reserve(barriers.len().saturating_add(1));
                spilled.extend_from_slice(&inline);
                spilled.push(this_barrier);
            }
        };
        for this_barrier in barriers {
            if let Some(hb) = host_barrier(list, this_barrier) {
                push_host(hb);
            }
        }
        // Buffers have host copies, not resources the barrier can name:
        // a barrier on one waits for every shader write before it.
        if barriers.iter().any(|this_barrier| {
            this_barrier.kind != 1
                && !this_barrier.first.is_null()
                && resource::buffer_bytes(this_barrier.first).is_some()
        }) {
            push_host(UAV_BARRIER);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::WaitsForBuffers, 1);
        }
        let host_slice: &[Barrier] = if !spilled.is_empty() {
            spilled.as_slice()
        } else {
            &inline[..inline_length]
        };
        if !host_slice.is_empty() {
            if t4::enabled() {
                list.t4_join_before_barrier();
            }
            crate::barriers::flush(list);
            #[cfg(feature = "diagnostics")]
            crate::barriers::other_barrier(list);
            use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
            const _: () = assert!(size_of::<Barrier>() == size_of::<D3D12_RESOURCE_BARRIER>());
            // SAFETY: the same layout; borrowed resource pointers, never
            // released through this slice.
            let host = unsafe {
                slice::from_raw_parts(
                    host_slice.as_ptr().cast::<D3D12_RESOURCE_BARRIER>(),
                    host_slice.len(),
                )
            };
            list.mark_work();
            list.bump_indirect_epoch();
            // SAFETY: an open list and live resources.
            unsafe { list.list.ResourceBarrier(host) };
        }
    }
    0
}

/// A command of the title's about to be recorded into the list uses
/// title texture `resource` in a way that needs legacy state `state`
/// (`crate::host::HostList::uses`): nothing for a resource with no host
/// texture.
#[cfg_attr(feature = "diagnostics", track_caller)]
pub(crate) fn uses(host_list: &HostList, resource: This, current_state: u32) {
    if let Some((duplicate, _)) = resource::host_side(resource) {
        host_list.uses(resource, &duplicate, current_state);
    }
}

const COPY_DEST: u32 = 0x400;
const COPY_SOURCE: u32 = 0x800;

/// `len` bytes at `offset` of a title buffer, if they are inside it.
fn buffer_range(buffer: This, offset: u64, len: u64) -> Option<*mut u8> {
    let (payload, size) = resource::buffer_bytes(buffer)?;
    let finish = offset.checked_add(len)?;
    if finish > size {
        tracing::warn!(
            offset,
            len,
            size,
            "copies: a range reaches outside its buffer"
        );
        return None;
    }
    // SAFETY: inside the buffer, checked above.
    Some(unsafe { payload.add(offset as usize) })
}

/// A GPU copy of the title's, `len` bytes from title address `src` to
/// `dst`, of which a side is memory the GPU owns
/// (`crate::regions::owned`), or whose source lies in a buffer object of
/// `crate::bufobj`'s class: recorded where the list stands, on the card,
/// from the source's host copy into the destination's. A side the GPU does
/// not own is handled as a shader's read or write of its copy: the source
/// brought up to date from title memory before the lists, the destination
/// declared written and put back into title memory after the submission. A
/// buffer object's copy holds the object's bytes as they were at the
/// recording (its first use uploads them; `tex_cmd_copy`'s staging buffer
/// is released right after the copy is recorded). False otherwise: the copy
/// is done in title memory at submission, as before.
fn on_card(location: u64, length: u64) -> bool {
    regions::owned(location as usize, length as usize)
        || gut_uma::owns(location as usize, length as usize)
}

fn card_only(location: u64, length: u64) -> bool {
    regions::owned(location as usize, length as usize)
        || gut_uma::card_only(location as usize, length as usize)
}

pub(crate) fn copy_owned(host_list: &HostList, target: u64, source: u64, length: u64) -> bool {
    let n = length as usize;
    // A buffer object of the class as the destination leaves it first: the
    // copy then finds its mirrored copy.
    bufobj::destination(target as usize, n);
    // The fed heap (`crate::heapfeed`) as either side: its card buffer holds
    // what the card wrote there, and a copy into it made in title memory
    // would not reach it.
    // A piece (`crate::pieces`) as either side: its bytes are on the card
    // only.
    let only_on_card = card_only(target, length)
        || card_only(source, length)
        || heapfeed::holds(target, length)
        || heapfeed::holds(source, length)
        || pieces::holds(target, length)
        || pieces::holds(source, length);
    let owned_side = only_on_card || on_card(target, length) || on_card(source, length);
    if length == 0 || !(owned_side || bufobj::in_one(source as usize, n)) {
        // Partly over a taken buffer (`crate::wcheap`): made in title
        // memory, whose bytes there are not the GPU's (counted).
        if length > 0
            && (regions::touches_taken(target as usize, n)
                || regions::touches_taken(source as usize, n))
        {
            regions::refused(Refused::CopyPart, target as usize, n);
        }
        return false;
    }
    let (Some(origin), Some(to), Some(host)) = (
        shadow::find(source, length),
        shadow::find(target, length),
        crate::host::host(),
    ) else {
        // Only a buffer object's source: done in title memory, which holds
        // its bytes.
        if !only_on_card {
            return false;
        }
        regions::refused(Refused::Copy, target as usize, n);
        return true;
    };
    if origin.left(source) < length || to.left(target) < length {
        if !only_on_card {
            return false;
        }
        regions::refused(Refused::Copy, target as usize, n);
        return true;
    }
    origin.refresh(
        host_list,
        source,
        length,
        Ask::sized(Who::CopySource, length),
    );
    to.refresh(host_list, target, length, Ask::sized(Who::CopyDest, length));
    to.gpu_writes(host_list, target, length);
    let (location, into) = (origin.offset(source), to.offset(target));
    #[cfg(feature = "diagnostics")]
    if owned_side {
        regions::on_card(target as usize, source as usize, n);
        host_list.note_op(|| format!("title copy {source:#x} -> {target:#x} ({length:#x} bytes) on the card, memory the GPU owns"));
    } else {
        host_list.note_op(|| format!("title copy {source:#x} -> {target:#x} ({length:#x} bytes) on the card, from a buffer object's copy"));
    }
    crate::barriers::wait(host_list, Wait::BufferCopyBefore);
    host_list.mark_work();
    host_list.bump_indirect_epoch();
    // SAFETY: an open list; the ranges lie in the live buffers (checked
    // above), which the list keeps.
    unsafe {
        if Arc::ptr_eq(&origin, &to) {
            // One buffer: through one of the list's own.
            use windows::Win32::Graphics::Direct3D12::{
                D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
            };
            let Some(through) = host.uav_buffer(Pool::Bind, length) else {
                regions::refused(Refused::Copy, target as usize, n);
                return true;
            };
            host_list
                .list
                .CopyBufferRegion(&through, 0, &origin.buffer, location, length);
            // The temporary becomes the source and the original buffer
            // becomes the destination within this ExecuteCommandLists scope.
            host_list.list.ResourceBarrier(&[
                crate::host::transition(
                    &through,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                ),
                crate::host::transition(
                    &origin.buffer,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                ),
            ]);
            crate::barriers::wait(host_list, Wait::CopyBetween);
            host_list
                .list
                .CopyBufferRegion(&to.buffer, into, &through, 0, length);
            host_list.keep(&through);
        } else {
            host_list
                .list
                .CopyBufferRegion(&to.buffer, into, &origin.buffer, location, length);
        }
    }
    crate::barriers::wait(host_list, Wait::BufferCopyAfter);
    true
}

/// Buffer to buffer: both are host memory, copied at submission (on the
/// card where a side is memory the GPU owns, [`copy_owned`]).
extern "system" fn copy_buffer_region(
    current: This,
    target: This,
    target_offset: u64,
    source: This,
    source_offset: u64,
    length: u64,
) {
    let _zone = velo_tracy::zone_fine!("list: copy buffer region");
    note_rect_wave_hazard(current);
    if let Some(list) = host_list(current)
        && let Some(destination) = buffer_range(target, target_offset, length)
        && let Some(origin) = buffer_range(source, source_offset, length)
    {
        let _scope = list.recording_scope();
        if !rt::size_copied(list, destination as usize, origin as usize, length)
            && !copy_owned(list, destination as u64, origin as u64, length)
        {
            list.defer_copy(destination, origin, length as usize, StepFrom::CopyRegion);
        }
    }
}

/// Whether one of two resources is a target in a stand-in format and the
/// other is not ([`crate::resource::target_format`]): their texels differ
/// in size, so the host cannot copy between them (logged once).
fn unlike(dst: This, src: This) -> bool {
    let unlike = resource::stands_in(dst) != resource::stands_in(src);
    if unlike {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            tracing::warn!(?dst, ?src, "copies: a copy between a stand-in target and title-format texels skipped (said once)")
        });
    }
    unlike
}

extern "system" fn copy_resource(current: This, target: This, source: This) {
    let _zone = velo_tracy::zone_fine!("list: copy resource");
    note_rect_wave_hazard(current);
    let Some(list) = host_list(current) else {
        return;
    };
    let _scope = list.recording_scope();
    if let (Some(destination), Some(origin)) = (
        resource::host_resource(target),
        resource::host_resource(source),
    ) {
        use windows::core::Interface;
        if destination.as_raw() == origin.as_raw() || unlike(target, source) {
            return;
        }
        // A source the title fills holds what its statements put there
        // (diagnostics: a use before any, counted).
        #[cfg(feature = "diagnostics")]
        if texture::title_written(origin) {
            texture::used(source);
        }
        uses(list, target, COPY_DEST);
        uses(list, source, COPY_SOURCE);
        texture::host_written(target);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("copy resource {source:?} to {target:?}"));
        crate::barriers::flush(list);
        list.mark_work();
        list.bump_indirect_epoch();
        // SAFETY: an open list and live textures.
        unsafe { list.list.CopyResource(destination, origin) };
    } else if let (Some((destination, left)), Some((origin, right))) = (
        resource::buffer_bytes(target),
        resource::buffer_bytes(source),
    ) && !copy_owned(list, destination as u64, origin as u64, left.min(right))
    {
        list.defer_copy(
            destination,
            origin,
            left.min(right) as usize,
            StepFrom::CopyResource,
        );
    }
}

extern "system" fn copy_resource_x(current: This, target: This, source: This, _flags: u32) {
    copy_resource(current, target, source);
}

/// A copy location as titles pass it, laid out as the host's: a resource,
/// then a subresource index (type 0) or a placed footprint (type 1).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CopyLocation {
    resource: This,
    kind: u32,
    footprint: crate::resource::PlacedFootprint,
}

/// Texture to texture on the GPU; buffer to texture through an upload
/// buffer filled at submission. Texture to buffer (read back) is not done
/// yet.
extern "system" fn copy_texture_region(
    current: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    let _zone = velo_tracy::zone_fine!("list: copy texture region");
    note_rect_wave_hazard(current);
    use windows::Win32::Graphics::Direct3D12::{D3D12_BOX, D3D12_TEXTURE_COPY_LOCATION};
    use windows::core::Interface;
    const FOOTPRINT: u32 = 1;
    // SAFETY: the title passes both locations (null is tolerated).
    let (Some(list), Some(&dst), Some(&src)) =
        (host_list(current), unsafe { dst.as_ref() }, unsafe {
            src.as_ref()
        })
    else {
        return;
    };
    let _scope = list.recording_scope();
    let Some(destination) = resource::host_resource(dst.resource) else {
        // Texture to buffer: a read back. The list copies the texels
        // into a host buffer of ours; once it has run they go to the
        // title's buffer (`HostList::defer_read_back`).
        // The title reads two tiny float targets back every frame (5x1
        // and 1x1 RGBA32F, 80 and 16 bytes: one run), and read a buffer
        // nobody wrote.
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        let made = read_back(list, dst, x, y, z, src, source_box);
        if n <= 16 || n.is_multiple_of(4096) || made.is_err() {
            static REFUSED: AtomicU64 = AtomicU64::new(0);
            if made.is_err() && REFUSED.fetch_add(1, Ordering::Relaxed) >= 16 {
                return;
            }
            let source = resource::host_resource(src.resource).map(|item| {
                // SAFETY: a live resource.
                let d = unsafe { item.GetDesc() };
                format!(
                    "{}x{} f{} mips {}",
                    d.Width, d.Height, d.Format.0, d.MipLevels
                )
            });
            tracing::debug!(
                copies = n,
                made = ?made,
                source = ?source,
                source_kind = src.kind,
                destination_kind = dst.kind,
                destination_offset = dst.footprint.offset,
                destination_bytes = ?dst.footprint.bytes(),
                "copies: a texture to buffer copy (a read back)"
            );
        }
        return;
    };
    if unlike(dst.resource, src.resource) {
        return;
    }
    let mut origin = src;
    let _upload; // keeps the source alive while this call records it
    #[cfg(feature = "diagnostics")]
    let mut read = None;
    if src.kind == FOOTPRINT {
        let (Some(host), Some(raw_bytes)) = (crate::host::host(), src.footprint.bytes()) else {
            return;
        };
        let Some(payload) = buffer_range(src.resource, src.footprint.offset, raw_bytes) else {
            return;
        };
        // Memory the GPU owns: from its host copy, on the card.
        let positioned = if on_card(payload as u64, raw_bytes) {
            owned_footprint_source(list, host, payload as u64, raw_bytes)
        } else {
            None
        };
        let (buffer, displacement) = if let Some(positioned) = positioned {
            positioned
        } else if card_only(payload as u64, raw_bytes) {
            return;
        } else {
            let Some((buffer, staging)) = list.upload(host, raw_bytes) else {
                return;
            };
            // The list owns this mapped D3D12 upload buffer. Wine can report
            // its address as MEM_FREE, so use the host-upload path.
            list.defer_fill(
                staging,
                payload,
                raw_bytes as usize,
                StepFrom::FillFootprint,
            );
            (buffer, 0)
        };
        origin.resource = buffer.as_raw().cast_const().cast();
        origin.footprint.offset = displacement;
        #[cfg(feature = "diagnostics")]
        {
            // SAFETY: a live buffer.
            read = Some((
                unsafe { buffer.GetGPUVirtualAddress() } + displacement,
                raw_bytes,
            ));
        }
        _upload = buffer;
    } else {
        let Some(texture) = resource::host_resource(src.resource) else {
            return;
        };
        if dst.kind == 0
            && src.kind == 0
            && destination.as_raw() == texture.as_raw()
            && dst.footprint.offset as u32 == src.footprint.offset as u32
        {
            return;
        }
        #[cfg(feature = "diagnostics")]
        if texture::title_written(texture) {
            texture::used(src.resource);
        }
        uses(list, src.resource, COPY_SOURCE);
        origin.resource = texture.as_raw().cast_const().cast();
    }
    uses(list, dst.resource, COPY_DEST);
    texture::host_written(dst.resource);
    let mut to_location = dst;
    to_location.resource = destination.as_raw().cast_const().cast();
    let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
    #[cfg(feature = "diagnostics")]
    {
        let contents = || {
            // SAFETY: a live texture; the box is the title's or null.
            let (d, b) = unsafe {
                (
                    destination.GetDesc(),
                    host_box.map(|this_host_box| *this_host_box),
                )
            };
            format!(
                "copy to {:?} {}x{} f{} sub/kind {} at {x},{y},{z} from {:?} kind {} footprint {:?} box {b:?}",
                dst.resource,
                d.Width,
                d.Height,
                d.Format.0,
                dst.kind,
                src.resource,
                src.kind,
                (src.kind == FOOTPRINT).then_some(src.footprint)
            )
        };
        match read {
            Some(span) => list.note_read(contents, span),
            None => list.note_op(contents),
        }
    }
    const _: () = assert!(size_of::<CopyLocation>() == size_of::<D3D12_TEXTURE_COPY_LOCATION>());
    crate::barriers::flush(list);
    list.mark_work();
    list.bump_indirect_epoch();
    // SAFETY: an open list; both locations in the host's layout, naming
    // live resources; the box is the title's (same layout).
    unsafe {
        list.list.CopyTextureRegion(
            (&raw const to_location).cast(),
            x,
            y,
            z,
            (&raw const origin).cast(),
            host_box,
        )
    };
}

/// The buffer and offset a buffer-to-texture copy reads `bytes` of title
/// memory at `data` from, memory the GPU owns: its host copy, where the
/// offset suits a placed footprint (512 bytes); else a buffer of the list's
/// own the bytes are first copied into on the card. `None` (said once) if
/// there is no host copy.
fn owned_footprint_source(
    host_list: &HostList,
    host: &Host,
    payload: u64,
    raw_bytes: u64,
) -> Option<(Win32::Graphics::Direct3D12::ID3D12Resource, u64)> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT,
    };
    let Some(shadow) =
        shadow::find(payload, raw_bytes).filter(|item| item.left(payload) >= raw_bytes)
    else {
        regions::refused(Refused::Copy, payload as usize, raw_bytes as usize);
        return None;
    };
    shadow.refresh(
        host_list,
        payload,
        raw_bytes,
        Ask::sized(Who::CopySource, raw_bytes),
    );
    #[cfg(feature = "diagnostics")]
    regions::on_card(0, payload as usize, raw_bytes as usize);
    let location = shadow.offset(payload);
    crate::barriers::wait(host_list, Wait::BufferCopyBefore);
    if location.is_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT)) {
        return Some((shadow.buffer.clone(), location));
    }
    let Some(through) = host.uav_buffer(Pool::Bind, raw_bytes) else {
        regions::refused(Refused::Copy, payload as usize, raw_bytes as usize);
        return None;
    };
    host_list.mark_work();
    host_list.bump_indirect_epoch();
    // SAFETY: an open list; the range lies in the live copy (checked
    // above); `through` is fresh, so in the common state until this copy.
    unsafe {
        host_list
            .list
            .CopyBufferRegion(&through, 0, &shadow.buffer, location, raw_bytes);
        host_list.list.ResourceBarrier(&[crate::host::transition(
            &through,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
    }
    host_list.keep(&through);
    Some((through, 0))
}

/// Records a texture to buffer copy (a read back) of [`copy_texture_region`]
/// into `list`, or says why not.
#[allow(clippy::too_many_arguments)] // the method's own arguments
fn read_back(
    host_list: &HostList,
    target: CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    source: CopyLocation,
    source_box: *const [u32; 6],
) -> Result<(), &'static str> {
    use windows::Win32::Graphics::Direct3D12::D3D12_BOX;
    use windows::core::Interface;
    const FOOTPRINT: u32 = 1;
    if target.kind != FOOTPRINT || source.kind == FOOTPRINT {
        return Err("not a texture subresource into a placed footprint");
    }
    if (x, y, z) != (0, 0, 0) {
        return Err("a destination corner other than the footprint's");
    }
    let host = crate::host::host().ok_or("no host")?;
    let (footprint, [size, table_row, table_rows, pitch]) =
        target.footprint.host_rows().ok_or("an unknown format")?;
    // The title's buffer holds every row at its own pitch.
    let raw_bytes = pitch * (table_rows - 1) + table_row;
    let payload = buffer_range(target.resource, target.footprint.offset, raw_bytes)
        .ok_or("a destination outside its buffer")?;
    // A buffer object of `crate::bufobj`'s class there leaves it: the texels
    // go to title memory.
    bufobj::destination(payload as usize, raw_bytes as usize);
    let texture = resource::host_resource(source.resource).ok_or("no host texture")?;
    // Memory the GPU owns: straight into its host copy, on the card, where
    // the title's rows are pitched as the host's and the offset suits a
    // placed footprint; else not made (said once).
    use windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT;
    let mut title = target.footprint;
    title.offset = 0;
    let duplicate = on_card(payload as u64, raw_bytes)
        .then(|| shadow::find(payload as u64, raw_bytes))
        .flatten()
        .filter(|item| item.left(payload as u64) >= raw_bytes)
        .filter(|item| {
            title == footprint
                && item
                    .offset(payload as u64)
                    .is_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT))
        });
    if duplicate.is_none() && card_only(payload as u64, raw_bytes) {
        regions::refused(Refused::ReadBack, payload as usize, raw_bytes as usize);
        return Err("into memory the GPU owns, with rows or an offset the host cannot copy to");
    }
    let owned = if let Some(duplicate) = duplicate {
        duplicate.refresh(
            host_list,
            payload as u64,
            raw_bytes,
            Ask::sized(Who::CopyDest, raw_bytes as u64),
        );
        duplicate.gpu_writes(host_list, payload as u64, raw_bytes);
        #[cfg(feature = "diagnostics")]
        regions::on_card(payload as usize, 0, raw_bytes as usize);
        title.offset = duplicate.offset(payload as u64);
        Some((duplicate.buffer.clone(), title))
    } else {
        None
    };
    if let Some((buffer, positioned)) = owned {
        #[cfg(feature = "diagnostics")]
        if texture::title_written(texture) {
            texture::used(source.resource);
        }
        uses(host_list, source.resource, COPY_SOURCE);
        let mut origin = source;
        origin.resource = texture.as_raw().cast_const().cast();
        let mut to = target;
        to.resource = buffer.as_raw().cast_const().cast();
        to.footprint = positioned;
        let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
        crate::barriers::wait(host_list, Wait::BufferCopyBefore);
        host_list.mark_work();
        host_list.bump_indirect_epoch();
        // SAFETY: an open list; both locations in the host's layout, naming
        // a live texture and the live host copy, which the list keeps; the
        // footprint lies in the copy (checked above); the box is the
        // title's.
        unsafe {
            host_list.list.CopyTextureRegion(
                (&raw const to).cast(),
                0,
                0,
                0,
                (&raw const origin).cast(),
                host_box,
            )
        };
        crate::barriers::wait(host_list, Wait::BufferCopyAfter);
        return Ok(());
    }
    let buffer = host
        .read_back_buffer(Pool::ReadBack, size)
        .ok_or("no read-back buffer")?;
    #[cfg(feature = "diagnostics")]
    if texture::title_written(texture) {
        texture::used(source.resource);
    }
    uses(host_list, source.resource, COPY_SOURCE);
    let mut origin = source;
    origin.resource = texture.as_raw().cast_const().cast();
    let mut to = target;
    to.resource = buffer.as_raw().cast_const().cast();
    to.footprint = footprint;
    let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
    #[cfg(feature = "diagnostics")]
    host_list.note_op(|| {
        format!(
            "read back of {:?} sub {} into buffer {:?}+{:#x}: {table_rows} rows of {table_row} bytes",
            source.resource, source.footprint.offset as u32, target.resource, target.footprint.offset
        )
    });
    crate::barriers::flush(host_list);
    host_list.mark_work();
    host_list.bump_indirect_epoch();
    // SAFETY: an open list; both locations in the host's layout (asserted
    // in `copy_texture_region`), naming a live texture and our buffer, which
    // the list keeps until it is reset; the box is the title's.
    unsafe {
        host_list.list.CopyTextureRegion(
            (&raw const to).cast(),
            0,
            0,
            0,
            (&raw const origin).cast(),
            host_box,
        )
    };
    host_list.defer_read_back(
        buffer,
        payload,
        [table_row as usize, table_rows as usize, pitch as usize],
    );
    Ok(())
}

/// The title's copy of a readback item's level, where it states it
/// (`gctx_copy_from_texture_memory_q`, `crate::copyback::buffers`
/// `item_copy`): subresource `subresource` of title texture `resource` into
/// the item's block `buffer` at `footprint`, recorded in title list `this`
/// where it stands, as a read back of [`copy_texture_region`]'s.
/// False if there is no list or host copy.
pub(crate) fn copy_into_block(
    current: This,
    resource: This,
    subresource: u32,
    buffer: &Win32::Graphics::Direct3D12::ID3D12Resource,
    footprint: Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) -> bool {
    use windows::Win32::Graphics::Direct3D12::*;
    let (Some(list), Some(duplicate)) = (host_list(current), resource::host_copy(resource)) else {
        return false;
    };
    let _scope = list.recording_scope();
    let texture = &duplicate.texture;
    #[cfg(feature = "diagnostics")]
    if texture::title_written(texture) {
        texture::used(resource);
    }
    uses(list, resource, COPY_SOURCE);
    // Title-managed textures (`rest().is_none()`) may be in a non-COPY_SOURCE
    // layout (e.g. RENDER_TARGET or UNORDERED_ACCESS) when `copy_into_block`
    // fires inside a title list. Bracket the subresource around the copy, or
    // emit CopyBefore/CopyAfter waits when the layout already holds COPY_SOURCE.
    let bracket = if duplicate.rest().is_none() {
        list.layout_of_now(&duplicate, subresource)
            .filter(|&this_item| !crate::barriers::holds(this_item, ACCESS_COPY_SOURCE))
            .map(|this_item| {
                crate::barriers::around(
                    texture,
                    [subresource, 0, 0, 0, 0, 0],
                    this_item,
                    ACCESS_COPY_SOURCE,
                )
            })
    } else {
        None
    };
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("copy of {resource:?} sub {subresource} into a readback item's block"));
    list.mark_work();
    list.bump_indirect_epoch();
    if let Some([to_barrier, _]) = bracket {
        crate::barriers::flush(list);
        crate::barriers::record_textures(&list.list, &[to_barrier]);
    } else if duplicate.rest().is_none() {
        crate::barriers::wait(list, Wait::CopyBefore);
    } else {
        crate::barriers::flush(list);
    }
    // SAFETY: an open list; a live texture and our buffer, which the list
    // keeps until it is reset; the footprint lies in the buffer.
    unsafe {
        let destination = D3D12_TEXTURE_COPY_LOCATION {
            pResource: mem::transmute_copy(buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        let origin = D3D12_TEXTURE_COPY_LOCATION {
            pResource: mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: subresource,
            },
        };
        list.list
            .CopyTextureRegion(&destination, 0, 0, 0, &origin, None);
    }
    if let Some([_, from_barrier]) = bracket {
        crate::barriers::record_textures(&list.list, &[from_barrier]);
    } else if duplicate.rest().is_none() {
        crate::barriers::wait(list, Wait::CopyAfter);
    }
    list.keep(buffer);
    true
}

#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    current: This,
    target: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    source: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(current, target, x, y, z, source, source_box);
}

#[derive(Clone, Copy)]
struct ResolveSide {
    desc: D3D12_RESOURCE_DESC,
    shape: [u32; 3],
    sub: u32,
}

impl ResolveSide {
    fn mip_extent(self) -> Option<(u64, u32)> {
        let [mips, slices, planes] = self.shape;
        if self.sub >= mips.checked_mul(slices)?.checked_mul(planes)? {
            return None;
        }
        let mip_level = self.sub % mips;
        Some((
            self.desc.Width.checked_shr(mip_level)?.max(1),
            self.desc.Height.checked_shr(mip_level)?.max(1),
        ))
    }
}

#[derive(Debug, PartialEq)]
enum ResolveOp {
    Full,
    Region(i32, i32),
}

fn plan_resolve(
    target: ResolveSide,
    source: ResolveSide,
    strict: bool,
) -> Result<ResolveOp, &'static str> {
    let (left, b) = (target.desc, source.desc);
    let same_base = (left.Width, left.Height) == (b.Width, b.Height);
    if !strict {
        return Ok(if same_base {
            ResolveOp::Full
        } else {
            ResolveOp::Region(
                left.Width.min(b.Width) as i32,
                left.Height.min(b.Height) as i32,
            )
        });
    }
    if left.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || b.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
    {
        return Err("both resources must be 2D textures");
    }
    if left.SampleDesc.Count != 1 || b.SampleDesc.Count <= 1 {
        return Err("the source must be multisampled and the destination single-sampled");
    }
    let target_extent = target
        .mip_extent()
        .ok_or("invalid destination subresource")?;
    let source_extent = source.mip_extent().ok_or("invalid source subresource")?;
    if same_base && left.DepthOrArraySize == b.DepthOrArraySize && target_extent == source_extent {
        return Ok(ResolveOp::Full);
    }
    // The console clips a larger source to the destination.
    let right = i32::try_from(target_extent.0.min(source_extent.0))
        .map_err(|_| "resolve width exceeds RECT")?;
    let bottom = i32::try_from(target_extent.1.min(source_extent.1))
        .map_err(|_| "resolve height exceeds RECT")?;
    Ok(ResolveOp::Region(right, bottom))
}

const STRICT_MSAA_RESOLVE_ENV: &str = "VELO_STRICT_MSAA_RESOLVE";

fn strict_msaa_resolve() -> bool {
    static STRICT: OnceLock<bool> = OnceLock::new();
    *STRICT.get_or_init(|| env::var_os(STRICT_MSAA_RESOLVE_ENV).as_deref() != Some(OsStr::new("0")))
}

fn resolve_op(
    dst: ResolveSide,
    src: ResolveSide,
    strict: bool,
    skipped: &AtomicU64,
) -> Option<ResolveOp> {
    match plan_resolve(dst, src, strict) {
        Ok(operation) => Some(operation),
        Err(reason) => {
            if skipped.fetch_add(1, Ordering::Relaxed) == 0 {
                tracing::warn!(
                    reason,
                    dst_sub = dst.sub,
                    src_sub = src.sub,
                    "invalid MSAA resolve skipped (said once; counted)"
                );
            }
            None
        }
    }
}

extern "system" fn resolve(
    current: This,
    target: This,
    target_sub: u32,
    source: This,
    source_sub: u32,
    format: u32,
) {
    let _zone = velo_tracy::zone_fine!("list: resolve");
    note_rect_wave_hazard(current);
    if let Some(list) = host_list(current)
        && let (Some(destination), Some(origin)) =
            (resource::host_copy(target), resource::host_copy(source))
    {
        const RESOLVE_DEST: u32 = 0x1000;
        const RESOLVE_SOURCE: u32 = 0x2000;
        if unlike(target, source) {
            return;
        }
        // SAFETY: both resources belong to the live host copies above.
        let (a, b) = unsafe { (destination.texture.GetDesc(), origin.texture.GetDesc()) };
        static SKIPPED: AtomicU64 = AtomicU64::new(0);
        let Some(operation) = resolve_op(
            ResolveSide {
                desc: a,
                shape: destination.shape(),
                sub: target_sub,
            },
            ResolveSide {
                desc: b,
                shape: origin.shape(),
                sub: source_sub,
            },
            strict_msaa_resolve(),
            &SKIPPED,
        ) else {
            return;
        };
        let _scope = list.recording_scope();
        list.uses(target, &destination, RESOLVE_DEST);
        list.uses(source, &origin, RESOLVE_SOURCE);
        texture::host_written(target);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("resolve {source:?} to {target:?} format {format}"));
        crate::barriers::flush(list);
        list.mark_work();
        list.bump_indirect_epoch();
        // SAFETY: an open list retaining both textures through its recorded
        // uses. Strict mode validates the subresources and region.
        unsafe {
            let format = if resource::stands_in(target) {
                a.Format
            } else {
                DXGI_FORMAT(format as i32)
            };
            match operation {
                ResolveOp::Full => list.list.ResolveSubresource(
                    &destination.texture,
                    target_sub,
                    &origin.texture,
                    source_sub,
                    format,
                ),
                ResolveOp::Region(right, bottom) => {
                    let area = RECT {
                        left: 0,
                        top: 0,
                        right,
                        bottom,
                    };
                    list.list7.ResolveSubresourceRegion(
                        &destination.texture,
                        target_sub,
                        0,
                        0,
                        &origin.texture,
                        source_sub,
                        Some(&area),
                        format,
                        D3D12_RESOLVE_MODE_AVERAGE,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod recorder_report_tests {
    use super::FusedRecorder;

    #[test]
    fn try_rec_ref_gives_up_while_another_thread_holds_the_recorder() {
        let recorder = FusedRecorder::<u32, ()>::new(5);
        let (retained, held_rx) = std::sync::mpsc::channel();
        let (finished, done_rx) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let recorder = &recorder;
            scope.spawn(move || {
                let _recording = recorder.rec_mut(false);
                retained.send(()).unwrap();
                done_rx.recv().unwrap();
            });
            held_rx.recv().unwrap();
            assert!(recorder.try_rec_ref(64).is_none());
            finished.send(()).unwrap();
        });
        assert_eq!(recorder.try_rec_ref(64).as_deref(), Some(&5));
    }

    #[test]
    fn try_rec_ref_declines_a_recorder_this_thread_is_changing() {
        let recorder = FusedRecorder::<u32, ()>::new(9);
        let recording = recorder.rec_mut(false);
        assert!(recorder.try_rec_ref(64).is_none());
        drop(recording);
        let first = recorder.try_rec_ref(64);
        assert_eq!(first.as_deref(), Some(&9));
        assert_eq!(recorder.try_rec_ref(64).as_deref(), Some(&9));
    }
}

#[cfg(test)]
mod msaa_resolve_tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

    fn side(width: u64, height: u32, samples: u32, shape: [u32; 3], sub: u32) -> ResolveSide {
        ResolveSide {
            desc: D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: width,
                Height: height,
                DepthOrArraySize: shape[1] as u16,
                MipLevels: shape[0] as u16,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: samples,
                    Quality: 0,
                },
                ..Default::default()
            },
            shape,
            sub,
        }
    }

    #[test]
    fn equal_selected_extents_and_array_sizes_allow_a_full_resolve() {
        let target = side(1024, 512, 1, [3, 2, 1], 3);
        let source = side(1024, 512, 4, [1, 2, 1], 1);
        let skipped = AtomicU64::new(0);
        assert_eq!(
            resolve_op(target, source, true, &skipped),
            Some(ResolveOp::Full)
        );
        let smaller_array = side(1024, 512, 4, [1, 1, 1], 0);
        assert_eq!(
            resolve_op(target, smaller_array, true, &skipped),
            Some(ResolveOp::Region(1024, 512))
        );
        assert_eq!(skipped.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_region_is_clamped_to_both_selected_mips() {
        let target = side(1024, 512, 1, [3, 2, 2], 10);
        let source = side(500, 600, 4, [1, 2, 2], 3);
        assert_eq!(
            plan_resolve(target, source, true),
            Ok(ResolveOp::Region(500, 256))
        );
        let small_mip = side(4, 1, 1, [3, 1, 1], 2);
        assert_eq!(
            plan_resolve(small_mip, source, true),
            Ok(ResolveOp::Region(1, 1))
        );
        let equal_base = side(1024, 512, 4, [1, 2, 2], 3);
        assert_eq!(
            plan_resolve(target, equal_base, true),
            Ok(ResolveOp::Region(512, 256))
        );
    }

    #[test]
    fn invalid_resolves_are_skipped_and_counted() {
        let target = side(1024, 512, 1, [2, 2, 2], 7);
        let source = side(1024, 512, 4, [1, 2, 2], 3);
        let mut non_2d = source;
        non_2d.desc.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        let invalid = [
            (target, non_2d),
            (target, side(1024, 512, 1, [1, 2, 2], 3)),
            (side(1024, 512, 4, [1, 2, 2], 3), source),
            (ResolveSide { sub: 8, ..target }, source),
            (target, ResolveSide { sub: 4, ..source }),
            (
                ResolveSide {
                    shape: [0, 2, 2],
                    ..target
                },
                source,
            ),
        ];
        let skipped = AtomicU64::new(0);
        for (index, (target, source)) in invalid.into_iter().enumerate() {
            assert_eq!(resolve_op(target, source, true, &skipped), None);
            assert_eq!(skipped.load(Ordering::Relaxed), index as u64 + 1);
        }
    }

    #[test]
    fn strict_msaa_resolve_env_switch_restores_legacy_planning() {
        const CHILD: &str = "VELO_TEST_STRICT_MSAA_RESOLVE";
        if let Some(expected) = std::env::var_os(CHILD) {
            let strict = strict_msaa_resolve();
            assert_eq!(strict, expected == "1");
            let target = side(1024, 512, 1, [1, 1, 1], 1);
            let source = side(1024, 512, 4, [1, 1, 1], 0);
            let skipped = AtomicU64::new(0);
            let operation = resolve_op(target, source, strict, &skipped);
            assert_eq!(operation, (!strict).then_some(ResolveOp::Full));
            assert_eq!(skipped.load(Ordering::Relaxed), u64::from(strict));
            return;
        }

        let executable = std::env::current_exe().unwrap();
        for expected in ["1", "0"] {
            let mut child = std::process::Command::new(&executable);
            child.args(["--exact", "list::msaa_resolve_tests::strict_msaa_resolve_env_switch_restores_legacy_planning"])
                .env(CHILD, expected);
            if expected == "1" {
                child.env_remove(STRICT_MSAA_RESOLVE_ENV);
            } else {
                child.env(STRICT_MSAA_RESOLVE_ENV, "0");
            }
            assert!(child.status().unwrap().success());
        }
    }
}

#[repr(C)]
pub(crate) struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

extern "system" fn clear_rtv(
    current: This,
    raw_handle: u64,
    color: *const [f32; 4],
    total: u32,
    rects: *const Rect,
) {
    let _zone = velo_tracy::zone_fine!("list: clear");
    let (Some(list), Some(record)) = (host_list(current), descriptor::rtv_record(raw_handle))
    else {
        return;
    };
    let (Some((texture, bounds)), Some(host)) = (
        resource::host_resource_with_bounds(record.resource),
        crate::host::host(),
    ) else {
        return;
    };
    // SAFETY: the title passes four floats (null is tolerated).
    let Some(color) = (unsafe { color.as_ref() }) else {
        return;
    };
    let rects = (total > 0 && !rects.is_null()).then(|| {
        // SAFETY: the title passes `count` rectangles, laid out as the host's.
        unsafe { slice::from_raw_parts(rects.cast(), total as usize) }
    });
    #[cfg(feature = "diagnostics")]
    crate::capture::op(ptr::from_ref(list) as usize, || {
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        format!(
            "clear colour of {:#x} {}x{} f{} to {color:?}, {total} rectangles",
            record.resource as usize, d.Width, d.Height, d.Format.0
        )
    });
    #[cfg(feature = "diagnostics")]
    crate::passrec::clear(list, record.resource as usize, || {
        format!("colour to {color:?}, {total} rectangles")
    });
    const RENDER_TARGET: u32 = 0x4;
    let rtv = host.rtv_with_bounds(0, Some(texture), Some(bounds), record.desc().as_ref());
    let _scope = list.recording_scope();
    crate::barriers::flush(list);
    list.mark_work();
    list.bump_indirect_epoch();
    // SAFETY: an open list, a fresh view of a live texture.
    unsafe {
        uses(list, record.resource, RENDER_TARGET);
        list.list.ClearRenderTargetView(rtv, color, rects);
    }
}

/// `ClearDepthStencilView(handle, flags, depth, stencil, count, rects)`;
/// flags: 1 depth, 2 stencil.
extern "system" fn clear_dsv(
    current: This,
    raw_handle: u64,
    flag_bits: u32,
    depth: f32,
    stencil: u8,
    total: u32,
    rects: *const Rect,
) {
    let _zone = velo_tracy::zone_fine!("list: clear");
    use windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_FLAGS;
    let (Some(list), Some(record)) = (host_list(current), descriptor::dsv_record(raw_handle))
    else {
        return;
    };
    let (Some(texture), Some(host)) = (
        resource::host_resource(record.resource),
        crate::host::host(),
    ) else {
        return;
    };
    let rects = (total > 0 && !rects.is_null()).then(|| {
        // SAFETY: the title passes `count` rectangles, laid out as the host's.
        unsafe { slice::from_raw_parts(rects.cast(), total as usize) }
    });
    #[cfg(feature = "diagnostics")]
    crate::capture::op(ptr::from_ref(list) as usize, || {
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        format!(
            "clear depth of {:#x} {}x{} f{} flags {flag_bits:#x} to {depth} stencil {stencil}, {total} rectangles",
            record.resource as usize, d.Width, d.Height, d.Format.0
        )
    });
    #[cfg(feature = "diagnostics")]
    crate::passrec::clear(list, record.resource as usize, || {
        format!("depth flags {flag_bits:#x} to {depth} stencil {stencil}, {total} rectangles")
    });
    const DEPTH_WRITE: u32 = 0x10;
    let _scope = list.recording_scope();
    uses(list, record.resource, DEPTH_WRITE);
    if resource::depth_and_unordered(record.resource) {
        DEPTH_UNORDERED[2].fetch_add(1, Ordering::Relaxed);
    }
    let clear_flags = flag_bits as i32 & 3;
    if clear_flags == 0 {
        return;
    }
    let Some(dsv) = host.dsv(texture, record.depth_desc().as_ref()) else {
        return;
    };
    crate::barriers::flush(list);
    list.mark_work();
    list.bump_indirect_epoch();
    // SAFETY: an open list, a fresh view of a live texture.
    unsafe {
        list.list
            .ClearDepthStencilView(dsv, D3D12_CLEAR_FLAGS(clear_flags), depth, stencil, rects)
    };
}

/// `CopyMemoryToMemoryX(destination, source, size, flags)`: GPU addresses
/// are title memory, copied at submission like buffer copies (if mapped).
extern "system" fn copy_memory(current: This, target: u64, source: u64, length: u64, _flags: u32) {
    let _zone = velo_tracy::zone_fine!("list: copy memory");
    note_rect_wave_hazard(current);
    if let Some(list) = host_list(current)
        && target != 0
        && source != 0
    {
        let _scope = list.recording_scope();
        if !copy_owned(list, target, source, length) {
            let length = length as usize;
            if uber_guard::enabled() {
                list.defer_copy_memory(target, source, length);
                return;
            }
            list.defer(move || {
                if texture::committed(source as *const u8, length)
                    && texture::committed(target as *const u8, length)
                {
                    // SAFETY: both ranges are committed title memory.
                    unsafe { ptr::copy(source as *const u8, target as *mut u8, length) };
                }
            });
        }
    }
}

/// `DriverHintX(feature, value)`: no hints for the host.
extern "system" fn driver_hint(_: This, _feature: u64, _value: u64) -> u64 {
    0
}

/// `DispatchX` calls since the last report line, by the value of their
/// flags.
#[cfg(feature = "diagnostics")]
static DISPATCH_X: Mutex<std::collections::BTreeMap<u32, u64>> =
    Mutex::new(std::collections::BTreeMap::new());

/// Of the `DispatchX` calls with [`USE_THREAD_DIMENSIONS`] that reached the
/// host since the last report line: the threads they asked for and the
/// groups dispatched for them.
#[cfg(feature = "diagnostics")]
static DISPATCH_X_RUN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A `DispatchX` call with [`USE_THREAD_DIMENSIONS`] goes to the host: the
/// threads it asked for and the groups dispatched for it.
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dispatch_x(threads: u64, groups: u64) {
    DISPATCH_X_RUN[0].fetch_add(threads, Ordering::Relaxed);
    DISPATCH_X_RUN[1].fetch_add(groups, Ordering::Relaxed);
}

/// The report's line of `DispatchX` calls by flags.
#[cfg(feature = "diagnostics")]
pub(crate) fn dispatch_x_line(frames: f64) {
    let by = mem::take(&mut *DISPATCH_X.lock().unwrap_or_else(|error| error.into_inner()));
    let by: Vec<String> = by
        .iter()
        .map(|(flag_bits, n)| format!("{flag_bits:#x}: {:.1}", *n as f64 / frames))
        .collect();
    let [threads, groups] =
        [0, 1].map(|item| DISPATCH_X_RUN[item].swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "  DispatchX calls per frame by their flags: [{}]; those with bit 5 (x y z count threads) that ran asked for \
         {threads:.1} threads and {groups:.1} groups were dispatched (each count divided by the program's group size, \
         rounded up)",
        by.join(", ")
    );
}

/// `COMPUTE_DISPATCH_INITIATOR.USE_THREAD_DIMENSIONS` in `DispatchX`'s
/// flags: x, y and z count threads, not thread groups; such a dispatch
/// runs the groups that hold the threads it counts.
const USE_THREAD_DIMENSIONS: u32 = 1 << 5;

/// `DispatchX(x, y, z, flags)`: a dispatch with the hardware's
/// `COMPUTE_DISPATCH_INITIATOR` bits in `flags` (the ray-tracing builder
/// dispatches this way). Of them [`USE_THREAD_DIMENSIONS`] is followed;
/// bit 15, waves of 32 lanes, is the program's own.
#[cfg(feature = "diagnostics")]
fn note_dispatch_x_flags(flag_bits: u32) {
    *DISPATCH_X
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entry(flag_bits)
        .or_default() += 1;
}

extern "system" fn dispatch_x(current: This, x: u32, y: u32, z: u32, flag_bits: u32) {
    let _zone = velo_tracy::zone_fine!("list: dispatch");
    #[cfg(feature = "diagnostics")]
    note_dispatch_x_flags(flag_bits);
    state::dispatch_x(current, x, y, z, flag_bits & USE_THREAD_DIMENSIONS != 0);
}

/// `BeginQuery(heap, type, index)`: an occlusion query runs on the host
/// (`crate::query`).
extern "system" fn begin_query(current: This, heap: This, category: u32, index: u32) {
    if let Some(host) = host_list(current) {
        query::begin(host, heap, category, index);
    }
}

/// `EndQuery(heap, type, index)`, likewise.
extern "system" fn end_query(current: This, heap: This, category: u32, index: u32) {
    if let Some(host) = host_list(current) {
        query::end(host, heap, category, index);
    }
}

/// `ResolveQueryData(heap, type, first, count, buffer, offset)`: writes
/// each query's result into the buffer once the list has run. Occlusion
/// counts (0) of an occlusion heap are the answers the host counted
/// (`crate::query`), each as it is when this list has run: the lists that
/// counted them ran before it. Otherwise timestamps (type 2) are the GPU
/// clock then; occlusion counts of a heap the layer does not answer say a
/// million samples passed and binary occlusion (1) visible, so nothing is
/// culled by a query.
/// shortcut: timestamps, binary occlusion and pipeline statistics are not
/// run on the host GPU; their results are plausible values, not measured
/// ones (time spans come out as the submission's length). The title
/// resolves none of them.
fn resolve_range_fits(displacement: u64, total: u64, stride: u64, size: u64) -> bool {
    total
        .checked_mul(stride)
        .and_then(|raw_bytes| displacement.checked_add(raw_bytes))
        .is_some_and(|finish| finish <= size)
}

extern "system" fn resolve_queries(
    current: This,
    heap: This,
    category: u32,
    first: u32,
    total: u32,
    buffer: This,
    displacement: u64,
) {
    let _zone = velo_tracy::zone_fine!("list: resolve queries");
    note_rect_wave_hazard(current);
    use crate::query::{BINARY_OCCLUSION as BINARY, OCCLUSION, PIPELINE_STATISTICS, TIMESTAMP};
    let Some((payload, size)) = resource::buffer_bytes(buffer) else {
        return;
    };
    let _scope = host_list(current).map(HostList::recording_scope);
    if let Some((answers, location)) = query::resolved(heap, category, first, total) {
        if !resolve_range_fits(displacement, location.len() as u64, 8, size) {
            return;
        }
        if let Some(list) = host_list(current) {
            list.queries().hold(answers);
        }
        for (index, &origin) in location.iter().enumerate() {
            // SAFETY: inside the buffer, checked above.
            let destination = unsafe { payload.add((displacement + index as u64 * 8) as usize) };
            defer_write(current, destination as u64, Written::Answer(origin), 8);
        }
        return;
    }
    let (subject, raw_bytes) = match category {
        OCCLUSION => (Written::Value(1 << 20), 8),
        BINARY => (Written::Value(1), 8),
        TIMESTAMP => (Written::GpuTimestamp, 8),
        PIPELINE_STATISTICS => (Written::Value(0), 88),
        _ => (Written::Value(0), 16),
    };
    if !resolve_range_fits(displacement, u64::from(total), raw_bytes, size) {
        return;
    }
    for index in 0..u64::from(total) {
        // Wider results are written as 8-byte pieces.
        for piece in 0..raw_bytes / 8 {
            // SAFETY: inside the buffer, checked above.
            let location =
                unsafe { payload.add((displacement + index * raw_bytes + piece * 8) as usize) };
            let subject = if piece == 0 {
                subject
            } else {
                Written::Value(0)
            };
            defer_write(current, location as u64, subject, 8);
        }
    }
}

/// IUnknown 3, object 4, device child 1, allocator 2.
static ALLOCATOR_FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<ALLOCATOR, 24>());
    f[0] = allocator_query as *const ();
    f[2] = allocator_release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = allocator_reset as *const (); // 0x40
    f[9] = object::ignore as *const (); // 0x48 allocation callback
    Table(f)
};

extern "system" fn set_pipeline(current: This, pipeline: This) {
    let _zone = velo_tracy::zone_fine!("list: set pipeline");
    pipeline::bound(pipeline);
    with_state(current, |_, current_state| {
        current_state.set_pipeline(pipeline)
    });
}

/// Pipeline syncs `(flags, control, address, size)`: the cache
/// write-back or invalidate (vt+0x418 on newer lists) and the wait for
/// earlier work (vt+0x420) of the title's setup lists, and one cache action
/// a list after a texture is created.
/// The title orders no shader write before a read with a sync (it
/// uses barriers). The cache action records nothing (the host's barriers
/// make memory visible).
extern "system" fn sync_cache(
    current: This,
    flag_bits: u32,
    control: u32,
    _address: u64,
    _size: u64,
) {
    note_rect_wave_hazard(current);
    #[cfg(feature = "diagnostics")]
    if let Some(list) = host_list(current) {
        crate::barriers::sync_seen(list, true, flag_bits, control, "nothing recorded");
    }
    let _ = (current, flag_bits, control);
}

/// The wait for earlier work of the pipeline syncs ([`sync_cache`]): a
/// global barrier ALL / COMMON to ALL / COMMON (`crate::barriers::sync_wait`).
extern "system" fn sync_wait(
    current: This,
    flag_bits: u32,
    control: u32,
    _address: u64,
    _size: u64,
) {
    if !current.is_null() {
        // SAFETY: the title passes one of our lists.
        unsafe { &*current.cast::<List>() }
            .syncs
            .fetch_add(1, Ordering::Relaxed);
    }
    note_rect_wave_hazard(current);
    t4_split_before_barrier(current);
    if let Some(list) = host_list(current) {
        let _scope = list.recording_scope();
        if t4::enabled() {
            list.t4_join_before_barrier();
        }
        #[cfg(feature = "diagnostics")]
        crate::barriers::sync_seen(
            list,
            false,
            flag_bits,
            control,
            "a global barrier ALL>ALL access COMMON>COMMON",
        );
        crate::barriers::sync_wait(list);
        #[cfg(feature = "diagnostics")]
        crate::barriers::title_ordered_indirect(list);
    }
    let _ = (current, flag_bits, control);
}

/// Reset with console flags `(allocator, pipeline, flags)`; the flags only
/// tune the console's command memory.
extern "system" fn reset_x(current: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    reset(current, allocator, pipeline)
}

/// Newer lists' 0x4a0 `(size, alignment) -> pointer`: memory the list
/// owns until it is reset, which the CPU writes and the GPU reads at the
/// same address; null on failure. The title's BVH builder puts
/// its instance descriptions and its per-geometry records there and binds
/// them as root views (and wrote through our old `E_NOTIMPL` as a
/// pointer). The block is ours, from our heap: the list's state is told
/// its range, and a root view bound inside it takes the block's bytes
/// (`crate::draw::State::upload_block`).
extern "system" fn allocate_upload(current: This, size: u32, alignment: u32) -> *mut u8 {
    let _zone = velo_tracy::zone_fine!("list: allocate upload");
    // (both 32 bits wide: the upper halves of their registers are not the title's)
    let (size, align) = (u64::from(size), (alignment as usize).max(16));
    let Some(length) = usize::try_from(size)
        .ok()
        .and_then(|value| value.checked_add(align))
    else {
        return ptr::null_mut();
    };
    if current.is_null() || !align.is_power_of_two() {
        return ptr::null_mut();
    }
    let mut block = vec![0u8; length];
    let begin = block.as_mut_ptr();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let location = unsafe { begin.add(begin.align_offset(align)) };
    // SAFETY: the title passes one of our lists.
    let uploads = unsafe { &(*current.cast::<List>()).uploads };
    // Moving the vector keeps its heap block where it is.
    uploads
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(block);
    with_state(current, |_, s| s.upload_block(location as u64, size));
    location
}

/// Draw state the host has no use for (root signatures: ours come with
/// the pipeline; depth order and shading rate hints): any arguments,
/// nothing returned.
extern "system" fn ignored_state(_: This) {}

/// The title's draw state (decision 0007, step 3), kept for its draws or
/// set on the host list at once. Without a host GPU these do nothing.
mod state {
    use super::{This, indirect_drops, with_state};
    use crate::draw::{IndexView, VertexView};
    use crate::rootsize;
    use std::slice;
    use std::sync::Once;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

    /// `count` items at `items`, or none.
    fn items<'a, T>(items: *const T, total: u32) -> &'a [T] {
        if items.is_null() || total == 0 {
            return &[];
        }
        // SAFETY: the title passes `count` items.
        unsafe { slice::from_raw_parts(items, total as usize) }
    }

    pub(super) extern "system" fn topology(current: This, topology: u32) {
        with_state(current, |list, s| s.set_topology(list, topology));
    }
    pub(super) extern "system" fn viewports(
        current: This,
        total: u32,
        viewports: *const D3D12_VIEWPORT,
    ) {
        // (Through the draw state, which keeps them for the host list
        // that continues this one after a cut: `State::replay`.)
        with_state(current, |list, s| {
            s.set_viewports(list, items(viewports, total))
        });
    }
    pub(super) extern "system" fn scissors(current: This, total: u32, rects: *const RECT) {
        with_state(current, |list, s| s.set_scissors(list, items(rects, total)));
    }
    pub(super) extern "system" fn blend_factor(current: This, factor: *const [f32; 4]) {
        with_state(current, |list, s| {
            // SAFETY: the title passes four floats or null.
            s.set_blend_factor(list, unsafe { factor.as_ref() })
        });
    }
    pub(super) extern "system" fn stencil_ref(current: This, reference: u32) {
        with_state(current, |list, s| s.set_stencil_ref(list, reference));
    }
    pub(super) extern "system" fn depth_bounds(current: This, minimum: f32, maximum: f32) {
        with_state(current, |list, s| {
            s.set_depth_bounds(list, minimum, maximum)
        });
    }
    pub(super) extern "system" fn quad_mask(current: This, bit_mask: u64) {
        with_state(current, |_, s| s.set_quad_mask(bit_mask));
    }
    pub(super) extern "system" fn heaps(current: This, total: u32, heaps: *const This) {
        with_state(current, |_, s| s.set_heaps(items(heaps, total)));
    }
    pub(super) extern "system" fn compute_table(current: This, slot: u32, raw_handle: u64) {
        let _zone = velo_tracy::zone_fine!("list: table");
        with_state(current, |_, s| s.set_table(true, slot, raw_handle));
    }
    pub(super) extern "system" fn graphics_table(current: This, slot: u32, raw_handle: u64) {
        let _zone = velo_tracy::zone_fine!("list: table");
        with_state(current, |_, s| s.set_table(false, slot, raw_handle));
    }
    pub(super) extern "system" fn compute_constant(
        current: This,
        slot: u32,
        value: u32,
        displacement: u32,
    ) {
        with_state(current, |_, s| {
            s.set_constants(true, slot, &[value], displacement)
        });
    }
    pub(super) extern "system" fn graphics_constant(
        current: This,
        slot: u32,
        value: u32,
        displacement: u32,
    ) {
        with_state(current, |_, s| {
            s.set_constants(false, slot, &[value], displacement)
        });
    }
    pub(super) extern "system" fn compute_constants(
        current: This,
        slot: u32,
        total: u32,
        values: *const u32,
        displacement: u32,
    ) {
        let _zone = velo_tracy::zone_fine!("list: constants");
        with_state(current, |_, s| {
            s.set_constants(true, slot, items(values, total), displacement)
        });
    }
    pub(super) extern "system" fn graphics_constants(
        current: This,
        slot: u32,
        total: u32,
        values: *const u32,
        displacement: u32,
    ) {
        let _zone = velo_tracy::zone_fine!("list: constants");
        with_state(current, |_, s| {
            s.set_constants(false, slot, items(values, total), displacement)
        });
    }
    /// Root constant buffer, shader resource and unordered access views.
    pub(super) extern "system" fn compute_view(current: This, slot: u32, address: u64) {
        let _zone = velo_tracy::zone_fine!("list: root view");
        #[cfg(feature = "diagnostics")]
        crate::writers::view(true, slot, address, false);
        with_state(current, |_, s| s.set_view(true, slot, address, 0));
    }
    pub(super) extern "system" fn graphics_view(current: This, slot: u32, address: u64) {
        let _zone = velo_tracy::zone_fine!("list: root view");
        #[cfg(feature = "diagnostics")]
        crate::writers::view(false, slot, address, false);
        with_state(current, |_, s| s.set_view(false, slot, address, 0));
    }
    /// The size the engine's setter stored for a root view bound now on
    /// this thread (`crate::rootsize::bound`; 0: none, and always 0 on a
    /// build without the hooks): it goes with the view to the draws that
    /// use it. Diagnostics: the bind is counted, and with
    /// `VELO_WRITERS=1` its binder noted, apart if the hooks are in and
    /// gave no size.
    pub(super) fn root_size(compute: bool, uav: bool, slot: u32, address: u64) -> u64 {
        let size = rootsize::bound(compute, uav, slot, address);
        #[cfg(feature = "diagnostics")]
        {
            let sizeless = rootsize::is_hooked() && address != 0 && size.is_none();
            crate::writers::view(compute, slot, address, sizeless);
        }
        size.unwrap_or(0)
    }
    /// Root shader resource and unordered access views have entries of
    /// their own: bound as the views above, with the size the engine has
    /// for a shader resource view (`crate::rootsize`).
    pub(super) extern "system" fn compute_srv(current: This, slot: u32, address: u64) {
        let _zone = velo_tracy::zone_fine!("list: root view");
        let size = root_size(true, false, slot, address);
        with_state(current, |_, s| s.set_view(true, slot, address, size));
    }
    pub(super) extern "system" fn graphics_srv(current: This, slot: u32, address: u64) {
        let _zone = velo_tracy::zone_fine!("list: root view");
        let size = root_size(false, false, slot, address);
        with_state(current, |_, s| s.set_view(false, slot, address, size));
    }
    pub(super) extern "system" fn compute_uav(current: This, slot: u32, address: u64) {
        let _zone = velo_tracy::zone_fine!("list: root view");
        let size = root_size(true, true, slot, address);
        with_state(current, |_, s| s.set_view(true, slot, address, size));
    }
    pub(super) extern "system" fn graphics_uav(current: This, slot: u32, address: u64) {
        let _zone = velo_tracy::zone_fine!("list: root view");
        let size = root_size(false, true, slot, address);
        with_state(current, |_, s| s.set_view(false, slot, address, size));
    }
    pub(super) extern "system" fn index_buffer(current: This, resource_view: *const IndexView) {
        let _zone = velo_tracy::zone_fine!("list: index buffer");
        // SAFETY: the title passes a view or null.
        with_state(current, |_, s| {
            s.set_index_buffer(unsafe { resource_view.as_ref() })
        });
    }
    pub(super) extern "system" fn vertex_buffers(
        current: This,
        begin: u32,
        total: u32,
        views: *const VertexView,
    ) {
        let _zone = velo_tracy::zone_fine!("list: vertex buffers");
        with_state(current, |_, s| {
            if views.is_null() {
                s.clear_vertex_buffers(begin, total);
            } else {
                s.set_vertex_buffers(begin, items(views, total));
            }
        });
    }
    /// `(count, handles, one range, depth)`: with one range, the handles
    /// follow the first at the render target view size (128 bytes).
    pub(super) extern "system" fn targets(
        current: This,
        total: u32,
        handles: *const u64,
        one_range: i32,
        depth: *const u64,
    ) {
        let _zone = velo_tracy::zone_fine!("list: targets");
        // A copy of the handles, on the stack up to the eight targets a
        // list sets at most.
        let mut fixed = [0u64; 8];
        let more: Vec<u64>;
        let handles: &[u64] = if one_range != 0 && !handles.is_null() {
            // SAFETY: the title passes the first handle.
            let first = unsafe { *handles };
            match fixed.get_mut(..total as usize) {
                Some(fixed) => {
                    for (index, h) in fixed.iter_mut().enumerate() {
                        *h = first + 128 * index as u64;
                    }
                    fixed
                }
                None => {
                    more = (0..u64::from(total))
                        .map(|index| first + 128 * index)
                        .collect();
                    &more
                }
            }
        } else {
            let given = items(handles, total);
            match fixed.get_mut(..given.len()) {
                Some(fixed) => {
                    fixed.copy_from_slice(given);
                    fixed
                }
                None => {
                    more = given.to_vec();
                    &more
                }
            }
        };
        // SAFETY: the title passes a handle or null.
        let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
        with_state(current, |list, s| s.set_targets(list, &handles, depth));
    }
    pub(super) extern "system" fn draw(
        current: This,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        let _zone = velo_tracy::zone_fine!("list: draw");
        super::count_draw();
        with_state(current, |list, s| {
            s.draw(list, vertices, instances, first, first_instance)
        });
    }
    pub(super) extern "system" fn dispatch(current: This, x: u32, y: u32, z: u32) {
        let _zone = velo_tracy::zone_fine!("list: dispatch");
        super::note_rect_wave_hazard(current);
        super::count_dispatch();
        with_state(current, |list, s| s.dispatch(list, x, y, z, false));
    }
    /// `DispatchX`; `threads`: x, y and z count threads.
    pub(super) fn dispatch_x(current: This, x: u32, y: u32, z: u32, threads: bool) {
        super::note_rect_wave_hazard(current);
        super::count_dispatch();
        with_state(current, |list, s| s.dispatch(list, x, y, z, threads));
    }
    /// `DispatchMesh(x, y, z)` (the PC method of List6); the title's mesh
    /// programs take `x` groups only.
    pub(super) extern "system" fn dispatch_mesh(current: This, x: u32, y: u32, z: u32) {
        let _zone = velo_tracy::zone_fine!("list: mesh dispatch");
        super::count_draw();
        if y * z != 1 {
            static ONCE: Once = Once::new();
            ONCE.call_once(|| {
                tracing::warn!(
                    x,
                    y,
                    z,
                    "mesh dispatches: one with y or z groups; only x is run (said once)"
                )
            });
        }
        with_state(current, |list, s| s.dispatch_mesh(list, x));
    }
    /// `DispatchMeshX(x, flags, indirect arguments, payload)`.
    /// shortcut: dispatches whose group count is in GPU memory (indirect)
    /// are dropped; make them ExecuteIndirect when the title uses them.
    pub(super) extern "system" fn dispatch_mesh_x(
        current: This,
        x: u32,
        _flags: u64,
        indirect: u64,
        _payload: u64,
    ) {
        let _zone = velo_tracy::zone_fine!("list: mesh dispatch");
        super::count_draw();
        if indirect != 0 {
            super::note_indirect_drop(
                current,
                Some(10),
                indirect_drops::Reason::MeshIndirectUnsupported,
            );
            static ONCE: Once = Once::new();
            ONCE.call_once(|| {
                tracing::warn!("mesh dispatches: an indirect one dropped (said once)")
            });
            return;
        }
        with_state(current, |list, s| s.dispatch_mesh(list, x));
    }
    pub(super) extern "system" fn draw_indexed(
        current: This,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        let _zone = velo_tracy::zone_fine!("list: draw");
        super::count_draw();
        with_state(current, |list, s| {
            s.draw_indexed(list, indices, instances, first, base, first_instance)
        });
    }
}

fn count_draw() {
    // Only the debug report of attempted commands reads these counters.
    // Leave the native-frame and optional card timing measurements alone.
    if cfg!(feature = "diagnostics") {
        DRAWS.fetch_add(1, Ordering::Relaxed);
    }
    framewaits::happened(Then::Draw);
}

/// `ExecuteIndirect(signature, max count, arguments, offset, count buffer,
/// offset)`. The title's signatures (title+0x2479466)
/// hold one argument each: draw (stride 16), indexed draw (20), dispatch
/// (12), mesh dispatch (12), and the console's single-pass dispatch, type
/// 105 (stride 12: the three group counts; its flags live in the
/// signature, the title passes none), run as a plain dispatch. They run
/// through the host's indirect execution (`State::execute_indirect`).
/// shortcut: signatures that change root arguments are dropped (logged
/// once per signature).
extern "system" fn execute_indirect(
    current: This,
    signature: This,
    max: u32,
    arguments: This,
    displacement: u64,
    count: This,
    count_offset: u64,
) {
    let _zone = velo_tracy::zone_fine!("list: ExecuteIndirect");
    count_draw();
    use indirect_drops::Reason;
    let Some((stride, args)) = signature::layout(signature) else {
        note_indirect_drop(current, None, Reason::InvalidSignature);
        return;
    };
    let address =
        resource::buffer_bytes(arguments).map(|(p, _)| (p as u64, p as u64 + displacement));
    let counter = resource::buffer_bytes(count).map(|(p, _)| p as u64 + count_offset);
    if let ([[category, ..]], Some(address)) = (args, address)
        && (count.is_null() || counter.is_some())
    {
        const DRAW: u32 = 0;
        const DISPATCH: u32 = 2;
        const DISPATCH_SINGLE: u32 = 105;
        let category = if *category == DISPATCH_SINGLE {
            DISPATCH
        } else {
            *category
        };
        let use_wave = if category == DISPATCH {
            note_rect_wave_hazard(current);
            false
        } else if category == DRAW && max > 0 {
            prepare_rect_wave_if_needed(current, category)
        } else {
            false
        };
        let mut ran = false;
        with_state_and_rect_wave(current, use_wave, |list, s, wave| {
            ran = s.execute_indirect_with_rect_wave(
                list,
                (category, stride, max),
                address,
                counter,
                wave,
            );
            if category != DISPATCH {
                s.queried(list, ran);
            }
        });
        if ran {
            return;
        }
        // State records its own drops. A command without a host list never reached it.
        if host_list(current).is_none() {
            indirect_drops::note(Some(category), Reason::NoHostList, || (None, None));
        }
    } else {
        let (category, reason) = match args {
            [[category, ..]] => (Some(*category), Reason::InvalidBuffer),
            [] => (None, Reason::InvalidSignature),
            [.., latest] => (Some(latest[0]), Reason::UnsupportedSignature),
        };
        note_indirect_drop(current, category, reason);
        mini_pix::request_anomaly_dump("indirect_drop");
        #[cfg(feature = "diagnostics")]
        pipeline::note_why(format!(
            "indirect signature {args:?}: arguments in a buffer {}, count in a buffer {}",
            address.is_some(),
            count.is_null() || counter.is_some()
        ));
    }
    INDIRECT.fetch_add(1, Ordering::Relaxed);
    static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    let mut visited = SEEN.lock().unwrap_or_else(|error| error.into_inner());
    if !visited.contains(&(signature as usize)) {
        visited.push(signature as usize);
        tracing::warn!(
            stride,
            ?args,
            max,
            address = ?address.map(|(_, a)| format!("{a:#x}")),
            counted = !count.is_null(),
            "indirect execution: dropped (said once per signature)"
        );
    }
}

/// Attribute a drop before it reaches the host list's executor.
#[cold]
fn note_indirect_drop(current: This, category: Option<u32>, reason: indirect_drops::Reason) {
    indirect_drops::note(category, reason, || {
        if current.is_null() {
            return (None, None);
        }
        // SAFETY: the title passes one of our lists. Lifecycle access reads
        // the bound pipeline without claiming command recorder ownership.
        let list = unsafe { &*current.cast::<List>() };
        list.host
            .as_deref()
            .map_or((None, None), HostList::indirect_drop_identity)
    });
}

/// The legacy meter's ExecuteIndirect drops since the last call. It counts
/// known signatures, independently of the detailed debug summary.
pub(crate) fn take_indirect() -> u64 {
    INDIRECT.swap(0, Ordering::Relaxed)
}
static INDIRECT: AtomicU64 = AtomicU64::new(0);
fn count_dispatch() {
    if cfg!(feature = "diagnostics") {
        DISPATCHES.fetch_add(1, Ordering::Relaxed);
    }
}

fn add_counts(draws: u64, dispatches: u64) {
    if draws != 0 {
        if cfg!(feature = "diagnostics") {
            DRAWS.fetch_add(draws, Ordering::Relaxed);
        }
        framewaits::happened(Then::Draw);
    }
    if dispatches != 0 && cfg!(feature = "diagnostics") {
        DISPATCHES.fetch_add(dispatches, Ordering::Relaxed);
    }
}
static DRAWS: AtomicU64 = AtomicU64::new(0);
static DISPATCHES: AtomicU64 = AtomicU64::new(0);

/// Draws (any kind, mesh and indirect included) and compute dispatches
/// recorded since the last call.
pub(crate) fn take_counts() -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (DRAWS.swap(0, Relaxed), DISPATCHES.swap(0, Relaxed))
}

/// A GPU wait for a memory value: the list's commands after it run when
/// the value at `address` compares as asked with `reference`. Only
/// 32-bit waits mask the observed word.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ValueWait {
    address: u64,
    comparison: u32,
    reference: u64,
    mask: Option<u32>,
}

impl ValueWait {
    /// Whether the memory holds what is waited for now.
    /// shortcut: the comparison codes are taken to be the comparison
    /// functions' (1 never .. 8 always, value against reference); one not
    /// known counts as met, and so does memory that is not mapped.
    ///
    /// The value is read through the kernel, which reports memory that is
    /// not there instead of faulting (as the copies of title memory are
    /// read, `crate::host::copy_mapped`). Asking Windows first whether the
    /// memory is committed (`VirtualQuery`) walks the page tables to the
    /// end of the region: the title keeps these values in a 1.1 GB
    /// allocation (0xd00000000), where one question took about 8 ms, and a
    /// queue asks at every submission and every signal, for each queue that
    /// stands at a wait (the title has five queues). That was
    /// 1.0-2.2 s of every cutscene frame on the thread that submits (several
    /// runs: "between its submissions ... kernel"; 47 of 110 looks at
    /// that thread in one run found it in this question).
    pub(crate) fn met(&self) -> bool {
        #[cfg(feature = "diagnostics")]
        let started = Instant::now();
        let met = self.holds();
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, add};
            add(C::WaitChecks, 1);
            add(C::WaitCheckNs, started.elapsed().as_nanos() as u64);
        }
        met
    }

    fn holds(&self) -> bool {
        let (address, raw_bytes) = self.place();
        if address == 0 {
            return true;
        }
        // The low `bytes` bytes; the rest stays zero.
        let mut raw_value = [0u8; 8];
        if !crate::host::read_into(address as *const u8, &mut raw_value[..raw_bytes]) {
            return true;
        }
        self.holds_for(u64::from_le_bytes(raw_value))
    }

    /// The raw value at the address now, if the memory is there: for the
    /// stall report.
    pub(crate) fn now(&self) -> Option<u64> {
        let (address, raw_bytes) = self.place();
        let mut raw_value = [0u8; 8];
        (address != 0 && crate::host::read_into(address as *const u8, &mut raw_value[..raw_bytes]))
            .then(|| u64::from_le_bytes(raw_value))
    }

    /// Where the value waited for is: address and bytes.
    pub(crate) fn place(&self) -> (usize, usize) {
        (
            self.address as usize,
            if self.mask.is_some() { 4 } else { 8 },
        )
    }

    /// Whether the wait is met with `value` at its address.
    pub(crate) fn holds_for(&self, value: u64) -> bool {
        let value = self
            .mask
            .map_or(value, |bit_mask| u64::from(value as u32 & bit_mask));
        let reference = self.reference;
        match self.comparison {
            1 => false,
            2 => value < reference,
            3 => value == reference,
            4 => value <= reference,
            5 => value > reference,
            6 => value != reference,
            7 => value >= reference,
            _ => true,
        }
    }
}

fn wait_for(current: This, address: u64, comparison: u32, reference: u64, mask: Option<u32>) {
    let _zone = velo_tracy::zone_fine!("list: wait for a memory value");
    if let Some(list) = host_list(current) {
        crate::barriers::flush(list);
    }
    let wait = ValueWait {
        address,
        comparison,
        reference,
        mask,
    };
    static SEEN: AtomicU64 = AtomicU64::new(0);
    if SEEN.fetch_add(1, Ordering::Relaxed) < 12 {
        tracing::debug!(
            address = format_args!("{address:#x}"),
            comparison,
            reference,
            ?mask,
            met = wait.met(),
            "command lists: a list waits for a memory value"
        );
    }
    #[cfg(feature = "diagnostics")]
    if let Some(host) = host_list(current) {
        crate::capture::op(ptr::from_ref(host) as usize, || {
            format!(
                "WAIT VALUE at {address:#x} comparison {comparison} reference {reference:#x} mask {mask:#x?} met {}",
                wait.met()
            )
        });
    }
    // The list is cut here, and the wait stands before what follows.
    cut(current, wait);
}
extern "system" fn wait_value(
    current: This,
    address: u64,
    comparison: u32,
    reference: u32,
    bit_mask: u32,
    _flags: u32,
) {
    wait_for(
        current,
        address,
        comparison,
        u64::from(reference),
        Some(bit_mask),
    );
}
extern "system" fn wait_value64(
    current: This,
    address: u64,
    comparison: u32,
    reference: u64,
    _flags: u32,
) {
    wait_for(current, address, comparison, reference, None);
}

/// The enhanced barriers `(group count, groups)`: the title's barrier
/// groups, PC `D3D12_BARRIER_GROUP`s of buffer and texture barriers,
/// passed to the host: the buffer barriers as global barriers with their
/// syncs and accesses, the texture barriers on the textures' host copies,
/// which are in the layouts the title states (`crate::barriers`).
extern "system" fn barrier_groups(current: This, total: u32, groups: *const u8) {
    let _zone = velo_tracy::zone_fine!("list: barrier groups");
    // Diagnostics: counted.
    #[cfg(feature = "diagnostics")]
    if total > 0 {
        crate::copystat::add(crate::copystat::C::WaitsForGroups, 1);
    }
    if total > 0 {
        note_rect_wave_hazard(current);
        t4_split_before_barrier(current);
    }
    if total > 0
        && let Some(list) = host_list(current)
    {
        let _scope = list.recording_scope();
        let _orders = crate::barriers::title_groups(list, total, groups);
        #[cfg(feature = "diagnostics")]
        if _orders {
            crate::barriers::title_ordered_indirect(list);
        }
    }
}

/// The bottom-of-pipe value writes `(address, value, flush, flags)`, 32 and
/// 64 bits: made when the work recorded before them has run. Flag 1 writes
/// the GPU timestamp instead (64-bit form), flag 2 the system timestamp.
///
/// A value write into memory a value wait has named ends its host list
/// there ([`end_at_write`]): a queue waiting for it goes on when the work
/// recorded before it has run. Every write is stored in title memory when
/// its flight has run, later than its place and never earlier; for the
/// others that is all there is, which none of their readers can tell: no
/// queue waits for them, and the title's CPU reads them without a fence
/// (the clocks a few frames later for its frame statistics, the
/// watchdog's location markers at a crash).
extern "system" fn write32(current: This, address: u64, value: u32, _flush: u32, _flags: u32) {
    note_rect_wave_hazard(current);
    if let Some(list) = host_list(current) {
        crate::barriers::flush(list);
    }
    queues::write(WRITE_VALUE32);
    value_written(current, address, u64::from(value));
    write_value(current, address, Written::Value(u64::from(value)), 4);
}
extern "system" fn write64(current: This, address: u64, value: u64, _flush: u32, flag_bits: u32) {
    note_rect_wave_hazard(current);
    if let Some(list) = host_list(current) {
        crate::barriers::flush(list);
    }
    const GPU_TIMESTAMP: u32 = 1;
    const SYSTEM_TIMESTAMP: u32 = 2;
    let subject = match flag_bits {
        GPU_TIMESTAMP => Written::GpuTimestamp,
        SYSTEM_TIMESTAMP => Written::SystemTimestamp,
        _ => Written::Value(value),
    };
    queues::write(match subject {
        Written::GpuTimestamp => WRITE_GPU_CLOCK,
        Written::SystemTimestamp => WRITE_SYSTEM_CLOCK,
        _ => WRITE_VALUE64,
    });
    if let Written::Value(value) = subject {
        value_written(current, address, value);
        write_value(current, address, subject, 8);
    } else {
        defer_write(current, address, subject, 8);
    }
}

/// A bottom-of-pipe value write: at its place if a value wait has named
/// its memory ([`end_at_write`]), else when its flight has run. Only where
/// submissions are sent ahead (`crate::host::late`): a submission that
/// runs at once has nothing in the air for a queue to wait behind.
fn write_value(current: This, address: u64, stored: Written, raw_bytes: usize) {
    if address != 0
        && crate::host::late()
        && host_list(current).is_some()
        && waited(address, raw_bytes)
    {
        queues::write(WRITE_WAITED);
        end_at_write(current, address, stored, raw_bytes);
        return;
    }
    defer_write(current, address, stored, raw_bytes);
}

/// The title wrote a value at the bottom of the pipe (not a timestamp, not
/// a query result): listed (diagnostics).
fn value_written(current: This, address: u64, value: u64) {
    let _zone = velo_tracy::zone_fine!("list: write a value");
    if address == 0 || current.is_null() {
        return;
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = value;
    #[cfg(feature = "diagnostics")]
    if let Some(host) = host_list(current) {
        crate::capture::op(ptr::from_ref(host) as usize, || {
            format!("WRITE VALUE at {address:#x} value {value:#x}")
        });
    }
}

fn defer_write(current: This, address: u64, stored: Written, raw_bytes: usize) {
    if address == 0 {
        return;
    }
    if let Some(list) = host_list(current) {
        defer_write_on(list, address, stored, raw_bytes);
        return;
    }
    let _ = current;
    // Without a host GPU nothing runs later: write now.
    stored.write(address as *mut u8, raw_bytes);
}

/// [`defer_write`] into host list `list`.
fn defer_write_on(host_list: &HostList, address: u64, stored: Written, raw_bytes: usize) {
    // At a piece's address (`crate::pieces`): not memory; refused (counted).
    if pieces::holds(address, raw_bytes as u64) {
        pieces::refused(crate::pieces::Refused::ListWrite, address, raw_bytes as u64);
        return;
    }
    // Into a buffer object of `crate::bufobj`'s class: it leaves the
    // class (the write lands in title memory).
    bufobj::destination(address as usize, raw_bytes);
    // Into memory the GPU owns: its host copy does not see it (said
    // once, counted).
    if regions::touches_owned(address as usize, raw_bytes) {
        regions::refused(Refused::Write, address as usize, raw_bytes);
    }
    host_list.defer_write(address as *mut u8, stored, raw_bytes);
}

/// The list methods by their slot in older titles' lists (the 2020-era
/// layout): IUnknown 3, object 4, device child 1, list 1, graphics list 96
/// (59 as on PC, then console ones), then versions 1-6 (6 + 1 + 1 + 11 + 3
/// + 13): 140 slots.
const METHODS: [(usize, *const ()); 52] = [
    (0, list_query as *const ()),
    (2, list_release as *const ()),
    (7, object::parent_device as *const ()),      // 0x38
    (8, list_type as *const ()),                  // 0x40
    (9, close as *const ()),                      // 0x48
    (10, reset as *const ()),                     // 0x50
    (12, state::draw as *const ()),               // 0x60 instanced
    (13, state::draw_indexed as *const ()),       // 0x68 indexed
    (14, state::dispatch as *const ()),           // 0x70
    (15, copy_buffer_region as *const ()),        // 0x78
    (16, copy_texture_region as *const ()),       // 0x80
    (17, copy_resource as *const ()),             // 0x88
    (19, resolve as *const ()),                   // 0x98
    (20, state::topology as *const ()),           // 0xa0
    (21, state::viewports as *const ()),          // 0xa8
    (22, state::scissors as *const ()),           // 0xb0
    (23, state::blend_factor as *const ()),       // 0xb8
    (24, state::stencil_ref as *const ()),        // 0xc0
    (25, set_pipeline as *const ()),              // 0xc8
    (26, barrier as *const ()),                   // 0xd0
    (32, state::heaps as *const ()),              // 0x100
    (33, ignored_state as *const ()),             // 0x108 compute root signature
    (34, ignored_state as *const ()),             // 0x110 graphics root signature
    (35, state::compute_table as *const ()),      // 0x118
    (36, state::graphics_table as *const ()),     // 0x120
    (37, state::compute_constant as *const ()),   // 0x128
    (38, state::graphics_constant as *const ()),  // 0x130
    (39, state::compute_constants as *const ()),  // 0x138
    (40, state::graphics_constants as *const ()), // 0x140
    (41, state::compute_view as *const ()),       // 0x148 CBV
    (42, state::graphics_view as *const ()),      // 0x150 CBV
    (43, state::compute_srv as *const ()),        // 0x158 SRV
    (44, state::graphics_srv as *const ()),       // 0x160 SRV
    (45, state::compute_uav as *const ()),        // 0x168 UAV
    (46, state::graphics_uav as *const ()),       // 0x170 UAV
    (47, state::index_buffer as *const ()),       // 0x178
    (48, state::vertex_buffers as *const ()),     // 0x180
    (50, state::targets as *const ()),            // 0x190
    (51, clear_dsv as *const ()),                 // 0x198
    (52, clear_rtv as *const ()),                 // 0x1a0
    (59, execute_indirect as *const ()),          // 0x1d8 indirect
    (60, copy_memory as *const ()),               // 0x1e0
    (68, state::depth_bounds as *const ()),       // 0x220 depth bounds
    (69, write32 as *const ()),                   // 0x228
    (70, write64 as *const ()),                   // 0x230
    (71, wait_value as *const ()),                // 0x238, 32 bits
    (72, wait_value64 as *const ()),              // 0x240, 64 bits
    (73, ignored_state as *const ()),             // 0x248 pixel shader depth order
    (83, copy_texture_region_x as *const ()),     // 0x298
    (84, copy_resource_x as *const ()),           // 0x2a0
    (124, ignored_state as *const ()),            // 0x3e0 shading rate
    (127, state::dispatch_mesh as *const ()),     // 0x3f8 mesh dispatch
];
/// The rest of [`METHODS`], kept apart only to stay readable.
const MORE_METHODS: [(usize, *const ()); 9] = [
    (28, begin_query as *const ()),            // 0xe0 BeginQuery
    (29, end_query as *const ()),              // 0xe8 EndQuery
    (30, resolve_queries as *const ()),        // 0xf0
    (78, dispatch_x as *const ()),             // 0x270
    (98, state::dispatch_mesh_x as *const ()), // 0x310
    (99, driver_hint as *const ()),            // 0x318
    // Pipeline syncs, 0x408 and 0x410 (0x418 and 0x420 on newer lists):
    // a cache action, a wait for earlier work.
    (129, sync_cache as *const ()),
    (130, sync_wait as *const ()),
    (137, reset_x as *const ()), // 0x448
];

/// Newer titles' lists have two more methods in the console part of the
/// base list, after the clears (0x198/0x1a0 as before) and before
/// ExecuteIndirect, which moved from 0x1d8 to 0x1e8: every slot from 0x1d8
/// on is two later (taken here as starting exactly at 0x1d8). Inferred from
/// The title's call shapes: ExecuteIndirect 0x1e8, bottom-of-pipe
/// writes 0x238/0x240, waits 0x248/0x250, depth bounds 0x230, shading rate
/// 0x3f0/0x400, syncs 0x418/0x420, ResetX 0x458 (asserts on failure).
const fn newer_slot(slot: usize) -> usize {
    if slot >= 59 { slot + 2 } else { slot }
}

/// Methods only newer titles' lists have. 0x490: the enhanced barrier
/// `(group count, groups)`, with 16-byte groups `(type, count, barriers)`
/// and 40-byte buffer barriers (title+0x95e0 builds them). 0x470 `(u64)`:
/// the quad sample mask, sixteen bits of sample enables for each pixel of a
/// 2 x 2 quad, in place of the pipeline's sample mask until the next
/// pipeline set; the title sends it from its state flush before a draw, and
/// fades entities and cross-fades levels of detail with it.
/// Kept by the draw state
/// (`crate::draw::State::set_quad_mask`), which draws with a pipeline's
/// variant that kills the pixels it leaves out.
const NEWER_METHODS: [(usize, *const ()); 3] = [
    (142, state::quad_mask as *const ()),
    (146, barrier_groups as *const ()),
    (148, allocate_upload as *const ()),
];

const fn list_table(newer: bool) -> [*const (); 160] {
    let mut d3d12_object_result = object::d3d12_object(object::missing_table::<LIST, 160>());
    let mut i = 0;
    while i < METHODS.len() + MORE_METHODS.len() {
        let (slot, method) = if i < METHODS.len() {
            METHODS[i]
        } else {
            MORE_METHODS[i - METHODS.len()]
        };
        d3d12_object_result[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    let mut i = 0;
    while newer && i < NEWER_METHODS.len() {
        d3d12_object_result[NEWER_METHODS[i].0] = NEWER_METHODS[i].1;
        i += 1;
    }
    d3d12_object_result
}

/// Every slot up to the limit exists and logs, for the methods newer
/// titles add.
static LIST_FUNCTIONS: Table<160> = Table(list_table(false));
static NEWER_LIST_FUNCTIONS: Table<160> = Table(list_table(true));
/// Function tables for title lists whose calls are written down ([`thin`]).
static THIN_FUNCTIONS: Table<160> = Table(thin::table(false));
static NEWER_THIN_FUNCTIONS: Table<160> = Table(thin::table(true));

mod thin;
pub(crate) use thin::{defer_rr_evaluate, is_front as is_deferred_front};

/// Whether list calls are deferred through `thin` (`VELO_DEFER_LISTS=1|auto`).
pub fn thin_on() -> bool {
    thin::on()
}

/// Per-frame update for `VELO_DEFER_LISTS=auto`.
pub(crate) fn thin_frame(current_time: Instant) {
    thin::frame(current_time);
}

/// Translates any deferred title lists in a submission and returns the host-backed lists.
pub(crate) fn thin_submitted(lists: &[This], graphics: bool) -> Vec<This> {
    thin::submitted(lists, graphics)
}

/// Guards a global table rewrite against concurrent deferred-list reads of the tables it writes.
pub fn thin_drain() -> Option<impl Sized> {
    thin::drain()
}

/// Held around a draw's snapshot of persistent table `i` under `VELO_DEFER_LISTS`.
pub(crate) fn table_reading(number: u32) -> Option<impl Sized> {
    thin::reading(number)
}

/// Whether this thread is currently inside a global table rewrite (`thin_drain`).
pub(crate) fn tables_rewriting() -> bool {
    thin::rewriting()
}

/// Notes that persistent table `i` is about to be written during a global table rewrite.
pub(crate) fn table_writing(number: u32) {
    thin::table_writing(number);
}

/// Returns the list a submission will name in place of `this` (`back` when thin, else `this`).
#[allow(dead_code)]
pub(crate) fn submitted_as(current: This) -> This {
    if thin::on() {
        thin::submitted_as(current)
    } else {
        current
    }
}

/// Returns the submission key for `this`, materializing a thin front's back list
/// if no chunk has translated yet (used by `crate::dlssfg::pending_input`).
pub(crate) fn submitted_key(current: This) -> This {
    if thin::on() {
        thin::for_external_key(current)
    } else {
        current
    }
}

#[cfg(test)]
mod wait_tests;

#[cfg(test)]
mod zero_frame_alloc_detached_tests {
    use super::*;

    #[test]
    fn detached_boxes_draw_state_so_detached_stays_compact() {
        assert!(
            std::mem::size_of::<Detached>() <= 64,
            "Detached grew to {} B (expected <= 64 B with Box<State>)",
            std::mem::size_of::<Detached>()
        );
    }
}

#[cfg(test)]
mod lazy_spare_tests {
    use super::*;
    use crate::host::HostList;
    use std::ptr;
    use std::ptr::null;
    use std::sync::atomic::Ordering::Relaxed;

    fn address(host: &HostList) -> usize {
        ptr::from_ref(host) as usize
    }

    #[test]
    fn a_setup_list_submitted_again_without_a_reset_gets_a_closed_stub_and_its_reset_takes_a_spare()
    {
        let mut allocator = null();
        assert_eq!(
            create_allocator(null(), 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let mut current = null();
        assert_eq!(
            new_list(0, allocator, null(), &LIST_IIDS[0], &mut current),
            S_OK
        );
        let recorded = host_list(current).map(address).expect("a host list");
        let list = || unsafe { &*current.cast::<List>() };
        assert_eq!(close(current), S_OK);

        let (first, order) = detach(&[current]);
        assert_eq!((first.len(), order), (1, vec![0]));
        assert_eq!(address(first[0].host()), recorded);
        assert!(list().host.is_none() && list().taken.load(Relaxed));

        let (again, order) = detach(&[current, current]);
        assert_eq!((again.len(), order), (1, vec![0, 0]));
        assert_ne!(address(again[0].host()), recorded);
        assert!(again[0].host().untouched());
        assert!(list().host.is_none() && list().taken.load(Relaxed));

        assert_eq!(reset(current, allocator, null()), S_OK);
        assert!(host_list(current).is_some() && !list().taken.load(Relaxed));
        assert_eq!(close(current), S_OK);
        drop((first, again));
        list_release(current);
        allocator_release(allocator);
    }
}

#[cfg(test)]
mod zero_gs_rect_wave_tests {
    use super::*;
    use crate::host::Host;
    use crate::hostmem::Pool;
    use std::ptr;
    use windows::Win32::Graphics::Direct3D12::*;

    fn make_test_list(_host: &Host) -> Box<List> {
        boxed(0, ptr::null(), Made::Title)
    }

    fn upload_u32s(host: &Host, data_words: &[u32]) -> ID3D12Resource {
        let raw_bytes = (data_words.len() * 4).max(256) as u64;
        let (buffer, pointer) = host
            .upload_buffer(Pool::Copies, raw_bytes)
            .expect("upload buffer");
        unsafe {
            ptr::copy_nonoverlapping(
                data_words.as_ptr().cast::<u8>(),
                pointer,
                data_words.len() * 4,
            );
        }
        buffer
    }

    fn readback_u32s(
        host: &Host,
        source: &ID3D12Resource,
        source_offset: u64,
        word_count: usize,
    ) -> Vec<u32> {
        let raw_bytes = (word_count * 4) as u64;
        let back_buffer = host
            .read_back_buffer(Pool::ReadBack, raw_bytes.max(256))
            .expect("readback buffer");
        let duplicate = host.new_list().expect("copy list");
        duplicate.keep(source);
        duplicate.keep(&back_buffer);
        duplicate.mark_work();
        unsafe {
            duplicate
                .list
                .CopyBufferRegion(&back_buffer, 0, source, source_offset, raw_bytes);
        }
        duplicate.close();
        host.execute(&[&duplicate]);
        let mut output = vec![0u32; word_count];
        unsafe {
            let mut pointer: *mut core::ffi::c_void = ptr::null_mut();
            let span = D3D12_RANGE {
                Begin: 0,
                End: raw_bytes as usize,
            };
            back_buffer
                .Map(0, Some(&span), Some(&mut pointer))
                .expect("map readback");
            ptr::copy_nonoverlapping(pointer.cast::<u32>(), output.as_mut_ptr(), word_count);
            let empty = D3D12_RANGE { Begin: 0, End: 0 };
            back_buffer.Unmap(0, Some(&empty));
        }
        duplicate.release();
        output
    }

    #[test]
    fn zero_gs_rect_wave_90_mesh_and_64_expand_layouts_with_single_prepass_and_barrier() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let source_buffer = upload_u32s(host, &[30u32, 1, 0, 0].repeat(90));

        // Case A (sub=492 MeshShader pattern): 180 contiguous draws across 90 arg slots -> 1 prepass, 1 dispatch, 1 barrier.
        let mut list_a = make_test_list(host);
        let this_a: This = ptr::from_mut(list_a.as_mut()).cast();
        assert!(prepare_rect_wave_with_probes(
            &mut list_a,
            crate::indirect::rect_batch_available,
            fresh_list,
        ));
        for index in 0..180u64 {
            let current = list_a.host.as_deref().unwrap();
            let (_, _, target_stride) = list_a
                .rect_wave
                .enqueue_raw(
                    current,
                    (&source_buffer, (index / 2) * 16),
                    None,
                    true,
                    16,
                    1,
                )
                .unwrap();
            assert_eq!(target_stride, crate::indirect::RECT_MESH_RECORD_BYTES);
        }
        let statistics_a = seal_rect_wave(this_a).expect("wave A sealed");
        assert_eq!(statistics_a.unique_jobs, 90);
        assert_eq!(statistics_a.dispatches, 1);
        assert_eq!(statistics_a.barriers, 1);
        assert!(!statistics_a.used_direct_fallback);
        assert_eq!(list_a.earlier.len(), 1);
        list_a.host.as_deref().unwrap().close();
        for item in &list_a.earlier {
            item.host.release();
        }
        list_a.host.as_deref().unwrap().release();

        // Case B (sub=232 ExpandTriangles pattern): prior dispatch/work on host_0 -> cut host_0, then 64 draws on host_1.
        let mut list_b = make_test_list(host);
        let this_b: This = ptr::from_mut(list_b.as_mut()).cast();
        note_rect_wave_hazard(this_b);
        list_b.host.as_deref().unwrap().mark_work();
        assert!(list_b.rect_wave_dirty);
        assert!(prepare_rect_wave_with_probes(
            &mut list_b,
            crate::indirect::rect_batch_available,
            fresh_list,
        ));
        assert!(!list_b.rect_wave_dirty);
        assert_eq!(
            list_b.earlier.len(),
            1,
            "host_0 producer sealed before wave"
        );
        for index in 0..64u64 {
            let current = list_b.host.as_deref().unwrap();
            let (_, _, target_stride) = list_b
                .rect_wave
                .enqueue_raw(current, (&source_buffer, index * 16), None, false, 16, 1)
                .unwrap();
            assert_eq!(target_stride, 16);
        }
        let statistics_b = seal_rect_wave(this_b).expect("wave B sealed");
        assert_eq!(statistics_b.unique_jobs, 64);
        assert_eq!(statistics_b.dispatches, 1);
        assert_eq!(statistics_b.barriers, 1);
        assert_eq!(
            list_b.earlier.len(),
            2,
            "preceded list must order [host_0 (producer), prepass] before host_1"
        );
        list_b.host.as_deref().unwrap().close();
        for item in &list_b.earlier {
            item.host.release();
        }
        list_b.host.as_deref().unwrap().release();
    }

    #[test]
    fn zero_gs_rect_wave_splits_at_mid_list_producer_hazard_for_mesh_and_expand() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let ind_buffer = host.uav_buffer(Pool::Copies, 4096).expect("ind_buf");
        let count_buffer = host.uav_buffer(Pool::Copies, 256).expect("count_buf");

        let mut w1_words = Vec::with_capacity(90 * 4);
        for index in 0..90u32 {
            w1_words.extend_from_slice(&[30, 1, 3 * index, index]);
        }
        let w1_ind_up = upload_u32s(host, &w1_words);
        let w1_count_up = upload_u32s(host, &[1u32, 0, 0, 0]);

        let mut w2_words = Vec::with_capacity(90 * 4);
        for index in 0..90u32 {
            w2_words.extend_from_slice(&[63, 2, 6 * index, index + 100]);
        }
        let w2_ind_up = upload_u32s(host, &w2_words);
        let w2_count_up = upload_u32s(host, &[1u32, 0, 0, 0]);

        let initial = host.new_list().expect("init");
        initial.keep(&w1_ind_up);
        initial.keep(&w1_count_up);
        initial.keep(&ind_buffer);
        initial.keep(&count_buffer);
        initial.mark_work();
        unsafe {
            initial
                .list
                .CopyBufferRegion(&ind_buffer, 0, &w1_ind_up, 0, (90 * 16) as u64);
            initial
                .list
                .CopyBufferRegion(&count_buffer, 0, &w1_count_up, 0, 16);
        }
        initial.close();
        host.execute(&[&initial]);
        initial.release();

        let mut test_list = make_test_list(host);
        let this: This = ptr::from_mut(test_list.as_mut()).cast();
        assert!(prepare_rect_wave_with_probes(
            &mut test_list,
            crate::indirect::rect_batch_available,
            fresh_list,
        ));

        let mut w1_slots = Vec::with_capacity(90);
        for index in 0..90u64 {
            let current = test_list.host.as_deref().unwrap();
            let (target, location, _) = test_list
                .rect_wave
                .enqueue_raw(
                    current,
                    (&ind_buffer, index * 16),
                    Some((&count_buffer, 0)),
                    true,
                    16,
                    1,
                )
                .unwrap();
            w1_slots.push((target, location));
        }

        note_rect_wave_hazard(this);
        assert_eq!(test_list.earlier.len(), 1);
        assert!(test_list.rect_wave.is_empty());
        assert!(test_list.rect_wave_dirty);

        {
            let host_0 = test_list.host.as_deref().unwrap();
            host_0.keep(&w2_ind_up);
            host_0.keep(&w2_count_up);
            host_0.keep(&ind_buffer);
            host_0.keep(&count_buffer);
            host_0.mark_work();
            unsafe {
                host_0
                    .list
                    .CopyBufferRegion(&ind_buffer, 0, &w2_ind_up, 0, (90 * 16) as u64);
                host_0
                    .list
                    .CopyBufferRegion(&count_buffer, 0, &w2_count_up, 0, 16);
            }
            crate::barriers::sync_wait(host_0);
        }

        assert!(prepare_rect_wave_with_probes(
            &mut test_list,
            crate::indirect::rect_batch_available,
            fresh_list,
        ));
        assert_eq!(test_list.earlier.len(), 2);

        let mut w2_slots = Vec::with_capacity(90);
        for index in 0..90u64 {
            let current = test_list.host.as_deref().unwrap();
            let (target, location, _) = test_list
                .rect_wave
                .enqueue_raw(
                    current,
                    (&ind_buffer, index * 16),
                    Some((&count_buffer, 0)),
                    true,
                    16,
                    1,
                )
                .unwrap();
            w2_slots.push((target, location));
        }
        let statistics_w2 = seal_rect_wave(this).expect("Wave 2 sealed");
        assert_eq!(statistics_w2.dispatches, 1);
        assert_eq!(statistics_w2.barriers, 1);
        assert_eq!(test_list.earlier.len(), 3);
        test_list.host.as_deref().unwrap().close();

        let runs: Vec<&crate::host::HostList> = test_list
            .earlier
            .iter()
            .map(|this_earlier| this_earlier.host.as_ref())
            .chain(test_list.host.as_deref())
            .collect();
        host.execute(&runs);

        let out_w1 = readback_u32s(host, &w1_slots[0].0, w1_slots[0].1, 90 * 7);
        let out_w2 = readback_u32s(host, &w2_slots[0].0, w2_slots[0].1, 90 * 7);
        for index in 0..90usize {
            let b = index * 7;
            assert_eq!(&out_w1[b..b + 7], &[10, 0, 0, 1, 1, 1, 1]);
            assert_eq!(&out_w2[b..b + 7], &[21, 0, 0, 2, 3, 2, 1]);
        }

        for item in &test_list.earlier {
            item.host.release();
        }
        test_list.host.as_deref().unwrap().release();
    }

    #[test]
    fn zero_gs_rect_wave_fail_closed_and_thin_back_owner_handoff() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let source_buffer = upload_u32s(host, &[30u32, 1, 0, 0, 63, 2, 0, 0]);

        // 1. Unavailable PSO -> fail closed without cutting.
        let mut list_no_pipeline_state = make_test_list(host);
        list_no_pipeline_state.rect_wave_dirty = true;
        assert!(!prepare_rect_wave_with_probes(
            &mut list_no_pipeline_state,
            || false,
            fresh_list
        ));
        assert!(!list_no_pipeline_state.rect_wave.has_prepass());
        assert!(list_no_pipeline_state.earlier.is_empty());
        list_no_pipeline_state.host.as_deref().unwrap().close();
        list_no_pipeline_state.host.as_deref().unwrap().release();

        // 2. Unavailable prepass list -> fail closed without cutting.
        let mut list_no_pre = make_test_list(host);
        list_no_pre.rect_wave_dirty = true;
        assert!(!prepare_rect_wave_with_probes(
            &mut list_no_pre,
            || true,
            || None
        ));
        assert!(!list_no_pre.rect_wave.has_prepass());
        assert!(list_no_pre.earlier.is_empty());
        list_no_pre.host.as_deref().unwrap().close();
        list_no_pre.host.as_deref().unwrap().release();

        // 3. Armed-but-unused prepass -> discarded cleanly on seal and release_back.
        let mut list_unused = make_test_list(host);
        let this_unused: This = ptr::from_mut(list_unused.as_mut()).cast();
        assert!(prepare_rect_wave_with_probes(
            &mut list_unused,
            crate::indirect::rect_batch_available,
            fresh_list,
        ));
        assert!(list_unused.rect_wave.has_prepass());
        // Simulate thin.rs translator thread handoff (`clear_back_owner`) + `release_back`.
        clear_back_owner(this_unused);
        assert!(seal_rect_wave(this_unused).is_none());
        assert!(!list_unused.rect_wave.has_prepass());
        assert!(list_unused.earlier.is_empty());
        release_back(this_unused);
        assert!(list_unused.host.is_none());
        assert!(!list_unused.rect_wave_dirty);

        // 4. Positive path across simulated thin.rs translator slice handoff (`clear_back_owner`).
        let mut list_thin = make_test_list(host);
        let this_thin: This = ptr::from_mut(list_thin.as_mut()).cast();
        assert!(prepare_rect_wave_with_probes(
            &mut list_thin,
            crate::indirect::rect_batch_available,
            fresh_list,
        ));
        let (dst0, at0, _) = {
            let current = list_thin.host.as_deref().unwrap();
            list_thin
                .rect_wave
                .enqueue_raw(current, (&source_buffer, 0), None, true, 16, 1)
                .unwrap()
        };
        // Handoff to another translator thread mid-wave.
        clear_back_owner(this_thin);
        let (dst1, at1, _) = {
            let current = list_thin.host.as_deref().unwrap();
            list_thin
                .rect_wave
                .enqueue_raw(current, (&source_buffer, 16), None, false, 16, 1)
                .unwrap()
        };
        let statistics = seal_rect_wave(this_thin).expect("sealed after handoff");
        assert_eq!(statistics.dispatches, 1);
        assert_eq!(statistics.barriers, 1);
        list_thin.host.as_deref().unwrap().close();

        let runs: Vec<&crate::host::HostList> = list_thin
            .earlier
            .iter()
            .map(|this_earlier| this_earlier.host.as_ref())
            .chain(list_thin.host.as_deref())
            .collect();
        host.execute(&runs);
        assert_eq!(readback_u32s(host, &dst0, at0, 7), [10, 0, 0, 1, 1, 1, 1]);
        assert_eq!(readback_u32s(host, &dst1, at1, 4), [126, 2, 0, 0]);
        for item in &list_thin.earlier {
            item.host.release();
        }
        list_thin.host.as_deref().unwrap().release();
    }
}
