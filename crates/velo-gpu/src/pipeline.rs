//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex plus pixel pipelines from streams and compute
//! pipelines get host pipelines; mesh, tessellation and geometry stages,
//! and the plain graphics description, keep their containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::cullfirst;
use crate::dof;
use crate::dof::SKIP_COMPOSITE_HASH;
use crate::flicker;
use crate::frame;
use crate::halves;
use crate::rrraw;
use crate::rrraw::guides::surfaces;
use crate::rrraw::state;
use crate::shader_cache;
use crate::shader_cache::CacheEntry;
use crate::shader_cache::EXIT_FLUSH_TIMEOUT;
use crate::shader_replace;
use crate::stall;
use crate::tonemap;
use std::array;
use std::collections::HashMap;
use std::env;
use std::fmt;
use std::fmt::Formatter;
use std::fs;
use std::mem;
use std::mem::offset_of;
use std::path::PathBuf;
use std::slice;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, Weak};
use std::thread::Builder;
use std::time::Duration;
use std::time::Instant;
use velo_core::ram_hooks;
use velo_shader::NativeProgram;
use velo_shader::ShaderError;
use velo_shader::UsedResource;
use velo_shader::emit;
use velo_shader::emit::CsBank0;
use velo_shader::emit::HostShader;
use velo_shader::emit::RectTransform;
use velo_shader::spill;
use windows::Win32;

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    /// Part of the title's culling chain, by its program's name (`crate::cullfirst`).
    pub(crate) cull: bool,
    /// Draws the title's shadows, by its program's name (`crate::cullfirst::shadow_container`).
    pub(crate) shadow: bool,
    pub(crate) flicker_foliage: bool,
    pub(crate) flicker_transform: bool,
    container: catalog::ContainerBytes,
    translated: OnceLock<Option<Box<Translated>>>,
    /// Pure translation without `shader_replace`, made only if D3D12 refuses a
    /// pipeline that used a shader replacement (490597c safeguard).
    unreplaced: OnceLock<Option<Box<Translated>>>,
    /// A pixel program's quad mask variant ([`Shader::quad_translated`]).
    quad: OnceLock<Option<Box<Translated>>>,
    rr_strip: OnceLock<Option<Box<Translated>>>,
    rr_raw: OnceLock<Option<Box<Translated>>>,
}

impl fmt::Debug for Shader {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}", self.stage, self.hash)
    }
}

/// Every container seen, by full content hash.
type ShaderRegistry = Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>>;
static SHADERS: ShaderRegistry = Mutex::new(None);

/// For the memory lines: containers kept and their bytes, translations
/// kept and the resident DXIL bytes of primary translations.
static KEPT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// What the shader table keeps in memory: containers and their bytes,
/// translations and their bytes.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
    ]
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, raw_bytes: &[u8]) -> Arc<Shader> {
    shader_hashed(&SHADERS, stage, raw_bytes, blake3::hash(raw_bytes), || {
        catalog::ContainerBytes::Owned(raw_bytes.into())
    })
}

/// `full` was computed from these bytes. Only the first registration
/// takes ownership, regardless of whether it came from the catalog or title.
fn shader_hashed(
    registry: &ShaderRegistry,
    stage: &'static str,
    raw_bytes: &[u8],
    full: blake3::Hash,
    container: impl FnOnce() -> catalog::ContainerBytes,
) -> Arc<Shader> {
    let mut shaders = registry.lock().unwrap_or_else(|error| error.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry(*full.as_bytes())
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, Ordering::Relaxed);
            KEPT[1].fetch_add(raw_bytes.len() as u64, Ordering::Relaxed);
            let (flicker_foliage, flicker_transform) = if flicker::enabled()
                && let Some(name) = cullfirst::program_name(raw_bytes)
            {
                let name = name.rsplit(':').next().unwrap_or(name);
                (
                    name.starts_with("MS") && name.contains("PropFoliage"),
                    name.starts_with("MS_VS_TransformD_"),
                )
            } else {
                (false, false)
            };
            Arc::new(Shader {
                stage,
                hash: full.to_hex()[..16].to_owned(),
                cull: cullfirst::of_container(stage, raw_bytes),
                shadow: cullfirst::shadow_container(raw_bytes),
                flicker_foliage,
                flicker_transform,
                container: container(),
                translated: OnceLock::new(),
                unreplaced: OnceLock::new(),
                quad: OnceLock::new(),
                rr_strip: OnceLock::new(),
                rr_raw: OnceLock::new(),
            })
        })
        .clone()
}

/// A translated shader and the console resources its code reads.
pub(crate) struct Translated {
    pub(crate) host: HostShader,
    pub(crate) dxil: Dxil,
    pub(crate) used: Vec<UsedResource>,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]);
    /// true when its code is not known.
    pub(crate) stores_by_address: bool,
    /// Whether it can store to textures through unordered access
    /// ([`stores_images`]); true when its code is not known.
    pub(crate) stores_images: bool,
    /// A compute program's thread-group size on the console (`numthreads`;
    /// a host group runs one console group, whatever its own size).
    pub(crate) threads: Option<[u32; 3]>,
    /// Its code is a replacement's (`crate::shader_replace`), not the translation's.
    pub(crate) replaced: bool,
    /// Whether the shader unpacks raw-view shifts from `SLOT_TABLES` (`t252`) bits 28..29:
    /// true for translated shaders and replacements listed in `packed_shifts.txt`; false for
    /// legacy replacements and `without_translation` shaders.
    pub(crate) packed_shifts: bool,
}

/// A bytecode allocation initially owned by the translation. Reloads
/// lease verified bytes without making them resident again.
#[derive(Clone, Copy)]
enum TranslationKind {
    Base,
    Quad,
    RrStrip(velo_shader::emit::RrRtBlend),
    RrRaw(velo_shader::emit::RrRaw),
}

impl TranslationKind {
    fn of(quad_masked: bool) -> Self {
        if quad_masked { Self::Quad } else { Self::Base }
    }

    fn compile(self, container: &[u8]) -> Result<HostShader, ShaderError> {
        match self {
            Self::Base => emit::translate(container),
            Self::Quad => emit::translate_quad_masked(container),
            Self::RrStrip(blend) => emit::translate_rr_stripped(container, blend),
            Self::RrRaw(rr_raw) => emit::translate_rr_raw(container, rr_raw),
        }
    }

    fn cached(self, container: &[u8]) -> Result<(HostShader, Option<CacheEntry>), String> {
        match self {
            Self::Base => shader_cache::host_shader(container),
            Self::Quad => shader_cache::host_shader_quad_masked(container),
            Self::RrStrip(blend) => shader_cache::host_shader_rr_stripped(container, blend),
            Self::RrRaw(rr_raw) => shader_cache::host_shader_rr_raw(container, rr_raw),
        }
    }
}

static DXIL_RELOAD_FAILURES: AtomicU64 = AtomicU64::new(0);

// A weak reference to Arc<[u8]> would keep its inline byte allocation
// alive. Index a small owner instead so its last strong reference drops the
// payload independently of the table and any outstanding driver leases.
struct DxilPayload(Arc<[u8]>);

enum ResidentDxil {
    Interned(Arc<DxilPayload>),
    Plain(Arc<[u8]>),
}

impl ResidentDxil {
    fn bytes(&self) -> &Arc<[u8]> {
        match self {
            Self::Interned(payload) => &payload.0,
            Self::Plain(raw_bytes) => raw_bytes,
        }
    }

    fn last_owner(&self) -> bool {
        Arc::strong_count(self.bytes()) == 1
            && match self {
                Self::Interned(payload) => Arc::strong_count(payload) == 1,
                Self::Plain(_) => true,
            }
    }
}

#[derive(Default)]
struct DxilShard {
    entries: HashMap<[u8; 32], Vec<Weak<DxilPayload>>>,
    insertions: u64,
}

struct DxilInterner([Mutex<DxilShard>; 16]);

impl DxilInterner {
    fn new() -> Self {
        Self(array::from_fn(|_| Mutex::new(DxilShard::default())))
    }

    fn shard(&self, digest: &blake3::Hash) -> &Mutex<DxilShard> {
        &self.0[usize::from(digest.as_bytes()[0]) % self.0.len()]
    }

    fn intern(&self, raw_bytes: &[u8], digest: blake3::Hash) -> Arc<DxilPayload> {
        let shard = self.shard(&digest);
        let lookup_key = digest.as_bytes();
        let mut none = None;
        loop {
            let (insertions, first, collisions) = {
                let mut shard = shard.lock().unwrap_or_else(|error| error.into_inner());
                let mut first = None;
                let mut collisions = Vec::new();
                if let Some(bucket) = shard.entries.get_mut(lookup_key) {
                    bucket.retain(|weak| {
                        let Some(option) = weak.upgrade() else {
                            return false;
                        };
                        if first.is_none() {
                            first = Some(option);
                        } else {
                            collisions.push(option);
                        }
                        true
                    });
                }
                (shard.insertions, first, collisions)
            };
            // Compare bytes outside the shard lock, including on hash collisions.
            for option in first.into_iter().chain(collisions) {
                if option.0.as_ref() == raw_bytes {
                    return option;
                }
            }
            let payload = none.get_or_insert_with(|| Arc::new(DxilPayload(Arc::from(raw_bytes))));
            let mut shard = shard.lock().unwrap_or_else(|error| error.into_inner());
            if shard.insertions == insertions {
                shard
                    .entries
                    .entry(*lookup_key)
                    .or_default()
                    .push(Arc::downgrade(payload));
                shard.insertions += 1;
                return payload.clone();
            }
            // Another insertion raced the comparison. Recheck before publishing.
        }
    }

    fn prune(&self) {
        for shard in &self.0 {
            shard
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .entries
                .retain(|_, bucket| {
                    bucket.retain(|weak| weak.strong_count() != 0);
                    !bucket.is_empty()
                });
        }
    }
}

static DXIL_INTERNER: LazyLock<DxilInterner> = LazyLock::new(DxilInterner::new);

#[derive(Default)]
pub(crate) struct Dxil {
    bytes: Mutex<Option<ResidentDxil>>,
    entry: Option<CacheEntry>,
    digest: Option<blake3::Hash>,
    recipe: Option<TranslationKind>,
    primary: bool,
}

enum Eviction {
    Ineligible,
    Unverified,
    Evicted {
        owned_bytes: usize,
        freed_bytes: usize,
    },
}

