//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator
//! that translated it (the BLAKE3 of its sources and settings, [`build`]),
//! and by the rules by hash that apply to the container's program
//! (`velo_shader::emit::rules_for`), so a changed translator never serves
//! an old translation, one that did not change keeps its translations
//! through a rebuild, and a rule by hash edited, added or removed translates
//! again only the programs it applies to. Entries go through
//! `velo-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use crate::hdr;
use crate::nvapi;
use crate::pipeline::cs_canon;
use crate::shader_replace;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use velo_pipeline::PackfileStore;
use velo_shader::TRANSLATOR_DIGEST;
use velo_shader::emit::DEFAULT_LOOP_LIMIT;
use velo_shader::emit::MAX_STATIC_SRVS_MAX;
use velo_shader::emit::MAX_STATIC_UAVS;
use velo_shader::emit::RrRaw;
use velo_shader::emit::RrRtBlend;
use velo_shader::emit::StaticView;
use velo_shader::emit::sites;

use velo_pipeline::cert::{Armed, Cert, CertError, CertLookup, CertManifestEntry, FLAG_QUAD_MASK};
use velo_pipeline::{Cache, CacheKey, Converter};
use velo_shader::emit::{HostShader, PromoCbv, StaticSampler, UserData};
use velo_shader::resource::RootIndexedView;
use velo_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static CERT_HITS: AtomicU64 = AtomicU64::new(0);

/// Sidecar file beside the shader cache listing pixel shader hashes learned from prior
/// AMD device removals (`velo_shader::emit::set_learned_no_live_quads`), one 16-hex hash per line.
const LEARNED_NO_LIVE_QUADS_FILE: &str = "no-live-quads-learned.txt";

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(folder: PathBuf) {
    let learned_path = folder.join(LEARNED_NO_LIVE_QUADS_FILE);
    let learned: Vec<u64> = fs::read_to_string(&learned_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|text_line| {
            let trimmed = text_line.trim();
            (trimmed.len() == 16)
                .then(|| u64::from_str_radix(trimmed, 16).ok())
                .flatten()
        })
        .collect();
    if !learned.is_empty() {
        tracing::info!(
            programs = %learned.iter().map(|h| format!("{h:016x}")).collect::<Vec<_>>().join(","),
            "shader translation: pixel programs an earlier run removed the device at leave at the kill (AMD, {LEARNED_NO_LIVE_QUADS_FILE})"
        );
    }
    velo_shader::emit::set_learned_no_live_quads(learned);
    let _ = CERT_DIR.set(folder.clone());
    match Cache::open(folder) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => {
            tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh")
        }
    }
}

/// Fails unless the shader cache keeps a packfile this process owns and writes, so every
/// translation it makes reaches the packfile a snapshot is exported from.
pub fn require_writable_packfile() -> Result<(), String> {
    writable_packfile(CACHE.get()).map(|_| ())
}

/// Writes a standalone copy of the shader cache's packfile into `dst`, holding every
/// translation made or queued so far.
pub fn export_packfile_snapshot(target: &Path) -> Result<(), String> {
    export_snapshot_of(CACHE.get(), target)
}

fn writable_packfile(cache: Option<&Cache>) -> Result<&std::sync::Arc<PackfileStore>, String> {
    let pack = cache
        .and_then(Cache::packfile)
        .ok_or("the shader cache keeps no packfile")?;
    if pack.is_read_only() {
        return Err(read_only_packfile(
            pack.root(),
            pack.open_stats().unlink_failed,
        ));
    }
    Ok(pack)
}

fn read_only_packfile(root: &Path, unlink_failed: bool) -> String {
    let reason = if unlink_failed {
        "kept a merged shard it could not remove, so it opened read-only"
    } else {
        "is held by another process"
    };
    format!(
        "the shader packfile in {} {reason}, so translations made here would not reach it",
        root.display()
    )
}

fn export_snapshot_of(cache: Option<&Cache>, target: &Path) -> Result<(), String> {
    writable_packfile(cache)?
        .export_snapshot_to(target)
        .map_err(|error| format!("{error:#}"))
}

fn program_flags(container: &[u8]) -> u8 {
    u8::from(velo_shader::emit::differs_by_diagnostics(container))
        | (u8::from(velo_shader::emit::learned_no_live_quads_takes(container)) << 1)
}

pub(crate) fn program_inputs(container: &[u8]) -> [u8; 32] {
    nvapi::qualify_rt_positions();
    let _ = cs_canon::cs_bank0();
    program_inputs_of(
        program_flags(container),
        &velo_shader::emit::rules_for(container),
        container,
    )
}

fn program_inputs_of(flag_bits: u8, rules: &[u8; 32], container: &[u8]) -> [u8; 32] {
    let mut digest = blake3::Hasher::new();
    digest.update(&[flag_bits]);
    digest.update(rules);
    digest.update(container);
    *digest.finalize().as_bytes()
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// Translations served by migrating an older build's entry through a `VICCERT1` certificate.
pub fn cert_hits() -> u64 {
    CERT_HITS.load(Ordering::Relaxed)
}

/// Bounded flush budget used on title shutdown so a stalled storage writer
/// never blocks `xgamesave::drain_on_exit()`.
pub const EXIT_FLUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Flushes queued translations in the shader packfile to disk (unbounded; for offline CLI tools).
pub fn flush() {
    let Some(cache) = CACHE.get() else { return };
    if let Err(error) = cache.flush() {
        tracing::warn!(%error, "shader cache: flush failed");
    }
    let (hits, misses) = counts();
    let cert_hits = cert_hits();
    tracing::info!(hits, misses, cert_hits, "shader cache: flushed");
}

/// Flushes queued translations in the shader packfile within `timeout`.
/// Returns `true` when all queued entries are persisted, or `false` on timeout/error.
pub fn flush_timeout(timeout: std::time::Duration) -> bool {
    let Some(cache) = CACHE.get() else {
        return true;
    };
    flush_cache_timeout(cache, timeout)
}

fn flush_cache_timeout(cache: &Cache, timeout: std::time::Duration) -> bool {
    let (hits, misses) = counts();
    let cert_hits = cert_hits();
    match cache.flush_timeout(timeout) {
        Ok(true) => {
            tracing::info!(hits, misses, cert_hits, "shader cache: flushed at exit");
            true
        }
        Ok(false) => {
            tracing::warn!(
                timeout_ms = timeout.as_millis() as u64,
                hits,
                misses,
                cert_hits,
                "shader cache: exit flush timed out; leaving remaining queued entries for next open"
            );
            false
        }
        Err(error) => {
            tracing::warn!(
                %error,
                hits,
                misses,
                cert_hits,
                "shader cache: exit flush failed"
            );
            false
        }
    }
}

const BUILD_DOMAIN: &[u8] = b"velo-shader-cache-build-v1";
const HOST_PROFILE_DOMAIN: &[u8] = b"velo-shader-cache-host-profile-v1";
const SELF_FORMAT_DOMAIN: &[u8] = b"velo-shader-cache-format-v1";
const CERT_FILE: &str = "translations.viccert";
const CERT_ENV: &str = "VELO_SHADER_CERT";
const QUAD_MASK_ID: &str = "shader-quad-mask.dxil";
const RR_STRIP_ID: &str = "shader-rr-strip.dxil";
pub(crate) const RR_RAW_ID: &str = "shader-rr-raw.dxil";

/// Explicit serialized record format version for [`encode`]/[`decode`] (`VSH4`,
/// converter version 4). Bump ONLY when the on-disk record encoding changes;
/// editing logs, comments, or helper code in `shader_cache.rs` must not re-key
/// cached translations.
pub const RECORD_FORMAT_VERSION: u32 = 4;

static CERT: OnceLock<Option<Armed>> = OnceLock::new();
static CERT_DIR: OnceLock<PathBuf> = OnceLock::new();

fn self_digest() -> [u8; 32] {
    self_digest_for(MAGIC, RECORD_FORMAT_VERSION)
}

fn self_digest_for(magic: &[u8; 4], format_version: u32) -> [u8; 32] {
    let mut digest = blake3::Hasher::new();
    digest.update(&(SELF_FORMAT_DOMAIN.len() as u64).to_le_bytes());
    digest.update(SELF_FORMAT_DOMAIN);
    digest.update(magic);
    digest.update(&format_version.to_le_bytes());
    *digest.finalize().as_bytes()
}

pub fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    let digest = BUILD.get_or_init(|| {
        // Resolve HDR join settings and device capabilities before capturing any host-dependent inputs.
        let _ = hdr::hdr_enabled();
        let _ = crate::host::host();
        nvapi::qualify_rt_positions();
        assert!(sites::host_rt_initialized());
        build_digest(&TRANSLATOR_DIGEST, &self_digest(), host_profile())
    });
    // Arm any matching translation certificate strictly AFTER `BUILD`, `HOST`, and `PROFILE`
    // initializers have all returned, so certificate discovery can never re-enter `OnceLock`.
    if CERT.get().is_none() && CERT_DIR.get().is_some() {
        let _ = arm_default_cert_with(digest, host_profile());
    }
    digest
}

fn build_digest(
    translator: &[u8; 32],
    self_digest: &[u8; 32],
    host_profile: &[u8; 32],
) -> [u8; 32] {
    let mut digest = blake3::Hasher::new();
    digest.update(&(BUILD_DOMAIN.len() as u64).to_le_bytes());
    digest.update(BUILD_DOMAIN);
    digest.update(translator);
    digest.update(self_digest);
    digest.update(host_profile);
    *digest.finalize().as_bytes()
}

