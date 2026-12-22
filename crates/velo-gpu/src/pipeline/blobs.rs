//! Compiled host pipelines kept on disk, one cached blob each.
//!
//! Each host pipeline's own cache, `GetCachedBlob`, is kept in a file of
//! its own, named by a hash of all that its host description holds
//! ([`name`]: kind, root signature, the translated shaders' code, which
//! changes when a translation does, and the graphics state), and handed
//! back at creation as `D3D12_CACHED_PIPELINE_STATE`. A pipeline is
//! written once, when it is made, and nothing written is written again.
//!
//! The host's pipeline library, which this replaced, is written whole at
//! every save: 5.35 GB with the pipelines of earlier translations in it,
//! over 79 s under Proton, and a run that ended before a save did lost all
//! it had compiled (two runs compiled the same 2,500 one after
//! the other).
//!
//! - An entry's name is split into its first two hex digits and the rest.
//!   Native Windows uses a directory for the adapter, driver and PIX mode,
//!   or keeps blobs in process if that identity is unavailable.
//!   Each file has a header of ours (a tag, the blob's length and a hash
//!   of it), then the host's blob. A file that is short, of another tag or
//!   whose hash does not match is counted as damaged and taken as absent.
//! - Entries are written once, by one writer thread below normal priority
//!   fed by a channel, to a temporary name and renamed when complete: a
//!   file under an entry's name is always whole. The one lock shared with
//!   creation is the map of blobs still queued, held for a lookup, an
//!   insert or a removal and never over a disk call. What the queue holds
//!   when the process is killed is lost and compiled again by the next run.
//! - The host refuses a blob of another adapter, driver or vkd3d-proton
//!   build (`D3D12_ERROR_ADAPTER_NOT_FOUND`, `D3D12_ERROR_DRIVER_VERSION_MISMATCH`,
//!   also for a blob it finds damaged) or of another description
//!   (`E_INVALIDARG`): vkd3d-proton's `d3d12_cached_pipeline_state_validate`.
//!   The pipeline is then created without it, the code counted, and the
//!   entry replaced.
//!   Under vkd3d-proton each such host has a folder of its own
//!   ([`vkd3d_host`]), so only a blob it finds damaged is refused there.
//! - Under vkd3d-proton a pipeline made without a library has a
//!   `VkPipelineCache` of its own, and its blob holds that cache's data and
//!   the pipeline's SPIR-V, while vkd3d-proton keeps no cache of its own
//!   ([`prepare_host`]); with its own cache a blob holds no driver data.
//! - The list of the title's creations (`created`) is appended to by the
//!   writer (at most every 20 s, from the sweep), and at the end.

use super::created;
use super::make;
use crate::host;
use crate::indirect;
use crate::pix;
use std::array;
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::ffi;
use std::fs;
use std::fs::File;
use std::io;
use std::io::ErrorKind;
use std::mem;
use std::path::{Path, PathBuf};
use std::process;
use std::ptr;
use std::slice;
use std::sync::atomic::{
    AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed},
};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::thread;
use std::thread::Builder;
use std::time::{Duration, Instant};
use velo_pipeline::ReadOutcome;
use velo_tracy::Zone;
use windows::Win32;

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;

#[path = "blobs_pack.rs"]
mod blobs_pack;
#[cfg(test)]
#[path = "blobs/hardware_test.rs"]
mod hardware_test;
pub(crate) use blobs_pack::{
    close_shard_sink, current_scope_dir, made_marker, none_marker, open_scope, open_shard_sink,
    recorded, scope_dir, sink_mark,
};
#[cfg(test)]
#[path = "blobs/tests.rs"]
mod tests;

/// The cache's folder for pipelines: driver blob directories under it, the
/// lists of the title's creations (`super::created`) beside them.
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Keeps compiled pipelines and the lists of the title's creations in
/// `dir` from now on.
pub fn use_pipeline_cache(folder: PathBuf) {
    let _ = DIR.set(folder);
}

/// The folder they are kept in, if any.
pub(crate) fn dir() -> Option<&'static PathBuf> {
    DIR.get()
}

/// The persistent properties of the device used to create native blobs.
#[derive(Clone, Copy)]
pub(crate) struct WindowsIdentity {
    pub(crate) adapter: [u8; 32],
    pub(crate) driver: u64,
    pub(crate) pix: bool,
}

static WINDOWS_IDENTITY: OnceLock<Option<WindowsIdentity>> = OnceLock::new();

/// Called once the native device and its capture mode have been selected.
pub(crate) fn set_windows_identity(identity: Option<WindowsIdentity>) {
    let _ = WINDOWS_IDENTITY.set(identity);
}

enum Scope<'a> {
    NativeWindows(Option<WindowsIdentity>),
    Wine { pix: bool, vkd3d: Option<&'a str> },
}

type Pending = Mutex<HashMap<String, Arc<[u8]>>>;

#[derive(Default)]
struct Retained {
    blobs: HashMap<String, Arc<[u8]>>,
    order: VecDeque<String>,
    bytes: usize,
}

impl Retained {
    fn insert(&mut self, name: &str, raw_bytes: &[u8], limit: usize) -> bool {
        // Supersede the old entry even when its replacement cannot be retained.
        if let Some(previous) = self.blobs.remove(name) {
            self.bytes -= previous.len();
            self.order.retain(|lookup_key| lookup_key != name);
        }
        if limit == 0 || raw_bytes.len() > limit {
            return false;
        }
        while self.bytes > limit - raw_bytes.len() {
            let oldest = self.order.pop_front().expect("retained byte accounting");
            self.bytes -= self
                .blobs
                .remove(&oldest)
                .expect("retained insertion order")
                .len();
        }
        self.bytes += raw_bytes.len();
        self.order.push_back(name.to_owned());
        self.blobs.insert(name.to_owned(), Arc::from(raw_bytes));
        true
    }
}

fn retention_cap() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        env::var("VELO_PIPELINE_BLOBS_MEMORY_MB")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(1024)
            .saturating_mul(1 << 20)
    })
}

struct Store {
    entries: Option<PathBuf>,
    /// Optional 2-file append-only packfile (`blobs.data` + `blobs.index`) when `VELO_PACKFILE_CACHE` is on.
    pack: Option<Arc<blobs_pack::BlobsPack>>,
    /// Entries awaiting the disk writer.
    pending: Arc<Pending>,
    /// Process-only cache when the native device identity is unavailable.
    retained: Mutex<Retained>,
    memory_cap: usize,
    /// Sharded in-memory index of files present in `entries`, scanned once in
    /// parallel on first lookup so warmup avoids per-entry `stat` syscalls.
    index: Arc<OnceLock<DiskIndex>>,
}

impl Store {
    fn persists(&self) -> bool {
        self.pack
            .as_ref()
            .is_none_or(|pack| pack_persists(pack.read_only(), pack.failed()))
    }

    fn open(root: &Path, scope: Scope<'_>) -> Self {
        Self::new_with_packfile(root, scope, blobs_pack::enabled())
    }

    #[cfg(test)]
    fn new(root: &Path, scope: Scope<'_>) -> Self {
        Self::new_with_packfile(root, scope, false)
    }

    fn new_with_packfile(root: &Path, scope: Scope<'_>, use_packfile: bool) -> Self {
        let entries = match scope {
            Scope::NativeWindows(Some(identity)) => {
                let adapter = blake3::Hash::from_bytes(identity.adapter);
                let chosen_mode = if identity.pix { "pix" } else { "plain" };
                Some(root.join(format!(
                    "blobs-windows-v1-{adapter}-{:016x}-{chosen_mode}",
                    identity.driver
                )))
            }
            Scope::NativeWindows(None) => None,
            Scope::Wine { pix: true, .. } => Some(root.join("blobs-pix")),
            Scope::Wine {
                pix: false,
                vkd3d: Some(host),
            } => Some(root.join(format!("blobs-{host}"))),
            Scope::Wine {
                pix: false,
                vkd3d: None,
            } => Some(root.join("blobs")),
        };
        let pack = if use_packfile {
            entries
                .as_deref()
                .and_then(|folder| blobs_pack::BlobsPack::open(folder, queue_bytes_cap()))
        } else {
            None
        };
        Self {
            entries,
            pack,
            pending: Arc::default(),
            retained: Mutex::default(),
            memory_cap: retention_cap(),
            index: Arc::default(),
        }
    }

    fn disk_index(&self, folder: &Path) -> &DiskIndex {
        self.index.get_or_init(|| DiskIndex::scan(folder))
    }

    fn invalidate_indexed(&self, name: &str) {
        if let Some(pack) = &self.pack {
            pack.invalidate(name);
        }
        if let (Some(index), Some(lookup_key)) = (self.index.get(), parse_hex(name)) {
            index.remove(&lookup_key);
        }
    }

    fn on_disk(&self, name: &str) -> bool {
        if self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(name)
        {
            return true;
        }
        if blobs_pack::sink_contains(name) {
            return true;
        }
        if self.pack.as_ref().is_some_and(|pack| pack.contains(name)) {
            return true;
        }
        let Some(folder) = &self.entries else {
            return self
                .retained
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .blobs
                .contains_key(name);
        };
        if let Some(lookup_key) = parse_hex(name) {
            return self.disk_index(folder).contains(&lookup_key);
        }
        fs::metadata(path_of(folder, name))
            .is_ok_and(|value| value.is_file() && value.len() > HEADER as u64)
    }
}

fn store() -> Option<&'static Store> {
    static STORE: OnceLock<Store> = OnceLock::new();
    let dir = DIR.get()?;
    if !blobs_on() {
        return None;
    }
    let native = if host::on_wine() {
        None
    } else {
        Some(WINDOWS_IDENTITY.get()?)
    };
    Some(STORE.get_or_init(|| {
        let scope = match native {
            Some(identity) => Scope::NativeWindows(*identity),
            None => {
                let pix = pix::capturing();
                let vkd3d = if pix { None } else { vkd3d_host() };
                Scope::Wine { pix, vkd3d }
            }
        };
        let store = Store::open(dir, scope);
        if let Some(entries) = &store.entries {
            tracing::debug!(folder = %entries.display(), "pipeline blobs: scoped entries");
        } else {
            tracing::warn!("pipeline blobs: the native adapter or driver identity is unavailable, blobs are kept in this process");
        }
        store
    }))
}

