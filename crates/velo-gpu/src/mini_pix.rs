//! On-demand 4-frame zero-overhead "Mini-PIX" GPU Frame Graph & anomaly flight recorder.
//!
//! Idle overhead is a single relaxed `AtomicBool` load (`ACTIVE`) — zero heap allocations,
//! zero threads, zero query heaps until `Ctrl+F12` arms a 4-frame burst.

use crate::descriptor::stage;
use crate::draw;
use crate::host;
use crate::host::QueueFence;
use crate::host::STAMPS;
use crate::queue;
use crate::queues::GRAPHICS;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fmt::Write;
use std::fs;
use std::mem;
use std::path::Path;
use std::path::PathBuf;
use std::ptr;
use std::slice;
use std::sync::MutexGuard;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::thread::Builder;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{D3D12_RANGE, ID3D12Resource};

use crate::burst_diff::json_escape;

pub(crate) const MINI_PIX_FRAMES: u32 = 4;
const MAX_OPS_PER_FRAME: usize = 16_384;
const MAX_CBV_SNAPSHOT_BYTES: usize = 4096;
const MAX_INDIRECT_SNAPSHOT_BYTES: usize = 65_536;
const MAX_STAGED_SNAPSHOT_BYTES: usize = 8 << 20;
pub(crate) const MAX_EMITTED_SNAPSHOT_BYTES: usize = 6 << 20;

/// Single hot-path gate checked via relaxed load everywhere in `draw.rs`, `host.rs`,
/// `barriers.rs`, `descriptor/stage.rs`, and `dlssfg.rs`.
pub(crate) static ACTIVE: AtomicBool = AtomicBool::new(false);

static CURRENT_FRAME_IDX: AtomicU32 = AtomicU32::new(0);
static NEXT_SUB_ORD: AtomicU64 = AtomicU64::new(0);
static SEQ_STORM_THRESHOLD: u64 = 64;
static STAMPS_WAITING: AtomicUsize = AtomicUsize::new(0);
static AUTO_DUMP_STATE: AtomicU8 = AtomicU8::new(0);
static AUTO_DUMP: OnceLock<Option<AutoDumpConfig>> = OnceLock::new();
static AUTO_DUMP_DRAWN: AtomicU64 = AtomicU64::new(0);
static IN_WORLD_SINCE: OnceLock<Instant> = OnceLock::new();

#[inline(always)]
pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

#[inline(always)]
pub(crate) fn current_frame_index() -> u32 {
    CURRENT_FRAME_IDX.load(Ordering::Relaxed)
}

/// Dictionary entry describing a PSO and its shader stages / replacement status.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PsoDictEntry {
    pub(crate) hash_128: String,
    pub(crate) vs: Option<String>,
    pub(crate) ps: Option<String>,
    pub(crate) cs: Option<String>,
    pub(crate) ms: Option<String>,
    pub(crate) as_stage: Option<String>,
    pub(crate) replace_hit: bool,
    pub(crate) replace_file: Option<String>,
    pub(crate) shader_class: Option<String>,
    pub(crate) state: &'static str, // "ready" | "compiling" | "failed"
}