impl Dxil {
    pub(crate) fn seal(&mut self, raw_bytes: Vec<u8>, pinned: bool) {
        if pinned || raw_bytes.is_empty() {
            self.entry = None;
        }
        let resident = if raw_bytes.is_empty() {
            self.digest = None;
            ResidentDxil::Plain(raw_bytes.into())
        } else {
            let digest = blake3::hash(&raw_bytes);
            self.digest = self.entry.as_ref().map(|_| digest);
            ResidentDxil::Interned(DXIL_INTERNER.intern(&raw_bytes, digest))
        };
        *self
            .bytes
            .get_mut()
            .unwrap_or_else(|error| error.into_inner()) = Some(resident);
    }

    fn seal_replacement(&mut self, raw_bytes: Arc<[u8]>) {
        self.entry = None;
        self.digest = None;
        *self
            .bytes
            .get_mut()
            .unwrap_or_else(|error| error.into_inner()) = Some(ResidentDxil::Plain(raw_bytes));
    }

    fn verified_reload(&self) -> Option<Arc<[u8]>> {
        let raw_bytes = self.entry.as_ref()?.read_dxil()?;
        (Some(blake3::hash(&raw_bytes)) == self.digest).then(|| raw_bytes.into())
    }

    fn lease_with(&self, recover: impl FnOnce() -> Option<Vec<u8>>) -> Option<Arc<[u8]>> {
        let mut current_state = self.bytes.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(raw_bytes) = &*current_state {
            return Some(raw_bytes.bytes().clone());
        }
        if let Some(raw_bytes) = self.verified_reload() {
            return Some(raw_bytes);
        }
        // A failed lookup can be a delete, a torn file, or a different record
        // written by another process. Coalesce recovery on this slot only.
        let failures = DXIL_RELOAD_FAILURES.fetch_add(1, Relaxed);
        let bytes = recover().map(Arc::<[u8]>::from);
        if failures == 0 {
            tracing::warn!(
                recovered = bytes.is_some(),
                "shader: DXIL cache reload failed, retried translation"
            );
        }
        if let Some(raw_bytes) = &bytes {
            if self.primary {
                KEPT[3].fetch_add(raw_bytes.len() as u64, Relaxed);
            }
            *current_state = Some(ResidentDxil::Plain(raw_bytes.clone()));
        }
        bytes
    }

    #[cfg(test)]
    pub(crate) fn lease(&self) -> Option<Arc<[u8]>> {
        self.lease_with(|| None)
    }

    #[cfg(test)]
    pub(crate) fn test_with_entry(record: CacheEntry, raw_bytes: Vec<u8>) -> Self {
        let mut slot = Self {
            entry: Some(record),
            ..Default::default()
        };
        slot.seal(raw_bytes, false);
        slot
    }

    #[cfg(test)]
    pub(crate) fn test_evict(&self) -> usize {
        match self.evict() {
            Eviction::Evicted { freed_bytes, .. } => freed_bytes,
            _ => panic!("verified entry was not evicted"),
        }
    }

    fn evict(&self) -> Eviction {
        if self.entry.is_none()
            || self
                .bytes
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .is_none()
        {
            return Eviction::Ineligible;
        }
        // Do not fault in a cache record under any shader-table or queue lock.
        if self.verified_reload().is_none() {
            return Eviction::Unverified;
        }
        let mut current_state = self.bytes.lock().unwrap_or_else(|error| error.into_inner());
        let Some(resident) = current_state.take() else {
            return Eviction::Ineligible;
        };
        let owned_bytes = resident.bytes().len();
        let freed_bytes = if resident.last_owner() {
            owned_bytes
        } else {
            0
        };
        drop(current_state);
        drop(resident);
        Eviction::Evicted {
            owned_bytes,
            freed_bytes,
        }
    }
}

impl Translated {
    fn seal_dxil(&mut self, empty_container: bool) {
        self.dxil.seal(
            mem::take(&mut self.host.dxil),
            self.replaced || empty_container || !shed_dxil_enabled(),
        );
    }

    pub(crate) fn dxil_bytes(&self, shader: &Shader) -> Option<Arc<[u8]>> {
        self.dxil.lease_with(|| {
            let mut renewed = self.dxil.recipe?.compile(&shader.container).ok()?;
            let raw_bytes = mem::take(&mut renewed.dxil);
            // A clean rebuild can legitimately produce a different DXIL
            // digest. Keep the published binding recipe only when it still
            // describes the regenerated code. Blob keys hash the new bytes.
            if renewed != self.host || raw_bytes.is_empty() {
                tracing::error!(stage = shader.stage, hash = %shader.hash, "shader: DXIL recovery changed pipeline bindings");
                return None;
            }
            Some(raw_bytes)
        })
    }
}

/// Root-budget translations made under explicit TLS overrides stay resident.
type RootBudgetShaders = Mutex<HashMap<[u8; 32], Option<Arc<Translated>>>>;
static WITHOUT_ULDC: OnceLock<RootBudgetShaders> = OnceLock::new();
/// Pure-native zero-GS `TOPO(19)` (`rect_list_ms` / `rect_expand_vs`) shader cache.
static RECT_VARIANTS: OnceLock<RootBudgetShaders> = OnceLock::new();

#[cfg(test)]
fn parse_shed_dxil(value: Option<&str>, ram_gib: Option<u64>) -> bool {
    parse_shed_dxil_with_low_memory(value, None, ram_gib)
}

fn parse_shed_dxil_with_low_memory(
    value: Option<&str>,
    low_memory: Option<&str>,
    ram_gib: Option<u64>,
) -> bool {
    match value
        .map(|this_value| this_value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("1" | "on" | "yes" | "true") => true,
        Some("0" | "off" | "no" | "false") => false,
        _ => match low_memory
            .map(|this_low_memory| this_low_memory.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("1" | "on" | "yes" | "true") => true,
            Some("0" | "off" | "no" | "false") => false,
            _ => ram_gib.is_some_and(|ram| ram <= 24),
        },
    }
}

fn shed_dxil_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        parse_shed_dxil_with_low_memory(
            env::var("VELO_SHED_DXIL").ok().as_deref(),
            env::var("VELO_LOW_MEMORY").ok().as_deref(),
            make::total_ram_gib(),
        )
    })
}

fn start_post_warmup() {
    let shed = shed_dxil_enabled();
    let name = if shed {
        "velo-shed-dxil"
    } else {
        "velo-post-warmup"
    };
    let spawned = Builder::new().name(name.into()).spawn(move || {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
        };
        // SAFETY: priority hint on this background thread.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
        if shed {
            shed_dxil();
        }
        ram_hooks::run_post_warmup_once();
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, "pipelines: could not start the post-warmup worker");
    }
}

