//! Offline compilation of the pipelines a cache's catalog lists, for
//! `velo precompile`: the parent plans and checks what is already compiled,
//! each worker process makes its share of host pipelines through the same
//! path a run takes and writes their blobs into a shard of the scope's
//! packfile.

use crate::hdr;
use crate::host;
use crate::shader_cache;
use crate::shader_replace;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs;
use std::fs::OpenOptions;
use std::io;
use std::io::ErrorKind;
use std::mem;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;
use velo_pipeline::OpenStats;
use velo_pipeline::PackfileStore;
use windows::Win32;

use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter3, IDXGIFactory6,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{Interface, PCSTR, w};

use super::Shader;
use super::created::{self, Listed, ListedShaders};
use super::host::{GraphicsState, HostPipeline};

#[cfg(test)]
use super::roots::LOCK as ROOTS_LOCK;
use super::roots::{FILE as ROOTS_FILE, TAG as ROOTS_TAG, parse as roots, with_list_lock};

const IDENTITY_DOMAIN: &[u8] = b"velo-precompile-identity-v1\0";
const NVAPI_INITIALIZE: u32 = 0x0150_E828;
const NVAPI_D3D1X_DISABLE_SHADER_DISK_CACHE: u32 = 0xD0CB_CA7D;

/// One recipe of the catalog chosen for compilation.
pub struct Planned {
    pub ordinal: u32,
    pub key: String,
    pub primary: String,
    pub weight: u64,
    pub inputs: [u8; 32],
}

/// The recipes of the process's pipelines folder chosen by [`plan`], with
/// the shaders they name.
pub struct Plan {
    pub records: Vec<Planned>,
    pub listed: usize,
    pub unresolved: usize,
    resolved: Vec<Vec<Arc<Shader>>>,
}

/// Picks, in file order, the recipes of `created-pipelines.bin` whose shaders
/// `created-shaders.bin` holds (with `essential`, only compute, culling and
/// shadow pipelines and those earlier runs drew), at most `limit` of them.
pub fn plan(essential: bool, limit: Option<usize>) -> Result<Plan, String> {
    host::host().ok_or("no D3D12 host device")?;
    let catalog = created::container_catalog();
    let mut stored = ListedShaders::from_catalog(&catalog, created::guest_shader_mmap());
    let mut important = HashSet::new();
    if essential {
        important = created::drawn();
        important.extend(created::quads());
    }
    let mut chosen_plan = Plan {
        records: Vec::new(),
        listed: 0,
        unresolved: 0,
        resolved: Vec::new(),
    };
    let mut programs = HashMap::new();
    created::visit_list(|listed, states| {
        let ordinal = chosen_plan.listed as u32;
        chosen_plan.listed += 1;
        if limit.is_some_and(|limit| chosen_plan.records.len() >= limit) {
            return;
        }
        let Some(shaders) = resolve(&mut stored, &listed) else {
            chosen_plan.unresolved += 1;
            return;
        };
        let graphics = listed.intern_graphics(states);
        let lookup_key = listed.key_with(graphics.as_deref());
        if essential
            && !shaders
                .iter()
                .any(|shader| shader.stage == "compute" || shader.cull || shader.shadow)
            && !important.contains(&lookup_key)
        {
            return;
        }
        chosen_plan.records.push(Planned {
            ordinal,
            primary: shaders
                .first()
                .map(|shader| shader.hash.clone())
                .unwrap_or_default(),
            weight: shaders
                .iter()
                .map(|shader| shader.container.len() as u64)
                .sum(),
            inputs: recipe_inputs(&shaders, &mut programs),
            key: lookup_key,
        });
        chosen_plan.resolved.push(shaders);
    });
    Ok(chosen_plan)
}

/// The container hashes every recipe of the process's pipelines folder names.
pub fn named_shaders() -> HashSet<String> {
    let mut named = HashSet::new();
    created::visit_list(|listed, _| {
        named.extend(listed.shaders.into_iter().map(|(_, digest)| digest))
    });
    named
}