/// Whether compiled pipelines are kept on disk and loaded from there
/// (`VELO_PIPELINE_BLOBS=0` turns that off). Off, every pipeline is made
/// without a blob and none is kept, while the lists of the title's
/// creations are still read and written. Under Wine with Mesa RADV on
/// RDNA2, pipelines made from their blobs drew corrupted geometry and hung
/// the GPU where the same pipelines made anew did not (#732).
fn blobs_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = blobs_switch(env::var("VELO_PIPELINE_BLOBS").ok().as_deref());
        if !enabled {
            tracing::info!(
                "pipeline blobs: off (VELO_PIPELINE_BLOBS=0), every pipeline is made anew"
            );
        }
        enabled
    })
}

/// `VELO_PIPELINE_BLOBS`: `0` or `off` turns the blobs off; unset or any
/// other value keeps them.
fn blobs_switch(value: Option<&str>) -> bool {
    !value
        .map(str::trim)
        .is_some_and(|this_value| this_value == "0" || this_value.eq_ignore_ascii_case("off"))
}

/// Under vkd3d-proton, what it takes a cached blob by, as 16 hex digits:
/// a hash of the blob header's version, vendor and device, its build, its
/// shader interface key and the driver's cache UUID
/// (`struct vkd3d_pipeline_blob`, `d3d12_cached_pipeline_state_validate`:
/// a blob that differs in one of them is refused), read from the blob of
/// a pipeline of our own (`crate::indirect::own_pipeline`). `None` on
/// Windows, where a blob's layout is the driver's own, and if that
/// pipeline or its blob is not to be had.
///
/// The entries of each such host are in a folder of their own, so a run
/// of one neither is refused the other's nor writes its own over them:
/// the interface key differs by `VKD3D_CONFIG` (`fault`,
/// `descriptor_qa_checks`) and by the extensions left to vkd3d-proton
/// (`VKD3D_DISABLE_EXTENSIONS`), the UUID by driver version. In one folder,
/// 818 compute pipelines of one run were refused the blobs an earlier run
/// of another interface key had written under their names, and compiled
/// for 5 s each at the load.
fn vkd3d_host() -> Option<&'static str> {
    static HOST: OnceLock<Option<String>> = OnceLock::new();
    HOST.get_or_init(|| {
        if !host::on_wine() {
            return None;
        }
        let Some(pipeline_state) = indirect::own_pipeline() else {
            tracing::warn!("pipeline blobs: no pipeline of ours to read the host from, the entries are in `blobs`");
            return None;
        };
        // SAFETY: a live pipeline; the header is copied out before the blob is let go.
        let header = unsafe { pipeline_state.GetCachedBlob() }.ok().and_then(|blob| {
            // SAFETY: the blob's own bytes, alive until it is released.
            let raw_bytes =
                unsafe { slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
            // Version, vendor, device (12 bytes), a checksum of the
            // contents (4), then build, interface key and UUID (32).
            (raw_bytes.len() >= 48).then(|| [&raw_bytes[..12], &raw_bytes[16..48]].concat())
        });
        let Some(header) = header else {
            tracing::warn!("pipeline blobs: no cached blob of our own pipeline to read the host from, the entries are in `blobs`");
            return None;
        };
        // FNV-1a, 64 bits.
        let digest = header.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        let word = |location: usize| u64::from_le_bytes(header[location..location + 8].try_into().unwrap_or_default());
        let host = format!("{digest:016x}");
        tracing::info!(
            folder = %format!("blobs-{host}"),
            build = %format!("{:x}", word(12)),
            interface_key = %format!("{:x}", word(20)),
            cache_uuid = %header[28..44].iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "pipeline blobs: this host's entries (vkd3d-proton's build, its shader interface key and the driver's cache UUID)"
        );
        Some(host)
    })
    .as_deref()
}

static CREATED_SAVE_GATE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

struct CreatedSaveGuard;

impl Drop for CreatedSaveGuard {
    fn drop(&mut self) {
        let mut busy = CREATED_SAVE_GATE
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *busy = false;
        CREATED_SAVE_GATE.1.notify_one();
    }
}

fn acquire_created_save(timeout: Option<Duration>) -> Option<CreatedSaveGuard> {
    let mut busy = CREATED_SAVE_GATE
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    match timeout {
        None => {
            while *busy {
                busy = CREATED_SAVE_GATE
                    .1
                    .wait(busy)
                    .unwrap_or_else(|error| error.into_inner());
            }
            *busy = true;
            Some(CreatedSaveGuard)
        }
        Some(limit) => {
            let deadline = Instant::now() + limit;
            while *busy {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return None;
                };
                let (following, resource) = CREATED_SAVE_GATE
                    .1
                    .wait_timeout(busy, remaining)
                    .unwrap_or_else(|error| error.into_inner());
                busy = following;
                if resource.timed_out() && *busy {
                    return None;
                }
            }
            *busy = true;
            Some(CreatedSaveGuard)
        }
    }
}

fn save_created_inner() {
    match created::save() {
        Some(Ok((new, listed))) if new > 0 => {
            tracing::debug!(new, listed, "pipeline creations: listed for the next start")
        }
        Some(Err(e)) => {
            tracing::warn!(error = %e, "pipeline creations: the list for the next start is not saved")
        }
        _ => {}
    }
}

/// Appends the title's creations the list on disk lacks
/// (`super::created::save`), and says so.
pub(crate) fn save_created() {
    let _guard = acquire_created_save(None);
    save_created_inner();
}

/// Bounded variant used during exit so a stalled background `Job::Created`
/// writer holding `CREATED_SAVE_GATE` never blocks shutdown or `xgamesave`.
/// Returns `true` when the lock was acquired and save completed, `false` on timeout.
pub(crate) fn save_created_timeout(timeout: Duration) -> bool {
    let Some(_guard) = acquire_created_save(Some(timeout)) else {
        tracing::warn!(
            timeout_ms = timeout.as_millis() as u64,
            "pipeline creations: exit save timed out waiting for in-flight catalog writer"
        );
        return false;
    };
    save_created_inner();
    true
}

/// The option of vkd3d-proton's `VKD3D_CONFIG` that has it keep compiled
/// pipelines in the application's library.
const APP_CACHE: &str = "pipeline_library_app_cache";

/// Called before the host device is made: under Wine (vkd3d-proton), with
/// pipelines kept on disk, asks vkd3d-proton to keep no cache of its own,
/// so that a pipeline's cached blob holds what it is made from.
///
/// vkd3d-proton keeps a shader cache of its own (`vkd3d-proton.cache` in
/// the working folder) and then gives the application a library of names
/// only: it enforces `global_pipeline_cache` (`device_workarounds.c`,
/// "shader_cache is used, global_pipeline_cache is enforced"), with which
/// `CreatePipelineLibrary` stores neither the SPIR-V nor the driver's
/// compiled pipeline (`d3d12_device_CreatePipelineLibrary`). Its own cache
/// on an NVIDIA card holds shader module identifiers only (2,407 entries of
/// 200 bytes in one), which answer only while the driver's cache
/// still has the pipeline; else the DXIL is converted and compiled again.
/// Measured offline under Proton on the RTX 5090 with the driver's cache
/// off, 11 compute pipelines, made by one process and loaded by the next:
/// as before, a library of 1,816 bytes and every load as slow as a compile
/// (1.7-2.6 s for the 300 KB programs); with this option, 4.2 MB and each
/// load 1-23 ms. A pipeline made without a library then has a
/// `VkPipelineCache` of its own, and its cached blob holds that cache's
/// data and the pipeline's SPIR-V (`vkd3d_serialize_pipeline_state`).
/// vkd3d-proton reads `VKD3D_CONFIG` once, when the first
/// device is made, from this process's environment.
/// The option of vkd3d-proton's `VKD3D_CONFIG` that disables its default
/// per-handle `DescriptorHeapSize` UBO clamp (`device_workarounds` /
/// `vkd3d_bindless_state_init`): `velo-shader` already clamps every heap index
/// against [`velo_shader::emit::set_view_heap_limit`] (or `2047` for samplers)
/// at translation time, so the extra vkd3d clamp is redundant on every handle.
const NO_DEFAULT_HEAP_ROBUSTNESS: &str = "no_default_heap_robustness";

/// Explicit opt-in option in `VKD3D_CONFIG` that re-enables vkd3d-proton's
/// descriptor-heap robustness if a caller asked for it explicitly.
const DESCRIPTOR_HEAP_ROBUSTNESS: &str = "descriptor_heap_robustness";

fn parse_no_heap_robustness(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim), Some("0" | "off" | "false" | "no"))
}

fn merged_vkd3d_config(
    current: &str,
    want_app_cache: bool,
    want_no_heap_robustness: bool,
) -> Option<String> {
    let has = |option: &str| current.split([',', ';']).any(|item| item.trim() == option);
    let mut pieces: Vec<&str> = if current.trim().is_empty() {
        Vec::new()
    } else {
        vec![current.trim()]
    };
    let mut added = false;
    if want_app_cache && !has(APP_CACHE) {
        pieces.push(APP_CACHE);
        added = true;
    }
    if want_no_heap_robustness
        && !has(NO_DEFAULT_HEAP_ROBUSTNESS)
        && !has(DESCRIPTOR_HEAP_ROBUSTNESS)
    {
        pieces.push(NO_DEFAULT_HEAP_ROBUSTNESS);
        added = true;
    }
    added.then(|| pieces.join(","))
}