pub fn host_profile() -> &'static [u8; 32] {
    static PROFILE: OnceLock<[u8; 32]> = OnceLock::new();
    PROFILE.get_or_init(|| {
        let limit = velo_shader::emit::loop_limit();
        if limit != DEFAULT_LOOP_LIMIT {
            tracing::info!(
                limit,
                "VELO_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut hash = blake3::Hasher::new();
        hash.update(&(HOST_PROFILE_DOMAIN.len() as u64).to_le_bytes());
        hash.update(HOST_PROFILE_DOMAIN);
        // Epoch-2 shader cache salt: separates native 16-bit MS/PS + bit-29..30 packed_shifts + Stage B/C blobs from Epoch-1/LC2.
        hash.update(b"epoch3-w32-d2s3s4-v2");
        let bank0 = cs_canon::cs_bank0();
        hash.update(&[
            u8::from(bank0.s23()),
            u8::from(bank0.single_root()),
            u8::from(velo_shader::emit::static_view_promo_enabled()),
            u8::from(velo_shader::emit::ps_space4_enabled()),
            u8::from(velo_shader::emit::native_blackwell_wave32()),
            velo_shader::emit::e3_gfx_uldc_ps_s2_cap(),
        ]);
        hash.update(&(velo_shader::emit::cs_space4_min_insts() as u64).to_le_bytes());
        hash.update(&limit.to_le_bytes());
        // So are the view heap's null slot (it differs by host GPU) and the
        // null slot that ends the title's slots there (it follows from the
        // host's own regions, `descriptor/host.rs`): a translation cached
        // with another clamp must not be served.
        crate::descriptor::host::probe_view_limit();
        hash.update(&velo_shader::emit::view_heap_limit().to_le_bytes());
        hash.update(&velo_shader::emit::view_title_limit().to_le_bytes());
        // And whether the host runs waves of 32 (wave64 programs are made
        // for them then): known once the host is made, as it is now.
        hash.update(&[u8::from(velo_shader::emit::host_uses_wave32())]);
        // And whether the host is NVIDIA's (USER_ZERO #2811), AMD's (max/min & RTZ f16),
        // or supports SM 6.2 native 16-bit shader ops.
        hash.update(&[
            u8::from(sites::nvapi_op98()),
            u8::from(sites::triangle_positions_6_10()),
            u8::from(velo_shader::emit::host_nvidia()),
            u8::from(velo_shader::emit::host_nvidia_windows()),
            u8::from(velo_shader::emit::host_blackwell()),
            u8::from(velo_shader::emit::host_is_amd()),
            u8::from(velo_shader::emit::host_native_16bit()),
            u8::from(velo_shader::emit::heap_first_lane()),
            u8::from(velo_shader::emit::bvh_fences_enabled()),
            u8::from(velo_shader::emit::coherent_views_enabled()),
        ]);
        // So are the switches a translation reads: without them here a
        // run with a translator switch set is served the translations an
        // earlier run of the same executable cached with the switch unset.
        hash_switches(&mut hash, |name| env::var_os(name));
        if let Some(digest) = velo_shader::emit::blackwell_reg_table_digest() {
            hash.update(b"VELO_BLACKWELL_REG_TABLE_DIGEST=");
            hash.update(&digest);
        }
        // Active `VELO_NO_LIVE_QUADS` selection for this host (None on NVIDIA when unset).
        if let Some(value) = velo_shader::emit::no_live_quads_key() {
            hash.update(b"VELO_NO_LIVE_QUADS=");
            hash.update(value.as_bytes());
            hash.update(&[0]);
        }
        if let Some(value) = env::var_os("VELO_CS_PROMO_CAP") {
            hash.update(b"VELO_CS_PROMO_CAP=");
            hash.update(value.as_encoded_bytes());
            hash.update(&[0]);
        }
        // And which clean-up passes ran over the translated code.
        hash.update(&velo_shader::emit::shader_opt().to_le_bytes());
        hash.update(&[u8::from(velo_shader::emit::sink_lca())]);
        // Epoch 2 cache salt + native 16-bit inter-stage IO isolation so stale
        // 32-bit PS blobs can never mix with 16-bit MS/PS blobs.
        hash.update(b"crown-epoch2-stageb-v1");
        hash.update(&velo_shader::emit::host_float_bits().to_le_bytes());
        hash.update(&[
            u8::from(velo_shader::emit::mesh_f16_intrinsic_sram_enabled()),
            u8::from(velo_shader::emit::mesh_fp16_io_enabled()),
            u8::from(velo_shader::emit::load_vectorize_align_enabled()),
            u8::from(velo_shader::emit::w5_e2_lds_preload_enabled()),
            u8::from(velo_shader::emit::rayquery_dead_lds_enabled()),
            u8::from(velo_shader::emit::w14_mesh_workgroup_fold_enabled()),
            u8::from(velo_shader::emit::w14_mesh_workgroup_fold_v2_enabled()),
            u8::from(velo_shader::emit::w14_finite_legacy_mul_enabled()),
        ]);
        *hash.finalize().as_bytes()
    })
}

/// Arms the translation certificate at `cert_path` for the records under `cache_dir`: a lookup it
/// lists for `current_build` and `host_profile_digest` is served from the older build's record
/// once that record's payload matches the certified hash. Returns the entries armed.
pub fn apply_cert_if_present(
    cache_folder: &Path,
    cert_path: &Path,
    current_build: &[u8; 32],
    host_profile_digest: &[u8; 32],
) -> usize {
    let armed =
        CERT.get_or_init(|| arm_cert(cache_folder, cert_path, current_build, host_profile_digest));
    armed.as_ref().map_or(0, Armed::len)
}

fn arm_cert(
    cache_folder: &Path,
    cert_path: &Path,
    current_build: &[u8; 32],
    host_profile_digest: &[u8; 32],
) -> Option<Armed> {
    if !cache_folder.is_dir() {
        return None;
    }
    let cert = match Cert::read(cert_path) {
        Ok(cert) => cert,
        Err(CertError::Io(_)) => return None,
        Err(e) => {
            tracing::warn!(path = %cert_path.display(), error = %e, "shader cache: translation certificate refused");
            return None;
        }
    };
    let armed = cert.arm(current_build, host_profile_digest);
    match &armed {
        Some(a) => {
            tracing::info!(path = %cert_path.display(), entries = a.len(), "shader cache: translation certificate armed")
        }
        None => {
            tracing::info!(path = %cert_path.display(), "shader cache: translation certificate is for another build or host")
        }
    }
    armed
}

fn default_cert_candidates(cache_folder: &Path) -> Vec<PathBuf> {
    let mut output = Vec::with_capacity(3);
    if let Some(explicit) = env::var_os(CERT_ENV)
        && !explicit.is_empty()
    {
        let path_buffer = PathBuf::from(explicit);
        if path_buffer.is_file() {
            output.push(path_buffer);
        }
    }
    if let Ok(executable) = env::current_exe()
        && let Some(parent) = executable.parent()
    {
        let beside = parent.join(CERT_FILE);
        if beside.is_file() && !output.contains(&beside) {
            output.push(beside);
        }
    }
    let in_cache = cache_folder.join(CERT_FILE);
    if in_cache.is_file() && !output.contains(&in_cache) {
        output.push(in_cache);
    }
    output
}

fn arm_first_matching_cert(
    cache_folder: &Path,
    candidates: &[PathBuf],
    current_build: &[u8; 32],
    host_profile_digest: &[u8; 32],
) -> Option<Armed> {
    candidates
        .iter()
        .find_map(|file_path| arm_cert(cache_folder, file_path, current_build, host_profile_digest))
}

/// Disables automatic certificate arming for this process (used by `velo shader-cert manifest`
/// so manifest generation always records genuine translations from the running binary).
pub fn suppress_cert_arming() {
    let _ = CERT.set(None);
}

fn arm_default_cert_with(current_build: &[u8; 32], profile: &[u8; 32]) -> usize {
    let Some(cache_folder) = CERT_DIR.get() else {
        return 0;
    };
    let candidates = default_cert_candidates(cache_folder);
    if candidates.is_empty() {
        let _ = CERT.set(None);
        return 0;
    }
    if candidates.len() == 1 {
        return apply_cert_if_present(cache_folder, &candidates[0], current_build, profile);
    }
    let armed = CERT
        .get_or_init(|| arm_first_matching_cert(cache_folder, &candidates, current_build, profile));
    armed.as_ref().map_or(0, Armed::len)
}

/// Arms the first matching `VICCERT2` certificate from default locations
/// (`VELO_SHADER_CERT`, beside the executable, or `<cache_dir>/translations.viccert`)
/// once the host device is initialized. Returns the number of armed entries.
pub fn arm_default_cert() -> usize {
    if CERT_DIR.get().is_none() {
        return 0;
    }
    // `build()` initializes `BUILD`, `HOST`, and `PROFILE`, then arms with ready-made digests.
    let current_build = build();
    let profile = host_profile();
    arm_default_cert_with(current_build, profile)
}

fn armed_cert() -> Option<&'static Armed> {
    if CERT.get().is_none() && CERT_DIR.get().is_some() {
        let _ = arm_default_cert();
    }
    CERT.get().and_then(Option::as_ref)
}

fn hash_switches(digest: &mut blake3::Hasher, variable: impl Fn(&str) -> Option<OsString>) {
    for (name, value) in velo_shader::switch_values(&variable) {
        digest.update(&(name.len() as u64).to_le_bytes());
        digest.update(name.as_bytes());
        digest.update(&(value.len() as u64).to_le_bytes());
        digest.update(&value);
    }
    let dense =
        velo_shader::emit::dense_user_data_in(variable("VELO_SHADER_DENSE_USER_DATA").as_deref());
    digest.update(b"VELO_SHADER_DENSE_USER_DATA=");
    digest.update(&[u8::from(dense)]);
}

fn rekeyed(
    armed: &Armed,
    converter: &dyn Converter,
    input: &[u8],
    lookup_key: &CacheKey,
    read: impl FnOnce(&CacheKey) -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    let (build, remainder) = input.split_first_chunk::<32>()?;
    let ([wave32, flag_bits], remainder) = remainder.split_first_chunk::<2>()?;
    let (rules, container) = remainder.split_first_chunk::<32>()?;
    if *build != armed.new_build {
        return None;
    }
    let quad = match converter.id() {
        "shader.dxil" => 0,
        QUAD_MASK_ID => FLAG_QUAD_MASK,
        _ => return None,
    };
    let entry = armed.find(&CertLookup {
        container_blake3: *blake3::hash(container).as_bytes(),
        wave32: *wave32,
        flags: *flag_bits | quad,
        rules_new: *rules,
    })?;
    let old_input = [
        &armed.old_build[..],
        &[*wave32, *flag_bits],
        &entry.rules_old[..],
        container,
    ]
    .concat();
    let old_key = CacheKey::new(converter, &old_input);
    let record = read(&old_key)?;
    let payload = checked_payload(&old_key, &record)?;
    (entry.certifies(payload) && decode(payload).is_some())
        .then(|| [&record_tag(lookup_key, payload).as_bytes()[..], payload].concat())
}

/// Exact record selected at translation time, including thread-local
/// translation settings already reflected in its key. Reading never translates.
pub(crate) struct CacheEntry {
    stored: Stored,
    key: CacheKey,
    len: usize,
}

enum Stored {
    Cache(Cache),
    #[cfg(test)]
    File(PathBuf),
}

impl CacheEntry {
    #[cfg(test)]
    pub(crate) fn test_damage(&self, with: Option<&[u8]>) {
        match (&self.stored, with) {
            (Stored::File(file_path), Some(raw_bytes)) => fs::write(file_path, raw_bytes).unwrap(),
            (Stored::File(file_path), None) => fs::remove_file(file_path).unwrap(),
            (Stored::Cache(cache), with) => {
                cache.remove(&self.key);
                match (with, cache.packfile()) {
                    (Some(raw_bytes), Some(pack)) => {
                        pack.put(*self.key.as_bytes(), raw_bytes.to_vec()).unwrap()
                    }
                    (Some(raw_bytes), None) => {
                        fs::write(cache.path_for(&self.key), raw_bytes).unwrap()
                    }
                    (None, _) => {}
                }
            }
        }
    }

    fn record(&self) -> Option<Vec<u8>> {
        match &self.stored {
            Stored::Cache(cache) => cache.get_bytes(&self.key),
            #[cfg(test)]
            Stored::File(file_path) => {
                use std::io::Read;
                let file = std::fs::File::open(file_path).ok()?;
                let mut record = Vec::with_capacity(self.len);
                file.take(self.len as u64 + 1)
                    .read_to_end(&mut record)
                    .ok()?;
                Some(record)
            }
        }
    }

    pub(crate) fn read_dxil(&self) -> Option<Vec<u8>> {
        let record = self.record()?;
        if record.len() != self.len {
            return None;
        }
        let payload = checked_payload(&self.key, &record)?;
        // VSH4 starts with its magic, stage, and a length-prefixed DXIL block.
        if !payload.starts_with(MAGIC) {
            return None;
        }
        let length = u32::from_le_bytes(payload.get(8..12)?.try_into().ok()?) as usize;
        Some(payload.get(12..)?.get(..length)?.to_vec())
    }

    pub(crate) fn payload_blake3(&self) -> Option<[u8; 32]> {
        let record = self.record()?;
        if record.len() != self.len {
            return None;
        }
        let payload = checked_payload(&self.key, &record)?;
        Some(*blake3::hash(payload).as_bytes())
    }

    #[cfg(test)]
    pub(crate) fn for_test(file_path: PathBuf, dxil: &[u8]) -> Self {
        let converter = Translate {
            id: "shed-test.dxil",
            translate: |_: &[u8]| -> Result<HostShader, String> { unreachable!() },
            ran: AtomicBool::new(false),
            certified: None,
        };
        let lookup_key = CacheKey::new(&converter, dxil);
        let mut payload = MAGIC.to_vec();
        payload.extend_from_slice(&0u32.to_le_bytes());
        payload.extend_from_slice(&(dxil.len() as u32).to_le_bytes());
        payload.extend_from_slice(dxil);
        let record = [&record_tag(&lookup_key, &payload).as_bytes()[..], &payload].concat();
        fs::write(&file_path, &record).unwrap();
        Self {
            stored: Stored::File(file_path),
            key: lookup_key,
            len: record.len(),
        }
    }
}

type Translation = (HostShader, Option<CacheEntry>);

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8]) -> Result<Translation, String> {
    let translate = |raw_bytes: &[u8]| {
        velo_shader::emit::translate(raw_bytes).map_err(|error| error.to_string())
    };
    translation(
        container,
        "shader.dxil",
        || velo_shader::emit::rules_for(container),
        translate,
    )
}

/// The quad mask variant of a pixel program's translation
/// (`velo_shader::emit::translate_quad_masked`), from the cache when there
/// is one: an entry of its own, beside the program's translation.
pub(crate) fn host_shader_quad_masked(container: &[u8]) -> Result<Translation, String> {
    let translate = |raw_bytes: &[u8]| {
        velo_shader::emit::translate_quad_masked(raw_bytes).map_err(|error| error.to_string())
    };
    translation(
        container,
        "shader-quad-mask.dxil",
        || velo_shader::emit::rules_for(container),
        translate,
    )
}