fn recipe_inputs(
    shaders: &[Arc<Shader>],
    programs: &mut HashMap<*const Shader, [u8; 32]>,
) -> [u8; 32] {
    recipe_digest(shaders.iter().map(|shader| {
        let inputs = *programs
            .entry(Arc::as_ptr(shader))
            .or_insert_with(|| shader_cache::program_inputs(shader.container.as_slice()));
        (shader.stage, inputs)
    }))
}

fn recipe_digest<'a>(programs: impl IntoIterator<Item = (&'a str, [u8; 32])>) -> [u8; 32] {
    let mut digest = blake3::Hasher::new();
    for (stage, inputs) in programs {
        digest.update(&(stage.len() as u64).to_le_bytes());
        digest.update(stage.as_bytes());
        digest.update(&inputs);
    }
    *digest.finalize().as_bytes()
}

fn resolve(stored: &mut ListedShaders<'_>, listed: &Listed) -> Option<Vec<Arc<Shader>>> {
    listed
        .shaders
        .iter()
        .map(|(stage, digest)| stored.resolve(stage, digest))
        .collect()
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Translation {
    pub shaders: usize,
    pub translated: usize,
    pub failed: usize,
    pub quad_variants: usize,
}

impl Plan {
    /// Translates each distinct shader of the records at `indices` once, on
    /// `threads` threads, into the shader cache, on this process's host device.
    pub fn translate(&self, indices: &[usize], threads: usize) -> Result<Translation, String> {
        host::host().ok_or("no D3D12 host device")?;
        let quads = created::quads();
        let mut visited = HashSet::new();
        let mut unique: Vec<(&Arc<Shader>, bool)> = Vec::new();
        for &indice in indices {
            let quad = self
                .records
                .get(indice)
                .is_some_and(|record| quads.contains(&record.key));
            for shader in self.resolved.get(indice).into_iter().flatten() {
                if visited.insert((Arc::as_ptr(shader), false)) {
                    unique.push((shader, false));
                }
                if quad && visited.insert((Arc::as_ptr(shader), true)) {
                    unique.push((shader, true));
                }
            }
        }
        let following = AtomicUsize::new(0);
        let translated = AtomicUsize::new(0);
        let quad_variants = AtomicUsize::new(0);
        thread::scope(|scope| {
            for _ in 0..threads.clamp(1, unique.len().max(1)) {
                scope.spawn(|| {
                    while let Some(&(shader, quad)) =
                        unique.get(following.fetch_add(1, Ordering::Relaxed))
                    {
                        if quad {
                            if shader.quad_translated().is_some() {
                                quad_variants.fetch_add(1, Ordering::Relaxed);
                            }
                        } else if shader.translated().is_some() {
                            translated.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        let shaders = unique.iter().filter(|(_, quad)| !quad).count();
        let translated = translated.into_inner();
        Ok(Translation {
            shaders,
            translated,
            failed: shaders - translated,
            quad_variants: quad_variants.into_inner(),
        })
    }
}

/// The blob scope folder under `pipelines` of the first high-performance
/// hardware adapter, found without making a device.
pub fn probe_scope(pipelines: &Path) -> Option<PathBuf> {
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let mut index = 0;
        while let Ok(adapter) = factory.EnumAdapterByGpuPreference::<IDXGIAdapter3>(
            index,
            DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
        ) {
            index += 1;
            let software = adapter
                .GetDesc1()
                .is_ok_and(|value| value.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0);
            if software {
                continue;
            }
            let identity = host::windows_pipeline_identity(&adapter, false)?;
            return Some(super::blobs::scope_dir(pipelines, identity));
        }
        None
    }
}

/// A blob scope's packfile owned by this process, so no game or other
/// precompile writes the scope while it is held.
pub struct ScopeHold {
    scope: PathBuf,
    store: PackfileStore,
}

/// Takes the scope's packfile for this process; fails while a running game
/// or precompile owns it.
pub fn hold_scope(scope: &Path) -> Result<ScopeHold, String> {
    Ok(ScopeHold {
        scope: scope.to_path_buf(),
        store: writable_scope(scope)?,
    })
}

impl ScopeHold {
    pub fn scope(&self) -> &Path {
        &self.scope
    }

    /// Which of `plan`'s records the held packfile already has a precompile marker for.
    pub fn compiled(&self, chosen_plan: &Plan) -> Result<Vec<bool>, String> {
        host::host().ok_or("no D3D12 host device")?;
        let records: Vec<(&str, [u8; 32])> = chosen_plan
            .records
            .iter()
            .map(|record| (record.key.as_str(), record.inputs))
            .collect();
        let located = compiled_in(&self.store, &identity(), &created::quads(), &records);
        self.store.flush().map_err(|error| format!("{error:#}"))?;
        Ok(located)
    }

    /// Releases the packfile and takes it again at once, merging every shard beside it.
    pub fn merge(self) -> Result<Merged, String> {
        self.store.flush().map_err(|error| format!("{error:#}"))?;
        let scope = self.scope;
        drop(self.store);
        merge(&scope)
    }
}

fn compiled_in(
    store: &PackfileStore,
    identity: &[u8; 32],
    quads: &HashSet<String>,
    records: &[(&str, [u8; 32])],
) -> Vec<bool> {
    records
        .iter()
        .map(|(lookup_key, inputs)| {
            super::blobs::recorded(
                store,
                identity,
                quads.contains(*lookup_key),
                lookup_key,
                inputs,
            )
        })
        .collect()
}

fn identity_from(build: &[u8; 32], shader_replace: &[u8; 32], header_enabled: bool) -> [u8; 32] {
    let mut digest = blake3::Hasher::new();
    digest.update(IDENTITY_DOMAIN);
    digest.update(build);
    digest.update(shader_replace);
    digest.update(&[u8::from(header_enabled)]);
    *digest.finalize().as_bytes()
}

fn identity() -> [u8; 32] {
    identity_from(
        shader_cache::build(),
        &shader_replace::identity(),
        hdr::hdr_enabled(),
    )
}

fn writable_scope(scope: &Path) -> Result<PackfileStore, String> {
    let store = mergeable_scope(scope)?;
    if store.is_read_only() {
        return Err(read_only_scope(scope, store.open_stats()));
    }
    Ok(store)
}

fn mergeable_scope(scope: &Path) -> Result<PackfileStore, String> {
    let store = super::blobs::open_scope(scope).map_err(|error| format!("{error:#}"))?;
    let statistics = store.open_stats();
    if store.is_read_only() && (statistics.unlink_failed || unmerged_shards(statistics) == 0) {
        return Err(read_only_scope(scope, statistics));
    }
    Ok(store)
}

fn unmerged_shards(statistics: &OpenStats) -> usize {
    statistics.kept_shards + statistics.busy_shards
}

fn read_only_scope(scope: &Path, statistics: &OpenStats) -> String {
    if statistics.unlink_failed {
        format!(
            "{} kept a merged shard it could not remove, so it opened read-only; close any program that has its shard files open and run precompile again",
            scope.display()
        )
    } else if unmerged_shards(statistics) > 0 {
        format!(
            "{} has {} worker shards beside it that are still being written or could not be read, so it opened read-only and merged none of them; close any program writing them and run precompile again",
            scope.display(),
            unmerged_shards(statistics)
        )
    } else {
        format!(
            "{} is in use by another process (a running game or precompile); close it and run precompile again",
            scope.display()
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Made {
    Whole,
    WithoutQuadVariant,
    Nothing,
}

fn marker_payload(created: Made, blobs: &[(String, bool)]) -> Option<Vec<u8>> {
    match created {
        Made::Nothing | Made::WithoutQuadVariant => None,
        Made::Whole => (!blobs.is_empty() && blobs.iter().all(|(_, retained)| *retained))
            .then(|| super::blobs::made_marker(blobs.iter().map(|(name, _)| name.as_str()))),
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Merged {
    pub entries: usize,
    pub merged_shards: usize,
    pub merged_records: usize,
    pub data_bytes: u64,
    /// Shards left beside the pack because one could not be read or was still being written.
    pub unmerged_shards: usize,
}

/// Opens the scope's packfile so it merges every shard beside it, then
/// flushes and closes it.
pub fn merge(scope: &Path) -> Result<Merged, String> {
    let store = mergeable_scope(scope)?;
    store.flush().map_err(|error| format!("{error:#}"))?;
    let statistics = store.open_stats();
    Ok(Merged {
        entries: store.len(),
        merged_shards: statistics.merged_shards,
        merged_records: statistics.merged_shard_records,
        data_bytes: statistics.data_bytes,
        unmerged_shards: unmerged_shards(statistics),
    })
}

/// Records `records` as tried without a pipeline (recipes that brought their
/// worker down) in a shard of the scope, so a later precompile skips them.
pub fn mark_faulty(scope: &Path, shard: &str, records: &[&Planned]) -> Result<(), String> {
    let identity = identity();
    let quads = created::quads();
    super::blobs::open_shard_sink(scope, shard).map_err(|error| format!("{error:#}"))?;
    for record in records {
        let lookup_key = record.key.as_str();
        super::blobs::sink_mark(
            &identity,
            quads.contains(lookup_key),
            lookup_key,
            &record.inputs,
            super::blobs::none_marker(),
        );
    }
    match super::blobs::close_shard_sink() {
        Some(Ok(_)) | None => Ok(()),
        Some(Err(error)) => Err(format!("{error:#}")),
    }
}

/// How a worker process is set up.
pub struct Worker<'a> {
    /// The scope's root: the cache's pipelines folder, where the shard goes.
    pub pipelines: &'a Path,
    pub shard: &'a str,
    pub threads: usize,
    pub disable_disk_cache: bool,
}

/// What a worker says as it goes.
pub enum Event<'a> {
    Scope { scope: &'a Path, shard: &'a Path },
    DiskCache(Result<i32, String>),
    Start(u32),
    Done(u32, bool),
    Shaders { found: u64, translated: u64 },
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WorkerSummary {
    pub made: usize,
    pub without: usize,
    pub blobs: u64,
    pub blob_bytes: u64,
    pub markers: u64,
    pub failed_writes: u64,
}

/// Makes the host pipelines of the recipes `ordinals` of the process's
/// pipelines folder (set with the shader cache before the call) on
/// `worker.threads` threads, writing their blobs and markers into
/// `blobs.shard-<worker.shard>.bin` of the device's scope under
/// `worker.pipelines`.
pub fn work(
    worker_thread: &Worker<'_>,
    ordinals: &[u32],
    summary: &(dyn Fn(Event<'_>) + Sync),
) -> Result<WorkerSummary, String> {
    let host = host::host().ok_or("no D3D12 host device")?;
    if worker_thread.disable_disk_cache {
        summary(Event::DiskCache(disable_shader_disk_cache(&host.device)));
    }
    let scope = super::blobs::current_scope_dir(worker_thread.pipelines)
        .ok_or("no native adapter and driver identity")?;
    let identity = identity();
    let shard = super::blobs::open_shard_sink(&scope, worker_thread.shard)
        .map_err(|error| format!("{error:#}"))?;
    summary(Event::Scope {
        scope: &scope,
        shard: &shard,
    });

    let desired: HashMap<u32, usize> = ordinals
        .iter()
        .enumerate()
        .map(|(index, &this_ordinal)| (this_ordinal, index))
        .collect();
    struct Job {
        key: String,
        graphics: Option<Arc<GraphicsState>>,
        shaders: Option<Vec<Arc<Shader>>>,
    }
    let mut tasks: Vec<Option<Job>> = (0..ordinals.len()).map(|_| None).collect();
    let catalog = created::container_catalog();
    let mut stored = ListedShaders::from_catalog(&catalog, created::guest_shader_mmap());
    let mut ordinal = 0u32;
    created::visit_list(|listed, states| {
        if let Some(&location) = desired.get(&ordinal) {
            let shaders = resolve(&mut stored, &listed);
            let graphics = listed.intern_graphics(states);
            let lookup_key = listed.key_with(graphics.as_deref());
            tasks[location] = Some(Job {
                key: lookup_key,
                graphics,
                shaders,
            });
        }
        ordinal += 1;
    });
    let quads = created::quads();
    let mut programs = HashMap::new();
    let inputs: Vec<[u8; 32]> = tasks
        .iter()
        .map(|task| {
            let shaders = task.as_ref().and_then(|task| task.shaders.as_deref());
            recipe_inputs(shaders.unwrap_or_default(), &mut programs)
        })
        .collect();
    let following = AtomicUsize::new(0);
    let made = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..worker_thread.threads.clamp(1, tasks.len().max(1)) {
            scope.spawn(|| {
                loop {
                    let add = following.fetch_add(1, Ordering::Relaxed);
                    let (Some(&ordinal), Some(task), Some(inputs)) =
                        (ordinals.get(add), tasks.get(add), inputs.get(add))
                    else {
                        break;
                    };
                    summary(Event::Start(ordinal));
                    let succeeded = task.as_ref().is_some_and(|task| {
                        let quad = quads.contains(&task.key);
                        let (made, blobs) = super::blobs::logging_blobs(|| {
                            task.shaders.as_deref().map_or(Made::Nothing, |shaders| {
                                make(shaders, task.graphics.as_deref(), quad)
                            })
                        });
                        let marked = marker_payload(made, &blobs).is_some_and(|payload| {
                            super::blobs::sink_mark(&identity, quad, &task.key, inputs, &payload)
                        });
                        made == Made::Whole && marked
                    });
                    if succeeded {
                        made.fetch_add(1, Ordering::Relaxed);
                    }
                    summary(Event::Done(ordinal, succeeded));
                }
            });
        }
    });
    let (located, translated) = shader_cache::counts();
    summary(Event::Shaders {
        found: located,
        translated,
    });
    let statistics = super::blobs::close_shard_sink()
        .ok_or("the shard was closed early")?
        .map_err(|error| format!("{error:#}"))?;
    let made = made.into_inner();
    Ok(WorkerSummary {
        made,
        without: tasks.len() - made,
        blobs: statistics.blobs,
        blob_bytes: statistics.blob_bytes,
        markers: statistics.markers,
        failed_writes: statistics.failed,
    })
}

fn make(shaders: &[Arc<Shader>], graphics: Option<&GraphicsState>, quad: bool) -> Made {
    if HostPipeline::new(shaders, graphics, false).is_none() {
        Made::Nothing
    } else if !quad || graphics.is_none() || HostPipeline::new(shaders, graphics, true).is_some() {
        Made::Whole
    } else {
        Made::WithoutQuadVariant
    }
}

fn disable_shader_disk_cache(
    device: &Win32::Graphics::Direct3D12::ID3D12Device,
) -> Result<i32, String> {
    type QueryInterface = unsafe extern "C" fn(u32) -> *mut c_void;
    type Initialize = unsafe extern "C" fn() -> i32;
    type DisableShaderDiskCache = unsafe extern "C" fn(*mut c_void) -> i32;
    unsafe {
        let library = LoadLibraryExW(w!("nvapi64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            .map_err(|error| error.to_string())?;
        let query = GetProcAddress(
            library,
            PCSTR::from_raw(c"nvapi_QueryInterface".as_ptr().cast()),
        )
        .ok_or("nvapi_QueryInterface is missing")?;
        let query = mem::transmute::<unsafe extern "system" fn() -> isize, QueryInterface>(query);
        let initialize = query(NVAPI_INITIALIZE);
        let disable = query(NVAPI_D3D1X_DISABLE_SHADER_DISK_CACHE);
        if initialize.is_null() || disable.is_null() {
            return Err("NvAPI_D3D1x_DisableShaderDiskCache is not exported".to_owned());
        }
        let status = mem::transmute::<*mut c_void, Initialize>(initialize)();
        if status != 0 {
            return Err(format!("NvAPI_Initialize returned {status}"));
        }
        Ok(mem::transmute::<*mut c_void, DisableShaderDiskCache>(
            disable,
        )(device.as_raw()))
    }
}

/// Appends to `main`'s root signature list those of `private` it lacks, in
/// `private`'s order; returns how many were appended.
pub fn merge_roots(private: &Path, main: &Path) -> io::Result<usize> {
    let theirs = read_or_empty(&private.join(ROOTS_FILE))?;
    with_list_lock(main, || merge_locked(&theirs, main))
}

fn merge_locked(theirs: &[u8], main: &Path) -> io::Result<usize> {
    let file_path = main.join(ROOTS_FILE);
    let ours = read_or_empty(&file_path)?;
    let (known, entire) = roots(&ours);
    let known: HashSet<&[u8]> = known.into_iter().collect();
    let (renewed, _) = roots(theirs);
    let renewed: Vec<&[u8]> = renewed
        .into_iter()
        .filter(|root| !known.contains(root))
        .collect();
    if renewed.is_empty() {
        return Ok(0);
    }
    let mut output = if entire == 0 {
        ROOTS_TAG.to_vec()
    } else {
        ours[..entire].to_vec()
    };
    let mut visited = HashSet::new();
    let mut appended = 0;
    for root in renewed {
        if visited.insert(root) {
            output.extend_from_slice(&(root.len() as u32).to_le_bytes());
            output.extend_from_slice(root);
            appended += 1;
        }
    }
    let staged = main.join(format!(
        "{ROOTS_FILE}.{}-{}.precompile",
        process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |value| value.as_nanos())
    ));
    let published = publish(&staged, &file_path, &output);
    if published.is_err() {
        let _ = fs::remove_file(&staged);
    }
    published.map(|()| appended)
}

fn publish(staged: &Path, file_path: &Path, raw_bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(staged)?;
    file.write_all(raw_bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(staged, file_path)
}

fn read_or_empty(file_path: &Path) -> io::Result<Vec<u8>> {
    match fs::read(file_path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        read => read,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::fs;
    use std::process;

    fn list(roots: &[&[u8]]) -> Vec<u8> {
        let mut roots_tag = ROOTS_TAG.to_vec();
        for root in roots {
            roots_tag.extend_from_slice(&(root.len() as u32).to_le_bytes());
            roots_tag.extend_from_slice(root);
        }
        roots_tag
    }

    fn base(marker: &str) -> PathBuf {
        let base = env::temp_dir().join(format!("velo-precompile-{marker}-{}", process::id()));
        let _ = fs::remove_dir_all(&base);
        base
    }

    #[test]
    fn a_read_only_scope_says_whether_a_shard_could_not_be_removed_or_merged_or_another_process_holds_it()
     {
        let scope = Path::new("cache-v06").join("blobs");
        let statistics = |unlink_failed, kept_shards, busy_shards| velo_pipeline::OpenStats {
            unlink_failed,
            kept_shards,
            busy_shards,
            ..Default::default()
        };
        let retained = read_only_scope(&scope, &statistics(false, 0, 0));
        let stuck = read_only_scope(&scope, &statistics(true, 1, 0));
        let unmerged = read_only_scope(&scope, &statistics(false, 1, 1));
        assert!(retained.contains("in use by another process"));
        assert!(!stuck.contains("another process"));
        assert!(stuck.contains("could not remove"));
        assert!(!unmerged.contains("another process"));
        assert!(!unmerged.contains("could not remove"));
        assert!(unmerged.contains("2 worker shards"));
        for said in [&retained, &stuck, &unmerged] {
            assert!(said.starts_with(&scope.display().to_string()));
        }
    }

    #[test]
    fn a_plan_makes_the_host_device_before_keying_its_records() {
        const CHILD: &str = "VELO_TEST_PRECOMPILE_PLAN_CHILD";
        const NAME: &str =
            "pipeline::precompile::tests::a_plan_makes_the_host_device_before_keying_its_records";
        if env::var_os(CHILD).is_some() {
            assert!(crate::host::host_if_initialized().is_none());
            assert_eq!(plan(true, Some(0)).map(|plan| plan.records.len()), Ok(0));
            assert!(crate::host::host_if_initialized().is_some());
            return;
        }
        let child = std::process::Command::new(env::current_exe().unwrap())
            .args(["--exact", NAME, "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&child.stderr)
        );
    }

    #[test]
    fn a_merge_reports_a_worker_shard_it_left_unmerged() {
        let scope = base("unmerged").join("blobs-x");
        let digest = super::super::blobs::open_scope(&scope)
            .unwrap()
            .scope_digest();
        let busy =
            velo_pipeline::PackfileShardWriter::create_tagged(&scope, "blobs", digest, "busy")
                .unwrap();
        assert_eq!(merge(&scope).unwrap().unmerged_shards, 1);
        busy.finish().unwrap();
        let merged = merge(&scope).unwrap();
        assert_eq!((merged.unmerged_shards, merged.merged_shards), (0, 1));
        let _ = fs::remove_dir_all(scope.parent().unwrap());
    }

    #[test]
    fn a_hold_is_refused_while_a_worker_shard_is_unmerged_and_taken_once_it_finishes() {
        let scope = base("held-unmerged").join("blobs-x");
        let digest = super::super::blobs::open_scope(&scope)
            .unwrap()
            .scope_digest();
        let busy =
            velo_pipeline::PackfileShardWriter::create_tagged(&scope, "blobs", digest, "busy")
                .unwrap();
        let rejected = hold_scope(&scope)
            .err()
            .expect("a hold beside a busy worker shard must be refused");
        assert!(rejected.contains("1 worker shards"), "{rejected}");
        assert!(!rejected.contains("another process"), "{rejected}");
        assert!(
            super::super::blobs::open_scope(&scope)
                .unwrap()
                .is_read_only()
        );
        busy.finish().unwrap();
        let retained = hold_scope(&scope).unwrap();
        assert!(!retained.store.is_read_only());
        assert!(
            super::super::blobs::open_scope(&scope)
                .unwrap()
                .is_read_only()
        );
        drop(retained);
        let _ = fs::remove_dir_all(scope.parent().unwrap());
    }

    #[test]
    fn compiled_counts_a_marker_only_for_this_identity_quad_need_and_stored_blobs() {
        use super::super::blobs::{made_marker, none_marker};
        let scope = base("compiled").join("blobs-x");
        let identity = [7u8; 32];
        let quads: HashSet<String> = ["q".to_owned()].into();
        let store = super::super::blobs::open_scope(&scope).unwrap();
        let inputs = recipe_digest([("vertex", [1u8; 32]), ("pixel", [2u8; 32])]);
        let records = |keys: &[&'static str]| -> Vec<(&'static str, [u8; 32])> {
            keys.iter()
                .map(|lookup_key| (*lookup_key, inputs))
                .collect()
        };
        assert_eq!(
            compiled_in(&store, &identity, &quads, &records(&["a", "b"])),
            [false, false]
        );
        let put_marker = |quad: bool, lookup_key: &str, payload: Vec<u8>| {
            let mut hasher = blake3::Hasher::new();
            hasher.update(b"velo-precompile-record-v4\0");
            hasher.update(&identity);
            hasher.update(&[u8::from(quad)]);
            hasher.update(&inputs);
            hasher.update(lookup_key.as_bytes());
            store.put(*hasher.finalize().as_bytes(), payload).unwrap();
        };
        store
            .put(*blake3::hash(b"blob-a").as_bytes(), b"a".to_vec())
            .unwrap();
        put_marker(false, "a", made_marker(["blob-a"]));
        put_marker(false, "c", none_marker().to_vec());
        put_marker(false, "q", made_marker(["blob-a"]));
        put_marker(false, "gone", made_marker(["blob-missing"]));
        assert_eq!(
            compiled_in(
                &store,
                &identity,
                &quads,
                &records(&["a", "b", "c", "q", "gone"])
            ),
            [true, false, true, false, false]
        );
        assert_eq!(
            compiled_in(&store, &[8u8; 32], &quads, &records(&["a", "c"])),
            [false, false]
        );
        let overridden = recipe_digest([("vertex", [1u8; 32]), ("pixel", [3u8; 32])]);
        assert_ne!(overridden, inputs);
        assert_eq!(
            compiled_in(
                &store,
                &identity,
                &quads,
                &[("a", overridden), ("c", inputs)]
            ),
            [false, true]
        );
        assert_ne!(
            recipe_digest([("pixel", [2u8; 32]), ("vertex", [1u8; 32])]),
            inputs
        );
        assert_ne!(
            recipe_digest([("vertexp", [1u8; 32]), ("ixel", [2u8; 32])]),
            inputs
        );
        drop(store);
        let _ = fs::remove_dir_all(scope.parent().unwrap());
    }

    #[test]
    fn a_made_marker_needs_every_blob_kept_and_a_failed_base_is_left_for_the_next_run() {
        use super::super::blobs::made_marker;
        let retained = |name: &str| (name.to_owned(), true);
        assert_eq!(marker_payload(Made::Nothing, &[]), None);
        assert_eq!(marker_payload(Made::Nothing, &[retained("a")]), None);
        assert_eq!(marker_payload(Made::Whole, &[]), None);
        assert_eq!(
            marker_payload(Made::Whole, &[retained("a"), ("b".to_owned(), false)]),
            None
        );
        assert_eq!(
            marker_payload(Made::Whole, &[retained("a"), retained("b")]),
            Some(made_marker(["a", "b"]))
        );
        assert_eq!(
            marker_payload(Made::WithoutQuadVariant, &[retained("a")]),
            None
        );
        assert_eq!(marker_payload(Made::WithoutQuadVariant, &[]), None);
    }

    #[test]
    fn an_unreadable_worker_root_list_is_an_error_and_leaves_the_main_list_alone() {
        let base = base("roots-unreadable");
        let (main, private) = (base.join("main"), base.join("private"));
        fs::create_dir_all(&main).unwrap();
        fs::create_dir_all(private.join(ROOTS_FILE)).unwrap();
        fs::write(main.join(ROOTS_FILE), list(&[b"a"])).unwrap();
        assert!(merge_roots(&private, &main).is_err());
        assert_eq!(fs::read(main.join(ROOTS_FILE)).unwrap(), list(&[b"a"]));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn concurrent_root_merges_keep_every_signature() {
        let base = base("roots-concurrent");
        let main = base.join("main");
        fs::create_dir_all(&main).unwrap();
        let privates: Vec<PathBuf> = (0..8u8)
            .map(|index| {
                let private = base.join(format!("w{index}"));
                fs::create_dir_all(&private).unwrap();
                fs::write(private.join(ROOTS_FILE), list(&[&[b'r', index]])).unwrap();
                private
            })
            .collect();
        for _ in 0..10 {
            let _ = fs::remove_file(main.join(ROOTS_FILE));
            std::thread::scope(|s| {
                for private in &privates {
                    s.spawn(|| merge_roots(private, &main).unwrap());
                }
            });
            let raw_bytes = fs::read(main.join(ROOTS_FILE)).unwrap();
            let (merged, _) = roots(&raw_bytes);
            let merged: HashSet<&[u8]> = merged.into_iter().collect();
            assert_eq!(merged.len(), 8);
        }
        let mut left: Vec<String> = fs::read_dir(&main)
            .unwrap()
            .map(|folder| folder.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, [ROOTS_FILE, ROOTS_LOCK]);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn merge_roots_appends_only_new_signatures_in_worker_order() {
        let base = env::temp_dir().join(format!("velo-precompile-roots-{}", process::id()));
        let (main, private) = (base.join("main"), base.join("private"));
        fs::create_dir_all(&main).unwrap();
        fs::create_dir_all(&private).unwrap();
        fs::write(main.join(ROOTS_FILE), list(&[b"a", b"b"])).unwrap();
        let mut theirs = list(&[b"a", b"b", b"c", b"a", b"d"]);
        theirs.extend_from_slice(&[9, 0, 0, 0, 1]);
        fs::write(private.join(ROOTS_FILE), theirs).unwrap();
        assert_eq!(merge_roots(&private, &main).unwrap(), 2);
        assert_eq!(
            fs::read(main.join(ROOTS_FILE)).unwrap(),
            list(&[b"a", b"b", b"c", b"d"])
        );
        assert_eq!(merge_roots(&private, &main).unwrap(), 0);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn done_marker_identity_distinguishes_hdr_from_sdr() {
        let build = [0x11; 32];
        let replace = [0x22; 32];
        let sdr = identity_from(&build, &replace, false);
        let header = identity_from(&build, &replace, true);
        assert_ne!(
            sdr, header,
            "HDR precompile markers must carry the HDR salt"
        );
        assert_eq!(sdr, identity_from(&build, &replace, false));
        assert_eq!(header, identity_from(&build, &replace, true));
    }
}
