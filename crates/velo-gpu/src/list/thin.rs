//! Deferred command-list recording and thread-capped, lock-free chunk-pooled
//! translation (`VELO_DEFER_LISTS=1|auto`, default OFF).
//!
//! Why: title render workers spend most of their CPU time translating D3D12.X
//! list calls into host D3D12 state/descriptors. When `VELO_DEFER_LISTS=1`,
//! each title list call appends its packed arguments into a fixed-size chunk
//! stream; a bounded pool of translator threads (`VELO_DEFER_THREADS`, default
//! `min(4, max(2, logical_cores / 4))` — 4 threads on 16T CPUs to avoid
//! oversubscribing game workers) replays those chunks onto host-backed lists.
//!
//! Unlike upstream naive pooling (which hoarded buffers in translator TLS and
//! fell back to a contended global mutex + cross-thread `mimalloc` frees),
//! chunks recycle through a lock-free bounded MPMC ring (`ChunkPool`) directly
//! from translator threads back to recording threads with zero mutex contention
//! and zero cross-thread drops in steady state.

mod adapt;
mod trace;

use super::NEWER_THIN_FUNCTIONS;
use super::THIN_FUNCTIONS;
use super::USE_THREAD_DIMENSIONS;
use super::add_counts;
use super::clear_back_owner;
use super::host_lists_of;
use super::ignored_state;
use super::list_table;
use super::note_rect_wave_hazard;
use super::push_back_upload;
use super::release_back;
use super::reset;
use super::with_back_state;
use super::*;
use crate::cardzones;
use crate::descriptor::RtvRecord;
use crate::dlssfg;
use crate::draw;
use crate::host;
use crate::host::FastMap;
use crate::host::FastSet;
use crate::pipeline;
use crate::queue;
use crate::tablefill;
use std::cell::UnsafeCell;
use std::cmp::Reverse;
use std::collections::VecDeque;
use std::env;
use std::hint;
use std::iter;
use std::marker::PhantomData;
use std::mem;
use std::panic;
use std::panic::AssertUnwindSafe;
use std::ptr;
use std::ptr::NonNull;
use std::slice;
use std::sync::Once;
use std::sync::RwLock;
use std::sync::RwLockReadGuard;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use std::time::Instant;

use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// Words after which an open chunk is handed to the translator pool.
const CHUNK: usize = 384;
/// Initial capacity of a freshly allocated chunk buffer (`5 KiB`).
const CHUNK_INIT_CAP: usize = CHUNK + 256;
/// Maximum word capacity eligible for lock-free pool reuse (`48 KiB`).
const CHUNK_MAX_CAP: usize = 16 * CHUNK;
/// Bounded MPMC chunk-pool capacity (must be a power of two; `1024 * 5 KiB ~= 5 MiB`).
const CHUNK_POOL_CAP: usize = 1024;
/// Maximum translator threads with dedicated persistent-table read lock shards.
const MOST_THREADS: usize = 32;
/// Maximum cached back-list shells (`<= 96` so idle lists never hoard VRAM).
const BACKS_MOST: usize = 96;
/// Preempt non-required background recordings at every chunk boundary when a
/// submission is actively waiting.
const WORKER_QUANTUM: usize = 1;

#[inline]
fn chunk() -> usize {
    CHUNK
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeferMode {
    Off,
    On,
    Auto,
}

impl DeferMode {
    fn parse(requested: Option<&str>) -> Self {
        match requested
            .map(|this_requested| this_requested.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("1" | "on" | "true" | "yes") => Self::On,
            Some("auto") => Self::Auto,
            _ => Self::Off,
        }
    }
}

/// Whether list calls are deferred (`VELO_DEFER_LISTS=1|auto`, default OFF).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = env::var("VELO_DEFER_LISTS").ok();
        let chosen_mode = DeferMode::parse(asked.as_deref());
        if chosen_mode == DeferMode::Off {
            return false;
        }
        if host::host().is_none() {
            tracing::warn!(
                asked = asked.as_deref(),
                "VELO_DEFER_LISTS requested before host device was created: staying off"
            );
            return false;
        }
        let _ = AUTO.set(chosen_mode == DeferMode::Auto);
        start();
        true
    })
}

static AUTO: OnceLock<bool> = OnceLock::new();
static DEFERRING: AtomicBool = AtomicBool::new(true);
static ADAPT: Mutex<Option<adapt::Adapt>> = Mutex::new(None);

#[inline]
fn deferring() -> bool {
    DEFERRING.load(Relaxed)
}

/// Per-frame hook for `VELO_DEFER_LISTS=auto`.
pub(crate) fn frame(current_time: Instant) {
    if !AUTO.get().copied().unwrap_or(false) {
        return;
    }
    let mut adapt = held(&ADAPT);
    let adapt = adapt.get_or_insert_with(|| {
        tracing::info!(
            "deferred lists (auto): trying translator threads and title threads in turn"
        );
        adapt::Adapt::new(current_time)
    });
    let verdict = adapt.frame(current_time, draw::drawn());
    DEFERRING.store(adapt.defer(), Relaxed);
    if let Some(v) = verdict {
        tracing::info!(
            ours = v.defer,
            pairs = v.pairs,
            ours_better_in = v.wins,
            score_ours_over_titles = format_args!("{:.3}", v.ratio),
            "deferred lists (auto): {} translate for the next {} s",
            if v.defer {
                "translator threads"
            } else {
                "title threads"
            },
            adapt::HOLD.as_secs(),
        );
    }
}

#[inline]
fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|error| error.into_inner())
}

// ---------------------------------------------------------------------------
// Lock-free bounded MPMC chunk pool (Vyukov ring, cache-line padded).

#[repr(align(64))]
struct CachePadded<T>(T);

#[repr(align(64))]
struct ChunkSlot {
    seq: AtomicUsize,
    val: UnsafeCell<Option<Vec<u64>>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChunkPoolStats {
    pub(crate) hits: u64,
    pub(crate) allocs: u64,
    pub(crate) returns: u64,
    pub(crate) drops: u64,
}

/// Lock-free bounded MPMC ring of recycled `Vec<u64>` chunk buffers.
///
/// Translator threads push finished chunks directly here (never hoarding them
/// in translator-local TLS or dropping them cross-thread into `mimalloc`), and
/// recording threads pop warm chunks via a single uncontended atomic CAS.
struct ChunkPool {
    head: CachePadded<AtomicUsize>,
    tail: CachePadded<AtomicUsize>,
    slots: Box<[ChunkSlot]>,
    mask: usize,
    cap: usize,
    hits: AtomicU64,
    allocs: AtomicU64,
    returns: AtomicU64,
    drops: AtomicU64,
}

// SAFETY: `ChunkSlot::val` is exclusively written by a producer after winning
// `tail` CAS when `seq == pos` (and published via Release store `pos + 1`),
// and exclusively read/taken by a consumer after winning `head` CAS when
// `seq == pos + 1` (and released via Release store `pos + cap`).
unsafe impl Send for ChunkPool {}
unsafe impl Sync for ChunkPool {}

impl ChunkPool {
    fn with_capacity(limit: usize) -> Self {
        assert!(
            limit >= 2 && limit.is_power_of_two(),
            "ChunkPool capacity must be power-of-two >= 2"
        );
        let slots: Vec<ChunkSlot> = (0..limit)
            .map(|index| ChunkSlot {
                seq: AtomicUsize::new(index),
                val: UnsafeCell::new(None),
            })
            .collect();
        Self {
            head: CachePadded(AtomicUsize::new(0)),
            tail: CachePadded(AtomicUsize::new(0)),
            slots: slots.into_boxed_slice(),
            mask: limit - 1,
            cap: limit,
            hits: AtomicU64::new(0),
            allocs: AtomicU64::new(0),
            returns: AtomicU64::new(0),
            drops: AtomicU64::new(0),
        }
    }

    #[inline]
    fn push(&self, mut buffer: Vec<u64>) -> bool {
        let limit = buffer.capacity();
        if limit == 0 || limit > CHUNK_MAX_CAP {
            if limit != 0 {
                self.drops.fetch_add(1, Relaxed);
            }
            return false;
        }
        buffer.clear();
        let mut position = self.tail.0.load(Relaxed);
        loop {
            // SAFETY: `pos & self.mask < self.slots.len()`.
            let slot = unsafe { self.slots.get_unchecked(position & self.mask) };
            let sequence = slot.seq.load(Acquire);
            let difference = sequence.wrapping_sub(position) as isize;
            if difference == 0 {
                match self.tail.0.compare_exchange_weak(
                    position,
                    position.wrapping_add(1),
                    Relaxed,
                    Relaxed,
                ) {
                    Ok(_) => {
                        // SAFETY: exclusive ownership of this slot for turn `pos`.
                        unsafe { *slot.val.get() = Some(buffer) };
                        slot.seq.store(position.wrapping_add(1), Release);
                        self.returns.fetch_add(1, Relaxed);
                        return true;
                    }
                    Err(following) => position = following,
                }
            } else if difference < 0 {
                self.drops.fetch_add(1, Relaxed);
                return false;
            } else {
                hint::spin_loop();
                position = self.tail.0.load(Relaxed);
            }
        }
    }

    #[inline]
    fn pop(&self) -> Option<Vec<u64>> {
        let mut position = self.head.0.load(Relaxed);
        loop {
            // SAFETY: `pos & self.mask < self.slots.len()`.
            let slot = unsafe { self.slots.get_unchecked(position & self.mask) };
            let sequence = slot.seq.load(Acquire);
            let difference = sequence.wrapping_sub(position.wrapping_add(1)) as isize;
            if difference == 0 {
                match self.head.0.compare_exchange_weak(
                    position,
                    position.wrapping_add(1),
                    Relaxed,
                    Relaxed,
                ) {
                    Ok(_) => {
                        // SAFETY: producer published `Some(buf)` with Release before `seq = pos + 1`.
                        let buffer = unsafe { (*slot.val.get()).take() };
                        slot.seq.store(position.wrapping_add(self.cap), Release);
                        self.hits.fetch_add(1, Relaxed);
                        return buffer;
                    }
                    Err(following) => position = following,
                }
            } else if difference < 0 {
                return None;
            } else {
                hint::spin_loop();
                position = self.head.0.load(Relaxed);
            }
        }
    }

    #[inline]
    fn take_or_alloc(&self) -> Vec<u64> {
        if let Some(buffer) = self.pop() {
            return buffer;
        }
        self.allocs.fetch_add(1, Relaxed);
        Vec::with_capacity(CHUNK_INIT_CAP)
    }

    #[allow(dead_code)]
    fn stats(&self) -> ChunkPoolStats {
        ChunkPoolStats {
            hits: self.hits.load(Relaxed),
            allocs: self.allocs.load(Relaxed),
            returns: self.returns.load(Relaxed),
            drops: self.drops.load(Relaxed),
        }
    }
}

impl Drop for ChunkPool {
    fn drop(&mut self) {
        for slot in &mut self.slots {
            let _ = slot.val.get_mut().take();
        }
    }
}

fn chunk_pool() -> &'static ChunkPool {
    static POOL: OnceLock<ChunkPool> = OnceLock::new();
    POOL.get_or_init(|| ChunkPool::with_capacity(CHUNK_POOL_CAP))
}

#[inline]
fn take_word_buf() -> Vec<u64> {
    chunk_pool().take_or_alloc()
}

#[inline]
fn recycle_word_buf(buffer: Vec<u64>) {
    let _ = chunk_pool().push(buffer);
}

#[inline]
fn give_back(streams: impl IntoIterator<Item = Vec<u64>>) {
    let pool = chunk_pool();
    for stream in streams {
        let _ = pool.push(stream);
    }
}

// ---------------------------------------------------------------------------
// COM lifetime pinning (W3-5 warm dedup per recording).

/// Calls COM `IUnknown::AddRef` (vtable slot 1) on a non-null object pointer.
///
/// # Safety
/// `ptr` must be null or point to a live COM `Object` whose vtable slot 1 is `AddRef`.
#[inline]
unsafe fn com_add_ref(current: This) {
    if current.is_null() {
        return;
    }
    // SAFETY: every console/host COM object starts with a vtable pointer whose
    // slot 1 is `extern "system" fn(This) -> u32` (`AddRef`).
    let vtable = unsafe { (*current).table() };
    let add_ref: extern "system" fn(This) -> u32 = unsafe { mem::transmute(*vtable.add(1)) };
    add_ref(current);
}

/// Calls COM `IUnknown::Release` (vtable slot 2) on a non-null object pointer.
///
/// # Safety
/// `ptr` must match a prior [`com_add_ref`] call on a live COM `Object`.
#[inline]
unsafe fn com_release(current: This) {
    if current.is_null() {
        return;
    }
    let vtable = unsafe { (*current).table() };
    let release: extern "system" fn(This) -> u32 = unsafe { mem::transmute(*vtable.add(2)) };
    release(current);
}

fn release_refs(refs: impl IntoIterator<Item = usize>) {
    for pointer in refs {
        // SAFETY: every entry came from `Front::retain`, which called `com_add_ref`.
        unsafe { com_release(pointer as This) };
    }
}

static EMPTY_LISTS_ELIDED: AtomicU64 = AtomicU64::new(0);

#[allow(dead_code)]
pub(crate) fn empty_lists_elided() -> u64 {
    EMPTY_LISTS_ELIDED.load(Relaxed)
}

const RETAIN_SLOTS: usize = 32;

/// Non-owning membership index for per-recording COM pin deduplication (`W3-5`).
/// Pins move into `Recording`'s `Inner::refs` at handover and are never released
/// while the front is open. Never evicts a key so a second pin is never taken.
#[derive(Default)]
struct Retained {
    slots: [usize; RETAIN_SLOTS],
    overflow: Option<Box<FastSet<usize>>>,
    overflow_active: bool,
}

impl Retained {
    #[inline]
    fn insert(&mut self, address: usize) -> bool {
        debug_assert_ne!(address, 0);
        if self.overflow_active {
            return self
                .overflow
                .as_mut()
                .expect("active overflow set")
                .insert(address);
        }
        let begin = address >> 5;
        for index in 0..RETAIN_SLOTS {
            let slot = &mut self.slots[(begin + index) & (RETAIN_SLOTS - 1)];
            if *slot == address {
                return false;
            }
            if *slot == 0 {
                *slot = address;
                return true;
            }
        }
        let or_insert_with = self
            .overflow
            .get_or_insert_with(|| Box::new(FastSet::default()));
        or_insert_with.clear();
        or_insert_with.extend(self.slots);
        or_insert_with.insert(address);
        self.overflow_active = true;
        true
    }