/// Called before the host device is made: under Wine (vkd3d-proton), configures
/// `VKD3D_CONFIG` for application pipeline-library caching (when pipelines are
/// kept on disk) and `no_default_heap_robustness` (unless opted out via
/// `VELO_VKD3D_NO_HEAP_ROBUSTNESS=0` or explicit `descriptor_heap_robustness`).
///
/// vkd3d-proton reads `VKD3D_CONFIG` once, when the first
/// device is made, from this process's environment.
pub(crate) fn prepare_host() {
    if !host::on_wine() {
        return;
    }
    let want_app_cache = DIR.get().is_some();
    let want_no_heap_robustness =
        parse_no_heap_robustness(env::var("VELO_VKD3D_NO_HEAP_ROBUSTNESS").ok().as_deref());
    let current = env::var("VKD3D_CONFIG").unwrap_or_default();
    let Some(config) = merged_vkd3d_config(&current, want_app_cache, want_no_heap_robustness)
    else {
        return;
    };
    // SAFETY: on Windows the standard library sets the variable under its
    // own lock with SetEnvironmentVariableW, which is safe to call while
    // other threads run; nothing holds a pointer into the environment.
    unsafe { env::set_var("VKD3D_CONFIG", &config) };
    tracing::info!(
        config,
        "vkd3d-proton: configured host runtime options in VKD3D_CONFIG"
    );
}

/// Host pipelines made, and created from their blobs, since the start.
pub(crate) static MADE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOADED: AtomicU64 = AtomicU64::new(0);

/// The pipeline creations running now: thread, what (load, make), the
/// pipeline, and since when (`crate::host::now_us`).
static CALLS: Mutex<Vec<(u32, &'static str, String, u64)>> = Mutex::new(Vec::new());

thread_local! {
    /// The pipeline this thread is making (its shaders), for [`CALLS`].
    static LABEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Names the pipeline this thread makes next: its shaders.
pub(crate) fn label(contents: String) {
    LABEL.with(|l| *l.borrow_mut() = contents);
}

/// The pipeline this thread is making ([`label`]).
fn label_now() -> String {
    LABEL.with(|l| l.borrow().clone())
}

/// A creation of this thread, listed in [`CALLS`] until dropped.
struct Call(u32, u64, #[allow(dead_code)] Zone);

fn call(subject: &'static str, name: &str) -> Call {
    let (thread, since) = (host::thread_id(), host::now_us());
    let label = LABEL.with(|l| l.borrow().clone());
    let zone = Zone::at(match subject {
        "load" => velo_tracy::location!("pipeline: load"),
        _ => velo_tracy::location!("pipeline: create"),
    });
    zone.text(format_args!("{label}"));
    CALLS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push((thread, subject, format!("{name} {label}"), since));
    Call(thread, since, zone)
}

impl Drop for Call {
    fn drop(&mut self) {
        CALLS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|call| (call.0, call.3) != (self.0, self.1));
    }
}

/// For the report when the host device is removed: the pipeline creations
/// running at that moment.
pub(crate) fn removal_note() -> String {
    use std::fmt::Write;
    let current_time = host::now_us();
    let mut contents = String::from("pipelines: ");
    let calls = CALLS.lock().unwrap_or_else(|error| error.into_inner());
    if calls.is_empty() {
        contents.push_str("no creation running");
    }
    for (index, (thread, subject, name, since)) in calls.iter().enumerate() {
        let _ = write!(
            contents,
            "{}{subject} of {name} running for {:.1} ms on thread {thread}",
            if index == 0 { "" } else { ", " },
            current_time.saturating_sub(*since) as f64 / 1000.0
        );
    }
    contents
}

/// A pipeline's name on disk: the hash of what its host
/// description holds, salted when the HDR layer is bound.
#[cfg(test)]
pub(crate) fn name_with_hdr(
    category: &str,
    root: &[u8],
    code: &[&[u8]],
    current_state: &str,
    header_layer: bool,
) -> String {
    name_with_hdr_mode(category, root, code, current_state, header_layer, None)
}

pub(crate) fn name_with_hdr_mode(
    category: &str,
    root: &[u8],
    code: &[&[u8]],
    current_state: &str,
    header_layer: bool,
    chosen_mode: Option<u64>,
) -> String {
    let chosen_mode = chosen_mode.map(u64::to_le_bytes);
    let mut hasher = blake3::Hasher::new();
    for piece in [category.as_bytes(), root]
        .into_iter()
        .chain(code.iter().copied())
        .chain([current_state.as_bytes()])
        .chain(header_layer.then_some(b"hdr".as_slice()))
        .chain(chosen_mode.as_ref().map(|marker| marker.as_slice()))
    {
        hasher.update(&(piece.len() as u64).to_le_bytes());
        hasher.update(piece);
    }
    hasher.finalize().to_hex()[..32].to_owned()
}

/// The entry's file for the pipeline named `name` ([`name_with_hdr`], 32 hex
/// digits).
fn path_of(folder: &Path, name: &str) -> PathBuf {
    let split = name.len().min(2);
    folder.join(&name[..split]).join(&name[split..])
}

/// An entry's header: [`TAG`], the blob's length (u64, little-endian) and
/// the first 16 bytes of its blake3 hash; the blob follows.
const TAG: &[u8; 8] = b"VICBLOB1";
const HEADER: usize = 8 + 8 + 16;

fn header(blob: &[u8]) -> [u8; HEADER] {
    let mut header = [0u8; HEADER];
    header[..8].copy_from_slice(TAG);
    header[8..16].copy_from_slice(&(blob.len() as u64).to_le_bytes());
    header[16..].copy_from_slice(&blake3::hash(blob).as_bytes()[..16]);
    header
}

fn validated_payload(raw_bytes: &[u8]) -> Option<&[u8]> {
    if raw_bytes.len() <= HEADER || &raw_bytes[..8] != TAG {
        return None;
    }
    let payload = &raw_bytes[HEADER..];
    let expected = u64::from_le_bytes(raw_bytes[8..16].try_into().ok()?);
    (expected == payload.len() as u64
        && raw_bytes[16..HEADER] == blake3::hash(payload).as_bytes()[..16])
        .then_some(payload)
}

fn hex_pair(pair: &[u8; 2]) -> Option<u8> {
    let digit = |number: u8| {
        char::from(number)
            .to_digit(16)
            .map(|this_digit| this_digit as u8)
    };
    Some((digit(pair[0])? << 4) | digit(pair[1])?)
}

fn parse_hex<const N: usize>(hex: &str) -> Option<[u8; N]> {
    let (pairs, remainder) = hex.as_bytes().as_chunks::<2>();
    if pairs.len() != N || !remainder.is_empty() {
        return None;
    }
    let mut raw_bytes = [0; N];
    for (byte, pair) in raw_bytes.iter_mut().zip(pairs) {
        *byte = hex_pair(pair)?;
    }
    Some(raw_bytes)
}

/// The 256 pipeline key prefixes. The scan records candidate files from
/// directory metadata; a normal load verifies the header and payload hash.
struct DiskIndex([RwLock<HashSet<[u8; 16]>>; 256]);

impl DiskIndex {
    fn scan(folder: &Path) -> Self {
        let index = Self(array::from_fn(|_| RwLock::new(HashSet::new())));
        let Ok(entries) = fs::read_dir(folder) else {
            return index;
        };
        let buckets: Vec<_> = entries
            .flatten()
            .filter_map(|record| {
                if !record.file_type().ok()?.is_dir() {
                    return None;
                }
                let [prefix] = parse_hex(record.file_name().to_str()?)?;
                Some((prefix, record.path()))
            })
            .collect();

        let following = AtomicUsize::new(0);
        let scan_buckets = || {
            while let Some((prefix, file_path)) = buckets.get(following.fetch_add(1, Relaxed)) {
                let Ok(entries) = fs::read_dir(file_path) else {
                    continue;
                };
                let keys: Vec<_> = entries
                    .flatten()
                    .filter_map(|record| {
                        let name = record.file_name();
                        let suffix: [u8; 15] = parse_hex(name.to_str()?)?;
                        if !record
                            .metadata()
                            .is_ok_and(|value| value.is_file() && value.len() > HEADER as u64)
                        {
                            return None;
                        }
                        let mut lookup_key = [0; 16];
                        lookup_key[0] = *prefix;
                        lookup_key[1..].copy_from_slice(&suffix);
                        Some(lookup_key)
                    })
                    .collect();
                index.0[usize::from(*prefix)]
                    .write()
                    .unwrap_or_else(|error| error.into_inner())
                    .extend(keys);
            }
        };
        thread::scope(|scope| {
            for _ in 1..buckets.len().min(8) {
                let _ = Builder::new().spawn_scoped(scope, &scan_buckets);
            }
            scan_buckets();
        });
        index
    }

    fn contains(&self, lookup_key: &[u8; 16]) -> bool {
        self.0[usize::from(lookup_key[0])]
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .contains(lookup_key)
    }

    fn insert(&self, lookup_key: [u8; 16]) {
        self.0[usize::from(lookup_key[0])]
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .insert(lookup_key);
    }

    fn remove(&self, lookup_key: &[u8; 16]) {
        self.0[usize::from(lookup_key[0])]
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .remove(lookup_key);
    }
}

#[derive(Clone, Copy)]
struct CacheOnly {
    remaining: usize,
    idle: fn() -> bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Warmed {
    pub(crate) passed: bool,
    pub(crate) kept: u32,
    pub(crate) refused: u32,
}

thread_local! {
    /// This thread makes a pipeline only for its blob ([`unless_on_disk`]),
    /// and whether [`pipeline`] passed one over because it had one.
    static WARMING: std::cell::Cell<(bool, Warmed)> = const {
        std::cell::Cell::new((false, Warmed { passed: false, kept: 0, refused: 0 }))
    };
    static CACHE_ONLY: std::cell::Cell<Option<CacheOnly>> = const { std::cell::Cell::new(None) };
    /// This thread is making a pipeline a title thread waited for
    /// ([`in_play`]).
    static IN_PLAY_NOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BLOB_LOG: RefCell<Option<Vec<(String, bool)>>> = const { RefCell::new(None) };
}

pub(crate) fn logging_blobs<T>(make: impl FnOnce() -> T) -> (T, Vec<(String, bool)>) {
    BLOB_LOG.with(|log| log.replace(Some(Vec::new())));
    let created = make();
    (created, BLOB_LOG.with(|log| log.take()).unwrap_or_default())
}

fn log_blob(name: &str, retained: bool) {
    BLOB_LOG.with_borrow_mut(|log| {
        if let Some(log) = log {
            log.push((name.to_owned(), retained));
        }
    });
}

/// `make`'s result and whether it was passed over: with `warming`, a
/// graphics or mesh pipeline [`pipeline`] is asked for on this thread
/// meanwhile is not created if its entry is on disk or queued for the
/// writer ([`Store::on_disk`]); `make` then sees the creation fail, and says
/// nothing of it ([`passed_over`]). For a pipeline made at the menu for
/// its blob alone (`super::make`): at a start after the first, every one.
pub(crate) fn unless_on_disk<T>(warming: bool, make: impl FnOnce() -> T) -> (T, Warmed) {
    WARMING.set((warming, Warmed::default()));
    let created = make();
    let (_, warmed) = WARMING.replace((false, Warmed::default()));
    (created, warmed)
}

/// Try a disk entry without falling back to uncached driver compilation.
pub(super) fn cached_only<T>(limit: &mut usize, idle: fn() -> bool, make: impl FnOnce() -> T) -> T {
    CACHE_ONLY.set(Some(CacheOnly {
        remaining: *limit,
        idle,
    }));
    let (created, _) = unless_on_disk(false, make);
    *limit = CACHE_ONLY.replace(None).unwrap().remaining;
    created
}

pub(super) fn is_cached_only() -> bool {
    CACHE_ONLY.get().is_some()
}

fn defer_cached<T>() -> windows::core::Result<T> {
    WARMING.set((
        false,
        Warmed {
            passed: true,
            ..Warmed::default()
        },
    ));
    Err(Win32::Foundation::E_ABORT.into())
}

/// Whether [`pipeline`] passed over the creation it was last asked for on
/// this thread ([`unless_on_disk`]): not a failure, and not to be tried
/// another way.
pub(crate) fn passed_over() -> bool {
    WARMING.get().1.passed
}

fn note_kept(retained: bool) {
    let (warming, mut warmed) = WARMING.get();
    if retained {
        warmed.kept += 1;
    } else {
        warmed.refused += 1;
    }
    WARMING.set((warming, warmed));
}

pub(crate) fn can_keep_blobs() -> bool {
    store().is_some_and(Store::persists)
}

fn pack_persists(read_only: bool, failed: bool) -> bool {
    !read_only && !failed
}

/// Keep disk reads in their original allocation through pipeline creation.
/// The writer's pending blobs are already shared with the read path.
enum CachedBlob {
    Disk(Vec<u8>),
    Pack(Vec<u8>),
    Pending(Arc<[u8]>),
}

impl CachedBlob {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Disk(record) => &record[HEADER..],
            Self::Pack(blob) => blob,
            Self::Pending(blob) => blob,
        }
    }
}

/// Runs `f` counting the pipelines it creates as in play: made by a title
/// thread that waited for them ([`super::make::wait_for`]).
pub(crate) fn in_play<R>(callback: impl FnOnce() -> R) -> R {
    /// Puts the thread's earlier state back, also if `f` unwinds.
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            IN_PLAY_NOW.with(|current_time| current_time.set(self.0));
        }
    }
    let _restore = Restore(IN_PLAY_NOW.with(|current_time| current_time.replace(true)));
    callback()
}

