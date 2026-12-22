//! Host pipelines are made by workers, from the start on: every pipeline
//! the list of an earlier run names ([`listed`], `super::created`) and
//! every one the title creates is queued at once, and the title is kept at
//! its menu until the queue is empty ([`holding_input`]), with the count
//! across the top of the picture ([`progress`]). Translating a shader and
//! the host driver's compile take from milliseconds to seconds each, and
//! the title draws with any of its 84,000 pipelines with no word before:
//! made at the first draw, each held the title's thread for its making
//! (one run: 1,050 first uses in 19 minutes of driving, 809 made by
//! title threads).
//!
//! A draw or dispatch whose pipeline is still not made (a first run has no
//! list, and the title creates its second batch 23 s before its world)
//! asks for it ahead of the queue and waits ([`ready`]).
//!
//! Graphics pipelines outside the residency policy are released as
//! soon as they are made ([`Pending::make`]): what each leaves is its
//! cached blob on disk (`super::blobs`), compiled if the host had none or
//! refused the one it had, and the first draw with it makes it again from
//! that blob, in milliseconds, on the thread that asks ([`claim`]). Kept
//! alive, each of the 95,000 held its own cache of the driver's code and
//! its SPIR-V in the host's memory for the whole run (11.7 GB resident in
//! one run, the size of the blobs on disk), for the few thousand a
//! session draws with. Set `keep_graphics_pipelines = on` or
//! `VELO_KEEP_GRAPHICS_PIPELINES=1` to retain those pipelines through first use.
//!
//! A compute pipeline is kept from its making on, as the title holds its
//! own: it creates each of its few thousand before its world. They are the
//! slowest to make again from a blob, a thread that dispatches with one not
//! made makes it itself, and a dispatch dropped meanwhile loses what later
//! passes and frames read ([`Pending::lasting`]).

use super::blobs;
use super::created::ListedShaders;
use super::skipped_shader;
use super::start_post_warmup;
use crate::cullfirst;
use crate::draw::BAKE_PIXEL_SHADERS;
use crate::drivercache;
use crate::frame;
use crate::host;
use crate::overlay;
use crate::overlay::ingame;
use crate::overlay::perf;
use crate::progress;
use crate::stall;
use crate::stall::Doing;
use crate::viking_drop;
use std::any;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::env;
use std::iter;
use std::mem;
use std::panic;
use std::panic::AssertUnwindSafe;
use std::process;
use std::ptr;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::thread::Builder;
use std::time::{Duration, Instant};
use velo_core::i18n;
use velo_core::logging;
use velo_core::logging::FLUSH_LIMIT;
use velo_core::thread_policy;
use velo_pipeline::packfile;
use windows_sys::Win32;

use velo_core::thread_policy::CpuVendor;
use velo_ingame_ui::{PrewarmLook, PrewarmReport};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

mod hydrate;

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Arc<GraphicsState>>,
    queue_state: AtomicU8,
    /// The worker making it now, as its index plus one; 0 while no worker
    /// is ([`Queue::pop`] sets it, the worker clears it when done): whose
    /// priority a thread that waits for it raises ([`boost_maker`]).
    maker: AtomicU32,
    made: OnceLock<Option<HostPipeline>>,
    /// What identifies it across runs (shader containers and state).
    key: String,
    /// The frame a draw or dispatch first asked for it in ([`first_ask`]).
    asked: AtomicU64,
    /// It was made with nothing asking for it and released
    /// ([`Pending::make`]): the title's creation of it queues it no more
    /// ([`queue`]), the first draw or dispatch with it does.
    warmed: AtomicBool,
    /// Draws and dispatches dropped while it was being made: how many, the
    /// first and the last frame ([`note_dropped`]).
    #[cfg(feature = "diagnostics")]
    dropped: Mutex<Option<(u64, u64, u64)>>,
    /// A budgeted wait already dropped a draw or dispatch with this
    /// pipeline: never budget-drop it again (`ready` waits in full), so a
    /// one-time draw unknown to [`Pending::lasting`] can only be lost once
    /// per pipeline, not forever (#335).
    dropped_once: AtomicBool,
    /// The quad mask variant of this one's pipeline ([`Pending::quad_of`]),
    /// Set (`SeqCst`) immediately after `made` is populated, paired with
    /// [`DONE_WAITERS`] so [`notify_done`] skips locking [`DONE`] with zero
    /// missed wakeups.
    done: AtomicBool,
    /// made with its graphics state.
    base: Option<Arc<Pending>>,
    drain_queued: AtomicBool,
}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Arc<GraphicsState>>) -> Pending {
        let lookup_key = key_of(
            shaders
                .iter()
                .map(|shader| (shader.stage, shader.hash.as_str())),
            graphics.as_deref(),
        );
        Pending {
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            maker: AtomicU32::new(0),
            made: OnceLock::new(),
            key: lookup_key,
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            dropped_once: AtomicBool::new(false),
            done: AtomicBool::new(false),
            base: None,
            drain_queued: AtomicBool::new(false),
        }
    }

    /// What the quad mask variant of `base`'s host pipeline is made from
    /// (`super::quad_pipeline`): the same shaders and graphics state, and a key
    /// of its own.
    pub(crate) fn quad_of(waiting: &Arc<Pending>) -> Pending {
        Pending {
            shaders: waiting.shaders.clone(),
            graphics: None,
            queue_state: AtomicU8::new(NOT_QUEUED),
            maker: AtomicU32::new(0),
            made: OnceLock::new(),
            key: quad_key(&waiting.key),
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            dropped_once: AtomicBool::new(false),
            done: AtomicBool::new(false),
            base: Some(waiting.clone()),
            drain_queued: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub(crate) fn ready_for_test(shaders: Vec<Arc<Shader>>, host: HostPipeline) -> Arc<Pending> {
        let waiting = Pending::new(shaders, None);
        let _ = waiting.made.set(Some(host));
        waiting.done.store(true, Ordering::Release);
        Arc::new(waiting)
    }

    /// What identifies it across runs ([`key_of`]).
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// Keeps resident pipelines, requested pipelines and failures. Other
    /// graphics pipelines are released with their blob on disk until
    /// a draw queues them again. That
    /// choice is made under the queue's lock, where a first ask queues it
    /// ([`start`]): an ask before the choice is seen by it, and one after
    /// finds the pipeline not queued.
    fn make(&self) {
        if self.made.get().is_some() {
            return;
        }
        if let Some(why) = left_out(&self.shaders) {
            tracing::info!(pipeline = %self.key, reason = why, "pipeline: left out");
            self.finish_with(None);
            return;
        }
        let host = || match &self.base {
            None => HostPipeline::new(&self.shaders, self.graphics.as_deref(), false),
            Some(base) => {
                let created = HostPipeline::new(&self.shaders, base.graphics.as_deref(), true);
                if let Some(p) = &created {
                    tracing::debug!(shaders = ?self.shaders, pixel_stage_added = p.quad_stage, "quad mask variant: made");
                    #[cfg(feature = "diagnostics")]
                    crate::draw::quad_variant_made(p.quad_stage);
                }
                created
            }
        };
        // An unrequested, nonresident graphics pipeline is made only for its
        // blob (released below), so not at all when its blob is there
        // already (`super::blobs::unless_on_disk`): at a start after the
        // first, the listed ones were all read and created from their blobs
        // and released again, 102,687 in 43 to 47 s of the menu's hold
        // (two runs: 17 GB of blobs read). A draw asking for it
        // since makes it now; one asking later finds it released.
        // In resident mode an existing blob must still become a live D3D12
        // object during warmup, including for a quad-mask variant.
        let compute = self.computes();
        let keep_for_draws = !compute && self.keep_for_draws();
        // A quad mask variant is kept once made, under a lower critical commit
        // guard (`QUAD_COMMIT_LOW`, 2 GiB pause / 3 GiB resume) than the full
        // drawn-pipeline set (4 GiB / 6 GiB): the runs list only a few hundred
        // (`super::created::note_quad`) and releasing them during transient
        // headroom dips causes visible ~0.5s base-pipeline fallbacks on dithered
        // foliage/clouds while workers rebuild them.
        let keep_quad = !compute
            && keeps_quad_variant(self.base.is_some(), QUAD_COMMIT_LOW.load(Ordering::Relaxed));
        let keep_resident = compute || keep_quad || keep_graphics_pipelines() || keep_for_draws;
        let warming = self.needs_blob_only(keep_resident);
        if warming && !blobs::can_keep_blobs() && self.leave_unmade() {
            notify_done();
            return;
        }
        let (mut created, warmed) = blobs::unless_on_disk(warming, host);
        if warmed.passed {
            if self.release_if_unasked(keep_resident) {
                notify_done();
                return;
            }
            created = host();
        }
        if !releases_after_warmup(created.is_some(), warmed)
            || !self.release_if_unasked(keep_resident)
        {
            let retained = if compute {
                &KEPT_COMPUTE
            } else {
                &KEPT_FOR_DRAWS
            };
            let previous = retained.fetch_add(u64::from(created.is_some()), Ordering::Relaxed);
            // Count every retained graphics PSO so a mix of requested and
            // prewarmed pipelines cannot repeatedly miss the sample boundary.
            if !compute
                && created.is_some()
                && (previous + 1).is_multiple_of(DRAWN_COMMIT_CHECK_STRIDE)
            {
                refresh_drawn_commit_guard();
            }
            let _ = self.made.set(created);
            self.done.store(true, Ordering::SeqCst);
        } else {
            RELEASED.fetch_add(1, Ordering::Relaxed);
            drop(created);
        }
        notify_done();
        #[cfg(feature = "diagnostics")]
        if let Some((count, first, last)) = self
            .dropped
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            tracing::debug!(
                count,
                first,
                last,
                shaders = %self.named(),
                "pipeline: made after draws or dispatches with it were dropped while it was being made"
            );
        }
    }

    /// Leaves a disk-warmed pipeline available to be queued by its first
    /// draw. An ask racing the warmup observes this change under QUEUE.
    pub(super) fn release_if_unasked(&self, keep_resident: bool) -> bool {
        if keep_resident {
            return false;
        }
        let _queue = QUEUE.lock();
        if self.asked.load(Ordering::Relaxed) != u64::MAX {
            return false;
        }
        self.warmed.store(true, Ordering::Relaxed);
        self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        true
    }

    fn leave_unmade(&self) -> bool {
        let _queue = QUEUE.lock();
        if self.asked.load(Ordering::Relaxed) != u64::MAX {
            return false;
        }
        self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        true
    }

    pub(super) fn needs_blob_only(&self, keep_resident: bool) -> bool {
        !keep_resident && self.asked.load(Ordering::Relaxed) == u64::MAX
    }

    /// Whether it is a compute pipeline.
    fn computes(&self) -> bool {
        matches!(self.shaders.as_slice(), [only] if only.stage == "compute")
    }

    /// What the host driver compiles for it, one key per shader ([`Queue::pop`]):
    /// the shared container (never freed), and the low bit for a quad mask
    /// variant's pixel stage, which is a program of its own.
    fn stage_keys(&self) -> impl Iterator<Item = usize> + '_ {
        let quad = self.base.is_some();
        self.shaders.iter().map(move |shader| {
            Arc::as_ptr(shader) as usize | usize::from(quad && shader.stage == "pixel")
        })
    }

    /// Estimate compile work without touching shader translation or driver blobs.
    fn largest_stage(&self) -> usize {
        self.shaders
            .iter()
            .map(|shader| shader.container.len())
            .max()
            .unwrap_or(0)
    }

    fn is_done(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    fn finish_with(&self, created: Option<HostPipeline>) {
        let _ = self.made.set(created);
        self.done.store(true, Ordering::SeqCst);
        notify_done();
    }

    /// Whether what a draw or dispatch with it would have written can be
    /// lost for good when it is dropped ([`wait_lasting`]): a dispatch's
    /// results are read by later passes and frames, and the title's
    /// decoration bake draws its characters' skin once, while it loads.
    fn lasting(&self) -> bool {
        self.computes()
            || self.bakes()
            || (self.shaders.iter().any(|shader| shader.shadow) && cullfirst::shadow_wait())
    }

    fn bakes(&self) -> bool {
        self.shaders
            .iter()
            .any(|shader| BAKE_PIXEL_SHADERS.contains(&shader.hash.as_str()))
    }

    /// The same draws that bypass the short wait in ready() must hydrate
    /// their on-disk blobs during warmup to avoid a synchronous first use.
    fn blocks_draw(&self) -> bool {
        self.lasting() || (self.shaders.iter().any(|shader| shader.cull) && cullfirst::on())
    }

    fn keep_for_draws(&self) -> bool {
        // Sample before deciding even if drawn-pipelines.txt is disabled.
        static INITIAL: Once = Once::new();
        INITIAL.call_once(refresh_drawn_commit_guard);
        !DRAWN_COMMIT_LOW.load(Ordering::Relaxed)
            && ((keep_lasting_pipelines_enabled() && self.blocks_draw())
                || (keep_drawn_pipelines_enabled() && drawn_before(&self.key)))
    }

    /// Its shaders with the title's names for them, from their containers
    /// (diagnostics).
    #[cfg(feature = "diagnostics")]
    fn named(&self) -> String {
        let named: Vec<String> = self
            .shaders
            .iter()
            .map(|shader| {
                format!(
                    "{} {} {}",
                    shader.stage,
                    shader.hash,
                    entry_name(&shader.container).unwrap_or("?")
                )
            })
            .collect();
        named.join(", ")
    }
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and all its graphics state holds.
pub(crate) fn key_of<'a>(
    shaders: impl Iterator<Item = (&'a str, &'a str)>,
    graphics: Option<&GraphicsState>,
) -> String {
    let mut lookup_key = blake3::Hasher::new();
    for (stage, digest) in shaders {
        lookup_key.update(stage.as_bytes());
        lookup_key.update(digest.as_bytes());
    }
    lookup_key.update(
        graphics
            .map(|graphic| graphic.describe())
            .unwrap_or_default()
            .as_bytes(),
    );
    lookup_key.finalize().to_hex()[..32].to_owned()
}

/// The title's name of a shader (`PS_<name>_<hash>_Wrapped`), as its
/// container holds it (diagnostics).
#[cfg(feature = "diagnostics")]
fn entry_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let finish = container.windows(END.len()).position(|pair| pair == END)? + END.len();
    let begin = container[..finish]
        .iter()
        .rposition(|item| !(item.is_ascii_alphanumeric() || *item == b'_'))
        .map_or(0, |value| value + 1);
    std::str::from_utf8(&container[begin..finish]).ok()
}

/// A draw or dispatch with `p` was dropped while it was being made
/// (diagnostics): its first such drop is said at once, with the shaders'
/// names; how many there were, and in which frames, when it is made. (The
/// frame lines' counts of drops by reason cover one second in five.)
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dropped(p: &Pending) {
    let frame = frame::current();
    let mut discarded = p.dropped.lock().unwrap_or_else(|error| error.into_inner());
    if let Some((total, _, latest)) = discarded.as_mut() {
        *total += 1;
        *latest = frame;
        return;
    }
    *discarded = Some((1, frame, frame));
    drop(discarded);
    tracing::debug!(
        frame,
        lasting = p.lasting(),
        shaders = %p.named(),
        "pipeline: a draw or dispatch dropped while it is being made (the first with this pipeline)"
    );
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(waiting: &Pending) -> Option<String> {
    match waiting.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = waiting
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|shader| format!("{} {}", shader.stage, shader.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", waiting.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

static KEEP_GRAPHICS_PIPELINES: OnceLock<bool> = OnceLock::new();

// The resident gameplay run reached about 65 GiB of process private commit.
// Warn about comparable workloads at startup without imposing a hard limit.
const STARTUP_COMMIT_HEADROOM_BYTES: u64 = 64 << 30;
const LOW_COMMIT_HEADROOM_BYTES: u64 = 8 << 30;
/// Pause retaining previously drawn and blocking graphics pipelines once Windows
/// commit headroom drops below 4 GiB, and resume once headroom recovers to at
/// least 6 GiB (hysteresis prevents one transient world-load spike from
/// disabling retention permanently for the rest of the session).
const DRAWN_LOW_COMMIT_HEADROOM_BYTES: u64 = 4 << 30;
const DRAWN_RESUME_COMMIT_HEADROOM_BYTES: u64 = 6 << 30;
/// Quad-mask variants are only a few hundred PSOs; only pause their retention
/// if Windows commit headroom falls critically below 2 GiB (resuming at 3 GiB).
const QUAD_LOW_COMMIT_HEADROOM_BYTES: u64 = 2 << 30;
const QUAD_RESUME_COMMIT_HEADROOM_BYTES: u64 = 3 << 30;
const DRAWN_COMMIT_CHECK_STRIDE: u64 = 64;
const COMMIT_SAMPLE_INTERVAL: Duration = Duration::from_secs(30);

static DRAWN_COMMIT_LOW: AtomicBool = AtomicBool::new(false);
static QUAD_COMMIT_LOW: AtomicBool = AtomicBool::new(false);

fn keep_lasting_pipelines_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let value = env::var("VELO_KEEP_LASTING_PIPELINES").ok();
        let low_memory = env::var("VELO_LOW_MEMORY").ok();
        let on = !offline_preload()
            && keep_lasting_pipelines_with_low_memory(
                value.as_deref(),
                low_memory.as_deref(),
                total_ram_mib,
            );
        tracing::info!(
            on,
            "pipelines: retain blocking graphics pipelines (VELO_KEEP_LASTING_PIPELINES)"
        );
        on
    })
}

#[cfg(test)]
fn keep_lasting_pipelines(value: Option<&str>, ram_mib: impl FnOnce() -> Option<u64>) -> bool {
    keep_lasting_pipelines_with_low_memory(value, None, ram_mib)
}

fn keep_lasting_pipelines_with_low_memory(
    value: Option<&str>,
    low_memory: Option<&str>,
    ram_mib: impl FnOnce() -> Option<u64>,
) -> bool {
    match value {
        Some(value) => parse_keep_drawn_pipelines(Some(value)),
        None => match low_memory
            .map(|this_low_memory| this_low_memory.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("1" | "on" | "yes" | "true") => false,
            Some("0" | "off" | "no" | "false") => true,
            _ => ram_mib().is_some_and(|ram| ram > 32_768),
        },
    }
}

fn parse_keep_drawn_pipelines(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn keep_drawn_pipelines_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        !offline_preload()
            && parse_keep_drawn_pipelines(env::var("VELO_KEEP_DRAWN_PIPELINES").ok().as_deref())
    })
}

/// Offline preload exits after writing blobs. Only gameplay benefits from
/// making a live pipeline when the blob is already on disk.
fn offline_preload() -> bool {
    preload_asked(env::var("VELO_PRELOAD").ok().as_deref())
}

#[cfg(test)]
fn drawn_commit_headroom_low(headroom_bytes: u64) -> bool {
    headroom_bytes < DRAWN_LOW_COMMIT_HEADROOM_BYTES
}

fn next_commit_low(
    currently_low: bool,
    headroom_bytes: u64,
    pause_below: u64,
    resume_at: u64,
) -> bool {
    if currently_low {
        headroom_bytes < resume_at
    } else {
        headroom_bytes < pause_below
    }
}

fn refresh_drawn_commit_guard() {
    if let Some(commit) = SystemCommit::sample() {
        apply_drawn_commit_guard(&commit);
    }
}

fn apply_drawn_commit_guard(commit: &SystemCommit) {
    let headroom = commit.headroom();
    let previous_drawn = DRAWN_COMMIT_LOW.load(Ordering::Relaxed);
    let next_drawn = next_commit_low(
        previous_drawn,
        headroom,
        DRAWN_LOW_COMMIT_HEADROOM_BYTES,
        DRAWN_RESUME_COMMIT_HEADROOM_BYTES,
    );
    if next_drawn != previous_drawn
        && DRAWN_COMMIT_LOW
            .compare_exchange(
                previous_drawn,
                next_drawn,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
    {
        if next_drawn {
            tracing::warn!(
                used_mib = commit.used >> 20,
                limit_mib = commit.limit >> 20,
                headroom_mib = headroom >> 20,
                floor_mib = DRAWN_LOW_COMMIT_HEADROOM_BYTES >> 20,
                resume_mib = DRAWN_RESUME_COMMIT_HEADROOM_BYTES >> 20,
                "pipelines: Windows commit headroom fell below 4 GiB; pausing drawn and blocking pipeline retention to avoid OOM"
            );
        } else {
            tracing::info!(
                used_mib = commit.used >> 20,
                limit_mib = commit.limit >> 20,
                headroom_mib = headroom >> 20,
                resume_mib = DRAWN_RESUME_COMMIT_HEADROOM_BYTES >> 20,
                "pipelines: Windows commit headroom recovered; resuming drawn and blocking pipeline retention"
            );
        }
    }

    let previous_quad = QUAD_COMMIT_LOW.load(Ordering::Relaxed);
    let next_quad = next_commit_low(
        previous_quad,
        headroom,
        QUAD_LOW_COMMIT_HEADROOM_BYTES,
        QUAD_RESUME_COMMIT_HEADROOM_BYTES,
    );
    if next_quad != previous_quad
        && QUAD_COMMIT_LOW
            .compare_exchange(
                previous_quad,
                next_quad,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
    {
        if next_quad {
            tracing::warn!(
                used_mib = commit.used >> 20,
                limit_mib = commit.limit >> 20,
                headroom_mib = headroom >> 20,
                floor_mib = QUAD_LOW_COMMIT_HEADROOM_BYTES >> 20,
                resume_mib = QUAD_RESUME_COMMIT_HEADROOM_BYTES >> 20,
                "pipelines: Windows commit headroom fell critically below 2 GiB; pausing quad mask variant retention"
            );
        } else {
            tracing::info!(
                used_mib = commit.used >> 20,
                limit_mib = commit.limit >> 20,
                headroom_mib = headroom >> 20,
                resume_mib = QUAD_RESUME_COMMIT_HEADROOM_BYTES >> 20,
                "pipelines: Windows commit headroom recovered; resuming quad mask variant retention"
            );
        }
    }
}

fn drawn_before(lookup_key: &str) -> bool {
    static DRAWN: OnceLock<HashSet<String>> = OnceLock::new();
    DRAWN
        .get_or_init(|| {
            let drawn = super::created::drawn();
            tracing::info!(
                count = drawn.len(),
                "pipelines: graphics pipelines draws asked for in earlier runs are kept resident (VELO_KEEP_DRAWN_PIPELINES=0 to disable)"
            );
            drawn
        })
        .contains(lookup_key)
}

/// Whether a quad mask variant is kept resident once made: yes, unless the
/// Windows commit headroom fell below the drawn-pipeline floor
/// ([`refresh_drawn_commit_guard`]), which pauses this retention as it does
/// the drawn pipelines'.
fn releases_after_warmup(created: bool, warmed: super::blobs::Warmed) -> bool {
    created && warmed.kept > 0 && warmed.refused == 0
}

fn keeps_quad_variant(is_quad_variant: bool, commit_low: bool) -> bool {
    is_quad_variant && !commit_low
}

/// Sets the startup policy before any host pipelines are created.
pub fn configure_graphics_pipeline_residency(keep: bool) {
    if KEEP_GRAPHICS_PIPELINES.set(keep).is_ok() {
        tracing::info!(
            keep_graphics_pipelines = keep,
            "pipelines: graphics pipeline residency"
        );
        if keep {
            if let Some(commit) = SystemCommit::sample() {
                commit.report(STARTUP_COMMIT_HEADROOM_BYTES, "startup");
            } else {
                tracing::warn!("resident graphics pipelines: could not read Windows system commit");
            }
        }
    }
}

fn keep_graphics_pipelines() -> bool {
    KEEP_GRAPHICS_PIPELINES.get().copied().unwrap_or(false)
}

struct SystemCommit {
    used: u64,
    limit: u64,
}

impl SystemCommit {
    fn sample() -> Option<Self> {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
            return None;
        }
        Self::from_page_file(status.ullTotalPageFile, status.ullAvailPageFile)
    }

    fn from_page_file(total: u64, available: u64) -> Option<Self> {
        (total != 0).then(|| Self {
            used: total.saturating_sub(available),
            limit: total,
        })
    }

    fn headroom(&self) -> u64 {
        self.limit.saturating_sub(self.used)
    }

    fn report(&self, threshold: u64, phase: &str) {
        let used_mib = self.used >> 20;
        let limit_mib = self.limit >> 20;
        let headroom_mib = self.headroom() >> 20;
        if self.headroom() < threshold {
            tracing::warn!(
                phase,
                used_mib,
                limit_mib,
                headroom_mib,
                warning_below_mib = threshold >> 20,
                "resident graphics pipelines: Windows commit headroom is low. Close other apps, check the Windows page file, or disable pipeline retention and restart."
            );
        } else {
            tracing::info!(
                phase,
                used_mib,
                limit_mib,
                headroom_mib,
                "resident graphics pipelines: Windows system commit"
            );
        }
    }
}

/// Graphics pipelines kept for draws, including those retained at warmup, compute
/// pipelines (all kept), and the graphics pipelines released as soon as
/// made because nothing had asked ([`Pending::make`]).
static KEPT_FOR_DRAWS: AtomicU64 = AtomicU64::new(0);
static KEPT_COMPUTE: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());
/// Active waiters sleeping on [`DONE`], updated with `SeqCst` so
/// [`notify_done`] skips locking [`DONE`] when 0 without losing a wakeup.
static DONE_WAITERS: AtomicUsize = AtomicUsize::new(0);

struct DoneWaiter<'a>(&'a AtomicUsize);

impl<'a> DoneWaiter<'a> {
    fn enter(waiters: &'a AtomicUsize) -> Self {
        waiters.fetch_add(1, Ordering::SeqCst);
        Self(waiters)
    }
}

impl Drop for DoneWaiter<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn notify_done() {
    if DONE_WAITERS.load(Ordering::SeqCst) != 0 {
        let (lock, finished) = &DONE;
        let _held = lock.lock().unwrap_or_else(|error| error.into_inner());
        finished.notify_all();
    }
}

/// Waiting allowed per title frame, over all threads.
const WAIT_BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

fn first_ask(waiting: &Pending, frame: u64) -> bool {
    let first = waiting.asked.load(Ordering::Relaxed) == u64::MAX
        && waiting
            .asked
            .compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok();
    if first {
        packfile::wake_waiters();
    }
    first
}

/// Non-blocking check for whether `p` has already finished compiling to a valid host pipeline.
pub(crate) fn is_ready(waiting: &Pending) -> bool {
    waiting.made.get().is_some_and(Option::is_some)
}

/// A completed translation or host compilation that produced no pipeline.
pub(super) fn failed(p: &Pending) -> bool {
    matches!(p.made.get(), Some(None))
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
#[inline(never)]
pub(crate) fn ready(waiting: &Arc<Pending>) -> Option<&HostPipeline> {
    let frame = frame::current();
    if first_ask(waiting, frame) {
        if let Some(base) = &waiting.base {
            // The next start makes the variant with its pipeline ([`listed`]).
            super::created::note_quad(&base.key);
        }
        if !waiting.computes() {
            // The next start keeps it resident once made ([`drawn_before`]).
            super::created::note_drawn(&waiting.key);
        } else {
            super::created::note_dispatched_compute(&waiting.key);
        }
    }
    if waiting.made.get().is_none() {
        start(waiting, REQUESTED);
        match budgeted_wait(
            waiting.blocks_draw(),
            waiting.base.is_some(),
            waiting.dropped_once.load(Ordering::Relaxed),
            pipeline_wait_budget(),
            quad_variant_waits(),
        ) {
            BudgetedWait::SkipQuadVariant => {
                // `quad_mask` variant: `draw::State::quad_pipeline` seamlessly falls
                // back to the already-compiled `base` pipeline while workers compile
                // this variant in the background. Spend 0 ms of the frame's wait
                // budget so normal pipelines keep the full budget.
            }
            BudgetedWait::Wait(allowance) => {
                wait_budgeted(waiting, frame, allowance);
                if waiting.made.get().is_none() && viking_drop::over(Arc::as_ptr(waiting) as usize)
                {
                    // This pipeline has exhausted its compile grace window;
                    // the next ask waits in full so an unknown one-time draw
                    // can never be lost forever.
                    waiting.dropped_once.store(true, Ordering::Relaxed);
                }
            }
            BudgetedWait::DefaultPath => {
                if waits_for_all() {
                    wait_for(waiting, frame);
                } else {
                    wait(waiting, frame);
                    if waiting.made.get().is_none()
                        && waiting.lasting()
                        && waiting.asked.load(Ordering::Relaxed) == frame
                    {
                        wait_lasting(waiting, frame);
                    }
                }
            }
        }
    }
    waiting.made.get()?.as_ref()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BudgetedWait {
    SkipQuadVariant,
    Wait(Duration),
    DefaultPath,
}

/// A quad mask variant that is not lasting is never waited for unless
/// `VELO_QUAD_VARIANT_WAIT=1` ([`quad_variant_waits`]), with or without a
/// wait budget: its draw has the base pipeline meanwhile
/// (`draw::State::quad_pipeline`). A lasting one (its pixel program bakes
/// into a target kept across frames) keeps the default wait: drawn whole
/// there, the pixels the mask leaves out would stay.
fn budgeted_wait(
    lasting: bool,
    is_quad_variant: bool,
    dropped_once: bool,
    allowance: Option<Duration>,
    quad_variant_waits: bool,
) -> BudgetedWait {
    if lasting {
        return BudgetedWait::DefaultPath;
    }
    if is_quad_variant && !quad_variant_waits {
        return BudgetedWait::SkipQuadVariant;
    }
    match allowance {
        Some(_) if !lasting && is_quad_variant => BudgetedWait::SkipQuadVariant,
        Some(this_budget) if !lasting && !dropped_once => BudgetedWait::Wait(this_budget),
        _ => BudgetedWait::DefaultPath,
    }
}

/// Whether a draw waits for its quad mask variant (`Pending::quad_of`)
/// being made, `VELO_QUAD_VARIANT_WAIT=1` (the earlier behaviour). By
/// default it does not: a variant not made yet is made on the thread that
/// waits for it, the title's, a graphics compile of up to 2.7 s in one run
/// at sea with the whole frame held. Drawn with its base pipeline meanwhile,
/// the draw covers the pixels the mask would leave out, for the frames until
/// the workers have made the variant.
fn quad_variant_waits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = env::var("VELO_QUAD_VARIANT_WAIT").as_deref() == Ok("1");
        if enabled {
            tracing::info!("pipelines: draws wait for their quad mask variant being made (VELO_QUAD_VARIANT_WAIT)");
        }
        enabled
    })
}