    #[inline]
    fn clear(&mut self) {
        self.slots = [0; RETAIN_SLOTS];
        self.overflow_active = false;
        if let Some(set) = &mut self.overflow {
            set.clear();
            if set.capacity() > 512 {
                self.overflow = None;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Recording front (per title list).

#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    captures_surfaces: bool,
    deferred_rr: bool,
    words: Vec<u64>,
    refs: Vec<usize>,
    retained: Retained,
    /// Any command whose translation has side effects observable outside this list.
    has_work: bool,
    /// Set once any chunk has been handed off (or externally flushed).
    handed_any: bool,
    closed: bool,
    submitted: bool,
    /// Upload blocks handed out while closed / unrecorded.
    unrecorded: Vec<Vec<u8>>,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    #[inline]
    fn retain(&mut self, current: This) {
        if self.closed || self.recording.is_none() || current.is_null() {
            return;
        }
        let address = current as usize;
        if !self.retained.insert(address) {
            return;
        }
        // SAFETY: title is actively passing this COM pointer into a list call.
        unsafe { com_add_ref(current) };
        self.refs.push(address);
    }

    fn clear_refs(&mut self) {
        self.retained.clear();
        release_refs(self.refs.drain(..));
        if self.refs.capacity() > 512 {
            self.refs = Vec::new();
        }
    }

    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        drop_chunk_payloads(&self.words);
        let buffer = mem::take(&mut self.words);
        recycle_word_buf(buffer);
        self.clear_refs();
    }

    pub(super) fn begin(&mut self, category: u32, pipeline: This) {
        self.leave();
        if self.words.capacity() == 0 {
            self.words = take_word_buf();
        }
        let recording = Arc::new(Recording::new(category));
        self.captures_surfaces =
            recording.surfaces.is_some() && pipeline::captures_rr_surfaces(pipeline);
        self.recording = Some(recording);
        self.unrecorded.clear();
        self.has_work = false;
        self.deferred_rr = false;
        self.handed_any = false;
        self.closed = false;
        self.submitted = false;
        self.retain(pipeline);
        self.put([RESET, pipeline as u64]);
    }

    #[inline]
    fn put<const N: usize>(&mut self, mut command: [u64; N]) {
        const { assert!(N > 0) }
        if self.closed || self.recording.is_none() {
            return;
        }
        let operation = command[0];
        self.has_work |= !is_pure_state_op(operation);
        if operation == Plain::SET_PIPELINE as u64
            && self
                .recording
                .as_ref()
                .is_some_and(|this_recording| this_recording.surfaces.is_some())
        {
            self.captures_surfaces = pipeline::captures_rr_surfaces(command[1] as This);
        }
        let captures = self.captures_surfaces
            && (operation == Plain::DISPATCH as u64
                || operation == Plain::DISPATCH_X as u64
                || operation == Plain::EXECUTE_INDIRECT as u64);
        if captures {
            // Publish producer membership before the chunk can become runnable.
            self.recording
                .as_ref()
                .unwrap()
                .surface_producer
                .store(true, Release);
        }
        command[0] |= (N as u64 - 1) << 16;
        self.words.extend_from_slice(&command);
        if captures || self.words.len() >= chunk() {
            self.hand_over();
        }
    }

    fn put_with(&mut self, operation: u64, arguments: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        self.has_work |= !is_pure_state_op(operation);
        let word_count = self.words.len();
        self.words.push(0);
        self.words.extend_from_slice(arguments);
        for blob in blobs {
            let origin = self.words.len();
            self.words.resize(origin + blob.len().div_ceil(8), 0);
            // SAFETY: freshly grown `u64` backing holds `blob.len()` plain bytes.
            unsafe {
                ptr::copy_nonoverlapping(
                    blob.as_ptr(),
                    self.words.as_mut_ptr().add(origin).cast(),
                    blob.len(),
                );
            }
        }
        let length = (self.words.len() - word_count - 1) as u64;
        self.words[word_count] = operation | length << 16;
        if self.words.len() >= chunk() {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else {
            return;
        };
        if self.words.is_empty() || self.deferred_rr {
            return;
        }
        let data_words = if self.closed {
            mem::take(&mut self.words)
        } else {
            self.handed_any = true;
            mem::replace(&mut self.words, take_word_buf())
        };
        let word_count = data_words.len() as u64;
        let schedule = {
            let mut nested = held(&recording.inner);
            nested.chunks.push_back(data_words);
            nested.advance_by(&recording.handed_words, word_count);
            nested.advance(&recording.handed);
            nested.refs.append(&mut self.refs);
            let newly_scheduled = !mem::replace(&mut nested.scheduled, true);
            if newly_scheduled && let Some(t) = nested.trace_mut() {
                t.queued = Some(Instant::now());
            }
            newly_scheduled
        };
        if !schedule {
            return;
        }
        if !deferring() && !rewriting() {
            recording.clone().run_guarded();
            return;
        }
        let wake = {
            let mut prepared = held(&READY);
            if recording.required.load(Acquire) {
                prepared.queue.push_front(recording.clone());
            } else {
                prepared.queue.push_back(recording.clone());
            }
            prepared.idle != 0
        };
        if wake {
            WORK.notify_one();
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let Some(recording) = &self.recording else {
            return;
        };
        // B5: short-circuit empty/state-only recordings without allocating a back list
        // or waking a translator thread.
        if !self.has_work && !self.handed_any && !velo_tracy::ON && !cardzones::times() {
            recording.mark_empty_done();
            recycle_word_buf(mem::take(&mut self.words));
            self.clear_refs();
            EMPTY_LISTS_ELIDED.fetch_add(1, Relaxed);
            return;
        }
        self.words.push(CLOSE);
        self.hand_over();
        if !self.deferred_rr {
            self.clear_refs();
        }
    }
}

// ---------------------------------------------------------------------------
// Ready queue, scheduling, and demand-priority workers.

struct ReadyQueue {
    queue: VecDeque<Arc<Recording>>,
    idle: usize,
}

impl ReadyQueue {
    const fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            idle: 0,
        }
    }
}

static READY: Mutex<ReadyQueue> = Mutex::new(ReadyQueue::new());
static WORK: Condvar = Condvar::new();
static SUBMITTING: AtomicUsize = AtomicUsize::new(0);

fn default_on_flag(requested: Option<&str>) -> bool {
    !requested.map(str::trim).is_some_and(|value| {
        value == "0"
            || value.eq_ignore_ascii_case("off")
            || value.eq_ignore_ascii_case("false")
            || value.eq_ignore_ascii_case("no")
    })
}

fn early_priority() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| default_on_flag(env::var("VELO_THIN_EARLY_PRIORITY").ok().as_deref()))
}

fn largest_first() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| default_on_flag(env::var("VELO_THIN_LARGEST_FIRST").ok().as_deref()))
}

fn trace_us() -> u64 {
    static US: OnceLock<u64> = OnceLock::new();
    *US.get_or_init(|| {
        env::var("VELO_THIN_TRACE_MS")
            .ok()
            .and_then(|raw_value| raw_value.trim().parse::<u64>().ok())
            .unwrap_or(0)
            .saturating_mul(1_000)
    })
}

fn fast_cores_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        matches!(
            std::env::var("VELO_THIN_CORES")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("1" | "fast" | "pcores" | "FAST" | "PCORES")
        )
    })
}

struct Submission;

impl Submission {
    fn begin() -> Self {
        SUBMITTING.fetch_add(1, AcqRel);
        Self
    }
}

impl Drop for Submission {
    fn drop(&mut self) {
        SUBMITTING.fetch_sub(1, Release);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PriorityMode {
    Normal,
    NormalUnthrottled,
    Demand,
    AboveNormal,
}

impl PriorityMode {
    fn parse(requested: Option<&str>) -> Self {
        match requested.map(str::trim) {
            Some("0" | "normal" | "off" | "NORMAL" | "OFF") => Self::Normal,
            Some(
                "1" | "on" | "true" | "above" | "above_normal" | "always" | "ON" | "TRUE" | "ABOVE"
                | "ABOVE_NORMAL" | "ALWAYS",
            ) => Self::AboveNormal,
            Some(s) if s.eq_ignore_ascii_case("normal-unthrottled") => Self::NormalUnthrottled,
            _ => Self::Demand,
        }
    }

    fn disable_throttling(self) -> bool {
        self != Self::Normal
    }

    fn peak_priority(self) -> i32 {
        match self {
            Self::Normal | Self::NormalUnthrottled => 0,
            Self::Demand | Self::AboveNormal => 1,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::NormalUnthrottled => "normal-unthrottled",
            Self::Demand => "demand_above_normal",
            Self::AboveNormal => "above_normal",
        }
    }
}

fn priority_mode() -> PriorityMode {
    static MODE: OnceLock<PriorityMode> = OnceLock::new();
    *MODE.get_or_init(|| PriorityMode::parse(env::var("VELO_THIN_PRIORITY").ok().as_deref()))
}

#[inline]
fn pack_owner(slot: usize, epoch: u64) -> u64 {
    if slot >= 255 {
        return 0;
    }
    ((slot as u64) + 1) | (epoch << 8)
}

#[inline]
fn unpack_owner(packed: u64) -> Option<(usize, u64)> {
    let marker = (packed & 0xff) as usize;
    if marker == 0 {
        return None;
    }
    Some((marker - 1, packed >> 8))
}

#[cfg(windows)]
fn duplicate_current_thread_handle() -> usize {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, THREAD_SET_INFORMATION,
    };
    let mut raw_handle: HANDLE = ptr::null_mut();
    // SAFETY: pseudo-handles refer to the current process/thread.
    let succeeded = unsafe {
        let proc = GetCurrentProcess();
        DuplicateHandle(
            proc,
            GetCurrentThread(),
            proc,
            &raw mut raw_handle,
            THREAD_SET_INFORMATION,
            0,
            0,
        )
    };
    if succeeded != 0 {
        return raw_handle as usize;
    }
    let succeeded = unsafe {
        let proc = GetCurrentProcess();
        DuplicateHandle(
            proc,
            GetCurrentThread(),
            proc,
            &raw mut raw_handle,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if succeeded != 0 {
        raw_handle as usize
    } else {
        0
    }
}

#[cfg(not(windows))]
fn duplicate_current_thread_handle() -> usize {
    0
}

#[cfg(windows)]
fn set_thread_priority_os(raw_handle: usize, is_self: bool, above_normal: bool) -> bool {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL,
    };
    let target: HANDLE = if raw_handle != 0 {
        raw_handle as HANDLE
    } else if is_self {
        // SAFETY: synchronous pseudo-handle on the current thread.
        unsafe { GetCurrentThread() }
    } else {
        return false;
    };
    let level = if above_normal {
        THREAD_PRIORITY_ABOVE_NORMAL
    } else {
        THREAD_PRIORITY_NORMAL
    };
    // SAFETY: `target` is either this thread's pseudo-handle or a live worker handle.
    unsafe { SetThreadPriority(target, level) != 0 }
}

#[cfg(not(windows))]
fn set_thread_priority_os(_handle: usize, _is_self: bool, _above_normal: bool) -> bool {
    true
}

#[cfg(windows)]
fn close_thread_handle(raw_handle: usize) {
    if raw_handle != 0 {
        // SAFETY: owned duplicate from `duplicate_current_thread_handle`.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(
                raw_handle as windows_sys::Win32::Foundation::HANDLE,
            );
        }
    }
}

#[cfg(not(windows))]
fn close_thread_handle(_handle: usize) {}

struct WorkerCtrl {
    handle: usize,
    epoch: u64,
    active: bool,
    boosted: bool,
}

impl WorkerCtrl {
    const fn new() -> Self {
        Self {
            handle: 0,
            epoch: 0,
            active: false,
            boosted: false,
        }
    }
}

#[repr(align(64))]
struct WorkerSlot {
    ctrl: Mutex<WorkerCtrl>,
    boosted: AtomicBool,
}

struct WorkerRegistration {
    slot: &'static WorkerSlot,
}

impl Drop for WorkerRegistration {
    fn drop(&mut self) {
        let raw_handle = {
            let mut control = held(&self.slot.ctrl);
            if control.boosted {
                let _ = set_thread_priority_os(control.handle, true, false);
                control.boosted = false;
                self.slot.boosted.store(false, Release);
            }
            control.active = false;
            mem::take(&mut control.handle)
        };
        close_thread_handle(raw_handle);
    }
}

impl WorkerSlot {
    const fn new() -> Self {
        Self {
            ctrl: Mutex::new(WorkerCtrl::new()),
            boosted: AtomicBool::new(false),
        }
    }

    fn register_current_thread(&'static self) -> WorkerRegistration {
        let raw_handle = duplicate_current_thread_handle();
        let mut control = held(&self.ctrl);
        control.handle = raw_handle;
        control.boosted = false;
        self.boosted.store(false, Release);
        WorkerRegistration { slot: self }
    }

    fn begin_recording(&self) -> u64 {
        let mut control = held(&self.ctrl);
        control.epoch = control.epoch.wrapping_add(1).max(1);
        control.active = true;
        control.epoch
    }

    fn end_recording(&self) {
        let mut control = held(&self.ctrl);
        control.active = false;
    }

    #[inline]
    fn is_boosted(&self) -> bool {
        self.boosted.load(Acquire)
    }

    fn boost_if_epoch(&self, epoch: u64, is_self: bool) {
        if self.boosted.load(Acquire) {
            return;
        }
        let mut control = held(&self.ctrl);
        if !control.active || control.epoch != epoch || control.boosted {
            return;
        }
        if !is_self && control.handle == 0 {
            return;
        }
        if set_thread_priority_os(control.handle, is_self, true) {
            control.boosted = true;
            self.boosted.store(true, Release);
        }
    }

    fn ensure_normal(&self) {
        if !self.boosted.load(Acquire) {
            return;
        }
        let mut control = held(&self.ctrl);
        if !control.boosted {
            self.boosted.store(false, Release);
            return;
        }
        if set_thread_priority_os(control.handle, true, false) {
            control.boosted = false;
            self.boosted.store(false, Release);
        }
    }
}

static WORKER_SLOTS: [WorkerSlot; MOST_THREADS] = [const { WorkerSlot::new() }; MOST_THREADS];

struct OwnerGuard<'a> {
    owner: &'a AtomicU64,
    worker: &'a WorkerSlot,
    token: u64,
}

impl Drop for OwnerGuard<'_> {
    fn drop(&mut self) {
        let _ = self.owner.compare_exchange(self.token, 0, Release, Relaxed);
        self.worker.end_recording();
    }
}