/// Counts a creation towards the in-play split when this thread is in
/// [`in_play`]: with its blob or compiled without one, and the time in the
/// driver's creation call.
fn note_in_play(from_blob: bool, driver: Duration) {
    if !IN_PLAY_NOW.with(Cell::get) {
        return;
    }
    let counts = if from_blob {
        &COUNTS.in_play_from_blob
    } else {
        &COUNTS.in_play_compiled
    };
    counts.add(driver);
}

/// What [`read`] found for a pipeline.
enum Found {
    /// The host's blob.
    Blob(CachedBlob),
    /// No entry.
    Absent,
    /// Transient packfile read I/O failure; keep the indexed entry intact.
    ReadError,
    /// An entry that is short, of another tag or whose hash does not match.
    Damaged,
}

/// The entry named `name`: still in the writer's queue, or on disk.
fn read(store: &Store, name: &str) -> Found {
    if let Some(outcome) = blobs_pack::sink_read(name) {
        let began = Instant::now();
        match outcome {
            ReadOutcome::Hit(raw_bytes) => {
                COUNTS.read.add(began.elapsed());
                return Found::Blob(CachedBlob::Pack(raw_bytes));
            }
            ReadOutcome::Corrupt => {
                COUNTS.read.add(began.elapsed());
                return Found::Damaged;
            }
            ReadOutcome::IoError => {
                COUNTS.read.add(began.elapsed());
                return Found::ReadError;
            }
            ReadOutcome::Miss => {}
        }
    }
    if store.entries.is_none() {
        let retained = store
            .retained
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        return retained.blobs.get(name).map_or(Found::Absent, |blob| {
            Found::Blob(CachedBlob::Pending(blob.clone()))
        });
    }
    if let Some(blob) = store
        .pending
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(name)
    {
        return Found::Blob(CachedBlob::Pending(blob.clone()));
    }
    let Some(folder) = &store.entries else {
        return Found::Absent;
    };
    let _zone = velo_tracy::zone!("pipeline blob: read");
    let began = Instant::now();
    if let Some(pack) = &store.pack {
        match pack.read(name) {
            ReadOutcome::Hit(raw_bytes) => {
                COUNTS.read.add(began.elapsed());
                return Found::Blob(CachedBlob::Pack(raw_bytes));
            }
            ReadOutcome::Corrupt => {
                COUNTS.read.add(began.elapsed());
                return Found::Damaged;
            }
            ReadOutcome::IoError => {
                COUNTS.read.add(began.elapsed());
                return Found::ReadError;
            }
            ReadOutcome::Miss => {}
        }
    }
    let located = validate_disk_read(fs::read(path_of(folder, name)));
    COUNTS.read.add(began.elapsed());
    located
}

fn validate_disk_read(raw_bytes: io::Result<Vec<u8>>) -> Found {
    match raw_bytes {
        Err(error) if error.kind() == ErrorKind::NotFound => Found::Absent,
        Err(_) => Found::ReadError,
        Ok(raw_bytes) if validated_payload(&raw_bytes).is_some() => {
            Found::Blob(CachedBlob::Disk(raw_bytes))
        }
        Ok(_) => Found::Damaged,
    }
}

/// Only look at persisted entries, leaving repairs and cold creation to demand.
fn read_for_hydration(store: &Store, name: &str, maximum_payload: usize) -> Option<CachedBlob> {
    use std::io::Read;

    let folder = store.entries.as_ref()?;
    if let Some(pack) = &store.pack {
        match pack.read_persisted(name, maximum_payload)? {
            ReadOutcome::Hit(raw_bytes) => return Some(CachedBlob::Pack(raw_bytes)),
            ReadOutcome::Corrupt | ReadOutcome::IoError => {
                return None;
            }
            ReadOutcome::Miss => {}
        }
    }
    let maximum_length = maximum_payload + HEADER;
    let file = File::open(path_of(folder, name)).ok()?;
    let mut raw_bytes = Vec::new();
    file.take((maximum_length + 1) as u64)
        .read_to_end(&mut raw_bytes)
        .ok()?;
    if raw_bytes.len() > maximum_length || validated_payload(&raw_bytes).is_none() {
        return None;
    }
    Some(CachedBlob::Disk(raw_bytes))
}

/// A time measured many times: how many, the total and the longest, in
/// microseconds.
struct Timed([AtomicU64; 3]);

impl Timed {
    const fn new() -> Timed {
        Timed([const { AtomicU64::new(0) }; 3])
    }

    fn add(&self, took: Duration) {
        let micros = took.as_micros() as u64;
        self.0[0].fetch_add(1, Relaxed);
        self.0[1].fetch_add(micros, Relaxed);
        self.0[2].fetch_max(micros, Relaxed);
    }

    fn n(&self) -> u64 {
        self.0[0].load(Relaxed)
    }

    /// "<n> in <total> ms, longest <longest> ms".
    fn text(&self) -> String {
        let millis = |number: usize| self.0[number].load(Relaxed) as f64 / 1e3;
        format!(
            "{} in {:.1} ms, longest {:.1} ms",
            self.n(),
            millis(1),
            millis(2)
        )
    }
}

/// The kinds of pipeline [`pipeline`] is given.
const KINDS: [&str; 3] = ["compute", "graphics", "mesh"];

const SLOW_FROM_BLOB: Duration = Duration::from_millis(100);