/// Dictionary entry describing a title/host GPU resource or shadow copy.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ResDictEntry {
    pub(crate) title_addr: u64,
    pub(crate) kind: &'static str, // "tex" | "buf" | "rtv" | "dsv" | "uav"
    pub(crate) fmt: u32,
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) mips: u16,
    pub(crate) pool: &'static str,
    pub(crate) resident: bool,
    pub(crate) only_held: bool,
    pub(crate) unwatched: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct FrameRecord {
    pub(crate) f: u32,
    pub(crate) qpc: u64,
    pub(crate) dt_ms: f64,
    pub(crate) render_wh: [u32; 2],
    pub(crate) out_wh: [u32; 2],
    pub(crate) fg_backend: String,
    pub(crate) fg_gen_each: u32,
    pub(crate) fg_active: bool,
    pub(crate) present_slot: Option<u32>,
    pub(crate) seq_start: u64,
    pub(crate) seq_end: u64,
    pub(crate) seq_bumps: u64,
    pub(crate) buf_seq_bumps: u64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PassBreakCounts {
    pub(crate) barrier: u32,
    pub(crate) copy: u32,
    pub(crate) targets: u32,
    pub(crate) dispatch: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StampProof {
    Unsent,
    Fence(u64),
}

pub(crate) struct StampMeta {
    pub(crate) list_id: u64,
    pub(crate) freq: u64,
    pub(crate) queue: usize,
    pub(crate) recording: Arc<AtomicU64>,
    pub(crate) generation: u64,
    pub(crate) proof: StampProof,
}

impl StampMeta {
    fn proven(&self, finished: u64) -> bool {
        match self.proof {
            StampProof::Unsent => false,
            StampProof::Fence(fence) => finished != u64::MAX && finished >= fence,
        }
    }

    fn still_recorded(&self) -> bool {
        self.recording.load(Ordering::SeqCst) == self.generation
    }

    fn sample(&self, finished: u64, read: impl FnOnce() -> Option<(u64, u64)>) -> Option<f64> {
        if self.freq == 0 || !self.proven(finished) || !self.still_recorded() {
            return None;
        }
        let (t0, t1) = read()?;
        (self.still_recorded() && t1 >= t0)
            .then(|| (t1 - t0) as f64 * 1_000_000.0 / self.freq as f64)
    }
}

fn mark_sent(
    timestamp: &mut StampMeta,
    list_id: u64,
    queue: usize,
    fence: u64,
    frequency: u64,
) -> bool {
    if timestamp.list_id != list_id || timestamp.proof != StampProof::Unsent {
        return false;
    }
    timestamp.queue = queue;
    timestamp.freq = frequency;
    timestamp.proof = StampProof::Fence(fence);
    true
}

/// Lazy GPU timestamp query attached to a closed `HostList` during an armed burst.
pub(crate) struct PendingGpuStamp {
    pub(crate) readback: ID3D12Resource,
    pub(crate) meta: StampMeta,
}

// SAFETY: `ID3D12Resource` COM interface pointer is thread-safe for refcount/Map after fence completion.
unsafe impl Send for PendingGpuStamp {}

#[derive(Clone, Debug)]
pub(crate) struct SubRecord {
    pub(crate) f: u32,
    pub(crate) sub_ord: u64,
    pub(crate) queue: &'static str,
    pub(crate) list_id: u64,
    pub(crate) cpu_prep_us: u64,
    pub(crate) gpu_us: Option<f64>,
    pub(crate) draws: u32,
    pub(crate) dispatches: u32,
    pub(crate) indirects: u32,
    pub(crate) pass_breaks: PassBreakCounts,
    pub(crate) refresh_kb: u64,
    pub(crate) refresh_by_who: BTreeMap<String, u32>,
}

#[derive(Clone, Debug)]
pub(crate) enum OpKind {
    Draw {
        k: &'static str, // "di" | "cs" | "dm" | "ei"
        pso: PsoDictEntry,
        grid: [u32; 3],
        rt: Vec<u64>,
        ds: Option<u64>,
        ind_buf: Option<u64>,
        ind_cnt: u32,
        ind_clamped: bool,
        ind_dropped: bool,
        null_slots: Vec<u32>,
        heap_uavs: Vec<u64>,
    },
    Barrier {
        res_addr: u64,
        sb: u32,
        sa: u32,
        ab: u32,
        aa: u32,
        lb: u32,
        la: u32,
        site: &'static str,
        deep: bool,
    },
    Refresh {
        copy_id: u64,
        off: u64,
        len: u64,
        who: &'static str,
        only_held: bool,
        unwatched: bool,
        overlapped_writer_sub: Option<u64>,
    },
    Invalidate {
        kind: &'static str, // "placed_mip" | "all_ring"
        addr: u64,
        seq_after: u64,
    },
    FgInputs {
        depth: u64,
        mv: u64,
        hudless: u64,
        reactive: bool,
        depth_use_class_before: u32,
        depth_use_class_after: u32,
    },
}

#[derive(Clone, Debug)]
struct RecordedOp {
    f: u32,
    sub_ord: u64,
    seq_in_sub: u32,
    kind: OpKind,
}

#[derive(Clone, Debug)]
struct StagedSnapshot {
    frame: u32,
    sub_ord: u64,
    pso_hash: String,
    kind: &'static str, // "cbv" | "ind"
    slot: u32,
    title_addr: u64,
    bytes: Vec<u8>,
}

/// Summary of automatically detected anomalies across the 4-frame Mini-PIX capture.
#[derive(Clone, Debug, Default)]
pub(crate) struct MiniPixAnomalies {
    pub(crate) draw_dips: Vec<String>,
    pub(crate) indirect_dips: Vec<String>,
    pub(crate) pso_compiling_drops: Vec<String>,
    pub(crate) null_cbv_flips: Vec<String>,
    pub(crate) refresh_after_cull_overlaps: Vec<String>,
    pub(crate) depth_copy_unrestored: Vec<String>,
    pub(crate) seq_invalidation_storms: Vec<String>,
    pub(crate) max_gpu_passes_top10: Vec<(u32, u64, f64, u64)>, // (frame, sub_ord, gpu_us, cpu_prep_us)
    /// PSO hashes or frames implicated in any anomaly (used to filter `gpu/snapshots/`).
    pub(crate) flagged_psos: HashSet<String>,
    pub(crate) flagged_frames: HashSet<u32>,
}

impl MiniPixAnomalies {
    pub(crate) fn any_triggered(&self) -> bool {
        !self.draw_dips.is_empty()
            || !self.indirect_dips.is_empty()
            || !self.pso_compiling_drops.is_empty()
            || !self.null_cbv_flips.is_empty()
            || !self.refresh_after_cull_overlaps.is_empty()
            || !self.depth_copy_unrestored.is_empty()
            || !self.seq_invalidation_storms.is_empty()
    }

    pub(crate) fn summary_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.draw_dips.is_empty() {
            lines.push(format!(
                "DRAW_DIP: {}",
                self.draw_dips
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        if !self.indirect_dips.is_empty() {
            lines.push(format!(
                "INDIRECT_DIP: {}",
                self.indirect_dips
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        if !self.pso_compiling_drops.is_empty() {
            lines.push(format!(
                "PSO_DROP: {}",
                self.pso_compiling_drops
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        if !self.null_cbv_flips.is_empty() {
            lines.push(format!(
                "NULL_CBV_FLIP: {}",
                self.null_cbv_flips
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        if !self.refresh_after_cull_overlaps.is_empty() {
            lines.push(format!(
                "REFRESH_OVERLAP: {}",
                self.refresh_after_cull_overlaps
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        if !self.depth_copy_unrestored.is_empty() {
            lines.push(format!(
                "DEPTH_COPY_UNRESTORED: {}",
                self.depth_copy_unrestored
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        if !self.seq_invalidation_storms.is_empty() {
            lines.push(format!(
                "SEQ_STORM: {}",
                self.seq_invalidation_storms.join("; ")
            ));
        }
        lines
    }
}

/// Finalized Mini-PIX bundle payload handed to `bug_bundle.rs`.
pub(crate) struct MiniPixOutput {
    pub(crate) frame_graph_jsonl: String,
    pub(crate) anomalies: MiniPixAnomalies,
    pub(crate) snapshots: Vec<(String, Vec<u8>)>,
    pub(crate) pass_breaks_json: String,
    pub(crate) frames_captured: u32,
}

#[derive(Default)]
struct Session {
    done: bool,
    last_present: Option<Instant>,
    frame_seq_start: u64,
    frame_buf_seq_start: u64,
    frames: Vec<FrameRecord>,
    subs: Vec<SubRecord>,
    pending_stamps: Vec<(usize, PendingGpuStamp)>, // (sub_index, stamp)
    ops: Vec<RecordedOp>,
    ops_per_frame: [usize; 4],
    resources: HashMap<u64, ResDictEntry>,
    /// Tracks recent heap-UAV writes `(copy_id -> (frame, sub_ord))` for `Step::Refresh` overlap detection.
    recent_uav_writes: HashMap<u64, (u32, u64)>,
    staged_snapshots: Vec<StagedSnapshot>,
    staged_bytes: usize,
    total_pass_breaks: PassBreakCounts,
}

static SESSION: OnceLock<(Mutex<Session>, Condvar)> = OnceLock::new();

fn session_pair() -> &'static (Mutex<Session>, Condvar) {
    SESSION.get_or_init(|| (Mutex::new(Session::default()), Condvar::new()))
}

thread_local! {
    /// Per-thread lock-free op buffer keyed by `list_id`, flushed on `HostList::close()`.
    static TL_LIST_OPS: RefCell<HashMap<u64, Vec<OpKind>>> = RefCell::new(HashMap::new());
}

/// Arms the 4-frame Mini-PIX recorder (called from `bug_bundle::request()`).
#[cold]
#[inline(never)]
pub(crate) fn arm() {
    let (lock, _) = session_pair();
    let mut this_lock = lock.lock().unwrap_or_else(|error| error.into_inner());
    *this_lock = Session::default();
    STAMPS_WAITING.store(0, Ordering::Relaxed);
    this_lock.frame_seq_start = stage::seq();
    this_lock.frame_buf_seq_start = stage::buffer_seq();
    this_lock.last_present = Some(Instant::now());
    CURRENT_FRAME_IDX.store(0, Ordering::Release);
    NEXT_SUB_ORD.store(1, Ordering::Release);
    ACTIVE.store(true, Ordering::Release);
}

/// Disarms Mini-PIX immediately (e.g., watchdog timeout or abort).
#[cold]
#[inline(never)]
pub(crate) fn disarm() {
    ACTIVE.store(false, Ordering::Release);
    let (lock, cv) = session_pair();
    let mut this_lock = lock.lock().unwrap_or_else(|error| error.into_inner());
    this_lock.done = true;
    cv.notify_all();
}

/// Records an operation into the current thread's lock-free list buffer.
#[inline]
pub(crate) fn push_list_op(list_id: u64, operation_kind: OpKind) {
    if !active() {
        return;
    }
    TL_LIST_OPS.with(|mapping| {
        let mut mapping = mapping.borrow_mut();
        let vec = mapping.entry(list_id).or_default();
        if vec.len() < 4096 {
            vec.push(operation_kind);
        }
    });
}

/// Records a global/off-list event (e.g., `stage::invalidate` / `placed_mip_changed` or `Step::Refresh`).
#[cold]
#[inline(never)]
pub(crate) fn record_global_op(sub_ord: u64, mut operation_kind: OpKind) {
    if !active() {
        return;
    }
    let call_result = current_frame_index();
    if call_result >= MINI_PIX_FRAMES {
        return;
    }
    let (lock, _) = session_pair();
    let mut this_lock = lock.lock().unwrap_or_else(|error| error.into_inner());
    let fi = call_result as usize;
    if this_lock.ops_per_frame[fi] >= MAX_OPS_PER_FRAME {
        return;
    }
    if let OpKind::Refresh {
        copy_id,
        ref mut overlapped_writer_sub,
        ..
    } = operation_kind
    {
        if let Some(&(wf, ws)) = this_lock.recent_uav_writes.get(&copy_id)
            && wf == call_result
        {
            *overlapped_writer_sub = Some(ws);
        }
    }
    let sequence_in_sub = this_lock.ops_per_frame[fi] as u32;
    this_lock.ops_per_frame[fi] += 1;
    this_lock.ops.push(RecordedOp {
        f: call_result,
        sub_ord,
        seq_in_sub: sequence_in_sub,
        kind: operation_kind,
    });
}

/// Registers resource metadata in the Mini-PIX dictionary (only when `active()`).
#[cold]
#[inline(never)]
pub(crate) fn note_resource(resource_dict_entry: ResDictEntry) {
    if !active() {
        return;
    }
    let (lock, _) = session_pair();
    let mut this_lock = lock.lock().unwrap_or_else(|error| error.into_inner());
    if this_lock.resources.len() < 16_384 {
        this_lock
            .resources
            .entry(resource_dict_entry.title_addr)
            .or_insert(resource_dict_entry);
    }
}

/// Opportunistically stages a small CBV (<=4 KB) or indirect arg buffer (<=64 KB) slice
/// during an armed burst; only emitted into `gpu/snapshots/` if an anomaly triggers.
#[cold]
#[inline(never)]
pub(crate) fn stage_buffer_snapshot(
    sub_ord: u64,
    pipeline_state_hash: String,
    category: &'static str,
    slot: u32,
    title_address: u64,
    raw_bytes: &[u8],
) {
    if !active() || raw_bytes.is_empty() {
        return;
    }
    let call_result = current_frame_index();
    if call_result >= MINI_PIX_FRAMES {
        return;
    }
    let limit = if category == "ind" {
        MAX_INDIRECT_SNAPSHOT_BYTES
    } else {
        MAX_CBV_SNAPSHOT_BYTES
    };
    let slice = &raw_bytes[..raw_bytes.len().min(limit)];
    let (lock, _) = session_pair();
    let mut this_lock = lock.lock().unwrap_or_else(|error| error.into_inner());
    if this_lock.staged_bytes + slice.len() > MAX_STAGED_SNAPSHOT_BYTES {
        return;
    }
    this_lock.staged_bytes += slice.len();
    this_lock.staged_snapshots.push(StagedSnapshot {
        frame: call_result,
        sub_ord,
        pso_hash: pipeline_state_hash,
        kind: category,
        slot,
        title_addr: title_address,
        bytes: slice.to_vec(),
    });
}

/// Flushes a closed `HostList`'s thread-local operations + metadata + optional lazy GPU timestamp.
#[cold]
#[inline(never)]
pub(crate) fn flush_list(
    list_id: u64,
    queue: &'static str,
    cpu_prep_us: u64,
    timestamp: Option<PendingGpuStamp>,
) -> u64 {
    let operations = TL_LIST_OPS
        .with(|mapping| mapping.borrow_mut().remove(&list_id))
        .unwrap_or_default();
    if !active() && operations.is_empty() {
        return 0;
    }
    let call_result = current_frame_index();
    if call_result >= MINI_PIX_FRAMES {
        return 0;
    }
    let sub_ord = NEXT_SUB_ORD.fetch_add(1, Ordering::Relaxed);
    let mut draws = 0u32;
    let mut dispatches = 0u32;
    let mut indirects = 0u32;
    let mut pass_breaks = PassBreakCounts::default();
    let mut refresh_bytes = 0u64;
    let mut refresh_by_who: BTreeMap<String, u32> = BTreeMap::new();

    let (lock, _) = session_pair();
    let mut this_lock = lock.lock().unwrap_or_else(|error| error.into_inner());
    let fi = call_result as usize;

    for (index, mut operation) in operations.into_iter().enumerate() {
        match &mut operation {
            OpKind::Draw { k, heap_uavs, .. } => match *k {
                "cs" => {
                    dispatches += 1;
                    pass_breaks.dispatch += 1;
                    for &cid in heap_uavs.iter() {
                        this_lock
                            .recent_uav_writes
                            .insert(cid, (call_result, sub_ord));
                    }
                }
                "ei" => {
                    indirects += 1;
                    for &cid in heap_uavs.iter() {
                        this_lock
                            .recent_uav_writes
                            .insert(cid, (call_result, sub_ord));
                    }
                }
                _ => {
                    draws += 1;
                }
            },
            OpKind::Barrier { .. } => {
                pass_breaks.barrier += 1;
            }
            OpKind::Refresh {
                copy_id,
                len: length,
                who,
                overlapped_writer_sub,
                ..
            } => {
                pass_breaks.copy += 1;
                refresh_bytes += *length;
                *refresh_by_who.entry((*who).to_owned()).or_insert(0) += 1;
                if let Some(&(wf, ws)) = this_lock.recent_uav_writes.get(copy_id)
                    && wf == call_result
                {
                    *overlapped_writer_sub = Some(ws);
                }
            }
            OpKind::Invalidate { .. } | OpKind::FgInputs { .. } => {}
        }
        if this_lock.ops_per_frame[fi] < MAX_OPS_PER_FRAME {
            this_lock.ops_per_frame[fi] += 1;
            this_lock.ops.push(RecordedOp {
                f: call_result,
                sub_ord,
                seq_in_sub: index as u32,
                kind: operation,
            });
        }
    }

    this_lock.total_pass_breaks.barrier += pass_breaks.barrier;
    this_lock.total_pass_breaks.copy += pass_breaks.copy;
    this_lock.total_pass_breaks.targets += pass_breaks.targets;
    this_lock.total_pass_breaks.dispatch += pass_breaks.dispatch;

    let sub_index = this_lock.subs.len();
    this_lock.subs.push(SubRecord {
        f: call_result,
        sub_ord,
        queue,
        list_id,
        cpu_prep_us,
        gpu_us: None,
        draws,
        dispatches,
        indirects,
        pass_breaks,
        refresh_kb: refresh_bytes / 1024,
        refresh_by_who,
    });
    if let Some(current_state) = timestamp {
        this_lock.pending_stamps.push((sub_index, current_state));
        STAMPS_WAITING.fetch_add(1, Ordering::Relaxed);
    }
    sub_ord
}

pub(crate) fn stamps_waiting() -> bool {
    STAMPS_WAITING.load(Ordering::Relaxed) != 0
}

#[cold]
#[inline(never)]
pub(crate) fn stamp_sent(identifier: u64, fence: QueueFence) {
    let (lock, _) = session_pair();
    let mut this_lock = lock.lock().unwrap_or_else(|error| error.into_inner());
    let freq = host::capture_timestamp_freq(fence.queue);
    let Session {
        pending_stamps,
        subs,
        ..
    } = &mut *this_lock;
    for (index, timestamp) in pending_stamps {
        if mark_sent(
            &mut timestamp.meta,
            identifier,
            fence.queue,
            fence.value,
            freq,
        ) {
            subs[*index].queue = if fence.queue == GRAPHICS {
                "graphics"
            } else {
                "compute"
            };
        }
    }
}

#[inline]
pub(crate) fn list_reopened(list_id: u64) {
    if STAMPS_WAITING.load(Ordering::Relaxed) != 0 {
        take_reopened(list_id);
    }
}

#[cold]
#[inline(never)]
fn take_reopened(list_id: u64) {
    let (lock, _) = session_pair();
    let mut this_lock = lock.lock().unwrap_or_else(|error| error.into_inner());
    let mut i = 0;
    while i < this_lock.pending_stamps.len() {
        if this_lock.pending_stamps[i].1.meta.list_id != list_id {
            i += 1;
            continue;
        }
        let (sub_index, timestamp) = this_lock.pending_stamps.swap_remove(i);
        STAMPS_WAITING.fetch_sub(1, Ordering::Relaxed);
        if let Some(micros) = timestamp
            .meta
            .sample(host::capture_completed(timestamp.meta.queue), || {
                read_stamp_pair(&timestamp.readback)
            })
            && let Some(sub) = this_lock.subs.get_mut(sub_index)
        {
            sub.gpu_us = Some(micros);
        }
    }
}

/// Called once per present at the frame boundary while `active()` is true.
#[cold]
#[inline(never)]
pub(crate) fn on_present(
    qpc: u64,
    render_wh: [u32; 2],
    out_wh: [u32; 2],
    fg_backend: String,
    fg_gen_each: u32,
    fg_active: bool,
    present_slot: Option<u32>,
) {
    if !active() {
        return;
    }
    let (lock, cv) = session_pair();
    let mut this_lock = lock.lock().unwrap_or_else(|error| error.into_inner());
    if this_lock.done {
        ACTIVE.store(false, Ordering::Release);
        return;
    }
    let load_result = CURRENT_FRAME_IDX.load(Ordering::Relaxed);
    let current_time = Instant::now();
    let dt_millis = this_lock
        .last_present
        .replace(current_time)
        .map_or(0.0, |previous| {
            current_time.duration_since(previous).as_secs_f64() * 1000.0
        });
    let sequence_end = stage::seq();
    let buffer_sequence_end = stage::buffer_seq();
    let sequence_start = this_lock.frame_seq_start;
    let buffer_sequence_start = this_lock.frame_buf_seq_start;
    this_lock.frame_seq_start = sequence_end;
    this_lock.frame_buf_seq_start = buffer_sequence_end;

    this_lock.frames.push(FrameRecord {
        f: load_result,
        qpc,
        dt_ms: dt_millis,
        render_wh,
        out_wh,
        fg_backend,
        fg_gen_each,
        fg_active,
        present_slot,
        seq_start: sequence_start,
        seq_end: sequence_end,
        seq_bumps: sequence_end.saturating_sub(sequence_start),
        buf_seq_bumps: buffer_sequence_end.saturating_sub(buffer_sequence_start),
    });

    let following = load_result + 1;
    CURRENT_FRAME_IDX.store(following, Ordering::Release);
    if following >= MINI_PIX_FRAMES {
        ACTIVE.store(false, Ordering::Release);
        this_lock.done = true;
        cv.notify_all();
    }
}

/// Waits up to `timeout` for the 4-frame Mini-PIX window to finish, resolves lazy GPU timestamps,
/// runs cross-frame anomaly detection, and serializes `gpu/frame_graph.jsonl` + optional snapshots.
pub(crate) fn wait_and_finalize(
    timeout: Duration,
    burst_flicker_frames: &[usize],
) -> MiniPixOutput {
    let (lock, cv) = session_pair();
    let mut this_lock = lock.lock().unwrap_or_else(|error| error.into_inner());
    let deadline = Instant::now() + timeout;
    while !this_lock.done && ACTIVE.load(Ordering::Acquire) {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            ACTIVE.store(false, Ordering::Release);
            this_lock.done = true;
            break;
        }
        let (lock_guard, _) = cv
            .wait_timeout(this_lock, rem)
            .unwrap_or_else(|error| error.into_inner());
        this_lock = lock_guard;
    }
    let claimed = mem::take(&mut *this_lock);
    STAMPS_WAITING.store(0, Ordering::Relaxed);
    drop(this_lock);

    // Resolve lazy GPU timestamps asynchronously (non-blocking wait up to 250 ms for in-flight lists).
    let mut subs = claimed.subs;
    resolve_gpu_stamps(&mut subs, claimed.pending_stamps);

    build_output(
        claimed.frames,
        subs,
        claimed.ops,
        claimed.resources,
        claimed.staged_snapshots,
        claimed.total_pass_breaks,
        burst_flicker_frames,
    )
}

fn resolve_gpu_stamps(subs: &mut [SubRecord], waiting: Vec<(usize, PendingGpuStamp)>) {
    if waiting.is_empty() {
        return;
    }
    let deadline = Instant::now() + Duration::from_millis(250);
    for (sub_index, timestamp) in waiting {
        if let StampProof::Fence(fence) = timestamp.meta.proof {
            while host::capture_completed(timestamp.meta.queue) < fence && Instant::now() < deadline
            {
                thread::sleep(Duration::from_millis(1));
            }
        }
        if let Some(micros) = timestamp
            .meta
            .sample(host::capture_completed(timestamp.meta.queue), || {
                read_stamp_pair(&timestamp.readback)
            })
            && let Some(sub) = subs.get_mut(sub_index)
        {
            sub.gpu_us = Some(micros);
        }
    }
}

fn read_stamp_pair(readback: &ID3D12Resource) -> Option<(u64, u64)> {
    let mut payload = ptr::null_mut();
    let displacement = STAMPS as usize * 8;
    let span = D3D12_RANGE {
        Begin: displacement,
        End: displacement + 16,
    };
    // SAFETY: readback buffer resolved by the finished command list with 2 u64 timestamps.
    unsafe {
        if readback.Map(0, Some(&span), Some(&mut payload)).is_ok() {
            let from_raw_parts_result =
                slice::from_raw_parts(payload.cast::<u8>().add(displacement).cast::<u64>(), 2);
            let output = (from_raw_parts_result[0], from_raw_parts_result[1]);
            readback.Unmap(0, None);
            Some(output)
        } else {
            None
        }
    }
}

fn build_output(
    frames: Vec<FrameRecord>,
    subs: Vec<SubRecord>,
    operations: Vec<RecordedOp>,
    resources: HashMap<u64, ResDictEntry>,
    staged_snapshots: Vec<StagedSnapshot>,
    total_pass_breaks: PassBreakCounts,
    burst_flicker_frames: &[usize],
) -> MiniPixOutput {
    // 1. Build deduplicated dictionaries for PSOs and resources.
    let mut pipeline_state_ids: HashMap<PsoDictEntry, u32> = HashMap::new();
    let mut pipeline_state_list: Vec<PsoDictEntry> = Vec::new();
    let mut get_pipeline_state_id = |record: &PsoDictEntry| -> u32 {
        if let Some(&pipeline_state_id) = pipeline_state_ids.get(record) {
            return pipeline_state_id;
        }
        let identifier = pipeline_state_list.len() as u32;
        pipeline_state_list.push(record.clone());
        pipeline_state_ids.insert(record.clone(), identifier);
        identifier
    };

    let mut resource_ids: HashMap<u64, u32> = HashMap::new();
    let mut resource_list: Vec<ResDictEntry> = Vec::new();
    let mut get_resource_id = |address: u64, category: &'static str| -> u32 {
        if let Some(&resource_id) = resource_ids.get(&address) {
            return resource_id;
        }
        let identifier = resource_list.len() as u32;
        let record = resources.get(&address).cloned().unwrap_or(ResDictEntry {
            title_addr: address,
            kind: category,
            fmt: 0,
            w: 0,
            h: 0,
            mips: 0,
            pool: "unknown",
            resident: true,
            only_held: false,
            unwatched: false,
        });
        resource_list.push(record);
        resource_ids.insert(address, identifier);
        identifier
    };

    // Pre-populate dictionaries from all ops.
    let mut operation_pso_ids: Vec<Option<u32>> = Vec::with_capacity(operations.len());
    for operation in &operations {
        match &operation.kind {
            OpKind::Draw {
                pso: pipeline_state,
                rt,
                ds,
                ind_buf: ind_buffer,
                ..
            } => {
                let pid = get_pipeline_state_id(pipeline_state);
                for &item in rt {
                    let _ = get_resource_id(item, "rtv");
                }
                if let Some(d) = *ds {
                    let _ = get_resource_id(d, "dsv");
                }
                if let Some(ib) = *ind_buffer {
                    let _ = get_resource_id(ib, "buf");
                }
                operation_pso_ids.push(Some(pid));
            }
            OpKind::Barrier {
                res_addr: resource_address,
                ..
            } => {
                let _ = get_resource_id(*resource_address, "tex");
                operation_pso_ids.push(None);
            }
            OpKind::FgInputs {
                depth, mv, hudless, ..
            } => {
                if *depth != 0 {
                    let _ = get_resource_id(*depth, "tex");
                }
                if *mv != 0 {
                    let _ = get_resource_id(*mv, "tex");
                }
                if *hudless != 0 {
                    let _ = get_resource_id(*hudless, "tex");
                }
                operation_pso_ids.push(None);
            }
            _ => operation_pso_ids.push(None),
        }
    }

    // 2. Cross-frame anomaly detection (ported from wt-flicker-flight-recorder + Mini-PIX spec).
    let anomalies = detect_anomalies(
        &frames,
        &subs,
        &operations,
        &operation_pso_ids,
        &pipeline_state_list,
        burst_flicker_frames,
    );

    // 3. Serialize dictionary-compressed JSONL (`gpu/frame_graph.jsonl`).
    let mut jsonl = String::with_capacity(32 * 1024);

    // Line 1: "t":"dict"
    let _ = write!(jsonl, "{{\"t\":\"dict\",\"psos\":[");
    for (index, p) in pipeline_state_list.iter().enumerate() {
        if index > 0 {
            jsonl.push(',');
        }
        let _ = write!(
            jsonl,
            "{{\"id\":{index},\"hash_128\":\"{}\"",
            json_escape(&p.hash_128)
        );
        if let Some(v) = &p.vs {
            let _ = write!(jsonl, ",\"vs\":\"{}\"", json_escape(v));
        }
        if let Some(v) = &p.ps {
            let _ = write!(jsonl, ",\"ps\":\"{}\"", json_escape(v));
        }
        if let Some(v) = &p.cs {
            let _ = write!(jsonl, ",\"cs\":\"{}\"", json_escape(v));
        }
        if let Some(millis) = &p.ms {
            let _ = write!(jsonl, ",\"ms\":\"{}\"", json_escape(millis));
        }
        if let Some(this_as_stage) = &p.as_stage {
            let _ = write!(jsonl, ",\"as\":\"{}\"", json_escape(this_as_stage));
        }
        let _ = write!(jsonl, ",\"replace_hit\":{}", p.replace_hit);
        if let Some(this_replace_file) = &p.replace_file {
            let _ = write!(
                jsonl,
                ",\"replace_file\":\"{}\"",
                json_escape(this_replace_file)
            );
        }
        if let Some(this_shader_class) = &p.shader_class {
            let _ = write!(
                jsonl,
                ",\"shader_class\":\"{}\"",
                json_escape(this_shader_class)
            );
        }
        let _ = write!(jsonl, ",\"state\":\"{}\"}}", p.state);
    }
    let _ = write!(jsonl, "],\"res\":[");
    for (index, r) in resource_list.iter().enumerate() {
        if index > 0 {
            jsonl.push(',');
        }
        let _ = write!(
            jsonl,
            "{{\"id\":{index},\"title_addr\":\"0x{:x}\",\"kind\":\"{}\",\"fmt\":{},\"w\":{},\"h\":{},\"mips\":{},\"pool\":\"{}\",\"resident\":{},\"only_held\":{},\"unwatched\":{}}}",
            r.title_addr,
            r.kind,
            r.fmt,
            r.w,
            r.h,
            r.mips,
            r.pool,
            r.resident,
            r.only_held,
            r.unwatched
        );
    }
    let _ = writeln!(jsonl, "]}}");

    // Frame header lines ("t":"frame")
    for fr in &frames {
        let slot_text = fr.present_slot.map_or_else(
            || "null".to_owned(),
            |this_present_slot| this_present_slot.to_string(),
        );
        let _ = writeln!(
            jsonl,
            "{{\"t\":\"frame\",\"f\":{},\"qpc\":{},\"dt_ms\":{:.3},\"render_wh\":[{},{}],\"out_wh\":[{},{}],\"fg_backend\":\"{}\",\"fg_gen_each\":{},\"fg_active\":{},\"present_slot\":{slot_text},\"seq_start\":{},\"seq_end\":{},\"seq_bumps\":{},\"buf_seq_bumps\":{}}}",
            fr.f,
            fr.qpc,
            fr.dt_ms,
            fr.render_wh[0],
            fr.render_wh[1],
            fr.out_wh[0],
            fr.out_wh[1],
            json_escape(&fr.fg_backend),
            fr.fg_gen_each,
            fr.fg_active,
            fr.seq_start,
            fr.seq_end,
            fr.seq_bumps,
            fr.buf_seq_bumps,
        );
    }

    // Submission / pass lines ("t":"sub")
    for sub in &subs {
        let gpu_text = sub
            .gpu_us
            .map_or_else(|| "null".to_owned(), |micros| format!("{micros:.2}"));
        let _ = write!(
            jsonl,
            "{{\"t\":\"sub\",\"f\":{},\"sub_ord\":{},\"queue\":\"{}\",\"list_id\":{},\"cpu_prep_us\":{},\"gpu_us\":{gpu_text},\"draws\":{},\"dispatches\":{},\"indirects\":{},\"pass_breaks\":{{\"barrier\":{},\"copy\":{},\"targets\":{},\"dispatch\":{}}},\"refresh_kb\":{},\"refresh_by_who\":{{",
            sub.f,
            sub.sub_ord,
            sub.queue,
            sub.list_id,
            sub.cpu_prep_us,
            sub.draws,
            sub.dispatches,
            sub.indirects,
            sub.pass_breaks.barrier,
            sub.pass_breaks.copy,
            sub.pass_breaks.targets,
            sub.pass_breaks.dispatch,
            sub.refresh_kb,
        );
        for (index, (who, total)) in sub.refresh_by_who.iter().enumerate() {
            if index > 0 {
                jsonl.push(',');
            }
            let _ = write!(jsonl, "\"{}\":{total}", json_escape(who));
        }
        let _ = writeln!(jsonl, "}}}}");
    }

    // Compact op stream ("t":"op")
    for (index, operation) in operations.iter().enumerate() {
        match &operation.kind {
            OpKind::Draw {
                k,
                grid,
                rt,
                ds,
                ind_buf: ind_buffer,
                ind_cnt: ind_count,
                ind_clamped,
                ind_dropped,
                null_slots,
                heap_uavs,
                ..
            } => {
                let pid = operation_pso_ids[index].unwrap_or(0);
                let _ = write!(
                    jsonl,
                    "{{\"t\":\"op\",\"f\":{},\"s\":{},\"i\":{},\"k\":\"{k}\",\"p\":{pid},\"g\":[{},{},{}]",
                    operation.f, operation.sub_ord, operation.seq_in_sub, grid[0], grid[1], grid[2]
                );
                if !rt.is_empty() {
                    jsonl.push_str(",\"rt\":[");
                    for (this_index, r) in rt.iter().enumerate() {
                        if this_index > 0 {
                            jsonl.push(',');
                        }
                        let _ = write!(jsonl, "{}", resource_ids.get(r).copied().unwrap_or(0));
                    }
                    jsonl.push(']');
                }
                if let Some(d) = ds {
                    let _ = write!(
                        jsonl,
                        ",\"ds\":{}",
                        resource_ids.get(d).copied().unwrap_or(0)
                    );
                }
                if let Some(ib) = ind_buffer {
                    let _ = write!(
                        jsonl,
                        ",\"ind_buf\":{},\"ind_cnt\":{ind_count},\"ind_clamped\":{ind_clamped},\"ind_dropped\":{ind_dropped}",
                        resource_ids.get(ib).copied().unwrap_or(0)
                    );
                }
                if !null_slots.is_empty() {
                    jsonl.push_str(",\"null_slots\":[");
                    for (this_index, null_slot) in null_slots.iter().enumerate() {
                        if this_index > 0 {
                            jsonl.push(',');
                        }
                        let _ = write!(jsonl, "{null_slot}");
                    }
                    jsonl.push(']');
                }
                if !heap_uavs.is_empty() {
                    jsonl.push_str(",\"heap_uavs\":[");
                    for (this_index, cid) in heap_uavs.iter().enumerate() {
                        if this_index > 0 {
                            jsonl.push(',');
                        }
                        let _ = write!(jsonl, "{cid}");
                    }
                    jsonl.push(']');
                }
                let _ = writeln!(jsonl, "}}");
            }
            OpKind::Barrier {
                res_addr: resource_address,
                sb,
                sa,
                ab,
                aa,
                lb,
                la,
                site,
                deep,
            } => {
                let rid = resource_ids.get(resource_address).copied().unwrap_or(0);
                let _ = writeln!(
                    jsonl,
                    "{{\"t\":\"op\",\"f\":{},\"s\":{},\"i\":{},\"k\":\"bar\",\"res\":{rid},\"sb\":{sb},\"sa\":{sa},\"ab\":{ab},\"aa\":{aa},\"lb\":{lb},\"la\":{la},\"site\":\"{site}\",\"deep\":{deep}}}",
                    operation.f, operation.sub_ord, operation.seq_in_sub
                );
            }
            OpKind::Refresh {
                copy_id,
                off,
                len: length,
                who,
                only_held,
                unwatched,
                overlapped_writer_sub,
            } => {
                let ov = overlapped_writer_sub
                    .map_or_else(|| "null".to_owned(), |value| value.to_string());
                let _ = writeln!(
                    jsonl,
                    "{{\"t\":\"op\",\"f\":{},\"s\":{},\"i\":{},\"k\":\"ref\",\"copy\":{copy_id},\"off\":{off},\"len\":{length},\"who\":\"{who}\",\"only_held\":{only_held},\"unwatched\":{unwatched},\"overlapped_writer_sub\":{ov}}}",
                    operation.f, operation.sub_ord, operation.seq_in_sub
                );
            }
            OpKind::Invalidate {
                kind: category,
                addr: address,
                seq_after: sequence_after,
            } => {
                let _ = writeln!(
                    jsonl,
                    "{{\"t\":\"op\",\"f\":{},\"s\":{},\"i\":{},\"k\":\"inv\",\"kind\":\"{category}\",\"addr\":\"0x{address:x}\",\"seq_after\":{sequence_after}}}",
                    operation.f, operation.sub_ord, operation.seq_in_sub
                );
            }
            OpKind::FgInputs {
                depth,
                mv,
                hudless,
                reactive,
                depth_use_class_before,
                depth_use_class_after,
            } => {
                let d_id = resource_ids.get(depth).copied().unwrap_or(0);
                let mv_id = resource_ids.get(mv).copied().unwrap_or(0);
                let h_id = resource_ids.get(hudless).copied().unwrap_or(0);
                let _ = writeln!(
                    jsonl,
                    "{{\"t\":\"op\",\"f\":{},\"s\":{},\"i\":{},\"k\":\"fg_in\",\"depth\":{d_id},\"mv\":{mv_id},\"hudless\":{h_id},\"reactive\":{reactive},\"depth_use_class_before\":{depth_use_class_before},\"depth_use_class_after\":{depth_use_class_after}}}",
                    operation.f, operation.sub_ord, operation.seq_in_sub
                );
            }
        }
    }

    // Final line: "t":"anom"
    let _ = write!(jsonl, "{{\"t\":\"anom\"");
    write_str_array(&mut jsonl, "draw_dips", &anomalies.draw_dips);
    write_str_array(&mut jsonl, "indirect_dips", &anomalies.indirect_dips);
    write_str_array(
        &mut jsonl,
        "pso_compiling_drops",
        &anomalies.pso_compiling_drops,
    );
    write_str_array(&mut jsonl, "null_cbv_flips", &anomalies.null_cbv_flips);
    write_str_array(
        &mut jsonl,
        "refresh_after_cull_overlaps",
        &anomalies.refresh_after_cull_overlaps,
    );
    write_str_array(
        &mut jsonl,
        "depth_copy_unrestored",
        &anomalies.depth_copy_unrestored,
    );
    write_str_array(
        &mut jsonl,
        "seq_invalidation_storms",
        &anomalies.seq_invalidation_storms,
    );
    jsonl.push_str(",\"max_gpu_passes_top10\":[");
    for (index, (f, s, g, c)) in anomalies.max_gpu_passes_top10.iter().enumerate() {
        if index > 0 {
            jsonl.push(',');
        }
        let _ = write!(
            jsonl,
            "{{\"f\":{f},\"sub_ord\":{s},\"gpu_us\":{g:.2},\"cpu_prep_us\":{c}}}"
        );
    }
    let _ = writeln!(jsonl, "]}}");

    // 4. Auto-triggered offending-pass small-buffer snapshots (`gpu/snapshots/`), capped <= 6 MiB.
    let snapshots =
        collect_triggered_snapshots(&staged_snapshots, &anomalies, burst_flicker_frames);

    let pass_breaks_json = format!(
        "{{\"barrier\": {}, \"copy\": {}, \"targets\": {}, \"dispatch\": {}}}",
        total_pass_breaks.barrier,
        total_pass_breaks.copy,
        total_pass_breaks.targets,
        total_pass_breaks.dispatch
    );

    MiniPixOutput {
        frame_graph_jsonl: jsonl,
        anomalies,
        snapshots,
        pass_breaks_json,
        frames_captured: frames.len() as u32,
    }
}

#[derive(Debug, PartialEq)]
struct AutoDumpConfig {
    out_dir: PathBuf,
    after_s: f64,
    min_draws: u32,
}

fn auto_dump_config(
    folder: Option<String>,
    after_s: Option<String>,
    minimum_draws: Option<String>,
) -> Option<AutoDumpConfig> {
    let folder = folder.filter(|this_folder| !this_folder.trim().is_empty())?;
    Some(AutoDumpConfig {
        out_dir: PathBuf::from(folder.trim()),
        after_s: after_s
            .and_then(|this_after_s| this_after_s.trim().parse().ok())
            .filter(|item: &f64| item.is_finite() && *item >= 0.0)
            .unwrap_or(28.0),
        min_draws: minimum_draws
            .and_then(|this_minimum_draws| this_minimum_draws.trim().parse().ok())
            .unwrap_or(500),
    })
}

#[inline]
pub(crate) fn poll_auto_dump() {
    let current_state = AUTO_DUMP_STATE.load(Ordering::Relaxed);
    if current_state != 1 && current_state != 3 {
        poll_auto_dump_waiting();
    }
}

#[cold]
#[inline(never)]
fn poll_auto_dump_waiting() {
    let drawn = draw::drawn();
    let config = AUTO_DUMP.get_or_init(|| {
        AUTO_DUMP_DRAWN.store(drawn, Ordering::Relaxed);
        let variable = |lookup_key| env::var(lookup_key).ok();
        auto_dump_config(
            variable("VELO_MINI_PIX_DUMP"),
            variable("VELO_MINI_PIX_AFTER_S"),
            variable("VELO_MINI_PIX_MIN_DRAWS"),
        )
    });
    let Some(cfg) = config else {
        AUTO_DUMP_STATE.store(1, Ordering::Relaxed);
        return;
    };
    let bursts = BURSTS.get_or_init(|| {
        let variable = |lookup_key| env::var(lookup_key).ok();
        burst_config(
            variable("VELO_MINI_PIX_EVERY_S"),
            variable("VELO_MINI_PIX_MAX_DUMPS"),
            variable("VELO_MINI_PIX_ON_ANOMALY"),
            variable("VELO_MINI_PIX_COOLDOWN_S"),
        )
    });
    let _ = AUTO_DUMP_STATE.compare_exchange(0, 2, Ordering::AcqRel, Ordering::Relaxed);
    let draws = drawn.saturating_sub(AUTO_DUMP_DRAWN.swap(drawn, Ordering::Relaxed));
    let in_world = draws >= u64::from(cfg.min_draws);
    if in_world {
        IN_WORLD_SINCE.get_or_init(Instant::now);
    }
    if let Some(bursts) = bursts {
        if in_world {
            poll_bursts(cfg, bursts, draws);
        }
        return;
    }
    let due = IN_WORLD_SINCE
        .get()
        .is_some_and(|since| since.elapsed().as_secs_f64() >= cfg.after_s);
    if !due
        || active()
        || AUTO_DUMP_STATE
            .compare_exchange(2, 3, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    arm();
    tracing::info!(dir = %cfg.out_dir.display(), after_s = cfg.after_s, "Mini-PIX auto-dump armed (VELO_MINI_PIX_DUMP)");
    if let Err(e) = Builder::new()
        .name("velo-minipix-dump".into())
        .spawn(move || write_auto_dump(cfg))
    {
        disarm();
        tracing::warn!(error = %e, "Mini-PIX auto-dump: no thread for it");
    }
}

fn write_auto_dump(config: &AutoDumpConfig) {
    let out = wait_and_finalize(Duration::from_secs(4), &[]);
    let dir = &config.out_dir;
    let stored = fs::create_dir_all(dir)
        .and_then(|()| fs::write(dir.join("frame_graph.jsonl"), &out.frame_graph_jsonl))
        .and_then(|()| fs::write(dir.join("pass_breaks.json"), &out.pass_breaks_json))
        .and_then(|()| fs::write(dir.join("anomalies.json"), anomalies_json(&out)));
    match stored {
        Ok(()) => {
            tracing::info!(dir = %dir.display(), frames = out.frames_captured, "Mini-PIX auto-dump written")
        }
        Err(e) => {
            tracing::warn!(dir = %dir.display(), error = %e, "Mini-PIX auto-dump: not written")
        }
    }
}

#[derive(Debug, PartialEq)]
struct BurstConfig {
    every_s: Option<f64>,
    on_anomaly: bool,
    max_dumps: u32,
    cooldown_s: f64,
}

fn burst_config(
    every_s: Option<String>,
    maximum_dumps: Option<String>,
    on_anomaly: Option<String>,
    cooldown_s: Option<String>,
) -> Option<BurstConfig> {
    let every_s = every_s
        .and_then(|this_every_s| this_every_s.trim().parse().ok())
        .filter(|item: &f64| item.is_finite() && *item > 0.0);
    let on_anomaly = on_anomaly
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"));
    let maximum_dumps = maximum_dumps
        .and_then(|this_maximum_dumps| this_maximum_dumps.trim().parse().ok())
        .filter(|&item: &u32| item > 0);
    if every_s.is_none()
        && !on_anomaly
        && maximum_dumps.is_none_or(|this_maximum_dumps| this_maximum_dumps == 1)
    {
        return None;
    }
    Some(BurstConfig {
        every_s,
        on_anomaly,
        max_dumps: maximum_dumps.unwrap_or(24),
        cooldown_s: cooldown_s
            .and_then(|this_cooldown_s| this_cooldown_s.trim().parse().ok())
            .filter(|item: &f64| item.is_finite() && *item >= 0.0)
            .unwrap_or(15.0),
    })
}

#[derive(Clone, Copy)]
enum Periodic {
    AfterStart,
    At(Instant),
    Off,
}

struct BurstBook {
    armed: u32,
    periodic: Periodic,
    last_anomaly: Option<Instant>,
    pending_anomaly_reason: Option<&'static str>,
}

static BURSTS: OnceLock<Option<BurstConfig>> = OnceLock::new();
static DUMP_WRITING: AtomicBool = AtomicBool::new(false);
static BURST_BOOK: Mutex<BurstBook> = Mutex::new(BurstBook {
    armed: 0,
    periodic: Periodic::AfterStart,
    last_anomaly: None,
    pending_anomaly_reason: None,
});
static BURST_INDEX: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn burst_book() -> MutexGuard<'static, BurstBook> {
    BURST_BOOK.lock().unwrap_or_else(|error| error.into_inner())
}

#[inline]
pub(crate) fn request_anomaly_dump(reason: &'static str) {
    if AUTO_DUMP_STATE.load(Ordering::Relaxed) != 2 {
        return;
    }
    request_anomaly_dump_waiting(reason);
}

#[cold]
#[inline(never)]
fn request_anomaly_dump_waiting(reason: &'static str) {
    let Some(Some(bursts)) = BURSTS.get() else {
        return;
    };
    if !bursts.on_anomaly {
        return;
    }
    let mut book = burst_book();
    let cooled = book
        .last_anomaly
        .is_none_or(|location| location.elapsed().as_secs_f64() >= bursts.cooldown_s);
    if cooled && book.pending_anomaly_reason.is_none() {
        book.pending_anomaly_reason = Some(reason);
    }
}

fn periodic_due(periodic: Periodic, after_s: f64, current_time: Instant) -> bool {
    match periodic {
        Periodic::AfterStart => IN_WORLD_SINCE
            .get()
            .is_some_and(|since| current_time.duration_since(*since).as_secs_f64() >= after_s),
        Periodic::At(location) => current_time >= location,
        Periodic::Off => false,
    }
}

struct BurstMeta {
    index: u32,
    trigger: &'static str,
    unix_ms: u64,
    present_id: u64,
    draws_at_arm: u64,
}

impl BurstMeta {
    fn json(&self, mini_pix_output: &MiniPixOutput) -> String {
        format!(
            "{{\"index\":{},\"trigger\":\"{}\",\"unix_ms\":{},\"present_id\":{},\"draws_at_arm\":{},\"frames_captured\":{},\"any_triggered\":{}}}",
            self.index,
            json_escape(self.trigger),
            self.unix_ms,
            self.present_id,
            self.draws_at_arm,
            mini_pix_output.frames_captured,
            mini_pix_output.anomalies.any_triggered()
        )
    }
}

fn poll_bursts(cfg: &'static AutoDumpConfig, bursts: &BurstConfig, draws: u64) {
    if active() || DUMP_WRITING.load(Ordering::Acquire) {
        return;
    }
    let current_time = Instant::now();
    let mut book = burst_book();
    let trigger = if let Some(reason) = book.pending_anomaly_reason.take() {
        book.last_anomaly = Some(current_time);
        reason
    } else if periodic_due(book.periodic, cfg.after_s, current_time) {
        book.periodic = bursts.every_s.map_or(Periodic::Off, |every_s| {
            Periodic::At(current_time + Duration::from_secs_f64(every_s))
        });
        "periodic"
    } else {
        return;
    };
    let index = book.armed;
    book.armed += 1;
    if book.armed >= bursts.max_dumps
        || (matches!(book.periodic, Periodic::Off) && !bursts.on_anomaly)
    {
        AUTO_DUMP_STATE.store(3, Ordering::Relaxed);
    }
    DUMP_WRITING.store(true, Ordering::Release);
    drop(book);
    let unix_millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| {
            u64::try_from(value.as_millis()).unwrap_or(u64::MAX)
        });
    let metadata = BurstMeta {
        index,
        trigger,
        unix_ms: unix_millis,
        present_id: queue::presented(),
        draws_at_arm: draws,
    };
    arm();
    tracing::info!(dir = %cfg.out_dir.display(), index, trigger, "Mini-PIX burst armed (VELO_MINI_PIX_DUMP)");
    if let Err(e) = Builder::new()
        .name("velo-minipix-dump".into())
        .spawn(move || write_burst(cfg, &metadata))
    {
        disarm();
        DUMP_WRITING.store(false, Ordering::Release);
        tracing::warn!(error = %e, index, "Mini-PIX burst: no thread for it");
    }
}

fn write_burst(config: &AutoDumpConfig, meta: &BurstMeta) {
    let out = wait_and_finalize(Duration::from_secs(4), &[]);
    let burst_dir = config.out_dir.join(format!("burst_{:03}", meta.index));
    let metadata_json = meta.json(&out);
    let stored = fs::create_dir_all(&burst_dir)
        .and_then(|()| fs::write(burst_dir.join("frame_graph.jsonl"), &out.frame_graph_jsonl))
        .and_then(|()| fs::write(burst_dir.join("pass_breaks.json"), &out.pass_breaks_json))
        .and_then(|()| fs::write(burst_dir.join("anomalies.json"), anomalies_json(&out)))
        .and_then(|()| fs::write(burst_dir.join("meta.json"), &metadata_json));
    match stored {
        Ok(()) => {
            write_burst_index(&config.out_dir, metadata_json);
            tracing::info!(
                dir = %burst_dir.display(),
                index = meta.index,
                trigger = meta.trigger,
                frames = out.frames_captured,
                any_triggered = out.anomalies.any_triggered(),
                "Mini-PIX burst written"
            );
        }
        Err(e) => {
            tracing::warn!(dir = %burst_dir.display(), error = %e, "Mini-PIX burst: not written")
        }
    }
    DUMP_WRITING.store(false, Ordering::Release);
}

fn write_burst_index(out_dir: &Path, metadata_json: String) {
    let mut metas = BURST_INDEX
        .lock()
        .unwrap_or_else(|this_error| this_error.into_inner());
    metas.push(metadata_json);
    let staged = out_dir.join("index.json.tmp");
    let stored = fs::write(&staged, burst_index_json(&metas))
        .and_then(|()| fs::rename(&staged, out_dir.join("index.json")));
    if let Err(e) = stored {
        tracing::warn!(dir = %out_dir.display(), error = %e, "Mini-PIX burst index: not written");
    }
}

fn burst_index_json(metas: &[String]) -> String {
    format!(
        "{{\"schema\":\"velo.mini_pix_bursts/1\",\"count\":{},\"bursts\":[{}]}}",
        metas.len(),
        metas.join(",")
    )
}

fn anomalies_json(mini_pix_output: &MiniPixOutput) -> String {
    let this_anomalies = &mini_pix_output.anomalies;
    let mut json = format!(
        "{{\"frames_captured\":{},\"any_triggered\":{},\"max_gpu_passes_top10\":[",
        mini_pix_output.frames_captured,
        this_anomalies.any_triggered()
    );
    for (index, (frame, sub_ord, gpu_us, cpu_prep_us)) in
        this_anomalies.max_gpu_passes_top10.iter().enumerate()
    {
        let sep = if index > 0 { "," } else { "" };
        let _ = write!(
            json,
            "{sep}{{\"frame\":{frame},\"sub_ord\":{sub_ord},\"gpu_us\":{gpu_us:.3},\"cpu_prep_us\":{cpu_prep_us}}}"
        );
    }
    json.push(']');
    let mut flagged_psos: Vec<String> = this_anomalies.flagged_psos.iter().cloned().collect();
    flagged_psos.sort();
    for (lookup_key, items) in [
        ("draw_dips", &this_anomalies.draw_dips),
        ("indirect_dips", &this_anomalies.indirect_dips),
        ("pso_compiling_drops", &this_anomalies.pso_compiling_drops),
        ("null_cbv_flips", &this_anomalies.null_cbv_flips),
        (
            "refresh_after_cull_overlaps",
            &this_anomalies.refresh_after_cull_overlaps,
        ),
        (
            "depth_copy_unrestored",
            &this_anomalies.depth_copy_unrestored,
        ),
        (
            "seq_invalidation_storms",
            &this_anomalies.seq_invalidation_storms,
        ),
        ("flagged_psos", &flagged_psos),
    ] {
        write_str_array(&mut json, lookup_key, items);
    }
    json.push('}');
    json
}

fn write_str_array(contents: &mut String, lookup_key: &str, items: &[String]) {
    let _ = write!(contents, ",\"{lookup_key}\":[");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            contents.push(',');
        }
        let _ = write!(contents, "\"{}\"", json_escape(item));
    }
    contents.push(']');
}

fn detect_anomalies(
    frames: &[FrameRecord],
    subs: &[SubRecord],
    operations: &[RecordedOp],
    operation_pso_ids: &[Option<u32>],
    pipeline_state_list: &[PsoDictEntry],
    burst_flicker_frames: &[usize],
) -> MiniPixAnomalies {
    let mut anom = MiniPixAnomalies::default();
    let number_frames = frames.len().max(1).min(MINI_PIX_FRAMES as usize);

    // Track per-(pso_id, frame) draw & indirect counts and per-(pso_id, slot) null vs non-null across frames.
    let mut draw_counts: HashMap<u32, [u32; 4]> = HashMap::new();
    let mut ind_counts: HashMap<u32, [u32; 4]> = HashMap::new();
    let mut null_slot_seen: HashMap<(u32, u32), [bool; 4]> = HashMap::new();
    let mut pso_seen_frame: HashMap<u32, [bool; 4]> = HashMap::new();
    let mut pso_drops_seen: HashSet<u32> = HashSet::new();

    for (index, operation) in operations.iter().enumerate() {
        let fi = (operation.f as usize).min(3);
        match &operation.kind {
            OpKind::Draw {
                k,
                pso: pipeline_state,
                ind_dropped,
                null_slots,
                ..
            } => {
                let pid = operation_pso_ids[index].unwrap_or(0);
                pso_seen_frame.entry(pid).or_default()[fi] = true;
                if pipeline_state.state != "ready" || *ind_dropped {
                    if pso_drops_seen.insert(pid) {
                        anom.pso_compiling_drops.push(format!(
                            "f{} pso={} state={} ind_dropped={}",
                            operation.f, pipeline_state.hash_128, pipeline_state.state, ind_dropped
                        ));
                        anom.flagged_psos.insert(pipeline_state.hash_128.clone());
                        anom.flagged_frames.insert(operation.f);
                    }
                } else if *k == "ei" {
                    ind_counts.entry(pid).or_default()[fi] += 1;
                } else {
                    draw_counts.entry(pid).or_default()[fi] += 1;
                }
                for &slot in null_slots {
                    null_slot_seen.entry((pid, slot)).or_default()[fi] = true;
                }
            }
            OpKind::Refresh {
                copy_id,
                off,
                len: length,
                who,
                only_held,
                unwatched,
                overlapped_writer_sub,
            } => {
                if let Some(ws) = overlapped_writer_sub
                    && (*only_held || *unwatched)
                {
                    anom.refresh_after_cull_overlaps.push(format!(
                        "f{} sub={} copy={} off={} len={} who={} only_held={} unwatched={} writer_sub={}",
                        operation.f, operation.sub_ord, copy_id, off, length, who, only_held, unwatched, ws
                    ));
                    anom.flagged_frames.insert(operation.f);
                }
            }
            OpKind::FgInputs {
                depth_use_class_before,
                depth_use_class_after,
                ..
            } => {
                if depth_use_class_before != depth_use_class_after
                    && *depth_use_class_after == 0x800
                {
                    anom.depth_copy_unrestored.push(format!(
                        "f{} sub={} depth left in COPY_SOURCE (before={:#x} after={:#x})",
                        operation.f,
                        operation.sub_ord,
                        depth_use_class_before,
                        depth_use_class_after
                    ));
                    anom.flagged_frames.insert(operation.f);
                }
            }
            _ => {}
        }
    }

    // Detect sharp draw dips & indirect dips across captured frames (>=2 frames).
    if number_frames >= 2 {
        for (&pid, counts) in &draw_counts {
            let maximum_c = counts[..number_frames].iter().copied().max().unwrap_or(0);
            let minimum_c = counts[..number_frames].iter().copied().min().unwrap_or(0);
            if maximum_c >= 4 && minimum_c * 2 < maximum_c {
                let pipeline_state = &pipeline_state_list[pid as usize];
                anom.draw_dips.push(format!(
                    "pso={} counts={:?}",
                    pipeline_state.hash_128,
                    &counts[..number_frames]
                ));
                anom.flagged_psos.insert(pipeline_state.hash_128.clone());
                for (index, &c) in counts[..number_frames].iter().enumerate() {
                    if c == minimum_c {
                        anom.flagged_frames.insert(index as u32);
                    }
                }
            }
        }
        for (&pid, counts) in &ind_counts {
            let maximum_c = counts[..number_frames].iter().copied().max().unwrap_or(0);
            let minimum_c = counts[..number_frames].iter().copied().min().unwrap_or(0);
            if maximum_c >= 2 && minimum_c * 2 < maximum_c {
                let pipeline_state = &pipeline_state_list[pid as usize];
                anom.indirect_dips.push(format!(
                    "pso={} counts={:?}",
                    pipeline_state.hash_128,
                    &counts[..number_frames]
                ));
                anom.flagged_psos.insert(pipeline_state.hash_128.clone());
                for (index, &c) in counts[..number_frames].iter().enumerate() {
                    if c == minimum_c {
                        anom.flagged_frames.insert(index as u32);
                    }
                }
            }
        }
        // Null CBV / table slot flip: null on some active frames of this PSO, non-null on others.
        for (&(pid, slot), null_frames) in &null_slot_seen {
            let visited = pso_seen_frame.get(&pid).copied().unwrap_or([false; 4]);
            let had_null = (0..number_frames).any(|index| visited[index] && null_frames[index]);
            let had_valid = (0..number_frames).any(|index| visited[index] && !null_frames[index]);
            if had_null && had_valid {
                let pipeline_state = &pipeline_state_list[pid as usize];
                anom.null_cbv_flips.push(format!(
                    "pso={} slot={} null_frames={:?}",
                    pipeline_state.hash_128,
                    slot,
                    &null_frames[..number_frames]
                ));
                anom.flagged_psos.insert(pipeline_state.hash_128.clone());
                for index in 0..number_frames {
                    if null_frames[index] {
                        anom.flagged_frames.insert(index as u32);
                    }
                }
            }
        }
    }

    // SEQ invalidation storms
    for frame in frames {
        if frame.seq_bumps >= SEQ_STORM_THRESHOLD {
            anom.seq_invalidation_storms.push(format!(
                "f{} seq_bumps={} buf_seq_bumps={}",
                frame.f, frame.seq_bumps, frame.buf_seq_bumps
            ));
            anom.flagged_frames.insert(frame.f);
        }
    }

    for &burst_flicker_frame in burst_flicker_frames {
        if burst_flicker_frame < MINI_PIX_FRAMES as usize {
            anom.flagged_frames.insert(burst_flicker_frame as u32);
        }
    }

    // Top 10 slowest passes by GPU time (falling back to CPU prep time if GPU stamps unavailable).
    let mut ranked: Vec<(u32, u64, f64, u64)> = subs
        .iter()
        .map(|sub| {
            (
                sub.f,
                sub.sub_ord,
                sub.gpu_us.unwrap_or(0.0),
                sub.cpu_prep_us,
            )
        })
        .collect();
    ranked.sort_by(|first, second| {
        second
            .2
            .total_cmp(&first.2)
            .then_with(|| second.3.cmp(&first.3))
            .then_with(|| first.1.cmp(&second.1))
    });
    ranked.truncate(10);
    anom.max_gpu_passes_top10 = ranked;

    anom
}

fn collect_triggered_snapshots(
    staged: &[StagedSnapshot],
    anom: &MiniPixAnomalies,
    burst_flicker_frames: &[usize],
) -> Vec<(String, Vec<u8>)> {
    let triggered = anom.any_triggered() || !burst_flicker_frames.is_empty();
    if !triggered || staged.is_empty() {
        return Vec::new();
    }
    let mut output = Vec::new();
    let mut manifest = String::from("[\n");
    let mut total_bytes = 0usize;
    let mut first = true;

    for snapshot in staged {
        let relevant = anom.flagged_psos.contains(&snapshot.pso_hash)
            || anom.flagged_frames.contains(&snapshot.frame)
            || burst_flicker_frames
                .iter()
                .any(|&burst_flicker_frame| burst_flicker_frame as u32 == snapshot.frame)
            || (anom.flagged_psos.is_empty() && anom.flagged_frames.is_empty());
        if !relevant {
            continue;
        }
        if total_bytes + snapshot.bytes.len() > MAX_EMITTED_SNAPSHOT_BYTES {
            break;
        }
        let short_pipeline_state = &snapshot.pso_hash[..snapshot.pso_hash.len().min(12)];
        let name = format!(
            "gpu/snapshots/f{}_sub{}_p{}_{}_{}.bin",
            snapshot.frame, snapshot.sub_ord, short_pipeline_state, snapshot.kind, snapshot.slot
        );
        if !first {
            manifest.push_str(",\n");
        }
        first = false;
        let _ = write!(
            manifest,
            "  {{\"file\": \"{}\", \"frame\": {}, \"sub_ord\": {}, \"pso\": \"{}\", \"kind\": \"{}\", \"slot\": {}, \"title_addr\": \"0x{:x}\", \"bytes\": {}}}",
            json_escape(&name),
            snapshot.frame,
            snapshot.sub_ord,
            json_escape(&snapshot.pso_hash),
            snapshot.kind,
            snapshot.slot,
            snapshot.title_addr,
            snapshot.bytes.len()
        );
        total_bytes += snapshot.bytes.len();
        output.push((name, snapshot.bytes.clone()));
    }
    if output.is_empty() {
        return Vec::new();
    }
    manifest.push_str("\n]\n");
    output.insert(
        0,
        (
            "gpu/snapshots/manifest.json".to_owned(),
            manifest.into_bytes(),
        ),
    );
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use std::thread;

    fn recording(list_id: u64, counter: &Arc<AtomicU64>) -> StampMeta {
        StampMeta {
            list_id,
            freq: 0,
            queue: 0,
            recording: Arc::clone(counter),
            generation: counter.load(Ordering::SeqCst),
            proof: StampProof::Unsent,
        }
    }

    #[test]
    fn a_timing_sample_is_kept_only_with_proof_its_own_submission_finished() {
        let counter = Arc::new(AtomicU64::new(0));
        let mut first = recording(7, &counter);
        let mut another = recording(8, &Arc::new(AtomicU64::new(0)));
        assert_eq!(
            first.sample(u64::MAX, || Some((100, 400))),
            None,
            "never submitted"
        );
        for timestamp in [&mut first, &mut another] {
            mark_sent(timestamp, 7, 1, 12, 1_000_000);
        }
        assert_eq!(first.queue, 1);
        assert_eq!(first.proof, StampProof::Fence(12));
        assert_eq!(another.proof, StampProof::Unsent);
        assert_eq!(
            first.sample(11, || Some((100, 400))),
            None,
            "flight not finished"
        );
        assert_eq!(first.sample(12, || Some((100, 400))), Some(300.0));

        counter.fetch_add(1, Ordering::SeqCst);
        let mut second = recording(7, &counter);
        for timestamp in [&mut first, &mut second] {
            mark_sent(timestamp, 7, 0, 20, 1_000_000);
        }
        assert_eq!(
            first.proof,
            StampProof::Fence(12),
            "a later submission never re-ties an earlier recording"
        );
        assert_eq!(
            first.sample(u64::MAX, || Some((100, 900))),
            None,
            "the list recorded again over its storage"
        );
        assert_eq!(second.sample(20, || Some((100, 900))), Some(800.0));

        let racing = Arc::clone(&counter);
        assert_eq!(
            second.sample(20, || {
                racing.fetch_add(1, Ordering::SeqCst);
                Some((100, 900))
            }),
            None,
            "a reopen during the read leaves the pair unproven"
        );

        let mut waited = recording(9, &Arc::new(AtomicU64::new(3)));
        mark_sent(&mut waited, 9, 0, 1, 2_000_000);
        assert_eq!(waited.sample(u64::MAX, || Some((0, 4))), None);
        assert_eq!(waited.sample(1, || Some((0, 4))), Some(2.0));
        assert_eq!(waited.sample(1, || Some((5, 5))), Some(0.0));
        assert_eq!(waited.sample(1, || Some((6, 5))), None);
    }

    fn test_pso(digest: &str, contents: Option<&str>, current_state: &'static str) -> PsoDictEntry {
        PsoDictEntry {
            hash_128: digest.to_owned(),
            vs: None,
            ps: None,
            cs: contents.map(str::to_owned),
            ms: None,
            as_stage: None,
            replace_hit: false,
            replace_file: None,
            shader_class: None,
            state: current_state,
        }
    }

    #[test]
    fn dictionary_jsonl_and_draw_dip_plus_refresh_overlap_trigger_snapshots() {
        let frames = vec![
            FrameRecord {
                f: 0,
                qpc: 1000,
                dt_ms: 16.6,
                render_wh: [1920, 1080],
                out_wh: [3840, 2160],
                fg_backend: "skodar".into(),
                fg_gen_each: 1,
                fg_active: true,
                present_slot: Some(0),
                seq_start: 10,
                seq_end: 12,
                seq_bumps: 2,
                buf_seq_bumps: 1,
            },
            FrameRecord {
                f: 1,
                qpc: 2000,
                dt_ms: 16.6,
                render_wh: [1920, 1080],
                out_wh: [3840, 2160],
                fg_backend: "skodar".into(),
                fg_gen_each: 1,
                fg_active: true,
                present_slot: Some(1),
                seq_start: 12,
                seq_end: 90,
                seq_bumps: 78,
                buf_seq_bumps: 4,
            },
        ];
        let subs = vec![
            SubRecord {
                f: 0,
                sub_ord: 1,
                queue: "graphics",
                list_id: 11,
                cpu_prep_us: 320,
                gpu_us: Some(1450.5),
                draws: 6,
                dispatches: 1,
                indirects: 2,
                pass_breaks: PassBreakCounts {
                    barrier: 2,
                    copy: 1,
                    targets: 1,
                    dispatch: 1,
                },
                refresh_kb: 64,
                refresh_by_who: BTreeMap::from([("indirect".into(), 1)]),
            },
            SubRecord {
                f: 1,
                sub_ord: 2,
                queue: "graphics",
                list_id: 12,
                cpu_prep_us: 900,
                gpu_us: Some(4200.0),
                draws: 1,
                dispatches: 1,
                indirects: 0,
                pass_breaks: PassBreakCounts {
                    barrier: 3,
                    copy: 2,
                    targets: 0,
                    dispatch: 1,
                },
                refresh_kb: 128,
                refresh_by_who: BTreeMap::from([("draw".into(), 1)]),
            },
        ];
        let pipeline_state_foliage = test_pso("aaaabbbbccccdddd", None, "ready");
        let pipeline_state_cull = test_pso("55679a0547649d0b", Some("55679a0547649d0b"), "ready");
        let mut operations = Vec::new();
        // Frame 0: 6 draws + 2 indirects of foliage, 1 cull writing heap_uav copy 77.
        operations.push(RecordedOp {
            f: 0,
            sub_ord: 1,
            seq_in_sub: 0,
            kind: OpKind::Draw {
                k: "cs",
                pso: pipeline_state_cull.clone(),
                grid: [16, 1, 1],
                rt: vec![],
                ds: None,
                ind_buf: None,
                ind_cnt: 0,
                ind_clamped: false,
                ind_dropped: false,
                null_slots: vec![],
                heap_uavs: vec![77],
            },
        });
        for index in 0..6 {
            operations.push(RecordedOp {
                f: 0,
                sub_ord: 1,
                seq_in_sub: index + 1,
                kind: OpKind::Draw {
                    k: "di",
                    pso: pipeline_state_foliage.clone(),
                    grid: [1, 1, 1],
                    rt: vec![0x1000],
                    ds: Some(0x2000),
                    ind_buf: None,
                    ind_cnt: 0,
                    ind_clamped: false,
                    ind_dropped: false,
                    null_slots: vec![],
                    heap_uavs: vec![],
                },
            });
        }
        for index in 0..2 {
            operations.push(RecordedOp {
                f: 0,
                sub_ord: 1,
                seq_in_sub: 10 + index,
                kind: OpKind::Draw {
                    k: "ei",
                    pso: pipeline_state_foliage.clone(),
                    grid: [1, 1, 1],
                    rt: vec![],
                    ds: None,
                    ind_buf: Some(0x3000),
                    ind_cnt: 4,
                    ind_clamped: false,
                    ind_dropped: false,
                    null_slots: vec![],
                    heap_uavs: vec![],
                },
            });
        }
        // Frame 1: draw dip (only 1 draw, 0 indirects), null slot 3 flip, and Step::Refresh overlap on copy 77!
        operations.push(RecordedOp {
            f: 1,
            sub_ord: 2,
            seq_in_sub: 0,
            kind: OpKind::Draw {
                k: "di",
                pso: pipeline_state_foliage.clone(),
                grid: [1, 1, 1],
                rt: vec![0x1000],
                ds: Some(0x2000),
                ind_buf: None,
                ind_cnt: 0,
                ind_clamped: false,
                ind_dropped: false,
                null_slots: vec![3],
                heap_uavs: vec![],
            },
        });
        operations.push(RecordedOp {
            f: 1,
            sub_ord: 2,
            seq_in_sub: 1,
            kind: OpKind::Refresh {
                copy_id: 77,
                off: 0,
                len: 4096,
                who: "indirect",
                only_held: true,
                unwatched: true,
                overlapped_writer_sub: Some(1),
            },
        });
        let staged = vec![StagedSnapshot {
            frame: 1,
            sub_ord: 2,
            pso_hash: "aaaabbbbccccdddd".into(),
            kind: "ind",
            slot: 0,
            title_addr: 0x3000,
            bytes: vec![0u8; 64],
        }];

        let output = build_output(
            frames,
            subs,
            operations,
            HashMap::new(),
            staged,
            PassBreakCounts::default(),
            &[],
        );
        assert!(output.anomalies.any_triggered());
        assert_eq!(output.anomalies.draw_dips.len(), 1);
        assert_eq!(output.anomalies.indirect_dips.len(), 1);
        assert_eq!(output.anomalies.null_cbv_flips.len(), 1);
        assert_eq!(output.anomalies.refresh_after_cull_overlaps.len(), 1);
        assert_eq!(output.anomalies.seq_invalidation_storms.len(), 1);
        assert!(output.frame_graph_jsonl.contains("\"t\":\"dict\""));
        assert!(output.frame_graph_jsonl.contains("\"t\":\"frame\""));
        assert!(output.frame_graph_jsonl.contains("\"t\":\"sub\""));
        assert!(output.frame_graph_jsonl.contains("\"t\":\"op\""));
        assert!(output.frame_graph_jsonl.contains("\"t\":\"anom\""));
        assert_eq!(output.snapshots.len(), 2); // manifest.json + 1 snapshot bin
        assert_eq!(output.snapshots[0].0, "gpu/snapshots/manifest.json");
    }

    #[test]
    fn clean_frames_do_not_emit_buffer_snapshots() {
        let frames = vec![
            FrameRecord {
                f: 0,
                qpc: 1000,
                dt_ms: 16.6,
                render_wh: [1920, 1080],
                out_wh: [1920, 1080],
                fg_backend: "none".into(),
                fg_gen_each: 0,
                fg_active: false,
                present_slot: Some(0),
                seq_start: 1,
                seq_end: 2,
                seq_bumps: 1,
                buf_seq_bumps: 0,
            },
            FrameRecord {
                f: 1,
                qpc: 2000,
                dt_ms: 16.6,
                render_wh: [1920, 1080],
                out_wh: [1920, 1080],
                fg_backend: "none".into(),
                fg_gen_each: 0,
                fg_active: false,
                present_slot: Some(1),
                seq_start: 2,
                seq_end: 3,
                seq_bumps: 1,
                buf_seq_bumps: 0,
            },
        ];
        let pipeline_state = test_pso("1111222233334444", None, "ready");
        let operations = vec![
            RecordedOp {
                f: 0,
                sub_ord: 1,
                seq_in_sub: 0,
                kind: OpKind::Draw {
                    k: "di",
                    pso: pipeline_state.clone(),
                    grid: [1, 1, 1],
                    rt: vec![],
                    ds: None,
                    ind_buf: None,
                    ind_cnt: 0,
                    ind_clamped: false,
                    ind_dropped: false,
                    null_slots: vec![],
                    heap_uavs: vec![],
                },
            },
            RecordedOp {
                f: 1,
                sub_ord: 2,
                seq_in_sub: 0,
                kind: OpKind::Draw {
                    k: "di",
                    pso: pipeline_state,
                    grid: [1, 1, 1],
                    rt: vec![],
                    ds: None,
                    ind_buf: None,
                    ind_cnt: 0,
                    ind_clamped: false,
                    ind_dropped: false,
                    null_slots: vec![],
                    heap_uavs: vec![],
                },
            },
        ];
        let staged = vec![StagedSnapshot {
            frame: 0,
            sub_ord: 1,
            pso_hash: "1111222233334444".into(),
            kind: "cbv",
            slot: 0,
            title_addr: 0x1000,
            bytes: vec![1u8; 64],
        }];
        let output = build_output(
            frames,
            vec![],
            operations,
            HashMap::new(),
            staged,
            PassBreakCounts::default(),
            &[],
        );
        assert!(!output.anomalies.any_triggered());
        assert!(output.snapshots.is_empty());
    }
    fn auto_dump_child(test: &str, folder: Option<&Path>) -> bool {
        auto_dump_child_with(test, folder, &[])
    }

    fn auto_dump_child_with(test: &str, folder: Option<&Path>, knobs: &[(&str, &str)]) -> bool {
        const CHILD: &str = "VELO_TEST_MINI_PIX_AUTO_DUMP_CHILD";
        if env::var(CHILD).as_deref() == Ok(test) {
            return false;
        }
        let mut child = Command::new(env::current_exe().expect("test executable"));
        child
            .args([
                "--exact",
                &format!("mini_pix::tests::{test}"),
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, test)
            .env_remove("VELO_MINI_PIX_DUMP")
            .env_remove("VELO_MINI_PIX_EVERY_S")
            .env_remove("VELO_MINI_PIX_MAX_DUMPS")
            .env_remove("VELO_MINI_PIX_ON_ANOMALY")
            .env_remove("VELO_MINI_PIX_COOLDOWN_S")
            .env("VELO_MINI_PIX_AFTER_S", "0")
            .env("VELO_MINI_PIX_MIN_DRAWS", "0")
            .envs(knobs.iter().copied());
        if let Some(folder) = folder {
            child.env("VELO_MINI_PIX_DUMP", folder);
        }
        let status = child.status().expect("auto dump test child");
        assert!(status.success(), "auto dump test child: {test}: {status}");
        true
    }

    #[test]
    fn auto_dump_config_reads_the_directory_and_its_optional_knobs() {
        let some = |contents: &str| Some(contents.to_owned());
        assert_eq!(auto_dump_config(None, some("0"), some("0")), None);
        assert_eq!(auto_dump_config(some("  "), some("0"), some("0")), None);
        assert_eq!(
            auto_dump_config(some(" D:/velo-bench/mp "), None, None),
            Some(AutoDumpConfig {
                out_dir: PathBuf::from("D:/velo-bench/mp"),
                after_s: 28.0,
                min_draws: 500
            })
        );
        assert_eq!(
            auto_dump_config(some("out"), some("0"), some("0")),
            Some(AutoDumpConfig {
                out_dir: PathBuf::from("out"),
                after_s: 0.0,
                min_draws: 0
            })
        );
        assert_eq!(
            auto_dump_config(some("out"), some("12.5"), some("750")),
            Some(AutoDumpConfig {
                out_dir: PathBuf::from("out"),
                after_s: 12.5,
                min_draws: 750
            })
        );
        for bad in ["-1", "NaN", "inf", "soon"] {
            assert_eq!(
                auto_dump_config(some("out"), some(bad), some("x"))
                    .map(|item| (item.after_s, item.min_draws)),
                Some((28.0, 500)),
                "{bad}"
            );
        }
    }

    #[test]
    fn anomalies_json_lists_every_detector_and_the_slowest_passes() {
        let mut anomalies = MiniPixAnomalies::default();
        anomalies.draw_dips.push("pso \"a\" 10->2".into());
        anomalies.seq_invalidation_storms.push("f1 +80".into());
        anomalies.max_gpu_passes_top10 = vec![(2, 17, 812.25, 40), (0, 3, 90.0, 7)];
        anomalies
            .flagged_psos
            .extend(["bbbb".to_owned(), "aaaa".to_owned()]);
        let mini_pix_output = MiniPixOutput {
            frame_graph_jsonl: String::new(),
            anomalies,
            snapshots: vec![],
            pass_breaks_json: String::new(),
            frames_captured: 4,
        };
        assert_eq!(
            anomalies_json(&mini_pix_output),
            concat!(
                "{\"frames_captured\":4,\"any_triggered\":true,\"max_gpu_passes_top10\":[",
                "{\"frame\":2,\"sub_ord\":17,\"gpu_us\":812.250,\"cpu_prep_us\":40},",
                "{\"frame\":0,\"sub_ord\":3,\"gpu_us\":90.000,\"cpu_prep_us\":7}],",
                "\"draw_dips\":[\"pso \\\"a\\\" 10->2\"],\"indirect_dips\":[],\"pso_compiling_drops\":[],",
                "\"null_cbv_flips\":[],\"refresh_after_cull_overlaps\":[],\"depth_copy_unrestored\":[],",
                "\"seq_invalidation_storms\":[\"f1 +80\"],\"flagged_psos\":[\"aaaa\",\"bbbb\"]}"
            )
        );
    }

    #[test]
    fn auto_dump_stays_disabled_and_never_arms_without_the_variable() {
        if auto_dump_child(
            "auto_dump_stays_disabled_and_never_arms_without_the_variable",
            None,
        ) {
            return;
        }
        for _ in 0..3 {
            poll_auto_dump();
        }
        assert_eq!(AUTO_DUMP_STATE.load(Ordering::Relaxed), 1);
        assert!(!active());
    }

    #[test]
    fn auto_dump_writes_the_four_frame_graph_once() {
        let folder = env::temp_dir().join(format!("velo-minipix-auto-{}", std::process::id()));
        if auto_dump_child("auto_dump_writes_the_four_frame_graph_once", Some(&folder)) {
            let _ = fs::remove_dir_all(&folder);
            return;
        }
        let folder = PathBuf::from(env::var("VELO_MINI_PIX_DUMP").expect("dump directory"));
        poll_auto_dump();
        assert!(active());
        assert_eq!(AUTO_DUMP_STATE.load(Ordering::Relaxed), 3);
        for frame in 0..MINI_PIX_FRAMES {
            on_present(
                u64::from(frame),
                [64, 64],
                [64, 64],
                "none".into(),
                0,
                false,
                None,
            );
        }
        assert!(!active());
        let anomalies = folder.join("anomalies.json");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !fs::read_to_string(&anomalies).is_ok_and(|contents| contents.ends_with('}')) {
            assert!(Instant::now() < deadline, "no {}", anomalies.display());
            thread::sleep(Duration::from_millis(20));
        }
        let graph = fs::read_to_string(folder.join("frame_graph.jsonl")).expect("frame graph");
        assert_eq!(
            graph
                .lines()
                .filter(|text_line| text_line.starts_with("{\"t\":\"frame\""))
                .count(),
            4,
            "{graph}"
        );
        let breaks = fs::read_to_string(folder.join("pass_breaks.json")).expect("pass breaks");
        assert!(
            breaks.starts_with('{') && breaks.trim_end().ends_with('}'),
            "{breaks}"
        );
        let anomalies = fs::read_to_string(&anomalies).expect("anomalies");
        assert!(
            anomalies.starts_with("{\"frames_captured\":4,\"any_triggered\":false,"),
            "{anomalies}"
        );
        poll_auto_dump();
        assert!(!active());
    }

    #[test]
    fn burst_config_switches_on_with_any_multi_burst_knob() {
        let some = |contents: &str| Some(contents.to_owned());
        assert_eq!(burst_config(None, None, None, None), None);
        assert_eq!(
            burst_config(some("0"), some("1"), some("0"), some("5")),
            None
        );
        assert_eq!(burst_config(some("-3"), some("x"), some("off"), None), None);
        assert_eq!(
            burst_config(some(" 45 "), None, None, None),
            Some(BurstConfig {
                every_s: Some(45.0),
                on_anomaly: false,
                max_dumps: 24,
                cooldown_s: 15.0
            })
        );
        for enabled in ["1", "true", " ON "] {
            assert_eq!(
                burst_config(None, None, some(enabled), some("2.5")),
                Some(BurstConfig {
                    every_s: None,
                    on_anomaly: true,
                    max_dumps: 24,
                    cooldown_s: 2.5
                }),
                "{enabled}"
            );
        }
        assert_eq!(
            burst_config(None, some("3"), None, some("-1")),
            Some(BurstConfig {
                every_s: None,
                on_anomaly: false,
                max_dumps: 3,
                cooldown_s: 15.0
            })
        );
        assert_eq!(
            burst_config(some("0.01"), some("0"), some("1"), some("0")),
            Some(BurstConfig {
                every_s: Some(0.01),
                on_anomaly: true,
                max_dumps: 24,
                cooldown_s: 0.0
            })
        );
    }

    #[test]
    fn burst_index_lists_every_burst_meta_in_order() {
        assert_eq!(
            burst_index_json(&[]),
            "{\"schema\":\"velo.mini_pix_bursts/1\",\"count\":0,\"bursts\":[]}"
        );
        assert_eq!(
            burst_index_json(&["{\"index\":0}".to_owned(), "{\"index\":1}".to_owned()]),
            "{\"schema\":\"velo.mini_pix_bursts/1\",\"count\":2,\"bursts\":[{\"index\":0},{\"index\":1}]}"
        );
    }

    fn record_burst() {
        assert!(active());
        for frame in 0..MINI_PIX_FRAMES {
            on_present(
                u64::from(frame),
                [64, 64],
                [64, 64],
                "none".into(),
                0,
                false,
                None,
            );
        }
        assert!(!active());
        let deadline = Instant::now() + Duration::from_secs(10);
        while DUMP_WRITING.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "burst never flushed");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn burst_meta(folder: &Path, index: u32, trigger: &str) -> String {
        let burst = folder.join(format!("burst_{index:03}"));
        let graph = fs::read_to_string(burst.join("frame_graph.jsonl")).expect("frame graph");
        assert_eq!(
            graph
                .lines()
                .filter(|text_line| text_line.starts_with("{\"t\":\"frame\""))
                .count(),
            4,
            "{graph}"
        );
        let breaks = fs::read_to_string(burst.join("pass_breaks.json")).expect("pass breaks");
        assert!(
            breaks.starts_with('{') && breaks.trim_end().ends_with('}'),
            "{breaks}"
        );
        let anomalies = fs::read_to_string(burst.join("anomalies.json")).expect("anomalies");
        assert!(
            anomalies.starts_with("{\"frames_captured\":4,\"any_triggered\":false,"),
            "{anomalies}"
        );
        let metadata = fs::read_to_string(burst.join("meta.json")).expect("meta");
        let head = format!("{{\"index\":{index},\"trigger\":\"{trigger}\",\"unix_ms\":");
        let remainder = metadata
            .strip_prefix(&head)
            .unwrap_or_else(|| panic!("{metadata}"));
        let remainder = remainder
            .strip_suffix(",\"draws_at_arm\":0,\"frames_captured\":4,\"any_triggered\":false}")
            .unwrap_or_else(|| panic!("{metadata}"));
        let (unix_millis, present_id) = remainder
            .split_once(",\"present_id\":")
            .unwrap_or_else(|| panic!("{metadata}"));
        assert!(
            unix_millis
                .parse::<u64>()
                .is_ok_and(|millis| millis > 1_600_000_000_000),
            "{metadata}"
        );
        assert_eq!(present_id, "0", "{metadata}");
        metadata
    }

    fn burst_index(folder: &Path) -> String {
        fs::read_to_string(folder.join("index.json")).expect("burst index")
    }

    #[test]
    fn periodic_bursts_fill_numbered_dirs_and_stop_at_max_dumps() {
        let folder = env::temp_dir().join(format!("velo-minipix-periodic-{}", std::process::id()));
        let knobs = [
            ("VELO_MINI_PIX_EVERY_S", "0.01"),
            ("VELO_MINI_PIX_MAX_DUMPS", "3"),
        ];
        if auto_dump_child_with(
            "periodic_bursts_fill_numbered_dirs_and_stop_at_max_dumps",
            Some(&folder),
            &knobs,
        ) {
            let _ = fs::remove_dir_all(&folder);
            return;
        }
        let folder = PathBuf::from(env::var("VELO_MINI_PIX_DUMP").expect("dump directory"));
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut armed = 0;
        while AUTO_DUMP_STATE.load(Ordering::Relaxed) != 3 {
            assert!(Instant::now() < deadline, "{armed} bursts armed");
            poll_auto_dump();
            if active() {
                armed += 1;
                record_burst();
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(armed, 3);
        for _ in 0..5 {
            thread::sleep(Duration::from_millis(15));
            poll_auto_dump();
            request_anomaly_dump("rr_fallback");
            assert!(!active());
        }
        let metas: Vec<String> = (0..3)
            .map(|index| burst_meta(&folder, index, "periodic"))
            .collect();
        assert_eq!(
            burst_index(&folder),
            format!(
                "{{\"schema\":\"velo.mini_pix_bursts/1\",\"count\":3,\"bursts\":[{}]}}",
                metas.join(",")
            )
        );
        assert!(!folder.join("burst_003").exists());
        assert!(!folder.join("frame_graph.jsonl").exists());
        assert!(!folder.join("index.json.tmp").exists());
    }

    #[test]
    fn anomaly_request_arms_a_burst_on_the_next_present_then_cools_down() {
        let folder = env::temp_dir().join(format!("velo-minipix-anomaly-{}", std::process::id()));
        let knobs = [
            ("VELO_MINI_PIX_ON_ANOMALY", "1"),
            ("VELO_MINI_PIX_AFTER_S", "3600"),
        ];
        if auto_dump_child_with(
            "anomaly_request_arms_a_burst_on_the_next_present_then_cools_down",
            Some(&folder),
            &knobs,
        ) {
            let _ = fs::remove_dir_all(&folder);
            return;
        }
        let folder = PathBuf::from(env::var("VELO_MINI_PIX_DUMP").expect("dump directory"));
        poll_auto_dump();
        assert_eq!(AUTO_DUMP_STATE.load(Ordering::Relaxed), 2);
        assert!(!active());
        request_anomaly_dump("rr_fallback");
        request_anomaly_dump("indirect_drop");
        poll_auto_dump();
        record_burst();
        let metadata = burst_meta(&folder, 0, "rr_fallback");
        assert_eq!(
            burst_index(&folder),
            format!(
                "{{\"schema\":\"velo.mini_pix_bursts/1\",\"count\":1,\"bursts\":[{metadata}]}}"
            )
        );
        request_anomaly_dump("null_specular_guide");
        for _ in 0..3 {
            poll_auto_dump();
            assert!(!active());
        }
        assert!(!folder.join("burst_001").exists());
        assert_eq!(AUTO_DUMP_STATE.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn anomaly_bursts_repeat_without_cooldown_until_max_dumps() {
        let folder =
            env::temp_dir().join(format!("velo-minipix-anomaly-cap-{}", std::process::id()));
        let knobs = [
            ("VELO_MINI_PIX_ON_ANOMALY", "on"),
            ("VELO_MINI_PIX_AFTER_S", "3600"),
            ("VELO_MINI_PIX_COOLDOWN_S", "0"),
            ("VELO_MINI_PIX_MAX_DUMPS", "2"),
        ];
        if auto_dump_child_with(
            "anomaly_bursts_repeat_without_cooldown_until_max_dumps",
            Some(&folder),
            &knobs,
        ) {
            let _ = fs::remove_dir_all(&folder);
            return;
        }
        let folder = PathBuf::from(env::var("VELO_MINI_PIX_DUMP").expect("dump directory"));
        poll_auto_dump();
        for reason in ["indirect_drop", "null_specular_guide"] {
            request_anomaly_dump(reason);
            poll_auto_dump();
            record_burst();
        }
        assert_eq!(AUTO_DUMP_STATE.load(Ordering::Relaxed), 3);
        request_anomaly_dump("rr_fallback");
        poll_auto_dump();
        assert!(!active());
        let metas = [
            burst_meta(&folder, 0, "indirect_drop"),
            burst_meta(&folder, 1, "null_specular_guide"),
        ];
        assert_eq!(
            burst_index(&folder),
            format!(
                "{{\"schema\":\"velo.mini_pix_bursts/1\",\"count\":2,\"bursts\":[{}]}}",
                metas.join(",")
            )
        );
        assert!(!folder.join("burst_002").exists());
    }

    #[test]
    fn anomaly_request_is_ignored_by_the_single_shot_dump() {
        let folder = env::temp_dir().join(format!(
            "velo-minipix-single-anomaly-{}",
            std::process::id()
        ));
        if auto_dump_child_with(
            "anomaly_request_is_ignored_by_the_single_shot_dump",
            Some(&folder),
            &[("VELO_MINI_PIX_AFTER_S", "3600")],
        ) {
            let _ = fs::remove_dir_all(&folder);
            return;
        }
        poll_auto_dump();
        assert_eq!(AUTO_DUMP_STATE.load(Ordering::Relaxed), 2);
        for reason in ["rr_fallback", "null_specular_guide", "indirect_drop"] {
            request_anomaly_dump(reason);
            poll_auto_dump();
            assert!(!active());
        }
        assert!(BURSTS.get().is_some_and(Option::is_none));
        assert!(!folder.exists());
    }
}