fn shed_dxil() {
    if !shed_dxil_enabled() {
        return;
    }
    let shaders: Vec<_> = SHADERS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .flat_map(|mapping| mapping.values().cloned())
        .collect();
    let specialized: Vec<_> = WITHOUT_ULDC
        .get()
        .map(|cache| {
            cache
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .values()
                .flatten()
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let mut eligible = 0;
    let mut skipped = 0;
    let mut evicted = 0;
    let mut freed_bytes = 0;
    let mut inspect = |shader: &Translated, primary| match shader.dxil.evict() {
        Eviction::Ineligible => skipped += 1,
        Eviction::Unverified => {
            eligible += 1;
            skipped += 1;
        }
        Eviction::Evicted {
            owned_bytes,
            freed_bytes: freed,
        } => {
            eligible += 1;
            evicted += 1;
            freed_bytes += freed;
            if primary {
                KEPT[3].fetch_sub(owned_bytes as u64, Relaxed);
            }
        }
    };
    for shader in &shaders {
        if let Some(Some(translated)) = shader.translated.get() {
            inspect(translated, true);
        }
        for cell in [
            &shader.unreplaced,
            &shader.quad,
            &shader.rr_strip,
            &shader.rr_raw,
        ] {
            if let Some(Some(translated)) = cell.get() {
                inspect(translated, false);
            }
        }
    }
    for shader in &specialized {
        inspect(shader, false);
    }
    DXIL_INTERNER.prune();
    tracing::info!(
        eligible,
        skipped,
        evicted,
        freed_bytes,
        reload_failures = DXIL_RELOAD_FAILURES.load(Relaxed),
        "pipelines: shed translated DXIL"
    );
}

impl Shader {
    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        timed(
            &self.translated,
            || {
                let _ = cs_canon::cs_bank0();
                let zone = velo_tracy::zone!("shader translation", "{} {}", self.stage, self.hash);
                let active = shader_replace::has_active_replacement(&self.hash, self.stage);
                let save = env::var_os("VELO_SHADER_SAVE");
                let mut finished = if active && save.is_none() && let Some(t) = self.direct_replacement() {
                    Ok(t)
                } else if active {
                    emit::with_cs_bank0(CsBank0::default(), || {
                        emit::with_uldc_cs_s3_only(false, || emit::with_uldc_cs_s2_only(false, || {
                            emit::with_flat_table_uldc(false, || emit::with_promo_cbv_uldc(false, || emit::with_cs_single_root(false, || translate_with_overrides(&self.container, false))))
                        }))
                    })
                } else {
                    translate(&self.container, false)
                };
                drop(zone);
                // A program that does not translate, with a replacement whose interface is made
                // from the console layout (`shader_replace::without_translation`).
                let mut without = false;
                if let Err(e) = &finished
                    && let Some(t) = untranslated(&self.container, &self.hash, self.stage)
                {
                    tracing::debug!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: does not translate, its replacement is used without a translation"
                    );
                    finished = Ok(t);
                    without = true;
                }
                // `VELO_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(folder) = save {
                    let folder = PathBuf::from(folder);
                    let _ = fs::create_dir_all(&folder);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = fs::write(folder.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(this_finished) = &finished {
                        let _ = fs::write(folder.join(format!("{stem}.dxil")), &this_finished.host.dxil);
                    }
                }
                // Our own code for the program in place of the translation's, its bindings the
                // translation's (`shader_replace`); after the save, which keeps the translator's
                // output.
                match &mut finished {
                    Ok(this_finished) if this_finished.replaced => {} // Already validated and installed from the sidecars.
                    Ok(this_finished) => {
                        if self.stage == "pixel" && tonemap::wanted() {
                            tonemap::note_translation(&self.hash, &this_finished.host.dxil);
                        }
                        let applied = shader_replace::apply_with_meta(&self.hash, self.stage, &mut this_finished.host);
                        if let Some(applied) = applied {
                            this_finished.replaced = true;
                            this_finished.packed_shifts = !without && applied.packed_shifts;
                            this_finished.dxil.seal_replacement(applied.bytes);
                        } else {
                            this_finished.replaced = false;
                            this_finished.packed_shifts = !without;
                            if without {
                                finished = Err("it does not translate, and its replacement was refused".to_owned());
                            }
                        }
                    }
                    Err(_) => shader_replace::untranslated(&self.hash, self.stage),
                }
                if let Ok(this_finished) = &mut finished {
                    halves::translated(&self.hash, self.stage, &this_finished.host);
                    #[cfg(feature = "diagnostics")]
                    if let [made, left] = this_finished.host.lds_meetings
                        && made + left > 0
                    {
                        use std::sync::atomic::Ordering::Relaxed;
                        LDS_MEETINGS[0].fetch_add(1, Relaxed);
                        LDS_MEETINGS[1].fetch_add(u64::from(made), Relaxed);
                        LDS_MEETINGS[2].fetch_add(u64::from(left), Relaxed);
                        tracing::debug!(
                            hash = %self.hash,
                            made,
                            left,
                            "console waves in two host waves: LDS meetings made, and left out where no LDS write lies \
                             since they met"
                        );
                    }
                    KEPT[2].fetch_add(1, Ordering::Relaxed);
                    let length = this_finished.dxil.bytes.get_mut().unwrap_or_else(|this_error| this_error.into_inner())
                        .as_ref().map_or(this_finished.host.dxil.len(), |resident| resident.bytes().len());
                    KEPT[3].fetch_add(length as u64, Ordering::Relaxed);
                }
                match &finished {
                    Ok(t) => tracing::trace!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader: translated"
                    ),
                    Err(e) => tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: does not translate, its pipelines' draws are dropped"
                    ),
                }
                if let Some(e) = emit::live_quads_fell_back() {
                    tracing::debug!(
                        hash = %self.hash,
                        error = %e,
                        "killed lanes: leave at the kill in this program, which does not translate with them going on \
                         with their quad"
                    );
                }
                #[cfg(feature = "diagnostics")]
                if finished.is_ok() && self.stage == "pixel" {
                    let kills = emit::live_quad_kills(&self.container);
                    if kills > 0 {
                        use std::sync::atomic::Ordering::Relaxed;
                        LIVE_QUADS[0].fetch_add(1, Relaxed);
                        LIVE_QUADS[1].fetch_add(kills as u64, Relaxed);
                        tracing::trace!(hash = %self.hash, kills, "killed lanes go on with their quad");
                    }
                }
                #[cfg(feature = "diagnostics")]
                if finished.is_ok() {
                    use std::sync::atomic::Ordering::Relaxed;
                    for (index, n) in emit::lane_reads(&self.container).into_iter().enumerate() {
                        if n > 0 {
                            LANE_READS[2 * index].fetch_add(1, Relaxed);
                            LANE_READS[2 * index + 1].fetch_add(n as u64, Relaxed);
                        }
                    }
                }
                finished.ok().map(|mut this_finished| {
                    this_finished.dxil.primary = true;
                    if !this_finished.replaced {
                        this_finished.seal_dxil(self.container.is_empty());
                    }
                    Box::new(this_finished)
                })
            },
        )
        .map(Box::as_ref)
    }

    /// Only a fully declared replacement can avoid the translator. Probe the
    /// heap first, as in translate(), so both paths select the same variant.
    /// Any refusal falls back to normal translation, including the cache.
    fn direct_replacement(&self) -> Option<Translated> {
        crate::descriptor::host::probe_view_limit();
        if !shader_replace::has_independent_interface(&self.hash, self.stage) {
            return None;
        }
        let mut untranslated_result = untranslated(&self.container, &self.hash, self.stage)?;
        let applied =
            shader_replace::apply_with_meta(&self.hash, self.stage, &mut untranslated_result.host)?;
        untranslated_result.dxil.seal_replacement(applied.bytes);
        untranslated_result.replaced = true;
        untranslated_result.packed_shifts = false;
        Some(untranslated_result)
    }

    /// Pure translation of the console container without `shader_replace`,
    /// used only as a fallback if D3D12 refuses a pipeline built with a
    /// replaced shader (e.g. an incompatible/stale replacement pack).
    pub(crate) fn unreplaced_translated(&self) -> Option<&Translated> {
        timed(&self.unreplaced, || {
            if self.container.is_empty() {
                return None;
            }
            let zone = velo_tracy::zone!(
                "shader translation (unreplaced fallback)",
                "{} {}",
                self.stage,
                self.hash
            );
            let finished = translate(&self.container, false);
            drop(zone);
            match finished {
                Ok(mut this_finished) => {
                    this_finished.seal_dxil(false);
                    Some(Box::new(this_finished))
                }
                Err(e) => {
                    tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: unreplaced fallback does not translate"
                    );
                    None
                }
            }
        })
        .map(Box::as_ref)
    }

    /// A pixel program's quad mask variant, made on first use: its translation
    /// that begins by killing the pixels the draw's quad sample mask leaves out
    /// and is depth-tested after it runs
    /// (`velo_shader::emit::translate_quad_masked`). For a replaced pixel
    /// program, normal unmasked draws keep the fast HLSL replacement while
    /// quad-masked draws (such as stippled LOD cross-fades) translate the
    /// original console program with the quad mask intact. None for other
    /// stages or for a program that does not translate. Each failure is said once.
    /// Re-translates this shader with `W11-FLAT-TABLE-ULDC` and/or `W11-PROMO-CBV-ULDC`
    /// disabled for the exact 64-DWORD root-signature fallback guard in `pipeline::host`.
    pub(crate) fn translated_without_uldc_cache_key(
        digest: &str,
        quad: bool,
        drop_flat: bool,
        drop_promo: bool,
        preserve_stage_defaults: bool,
    ) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"velo-no-uldc-epoch2-v1");
        hasher.update(digest.as_bytes());
        hasher.update(&[
            u8::from(quad),
            u8::from(drop_flat),
            u8::from(drop_promo),
            u8::from(preserve_stage_defaults),
        ]);
        *hasher.finalize().as_bytes()
    }

    pub(crate) fn translated_without_uldc(
        &self,
        quad: bool,
        drop_flat: bool,
        drop_promo: bool,
        preserve_stage_defaults: bool,
    ) -> Option<Arc<Translated>> {
        let lookup_key = Self::translated_without_uldc_cache_key(
            &self.hash,
            quad,
            drop_flat,
            drop_promo,
            preserve_stage_defaults,
        );
        let or_initial = WITHOUT_ULDC.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(cached) = or_initial
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&lookup_key)
        {
            return cached.clone();
        }
        let created = if preserve_stage_defaults {
            // Leaving a mode alone keeps its stage-specific default, including
            // graphics S3 when the W11 compute-bank setting is disabled.
            let run = || {
                if drop_promo {
                    emit::with_promo_cbv_uldc(false, || {
                        translate_with_overrides(&self.container, quad)
                    })
                } else {
                    translate_with_overrides(&self.container, quad)
                }
            };
            if drop_flat {
                emit::with_flat_table_uldc(false, run)
            } else {
                run()
            }
        } else {
            // Exact `691ab69` fallback behavior when `VELO_W42_PS_ULDC_PRESERVE` is off.
            let flat = !drop_flat && emit::flat_table_uldc_enabled();
            let promo = !drop_promo && emit::promo_cbv_uldc_enabled();
            emit::with_flat_table_uldc(flat, || {
                emit::with_promo_cbv_uldc(promo, || translate_with_overrides(&self.container, quad))
            })
        }
        .ok()
        .map(|mut item| {
            item.seal_dxil(self.container.is_empty());
            Arc::new(item)
        });
        or_initial
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(lookup_key, created.clone());
        created
    }

    /// Cache key for a pure-native zero-GS `TOPO(19)` vertex shader translation.
    pub(crate) fn translated_rect_cache_key(
        digest: &str,
        chosen_mode: RectTransform,
        ps_cache_hash: u64,
    ) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"velo-zero-gs-rect-v1");
        hasher.update(digest.as_bytes());
        hasher.update(&[match chosen_mode {
            RectTransform::MeshShader => 1,
            RectTransform::ExpandTriangles => 2,
        }]);
        hasher.update(&ps_cache_hash.to_le_bytes());
        *hasher.finalize().as_bytes()
    }

    /// Pure-native zero-GS `TOPO(19)` translation of this vertex shader (`ms_6_6`
    /// or `vs_6_6`), cached per `(vs_hash, mode, ps_flat_and_primid_hash)`.
    pub(crate) fn translated_rect(
        &self,
        ps_dxil: Option<&[u8]>,
        chosen_mode: RectTransform,
    ) -> Option<Arc<Translated>> {
        if self.stage != "vertex" || self.container.is_empty() {
            return None;
        }
        let ps_details = emit::inspect_ps_for_rect(ps_dxil).ok()?;
        let lookup_key =
            Self::translated_rect_cache_key(&self.hash, chosen_mode, ps_details.cache_hash());
        let or_initial = RECT_VARIANTS.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(cached) = or_initial
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&lookup_key)
        {
            return cached.clone();
        }
        let created = (|| -> Option<Arc<Translated>> {
            use velo_shader::{Container, FourCC};
            let parse_result = Container::parse(&self.container).ok()?;
            let dxil_part = parse_result.part(FourCC::DXIL)?;
            let programs = velo_shader::native_programs(dxil_part.data).ok()?;
            let host = emit::translate_rect_list(&self.container, ps_dxil, chosen_mode).ok()?;
            let mut native_half_result = native_half(host, programs);
            native_half_result.seal_dxil(true);
            Some(Arc::new(native_half_result))
        })();
        or_initial
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(lookup_key, created.clone());
        created
    }

    pub(crate) fn quad_translated(&self) -> Option<&Translated> {
        timed(
            &self.quad,
            || {
                if self.stage != "pixel" || self.container.is_empty() {
                    return None;
                }
                let zone = velo_tracy::zone!("shader translation (quad mask variant)", "{}", self.hash);
                let finished = translate(&self.container, true);
                drop(zone);
                match finished {
                    Ok(mut this_finished) => {
                        let first = depth_first(&self.container);
                        let stores = this_finished.stores || this_finished.stores_images;
                        tracing::trace!(
                            hash = %self.hash,
                            depth_tested_first_on_the_console = first,
                            stores,
                            "quad mask variant: translated"
                        );
                        #[cfg(feature = "diagnostics")]
                        crate::draw::quad_variant_translated(first, stores);
                        this_finished.seal_dxil(false);
                        Some(Box::new(this_finished))
                    }
                    Err(e) => {
                        tracing::warn!(
                            hash = %self.hash,
                            error = %e,
                            "quad mask variant: does not translate, draws with a quad sample mask are drawn whole"
                        );
                        None
                    }
                }
            },
        ).map(Box::as_ref)
    }

    pub(crate) fn rr_strip(&self) -> Option<velo_shader::emit::RrStrip> {
        let digest = u64::from_str_radix(&self.hash, 16).ok()?;
        emit::rr_strip(digest, rr_rt_blend())
    }

    pub(crate) fn rr_strip_translated(&self) -> Option<&Translated> {
        timed(&self.rr_strip, || {
            if self.container.is_empty() {
                return None;
            }
            self.rr_strip()?;
            let zone = velo_tracy::zone!("shader translation (rr strip variant)", "{}", self.hash);
            let finished = translate_for(&self.container, TranslationKind::RrStrip(rr_rt_blend()), false);
            drop(zone);
            match finished {
                Ok(mut this_finished) => {
                    this_finished.seal_dxil(false);
                    Some(Box::new(this_finished))
                }
                Err(e) => {
                    tracing::warn!(hash = %self.hash, error = %e, "rr strip variant: does not translate, the stock program stays bound");
                    None
                }
            }
        }).map(Box::as_ref)
    }

    pub(crate) fn rr_raw_program(&self) -> Option<u64> {
        let digest = u64::from_str_radix(&self.hash, 16).ok()?;
        emit::rr_raw(digest).then_some(digest)
    }

    pub(crate) fn rr_raw_wanted(&self) -> Option<u64> {
        raw_program_when(state::preparing(), || self.rr_raw_program())
    }

    pub(crate) fn rr_raw_translated(&self) -> Option<&Translated> {
        timed(&self.rr_raw, || {
            self.rr_raw_translated_for(state::boot_keep())
        })
        .map(Box::as_ref)
    }

    pub(crate) fn rr_raw_translated_for(&self, keep: u16) -> Option<Box<Translated>> {
        if self.container.is_empty() {
            return None;
        }
        self.rr_raw_program()?;
        let zone = velo_tracy::zone!("shader translation (rr raw variant)", "{}", self.hash);
        let finished = translate_for(
            &self.container,
            TranslationKind::RrRaw(velo_shader::emit::RrRaw { keep }),
            false,
        );
        drop(zone);
        match finished {
            Ok(mut this_finished) => {
                this_finished.seal_dxil(false);
                Some(Box::new(this_finished))
            }
            Err(e) => {
                tracing::warn!(hash = %self.hash, keep, error = %e, "rr raw variant: does not translate, the stock program stays bound");
                None
            }
        }
    }
}