fn slow_from_blob(driver: Duration) -> bool {
    driver > SLOW_FROM_BLOB
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DriverProbe {
    page_faults: u64,
    user_cpu_100ns: u64,
}

impl DriverProbe {
    fn now() -> Self {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, GetCurrentThread, GetThreadTimes,
        };
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        unsafe {
            GetThreadTimes(
                GetCurrentThread(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        };
        Self {
            page_faults: u64::from(counters.PageFaultCount),
            user_cpu_100ns: (u64::from(user.dwHighDateTime) << 32) | u64::from(user.dwLowDateTime),
        }
    }

    fn since(self, earlier: Self) -> (u64, f64) {
        let faults = self.page_faults.saturating_sub(earlier.page_faults);
        let user_millis = self.user_cpu_100ns.saturating_sub(earlier.user_cpu_100ns) as f64 / 1e4;
        (faults, user_millis)
    }
}

struct Counts {
    /// Pipelines whose entry was not on disk, was damaged, or was refused
    /// by the host (and created without it).
    absent: AtomicU64,
    damaged: AtomicU64,
    /// Entries written, and their bytes (header included); writes that
    /// failed; `GetCachedBlob` calls that failed.
    written: AtomicU64,
    written_bytes: AtomicU64,
    write_failed: AtomicU64,
    blob_failed: AtomicU64,
    /// Entries in the writer's queue now, and the most at once.
    queue: AtomicU64,
    queue_peak: AtomicU64,
    queue_dropped: AtomicU64,
    write: Timed,
    get_blob: Timed,
    read: Timed,
    /// Creation by kind ([`KINDS`]): with a blob (accepted), and without.
    with_blob: [Timed; 3],
    without: [Timed; 3],
    /// Creation by a title thread that waited for it ([`in_play`]): with its
    /// blob, and compiled without one.
    in_play_from_blob: Timed,
    in_play_compiled: Timed,
    /// The bytes of the blobs pipelines were created with, by kind: what a
    /// pipeline kept alive holds on the host's side is about its blob.
    blob_bytes: [AtomicU64; 3],
}

static COUNTS: Counts = Counts {
    absent: AtomicU64::new(0),
    damaged: AtomicU64::new(0),
    written: AtomicU64::new(0),
    written_bytes: AtomicU64::new(0),
    write_failed: AtomicU64::new(0),
    blob_failed: AtomicU64::new(0),
    queue: AtomicU64::new(0),
    queue_peak: AtomicU64::new(0),
    queue_dropped: AtomicU64::new(0),
    write: Timed::new(),
    get_blob: Timed::new(),
    read: Timed::new(),
    with_blob: [const { Timed::new() }; 3],
    without: [const { Timed::new() }; 3],
    in_play_from_blob: Timed::new(),
    in_play_compiled: Timed::new(),
    blob_bytes: [const { AtomicU64::new(0) }; 3],
};

/// In-play creations of one kind (with a blob or compiled without one), with
/// the time in the driver's creation call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InPlay {
    pub(crate) n: u64,
    pub(crate) total_ms: f64,
    pub(crate) longest_ms: f64,
}

/// In-play creations from their blob and compiled without one ([`in_play`]).
pub(crate) fn in_play_counts() -> (InPlay, InPlay) {
    let single = |timed: &Timed| InPlay {
        n: timed.n(),
        total_ms: timed.0[1].load(Relaxed) as f64 / 1e3,
        longest_ms: timed.0[2].load(Relaxed) as f64 / 1e3,
    };
    (
        single(&COUNTS.in_play_from_blob),
        single(&COUNTS.in_play_compiled),
    )
}

/// Blobs the host refused at creation, by result code.
static REFUSED: Mutex<BTreeMap<i32, u64>> = Mutex::new(BTreeMap::new());

/// Pipelines not created because their entry was there ([`unless_on_disk`]).
pub(crate) static PASSED_OVER: AtomicU64 = AtomicU64::new(0);

#[repr(C)]
#[derive(Default)]
struct SehFault {
    code: u32,
    access_kind: u32,
    address: u64,
    access_address: u64,
}

unsafe extern "C" {
    fn velo_seh_call(
        f: unsafe extern "C-unwind" fn(*mut ffi::c_void),
        ctx: *mut ffi::c_void,
        fault: *mut SehFault,
    ) -> i32;
}

/// Driver compiler faults caught by [`invoke_create`].
pub(crate) static FAULTS: AtomicU64 = AtomicU64::new(0);

/// Whether `Create*PipelineState` calls are guarded (`VELO_COMPILER_GUARD`:
/// `1`/`on`, `0`/`off`; on by default on AMD and Intel GPUs where driver
/// compiler AVs can otherwise kill the process).
fn compiler_guard_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = match env::var("VELO_COMPILER_GUARD").ok().as_deref().map(str::trim) {
            Some(v) if ["1", "on", "true", "yes"].iter().any(|item| v.eq_ignore_ascii_case(item)) => true,
            Some(v) if ["0", "off", "false", "no"].iter().any(|item| v.eq_ignore_ascii_case(item)) => false,
            _ => host::host().is_some_and(|value| value.is_amd() || value.is_intel()),
        };
        tracing::info!(
            on,
            "pipelines: driver compiler faults caught around host pipeline creation (VELO_COMPILER_GUARD)"
        );
        on
    })
}

/// `module+offset` of a code address, or the address alone.
fn locate_fault_address(address: usize) -> String {
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut module: HMODULE = ptr::null_mut();
    // SAFETY: looks up the module holding `address`, its refcount unchanged.
    let located = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        )
    };
    if located == 0 {
        return format!("{address:#x}");
    }
    let mut file_path = [0u16; 260];
    // SAFETY: a loaded module and the buffer's length.
    let length =
        unsafe { GetModuleFileNameW(module, file_path.as_mut_ptr(), file_path.len() as u32) };
    let file_path = String::from_utf16_lossy(&file_path[..length as usize]);
    let name = file_path.rsplit('\\').next().unwrap_or(&file_path);
    format!("{name}+{:#x}", address.saturating_sub(module as usize))
}

fn invoke_create<F>(
    name: &str,
    kind: &str,
    mode: &str,
    create: F,
) -> windows::core::Result<ID3D12PipelineState>
where
    F: FnOnce() -> windows::core::Result<ID3D12PipelineState>,
{
    if !compiler_guard_enabled() {
        return create();
    }
    struct Ctx<F> {
        func: Option<F>,
        result: Option<windows::core::Result<ID3D12PipelineState>>,
    }
    unsafe extern "C-unwind" fn trampoline<F>(raw_value: *mut ffi::c_void)
    where
        F: FnOnce() -> windows::core::Result<ID3D12PipelineState>,
    {
        // SAFETY: `raw` points to `Ctx<F>` on `invoke_create`'s stack.
        let context = unsafe { &mut *raw_value.cast::<Ctx<F>>() };
        if let Some(function) = context.func.take() {
            context.result = Some(function());
        }
    }
    let mut context = Ctx {
        func: Some(create),
        result: None,
    };
    let mut fault = SehFault::default();
    // SAFETY: `trampoline::<F>` runs synchronously inside `velo_seh_call`'s `__try`.
    let succeeded =
        unsafe { velo_seh_call(trampoline::<F>, (&raw mut context).cast(), &raw mut fault) };
    if succeeded != 0 {
        return context
            .result
            .unwrap_or_else(|| Err(windows::core::Error::from(Win32::Foundation::E_FAIL)));
    }
    // The closure never returned; forget its partially-unwound state.
    mem::forget(context);
    let at = locate_fault_address(fault.address as usize);
    let access = if fault.code == 0xC000_0005 {
        let operation = match fault.access_kind {
            0 => "read",
            1 => "write",
            _ => "execute",
        };
        format!(" ({operation} {:#x})", fault.access_address)
    } else {
        String::new()
    };
    FAULTS.fetch_add(1, Relaxed);
    tracing::error!(
        thread = crate::host::thread_id(),
        mode,
        kind,
        blob = name,
        shaders = %label_now(),
        exception = %format_args!("{:#010x}", fault.code),
        at = %format!("{at}{access}"),
        "host pipeline: driver shader compiler faulted, caught (VELO_COMPILER_GUARD); leaving pipeline out"
    );
    Err(windows::core::Error::from(Win32::Foundation::E_FAIL))
}

/// The pipeline named `name`, of `kind`: by `create` with its cached blob
/// if there is one, else (or if the host refuses it) by `create(None)`,
/// its blob then queued for the writer. Returned at once in every case.
pub(crate) fn pipeline(
    name: &str,
    category: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    #[cfg(test)]
    TEST_KEYS.with(|slot| {
        if let Some(keys) = slot.borrow_mut().as_mut() {
            keys.push(name.to_owned());
        }
    });
    pipeline_with_blob(
        store(),
        name,
        category,
        |blob| {
            let chosen_mode = if blob.is_some() { "load" } else { "make" };
            invoke_create(name, category, chosen_mode, || create(blob))
        },
        driver_blob,
    )
}