fn boost_owner(record: &Recording) {
    if priority_mode().peak_priority() == 0 {
        return;
    }
    let packed = record.owner.load(Acquire);
    if let Some((slot, ep)) = unpack_owner(packed) {
        WORKER_SLOTS[slot].boost_if_epoch(ep, false);
    }
}

fn wake_workers(wake_count: usize) {
    if wake_count > 1 {
        WORK.notify_all();
    } else if wake_count == 1 {
        WORK.notify_one();
    }
}

#[inline]
fn work_key(record: &Recording, by_size: bool) -> (u8, u64) {
    // Non-direct lists (e.g., async compute `kind == 2`) get top priority;
    // within the same class, largest pending word count first reduces tail waits.
    let class = u8::from(record.kind != 0);
    let data_words = if by_size {
        record
            .handed_words
            .load(Relaxed)
            .saturating_sub(record.translated_words.load(Relaxed))
    } else {
        0
    };
    (class, data_words)
}

fn take_required(prepared: &mut VecDeque<Arc<Recording>>, by_size: bool) -> Option<Arc<Recording>> {
    let mut best: Option<(usize, (u8, u64))> = None;
    for (index, record) in prepared.iter().enumerate() {
        if !record.required.load(Acquire) {
            continue;
        }
        let lookup_key = work_key(record, by_size);
        if best.is_none_or(|(_, b)| lookup_key > b) {
            best = Some((index, lookup_key));
            if !by_size && lookup_key.0 != 0 {
                break;
            }
        }
    }
    best.and_then(|(i, _)| prepared.remove(i))
}

fn take_ready(
    prepared: &mut VecDeque<Arc<Recording>>,
    submitting: bool,
    by_size: bool,
) -> Option<Arc<Recording>> {
    if submitting && let Some(request) = take_required(prepared, by_size) {
        return Some(request);
    }
    if let Some(request) = take_required(prepared, by_size) {
        return Some(request);
    }
    prepared.pop_front()
}

fn handoff(
    prepared: &mut VecDeque<Arc<Recording>>,
    current: &Arc<Recording>,
    by_size: bool,
) -> Option<Arc<Recording>> {
    if current.required.load(Acquire) || current.waiters.load(Acquire) != 0 {
        return None;
    }
    let following = take_required(prepared, by_size)?;
    prepared.push_back(current.clone());
    Some(following)
}

// ---------------------------------------------------------------------------
// Recording state & back-list pool.

/// Back-list shells no recording uses (`<= BACKS_MOST`).
static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

struct Inner {
    /// Translated host-backed `List` pointer (`0` until first chunk runs).
    back: usize,
    chunks: VecDeque<Vec<u64>>,
    refs: Vec<usize>,
    scheduled: bool,
    closed: bool,
    progress_waiters: u32,
    trace: Option<Arc<trace::RecordingTrace>>,
}

impl Inner {
    fn new() -> Self {
        Self {
            back: 0,
            chunks: VecDeque::new(),
            refs: Vec::new(),
            scheduled: false,
            closed: false,
            progress_waiters: 0,
            trace: (trace_us() != 0).then(|| Arc::new(trace::RecordingTrace::default())),
        }
    }

    #[inline]
    fn has_pending(&self) -> bool {
        !self.chunks.is_empty()
    }

    #[inline]
    fn next_chunk(&mut self) -> Option<Vec<u64>> {
        self.chunks.pop_front()
    }

    #[inline]
    fn advance(&mut self, counter: &AtomicU64) {
        counter.fetch_add(1, Release);
    }

    #[inline]
    fn advance_by(&mut self, counter: &AtomicU64, number: u64) {
        counter.fetch_add(number, Release);
    }

    #[inline]
    fn needs_wake(&self, closed: bool, waiters: &std::sync::atomic::AtomicU32) -> bool {
        if closed {
            waiters.load(Acquire) != 0
        } else {
            self.progress_waiters != 0
        }
    }

    fn trace_mut(&mut self) -> Option<&mut trace::RecordingTrace> {
        self.trace.as_mut().map(Arc::make_mut)
    }
}

use crate::rrraw::guides::surfaces::{self, FrameKey};

type RrEvaluate = Box<dyn FnOnce(This) + Send>;

pub(crate) struct Recording {
    kind: u32,
    surfaces: Option<FrameKey>,
    captures: Option<Arc<Mutex<surfaces::Held>>>,
    surface_producer: AtomicBool,
    rr_prefix: OnceLock<(FrameKey, Arc<surfaces::PrefixLayouts>)>,
    inner: Mutex<Inner>,
    done: AtomicBool,
    required: AtomicBool,
    waiters: std::sync::atomic::AtomicU32,
    back_ptr: AtomicUsize,
    moved: Condvar,
    abandoned: AtomicBool,
    handed: AtomicU64,
    translated: AtomicU64,
    handed_words: AtomicU64,
    translated_words: AtomicU64,
    owner: AtomicU64,
}

impl Recording {
    fn new(category: u32) -> Self {
        Self::with_surface_key(category, surfaces::render_key())
    }

    fn with_surface_key(category: u32, surfaces: Option<FrameKey>) -> Self {
        Self {
            kind: category,
            surfaces,
            captures: surfaces.map(|_| Arc::new(Mutex::new(surfaces::Held::default()))),
            surface_producer: AtomicBool::new(false),
            rr_prefix: OnceLock::new(),
            inner: Mutex::new(Inner::new()),
            done: AtomicBool::new(false),
            required: AtomicBool::new(false),
            waiters: std::sync::atomic::AtomicU32::new(0),
            back_ptr: AtomicUsize::new(0),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            handed: AtomicU64::new(0),
            translated: AtomicU64::new(0),
            handed_words: AtomicU64::new(0),
            translated_words: AtomicU64::new(0),
            owner: AtomicU64::new(0),
        }
    }

    #[inline]
    fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    #[inline]
    fn back(&self) -> This {
        self.back_ptr.load(Acquire) as This
    }

    fn mark_empty_done(&self) {
        let mut nested = held(&self.inner);
        nested.closed = true;
        self.done.store(true, Release);
        let wake = self.waiters.load(Acquire) != 0;
        drop(nested);
        if wake {
            self.moved.notify_all();
        }
    }

    fn wait_for_change(
        &self,
        mut nested: MutexGuard<'_, Inner>,
        entire: bool,
        timeout: Duration,
    ) -> bool {
        self.waiters.fetch_add(1, AcqRel);
        if !entire {
            nested.progress_waiters += 1;
        }
        let (mut nested, result) = self
            .moved
            .wait_timeout(nested, timeout)
            .unwrap_or_else(|error| error.into_inner());
        if !entire {
            nested.progress_waiters -= 1;
        }
        self.waiters.fetch_sub(1, Release);
        drop(nested);
        !result.timed_out()
    }

    /// Waits until all chunks handed over so far (or until `CLOSE` if `whole`)
    /// have been translated onto `self.back()`, AND no translator thread still
    /// holds `inner.scheduled` ownership of `back`.
    fn wait(self: &Arc<Self>, entire: bool) {
        let target = self.handed.load(Acquire);
        loop {
            if entire && self.done() {
                return;
            }
            // Never steal inline while this thread holds global-table write locks
            // (`rewriting()`), which would self-deadlock on `reading(i)`.
            if !rewriting() {
                let claimed = {
                    let mut prepared = held(&READY);
                    prepared
                        .queue
                        .iter()
                        .position(|this_queue| Arc::ptr_eq(this_queue, self))
                        .and_then(|pos| prepared.queue.remove(pos))
                };
                if let Some(record) = claimed {
                    record.run_guarded();
                    continue;
                }
            }
            boost_owner(self);
            let nested = held(&self.inner);
            let satisfied = if entire {
                self.done()
            } else {
                !nested.scheduled && (self.done() || self.translated.load(Acquire) >= target)
            };
            if satisfied {
                return;
            }
            let _ = self.wait_for_change(nested, entire, Duration::from_millis(5));
        }
    }

    fn run_guarded(self: &Arc<Self>) {
        let _ = self.run_slice(None);
    }

    #[cfg(test)]
    fn run(self: &Arc<Self>, worker_thread: bool) -> Option<Arc<Self>> {
        self.run_inner(worker_thread.then_some(0))
    }

    fn run_slice(self: &Arc<Self>, worker_slot: Option<usize>) -> Option<Arc<Self>> {
        panic::catch_unwind(AssertUnwindSafe(|| self.run_inner(worker_slot)))
            .unwrap_or_else(|_| host::fail(format_args!("a deferred list translator panicked")))
    }

    fn run_inner(self: &Arc<Self>, worker_slot: Option<usize>) -> Option<Arc<Self>> {
        let worker_thread = worker_slot.is_some();
        let chosen_mode = priority_mode();
        let demand_priority = worker_thread && chosen_mode == PriorityMode::Demand;
        let active_epoch = worker_slot.map(|this_worker_slot| {
            (
                this_worker_slot,
                WORKER_SLOTS[this_worker_slot].begin_recording(),
            )
        });
        let _owner_guard = active_epoch.map(|(s, ep)| {
            let token = pack_owner(s, ep);
            self.owner.store(token, Release);
            OwnerGuard {
                owner: &self.owner,
                worker: &WORKER_SLOTS[s],
                token,
            }
        });
        if demand_priority
            && let Some((s, ep)) = active_epoch
            && self.required.load(Acquire)
            && SUBMITTING.load(Acquire) != 0
        {
            WORKER_SLOTS[s].boost_if_epoch(ep, true);
        }

        let by_size = largest_first();
        let mut completed = 0usize;
        let mut previous: Option<(Vec<u64>, bool)> = None;
        let mut tracing = false;
        let mut timing = None;
        let mut back: This = ptr::null();

        loop {
            let mut recycle_now: Option<Vec<u64>> = None;
            let mut wake_waiters = false;
            let mut release_now: Vec<usize> = Vec::new();
            let mut handed_next: Option<Arc<Recording>> = None;
            let mut next_chunk: Option<Vec<u64>> = None;
            let mut need_back = false;

            {
                let mut nested = held(&self.inner);
                if let Some((done_chunk, closed)) = previous.take() {
                    if let Some(t) = nested.trace_mut()
                        && let Some(sample) = timing.take()
                    {
                        t.chunk(sample);
                    }
                    let done_words = done_chunk.len() as u64;
                    recycle_now = Some(done_chunk);
                    wake_waiters = nested.needs_wake(closed, &self.waiters);
                    if closed {
                        nested.closed = true;
                        next_chunk = nested.next_chunk();
                        if next_chunk.is_none() {
                            clear_back_owner(back);
                            nested.scheduled = false;
                            release_now = mem::take(&mut nested.refs);
                        }
                        nested.advance_by(&self.translated_words, done_words);
                        nested.advance(&self.translated);
                        self.done.store(true, Release);
                    } else {
                        completed += 1;
                        let preempt = worker_thread
                            && completed >= WORKER_QUANTUM
                            && nested.has_pending()
                            && SUBMITTING.load(Acquire) != 0
                            && !self.required.load(Acquire)
                            && self.waiters.load(Acquire) == 0;
                        if preempt && let Ok(mut prepared) = READY.try_lock() {
                            if let Some(following) = handoff(&mut prepared.queue, self, by_size) {
                                clear_back_owner(back);
                                if let Some(t) = nested.trace_mut() {
                                    t.handoffs += 1;
                                    t.queued = Some(Instant::now());
                                }
                                handed_next = Some(following);
                            }
                        }
                        if handed_next.is_none() {
                            next_chunk = nested.next_chunk();
                            if next_chunk.is_none() {
                                clear_back_owner(back);
                                nested.scheduled = false;
                            }
                        }
                        // Advance counters strictly AFTER clearing back owner and
                        // updating `inner.scheduled` so `wait(false)` never races.
                        nested.advance_by(&self.translated_words, done_words);
                        nested.advance(&self.translated);
                    }
                } else {
                    if let Some(t) = nested.trace_mut() {
                        t.resume(Instant::now());
                    }
                    tracing = nested.trace.is_some();
                    next_chunk = nested.next_chunk();
                    if next_chunk.is_none() {
                        nested.scheduled = false;
                    }
                }

                if next_chunk.is_some() {
                    if nested.back == 0 {
                        need_back = true;
                    } else {
                        back = nested.back as This;
                    }
                }
            }

            // Publish wakeups and recycle chunks / COM refs strictly off-lock!
            if wake_waiters {
                self.moved.notify_all();
            }
            if let Some(done_chunk) = recycle_now {
                recycle_word_buf(done_chunk);
            }
            if !release_now.is_empty() {
                release_refs(release_now);
            }
            if let Some(following) = handed_next {
                return Some(following);
            }
            let Some(chunk) = next_chunk else {
                return None;
            };

            if need_back {
                let b = back_list(self.kind) as usize;
                self.back_ptr.store(b, Release);
                held(&self.inner).back = b;
                back = b as This;
            } else if completed == 0 {
                // Clear any prior recorder thread tag (e.g. after `for_external`
                // on the title thread) before taking ownership on this slice.
                clear_back_owner(back);
            }

            if chosen_mode.peak_priority() > 0
                && let Some((s, ep)) = active_epoch
            {
                let slot = &WORKER_SLOTS[s];
                let required = self.required.load(Acquire);
                let waiting = self.waiters.load(Acquire) != 0;
                if slot.is_boosted() {
                    if demand_priority && !required && !waiting {
                        slot.ensure_normal();
                    }
                } else if chosen_mode == PriorityMode::AboveNormal
                    || waiting
                    || (required && SUBMITTING.load(Acquire) != 0)
                {
                    slot.boost_if_epoch(ep, true);
                }
            }

            let begin = tracing.then(trace::Start::now);
            let run = || {
                surfaces::translating(self.surfaces, self.captures.clone(), || {
                    translate(back, &chunk, &self.abandoned)
                })
            };
            let (calls, closed) = if let Some((lookup_key, layouts)) = self.rr_prefix.get() {
                surfaces::submitted(*lookup_key, layouts.clone(), run)
            } else {
                run()
            };
            if let Some(begin) = begin {
                timing = Some(begin.finish(calls, closed, worker_thread));
            }
            previous = Some((chunk, closed));
        }
    }
}