fn parse_wait_budget(contents: Option<&str>) -> Option<Duration> {
    let millis = contents?.trim().parse::<u64>().ok()?;
    (millis > 0).then(|| Duration::from_millis(millis))
}

/// Opt-in per-frame wait budget (`VELO_PIPELINE_WAIT_MS=<ms>`) for
/// non-lasting graphics pipelines. Unset or 0 keeps the default wait path.
fn pipeline_wait_budget() -> Option<Duration> {
    static BUDGET: OnceLock<Option<Duration>> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let allowance = parse_wait_budget(
            viking_drop::budget(env::var("VELO_PIPELINE_WAIT_MS").ok()).as_deref(),
        );
        if let Some(d) = allowance {
            tracing::info!(
                budget_ms = d.as_millis() as u64,
                "pipelines: graphics pipelines use per-frame worker wait budget (VELO_PIPELINE_WAIT_MS)"
            );
        }
        allowance
    })
}

/// Whether a draw or dispatch whose pipeline is being made waits for it,
/// however long that takes: nothing is dropped for a pipeline that is
/// being made. On where the title's watchdog can be fed
/// ([`feed_watchdog_at`]: this build of the title); otherwise the frame's
/// budget ([`wait`]) and the waits past it ([`wait_lasting`]).
///
/// Two cold runs dropped the first frames of work the title
/// sets up once and then carries from frame to frame (hair strands, the
/// sky's and the lights' caches), and stayed wrong minutes after every
/// pipeline was made (hair broken, the scene darker); a warm run,
/// same build, dropped almost nothing and was right. A warm run's late
/// pipeline is rare (18 first drops in all of it) and costs one load or
/// compile (a tenth of a second mostly; graphics ones are made on the
/// waiting thread), so it is waited for too.
fn waits_for_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = HEARTBEAT.load(Ordering::Relaxed) != 0;
        tracing::info!(
            on,
            "pipelines: draws and dispatches wait for every pipeline being made, however long (where the title's \
             watchdog is fed)"
        );
        on
    })
}

/// The title's watchdog heartbeat (0: not known for this build).
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn title_watchdog_known() -> bool {
    HEARTBEAT.load(Ordering::Relaxed) != 0
}

/// The title's watchdog heartbeat is at `at` (`velo_loader::watchdog_heartbeat`).
pub(crate) fn feed_watchdog_at(location: usize) {
    HEARTBEAT.store(location, Ordering::Relaxed);
    feeder();
}

/// Whether the watchdog is fed for the whole run and not only while a title
/// thread waits for a pipeline: with GPU-based validation on
/// (`VELO_D3D12_GBV` with the debug layer; [`crate::host::d3d12_gbv_on`]). Validation
/// patches every shader, a pipeline's first use then takes a third of a
/// second to a second with no title thread in [`wait_for`], and the
/// world's first frame outlasts the watchdog's 30 seconds (one run
/// was ended by the watchdog). A frame's time under validation
/// says nothing the watchdog should judge.
fn feeds_always() -> bool {
    host::d3d12_gbv_on()
}

/// Title threads waiting in [`wait_for`] now.
static IN_WAIT: AtomicU64 = AtomicU64::new(0);

/// A stretch of time in which title threads waited for pipelines
/// ([`wait_for`]), from the first wait to the last one's end with less
/// than a second between waits.
struct Episode {
    began: Instant,
    frame: u64,
    /// Library loads and compiles so far when it began, and those made by
    /// title threads ([`MADE_HERE`]).
    made: u64,
    here: u64,
    waits: u64,
    longest: Duration,
    /// When the last wait ended (`None` while one is under way).
    ended: Option<Instant>,
    /// When it was last said while under way ([`tell_episode`]).
    told: Option<Instant>,
}

static EPISODE: Mutex<Option<Episode>> = Mutex::new(None);

/// Library loads and compiles so far.
fn made_so_far() -> u64 {
    super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed)
}

/// Episodes under a second, and their milliseconds (said in the
/// "host pipelines: all made" line).
static SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Every microsecond a title thread spent in a pipeline wait scope, sampled
/// or not, including time in a compile past the frame's budget. Sequential
/// waits for one draw add up; the scopes do not nest.
static BLOCKED_US: AtomicU64 = AtomicU64::new(0);

/// [`BLOCKED_US`] in ms, for the log.
pub(crate) fn blocked_ms() -> f64 {
    BLOCKED_US.load(Ordering::Relaxed) as f64 / 1e3
}

/// [`BLOCKED_US`] in whole microseconds, for per-frame flight-recorder deltas.
pub(crate) fn blocked_us() -> u64 {
    BLOCKED_US.load(Ordering::Relaxed)
}

/// Waits for `p` until it is made: on this thread if no worker has taken
/// it, else until the worker is done. The watchdog is fed meanwhile
/// ([`feeder`]).
///
/// A compute pipeline is made here too, not put at the front of the queue
/// for a worker: in one cold run a thread that waited hid the title's next
/// dispatch, so one pipeline was made at a time (240 compute
/// pipelines, one or two in flight, 7 of the 8 workers idle). With every
/// pipeline queued at creation ([`created`]) the workers are all busy, and
/// a pipeline put at the front waited for one of them to come free; made
/// here, the title's next need is a compiler of its own beside the
/// workers. (The budgeted waits leave compute to the workers: a compile
/// can take many seconds, and those waits can end.)
fn wait_for(p: &Arc<Pending>, frame: u64) {
    let _zone = velo_tracy::zone!("pipeline: wait until made");
    feeder();
    if IN_WAIT.fetch_add(1, Ordering::Relaxed) == 0 {
        let mut episode = EPISODE.lock().unwrap_or_else(|error| error.into_inner());
        match episode.as_mut() {
            Some(this_episode) => this_episode.ended = None,
            None => {
                *episode = Some(Episode {
                    began: Instant::now(),
                    frame,
                    made: made_so_far(),
                    here: MADE_HERE.load(Ordering::Relaxed),
                    waits: 0,
                    longest: Duration::ZERO,
                    ended: None,
                    told: None,
                })
            }
        }
    }
    let started = Instant::now();
    let here = claim(p);
    if here {
        let _noted = stall::doing(Doing::PipelineMake, frame);
        make_here(p);
    } else {
        let _noted = stall::doing(Doing::PipelineWait, frame);
        if !p.is_done() {
            boost_maker(p);
            let _waiter = DoneWaiter::enter(&DONE_WAITERS);
            let (lock, finished) = &DONE;
            let mut retained = lock.lock().unwrap_or_else(|error| error.into_inner());
            let mut said = Duration::from_secs(60);
            while !p.is_done() {
                retained = finished
                    .wait_timeout(retained, Duration::from_secs(1))
                    .unwrap_or_else(|error| error.into_inner())
                    .0;
                if started.elapsed() >= said {
                    said *= 2;
                    tracing::warn!(
                        s = started.elapsed().as_secs(),
                        being_made = waiting(),
                        shaders = ?p.shaders,
                        "pipeline: a draw or dispatch is still waiting for it"
                    );
                }
            }
        }
    }
    let waited = started.elapsed();
    BLOCKED_US.fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
    if long_in_play(waited, holding_input()) {
        // Said for the first 16 and then at each power of two: which pipeline
        // a frame of the world stood for, and whether this thread made it.
        static SAID: AtomicU64 = AtomicU64::new(0);
        let nth = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if nth <= 16 || nth.is_power_of_two() {
            let (from_blob, compiled) = blobs::in_play_counts();
            tracing::info!(
                ms = waited.as_millis() as u64,
                made_by_this_thread = here,
                compute = p.computes(),
                lasting = p.lasting(),
                shaders = ?p.shaders,
                nth,
                frame,
                pso = %p.key(),
                quad = p.base.is_some(),
                base_pso = p.base.as_ref().map(|base| base.key()),
                created_in_play = from_blob.n + compiled.n,
                created_in_play_from_blob = from_blob.n,
                from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
                from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
                created_in_play_compiled = compiled.n,
                compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
                compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
                blocked_ms_total = format_args!("{:.3}", blocked_ms()),
                "pipeline: a draw or dispatch waited for its pipeline in play"
            );
        }
    }
    let mut episode = EPISODE.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(this_episode) = episode.as_mut() {
        this_episode.waits += 1;
        this_episode.longest = this_episode.longest.max(waited);
        if IN_WAIT.fetch_sub(1, Ordering::Relaxed) == 1 {
            this_episode.ended = Some(Instant::now());
        }
    } else {
        IN_WAIT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A wait for a pipeline long enough to be seen as a hitch.
const LONG_WAIT: Duration = Duration::from_millis(250);

/// Whether a wait of `waited` is said in the log ([`wait_for`]): a long one
/// once the title has its input (while it is held at its menu every draw
/// waits for the pipelines being made, and the count across the top says so).
fn long_in_play(waited: Duration, holding: bool) -> bool {
    !holding && waited >= LONG_WAIT
}

/// Ends the episode if no wait is under way and the last ended a second
/// ago or more: said in a line if it took a second or more.
fn end_episode() {
    let mut episode = EPISODE.lock().unwrap_or_else(|error| error.into_inner());
    let Some(e) = episode.as_ref() else { return };
    let Some(ended) = e.ended else { return };
    if IN_WAIT.load(Ordering::Relaxed) != 0 || ended.elapsed() < Duration::from_secs(1) {
        return;
    }
    let took = ended.duration_since(e.began);
    if took >= Duration::from_secs(1) {
        let (from_blob, compiled) = blobs::in_play_counts();
        tracing::debug!(
            frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
            first_frame = e.frame,
            s = format_args!("{:.1}", took.as_secs_f64()),
            pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
            created_in_play = from_blob.n + compiled.n,
            created_in_play_from_blob = from_blob.n,
            from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
            from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
            created_in_play_compiled = compiled.n,
            compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
            compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
            blocked_ms_total = format_args!("{:.3}", blocked_ms()),
            waits = e.waits,
            longest_s = format_args!("{:.1}", e.longest.as_secs_f64()),
            still_being_made = waiting(),
            "pipelines: title threads waited for pipelines being made"
        );
    } else {
        SHORT[0].fetch_add(1, Ordering::Relaxed);
        SHORT[1].fetch_add(took.as_millis() as u64, Ordering::Relaxed);
    }
    *episode = None;
}

/// Says an episode under way every 30 s (its end is said by
/// [`end_episode`]; in one run it never ended, and no single wait reached
/// the minute that [`wait_for`] warns at): how long so far, the pipelines
/// made meanwhile (by anyone: loaded or compiled), and who is making what.
fn tell_episode() {
    const EVERY: Duration = Duration::from_secs(30);
    let mut episode = EPISODE.lock().unwrap_or_else(|error| error.into_inner());
    let Some(e) = episode.as_mut() else { return };
    if e.told.unwrap_or(e.began).elapsed() < EVERY {
        return;
    }
    e.told = Some(Instant::now());
    let workers = WORKERS.load(Ordering::Relaxed);
    let busy = BUSY.load(Ordering::Relaxed);
    tracing::debug!(
        s = e.began.elapsed().as_secs(),
        first_frame = e.frame,
        frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
        pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
        made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
        waits_ended = e.waits,
        title_threads_waiting = IN_WAIT.load(Ordering::Relaxed),
        title_threads_making = HERE_NOW.load(Ordering::Relaxed),
        workers_making = busy,
        workers_idle = workers.saturating_sub(busy),
        being_made = waiting(),
        "pipelines: title threads are waiting for pipelines being made (every 30 s while it lasts)"
    );
}

/// Starts, once, the thread that feeds the title's watchdog twice a second
/// while pipelines are queued or being made ([`WAITING`]) or a title thread
/// waits for one, or all the time ([`feeds_always`]) (its heartbeat changes,
/// as when the title advances: the watchdog ends the title after 30 seconds
/// without a change), and ends the wait episodes ([`end_episode`]).
///
/// While the queue is not empty, and not only while a title thread waits
/// in here: at its start the title maps its memory pool for some hundred
/// frames' worth of time without ending a frame, in no call of ours, and
/// that stretch grows with what the workers compile beside it (2.3 s with
/// every pipeline loaded from its blob in one run; with the blobs refused
/// and compiled anew, 88 s in another, and three more were ended by
/// the watchdog 30 s into it with no wait of ours under way).
fn feeder() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let spawned = Builder::new().name("velo-watchdog-feed".into()).spawn(|| {
            let mut fed = false;
            loop {
                thread::sleep(Duration::from_millis(500));
                feed_tick(&mut fed);
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "title's watchdog: no thread to feed it");
        }
    });
}

fn feed_tick(fed: &mut bool) {
    let location = HEARTBEAT.load(Ordering::Relaxed);
    let pipelines = WAITING.load(Ordering::Relaxed) != 0
        || IN_WAIT.load(Ordering::Relaxed) != 0
        || QUEUE.at_phases()
        || feeds_always();
    if feeds_now(location, pipelines, stall::feeds_title_watchdog()) {
        // SAFETY: the heartbeat of this build of the title
        // (`velo_loader::watchdog_heartbeat`), an aligned
        // 8-byte value in its mapped data; the title only
        // stores times there and compares them.
        unsafe { (*(location as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) };
        FEEDS.fetch_add(1, Ordering::Relaxed);
        if pipelines && !*fed {
            *fed = true;
            if feeds_always() {
                tracing::info!(
                    "title's watchdog: fed for the whole run (GPU-based validation is on)"
                );
            } else {
                tracing::info!("title's watchdog: fed while pipelines are being made");
            }
        }
    }
    end_episode();
    tell_episode();
}

fn feeds_now(heartbeat: usize, pipelines: bool, stalled: bool) -> bool {
    heartbeat != 0 && (pipelines || stalled)
}

/// Times the watchdog was fed ([`feeder`]).
static FEEDS: AtomicU64 = AtomicU64::new(0);

/// The waits past the frame's budget ([`wait_lasting`]) go only to work
/// the title asks for once (as first made they did not):
///
/// - Only in the frame a pipeline is first asked for. A program the title
///   runs every frame asks again in the next one and loses one frame's
///   output; one it runs once has no next frame. At world entry in one cold run
///   753 pipelines' lasting work and 562 others
///   were dropped in one frame; "made after drops" showed most of them
///   running every frame (CS_ComputeImposterTransform: 16,294 dispatches
///   dropped over 54 frames), and 15 of the 17 waits were lost, at
///   4 s a frame, until the 60 s the run had were gone.
/// - The pipeline waited for goes to the front of the queue: it waited
///   behind the 1,145 asked for before it, which a 4 s wait cannot outlast.
/// - In place of 60 s per run: waits bank a quarter of the time that
///   passes, up to this, so later once-work (a character baked as it
///   streams in) still finds some, and frames are held for no more than a
///   quarter of any long stretch.
const LASTING_BANK: Duration = Duration::from_secs(8);

/// Puts `p`, asked for and not taken by a worker yet, at the front of the queue.
fn bump(waiting: &Arc<Pending>) {
    let mut queue = QUEUE.lock();
    if waiting.queue_state.load(Ordering::Relaxed) == REQUESTED {
        // The entry further back is passed over once a worker has taken it.
        queue.requested.push_front(waiting.clone());
    }
}

/// A draw or dispatch keeps what it would write when its pipeline is still
/// being made:
///
/// - A graphics pipeline no worker has taken yet is made by the title's
///   thread that waits for it, within the frame's wait ([`wait`]), not
///   behind the queued ones. In one run the workers were
///   at the compute programs a change had made new (1,757 queued), and the
///   decoration bake's first draw (`PS_BakeDecorations`) waited
///   its 500 ms for one of them to come free and was dropped: its pipeline
///   was made 0.8 s after its first bind, the driver's part in 11 ms.
///   Graphics pipelines took a driver at most 2.1 s in those runs
///   (90% under 0.45 s); compute pipelines up to 14 s (90% under 2.6 s),
///   and are left to the workers.
/// - A draw or dispatch whose loss lasts ([`Pending::lasting`]) waits on
///   past the frame's wait ([`wait_lasting`]).
///
/// Takes `p` from the queue for the calling thread to make, if it is queued
/// and no worker has taken it ([`Queue::pop`] passes it over then); whether
/// it did.
fn claim(waiting: &Pending) -> bool {
    let _queue = QUEUE.lock();
    let current_state = waiting.queue_state.load(Ordering::Relaxed);
    if current_state != QUEUED && current_state != REQUESTED {
        return false;
    }
    waiting.queue_state.store(MAKING, Ordering::Relaxed);
    true
}

/// Makes `p` on this thread ([`claim`]ed): counted as a worker counts it,
/// and the last one made says the queue ran out as a worker would (in one run
/// title threads made the last ones of world entry, and the "all
/// made" line after it never came).
///
/// Its creation is counted towards the in-play split
/// ([`super::blobs::in_play`]).
fn panic_summary(payload: &(dyn any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

/// Runs `work` inside `catch_unwind` so a panic during shader translation or
/// driver PSO creation never kills a compile worker or leaves `p.done`,
/// `BUSY`, or `WAITING` stuck forever (which would hang the menu hold).
fn make_caught(p: &Pending, workload: impl FnOnce()) {
    if let Err(payload) = panic::catch_unwind(AssertUnwindSafe(workload)) {
        tracing::error!(
            key = %p.key,
            panic = %panic_summary(&*payload),
            "pipeline: compile worker panicked; marking pipeline failed so waiters and menu hold do not hang"
        );
        p.maker.store(0, Ordering::Release);
        p.finish_with(None);
    }
}

fn make_here(waiting: &Pending) {
    HERE_NOW.fetch_add(1, Ordering::Relaxed);
    make_caught(waiting, || blobs::in_play(|| waiting.make()));
    HERE_NOW.fetch_sub(1, Ordering::Relaxed);
    MADE_HERE.fetch_add(1, Ordering::Relaxed);
    finished();
}

/// Pipelines made by the title's threads that waited for them ([`claim`]).
static MADE_HERE: AtomicU64 = AtomicU64::new(0);
/// Title threads making a pipeline now ([`make_here`]), workers making one
/// now, and workers started ([`workers`]).
static HERE_NOW: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static WORKERS: AtomicU64 = AtomicU64::new(0);

/// Pipelines being made now, by workers and by title threads.
pub(crate) fn making_now() -> u64 {
    BUSY.load(Ordering::Relaxed) + HERE_NOW.load(Ordering::Relaxed)
}

/// What all of a frame's waits past its budget may take ([`wait_lasting`]).
const LASTING_FRAME: Duration = Duration::from_secs(4);

/// Waits on for `p` after the frame's budget ([`wait`]) when what its draw
/// or dispatch writes would be lost for good: up to [`LASTING_FRAME`] for
/// all of a frame's such waits together, and what is banked
/// ([`LASTING_BANK`]), so no frame is held anywhere near the title's watchdog (about 30 s
/// without its main thread advancing, `velo-loader` `hooks`). A compute
/// pipeline is waited for, not made here: one can take a driver many
/// seconds, and a wait can end.
fn wait_lasting(waiting: &Arc<Pending>, frame: u64) {
    let _zone = velo_tracy::zone!("pipeline: wait past the frame's budget");
    /// The frame `frame_spent` is of; what was taken of it; what is
    /// banked ([`LASTING_BANK`]) and when that was last counted.
    struct Spent {
        frame: u64,
        frame_spent: Duration,
        bank: Option<(Duration, Instant)>,
    }
    static SPENT: Mutex<Spent> = Mutex::new(Spent {
        frame: u64::MAX,
        frame_spent: Duration::ZERO,
        bank: None,
    });
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|error| error.into_inner());
        if spent.frame != frame {
            (spent.frame, spent.frame_spent) = (frame, Duration::ZERO);
        }
        let current_time = Instant::now();
        let (banked, location) = spent.bank.unwrap_or((LASTING_BANK, current_time));
        let space_left = (banked + current_time.duration_since(location) / 4).min(LASTING_BANK);
        spent.bank = Some((space_left, current_time));
        let left = LASTING_FRAME
            .saturating_sub(spent.frame_spent)
            .min(space_left);
        spent.frame_spent += left;
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = banked.saturating_sub(left);
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    if !waiting.computes() && claim(waiting) {
        make_here(waiting);
    } else {
        bump(waiting);
        until_made(waiting, left);
    }
    let entire = started.elapsed();
    BLOCKED_US.fetch_add(entire.as_micros() as u64, Ordering::Relaxed);
    let waited = entire.min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|error| error.into_inner());
        if spent.frame == frame {
            spent.frame_spent = spent.frame_spent.saturating_sub(left - waited);
        }
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = (*banked + (left - waited)).min(LASTING_BANK);
        }
    }
    let kept = waiting.made.get().is_some();
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        tracing::debug!(
            frame,
            ms = waited.as_millis() as u64,
            kept,
            "pipeline: a draw or dispatch whose loss would last waited for it past the frame's budget (the first)"
        );
    });
    KEPT[usize::from(!kept)].fetch_add(1, Ordering::Relaxed);
    KEPT_MS.fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
}

/// Waits past the frames' budgets ([`wait_lasting`]) that ended with the
/// pipeline made, and those that did not; and their milliseconds.
static KEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static KEPT_MS: AtomicU64 = AtomicU64::new(0);

/// Waits until `p` is made or `left` has passed.
fn until_made(waiting: &Pending, left: Duration) {
    if waiting.is_done() {
        return;
    }
    boost_maker(waiting);
    let started = Instant::now();
    let _waiter = DoneWaiter::enter(&DONE_WAITERS);
    let (lock, finished) = &DONE;
    let mut retained = lock.lock().unwrap_or_else(|error| error.into_inner());
    while !waiting.is_done() {
        let remainder = left.saturating_sub(started.elapsed());
        if remainder.is_zero() {
            break;
        }
        retained = finished
            .wait_timeout(retained, remainder)
            .unwrap_or_else(|error| error.into_inner())
            .0;
    }
}

/// The key of the quad mask variant of the pipeline with `key`.
fn quad_key(lookup_key: &str) -> String {
    blake3::hash(format!("{lookup_key} quad mask").as_bytes()).to_hex()[..32].to_owned()
}

/// Catalog identities normally fit in their decoded bytes. Keep unfamiliar
/// keys intact for compatibility.
#[derive(Debug, Eq, Hash, PartialEq)]
pub(super) enum CompactKey<T> {
    Hex(T),
    Other(Box<str>),
}

pub(super) type PipelineKey = CompactKey<[u8; 16]>;
pub(super) type ShaderKey = CompactKey<u64>;

impl PipelineKey {
    pub(super) fn parse(lookup_key: &str) -> Self {
        if lookup_key.len() == 32
            && lookup_key.bytes().all(|byte| byte.is_ascii_hexdigit())
            && let Ok(value) = u128::from_str_radix(lookup_key, 16)
        {
            return Self::Hex(value.to_be_bytes());
        }
        Self::Other(lookup_key.into())
    }
}

impl ShaderKey {
    pub(super) fn parse(lookup_key: &str) -> Self {
        if lookup_key.len() == 16
            && lookup_key.bytes().all(|byte| byte.is_ascii_hexdigit())
            && let Ok(value) = u64::from_str_radix(lookup_key, 16)
        {
            return Self::Hex(value);
        }
        Self::Other(lookup_key.into())
    }

    pub(super) fn from_digest(digest: blake3::Hash) -> Self {
        Self::Hex(u64::from_be_bytes(
            digest.as_bytes()[..8].try_into().unwrap(),
        ))
    }
}

/// Title pipelines by key: the title's creation of one the list named
/// gets the one queued or made already, and so does a second creation of
/// the same.
static SHARED: Mutex<Option<HashMap<PipelineKey, Arc<Pending>>>> = Mutex::new(None);

/// The one pipeline with `p`'s key.
pub(crate) fn shared(waiting: Pending) -> Arc<Pending> {
    let mut shared = SHARED.lock().unwrap_or_else(|error| error.into_inner());
    shared
        .get_or_insert_with(HashMap::new)
        .entry(PipelineKey::parse(waiting.key()))
        .or_insert_with(|| Arc::new(waiting))
        .clone()
}

/// Hands `p` to the workers unless it is queued or made, or one of its
/// shaders is skipped (`VELO_SKIP_PIPELINES`).
fn queue(waiting: &Arc<Pending>) {
    // One made and released already has its blob: its first draw makes it.
    if waiting.warmed.load(Ordering::Relaxed) {
        return;
    }
    if skipped_shader(&waiting.shaders).is_none() && !waiting.shaders.is_empty() {
        if prewarms(waiting) {
            start(waiting, QUEUED);
        } else if !waiting.drain_queued.swap(true, Ordering::Relaxed) {
            DEFERRED.fetch_add(1, Ordering::Relaxed);
            if drains_left_out(prewarm_tier(), deferred_drain) {
                QUEUE.defer(waiting);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrewarmTier {
    Full,
    Essential,
    Fast,
    Off,
}

fn drains_left_out(tier: PrewarmTier, drain: impl FnOnce() -> bool) -> bool {
    tier != PrewarmTier::Off && drain()
}

static DEFERRED: AtomicU64 = AtomicU64::new(0);
static DRAINED_DEFERRED: AtomicU64 = AtomicU64::new(0);
const DRAIN_WORKERS: usize = 2;
const DEFERRED_SCAN: usize = 32;
const DRAIN_RETRY: Duration = Duration::from_secs(1);

fn deferred_drain() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_deferred_drain(env::var("VELO_DEFERRED_DRAIN").ok().as_deref());
        tracing::info!(
            on,
            "pipelines: pipelines the prewarm tier leaves out are made in the background once the title has its \
             input (VELO_DEFERRED_DRAIN=0 to disable)"
        );
        on
    })
}

fn parse_deferred_drain(value: Option<&str>) -> bool {
    !matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

fn drains_deferred(
    worker_thread: usize,
    workers: usize,
    play_cap: usize,
    waiting: u64,
    bulk: bool,
    demand_only: bool,
) -> bool {
    worker_thread < workers.min(play_cap).saturating_sub(1).min(DRAIN_WORKERS)
        && waiting == 0
        && !bulk
        && !demand_only
}

fn say_deferred_drained() {
    static SAID: Once = Once::new();
    SAID.call_once(|| {
        tracing::info!(
            drained = DRAINED_DEFERRED.load(Ordering::Relaxed),
            deferred = DEFERRED.load(Ordering::Relaxed),
            "pipelines: the background drain of pipelines the prewarm tier left out is done"
        );
    });
}

fn prewarm_tier() -> PrewarmTier {
    static TIER: OnceLock<PrewarmTier> = OnceLock::new();
    *TIER.get_or_init(|| {
        let tier = parse_prewarm_tier(env::var("VELO_PREWARM_TIER").ok().as_deref());
        tracing::info!(
            ?tier,
            "pipelines: prewarm tier (VELO_PREWARM_TIER=full|essential|fast|off)"
        );
        tier
    })
}

fn parse_prewarm_tier(value: Option<&str>) -> PrewarmTier {
    match value
        .map(|this_value| this_value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("essential") => PrewarmTier::Essential,
        Some("fast") => PrewarmTier::Fast,
        Some("off" | "none" | "0") => PrewarmTier::Off,
        _ => PrewarmTier::Full,
    }
}

fn prewarms(waiting: &Pending) -> bool {
    match prewarm_tier() {
        PrewarmTier::Full => true,
        PrewarmTier::Off => false,
        PrewarmTier::Essential => essential(waiting, drawn_or_quad()),
        PrewarmTier::Fast => fast_or_essential(
            waiting,
            HEARTBEAT.load(Ordering::Relaxed) != 0,
            dispatched_compute(),
            drawn_or_quad(),
        ),
    }
}

fn fast_or_essential(
    waiting: &Pending,
    syncs_first_dispatch: bool,
    dispatched: &HashSet<String>,
    drawn: &HashSet<String>,
) -> bool {
    if !syncs_first_dispatch || dispatched.is_empty() {
        static FELL_BACK: Once = Once::new();
        FELL_BACK.call_once(|| {
            tracing::info!(
                syncs_first_dispatch,
                dispatched = dispatched.len(),
                "pipelines: VELO_PREWARM_TIER=fast prewarms the essential tier (no watchdog heartbeat or no dispatched \
                 compute list yet)"
            );
        });
        return essential(waiting, drawn);
    }
    let lookup_key = waiting.base.as_ref().map_or(&waiting.key, |base| &base.key);
    waiting.bakes()
        || waiting.shaders.iter().any(|shader| shader.cull)
        || drawn.contains(lookup_key)
        || (waiting.computes() && dispatched.contains(&waiting.key))
}

fn dispatched_compute() -> &'static HashSet<String> {
    static KEYS: OnceLock<HashSet<String>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let keys = super::created::dispatched_compute();
        tracing::info!(
            dispatched = keys.len(),
            "pipelines: compute pipelines earlier runs dispatched"
        );
        keys
    })
}