#[cfg(test)]
thread_local! {
    static TEST_KEYS: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn test_pipeline_keys(create: impl FnOnce()) -> Vec<String> {
    TEST_KEYS.with(|slot| slot.replace(Some(Vec::new())));
    create();
    TEST_KEYS.with(|slot| slot.take().unwrap())
}

#[cfg(test)]
fn pipeline_in<T>(
    store: Option<&Store>,
    name: &str,
    category: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<T>,
    cached_blob: impl FnOnce(&T) -> windows::core::Result<Arc<[u8]>>,
) -> windows::core::Result<T> {
    pipeline_with_blob(store, name, category, create, cached_blob)
}

fn pipeline_with_blob<T, B: AsRef<[u8]>>(
    store: Option<&Store>,
    name: &str,
    kind: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<T>,
    cached_blob: impl FnOnce(&T) -> windows::core::Result<B>,
) -> windows::core::Result<T> {
    if WARMING.get().0 && kind != "compute" && store.is_some_and(|store| store.on_disk(name)) {
        WARMING.set((
            true,
            Warmed {
                passed: true,
                ..WARMING.get().1
            },
        ));
        PASSED_OVER.fetch_add(1, Relaxed);
        return Err(windows::core::Error::from(Win32::Foundation::E_ABORT));
    }
    let kind = KINDS
        .iter()
        .position(|&this_kind| this_kind == kind)
        .unwrap_or(KINDS.len() - 1);
    let began = Instant::now();
    // Idle work accepts actual disk entries only. Bound the read before
    // allocating, and leave index maintenance and cold fallbacks to demand.
    if let Some(mut pass) = CACHE_ONLY.get() {
        // Cap a single allocation as well as total bytes offered to the driver.
        let left = pass.remaining.min(16 << 20);
        if left == 0 || !(pass.idle)() {
            return defer_cached();
        }
        let Some(blob) = store.and_then(|store| read_for_hydration(store, name, left)) else {
            return defer_cached();
        };
        let payload = blob.bytes();
        if !(pass.idle)() {
            return defer_cached();
        }
        pass.remaining -= payload.len();
        CACHE_ONLY.set(Some(pass));
        let started = Instant::now();
        let made = {
            let _call = call("hydrate", name);
            create(Some(payload))
        };
        if made.is_ok() {
            COUNTS.with_blob[kind].add(started.elapsed());
            COUNTS.blob_bytes[kind].fetch_add(payload.len() as u64, Relaxed);
            LOADED.fetch_add(1, Relaxed);
            return made;
        }
        return defer_cached();
    }
    let (located, replace) = match store.map_or(Found::Absent, |store| read(store, name)) {
        Found::Blob(blob) => {
            let probe = DriverProbe::now();
            let created = Instant::now();
            let made = {
                let _call = call("load", name);
                create(Some(blob.bytes()))
            };
            match made {
                Ok(pipeline_state) => {
                    let driver = created.elapsed();
                    if slow_from_blob(driver) {
                        let (page_faults_delta, user_cpu_ms) = DriverProbe::now().since(probe);
                        tracing::warn!(
                            driver_ms = driver.as_secs_f64() * 1e3,
                            page_faults_delta,
                            user_cpu_ms,
                            blob_bytes = blob.bytes().len(),
                            kind = KINDS[kind],
                            key = name,
                            shaders = %label_now(),
                            "pipeline blobs: one creation from its blob took over 100 ms in the driver"
                        );
                    }
                    COUNTS.with_blob[kind].add(driver);
                    note_in_play(true, driver);
                    COUNTS.blob_bytes[kind].fetch_add(blob.bytes().len() as u64, Relaxed);
                    LOADED.fetch_add(1, Relaxed);
                    log_blob(name, true);
                    note_kept(true);
                    host::trail(|| {
                        format!(
                            "pipeline blobs: created {} from its blob in {:.1} ms",
                            label_now(),
                            began.elapsed().as_secs_f64() * 1e3
                        )
                    });
                    return Ok(pipeline_state);
                }
                Err(e) => {
                    if let Some(store) = store {
                        store.invalidate_indexed(name);
                    }
                    let first = {
                        let mut rejected = REFUSED
                            .lock()
                            .unwrap_or_else(|this_error| this_error.into_inner());
                        let first = rejected.is_empty();
                        *rejected.entry(e.code().0).or_default() += 1;
                        first
                    };
                    if first {
                        tracing::debug!(
                            error = %e,
                            "pipeline blobs: the host refused a cached blob (another driver, adapter or vkd3d-proton \
                             build, or a damaged blob), the pipeline is made without it and its entry replaced; the \
                             counts line has them by code"
                        );
                    }
                    (format!("its blob refused: {e}"), true)
                }
            }
        }
        Found::Absent => {
            if let Some(store) = store {
                store.invalidate_indexed(name);
            }
            COUNTS.absent.fetch_add(1, Relaxed);
            ("no blob".to_owned(), false)
        }
        Found::ReadError => {
            // Keep the packfile entry untouched on transient disk I/O errors
            // instead of tombstoning it via `invalidate_indexed`.
            COUNTS.absent.fetch_add(1, Relaxed);
            ("packfile read error (kept entry)".to_owned(), false)
        }
        Found::Damaged => {
            if let Some(store) = store {
                store.invalidate_indexed(name);
            }
            COUNTS.damaged.fetch_add(1, Relaxed);
            ("its blob damaged".to_owned(), true)
        }
    };
    let created = Instant::now();
    let pipeline_state = {
        let _call = call("make", name);
        create(None)?
    };
    let driver = created.elapsed();
    COUNTS.without[kind].add(driver);
    note_in_play(false, driver);
    MADE.fetch_add(1, Relaxed);
    host::trail(|| {
        format!(
            "pipeline blobs: made {} in {:.1} ms ({located})",
            label_now(),
            began.elapsed().as_secs_f64() * 1e3
        )
    });
    let Some(store) = store else {
        log_blob(name, false);
        note_kept(false);
        return Ok(pipeline_state);
    };
    let requested = Instant::now();
    let getting = velo_tracy::zone!("pipeline blob: get from the host");
    let blob = cached_blob(&pipeline_state);
    drop(getting);
    COUNTS.get_blob.add(requested.elapsed());
    match blob {
        Ok(blob) if !blob.as_ref().is_empty() => {
            let retained = keep(store, name, blob.as_ref(), replace);
            log_blob(name, retained);
            note_kept(retained);
        }
        Ok(_) => {
            log_blob(name, false);
            note_kept(false);
            COUNTS.blob_failed.fetch_add(1, Relaxed);
        }
        Err(e) => {
            log_blob(name, false);
            note_kept(false);
            if COUNTS.blob_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, "pipeline blobs: the host gave none for a pipeline, it is compiled again by the next run");
            }
        }
    }
    Ok(pipeline_state)
}

struct DriverBlob(ID3DBlob);

impl AsRef<[u8]> for DriverBlob {
    fn as_ref(&self) -> &[u8] {
        // SAFETY: this blob owns the bytes for the lifetime of the borrow.
        let size = unsafe { self.0.GetBufferSize() };
        if size == 0 {
            return &[];
        }
        unsafe { slice::from_raw_parts(self.0.GetBufferPointer().cast::<u8>(), size) }
    }
}

fn driver_blob(pipeline_state: &ID3D12PipelineState) -> windows::core::Result<DriverBlob> {
    // SAFETY: the pipeline remains live through GetCachedBlob.
    unsafe { pipeline_state.GetCachedBlob().map(DriverBlob) }
}

#[cfg(test)]
fn cached_blob(pipeline_state: &ID3D12PipelineState) -> windows::core::Result<Arc<[u8]>> {
    driver_blob(pipeline_state).map(|blob| Arc::from(blob.as_ref()))
}

/// What the writer is given.
enum Job {
    /// An entry: written unless one is there already, or over it
    /// (`replace`: the one there was refused or damaged).
    Entry {
        dir: PathBuf,
        pending: Arc<Pending>,
        index: Arc<OnceLock<DiskIndex>>,
        name: String,
        blob: Arc<[u8]>,
        replace: bool,
    },
    /// The list of the title's creations, and the counts' line after it.
    Created,
}

static FLUSH: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());
static CREATED_DIRS: OnceLock<RwLock<HashSet<PathBuf>>> = OnceLock::new();
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn writer_count(logical: usize) -> usize {
    (logical / 4).clamp(2, 4)
}

fn shard(name: &str, total: usize) -> usize {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut digest = DefaultHasher::new();
    name.hash(&mut digest);
    digest.finish() as usize % total
}

fn created_dirs() -> &'static RwLock<HashSet<PathBuf>> {
    CREATED_DIRS.get_or_init(|| RwLock::new(HashSet::new()))
}

fn ensure_parent_dir(parent: &Path) -> io::Result<()> {
    let cache = created_dirs();
    if !cache
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .contains(parent)
    {
        fs::create_dir_all(parent)?;
        cache
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .insert(parent.to_path_buf());
    }
    Ok(())
}

/// Bounds the jobs and bytes held in the async blob-writer queue (`PR #153` / `#129`):
/// compiling workers wait on `room` when queued bytes exceed
/// `min(256 MiB, commit_headroom / 8)`. The low-RAM fast path can use
/// up to one extra queue's worth of room without waiting for the writer.
struct WriteGate {
    queued: Mutex<QueueUsage>,
    room: Condvar,
}

struct QueueUsage {
    bytes: u64,
    jobs: usize,
}

impl WriteGate {
    const fn new() -> Self {
        Self {
            queued: Mutex::new(QueueUsage { bytes: 0, jobs: 0 }),
            room: Condvar::new(),
        }
    }