fn raw_program_when(preparing: bool, program: impl FnOnce() -> Option<u64>) -> Option<u64> {
    if preparing { program() } else { None }
}

/// Parses runtime `VELO_RR_RT_BLEND` policy (delegates to `velo-shader`, default `RrRtBlend::Off`).
#[cfg(test)]
pub(crate) fn parse_runtime_rr_rt_blend(value: Option<&str>) -> velo_shader::emit::RrRtBlend {
    emit::parse_rr_rt_blend(value)
}

/// The legacy denoiser override must yield before Beer RR prepares its pipelines.
pub(crate) fn rr_rt_blend() -> velo_shader::emit::RrRtBlend {
    if rrraw::requested() || rrraw::armed() {
        velo_shader::emit::RrRtBlend::Off
    } else {
        emit::rr_rt_blend()
    }
}

/// The time taken to have a shader's translation (or its quad mask
/// variant's), in ns since the start: by the thread that made it (with the
/// cache's read and the console program's parse; a variant's includes its
/// program's translation where that was made for it), and by threads that
/// waited for another's to be made. Read by the "host pipelines: all made" line.
pub(crate) static TRANSLATION_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `cell`'s translation, made by `init` on first use, its time counted in
/// [`TRANSLATION_NS`] unless it was there already.
#[inline]
fn timed<T>(cell: &OnceLock<Option<T>>, initial: impl FnOnce() -> Option<T>) -> Option<&T> {
    if let Some(t) = cell.get() {
        return t.as_ref();
    }
    timed_init(cell, initial)
}

#[cold]
#[inline(never)]
fn timed_init<T>(cell: &OnceLock<Option<T>>, initial: impl FnOnce() -> Option<T>) -> Option<&T> {
    let began = Instant::now();
    let mut made_here = false;
    let or_initial = cell.get_or_init(|| {
        made_here = true;
        initial()
    });
    let ns = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
    TRANSLATION_NS[usize::from(!made_here)].fetch_add(ns, Ordering::Relaxed);
    or_initial.as_ref()
}

/// Whether the console depth-tests the pixel program of `container` before it
/// runs (its depth control's test-before-the-program bit, 12, with no depth,
/// stencil or coverage export, bits 0 to 2 and 8). For the diagnostics'
/// counts: the translation declares such a program early depth and stencil
/// to the host unless its outputs' kinds forbid it (`velo_shader`
/// `lower::early_depth`), and its quad mask variant does not.
fn depth_first(container: &[u8]) -> bool {
    use velo_shader::{Container, FourCC, HwStage, native::StageIo};
    let Some(programs) = Container::parse(container)
        .ok()
        .and_then(|value| velo_shader::native_programs(value.part(FourCC::DXIL)?.data).ok())
    else {
        return false;
    };
    programs.iter().any(|p| {
        matches!((p.stage, &p.io), (HwStage::Ps, StageIo::Ps { db_shader_control, .. })
            if db_shader_control & 1 << 12 != 0 && db_shader_control & (0b111 | 1 << 8) == 0)
    })
}

/// The pixel stage of the quad mask variant of a pipeline that has none, for
/// its first stage `first` (`velo_shader::emit::quad_mask_ps`): it reads
/// nothing of the title's and stores nothing.
pub(crate) fn quad_mask_stage(first: &Shader) -> Option<Arc<Shader>> {
    let host = match emit::quad_mask_ps(&first.translated()?.dxil_bytes(first)?) {
        Ok(host) => host,
        Err(e) => {
            tracing::warn!(first = %first.hash, error = %e, "quad mask variant: no pixel stage made");
            return None;
        }
    };
    let translated = OnceLock::new();
    let mut shader = Translated {
        host,
        dxil: Dxil::default(),
        used: Vec::new(),
        stores: false,
        stores_by_address: false,
        stores_images: false,
        threads: None,
        replaced: false,
        packed_shifts: true,
    };
    shader.seal_dxil(true);
    let _ = translated.set(Some(Box::new(shader)));
    Some(Arc::new(Shader {
        stage: "pixel",
        // (not a program's hash: nothing is found by it)
        hash: format!("{}-quad-mask", first.hash),
        cull: first.cull,
        shadow: first.shadow,
        flicker_foliage: false,
        flicker_transform: false,
        container: catalog::ContainerBytes::default(),
        translated,
        unreplaced: OnceLock::new(),
        quad: OnceLock::new(),
        rr_strip: OnceLock::new(),
        rr_raw: OnceLock::new(),
    }))
}

/// For a program that does not translate, what its replacement binds when
/// the folder has one with an interface (`shader_replace::without_translation`),
/// and the console resources its code reads, as [`translate`] gives them.
fn untranslated(container: &[u8], digest: &str, stage: &str) -> Option<Translated> {
    use velo_shader::{Container, FourCC};
    let parse_result = Container::parse(container).ok()?;
    let programs = velo_shader::native_programs(parse_result.part(FourCC::DXIL)?.data).ok()?;
    use velo_shader::HwStage;
    let native = programs.iter().find(|p| {
        matches!(
            p.stage,
            HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
        )
    })?;
    let host = shader_replace::without_translation(digest, stage, native)?;
    Some(native_half(host, programs))
}

/// The translation of `container`, or with `quad_masked` its quad mask variant
/// (`velo_shader::emit::translate_quad_masked`).
fn translate(container: &[u8], quad_masked: bool) -> Result<Translated, String> {
    translate_for(container, TranslationKind::of(quad_masked), false)
}

fn translate_with_overrides(container: &[u8], quad_masked: bool) -> Result<Translated, String> {
    translate_for(container, TranslationKind::of(quad_masked), true)
}

fn translate_for(
    container: &[u8],
    category: TranslationKind,
    overrides: bool,
) -> Result<Translated, String> {
    use velo_shader::{Container, FourCC};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let map_error_result = Container::parse(container).map_err(|error| error.to_string())?;
    let programs = match map_error_result.part(FourCC::DXIL) {
        Some(piece) => {
            velo_shader::native_programs(piece.data).map_err(|error| error.to_string())?
        }
        None => Vec::new(),
    };
    // Scoped callers bypass the shared record in shedding mode. The
    // default cache key does not encode their thread-local root ABI.
    let (host, record) = if overrides && shed_dxil_enabled() {
        (
            category
                .compile(container)
                .map_err(|error| error.to_string())?,
            None,
        )
    } else {
        category.cached(container)?
    };
    let mut translated = native_half(host, programs);
    translated.dxil.entry = if overrides { None } else { record };
    translated.dxil.recipe = Some(category);
    Ok(translated)
}

/// [`Translated`] of `host` and the console programs of its container.
fn native_half(host: HostShader, programs: Vec<NativeProgram>) -> Translated {
    use velo_shader::HwStage;
    let stores = programs.is_empty() || programs.iter().any(stores);
    let stores_by_address = programs.is_empty() || programs.iter().any(stores_by_address);
    let stores_images = programs.is_empty() || programs.iter().any(stores_images);
    let threads = programs.iter().find_map(|program| match program.io {
        velo_shader::native::StageIo::Cs(cs) => Some(cs.threads),
        _ => None,
    });
    let consumed = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
            )
        })
        .map(|program| program.used)
        .unwrap_or_default();
    Translated {
        host,
        dxil: Dxil::default(),
        used: consumed,
        stores,
        stores_by_address,
        stores_images,
        threads,
        replaced: false,
        packed_shifts: true,
    }
}

/// The console's ray-tracing structure builder (`XboxBvhBuilder.dll`; its programs are the
/// ones with a spilled user-data table) never runs: its calls are answered by host structures
/// (`crate::bvh`), so its stages are dispatched only when those calls are not hooked. Its
/// pipelines are created by the DLL as any other; none gets a host pipeline, and a dispatch of
/// one is dropped (`draw.rs`).
/// Whether `shaders` are a pipeline of the structure builder.
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    use velo_shader::{Container, FourCC};
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    let Ok(c) = Container::parse(&shader.container) else {
        return false;
    };
    c.part(FourCC::DXIL)
        .and_then(|piece| velo_shader::native_programs(piece.data).ok())
        .is_some_and(|programs| programs.iter().any(spill::is_spilled))
}

/// Whether the title's pipeline `this` is one of the structure builder's.
pub(crate) fn is_builder(current: This) -> bool {
    !current.is_null() && pipeline(current).builder
}