fn essential(waiting: &Pending, drawn: &HashSet<String>) -> bool {
    let lookup_key = waiting.base.as_ref().map_or(&waiting.key, |base| &base.key);
    waiting.computes()
        || waiting.bakes()
        || waiting.shaders.iter().any(|shader| shader.cull)
        || drawn.contains(lookup_key)
}

fn drawn_or_quad() -> &'static HashSet<String> {
    static KEYS: OnceLock<HashSet<String>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut keys = super::created::drawn();
        keys.extend(super::created::quads());
        keys
    })
}

/// At the title's creation of a pipeline: the one with its key, queued for
/// the workers. The first creation starts the listed ones ([`listed`]).
pub(crate) fn created(waiting: Pending) -> Arc<Pending> {
    static LISTED: Once = Once::new();
    LISTED.call_once(listed);
    CREATED[usize::from(waiting.computes())].fetch_add(1, Ordering::Relaxed);
    let shared_result = shared(waiting);
    queue(&shared_result);
    shared_result
}

/// Queues every pipeline the list of earlier runs names
/// (`super::created`), on a thread of its own, and starts the progress
/// ([`progress`]). The title creates its first pipelines in its first
/// seconds, before its menu; from then the workers have the whole set, the
/// second batch included, which the title itself creates only when its
/// world loads.
///
/// Prewarm quad mask variants ([`Pending::quad_of`]) only for pipeline
/// keys a previous draw requested. Many pipelines share render targets
/// with fading draws but never use the mask. A first request for a new
/// variant is handled by [`ready`], including its usual cache lookup.
/// Opt-in `VELO_PIPELINE_DEMAND_ONLY=1`: skip menu hold and speculative
/// background precompilation so only scene-requested pipelines are compiled.
fn demand_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        matches!(
            std::env::var("VELO_PIPELINE_DEMAND_ONLY")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("1" | "true" | "on" | "yes")
        )
    })
}

fn listed() {
    if demand_only() {
        LISTED_QUEUED.store(true, Ordering::Relaxed);
        drivercache::gameplay_entered_unheld();
        tracing::info!("pipelines: demand-only mode active (VELO_PIPELINE_DEMAND_ONLY=1)");
        return;
    }
    QUEUE.set_hold(true);
    let spawned = Builder::new()
        .name("velo-pipelines-listed".into())
        .spawn(|| {
            let began = Instant::now();
            let catalog = super::created::container_catalog();
            let mut stored =
                ListedShaders::from_catalog(&catalog, super::created::guest_shader_mmap());
            let with_variant = super::created::quads();
            let [mut queued, mut variants, mut without_shader] = [0u64; 3];
            let (recipe_bytes, recipes_mapped) = super::created::visit_list(|listed, states| {
                let shaders: Option<Vec<Arc<Shader>>> = listed
                    .shaders
                    .iter()
                    .map(|(stage, digest)| stored.resolve(stage, digest))
                    .collect();
                let Some(shaders) = shaders else {
                    without_shader += 1;
                    return;
                };
                let shared_result = shared(Pending::new(shaders, listed.intern_graphics(states)));
                queue(&shared_result);
                queued += 1;
                if shared_result.graphics.is_some() && with_variant.contains(shared_result.key()) {
                    queue(&shared(Pending::quad_of(&shared_result)));
                    variants += 1;
                }
            });
            tracing::info!(
                listed = queued + without_shader,
                queued,
                deferred_to_first_draw = DEFERRED.load(Ordering::Relaxed),
                quad_mask_variants = variants,
                without_a_stored_shader = without_shader,
                recipe_bytes,
                recipes_mapped,
                shader_catalog_bytes = catalog.full_len(),
                shader_catalog_mapped = catalog.mapped(),
                ms = began.elapsed().as_millis() as u64,
                "pipelines: those of the title's creations in earlier runs are queued"
            );
            LISTED_QUEUED.store(true, Ordering::Relaxed);
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread to queue the listed ones");
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    }
    progress();
}

/// Whether [`listed`] has queued all it had.
static LISTED_QUEUED: AtomicBool = AtomicBool::new(false);

/// Whether the title is kept at its menu ([`holding_input`]).
static HOLD: AtomicBool = AtomicBool::new(false);

/// Whether the title gets no input yet: from its first creation of a
/// pipeline until the workers' queue has been empty for [`HOLD_EMPTY`]
/// with the listed pipelines queued. The title's menu shows and its world
/// does not start; the menu's own first batch is created within 4 s of
/// the first creation (58,003 graphics pipelines), far
/// faster than the workers make it, so a queue that long empty has no
/// more coming before a button is pressed. Held once: the pipelines the title creates
/// later (the second batch of a first run, with no list; tens in play)
/// are made beside the title.
pub fn holding_input() -> bool {
    !demand_only() && HOLD.load(Ordering::Relaxed)
}

const HOLD_EMPTY: Duration = Duration::from_secs(3);

/// Signalled only when the last queued pipeline is finished ([`finished`]),
/// for [`wait_until_all_made`]: on `DONE` the title's thread would wake at
/// every pipeline made, thousands at world entry.
static DRAINED: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Whether [`wait_until_all_made`] waits for queued pipelines (`VELO_PIPELINE_WAIT=0`: no).
fn waits_for_phases() -> bool {
    static WAITS: OnceLock<bool> = OnceLock::new();
    *WAITS.get_or_init(|| env::var_os("VELO_PIPELINE_WAIT").is_none_or(|value| value != "0"))
}

/// With at most this many pipelines left and no progress for [`STUCK_AFTER`],
/// stop blocking the title's startup on the remaining compiles.
const STUCK_LEFT: u64 = 16;
const STUCK_AFTER: Duration = Duration::from_secs(90);

/// Waits until `waiting` reaches 0, signalled on `done` under `lock` by
/// whoever brings it there ([`finished`]), with a periodic 1 s check for
/// stalled compiles (`left <= STUCK_LEFT` with no progress for `stuck_after`).
fn await_drained(
    lock: &Mutex<()>,
    done: &Condvar,
    waiting: &AtomicU64,
    finished: &AtomicU64,
    stuck_after: Duration,
) -> u64 {
    let mut latest = (finished.load(Ordering::Relaxed), Instant::now());
    let mut retained = lock.lock().unwrap_or_else(|error| error.into_inner());
    loop {
        let left = waiting.load(Ordering::Relaxed);
        if left == 0 {
            return 0;
        }
        let now_finished = finished.load(Ordering::Relaxed);
        if now_finished != latest.0 {
            latest = (now_finished, Instant::now());
        } else if left <= STUCK_LEFT && latest.1.elapsed() >= stuck_after {
            return left;
        }
        let (lock_guard, _) = done
            .wait_timeout(retained, Duration::from_secs(1))
            .unwrap_or_else(|error| error.into_inner());
        retained = lock_guard;
    }
}

/// Returns when no pipeline is queued or being made: called on the
/// title's thread where the title itself waits for all its pipeline jobs,
/// at the end of the routine that builds its render phases
/// (`frame_render_phases_create`).
/// That routine's constructors create the
/// title's second batch, some 23,500 pipelines, after the start is
/// pressed, and then wait with no limit for the console's compiles; here
/// a creation returns at once, so that wait is over at once and the world
/// started 23 s later with the batch still being made. In a run whose
/// list named the batch ([`listed`]) the queue is empty by then, and this
/// returns at once; in a first run the title stands on its loading screen
/// until the batch is made, the count at the top ([`progress`]).
pub fn wait_until_all_made() {
    if !waits_for_phases() {
        return;
    }
    let began = Instant::now();
    let waiting = WAITING.load(Ordering::Relaxed);
    feeder();
    let phase = QUEUE.phase_wait();
    let left = await_drained(&DRAINED.0, &DRAINED.1, &WAITING, &FINISHED, STUCK_AFTER);
    drop(phase);
    if left > 0 {
        tracing::warn!(left, "pipelines: stuck, the title goes on without them");
    }
    tracing::info!(
        queued_at_its_start = waiting,
        ms = began.elapsed().as_millis() as u64,
        "pipelines: the title's render phases are built, it was held until every queued pipeline was made"
    );
}

/// Pipelines made of those ever queued (by workers and by title threads).
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// One left the queue made.
fn finished() {
    FINISHED.fetch_add(1, Ordering::Relaxed);
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        // The last one out wakes [`wait_until_all_made`]: signalled under
        // DRAINED's lock, after the decrement, so a waiter that checked
        // WAITING under the same lock cannot miss it between its check
        // and its wait.
        {
            let (lock, drained) = &DRAINED;
            let _held = lock.lock().unwrap_or_else(|error| error.into_inner());
            drained.notify_all();
        }
        say_drained();
    }
}

/// Starts the thread that shows the queue's progress across the top of
/// the picture while pipelines are being made, a bar and "made / of" for
/// the batch since the queue was last empty (while the title is held, and
/// later for a batch of [`SHOWN_FROM`] or more), and that ends the hold.
fn progress() {
    let spawned = Builder::new()
        .name("velo-pipelines-progress".into())
        .spawn(|| {
            // What was finished when the batch began, and since when the queue is empty.
            let mut batch_from = FINISHED.load(Ordering::Relaxed);
            let mut batch_made_from = super::blobs::MADE.load(Ordering::Relaxed);
            let mut batch_loaded_from = super::blobs::LOADED.load(Ordering::Relaxed);
            let mut empty_since: Option<Instant> = None;
            let mut displayed: Option<(u64, u64, bool)> = None;
            let mut last_commit_sample = Instant::now();
            let mut commit_warning_active = false;
            let bench = ingame::bench_mode(env::vars());
            loop {
                thread::sleep(Duration::from_millis(250));
                if last_commit_sample.elapsed() >= COMMIT_SAMPLE_INTERVAL {
                    last_commit_sample = Instant::now();
                    if let Some(commit) = SystemCommit::sample() {
                        if keep_graphics_pipelines() {
                            let low = commit.headroom() < LOW_COMMIT_HEADROOM_BYTES;
                            if low && !commit_warning_active {
                                commit.report(LOW_COMMIT_HEADROOM_BYTES, "running");
                            }
                            commit_warning_active = low;
                        }
                        apply_drawn_commit_guard(&commit);
                    }
                }
                let waiting = WAITING.load(Ordering::Relaxed);
                let made = FINISHED.load(Ordering::Relaxed).saturating_sub(batch_from);
                let of = made + waiting;
                let compiled = super::blobs::MADE
                    .load(Ordering::Relaxed)
                    .saturating_sub(batch_made_from);
                let loaded = super::blobs::LOADED
                    .load(Ordering::Relaxed)
                    .saturating_sub(batch_loaded_from);
                let loading_cache = loaded > 0 && loaded >= compiled;
                let hold = HOLD.load(Ordering::Relaxed);
                if waiting == 0 {
                    let since = *empty_since.get_or_insert_with(Instant::now);
                    if hold
                        && LISTED_QUEUED.load(Ordering::Relaxed)
                        && since.elapsed() >= HOLD_EMPTY
                    {
                        QUEUE.set_hold(false);
                        drivercache::gameplay_entered();
                        lower_all_workers_below_normal();
                        tracing::info!(
                            made,
                            resident_graphics = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
                            loaded_with_blob = super::blobs::LOADED.load(Ordering::Relaxed),
                            skipped_with_blob = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
                            created_without_blob = super::blobs::MADE.load(Ordering::Relaxed),
                            "pipelines: every queued one is made, the title gets its input"
                        );
                        if preload_asked(env::var("VELO_PRELOAD").ok().as_deref()) {
                            preload_done(made);
                        }
                        start_post_warmup();
                    }
                    if !HOLD.load(Ordering::Relaxed) {
                        batch_from = FINISHED.load(Ordering::Relaxed);
                        batch_made_from = super::blobs::MADE.load(Ordering::Relaxed);
                        batch_loaded_from = super::blobs::LOADED.load(Ordering::Relaxed);
                        ingame::end_prewarm();
                        if displayed.take().is_some() {
                            overlay::hide_top();
                        }
                        continue;
                    }
                } else {
                    empty_since = None;
                }
                if hold || waiting > 0 {
                    if loading_cache {
                        progress::emit(
                            "loading_cache",
                            made,
                            of,
                            &format!("Loading shader cache ({made} / {of})..."),
                        );
                    } else {
                        progress::emit(
                            "prewarm",
                            made,
                            of,
                            &format!("Warming shaders ({made} / {of})..."),
                        );
                    }
                }
                let loading_screen = !bench && ingame::on_loading_screen();
                let look = prewarm_look(
                    hold,
                    waiting,
                    of,
                    loading_screen,
                    show_compile_banner_in_gameplay() && perf::shader_toast(),
                );
                let native = !bench && ingame::draws_prewarm();
                let legacy = match look {
                    Some(look) if native => {
                        ingame::report_prewarm(PrewarmReport::active(
                            made,
                            of,
                            loading_cache,
                            look,
                        ));
                        false
                    }
                    Some(_) => {
                        ingame::report_prewarm(PrewarmReport::IDLE);
                        true
                    }
                    None => {
                        ingame::end_prewarm();
                        false
                    }
                };
                if legacy && displayed != Some((made, of, loading_cache)) {
                    displayed = Some((made, of, loading_cache));
                    overlay::show_at_top(progress_panel(made, of, loading_cache));
                } else if !legacy && displayed.take().is_some() {
                    overlay::hide_top();
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread for their progress, the title is not held at its menu");
        QUEUE.set_hold(false);
        drivercache::gameplay_entered_unheld();
        lower_all_workers_below_normal();
    }
}

/// A batch smaller than this after the hold is not shown: a handful
/// made in play would flash the bar.
const SHOWN_FROM: u64 = 10;

pub(crate) fn prewarm_look(
    hold: bool,
    waiting: u64,
    of: u64,
    loading_screen: bool,
    banner: bool,
) -> Option<PrewarmLook> {
    if hold || (waiting > 0 && of >= SHOWN_FROM && loading_screen) {
        Some(PrewarmLook::Boot)
    } else if banner && of >= SHOWN_FROM {
        Some(PrewarmLook::Banner)
    } else {
        None
    }
}

/// Whether the shader-compile banner may appear during active gameplay (`!hold`).
/// Hidden by default so background compiles do not intrude during play; opt in via `VELO_COMPILE_BANNER=1`.
fn show_compile_banner_in_gameplay() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        env::var("VELO_COMPILE_BANNER").ok().is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "on" | "true" | "yes"
            )
        })
    })
}

/// The progress panel: the count, and a bar under it, the panel widened
/// for a title longer than the English one ([`crate::overlay::Panel::fit`]).
fn progress_panel(created: u64, of: u64, loading_cache: bool) -> crate::overlay::Panel {
    use crate::overlay::{Band, Panel, Row, Span, Tone};
    const COLUMNS: u16 = 40;
    let lookup_key = if loading_cache {
        "overlay.loading_pipelines"
    } else {
        "overlay.compiling_pipelines"
    };
    let title = i18n::text(lookup_key);
    let total = format!("{created} / {of}");
    let count_w = i18n::display_width(&total) as u16;
    let filled = if of == 0 {
        u16::MAX
    } else {
        (created * u64::from(u16::MAX) / of) as u16
    };
    Panel {
        columns: COLUMNS,
        rows: vec![
            Row {
                band: Band::Plain,
                spans: vec![
                    Span {
                        column: 0,
                        text: title.into(),
                        tone: Tone::Text,
                    },
                    Span {
                        column: COLUMNS.saturating_sub(count_w),
                        text: total,
                        tone: Tone::Value,
                    },
                ],
            },
            Row {
                band: Band::Meter {
                    parts: vec![(filled, [120, 170, 255])],
                    mark: None,
                    thick: 4,
                },
                spans: Vec::new(),
            },
        ],
    }
    .fit(COLUMNS)
}