fn drop_chunk_payloads(data_words: &[u64]) {
    for (operation, arguments) in commands(data_words) {
        // SAFETY: an untranslated command owns the payload that its front allocated.
        unsafe {
            match operation {
                UPLOAD => drop(Box::from_raw(arguments[0] as *mut Upload)),
                RR_EVALUATE => drop(Box::from_raw(arguments[0] as *mut RrEvaluate)),
                _ => {}
            }
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.retire_back(&BACKS);
        let nested = self
            .inner
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        for chunk in &nested.chunks {
            drop_chunk_payloads(chunk);
        }
        give_back(nested.chunks.drain(..));
        release_refs(nested.refs.drain(..));
    }
}

impl Recording {
    fn retire_back(&mut self, pool: &Mutex<Vec<usize>>) {
        let nested = self
            .inner
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        if nested.back != 0 {
            if *self.abandoned.get_mut() {
                dlssfg::discard_recording(nested.back as This);
            }
            if !nested.closed {
                super::close(nested.back as This);
            }
            release_back(nested.back as This);
            let keep = {
                let mut backs = held(pool);
                (backs.len() < BACKS_MOST)
                    .then(|| backs.push(nested.back))
                    .is_some()
            };
            if !keep {
                // SAFETY: `back_list` created it via `Box::into_raw`; we are the sole owner.
                unsafe { drop(Box::from_raw(nested.back as *mut List)) };
            }
            nested.back = 0;
        }
    }
}

fn back_list(category: u32) -> This {
    let retained = held(&BACKS).pop();
    if let Some(back) = retained {
        // SAFETY: sole owner of an idle back `List` shell.
        unsafe { (*(back as *mut List)).kind = category };
        return back as This;
    }
    Box::into_raw(super::back_list_boxed(category))
        .cast_const()
        .cast()
}

// ---------------------------------------------------------------------------
// Thread sizing (default-capped at min(4, max(2, logical / 4))) and workers.

/// Computes the translator thread count.
///
/// Default cap: `min(4, max(2, logical / 4))` (`4` threads on 9800X3D 16T
/// instead of 8, keeping total active logical threads at ~11-12/16T so game
/// render workers are never starved). Overridable via `VELO_DEFER_THREADS`
/// (or legacy alias `VELO_THIN_THREADS`) for zero-compile A/B sweeps.
fn threads_for(logical: usize, explicit: Option<usize>) -> usize {
    if let Some(this_explicit) = explicit.filter(|&this_explicit| this_explicit != 0) {
        this_explicit.min(MOST_THREADS)
    } else {
        (logical / 4).clamp(2, 4)
    }
}

fn threads() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| {
        let explicit = env::var("VELO_DEFER_THREADS")
            .ok()
            .or_else(|| env::var("VELO_THIN_THREADS").ok())
            .and_then(|value| value.trim().parse::<usize>().ok());
        threads_for(host::effective_frame_threads(), explicit)
    })
}

fn start() {
    let n = threads();
    let prio_mode = priority_mode();
    let fast_cores = fast_cores_enabled();
    let by_size = largest_first();
    for index in 0..n {
        let worker_thread = move || {
            let slot = index.min(MOST_THREADS - 1);
            SHARD.set(slot);
            if fast_cores {
                host::frame_thread();
            }
            if prio_mode.disable_throttling() {
                host::disable_thread_power_throttling();
            }
            let _registration = (prio_mode.peak_priority() > 0)
                .then(|| WORKER_SLOTS[slot].register_current_thread());
            loop {
                let mut recording = {
                    let mut prepared = held(&READY);
                    let mut tried_restore = false;
                    loop {
                        let submitting = SUBMITTING.load(Acquire) != 0;
                        if let Some(this_ready) =
                            take_ready(&mut prepared.queue, submitting, by_size)
                        {
                            break this_ready;
                        }
                        if !tried_restore
                            && prio_mode.peak_priority() > 0
                            && WORKER_SLOTS[slot].is_boosted()
                        {
                            drop(prepared);
                            WORKER_SLOTS[slot].ensure_normal();
                            tried_restore = true;
                            prepared = held(&READY);
                            continue;
                        }
                        prepared.idle += 1;
                        prepared = WORK
                            .wait(prepared)
                            .unwrap_or_else(|this_error| this_error.into_inner());
                        prepared.idle -= 1;
                    }
                };
                loop {
                    if prio_mode == PriorityMode::Demand
                        && WORKER_SLOTS[slot].is_boosted()
                        && (!recording.required.load(Acquire) || SUBMITTING.load(Acquire) == 0)
                    {
                        WORKER_SLOTS[slot].ensure_normal();
                    }
                    match recording.run_slice(Some(slot)) {
                        Some(following) => recording = following,
                        None => break,
                    }
                }
            }
        };
        let thread = pipeline::worker_builder().name(format!("velo-list-{index}"));
        if let Err(e) = thread.spawn(worker_thread) {
            tracing::warn!(error = %e, "deferred lists: failed to spawn translator thread");
        }
    }
    tracing::info!(
        threads = n,
        chunk_pool_cap = CHUNK_POOL_CAP,
        early_priority = early_priority(),
        largest_first = by_size,
        priority = prio_mode.label(),
        disable_throttling = prio_mode.disable_throttling(),
        cores = if fast_cores { "fast" } else { "all" },
        "deferred lists enabled (VELO_DEFER_LISTS, thread-capped lock-free chunk pool)"
    );
}

// ---------------------------------------------------------------------------
// Front accessors & submission drain.

#[inline]
fn front<'a>(current: This) -> &'a mut Front {
    // SAFETY: only open-list recording methods call this; title holds exclusive
    // recording access until close. Submission/external paths use `locked_front`.
    unsafe { (*current.cast_mut().cast::<List>()).thin.get_mut() }
        .unwrap_or_else(|error| error.into_inner())
}

#[inline]
fn locked_front<'a>(current: This) -> MutexGuard<'a, Front> {
    // SAFETY: live front list.
    held(unsafe { &(*current.cast::<List>()).thin })
}

// Monotonic: auto mode can stop deferring while old front lists still exist.
static THIN_ACTIVE: AtomicBool = AtomicBool::new(false);

pub(super) fn activate_fronts() {
    THIN_ACTIVE.store(true, Release);
}

/// Whether `this` is a title list whose calls are deferred through `thin`.
#[inline(always)]
pub(crate) fn is_front(current: This) -> bool {
    is_front_when_active(current, THIN_ACTIVE.load(Acquire))
}

#[inline(always)]
fn is_front_when_active(current: This, active: bool) -> bool {
    if !active || current.is_null() {
        return false;
    }
    // SAFETY: every COM object begins with its vtable pointer.
    let table = unsafe { current.cast::<*const ()>().read() };
    table == THIN_FUNCTIONS.0.as_ptr().cast() || table == NEWER_THIN_FUNCTIONS.0.as_ptr().cast()
}

/// Store the foreign call and all later commands in a tail that cannot be
/// translated until the submitter has closed the preceding producer lists.
pub(crate) fn defer_rr_evaluate(
    current: This,
    resources: &[This],
    run: impl FnOnce(This) + Send + 'static,
) -> bool {
    if !is_front(current) {
        return false;
    }
    defer_rr_on_front(&mut locked_front(current), resources, Box::new(run))
}

fn defer_rr_on_front(front: &mut Front, resources: &[This], run: RrEvaluate) -> bool {
    if front.closed || front.recording.is_none() {
        return false;
    }
    front.hand_over();
    front.deferred_rr = true;
    for &resource in resources {
        front.retain(resource);
    }
    front.put([RR_EVALUATE, Box::into_raw(Box::new(run)) as u64]);
    true
}

fn release_rr_tail(front: &mut Front) {
    front.deferred_rr = false;
    front.hand_over();
    front.clear_refs();
}

fn publish_surfaces(recording: &Recording, sequence: u64) {
    if recording.surface_producer.load(Acquire)
        && let (Some(lookup_key), Some(captures)) =
            (recording.surfaces, recording.captures.as_ref())
    {
        surfaces::publish(lookup_key.submitted(sequence), captures);
    }
}

fn finish_rr_prefix(slots: &[Option<Arc<Recording>>], sequence: u64) {
    for producer in slots.iter().flatten() {
        producer.wait(true);
        publish_surfaces(producer, sequence);
    }
}

fn overlay_rr_prefix_layouts(back: This, layouts: &mut surfaces::PrefixLayouts) {
    for host in host_lists_of(back) {
        host.raw_surface_prefix_layouts(layouts);
    }
}

/// Flushes pending chunks of a thin front and returns its host-backed `List`
/// (or returns `this` unchanged when `this` is not a thin front).
pub(crate) fn for_external(current: This) -> This {
    if !is_front(current) {
        return current;
    }
    let recording = {
        let mut front = locked_front(current);
        front.hand_over();
        front.recording.clone()
    };
    let Some(recording) = recording else {
        return ptr::null();
    };
    recording.wait(false);
    recording.back()
}

/// Returns the host-backed list pointer that `submitted()` will yield for `this`
/// without waiting (`null` if `this` is a thin front whose back has not been
/// created yet), or `this` if not a thin front.
pub(crate) fn submitted_as(current: This) -> This {
    if !is_front(current) {
        return current;
    }
    match &locked_front(current).recording {
        Some(recording) => recording.back(),
        None => ptr::null(),
    }
}

/// Returns the submission key (`back` pointer) for `this`, materializing the
/// back list via `for_external` if no chunk has translated yet.
pub(crate) fn for_external_key(current: This) -> This {
    if !is_front(current) {
        return current;
    }
    let existing = submitted_as(current);
    if !existing.is_null() {
        return existing;
    }
    for_external(current)
}

fn promote_pending(
    waiting: &mut [Arc<Recording>],
    queue: &Mutex<ReadyQueue>,
    by_size: bool,
) -> (Option<Arc<Recording>>, usize) {
    if waiting.len() > 1 && (by_size || waiting.iter().any(|this_pending| this_pending.kind != 0)) {
        waiting.sort_by_cached_key(|r| Reverse(work_key(r, by_size)));
    }
    if waiting.len() >= 16 {
        let mut ranks = FastMap::default();
        ranks.reserve(waiting.len());
        for (rank, record) in waiting.iter().enumerate() {
            ranks.entry(Arc::as_ptr(record) as usize).or_insert(rank);
        }
        let mut slots = vec![None; waiting.len()];
        let mut prepared = held(queue);
        for _ in 0..prepared.queue.len() {
            let record = prepared.queue.pop_front().unwrap();
            if let Some(&rank) = ranks.get(&(Arc::as_ptr(&record) as usize))
                && !record.done()
                && slots[rank].is_none()
            {
                slots[rank] = Some(record);
            } else {
                prepared.queue.push_back(record);
            }
        }
        let mut ordered = slots.iter_mut().filter_map(Option::take);
        let first = ordered.next();
        let mut remaining = 0;
        for record in ordered.rev() {
            prepared.queue.push_front(record);
            remaining += 1;
        }
        return (first, remaining.min(prepared.idle));
    }
    let mut promoted: [Option<Arc<Recording>>; 16] = [const { None }; 16];
    let mut total = 0usize;
    let mut prepared = held(queue);
    if prepared.queue.is_empty() {
        return (None, 0);
    }
    for record in waiting {
        if !record.done()
            && let Some(pos) = prepared
                .queue
                .iter()
                .position(|this_queue| Arc::ptr_eq(this_queue, record))
            && let Some(r) = prepared.queue.remove(pos)
        {
            promoted[total] = Some(r);
            total += 1;
        }
    }
    if total == 0 {
        return (None, 0);
    }
    let first = promoted[0].take();
    let remaining = total - 1;
    for slot in promoted[1..total].iter_mut().rev() {
        if let Some(this_slot) = slot.take() {
            prepared.queue.push_front(this_slot);
        }
    }
    let wake = remaining.min(prepared.idle);
    (first, wake)
}