    fn acquire(
        &self,
        length: u64,
        limit: u64,
        patience: Duration,
        responsive: bool,
        wait: impl Fn() -> bool,
    ) -> bool {
        let overflow_cap = limit.saturating_mul(2);
        if responsive && length > overflow_cap {
            return false;
        }
        let deadline = Instant::now() + patience;
        let mut queued = self
            .queued
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        loop {
            let total = queued.bytes.saturating_add(length);
            let has_slot = queued.jobs < MAX_QUEUED_JOBS;
            if has_slot && (queued.jobs == 0 || total <= limit) {
                queued.bytes = total;
                queued.jobs += 1;
                return true;
            }
            if !wait() {
                if has_slot && responsive && total <= overflow_cap {
                    queued.bytes = total;
                    queued.jobs += 1;
                    return true;
                }
                return false;
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            // Poll for a draw asking for a pipeline while the writer is stuck.
            let poll = if responsive {
                left.min(Duration::from_millis(10))
            } else {
                left
            };
            let (following, _) = self
                .room
                .wait_timeout(queued, poll)
                .unwrap_or_else(|error| error.into_inner());
            queued = following;
        }
    }

    fn release(&self, length: u64) {
        let mut queued = self
            .queued
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        debug_assert!(
            queued.bytes >= length && queued.jobs > 0,
            "blob write released without a reservation"
        );
        queued.bytes = queued.bytes.saturating_sub(length);
        queued.jobs = queued.jobs.saturating_sub(1);
        self.room.notify_all();
    }
}

const QUEUE_BYTES_CAP: u64 = 256 << 20;
const QUEUE_BYTES_FLOOR: u64 = 16 << 20;
const ROOM_PATIENCE: Duration = Duration::from_secs(30);
const MAX_QUEUED_JOBS: usize = 16_384;
static WRITE_GATE: WriteGate = WriteGate::new();

fn queue_bytes_cap() -> u64 {
    make::commit_headroom().map_or(QUEUE_BYTES_CAP, |value| {
        (value / 8).clamp(QUEUE_BYTES_FLOOR, QUEUE_BYTES_CAP)
    })
}

/// Publishes the blob for this process and, when scoped, for later runs.
fn keep(store: &Store, name: &str, raw_bytes: &[u8], replace: bool) -> bool {
    if let Some(stored) = blobs_pack::sink_put(name, raw_bytes) {
        return stored;
    }
    let responsive = make::total_ram_gib().is_some_and(|ram| ram <= 24);
    if let Some(pack) = &store.pack {
        let length = raw_bytes.len() as u64;
        let accepted = pack.write(name, raw_bytes, replace, ROOM_PATIENCE, || {
            make::can_wait_for_blob_writer(responsive)
        });
        if accepted {
            COUNTS.written.fetch_add(1, Relaxed);
            COUNTS.written_bytes.fetch_add(length, Relaxed);
        } else {
            COUNTS.queue_dropped.fetch_add(1, Relaxed);
        }
        return accepted;
    }
    let Some(folder) = &store.entries else {
        return store
            .retained
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(name, raw_bytes, store.memory_cap);
    };
    let length = raw_bytes.len() as u64;
    let limit = queue_bytes_cap();
    if !WRITE_GATE.acquire(length, limit, ROOM_PATIENCE, responsive, || {
        make::can_wait_for_blob_writer(responsive)
    }) {
        COUNTS.queue_dropped.fetch_add(1, Relaxed);
        return false;
    }
    // Reserve both budgets before duplicating bytes from the driver's blob.
    let blob = Arc::<[u8]>::from(raw_bytes);
    let mut waiting = store
        .pending
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    waiting.insert(name.to_owned(), Arc::clone(&blob));
    COUNTS
        .queue_peak
        .fetch_max(COUNTS.queue.fetch_add(1, Relaxed) + 1, Relaxed);
    // Keep insertion and submission in the same order for jobs sharing a key.
    let dispatched = send(Job::Entry {
        dir: folder.clone(),
        pending: store.pending.clone(),
        index: store.index.clone(),
        name: name.to_owned(),
        blob: Arc::clone(&blob),
        replace,
    });
    drop(waiting);
    if !dispatched {
        COUNTS.queue_dropped.fetch_add(1, Relaxed);
        forget(&store.pending, name, &blob);
    }
    dispatched
}

/// The entries given to the writer and not written yet.
pub(crate) fn queued_writes() -> u64 {
    COUNTS.queue.load(Relaxed)
}

/// Removes a completed job's blob if a later job has not replaced it.
fn forget(waiting: &Pending, name: &str, blob: &Arc<[u8]>) {
    {
        let mut waiting = waiting.lock().unwrap_or_else(|error| error.into_inner());
        if waiting
            .get(name)
            .is_some_and(|record| Arc::ptr_eq(record, blob))
        {
            waiting.remove(name);
        }
    }
    WRITE_GATE.release(blob.len() as u64);
    if COUNTS.queue.fetch_sub(1, AcqRel) == 1 {
        let (lock, finished) = &FLUSH;
        let _guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        finished.notify_all();
    }
}

/// Sends `job` to a writer shard, starting the pool on first use.
fn send(task: Job) -> bool {
    static WRITERS: OnceLock<Vec<Sender<Job>>> = OnceLock::new();
    let writers = WRITERS.get_or_init(|| {
        let logical = thread::available_parallelism().map_or(4, |value| value.get());
        let total = writer_count(logical);
        let mut writers = Vec::with_capacity(total);
        for i in 0..total {
            let (sender, tasks) = channel();
            let worker = Builder::new().name(format!("velo-pipeline-blobs-{i}")).spawn(move || {
                let mut raised = None;
                for task in tasks {
                    make::follow_blob_writer_priority(&mut raised);
                    match task {
                        Job::Entry { dir: folder, pending: waiting, index, name, blob, replace } => {
                            let idx = index.get_or_init(|| DiskIndex::scan(&folder));
                            write_indexed(&folder, Some(idx), &name, &blob, replace);
                            forget(&waiting, &name, &blob);
                        }
                        Job::Created => {
                            save_created();
                            say("a save of the list");
                        }
                    }
                }
            });
            match worker {
                Ok(_) => writers.push(sender),
                Err(error) => tracing::warn!(%error, worker = i, "pipeline blobs: writer thread did not start"),
            }
        }
        writers
    });
    if writers.is_empty() {
        return false;
    }
    let index = match &task {
        Job::Entry { name, .. } => shard(name, writers.len()),
        Job::Created => 0,
    };
    writers[index].send(task).is_ok()
}

/// Writes the entry named `name` without updating a `DiskIndex` (used by tests).
#[cfg(test)]
fn write(folder: &Path, name: &str, blob: &[u8], replace: bool) {
    write_indexed(folder, None, name, blob, replace);
}

/// Writes to a unique temporary path beside the entry, then renames it when whole.
fn write_indexed(folder: &Path, index: Option<&DiskIndex>, name: &str, blob: &[u8], replace: bool) {
    let _zone = velo_tracy::zone!("pipeline blob: write");
    let path = path_of(folder, name);
    let lookup_key = parse_hex(name);
    if !replace
        && fs::metadata(&path).is_ok_and(|value| value.is_file() && value.len() > HEADER as u64)
    {
        if let (Some(index), Some(lookup_key)) = (index, lookup_key) {
            index.insert(lookup_key);
        }
        return;
    }
    let began = Instant::now();
    let sequence = TMP_SEQ.fetch_add(1, Relaxed);
    let scratch = path.with_extension(format!("{}.{sequence}.tmp", process::id()));
    let stored = (|| -> io::Result<()> {
        let parent = path.parent().expect("blob path has a parent");
        ensure_parent_dir(parent)?;
        let mut file = match File::create(&scratch) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                created_dirs()
                    .write()
                    .unwrap_or_else(|this_error| this_error.into_inner())
                    .remove(parent);
                ensure_parent_dir(parent)?;
                File::create(&scratch)?
            }
            result => result?,
        };
        use std::io::Write;
        thread_local! {
            static WRITE_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        }
        WRITE_BUF.with(|buffer| {
            let mut buffer = buffer.borrow_mut();
            buffer.reserve(HEADER + blob.len());
            buffer.extend_from_slice(&header(blob));
            buffer.extend_from_slice(blob);
            let result = file.write_all(&buffer);
            buffer.clear();
            if buffer.capacity() > (4 << 20) {
                buffer.shrink_to(1 << 20);
            }
            result
        })?;
        drop(file);
        fs::rename(&scratch, &path)
    })();
    COUNTS.write.add(began.elapsed());
    match stored {
        Ok(()) => {
            if let (Some(index), Some(lookup_key)) = (index, lookup_key) {
                index.insert(lookup_key);
            }
            COUNTS.written.fetch_add(1, Relaxed);
            COUNTS
                .written_bytes
                .fetch_add((HEADER + blob.len()) as u64, Relaxed);
        }
        Err(e) => {
            let _ = fs::remove_file(&scratch);
            if COUNTS.write_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, path = %path.display(), "pipeline blobs: an entry was not written");
            }
        }
    }
}

/// Called once a second by the host's sweep: at most
/// every 20 s, when the title created pipelines the list lacks or
/// entries were written since the last time, the writer appends to the
/// list and says the counts.
pub(crate) fn save_soon() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    let current_time = host::now_ms();
    if current_time < LAST.load(Relaxed) + 20_000 {
        return;
    }
    let stored = COUNTS.written.load(Relaxed);
    if !created::waiting() && WRITTEN.load(Relaxed) == stored {
        return;
    }
    LAST.store(current_time, Relaxed);
    WRITTEN.store(stored, Relaxed);
    send(Job::Created);
}

/// Flushes the scoped pack writer within the caller's remaining budget.
pub(super) fn flush_pack(timeout: Duration) -> bool {
    store()
        .and_then(|value| value.pack.as_ref())
        .is_none_or(|pack| pack.flush(timeout))
}

/// At the end (`end_title`): waits up to 2 s for the
/// writer's queue to be written, then says the counts.
#[cfg(test)]
pub(crate) fn end() {
    end_with_timeout(Duration::from_secs(2));
}

/// Bounded blob flush using an explicit timeout budget.
pub(crate) fn end_with_timeout(timeout: Duration) {
    flush_pack(timeout);
    let (lock, finished) = &FLUSH;
    let retained = lock.lock().unwrap_or_else(|error| error.into_inner());
    drop(
        finished
            .wait_timeout_while(retained, timeout, |_| COUNTS.queue.load(Acquire) > 0)
            .unwrap_or_else(|error| error.into_inner()),
    );
    say("the end");
}

/// The counts' line, said `at` a save of the list, the end, or the
/// diagnostics report.
fn say(at: &str) {
    let refused = {
        let rejected = REFUSED.lock().unwrap_or_else(|error| error.into_inner());
        let sum_result: u64 = rejected.values().sum();
        let codes: Vec<String> = rejected
            .iter()
            .map(|(code, n)| format!("{n} with {:#x}", *code as u32))
            .collect();
        if codes.is_empty() {
            "0".to_owned()
        } else {
            format!("{sum_result} ({})", codes.join(", "))
        }
    };
    let by_kind = |timed: &[Timed; 3]| {
        KINDS
            .iter()
            .zip(timed)
            .map(|(category, t)| format!("{category} {}", t.text()))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let blob_mb = KINDS
        .iter()
        .zip(&COUNTS.blob_bytes)
        .map(|(category, blob_byte)| {
            format!("{category} {:.0}", blob_byte.load(Relaxed) as f64 / 1e6)
        })
        .collect::<Vec<_>>()
        .join("; ");
    let loaded: u64 = COUNTS.with_blob.iter().map(Timed::n).sum();
    let made: u64 = COUNTS.without.iter().map(Timed::n).sum();
    tracing::debug!(
        at,
        loaded_with_blob = loaded,
        made_without = made,
        no_entry = COUNTS.absent.load(Relaxed),
        damaged = COUNTS.damaged.load(Relaxed),
        refused = %refused,
        written = COUNTS.written.load(Relaxed),
        written_mb = format_args!("{:.1}", COUNTS.written_bytes.load(Relaxed) as f64 / 1e6),
        write_failed = COUNTS.write_failed.load(Relaxed),
        no_blob_from_host = COUNTS.blob_failed.load(Relaxed),
        queue_now = COUNTS.queue.load(Relaxed),
        queue_peak = COUNTS.queue_peak.load(Relaxed),
        queue_dropped = COUNTS.queue_dropped.load(Relaxed),
        dxil_reload_failures = super::DXIL_RELOAD_FAILURES.load(Relaxed),
        writes = %COUNTS.write.text(),
        get_cached_blob = %COUNTS.get_blob.text(),
        reads = %COUNTS.read.text(),
        create_with_blob = %by_kind(&COUNTS.with_blob),
        create_without = %by_kind(&COUNTS.without),
        blob_mb = %blob_mb,
        "pipeline blobs since the start: pipelines created with their blob and made without one (no entry \
         on disk, a damaged entry, or a blob the host refused, by result code), entries written by the writer \
         thread and their MB, its queue now and at most, and the times: writes, GetCachedBlob, reads, creation \
         with a blob and without by kind, and the MB of the blobs created with by kind"
    );
}

/// The diagnostics report's line (`copystat`).
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    say("the diagnostics report");
}

#[cfg(test)]
mod vkd3d_config_tests {
    use super::{merged_vkd3d_config, parse_no_heap_robustness};