/// Title pipelines created (with shaders): graphics and mesh, compute.
static CREATED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` while frame `frame` has budget left ([`WAIT_BUDGET`]).
///
/// The frame's budget is one for all threads together: a thread that
/// waits takes what is left of it and gives back what it did not use.
/// Counted only when a wait had ended, the budget was one per thread: each
/// of the title's five recording threads began its first wait of a frame
/// with nothing counted yet and waited the whole half second, 2.5 s of
/// waiting in every frame in which pipelines were being made (several runs:
/// "2504 ms waiting for pipelines" in each such frame).
/// The frame a wait budget belongs to (none before the first wait) and what
/// was waited of it, or is taken by a thread waiting now.
type FrameSpent = (Option<u64>, Duration);

/// The budget is the newest frame's: a thread still recording an older
/// frame when a newer one has begun gets nothing (#4270).
fn run_with_frame_budget(
    spent_lock: &Mutex<FrameSpent>,
    allowance: Duration,
    frame: u64,
    callback: impl FnOnce(Duration),
) {
    let left = {
        let mut spent = spent_lock.lock().unwrap_or_else(|error| error.into_inner());
        match spent.0 {
            Some(newest) if frame < newest => Duration::ZERO,
            Some(newest) if frame == newest => {
                let left = allowance.saturating_sub(spent.1);
                spent.1 += left;
                left
            }
            // No frame yet, or a newer one: its budget begins, taken whole.
            _ => {
                *spent = (Some(frame), allowance);
                allowance
            }
        }
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    callback(left);
    let entire = started.elapsed();
    BLOCKED_US.fetch_add(entire.as_micros() as u64, Ordering::Relaxed);
    let waited = entire.min(left);
    {
        let mut spent = spent_lock.lock().unwrap_or_else(|error| error.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == Some(frame) {
            spent.1 = spent.1.saturating_sub(left - waited);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        entire.as_micros() as u64,
    );
}

fn wait(waiting: &Pending, frame: u64) {
    let _zone = velo_tracy::zone!("pipeline: wait in the frame's budget");
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now).
    static SPENT: Mutex<FrameSpent> = Mutex::new((None, Duration::ZERO));
    run_with_frame_budget(&SPENT, WAIT_BUDGET, frame, |left| {
        // (A graphics pipeline takes a driver well under the budget mostly;
        // one made here can take longer, and the frame's budget is spent then.)
        if !waiting.computes() && claim(waiting) {
            make_here(waiting);
        } else {
            until_made(waiting, left);
        }
    });
}

/// Waits up to `budget` per title frame (shared across all threads) for a
/// worker to finish `p`, never calling `make_here()` on the title thread.
fn wait_budgeted(waiting: &Pending, frame: u64, allowance: Duration) {
    let _zone = velo_tracy::zone!("pipeline: budgeted worker wait");
    static SPENT: Mutex<FrameSpent> = Mutex::new((None, Duration::ZERO));
    run_with_frame_budget(&SPENT, allowance, frame, |left| {
        until_made(waiting, left);
    });
}

/// Where a pipeline stands with the makers.
const NOT_QUEUED: u8 = 0;
/// Listed, or created by the title, and asked for by nothing yet.
const QUEUED: u8 = 1;
/// A draw or dispatch asks for it now ([`ready`]): ahead of the queued.
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

/// How far into either background lane to look past in-flight shader compiles.
const SHADER_SCAN: usize = 256;

struct Queue {
    compute_queued: VecDeque<Arc<Pending>>,
    queued: VecDeque<Arc<Pending>>,
    requested: VecDeque<Arc<Pending>>,
    deferred: VecDeque<Arc<Pending>>,
    /// One bit per worker making a compute pipeline, including requested work.
    compute_in_flight: u64,
    /// Every shader a popped pipeline had ([`Pending::stage_keys`]): the
    /// first pipeline with one has the driver compile it.
    started: BTreeSet<usize>,
    /// Of those, the ones the first pipeline is still being made with, and
    /// by which worker, until it returns to the queue ([`Queue::done`]).
    compiling: Vec<(usize, usize)>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            compute_queued: VecDeque::new(),
            queued: VecDeque::new(),
            requested: VecDeque::new(),
            deferred: VecDeque::new(),
            compute_in_flight: 0,
            started: BTreeSet::new(),
            compiling: Vec::new(),
        }
    }

    /// Releases the worker's last claim before it takes work or sleeps.
    fn done(&mut self, worker_thread: usize) {
        self.compute_in_flight &= !(1 << worker_thread);
        self.compiling.retain(|&(item, _)| item != worker_thread);
    }

    /// Queues a pipeline, or puts a queued one among those asked for.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, waiting: &Arc<Pending>, priority: u8) -> Option<bool> {
        let previous = waiting.queue_state.load(Ordering::Relaxed);
        if previous >= priority {
            return None;
        }
        waiting.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED {
            self.requested.push_back(waiting.clone());
        } else {
            let lane = if waiting.computes() {
                &mut self.compute_queued
            } else {
                &mut self.queued
            };
            Self::enqueue_background(lane, waiting, holding_input());
        }
        Some(previous == NOT_QUEUED)
    }

    // Pipelines queued before listed() began arrived in FIFO order. Establish
    // the same stable order that partition_point requires for later arrivals.
    fn order_for_hold(&mut self) {
        for lane in [&mut self.compute_queued, &mut self.queued] {
            lane.make_contiguous()
                .sort_by_key(|contiguous| Reverse(contiguous.largest_stage()));
        }
    }

    // Entries arrive while the workers are already draining the queue.
    // Longest first during startup only. Keep equal-sized pipelines in arrival order.
    fn enqueue_background(lane: &mut VecDeque<Arc<Pending>>, waiting: &Arc<Pending>, hold: bool) {
        if hold {
            let raw_bytes = waiting.largest_stage();
            let location = lane.partition_point(|another| another.largest_stage() >= raw_bytes);
            lane.insert(location, waiting.clone());
        } else {
            lane.push_back(waiting.clone());
        }
    }

    #[cfg(test)]
    fn pop(
        &mut self,
        worker_thread: usize,
        workers: usize,
        demand_only: bool,
    ) -> Option<Arc<Pending>> {
        self.pop_job(worker_thread, workers, demand_only)
            .map(|(p, _)| p)
    }

    fn pop_job(
        &mut self,
        worker_thread: usize,
        workers: usize,
        demand_only: bool,
    ) -> Option<(Arc<Pending>, bool)> {
        // A requested entry can have been claimed by a title thread ([`claim`]).
        let requested = iter::from_fn(|| self.requested.pop_front())
            .find(|item| item.queue_state.load(Ordering::Relaxed) == REQUESTED);
        let from_requested = requested.is_some();
        let p = if demand_only {
            requested?
        } else {
            requested.or_else(|| self.pop_background(workers))?
        };
        self.take(worker_thread, &p);
        Some((p, from_requested))
    }

    fn take(&mut self, worker_thread: usize, waiting: &Arc<Pending>) {
        if waiting.computes() {
            self.compute_in_flight |= 1 << worker_thread;
        }
        for lookup_key in waiting.stage_keys() {
            if self.started.insert(lookup_key) {
                self.compiling.push((worker_thread, lookup_key));
            }
        }
        waiting.queue_state.store(MAKING, Ordering::Relaxed);
        waiting
            .maker
            .store(worker_id(worker_thread), Ordering::Release);
    }

    fn pop_deferred(&mut self, worker_thread: usize) -> Option<Arc<Pending>> {
        for _ in 0..DEFERRED_SCAN {
            let pop_front_result = self.deferred.pop_front()?;
            let untouched = pop_front_result.queue_state.load(Ordering::Relaxed) == NOT_QUEUED
                && !pop_front_result.warmed.load(Ordering::Relaxed)
                && pop_front_result.made.get().is_none();
            if untouched {
                self.take(worker_thread, &pop_front_result);
                return Some(pop_front_result);
            }
        }
        None
    }

    fn pop_background(&mut self, workers: usize) -> Option<Arc<Pending>> {
        for lane in [&mut self.compute_queued, &mut self.queued] {
            while lane
                .front()
                .is_some_and(|value| value.queue_state.load(Ordering::Relaxed) != QUEUED)
            {
                lane.pop_front();
            }
        }
        // Reserve roughly a third of the pool for graphics while both lanes
        // have work, with at least one slot for compute.
        let compute_cap = workers.saturating_sub((workers / 3).max(1)).max(1);
        let can_compute =
            self.queued.is_empty() || (self.compute_in_flight.count_ones() as usize) < compute_cap;
        if can_compute && let Some(p) = self.pop_compute() {
            return Some(p);
        }
        if let Some(p) = Self::pop_unconflicted(&mut self.queued, &self.compiling) {
            return Some(p);
        }
        // Bounded scans can find only conflicts. The eligible lanes still
        // make progress in queue order (#4434).
        if can_compute && let Some(p) = self.compute_queued.pop_front() {
            return Some(p);
        }
        self.queued.pop_front()
    }

    fn pop_compute(&mut self) -> Option<Arc<Pending>> {
        Self::pop_unconflicted(&mut self.compute_queued, &self.compiling)
    }

    fn pop_unconflicted(
        lane: &mut VecDeque<Arc<Pending>>,
        compiling: &[(usize, usize)],
    ) -> Option<Arc<Pending>> {
        if compiling.is_empty() {
            return lane.pop_front();
        }
        let location = lane.iter().take(SHADER_SCAN).position(|this_lane| {
            this_lane.queue_state.load(Ordering::Relaxed) == QUEUED
                && !this_lane
                    .stage_keys()
                    .any(|item| compiling.iter().any(|&(_, this_item)| this_item == item))
        })?;
        lane.remove(location)
    }
}

struct CompileQueue {
    queue: Mutex<Queue>,
    available: Condvar,
    // The gameplay cap's workers have their own wakeup even when extra
    // workers went idle under the hold or before the present threshold.
    extra_available: Condvar,
    phase_waiters: AtomicUsize,
}

impl CompileQueue {
    const fn new() -> Self {
        Self {
            queue: Mutex::new(Queue::new()),
            available: Condvar::new(),
            extra_available: Condvar::new(),
            phase_waiters: AtomicUsize::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn wake_all(&self) {
        self.available.notify_all();
        self.extra_available.notify_all();
    }

    fn wake_for_queued_work(&self) {
        let queue = self.lock();
        if bulk_building()
            && (!queue.requested.is_empty()
                || (!demand_only()
                    && (!queue.compute_queued.is_empty() || !queue.queued.is_empty())))
        {
            self.available.notify_one();
            self.extra_available.notify_one();
        }
    }

    fn set_hold(&self, holding: bool) {
        let mut queue = self.lock();
        if holding {
            queue.order_for_hold();
        }
        HOLD.store(holding, Ordering::Relaxed);
        if holding {
            self.wake_all();
        }
    }

    fn at_phases(&self) -> bool {
        self.phase_waiters.load(Ordering::Relaxed) != 0
    }

    fn defer(&self, waiting: &Arc<Pending>) {
        let mut queue = self.lock();
        queue.deferred.push_back(waiting.clone());
        self.available.notify_one();
    }

    fn phase_wait(&self) -> PhaseWait<'_> {
        // Serialize changes with queue claims and the condition-variable wait.
        let _queue = self.lock();
        if self.phase_waiters.fetch_add(1, Ordering::Relaxed) == 0 {
            self.wake_all();
        }
        PhaseWait(self)
    }

    fn next(
        &self,
        worker_thread: usize,
        play_cap: usize,
        demand_only: bool,
        chosen_mode: impl Fn() -> (usize, bool),
        waiting: impl Fn() -> u64,
        check_headroom: impl Fn(),
        mut hydration: Option<&mut hydrate::Pass>,
    ) -> (Arc<Pending>, Lane) {
        let available = if worker_thread < play_cap {
            &self.available
        } else {
            &self.extra_available
        };
        let mut queue = self.lock();
        queue.done(worker_thread);
        loop {
            let (mut workers, mut bulk) = chosen_mode();
            if worker_thread >= 2 && worker_thread < workers && bulk {
                drop(queue);
                check_headroom();
                queue = self.lock();
                (workers, bulk) = chosen_mode();
            }
            if worker_thread < workers
                && let Some((p, requested)) = queue.pop_job(worker_thread, workers, demand_only)
            {
                return (
                    p,
                    if requested {
                        Lane::Requested
                    } else {
                        Lane::Queued
                    },
                );
            }
            let has_deferred = !queue.deferred.is_empty() && worker_thread < DRAIN_WORKERS;
            if has_deferred
                && drains_deferred(
                    worker_thread,
                    workers,
                    play_cap,
                    waiting(),
                    bulk,
                    demand_only,
                )
            {
                drop(queue);
                let space_left = Headroom::sample();
                queue = self.lock();
                let (workers, bulk) = chosen_mode();
                if !drains_deferred(
                    worker_thread,
                    workers,
                    play_cap,
                    waiting(),
                    bulk,
                    demand_only,
                ) {
                    continue;
                }
                if !space_left.short(true) {
                    if let Some(p) = queue.pop_deferred(worker_thread) {
                        return (p, Lane::Deferred);
                    }
                    if queue.deferred.is_empty() {
                        say_deferred_drained();
                    }
                    continue;
                }
            }

            let mut retry = has_deferred.then_some(DRAIN_RETRY);
            if let Some(pass) = hydration.as_deref_mut()
                && !pass.exhausted()
            {
                let (active, bulk) = chosen_mode();
                if worker_thread < active && !bulk && pass.delay().is_zero() && hydrate::idle() {
                    drop(queue);
                    let prepared = pass.prepare();
                    queue = self.lock();
                    let (active, bulk) = chosen_mode();
                    if waiting() != 0 {
                        continue;
                    }
                    if prepared
                        && worker_thread < active
                        && !bulk
                        && hydrate::idle()
                        && let Some(p) = pass.claim(&mut queue, worker_thread)
                    {
                        return (p, Lane::Hydrate);
                    }
                } else if pass.delay().is_zero() {
                    pass.postpone();
                }
                // Either background lane can time out without delaying demand.
                let delay = pass.delay().max(hydrate::GAP);
                retry = Some(retry.map_or(delay, |limit| limit.min(delay)));
            }
            queue = if let Some(delay) = retry {
                available
                    .wait_timeout(queue, delay)
                    .unwrap_or_else(|error| error.into_inner())
                    .0
            } else {
                available
                    .wait(queue)
                    .unwrap_or_else(|error| error.into_inner())
            };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    Queued,
    Requested,
    Deferred,
    Hydrate,
}

struct PhaseWait<'a>(&'a CompileQueue);

impl Drop for PhaseWait<'_> {
    fn drop(&mut self) {
        let _queue = self.0.lock();
        self.0.phase_waiters.fetch_sub(1, Ordering::Relaxed);
    }
}

static QUEUE: CompileQueue = CompileQueue::new();

/// Queues `p`, or puts it ahead of the queued for a draw that asks. Queue
/// changes and worker claims happen under the same lock.
fn start(waiting: &Arc<Pending>, priority: u8) {
    // An ask looks under the lock ([`Queue::push`]): a worker may be about
    // to release the pipeline it is making ([`Pending::make`]).
    if priority != REQUESTED && waiting.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if waiting.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            make_caught(waiting, || waiting.make());
        }
        return;
    }
    let mut queue = QUEUE.lock();
    if let Some(updated) = queue.push(waiting, priority) {
        if updated {
            PEAK.fetch_max(
                WAITING.fetch_add(1, Ordering::Relaxed) + 1,
                Ordering::Relaxed,
            );
        }
        QUEUE.available.notify_one();
        if bulk_building() || crate::queue::presented() < IN_PLAY_AFTER_PRESENTS {
            QUEUE.extra_available.notify_one();
        }
    } else if priority == REQUESTED && waiting.queue_state.load(Ordering::Relaxed) == MAKING {
        // A background pop beat this request. It won't donate on pop, and
        // a spent frame budget or quad fallback can skip the wait entirely.
        drop(queue);
        boost_maker(waiting);
    }
}

/// How many workers make pipelines: three quarters of the logical
/// processors, 2 to 24. A worker is busy for the whole of a compile (the
/// driver's compiler runs on the calling thread), and the whole set is
/// made while the title stands at its menu ([`holding_input`]), where it
/// has little to do itself. On a 32-thread PC (16 cores) the
/// driver's compiles run side by side, at a cost each: the 176 compute
/// pipelines over 0.2 s that one run made one or two at a time took 344 s
/// there, 427 s with eight in flight (1.24 times as long each)
/// and 710 s with 24 (an offline warm of that time on an empty cache, our
/// translation on the same threads, 2.06 times): 8 / 1.24 = 6.5 and
/// 24 / 2.06 = 11.7 compiles' worth at once. Offline, 32 threads made the
/// 83,579 listed pipelines anew in 253 s.
///
/// Fewer on a PC with less memory ([`default_workers_for`]), and more
/// while the title is held at its menu ([`hold_workers_for`]): the second
/// count, of which those past the active limit sleep until bulk compilation.
/// `VELO_PRELOAD_THREADS`, `VELO_PIPELINE_WORKERS` or `VELO_PRELOAD_CPU` sets one count for both:
/// `low`, `medium`, `high`, `max` or a number.
fn worker_count() -> (usize, usize) {
    let logical = thread::available_parallelism().map_or(4, |value| value.get());
    let ram_gib = total_ram_gib();
    let environment_value = env::var("VELO_PRELOAD_THREADS")
        .or_else(|_| env::var("VELO_PIPELINE_WORKERS"))
        .or_else(|_| env::var("VELO_PRELOAD_CPU"))
        .ok();
    let vendor = thread_policy::cpu_vendor();
    let (workers, while_held) =
        worker_policy(logical, ram_gib, vendor, environment_value.as_deref());
    tracing::info!(
        workers,
        while_held,
        logical,
        ?ram_gib,
        memory_cap = memory_cap(ram_gib),
        vendor = vendor.as_str(),
        "host pipeline workers: started"
    );
    (workers, while_held)
}

fn worker_policy(
    logical: usize,
    ram_gib: Option<u64>,
    vendor: CpuVendor,
    override_value: Option<&str>,
) -> (usize, usize) {
    let requested = match override_value
        .map(|this_override_value| this_override_value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("low") => Some((logical / 4).max(1)),
        Some("medium" | "med") => Some((logical / 2).max(2)),
        Some("high") => Some((logical * 3 / 4).clamp(2, 24)),
        Some("max" | "full") => Some(logical.clamp(2, 32)),
        Some(n) => n.parse::<usize>().ok().map(|item| item.clamp(1, 32)),
        None => None,
    };
    match requested {
        Some(this_requested) => (this_requested, this_requested),
        None => (
            default_workers_for(logical, ram_gib, vendor),
            hold_workers_for(logical, ram_gib, vendor),
        ),
    }
}

/// Installed physical RAM in GiB (rounded down), or `None` if unavailable.
pub(crate) fn total_ram_gib() -> Option<u64> {
    total_ram_mib().map(|mib| mib >> 10)
}

fn total_ram_mib() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    static RAM: OnceLock<Option<u64>> = OnceLock::new();
    *RAM.get_or_init(|| {
        let mut memory = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..unsafe { mem::zeroed() }
        };
        // SAFETY: `dwLength` is initialized to the struct's exact size.
        (unsafe { GlobalMemoryStatusEx(&mut memory) } != 0 && memory.ullTotalPhys > 0)
            .then_some(memory.ullTotalPhys >> 20)
    })
}

fn memory_cap(ram_gib: Option<u64>) -> usize {
    match ram_gib {
        Some(gb) if gb <= 12 => 4,
        Some(gb) if gb <= 16 => 8,
        Some(gb) if gb <= 24 => 12,
        Some(_) | None => usize::MAX,
    }
}

/// Default cap for automatic steady and startup-hold bulk pipeline compilation.
/// Prevents 24-28 concurrent `nvgpucomp64.dll` threads on 28-32T CPUs (which
/// spike RAM to ~29 GB and trigger Raptor Lake all-core Vmin instability),
/// while leaving <=16T CPUs (e.g. 9800X3D) unchanged and honoring explicit
/// `VELO_PIPELINE_WORKERS` / `VELO_PRELOAD_THREADS` overrides.
const INTEL_BULK_COMPILER_CAP: usize = 16;
const STEADY_COMPILER_CAP: usize = 24;
const HOLD_COMPILER_CAP: usize = 28;

fn steady_compiler_cap(vendor: CpuVendor) -> usize {
    if vendor == CpuVendor::Intel {
        INTEL_BULK_COMPILER_CAP
    } else {
        STEADY_COMPILER_CAP
    }
}

fn hold_compiler_cap(vendor: CpuVendor) -> usize {
    if vendor == CpuVendor::Intel {
        INTEL_BULK_COMPILER_CAP
    } else {
        HOLD_COMPILER_CAP
    }
}

fn default_workers_for(logical: usize, ram_gib: Option<u64>, vendor: CpuVendor) -> usize {
    (logical * 3 / 4)
        .min(steady_compiler_cap(vendor))
        .min(memory_cap(ram_gib))
        .max(2)
}

fn hold_workers_for(logical: usize, ram_gib: Option<u64>, vendor: CpuVendor) -> usize {
    logical
        .saturating_sub(1)
        .min(hold_compiler_cap(vendor))
        .min(memory_cap(ram_gib))
        .max(2)
}

/// Whether startup pipeline-warmup hold is still active (true until the title receives input).
pub(crate) fn is_startup_held() -> bool {
    HOLD.load(Ordering::Relaxed)
}

/// Whether any pipeline compiler worker is currently compiling (`ramtrim` gate).
pub(crate) fn busy() -> bool {
    BUSY.load(Ordering::Relaxed) > 0
}

/// `VELO_IN_PLAY_WORKERS`: caps active background pipeline compiler workers once
/// gameplay is running (`!holding_input()` and `presented >= 120`) so
/// `nvgpucomp64.dll` does not spawn 8–12 threads mid-play and starve render
/// workers (`#3740`). Default `2`; set `0` to keep all steady workers.
fn in_play_worker_cap(steady: usize, configured: Option<&str>) -> usize {
    match configured.and_then(|this_configured| this_configured.trim().parse::<usize>().ok()) {
        Some(0) => steady,
        Some(n) => steady.min(n),
        None => steady.min(2),
    }
}

const IN_PLAY_AFTER_PRESENTS: u64 = 120;

fn active_workers(
    pool: usize,
    steady: usize,
    play_cap: usize,
    presented: u64,
    retained: bool,
    at_phases: bool,
) -> usize {
    let limit = if retained {
        pool
    } else if at_phases || presented < IN_PLAY_AFTER_PRESENTS {
        steady
    } else {
        play_cap
    };
    pool.min(limit)
}

/// The pipeline workers' stack size, if not the default (2 MiB).
///
/// The host driver compiles on these threads: under Wine, vkd3d-proton's
/// DXIL to SPIR-V translation recurses deep enough to pass 2 MiB on some of
/// the title's programs.
/// `VELO_WORKER_STACK_MB=<n>` sets it (`0`: the default); unset, 64 MiB
/// under Wine, the default elsewhere. Reserved, not committed: it costs
/// address space, not memory.
pub(super) fn worker_stack() -> Option<usize> {
    let megabytes = env::var("VELO_WORKER_STACK_MB")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok());
    match megabytes {
        Some(0) => None,
        Some(megabytes) => Some(megabytes.min(1024) << 20),
        None => host::on_wine().then_some(64 << 20),
    }
}

fn set_power_throttling_opt_out(opt_out: bool) {
    // SAFETY: plain call on our own thread; `state` outlives the call.
    unsafe {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadInformation, THREAD_POWER_THROTTLING_CURRENT_VERSION,
            THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
            ThreadPowerThrottling,
        };
        let current_state = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: if opt_out {
                THREAD_POWER_THROTTLING_EXECUTION_SPEED
            } else {
                0
            },
            StateMask: 0,
        };
        let _ = SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            (&raw const current_state).cast(),
            size_of_val(&current_state) as u32,
        );
    }
}

/// Available physical RAM (`MEMORYSTATUSEX::ullAvailPhys`) in bytes.
fn avail_phys_bytes() -> Option<u64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut memory = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: `dwLength` is initialized to the exact struct size.
        if unsafe { GlobalMemoryStatusEx(&mut memory) } != 0 && memory.ullTotalPhys > 0 {
            return Some(memory.ullAvailPhys);
        }
    }
    None
}

fn bulk_building() -> bool {
    holding_input() || QUEUE.at_phases()
}

fn worker_tier(bulk: bool) -> velo_core::thread_policy::HybridTier {
    use velo_core::thread_policy::HybridTier;
    if bulk {
        HybridTier::TierB
    } else {
        HybridTier::TierC
    }
}

fn move_to<T: Copy + PartialEq>(
    current: &mut Option<T>,
    expected: T,
    apply: impl FnOnce(T) -> bool,
) {
    if *current != Some(expected) && apply(expected) {
        *current = Some(expected);
    }
}

fn placement_settled(outcome: velo_core::thread_policy::PlacementOutcome) -> bool {
    use velo_core::thread_policy::PlacementOutcome;
    matches!(
        outcome,
        PlacementOutcome::Applied | PlacementOutcome::Unsupported
    )
}

pub(super) fn blob_writers_raised() -> bool {
    bulk_building() || preload_run()
}

fn preload_run() -> bool {
    static PRELOAD: OnceLock<bool> = OnceLock::new();
    *PRELOAD.get_or_init(|| preload_asked(env::var("VELO_PRELOAD").ok().as_deref()))
}

fn set_blob_writer_priority(raised: bool) -> bool {
    let set = set_own_thread_priority(raised);
    set_power_throttling_opt_out(raised);
    set
}

pub(super) fn follow_blob_writer_priority(current: &mut Option<bool>) {
    follow_priority(current, blob_writers_raised(), set_blob_writer_priority);
}

fn follow_priority(current: &mut Option<bool>, raised: bool, set: impl FnOnce(bool) -> bool) {
    move_to(current, raised, set);
}

const PHYS_LOW_BYTES: u64 = 1 << 30;
const PHYS_RESUME_BYTES: u64 = 1536 << 20;
const COMPILE_LOW_COMMIT_HEADROOM_BYTES: u64 = 2 << 30;
const COMPILE_RESUME_COMMIT_HEADROOM_BYTES: u64 = 3 << 30;
const HALVING_COMMIT_HEADROOM_BYTES: u64 = 4 << 30;
const HALVED_WORKERS_FLOOR: u64 = 4;
const LOW_COMMIT_KEPT_WORKERS: u64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Headroom {
    commit: Option<u64>,
    phys: u64,
}

impl Headroom {
    fn sample() -> Self {
        Self {
            commit: SystemCommit::sample().map(|item| item.headroom()),
            phys: avail_phys_bytes().unwrap_or(u64::MAX),
        }
    }

    fn phys_mb(&self) -> Option<u64> {
        (self.phys != u64::MAX).then_some(self.phys >> 20)
    }

    fn commit_at_least(&self, raw_bytes: u64) -> bool {
        self.commit.is_some_and(|commit| commit >= raw_bytes)
    }

    fn phys_floor(throttled: bool) -> u64 {
        if throttled {
            PHYS_RESUME_BYTES
        } else {
            PHYS_LOW_BYTES
        }
    }

    fn commit_floor(throttled: bool) -> u64 {
        if throttled {
            COMPILE_RESUME_COMMIT_HEADROOM_BYTES
        } else {
            COMPILE_LOW_COMMIT_HEADROOM_BYTES
        }
    }

    fn short(&self, throttled: bool) -> bool {
        self.commit.unwrap_or(u64::MAX) < Self::commit_floor(throttled)
            || self.phys_short(throttled)
    }

    fn phys_short(&self, throttled: bool) -> bool {
        self.phys < Self::phys_floor(throttled)
    }

    fn kept_workers(&self, workers: u64) -> u64 {
        if self.commit_at_least(HALVING_COMMIT_HEADROOM_BYTES) {
            (workers / 2).max(HALVED_WORKERS_FLOOR)
        } else if self.commit_at_least(COMPILE_LOW_COMMIT_HEADROOM_BYTES) {
            workers
                .min(HALVED_WORKERS_FLOOR)
                .max(LOW_COMMIT_KEPT_WORKERS)
        } else {
            LOW_COMMIT_KEPT_WORKERS
        }
    }

    fn pauses(&self, worker_thread: u64, workers: u64, throttled: bool) -> bool {
        self.short(throttled) && worker_thread >= self.kept_workers(workers)
    }
}

const HEADROOM_SAMPLE_STRIDE: u64 = 8;

trait CompileMemory {
    fn sample(&self) -> Headroom;
    fn trim(&self) -> Option<u64>;
    fn report_trim(&self, bytes: u64, before: Headroom, after: Headroom);
    fn workers(&self) -> u64;
    fn building(&self) -> bool;
    fn nap(&self);
    fn pause_started(&self, room: Headroom, kept_workers: u64);
}

struct LiveCompileMemory;

impl CompileMemory for LiveCompileMemory {
    fn sample(&self) -> Headroom {
        Headroom::sample()
    }

    fn trim(&self) -> Option<u64> {
        drivercache::trim_for_compile_headroom(&|| !bulk_building())
    }

    fn report_trim(&self, bytes: u64, before: Headroom, after: Headroom) {
        tracing::info!(
            unlocked_bytes = bytes,
            unlocked_mb = bytes >> 20,
            avail_commit_mb = before.commit.map(|commit| commit >> 20),
            avail_phys_mb_before = before.phys_mb(),
            avail_phys_mb_after = after.phys_mb(),
            "host pipeline workers: driver shader cache taken out of the working set for compile headroom"
        );
    }

    fn workers(&self) -> u64 {
        WORKERS.load(Ordering::Relaxed)
    }

    fn building(&self) -> bool {
        bulk_building()
    }

    fn nap(&self) {
        thread::sleep(Duration::from_millis(100));
    }

    fn pause_started(&self, room: Headroom, kept_workers: u64) {
        // A wakeup may have reached a worker that now has to wait for memory.
        QUEUE.wake_for_queued_work();
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                avail_commit_mb = room.commit.map(|commit| commit >> 20),
                avail_phys_mb = room.phys_mb(),
                kept_workers,
                "host pipeline workers: low Windows memory headroom; throttling bulk compile until memory drains"
            );
        }
    }
}

fn headroom_after_trim(
    throttled: bool,
    space_left: Headroom,
    memory: &impl CompileMemory,
) -> Headroom {
    if !space_left.phys_short(throttled) {
        return space_left;
    }
    let trimmed = memory.trim();
    let later = memory.sample();
    if let Some(raw_bytes) = trimmed {
        memory.report_trim(raw_bytes, space_left, later);
    }
    later
}

struct Holding<'a>(&'a AtomicU64);

impl<'a> Holding<'a> {
    fn new(holders: &'a AtomicU64) -> Self {
        holders.fetch_add(1, Ordering::Relaxed);
        Self(holders)
    }
}

impl Drop for Holding<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn samples_headroom(throttled: bool, checks: &AtomicU64) -> bool {
    throttled
        || checks
            .fetch_add(1, Ordering::Relaxed)
            .is_multiple_of(HEADROOM_SAMPLE_STRIDE)
}

fn wait_for_commit_headroom(worker_thread: usize) {
    static CHECKS: AtomicU64 = AtomicU64::new(0);
    static SHORT: AtomicU64 = AtomicU64::new(0);

    if worker_thread < 2 || !bulk_building() {
        return;
    }
    if !samples_headroom(SHORT.load(Ordering::Relaxed) > 0, &CHECKS) {
        return;
    }
    hold_for_headroom(worker_thread as u64, &SHORT, &LiveCompileMemory);
}

fn hold_for_headroom(worker_thread: u64, short: &AtomicU64, memory: &impl CompileMemory) {
    let mut throttled = short.load(Ordering::Relaxed) > 0;
    let first = memory.sample();
    if !first.short(throttled) {
        return;
    }
    let _holding = Holding::new(short);
    let mut space_left = headroom_after_trim(throttled, first, memory);
    if space_left.pauses(worker_thread, memory.workers(), throttled) && memory.building() {
        memory.pause_started(space_left, space_left.kept_workers(memory.workers()));
    }
    while space_left.pauses(worker_thread, memory.workers(), throttled) && memory.building() {
        memory.nap();
        if !memory.building() {
            return;
        }
        throttled = true;
        space_left = headroom_after_trim(true, memory.sample(), memory);
    }
}

pub(super) fn commit_headroom() -> Option<u64> {
    SystemCommit::sample().map(|item| item.headroom())
}

thread_local! {
    static BLOB_BACKGROUND: std::cell::RefCell<Option<(usize, Arc<Pending>, bool)>> = const { std::cell::RefCell::new(None) };
}

struct BlobBackground(Option<(usize, Arc<Pending>, bool)>);

impl BlobBackground {
    fn enter(worker_thread: usize, pipeline: &Arc<Pending>, requested: bool) -> Self {
        Self(
            BLOB_BACKGROUND
                .with(|slot| slot.replace(Some((worker_thread, pipeline.clone(), requested)))),
        )
    }
}

impl Drop for BlobBackground {
    fn drop(&mut self) {
        BLOB_BACKGROUND.with(|slot| slot.replace(self.0.take()));
    }
}

/// The idle worker itself accounts for one BUSY slot. Before disk or driver
/// work, yield if a draw, phase drain or normal compile showed up.
fn hydrate_can_read() -> bool {
    !bulk_building()
        && WAITING.load(Ordering::Relaxed) == 0
        && DONE_WAITERS.load(Ordering::Relaxed) == 0
        && making_now() == 1
}

pub(super) fn can_wait_for_blob_writer(responsive: bool) -> bool {
    BLOB_BACKGROUND.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|(worker_thread, p, requested)| {
                let asked = p.asked.load(Ordering::Relaxed) != u64::MAX;
                blob_writer_wait_allowed(responsive, *worker_thread, *requested, asked)
            })
    })
}

fn blob_writer_wait_allowed(
    responsive: bool,
    worker_thread: usize,
    requested: bool,
    asked: bool,
) -> bool {
    !requested && !asked && (!responsive || worker_thread >= 2)
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let (steady, while_held) = worker_count();
        let play_cap = in_play_worker_cap(steady, env::var("VELO_IN_PLAY_WORKERS").ok().as_deref());
        let mut launched = 0;
        for _ in 0..while_held {
            let this_launched = launched;
            let mut builder = Builder::new().name(format!("velo-pipelines-{this_launched}"));
            if let Some(stack) = worker_stack() {
                builder = builder.stack_size(stack);
            }
            let spawned = builder.spawn(move || {
                set_power_throttling_opt_out(true);
                register_worker(this_launched);
                let spare = (Mutex::new(()), AtomicU8::new(BOOST_NONE));
                let (lock, mark) = match (
                    PRIORITY_LOCKS.get(this_launched),
                    BOOSTED.get(this_launched),
                ) {
                    (Some(lock), Some(mark)) => (lock, mark),
                    _ => (&spare.0, &spare.1),
                };
                let mut raised: Option<bool> = None;
                let mut positioned = None;
                let mut was_at_phases = false;
                let mut hydration = (this_launched == 1 && play_cap >= 2)
                    .then(hydrate::Pass::new)
                    .flatten();
                loop {
                    let asked = Instant::now();
                    let (p, lane) = QUEUE.next(
                        this_launched,
                        play_cap,
                        demand_only(),
                        || {
                            let retained = holding_input();
                            let phases = QUEUE.at_phases();
                            let pool = WORKERS.load(Ordering::Relaxed) as usize;
                            let limit = active_workers(
                                pool,
                                steady,
                                play_cap,
                                crate::queue::presented(),
                                retained,
                                phases,
                            );
                            (limit, retained || phases)
                        },
                        || WAITING.load(Ordering::Relaxed),
                        || wait_for_commit_headroom(this_launched),
                        hydration.as_mut(),
                    );
                    move_to(&mut positioned, worker_tier(bulk_building()), |tier| {
                        placement_settled(thread_policy::apply_hybrid_tier_thread(
                            "pipeline compiler",
                            tier,
                        ))
                    });
                    let at_phases = QUEUE.at_phases();
                    if at_phases != was_at_phases {
                        raised = None;
                        was_at_phases = at_phases;
                    }
                    let requested = lane == Lane::Requested;
                    let speculative = lane == Lane::Hydrate;
                    if boost_on_pop(lock, mark, &p, requested, || set_own_thread_priority(true)) {
                        BOOSTS.fetch_add(1, Ordering::Relaxed);
                    }
                    // Below the title's own threads (loading, recording),
                    // but not while it is held at its menu or waiting for
                    // its render phases to finish compiling.
                    let expected =
                        !speculative && (raised_now(holding_input(), raise_in_hold()) || at_phases);
                    raised = set_own_priority(lock, mark, raised, expected, |normal| {
                        let _ = set_own_thread_priority(normal);
                    });
                    let began = Instant::now();
                    BUSY.fetch_add(1, Ordering::Relaxed);
                    if speculative {
                        make_caught(&p, || {
                            hydration
                                .as_mut()
                                .expect("idle pass owns the claim")
                                .make(&p);
                        });
                    } else {
                        make_caught(&p, || {
                            let _making = Making::new(&p.maker, worker_id(this_launched));
                            let _blob = BlobBackground::enter(this_launched, &p, requested);
                            p.make();
                        });
                    }
                    BUSY.fetch_sub(1, Ordering::Relaxed);
                    raised = after_made(lock, mark, raised);
                    if raised.is_none() && !bulk_building() {
                        raised = set_own_priority(lock, mark, raised, false, |normal| {
                            let _ = set_own_thread_priority(normal);
                        });
                    }
                    let ns =
                        |duration: Duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
                    WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
                    WORKER_NS[1].fetch_add(ns(began.elapsed()), Ordering::Relaxed);
                    match lane {
                        Lane::Deferred => {
                            DRAINED_DEFERRED.fetch_add(1, Ordering::Relaxed);
                        }
                        Lane::Hydrate => {}
                        Lane::Queued | Lane::Requested => finished(),
                    }
                }
            });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "host pipeline workers: one not started");
            } else {
                launched += 1;
                WORKERS.store(launched as u64, Ordering::Relaxed);
            }
        }
        launched != 0
    })
}

/// Whether the workers run at normal priority while the title is held at
/// its menu ([`holding_input`]), and below normal only from then on.
/// `VELO_PIPELINE_HOLD_PRIORITY=normal|below`.
fn raise_in_hold() -> bool {
    static RAISE: OnceLock<bool> = OnceLock::new();
    *RAISE.get_or_init(|| {
        parse_raise_in_hold(env::var("VELO_PIPELINE_HOLD_PRIORITY").ok().as_deref())
    })
}

fn parse_raise_in_hold(value: Option<&str>) -> bool {
    match value
        .map(|this_value| this_value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("normal" | "1") => true,
        Some("below" | "below_normal" | "0") => false,
        _ => RAISE_IN_HOLD_DEFAULT,
    }
}

const RAISE_IN_HOLD_DEFAULT: bool = true;

fn donate_boost() -> bool {
    static DONATE: OnceLock<bool> = OnceLock::new();
    *DONATE
        .get_or_init(|| parse_donate_boost(env::var("VELO_PIPELINE_DONATE_BOOST").ok().as_deref()))
}

fn parse_donate_boost(value: Option<&str>) -> bool {
    !matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "off")
    )
}

/// Whether background pipeline workers may boost back to `THREAD_PRIORITY_NORMAL`
/// during gameplay, outside the startup hold and render-phase waits.
///
/// Default OFF (`false`).
/// Set `VELO_PIPELINE_IN_PLAY_BOOST=1` to restore mid-game priority boosts.
fn in_play_boost() -> bool {
    static BOOST: OnceLock<bool> = OnceLock::new();
    *BOOST.get_or_init(|| {
        parse_in_play_boost(env::var("VELO_PIPELINE_IN_PLAY_BOOST").ok().as_deref())
    })
}