/// Closes any open thin fronts in `lists`, drains all pending translations
/// (with largest-first promotion, demand boost, and submitter work-stealing),
/// and returns the host-backed lists in submission order.
pub(crate) fn submitted(lists: &[This], graphics: bool) -> Vec<This> {
    let sequence = queue::presented() + 1;
    let thin_t0 = Instant::now();
    let threshold = trace_us();
    let prioritize = early_priority();
    let by_size = largest_first();
    let demand_boost = priority_mode() == PriorityMode::Demand;
    let mut priority = None;
    let mut inline_us = 0u64;
    let mut sleep_us = 0u64;
    let mut inline_lists = 0usize;
    let mut waits = 0usize;
    let mut output = Vec::with_capacity(lists.len());
    let mut slots: Vec<Option<Arc<Recording>>> = Vec::with_capacity(lists.len());
    let mut waiting: Vec<Arc<Recording>> = Vec::new();
    let mut rr_tails = Vec::new();

    if prioritize && lists.len() > 1 {
        for &this_list in lists {
            if is_front(this_list)
                && let Some(this_recording) = &locked_front(this_list).recording
                && !this_recording.done()
            {
                priority.get_or_insert_with(Submission::begin);
                this_recording.required.store(true, Release);
            }
        }
    }

    for &this_list in lists {
        if !is_front(this_list) {
            output.push(this_list);
            slots.push(None);
            continue;
        }
        let mut front = locked_front(this_list);
        if prioritize
            && let Some(this_recording) = &front.recording
            && !this_recording.done()
        {
            priority.get_or_insert_with(Submission::begin);
            this_recording.required.store(true, Release);
        }
        front.close();
        front.submitted = true;
        if front.deferred_rr {
            rr_tails.push((slots.len(), this_list));
        }
        if let Some(recording) = front.recording.clone() {
            if !recording.done() {
                waiting.push(recording.clone());
            }
            output.push(ptr::null());
            slots.push(Some(recording));
        }
    }

    let mut published = 0;
    for (index, title_list) in rr_tails {
        if graphics {
            finish_rr_prefix(&slots[published..index], sequence);
            if let Some(recording) = &slots[index]
                && let Some(lookup_key) = recording.surfaces
            {
                let lookup_key = lookup_key.submitted(sequence);
                let mut layouts = surfaces::prefix_views(lookup_key);
                if !layouts.is_empty() {
                    for (slot, &list) in slots[..index].iter().zip(&output) {
                        let back = slot.as_ref().map_or(list, |recording| recording.back());
                        overlay_rr_prefix_layouts(back, &mut layouts);
                    }
                }
                let _ = recording.rr_prefix.set((lookup_key, Arc::new(layouts)));
            }
        }
        release_rr_tail(&mut locked_front(title_list));
        if graphics {
            finish_rr_prefix(&slots[index..=index], sequence);
        }
        published = index + 1;
    }

    let closed_us = if threshold != 0 {
        thin_t0.elapsed().as_micros() as u64
    } else {
        0
    };
    let incomplete = waiting.len();

    if !waiting.is_empty() {
        if demand_boost {
            for record in &waiting {
                boost_owner(record);
            }
        }
        let mut run_inline = |record: Arc<Recording>| {
            let start = (threshold != 0).then(Instant::now);
            record.run_guarded();
            if let Some(start) = start {
                inline_us += start.elapsed().as_micros() as u64;
                inline_lists += 1;
            }
        };
        let can_inline = !rewriting();
        let (first, wake) = promote_pending(&mut waiting, &READY, by_size);
        if let Some(record) = first {
            if can_inline {
                wake_workers(wake);
                run_inline(record);
            } else {
                let wake_all = {
                    let mut prepared = held(&READY);
                    prepared.queue.push_front(record);
                    (wake + 1).min(prepared.idle)
                };
                wake_workers(wake_all);
            }
        } else {
            wake_workers(wake);
        }
        let mut check_ready = can_inline;
        loop {
            waiting.retain(|this_pending| !this_pending.done());
            if waiting.is_empty() {
                break;
            }
            if check_ready && can_inline {
                let claimed = {
                    let mut prepared = held(&READY);
                    let mut located = None;
                    for record in &waiting {
                        if let Some(pos) = prepared
                            .queue
                            .iter()
                            .position(|this_queue| Arc::ptr_eq(this_queue, record))
                        {
                            located = prepared.queue.remove(pos);
                            break;
                        }
                    }
                    located
                };
                if let Some(record) = claimed {
                    run_inline(record);
                    continue;
                }
                check_ready = false;
            }
            if demand_boost {
                for record in &waiting {
                    boost_owner(record);
                }
            }
            let target = &waiting[0];
            let nested = held(&target.inner);
            if !target.done() {
                let start = (threshold != 0).then(Instant::now);
                let notified = target.wait_for_change(nested, true, Duration::from_millis(5));
                if !notified {
                    check_ready = true;
                }
                if let Some(start) = start {
                    sleep_us += start.elapsed().as_micros() as u64;
                    waits += 1;
                }
            }
        }
    }
    // Surface lists in batches without an evaluate can feed a later submission.
    if graphics {
        for producer in slots[published..].iter().flatten() {
            publish_surfaces(producer, sequence);
        }
    }
    drop(priority);

    let last_done = if threshold != 0 && thin_t0.elapsed().as_micros() >= u128::from(threshold) {
        trace::last_done(&slots, thin_t0)
    } else {
        None
    };

    let mut stored = 0;
    for (this_index, slot) in slots.into_iter().enumerate() {
        let list = match slot {
            None => output[this_index],
            Some(recording) => {
                let back = recording.back();
                if back.is_null() {
                    continue;
                }
                back
            }
        };
        output[stored] = list;
        stored += 1;
    }
    output.truncate(stored);

    let total_us = thin_t0.elapsed().as_micros() as u64;
    if threshold != 0 && total_us >= threshold {
        tracing::info!(
            total_us,
            closed_us,
            inline_us,
            sleep_us,
            inline_lists,
            waits,
            incomplete,
            lists = lists.len(),
            other_us = total_us.saturating_sub(closed_us + inline_us + sleep_us),
            "deferred lists: submission wait on calling thread"
        );
        if let Some(this_last_done) = last_done {
            this_last_done.report(thin_t0);
        }
    }
    output
}

// ---------------------------------------------------------------------------
// Per-table sharded reader/writer locks for global persistent-table rewrites.

const TABLES: usize = 128;

#[repr(align(64))]
struct Shard(RwLock<()>);
const SHARDS: usize = MOST_THREADS + 1;
static LOCKS: [[Shard; SHARDS]; TABLES] =
    [const { [const { Shard(RwLock::new(())) }; SHARDS] }; TABLES];

fn lanes() -> usize {
    static LANES: OnceLock<usize> = OnceLock::new();
    *LANES.get_or_init(|| threads().min(MOST_THREADS) + 1)
}

thread_local! {
    static SHARD: std::cell::Cell<usize> = const { std::cell::Cell::new(MOST_THREADS) };
    /// Nesting depth of active `Rewriting` guards on this thread (`> 0` = rewriting).
    static REWRITING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    #[cfg(windows)]
    static REWRITE_PREV_PRIO: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
    static LOCKED: std::cell::Cell<u128> = const { std::cell::Cell::new(0) };
    static HELD: std::cell::RefCell<Vec<std::sync::RwLockWriteGuard<'static, ()>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) struct Rewriting(PhantomData<*const ()>);

impl Rewriting {
    fn begin() -> Self {
        REWRITING.set(REWRITING.get().saturating_add(1));
        Rewriting(PhantomData)
    }
}

impl Drop for Rewriting {
    fn drop(&mut self) {
        let following = REWRITING.get().saturating_sub(1);
        REWRITING.set(following);
        if following == 0 {
            LOCKED.set(0);
            HELD.with_borrow_mut(Vec::clear);
            #[cfg(windows)]
            if let Some(previous) = REWRITE_PREV_PRIO.take() {
                set_rewrite_priority(previous);
            }
        }
    }
}

#[cfg(windows)]
fn set_rewrite_priority(level: i32) -> bool {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    // SAFETY: non-Send guard runs on this same thread.
    unsafe { SetThreadPriority(GetCurrentThread(), level) != 0 }
}

#[cfg(windows)]
fn elevate_writer() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    // SAFETY: synchronous query on this thread.
    let earlier = unsafe { GetThreadPriority(GetCurrentThread()) };
    if earlier < THREAD_PRIORITY_ABOVE_NORMAL && set_rewrite_priority(THREAD_PRIORITY_ABOVE_NORMAL)
    {
        REWRITE_PREV_PRIO.set(Some(earlier));
    }
}

pub(crate) fn drain() -> Option<Rewriting> {
    on().then(Rewriting::begin)
}

#[inline]
pub(crate) fn rewriting() -> bool {
    REWRITING.get() != 0
}

pub(crate) fn table_writing(i: u32) {
    if i as usize >= TABLES {
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::info!(
                table = i,
                locks = TABLES,
                "deferred lists: table past lock count shares lock"
            )
        });
    }
    let table = i as usize % TABLES;
    if REWRITING.get() == 0 || LOCKED.get() >> table & 1 != 0 {
        return;
    }
    #[cfg(windows)]
    if LOCKED.get() == 0 && priority_mode().peak_priority() > 0 {
        elevate_writer();
    }
    HELD.with_borrow_mut(|retained| {
        let shards = &LOCKS[table][..lanes()];
        retained.reserve(shards.len());
        retained.extend(
            shards
                .iter()
                .map(|shard| shard.0.write().unwrap_or_else(|error| error.into_inner())),
        );
    });
    LOCKED.set(LOCKED.get() | 1 << table);
}

#[inline]
pub(crate) fn reading(number: u32) -> Option<RwLockReadGuard<'static, ()>> {
    if !on() {
        return None;
    }
    let lane = SHARD.get().min(lanes() - 1);
    Some(
        LOCKS[number as usize % TABLES][lane]
            .0
            .read()
            .unwrap_or_else(|error| error.into_inner()),
    )
}

// ---------------------------------------------------------------------------
// Command stream encoding and replay.

trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
    #[inline]
    fn retain(self, _front: &mut Front) {}
}

macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64);

impl Word for This {
    #[inline]
    fn word(self) -> u64 {
        self as u64
    }
    #[inline]
    fn unword(w: u64) -> Self {
        w as This
    }
    #[inline]
    fn retain(self, front: &mut Front) {
        front.retain(self);
    }
}

impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            let f = front(this);
            $(Word::retain($a, f);)*
            f.put([Plain::$op as u64, $(Word::word($a)),*]);
        })*
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    let _ = $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    QUAD_MASK quad_mask = state::quad_mask, (mask: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    BEGIN_QUERY begin_query = super::begin_query, (heap: This, kind: u32, index: u32);
    END_QUERY end_query = super::end_query, (heap: This, kind: u32, index: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u32, mask: u32, flags: u32);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64, flags: u32);
    SYNC_CACHE sync_cache = super::sync_cache, (flags: u32, control: u32, address: u64, size: u64);
    SYNC_WAIT sync_wait = super::sync_wait, (flags: u32, control: u32, address: u64, size: u64);
}

const fn after(number: u64) -> u64 {
    Plain::END as u64 + number
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);
const TABLE: u64 = after(17);
const ROOT_VIEW: u64 = after(18);
const RR_EVALUATE: u64 = after(19);

const fn is_pure_state_op(op: u64) -> bool {
    matches!(
        op,
        RESET
            | CLOSE
            | VIEWPORTS
            | SCISSORS
            | BLEND_FACTOR
            | HEAPS
            | COMPUTE_CONSTANTS
            | GRAPHICS_CONSTANTS
            | INDEX_BUFFER
            | VERTEX_BUFFERS
            | ROOT_VIEW
    ) || op == Plain::COMPUTE_CONSTANT as u64
        || op == Plain::GRAPHICS_CONSTANT as u64
        || (!cfg!(feature = "diagnostics")
            && (op == Plain::STENCIL_REF as u64
                || op == Plain::DEPTH_BOUNDS as u64
                || op == Plain::QUAD_MASK as u64
                || op == Plain::COMPUTE_VIEW as u64
                || op == Plain::GRAPHICS_VIEW as u64))
}

fn bytes_of<'a, T>(items: *const T, total: usize) -> &'a [u8] {
    if items.is_null() || total == 0 {
        return &[];
    }
    // SAFETY: title passes `count` items.
    unsafe { slice::from_raw_parts(items.cast(), total * size_of::<T>()) }
}

fn at<T>(w: &[u64], origin: usize, total: usize) -> *const T {
    if total == 0 || origin >= w.len() {
        ptr::null()
    } else {
        w[origin..].as_ptr().cast()
    }
}

fn at_or<T>(w: &[u64], origin: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(origin.min(w.len())).cast() }
}

const RECORD: usize = size_of::<RtvRecord>().div_ceil(8);

fn record(raw_handle: u64) -> [u64; RECORD] {
    let mut data_words = [0u64; RECORD];
    if raw_handle != 0 {
        // SAFETY: title view slot is 128 bytes (>= `size_of::<RtvRecord>()`).
        unsafe {
            ptr::copy_nonoverlapping(
                raw_handle as *const u8,
                data_words.as_mut_ptr().cast(),
                size_of::<RtvRecord>(),
            );
        }
    }
    data_words
}

extern "system" fn list_close(current: This) -> HRESULT {
    locked_front(current).close();
    S_OK
}

extern "system" fn list_reset(current: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    dlssfg::discard_recording(current);
    // SAFETY: `this` is one of our lists.
    let category = unsafe { (*current.cast::<List>()).kind };
    locked_front(current).begin(category, pipeline);
    S_OK
}

extern "system" fn list_reset_x(
    current: This,
    allocator: This,
    pipeline: This,
    _flags: u32,
) -> HRESULT {
    list_reset(current, allocator, pipeline)
}

struct Upload {
    block: Vec<u8>,
    place: u64,
    size: u64,
    #[cfg(test)]
    _drop_guard: Option<Arc<()>>,
}

extern "system" fn allocate_upload(current: This, size: u32, alignment: u32) -> *mut u8 {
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
    let mut locked_front_result = locked_front(current);
    let mut block = vec![0u8; length];
    let begin = block.as_mut_ptr();
    // SAFETY: `align_offset(align) <= align`, so `size` bytes fit after `place`.
    let place = unsafe { begin.add(begin.align_offset(align)) };
    if locked_front_result.closed || locked_front_result.recording.is_none() {
        locked_front_result.unrecorded.push(block);
        return place;
    }
    let upload = Box::new(Upload {
        block,
        place: place as u64,
        size,
        #[cfg(test)]
        _drop_guard: None,
    });
    locked_front_result.put([UPLOAD, Box::into_raw(upload) as u64]);
    place
}

extern "system" fn barrier(current: This, total: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        let front_result = front(current);
        // SAFETY: title passes `count` barriers.
        let slice = unsafe { slice::from_raw_parts(barriers, total as usize) };
        for item in slice {
            front_result.retain(item.first);
            if item.kind == 1 {
                front_result.retain(item.second as This);
            }
        }
        front_result.put_with(
            BARRIER,
            &[u64::from(total)],
            &[bytes_of(barriers, total as usize)],
        );
    }
    0
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}
const _: () = assert!(size_of::<Group>() == 16);

fn group_record_size(category: u32) -> Option<usize> {
    match category {
        0 => Some(16),
        1 => Some(64),
        2 => Some(40),
        _ => None,
    }
}

const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

extern "system" fn barrier_groups(current: This, total: u32, groups: *const u8) {
    let carried = !groups.is_null() && total > 0 && total <= MOST_GROUPS && {
        // SAFETY: title passes `count` groups.
        let gs = unsafe { slice::from_raw_parts(groups.cast::<Group>(), total as usize) };
        gs.iter().all(|item| {
            group_record_size(item.kind).is_some()
                && (item.count == 0 || (!item.records.is_null() && item.count <= MOST_RECORDS))
        })
    };
    if !carried {
        front(current).put([BARRIER_GROUPS, u64::from(total), 0]);
        return;
    }
    // SAFETY: validated above.
    let gs = unsafe { slice::from_raw_parts(groups.cast::<Group>(), total as usize) };
    let front_result = front(current);
    let retain_group = |this_front: &mut Front, group: &Group, raw_bytes: &[u8]| {
        let size = group_record_size(group.kind).unwrap_or(0);
        let resource_off = match group.kind {
            1 => Some(24usize),
            2 => Some(16usize),
            _ => None,
        };
        if let Some(off) = resource_off
            && size >= off + size_of::<usize>()
        {
            for record in raw_bytes.chunks_exact(size) {
                let raw_value =
                    usize::from_ne_bytes(record[off..off + size_of::<usize>()].try_into().unwrap());
                this_front.retain(raw_value as This);
            }
        }
    };
    if gs.len() <= 8 {
        let mut arguments = [0u64; 10];
        let mut blobs: [&[u8]; 8] = [&[]; 8];
        arguments[0] = u64::from(total);
        arguments[1] = 1;
        for (index, g) in gs.iter().enumerate() {
            arguments[2 + index] = u64::from(g.kind) | u64::from(g.count) << 32;
            let size = group_record_size(g.kind).unwrap_or(0);
            let raw_bytes = bytes_of(g.records, size * g.count as usize);
            retain_group(front_result, g, raw_bytes);
            blobs[index] = raw_bytes;
        }
        front_result.put_with(
            BARRIER_GROUPS,
            &arguments[..2 + gs.len()],
            &blobs[..gs.len()],
        );
    } else {
        let mut arguments = Vec::with_capacity(2 + gs.len());
        let mut blobs = Vec::with_capacity(gs.len());
        arguments.push(u64::from(total));
        arguments.push(1);
        for item in gs {
            arguments.push(u64::from(item.kind) | u64::from(item.count) << 32);
            let size = group_record_size(item.kind).unwrap_or(0);
            let raw_bytes = bytes_of(item.records, size * item.count as usize);
            retain_group(front_result, item, raw_bytes);
            blobs.push(raw_bytes);
        }
        front_result.put_with(BARRIER_GROUPS, &arguments, &blobs);
    }
}