    #[test]
    fn merged_vkd3d_config_appends_missing_and_respects_opt_out() {
        assert_eq!(
            merged_vkd3d_config("", true, true).as_deref(),
            Some("pipeline_library_app_cache,no_default_heap_robustness")
        );
        assert_eq!(
            merged_vkd3d_config("", false, true).as_deref(),
            Some("no_default_heap_robustness")
        );
        assert_eq!(
            merged_vkd3d_config("fault;pipeline_library_app_cache", true, true).as_deref(),
            Some("fault;pipeline_library_app_cache,no_default_heap_robustness")
        );
        assert_eq!(
            merged_vkd3d_config(
                "pipeline_library_app_cache,no_default_heap_robustness",
                true,
                true
            ),
            None
        );
        assert_eq!(
            merged_vkd3d_config("descriptor_heap_robustness", true, true).as_deref(),
            Some("descriptor_heap_robustness,pipeline_library_app_cache")
        );
        assert_eq!(
            merged_vkd3d_config("descriptor_heap_robustness", false, true),
            None
        );
        assert!(parse_no_heap_robustness(None));
        assert!(parse_no_heap_robustness(Some("1")));
        assert!(!parse_no_heap_robustness(Some("0")));
        assert!(!parse_no_heap_robustness(Some("off")));
    }
}

#[cfg(test)]
mod read_error_tests {
    use super::{Found, validate_disk_read};

    #[test]
    fn transient_disk_read_error_maps_to_read_error_not_damaged() {
        assert!(matches!(
            validate_disk_read(Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "missing"
            ))),
            Found::Absent
        ));
        assert!(matches!(
            validate_disk_read(Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "busy"
            ))),
            Found::ReadError
        ));
        assert!(matches!(
            validate_disk_read(Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "retry"
            ))),
            Found::ReadError
        ));
        assert!(matches!(
            validate_disk_read(Ok(b"short".to_vec())),
            Found::Damaged
        ));
    }
}

#[cfg(test)]
mod hdr_cache_key_tests {
    use super::{name_with_hdr, name_with_hdr_mode};

    #[test]
    fn hdr_layer_cache_keys_never_collide_and_sdr_matches_baseline() {
        let sdr = name_with_hdr("graphics", b"root", &[b"dxil"], "state", false);
        let header = name_with_hdr("graphics", b"root", &[b"dxil"], "state", true);
        assert_ne!(sdr, header);
        let joined = name_with_hdr_mode("graphics", b"root", &[b"dxil"], "state", true, Some(41));
        let vignette = name_with_hdr_mode("graphics", b"root", &[b"dxil"], "state", true, Some(43));
        for (index, lookup_key) in [&sdr, &header, &joined, &vignette].iter().enumerate() {
            assert!(![&sdr, &header, &joined, &vignette][..index].contains(lookup_key));
        }
        let mut baseline = blake3::Hasher::new();
        for piece in [b"graphics".as_slice(), b"root", b"dxil", b"state"] {
            baseline.update(&(piece.len() as u64).to_le_bytes());
            baseline.update(piece);
        }
        assert_eq!(sdr, baseline.finalize().to_hex()[..32]);
    }
}

#[cfg(test)]
mod retention_tests {
    use super::*;

    #[test]
    fn saturated_writer_reserves_bounded_room_for_requested_pipelines() {
        let gate = WriteGate::new();
        let no_wait = || false;
        assert!(!gate.acquire(17, 8, ROOM_PATIENCE, true, no_wait));
        assert!(gate.acquire(17, 8, ROOM_PATIENCE, false, no_wait));
        gate.release(17);
        assert!(gate.acquire(8, 8, Duration::ZERO, false, no_wait));
        let started = Instant::now();
        assert!(!gate.acquire(1, 8, ROOM_PATIENCE, false, no_wait));
        assert!(gate.acquire(2, 8, ROOM_PATIENCE, true, no_wait));

        // Simulate an ask arriving while a background worker is parked.
        let checks = std::cell::Cell::new(0);
        assert!(gate.acquire(6, 8, ROOM_PATIENCE, true, || {
            checks.set(checks.get() + 1);
            checks.get() == 1
        }));
        assert!(!gate.acquire(1, 8, ROOM_PATIENCE, true, no_wait));
        assert!(started.elapsed() < Duration::from_secs(1));
        for length in [8, 2, 6] {
            gate.release(length);
        }
        assert!(gate.acquire(8, 8, Duration::ZERO, false, no_wait));
    }

    #[test]
    fn tiny_blobs_hit_the_job_ceiling_before_the_byte_cap() {
        let gate = WriteGate::new();
        for _ in 0..MAX_QUEUED_JOBS {
            assert!(gate.acquire(1, QUEUE_BYTES_CAP, Duration::ZERO, false, || false));
        }
        assert!(!gate.acquire(1, QUEUE_BYTES_CAP, Duration::ZERO, true, || false));
        assert!(!gate.acquire(1, QUEUE_BYTES_CAP, Duration::ZERO, false, || true));
        gate.release(1);
        assert!(gate.acquire(1, QUEUE_BYTES_CAP, Duration::ZERO, true, || false));
    }

    #[test]
    fn zero_and_oversized_blobs_are_not_retained() {
        let mut cache = Retained::default();
        assert!(!cache.insert("zero", &b"x"[..], 0));
        assert!(!cache.insert("big", &b"abc"[..], 2));
        assert!(cache.blobs.is_empty());
        assert_eq!(cache.bytes, 0);
    }

    #[test]
    fn replacing_a_key_updates_its_age_and_size() {
        let mut cache = Retained::default();
        assert!(cache.insert("a", &b"a"[..], 4));
        cache.insert("b", &b"b"[..], 4);
        cache.insert("a", &b"aa"[..], 4);
        cache.insert("c", &b"cc"[..], 4);
        assert!(!cache.blobs.contains_key("b"));
        assert_eq!(cache.bytes, 4);
        assert_eq!(&*cache.blobs["a"], b"aa");
        assert!(!cache.insert("a", &b"oversized"[..], 4));
        assert!(!cache.blobs.contains_key("a"));
        assert_eq!(cache.bytes, 2);
    }

    #[test]
    fn an_evicted_blob_survives_in_a_concurrent_reader() {
        let store = Store::new(Path::new("unused"), Scope::NativeWindows(None));
        store
            .retained
            .lock()
            .unwrap()
            .insert("old", &b"first"[..], 5);
        let (claimed, claimed_rx) = channel();
        let (evicted, evicted_rx) = channel();
        std::thread::scope(|scope| {
            let store = &store;
            scope.spawn(move || {
                let Found::Blob(blob) = read(store, "old") else {
                    panic!("missing retained blob")
                };
                claimed.send(()).unwrap();
                evicted_rx.recv().unwrap();
                assert_eq!(blob.bytes(), b"first");
            });
            claimed_rx.recv().unwrap();
            store
                .retained
                .lock()
                .unwrap()
                .insert("new", &b"last"[..], 5);
            assert!(!store.on_disk("old"));
            evicted.send(()).unwrap();
        });
    }
}

#[cfg(test)]
mod driver_probe_tests {
    use super::*;

    #[test]
    fn a_slow_creation_reports_the_page_faults_and_user_time_it_took() {
        let earlier = DriverProbe {
            page_faults: 1_000,
            user_cpu_100ns: 20_000,
        };
        let later = DriverProbe {
            page_faults: 1_250,
            user_cpu_100ns: 1_270_000,
        };
        assert_eq!(later.since(earlier), (250, 125.0));
        assert_eq!(earlier.since(later), (0, 0.0));
        assert_eq!(earlier.since(earlier), (0, 0.0));
    }

    #[test]
    fn the_live_probe_counts_this_threads_user_time() {
        let earlier = DriverProbe::now();
        let mut spun = 0u64;
        let began = Instant::now();
        while began.elapsed() < Duration::from_millis(40) {
            spun = std::hint::black_box(spun.wrapping_add(1));
        }
        let later = DriverProbe::now();
        assert!(
            later.page_faults >= earlier.page_faults,
            "{earlier:?} {later:?}"
        );
        assert!(
            later.user_cpu_100ns > earlier.user_cpu_100ns,
            "{earlier:?} {later:?}"
        );
    }
}

#[cfg(test)]
mod exit_flush_budget_tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn orderly_exit_flushes_complete_within_budget_while_created_save_lock_is_held() {
        let locked = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let locked_background = Arc::clone(&locked);
        let release_background = Arc::clone(&release);

        // Simulate a stalled background `Job::Created` writer holding `CREATED_SAVE_GATE`.
        let holder = std::thread::spawn(move || {
            let _guard = acquire_created_save(None).expect("must acquire gate");
            {
                let mut prepared = locked_background.0.lock().unwrap();
                *prepared = true;
                locked_background.1.notify_all();
            }
            let mut finished = release_background.0.lock().unwrap();
            while !*finished {
                finished = release_background.1.wait(finished).unwrap();
            }
        });

        {
            let mut prepared = locked.0.lock().unwrap();
            while !*prepared {
                prepared = locked.1.wait(prepared).unwrap();
            }
        }

        // 1. Direct orderly-exit shader flush (used by CRT `exit` and normal `run.rs` return)
        //    never touches `CREATED_SAVE_GATE` and completes immediately.
        let t_direct = Instant::now();
        let _ = crate::shader_cache::flush_timeout(Duration::from_millis(150));
        assert!(
            t_direct.elapsed() < Duration::from_secs(1),
            "direct orderly-exit shader flush blocked while catalog writer held lock: {:?}",
            t_direct.elapsed()
        );

        // 2. Full `save_pipeline_cache_with_timeout` (used by `lifecycle::end_title`) bounds
        //    its wait on `CREATED_SAVE_GATE` instead of hanging before reaching shader flush.
        let t_save_created = Instant::now();
        assert!(
            !save_created_timeout(Duration::from_millis(120)),
            "save_created_timeout must return false when catalog writer holds gate"
        );
        assert!(
            t_save_created.elapsed() < Duration::from_secs(1),
            "save_created_timeout exceeded budget: {:?}",
            t_save_created.elapsed()
        );

        let t_full = Instant::now();
        crate::pipeline::save_pipeline_cache_with_timeout(Duration::from_millis(120));
        assert!(
            t_full.elapsed() < Duration::from_secs(1),
            "save_pipeline_cache_with_timeout blocked while catalog writer held lock: {:?}",
            t_full.elapsed()
        );

        {
            let mut finished = release.0.lock().unwrap();
            *finished = true;
            release.1.notify_all();
        }
        holder.join().unwrap();

        // Once the background writer releases the gate, `save_created_timeout` succeeds promptly.
        assert!(save_created_timeout(Duration::from_secs(2)));
    }
}