/// Whether a console program can store to buffer memory: it has a buffer,
/// typed-buffer, scalar-memory, flat or global store or atomic, or code
/// that is not all known (an instruction of those kinds outside our table,
/// an indirect jump, code that does not decode). Stores to textures
/// (image instructions) and to the program's own scratch memory do not
/// count: neither reaches a buffer's host copy. After upstream #413,
/// which leaves scalar-memory stores out and counts image stores.
fn stores(program: &NativeProgram) -> bool {
    use velo_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|this_code| {
        let name = this_code.name();
        match this_code.encoding {
            Encoding::Mubuf
            | Encoding::Mtbuf
            | Encoding::Smem
            | Encoding::Flat
            | Encoding::Global => name.is_none_or(|this_name| {
                (this_name.contains("store") || this_name.contains("atomic"))
                    && !this_name.contains("scratch")
            }),
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

/// Whether a console program can store to a texture through unordered
/// access: an image store or atomic, or code that does not decode. With
/// [`stores`] these are all of a program's unordered-access writes.
fn stores_images(program: &NativeProgram) -> bool {
    use velo_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        matches!(i.encoding, Encoding::Mimg)
            && i.name()
                .is_none_or(|value| value.contains("store") || value.contains("atomic"))
    })
}

/// Whether a console program can store through a raw address (title
/// memory by address, `memory.rs`): a flat, global or scalar-memory store
/// or atomic, or code that is not all known. A program that reads by
/// address and stores only through its views writes no copy of title
/// memory by address.
fn stores_by_address(program: &NativeProgram) -> bool {
    use velo_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|this_code| {
        let name = this_code.name();
        match this_code.encoding {
            Encoding::Smem | Encoding::Flat | Encoding::Global => name.is_none_or(|this_name| {
                (this_name.contains("store") || this_name.contains("atomic"))
                    && !this_name.contains("scratch")
            }),
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    host: Arc<make::Pending>,
    /// Its quad mask variant's ([`quad_pipeline`]): the one queued at the
    /// start if the list had it (`make::listed`), else queued when a draw
    /// first asks for it.
    quad: OnceLock<Arc<make::Pending>>,
    /// Lazy `RectMode::GeometryShader` fallback for indexed or misaligned `TOPO(19)` draws.
    rect_gs: OnceLock<Box<host::HostPipeline>>,
    /// One of the ray-tracing structure builder's ([`of_builder`]): never made nor run.
    builder: bool,
    /// One of its shaders is in `VELO_SKIP_PIPELINES` ([`skipped_shader`]),
    /// decided once at creation rather than scanning on every draw/dispatch.
    skipped: bool,
    /// Runtime Depth of Field toggle action (`crate::dof`, #108). Purely runtime;
    /// never affects shader cache keys, PSO blob keys, or `VELO_SKIP_PIPELINES`.
    dof_action: crate::dof::Action,
}

/// Ready `CS_SkipComposite` (`0e0a8a266fe79a4a`) pending pipeline registered at
/// creation so `CS_Composite` can substitute it live when DoF is disabled (#108).
static DOF_SKIP_COMPOSITE: OnceLock<Arc<make::Pending>> = OnceLock::new();
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(current: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*current.cast::<Pipeline>() }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
/// Thread builder configured with the same stack size policy as pipeline
/// worker threads (translator threads may compile a pipeline on demand).
pub(crate) fn worker_builder() -> Builder {
    let mut builder = Builder::new();
    if let Some(stack) = make::worker_stack() {
        builder = builder.stack_size(stack);
    }
    builder
}

pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let pipeline_result = pipeline(this);
    if pipeline_result.bound.load(Ordering::Relaxed)
        || pipeline_result.bound.swap(true, Ordering::Relaxed)
    {
        return;
    }
    let frame = frame::current();
    for shader in &pipeline_result.shaders {
        tracing::trace!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "pipeline: first bind");
    }
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
pub(crate) fn host_pipeline<'a>(current: This) -> Option<&'a host::HostPipeline> {
    if current.is_null() {
        return None;
    }
    let pipeline_result = pipeline(current);
    if !dof::enabled() && pipeline_result.dof_action == crate::dof::Action::SubstituteSkipComposite
    {
        if let Some(sub) = DOF_SKIP_COMPOSITE
            .get()
            .and_then(|waiting| make::ready(waiting))
        {
            return Some(sub);
        }
    }
    make::ready(&pipeline_result.host)
}

/// Stable pipeline key and first shader hash for an indirect-drop report.
pub(crate) fn indirect_drop_identity(current: This) -> (Option<u128>, Option<u64>) {
    if current.is_null() {
        return (None, None);
    }
    let pipeline_result = pipeline(current);
    (
        u128::from_str_radix(pipeline_result.host.key(), 16).ok(),
        pipeline_result
            .shaders
            .first()
            .and_then(|shader| u64::from_str_radix(&shader.hash, 16).ok()),
    )
}

pub(crate) fn flicker_shader_class(current: This) -> Option<&'static str> {
    let shader = (!current.is_null())
        .then(|| pipeline(current))?
        .shaders
        .first()?;
    if shader.flicker_foliage {
        Some("foliage")
    } else {
        shader.flicker_transform.then_some("transform")
    }
}

/// Why a host pipeline lookup failed. If it became ready after the lookup,
/// the operation still missed it while it was being made.
pub(crate) fn indirect_missing(current: This) -> crate::list::indirect_drops::Reason {
    use crate::list::indirect_drops::Reason;
    if current.is_null() {
        Reason::NoPipeline
    } else if make::failed(&pipeline(current).host) {
        Reason::PipelineUnavailable
    } else {
        Reason::BeingMade
    }
}

/// The quad mask variant of a title pipeline's host pipeline: its pixel
/// program's variant in place of the program (`Shader::quad_translated`), or a
/// pixel stage that kills by the mask where it has none, and the sample mask
/// all enabled (the quad mask takes the pipeline's place). Queued on first use;
/// `None` while it is being made, or if it cannot be made.
pub(crate) fn quad_pipeline<'a>(current: This) -> Option<&'a host::HostPipeline> {
    if current.is_null() {
        return None;
    }
    let pipeline_result = pipeline(current);
    make::ready(
        pipeline_result
            .quad
            .get_or_init(|| make::shared(make::Pending::quad_of(&pipeline_result.host))),
    )
}

/// Lazy `RectMode::GeometryShader` fallback for a `RECTANGLES` (`TOPO(19)`)
/// pipeline when an indexed draw (possible arbitrary IB permutation) or
/// misaligned `ExpandTriangles` draw hits a zero-GS rect pipeline.
pub(crate) fn rect_gs_pipeline<'a>(current: This) -> Option<&'a host::HostPipeline> {
    if current.is_null() {
        return None;
    }
    let pipeline_result = pipeline(current);
    if let Some(existing) = pipeline_result.rect_gs.get() {
        return Some(existing);
    }
    let created = host::HostPipeline::make_with_zero_gs(
        &pipeline_result.shaders,
        pipeline_result.host.graphics.as_deref(),
        false,
        false,
    )?;
    let _ = pipeline_result.rect_gs.set(Box::new(created));
    pipeline_result.rect_gs.get().map(|rect_g| &**rect_g)
}

/// Host pipelines queued and not made yet.
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// Host pipelines, for the performance panel: made (compiled by the
/// driver) and loaded from the library since the start; being made now (our
/// translation and the driver's compile), and queued and not made yet.
pub(crate) fn host_counts() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        blobs::MADE.load(Relaxed),
        blobs::LOADED.load(Relaxed),
        make::making_now(),
        make::waiting(),
    ]
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(feature = "diagnostics")]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|digest| !digest.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "VELO_SKIP_PIPELINES: expects 16-digit shader hashes, this one is ignored"
                );
                None
            }
        })
        .collect()
}

fn skipped_shader(shaders: &[Arc<Shader>]) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = env::var("VELO_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    if hashes.is_empty() {
        return None;
    }
    // (`VELO_CULL_FIRST`) The culling chain is never skipped: draws would read another frame's counts.
    if cullfirst::on() && shaders.iter().any(|shader| shader.cull) {
        return None;
    }
    shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

pub(crate) fn captures_rr_surfaces(current: This) -> bool {
    !current.is_null()
        && pipeline(current)
            .shaders
            .first()
            .and_then(|shader| u64::from_str_radix(&shader.hash, 16).ok())
            .is_some_and(surfaces::captures)
}

/// Whether `this`'s first stage is the program `hash` (16 lower-case hex digits).
pub(crate) fn first_program_is(current: This, digest: &str) -> bool {
    !current.is_null()
        && pipeline(current)
            .shaders
            .first()
            .is_some_and(|shader| shader.hash == digest)
}

fn dof_skip_composite_ready() -> bool {
    DOF_SKIP_COMPOSITE
        .get()
        .is_some_and(|waiting| make::is_ready(waiting))
}

fn dof_should_skip(
    action: crate::dof::Action,
    dof_enabled: bool,
    skip_composite_ready: bool,
) -> bool {
    if dof_enabled {
        return false;
    }
    match action {
        crate::dof::Action::Skip => true,
        crate::dof::Action::SkipWhenComputeCompositeReady => skip_composite_ready,
        crate::dof::Action::Keep | crate::dof::Action::SubstituteSkipComposite => false,
    }
}