extern "system" fn viewports(current: This, total: u32, items: *const D3D12_VIEWPORT) {
    let total = if items.is_null() { 0 } else { total };
    front(current).put_with(
        VIEWPORTS,
        &[u64::from(total)],
        &[bytes_of(items, total as usize)],
    );
}

extern "system" fn scissors(current: This, total: u32, items: *const RECT) {
    let total = if items.is_null() { 0 } else { total };
    front(current).put_with(
        SCISSORS,
        &[u64::from(total)],
        &[bytes_of(items, total as usize)],
    );
}

extern "system" fn blend_factor(current: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(current).put_with(
        BLEND_FACTOR,
        &[u64::from(given)],
        &[bytes_of(factor, usize::from(given))],
    );
}

extern "system" fn heaps(current: This, total: u32, items: *const This) {
    let total = if items.is_null() { 0 } else { total };
    let front_result = front(current);
    if total != 0 {
        // SAFETY: title passes `count` descriptor heap pointers.
        for &item in unsafe { slice::from_raw_parts(items, total as usize) } {
            front_result.retain(item);
        }
    }
    front_result.put_with(
        HEAPS,
        &[u64::from(total)],
        &[bytes_of(items, total as usize)],
    );
}

extern "system" fn compute_constants(
    current: This,
    slot: u32,
    total: u32,
    values: *const u32,
    displacement: u32,
) {
    let total = if values.is_null() { 0 } else { total };
    front(current).put_with(
        COMPUTE_CONSTANTS,
        &[
            u64::from(slot) | u64::from(displacement) << 32,
            u64::from(total),
        ],
        &[bytes_of(values, total as usize)],
    );
}

extern "system" fn graphics_constants(
    current: This,
    slot: u32,
    total: u32,
    values: *const u32,
    displacement: u32,
) {
    let total = if values.is_null() { 0 } else { total };
    front(current).put_with(
        GRAPHICS_CONSTANTS,
        &[
            u64::from(slot) | u64::from(displacement) << 32,
            u64::from(total),
        ],
        &[bytes_of(values, total as usize)],
    );
}

fn bind_table(current: This, compute: bool, slot: u32, raw_handle: u64) {
    let noted = tablefill::noted(raw_handle);
    front(current).put([
        TABLE,
        u64::from(compute) | u64::from(noted.is_some()) << 1 | u64::from(slot) << 32,
        raw_handle,
        noted.unwrap_or(0),
    ]);
}

extern "system" fn compute_table(current: This, slot: u32, raw_handle: u64) {
    bind_table(current, true, slot, raw_handle);
}

extern "system" fn graphics_table(current: This, slot: u32, raw_handle: u64) {
    bind_table(current, false, slot, raw_handle);
}

fn root_view(current: This, compute: bool, uav: bool, slot: u32, address: u64) {
    let size = state::root_size(compute, uav, slot, address);
    front(current).put([
        ROOT_VIEW,
        u64::from(compute) | u64::from(slot) << 32,
        address,
        size,
    ]);
}

extern "system" fn compute_srv(current: This, slot: u32, address: u64) {
    root_view(current, true, false, slot, address);
}

extern "system" fn graphics_srv(current: This, slot: u32, address: u64) {
    root_view(current, false, false, slot, address);
}

extern "system" fn compute_uav(current: This, slot: u32, address: u64) {
    root_view(current, true, true, slot, address);
}

extern "system" fn graphics_uav(current: This, slot: u32, address: u64) {
    root_view(current, false, true, slot, address);
}

extern "system" fn index_buffer(current: This, resource_view: *const IndexView) {
    let given = !resource_view.is_null();
    front(current).put_with(
        INDEX_BUFFER,
        &[u64::from(given)],
        &[bytes_of(resource_view, usize::from(given))],
    );
}

extern "system" fn vertex_buffers(current: This, begin: u32, total: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(current).put_with(
        VERTEX_BUFFERS,
        &[u64::from(begin) | u64::from(total) << 32, u64::from(given)],
        &[bytes_of(views, if given { total as usize } else { 0 })],
    );
}