fn parse_in_play_boost(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "on" | "yes")
    )
}

/// Whether priority boost (`boost_on_pop` / `boost_maker`) is permitted right now.
fn can_boost_now(holding: bool, at_phases: bool, allow_in_play: bool) -> bool {
    holding || at_phases || allow_in_play
}

/// Proactively drops all registered pipeline workers to `THREAD_PRIORITY_BELOW_NORMAL`
/// as soon as startup hold ends, unless a render-phase wait or an explicit boost is active.
fn lower_all_workers_below_normal() {
    if holding_input() || QUEUE.at_phases() {
        return;
    }
    for index in 0..BOOSTABLE {
        let _held = PRIORITY_LOCKS[index]
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if holding_input() || QUEUE.at_phases() {
            return;
        }
        let raw_handle = WORKER_HANDLES[index].load(Ordering::Acquire);
        if raw_handle == 0 {
            continue;
        }
        let boosted = BOOSTED[index].load(Ordering::Relaxed) == BOOST_RAISED;
        if !boosted || !(donate_boost() || in_play_boost()) {
            if boosted {
                BOOSTED[index].store(BOOST_NONE, Ordering::SeqCst);
            }
            // SAFETY: duplicated worker thread handle with THREAD_SET_LIMITED_INFORMATION
            // that stays valid for process lifetime.
            unsafe {
                use windows_sys::Win32::System::Threading::{
                    SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                };
                let _ = SetThreadPriority(
                    raw_handle as Win32::Foundation::HANDLE,
                    THREAD_PRIORITY_BELOW_NORMAL,
                );
            }
        }
    }
}

const BOOSTABLE: usize = 64;
static WORKER_HANDLES: [AtomicUsize; BOOSTABLE] = [const { AtomicUsize::new(0) }; BOOSTABLE];
const BOOST_NONE: u8 = 0;
const BOOST_CHECKING: u8 = 1;
const BOOST_RAISED: u8 = 2;
static BOOSTED: [AtomicU8; BOOSTABLE] = [const { AtomicU8::new(BOOST_NONE) }; BOOSTABLE];
static PRIORITY_LOCKS: [Mutex<()>; BOOSTABLE] = [const { Mutex::new(()) }; BOOSTABLE];
static BOOSTS: AtomicU64 = AtomicU64::new(0);

fn worker_id(number: usize) -> u32 {
    u32::try_from(number + 1).unwrap_or(u32::MAX)
}

fn set_own_thread_priority(normal: bool) -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL,
    };
    let priority = if normal {
        THREAD_PRIORITY_NORMAL
    } else {
        THREAD_PRIORITY_BELOW_NORMAL
    };
    // SAFETY: a plain call on our own thread's pseudo handle.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) != 0 }
}

fn register_worker(number: usize) {
    use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, THREAD_QUERY_LIMITED_INFORMATION,
        THREAD_SET_INFORMATION, THREAD_SET_LIMITED_INFORMATION,
    };
    let Some(slot) = WORKER_HANDLES.get(number) else {
        return;
    };
    let mut access = THREAD_SET_LIMITED_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION;
    if host::on_wine() {
        access |= THREAD_SET_INFORMATION;
    }
    let mut raw_handle: HANDLE = ptr::null_mut();
    // SAFETY: duplicates this thread's pseudo handle into a real one for this process.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut raw_handle,
            access,
            0,
            0,
        )
    } != 0;
    if duplicated {
        slot.store(raw_handle as usize, Ordering::Release);
    }
}

fn boost_target(maker: u32, created: bool) -> Option<usize> {
    let checked_sub_result = usize::try_from(maker).ok()?.checked_sub(1)?;
    (!created && checked_sub_result < BOOSTABLE).then_some(checked_sub_result)
}

fn raise_marked(
    lock: &Mutex<()>,
    mark: &AtomicU8,
    still_making: impl FnOnce() -> bool,
    raise: impl FnOnce() -> bool,
) -> bool {
    if mark.load(Ordering::Acquire) == BOOST_RAISED {
        return false;
    }
    let _held = lock.lock().unwrap_or_else(|error| error.into_inner());
    if mark.load(Ordering::Relaxed) == BOOST_RAISED {
        return false;
    }
    mark.store(BOOST_CHECKING, Ordering::SeqCst);
    if still_making() && raise() {
        mark.store(BOOST_RAISED, Ordering::SeqCst);
        return true;
    }
    mark.store(BOOST_NONE, Ordering::SeqCst);
    false
}

fn after_made(lock: &Mutex<()>, mark: &AtomicU8, raised: Option<bool>) -> Option<bool> {
    if mark.load(Ordering::SeqCst) == BOOST_NONE {
        return raised;
    }
    let _held = lock.lock().unwrap_or_else(|error| error.into_inner());
    if mark.swap(BOOST_NONE, Ordering::SeqCst) == BOOST_RAISED {
        None
    } else {
        raised
    }
}

fn set_own_priority(
    lock: &Mutex<()>,
    mark: &AtomicU8,
    raised: Option<bool>,
    expected: bool,
    set: impl FnOnce(bool),
) -> Option<bool> {
    if raised == Some(expected) {
        return raised;
    }
    let _held = lock.lock().unwrap_or_else(|error| error.into_inner());
    if mark.load(Ordering::Relaxed) == BOOST_RAISED {
        return raised;
    }
    set(expected);
    Some(expected)
}

fn boost_on_pop(
    lock: &Mutex<()>,
    mark: &AtomicU8,
    waiting: &Pending,
    requested: bool,
    raise: impl FnOnce() -> bool,
) -> bool {
    waiting.asked.load(Ordering::Relaxed) != u64::MAX
        && ((requested && donate_boost())
            || can_boost_now(holding_input(), QUEUE.at_phases(), in_play_boost()))
        && raise_marked(lock, mark, || true, raise)
}

fn boost_maker_in(
    waiting: &Pending,
    locks: &[Mutex<()>],
    marks: &[AtomicU8],
    raise: impl FnOnce(usize) -> bool,
) -> bool {
    let target = || {
        boost_target(
            waiting.maker.load(Ordering::SeqCst),
            waiting.made.get().is_some(),
        )
    };
    let Some(i) = target() else { return false };
    let (Some(lock), Some(mark)) = (locks.get(i), marks.get(i)) else {
        return false;
    };
    raise_marked(lock, mark, || target() == Some(i), || raise(i))
}

fn boost_maker(waiting: &Pending) {
    if !donate_boost() && !can_boost_now(holding_input(), QUEUE.at_phases(), in_play_boost()) {
        return;
    }
    let raised = boost_maker_in(waiting, &PRIORITY_LOCKS, &BOOSTED, |i| {
        let raw_handle = WORKER_HANDLES[i].load(Ordering::Acquire);
        raw_handle != 0
            && unsafe {
                use windows_sys::Win32::System::Threading::{
                    SetThreadPriority, THREAD_PRIORITY_NORMAL,
                };
                SetThreadPriority(
                    raw_handle as Win32::Foundation::HANDLE,
                    THREAD_PRIORITY_NORMAL,
                ) != 0
            }
    });
    if raised {
        BOOSTS.fetch_add(1, Ordering::Relaxed);
    }
}

struct Making<'a> {
    slot: &'a AtomicU32,
    id: u32,
}

impl<'a> Making<'a> {
    fn new(slot: &'a AtomicU32, identifier: u32) -> Self {
        Self {
            slot,
            id: identifier,
        }
    }
}

impl Drop for Making<'_> {
    fn drop(&mut self) {
        let _ = self
            .slot
            .compare_exchange(self.id, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// Whether a worker runs at normal priority for the pipeline it makes next.
fn raised_now(holding: bool, raise_in_hold: bool) -> bool {
    holding && raise_in_hold
}

/// The workers' time since the start, in ns: waiting for a pipeline to
/// make, and making them (of which the translations' and the host's are
/// `TRANSLATION_NS` and the blobs' counts). Read by [`say_drained`].
static WORKER_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: the "host pipelines: all made" line, after
/// a batch of 10 or more.
fn say_drained() {
    use super::blobs::{LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        let (from_blob, compiled) = blobs::in_play_counts();
        tracing::debug!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed),
            created_in_play = from_blob.n + compiled.n,
            created_in_play_from_blob = from_blob.n,
            from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
            from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
            created_in_play_compiled = compiled.n,
            compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
            compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
            blocked_ms_total = format_args!("{:.3}", blocked_ms()),
            kept_for_draws = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
            kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
            released_unasked = RELEASED.load(Ordering::Relaxed),
            not_made_blob_on_disk = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            lasting_waits_kept = KEPT[0].load(Ordering::Relaxed),
            lasting_waits_lost = KEPT[1].load(Ordering::Relaxed),
            lasting_wait_ms = KEPT_MS.load(Ordering::Relaxed),
            created_graphics = CREATED[0].load(Ordering::Relaxed),
            created_compute = CREATED[1].load(Ordering::Relaxed),
            short_wait_episodes = SHORT[0].load(Ordering::Relaxed),
            short_wait_episode_ms = SHORT[1].load(Ordering::Relaxed),
            watchdog_feeds = FEEDS.load(Ordering::Relaxed),
            resident_gb = format_args!("{:.1}", crate::host::private_resident() as f64 / 1e9),
            workers_waiting_s = WORKER_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            workers_making_s = WORKER_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            translating_s = super::TRANSLATION_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            waiting_for_translations_s =
                super::TRANSLATION_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            "host pipelines: all made"
        );
    }
}

/// Breakable-glass alpha prepass pixel shader that crashes AMD's `amdxc64`
/// shader compiler on RX 9060 XT / 9070 XT (RDNA 3/4). Skipped automatically
/// on AMD GPUs unless `VELO_AMD_GLASS_PREPASS=1`.
const AMD_GLASS_PREPASS: &str = "cad3ecfdcdcf2a7d";
/// Explosion mesh shader that triggers AMD Windows driver TDR (`0x887A0006`)
/// on RDNA 3/4 GPUs. Skipped on native Windows AMD unless `VELO_AMD_LEAVE_OUT=off`.
const AMD_EXPLOSION_MESH: &str = "06a8af4c912176a2";

/// Parses `VELO_LEAVE_OUT` hashes (with an optional `0x` prefix) and invalid entries.
fn parse_leave_out(value: Option<&str>) -> (Vec<String>, Vec<String>) {
    let mut hashes = Vec::new();
    let mut invalid = Vec::new();
    for raw_value in value.unwrap_or_default().split(',') {
        let token = raw_value.trim();
        if token.is_empty() {
            continue;
        }
        let digest = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token)
            .to_ascii_lowercase();
        if digest.len() == 16 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            if !hashes.contains(&digest) {
                hashes.push(digest);
            }
        } else {
            invalid.push(token.to_owned());
        }
    }
    (hashes, invalid)
}

/// Shader hashes whose pipelines are skipped via `VELO_LEAVE_OUT=<hash>[,...]`.
fn leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let value = env::var("VELO_LEAVE_OUT").ok();
        let (hashes, invalid) = parse_leave_out(value.as_deref());
        if !invalid.is_empty() {
            tracing::warn!(
                invalid = ?invalid,
                valid = hashes.len(),
                "VELO_LEAVE_OUT ignored invalid shader hash entries"
            );
        }
        hashes
    })
}

fn amd_glass_left_out(shaders: &[Arc<Shader>]) -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    if *KEEP.get_or_init(|| env::var_os("VELO_AMD_GLASS_PREPASS").is_some_and(|value| value == "1"))
    {
        return false;
    }
    static IS_AMD: OnceLock<bool> = OnceLock::new();
    let is_amd = *IS_AMD.get_or_init(|| host::host().is_some_and(|value| value.is_amd()));
    is_amd
        && shaders
            .iter()
            .any(|shader| shader.hash.eq_ignore_ascii_case(AMD_GLASS_PREPASS))
}

/// Parses `VELO_AMD_LEAVE_OUT` on an AMD host:
/// - unset / empty / `default`: [`AMD_EXPLOSION_MESH`] on native Windows AMD, empty otherwise;
/// - `0` / `off` / `none` / `false` / `no`: empty;
/// - `1` / `on`: [`AMD_EXPLOSION_MESH`] on any AMD host;
/// - comma-separated list of `default`, `on`/`1`, and 16-hex shader hashes (optional `0x` prefix).
fn parse_amd_leave_out(value: Option<&str>, is_amd: bool, is_amd_win: bool) -> Vec<String> {
    if !is_amd {
        return Vec::new();
    }
    let raw = value
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .unwrap_or("default");
    if matches!(
        raw.to_ascii_lowercase().as_str(),
        "0" | "off" | "none" | "false" | "no"
    ) {
        return Vec::new();
    }
    let mut list = Vec::new();
    let mut accepted = false;
    for token in raw.split(',').map(|item| item.trim().to_ascii_lowercase()) {
        if token.is_empty() {
            continue;
        }
        let add = match token.as_str() {
            "default" => {
                accepted = true;
                if is_amd_win {
                    AMD_EXPLOSION_MESH.to_owned()
                } else {
                    continue;
                }
            }
            "on" | "1" => {
                accepted = true;
                AMD_EXPLOSION_MESH.to_owned()
            }
            other => {
                let strip_prefix_result = other.strip_prefix("0x").unwrap_or(other);
                if strip_prefix_result.len() == 16
                    && strip_prefix_result
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit())
                {
                    accepted = true;
                    strip_prefix_result.to_owned()
                } else {
                    tracing::warn!(
                        token = %other,
                        "VELO_AMD_LEAVE_OUT: ignoring unrecognized token (expected default, on, off, or 16-hex hash)"
                    );
                    continue;
                }
            }
        };
        if !list.contains(&add) {
            list.push(add);
        }
    }
    if !accepted && is_amd_win {
        list.push(AMD_EXPLOSION_MESH.to_owned());
    }
    list
}

fn amd_leave_out_hashes() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let is_amd = host::host().is_some_and(|value| value.is_amd());
        let is_amd_win = is_amd && !host::on_wine();
        parse_amd_leave_out(
            env::var("VELO_AMD_LEAVE_OUT").ok().as_deref(),
            is_amd,
            is_amd_win,
        )
    })
}

fn amd_leave_out_match(shaders: &[Arc<Shader>]) -> Option<&'static str> {
    let hashes = amd_leave_out_hashes();
    if hashes.is_empty() {
        return None;
    }
    let hit = shaders.iter().find(|shader| {
        hashes
            .iter()
            .any(|hashe| shader.hash.eq_ignore_ascii_case(hashe))
    })?;
    if hit.hash.eq_ignore_ascii_case(AMD_EXPLOSION_MESH) {
        Some("AMD Windows RDNA 3/4 explosion mesh TDR workaround (VELO_AMD_LEAVE_OUT=off keeps it)")
    } else {
        Some("AMD: named in VELO_AMD_LEAVE_OUT")
    }
}

fn left_out(shaders: &[Arc<Shader>]) -> Option<&'static str> {
    if !leave_out().is_empty()
        && shaders
            .iter()
            .any(|shader| leave_out().contains(&shader.hash))
    {
        return Some("named in VELO_LEAVE_OUT");
    }
    if amd_glass_left_out(shaders) {
        return Some(
            "AMD amdxc64 breakable-glass prepass crash workaround (VELO_AMD_GLASS_PREPASS=1 keeps it)",
        );
    }
    if let Some(reason) = amd_leave_out_match(shaders) {
        return Some(reason);
    }
    None
}

/// `VELO_PRELOAD=1` (off unless set): the run only makes the pipelines the
/// list of earlier runs names, then leaves before any input, once the
/// list and the blobs are on disk; the next start finds them all and its
/// hold at the menu is short. `VELO_PRELOAD_FLUSH_S` (default 120): how long
/// it waits at most for the blob writer before leaving.
fn preload_done(made: u64) -> ! {
    blobs::save_created();
    // The blobs are written by their own thread: until it has none left.
    let limit = Duration::from_secs(flush_limit_s(
        env::var("VELO_PRELOAD_FLUSH_S").ok().as_deref(),
    ));
    let began = Instant::now();
    while !flushed(blobs::queued_writes(), began.elapsed(), limit) {
        thread::sleep(Duration::from_millis(100));
    }
    let pack_flushed = blobs::flush_pack(limit.saturating_sub(began.elapsed()));
    let not_written = blobs::queued_writes();
    tracing::info!(
        made,
        blobs_not_written = not_written,
        pack_flushed,
        "pipelines: preload done, leaving"
    );
    logging::flush(FLUSH_LIMIT);
    process::exit(0);
}

const PRELOAD_FLUSH_S: u64 = 120;

/// Whether `VELO_PRELOAD`'s value asks for a preload run, which leaves
/// before any input: only `1` (or `on`, `true`, `yes`), case and
/// surrounding whitespace ignored. Anything else, empty and `0 ` (cmd
/// keeps the space in `set VELO_PRELOAD=0 && ...`) among them, is a
/// normal run.
fn preload_asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

/// `VELO_PRELOAD_FLUSH_S`'s value in seconds, [`PRELOAD_FLUSH_S`] when unset or not a number.
fn flush_limit_s(value: Option<&str>) -> u64 {
    value
        .and_then(|this_value| this_value.trim().parse().ok())
        .unwrap_or(PRELOAD_FLUSH_S)
}