pub(crate) fn host_shader_rr_stripped(
    container: &[u8],
    blend: RrRtBlend,
) -> Result<Translation, String> {
    let translate = move |raw_bytes: &[u8]| {
        velo_shader::emit::translate_rr_stripped(raw_bytes, blend)
            .map_err(|error| error.to_string())
    };
    translation(
        container,
        RR_STRIP_ID,
        || velo_shader::emit::rules_for_rr_stripped(container, blend),
        translate,
    )
}

/// Translates (or reads from the shader cache) `container` and produces its exact
/// `VICMAN1` manifest entry for deterministic `VICCERT1` certificate generation.
pub fn manifest_entry(container: &[u8], quad_mask: bool) -> Result<CertManifestEntry, String> {
    let (shader, record) = if quad_mask {
        host_shader_quad_masked(container)?
    } else {
        host_shader(container)?
    };
    let translated_blake3 = record
        .as_ref()
        .and_then(CacheEntry::payload_blake3)
        .unwrap_or_else(|| *blake3::hash(&encode(&shader)).as_bytes());
    let flag_bits = program_flags(container) | if quad_mask { FLAG_QUAD_MASK } else { 0 };
    Ok(CertManifestEntry {
        container_blake3: *blake3::hash(container).as_bytes(),
        wave32: u8::from(velo_shader::emit::host_uses_wave32()),
        flags: flag_bits,
        rules: velo_shader::emit::rules_for(container),
        translated_blake3,
    })
}

/// The raw-reflections sibling of one of the five ray-generation programs, from the cache when there is one:
/// an entry of its own under [`RR_RAW_ID`], and for the cull one per keep mask.
pub(crate) fn host_shader_rr_raw(container: &[u8], rr_raw: RrRaw) -> Result<Translation, String> {
    let translate = move |raw_bytes: &[u8]| {
        velo_shader::emit::translate_rr_raw(raw_bytes, rr_raw).map_err(|error| error.to_string())
    };
    translation(
        container,
        RR_RAW_ID,
        || velo_shader::emit::rules_for_rr_raw(container, rr_raw),
        translate,
    )
}

fn translation(
    container: &[u8],
    contents: &'static str,
    rules: impl FnOnce() -> [u8; 32],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<Translation, String> {
    nvapi::qualify_rt_positions();
    match CACHE.get() {
        Some(cache) => cached(
            cache,
            contents,
            build(),
            velo_shader::emit::host_uses_wave32(),
            program_flags(container),
            &rules(),
            container,
            translate,
            &armed_cert,
        ),
        None => translate(container).map(|shader| (shader, None)),
    }
}

/// The cache entry's converter: the build, host wave mode, diagnostics mark,
/// rules and container in ([`KEYED`] bytes before the container), the encoded
/// translation out. `ran` tells a miss from a hit.
struct Translate<'c, F> {
    /// The converter's name: the translation or its quad mask variant.
    id: &'static str,
    translate: F,
    ran: AtomicBool,
    certified: Option<Certified<'c>>,
}

#[derive(Clone, Copy)]
struct Certified<'c> {
    cache: &'c Cache,
    armed: &'c (dyn Fn() -> Option<&'static Armed> + Sync),
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<'_, F> {
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        RECORD_FORMAT_VERSION
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        let lookup_key = CacheKey::new(self, input);
        let certified = self.certified.and_then(|certified| {
            let armed = (certified.armed)()?;
            rekeyed(armed, self, input, &lookup_key, |previous| {
                certified.cache.get_bytes(previous)
            })
        });
        if let Some(record) = certified {
            CERT_HITS.fetch_add(1, Ordering::Relaxed);
            return Ok(record);
        }
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[KEYED..]).map_err(anyhow::Error::msg)?;
        let _zone = velo_tracy::zone!("shader cache: encode");
        Ok(seal(&lookup_key, &shader))
    }
}

/// The key's bytes before the container: the build, the host wave mode, the
/// diagnostics mark and the rules.
const KEYED: usize = 32 + 1 + 1 + 32;

/// `diagnostics`: whether this build's translation of the container is one a
/// build without the diagnostics feature does not make
/// (`velo_shader::emit::differs_by_diagnostics`). Only those entries are
/// kept apart: every other translation is the same in both builds, which
/// share them. `rules`: the digest of the rules by hash that apply to the
/// container's program (`velo_shader::emit::rules_for`).
fn cached(
    cache: &Cache,
    contents: &'static str,
    build: &[u8; 32],
    wave32: bool,
    program_flags: u8,
    rules: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
    armed: &(dyn Fn() -> Option<&'static Armed> + Sync),
) -> Result<Translation, String> {
    let single_root = velo_shader::emit::cs_single_root_enabled();
    let graphics_title = velo_shader::emit::gfx_static_sampler_root_enabled();
    let input = [
        &build[..],
        &[u8::from(wave32)],
        &[program_flags],
        &rules[..],
        container,
    ]
    .concat();
    debug_assert_eq!(input.len(), KEYED + container.len());
    let converter = Translate {
        id: contents,
        translate,
        ran: AtomicBool::new(false),
        certified: Some(Certified { cache, armed }),
    };
    let key = CacheKey::new(&converter, &input);
    for _ in 0..2 {
        let record = cache
            .get_or_convert_bytes(&converter, &input)
            .map_err(|error| format!("{error:#}"))?;
        let read = {
            let _zone = velo_tracy::zone!("shader cache: read");
            unseal(&key, &record)
                .filter(|shader| numbered_for_lookup(shader, single_root, graphics_title))
        };
        if let Some(shader) = read {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(key = %key.to_hex(), "shader cache: {what}");
            let entry = CacheEntry {
                stored: Stored::Cache(cache.clone()),
                key,
                len: record.len(),
            };
            return Ok((shader, Some(entry)));
        }
        tracing::debug!(key = %key.to_hex(), "shader cache: entry unreadable, translated again");
        cache.remove(&key);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container).map(|shader| (shader, None))
}

fn numbered_for_lookup(shader: &HostShader, single_root: bool, graphics_title: bool) -> bool {
    let title_samplers = if shader.stage == HwStage::Cs {
        single_root
    } else {
        graphics_title
    };
    let title_numbers_apply = shader
        .static_samplers
        .iter()
        .all(|static_sampler| static_sampler.title_index().is_some());
    if shader.global_sampler_regs {
        title_samplers
    } else {
        !title_samplers || shader.static_samplers.is_empty() || !title_numbers_apply
    }
}

fn numbered_as_its_dxil(shader: &HostShader) -> bool {
    let expected = shader
        .declared_samplers()
        .into_iter()
        .map(|(register, _)| register);
    shader_replace::sampler_registers(&shader.dxil).is_some_and(|declared| expected.eq(declared))
}

const RECORD_TAG_DOMAIN: &[u8] = b"velo-shader-cache-record-v1";

fn record_tag(lookup_key: &CacheKey, payload: &[u8]) -> blake3::Hash {
    let mut digest = blake3::Hasher::new();
    digest.update(&(RECORD_TAG_DOMAIN.len() as u64).to_le_bytes());
    digest.update(RECORD_TAG_DOMAIN);
    let hex = lookup_key.to_hex();
    digest.update(&(hex.len() as u64).to_le_bytes());
    digest.update(hex.as_bytes());
    digest.update(&(payload.len() as u64).to_le_bytes());
    digest.update(payload);
    digest.finalize()
}

fn seal(lookup_key: &CacheKey, shader: &HostShader) -> Vec<u8> {
    let payload = encode(shader);
    [&record_tag(lookup_key, &payload).as_bytes()[..], &payload].concat()
}

fn checked_payload<'a>(lookup_key: &CacheKey, record: &'a [u8]) -> Option<&'a [u8]> {
    let (marker, payload) = record.split_first_chunk::<{ blake3::OUT_LEN }>()?;
    (record_tag(lookup_key, payload) == *marker).then_some(payload)
}

fn unseal(lookup_key: &CacheKey, record: &[u8]) -> Option<HostShader> {
    decode(checked_payload(lookup_key, record)?)
}