pub(crate) fn is_skipped(current: This) -> bool {
    if current.is_null() {
        return false;
    }
    let pipeline_result = pipeline(current);
    pipeline_result.skipped
        || dof_should_skip(
            pipeline_result.dof_action,
            dof::enabled(),
            dof_skip_composite_ready(),
        )
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_drop(current: This) {
    let reason = if current.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let pipeline_result = pipeline(current);
        skipped_shader(&pipeline_result.shaders)
            .map(|digest| format!("skipped shader {digest}"))
            .or_else(|| {
                dof_should_skip(
                    pipeline_result.dof_action,
                    dof::enabled(),
                    dof_skip_composite_ready(),
                )
                .then(|| "depth of field disabled (VELO_DOF=0)".to_owned())
            })
            .or_else(|| {
                let reason = make::missing(&pipeline_result.host);
                if reason.as_deref() == Some("being made") {
                    make::note_dropped(&pipeline_result.host);
                }
                reason
            })
    };
    if let Some(reason) = reason {
        note_why_of(current, reason);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_why(reason: String) {
    note_why_of(std::ptr::null_mut(), reason);
}

/// [`note_why`] for a draw or dispatch of `this`: its listing line names
/// the pipeline's programs (and whether they are the structure builder's).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_why_of(current: This, reason: String) {
    crate::capture::op(0, || {
        let mut text_line = format!("DROPPED {reason}");
        if !current.is_null() {
            let pipeline_result = pipeline(current);
            for shader in &pipeline_result.shaders {
                text_line.push_str(" | ");
                text_line.push_str(&shader.hash);
                if pipeline_result.builder {
                    text_line.push_str(" (the structure builder's)");
                }
            }
        }
        text_line
    });
    let mut drops = DROPS.lock().unwrap_or_else(|error| error.into_inner());
    *drops
        .get_or_insert_with(HashMap::new)
        .entry(reason)
        .or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|first, second| {
        second.1.cmp(&first.1).then_with(|| first.0.cmp(&second.0))
    });
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        slice::from_raw_parts(code.code, code.size)
    }))
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    graphics: Option<Arc<host::GraphicsState>>,
    mut record: created::Record,
    interface_id: *const Iid,
    current: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline: created");
    let rt0_blend = graphics
        .as_deref()
        .is_some_and(host::GraphicsState::rt0_blend_enabled);
    let dof_action = dof::action_for_hashes(
        shaders.iter().map(|this_shader| this_shader.hash.as_str()),
        rt0_blend,
    );
    let host = make::Pending::new(shaders.clone(), graphics);
    let builder = of_builder(&shaders);
    // The structure builder's are never made; every other is queued for
    // the workers now, and listed for the next start.
    let host = if builder || shaders.is_empty() {
        Arc::new(host)
    } else {
        for this_shader in &shaders {
            record.shader(this_shader);
        }
        created::note(host.key(), &record, &shaders);
        make::created(host)
    };
    if shaders.len() == 1 && shaders[0].hash == SKIP_COMPOSITE_HASH {
        let _ = DOF_SKIP_COMPOSITE.set(host.clone());
    }
    let quad = OnceLock::new();
    let skipped = skipped_shader(&shaders).is_some();
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        host,
        quad,
        rect_gs: OnceLock::new(),
        builder,
        skipped,
        dof_action,
        shaders,
        bound: AtomicBool::new(false),
    });
    object::hand_out(PIPELINE, pipeline, interface_id, &PIPELINE_IIDS, current)
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    descriptor: *const GraphicsHead,
    interface_id: *const Iid,
    current: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(descriptor) = (unsafe { descriptor.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&descriptor.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(
        shaders,
        None,
        created::Record::new(false),
        interface_id,
        current,
    )
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    descriptor: *const ComputeHead,
    interface_id: *const Iid,
    current: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(descriptor) = (unsafe { descriptor.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &descriptor.stage).into_iter().collect(),
        None,
        created::Record::new(false),
        interface_id,
        current,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    current: This,
    descriptor: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    interface_id: *const Iid,
    output: *mut This,
) -> HRESULT {
    create_compute(current, descriptor, interface_id, output)
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes before the next subobject.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types from 25 on are not sized yet.
fn subobject(category: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match category {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

/// Bytes of a subobject the reader uses, excluding its trailing alignment.
/// Blend and sample-description subobjects are padded to 8 bytes for the next
/// subobject, but the final subobject need not include that padding.
fn subobject_data_size(category: u32, padded_size: usize) -> usize {
    let data_size = match category {
        8 => mem::size_of::<Win32::Graphics::Direct3D12::D3D12_BLEND_DESC>(),
        17 => mem::size_of::<Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC>(),
        _ => return padded_size,
    };
    4 + data_size
}

/// The exclusive end of a subobject. A missing alignment tail is allowed
/// only when the subobject's data ends exactly at the end of the stream.
fn subobject_end(
    location: usize,
    padded_size: usize,
    data_size: usize,
    total: usize,
) -> Option<usize> {
    let data_end = location.checked_add(data_size)?;
    let padded_end = location.checked_add(padded_size)?;
    if padded_end <= total {
        Some(padded_end)
    } else {
        (data_end == total).then_some(data_end)
    }
}
/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    interface_id: *const Iid,
    current: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    let mut graphics = host::GraphicsState::default();
    let mut record = created::Record::new(true);
    let mut at = 0;
    while desc
        .size
        .checked_sub(at)
        .is_some_and(|remaining| remaining >= 8)
    {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject: of unknown size, the rest of the description is ignored"
            );
            break;
        };
        let data_size = subobject_data_size(kind, size);
        let Some(finish) = subobject_end(at, size, data_size, desc.size) else {
            tracing::warn!(
                kind,
                at,
                size,
                data_size,
                total = desc.size,
                "pipeline subobject: truncated, the description is rejected"
            );
            return E_INVALIDARG;
        };
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8.
            let code = unsafe { &*desc.stream.add(at + 8).cast::<Bytecode>() };
            shaders.extend(copy(stage, code));
        }
        // SAFETY: the subobject's data bytes, `data_size`, were checked above.
        unsafe {
            if graphics.read(kind, desc.stream.add(at)) {
                record.subobject(kind, desc.stream.add(at), data_size);
            }
        }
        at = finish;
    }
    hand_out(
        shaders,
        Some(Arc::new(graphics)),
        record,
        interface_id,
        current,
    )
}

extern "system" fn query(current: This, interface_id: *const Iid, output: *mut This) -> HRESULT {
    let located = object::is(interface_id, &PIPELINE_IIDS).then_some(current);
    object::answer(PIPELINE, interface_id, located, output)
}
extern "system" fn release(current: This) -> u32 {
    object::release_boxed::<Pipeline>(current)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

mod blobs;
#[cfg(test)]
pub(crate) use blobs::name_with_hdr as test_blob_name_with_hdr;
pub(crate) use blobs::{WindowsIdentity, set_windows_identity};
mod catalog;
mod created;
pub(crate) mod cs_canon;
pub(crate) mod dual;
pub(crate) mod gfx_canon;
pub(crate) mod host;
pub(crate) mod make;
pub mod precompile;
pub(crate) mod replaced;
mod roots;
pub(crate) mod samplers;

/// Has the blobs' writer append to the lists of the title's creations
/// (`blobs::save_soon`); called by the host's sweep.
pub(crate) fn save_lists_soon() {
    blobs::save_soon();
}

/// The pipelines' part of the report when the host device is removed
/// (`blobs::removal_note`).
pub(crate) fn removal_note() -> String {
    blobs::removal_note()
}

/// `dump` prints every thread's stack (`velo_loader::dump_stacks`); the
/// stall observer calls it once a run, at its second report of a stall
/// (`crate::stall`).
pub fn stacks_at_stall(dump: fn()) {
    stall::stacks_with(dump);
}

pub use created::{read_shader_containers, seed_pipelines};
pub use make::configure_graphics_pipeline_residency;

/// Keeps compiled host pipelines, and the list of the pipelines the title
/// creates, in `dir` (a folder of the cache) across runs.
pub fn use_pipeline_cache(folder: PathBuf) {
    blobs::use_pipeline_cache(folder);
}

/// The title's watchdog heartbeat is at `at` (`velo_loader::watchdog_heartbeat`):
/// while the title's threads wait for pipelines it is fed ([`make`]).
pub fn feed_watchdog_at(location: usize) {
    make::feed_watchdog_at(location);
}

/// Whether the title is kept at its menu while its pipelines are made
/// (`make::holding_input`).
pub fn holding_input() -> bool {
    make::holding_input()
}

/// Holds the calling title thread until every queued pipeline is made
/// (`make::wait_until_all_made`).
pub fn wait_until_all_made() {
    make::wait_until_all_made();
}

/// Before the host device is made (`blobs::prepare_host`).
pub(crate) fn prepare_host() {
    blobs::prepare_host();
}

/// At the end of a run: the pipelines' blobs still queued are written
/// (`blobs::end`), the title's creations the lists on disk lack
/// (`created::save`), and the shader translation packfile is flushed
/// (`shader_cache::flush`).
pub fn save_pipeline_cache() {
    save_pipeline_cache_with_timeout(EXIT_FLUSH_TIMEOUT);
}

pub(crate) fn save_pipeline_cache_with_timeout(timeout: Duration) {
    blobs::end_with_timeout(timeout);
    let _ = blobs::save_created_timeout(timeout);
    let _ = shader_cache::flush_timeout(timeout);
}

/// The diagnostics report's line of the pipeline blobs (`blobs::report`).
#[cfg(feature = "diagnostics")]
pub(crate) fn blobs_report() {
    blobs::report();
}

/// Pixel programs translated (or taken from the cache) whose killed lanes go on with their
/// quad, and their kills (`velo_shader::emit::live_quad_kills`).
#[cfg(feature = "diagnostics")]
static LIVE_QUADS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Compute programs translated (or taken from the cache), not replaced, whose console waves run
/// as two host waves that meet around their LDS accesses, with their meetings made and left out
/// (`velo_shader::emit::HostShader::lds_meetings`).
#[cfg(feature = "diagnostics")]
static LDS_MEETINGS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The diagnostics report's line of [`LDS_MEETINGS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn lds_meetings_report() {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "compute programs whose console waves are two host waves meeting around their LDS accesses: {} \
         translated since the start, {} meetings made in them and {} left out where no LDS write lies since \
         they met (each named in a line \"console waves in two host waves\")",
        LDS_MEETINGS[0].load(Relaxed),
        LDS_MEETINGS[1].load(Relaxed),
        LDS_MEETINGS[2].load(Relaxed)
    );
}

/// Programs translated (or taken from the cache) that read other lanes as the console's lanes, and
/// those instructions, by kind (`velo_shader::emit::lane_reads`): pixel reads within a quad,
/// compute samples with implicit derivatives, `ds_bpermute_b32` in a compute wave of 64.
#[cfg(feature = "diagnostics")]
static LANE_READS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// The diagnostics report's line of [`LANE_READS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn lane_reads_report() {
    use std::sync::atomic::Ordering::Relaxed;
    let n = |number: usize| LANE_READS[number].load(Relaxed);
    tracing::debug!(
        "cross-lane reads as the console's, translated since the start: pixel programs reading within their \
         quads through quad operations (helper lanes included) {} ({} reads); compute programs sampling by \
         gradients from their quads {} ({} samples); compute programs permuting within each half of a wave of \
         64 {} ({} permutes)",
        n(0),
        n(1),
        n(2),
        n(3),
        n(4),
        n(5)
    );
}

/// The diagnostics report's line of [`LIVE_QUADS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn live_quads_report() {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "pixel programs whose killed lanes go on with their quad (structure::live_quad_sources): {} \
         translated since the start, {} kills in them (each named in a line \"killed lanes go on \
         with their quad\")",
        LIVE_QUADS[0].load(Relaxed),
        LIVE_QUADS[1].load(Relaxed)
    );
}