/// Whether a preload run leaves: the blob writer has none queued (and had
/// a moment to be handed the last), or `limit` has passed. With a fixed
/// wait of 10 s a run of 12 workers left 5,722 of 74,632 blobs unwritten.
fn flushed(queued: u64, waited: Duration, limit: Duration) -> bool {
    waited >= limit || (queued == 0 && waited >= Duration::from_secs(1).min(limit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame;
    use std::cell::Cell;
    use std::cell::RefCell;
    use std::env;
    use std::iter;
    use std::thread;

    #[test]
    fn a_second_boot_prewarm_after_the_hold_shows_the_boot_screen_while_the_title_loads() {
        assert_eq!(
            prewarm_look(false, 10_316, 22_866, true, false),
            Some(PrewarmLook::Boot)
        );
        assert_eq!(
            prewarm_look(false, 10_316, 22_866, true, true),
            Some(PrewarmLook::Boot)
        );
    }

    #[test]
    fn the_hold_always_shows_the_boot_screen() {
        assert_eq!(
            prewarm_look(true, 0, 0, false, false),
            Some(PrewarmLook::Boot)
        );
        assert_eq!(
            prewarm_look(true, 5, 5, false, true),
            Some(PrewarmLook::Boot)
        );
    }

    #[test]
    fn compiles_in_play_stay_hidden_unless_the_banner_is_asked_for() {
        assert_eq!(prewarm_look(false, 400, 900, false, false), None);
        assert_eq!(
            prewarm_look(false, 400, 900, false, true),
            Some(PrewarmLook::Banner)
        );
    }

    #[test]
    fn a_handful_of_pipelines_after_the_hold_never_flashes_anything() {
        assert_eq!(prewarm_look(false, 3, SHOWN_FROM - 1, true, true), None);
        assert_eq!(prewarm_look(false, 0, 40, true, false), None);
    }

    #[test]
    fn the_watchdog_is_fed_while_pipelines_are_made_or_a_submission_stall_holds_a_lease() {
        assert!(feeds_now(0x1000, true, false));
        assert!(feeds_now(0x1000, false, true));
        assert!(!feeds_now(0x1000, false, false));
        assert!(!feeds_now(0, true, true));
    }

    #[test]
    fn a_stall_lease_feeds_the_heartbeat_and_its_lapse_stops_it() {
        crate::cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::a_stall_lease_feeds_the_heartbeat_and_its_lapse_stops_it"
            ),
            None,
            || {
                let heartbeat: &'static AtomicU64 = Box::leak(Box::new(AtomicU64::new(7)));
                HEARTBEAT.store(std::ptr::from_ref(heartbeat) as usize, Ordering::Relaxed);
                let mut fed = false;
                feed_tick(&mut fed);
                assert_eq!(heartbeat.load(Ordering::Relaxed), 7);
                crate::stall::lease_for_test(60_000);
                feed_tick(&mut fed);
                assert_eq!(heartbeat.load(Ordering::Relaxed), 8);
                assert!(!fed);
                crate::stall::lease_for_test(0);
                feed_tick(&mut fed);
                assert_eq!(heartbeat.load(Ordering::Relaxed), 8);
            },
        );
    }

    #[test]
    fn catalog_keys_decode_hex_and_preserve_legacy_strings() {
        let lookup_key = "0123456789abcdefFEDCBA9876543210";
        let binary = PipelineKey::parse(lookup_key);
        assert_eq!(binary, PipelineKey::parse(&lookup_key.to_ascii_uppercase()));
        let CompactKey::Hex(raw_bytes) = binary else {
            panic!("expected a binary pipeline key")
        };
        assert_eq!(
            format!("{:032x}", u128::from_be_bytes(raw_bytes)),
            lookup_key.to_ascii_lowercase()
        );

        let digest = blake3::hash(b"shader catalog key");
        let hash = digest.to_hex();
        let hash = &hash[..16];
        let binary = ShaderKey::parse(hash);
        assert_eq!(binary, ShaderKey::parse(&hash.to_ascii_uppercase()));
        assert_eq!(binary, ShaderKey::from_digest(digest));
        let CompactKey::Hex(value) = binary else {
            panic!("expected a binary shader key")
        };
        assert_eq!(format!("{value:016x}"), hash);

        for legacy in [
            "bad-key",
            "+123456789abcde0",
            "0123456789abcdef0123456789abcdeg",
        ] {
            assert_eq!(ShaderKey::parse(legacy), CompactKey::Other(legacy.into()));
            assert_eq!(PipelineKey::parse(legacy), CompactKey::Other(legacy.into()));
        }
    }

    #[test]
    fn commit_headroom_saturates_at_zero() {
        let commit = SystemCommit {
            used: 60 << 30,
            limit: 64 << 30,
        };
        assert_eq!(commit.headroom(), 4 << 30);
        let over_limit = SystemCommit {
            used: 65 << 30,
            ..commit
        };
        assert_eq!(over_limit.headroom(), 0);
    }

    #[test]
    fn system_commit_is_read_from_the_page_file_totals() {
        let commit = SystemCommit::sample().expect("GlobalMemoryStatusEx answers");
        assert!(commit.limit > 0);
        assert!(
            commit.used <= commit.limit,
            "used {} past limit {}",
            commit.used,
            commit.limit
        );
        assert!(commit.headroom() <= commit.limit);
    }

    #[test]
    fn page_file_totals_become_used_and_limit() {
        let commit = SystemCommit::from_page_file(64 << 30, 24 << 30).expect("a nonzero limit");
        assert_eq!((commit.used, commit.limit), (40 << 30, 64 << 30));
        assert_eq!(commit.headroom(), 24 << 30);
        let overreported = SystemCommit::from_page_file(8 << 30, 9 << 30).expect("a nonzero limit");
        assert_eq!((overreported.used, overreported.limit), (0, 8 << 30));
        assert!(SystemCommit::from_page_file(0, 0).is_none());
    }

    #[test]
    fn only_unrequested_unasked_background_warmups_may_wait_for_the_blob_writer() {
        assert!(!can_wait_for_blob_writer(false));
        assert!(!can_wait_for_blob_writer(true));
        for responsive in [false, true] {
            for worker_thread in 0..4 {
                assert!(!blob_writer_wait_allowed(
                    responsive,
                    worker_thread,
                    true,
                    false
                ));
                assert!(!blob_writer_wait_allowed(
                    responsive,
                    worker_thread,
                    false,
                    true
                ));
                assert!(!blob_writer_wait_allowed(
                    responsive,
                    worker_thread,
                    true,
                    true
                ));
            }
        }
        for worker_thread in 0..4 {
            assert!(blob_writer_wait_allowed(false, worker_thread, false, false));
            assert_eq!(
                blob_writer_wait_allowed(true, worker_thread, false, false),
                worker_thread >= 2
            );
        }
    }

    #[test]
    fn a_requested_pipeline_never_waits_on_a_full_stalled_blob_writer() {
        use std::sync::{Condvar, Mutex};
        use std::time::{Duration, Instant};
        use velo_pipeline::{PackfileOptions, PackfileStore, WriterHook};

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("velo-blob-wait-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let retained = Arc::clone(&gate);
        let options = PackfileOptions {
            max_queue_bytes: 1 << 20,
            before_batch: Some(WriterHook(Arc::new(move || {
                let (open, turned) = &*retained;
                let mut open = open.lock().unwrap();
                while !*open {
                    open = turned.wait(open).unwrap();
                }
            }))),
            ..PackfileOptions::default()
        };
        let store =
            Arc::new(PackfileStore::open_with_options(&folder, "blobs", [7; 32], options).unwrap());
        struct Release(Arc<(Mutex<bool>, Condvar)>);
        impl Drop for Release {
            fn drop(&mut self) {
                *self.0.0.lock().unwrap_or_else(|error| error.into_inner()) = true;
                self.0.1.notify_all();
            }
        }
        let release = Release(Arc::clone(&gate));
        let blob = |number: u8| Arc::<[u8]>::from(vec![number; 768 << 10]);
        assert!(store.try_put([1; 32], blob(1), true));

        let patience = Duration::from_secs(5);
        let requested = Arc::new(Pending::new(Vec::new(), None));
        let asked = Arc::new(Pending::new(Vec::new(), None));
        asked.asked.store(1, Ordering::Relaxed);
        for (pipeline, from_requested_lane) in [(&requested, true), (&asked, false)] {
            for responsive in [false, true] {
                let _blob = BlobBackground::enter(3, pipeline, from_requested_lane);
                let began = Instant::now();
                assert!(!store.put_waiting([2; 32], blob(2), true, patience, || {
                    can_wait_for_blob_writer(responsive)
                }));
                assert!(began.elapsed() < Duration::from_secs(1));
            }
        }

        let background = Arc::new(Pending::new(Vec::new(), None));
        let waiting = {
            let store = Arc::clone(&store);
            thread::spawn(move || {
                let _blob = BlobBackground::enter(0, &background, false);
                store.put_waiting([3; 32], blob(3), true, patience, || {
                    can_wait_for_blob_writer(false)
                })
            })
        };
        thread::sleep(Duration::from_millis(100));
        assert!(!waiting.is_finished());
        drop(release);
        assert!(waiting.join().unwrap());
        store.flush().unwrap();
        drop(Arc::into_inner(store).unwrap());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_draw_asking_for_a_pipeline_mid_wait_frees_its_blob_put_at_once() {
        use std::time::{Duration, Instant};
        use velo_pipeline::{PackfileOptions, PackfileStore, WriterHook};

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("velo-blob-ask-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let retained = Arc::clone(&gate);
        let options = PackfileOptions {
            max_queue_bytes: 1 << 20,
            room_poll: Duration::from_secs(30),
            before_batch: Some(WriterHook(Arc::new(move || {
                let (open, turned) = &*retained;
                let mut open = open.lock().unwrap();
                while !*open {
                    open = turned.wait(open).unwrap();
                }
            }))),
            ..PackfileOptions::default()
        };
        let store =
            Arc::new(PackfileStore::open_with_options(&folder, "blobs", [8; 32], options).unwrap());
        let blob = |number: u8| Arc::<[u8]>::from(vec![number; 768 << 10]);
        assert!(store.try_put([1; 32], blob(1), true));

        let background = Arc::new(Pending::new(Vec::new(), None));
        let waiting = {
            let (store, background) = (Arc::clone(&store), Arc::clone(&background));
            thread::spawn(move || {
                let _blob = BlobBackground::enter(0, &background, false);
                store.put_waiting([3; 32], blob(3), true, Duration::from_secs(60), || {
                    can_wait_for_blob_writer(false)
                })
            })
        };
        thread::sleep(Duration::from_millis(200));
        let parked = !waiting.is_finished();
        let requested = Instant::now();
        let first = first_ask(&background, 7);
        let put = waiting.join().unwrap();
        let freed_in = requested.elapsed();
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();

        assert!(parked);
        assert!(first);
        assert!(!put);
        assert!(freed_in < Duration::from_secs(2), "{freed_in:?}");
        assert!(!first_ask(&background, 8));
        assert_eq!(background.asked.load(Ordering::Relaxed), 7);
        store.flush().unwrap();
        drop(Arc::into_inner(store).unwrap());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_warmup_pipeline_whose_blob_was_refused_stays_resident() {
        use super::super::blobs::Warmed;
        assert!(releases_after_warmup(
            true,
            Warmed {
                passed: false,
                kept: 1,
                refused: 0
            }
        ));
        assert!(!releases_after_warmup(
            true,
            Warmed {
                passed: false,
                kept: 0,
                refused: 0
            }
        ));
        assert!(!releases_after_warmup(
            true,
            Warmed {
                passed: false,
                kept: 0,
                refused: 1
            }
        ));
        assert!(!releases_after_warmup(
            true,
            Warmed {
                passed: false,
                kept: 1,
                refused: 1
            }
        ));
        assert!(!releases_after_warmup(false, Warmed::default()));
    }

    #[test]
    fn a_warmup_left_unmade_is_not_marked_warmed_and_can_be_queued_again() {
        let unasked = Pending::new(Vec::new(), None);
        unasked.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(unasked.leave_unmade());
        assert!(!unasked.warmed.load(Ordering::Relaxed));
        assert_eq!(unasked.queue_state.load(Ordering::Relaxed), NOT_QUEUED);

        let requested = Pending::new(Vec::new(), None);
        requested.asked.store(1, Ordering::Relaxed);
        requested.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!requested.leave_unmade());
        assert_eq!(requested.queue_state.load(Ordering::Relaxed), MAKING);
    }

    #[test]
    fn only_disk_warmed_unasked_pipelines_become_eligible_for_recreation() {
        let base = Arc::new(Pending::new(Vec::new(), None));
        let quad = Pending::quad_of(&base);
        for pipeline in [&*base, &quad] {
            pipeline.queue_state.store(MAKING, Ordering::Relaxed);
            assert!(!pipeline.release_if_unasked(true));
            assert!(!pipeline.warmed.load(Ordering::Relaxed));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), MAKING);

            pipeline.asked.store(0, Ordering::Relaxed);
            assert!(!pipeline.release_if_unasked(false));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), MAKING);

            pipeline.asked.store(u64::MAX, Ordering::Relaxed);
            assert!(pipeline.release_if_unasked(false));
            assert!(pipeline.warmed.load(Ordering::Relaxed));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        }
    }

    #[test]
    fn preload_runs_only_when_asked_for() {
        assert!(!preload_asked(None));
        // `set VELO_PRELOAD=0 && velo ...` in cmd keeps the space before `&&`.
        for off in ["0", "0 ", " 0", "", " ", "off", "OFF", "false", "no"] {
            assert!(!preload_asked(Some(off)), "{off:?}");
        }
        for enabled in ["1", " 1 ", "on", "True", "yes"] {
            assert!(preload_asked(Some(enabled)), "{enabled:?}");
        }
    }

    #[test]
    fn flush_limit_reads_a_padded_number() {
        assert_eq!(flush_limit_s(None), PRELOAD_FLUSH_S);
        assert_eq!(flush_limit_s(Some("30")), 30);
        assert_eq!(flush_limit_s(Some("30 ")), 30);
        assert_eq!(flush_limit_s(Some("soon")), PRELOAD_FLUSH_S);
    }

    #[test]
    fn parse_wait_budget_handles_opt_in_values() {
        assert_eq!(parse_wait_budget(None), None);
        assert_eq!(parse_wait_budget(Some("")), None);
        assert_eq!(parse_wait_budget(Some("0")), None);
        assert_eq!(parse_wait_budget(Some(" 0 ")), None);
        assert_eq!(parse_wait_budget(Some("-5")), None);
        assert_eq!(parse_wait_budget(Some("invalid")), None);
        assert_eq!(parse_wait_budget(Some("8")), Some(Duration::from_millis(8)));
        assert_eq!(
            parse_wait_budget(Some(" 12 ")),
            Some(Duration::from_millis(12))
        );
    }

    #[test]
    fn default_workers_match_three_quarters_of_logical_threads() {
        for vendor in [CpuVendor::Intel, CpuVendor::Amd, CpuVendor::Other] {
            assert_eq!(default_workers_for(12, Some(31), vendor), 9);
            assert_eq!(default_workers_for(16, Some(31), vendor), 12);
            assert_eq!(default_workers_for(16, Some(15), vendor), 8);
            assert_eq!(default_workers_for(22, Some(15), vendor), 8);
            assert_eq!(default_workers_for(22, Some(23), vendor), 12);
            assert_eq!(default_workers_for(1, Some(7), vendor), 2);
            assert_eq!(default_workers_for(4, Some(127), vendor), 3);
        }
        assert_eq!(default_workers_for(24, Some(31), CpuVendor::Intel), 16);
        assert_eq!(default_workers_for(28, Some(63), CpuVendor::Intel), 16);
        assert_eq!(default_workers_for(32, Some(63), CpuVendor::Intel), 16);
        assert_eq!(default_workers_for(64, Some(255), CpuVendor::Intel), 16);
        for uncapped in [CpuVendor::Amd, CpuVendor::Other] {
            assert_eq!(default_workers_for(24, Some(31), uncapped), 18);
            assert_eq!(default_workers_for(32, Some(63), uncapped), 24);
            assert_eq!(default_workers_for(64, Some(255), uncapped), 24);
        }
    }

    #[test]
    fn the_16_compiler_cap_holds_on_intel_alone() {
        assert_eq!(
            worker_policy(32, Some(63), CpuVendor::Intel, None),
            (16, 16)
        );
        assert_eq!(
            worker_policy(28, Some(63), CpuVendor::Intel, None),
            (16, 16)
        );
        assert_eq!(worker_policy(32, Some(63), CpuVendor::Amd, None), (24, 28));
        assert_eq!(worker_policy(16, Some(63), CpuVendor::Amd, None), (12, 15));
        assert_eq!(
            worker_policy(16, Some(63), CpuVendor::Intel, None),
            (12, 15)
        );
        assert_eq!(worker_policy(32, Some(16), CpuVendor::Amd, None), (8, 8));
        assert_eq!(
            worker_policy(32, Some(63), CpuVendor::Intel, Some("24")),
            (24, 24)
        );
    }

    #[test]
    fn low_ram_caps_steady_hold_and_launcher_override() {
        for (ram, limit) in [
            (Some(11), 4),
            (Some(12), 4),
            (Some(15), 8),
            (Some(16), 8),
            (Some(17), 12),
            (Some(23), 12),
            (Some(24), 12),
            (Some(31), usize::MAX),
            (Some(63), usize::MAX),
            (None, usize::MAX),
        ] {
            for (vendor, steady_cap, hold_cap) in [
                (
                    CpuVendor::Intel,
                    INTEL_BULK_COMPILER_CAP,
                    INTEL_BULK_COMPILER_CAP,
                ),
                (CpuVendor::Amd, STEADY_COMPILER_CAP, HOLD_COMPILER_CAP),
            ] {
                for logical in [1_usize, 2, 12, 16, 22, 28, 32] {
                    let steady = (logical * 3 / 4).clamp(2, steady_cap);
                    let retained = logical.saturating_sub(1).clamp(2, hold_cap);
                    let high_override = (logical * 3 / 4).clamp(2, 24);
                    assert_eq!(
                        worker_policy(logical, ram, vendor, None),
                        (steady.min(limit), retained.min(limit))
                    );
                    for (value, expected) in [
                        ("1", 1),
                        (" 12 ", 12),
                        ("24", 24),
                        ("LOW", (logical / 4).max(1)),
                        ("medium", (logical / 2).max(2)),
                        ("high", high_override),
                        ("max", logical.clamp(2, 32)),
                    ] {
                        assert_eq!(
                            worker_policy(logical, ram, vendor, Some(value)),
                            (expected, expected)
                        );
                    }
                    assert_eq!(
                        worker_policy(logical, ram, vendor, Some("bad")),
                        (steady.min(limit), retained.min(limit))
                    );
                }
            }
        }
    }

    #[test]
    fn requested_compute_completes_while_extra_workers_stay_at_low_commit() {
        use std::sync::mpsc::channel;

        struct LowCommit {
            parked: std::sync::mpsc::Sender<()>,
            resume: std::sync::mpsc::Receiver<()>,
            building: AtomicBool,
        }
        impl CompileMemory for LowCommit {
            fn sample(&self) -> Headroom {
                Headroom {
                    commit: Some(1 << 30),
                    phys: 8 << 30,
                }
            }
            fn trim(&self) -> Option<u64> {
                panic!("commit pressure must not unlock DXCache")
            }
            fn report_trim(&self, _: u64, _: Headroom, _: Headroom) {
                unreachable!()
            }
            fn workers(&self) -> u64 {
                4
            }
            fn building(&self) -> bool {
                self.building.load(Ordering::Relaxed)
            }
            fn pause_started(&self, _: Headroom, retained: u64) {
                assert_eq!(retained, 2);
                self.parked.send(()).unwrap();
            }
            fn nap(&self) {
                self.resume.recv_timeout(Duration::from_secs(3)).unwrap();
                self.building.store(false, Ordering::Relaxed);
            }
        }

        for (eligible, demand) in [(1, true), (2, true), (2, false)] {
            let queue = Arc::new(CompileQueue::new());
            let (parked, parked_rx) = channel();
            let (resume, resume_rx) = channel();
            let (extra_done, extra_rx) = channel();
            let extra_queue = queue.clone();
            let extra = thread::spawn(move || {
                let memory = LowCommit {
                    parked,
                    resume: resume_rx,
                    building: AtomicBool::new(true),
                };
                let (p, _) = extra_queue.next(
                    2,
                    eligible,
                    true,
                    || (4, true),
                    || 0,
                    || {
                        hold_for_headroom(2, &AtomicU64::new(0), &memory);
                    },
                    None,
                );
                extra_done.send(p).unwrap();
            });
            let deadline = Duration::from_secs(2);
            parked_rx.recv_timeout(deadline).unwrap();
            let (finished, done_rx) = channel();
            let (prepared, ready_rx) = channel();
            let mut workers = Vec::new();
            for worker_thread in 0..eligible {
                let (queue, prepared, finished) =
                    (queue.clone(), prepared.clone(), finished.clone());
                workers.push(thread::spawn(move || {
                    let (p, _) = queue.next(
                        worker_thread,
                        eligible,
                        demand,
                        || {
                            prepared.send(()).unwrap();
                            (eligible, queue.at_phases())
                        },
                        || 0,
                        || panic!("a reserved worker must never park for memory"),
                        None,
                    );
                    // Exercise the same completion notification as a driver refusal,
                    // with no machine-dependent driver or shader work here.
                    p.finish_with(None);
                    finished.send(p).unwrap();
                }));
            }
            for _ in 0..eligible {
                ready_rx.recv_timeout(deadline).unwrap();
            }
            let phase = queue.phase_wait();
            for index in 0..eligible {
                let pending_result = pending("compute", &format!("requested-{index}"));
                {
                    let mut queued = queue.lock();
                    let priority = if !demand && index == 1 {
                        QUEUED
                    } else {
                        REQUESTED
                    };
                    assert_eq!(queued.push(&pending_result, priority), Some(true));
                    assert_eq!(pending_result.queue_state.load(Ordering::Relaxed), priority);
                    queue.available.notify_one();
                    queue.extra_available.notify_one();
                }
                let created = done_rx.recv_timeout(deadline).unwrap();
                assert!(Arc::ptr_eq(&created, &pending_result));
                assert!(pending_result.is_done());
                assert!(extra_rx.try_recv().is_err());
            }
            drop(phase);
            let pending_result = pending("compute", "after-pressure");
            queue.lock().push(&pending_result, REQUESTED);
            resume.send(()).unwrap();
            assert!(Arc::ptr_eq(
                &extra_rx.recv_timeout(deadline).unwrap(),
                &pending_result
            ));
            extra.join().unwrap();
            for worker_thread in workers {
                worker_thread.join().unwrap();
            }
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "real Windows D3D12 and Job Object commit limits"]
    fn job_object_low_commit_pipeline_wait_never_deadlocks() {
        use std::io::{Read, Write};
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use std::process::{Command, Stdio};
        use windows_sys::Win32::Foundation::HANDLE;

        // JOB_OBJECT_EXTENDED_LIMIT_INFORMATION on x86_64 Windows.
        #[repr(C)]
        #[derive(Default)]
        struct JobLimits {
            process_time: i64,
            job_time: i64,
            flags: u32,
            min_ws: usize,
            max_ws: usize,
            process_count: u32,
            affinity: usize,
            priority: u32,
            scheduling: u32,
            io_counters: [u64; 6],
            process_memory: usize,
            job_memory: usize,
            peak_process: usize,
            peak_job: usize,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateJobObjectW(attributes: *const std::ffi::c_void, name: *const u16) -> HANDLE;
            fn SetInformationJobObject(
                job: HANDLE,
                class: i32,
                limits: *const JobLimits,
                bytes: u32,
            ) -> i32;
            fn AssignProcessToJobObject(job: HANDLE, process: HANDLE) -> i32;
        }
        const CHILD: &str = "VELO_TEST_PIPELINE_JOB_CHILD";
        if let Ok(chosen_mode) = env::var(CHILD) {
            // Parent assigns the Job before letting this child allocate.
            std::io::stdin().read_exact(&mut [0]).unwrap();
            if let Ok(gib) = chosen_mode.parse::<usize>() {
                use windows_sys::Win32::System::Memory::{
                    MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc,
                };
                let memory = unsafe {
                    VirtualAlloc(
                        std::ptr::null(),
                        (gib + 1) << 30,
                        MEM_COMMIT | MEM_RESERVE,
                        PAGE_READWRITE,
                    )
                };
                assert!(
                    memory.is_null(),
                    "Job Object let the child commit above its cap"
                );
                eprintln!("Job Object rejected allocation over {gib} GiB");
                std::process::exit(86);
            }
            let limit = chosen_mode
                .strip_prefix("compile-")
                .map(|value| value.parse::<u64>().unwrap() << 30);
            job_object_compile_batch(limit);
            return;
        }

        for (chosen_mode, gib, expected) in [
            ("compile", 0, 0),
            ("6", 6, 86),
            ("compile-6", 6, 0),
            ("12", 12, 86),
            ("compile-12", 12, 0),
        ] {
            let task = (gib != 0).then(|| {
                let raw_value = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
                assert!(
                    !raw_value.is_null(),
                    "CreateJobObjectW: {}",
                    std::io::Error::last_os_error()
                );
                let task = unsafe { OwnedHandle::from_raw_handle(raw_value) };
                const EXTENDED_LIMIT_INFORMATION: i32 = 9;
                const JOB_MEMORY: u32 = 0x200;
                const KILL_ON_CLOSE: u32 = 0x2000;
                let limits = JobLimits {
                    flags: JOB_MEMORY | KILL_ON_CLOSE,
                    job_memory: gib << 30,
                    ..Default::default()
                };
                assert_ne!(
                    unsafe {
                        SetInformationJobObject(
                            raw_value,
                            EXTENDED_LIMIT_INFORMATION,
                            &limits,
                            size_of::<JobLimits>() as u32,
                        )
                    },
                    0,
                    "SetInformationJobObject: {}",
                    std::io::Error::last_os_error()
                );
                task
            });
            let mut child = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "pipeline::make::tests::job_object_low_commit_pipeline_wait_never_deadlocks",
                    "--include-ignored",
                    "--nocapture",
                ])
                .env(CHILD, chosen_mode)
                .env("VELO_PRELOAD_THREADS", "4")
                .env_remove("VELO_WARP")
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            if let Some(task) = &task {
                assert_ne!(
                    unsafe {
                        AssignProcessToJobObject(task.as_raw_handle(), child.as_raw_handle())
                    },
                    0,
                    "AssignProcessToJobObject: {}",
                    std::io::Error::last_os_error()
                );
            }
            child.stdin.take().unwrap().write_all(&[1]).unwrap();
            let began = Instant::now();
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    assert_eq!(
                        status.code(),
                        Some(expected),
                        "{chosen_mode} in {gib} GiB job"
                    );
                    break;
                }
                if began.elapsed() >= Duration::from_secs(60) {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("PipelineWait test exceeded 60 s in {gib} GiB job");
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[cfg(windows)]
    fn job_object_compile_batch(limit: Option<u64>) {
        use std::sync::mpsc::{Sender, channel};
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::core::s;
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };

        // JobObjectMemoryUsageInformation (28) reports current job commit.
        #[repr(C)]
        #[derive(Default)]
        struct JobMemoryUsage {
            committed: u64,
            peak: u64,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn QueryInformationJobObject(
                job: HANDLE,
                class: i32,
                result: *mut JobMemoryUsage,
                bytes: u32,
                written: *mut u32,
            ) -> i32;
        }
        fn job_commit() -> u64 {
            let mut usage = JobMemoryUsage::default();
            // SAFETY: null selects the innermost Job and the size matches the job-usage layout.
            let succeeded = unsafe {
                QueryInformationJobObject(
                    std::ptr::null_mut(),
                    28,
                    &mut usage,
                    size_of::<JobMemoryUsage>() as u32,
                    std::ptr::null_mut(),
                )
            };
            assert_ne!(
                succeeded,
                0,
                "QueryInformationJobObject: {}",
                std::io::Error::last_os_error()
            );
            usage.committed
        }

        struct Ballast(*mut std::ffi::c_void);
        impl Drop for Ballast {
            fn drop(&mut self) {
                // SAFETY: owns a successful VirtualAlloc reservation.
                unsafe { VirtualFree(self.0, 0, MEM_RELEASE) };
            }
        }

        struct JobCommit {
            cap: Option<u64>,
            parked: Sender<()>,
            building: AtomicBool,
            workers: u64,
        }
        impl CompileMemory for JobCommit {
            fn sample(&self) -> Headroom {
                Headroom {
                    commit: self.cap.map(|limit| limit.saturating_sub(job_commit())),
                    phys: u64::MAX,
                }
            }
            fn trim(&self) -> Option<u64> {
                panic!("physical memory was not the throttle")
            }
            fn report_trim(&self, _: u64, _: Headroom, _: Headroom) {
                unreachable!()
            }
            fn workers(&self) -> u64 {
                self.workers
            }
            fn building(&self) -> bool {
                self.building.load(Ordering::Acquire)
            }
            fn nap(&self) {
                thread::sleep(Duration::from_millis(10));
            }
            fn pause_started(&self, space_left: Headroom, retained: u64) {
                assert!(space_left.commit.unwrap() < COMPILE_LOW_COMMIT_HEADROOM_BYTES);
                assert_eq!(retained, 2);
                self.parked.send(()).unwrap();
            }
        }

        let device = velo_shader::emit::host::Host::new()
            .expect("real D3D12 hardware")
            .device;
        let root = crate::host::root_signature_from_params(
            &device,
            &[crate::host::root_param_descriptor(
                D3D12_ROOT_PARAMETER_TYPE_UAV,
                0,
            )],
        )
        .unwrap();
        let ballast = limit.map(|limit| {
            let reserve = limit
                .checked_sub(job_commit() + (1536 << 20))
                .expect("job can leave 1.5 GiB headroom");
            // SAFETY: reserve and commit pages owned only by this fixture.
            let memory = unsafe {
                VirtualAlloc(
                    std::ptr::null(),
                    reserve as usize,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            };
            assert!(
                !memory.is_null(),
                "commit ballast: {}",
                std::io::Error::last_os_error()
            );
            Ballast(memory)
        });
        let queue = Arc::new(CompileQueue::new());
        let (_, workers) = worker_count();
        assert_eq!(workers, 4);
        let (parked, parks) = channel();
        let memory = Arc::new(JobCommit {
            cap: limit,
            parked,
            building: AtomicBool::new(true),
            workers: workers as u64,
        });
        let short = Arc::new(AtomicU64::new(0));
        let active = (0..workers).map(|worker_thread| {
            let (queue, device, root, memory, short) = (queue.clone(), device.clone(), root.clone(), memory.clone(), short.clone());
            thread::spawn(move || loop {
                    let (p, _) = queue.next(worker_thread, 2, true, || (workers, memory.building()), || 0, || {
                        hold_for_headroom(worker_thread as u64, &short, &*memory);
                    }, None);
                    if p.shaders[0].hash == "job-finished" {
                        break;
                    }
                    let shader = format!("RWByteAddressBuffer output : register(u0); [numthreads(64,1,1)] void main(uint3 id : SV_DispatchThreadID) {{ output.Store(id.x*4, id.x+{}); }}", p.shaders[0].hash);
                    let code = crate::host::compile(&shader, s!("main"), s!("cs_5_1")).unwrap();
                    let descriptor = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                        ..Default::default()
                    };
                    let pipeline_state: windows::core::Result<ID3D12PipelineState> = unsafe { device.CreateComputePipelineState(&descriptor) };
                    drop(std::mem::ManuallyDrop::into_inner(descriptor.pRootSignature));
                    pipeline_state.unwrap();
                    p.finish_with(None);
            })
        }).collect::<Vec<_>>();
        if limit.is_some() {
            for _ in 2..workers {
                parks
                    .recv_timeout(Duration::from_secs(5))
                    .expect("extra worker did not park under real job commit pressure");
            }
            assert_eq!(short.load(Ordering::Relaxed), (workers - 2) as u64);
        }
        let pipelines = (1..=8)
            .map(|index| pending("compute", &index.to_string()))
            .collect::<Vec<_>>();
        {
            let mut queued = queue.lock();
            for pipeline in &pipelines {
                queued.push(pipeline, REQUESTED);
            }
            queue.wake_all();
        }
        let began = Instant::now();
        for this_pipeline in &pipelines {
            // Wait after the worker's claim to exercise the dispatch wait path.
            while this_pipeline.queue_state.load(Ordering::Acquire) != MAKING {
                assert!(
                    began.elapsed() < Duration::from_secs(40),
                    "worker failed to claim requested pipeline"
                );
                thread::yield_now();
            }
            wait_for(this_pipeline, 0);
            if limit.is_some() {
                assert!(
                    [worker_id(0), worker_id(1)]
                        .contains(&this_pipeline.maker.load(Ordering::Acquire))
                );
            }
        }
        let wait_us = BLOCKED_US.load(Ordering::Relaxed);
        assert!(wait_us < 45_000_000);
        if limit.is_some() {
            assert!(memory.sample().commit.unwrap() < COMPILE_LOW_COMMIT_HEADROOM_BYTES);
            assert_eq!(short.load(Ordering::Relaxed), (workers - 2) as u64);
        }
        eprintln!(
            "compiled {} D3D12 compute pipelines, PipelineWait {wait_us} us, job cap {limit:?}",
            pipelines.len()
        );

        memory.building.store(false, Ordering::Release);
        drop(ballast);
        {
            let mut queued = queue.lock();
            for _ in 0..workers {
                queued.push(&pending("compute", "job-finished"), REQUESTED);
            }
            queue.wake_all();
        }
        for thread in active {
            thread.join().unwrap();
        }
    }

    fn pending(stage: &'static str, name: &str) -> Arc<Pending> {
        let shader = Arc::new(Shader {
            stage,
            hash: name.to_owned(),
            cull: false,
            shadow: false,
            flicker_foliage: false,
            flicker_transform: false,
            container: Default::default(),
            translated: OnceLock::new(),
            unreplaced: OnceLock::new(),
            quad: OnceLock::new(),
            rr_strip: OnceLock::new(),
            rr_raw: OnceLock::new(),
        });
        Arc::new(Pending::new(vec![shader], None))
    }

    #[test]
    fn compile_workers_move_between_tiers_only_when_bulk_building_changes() {
        use velo_core::thread_policy::HybridTier::{TierB, TierC};
        let mut positioned = None;
        let mut applied = Vec::new();
        for bulk in [true, true, true, false, false, true, false, false] {
            move_to(&mut positioned, worker_tier(bulk), |tier| {
                applied.push(tier);
                true
            });
        }
        assert_eq!(applied, vec![TierB, TierC, TierB, TierC]);
        assert_eq!(positioned, Some(TierC));
    }

    #[test]
    fn a_placement_that_has_to_be_retried_is_attempted_again_on_the_next_job() {
        use velo_core::thread_policy::HybridTier::{TierB, TierC};
        use velo_core::thread_policy::PlacementOutcome::{
            ApiError, Applied, TemporarilyIneligible, Unsupported,
        };
        assert!(placement_settled(Applied));
        assert!(placement_settled(Unsupported));
        assert!(!placement_settled(TemporarilyIneligible));
        assert!(!placement_settled(ApiError));
        let mut positioned = None;
        let mut attempts = Vec::new();
        let mut outcomes = [TemporarilyIneligible, ApiError, Applied, Applied].into_iter();
        for bulk in [true, true, true, true, false] {
            move_to(&mut positioned, worker_tier(bulk), |tier| {
                attempts.push(tier);
                placement_settled(outcomes.next().unwrap())
            });
        }
        assert_eq!(attempts, vec![TierB, TierB, TierB, TierC]);
        assert_eq!(positioned, Some(TierC));
    }

    #[test]
    fn blob_writers_change_priority_only_when_raised_changes() {
        let mut raised = None;
        let mut applied = Vec::new();
        for expected in [true, true, false, false, false, true] {
            move_to(&mut raised, expected, |normal| {
                applied.push(normal);
                true
            });
        }
        assert_eq!(applied, vec![true, false, true]);
        let mut gameplay = None;
        let mut first = Vec::new();
        move_to(&mut gameplay, false, |normal| {
            first.push(normal);
            true
        });
        assert_eq!(first, vec![false]);
    }

    #[test]
    fn the_deferred_drain_is_on_unless_set_to_0() {
        for enabled in [None, Some(""), Some("1"), Some("on"), Some("yes")] {
            assert!(parse_deferred_drain(enabled), "{enabled:?}");
        }
        for off in [
            Some("0"),
            Some(" 0 "),
            Some("off"),
            Some("FALSE"),
            Some("no"),
        ] {
            assert!(!parse_deferred_drain(off), "{off:?}");
        }
    }

    #[test]
    fn the_drain_leaves_one_active_worker_for_demand_uses_at_most_two_and_waits_for_nothing_waiting()
     {
        let drainers = |workers: usize| {
            (0..8)
                .filter(|&index| drains_deferred(index, workers, 8, 0, false, false))
                .count()
        };
        assert_eq!([1, 2, 3, 4, 8].map(drainers), [0, 1, 2, 2, 2]);
        for worker_thread in 0..4 {
            for workers in 1..4 {
                let drains = worker_thread < (workers - 1).min(2);
                assert_eq!(
                    drains_deferred(worker_thread, workers, 8, 0, false, false),
                    drains,
                    "{worker_thread} of {workers}"
                );
                assert!(!drains_deferred(worker_thread, workers, 8, 1, false, false));
                assert!(!drains_deferred(worker_thread, workers, 8, 0, true, false));
                assert!(!drains_deferred(worker_thread, workers, 8, 0, false, true));
            }
        }
    }

    #[test]
    fn the_drain_never_holds_every_worker_the_in_play_cap_will_leave() {
        let steady: usize = 6;
        for play_cap in 1..=steady {
            let allowance = play_cap.saturating_sub(1).min(DRAIN_WORKERS);
            for presented in [0, IN_PLAY_AFTER_PRESENTS - 1, IN_PLAY_AFTER_PRESENTS] {
                let workers = active_workers(steady, steady, play_cap, presented, false, false);
                let drainers: Vec<_> = (0..steady)
                    .filter(|&index| drains_deferred(index, workers, play_cap, 0, false, false))
                    .collect();
                assert_eq!(
                    drainers,
                    (0..allowance).collect::<Vec<_>>(),
                    "cap {play_cap} at {presented} presents"
                );
            }
        }
    }

    #[test]
    fn a_drainer_rechecks_the_cap_and_bulk_mode_after_sampling_headroom() {
        let deferred = pending("mesh", "deferred-recheck");
        for (worker_thread, chosen_mode) in [
            (1, [(4, false), (4, false)]),
            (0, [(4, false), (4, true)]),
            (0, [(4, false), (1, false)]),
        ] {
            let queue = Arc::new(CompileQueue::new());
            queue.defer(&deferred);
            let calls = Arc::new(AtomicUsize::new(0));
            let popped = {
                let (queue, calls) = (queue.clone(), calls.clone());
                thread::spawn(move || {
                    queue
                        .next(
                            worker_thread,
                            2,
                            false,
                            || chosen_mode[calls.fetch_add(1, Ordering::Relaxed).min(1)],
                            || 0,
                            || {},
                            None,
                        )
                        .1
                })
            };
            thread::sleep(Duration::from_millis(300));
            assert!(
                !popped.is_finished(),
                "worker {worker_thread} under {chosen_mode:?} took the deferred pipeline"
            );
            {
                let mut queued = queue.lock();
                queued.push(&pending("mesh", "demanded-recheck"), REQUESTED);
                queue.wake_all();
            }
            assert_eq!(popped.join().unwrap(), Lane::Requested);
            assert_eq!(queue.lock().deferred.len(), 1);
        }

        let queue = Arc::new(CompileQueue::new());
        queue.defer(&deferred);
        let (drained, lane) = std::sync::mpsc::channel();
        thread::spawn({
            let queue = queue.clone();
            move || drained.send(queue.next(0, 2, false, || (4, false), || 0, || {}, None).1)
        });
        assert_eq!(
            lane.recv_timeout(Duration::from_secs(20)).unwrap(),
            Lane::Deferred
        );
    }

    #[test]
    fn deferred_pipelines_never_reach_the_hold_lanes_and_drain_only_while_untouched() {
        let mut queue = Queue::new();
        let untouched = pending("mesh", "untouched");
        let requested = pending("mesh", "asked");
        let warmed = pending("mesh", "warmed");
        warmed.warmed.store(true, Ordering::Relaxed);
        let queued = pending("compute", "queued");
        for item in [&requested, &warmed, &queued, &untouched] {
            queue.deferred.push_back(item.clone());
        }
        assert!(queue.pop(0, 4, false).is_none());
        queue.push(&queued, QUEUED);
        queue.push(&requested, REQUESTED);
        let popped: Vec<String> = iter::from_fn(|| {
            queue.done(0);
            queue.pop(0, 4, false)
        })
        .map(|item| item.shaders[0].hash.clone())
        .collect();
        assert_eq!(popped, vec!["asked", "queued"]);
        queue.done(0);
        let drained = queue
            .pop_deferred(1)
            .expect("the untouched pipeline drains");
        assert!(Arc::ptr_eq(&drained, &untouched));
        assert_eq!(drained.queue_state.load(Ordering::Relaxed), MAKING);
        assert_eq!(drained.maker.load(Ordering::Relaxed), worker_id(1));
        assert!(queue.deferred.is_empty());
        assert!(queue.pop_deferred(1).is_none());
        assert_eq!(queue.push(&drained, REQUESTED), None);
    }

    #[test]
    fn one_deferred_pop_scans_a_bounded_stale_prefix_and_the_next_pop_resumes() {
        let mut queue = Queue::new();
        let stale: Vec<_> = (0..DEFERRED_SCAN + 8)
            .map(|index| {
                let pending_result = pending("mesh", &format!("stale-{index}"));
                pending_result.warmed.store(true, Ordering::Relaxed);
                pending_result
            })
            .collect();
        let untouched = pending("mesh", "untouched");
        queue.deferred.extend(stale.iter().cloned());
        queue.deferred.push_back(untouched.clone());
        assert!(queue.pop_deferred(0).is_none());
        assert_eq!(queue.deferred.len(), 9);
        let drained = queue
            .pop_deferred(0)
            .expect("the next scan reaches the untouched pipeline");
        assert!(Arc::ptr_eq(&drained, &untouched));
        assert!(queue.deferred.is_empty());
    }

    #[test]
    fn a_blob_writer_priority_the_os_refused_is_retried() {
        let mut current = None;
        let mut requested = Vec::new();
        follow_priority(&mut current, true, |raised| {
            requested.push(raised);
            false
        });
        assert_eq!(current, None);
        follow_priority(&mut current, true, |raised| {
            requested.push(raised);
            true
        });
        assert_eq!(current, Some(true));
        follow_priority(&mut current, true, |_| {
            unreachable!("an applied priority is not set again")
        });
        assert_eq!(requested, vec![true, true]);
    }

    #[test]
    fn prewarm_tier_is_full_unless_set_to_essential_fast_or_off() {
        for full in [None, Some(""), Some("full"), Some("FULL"), Some("lazy")] {
            assert_eq!(parse_prewarm_tier(full), PrewarmTier::Full, "{full:?}");
        }
        for essential in [Some("essential"), Some(" Essential ")] {
            assert_eq!(
                parse_prewarm_tier(essential),
                PrewarmTier::Essential,
                "{essential:?}"
            );
        }
        for fast in [Some("fast"), Some(" FAST ")] {
            assert_eq!(parse_prewarm_tier(fast), PrewarmTier::Fast, "{fast:?}");
        }
        for off in [Some("off"), Some(" NONE "), Some("0")] {
            assert_eq!(parse_prewarm_tier(off), PrewarmTier::Off, "{off:?}");
        }
    }

    #[test]
    fn prewarm_off_leaves_every_pipeline_to_its_first_draw() {
        assert!(!drains_left_out(PrewarmTier::Off, || unreachable!(
            "off never asks for the background drain"
        )));
        assert!(drains_left_out(PrewarmTier::Essential, || true));
        assert!(!drains_left_out(PrewarmTier::Fast, || false));
    }

    #[test]
    fn the_fast_tier_prewarms_dispatched_compute_culling_bake_and_drawn_and_falls_back_to_essential()
     {
        let culling = Arc::new(Shader {
            stage: "vertex",
            hash: "cv".to_owned(),
            cull: true,
            shadow: false,
            flicker_foliage: false,
            flicker_transform: false,
            container: Default::default(),
            translated: OnceLock::new(),
            unreplaced: OnceLock::new(),
            quad: OnceLock::new(),
            rr_strip: OnceLock::new(),
            rr_raw: OnceLock::new(),
        });
        let pair = |vertex: Arc<Shader>, pixel: Arc<Shader>| {
            Arc::new(Pending::new(vec![vertex, pixel], None))
        };
        let requested = pair(shader("vertex", "asked"), shader("pixel", "asked"));
        let never = pair(shader("vertex", "never"), shader("pixel", "never"));
        let dispatched_once = pending("compute", "c0");
        let never_dispatched = pending("compute", "c1");
        let drawn: std::collections::HashSet<String> = [requested.key.clone()].into();
        let dispatched: std::collections::HashSet<String> = [dispatched_once.key.clone()].into();
        let keeps = [
            dispatched_once.clone(),
            pair(culling, shader("pixel", "cp")),
            pair(
                shader("vertex", "bv"),
                shader("pixel", crate::draw::BAKE_PIXEL_SHADERS[0]),
            ),
            requested.clone(),
            Arc::new(Pending::quad_of(&requested)),
        ];
        for keep in &keeps {
            assert!(
                fast_or_essential(keep, true, &dispatched, &drawn),
                "{}",
                keep.key
            );
        }
        for item in [
            never_dispatched.clone(),
            never.clone(),
            Arc::new(Pending::quad_of(&never)),
        ] {
            assert!(
                !fast_or_essential(&item, true, &dispatched, &drawn),
                "{}",
                item.key
            );
        }
        let none = std::collections::HashSet::new();
        for (syncs, listed) in [(false, &dispatched), (true, &none), (false, &none)] {
            assert!(fast_or_essential(&never_dispatched, syncs, listed, &drawn));
            assert!(!fast_or_essential(&never, syncs, listed, &drawn));
            for keep in &keeps {
                assert_eq!(
                    fast_or_essential(keep, syncs, listed, &drawn),
                    essential(keep, &drawn),
                    "{}",
                    keep.key
                );
            }
        }
    }

    #[test]
    fn the_essential_tier_keeps_compute_culling_bake_and_drawn_pipelines_but_not_undrawn_shadow() {
        let marked = |stage, name: &str, cull, shadow| {
            Arc::new(Shader {
                stage,
                hash: name.to_owned(),
                cull,
                shadow,
                flicker_foliage: false,
                flicker_transform: false,
                container: Default::default(),
                translated: OnceLock::new(),
                unreplaced: OnceLock::new(),
                quad: OnceLock::new(),
                rr_strip: OnceLock::new(),
                rr_raw: OnceLock::new(),
            })
        };
        let drawn_with = |vertex: Arc<Shader>, pixel: Arc<Shader>| {
            Arc::new(Pending::new(vec![vertex, pixel], None))
        };
        let plain = |name: &str| drawn_with(shader("vertex", name), shader("pixel", name));
        let requested = plain("asked");
        let never = plain("never");
        let drawn_shadow = drawn_with(shader("vertex", "dsv"), marked("pixel", "dsp", false, true));
        let undrawn_shadow = drawn_with(shader("vertex", "sv"), marked("pixel", "sp", false, true));
        let drawn: std::collections::HashSet<String> =
            [requested.key.clone(), drawn_shadow.key.clone()].into();
        let keeps = [
            pending("compute", "c0"),
            drawn_with(marked("vertex", "cv", true, false), shader("pixel", "cp")),
            drawn_with(
                shader("vertex", "bv"),
                shader("pixel", crate::draw::BAKE_PIXEL_SHADERS[0]),
            ),
            drawn_shadow,
            requested.clone(),
            Arc::new(Pending::quad_of(&requested)),
        ];
        for keep in &keeps {
            assert!(essential(keep, &drawn), "{}", keep.key);
        }
        for item in [
            never.clone(),
            Arc::new(Pending::quad_of(&never)),
            undrawn_shadow,
        ] {
            assert!(!essential(&item, &drawn), "{}", item.key);
        }
    }

    fn drained(queue: &mut Queue) -> Vec<String> {
        iter::from_fn(|| {
            queue.done(0);
            queue.pop(0, 1, false)
        })
        .map(|item| item.shaders[0].hash.clone())
        .collect()
    }

    fn shader(stage: &'static str, name: &str) -> Arc<Shader> {
        Arc::new(Shader {
            stage,
            hash: name.to_owned(),
            cull: false,
            shadow: false,
            flicker_foliage: false,
            flicker_transform: false,
            container: Default::default(),
            translated: OnceLock::new(),
            unreplaced: OnceLock::new(),
            quad: OnceLock::new(),
            rr_strip: OnceLock::new(),
            rr_raw: OnceLock::new(),
        })
    }

    fn took(queue: &mut Queue, worker_thread: usize) -> String {
        queue.done(worker_thread);
        let pop_result = queue
            .pop(worker_thread, 12, false)
            .expect("a pipeline queued");
        pop_result
            .shaders
            .iter()
            .map(|shader| shader.hash.as_str())
            .collect::<Vec<_>>()
            .join("+")
    }

    #[test]
    fn graphics_lane_passes_over_a_shader_another_worker_compiles_first() {
        let [m1, m2, m3, m4] = ["m1", "m2", "m3", "m4"].map(|item| shader("mesh", item));
        let [pa, pb, pc, pd, pe, pf, pg] =
            ["pa", "pb", "pc", "pd", "pe", "pf", "pg"].map(|item| shader("pixel", item));
        let of = |this_shader: &Arc<Shader>, p: &Arc<Shader>| {
            Arc::new(Pending::new(vec![this_shader.clone(), p.clone()], None))
        };
        let mut queue = Queue::new();
        let [a1, a2, b1, c1] = [of(&m1, &pa), of(&m1, &pb), of(&m2, &pc), of(&m3, &pd)];
        for item in [&a1, &a2, &b1, &c1] {
            queue.push(item, QUEUED);
        }
        assert_eq!(took(&mut queue, 0), "m1+pa");
        assert_eq!(took(&mut queue, 1), "m2+pc");
        let requested = of(&m1, &pe);
        queue.push(&requested, REQUESTED);
        assert_eq!(took(&mut queue, 2), "m1+pe");
        assert_eq!(took(&mut queue, 0), "m1+pb");
        assert_eq!(took(&mut queue, 1), "m3+pd");
        let [e1, e2] = [of(&m4, &pf), of(&m4, &pg)];
        queue.push(&e1, QUEUED);
        queue.push(&e2, QUEUED);
        assert_eq!(took(&mut queue, 0), "m4+pf");
        assert_eq!(took(&mut queue, 1), "m4+pg");
        assert!(queue.pop(2, 12, false).is_none());
        let quad = Pending::quad_of(&a1);
        let [base, variant] = [
            a1.stage_keys().collect::<Vec<_>>(),
            quad.stage_keys().collect::<Vec<_>>(),
        ];
        assert_eq!(base[0], variant[0]);
        assert_ne!(base[1], variant[1]);
    }

    #[test]
    fn queue_makes_asked_first_then_fifo_queued() {
        let mut queue = Queue::new();
        let [v1, c1, v2, c2] = [
            pending("vertex", "v1"),
            pending("compute", "c1"),
            pending("vertex", "v2"),
            pending("compute", "c2"),
        ];
        for item in [&v1, &c1, &v2, &c2] {
            assert_eq!(queue.push(item, QUEUED), Some(true));
        }
        // Queued again changes nothing; asked for, it goes ahead of all.
        // In a one-worker queue, the compute lane retains its slot.
        assert_eq!(queue.push(&v1, QUEUED), None);
        assert_eq!(queue.push(&v2, REQUESTED), Some(false));
        assert_eq!(drained(&mut queue), ["v2", "c1", "c2", "v1"]);
        assert_eq!(v1.queue_state.load(Ordering::Relaxed), MAKING);
    }

    #[test]
    fn graphics_get_a_slot_while_compute_is_still_queued() {
        let mut queue = Queue::new();
        let compute = ["c0", "c1", "c2", "c3", "c4"].map(|name| pending("compute", name));
        let graphics = pending("vertex", "g");
        for item in compute.iter().chain([&graphics]) {
            queue.push(item, QUEUED);
        }
        for (worker_thread, p) in compute[..3].iter().enumerate() {
            assert!(Arc::ptr_eq(&queue.pop(worker_thread, 4, false).unwrap(), p));
        }
        assert!(Arc::ptr_eq(&queue.pop(3, 4, false).unwrap(), &graphics));
        queue.done(3);
        assert!(Arc::ptr_eq(&queue.pop(3, 4, false).unwrap(), &compute[3]));
    }

    #[test]
    fn requests_win_even_when_the_compute_slots_are_full() {
        let mut queue = Queue::new();
        let [first, requested, background] =
            ["first", "asked", "background"].map(|name| pending("compute", name));
        let graphics = pending("vertex", "g");
        queue.push(&first, REQUESTED);
        assert!(Arc::ptr_eq(&queue.pop(0, 2, false).unwrap(), &first));
        queue.push(&background, QUEUED);
        queue.push(&graphics, QUEUED);
        queue.push(&requested, REQUESTED);
        assert!(Arc::ptr_eq(&queue.pop(1, 2, false).unwrap(), &requested));
        queue.done(1);
        assert!(queue.pop(1, 2, true).is_none());
        assert!(Arc::ptr_eq(&queue.pop(1, 2, false).unwrap(), &graphics));
        queue.done(1);
        assert!(Arc::ptr_eq(&queue.pop(1, 2, false).unwrap(), &background));
    }

    #[test]
    fn compute_skips_conflicting_shaders_and_stale_entries() {
        let mut queue = Queue::new();
        let shared = shader("compute", "shared");
        let [first, second] =
            std::array::from_fn(|_| Arc::new(Pending::new(vec![shared.clone()], None)));
        let stale = pending("compute", "stale");
        let unused = pending("compute", "unused");
        for item in [&first, &second, &stale, &unused] {
            queue.push(item, QUEUED);
        }
        stale.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(Arc::ptr_eq(&queue.pop(0, 12, false).unwrap(), &first));
        assert!(Arc::ptr_eq(&queue.pop(1, 12, false).unwrap(), &unused));
        queue.done(0);
        assert!(Arc::ptr_eq(&queue.pop(0, 12, false).unwrap(), &second));
        assert!(queue.pop(2, 12, false).is_none());
    }

    #[test]
    fn conflicting_compute_yields_to_graphics_then_falls_back_to_fifo() {
        let mut queue = Queue::new();
        let shared = shader("compute", "shared");
        let [first, second, third] =
            std::array::from_fn(|_| Arc::new(Pending::new(vec![shared.clone()], None)));
        let graphics = pending("vertex", "g");
        for item in [&first, &second, &third, &graphics] {
            queue.push(item, QUEUED);
        }
        assert!(Arc::ptr_eq(&queue.pop(0, 12, false).unwrap(), &first));
        assert!(Arc::ptr_eq(&queue.pop(1, 12, false).unwrap(), &graphics));
        assert!(Arc::ptr_eq(&queue.pop(2, 12, false).unwrap(), &second));
        assert!(Arc::ptr_eq(&queue.pop(3, 12, false).unwrap(), &third));
    }

    #[test]
    fn compute_scan_stops_at_its_bound() {
        let mut queue = Queue::new();
        let shared = shader("compute", "shared");
        let first = Arc::new(Pending::new(vec![shared.clone()], None));
        queue.push(&first, QUEUED);
        assert!(Arc::ptr_eq(&queue.pop(0, 12, false).unwrap(), &first));
        for _ in 0..SHADER_SCAN {
            queue.push(&Arc::new(Pending::new(vec![shared.clone()], None)), QUEUED);
        }
        queue.push(&pending("compute", "other"), QUEUED);
        let graphics = pending("vertex", "g");
        queue.push(&graphics, QUEUED);
        assert!(Arc::ptr_eq(&queue.pop(1, 12, false).unwrap(), &graphics));
    }

    #[test]
    fn queue_passes_over_one_a_title_thread_claimed() {
        let mut queue = Queue::new();
        let [left, right] = [pending("compute", "a"), pending("compute", "b")];
        queue.push(&left, QUEUED);
        queue.push(&right, QUEUED);
        left.queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(drained(&mut queue), ["b"]);
    }

    #[test]
    fn hold_priority_switch_parses() {
        assert!(parse_raise_in_hold(Some("normal")));
        assert!(parse_raise_in_hold(Some(" 1 ")));
        assert_eq!(parse_raise_in_hold(Some("other")), RAISE_IN_HOLD_DEFAULT);
        assert!(!parse_raise_in_hold(Some("Below")));
        assert_eq!(parse_raise_in_hold(None), RAISE_IN_HOLD_DEFAULT);
    }

    #[test]
    fn menu_workers_leave_one_logical_cpu_and_cap_at_16_on_intel_and_28_elsewhere() {
        for (logical, intel, elsewhere) in [
            (1, 2, 2),
            (4, 3, 3),
            (12, 11, 11),
            (16, 15, 15),
            (20, 16, 19),
            (24, 16, 23),
            (28, 16, 27),
            (32, 16, 28),
            (64, 16, 28),
        ] {
            assert_eq!(hold_workers_for(logical, Some(63), CpuVendor::Intel), intel);
            assert_eq!(
                hold_workers_for(logical, Some(63), CpuVendor::Amd),
                elsewhere
            );
            assert_eq!(
                hold_workers_for(logical, Some(63), CpuVendor::Other),
                elsewhere
            );
        }
    }

    #[test]
    fn held_background_order_uses_the_largest_stage_and_keeps_ties_stable() {
        for hold in [true, false] {
            let mut lane = VecDeque::new();
            for (name, lengths) in [("first", [5, 5]), ("heavy", [1, 9]), ("tie", [5, 1])] {
                let mut stages = Vec::new();
                for (stage, length) in ["mesh", "pixel"].into_iter().zip(lengths) {
                    let mut shader_result = shader(stage, name);
                    Arc::get_mut(&mut shader_result).unwrap().container =
                        super::super::catalog::ContainerBytes::Owned(vec![0; length].into());
                    stages.push(shader_result);
                }
                Queue::enqueue_background(&mut lane, &Arc::new(Pending::new(stages, None)), hold);
            }
            let order: Vec<_> = lane
                .iter()
                .map(|this_lane| this_lane.shaders[0].hash.as_str())
                .collect();
            assert_eq!(
                order,
                if hold {
                    ["heavy", "first", "tie"]
                } else {
                    ["first", "heavy", "tie"]
                }
            );
            let mut queue = Queue::new();
            queue.compute_queued = lane.clone();
            queue.queued = lane;
            queue.order_for_hold();
            for lane in [&queue.compute_queued, &queue.queued] {
                assert_eq!(
                    lane.iter()
                        .map(|this_lane| this_lane.shaders[0].hash.as_str())
                        .collect::<Vec<_>>(),
                    ["heavy", "first", "tie"]
                );
            }
        }
    }

    #[test]
    fn only_menu_hold_uses_extra_workers_and_phases_restore_steady_workers() {
        let limit = in_play_worker_cap(9, None);
        assert_eq!(limit, 2);
        assert_eq!(active_workers(12, 9, limit, 119, false, false), 9);
        assert_eq!(active_workers(12, 9, limit, 120, false, false), 2);
        assert_eq!(active_workers(12, 9, limit, 120, true, false), 12);
        assert_eq!(active_workers(12, 9, limit, 120, false, true), 9);
        assert_eq!(
            active_workers(12, 9, in_play_worker_cap(9, Some(" 0 ")), 120, false, false),
            9
        );
        assert_eq!(active_workers(1, 9, limit, 120, false, false), 1);
    }

    #[test]
    fn an_extra_worker_sleeps_in_play_and_wakes_for_render_phases() {
        let queue = Arc::new(CompileQueue::new());
        let (entered, enter) = std::sync::mpsc::channel();
        let (claimed, claim) = std::sync::mpsc::channel();
        let pending_result = pending("compute", "phase");
        queue.lock().push(&pending_result, QUEUED);
        let worker_queue = queue.clone();
        let worker_thread = thread::spawn(move || {
            let (p, _) = worker_queue.next(
                11,
                2,
                false,
                || {
                    let bulk = worker_queue.at_phases();
                    entered.send(bulk).unwrap();
                    (active_workers(12, 12, 2, 120, false, bulk), bulk)
                },
                || 0,
                || {},
                None,
            );
            claimed.send(p).unwrap();
        });
        let timeout = Duration::from_secs(5);
        assert!(!enter.recv_timeout(timeout).unwrap());
        // Both the waiter transition and phase activation take the queue lock.
        // The extra worker's only wakeup here comes from entering the phase.
        {
            let _queue = queue.lock();
            assert!(claim.try_recv().is_err());
        }
        let phase = queue.phase_wait();
        assert!(Arc::ptr_eq(
            &claim.recv_timeout(timeout).unwrap(),
            &pending_result
        ));
        worker_thread.join().unwrap();
        let another = queue.phase_wait();
        drop(phase);
        assert!(queue.at_phases());
        drop(another);
        assert!(!queue.at_phases());
    }

    #[test]
    fn a_preload_run_leaves_when_the_writer_has_none_queued_or_at_its_limit() {
        let this_from_seconds = Duration::from_secs;
        assert!(!flushed(5, this_from_seconds(0), this_from_seconds(120)));
        assert!(!flushed(5, this_from_seconds(119), this_from_seconds(120)));
        assert!(flushed(5, this_from_seconds(120), this_from_seconds(120)));
        // Not in its first second: the last blobs may not be queued yet.
        assert!(!flushed(
            0,
            Duration::from_millis(500),
            this_from_seconds(120)
        ));
        assert!(flushed(0, this_from_seconds(1), this_from_seconds(120)));
        assert!(flushed(0, this_from_seconds(0), this_from_seconds(0)));
    }

    #[test]
    fn a_wait_is_said_only_when_long_and_in_play() {
        assert!(long_in_play(LONG_WAIT, false));
        assert!(long_in_play(Duration::from_secs(5), false));
        assert!(!long_in_play(LONG_WAIT - Duration::from_millis(1), false));
        assert!(!long_in_play(Duration::from_secs(5), true));
    }

    #[test]
    fn workers_are_raised_only_while_the_title_is_held_and_only_if_asked() {
        assert!(RAISE_IN_HOLD_DEFAULT);
        assert!(raised_now(true, true));
        assert!(!raised_now(false, true));
        assert!(!raised_now(true, false));
        assert!(!raised_now(false, false));
    }

    #[test]
    fn post_hold_gameplay_keeps_workers_below_normal_unless_opted_in() {
        assert!(!parse_in_play_boost(None));
        assert!(!parse_in_play_boost(Some("0")));
        assert!(!parse_in_play_boost(Some("off")));
        assert!(parse_in_play_boost(Some("1")));
        assert!(parse_in_play_boost(Some(" ON ")));

        // During startup hold or render-phase wait, boosts are permitted.
        assert!(can_boost_now(true, false, false));
        assert!(can_boost_now(false, true, false));
        // During post-hold gameplay, boosts stay disabled by default so rare mid-game
        // compiles remain THREAD_PRIORITY_BELOW_NORMAL and yield to title/subrender threads.
        assert!(!can_boost_now(false, false, false));
        // Explicit opt-in restores mid-game boosting.
        assert!(can_boost_now(false, false, true));
    }

    #[test]
    fn gameplay_donations_last_exactly_one_make_with_background_boost_off() {
        check_gameplay_boost(
            "gameplay_donations_last_exactly_one_make_with_background_boost_off",
            true,
            false,
        );
    }

    #[test]
    fn donation_off_suppresses_requested_pops_and_waiters_unless_in_play_boost_is_on() {
        assert!(parse_donate_boost(None));
        assert!(parse_donate_boost(Some("1")));
        assert!(parse_donate_boost(Some("on")));
        for off in ["0", " false ", "OFF"] {
            assert!(!parse_donate_boost(Some(off)));
        }
        let name = "donation_off_suppresses_requested_pops_and_waiters_unless_in_play_boost_is_on";
        check_gameplay_boost(name, false, false);
        check_gameplay_boost(name, false, true);
    }

    fn check_gameplay_boost(name: &str, donate: bool, in_play: bool) {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
            THREAD_PRIORITY_NORMAL,
        };

        const CHILD: &str = "VELO_TEST_PIPELINE_DONATION_CHILD";
        let flag = if in_play { "1" } else { "0" };
        if let Ok(child) = env::var(CHILD) {
            if child != flag {
                return;
            }
        } else {
            let mut command = std::process::Command::new(env::current_exe().unwrap());
            command
                .arg("--exact")
                .arg(format!("pipeline::make::tests::{name}"))
                .env("VELO_PIPELINE_IN_PLAY_BOOST", flag)
                .env("VELO_PIPELINE_WAIT_MS", "1")
                .env("VELO_PRELOAD_THREADS", "1")
                .env(CHILD, flag);
            if donate {
                command.env_remove("VELO_PIPELINE_DONATE_BOOST");
            } else {
                command.env("VELO_PIPELINE_DONATE_BOOST", "0");
            }
            let result = command.output().unwrap();
            let stdout = String::from_utf8_lossy(&result.stdout);
            let stderr = String::from_utf8_lossy(&result.stderr);
            assert!(
                result.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{stderr}"
            );
            return;
        }
        assert_eq!(in_play_boost(), in_play);
        assert_eq!(donate_boost(), donate);
        assert!(!holding_input() && !QUEUE.at_phases());
        // Slot 0 is reserved for the real worker launched by ready() below.
        let i = 1;
        register_worker(i);
        let (lock, mark) = (&PRIORITY_LOCKS[i], &BOOSTED[i]);
        let priority = || unsafe { GetThreadPriority(GetCurrentThread()) };
        assert!(set_own_thread_priority(false));
        for lane in [QUEUED, REQUESTED] {
            let mut queue = Queue::new();
            let pending_result = pending("mesh", "warm");
            if lane == REQUESTED {
                pending_result.asked.store(1, Ordering::Relaxed);
            }
            queue.push(&pending_result, lane);
            let (p, requested) = queue.pop_job(i, 2, false).unwrap();
            assert_eq!(requested, lane == REQUESTED);
            let raised = boost_on_pop(lock, mark, &p, requested, || set_own_thread_priority(true));
            assert_eq!(raised, lane == REQUESTED && (donate || in_play));
            if !requested {
                assert_eq!(priority(), THREAD_PRIORITY_BELOW_NORMAL);
                p.asked.store(1, Ordering::Relaxed);
                thread::scope(|s| {
                    s.spawn(|| boost_maker(&p));
                });
            }
            if !donate && !in_play {
                assert_eq!(mark.load(Ordering::Relaxed), BOOST_NONE);
                assert_eq!(priority(), THREAD_PRIORITY_BELOW_NORMAL);
                continue;
            }
            assert_eq!(mark.load(Ordering::Relaxed), BOOST_RAISED);
            lower_all_workers_below_normal();
            assert_eq!(priority(), THREAD_PRIORITY_NORMAL);
            p.maker.store(0, Ordering::SeqCst);
            let raised = after_made(lock, mark, Some(false));
            assert_eq!(mark.load(Ordering::Relaxed), BOOST_NONE);
            assert_eq!(raised, None);
            boost_maker(&p);
            set_own_priority(lock, mark, raised, false, |expected| {
                assert!(set_own_thread_priority(expected))
            });
            assert_eq!(priority(), THREAD_PRIORITY_BELOW_NORMAL);
        }

        // A background worker already owns this PSO and the shared budget
        // has advanced past this frame. ready() cannot rely on until_made.
        let pending_result = pending("mesh", "in-flight");
        let mut queue = Queue::new();
        queue.push(&pending_result, QUEUED);
        let (_, requested) = queue.pop_job(i, 2, false).unwrap();
        assert!(!requested);
        pending_result.asked.store(1, Ordering::Relaxed);
        wait_budgeted(
            &pending("mesh", "prior"),
            frame::current() + 1,
            Duration::from_millis(1),
        );
        assert!(ready(&pending_result).is_none());
        lower_all_workers_below_normal();
        assert_eq!(
            priority(),
            if donate || in_play {
                THREAD_PRIORITY_NORMAL
            } else {
                THREAD_PRIORITY_BELOW_NORMAL
            }
        );
    }

    #[test]
    fn blocking_graphics_hydrate_blobs_unless_disabled_or_low_on_commit() {
        const CHILD: &str = "VELO_TEST_LASTING_RESIDENCY";
        let Ok(mode) = env::var(CHILD) else {
            for chosen_mode in ["default", "off", "no-shadow-or-cull", "preload"] {
                let mut command = std::process::Command::new(env::current_exe().unwrap());
                command.arg("--exact")
                    .arg("pipeline::make::tests::blocking_graphics_hydrate_blobs_unless_disabled_or_low_on_commit")
                    .env(CHILD, chosen_mode)
                    .env("VELO_KEEP_DRAWN_PIPELINES", "0")
                    .env("VELO_PRELOAD", if chosen_mode == "preload" { "1" } else { "0 " })
                    .env_remove("VELO_KEEP_LASTING_PIPELINES")
                    .env_remove("VELO_SHADOW_WAIT")
                    .env_remove("VELO_CULL_FIRST");
                if chosen_mode == "off" {
                    command.env("VELO_KEEP_LASTING_PIPELINES", "0");
                } else if chosen_mode == "no-shadow-or-cull" {
                    command
                        .env("VELO_SHADOW_WAIT", "0")
                        .env("VELO_CULL_FIRST", "0");
                }
                let out = command.output().unwrap();
                let stdout = String::from_utf8_lossy(&out.stdout);
                assert!(
                    out.status.success() && stdout.contains("1 passed"),
                    "{stdout}\n{}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            return;
        };
        let marked = |name: &str, shadow, cull| {
            let mut pixel = shader("pixel", name);
            Arc::get_mut(&mut pixel).unwrap().shadow = shadow;
            Arc::get_mut(&mut pixel).unwrap().cull = cull;
            Pending::new(vec![shader("vertex", "vs"), pixel], None)
        };
        let bake = marked(crate::draw::BAKE_PIXEL_SHADERS[0], false, false);
        let shadow = marked("shadow", true, false);
        let cull = marked("cull", false, true);
        let plain = marked("plain", false, false);
        assert!(!essential(&shadow, &std::collections::HashSet::new()));
        // Initialize the production guard before feeding known samples.
        assert!(!plain.keep_for_draws());
        for (gib, low) in [(7, false), (3, true), (5, true), (6, false)] {
            apply_drawn_commit_guard(&SystemCommit {
                used: 0,
                limit: gib << 30,
            });
            for (p, expected) in [
                (&plain, false),
                (
                    &bake,
                    matches!(mode.as_str(), "default" | "no-shadow-or-cull"),
                ),
                (&shadow, mode == "default"),
                (&cull, mode == "default"),
            ] {
                let keep = p.keep_for_draws();
                assert_eq!(keep, expected && !low, "{} at {gib} GiB", p.key);
                assert_eq!(p.needs_blob_only(keep), !keep);
                assert_eq!(p.release_if_unasked(keep), !keep);
            }
        }
    }

    #[test]
    fn drawn_pipeline_residency_defaults_on_with_opt_out_and_commit_guard() {
        assert!(parse_keep_drawn_pipelines(None));
        assert!(parse_keep_drawn_pipelines(Some("")));
        assert!(parse_keep_drawn_pipelines(Some("1")));
        assert!(parse_keep_drawn_pipelines(Some("on")));
        assert!(!parse_keep_drawn_pipelines(Some("0")));
        assert!(!parse_keep_drawn_pipelines(Some("off")));
        assert!(!parse_keep_drawn_pipelines(Some("FALSE")));
        assert!(!parse_keep_drawn_pipelines(Some(" no ")));

        assert!(drawn_commit_headroom_low(
            DRAWN_LOW_COMMIT_HEADROOM_BYTES - 1
        ));
        assert!(!drawn_commit_headroom_low(DRAWN_LOW_COMMIT_HEADROOM_BYTES));
        assert!(!drawn_commit_headroom_low(16 << 30));
    }

    #[test]
    fn lasting_retention_uses_the_launcher_ram_boundary_and_explicit_overrides() {
        for ram in [None, Some(0), Some(32_607), Some(32_768)] {
            assert!(!keep_lasting_pipelines(None, || ram));
        }
        assert!(keep_lasting_pipelines(None, || Some(32_769)));
        assert!(keep_lasting_pipelines(Some("1"), || panic!(
            "explicit on skips RAM detection"
        )));
        assert!(!keep_lasting_pipelines(Some("0"), || panic!(
            "explicit off skips RAM detection"
        )));
        assert!(keep_lasting_pipelines_with_low_memory(
            None,
            Some("0"),
            || Some(16_384)
        ));
        assert!(!keep_lasting_pipelines_with_low_memory(
            None,
            Some("1"),
            || Some(65_536)
        ));
        assert!(!keep_lasting_pipelines_with_low_memory(
            None,
            None,
            || Some(16_384)
        ));
    }

    #[test]
    fn the_compile_throttle_pauses_only_past_the_kept_workers_and_only_when_short() {
        const GIB: u64 = 1 << 30;
        let levels = [
            0,
            GIB,
            2 * GIB - 1,
            2 * GIB,
            3 * GIB - 1,
            3 * GIB,
            4 * GIB - 1,
            4 * GIB,
            6 * GIB,
            8 * GIB,
        ];
        let phys_levels = [
            0,
            440 << 20,
            GIB - 1,
            GIB,
            (1536 << 20) - 1,
            1536 << 20,
            3 * GIB,
            64 * GIB,
            u64::MAX,
        ];
        for commit in levels.map(Some).into_iter().chain([None]) {
            for phys in phys_levels {
                for throttled in [false, true] {
                    for workers in 0..=16u64 {
                        for worker_thread in 0..16u64 {
                            let sampled = commit.unwrap_or(u64::MAX);
                            let short = if throttled {
                                sampled < 3 * GIB || phys < 1536 << 20
                            } else {
                                sampled < 2 * GIB || phys < GIB
                            };
                            let retained = match commit {
                                Some(this_commit) if this_commit >= 4 * GIB => (workers / 2).max(4),
                                Some(this_commit) if this_commit >= 2 * GIB => workers.clamp(2, 4),
                                _ => 2,
                            };
                            let space_left = Headroom { commit, phys };
                            assert_eq!(
                                space_left.kept_workers(workers),
                                retained,
                                "{commit:?} {workers}"
                            );
                            assert_eq!(
                                space_left.pauses(worker_thread, workers, throttled),
                                short && worker_thread >= retained,
                                "{commit:?} {phys} {throttled} {workers} {worker_thread}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_16_gib_machine_keeps_four_of_eight_workers_until_commit_falls_under_2_gib() {
        const GIB: u64 = 1 << 30;
        let tight_phys = Headroom {
            commit: Some(5 * GIB),
            phys: 800 << 20,
        };
        assert_eq!(tight_phys.kept_workers(8), 4);
        assert!(!tight_phys.pauses(3, 8, false));
        assert!(tight_phys.pauses(4, 8, false));
        let band = Headroom {
            commit: Some(3 * GIB),
            phys: 800 << 20,
        };
        assert_eq!(band.kept_workers(8), 4);
        assert!(!band.pauses(3, 8, false));
        let low = Headroom {
            commit: Some(2 * GIB - 1),
            phys: 8 * GIB,
        };
        assert_eq!(low.kept_workers(8), 2);
        assert!(low.pauses(2, 8, false));
        assert!(!low.pauses(1, 8, false));
        let healthy = Headroom {
            commit: Some(3 * GIB),
            phys: 1536 << 20,
        };
        assert!(!healthy.short(true));
        assert!(
            !Headroom {
                commit: Some(2 * GIB),
                phys: GIB
            }
            .short(false)
        );
    }

    #[test]
    fn with_4_gib_of_commit_headroom_short_physical_memory_keeps_half_the_workers() {
        const GIB: u64 = 1 << 30;
        let space_left = Headroom {
            commit: Some(51 * GIB),
            phys: 440 << 20,
        };
        assert_eq!(space_left.kept_workers(12), 6);
        assert!(!space_left.pauses(5, 12, false));
        assert!(space_left.pauses(6, 12, false));
        assert!(space_left.pauses(6, 12, true));
        assert_eq!(space_left.kept_workers(3), 4);
        assert!(!space_left.pauses(2, 3, false));
        let edge = Headroom {
            commit: Some(4 * GIB),
            phys: 0,
        };
        assert_eq!(edge.kept_workers(12), 6);
        let under = Headroom {
            commit: Some(4 * GIB - 1),
            phys: 0,
        };
        assert_eq!(under.kept_workers(12), 4);
        let critical = Headroom {
            commit: Some(2 * GIB - 1),
            phys: 0,
        };
        assert_eq!(critical.kept_workers(12), 2);
        let fine = Headroom {
            commit: Some(51 * GIB),
            phys: 3 * GIB,
        };
        assert!(!fine.pauses(11, 12, true));
        let unknown = Headroom {
            commit: None,
            phys: 440 << 20,
        };
        assert_eq!(unknown.kept_workers(12), 2);
        assert!(unknown.pauses(2, 12, false));
        assert_eq!(unknown.phys_mb(), Some(440));
        assert_eq!(
            Headroom {
                commit: None,
                phys: u64::MAX
            }
            .phys_mb(),
            None
        );
    }

    fn gib(commit: u64, phys_mib: u64) -> Headroom {
        Headroom {
            commit: Some(commit << 30),
            phys: phys_mib << 20,
        }
    }

    struct Script<'a> {
        rooms: &'a [Headroom],
        sampled: Cell<usize>,
        freed: Option<u64>,
        short: &'a AtomicU64,
        trims: RefCell<Vec<u64>>,
        naps: RefCell<Vec<u64>>,
        reports: RefCell<Vec<(u64, Headroom, Headroom)>>,
        building_naps: usize,
        warned: Cell<Option<(Headroom, u64)>>,
    }

    impl<'a> Script<'a> {
        fn new(rooms: &'a [Headroom], short: &'a AtomicU64) -> Self {
            Self {
                rooms,
                sampled: Cell::new(0),
                freed: None,
                short,
                trims: RefCell::new(Vec::new()),
                naps: RefCell::new(Vec::new()),
                reports: RefCell::new(Vec::new()),
                building_naps: usize::MAX,
                warned: Cell::new(None),
            }
        }

        fn held(&self) -> u64 {
            self.short.load(Ordering::Relaxed)
        }
    }

    impl CompileMemory for Script<'_> {
        fn sample(&self) -> Headroom {
            let following = self.sampled.get();
            self.sampled.set(following + 1);
            self.rooms[following]
        }

        fn trim(&self) -> Option<u64> {
            self.trims.borrow_mut().push(self.held());
            self.freed
        }

        fn report_trim(&self, raw_bytes: u64, earlier: Headroom, later: Headroom) {
            self.reports.borrow_mut().push((raw_bytes, earlier, later));
        }

        fn workers(&self) -> u64 {
            12
        }

        fn building(&self) -> bool {
            self.naps.borrow().len() < self.building_naps
        }

        fn nap(&self) {
            self.naps.borrow_mut().push(self.held());
        }

        fn pause_started(&self, space_left: Headroom, kept_workers: u64) {
            self.warned.set(Some((space_left, kept_workers)));
        }
    }

    #[test]
    fn the_driver_cache_is_trimmed_whenever_physical_memory_is_short_and_then_resampled() {
        const GIB: u64 = 1 << 30;
        const BYTES: u64 = 18 << 30;
        let trimmed = |first: Headroom, then: Headroom, throttled: bool, freed: Option<u64>| {
            let short = AtomicU64::new(0);
            let rooms = [then];
            let script = Script {
                freed,
                ..Script::new(&rooms, &short)
            };
            let space_left = headroom_after_trim(throttled, first, &script);
            let trims = script.trims.borrow().len();
            (
                space_left,
                trims,
                script.reports.take(),
                script.sampled.get(),
            )
        };
        let later = Headroom {
            commit: Some(51 * GIB),
            phys: 19 * GIB,
        };
        for short in [
            Headroom {
                commit: Some(51 * GIB),
                phys: 440 << 20,
            },
            Headroom {
                commit: Some(GIB),
                phys: 440 << 20,
            },
            Headroom {
                commit: None,
                phys: 440 << 20,
            },
            Headroom {
                commit: Some(2 * GIB),
                phys: GIB - 1,
            },
        ] {
            let reported = vec![(BYTES, short, later)];
            assert_eq!(
                trimmed(short, later, false, Some(BYTES)),
                (later, 1, reported, 1),
                "{short:?}"
            );
            assert_eq!(
                trimmed(short, later, false, None),
                (later, 1, vec![], 1),
                "{short:?}"
            );
        }

        let commit_only = Headroom {
            commit: Some(GIB),
            phys: 8 * GIB,
        };
        assert_eq!(
            trimmed(commit_only, later, true, Some(BYTES)),
            (commit_only, 0, vec![], 0)
        );
        let enough = Headroom {
            commit: Some(51 * GIB),
            phys: 1280 << 20,
        };
        assert_eq!(
            trimmed(enough, later, false, Some(BYTES)),
            (enough, 0, vec![], 0)
        );
        let reported = vec![(BYTES, enough, later)];
        assert_eq!(
            trimmed(enough, later, true, Some(BYTES)),
            (later, 1, reported, 1)
        );
        let resumed = Headroom {
            commit: Some(4 * GIB),
            phys: 1536 << 20,
        };
        assert_eq!(
            trimmed(resumed, later, true, Some(BYTES)),
            (resumed, 0, vec![], 0)
        );
    }

    #[test]
    fn a_worker_that_keeps_running_counts_as_short_only_while_it_trims() {
        let short = AtomicU64::new(0);
        let rooms = [gib(51, 440); 2];
        let script = Script::new(&rooms, &short);
        hold_for_headroom(2, &short, &script);
        assert_eq!(*script.trims.borrow(), vec![1]);
        assert!(script.naps.borrow().is_empty());
        assert_eq!(script.warned.get(), None);
        assert_eq!(short.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_paused_worker_counts_as_short_through_every_nap_and_trim_until_it_leaves() {
        let short = AtomicU64::new(0);
        let low = gib(51, 440);
        let rooms = [low, low, low, low, gib(51, 19 << 10)];
        let script = Script::new(&rooms, &short);
        hold_for_headroom(8, &short, &script);
        assert_eq!(script.warned.get(), Some((gib(51, 440), 6)));
        assert_eq!(*script.trims.borrow(), vec![1, 1]);
        assert_eq!(*script.naps.borrow(), vec![1, 1]);
        assert_eq!(script.sampled.get(), 5);
        assert_eq!(short.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn while_another_worker_is_short_a_running_worker_uses_the_resume_thresholds() {
        let short = AtomicU64::new(1);
        let rooms = [gib(7, 1280), gib(7, 1280), gib(7, 1600)];
        let script = Script::new(&rooms, &short);
        hold_for_headroom(7, &short, &script);
        assert_eq!(*script.trims.borrow(), vec![2]);
        assert_eq!(*script.naps.borrow(), vec![2]);
        assert_eq!(short.load(Ordering::Relaxed), 1);

        let alone = AtomicU64::new(0);
        let script = Script::new(&rooms, &alone);
        hold_for_headroom(7, &alone, &script);
        assert!(script.trims.borrow().is_empty() && script.naps.borrow().is_empty());
        assert_eq!(script.sampled.get(), 1);
    }

    #[test]
    fn a_paused_worker_that_sees_bulk_compile_end_leaves_without_sampling_again() {
        let short = AtomicU64::new(0);
        let rooms = [gib(51, 440); 2];
        let script = Script {
            building_naps: 1,
            ..Script::new(&rooms, &short)
        };
        hold_for_headroom(8, &short, &script);
        assert_eq!((script.naps.borrow().len(), script.sampled.get()), (1, 2));
        assert_eq!(short.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_sibling_trim_is_resampled_before_warning_or_napping() {
        let short = AtomicU64::new(0);
        let rooms = [gib(51, 585), gib(51, 23_162)];
        let script = Script::new(&rooms, &short);
        hold_for_headroom(8, &short, &script);
        assert_eq!(script.sampled.get(), 2);
        assert_eq!(*script.trims.borrow(), vec![1]);
        assert_eq!(script.warned.get(), None);
        assert!(script.naps.borrow().is_empty());
        assert!(script.reports.borrow().is_empty());
        assert_eq!(short.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_successful_trim_decides_from_the_fresh_sample_at_the_entry_thresholds() {
        let short = AtomicU64::new(0);
        let rooms = [gib(51, 440), gib(51, 1280)];
        let script = Script {
            freed: Some(1 << 30),
            ..Script::new(&rooms, &short)
        };
        hold_for_headroom(8, &short, &script);
        assert!(script.naps.borrow().is_empty());
        assert_eq!(script.warned.get(), None);
        assert_eq!(script.reports.borrow().len(), 1);
        assert_eq!(short.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_paused_worker_waits_for_3_gib_of_commit_headroom_before_it_resumes() {
        let short = AtomicU64::new(0);
        let first = gib(1, 512);
        let mid = gib(2, 2048);
        assert!(!mid.short(false) && mid.pauses(4, 12, true));
        let rooms = [first, first, mid, mid, gib(3, 2048)];
        let script = Script::new(&rooms, &short);
        hold_for_headroom(4, &short, &script);
        assert_eq!((script.naps.borrow().len(), script.sampled.get()), (3, 5));
        assert_eq!(*script.trims.borrow(), vec![1]);
        assert_eq!(script.warned.get(), Some((first, 2)));
        assert_eq!(short.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn every_check_samples_while_a_worker_is_short_and_one_in_eight_otherwise() {
        let checks = AtomicU64::new(1);
        assert!(samples_headroom(true, &checks));
        assert_eq!(checks.load(Ordering::Relaxed), 1);
        let sampled: Vec<bool> = (0..16).map(|_| samples_headroom(false, &checks)).collect();
        let location: Vec<usize> = (0..16).filter(|&index| sampled[index]).collect();
        assert_eq!(location, vec![7, 15]);
    }

    #[test]
    fn quad_mask_variants_skip_wait_budget_while_normal_pipelines_keep_dropped_once_guard() {
        let b = Some(Duration::from_millis(8));
        // With VELO_QUAD_VARIANT_WAIT=1, an unset budget keeps the default path.
        for lasting in [false, true] {
            for is_quad in [false, true] {
                for dropped_once in [false, true] {
                    assert_eq!(
                        budgeted_wait(lasting, is_quad, dropped_once, None, true),
                        BudgetedWait::DefaultPath
                    );
                }
            }
        }
        // Lasting pipelines keep the default wait path.
        assert_eq!(
            budgeted_wait(true, false, false, b, true),
            BudgetedWait::DefaultPath
        );
        assert_eq!(
            budgeted_wait(true, true, false, b, true),
            BudgetedWait::DefaultPath
        );
        // Non-lasting quad_mask variants skip spending wait budget (base fallback).
        assert_eq!(
            budgeted_wait(false, true, false, b, true),
            BudgetedWait::SkipQuadVariant
        );
        assert_eq!(
            budgeted_wait(false, true, true, b, true),
            BudgetedWait::SkipQuadVariant
        );
        // Normal non-lasting pipelines spend budget once, then fall back to DefaultPath.
        assert_eq!(
            budgeted_wait(false, false, false, b, true),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(
            budgeted_wait(false, false, true, b, true),
            BudgetedWait::DefaultPath
        );
    }

    #[test]
    fn quad_mask_variants_stay_resident_only_while_commit_headroom_holds() {
        assert!(keeps_quad_variant(true, false));
        // Low Windows commit headroom pauses their retention, as the drawn pipelines'.
        assert!(!keeps_quad_variant(true, true));
        assert!(!keeps_quad_variant(false, false));
        assert!(!keeps_quad_variant(false, true));
    }

    #[test]
    fn quad_mask_variants_are_not_waited_for_by_default() {
        let b = Some(Duration::from_millis(8));
        for allowance in [None, b] {
            for dropped_once in [false, true] {
                assert_eq!(
                    budgeted_wait(false, true, dropped_once, allowance, false),
                    BudgetedWait::SkipQuadVariant
                );
                // A lasting variant (a bake target) keeps the default wait.
                assert_eq!(
                    budgeted_wait(true, true, dropped_once, allowance, false),
                    BudgetedWait::DefaultPath
                );
            }
        }
        // Other pipelines are unchanged by it.
        assert_eq!(
            budgeted_wait(false, false, false, None, false),
            BudgetedWait::DefaultPath
        );
        assert_eq!(
            budgeted_wait(true, false, false, None, false),
            BudgetedWait::DefaultPath
        );
        assert_eq!(
            budgeted_wait(false, false, false, b, false),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
    }

    #[test]
    fn blocked_time_counts_the_whole_wait_past_the_frame_budget() {
        // A title thread making a pipeline itself does not stop at `left`:
        // the counter keeps the compile past the budget, which the clamped
        // value used for the give-back would drop.
        static SPENT: Mutex<FrameSpent> = Mutex::new((None, Duration::ZERO));
        let earlier = BLOCKED_US.load(Ordering::Relaxed);
        run_with_frame_budget(&SPENT, Duration::from_millis(2), 42, |left| {
            assert!(left <= Duration::from_millis(2));
            thread::sleep(Duration::from_millis(20));
        });
        let added = BLOCKED_US.load(Ordering::Relaxed).saturating_sub(earlier);
        assert!(added >= 10_000, "only {added} us of a >=20 ms wait counted");
    }

    #[test]
    fn a_thread_still_on_an_older_frame_takes_none_of_a_newer_frames_budget() {
        let allowance = Duration::from_millis(500);
        let spent: Mutex<FrameSpent> = Mutex::new((None, Duration::ZERO));
        let mut ran = 0;
        run_with_frame_budget(&spent, allowance, 11, |left| {
            assert_eq!(left, allowance);
            ran += 1;
        });
        let after_11 = *spent.lock().unwrap();
        assert_eq!(after_11.0, Some(11));
        assert!(after_11.1 < allowance);
        run_with_frame_budget(&spent, allowance, 10, |_| ran += 1);
        assert_eq!(ran, 1, "the older frame waited");
        assert_eq!(*spent.lock().unwrap(), after_11);
        run_with_frame_budget(&spent, allowance, 11, |left| {
            assert_eq!(left, allowance - after_11.1);
            ran += 1;
        });
        assert_eq!(ran, 2);
        run_with_frame_budget(&spent, allowance, 12, |left| {
            assert_eq!(left, allowance);
            ran += 1;
        });
        assert_eq!(ran, 3);
        assert_eq!(spent.lock().unwrap().0, Some(12));
    }

    #[test]
    fn a_frame_whose_budget_is_taken_gives_a_second_thread_nothing() {
        let allowance = Duration::from_millis(500);
        let spent: Mutex<FrameSpent> = Mutex::new((None, Duration::ZERO));
        run_with_frame_budget(&spent, allowance, 7, |left| {
            assert_eq!(left, allowance);
            run_with_frame_budget(&spent, allowance, 7, |_| {
                panic!("a second budget in one frame")
            });
        });
    }
}

#[cfg(test)]
mod leave_out_tests {
    use super::parse_leave_out;

    #[test]
    fn parses_prefixed_and_unprefixed_hashes_case_insensitively() {
        let (hashes, invalid) = parse_leave_out(Some(
            " 0xC10E7D95D8266D2A, 0X43FC2AF1F70920F1, c10e7d95d8266d2a, ",
        ));
        assert_eq!(hashes, ["c10e7d95d8266d2a", "43fc2af1f70920f1",]);
        assert!(invalid.is_empty());
    }

    #[test]
    fn await_drained_wakes_immediately_and_breaks_when_stuck() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::{Arc, Condvar, Mutex};
        use std::time::Duration;

        let lock = Arc::new(Mutex::new(()));
        let done = Arc::new(Condvar::new());
        let waiting = Arc::new(AtomicU64::new(1));
        let finished = Arc::new(AtomicU64::new(0));
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = {
            let (lock, done, waiting, finished, tx) = (
                lock.clone(),
                done.clone(),
                waiting.clone(),
                finished.clone(),
                tx,
            );
            std::thread::spawn(move || {
                let left = super::await_drained(
                    &lock,
                    &done,
                    &waiting,
                    &finished,
                    Duration::from_secs(90),
                );
                let _ = tx.send(left);
            })
        };
        assert!(rx.recv_timeout(Duration::from_millis(120)).is_err());
        finished.fetch_add(1, Ordering::Relaxed);
        assert_eq!(waiting.fetch_sub(1, Ordering::Relaxed), 1);
        {
            let _held = lock.lock().unwrap();
            done.notify_all();
        }
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5))
                .expect("wakes on drain"),
            0
        );
        waiter.join().unwrap();

        // Stuck-pipeline breaker returns non-zero left count when <= STUCK_LEFT stalls.
        let stuck_waiting = AtomicU64::new(2);
        let stuck_finished = AtomicU64::new(10);
        let left = super::await_drained(
            &Mutex::new(()),
            &Condvar::new(),
            &stuck_waiting,
            &stuck_finished,
            Duration::ZERO,
        );
        assert_eq!(left, 2);
    }

    #[test]
    fn reports_non_hash_tokens_and_ignores_empty_entries() {
        let (hashes, invalid) = parse_leave_out(Some(" , all,not-a-hash,0x,1234, "));
        assert!(hashes.is_empty());
        assert_eq!(invalid, ["all", "not-a-hash", "0x", "1234"]);
        assert_eq!(parse_leave_out(None), (Vec::new(), Vec::new()));
        assert_eq!(parse_leave_out(Some(" , ")), (Vec::new(), Vec::new()));
    }

    #[test]
    fn amd_leave_out_supports_default_off_on_and_custom_hash_lists() {
        // Non-AMD always empty regardless of env.
        assert!(super::parse_amd_leave_out(None, false, false).is_empty());
        assert!(super::parse_amd_leave_out(Some("on,4cc64e0e379e2541"), false, false).is_empty());

        // Native Windows AMD defaults to explosion mesh hash.
        assert_eq!(
            super::parse_amd_leave_out(None, true, true),
            vec![super::AMD_EXPLOSION_MESH]
        );
        assert_eq!(
            super::parse_amd_leave_out(Some("default"), true, true),
            vec![super::AMD_EXPLOSION_MESH]
        );
        assert!(super::parse_amd_leave_out(Some("default"), true, false).is_empty());
        assert_eq!(
            super::parse_amd_leave_out(Some("on"), true, false),
            vec![super::AMD_EXPLOSION_MESH]
        );

        // Off disables everything.
        for off in ["0", "off", "none", "false", "no"] {
            assert!(
                super::parse_amd_leave_out(Some(off), true, true).is_empty(),
                "{off}"
            );
        }

        // Custom hash list + default merges and deduplicates case-insensitively.
        assert_eq!(
            super::parse_amd_leave_out(
                Some("default,4CC64E0E379E2541,0x4cc64e0e379e2541"),
                true,
                true
            ),
            vec![super::AMD_EXPLOSION_MESH, "4cc64e0e379e2541"]
        );
        assert_eq!(
            super::parse_amd_leave_out(Some("4cc64e0e379e2541"), true, true),
            vec!["4cc64e0e379e2541"]
        );

        // Unrecognized/typo values preserve the native Windows AMD default instead of silently disabling it.
        for bad in ["yes", "true", "not-a-hash", "0x1234"] {
            assert_eq!(
                super::parse_amd_leave_out(Some(bad), true, true),
                vec![super::AMD_EXPLOSION_MESH],
                "typo {bad:?} must keep default AMD TDR workaround"
            );
            assert!(super::parse_amd_leave_out(Some(bad), true, false).is_empty());
        }
    }

    #[test]
    fn make_caught_marks_panicking_pipeline_done_and_clears_maker() {
        use super::{Ordering, Pending, make_caught};
        let waiting = Pending::new(Vec::new(), None);
        waiting.maker.store(5, Ordering::Release);
        let mut ran = false;
        make_caught(&waiting, || ran = true);
        assert!(ran);
        assert!(
            !waiting.is_done(),
            "non-panicking work owns its own completion"
        );
        assert_eq!(waiting.maker.load(Ordering::Acquire), 5);

        let panicked = Pending::new(Vec::new(), None);
        panicked.maker.store(9, Ordering::Release);
        make_caught(&panicked, || panic!("simulated compile worker panic"));
        assert!(
            panicked.is_done(),
            "panicking worker must mark pipeline done so waiters wake"
        );
        assert!(
            matches!(panicked.made.get(), Some(None)),
            "failed pipeline must record None"
        );
        assert_eq!(
            panicked.maker.load(Ordering::Acquire),
            0,
            "maker id must clear on panic"
        );
    }
}