const MAGIC: &[u8; 4] = b"VSH4";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(root_type: RootType) -> u32 {
    match root_type {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(another) => 6 + another,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists.
fn encode(host_shader: &HostShader) -> Vec<u8> {
    let mut magic = MAGIC.to_vec();
    let data_word = |raw_bytes: &mut Vec<u8>, number: u32| raw_bytes.extend(number.to_le_bytes());
    let stage = STAGES
        .iter()
        .position(|&this_stage| this_stage == host_shader.stage)
        .unwrap_or(0) as u32;
    data_word(&mut magic, stage);
    data_word(&mut magic, host_shader.dxil.len() as u32);
    magic.extend(&host_shader.dxil);
    data_word(&mut magic, host_shader.user_data.len() as u32);
    for item in &host_shader.user_data {
        for this_item in [
            item.index,
            u32::from(item.slot),
            root_code(item.root),
            item.dword,
            item.sparse,
        ] {
            data_word(&mut magic, this_item);
        }
    }
    data_word(&mut magic, host_shader.samplers.len() as u32);
    for sampler in &host_shader.samplers {
        for &item in sampler {
            data_word(&mut magic, item);
        }
    }
    data_word(&mut magic, host_shader.static_samplers.len() as u32);
    for static_sampler in &host_shader.static_samplers {
        let [u, v, w] = static_sampler.address;
        let data_words = [
            static_sampler.filter,
            u,
            v,
            w,
            static_sampler.mip_lod_bias.to_bits(),
            static_sampler.max_anisotropy,
            static_sampler.comparison,
            static_sampler.border,
            static_sampler.min_lod.to_bits(),
            static_sampler.max_lod.to_bits(),
        ];
        for this_word in data_words {
            data_word(&mut magic, this_word);
        }
    }
    for slots in [
        &host_shader.root_cbvs,
        &host_shader.root_srvs,
        &host_shader.root_uavs,
    ] {
        data_word(&mut magic, slots.len() as u32);
        magic.extend(slots);
    }
    data_word(&mut magic, host_shader.root_indexed_views.len() as u32);
    for resource_view in &host_shader.root_indexed_views {
        for value in [
            u32::from(resource_view.table_slot),
            u32::from(resource_view.constant_slot),
            resource_view.constant_dword,
            resource_view.byte_offset,
            u32::from(resource_view.shift),
        ] {
            data_word(&mut magic, value);
        }
    }
    data_word(&mut magic, host_shader.half_views.len() as u32);
    for &(slot, dword) in &host_shader.half_views {
        data_word(&mut magic, u32::from(slot));
        data_word(&mut magic, dword);
    }
    data_word(&mut magic, host_shader.half_accesses);
    for lds_meeting in host_shader.lds_meetings {
        data_word(&mut magic, lds_meeting);
    }
    data_word(&mut magic, host_shader.constant_reads.len() as u32);
    for &(slot, dword, finish, computed) in &host_shader.constant_reads {
        for value in [u32::from(slot), dword, finish, computed] {
            data_word(&mut magic, value);
        }
    }
    data_word(&mut magic, host_shader.slot_views.len() as u32);
    for &(slot, record) in &host_shader.slot_views {
        data_word(&mut magic, u32::from(slot));
        data_word(&mut magic, record);
    }
    data_word(&mut magic, host_shader.flat_tables.len() as u32);
    for &(slot, minimum_entries) in &host_shader.flat_tables {
        data_word(&mut magic, u32::from(slot));
        data_word(&mut magic, minimum_entries);
    }
    data_word(&mut magic, host_shader.promo_cbvs.len() as u32);
    for promo_cbv in &host_shader.promo_cbvs {
        data_word(&mut magic, u32::from(promo_cbv.reg));
        data_word(&mut magic, u32::from(promo_cbv.table_slot));
        data_word(&mut magic, u32::from(promo_cbv.entry_idx));
        data_word(&mut magic, promo_cbv.max_bytes);
    }
    data_word(&mut magic, host_shader.static_views.len() as u32);
    for static_view in &host_shader.static_views {
        data_word(&mut magic, u32::from(static_view.reg));
        data_word(&mut magic, u32::from(static_view.table_slot));
        data_word(&mut magic, u32::from(static_view.entry_idx));
        data_word(&mut magic, u32::from(static_view.uav));
        data_word(&mut magic, u32::from(static_view.shape));
        data_word(&mut magic, u32::from(static_view.comp_ty));
        data_word(&mut magic, u32::from(static_view.comp_count));
    }
    data_word(&mut magic, u32::from(host_shader.global_sampler_regs));
    let stores = &host_shader.store_provenance;
    data_word(&mut magic, u32::from(stores.store_flags));
    data_word(&mut magic, u32::from(stores.accesses_resources));
    data_word(&mut magic, stores.written_table_uavs.len() as u32);
    for &(slot, displacement, category) in &stores.written_table_uavs {
        data_word(&mut magic, u32::from(slot));
        data_word(&mut magic, displacement);
        data_word(&mut magic, category as u32);
    }
    magic
}

fn decode(raw_bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, number: usize) -> Option<&'a [u8]> {
            let (head, remainder) = self.0.split_at_checked(number)?;
            self.0 = remainder;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(raw_bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
            sparse: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&item| item < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((
            u8::try_from(r.word()?).ok()?,
            r.word()?,
            r.word()?,
            r.word()?,
        ));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut flat_tables = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        flat_tables.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut promo_cbvs = Vec::with_capacity(n.min(16));
    for _ in 0..n {
        promo_cbvs.push(PromoCbv {
            reg: u8::try_from(r.word()?).ok()?,
            table_slot: u8::try_from(r.word()?).ok()?,
            entry_idx: u16::try_from(r.word()?).ok()?,
            max_bytes: r.word()?,
        });
    }
    let n = r.word()? as usize;
    if n > MAX_STATIC_SRVS_MAX + MAX_STATIC_UAVS {
        return None;
    }
    let mut static_views = Vec::with_capacity(n);
    let mut seen_srv = 0u64;
    let mut seen_uav = 0u64;
    for _ in 0..n {
        let register = u8::try_from(r.word()?).ok()?;
        let table_slot = u8::try_from(r.word()?).ok()?;
        let entry_index = u16::try_from(r.word()?).ok()?;
        let uav = match r.word()? {
            0 => false,
            1 => true,
            _ => return None,
        };
        let limit = if uav {
            MAX_STATIC_UAVS
        } else {
            MAX_STATIC_SRVS_MAX
        };
        if usize::from(register) >= limit {
            return None;
        }
        let visited = if uav { &mut seen_uav } else { &mut seen_srv };
        let bit = 1u64 << register;
        if *visited & bit != 0 {
            return None;
        }
        *visited |= bit;
        static_views.push(StaticView {
            reg: register,
            table_slot,
            entry_idx: entry_index,
            uav,
            shape: u8::try_from(r.word()?).ok()?,
            comp_ty: u8::try_from(r.word()?).ok()?,
            comp_count: u8::try_from(r.word()?).ok()?,
        });
    }
    let global_sampler_registers = match r.word()? {
        0 => false,
        1 if static_samplers
            .iter()
            .all(|static_sampler| static_sampler.title_index().is_some()) =>
        {
            true
        }
        _ => return None,
    };
    use velo_shader::emit::{StoreKind, StoreProvenance};
    let store_flags = u16::try_from(r.word()?)
        .ok()
        .filter(|item| item & !StoreProvenance::ALL_FLAGS == 0)?;
    let accesses_resources = match r.word()? {
        0 if store_flags == 0 => false,
        1 => true,
        _ => return None,
    };
    let n = r.word()? as usize;
    let mut written_table_uavs = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        let slot = u8::try_from(r.word()?).ok()?;
        let displacement = r.word()?;
        let (category, flag) = match r.word()? {
            0 => (StoreKind::Buffer, StoreProvenance::STORES_FIXED_TABLE_BUF),
            1 => (StoreKind::Image, StoreProvenance::STORES_FIXED_TABLE_IMG),
            _ => return None,
        };
        let place = (slot, displacement, category);
        if store_flags & flag == 0
            || written_table_uavs
                .last()
                .is_some_and(|latest| *latest >= place)
        {
            return None;
        }
        written_table_uavs.push(place);
    }
    let shader = HostShader {
        store_provenance: StoreProvenance {
            store_flags,
            accesses_resources,
            written_table_uavs,
        },
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        global_sampler_regs: global_sampler_registers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        half_views,
        half_accesses,
        lds_meetings,
        constant_reads,
        slot_views,
        flat_tables,
        promo_cbvs,
        static_views,
    };
    (r.0.is_empty() && numbered_as_its_dxil(&shader)).then_some(shader)
}

#[cfg(test)]
#[path = "../../velo-shader/tests/page_boundaries/dispatch.rs"]
mod page_boundary;

#[cfg(test)]
#[test]
#[ignore = "requires D3D12 with shader model 6.6"]
fn page_boundary_shader_cache_replays_dispatch() {
    use velo_shader::emit::{self, host::Host};

    let host = Host::new().expect("D3D12 host");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let folder = env::temp_dir().join(format!(
        "velo-shader-boundary-{}-{unique}",
        std::process::id()
    ));
    let cache = Cache::open(&folder).expect("create empty shader cache");
    let lookup =
        |cache: &Cache, container: &[u8], translate: fn(&[u8]) -> Result<HostShader, String>| {
            let build = build();
            cached(
                cache,
                "shader.dxil",
                build,
                emit::host_uses_wave32(),
                u8::from(emit::differs_by_diagnostics(container)),
                &emit::rules_for(container),
                container,
                translate,
                &armed_cert,
            )
            .expect("load shader translation")
            .0
        };

    let earlier = counts();
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |raw_bytes| {
            emit::translate(raw_bytes).map_err(|error| error.to_string())
        })
    });
    assert_eq!(
        counts(),
        (earlier.0, earlier.1 + 1),
        "cold dispatch must translate"
    );

    let cache = Cache::open(&folder).expect("reopen populated shader cache");
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |_| {
            panic!("disk cache did not serve the translation")
        })
    });
    assert_eq!(
        counts(),
        (earlier.0 + 1, earlier.1 + 1),
        "warm dispatch must load from disk"
    );
    fs::remove_dir_all(folder).expect("remove test shader cache");
}

#[cfg(test)]
#[test]
#[ignore = "requires a real D3D12 device with Shader Model 6.6"]
fn d3d12_shed_dxil_recreates_pso_and_matches_dispatch() {
    use velo_shader::emit::host::Host;
    const CHILD: &str = "VELO_TEST_SHED_DXIL_CHILD";
    if env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "shader_cache::d3d12_shed_dxil_recreates_pso_and_matches_dispatch",
                "--include-ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("VELO_SHED_DXIL", "1")
            .env_remove("VELO_WARP")
            .env("VELO_SHADER_REPLACE", "0")
            .status()
            .unwrap();
        assert!(status.success(), "D3D12 shed child exited with {status}");
        return;
    }
    shader_replace::open().expect("init shader_replace");
    let host = Host::new().expect("D3D12 hardware host");
    let file_path = env::temp_dir().join(format!("velo-d3d12-shed-{}", std::process::id()));
    use_shader_cache(file_path.clone());
    let container = page_boundary::boundary_shader(page_boundary::Operation::GlobalLoad, 2, true);
    crate::pipeline::shed_tests::check_recreated_pipelines(&container, |shader| {
        page_boundary::resident_boundary_load(&host, |guest| {
            assert_eq!(guest, container);
            shader
        });
    });
    fs::remove_dir_all(file_path).unwrap();
}