#[cfg(test)]
mod stream_tests {
    use super::{subobject_data_size, subobject_end};

    #[test]
    fn stream_subobject_bounds_allow_only_missing_final_padding() {
        // Blend (336 padded, 332 read) and sample description (16 padded,
        // 12 read) may omit their final 4-byte alignment tail.
        assert_eq!(subobject_data_size(8, 336), 332);
        assert_eq!(subobject_data_size(17, 16), 12);
        assert_eq!(subobject_end(0, 336, 332, 336), Some(336));
        assert_eq!(subobject_end(0, 336, 332, 332), Some(332));
        assert_eq!(subobject_end(0, 16, 12, 12), Some(12));

        // Rasterizer's 48 bytes are its 4-byte type plus 44-byte data, not
        // trailing padding; other subobjects have no optional tail either.
        assert_eq!(subobject_data_size(10, 48), 48);
        assert_eq!(subobject_data_size(9, 8), 8);
        assert_eq!(subobject_end(0, 48, 48, 48), Some(48));
        assert_eq!(subobject_end(0, 8, 8, 8), Some(8));
        assert_eq!(subobject_end(8, 8, 8, 16), Some(16));

        // Partial padding is not enough to start another subobject.
        assert_eq!(subobject_end(0, 336, 332, 333), None);
        assert_eq!(subobject_end(0, 336, 332, 335), None);
        assert_eq!(subobject_end(0, 336, 332, 331), None);
        assert_eq!(subobject_end(0, 16, 12, 13), None);
        assert_eq!(subobject_end(0, 16, 12, 15), None);

        // Checked arithmetic still rejects wrapped offsets and ends.
        assert_eq!(subobject_end(usize::MAX, 8, 4, usize::MAX), None);
        assert_eq!(subobject_end(usize::MAX - 3, 8, 4, usize::MAX), None);
    }
}

#[cfg(test)]
pub(crate) struct TestPipeline(Box<Pipeline>);

#[cfg(test)]
impl TestPipeline {
    pub(crate) fn as_this(&self) -> This {
        std::ptr::from_ref(self.0.as_ref()) as This
    }
}

#[cfg(test)]
pub(crate) fn test_indirect_split_compute_pipeline(
    digest: &str,
    chosen_plan: host::Plan,
    mut translated: Translated,
) -> TestPipeline {
    translated.seal_dxil(true);
    let translated_lock = OnceLock::new();
    let _ = translated_lock.set(Some(Box::new(translated)));
    let shader = Arc::new(Shader {
        stage: "compute",
        hash: digest.to_owned(),
        cull: false,
        shadow: false,
        flicker_foliage: false,
        flicker_transform: false,
        container: catalog::ContainerBytes::default(),
        translated: translated_lock,
        unreplaced: OnceLock::new(),
        quad: OnceLock::new(),
        rr_strip: OnceLock::new(),
        rr_raw: OnceLock::new(),
    });
    let host = host::HostPipeline::test_indirect_split_compute(shader.clone(), chosen_plan, (0, 0));
    let shaders = vec![shader];
    let waiting = make::Pending::ready_for_test(shaders.clone(), host);
    TestPipeline(Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        shaders,
        bound: AtomicBool::new(true),
        host: waiting,
        quad: OnceLock::new(),
        rect_gs: OnceLock::new(),
        builder: false,
        skipped: false,
        dof_action: crate::dof::Action::Keep,
    }))
}

#[cfg(test)]
mod rr_raw_gate_tests {
    use super::*;

    fn named(digest: &str) -> Shader {
        Shader {
            stage: "compute",
            hash: digest.to_owned(),
            cull: false,
            shadow: false,
            flicker_foliage: false,
            flicker_transform: false,
            container: catalog::ContainerBytes::default(),
            translated: OnceLock::new(),
            unreplaced: OnceLock::new(),
            quad: OnceLock::new(),
            rr_strip: OnceLock::new(),
            rr_raw: OnceLock::new(),
        }
    }

    #[test]
    fn rr_raw_unset_flag_prepares_no_sibling_for_the_five_programs() {
        assert!(
            !crate::rrraw::state::preparing(),
            "the test process runs with VELO_RR_RAW unset"
        );
        for program in crate::rrraw::state::PROGRAMS {
            let shader = named(&format!("{program:016x}"));
            assert_eq!(
                shader.rr_raw_program(),
                Some(program),
                "the flag would change this program"
            );
            assert_eq!(shader.rr_raw_wanted(), None, "{program:016x}");
            assert!(
                shader.rr_raw.get().is_none(),
                "{program:016x}: nothing is translated for it"
            );
        }
        assert_eq!(
            named("4031c6c05fa7ec48").rr_raw_program(),
            None,
            "the plain resolve has no raw program"
        );
        assert_eq!(
            crate::rrraw::frame_token(),
            crate::rrraw::state::Token::STOCK
        );
    }

    #[test]
    fn rr_raw_unset_flag_is_read_before_any_stage_hash_is_parsed() {
        assert_eq!(
            raw_program_when(false, || panic!(
                "a boot that prepares nothing parses no stage hash"
            )),
            None
        );
        let parsed = std::cell::Cell::new(0);
        let program = || {
            parsed.set(parsed.get() + 1);
            Some(crate::rrraw::state::OPAQUE)
        };
        assert_eq!(
            raw_program_when(true, program),
            Some(crate::rrraw::state::OPAQUE),
            "the control: a preparing boot parses it"
        );
        assert_eq!(parsed.get(), 1);
    }

    #[test]
    fn rr_raw_programs_have_no_strip_variant_a_stock_frame_could_lose() {
        use velo_shader::emit::{RrRtBlend, rr_strip};
        for blend in [RrRtBlend::Off, RrRtBlend::Strip(0.5), RrRtBlend::Raw] {
            for program in crate::rrraw::state::PROGRAMS {
                assert_eq!(
                    rr_strip(program, blend),
                    None,
                    "{program:016x} under {blend:?}"
                );
            }
        }
        assert!(
            rr_strip(0x71883e40620a567a, RrRtBlend::Strip(0.5)).is_some(),
            "the control: a strip program has one"
        );
    }
}

#[cfg(test)]
pub(crate) mod shed_tests {
    use super::*;
    use std::env;
    use std::fs;
    use std::path::PathBuf;
    use std::process;
    use std::slice;
    use velo_shader::emit::HostShader;

    pub(crate) fn check_recreated_pipelines(
        compute_container: &[u8],
        dispatch: impl Fn(HostShader),
    ) {
        // Real guest shader fixtures with matching mesh and pixel signatures.
        let mesh = shader(
            "mesh",
            include_bytes!("../../velo-shader/tests/mesh-fp16-io/ms-fp16-pack2.bin"),
        );
        let pixel = shader(
            "pixel",
            include_bytes!("../../velo-shader/tests/mesh-fp16-io/ps-fp16-pack2.bin"),
        );
        let compute = shader("compute", compute_container);
        let graphics = host::GraphicsState::shed_test_state();
        let pair = [mesh.clone(), pixel.clone()];
        let build = || {
            blobs::test_pipeline_keys(|| {
                assert!(
                    host::HostPipeline::new(slice::from_ref(&compute), None, false).is_some(),
                    "compute PSO"
                );
                assert!(
                    host::HostPipeline::new(&pair, Some(&graphics), false).is_some(),
                    "base mesh PSO"
                );
                assert!(
                    host::HostPipeline::new(&pair, Some(&graphics), true).is_some(),
                    "quad mesh PSO"
                );
            })
        };
        let earlier = build();
        assert_eq!(earlier.len(), 3);

        let cs = compute.translated().unwrap();
        let ps = pixel.translated().unwrap();
        let quad = pixel.quad_translated().unwrap();
        let mesh_primary = mesh.translated().unwrap();
        let specialized = pixel
            .translated_without_uldc(false, true, true, true)
            .unwrap();
        assert!(
            specialized.dxil.entry.is_none(),
            "TLS overrides must not enter the shared bytecode cache"
        );
        let variants = [
            (cs, &compute),
            (ps, &pixel),
            (quad, &pixel),
            (mesh_primary, &mesh),
            (&specialized, &pixel),
        ];
        let expected: Vec<_> = variants
            .iter()
            .map(|&(item, shader)| blake3::hash(&item.dxil_bytes(shader).unwrap()))
            .collect();
        let run_dispatch = || {
            let mut host = cs.host.clone();
            host.dxil = cs.dxil_bytes(&compute).unwrap().to_vec();
            dispatch(host);
        };
        run_dispatch();
        let retained = KEPT[3].load(Relaxed);
        assert!(retained > 0);

        shed_dxil();
        assert!(KEPT[3].load(Relaxed) < retained);
        for (t, _) in &variants[..4] {
            assert!(
                t.dxil.bytes.lock().unwrap().is_none(),
                "ordinary variant must shed"
            );
        }
        assert!(specialized.dxil.bytes.lock().unwrap().is_some());
        assert_eq!(build(), earlier);
        for (&(t, shader), digest) in variants.iter().zip(expected) {
            assert_eq!(blake3::hash(&t.dxil_bytes(shader).unwrap()), digest);
        }

        let failures = DXIL_RELOAD_FAILURES.load(Relaxed);
        cs.dxil.entry.as_ref().unwrap().test_damage(None);
        quad.dxil
            .entry
            .as_ref()
            .unwrap()
            .test_damage(Some(b"truncated cache record"));
        assert_eq!(
            build(),
            earlier,
            "normal PSO creation must recover both broken shader records"
        );
        assert_eq!(DXIL_RELOAD_FAILURES.load(Relaxed), failures + 2);
        assert!(cs.dxil.bytes.lock().unwrap().is_some());
        assert!(quad.dxil.bytes.lock().unwrap().is_some());
        run_dispatch();
    }

    fn fixture(marker: &str) -> PathBuf {
        let file_path = env::temp_dir().join(format!("velo-shed-{}-{marker}", process::id()));
        fs::create_dir_all(&file_path).unwrap();
        file_path
    }

    #[test]
    fn shader_size_keeps_only_one_inline_translation() {
        assert!(std::mem::size_of::<Shader>() <= 700);
        let shader = super::shader("vertex", b"");
        assert!(shader.unreplaced_translated().is_none());
        assert!(shader.quad_translated().is_none());
        assert!(matches!(shader.unreplaced.get(), Some(None)));
        assert!(matches!(shader.quad.get(), Some(None)));
    }