extern "system" fn targets(
    current: This,
    total: u32,
    handles: *const u64,
    one_range: i32,
    depth: *const u64,
) {
    let total = if handles.is_null() {
        0
    } else {
        (total as usize).min(8)
    };
    // SAFETY: title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for index in 0..total {
        // SAFETY: title passes `count` handles, or the first of a 128-byte range.
        let raw_handle = unsafe {
            if one_range != 0 {
                *handles + 128 * index as u64
            } else {
                *handles.add(index)
            }
        };
        present |= u64::from(raw_handle != 0) << index;
        records[index * RECORD..(index + 1) * RECORD].copy_from_slice(&record(raw_handle));
    }
    records[total * RECORD..(total + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(total + 1) * RECORD];
    front(current).put_with(
        TARGETS,
        &[total as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}

extern "system" fn clear_rtv(
    current: This,
    raw_handle: u64,
    color: *const [f32; 4],
    total: u32,
    rects: *const Rect,
) {
    if raw_handle == 0 || color.is_null() {
        return;
    }
    let total = if rects.is_null() { 0 } else { total };
    let resource_view = record(raw_handle);
    front(current).put_with(
        CLEAR_RTV,
        &[u64::from(total)],
        &[
            bytes_of(resource_view.as_ptr(), RECORD),
            bytes_of(color, 1),
            bytes_of(rects, total as usize),
        ],
    );
}

extern "system" fn clear_dsv(
    current: This,
    raw_handle: u64,
    flag_bits: u32,
    depth: f32,
    stencil: u8,
    total: u32,
    rects: *const Rect,
) {
    if raw_handle == 0 {
        return;
    }
    let total = if rects.is_null() { 0 } else { total };
    let resource_view = record(raw_handle);
    front(current).put_with(
        CLEAR_DSV,
        &[
            u64::from(total),
            u64::from(flag_bits) | u64::from(stencil) << 32,
            Word::word(depth),
        ],
        &[
            bytes_of(resource_view.as_ptr(), RECORD),
            bytes_of(rects, total as usize),
        ],
    );
}

extern "system" fn copy_texture_region(
    current: This,
    target: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    source: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if target.is_null() || source.is_null() {
        return;
    }
    let front_result = front(current);
    // SAFETY: checked non-null; title passes copy locations.
    unsafe {
        front_result.retain((*target).resource);
        front_result.retain((*source).resource);
    }
    let boxed = !source_box.is_null();
    front_result.put_with(
        COPY_TEXTURE,
        &[
            u64::from(x) | u64::from(y) << 32,
            u64::from(z) | u64::from(boxed) << 32,
        ],
        &[
            bytes_of(target, 1),
            bytes_of(source, 1),
            bytes_of(source_box, usize::from(boxed)),
        ],
    );
}

#[allow(clippy::too_many_arguments)]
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

// ---------------------------------------------------------------------------
// Stream decoding and replay onto back `List`.

#[inline]
fn commands(mut stream: &[u64]) -> impl Iterator<Item = (u64, &[u64])> {
    iter::from_fn(move || {
        let (&header, remainder) = stream.split_first()?;
        let (arguments, following) =
            remainder.split_at(((header >> 16) as usize).min(remainder.len()));
        stream = following;
        Some((header & 0xffff, arguments))
    })
}

#[inline(always)]
fn word(w: &[u64], number: usize) -> u64 {
    w.get(number).copied().unwrap_or(0)
}

#[inline]
fn at_slice<T>(w: &[u64], origin: usize, total: usize) -> &[T] {
    debug_assert!(align_of::<T>() <= align_of::<u64>());
    if total == 0 || origin >= w.len() {
        return &[];
    }
    let avail_bytes = (w.len() - origin) * size_of::<u64>();
    let Some(need_bytes) = total.checked_mul(size_of::<T>()) else {
        return &[];
    };
    if need_bytes > avail_bytes {
        return &[];
    }
    // SAFETY: `w[from..]` is 8-byte aligned and holds at least `need_bytes` bytes.
    unsafe { slice::from_raw_parts(w[origin..].as_ptr().cast::<T>(), total) }
}

#[derive(Default)]
struct ChunkCounts {
    draws: u64,
    dispatches: u64,
}

impl Drop for ChunkCounts {
    fn drop(&mut self) {
        if self.draws != 0 || self.dispatches != 0 {
            add_counts(self.draws, self.dispatches);
        }
    }
}

fn translate(current: This, stream: &[u64], abandoned: &AtomicBool) -> (u64, bool) {
    let (mut calls, mut closed) = (0u64, false);
    let mut counts = ChunkCounts::default();
    let mut skip = abandoned.load(Acquire);

    for (operation, w) in commands(stream) {
        calls += 1;
        if calls.is_multiple_of(64) {
            skip = abandoned.load(Acquire);
        }
        if operation == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once.
            let Upload {
                block, place, size, ..
            } = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            if !skip {
                push_back_upload(current, block, place, size);
            }
            continue;
        }
        if operation == RR_EVALUATE {
            // SAFETY: the front allocates one owned callback for this command.
            let evaluate = unsafe { Box::from_raw(w[0] as *mut RrEvaluate) };
            if !skip {
                evaluate(current);
            }
            continue;
        }
        if skip && operation != CLOSE && operation != RESET {
            continue;
        }
        let map_or_result = w.first().map_or(0, |&this_value| this_value as usize);
        match operation {
            operation if operation == Plain::SET_PIPELINE as u64 => {
                let _zone = velo_tracy::zone_fine!("list: set pipeline");
                let pipeline = word(w, 0) as This;
                pipeline::bound(pipeline);
                with_back_state(current, |_, s| s.set_pipeline(pipeline));
            }
            TABLE => {
                let _zone = velo_tracy::zone_fine!("list: table");
                let (compute, noted, slot) = (w[0] & 1 != 0, w[0] & 2 != 0, (w[0] >> 32) as u32);
                let (raw_handle, layout) = (w[1], noted.then_some(w[2]));
                with_back_state(current, |_, s| {
                    s.set_table_noted(compute, slot, raw_handle, layout)
                });
            }
            ROOT_VIEW => {
                let _zone = velo_tracy::zone_fine!("list: root view");
                let (compute, slot) = (w[0] & 1 != 0, (w[0] >> 32) as u32);
                let (address, size) = (w[1], w[2]);
                with_back_state(current, |_, s| s.set_view(compute, slot, address, size));
            }
            operation if operation == Plain::GRAPHICS_VIEW as u64 => {
                let _zone = velo_tracy::zone_fine!("list: root view");
                let (slot, address) = (word(w, 0) as u32, word(w, 1));
                #[cfg(feature = "diagnostics")]
                crate::writers::view(false, slot, address, false);
                with_back_state(current, |_, s| s.set_view(false, slot, address, 0));
            }
            operation if operation == Plain::COMPUTE_VIEW as u64 => {
                let _zone = velo_tracy::zone_fine!("list: root view");
                let (slot, address) = (word(w, 0) as u32, word(w, 1));
                #[cfg(feature = "diagnostics")]
                crate::writers::view(true, slot, address, false);
                with_back_state(current, |_, s| s.set_view(true, slot, address, 0));
            }
            operation if operation == Plain::GRAPHICS_CONSTANT as u64 => {
                let (slot, value, displacement) =
                    (word(w, 0) as u32, word(w, 1) as u32, word(w, 2) as u32);
                with_back_state(current, |_, s| {
                    s.set_constants(false, slot, &[value], displacement)
                });
            }
            operation if operation == Plain::COMPUTE_CONSTANT as u64 => {
                let (slot, value, displacement) =
                    (word(w, 0) as u32, word(w, 1) as u32, word(w, 2) as u32);
                with_back_state(current, |_, s| {
                    s.set_constants(true, slot, &[value], displacement)
                });
            }
            GRAPHICS_CONSTANTS => {
                let _zone = velo_tracy::zone_fine!("list: constants");
                let (slot, displacement, total) = (w[0] as u32, (w[0] >> 32) as u32, w[1] as usize);
                let values = at_slice::<u32>(w, 2, total);
                with_back_state(current, |_, s| {
                    s.set_constants(false, slot, values, displacement)
                });
            }
            COMPUTE_CONSTANTS => {
                let _zone = velo_tracy::zone_fine!("list: constants");
                let (slot, displacement, total) = (w[0] as u32, (w[0] >> 32) as u32, w[1] as usize);
                let values = at_slice::<u32>(w, 2, total);
                with_back_state(current, |_, s| {
                    s.set_constants(true, slot, values, displacement)
                });
            }
            operation if operation == Plain::DRAW_INDEXED as u64 => {
                let _zone = velo_tracy::zone_fine!("list: draw");
                counts.draws += 1;
                let (indices, instances, first, base, first_instance) = (
                    word(w, 0) as u32,
                    word(w, 1) as u32,
                    word(w, 2) as u32,
                    word(w, 3) as i32,
                    word(w, 4) as u32,
                );
                with_back_state(current, |host, s| {
                    s.draw_indexed(host, indices, instances, first, base, first_instance)
                });
            }
            operation if operation == Plain::DRAW as u64 => {
                let _zone = velo_tracy::zone_fine!("list: draw");
                counts.draws += 1;
                let (vertices, instances, first, first_instance) = (
                    word(w, 0) as u32,
                    word(w, 1) as u32,
                    word(w, 2) as u32,
                    word(w, 3) as u32,
                );
                with_back_state(current, |host, s| {
                    s.draw(host, vertices, instances, first, first_instance)
                });
            }
            operation if operation == Plain::DISPATCH as u64 => {
                let _zone = velo_tracy::zone_fine!("list: dispatch");
                note_rect_wave_hazard(current);
                counts.dispatches += 1;
                let (x, y, z) = (word(w, 0) as u32, word(w, 1) as u32, word(w, 2) as u32);
                with_back_state(current, |host, s| s.dispatch(host, x, y, z, false));
            }
            operation if operation == Plain::DISPATCH_X as u64 => {
                let _zone = velo_tracy::zone_fine!("list: dispatch");
                note_rect_wave_hazard(current);
                counts.dispatches += 1;
                let (x, y, z, flag_bits) = (
                    word(w, 0) as u32,
                    word(w, 1) as u32,
                    word(w, 2) as u32,
                    word(w, 3) as u32,
                );
                #[cfg(feature = "diagnostics")]
                super::note_dispatch_x_flags(flag_bits);
                let threads = flag_bits & USE_THREAD_DIMENSIONS != 0;
                with_back_state(current, |host, s| s.dispatch(host, x, y, z, threads));
            }
            operation if operation == Plain::DISPATCH_MESH as u64 => {
                let _zone = velo_tracy::zone_fine!("list: mesh dispatch");
                counts.draws += 1;
                let (x, y, z) = (word(w, 0) as u32, word(w, 1) as u32, word(w, 2) as u32);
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
                with_back_state(current, |host, s| s.dispatch_mesh(host, x));
            }
            operation if operation == Plain::DISPATCH_MESH_X as u64 => {
                let _zone = velo_tracy::zone_fine!("list: mesh dispatch");
                counts.draws += 1;
                let (x, indirect) = (word(w, 0) as u32, word(w, 2));
                if indirect != 0 {
                    static ONCE: Once = Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!("mesh dispatches: an indirect one dropped (said once)")
                    });
                } else {
                    with_back_state(current, |host, s| s.dispatch_mesh(host, x));
                }
            }
            VERTEX_BUFFERS => {
                let _zone = velo_tracy::zone_fine!("list: vertex buffers");
                let (begin, total) = (w[0] as u32, (w[0] >> 32) as u32);
                if w[1] == 0 {
                    with_back_state(current, |_, s| s.clear_vertex_buffers(begin, total));
                } else {
                    let views = at_slice::<VertexView>(w, 2, total as usize);
                    with_back_state(current, |_, s| s.set_vertex_buffers(begin, views));
                }
            }
            INDEX_BUFFER => {
                let _zone = velo_tracy::zone_fine!("list: index buffer");
                let resource_view = at_slice::<IndexView>(w, 1, map_or_result).first();
                with_back_state(current, |_, s| s.set_index_buffer(resource_view));
            }
            operation if operation == Plain::TOPOLOGY as u64 => {
                let topology = word(w, 0) as u32;
                with_back_state(current, |host, s| s.set_topology(host, topology));
            }
            VIEWPORTS => {
                let items = at_slice::<D3D12_VIEWPORT>(w, 1, map_or_result);
                with_back_state(current, |host, s| s.set_viewports(host, items));
            }
            SCISSORS => {
                let items = at_slice::<RECT>(w, 1, map_or_result);
                with_back_state(current, |host, s| s.set_scissors(host, items));
            }
            operation if operation == Plain::STENCIL_REF as u64 => {
                let reference = word(w, 0) as u32;
                with_back_state(current, |host, s| s.set_stencil_ref(host, reference));
            }
            BLEND_FACTOR => {
                let factor = at_slice::<[f32; 4]>(w, 1, map_or_result).first();
                with_back_state(current, |host, s| s.set_blend_factor(host, factor));
            }
            operation if operation == Plain::DEPTH_BOUNDS as u64 => {
                let (minimum, maximum) = (f32::unword(word(w, 0)), f32::unword(word(w, 1)));
                with_back_state(current, |host, s| {
                    s.set_depth_bounds(host, minimum, maximum)
                });
            }
            operation if operation == Plain::QUAD_MASK as u64 => {
                let bit_mask = word(w, 0);
                with_back_state(current, |_, s| s.set_quad_mask(bit_mask));
            }
            HEAPS => {
                let items = at_slice::<This>(w, 1, map_or_result);
                with_back_state(current, |_, s| s.set_heaps(items));
            }
            TARGETS => {
                let _zone = velo_tracy::zone_fine!("list: targets");
                let total = map_or_result.min(8);
                let mut handles = [0u64; 8];
                let place = |number: usize| w[3 + number * RECORD..].as_ptr() as u64;
                for (index, this_handle) in handles.iter_mut().enumerate().take(total) {
                    if w[1] >> index & 1 != 0 {
                        *this_handle = place(index);
                    }
                }
                let depth = if w[2] != 0 { place(total) } else { 0 };
                with_back_state(current, |host, s| {
                    s.set_targets(host, &handles[..total], depth)
                });
            }
            RESET => {
                let allocator: This = NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                reset(current, allocator, w[0] as This);
            }
            CLOSE => {
                super::close(current);
                closed = true;
            }
            BARRIER => {
                super::barrier(current, map_or_result as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => {
                let carried = w.get(1) == Some(&1);
                if !carried {
                    super::barrier_groups(current, map_or_result as u32, ptr::null());
                    continue;
                }
                let mut origin = 2 + map_or_result;
                if map_or_result <= 8 {
                    let mut groups = [Group {
                        kind: 0,
                        count: 0,
                        records: ptr::null(),
                    }; 8];
                    for (index, slot) in groups.iter_mut().enumerate().take(map_or_result) {
                        let head = w[2 + index];
                        let (category, total) = (head as u32, (head >> 32) as u32);
                        let raw_bytes = group_record_size(category).unwrap_or(0) * total as usize;
                        *slot = Group {
                            kind: category,
                            count: total,
                            records: at(w, origin, raw_bytes),
                        };
                        origin += raw_bytes.div_ceil(8);
                    }
                    super::barrier_groups(current, map_or_result as u32, groups.as_ptr().cast());
                } else {
                    let mut groups = Vec::with_capacity(map_or_result);
                    for index in 0..map_or_result {
                        let head = w[2 + index];
                        let (category, total) = (head as u32, (head >> 32) as u32);
                        let raw_bytes = group_record_size(category).unwrap_or(0) * total as usize;
                        groups.push(Group {
                            kind: category,
                            count: total,
                            records: at(w, origin, raw_bytes),
                        });
                        origin += raw_bytes.div_ceil(8);
                    }
                    super::barrier_groups(current, map_or_result as u32, groups.as_ptr().cast());
                }
            }
            CLEAR_RTV => {
                super::clear_rtv(
                    current,
                    w[1..].as_ptr() as u64,
                    at_or(w, 1 + RECORD),
                    map_or_result as u32,
                    at(w, 1 + RECORD + 2, map_or_result),
                );
            }
            CLEAR_DSV => {
                super::clear_dsv(
                    current,
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    map_or_result as u32,
                    at(w, 3 + RECORD, map_or_result),
                );
            }
            COPY_TEXTURE => {
                let boxed = usize::from((w[1] >> 32) != 0);
                let step = size_of::<CopyLocation>().div_ceil(8);
                super::copy_texture_region(
                    current,
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {
                let _ = run_plain(operation, current, w);
            }
        }
    }
    (calls, closed)
}

pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut list_table_result = list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        list_table_result[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        list_table_result[142] = quad_mask as *const ();
        list_table_result[146] = barrier_groups as *const ();
        list_table_result[148] = allocate_upload as *const ();
    }
    list_table_result
}

const MINE: [(usize, *const ()); 56] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (28, begin_query as *const ()),
    (29, end_query as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_srv as *const ()),
    (44, graphics_srv as *const ()),
    (45, compute_uav as *const ()),
    (46, graphics_uav as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync_cache as *const ()),
    (130, sync_wait as *const ()),
    (137, list_reset_x as *const ()),
    (33, ignored_state as *const ()),
    (34, ignored_state as *const ()),
    (73, ignored_state as *const ()),
    (124, ignored_state as *const ()),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn thin_front_gate_handles_off_and_front_creation() {
        let back = boxed(0, std::ptr::null(), Made::Back);
        let front = boxed(0, std::ptr::null(), Made::Front);
        let current = std::ptr::from_ref(&front.object);
        // Exercise OFF without resetting a global another test may rely on.
        assert!(!is_front_when_active(current, false));
        assert!(is_front(current));
        assert!(!is_front(std::ptr::from_ref(&back.object)));
        assert!(!is_front(std::ptr::null()));
    }

    #[test]
    fn defer_lists_defaults_off_and_parses_overrides() {
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("off"),
            Some("OFF"),
            Some("false"),
            Some("no"),
            Some("bogus"),
        ] {
            assert_eq!(DeferMode::parse(off), DeferMode::Off, "{off:?}");
        }
        for enabled in ["1", "on", "ON", "true", "TRUE", "yes", " yes "] {
            assert_eq!(DeferMode::parse(Some(enabled)), DeferMode::On, "{enabled}");
        }
        for auto in ["auto", "AUTO", " auto "] {
            assert_eq!(DeferMode::parse(Some(auto)), DeferMode::Auto, "{auto}");
        }
    }

    #[test]
    fn threads_for_caps_default_at_four_and_honours_override() {
        for (logical, expected) in [
            (2, 2),
            (4, 2),
            (6, 2),
            (8, 2),
            (12, 3),
            (16, 4),
            (24, 4),
            (32, 4),
            (64, 4),
        ] {
            assert_eq!(threads_for(logical, None), expected, "logical={logical}");
        }
        assert_eq!(threads_for(16, Some(0)), 4);
        assert_eq!(threads_for(16, Some(2)), 2);
        assert_eq!(threads_for(16, Some(4)), 4);
        assert_eq!(threads_for(16, Some(6)), 6);
        assert_eq!(threads_for(16, Some(8)), 8);
        assert_eq!(threads_for(16, Some(99)), MOST_THREADS);
    }

    #[test]
    fn chunk_pool_recycles_buffers_lock_free_without_cross_thread_drops() {
        let pool = Arc::new(ChunkPool::with_capacity(64));
        let mut pointers = Vec::new();
        for _ in 0..16 {
            let mut with_capacity_result = Vec::with_capacity(CHUNK_INIT_CAP);
            with_capacity_result.push(0xdead_beef);
            pointers.push(with_capacity_result.as_ptr() as usize);
            assert!(pool.push(with_capacity_result));
        }
        let mut visited = Vec::new();
        for _ in 0..16 {
            let pop_result = pool.pop().expect("seeded chunk");
            assert!(pop_result.is_empty());
            assert_eq!(pop_result.capacity(), CHUNK_INIT_CAP);
            visited.push(pop_result.as_ptr() as usize);
            assert!(pool.push(pop_result));
        }
        assert_eq!(
            visited, pointers,
            "FIFO lock-free pool must recycle the exact same heap allocations"
        );

        let huge = Vec::with_capacity(CHUNK_MAX_CAP + 1);
        assert!(!pool.push(huge));
        assert_eq!(pool.stats().drops, 1);

        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u64>>(32);
        let rx = Arc::new(Mutex::new(rx));
        let produced = Arc::new(AtomicUsize::new(0));
        let consumed = Arc::new(AtomicUsize::new(0));
        let total = 2000usize;
        std::thread::scope(|s| {
            for index in 0..4 {
                let pool = Arc::clone(&pool);
                let tx = tx.clone();
                let produced = Arc::clone(&produced);
                s.spawn(move || {
                    for this_index in 0..(total / 4) {
                        let mut buffer = pool.take_or_alloc();
                        buffer.push(((index as u64) << 32) | this_index as u64);
                        produced.fetch_add(1, Relaxed);
                        tx.send(buffer).unwrap();
                    }
                });
            }
            drop(tx);
            for _ in 0..4 {
                let pool = Arc::clone(&pool);
                let rx = Arc::clone(&rx);
                let consumed = Arc::clone(&consumed);
                s.spawn(move || {
                    loop {
                        let following = rx.lock().unwrap().recv();
                        let Ok(buffer) = following else { break };
                        assert_eq!(buffer.len(), 1);
                        consumed.fetch_add(1, Relaxed);
                        let _ = pool.push(buffer);
                    }
                });
            }
        });
        assert_eq!(produced.load(Relaxed), total);
        assert_eq!(consumed.load(Relaxed), total);
        let statistics = pool.stats();
        assert!(
            statistics.hits > (total as u64 / 2),
            "expected strong lock-free reuse, got {statistics:?}"
        );
        assert_eq!(
            statistics.drops, 1,
            "steady-state pool should drop zero normal chunks: {statistics:?}"
        );
    }

    #[test]
    fn thin_encode_decode_roundtrip_all_command_shapes() {
        let mut front = Front::default();
        front.words = Vec::with_capacity(CHUNK_INIT_CAP);
        front.recording = Some(Arc::new(Recording::new(0)));
        front.put([Plain::TOPOLOGY as u64, 4]);
        front.put([Plain::STENCIL_REF as u64, 0x2a]);
        front.put([
            Plain::DEPTH_BOUNDS as u64,
            Word::word(0.1f32),
            Word::word(0.9f32),
        ]);
        front.put([TABLE, 1 | (1 << 1) | (3u64 << 32), 0x1000_2000, 0xabcd]);
        front.put([ROOT_VIEW, 1 | (5u64 << 32), 0x4000_0000, 256]);
        let consts = [11u32, 22, 33];
        front.put_with(
            COMPUTE_CONSTANTS,
            &[2u64 | (1u64 << 32), consts.len() as u64],
            &[bytes_of(consts.as_ptr(), consts.len())],
        );
        let vp = [D3D12_VIEWPORT {
            TopLeftX: 1.0,
            TopLeftY: 2.0,
            Width: 640.0,
            Height: 360.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }];
        front.put_with(VIEWPORTS, &[1], &[bytes_of(vp.as_ptr(), 1)]);
        front.put([Plain::DISPATCH as u64, 8, 4, 2]);
        front.put([Plain::DRAW_INDEXED as u64, 36, 1, 0, (-2i32) as u64, 0]);
        assert!(front.has_work);

        let decoded: Vec<(u64, Vec<u64>)> = commands(&front.words)
            .map(|(operation, a)| (operation, a.to_vec()))
            .collect();
        assert_eq!(decoded.len(), 9);
        assert_eq!(decoded[0], (Plain::TOPOLOGY as u64, vec![4]));
        assert_eq!(decoded[1], (Plain::STENCIL_REF as u64, vec![0x2a]));
        assert_eq!(f32::unword(decoded[2].1[0]), 0.1f32);
        assert_eq!(f32::unword(decoded[2].1[1]), 0.9f32);
        assert_eq!(
            decoded[3],
            (
                TABLE,
                vec![1 | (1 << 1) | (3u64 << 32), 0x1000_2000, 0xabcd]
            )
        );
        assert_eq!(
            decoded[4],
            (ROOT_VIEW, vec![1 | (5u64 << 32), 0x4000_0000, 256])
        );
        assert_eq!(decoded[5].0, COMPUTE_CONSTANTS);
        assert_eq!(at_slice::<u32>(&decoded[5].1, 2, 3), &consts);
        assert_eq!(decoded[6].0, VIEWPORTS);
        let vp_out = at_slice::<D3D12_VIEWPORT>(&decoded[6].1, 1, 1);
        assert_eq!((vp_out[0].Width, vp_out[0].Height), (640.0, 360.0));
        assert_eq!(decoded[7], (Plain::DISPATCH as u64, vec![8, 4, 2]));
        assert_eq!(decoded[8].0, Plain::DRAW_INDEXED as u64);
        assert_eq!(decoded[8].1[3] as i32, -2);
    }

    #[test]
    fn b5_empty_state_only_list_elides_translation_and_recycles_chunk() {
        let before_elided = empty_lists_elided();
        let before_returns = chunk_pool().stats().returns;
        let mut front = Front::default();
        front.begin(0, std::ptr::null());
        front.put([Plain::GRAPHICS_CONSTANT as u64, 0, 7, 0]);
        front.put([Plain::COMPUTE_CONSTANT as u64, 1, 9, 0]);
        assert!(!front.has_work);
        assert!(!front.handed_any);
        front.close();
        let record = front.recording.as_ref().expect("recording present");
        assert!(record.done(), "B5 empty list must mark done immediately");
        assert!(
            record.back().is_null(),
            "B5 empty list must never allocate a back list"
        );
        assert_eq!(empty_lists_elided(), before_elided + 1);
        assert!(
            chunk_pool().stats().returns > before_returns,
            "elided chunk must recycle into ChunkPool"
        );
    }

    #[test]
    fn w3_5_retained_dedups_com_addref_and_releases_once() {
        #[repr(C)]
        struct FakeCom {
            object: Object,
            adds: AtomicU32,
            rels: AtomicU32,
        }
        extern "system" fn fake_add(current: This) -> u32 {
            // SAFETY: `this` is a `FakeCom`.
            unsafe { (*current.cast::<FakeCom>()).adds.fetch_add(1, Relaxed) + 1 }
        }
        extern "system" fn fake_rel(current: This) -> u32 {
            // SAFETY: `this` is a `FakeCom`.
            unsafe { (*current.cast::<FakeCom>()).rels.fetch_add(1, Relaxed) + 1 }
        }
        static VT: Table<3> = Table([
            std::ptr::null(),
            fake_add as *const (),
            fake_rel as *const (),
        ]);

        let objs: Vec<Box<FakeCom>> = (0..40)
            .map(|_| {
                Box::new(FakeCom {
                    object: Object::new(&VT),
                    adds: AtomicU32::new(0),
                    rels: AtomicU32::new(0),
                })
            })
            .collect();

        let mut front = Front::default();
        front.begin(0, std::ptr::null());
        for _ in 0..3 {
            for obj in &objs {
                let pointer: This = (&raw const **obj).cast();
                front.retain(pointer);
            }
        }
        for obj in &objs {
            assert_eq!(
                obj.adds.load(Relaxed),
                1,
                "each COM object must be AddRef'd strictly once"
            );
            assert_eq!(obj.rels.load(Relaxed), 0);
        }
        front.clear_refs();
        for obj in &objs {
            assert_eq!(
                obj.rels.load(Relaxed),
                1,
                "each COM object must be Released strictly once"
            );
        }
    }

    #[test]
    fn rrhit_gpu_camera_ordering_preserved_under_deferred_replay() {
        let mut list = boxed(0, std::ptr::null(), Made::Front);
        let record = Arc::new(Recording::new(0));
        let back = back_list_boxed(0);
        let back_pointer: This = (&raw const *back).cast();
        record.back_ptr.store(back_pointer as usize, Release);

        let rec_worker = Arc::clone(&record);
        let worker_thread = std::thread::spawn(move || {
            let cam = crate::rrhit::GpuCamera {
                world_to_view_lh: [
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0],
                    [12.0, 34.0, 56.0, 1.0],
                ],
                scale: [1.5, 2.25],
            };
            crate::rrhit::clear_camera();
            crate::rrhit::note_camera(cam, 901);
            rec_worker.mark_empty_done();
        });

        {
            let get_mut_result = list.thin.get_mut().unwrap();
            get_mut_result.recording = Some(Arc::clone(&record));
            get_mut_result.closed = true;
        }
        let front_pointer: This = (&raw const *list).cast();
        let output = submitted(&[front_pointer], true);
        worker_thread.join().unwrap();
        assert_eq!(output, vec![back_pointer]);
        let camera_for_frame = crate::rrhit::take_camera_for_frame(901, || None)
            .expect("camera published before submitted() returned");
        assert_eq!(
            camera_for_frame.world_to_view_lh[3],
            [12.0, 34.0, 56.0, 1.0]
        );
        assert_eq!(camera_for_frame.scale, [1.5, 2.25]);
        crate::rrhit::clear_camera();
        record.back_ptr.store(0, Release);
        drop(back);
    }

    #[test]
    fn rewriting_depth_and_per_table_rwlock_block_readers_during_nested_drain() {
        let outer = Rewriting::begin();
        assert!(rewriting());
        table_writing(5);
        {
            let nested = Rewriting::begin();
            assert!(rewriting());
            table_writing(7);
            drop(nested);
            assert!(rewriting());
            assert!(
                LOCKS[5][0].0.try_read().is_err(),
                "table 5 lock must remain held across inner drop"
            );
            assert!(
                LOCKS[7][0].0.try_read().is_err(),
                "table 7 lock must remain held across inner drop"
            );
        }
        drop(outer);
        assert!(!rewriting());
        assert!(LOCKS[5][0].0.try_read().is_ok());
        assert!(LOCKS[7][0].0.try_read().is_ok());
    }

    #[test]
    fn rrraw_surface_evaluate_recorded_first_consumes_producer_submitted_first() {
        let lookup_key = FrameKey::Boot {
            generation: crate::rrraw::state::boot_generation(),
            sequence: 70_017,
        };
        let evaluate_key = lookup_key.submitted(70_019);
        let initial = |list: &mut List, lookup_key| {
            let get_mut_result = list.thin.get_mut().unwrap();
            get_mut_result.begin(0, std::ptr::null());
            get_mut_result.recording =
                Some(Arc::new(Recording::with_surface_key(0, Some(lookup_key))));
        };
        let mut evaluation = boxed(0, std::ptr::null(), Made::Front);
        initial(&mut evaluation, evaluate_key);
        let ran = Arc::new(AtomicBool::new(false));
        let evaluated = ran.clone();
        let evaluation_pointer: This = (&raw const *evaluation).cast();
        assert!(defer_rr_evaluate(evaluation_pointer, &[], move |_| {
            let submitted = surfaces::capture_key().unwrap();
            assert_ne!(submitted, evaluate_key);
            assert!(
                surfaces::test_has_owners(submitted),
                "evaluate must see the submitted producer"
            );
            evaluated.store(true, Release);
        }));
        list_close(evaluation_pointer);
        assert!(
            !ran.load(Acquire),
            "recording must not run or wait for the evaluate"
        );

        // Establish the producer only after the evaluate and its close have
        // returned. Submit in dependency order, independent of recording order.
        let mut producer = boxed(0, std::ptr::null(), Made::Front);
        initial(&mut producer, lookup_key);
        let get_mut_result = producer.thin.get_mut().unwrap();
        let capture: RrEvaluate = Box::new(move |_| surfaces::test_capture_owners(lookup_key));
        get_mut_result
            .recording
            .as_ref()
            .unwrap()
            .surface_producer
            .store(true, Release);
        get_mut_result.put([RR_EVALUATE, Box::into_raw(Box::new(capture)) as u64]);
        get_mut_result.hand_over();
        assert!(
            !surfaces::test_has_owners(lookup_key),
            "only submitted producer captures are visible globally"
        );
        let producer_pointer: This = (&raw const *producer).cast();
        let back = submitted(&[producer_pointer, evaluation_pointer], true);
        assert_eq!(back.len(), 2);
        assert_eq!(back[0], submitted_as(producer_pointer));
        assert_eq!(back[1], submitted_as(evaluation_pointer));
        assert!(ran.load(Acquire));
    }

    #[test]
    fn rrraw_prefix_scans_earlier_host_parts_in_recording_order() {
        use crate::barriers::{ACCESS_SHADER_RESOURCE, LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS};
        let shader_resource =
            windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_LAYOUT_SHADER_RESOURCE.0 as u32;
        let host = crate::host::host().unwrap();
        let duplicate = surfaces::test_owners_copy();
        let record = |before, later| {
            let list = host.new_list().unwrap();
            let [mut barrier, _] =
                crate::barriers::around(&duplicate.texture, [0; 6], before, ACCESS_SHADER_RESOURCE);
            barrier.layout[1] = later;
            list.stated_all(
                std::slice::from_ref(&duplicate),
                &[barrier],
                &[(0, false)],
                false,
            );
            list.close();
            Box::new(list)
        };
        let mut predecessor = boxed(0, std::ptr::null(), Made::Back);
        predecessor.earlier.push(Part {
            waits: vec![],
            host: record(LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS),
        });
        predecessor.earlier.push(Part {
            waits: vec![],
            host: record(LAYOUT_UNORDERED_ACCESS, shader_resource),
        });
        let tail = host.new_list().unwrap();
        tail.close();
        predecessor.host = Some(Box::new(tail));
        let mut layouts = vec![(duplicate.clone(), None)];
        overlay_rr_prefix_layouts(std::ptr::from_ref(&*predecessor).cast(), &mut layouts);
        assert_eq!(layouts[0].1, Some(shader_resource));
    }

    #[test]
    fn submitted_as_returns_null_until_back_exists_and_for_external_key_materializes_back() {
        let mut list = boxed(0, std::ptr::null(), Made::Front);
        list.thin.get_mut().unwrap().begin(0, std::ptr::null());
        let front_pointer: This = (&raw const *list).cast();
        // Before any chunk translates, `submitted_as` must return null (never the front pointer).
        assert!(submitted_as(front_pointer).is_null());
        // `for_external_key` flushes the initial RESET chunk so the back list exists and matches `submitted()`.
        let lookup_key = for_external_key(front_pointer);
        assert!(!lookup_key.is_null());
        assert_ne!(lookup_key, front_pointer);
        assert_eq!(submitted_as(front_pointer), lookup_key);
        assert_eq!(submitted(&[front_pointer], true), vec![lookup_key]);
    }

    #[test]
    fn recording_drop_frees_untranslated_upload_boxes_without_leak() {
        let sentinel = Arc::new(());
        let weak = Arc::downgrade(&sentinel);
        {
            let record = Recording::new(0);
            let upload = Box::new(Upload {
                block: vec![1u8; 32],
                place: 0x1000,
                size: 32,
                _drop_guard: Some(sentinel),
            });
            let mut data_words = Vec::with_capacity(CHUNK_INIT_CAP);
            data_words.push(UPLOAD | (1u64 << 16));
            data_words.push(Box::into_raw(upload) as u64);
            record.inner.lock().unwrap().chunks.push_back(data_words);
            // Drop `rec` without ever translating `chunks`.
        }
        assert!(
            weak.upgrade().is_none(),
            "untranslated Upload box must be freed on Recording::drop"
        );
    }

    #[test]
    fn wait_does_not_return_while_scheduled_and_clears_owner_before_advancing_translated() {
        let record = Arc::new(Recording::new(0));
        let mut data_words = Vec::with_capacity(CHUNK_INIT_CAP);
        data_words.push(Plain::GRAPHICS_CONSTANT as u64 | (3u64 << 16));
        data_words.extend_from_slice(&[0, 1, 0]);
        {
            let mut nested = held(&record.inner);
            nested.chunks.push_back(data_words);
            nested.advance(&record.handed);
            nested.scheduled = true;
        }
        let rec_worker = Arc::clone(&record);
        let worker_thread = std::thread::spawn(move || {
            assert!(rec_worker.run(true).is_none());
        });
        record.wait(false);
        // Once `wait(false)` returns, `scheduled` MUST be false and `translated >= handed`.
        {
            let nested = held(&record.inner);
            assert!(
                !nested.scheduled,
                "wait(false) returned while worker still owned recording"
            );
            assert!(record.translated.load(Acquire) >= record.handed.load(Acquire));
        }
        worker_thread.join().unwrap();
    }

    #[test]
    fn every_list_table_method_is_accounted_for_in_thin_table() {
        let base = super::list_table(false);
        let thin = table(false);
        for slot in 9..140 {
            if base[slot] != crate::object::missing_table::<LIST, 160>()[slot] {
                let intercepted = MINE.iter().any(|&(item, _)| item == slot);
                let allowed_passthrough = base[slot] == super::driver_hint as *const ();
                assert!(
                    intercepted || allowed_passthrough,
                    "slot {slot} implemented in list_table but missing from thin::MINE"
                );
                if intercepted {
                    let expected = MINE.iter().find(|&&(item, _)| item == slot).unwrap().1;
                    assert_eq!(thin[slot], expected, "slot {slot} mismatch in thin::table");
                }
            }
        }
    }

    #[test]
    fn thin_front_preserves_topo19_rect_draws_indirect_and_compute_dispatches_without_b5_elision() {
        let mut front = Front::default();
        front.begin(0, std::ptr::null());
        front.put([Plain::TOPOLOGY as u64, 19]); // TOPO(19) RECTANGLES
        front.put([Plain::DRAW as u64, 30, 2, 0, 0]);
        front.put([Plain::DRAW_INDEXED as u64, 12, 1, 0, 0, 0]);
        front.put([Plain::EXECUTE_INDIRECT as u64, 0x1111, 1, 0x2222, 64, 0, 0]);
        front.put([Plain::DISPATCH as u64, 4, 2, 1]);
        assert!(
            front.has_work,
            "TOPO(19) draws/indirect/dispatch must mark has_work"
        );
        let decoded: Vec<(u64, Vec<u64>)> = commands(&front.words)
            .map(|(operation, a)| (operation, a.to_vec()))
            .collect();
        // [0] is RESET from begin()
        assert_eq!(decoded[1], (Plain::TOPOLOGY as u64, vec![19]));
        assert_eq!(decoded[2], (Plain::DRAW as u64, vec![30, 2, 0, 0]));
        assert_eq!(
            decoded[3],
            (Plain::DRAW_INDEXED as u64, vec![12, 1, 0, 0, 0])
        );
        assert_eq!(
            decoded[4],
            (
                Plain::EXECUTE_INDIRECT as u64,
                vec![0x1111, 1, 0x2222, 64, 0, 0]
            )
        );
        assert_eq!(decoded[5], (Plain::DISPATCH as u64, vec![4, 2, 1]));
    }
}