#[cfg(test)]
pub(crate) fn title_numbered(stage: HwStage) -> HostShader {
    HostShader {
        stage,
        dxil: Vec::new(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: StaticSampler::title().take(1).collect(),
        global_sampler_regs: true,
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        store_provenance: Default::default(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0; 2],
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        flat_tables: Vec::new(),
        promo_cbvs: Vec::new(),
        static_views: Vec::new(),
    }
}

#[cfg(test)]
#[test]
fn store_provenance_survives_cache_round_trip_and_vsh3_is_rejected() {
    use velo_shader::emit::{StoreKind, StoreProvenance as Stores};

    let console = include_bytes!("../../velo-shader/tests/mesh-fp16-io/ps-fp16-pack2.bin");
    let mut shader = velo_shader::emit::translate(console).expect("cache test shader translates");
    shader.store_provenance = Stores {
        store_flags: Stores::STORES_FIXED_TABLE_BUF
            | Stores::STORES_FIXED_TABLE_IMG
            | Stores::HAS_ATOMICS,
        accesses_resources: true,
        written_table_uavs: vec![(3, 8, StoreKind::Buffer), (3, 16, StoreKind::Image)],
    };
    shader.static_views = vec![
        StaticView {
            reg: 0,
            table_slot: 0,
            entry_idx: 4,
            uav: false,
            shape: 2,
            comp_ty: 9,
            comp_count: 4,
        },
        StaticView {
            reg: 0,
            table_slot: 1,
            entry_idx: 7,
            uav: true,
            shape: 11,
            comp_ty: 0,
            comp_count: 0,
        },
    ];
    let mut encoded = encode(&shader);
    let decoded = decode(&encoded).unwrap();
    assert_eq!(decoded.store_provenance, shader.store_provenance);
    assert_eq!(decoded.static_views, shader.static_views);
    encoded[..4].copy_from_slice(b"VSH0");
    assert!(decode(&encoded).is_none());
}

#[cfg(test)]
#[test]
fn title_numbered_lookups_follow_the_stage_root_switch() {
    let ps = title_numbered(HwStage::Ps);
    assert!(numbered_for_lookup(&ps, false, true));
    assert!(!numbered_for_lookup(&ps, true, false));
    let cs = title_numbered(HwStage::Cs);
    assert!(numbered_for_lookup(&cs, true, false));
    assert!(!numbered_for_lookup(&cs, false, true));
}

#[cfg(test)]
mod cert_tests {
    use super::*;
    use velo_pipeline::cert::CertEntry;

    const OLD: [u8; 32] = [1; 32];
    const NEW: [u8; 32] = [2; 32];
    const PROFILE: [u8; 32] = [3; 32];
    const RULES_OLD: [u8; 32] = [4; 32];
    const RULES_NEW: [u8; 32] = [5; 32];
    const CONTAINER: &[u8] = b"a console shader container";
    const TRANSLATED: &[u8] =
        include_bytes!("../../velo-shader/tests/mesh-fp16-io/ps-fp16-pack2.bin");

    fn payload() -> &'static [u8] {
        static PAYLOAD: OnceLock<Vec<u8>> = OnceLock::new();
        PAYLOAD.get_or_init(|| {
            encode(&velo_shader::emit::translate(TRANSLATED).expect("the fixture translates"))
        })
    }

    fn vsh2() -> Vec<u8> {
        let mut older = payload().to_vec();
        older[..4].copy_from_slice(b"VSH2");
        older
    }

    type Never = fn(&[u8]) -> Result<HostShader, String>;

    fn converter(contents: &'static str) -> Translate<'static, Never> {
        Translate {
            id: contents,
            translate: |_| unreachable!("a certified lookup never translates"),
            ran: AtomicBool::new(false),
            certified: None,
        }
    }

    fn input(build: &[u8; 32], flag_bits: u8, rules: &[u8; 32]) -> Vec<u8> {
        [&build[..], &[1, flag_bits], &rules[..], CONTAINER].concat()
    }

    fn cert(translated: &[u8], flag_bits: u8) -> Cert {
        Cert {
            old_build: OLD,
            new_build: NEW,
            host_profile_digest: PROFILE,
            entries: vec![CertEntry {
                container_blake3: *blake3::hash(CONTAINER).as_bytes(),
                wave32: 1,
                flags: flag_bits,
                rules_old: RULES_OLD,
                rules_new: RULES_NEW,
                translated_blake3: *blake3::hash(translated).as_bytes(),
            }],
        }
    }

    fn old_record(c: &dyn Converter, flag_bits: u8) -> (CacheKey, Vec<u8>) {
        old_record_of(c, flag_bits, payload())
    }

    fn old_record_of(c: &dyn Converter, flag_bits: u8, payload: &[u8]) -> (CacheKey, Vec<u8>) {
        let lookup_key = CacheKey::new(c, &input(&OLD, flag_bits, &RULES_OLD));
        (
            lookup_key,
            [&record_tag(&lookup_key, payload).as_bytes()[..], payload].concat(),
        )
    }

    fn rekey(
        c: &dyn Converter,
        armed: &Armed,
        new_input: &[u8],
        stored: (CacheKey, Vec<u8>),
    ) -> Option<Vec<u8>> {
        let lookup_key = CacheKey::new(c, new_input);
        rekeyed(armed, c, new_input, &lookup_key, |k| {
            (*k == stored.0).then(|| stored.1.clone())
        })
    }

    #[test]
    fn a_certified_lookup_is_served_from_the_older_record_sealed_under_its_new_key() {
        let converter_result = converter("shader.dxil");
        let armed = cert(payload(), 0).arm(&NEW, &PROFILE).unwrap();
        let new_input = input(&NEW, 0, &RULES_NEW);
        let stored = old_record(&converter_result, 0);
        let old_key = stored.0;
        let record =
            rekey(&converter_result, &armed, &new_input, stored).expect("certified re-key");
        let new_key = CacheKey::new(&converter_result, &new_input);
        assert_eq!(checked_payload(&new_key, &record), Some(payload()));
        assert_eq!(checked_payload(&old_key, &record), None);
    }

    #[test]
    fn a_lookup_the_certificate_does_not_vouch_for_is_translated() {
        let converter_result = converter("shader.dxil");
        let new_input = input(&NEW, 0, &RULES_NEW);
        let other_payload = cert(b"another translation", 0).arm(&NEW, &PROFILE).unwrap();
        assert_eq!(
            rekey(
                &converter_result,
                &other_payload,
                &new_input,
                old_record(&converter_result, 0)
            ),
            None
        );
        let armed = cert(payload(), 0).arm(&NEW, &PROFILE).unwrap();
        let (lookup_key, mut tampered) = old_record(&converter_result, 0);
        *tampered.last_mut().unwrap() ^= 1;
        assert_eq!(
            rekey(
                &converter_result,
                &armed,
                &new_input,
                (lookup_key, tampered)
            ),
            None
        );
        let (_, record) = old_record(&converter_result, 0);
        assert_eq!(
            rekey(
                &converter_result,
                &armed,
                &new_input,
                (CacheKey::new(&converter_result, b"elsewhere"), record)
            ),
            None
        );
        assert_eq!(
            rekey(
                &converter_result,
                &armed,
                &input(&OLD, 0, &RULES_NEW),
                old_record(&converter_result, 0)
            ),
            None
        );
        assert_eq!(
            rekey(
                &converter_result,
                &armed,
                &input(&NEW, 0, &RULES_OLD),
                old_record(&converter_result, 0)
            ),
            None
        );
        assert_eq!(
            rekey(
                &converter_result,
                &armed,
                &input(&NEW, 1, &RULES_NEW),
                old_record(&converter_result, 1)
            ),
            None
        );
        assert_eq!(
            rekey(
                &converter_result,
                &armed,
                &new_input[..40],
                old_record(&converter_result, 0)
            ),
            None
        );
    }

    #[test]
    fn a_certified_record_of_the_older_vsh2_format_is_never_resealed() {
        let converter_result = converter("shader.dxil");
        let new_input = input(&NEW, 0, &RULES_NEW);
        let older = vsh2();
        let vouched = cert(&older, 0).arm(&NEW, &PROFILE).unwrap();
        assert_eq!(
            rekey(
                &converter_result,
                &vouched,
                &new_input,
                old_record_of(&converter_result, 0, &older)
            ),
            None
        );
        let current = cert(payload(), 0).arm(&NEW, &PROFILE).unwrap();
        assert!(
            rekey(
                &converter_result,
                &current,
                &new_input,
                old_record_of(&converter_result, 0, payload())
            )
            .is_some()
        );
    }

    #[test]
    fn the_quad_mask_variant_needs_an_entry_of_its_own() {
        let quad = converter(QUAD_MASK_ID);
        let new_input = input(&NEW, 0, &RULES_NEW);
        let plain = cert(payload(), 0).arm(&NEW, &PROFILE).unwrap();
        assert_eq!(rekey(&quad, &plain, &new_input, old_record(&quad, 0)), None);
        let masked = cert(payload(), FLAG_QUAD_MASK).arm(&NEW, &PROFILE).unwrap();
        assert!(rekey(&quad, &masked, &new_input, old_record(&quad, 0)).is_some());
        let converter_result = converter("shader.dxil");
        assert_eq!(
            rekey(
                &converter_result,
                &masked,
                &new_input,
                old_record(&converter_result, 0)
            ),
            None
        );
    }

    #[test]
    fn a_certificate_arms_only_for_its_build_and_host_profile() {
        let folder = std::env::temp_dir().join(format!(
            "velo-viccert-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&folder).unwrap();
        let file_path = folder.join(CERT_FILE);
        std::fs::write(&file_path, cert(payload(), 0).encode()).unwrap();
        assert_eq!(
            arm_cert(&folder, &file_path, &NEW, &PROFILE).map(|item| item.len()),
            Some(1)
        );
        assert!(arm_cert(&folder, &file_path, &NEW, &[9; 32]).is_none());
        assert!(arm_cert(&folder, &file_path, &OLD, &PROFILE).is_none());
        assert!(arm_cert(&folder.join("missing"), &file_path, &NEW, &PROFILE).is_none());
        assert!(arm_cert(&folder, &folder.join("absent.viccert"), &NEW, &PROFILE).is_none());
        let mut corrupt = cert(payload(), 0).encode();
        corrupt[0] ^= 1;
        std::fs::write(&file_path, corrupt).unwrap();
        assert!(arm_cert(&folder, &file_path, &NEW, &PROFILE).is_none());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_lookup_already_cached_under_its_new_key_never_reaches_the_certificate() {
        for packed in [false, true] {
            let folder = std::env::temp_dir()
                .join(format!("velo-viccert-hit-{}-{packed}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            let cache = Cache::open_with_packfile(&folder, packed).unwrap();
            fn never_translates(_: &[u8]) -> Result<HostShader, String> {
                unreachable!("a cached lookup never translates")
            }
            let consulted =
                || -> Option<&'static Armed> { panic!("the certificate was consulted") };
            let this_translate = Translate {
                id: "shader.dxil",
                translate: never_translates as Never,
                ran: AtomicBool::new(false),
                certified: Some(Certified {
                    cache: &cache,
                    armed: &consulted,
                }),
            };
            let new_input = input(&NEW, 0, &RULES_NEW);
            let lookup_key = CacheKey::new(&this_translate, &new_input);
            match cache.packfile() {
                Some(pack) => pack
                    .put(*lookup_key.as_bytes(), b"present".to_vec())
                    .unwrap(),
                None => {
                    let file_path = cache.path_for(&lookup_key);
                    std::fs::create_dir_all(file_path.parent().unwrap()).unwrap();
                    std::fs::write(&file_path, b"present").unwrap();
                }
            }
            assert_eq!(
                cache
                    .get_or_convert_bytes(&this_translate, &new_input)
                    .unwrap(),
                b"present"
            );
            assert!(!this_translate.ran.load(Ordering::Relaxed));
            drop(this_translate);
            drop(cache);
            let _ = std::fs::remove_dir_all(folder);
        }
    }

    #[test]
    fn dense_user_data_keys_by_its_effect_not_its_spelling() {
        let profile = |set: &[(&str, &str)]| {
            let environment: std::collections::BTreeMap<&str, std::ffi::OsString> = set
                .iter()
                .map(|&(item, this_item)| (item, this_item.into()))
                .collect();
            let mut digest = blake3::Hasher::new();
            hash_switches(&mut digest, |name| environment.get(name).cloned());
            digest.finalize()
        };
        let unset = profile(&[]);
        let dense = |v| profile(&[("VELO_SHADER_DENSE_USER_DATA", v)]);
        assert_eq!(dense("1"), unset);
        assert_eq!(dense("on"), unset);
        assert_ne!(dense("0"), unset);
        assert_eq!(dense("off"), dense("0"));
        assert_eq!(profile(&[("VELO_FLM3", "1")]), unset);
        assert_eq!(profile(&[("VELO_FLM3", "on")]), unset);
        assert_ne!(profile(&[("VELO_FLM3", "0")]), unset);
        assert_eq!(
            profile(&[("VELO_FLM3", "off")]),
            profile(&[("VELO_FLM3", "0")])
        );
    }

    #[test]
    fn the_build_takes_the_translator_this_file_and_the_host_profile() {
        let digest = build_digest(&[0; 32], &[0; 32], &[0; 32]);
        assert_ne!(build_digest(&[1; 32], &[0; 32], &[0; 32]), digest);
        assert_ne!(build_digest(&[0; 32], &[1; 32], &[0; 32]), digest);
        assert_ne!(build_digest(&[0; 32], &[0; 32], &[1; 32]), digest);
        assert_ne!(self_digest(), [0; 32]);
    }
}

#[cfg(test)]
mod cert_store_tests {
    use super::*;
    use std::env;
    use std::fs;
    use std::process;
    use velo_pipeline::cert::CertEntry;

    const OLD: [u8; 32] = [11; 32];
    const NEW: [u8; 32] = [12; 32];
    const PROFILE: [u8; 32] = [13; 32];
    const RULES_OLD: [u8; 32] = [14; 32];
    const RULES_NEW: [u8; 32] = [15; 32];
    const CONTAINER: &[u8] =
        include_bytes!("../../velo-shader/tests/mesh-fp16-io/ps-fp16-pack2.bin");

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Layout {
        Packfile,
        PerFile,
    }

    fn never(_: &[u8]) -> Result<HostShader, String> {
        panic!("a certified upgrade never translates")
    }

    fn key_for(build: &[u8; 32], rules: &[u8; 32], wave32: bool) -> CacheKey {
        let converter = Translate {
            id: "shader.dxil",
            translate: never,
            ran: AtomicBool::new(false),
            certified: None,
        };
        CacheKey::new(
            &converter,
            &[&build[..], &[u8::from(wave32), 0], &rules[..], CONTAINER].concat(),
        )
    }

    fn open(folder: &Path, layout: Layout) -> Cache {
        let cache = Cache::open_with_packfile(folder, layout == Layout::Packfile).unwrap();
        assert_eq!(cache.packfile_enabled(), layout == Layout::Packfile);
        cache
    }

    fn store(cache: &Cache, lookup_key: &CacheKey, record: Vec<u8>) {
        match cache.packfile() {
            Some(pack) => {
                pack.put(*lookup_key.as_bytes(), record).unwrap();
                pack.flush().unwrap();
            }
            None => {
                let file_path = cache.path_for(lookup_key);
                fs::create_dir_all(file_path.parent().unwrap()).unwrap();
                fs::write(file_path, record).unwrap();
            }
        }
    }

    fn with_distinct_sparse_places(mut shader: HostShader) -> HostShader {
        if shader.user_data.is_empty() {
            shader.user_data.push(UserData {
                index: 0,
                slot: 0,
                root: RootType::Table,
                dword: 0,
                sparse: 0,
            });
        }
        for (this_index, u) in shader.user_data.iter_mut().enumerate() {
            u.sparse = u.index + 40 + 3 * this_index as u32;
        }
        shader
    }

    fn upgrade(layout: Layout, updated: Layout) {
        let wave32 = velo_shader::emit::host_uses_wave32();
        let shader = with_distinct_sparse_places(
            velo_shader::emit::translate(CONTAINER).expect("the fixture translates"),
        );
        let payload = encode(&shader);
        let folder = env::temp_dir().join(format!(
            "velo-viccert-{layout:?}-{updated:?}-{}",
            process::id()
        ));
        let _ = fs::remove_dir_all(&folder);
        let old_key = key_for(&OLD, &RULES_OLD, wave32);
        store(
            &open(&folder, layout),
            &old_key,
            [&record_tag(&old_key, &payload).as_bytes()[..], &payload].concat(),
        );
        let cert = Cert {
            old_build: OLD,
            new_build: NEW,
            host_profile_digest: PROFILE,
            entries: vec![CertEntry {
                container_blake3: *blake3::hash(CONTAINER).as_bytes(),
                wave32: u8::from(wave32),
                flags: 0,
                rules_old: RULES_OLD,
                rules_new: RULES_NEW,
                translated_blake3: *blake3::hash(&payload).as_bytes(),
            }],
        };
        let armed: &'static Armed = Box::leak(Box::new(cert.arm(&NEW, &PROFILE).unwrap()));
        let new_key = key_for(&NEW, &RULES_NEW, wave32);
        let lookup = |cache: &Cache, armed: &(dyn Fn() -> Option<&'static Armed> + Sync)| {
            cached(
                cache,
                "shader.dxil",
                &NEW,
                wave32,
                0,
                &RULES_NEW,
                CONTAINER,
                never,
                armed,
            )
            .unwrap()
        };

        let cache = open(&folder, updated);
        let serve = move || Some(armed);
        let (served, record) = lookup(&cache, &serve);
        assert_eq!(served, shader);
        assert_eq!(
            record.expect("a cache entry").read_dxil().as_deref(),
            Some(&shader.dxil[..])
        );
        match cache.packfile() {
            Some(pack) => {
                assert!(pack.contains(new_key.as_bytes()));
                assert!(!cache.path_for(&new_key).exists());
            }
            None => assert!(cache.path_for(&new_key).is_file()),
        }
        cache.flush().unwrap();
        drop(cache);

        let reopened = open(&folder, updated);
        let consulted = || -> Option<&'static Armed> {
            panic!("the new key is cached, the certificate is not consulted")
        };
        let (again, _) = lookup(&reopened, &consulted);
        assert_eq!(again, shader);
        drop(reopened);
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    fn a_packfile_record_of_the_older_build_serves_the_packfile_without_translating() {
        upgrade(Layout::Packfile, Layout::Packfile);
    }

    #[test]
    fn a_per_file_record_of_the_older_build_serves_the_packfile_without_translating() {
        upgrade(Layout::PerFile, Layout::Packfile);
    }

    #[test]
    fn a_per_file_record_of_the_older_build_serves_the_per_file_cache_without_translating() {
        upgrade(Layout::PerFile, Layout::PerFile);
    }

    fn a_vsh2_record_under_the_current_key_is_translated_again(layout: Layout) {
        let wave32 = velo_shader::emit::host_uses_wave32();
        let shader = velo_shader::emit::translate(CONTAINER).expect("the fixture translates");
        let mut older = encode(&shader);
        older[..4].copy_from_slice(b"VSH2");
        let folder = env::temp_dir().join(format!("velo-shader-vsh2-{layout:?}-{}", process::id()));
        let _ = fs::remove_dir_all(&folder);
        let lookup_key = key_for(&NEW, &RULES_NEW, wave32);
        let cache = open(&folder, layout);
        store(
            &cache,
            &lookup_key,
            [&record_tag(&lookup_key, &older).as_bytes()[..], &older].concat(),
        );
        let translations = std::sync::atomic::AtomicUsize::new(0);
        let translate = |raw_bytes: &[u8]| {
            translations.fetch_add(1, Ordering::Relaxed);
            velo_shader::emit::translate(raw_bytes).map_err(|error| error.to_string())
        };
        let unarmed = || -> Option<&'static Armed> { None };
        let (served, entry) = cached(
            &cache,
            "shader.dxil",
            &NEW,
            wave32,
            0,
            &RULES_NEW,
            CONTAINER,
            translate,
            &unarmed,
        )
        .unwrap();
        assert_eq!(translations.load(Ordering::Relaxed), 1);
        assert_eq!(served, shader);
        assert_eq!(
            entry.expect("a cache entry").read_dxil().as_deref(),
            Some(&shader.dxil[..])
        );
        let record = cache
            .get_bytes(&lookup_key)
            .expect("the record was replaced");
        assert_eq!(
            checked_payload(&lookup_key, &record).map(|item| &item[..4]),
            Some(&MAGIC[..])
        );
        drop(cache);
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    fn a_vsh2_packfile_record_is_translated_again_and_replaced_by_vsh3() {
        a_vsh2_record_under_the_current_key_is_translated_again(Layout::Packfile);
    }

    #[test]
    fn a_vsh2_per_file_record_is_translated_again_and_replaced_by_vsh3() {
        a_vsh2_record_under_the_current_key_is_translated_again(Layout::PerFile);
    }

    #[test]
    fn a_worker_copy_of_the_packfile_serves_a_per_file_record_without_translating() {
        let wave32 = velo_shader::emit::host_uses_wave32();
        let shader = velo_shader::emit::translate(CONTAINER).expect("the fixture translates");
        let payload = encode(&shader);
        let folder = env::temp_dir().join(format!("velo-shader-worker-copy-{}", process::id()));
        let _ = fs::remove_dir_all(&folder);
        let lookup_key = key_for(&NEW, &RULES_NEW, wave32);
        let file_path = open(&folder, Layout::PerFile).path_for(&lookup_key);
        fs::create_dir_all(file_path.parent().unwrap()).unwrap();
        fs::write(
            &file_path,
            [&record_tag(&lookup_key, &payload).as_bytes()[..], &payload].concat(),
        )
        .unwrap();
        let unarmed = || -> Option<&'static Armed> { None };
        let lookup = |cache: &Cache| {
            cached(
                cache,
                "shader.dxil",
                &NEW,
                wave32,
                0,
                &RULES_NEW,
                CONTAINER,
                never,
                &unarmed,
            )
            .unwrap()
            .0
        };

        let main = open(&folder, Layout::Packfile);
        assert_eq!(lookup(&main).dxil, shader.dxil);
        main.flush().unwrap();
        drop(main);
        let worker_thread = folder.join("worker");
        fs::create_dir_all(&worker_thread).unwrap();
        for name in ["shaders.data", "shaders.index"] {
            fs::copy(folder.join(name), worker_thread.join(name)).unwrap();
        }
        let duplicate = open(&worker_thread, Layout::Packfile);
        assert_eq!(lookup(&duplicate).dxil, shader.dxil);
        drop(duplicate);
        let _ = fs::remove_dir_all(folder);
    }
}

#[cfg(test)]
#[test]
fn a_shader_packfile_owned_by_another_process_is_refused_before_any_export() {
    let root = env::temp_dir().join(format!("velo-shader-cache-ro-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let holder = Cache::open_with_packfile(root.join("shaders"), true).unwrap();
    let reader = Cache::open_with_packfile(root.join("shaders"), true).unwrap();
    assert!(reader.packfile().unwrap().is_read_only());
    assert!(writable_packfile(None).is_err());
    assert!(
        writable_packfile(Some(&reader))
            .unwrap_err()
            .contains("another process")
    );
    assert!(!read_only_packfile(&root, true).contains("another process"));
    assert!(read_only_packfile(&root, true).contains("could not remove"));
    let rejected = root.join("refused");
    assert!(export_snapshot_of(Some(&reader), &rejected).is_err());
    assert!(!rejected.exists());
    assert!(writable_packfile(Some(&holder)).is_ok());
    export_snapshot_of(Some(&holder), &root.join("exported")).unwrap();
    drop((holder, reader));
    fs::remove_dir_all(&root).unwrap();
}

#[cfg(test)]
#[test]
fn a_program_s_inputs_follow_its_flags_its_rules_by_hash_and_its_bytes() {
    let base = program_inputs_of(0, &[1; 32], b"container");
    assert_eq!(base, program_inputs_of(0, &[1; 32], b"container"));
    assert_ne!(base, program_inputs_of(2, &[1; 32], b"container"));
    assert_ne!(base, program_inputs_of(0, &[2; 32], b"container"));
    assert_ne!(base, program_inputs_of(0, &[1; 32], b"container2"));
}

#[cfg(test)]
#[test]
fn a_compute_program_s_inputs_are_taken_once_the_compute_bank_is_settled() {
    const CHILD: &str = "VELO_TEST_PROGRAM_INPUTS_BANK_CHILD";
    const NAME: &str =
        "shader_cache::a_compute_program_s_inputs_are_taken_once_the_compute_bank_is_settled";
    const CONTAINER: &[u8] =
        include_bytes!("../../velo-shader/tests/rayquery-dead-lds/dead_lds_cs.bin");
    if env::var_os(CHILD).is_some() {
        let first = program_inputs(CONTAINER);
        assert_ne!(cs_canon::cs_bank0(), velo_shader::emit::CsBank0::default());
        assert_eq!(first, program_inputs(CONTAINER));
        return;
    }
    let child = std::process::Command::new(env::current_exe().unwrap())
        .args(["--exact", NAME, "--test-threads=1"])
        .env(CHILD, "1")
        .env("VELO_CS_S23_SINGLE_BANK", "1")
        .env("VELO_CS_SINGLE_ROOT", "1")
        .env_remove("VELO_OPT_ACTIVE")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&child.stderr)
    );
}

#[cfg(test)]
mod rr_strip_cache_tests {
    use super::*;

    const BUILD: [u8; 32] = [21; 32];
    const STOCK_RULES: [u8; 32] = [0; 32];
    const TEMPORAL_0_RULES: [u8; 32] = [30; 32];
    const TEMPORAL_05_RULES: [u8; 32] = [31; 32];
    const CONTAINER: &[u8] =
        include_bytes!("../../velo-shader/tests/mesh-fp16-io/ps-fp16-pack2.bin");

    fn no_cert() -> Option<&'static Armed> {
        None
    }

    fn never(_: &[u8]) -> Result<HostShader, String> {
        panic!("a cached entry is served without translating")
    }

    fn lookup(
        cache: &Cache,
        contents: &'static str,
        rules: &[u8; 32],
        translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
    ) -> HostShader {
        let wave32 = velo_shader::emit::host_uses_wave32();
        cached(
            cache, contents, &BUILD, wave32, 0, rules, CONTAINER, translate, &no_cert,
        )
        .unwrap()
        .0
    }

    fn miss(cache: &Cache, contents: &'static str, rules: &[u8; 32], shader: &HostShader) {
        let ran = AtomicBool::new(false);
        let served = lookup(cache, contents, rules, |_| {
            ran.store(true, Ordering::Relaxed);
            Ok(shader.clone())
        });
        assert!(
            ran.load(Ordering::Relaxed),
            "{contents}: served another variant's entry"
        );
        assert_eq!(&served, shader);
    }

    #[test]
    fn stock_and_each_rr_strip_cap_keep_entries_of_their_own() {
        let stock = velo_shader::emit::translate(CONTAINER).expect("the fixture translates");
        let variant = |meetings| HostShader {
            lds_meetings: [meetings, 0],
            ..stock.clone()
        };
        let (same_rules, temporal_0, temporal_05) = (variant(11), variant(12), variant(13));
        assert!(![&same_rules, &temporal_0, &temporal_05].contains(&&stock));

        let folder =
            std::env::temp_dir().join(format!("velo-rr-strip-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let cache = Cache::open(&folder).unwrap();
        miss(&cache, "shader.dxil", &STOCK_RULES, &stock);
        miss(&cache, RR_STRIP_ID, &STOCK_RULES, &same_rules);
        miss(&cache, RR_STRIP_ID, &TEMPORAL_0_RULES, &temporal_0);
        miss(&cache, RR_STRIP_ID, &TEMPORAL_05_RULES, &temporal_05);
        cache.flush().unwrap();
        drop(cache);

        let cache = Cache::open(&folder).unwrap();
        assert_eq!(lookup(&cache, "shader.dxil", &STOCK_RULES, never), stock);
        assert_eq!(lookup(&cache, RR_STRIP_ID, &STOCK_RULES, never), same_rules);
        assert_eq!(
            lookup(&cache, RR_STRIP_ID, &TEMPORAL_0_RULES, never),
            temporal_0
        );
        assert_eq!(
            lookup(&cache, RR_STRIP_ID, &TEMPORAL_05_RULES, never),
            temporal_05
        );
        drop(cache);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn rr_raw_siblings_keep_entries_apart_from_stock_strip_and_each_keep_mask() {
        const KEEP_444_RULES: [u8; 32] = [40; 32];
        const KEEP_244_RULES: [u8; 32] = [41; 32];
        assert_eq!(RR_RAW_ID, "shader-rr-raw.dxil");
        let stock = velo_shader::emit::translate(CONTAINER).expect("the fixture translates");
        let variant = |meetings| HostShader {
            lds_meetings: [meetings, 0],
            ..stock.clone()
        };
        let (strip, keep_444, keep_244) = (variant(21), variant(22), variant(23));

        let folder = std::env::temp_dir().join(format!("velo-rr-raw-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let cache = Cache::open(&folder).unwrap();
        miss(&cache, "shader.dxil", &STOCK_RULES, &stock);
        miss(&cache, RR_STRIP_ID, &KEEP_444_RULES, &strip);
        miss(&cache, RR_RAW_ID, &KEEP_444_RULES, &keep_444);
        miss(&cache, RR_RAW_ID, &KEEP_244_RULES, &keep_244);
        cache.flush().unwrap();
        drop(cache);

        let cache = Cache::open(&folder).unwrap();
        assert_eq!(
            lookup(&cache, "shader.dxil", &STOCK_RULES, never),
            stock,
            "making a raw sibling leaves the stock entry as it was"
        );
        assert_eq!(lookup(&cache, RR_STRIP_ID, &KEEP_444_RULES, never), strip);
        assert_eq!(lookup(&cache, RR_RAW_ID, &KEEP_444_RULES, never), keep_444);
        assert_eq!(lookup(&cache, RR_RAW_ID, &KEEP_244_RULES, never), keep_244);
        drop(cache);
        let _ = std::fs::remove_dir_all(folder);
    }
}

#[cfg(test)]
#[test]
fn static_views_decode_rejects_oob_and_duplicate_regs() {
    let console = include_bytes!("../../velo-shader/tests/mesh-fp16-io/ps-fp16-pack2.bin");
    let mut shader = velo_shader::emit::translate(console).expect("cache test shader translates");

    // Upper-bound PS SRV register (63) must round-trip cleanly.
    shader.static_views = vec![StaticView {
        reg: (MAX_STATIC_SRVS_MAX - 1) as u8,
        table_slot: 0,
        entry_idx: 0,
        uav: false,
        shape: 2,
        comp_ty: 9,
        comp_count: 4,
    }];
    assert_eq!(
        decode(&encode(&shader))
            .expect("reg 63 must decode")
            .static_views,
        shader.static_views
    );

    // Out-of-bounds SRV register (>= MAX_STATIC_SRVS_MAX) must be rejected.
    shader.static_views = vec![StaticView {
        reg: MAX_STATIC_SRVS_MAX as u8,
        table_slot: 0,
        entry_idx: 0,
        uav: false,
        shape: 2,
        comp_ty: 9,
        comp_count: 4,
    }];
    assert!(decode(&encode(&shader)).is_none());

    // Out-of-bounds UAV register (>= MAX_STATIC_UAVS) must be rejected.
    shader.static_views = vec![StaticView {
        reg: MAX_STATIC_UAVS as u8,
        table_slot: 0,
        entry_idx: 0,
        uav: true,
        shape: 11,
        comp_ty: 0,
        comp_count: 0,
    }];
    assert!(decode(&encode(&shader)).is_none());

    // Duplicate (uav, reg) must be rejected.
    shader.static_views = vec![
        StaticView {
            reg: 3,
            table_slot: 0,
            entry_idx: 1,
            uav: false,
            shape: 2,
            comp_ty: 9,
            comp_count: 4,
        },
        StaticView {
            reg: 3,
            table_slot: 0,
            entry_idx: 2,
            uav: false,
            shape: 2,
            comp_ty: 9,
            comp_count: 4,
        },
    ];
    assert!(decode(&encode(&shader)).is_none());
}

#[cfg(test)]
mod incremental_cert_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use velo_pipeline::cert::{CertManifest, CertManifestEntry};

    const CONTAINER: &[u8] =
        include_bytes!("../../velo-shader/tests/mesh-fp16-io/ps-fp16-pack2.bin");

    #[test]
    fn self_digest_is_pinned_to_explicit_format_version() {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&(SELF_FORMAT_DOMAIN.len() as u64).to_le_bytes());
        hasher.update(SELF_FORMAT_DOMAIN);
        hasher.update(b"VSH4");
        hasher.update(&4u32.to_le_bytes());
        let expected = *hasher.finalize().as_bytes();
        assert_eq!(
            self_digest(),
            expected,
            "self_digest must stay pinned to VSH4 format v4"
        );
        assert_ne!(
            self_digest_for(b"VSH4", 5),
            expected,
            "bumping format version must re-key"
        );
        assert_ne!(
            self_digest_for(b"VSH5", 4),
            expected,
            "changing record magic must re-key"
        );
    }

    #[test]
    fn rekeyed_ignores_rr_strip_converter() {
        let shader = velo_shader::emit::translate(CONTAINER).expect("fixture translates");
        let payload = encode(&shader);
        let previous = [0x21; 32];
        let updated = [0x22; 32];
        let profile = [0x23; 32];
        let rules = [0x24; 32];
        let cert = Cert {
            old_build: previous,
            new_build: updated,
            host_profile_digest: profile,
            entries: vec![velo_pipeline::cert::CertEntry {
                container_blake3: *blake3::hash(CONTAINER).as_bytes(),
                wave32: 1,
                flags: 0,
                rules_old: rules,
                rules_new: rules,
                translated_blake3: *blake3::hash(&payload).as_bytes(),
            }],
        };
        let armed = cert.arm(&updated, &profile).unwrap();
        let rr = Translate {
            id: RR_STRIP_ID,
            translate: |_: &[u8]| -> Result<HostShader, String> { unreachable!() },
            ran: AtomicBool::new(false),
            certified: None,
        };
        let new_input = [&updated[..], &[1u8, 0u8], &rules[..], CONTAINER].concat();
        let new_key = CacheKey::new(&rr, &new_input);
        let old_input = [&previous[..], &[1u8, 0u8], &rules[..], CONTAINER].concat();
        let old_key = CacheKey::new(&rr, &old_input);
        let old_rec = [&record_tag(&old_key, &payload).as_bytes()[..], &payload].concat();
        assert!(rekeyed(&armed, &rr, &new_input, &new_key, |_| Some(old_rec.clone())).is_none());
    }

    #[test]
    fn default_cert_candidates_skips_corrupt_and_mismatched_to_arm_valid_cert() {
        let folder = std::env::temp_dir().join(format!(
            "velo-viccert-fallback-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();

        let previous = [0x31; 32];
        let updated = [0x32; 32];
        let profile = [0x33; 32];
        let corrupt = folder.join("corrupt.viccert");
        std::fs::write(&corrupt, b"NOT_A_VALID_CERT").unwrap();

        let wrong_build = folder.join("wrong.viccert");
        Cert {
            old_build: previous,
            new_build: [0x99; 32],
            host_profile_digest: profile,
            entries: vec![],
        }
        .write_atomic(&wrong_build)
        .unwrap();

        let valid = folder.join("valid.viccert");
        Cert {
            old_build: previous,
            new_build: updated,
            host_profile_digest: profile,
            entries: vec![velo_pipeline::cert::CertEntry {
                container_blake3: [0x44; 32],
                wave32: 1,
                flags: 0,
                rules_old: [0x55; 32],
                rules_new: [0x55; 32],
                translated_blake3: [0x66; 32],
            }],
        }
        .write_atomic(&valid)
        .unwrap();

        let armed =
            arm_first_matching_cert(&folder, &[corrupt, wrong_build, valid], &updated, &profile)
                .expect("must skip corrupt and wrong-build certs to arm valid cert");
        assert_eq!(armed.len(), 1);
        assert_eq!(armed.old_build, previous);

        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn producer_to_apply_cert_six_changed_out_of_twenty_preserves_rest_and_blobs() {
        let base_shader = velo_shader::emit::translate(CONTAINER).expect("fixture translates");
        let wave32 = velo_shader::emit::host_uses_wave32();
        let old_build = [0x51; 32];
        let new_build = [0x52; 32];
        let profile = [0x53; 32];

        let folder = std::env::temp_dir().join(format!(
            "velo-viccert-20-6-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&folder);

        // Synthesize 20 distinct containers; simulate 6 shaders changing under NEW.
        let mut containers: Vec<Vec<u8>> = Vec::with_capacity(20);
        let mut old_shaders: Vec<HostShader> = Vec::with_capacity(20);
        let mut new_shaders: Vec<HostShader> = Vec::with_capacity(20);
        let mut old_manifest_entries = Vec::with_capacity(20);
        let mut new_manifest_entries = Vec::with_capacity(20);
        let mut old_blob_names = Vec::with_capacity(20);

        let cache = Cache::open_with_packfile(&folder, true).unwrap();
        let no_cert = || -> Option<&'static Armed> { None };
        for index in 0u32..20 {
            let mut container = CONTAINER.to_vec();
            container.extend_from_slice(&index.to_le_bytes());
            let mut old_s = base_shader.clone();
            old_s.lds_meetings = [index + 1, 0];
            let mut new_s = old_s.clone();
            if index < 6 {
                // 6 changed shaders produce different translated output.
                new_s.lds_meetings = [index + 1000, 1];
            }
            let rules_old = *blake3::hash(&[b'o', index as u8]).as_bytes();
            let rules_new = *blake3::hash(&[b'n', index as u8]).as_bytes();
            let old_s_clone = old_s.clone();
            let (served, _) = cached(
                &cache,
                "shader.dxil",
                &old_build,
                wave32,
                0,
                &rules_old,
                &container,
                move |_| Ok(old_s_clone.clone()),
                &no_cert,
            )
            .unwrap();
            assert_eq!(served, old_s);
            let old_payload = encode(&old_s);
            let new_payload = encode(&new_s);
            let c_hash = *blake3::hash(&container).as_bytes();
            old_manifest_entries.push(CertManifestEntry {
                container_blake3: c_hash,
                wave32: u8::from(wave32),
                flags: 0,
                rules: rules_old,
                translated_blake3: *blake3::hash(&old_payload).as_bytes(),
            });
            new_manifest_entries.push(CertManifestEntry {
                container_blake3: c_hash,
                wave32: u8::from(wave32),
                flags: 0,
                rules: rules_new,
                translated_blake3: *blake3::hash(&new_payload).as_bytes(),
            });
            old_blob_names.push(crate::pipeline::test_blob_name_with_hdr(
                "graphics",
                b"root",
                &[&old_s.dxil],
                "state",
                false,
            ));
            containers.push(container);
            old_shaders.push(old_s);
            new_shaders.push(new_s);
        }
        cache.flush().unwrap();
        drop(cache);

        // Emit translations.viccert deterministically from manifests and write atomically.
        let old_m = CertManifest {
            build: old_build,
            host_profile_digest: profile,
            entries: old_manifest_entries,
        };
        let new_m = CertManifest {
            build: new_build,
            host_profile_digest: profile,
            entries: new_manifest_entries,
        };
        let (cert, statistics) = Cert::from_manifests(&old_m, &new_m).unwrap();
        assert_eq!(statistics.certified, 14);
        assert_eq!(statistics.changed, 6);
        let cert_path = folder.join(CERT_FILE);
        cert.write_atomic(&cert_path).unwrap();

        // Arm the cert on disk (exact arm_cert path called by apply_cert_if_present).
        let armed: &'static Armed = Box::leak(Box::new(
            arm_cert(&folder, &cert_path, &new_build, &profile).unwrap(),
        ));
        assert_eq!(armed.len(), 14);
        let serve = move || Some(armed);

        // Reopen cache under NEW build and run all 20 shaders.
        let cache = Cache::open_with_packfile(&folder, true).unwrap();
        let retranslated = AtomicUsize::new(0);
        let cert_hits_before = cert_hits();
        for index in 0usize..20 {
            let rules_new = *blake3::hash(&[b'n', index as u8]).as_bytes();
            let expected = new_shaders[index].clone();
            let (served, record) = cached(
                &cache,
                "shader.dxil",
                &new_build,
                wave32,
                0,
                &rules_new,
                &containers[index],
                |_| {
                    assert!(
                        index < 6,
                        "unchanged shader {index} must NOT be retranslated"
                    );
                    retranslated.fetch_add(1, Ordering::Relaxed);
                    Ok(expected.clone())
                },
                &serve,
            )
            .unwrap();
            assert_eq!(served, new_shaders[index]);
            assert_eq!(
                record.unwrap().read_dxil().as_deref(),
                Some(&new_shaders[index].dxil[..])
            );
            if index >= 6 {
                let new_blob_name = crate::pipeline::test_blob_name_with_hdr(
                    "graphics",
                    b"root",
                    &[&served.dxil],
                    "state",
                    false,
                );
                assert_eq!(
                    new_blob_name, old_blob_names[index],
                    "unchanged shader {index} must keep its compiled pipeline blob key"
                );
            }
        }
        assert_eq!(
            retranslated.load(Ordering::Relaxed),
            6,
            "only the 6 changed shaders may retranslate"
        );
        assert!(
            cert_hits() >= cert_hits_before + 14,
            "14 unchanged shaders must migrate via VICCERT1"
        );
        cache.flush().unwrap();
        drop(cache);

        // Next boot under NEW serves all 20 directly without consulting the certificate or translating.
        let cache = Cache::open_with_packfile(&folder, true).unwrap();
        let panic_cert =
            || -> Option<&'static Armed> { panic!("already migrated; cert must not be consulted") };
        for index in 0usize..20 {
            let rules_new = *blake3::hash(&[b'n', index as u8]).as_bytes();
            let (served, _) = cached(
                &cache,
                "shader.dxil",
                &new_build,
                wave32,
                0,
                &rules_new,
                &containers[index],
                |_| panic!("warm NEW cache must not translate shader {index}"),
                &panic_cert,
            )
            .unwrap();
            assert_eq!(served, new_shaders[index]);
        }
        drop(cache);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn same_length_corrupted_and_mixed_generation_cert_is_refused_before_arming() {
        let folder = std::env::temp_dir().join(format!(
            "velo-viccert-samelen-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();

        let previous = [0x61; 32];
        let updated = [0x62; 32];
        let profile = [0x63; 32];
        let good = Cert {
            old_build: previous,
            new_build: updated,
            host_profile_digest: profile,
            entries: vec![
                velo_pipeline::cert::CertEntry {
                    container_blake3: [0x11; 32],
                    wave32: 1,
                    flags: 0,
                    rules_old: [0x21; 32],
                    rules_new: [0x31; 32],
                    translated_blake3: [0x41; 32],
                },
                velo_pipeline::cert::CertEntry {
                    container_blake3: [0x12; 32],
                    wave32: 1,
                    flags: 0,
                    rules_old: [0x22; 32],
                    rules_new: [0x32; 32],
                    translated_blake3: [0x42; 32],
                },
            ],
        };
        let mut flipped = good.encode();
        // Same-length 1-bit flip inside entry table while header & count remain intact.
        flipped[velo_pipeline::cert::HEADER_LEN + 7] ^= 0x01;
        let same_length_bad = folder.join("same-len-flipped.viccert");
        std::fs::write(&same_length_bad, &flipped).unwrap();
        assert!(
            arm_cert(&folder, &same_length_bad, &updated, &profile).is_none(),
            "same-length 1-bit corrupted certificate must fail closed before arming"
        );

        // Mixed-generation splice: valid header for `new` + entries of equal length from `prev`.
        let prev = Cert {
            old_build: previous,
            new_build: [0x69; 32],
            host_profile_digest: profile,
            entries: vec![
                velo_pipeline::cert::CertEntry {
                    container_blake3: [0x11; 32],
                    wave32: 1,
                    flags: 0,
                    rules_old: [0x21; 32],
                    rules_new: [0x31; 32],
                    translated_blake3: [0x99; 32],
                },
                good.entries[1],
            ],
        };
        let good_bytes = good.encode();
        let previous_bytes = prev.encode();
        assert_eq!(good_bytes.len(), previous_bytes.len());
        let mut mixed = Vec::with_capacity(good_bytes.len());
        mixed.extend_from_slice(&good_bytes[..velo_pipeline::cert::HEADER_LEN]);
        mixed.extend_from_slice(&previous_bytes[velo_pipeline::cert::HEADER_LEN..]);
        let mixed_path = folder.join("mixed-gen.viccert");
        std::fs::write(&mixed_path, &mixed).unwrap();
        assert!(
            arm_cert(&folder, &mixed_path, &updated, &profile).is_none(),
            "same-length mixed-generation certificate must fail closed before arming"
        );

        // Fallback still skips both same-length damaged files and arms a valid certificate.
        let valid_path = folder.join("valid.viccert");
        good.write_atomic(&valid_path).unwrap();
        let armed = arm_first_matching_cert(
            &folder,
            &[same_length_bad, mixed_path, valid_path],
            &updated,
            &profile,
        )
        .expect("must skip same-length damaged certs and arm the valid fallback");
        assert_eq!(armed.len(), 2);

        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn startup_build_and_cert_discovery_never_deadlock_across_cert_states() {
        const CHILD_MODE: &str = "VELO_TEST_CERT_STARTUP_MODE";
        const CHILD_DIR: &str = "VELO_TEST_CERT_STARTUP_DIR";
        if let Ok(chosen_mode) = std::env::var(CHILD_MODE) {
            let folder = PathBuf::from(std::env::var_os(CHILD_DIR).unwrap());
            match chosen_mode.as_str() {
                "print-digests" => {
                    let build_result = build();
                    let host_profile_result = host_profile();
                    println!(
                        "DIGESTS {} {}",
                        velo_pipeline::cert::encode_hex(build_result),
                        velo_pipeline::cert::encode_hex(host_profile_result)
                    );
                }
                "startup" => {
                    use_shader_cache(folder);
                    let _ = build();
                    let armed = arm_default_cert();
                    println!("STARTUP_OK armed={armed}");
                }
                another => panic!("unexpected child mode {another}"),
            }
            return;
        }

        let run_child_with_deadline = |chosen_mode: &str, folder: &Path| -> String {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "shader_cache::incremental_cert_tests::startup_build_and_cert_discovery_never_deadlock_across_cert_states",
                    "--nocapture",
                ])
                .env(CHILD_MODE, chosen_mode)
                .env(CHILD_DIR, folder)
                .env_remove(CERT_ENV)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("spawn fresh startup child");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                match child.try_wait().expect("poll startup child") {
                    Some(_) => {
                        let output = child.wait_with_output().expect("collect child output");
                        assert!(
                            output.status.success(),
                            "child mode={chosen_mode} failed ({}):\nstdout:\n{}\nstderr:\n{}",
                            output.status,
                            String::from_utf8_lossy(&output.stdout),
                            String::from_utf8_lossy(&output.stderr)
                        );
                        return String::from_utf8_lossy(&output.stdout).into_owned();
                    }
                    None if std::time::Instant::now() >= deadline => {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("DEADLOCK: child mode={chosen_mode} did not finish within 20s");
                    }
                    None => std::thread::sleep(std::time::Duration::from_millis(25)),
                }
            }
        };

        let root = std::env::temp_dir().join(format!(
            "velo-cert-startup-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let probe_folder = root.join("probe");
        std::fs::create_dir_all(&probe_folder).unwrap();
        let probe_out = run_child_with_deadline("print-digests", &probe_folder);
        let text_line = probe_out
            .lines()
            .find(|this_line| this_line.starts_with("DIGESTS "))
            .expect("missing DIGESTS line");
        let mut pieces = text_line.split_whitespace();
        let _ = pieces.next();
        let current_build = velo_pipeline::cert::decode_hex_32(pieces.next().unwrap()).unwrap();
        let current_profile = velo_pipeline::cert::decode_hex_32(pieces.next().unwrap()).unwrap();

        // (a) Valid matching certificate
        let valid_folder = root.join("valid");
        std::fs::create_dir_all(&valid_folder).unwrap();
        let mut old_build = current_build;
        old_build[0] ^= 0xff;
        Cert {
            old_build,
            new_build: current_build,
            host_profile_digest: current_profile,
            entries: vec![velo_pipeline::cert::CertEntry {
                container_blake3: [0x11; 32],
                wave32: 1,
                flags: 0,
                rules_old: [0x22; 32],
                rules_new: [0x33; 32],
                translated_blake3: [0x44; 32],
            }],
        }
        .write_atomic(&valid_folder.join(CERT_FILE))
        .unwrap();
        let out_valid = run_child_with_deadline("startup", &valid_folder);
        assert!(out_valid.contains("STARTUP_OK armed=1"), "{out_valid}");

        // (b) Stale (wrong new_build) certificate
        let stale_folder = root.join("stale");
        std::fs::create_dir_all(&stale_folder).unwrap();
        let mut stale_build = current_build;
        stale_build[1] ^= 0xff;
        Cert {
            old_build,
            new_build: stale_build,
            host_profile_digest: current_profile,
            entries: vec![],
        }
        .write_atomic(&stale_folder.join(CERT_FILE))
        .unwrap();
        let out_stale = run_child_with_deadline("startup", &stale_folder);
        assert!(out_stale.contains("STARTUP_OK armed=0"), "{out_stale}");

        // (c) Truncated certificate
        let trunc_folder = root.join("truncated");
        std::fs::create_dir_all(&trunc_folder).unwrap();
        std::fs::write(trunc_folder.join(CERT_FILE), b"VICCERT2\x01\x02\x03").unwrap();
        let out_trunc = run_child_with_deadline("startup", &trunc_folder);
        assert!(out_trunc.contains("STARTUP_OK armed=0"), "{out_trunc}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exit_flush_returns_within_budget_when_writer_is_stalled() {
        use std::sync::{Arc, Condvar, Mutex};
        use std::time::{Duration, Instant};

        let folder = std::env::temp_dir().join(format!(
            "velo-shader-stalled-flush-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&folder);

        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let clone_result = Arc::clone(&gate);
        let result = Arc::clone(&entered);
        let options = velo_pipeline::PackfileOptions {
            before_batch: Some(velo_pipeline::WriterHook(Arc::new(move || {
                {
                    let mut s = result.0.lock().unwrap();
                    *s = true;
                    result.1.notify_all();
                }
                let mut relative = clone_result.0.lock().unwrap();
                while !*relative {
                    relative = clone_result.1.wait(relative).unwrap();
                }
            }))),
            ..velo_pipeline::PackfileOptions::default()
        };

        let cache = Cache::open_with_packfile_options(&folder, options).unwrap();
        cache
            .packfile()
            .unwrap()
            .put([0x77; 32], b"pending-translation".to_vec())
            .unwrap();

        {
            let started = entered.0.lock().unwrap();
            let (lock_guard, _) = entered
                .1
                .wait_timeout_while(started, Duration::from_secs(5), |s| !*s)
                .unwrap();
            assert!(
                *lock_guard,
                "shader packfile writer never entered before_batch"
            );
        }

        let t0 = Instant::now();
        let flushed = flush_cache_timeout(&cache, Duration::from_millis(120));
        let elapsed = t0.elapsed();
        assert!(
            !flushed,
            "bounded exit flush must report timeout when writer is stalled"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "bounded exit flush blocked for {elapsed:?}"
        );

        {
            let mut relative = gate.0.lock().unwrap();
            *relative = true;
            gate.1.notify_all();
        }
        assert!(flush_cache_timeout(&cache, Duration::from_secs(5)));
        drop(cache);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn vsh4_codec_pins_distinct_field_values_and_layout() {
        let mut shader = velo_shader::emit::translate(CONTAINER).expect("fixture translates");
        shader.user_data = vec![
            UserData {
                index: 1,
                slot: 2,
                root: RootType::Table,
                dword: 3,
                sparse: 4,
            },
            UserData {
                index: 5,
                slot: 6,
                root: RootType::Constants,
                dword: 7,
                sparse: 8,
            },
        ];
        // Keep translated `samplers` / `static_samplers` consistent with `shader.dxil`
        // so `decode()`'s `numbered_as_its_dxil` check succeeds.
        shader.root_cbvs = vec![10, 11];
        shader.root_srvs = vec![12, 13, 14];
        shader.root_uavs = vec![15];
        shader.root_indexed_views = vec![RootIndexedView {
            table_slot: 1,
            constant_slot: 2,
            constant_dword: 3,
            byte_offset: 4,
            shift: 5,
        }];
        shader.half_views = vec![(7, 8)];
        shader.half_accesses = 9;
        shader.lds_meetings = [101, 202];
        shader.constant_reads = vec![(3, 4, 5, 6)];
        shader.slot_views = vec![(16, 17)];
        shader.flat_tables = vec![(18, 19)];
        shader.promo_cbvs = vec![PromoCbv {
            reg: 2,
            table_slot: 3,
            entry_idx: 4,
            max_bytes: 256,
        }];
        shader.static_views = vec![velo_shader::emit::StaticView {
            reg: 1,
            table_slot: 2,
            entry_idx: 3,
            uav: false,
            shape: 2,
            comp_ty: 9,
            comp_count: 4,
        }];
        shader.store_provenance = velo_shader::emit::StoreProvenance {
            store_flags: velo_shader::emit::StoreProvenance::STORES_ROOT_UAV
                | velo_shader::emit::StoreProvenance::STORES_FIXED_TABLE_BUF
                | velo_shader::emit::StoreProvenance::STORES_FIXED_TABLE_IMG,
            accesses_resources: true,
            written_table_uavs: vec![
                (1, 2, velo_shader::emit::StoreKind::Buffer),
                (3, 4, velo_shader::emit::StoreKind::Image),
            ],
        };

        let encoded = encode(&shader);
        assert!(encoded.starts_with(b"VSH4"));
        let decoded = decode(&encoded).expect("VSH4 fixture must decode");
        assert_eq!(
            decoded, shader,
            "every distinct field must round-trip in exact slot order"
        );

        // Swapping any two same-width trailing fields must change the encoded bytes and decoded fields.
        let mut swapped = shader.clone();
        swapped.lds_meetings = [202, 101];
        assert_ne!(encode(&swapped), encoded);
        assert_eq!(decode(&encode(&swapped)).unwrap().lds_meetings, [202, 101]);
    }
}