    #[test]
    fn sealed_translations_share_exact_dxil_bytes() {
        let seal = |raw_bytes: &[u8]| {
            let mut dxil = Dxil::default();
            dxil.seal(raw_bytes.to_vec(), true);
            dxil
        };
        let seal_result = seal(b"identical bytes");
        let result = seal(b"identical bytes");
        let outcome = seal(b"different bytes");
        assert!(Arc::ptr_eq(
            &seal_result.lease().unwrap(),
            &result.lease().unwrap()
        ));
        assert!(!Arc::ptr_eq(
            &seal_result.lease().unwrap(),
            &outcome.lease().unwrap()
        ));
    }

    #[test]
    fn dxil_interner_checks_collisions_and_prunes_expired_owners() {
        let interner = DxilInterner::new();
        let digest = blake3::hash(b"inject a collision");
        let intern_result = interner.intern(b"first", digest);
        let result = interner.intern(b"second", digest);
        assert!(!Arc::ptr_eq(&intern_result.0, &result.0));
        assert!(Arc::ptr_eq(
            &result.0,
            &interner.intern(b"second", digest).0
        ));

        let holder = Arc::downgrade(&intern_result);
        let driver_lease = intern_result.0.clone();
        drop(intern_result);
        assert!(holder.upgrade().is_none());
        assert_eq!(Arc::strong_count(&driver_lease), 1);
        drop(driver_lease);
        interner.prune();
        let entries = &interner.shard(&digest).lock().unwrap().entries;
        assert_eq!(entries[digest.as_bytes()].len(), 1);
        drop(result);
        // Dropping a strong owner neither requires the table lock nor leaves
        // a strong byte owner indexed.
        assert!(entries[digest.as_bytes()][0].upgrade().is_none());
    }

    #[test]
    fn shed_dxil_preserves_shader_variants_and_pipeline_blob_keys() {
        assert!(parse_shed_dxil(None, Some(24)));
        assert!(!parse_shed_dxil(None, Some(25)));
        assert!(!parse_shed_dxil(None, None));
        assert!(parse_shed_dxil(Some("1"), Some(64)));
        assert!(!parse_shed_dxil(Some(" false "), Some(8)));
        assert!(!parse_shed_dxil_with_low_memory(None, Some("0"), Some(16)));
        assert!(parse_shed_dxil_with_low_memory(None, Some("1"), Some(64)));
        assert!(parse_shed_dxil_with_low_memory(None, None, Some(16)));
        assert!(!parse_shed_dxil_with_low_memory(
            Some("0"),
            Some("1"),
            Some(8)
        ));
        let file_path = fixture("variants");
        for variant in ["primary", "unreplaced", "quad", "canonical", "uldc"] {
            let code = variant.as_bytes();
            let record = crate::shader_cache::CacheEntry::for_test(file_path.join(variant), code);
            let slot = Dxil::test_with_entry(record, code.to_vec());
            let name =
                |code: &[u8]| blobs::name_with_hdr("graphics", b"root", &[code], "state", false);
            let earlier = name(&slot.lease().unwrap());
            assert_eq!(slot.test_evict(), code.len());
            let later = slot.lease().unwrap();
            assert_eq!(&*later, code);
            assert_eq!(name(&later), earlier);
            assert!(matches!(slot.evict(), Eviction::Ineligible));
        }
        for (variant, pin) in [
            ("replacement", true),
            ("synthetic", true),
            ("no-cache", false),
        ] {
            let mut slot = Dxil::default();
            if pin {
                slot.entry = Some(crate::shader_cache::CacheEntry::for_test(
                    file_path.join(variant),
                    variant.as_bytes(),
                ));
            }
            slot.seal(variant.as_bytes().to_vec(), pin);
            assert!(matches!(slot.evict(), Eviction::Ineligible));
            assert_eq!(&*slot.lease().unwrap(), variant.as_bytes());
        }
        fs::remove_dir_all(file_path).unwrap();
    }

    #[test]
    fn shed_dxil_concurrent_create_keeps_bytecode_alive() {
        let file_path = fixture("concurrent");
        let record = file_path.join("shader.dxil");
        let code = b"verified DXIL for a shader";
        let slot = Dxil::test_with_entry(
            crate::shader_cache::CacheEntry::for_test(record.clone(), code),
            code.to_vec(),
        );
        let digest = blake3::hash(code);
        let (claimed, claim) = std::sync::mpsc::channel();
        let (resume, resumed) = std::sync::mpsc::channel();
        std::thread::scope(|threads| {
            let slot = &slot;
            threads.spawn(move || {
                let raw_bytes = slot.lease().unwrap();
                claimed.send(()).unwrap();
                resumed.recv().unwrap();
                assert_eq!(blake3::hash(&raw_bytes), digest);
            });
            claim.recv().unwrap();
            assert!(
                matches!(slot.evict(), Eviction::Evicted { owned_bytes, freed_bytes: 0 } if owned_bytes == code.len())
            );
            assert!(matches!(slot.evict(), Eviction::Ineligible));
            assert_eq!(blake3::hash(&slot.lease().unwrap()), digest);
            fs::write(&record, b"truncated").unwrap();
            assert!(slot.lease().is_none());
            fs::remove_file(&record).unwrap();
            assert!(slot.lease().is_none());
            resume.send(()).unwrap();
        });
        fs::remove_dir(file_path).unwrap();
    }

    #[test]
    fn missing_quad_dxil_retranslates_from_its_guest_container() {
        let file_path = fixture("recover-quad");
        let record = file_path.join("quad.dxil");
        let pixel = shader(
            "pixel",
            include_bytes!("../../velo-shader/tests/mesh-fp16-io/ps-fp16-pack2.bin"),
        );
        let category = TranslationKind::Quad;
        let mut host = category.compile(&pixel.container).unwrap();
        let code = std::mem::take(&mut host.dxil);
        let entry = crate::shader_cache::CacheEntry::for_test(record.clone(), &code);
        let mut t = native_half(host, Vec::new());
        t.dxil = Dxil::test_with_entry(entry, code.clone());
        t.dxil.recipe = Some(category);
        assert!(
            matches!(t.dxil.evict(), Eviction::Evicted { owned_bytes, .. } if owned_bytes == code.len())
        );
        fs::remove_file(&record).unwrap();
        let recovered = t
            .dxil_bytes(&pixel)
            .expect("a shed shader must survive losing its disk copy");
        assert_eq!(recovered.as_ref(), code);
        assert!(Arc::ptr_eq(&recovered, &t.dxil_bytes(&pixel).unwrap()));
        fs::remove_dir(file_path).unwrap();
    }

    #[test]
    fn dof_compute_blur_only_skips_when_skip_composite_is_ready() {
        use crate::dof::Action;
        // DoF enabled: never skip any DoF action.
        assert!(!dof_should_skip(Action::Skip, true, true));
        assert!(!dof_should_skip(
            Action::SkipWhenComputeCompositeReady,
            true,
            true
        ));
        // DoF disabled: compute blur runs until CS_SkipComposite is compiled and ready.
        assert!(!dof_should_skip(
            Action::SkipWhenComputeCompositeReady,
            false,
            false
        ));
        assert!(dof_should_skip(
            Action::SkipWhenComputeCompositeReady,
            false,
            true
        ));
        // Blended pixel composites skip regardless of CS_SkipComposite; Keep / Substitute never skip.
        assert!(dof_should_skip(Action::Skip, false, false));
        assert!(!dof_should_skip(Action::Keep, false, true));
        assert!(!dof_should_skip(
            Action::SubstituteSkipComposite,
            false,
            true
        ));
        // An uncompiled Pending must not report ready.
        let waiting = make::Pending::new(Vec::new(), None);
        assert!(!make::is_ready(&waiting));
    }
    #[test]
    fn beer_rr_takes_precedence_over_an_explicit_legacy_blend() {
        use velo_shader::emit::RrRtBlend;

        const CASE: &str = "VELO_TEST_RAW_BLEND_POLICY";
        let Ok(case) = env::var(CASE) else {
            for raw_value in ["off", "1"] {
                let output = std::process::Command::new(env::current_exe().unwrap())
                    .args(["--exact", std::thread::current().name().unwrap()])
                    .env(CASE, raw_value)
                    .env("VELO_RR_RAW", raw_value)
                    .env("VELO_RR_RAW_TITLE", "beer")
                    .env("VELO_RR_RT_BLEND", "on")
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stdout)
                );
            }
            return;
        };
        let expected = if case == "1" {
            RrRtBlend::Off
        } else {
            RrRtBlend::Strip(0.0)
        };
        assert_eq!(super::rr_rt_blend(), expected);
    }

    #[test]
    fn runtime_rr_rt_blend_defaults_to_off_and_preserves_explicit_opt_ins() {
        use velo_shader::emit::{RrRtBlend, rr_strip};
        const RT_OPAQUE_HASHES: [u64; 3] = [
            0x7188_3e40_620a_567a,
            0x6338_1c32_50b2_87fa,
            0xff6f_df23_ce0b_9048,
        ];
        for off in [
            None,
            Some(""),
            Some("  "),
            Some("default"),
            Some("AUTO"),
            Some("off"),
            Some("stock"),
            Some("1"),
            Some("0.999"),
            Some("bogus"),
            Some("NaN"),
            Some("inf"),
        ] {
            let parsed = super::parse_runtime_rr_rt_blend(off);
            assert_eq!(parsed, RrRtBlend::Off, "{off:?}");
            for rt_opaque_hashe in RT_OPAQUE_HASHES {
                // With stock Off, zero stripped sibling PSOs are compiled or bound.
                assert_eq!(
                    rr_strip(rt_opaque_hashe, parsed),
                    None,
                    "{off:?} {rt_opaque_hashe:016x}"
                );
            }
        }
        for (raw_value, expected) in [
            ("on", RrRtBlend::Strip(0.0)),
            ("STRIP", RrRtBlend::Strip(0.0)),
            (" 0.5 ", RrRtBlend::Strip(0.5)),
            ("0.995", RrRtBlend::Strip(0.99)),
            ("raw", RrRtBlend::Raw),
            ("BYPASS", RrRtBlend::Raw),
            ("0", RrRtBlend::Raw),
            ("-0.5", RrRtBlend::Raw),
        ] {
            let parsed = super::parse_runtime_rr_rt_blend(Some(raw_value));
            assert_eq!(parsed, expected, "{raw_value}");
            for rt_opaque_hashe in RT_OPAQUE_HASHES {
                let strip = rr_strip(rt_opaque_hashe, parsed)
                    .expect("explicit opt-in must resolve RR strip");
                assert!(
                    strip.engaged(parsed, true, true),
                    "{raw_value} {rt_opaque_hashe:016x}"
                );
                assert!(
                    !strip.engaged(RrRtBlend::Off, true, true),
                    "{raw_value} {rt_opaque_hashe:016x}"
                );
            }
        }
    }
}
