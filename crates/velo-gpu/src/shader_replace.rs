//! Our own compiled shaders in place of the translator's output, chosen by
//! the title program's hash (the binding contract: `shaders/replace/README.md`).
//!
//! The folder ([`folder`]) is `VELO_SHADER_REPLACE=<folder>` when that is
//! set, else the first that exists of `shader-replace` in the executable's
//! folder (a distribution's layout), then the build tree's
//! `target\shader-replace`, where the build compiles the replacements
//! ([`candidates`] lists them).
//! `velo run` and `translate` stop at their start, with the folders
//! they looked for, when none is found or it cannot be read ([`open`]):
//! the programs the layer runs are those with their replacements.
//!
//! The folder holds `<hash>.<stage>.dxil`: the 16 hex digits the layer
//! prints for a program, and `vertex`, `pixel`, `compute` or `mesh`. Only
//! the code is replaced: the translation still runs (or comes from the
//! shader cache, which therefore never holds a replacement) and its
//! [`HostShader`] is kept, its `dxil` swapped for the file's bytes. So a
//! replacement binds a subset of what the translation binds; that is
//! checked against the container's `PSV0` at the program's first use.
//!
//! The folder is read once per process, at [`open`]; every file is checked
//! then and a file that is not a usable container is refused with one
//! line. A refused file, or a replacement whose bindings the host does not
//! declare, leaves the translation in place.
//!
//! Beside a container, `<hash>.<stage>.views` declares the structure views
//! the replacement traces with ray queries ([`View`]): what the translation
//! of a program in `sites::TABLE` declares when its walk is substituted, for
//! a program whose walk is not. [`apply`] adds them to the translation's
//! interface. A view declared with `positions` also has its top level's
//! instance array and the pool of the triangles' positions (`crate::rt`) and
//! the counters (`u252`) bound, for the replacement's position reads. A
//! `heap` line says the replacement also traces structures it picks from the
//! view heap by index, which the layer shows in their slots (`crate::rt`
//! "heap slots").
//!
//! A program that does not translate has no interface to take. Its
//! replacement comes with `<hash>.<stage>.interface` ([`Interface`]): the
//! interface is made from the console's layout and that file
//! ([`without_translation`]).

use crate::hdr;
use crate::rt::SLOT_INSTANCES;
use crate::rt::SLOT_POOL;
use crate::tonemap::COMPOSITE_VARIANTS;
use crate::tonemap::LAYER_CONSTANTS_REGISTER;
use crate::tonemap::LAYER_CONSTANTS_SPACE;
use std::collections::BTreeSet;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fmt;
use std::fmt::Formatter;
use std::fs;
use std::fs::DirEntry;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::time::UNIX_EPOCH;
use velo_shader::emit::StoreProvenance;
use velo_shader::emit::hdr_join;
use velo_shader::emit::sites;
use velo_shader::spill;

use velo_shader::emit::sites::{RTAS_VIEWS, SLOT_RT_COUNTS, SLOT_RTAS, USER_RTAS, is_rtas_slot};
use velo_shader::emit::{
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES,
    StaticSampler, USER_DATA_SPACE, USER_GROUP_BASE, UserData,
};
use velo_shader::{
    Container, DxilProgram, FourCC, HwStage, NativeProgram, ResourceType, RootType, ShaderKind,
};

/// The stages a replacement can be for, as the layer names them.
const STAGES: [(&str, ShaderKind); 4] = [
    ("vertex", ShaderKind::Vertex),
    ("pixel", ShaderKind::Pixel),
    ("compute", ShaderKind::Compute),
    ("mesh", ShaderKind::Mesh),
];

/// The layer's name of a translated program's stage.
pub fn stage_name(stage: HwStage) -> Option<&'static str> {
    match stage {
        HwStage::Vs => Some("vertex"),
        HwStage::Ps => Some("pixel"),
        HwStage::Cs => Some("compute"),
        HwStage::Ms => Some("mesh"),
        _ => None,
    }
}

/// A resource bound by register, as `PSV0` lists it.
#[derive(Debug, Clone, Copy)]
struct Binding {
    /// PSV resource type: 1 sampler, 2 CBV, 3 to 5 SRV (typed, raw,
    /// structured), 6 to 9 UAV (the same, and structured with a counter).
    kind: u32,
    space: u32,
    lower: u32,
    upper: u32,
    /// Whether the resource is a `RaytracingAccelerationStructure` (DXIL
    /// resource kind 16, in the records of `PSV0` version 1 and later; a raw
    /// SRV by its type).
    structure: bool,
}

/// DXIL's resource kind of a `RaytracingAccelerationStructure`.
const KIND_STRUCTURE: u32 = 16;

/// A structure view a replacement declares: the host top level bound at
/// `t<SLOT_RTAS + k> space1` is the one the title's view names that begins
/// at dword `dword` of the descriptor table at root parameter `slot`, as the
/// translation of a substituted walk declares it (`emit::sites`: root SRV
/// `SLOT_RTAS + k` and a user-data dword of kind `USER_RTAS + k` naming the
/// table and dword, which the shader does not read).
///
/// With `positions` (the word after the dword): also the root UAVs
/// `u<SLOT_INSTANCES + k> space1`, the instance array of that top level,
/// `u<SLOT_POOL> space1`, the pool of the bottom levels' copies of their
/// triangles' positions, and `u<SLOT_RT_COUNTS> space1`, the counters the
/// replacement adds to (`crate::rt::POSITION_COUNTS_AT`), all read only but
/// the counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    k: u8,
    slot: u8,
    dword: u32,
    positions: bool,
}

impl fmt::Display for Binding {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let (class, subject) = match self.kind {
            4 if self.structure => ('t', "ray-tracing structure"),
            1 => ('s', "sampler"),
            2 => ('b', "constant buffer"),
            3 => ('t', "typed SRV"),
            4 => ('t', "raw SRV"),
            5 => ('t', "structured SRV"),
            6 => ('u', "typed UAV"),
            7 => ('u', "raw UAV"),
            8 => ('u', "structured UAV"),
            9 => ('u', "structured UAV with a counter"),
            _ => ('?', "resource of unknown type"),
        };
        write!(formatter, "{subject} {class}{}", self.lower)?;
        if self.upper != self.lower {
            write!(formatter, "..{}", self.upper)?;
        }
        write!(formatter, " space{}", self.space)
    }
}

/// A compact key for the replacement filename's 16 hexadecimal digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ReplacementHash(u64);

impl ReplacementHash {
    fn parse(digest: &str) -> Option<Self> {
        if digest.len() != 16
            || !digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return None;
        }
        u64::from_str_radix(digest, 16).ok().map(Self)
    }
}

/// A usable file of the folder.
struct File {
    store_provenance: StoreProvenance,
    path: PathBuf,
    /// The container, its digest set if the file's did not match.
    bytes: Arc<[u8]>,
    /// Whether the file's digest was wrong (zero: compiled without
    /// validation) and was set.
    digest_set: bool,
    bindings: Vec<Binding>,
    /// The structure views its `.views` file declares (none without one).
    views: Vec<View>,
    /// Its `.views` file has a `heap` line: it picks structures from the view heap.
    heap: bool,
    /// Whether the replacement unpacks raw-view shifts from `SLOT_TABLES` (`t252`) bits 28..29
    /// (`packed_shifts.txt`), so `draw.rs` keeps packed shifts intact instead of stripping them.
    packed_shifts: bool,
    /// Whether draws with a quad sample mask of this replaced pixel program run the translation's
    /// quad mask variant (`quad_fallback.txt`).
    quad_fallback: bool,
    /// Whether this replacement reads its tables through the translation's v1 table ABI
    /// (`v1_table_abi.txt`), preserving `half_views`/`half_accesses`/`slot_views` instead of
    /// forcing `EVERY_ENTRY`.
    v1_table_abi: bool,
    /// Its `.interface` file, for a program that does not translate.
    interface: Option<Interface>,
    /// Same program and interface compiled for the 2M-slot descriptor heap.
    wide: Option<Box<File>>,
    /// Sidecar `-Od` build for drivers whose compiler OOMs on the `-O3` binary.
    od: Option<Box<File>>,
    /// Same program compiled at shader model 6.10 (`6_10` in the folder),
    /// used where the host device runs that model ([`code`]).
    at_6_10: Option<Box<File>>,
}

/// The usable files of the folder, or why the folder was not read.
static FOLDER: OnceLock<Result<HashMap<(ReplacementHash, &'static str), File>, String>> =
    OnceLock::new();

/// The folder of the containers compiled at shader model 6.10.
const AT_6_10: &str = "6_10";

/// Whether the host device runs shader model 6.10.
static TRIANGLE_POSITIONS: OnceLock<bool> = OnceLock::new();

/// Whether a replacement in use reads the pool of positions ([`positions_read`]).
static POSITIONS_READ: OnceLock<bool> = OnceLock::new();

/// Said once by the host when its device is made. Before (and in `translate`) the folder's
/// own containers are used.
pub(crate) fn set_triangle_positions(supported: bool) {
    let set = *TRIANGLE_POSITIONS.get_or_init(|| supported);
    let at_6_10 = FOLDER
        .get()
        .and_then(|value| value.as_ref().ok())
        .map_or(0, |value| {
            value.values().filter(|item| item.at_6_10.is_some()).count()
        });
    tracing::info!(
        supported = set,
        replacements_at_6_10 = at_6_10,
        "host device: shader model 6.10 (triangle corners from the structure)"
    );
}

/// Whether the host device runs shader model 6.10 triangle-corner queries on
/// BLAS acceleration structures (`set_triangle_positions`).
pub(crate) fn triangle_positions() -> bool {
    TRIANGLE_POSITIONS.get().copied().unwrap_or(false)
}

/// The container used for a usable file: its shader model 6.10 compile where the host device
/// runs that model, else its own.
fn code(file: &File) -> &File {
    match &file.at_6_10 {
        Some(location) if triangle_positions() => location,
        _ => file,
    }
}

/// Whether translated shaders or an external override read the triangle positions pool.
pub(crate) fn positions_read() -> bool {
    if !triangle_positions() {
        return true;
    }
    *POSITIONS_READ.get_or_init(|| {
        let read = FOLDER
            .get()
            .and_then(|value| value.as_ref().ok())
            .is_some_and(|files| {
                files.values().any(|file| {
                    let selected = pick_heap_variant(file).unwrap_or(file);
                    reads_positions(code(selected))
                })
            });
        tracing::info!(
            read,
            "shader replacements: the triangles' positions read from the layer's copies"
        );
        read
    })
}

static REPLACEMENTS_READ_POSITIONS: OnceLock<bool> = OnceLock::new();

pub(crate) fn replacements_read_positions() -> bool {
    let folder = FOLDER.get();
    if folder.is_none() {
        return true;
    }
    *REPLACEMENTS_READ_POSITIONS.get_or_init(|| {
        let read = read_positions_in(folder);
        tracing::info!(
            read,
            "shader replacements: a variant of one binds the triangles' positions pool"
        );
        read
    })
}

fn read_positions_in(
    folder: Option<&Result<HashMap<(ReplacementHash, &'static str), File>, String>>,
) -> bool {
    match folder {
        Some(Ok(files)) => files.values().any(reads_positions_in_any_variant),
        _ => true,
    }
}

fn reads_positions_in_any_variant(file: &File) -> bool {
    reads_positions(file)
        || [&file.wide, &file.od, &file.at_6_10]
            .into_iter()
            .flatten()
            .any(|variant| reads_positions_in_any_variant(variant))
}

/// Programs replaced; files refused (when the folder was read, or at a
/// program's first use); files whose program does not translate.
static REPLACED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static UNTRANSLATED: AtomicU64 = AtomicU64::new(0);
/// Programs replaced without a translation (an interface from the layout and the file).
static WITHOUT: AtomicU64 = AtomicU64::new(0);
static REFUSED_NAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());
static EXCLUDED_NVIDIA_NAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn record_refused(record: String) {
    let mut refused_names = REFUSED_NAMES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if !refused_names.contains(&record) && refused_names.len() < 512 {
        refused_names.push(record);
    }
}

fn record_excluded_nvidia(digest: &str) {
    let mut excluded_nvidia_names = EXCLUDED_NVIDIA_NAMES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if !excluded_nvidia_names
        .iter()
        .any(|excluded_nvidia_name| excluded_nvidia_name == digest)
        && excluded_nvidia_names.len() < 128
    {
        excluded_nvidia_names.push(digest.to_owned());
    }
}

/// The programs whose replacement in use picks structures from the view heap, by hash.
static HEAP: Mutex<Vec<ReplacementHash>> = Mutex::new(Vec::new());
/// Fast-path flag: false while [`HEAP`] is empty so [`heap_structures`] avoids locking and hex-parsing.
static HEAP_NONEMPTY: AtomicBool = AtomicBool::new(false);

/// What `<hash>.<stage>.interface` declares, one per line (`#` begins a comment):
/// - `user <index> group-base`: user-data dword `index` is the number of the first thread
///   group in x (`USER_GROUP_BASE`), which a dispatch in parts sets;
/// - `strides`: the root SRV `t<SLOT_STRIDES> space1`, the stride table of the view heap's
///   buffer views, which also has those views made ready for the dispatch;
/// - `sampler <n> <w0> <w1> <w2> <w3> [compare]`: the immediate sampler `s<n> space0`, the
///   console's four sampler words in hex (a comparison sampler with `compare`), `n` from 0
///   without gaps.
///
/// The rest of the interface is the console layout's (see [`without_translation`]).
#[derive(Debug, Clone, Default)]
struct Interface {
    group_base: Option<u32>,
    strides: bool,
    samplers: Vec<([u32; 4], bool)>,
}

fn entry(digest: &str, stage: &str) -> Option<&'static File> {
    let stage = STAGES.iter().find(|this_stage| this_stage.0 == stage)?.0;
    let digest = ReplacementHash::parse(digest)?;
    files().get(&(digest, stage))
}

fn pick_heap_variant(file: &File) -> Option<&File> {
    if velo_shader::emit::view_heap_limit() == (1 << 21) - 1 {
        return file.wide.as_deref();
    }
    Some(file)
}

/// The usable file for program `hash` of `stage`.
fn file(digest: &str, stage: &str) -> Option<&'static File> {
    entry(digest, stage).and_then(pick_heap_variant)
}

/// Reads the folder, once. Called at the start of `velo run` and
/// `translate`, before the first shader cache build.
pub fn open() -> Result<(), String> {
    let _ = hdr::hdr_enabled();
    FOLDER
        .get_or_init(|| {
            if switched_off() {
                tracing::info!(
                    "shader replacements: off (VELO_SHADER_REPLACE=0), every shader is the translation's"
                );
                return Ok(HashMap::new());
            }
            let _ = sig_guard_enabled();
            match folder()? {
                Some(dir) => read(&dir).map(compact),
                None => Ok(HashMap::new()),
            }
        })
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

/// `VELO_SHADER_REPLACE=0` (or `off`): no replacement is read and every
/// shader is the translation's, to tell a fault that goes with a
/// replacement from one that does not without moving the folder.
pub(crate) fn switched_off() -> bool {
    env::var("VELO_SHADER_REPLACE").is_ok_and(|value| off_value(&value))
}

/// Whether a `VELO_SHADER_REPLACE` value is an off value: `0`, `off` or
/// `none`, in any case, the spaces around it left out. (`OFF` was taken
/// for a folder of that name, and `velo run` stopped at the start.)
fn off_value(value: &str) -> bool {
    let value = value.trim();
    ["0", "off", "none"]
        .iter()
        .any(|off| value.eq_ignore_ascii_case(off))
}

/// The folder a `VELO_SHADER_REPLACE` value names, the spaces around it
/// left out: a cmd line's `set X=<folder> && ...` keeps the one before
/// `&&`, no Windows name ends in a space, and the folder with it could not
/// be read, which stopped `velo run` at the start. Spaces alone name none
/// (the default folders are looked for, as when it is unset).
fn named_folder(value: &std::ffi::OsStr) -> Option<PathBuf> {
    match value.to_str() {
        Some(contents) => Some(contents.trim())
            .filter(|item| !item.is_empty())
            .map(PathBuf::from),
        None => Some(PathBuf::from(value)),
    }
}

/// The usable files, read by [`open`] at the start.
fn files() -> &'static HashMap<(ReplacementHash, &'static str), File> {
    FOLDER
        .get()
        .and_then(|value| value.as_ref().ok())
        .expect("shader_replace::open succeeded at the start")
}

pub(crate) fn identity() -> [u8; 32] {
    static IDENTITY: OnceLock<[u8; 32]> = OnceLock::new();
    *IDENTITY.get_or_init(|| {
        let mut digest = blake3::Hasher::new();
        digest.update(b"velo-shader-replace-identity-v1\0");
        let mut consumed: Vec<_> = files().iter().collect();
        consumed.sort_by_key(|((replaced, stage), _)| (replaced.0, *stage));
        for ((replaced, stage), file) in consumed {
            digest.update(&replaced.0.to_le_bytes());
            digest.update(stage.as_bytes());
            file_identity(&mut digest, Some(file));
        }
        if !switched_off()
            && let Ok(Some(dir)) = folder()
        {
            listing_identity(&mut digest, &dir, &dir);
        }
        *digest.finalize().as_bytes()
    })
}

fn file_identity(digest: &mut blake3::Hasher, file: Option<&File>) {
    let Some(file) = file else {
        digest.update(&[0]);
        return;
    };
    digest.update(&[
        1,
        u8::from(file.digest_set),
        u8::from(file.heap),
        u8::from(file.packed_shifts),
        u8::from(file.quad_fallback),
        u8::from(file.v1_table_abi),
    ]);
    digest.update(&(file.bytes.len() as u64).to_le_bytes());
    digest.update(&file.bytes);
    for variant in [&file.wide, &file.od, &file.at_6_10] {
        file_identity(digest, variant.as_deref());
    }
}

fn listing_identity(digest: &mut blake3::Hasher, root: &Path, folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(DirEntry::file_name);
    for record in entries {
        let file_path = record.path();
        let Ok(meta) = record.metadata() else {
            continue;
        };
        let relative = file_path.strip_prefix(root).unwrap_or(&file_path);
        digest.update(relative.as_os_str().as_encoded_bytes());
        digest.update(&[0]);
        if meta.is_dir() {
            listing_identity(digest, root, &file_path);
            continue;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |value| value.as_nanos());
        digest.update(&meta.len().to_le_bytes());
        digest.update(&modified.to_le_bytes());
    }
}

/// Active replacements that cannot be used with the wide descriptor heap.
pub(super) fn missing_wide_variants() -> usize {
    FOLDER
        .get()
        .and_then(|folder| folder.as_ref().ok())
        .map_or(0, |files| {
            files.values().filter(|file| file.wide.is_none()).count()
        })
}

/// The replacements' folder: `VELO_SHADER_REPLACE` when set (and not
/// [`switched_off`]), else the
/// first that exists of [`candidates`].
fn folder() -> Result<Option<PathBuf>, String> {
    if let Some(dir) = env::var_os("VELO_SHADER_REPLACE")
        .as_deref()
        .and_then(named_folder)
    {
        return Ok(Some(dir));
    }
    let exe = env::current_exe().map_err(|error| {
        format!("no replacement shaders: the executable's folder is not known ({error})")
    })?;
    let location = exe.parent().unwrap_or(Path::new("."));
    Ok(candidates(location).into_iter().find(|dir| dir.is_dir()))
}

/// Where the replacements' folder is looked for, in order, from the
/// executable's folder `at`: beside the executable (a distribution's
/// layout), then the build tree's `target\shader-replace`, which `build.rs`
/// writes: one level up from `target\<profile>\` (a plain `cargo build`,
/// as the README builds) and two levels up from `target\<target>\<profile>\`
/// (a build with `--target`).
fn candidates(file_path: &Path) -> Vec<PathBuf> {
    [
        Some(file_path),
        file_path.parent(),
        file_path.parent().and_then(Path::parent),
    ]
    .into_iter()
    .flatten()
    .map(|item| item.join("shader-replace"))
    .collect()
}

/// Replacements left out when the host GPU is NVIDIA's, with what goes
/// wrong: the translation of the title's program is used instead.
///
/// Note: `191ecaed66eea3b1` (`CS_ShadowRenderTiledCascades`) is intentionally NOT
/// listed here because [`nvidia_shadow_policy`] handles Blackwell `-Od` selection
/// while preserving `-O3` on Ada/Ampere/Turing.
const NOT_ON_NVIDIA: &[(&str, &str)] = &[
    // The projected-decal programs: with these on NVIDIA, car paint took
    // stripes and ribs of other decals, specks, and blocky ground tyre marks.
    // Leaving only these four out restores clean paint while keeping smooth shadows.
    ("1f1fbd86759b3da2", DECALS), // CS_ProjDecalReduceClassification_Scalarized
    ("b96880482a17f632", DECALS), // CS_ProjDecalReduceClassification_Vectorized
    ("c4183d3cbee28e8e", DECALS), // CS_ProjDecalResolve_Vectorized
    ("e4a9f58e3acfcf7b", DECALS), // CS_ProjDecalResolve_Scalarized
];

const DECALS: &str = "projected decals came out on the wrong surfaces: striped or green car paint, blocky tyre marks";

/// `VELO_SHADER_REPLACE_NVIDIA=all`: [`NOT_ON_NVIDIA`] is used on NVIDIA
/// too, to try them with another driver.
fn keep_all_on_nvidia() -> bool {
    env::var("VELO_SHADER_REPLACE_NVIDIA")
        .is_ok_and(|value| value.trim().eq_ignore_ascii_case("all"))
}

/// Whether the GPU the host device is made on is NVIDIA's: DXGI's first
/// adapter, which `D3D12CreateDevice` takes with no adapter given.
fn nvidia_host() -> bool {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    // SAFETY: read-only DXGI queries.
    unsafe {
        CreateDXGIFactory1::<IDXGIFactory1>()
            .and_then(|factory| factory.EnumAdapters1(0))
            .and_then(|adapter| adapter.GetDesc1())
            .is_ok_and(|descriptor| descriptor.VendorId == 0x10de)
    }
}

fn read(folder: &Path) -> Result<HashMap<(String, &'static str), File>, String> {
    let (files, rejected) = read_with_effects(
        folder,
        crate::tonemap::wanted(),
        crate::tonemap::vignette_off(),
        hdr::hdr_enabled(),
        hdr_join::cache_tag,
    )?;
    REFUSED.fetch_add(rejected, Relaxed);
    Ok(files)
}

fn joined_variant(name: &str, tonemap: bool, join_tag: impl Fn(u64) -> Option<u64>) -> bool {
    let Some(marker) = name
        .split('.')
        .next()
        .and_then(|digest| u64::from_str_radix(digest, 16).ok())
        .and_then(join_tag)
    else {
        return false;
    };
    let legacy_header_composite = name.ends_with(".pixel.hdr.dxil")
        || name.ends_with(".pixel.views")
        || name.ends_with(".pixel.interface");
    marker != 43 || !(tonemap && legacy_header_composite)
}

fn read_with_effects(
    dir: &Path,
    tonemap: bool,
    vignette_off: bool,
    header_output: bool,
    join_tag: impl Fn(u64) -> Option<u64>,
) -> Result<(HashMap<(String, &'static str), File>, u64), String> {
    let mut files = HashMap::new();
    let mut refused = 0u64;
    let entries = fs::read_dir(dir).map_err(|error| {
        format!(
            "the replacement shaders' folder {} cannot be read: {error}",
            dir.display()
        )
    })?;
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .filter(|item| !item.file_name().as_encoded_bytes().starts_with(b"._"))
        .map(|item| item.path())
        .filter(|item| item.is_file())
        .collect();
    let found = paths.len();
    paths.retain(|this_path| {
        !this_path
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|value| joined_variant(value, tonemap, &join_tag))
    });
    if paths.len() < found {
        tracing::info!(
            left_out = found - paths.len(),
            "shader replacements: composites the native HDR and vignette join owns are left to it, so the F10 \
             HDR and vignette settings apply"
        );
    }
    if paths.is_empty() {
        return Ok((files, refused));
    }
    let mut excluded: HashSet<&str> = HashSet::new();
    if nvidia_host() && !keep_all_on_nvidia() {
        for &(hash, what) in NOT_ON_NVIDIA {
            if excluded.insert(hash) {
                record_excluded_nvidia(hash);
                tracing::info!(
                    hash,
                    "shader replacement left out on an NVIDIA GPU: {what}; the translation is used \
                     (VELO_SHADER_REPLACE_NVIDIA=all keeps it)"
                );
            }
        }
    }
    paths.sort();
    // The names as this pass saw them, for the warning below (no second listing).
    let names = file_names(&paths);
    if !excluded.is_empty() {
        paths.retain(|this_path| {
            let prefix = this_path
                .file_name()
                .and_then(|value| value.to_str())
                .and_then(|value| value.split('.').next());
            !prefix.is_some_and(|this_prefix| excluded.contains(this_prefix))
        });
    }
    let (declarations, paths): (Vec<PathBuf>, Vec<PathBuf>) = paths
        .into_iter()
        .partition(|this_path| this_path.extension().is_some_and(|value| value == "views"));
    let (interfaces, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|this_path| {
            this_path
                .extension()
                .is_some_and(|value| value == "interface")
        });
    let (lists, paths): (Vec<PathBuf>, Vec<PathBuf>) = paths
        .into_iter()
        .partition(|this_path| is_hash_list(this_path));
    // Plain replacements sort first. With HDR tone mapping off, only the
    // composites are eligible for the vignette override in HDR. SDR uses
    // dedicated variants built from the existing SDR composite sources.
    for path in paths {
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        let header = name.ends_with(".hdr.dxil");
        if header && !tonemap {
            let composite = name
                .strip_suffix(".pixel.hdr.dxil")
                .is_some_and(|digest| COMPOSITE_VARIANTS.contains(&digest));
            if !(vignette_off && header_output && composite) {
                continue;
            }
        }
        if name.ends_with(".vignette.dxil") && (!vignette_off || header_output) {
            continue;
        }
        match load(&path) {
            Ok((lookup_key, file)) => {
                if header && tonemap {
                    tracing::info!(file = %path.display(), "shader replacement: native HDR tone mapping");
                }
                files.insert(lookup_key, file);
            }
            Err(why) => {
                refused += 1;
                tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
            }
        }
    }
    for path in declarations {
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        if !names_a_program(name) {
            tracing::info!(file = %path.display(), "shader replacements: left out, its name gives no program hash");
            continue;
        }
        let declared = key(name, ".views").ok_or_else(|| {
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.views".to_owned()
        });
        let declared = declared.and_then(|(digest, stage, _)| {
            let lookup_key = (digest, stage);
            if !files.contains_key(&lookup_key) {
                return Err(format!(
                    "a declaration of structure views with no usable {}.{}.dxil beside it",
                    lookup_key.0, lookup_key.1
                ));
            }
            let views = views(&path);
            match views {
                Ok((views, heap)) => {
                    let file = files.get_mut(&lookup_key).expect("checked above");
                    file.views = views;
                    file.heap = heap;
                    Ok(())
                }
                Err(reason) => {
                    // The container was written to trace these views: without them it is not used.
                    let name = files
                        .remove(&lookup_key)
                        .map(|item| item.path.display().to_string())
                        .unwrap_or_default();
                    Err(format!(
                        "{reason}; the replacement {name} beside it is not used"
                    ))
                }
            }
        });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    for path in interfaces {
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        let declared = key(name, ".interface")
            .ok_or_else(|| {
                "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.interface"
                    .to_owned()
            })
            .and_then(|(digest, stage, _)| {
                let lookup_key = (digest, stage);
                if !files.contains_key(&lookup_key) {
                    return Err(format!(
                        "an interface with no usable {}.{}.dxil beside it",
                        lookup_key.0, lookup_key.1
                    ));
                }
                let interface = read_interface(&path)?;
                files.get_mut(&lookup_key).expect("checked above").interface = Some(interface);
                Ok(())
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement interface refused: {why}");
        }
    }
    let listed_in = |name: &str| {
        lists
            .iter()
            .find(|list| list.file_name().is_some_and(|value| value == name))
            .map(|list| hash_list(list))
            .unwrap_or_default()
    };
    let listed = listed_in(PACKED_SHIFTS_LIST);
    mark_packed_shifts(&mut files, &listed);
    let quad_listed = listed_in(QUAD_FALLBACK_LIST);
    mark_quad_fallback(&mut files, &quad_listed);
    let v1_listed = listed_in(V1_TABLE_ABI_LIST);
    mark_v1_table_abi(&mut files, &v1_listed);
    attach_variants(dir, &mut files, &mut refused);
    tracing::info!(
        folder = %dir.display(),
        usable = files.len(),
        with_structure_views = files.values().filter(|f| !f.views.is_empty()).count(),
        with_interface = files.values().filter(|f| f.interface.is_some()).count(),
        packed_shifts_listed = listed.len(),
        with_packed_shifts = files.values().filter(|f| f.packed_shifts).count(),
        quad_fallback_listed = quad_listed.len(),
        with_quad_fallback = files.values().filter(|f| f.quad_fallback).count(),
        v1_table_abi_listed = v1_listed.len(),
        with_v1_table_abi = files.values().filter(|f| f.v1_table_abi).count(),
        refused,
        "shader replacements: folder read"
    );
    match nothing_usable(files.len(), &names, sites::host_ray_queries()) {
        Some(Unusable::Warn(why)) => {
            tracing::warn!(folder = %dir.display(), "shader replacements: {why}")
        }
        Some(Unusable::Info(why)) => {
            tracing::info!(folder = %dir.display(), "shader replacements: {why}")
        }
        None => {}
    }
    Ok((files, refused))
}

const PACKED_SHIFTS_LIST: &str = "packed_shifts.txt";
const QUAD_FALLBACK_LIST: &str = "quad_fallback.txt";
const V1_TABLE_ABI_LIST: &str = "v1_table_abi.txt";

fn is_hash_list(file_path: &Path) -> bool {
    file_path.file_name().is_some_and(|name| {
        name == PACKED_SHIFTS_LIST || name == QUAD_FALLBACK_LIST || name == V1_TABLE_ABI_LIST
    })
}

fn hash_list(path: &Path) -> HashSet<ReplacementHash> {
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(e) => {
            tracing::warn!(file = %path.display(), "hash list unreadable ({e}); it lists no replacement");
            return HashSet::new();
        }
    };
    let (listed, bad_lines) = parse_hash_list(&contents);
    for line in bad_lines {
        tracing::warn!(file = %path.display(), line, "hash list: not 16 hex digits, line skipped");
    }
    listed
}

fn parse_hash_list(contents: &str) -> (HashSet<ReplacementHash>, Vec<usize>) {
    let mut listed = HashSet::new();
    let mut bad_lines = Vec::new();
    for (index, text_line) in contents.lines().enumerate() {
        let text_line = text_line.split('#').next().unwrap_or_default().trim();
        if text_line.is_empty() {
            continue;
        }
        match ReplacementHash::parse(&text_line.to_ascii_lowercase()) {
            Some(digest) => {
                listed.insert(digest);
            }
            None => bad_lines.push(index + 1),
        }
    }
    (listed, bad_lines)
}

fn is_hdr_replacement(file: &File) -> bool {
    file.path
        .file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.ends_with(".hdr.dxil"))
}

fn mark_packed_shifts(
    files: &mut HashMap<(String, &'static str), File>,
    listed: &HashSet<ReplacementHash>,
) {
    for ((digest, _), file) in files.iter_mut() {
        file.packed_shifts = !is_hdr_replacement(file)
            && ReplacementHash::parse(digest).is_some_and(|digest| listed.contains(&digest));
    }
}

fn plain(file: &File) -> bool {
    file.views.is_empty() && !file.heap && file.interface.is_none()
}

fn mark_v1_table_abi(
    files: &mut HashMap<(String, &'static str), File>,
    listed: &HashSet<ReplacementHash>,
) {
    for ((digest, _), file) in files.iter_mut() {
        let is_listed = !is_hdr_replacement(file)
            && ReplacementHash::parse(digest).is_some_and(|digest| listed.contains(&digest));
        file.v1_table_abi = is_listed && plain(file);
        if is_listed && !file.v1_table_abi {
            tracing::warn!(
                file = %file.path.display(),
                "v1 table ABI list: ignored for a replacement that has structure views, heap structures or an                  interface"
            );
        }
    }
}

fn mark_quad_fallback(
    files: &mut HashMap<(String, &'static str), File>,
    listed: &HashSet<ReplacementHash>,
) {
    for ((digest, stage), file) in files.iter_mut() {
        let is_listed =
            ReplacementHash::parse(digest).is_some_and(|digest| listed.contains(&digest));
        file.quad_fallback = is_listed && *stage == "pixel" && plain(file);
        if is_listed && !file.quad_fallback {
            tracing::warn!(
                file = %file.path.display(),
                "quad fallback list: ignored for a replacement that is not a pixel program or has structure views,                  heap structures or an interface"
            );
        }
    }
}

/// Whether draws with a quad sample mask of replaced program `hash` of `stage` run the
/// translation's quad mask variant: its hash is in the folder's `quad_fallback.txt` and its
/// replacement is a pixel program with no structure views, heap structures or interface.
#[allow(dead_code)]
pub fn quad_fallback(digest: &str, stage: &str) -> bool {
    entry(digest, stage).is_some_and(|file| file.quad_fallback)
}

fn load_variant(path: &Path, base: &File, label: &str, refused: &mut u64) -> Option<File> {
    if !path.is_file() {
        return None;
    }
    match load(path) {
        Ok((_, mut variant)) => {
            variant.views.clone_from(&base.views);
            variant.interface.clone_from(&base.interface);
            variant.heap = base.heap;
            variant.packed_shifts = base.packed_shifts;
            variant.quad_fallback = base.quad_fallback;
            variant.v1_table_abi = base.v1_table_abi;
            Some(variant)
        }
        Err(why) => {
            *refused += 1;
            tracing::warn!(file = %path.display(), "{label} shader replacement refused: {why}");
            None
        }
    }
}

fn compact(
    files: HashMap<(String, &'static str), File>,
) -> HashMap<(ReplacementHash, &'static str), File> {
    files
        .into_iter()
        .map(|((digest, stage), file)| {
            let digest =
                ReplacementHash::parse(&digest).expect("key() validated the replacement hash");
            ((digest, stage), file)
        })
        .collect()
}

/// A variant inherits the portable file's interface and structure views.
/// Only installed replacements qualify, so removing one also removes its variant.
fn attach_variants(
    folder: &Path,
    files: &mut HashMap<(String, &'static str), File>,
    rejected: &mut u64,
) {
    for file in files.values_mut() {
        let fname = file
            .path
            .file_name()
            .expect("loaded from the folder")
            .to_owned();
        file.at_6_10 = load_variant(
            &folder.join(AT_6_10).join(&fname),
            file,
            "sm 6.10",
            rejected,
        )
        .map(Box::new);
        file.wide = load_variant(
            &folder.join("heap-2097152").join(&fname),
            file,
            "wide",
            rejected,
        )
        .map(|mut wide| {
            wide.at_6_10 = load_variant(
                &folder.join(AT_6_10).join("heap-2097152").join(&fname),
                file,
                "sm 6.10 wide",
                rejected,
            )
            .map(Box::new);
            Box::new(wide)
        });
        if let Some(mut variant) = load_variant(
            &folder.join("nvidia-od").join(&fname),
            file,
            "-Od",
            rejected,
        ) {
            variant.wide = load_variant(
                &folder.join("nvidia-od").join("heap-2097152").join(&fname),
                file,
                "-Od wide",
                rejected,
            )
            .map(Box::new);
            file.od = Some(Box::new(variant));
        }
    }
}

/// The file names of `paths` (those that are not valid Unicode left out).
fn file_names(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .filter_map(|file_path| file_path.file_name()?.to_str().map(str::to_owned))
        .collect()
}

/// Whether `name` is an HLSL source, by its extension in any case.
fn is_hlsl(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|value| value.eq_ignore_ascii_case("hlsl"))
}

fn names_a_program(name: &str) -> bool {
    name.split('.').next().is_some_and(|digest| {
        digest.len() == 16 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

#[cfg(test)]
#[test]
fn a_sentinel_without_a_program_hash_is_left_out_without_a_refusal() {
    let folder = env::temp_dir().join(format!(
        "velo-shader-replace-sentinel-{}",
        std::process::id()
    ));
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("empty_zero_hlsl.views"), b"# empty").unwrap();
    fs::write(folder.join("002e93a6cc2aa355.kernel.views"), b"").unwrap();
    let read = read_with_effects(&folder, false, false, false, |_| None);
    fs::remove_dir_all(&folder).unwrap();
    let (files, rejected) = read.expect("a readable folder");
    assert!(files.is_empty());
    assert_eq!(rejected, 1, "only the misnamed declaration is refused");
    assert!(!names_a_program("empty_zero_hlsl.views"));
    assert!(names_a_program("002e93a6cc2aa355.compute.views"));
    assert!(names_a_program("002E93A6CC2AA355.compute.views"));
}

#[derive(Debug, PartialEq, Eq)]
enum Unusable {
    Warn(String),
    Info(String),
}

fn nothing_usable(usable: usize, names: &[String], host_ray_queries: bool) -> Option<Unusable> {
    if usable > 0 {
        return None;
    }
    let sources = names.iter().filter(|name| is_hlsl(name)).count();
    let retained = if sources > 0 {
        format!(
            "the folder holds {sources} HLSL sources (.hlsl), not compiled .dxil files (target\\shader-replace, or \
             bin\\shader-replace in the package, holds the compiled ones)"
        )
    } else {
        "the folder holds no usable replacement".to_owned()
    };
    Some(if host_ray_queries {
        Unusable::Info(format!(
            "{retained}: every program runs as translated, its ray tracing sites as hardware ray queries and the HDR \
             output through the runtime join"
        ))
    } else {
        Unusable::Warn(format!(
            "{retained}: every program runs as translated, and with software ray tracing the ray traced shadows and \
             reflections are missing (VELO_SHADER_REPLACE=0 is the way to run without them on purpose)"
        ))
    })
}

#[cfg(test)]
#[test]
fn a_folder_of_sources_or_of_nothing_is_warned_about_under_software_ray_tracing_only() {
    let names = |texts: &[&str]| {
        texts
            .iter()
            .map(|contents| (*contents).to_owned())
            .collect::<Vec<_>>()
    };
    let sources = names(&[
        "002e93a6cc2aa355.compute.hlsl",
        "002e93a6cc2aa355.compute.views",
    ]);
    let warned = |notice: Option<Unusable>, all: &[&str]| matches!(notice, Some(Unusable::Warn(w)) if all.iter().all(|part| w.contains(part)));
    let told = |notice: Option<Unusable>, all: &[&str]| matches!(notice, Some(Unusable::Info(w)) if all.iter().all(|part| w.contains(part)) && !w.contains("missing"));
    assert!(warned(
        nothing_usable(0, &sources, false),
        &["1 HLSL sources", "target\\shader-replace", "missing"]
    ));
    assert!(warned(
        nothing_usable(0, &names(&[]), false),
        &["no usable replacement", "missing"]
    ));
    assert!(warned(
        nothing_usable(0, &names(&["002E93A6CC2AA355.COMPUTE.HLSL"]), false),
        &["1 HLSL sources"]
    ));
    assert!(told(
        nothing_usable(0, &sources, true),
        &["1 HLSL sources", "hardware ray queries", "runtime join"]
    ));
    assert!(told(
        nothing_usable(0, &names(&[]), true),
        &["no usable replacement", "hardware ray queries"]
    ));
    assert!(told(
        nothing_usable(0, &names(&["empty_zero_hlsl.views"]), true),
        &["no usable replacement"]
    ));
    assert_eq!(nothing_usable(85, &sources, false), None);
    assert_eq!(nothing_usable(85, &sources, true), None);
}

#[cfg(test)]
#[test]
fn a_folder_of_hlsl_sources_reads_as_nothing_usable_and_its_names_give_the_hint() {
    let folder = env::temp_dir().join(format!(
        "velo-shader-replace-sources-{}",
        std::process::id()
    ));
    fs::create_dir_all(&folder).unwrap();
    for name in [
        "002e93a6cc2aa355.compute.hlsl",
        "02737aba304c298a.compute.HLSL",
        "002e93a6cc2aa355.compute.views",
    ] {
        fs::write(folder.join(name), b"// source, not a container").unwrap();
    }
    let files = read(&folder).expect("a readable folder");
    let mut paths: Vec<PathBuf> = fs::read_dir(&folder)
        .unwrap()
        .flatten()
        .map(|item| item.path())
        .collect();
    paths.sort();
    let warning = nothing_usable(files.len(), &file_names(&paths), false);
    fs::remove_dir_all(&folder).unwrap();
    assert!(files.is_empty());
    assert!(
        matches!(warning, Some(Unusable::Warn(w)) if w.contains("2 HLSL sources") && w.contains("target\\shader-replace"))
    );
}

/// The (hash, stage name, stage) a file of the folder is for, by its name:
/// `<16 lower-case hex digits>.<stage><suffix>`.
fn key(name: &str, suffix: &str) -> Option<(String, &'static str, ShaderKind)> {
    name.strip_suffix(suffix)
        .and_then(|stem| stem.split_once('.'))
        .filter(|(digest, _)| ReplacementHash::parse(digest).is_some())
        .and_then(|(digest, stage)| {
            STAGES
                .iter()
                .find(|this_stage| this_stage.0 == stage)
                .map(|this_stage| (digest.to_owned(), this_stage.0, this_stage.1))
        })
}

/// The structure views a `.views` file declares: one per line, `<k> <root
/// parameter> <dword>` (decimal; `#` begins a comment), `k` below
/// `RTAS_VIEWS` and each at most once, the dword a multiple of 8 (a view
/// descriptor is 32 bytes), optionally followed by the word `positions`
/// ([`View`]); and a line `heap` for a replacement that also picks
/// structures from the view heap. Whether it has that line.
fn views(file_path: &Path) -> Result<(Vec<View>, bool), String> {
    let contents = fs::read_to_string(file_path).map_err(|error| format!("unreadable: {error}"))?;
    let mut views: Vec<View> = Vec::new();
    let mut heap = false;
    for (index, text_line) in contents.lines().enumerate() {
        let text_line = text_line.split('#').next().unwrap_or_default().trim();
        if text_line.is_empty() {
            continue;
        }
        if text_line == "heap" {
            heap = true;
            continue;
        }
        let bad = |subject: &str| {
            format!(
                "line {}: {subject} (a line is `<k> <root parameter> <dword>` [positions])",
                index + 1
            )
        };
        let mut data_words: Vec<&str> = text_line.split_whitespace().collect();
        let positions = data_words.len() == 4 && data_words[3] == "positions";
        if positions {
            data_words.pop();
        }
        let data_words: Vec<u32> = data_words
            .into_iter()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| bad("not three decimal numbers"))?;
        let &[k, slot, dword] = data_words.as_slice() else {
            return Err(bad("not three numbers"));
        };
        if k >= u32::from(RTAS_VIEWS) {
            return Err(bad(&format!(
                "structure view {k}: there are {RTAS_VIEWS} (t{SLOT_RTAS}..)"
            )));
        }
        let slot = u8::try_from(slot).map_err(|_| bad(&format!("root parameter {slot}")))?;
        if dword % 8 != 0 {
            return Err(bad(&format!(
                "dword {dword} is not the start of a descriptor (a multiple of 8)"
            )));
        }
        if views.iter().any(|this_view| u32::from(this_view.k) == k) {
            return Err(bad(&format!("structure view {k} declared twice")));
        }
        views.push(View {
            k: k as u8,
            slot,
            dword,
            positions,
        });
    }
    if views.is_empty() {
        return Err("it declares no structure view".to_owned());
    }
    Ok((views, heap))
}

/// What an `.interface` file declares ([`Interface`]).
fn read_interface(file_path: &Path) -> Result<Interface, String> {
    let contents = fs::read_to_string(file_path).map_err(|error| format!("unreadable: {error}"))?;
    let mut interface = Interface::default();
    for (this_index, text_line) in contents.lines().enumerate() {
        let text_line = text_line.split('#').next().unwrap_or_default().trim();
        if text_line.is_empty() {
            continue;
        }
        let bad = |subject: &str| format!("line {}: {subject}", this_index + 1);
        let data_words: Vec<&str> = text_line.split_whitespace().collect();
        match data_words.as_slice() {
            ["user", index, "group-base"] => {
                let index = index
                    .parse()
                    .map_err(|_| bad("not a decimal user-data dword"))?;
                if interface.group_base.replace(index).is_some() {
                    return Err(bad("the group base declared twice"));
                }
            }
            ["strides"] => interface.strides = true,
            ["sampler", location, w @ ..] if (4..=5).contains(&w.len()) => {
                let location: usize = location
                    .parse()
                    .map_err(|_| bad("not a decimal sampler number"))?;
                if location != interface.samplers.len() {
                    return Err(bad(&format!(
                        "sampler {location} where s{} comes next",
                        interface.samplers.len()
                    )));
                }
                let compare = match w.get(4) {
                    None => false,
                    Some(&"compare") => true,
                    Some(_) => {
                        return Err(bad("the word after the sampler's four is not `compare`"));
                    }
                };
                let mut data_words = [0u32; 4];
                for (k, data_word) in w[..4].iter().enumerate() {
                    data_words[k] = u32::from_str_radix(data_word.trim_start_matches("0x"), 16)
                        .map_err(|_| bad("a sampler word that is not hex"))?;
                }
                interface.samplers.push((data_words, compare));
            }
            _ => {
                return Err(bad(
                    "not `user <index> group-base`, `strides` or `sampler <n> <four hex words> [compare]`",
                ));
            }
        }
    }
    Ok(interface)
}

/// A file of the folder: its key (hash, stage) and contents, or why it is
/// refused.
fn load(file_path: &Path) -> Result<((String, &'static str), File), String> {
    let name = file_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let Some((hash, stage, category)) = key(name, ".hdr.dxil")
        .or_else(|| key(name, ".vignette.dxil"))
        .or_else(|| key(name, ".dxil"))
    else {
        return Err(
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.dxil (or .views, a declaration)".to_owned()
        );
    };
    let mut raw_bytes = fs::read(file_path).map_err(|error| format!("unreadable: {error}"))?;
    let map_error_result = Container::parse(&raw_bytes)
        .map_err(|error| format!("its container does not parse ({error})"))?;
    if map_error_result.size != raw_bytes.len() {
        return Err(format!(
            "{} bytes, its container {}",
            raw_bytes.len(),
            map_error_result.size
        ));
    }
    let piece = map_error_result
        .part(FourCC::DXIL)
        .ok_or("a container without a DXIL part")?;
    let program = DxilProgram::parse(piece.data)
        .map_err(|error| format!("its DXIL part does not parse: {error}"))?;
    if program.kind != category {
        return Err(format!("a {:?} program, named {stage}", program.kind));
    }
    if map_error_result.part(FourCC::RTS0).is_some() {
        return Err(
            "it has a root signature of its own (RTS0); the host's is made from the translation"
                .to_owned(),
        );
    }
    let bindings = bindings(&map_error_result)?;
    let digest = velo_shader::emit::container_digest(&raw_bytes);
    let digest_set = raw_bytes[4..20] != digest;
    if digest_set {
        raw_bytes[4..20].copy_from_slice(&digest);
    }
    let file = File {
        store_provenance: StoreProvenance::scan_dxil(&raw_bytes),
        path: file_path.to_owned(),
        bytes: raw_bytes.into(),
        digest_set,
        bindings,
        views: Vec::new(),
        heap: false,
        packed_shifts: false,
        quad_fallback: false,
        v1_table_abi: false,
        interface: None,
        wide: None,
        od: None,
        at_6_10: None,
    };
    Ok(((hash, stage), file))
}

/// The resources a container binds by register (`PSV0`: the runtime
/// info's size and the info, the resource count, the record size, the
/// records, each starting type, space, lower and upper register, from
/// version 1 (24-byte records) then the resource kind and flags).
fn bindings(container: &Container) -> Result<Vec<Binding>, String> {
    let psv = container
        .part(FourCC::PSV0)
        .ok_or("no PSV0 part: its bindings cannot be checked")?
        .data;
    let data_word = |location: usize| {
        psv.get(location..location + 4)
            .map(|item| u32::from_le_bytes(item.try_into().expect("4 bytes")))
            .ok_or_else(|| "a PSV0 part cut short".to_owned())
    };
    let details = data_word(0)? as usize;
    let total = data_word(4 + details)? as usize;
    if total == 0 {
        return Ok(Vec::new());
    }
    let stride = data_word(8 + details)? as usize;
    if stride < 16 {
        return Err(format!("PSV0 resource records of {stride} bytes"));
    }
    (0..total)
        .map(|index| {
            let location = 12 + details + index * stride;
            Ok(Binding {
                kind: data_word(location)?,
                space: data_word(location + 4)?,
                lower: data_word(location + 8)?,
                upper: data_word(location + 12)?,
                structure: stride >= 24 && data_word(location + 16)? == KIND_STRUCTURE,
            })
        })
        .collect()
}

pub(crate) fn sampler_registers(dxil: &[u8]) -> Option<Vec<u32>> {
    let container = Container::parse(dxil).ok()?;
    bindings(&container)
        .ok()?
        .iter()
        .filter(|item| item.kind == 1)
        .map(|item| (item.space == SAMPLER_SPACE && item.lower == item.upper).then_some(item.lower))
        .collect()
}

/// Whether the host's root signature declares register `register` of
/// binding `b`'s kind for a stage translated as `host`
/// (`pipeline::host::HostPipeline::new`): user data as root constants at
/// `b0 space0`, root views at `b/t/u<root parameter> space1` (SRVs and UAVs
/// are raw views or, the layer's own, root descriptors), immediate samplers
/// at `s<n> space0`. A structure binds only at a host structure's slot
/// (`t<SLOT_RTAS + k>`), and nothing else does.
/// Whether `b` is the layer's constants (`b13 space50`, [`crate::tonemap`]).
fn layer_constants_binding(binding: &Binding) -> bool {
    binding.kind == 2 && binding.space == LAYER_CONSTANTS_SPACE
}

/// The programs whose active replacement binds the layer's constants (`b13 space50`), by hash.
static LAYER: Mutex<Vec<ReplacementHash>> = Mutex::new(Vec::new());
static LAYER_NONEMPTY: AtomicBool = AtomicBool::new(false);

/// Whether the active replacement for program `hash` binds the layer's constants (`crate::tonemap`).
/// Lock-free fast-path returns `false` immediately in SDR (zero SDR overhead).
pub fn layer_constants(digest: &str) -> bool {
    if !LAYER_NONEMPTY.load(std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    ReplacementHash::parse(digest).is_some_and(|digest| {
        LAYER
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains(&digest)
    })
}

fn declared(host: &HostShader, binding: &Binding, register: u32) -> bool {
    let root = |slots: &[u8]| {
        binding.space == ROOT_CBV_SPACE
            && u8::try_from(register).is_ok_and(|value| slots.contains(&value))
    };
    if layer_constants_binding(binding) {
        return register == LAYER_CONSTANTS_REGISTER;
    }
    match binding.kind {
        2 => {
            (binding.space == USER_DATA_SPACE && register == 0 && host.user_data_dwords() > 0)
                || root(&host.root_cbvs)
                || (binding.space == velo_shader::emit::FLAT_TABLE_SPACE
                    && host
                        .flat_tables
                        .iter()
                        .any(|&(slot, _)| u32::from(slot) == register))
        }
        4 => {
            root(&host.root_srvs)
                && u8::try_from(register).is_ok_and(is_rtas_slot) == binding.structure
        }
        7 => root(&host.root_uavs),
        1 => {
            binding.space == SAMPLER_SPACE
                && host
                    .declared_samplers()
                    .iter()
                    .any(|&(item, _)| item == register)
        }
        _ => false,
    }
}

/// What the host declares for a stage translated as `host`, for the log.
fn interface(host: &HostShader) -> String {
    let slots = |raw_bytes: &[u8]| {
        raw_bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",")
    };
    let user = host
        .user_data
        .iter()
        .map(|this_user_data| {
            format!(
                "{}:{}/{:?}/{}",
                this_user_data.index,
                this_user_data.slot,
                this_user_data.root,
                this_user_data.dword
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    let (structures, raw_bytes): (Vec<u8>, Vec<u8>) = host
        .root_srvs
        .iter()
        .partition(|&&root_srv| is_rtas_slot(root_srv));
    let flat_slots: Vec<u8> = host.flat_tables.iter().map(|&(item, _)| item).collect();
    format!(
        "user data b0 space0 {} dwords [dword:root parameter/type/dword {user}]; root CBVs b space1 [{}]; flat-table \
         CBVs b space3 [{}]; raw SRVs t space1 [{}]; structures t space1 [{}]; raw UAVs u space1 [{}]; immediate \
         samplers s0..s{} space0",
        host.user_data_dwords(),
        slots(&host.root_cbvs),
        slots(&flat_slots),
        slots(&raw_bytes),
        slots(&structures),
        slots(&host.root_uavs),
        host.declared_samplers().len() as i64 - 1,
    )
}

/// The declared structure views, for the log: `t<slot>=<root parameter>/<dword>`, and
/// `+positions` for one declared with them.
fn views_text(views: &[View]) -> String {
    if views.is_empty() {
        return "none declared".to_owned();
    }
    let positions = |resource_view: &View| {
        if resource_view.positions {
            format!(
                "+positions(u{},u{})",
                SLOT_INSTANCES + resource_view.k,
                SLOT_POOL
            )
        } else {
            String::new()
        }
    };
    views
        .iter()
        .map(|resource_view| {
            format!(
                "t{}={}/{}{}",
                SLOT_RTAS + resource_view.k,
                resource_view.slot,
                resource_view.dword,
                positions(resource_view)
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a container binds the positions' pool (`u<SLOT_POOL> space1`).
fn reads_positions(file: &File) -> bool {
    file.bindings.iter().any(|binding| {
        binding.kind == 7
            && binding.space == ROOT_CBV_SPACE
            && (binding.lower..=binding.upper).contains(&u32::from(SLOT_POOL))
    })
}

fn parse_env_default_on(contents: Option<&str>) -> bool {
    let Some(raw_value) = contents else {
        return true;
    };
    let trim_result = raw_value.trim();
    !(trim_result == "0"
        || trim_result.eq_ignore_ascii_case("off")
        || trim_result.eq_ignore_ascii_case("false")
        || trim_result.eq_ignore_ascii_case("no"))
}

/// Whether `signatures_compatible` guards graphics shader replacements against
/// `ISG1`/`OSG1`/`PSG1` component type or mask mismatches with the
/// active translator (`VELO_REPLACE_SIG_GUARD`, default ON).
fn sig_guard_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_env_default_on(env::var("VELO_REPLACE_SIG_GUARD").ok().as_deref());
        tracing::info!(
            enabled = on,
            "shader replacements: OSG1/ISG1/PSG1 signature type and mask guard (VELO_REPLACE_SIG_GUARD)"
        );
        on
    })
}

#[derive(Clone, Debug)]
struct SigRow {
    name: String,
    sem_idx: u32,
    sys_val: u32,
    reg: u32,
    mask: u8,
    comp: u32,
}

/// Parses `(semantic, register, mask, component_type)` rows from an `ISG1`/`OSG1`/`PSG1` part.
fn parse_sig_rows(dxil: &[u8], fourcc: FourCC) -> Option<Vec<SigRow>> {
    let parse_result = Container::parse(dxil).ok()?;
    let Some(piece) = parse_result.part(fourcc) else {
        return Some(Vec::new());
    };
    let this_data = piece.data;
    if this_data.len() < 8 {
        return None;
    }
    let total = u32::from_le_bytes(this_data[0..4].try_into().ok()?) as usize;
    let base = u32::from_le_bytes(this_data[4..8].try_into().ok()?) as usize;
    let finish = total
        .checked_mul(32)
        .and_then(|raw_bytes| base.checked_add(raw_bytes))?;
    if finish > this_data.len() {
        return None;
    }
    let mut output = Vec::with_capacity(total);
    for index in 0..total {
        let location = base + 32 * index;
        let name_off =
            u32::from_le_bytes(this_data[location + 4..location + 8].try_into().ok()?) as usize;
        let sem_index = u32::from_le_bytes(this_data[location + 8..location + 12].try_into().ok()?);
        let sys_value =
            u32::from_le_bytes(this_data[location + 12..location + 16].try_into().ok()?);
        let comp = u32::from_le_bytes(this_data[location + 16..location + 20].try_into().ok()?);
        let register = u32::from_le_bytes(this_data[location + 20..location + 24].try_into().ok()?);
        let bit_mask = this_data[location + 24];
        let name = if name_off < this_data.len() {
            let s_end = this_data[name_off..]
                .iter()
                .position(|&item| item == 0)
                .map_or(this_data.len(), |value| name_off + value);
            String::from_utf8_lossy(&this_data[name_off..s_end]).into_owned()
        } else {
            String::new()
        };
        if register != u32::MAX {
            output.push(SigRow {
                name,
                sem_idx: sem_index,
                sys_val: sys_value,
                reg: register,
                mask: bit_mask,
                comp,
            });
        }
    }
    Some(output)
}

fn sig_rows_match_semantic(signature_row: &SigRow, this_signature_row: &SigRow) -> bool {
    if signature_row.sys_val != 0 || this_signature_row.sys_val != 0 {
        return signature_row.sys_val == this_signature_row.sys_val
            && signature_row.sem_idx == this_signature_row.sem_idx;
    }
    if !signature_row.name.is_empty() && !this_signature_row.name.is_empty() {
        return signature_row
            .name
            .eq_ignore_ascii_case(&this_signature_row.name)
            && signature_row.sem_idx == this_signature_row.sem_idx;
    }
    false
}

/// Whether a graphics `replacement` uses the same component types and
/// masks per matched inter-stage element as `translated` (`OSG1`/`PSG1` for
/// vertex/mesh, `ISG1`/`PSG1` for pixel).
pub(crate) fn signatures_compatible(stage: &str, translated: &[u8], replacement: &[u8]) -> bool {
    let chunks: &[FourCC] = match stage {
        "vertex" | "mesh" => &[FourCC::OSG1, FourCC::PSG1],
        "pixel" => &[FourCC::ISG1, FourCC::PSG1],
        _ => return true,
    };
    if translated.is_empty() {
        return true;
    }
    for &fourcc in chunks {
        let Some(signature_rows) = parse_sig_rows(translated, fourcc) else {
            tracing::warn!(
                stage,
                "shader replace sig guard: translated DXIL signature unreadable; skipping check"
            );
            continue;
        };
        let Some(this_signature_rows) = parse_sig_rows(replacement, fourcc) else {
            return false;
        };
        for signature_row in &signature_rows {
            let mut matched_sem = false;
            for this_signature_row in &this_signature_rows {
                if sig_rows_match_semantic(signature_row, this_signature_row) {
                    matched_sem = true;
                    if signature_row.comp != this_signature_row.comp
                        || signature_row.mask != this_signature_row.mask
                    {
                        return false;
                    }
                }
            }
            if !matched_sem {
                for this_signature_row in &this_signature_rows {
                    if signature_row.reg == this_signature_row.reg
                        && (signature_row.mask & this_signature_row.mask) != 0
                        && signature_row.comp != this_signature_row.comp
                    {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// Whether a producer stage (`OSG1`/`PSG1`, e.g. MS/VS) and consumer stage
/// (`ISG1`, e.g. PS) agree on component type and mask coverage before D3D12
/// `CreatePipelineState`.
pub(crate) fn stages_link_compatible(producer_dxil: &[u8], consumer_dxil: &[u8]) -> bool {
    let (Some(osg), Some(psg), Some(isg)) = (
        parse_sig_rows(producer_dxil, FourCC::OSG1),
        parse_sig_rows(producer_dxil, FourCC::PSG1),
        parse_sig_rows(consumer_dxil, FourCC::ISG1),
    ) else {
        return false;
    };
    let prod_is_mesh = !psg.is_empty()
        || Container::parse(producer_dxil).is_ok_and(|value| {
            value.part(FourCC::DXIL).is_some_and(|this_value| {
                this_value.data.len() >= 24
                    && u16::from_le_bytes([this_value.data[22], this_value.data[23]]) == 13
            })
        });
    let outs: Vec<&SigRow> = osg.iter().chain(psg.iter()).collect();
    for ei in &isg {
        let mut matched_sem = false;
        for &output in &outs {
            if sig_rows_match_semantic(ei, output) {
                matched_sem = true;
                if ei.comp != output.comp || ei.mask & !output.mask != 0 {
                    return false;
                }
            }
        }
        if !prod_is_mesh && !matched_sem {
            for &output in &outs {
                if ei.reg == output.reg && (ei.mask & output.mask) != 0 && ei.comp != output.comp {
                    return false;
                }
            }
        }
    }
    true
}

/// vkd3d-proton's hash of a shader (`vkd3d_shader_hash`, FNV-1 over the
/// bytes): the name of its dumps (`VKD3D_SHADER_DUMP_PATH`).
fn fnv1(raw_bytes: &[u8]) -> u64 {
    raw_bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        h.wrapping_mul(0x0000_0100_0000_01b3) ^ u64::from(b)
    })
}

/// `host` with the structure views `views` declared as the translation of a
/// substituted walk declares them (`emit::sites`): root SRV `SLOT_RTAS + k`,
/// and a user-data dword of kind `USER_RTAS + k` naming the view's table and
/// dword, at the first dword after the translation's last (so the root
/// constants, `user_data_dwords`, cover it). A view the translation already
/// declares must be declared at the same place; why not otherwise.
fn with_views_on_sparse_layout(
    host: &HostShader,
    views: &[View],
    read: bool,
) -> Result<HostShader, String> {
    let mut sparse = host.clone();
    sparse.sparse_user_data();
    with_views(&sparse, views, read)
}

/// Adds each view to `host` so it declares the host top level at
/// `t<SLOT_RTAS + k> space1`, and the title's index at an added user-data
/// dword after the last declared dword.
fn with_views(host: &HostShader, views: &[View], read: bool) -> Result<HostShader, String> {
    let mut with = host.clone();
    for this_view in views {
        let root = RootType::Other(USER_RTAS + u32::from(this_view.k));
        if let Some(u) = host
            .user_data
            .iter()
            .find(|this_user_data| this_user_data.root == root)
        {
            if (u.slot, u.dword) != (this_view.slot, this_view.dword) {
                return Err(format!(
                    "it declares structure view {} at root parameter {} dword {}, the translation at root parameter {} \
                     dword {}",
                    this_view.k, this_view.slot, this_view.dword, u.slot, u.dword
                ));
            }
        } else {
            let index = with
                .user_data
                .iter()
                .map(|this_user_data| this_user_data.index + 1)
                .max()
                .unwrap_or(0);
            with.user_data.push(UserData {
                index,
                slot: this_view.slot,
                root,
                dword: this_view.dword,
                sparse: index,
            });
        }
        let slot = SLOT_RTAS + this_view.k;
        if !with.root_srvs.contains(&slot) {
            with.root_srvs.push(slot);
        }
        if this_view.positions && read {
            for slot in [SLOT_INSTANCES + this_view.k, SLOT_POOL, SLOT_RT_COUNTS] {
                if !with.root_uavs.contains(&slot) {
                    with.root_uavs.push(slot);
                }
            }
        }
    }
    Ok(with)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NvidiaShadowPolicy {
    UseO3,
    UseOd,
    SkipByOverride,
    SkipMissingOd,
}

/// Selects how `191ecaed66eea3b1` (`CS_ShadowRenderTiledCascades`) is loaded:
/// - Only NVIDIA Blackwell (`RTX 50xx`) on `616.00..621.00` triggers `ptxas` OOM
///   (#249/#230/#520/#750); it automatically selects the `-Od` sidecar (falling back to
///   `SkipMissingOd` if `nvidia-od/` is absent).
/// - Ada/Ampere/Turing (`#1201`) keep the `-O3` replacement so blocky shadows do not regress.
/// - `VELO_NVIDIA_SHADOW_REPLACE` overrides: `1`/`o3`/`on`, `od`, or `0`/`off`/`skip`.
fn nvidia_shadow_policy(
    digest: &str,
    stage: &str,
    environment_override: Option<&str>,
    driver_version: Option<u32>,
    is_blackwell: bool,
    has_od: bool,
) -> NvidiaShadowPolicy {
    if stage != "compute" || digest != "191ecaed66eea3b1" {
        return NvidiaShadowPolicy::UseO3;
    }
    match environment_override
        .map(|item| item.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("1" | "o3" | "on") => return NvidiaShadowPolicy::UseO3,
        Some("od") => {
            return if has_od {
                NvidiaShadowPolicy::UseOd
            } else {
                NvidiaShadowPolicy::UseO3
            };
        }
        Some("0" | "off" | "skip") => return NvidiaShadowPolicy::SkipByOverride,
        _ => {}
    }
    if is_blackwell
        && driver_version
            .is_some_and(|this_driver_version| (61600..62100).contains(&this_driver_version))
    {
        return if has_od {
            NvidiaShadowPolicy::UseOd
        } else {
            NvidiaShadowPolicy::SkipMissingOd
        };
    }
    NvidiaShadowPolicy::UseO3
}

fn skipped_by_env(digest: &str) -> bool {
    static SKIP: OnceLock<Vec<String>> = OnceLock::new();
    let or_initial = SKIP.get_or_init(|| {
        env::var("VELO_SHADER_REPLACE_SKIP")
            .unwrap_or_default()
            .split(|c: char| c == ',' || c.is_ascii_whitespace())
            .filter(|item| !item.is_empty())
            .map(|item| {
                item.trim_start_matches("0x")
                    .trim_start_matches("0X")
                    .to_ascii_lowercase()
            })
            .collect()
    });
    !or_initial.is_empty()
        && or_initial
            .iter()
            .any(|this_or_initial| this_or_initial == digest)
}

/// Validated replacement bytes and metadata for the selected variant.
pub(crate) struct Applied<'a> {
    pub(crate) path: &'a Path,
    pub(crate) packed_shifts: bool,
    pub(crate) bytes: Arc<[u8]>,
}

fn binds_flat_table(file: &File, slot: u8) -> bool {
    file.bindings.iter().any(|binding| {
        binding.kind == 2
            && binding.space == velo_shader::emit::FLAT_TABLE_SPACE
            && binding.lower <= binding.upper
            && (binding.lower..=binding.upper).contains(&u32::from(slot))
    })
}

fn undeclared_binding<'a>(host: &HostShader, bindings: &'a [Binding]) -> Option<&'a Binding> {
    bindings.iter().find_map(|binding| {
        let unbounded = binding.upper < binding.lower || binding.upper - binding.lower >= 256;
        (unbounded || (binding.lower..=binding.upper).any(|index| !declared(host, binding, index)))
            .then_some(binding)
    })
}

/// Retains only `FLAT_TABLE_SPACE` (`space3`) root CBVs bound by `file`.
/// Invariant: root CBVs have no hardware bounds check, so a replacement that
/// binds `b<slot> space3` inherits the translation's `min_entries` count and
/// must not index past the entries declared by the translated shader.
fn settle_tables(file: &File, host: &mut HostShader) {
    host.flat_tables
        .retain(|&(slot, _)| binds_flat_table(file, slot));
    if !file.v1_table_abi {
        // The replacement's own code says how it reads its views: no place is
        // shown an unsigned twin for it (`crate::halves`).
        host.half_views.clear();
        host.half_accesses = 0;
        // And it takes every entry of its tables as a view's slot alone: none
        // is named by its bytes' place for it
        // (`velo_shader::emit::BYTES_IN_HEAP`).
        host.slot_views = host
            .user_data
            .iter()
            .filter(|this_user_data| this_user_data.root == RootType::Table)
            .map(|this_user_data| (this_user_data.slot, velo_shader::emit::EVERY_ENTRY))
            .chain(
                host.flat_tables
                    .iter()
                    .map(|&(slot, _)| (slot, velo_shader::emit::EVERY_ENTRY)),
            )
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
    }
    // (nor are the translation's meetings, unbound `space3` flat-table CBVs, `space2` promo CBVs,
    // or title-place sampler numbering its)
    host.lds_meetings = [0; 2];
    host.promo_cbvs.clear();
    host.static_views.clear();
    host.global_sampler_regs = false;
}

/// Puts the replacement for program `hash` of `stage`, if the folder has a
/// usable one, in place of `host`'s code, with the structure views it
/// declares added to the interface. The file's path when it did.
pub fn apply(digest: &str, stage: &str, host: &mut HostShader) -> Option<&'static Path> {
    let applied = apply_with_meta(digest, stage, host)?;
    // The offline translator's HostShader still owns its output Vec.
    host.dxil = applied.bytes.to_vec();
    Some(applied.path)
}

pub(crate) fn apply_with_meta(
    hash: &str,
    stage: &str,
    host: &mut HostShader,
) -> Option<Applied<'static>> {
    if skipped_by_env(hash) {
        return None;
    }
    // `f8425d3c03df62a0` is compiled with `-enable-16bit-types` (native SM 6.2 fp16);
    // skip on GPUs without Native16BitShaderOps so they fall back to the translated shader.
    if stage == "compute" && hash == "f8425d3c03df62a0" && !velo_shader::emit::host_native_16bit() {
        tracing::info!(
            hash,
            "shader replacement skipped: host lacks SM 6.2 native 16-bit ops"
        );
        return None;
    }
    let base = entry(hash, stage)?;
    let o3_variant = pick_heap_variant(base);
    let od_variant = base.od.as_deref().and_then(pick_heap_variant);
    let environment = env::var("VELO_NVIDIA_SHADOW_REPLACE").ok();
    let file = if stage == "compute" && hash == "191ecaed66eea3b1" {
        let host_details = crate::host::host();
        let ver =
            host_details.and_then(|this_host_details| this_host_details.nvidia_driver_version());
        let blackwell =
            host_details.is_some_and(|this_host_details| this_host_details.is_nvidia_blackwell());
        match nvidia_shadow_policy(
            hash,
            stage,
            environment.as_deref(),
            ver,
            blackwell,
            od_variant.is_some(),
        ) {
            NvidiaShadowPolicy::SkipByOverride => {
                tracing::warn!(
                    hash,
                    "shader replacement skipped by VELO_NVIDIA_SHADOW_REPLACE override"
                );
                return None;
            }
            NvidiaShadowPolicy::SkipMissingOd => {
                if let Some(version) = ver {
                    tracing::warn!(
                        hash,
                        driver = format_args!("{}.{:02}", version / 100, version % 100),
                        "shader replacement skipped on NVIDIA Blackwell 616-620 driver (nvidia-od sidecar missing; set VELO_NVIDIA_SHADOW_REPLACE=1 to force)"
                    );
                } else {
                    tracing::warn!(
                        hash,
                        "shader replacement skipped (nvidia-od sidecar missing)"
                    );
                }
                return None;
            }
            NvidiaShadowPolicy::UseOd => {
                let driver = ver.map_or_else(
                    || "override".to_owned(),
                    |this_version| format!("{}.{:02}", this_version / 100, this_version % 100),
                );
                tracing::info!(
                    hash,
                    driver = %driver,
                    "shader replacement using -Od variant for 191ecaed66eea3b1 on NVIDIA Blackwell 616-620 driver to avoid compiler OOM (#249) while keeping shadow fixes (#1201/#1215)"
                );
                od_variant?
            }
            NvidiaShadowPolicy::UseO3 => {
                if environment.as_deref().is_some_and(|this_environment| {
                    this_environment.trim().eq_ignore_ascii_case("od")
                }) && od_variant.is_none()
                {
                    tracing::warn!(
                        hash,
                        stage,
                        "VELO_NVIDIA_SHADOW_REPLACE=od requested, but nvidia-od variant is missing; falling back to default replacement"
                    );
                }
                o3_variant?
            }
        }
    } else {
        o3_variant?
    };
    apply_file(hash, stage, host, file)
}

fn apply_file<'a>(
    hash: &str,
    stage: &str,
    host: &mut HostShader,
    file: &'a File,
) -> Option<Applied<'a>> {
    let code = code(file);
    // View validation only needs the binding metadata. Keep the original
    // code available for the signature guard and for a refused replacement.
    let translated = mem::take(&mut host.dxil);
    let with = with_views_on_sparse_layout(host, &file.views, reads_positions(code));
    host.dxil = translated;
    let mut with = match with {
        Ok(with) => with,
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            record_refused(format!("{hash}.{stage}:views"));
            tracing::warn!(
                hash,
                stage,
                file = %code.path.display(),
                "shader replacement refused: {why}; the translation is used"
            );
            return None;
        }
    };
    // Translated pure-table shaders decode raw-view shifts from `t252` bits
    // 28..29 and omit `SLOT_SHIFTS` (`t253`) from `root_srvs`. Replacement
    // HLSL shaders receive stripped `t252` words and still read `t253`, which
    // the host always keeps populated.
    if !with.root_srvs.contains(&SLOT_SHIFTS)
        && code.bindings.iter().any(|binding| {
            binding.kind == 4
                && !binding.structure
                && binding.space == ROOT_CBV_SPACE
                && binding.lower <= u32::from(SLOT_SHIFTS)
                && u32::from(SLOT_SHIFTS) <= binding.upper
        })
    {
        with.root_srvs.push(SLOT_SHIFTS);
    }
    let undeclared = undeclared_binding(&with, &code.bindings);
    if let Some(b) = undeclared {
        REFUSED.fetch_add(1, Relaxed);
        record_refused(format!("{hash}.{stage}:undeclared_binding"));
        tracing::warn!(
            hash,
            stage,
            file = %code.path.display(),
            "shader replacement refused: it binds {b}, which the host does not declare for this program (it \
             declares: {}); the translation is used",
            interface(&with)
        );
        return None;
    }
    if sig_guard_enabled() && !signatures_compatible(stage, &host.dxil, &code.bytes) {
        REFUSED.fetch_add(1, Relaxed);
        record_refused(format!("{hash}.{stage}:sig_guard"));
        tracing::warn!(
            hash,
            stage,
            file = %code.path.display(),
            "shader replacement refused: signature component type or mask differs from active translator (OSG1/ISG1/PSG1); the translation is used"
        );
        return None;
    }
    *host = with;
    host.store_provenance = code.store_provenance.clone();
    settle_tables(code, host);
    REPLACED.fetch_add(1, Relaxed);
    if code.bindings.iter().any(layer_constants_binding) {
        let mut layer = LAYER.lock().unwrap_or_else(|error| error.into_inner());
        let parsed = ReplacementHash::parse(hash).expect("entry validated the replacement hash");
        if !layer.contains(&parsed) {
            layer.push(parsed);
        }
        LAYER_NONEMPTY.store(true, std::sync::atomic::Ordering::Release);
    }
    if file.heap {
        let mut heap = HEAP.lock().unwrap_or_else(|error| error.into_inner());
        let hash = ReplacementHash::parse(hash).expect("entry validated the replacement hash");
        if !heap.contains(&hash) {
            heap.push(hash);
        }
        HEAP_NONEMPTY.store(true, std::sync::atomic::Ordering::Release);
    }
    tracing::info!(
        hash,
        stage,
        file = %code.path.display(),
        size = code.bytes.len(),
        blake3 = %&blake3::hash(&code.bytes).to_hex()[..16],
        vkd3d_hash = format_args!("{:016x}", fnv1(&code.bytes)),
        digest = if code.digest_set { "set (the file's did not match)" } else { "kept" },
        structure_views = %views_text(&file.views),
        heap_structures = file.heap,
        positions = if reads_positions(code) { "read" } else { "not read" },
        packed_shifts = code.packed_shifts,
        v1_table_abi = code.v1_table_abi,
        interface = %interface(host),
        "shader replaced"
    );
    Some(Applied {
        path: &code.path,
        packed_shifts: code.packed_shifts,
        bytes: code.bytes.clone(),
    })
}

/// Program `hash` of `stage` does not translate: said if the folder has a
/// replacement for it, which then is not used.
pub fn untranslated(hash: &str, stage: &str) {
    let Some(file) = file(hash, stage) else {
        return;
    };
    if file.interface.is_some() {
        // Its interface from the layout was refused: said there.
        return;
    }
    UNTRANSLATED.fetch_add(1, Relaxed);
    tracing::warn!(
        hash,
        stage,
        file = %file.path.display(),
        "shader replacement not used: the program does not translate, and its binding interface comes from the \
         translation"
    );
}

/// For program `hash` of `stage`, which does not translate, the interface
/// its replacement's `.interface` file asks for, if the folder has both: what
/// [`apply`] then puts the replacement in. Made from the console layout
/// `native`, as the translation binds the same parameters:
/// - user data for each `Constants` and `Table` parameter: dword `d` of the
///   parameter at index `user_data + d` (a parameter's ranges share it);
/// - the table lists `t<SLOT_TABLES>` when a table holds views;
/// - root descriptors (`Descriptor` parameters) as root views `b`, `t` or
///   `u<root parameter> space1` by the kind the used-resource list gives (a
///   root UAV gets no bias dword: the replacement reads it from its start);
/// - what the file adds ([`Interface`]).
///
/// A program with a spilled user-data table is refused (its parameters'
/// dwords are not where the layout says), as is a layout parameter of another
/// kind.
pub fn without_translation(hash: &str, stage: &str, native: &NativeProgram) -> Option<HostShader> {
    let file = file(hash, stage)?;
    let this_interface = file.interface.as_ref()?;
    let refuse = |why: String| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(hash, stage, file = %file.path.display(), "shader replacement refused: {why}");
        None
    };
    if spill::is_spilled(native) {
        return refuse(
            "the program does not translate and has a spilled user-data table".to_owned(),
        );
    }
    let mut host = HostShader {
        stage: native.stage,
        dxil: Vec::new(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        global_sampler_regs: false,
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
    };
    for item in &native.layout {
        match item.root {
            RootType::Constants | RootType::Table => {
                for dword in 0..item.sgprs.max(1) {
                    let index = u32::from(item.user_data) + dword;
                    if !host
                        .user_data
                        .iter()
                        .any(|this_user_data| this_user_data.index == index)
                    {
                        host.user_data.push(UserData {
                            index,
                            slot: item.slot,
                            root: item.root,
                            dword,
                            sparse: index,
                        });
                    }
                }
            }
            RootType::Descriptor => {
                let kinds: Vec<ResourceType> = native
                    .used
                    .iter()
                    .filter(|this_used| this_used.slot == item.slot && this_used.root == item.root)
                    .map(|this_used| this_used.kind)
                    .collect();
                let list = match kinds.first() {
                    Some(ResourceType::Cbv) => &mut host.root_cbvs,
                    Some(ResourceType::Srv) => &mut host.root_srvs,
                    Some(ResourceType::Uav) => &mut host.root_uavs,
                    _ => {
                        return refuse(format!(
                            "root descriptor parameter {} is read as {kinds:?}",
                            item.slot
                        ));
                    }
                };
                if !list.contains(&item.slot) {
                    list.push(item.slot);
                }
            }
            RootType::ImmediateSampler | RootType::ResourceHeap | RootType::SamplerHeap => {}
            RootType::Other(another) => {
                return refuse(format!("a layout parameter of kind {another}"));
            }
        }
    }
    let views_in_tables = native
        .used
        .iter()
        .any(|u| u.root == RootType::Table && !matches!(u.kind, ResourceType::Sampler));
    if views_in_tables {
        host.root_srvs.push(SLOT_TABLES);
    }
    if this_interface.strides {
        host.root_srvs.push(SLOT_STRIDES);
    }
    // The bytes each raw buffer view of the heap begins early by, as the
    // translation binds them for a program that reads views from tables or
    // the heap.
    if views_in_tables || this_interface.strides {
        host.root_srvs.push(SLOT_SHIFTS);
    }
    if let Some(index) = this_interface.group_base {
        if host
            .user_data
            .iter()
            .any(|this_user_data| this_user_data.index == index)
        {
            return refuse(format!(
                "user-data dword {index} is the layout's and the group base's"
            ));
        }
        host.user_data.push(UserData {
            index,
            slot: 0,
            root: RootType::Other(USER_GROUP_BASE),
            dword: 0,
            sparse: index,
        });
    }
    for &(data_words, compare) in &this_interface.samplers {
        let mut from_words_result = StaticSampler::from_words(data_words);
        if compare {
            from_words_result.filter |= 0x80;
        }
        host.samplers.push(data_words);
        host.static_samplers.push(from_words_result);
    }
    host.user_data
        .sort_by_key(|this_user_data| this_user_data.index);
    WITHOUT.fetch_add(1, Relaxed);
    tracing::debug!(
        hash,
        stage,
        file = %file.path.display(),
        interface = %interface(&host),
        "shader replacement: the program does not translate, the replacement's interface is made from the console \
         layout and its .interface file"
    );
    Some(host)
}

// A graphics signature or v1 table can only be checked against the translation.
// A .views file alone says nothing about the rest of the binding interface.
fn independent_interface(stage: &str, file: &File) -> bool {
    stage == "compute"
        && file.interface.is_some()
        && !file.views.is_empty()
        && !file.v1_table_abi
        && !file.packed_shifts
        && !code(file).packed_shifts
}

pub(crate) fn has_independent_interface(digest: &str, stage: &str) -> bool {
    file(digest, stage).is_some_and(|value| independent_interface(stage, value))
}

/// Whether an active replacement file is loaded for `(hash, stage)` and not skipped by env.
pub(crate) fn has_active_replacement(digest: &str, stage: &str) -> bool {
    !skipped_by_env(digest) && entry(digest, stage).is_some()
}

/// Whether the replacement in use for program `hash` picks structures from
/// the view heap (its `.views` file's `heap` line).
pub fn heap_structures(digest: &str) -> bool {
    if !HEAP_NONEMPTY.load(std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    ReplacementHash::parse(digest).is_some_and(|digest| {
        HEAP.lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains(&digest)
    })
}

/// Programs replaced, files refused and files for programs that do not
/// translate (and have no interface of their own), since the start.
pub fn counts() -> [u64; 3] {
    [
        REPLACED.load(Relaxed),
        REFUSED.load(Relaxed),
        UNTRANSLATED.load(Relaxed),
    ]
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let [replaced, refused, untranslated] = counts();
    let without_translation = WITHOUT.load(Relaxed);
    tracing::debug!(
        replaced,
        without_translation,
        refused,
        untranslated,
        "shader replacements since the start: programs replaced, of which without a translation (an interface \
         from the layout), files refused (when the folder was read or at the program's first use), files for \
         programs that do not translate"
    );
}

#[cfg(test)]
mod tests {
    use super::{NvidiaShadowPolicy, nvidia_shadow_policy};

    #[test]
    fn replacement_folder_is_looked_for_beside_the_exe_then_in_both_build_tree_layouts() {
        use std::path::Path;
        let repo = Path::new("repo");
        let target = repo.join("target");
        // `cargo build --release -p velo`: target\release\velo.exe, and build.rs
        // writes target\shader-replace, one level up.
        let plain = target.join("release");
        assert_eq!(
            super::candidates(&plain),
            vec![
                plain.join("shader-replace"),
                target.join("shader-replace"),
                repo.join("shader-replace"),
            ]
        );
        // `--target x86_64-pc-windows-msvc`: target\<target>\release\velo.exe,
        // two levels up, as before.
        let explicit = target.join("x86_64-pc-windows-msvc").join("release");
        assert_eq!(
            super::candidates(&explicit)[2],
            target.join("shader-replace")
        );
    }

    #[test]
    fn replacement_hash_uses_inline_u64_and_preserves_filename_format() {
        assert_eq!(
            std::mem::size_of::<super::ReplacementHash>(),
            std::mem::size_of::<u64>()
        );
        let digest = super::ReplacementHash::parse("191ecaed66eea3b1").unwrap();
        assert_eq!(digest.0, 0x191ecaed66eea3b1);

        assert!(super::ReplacementHash::parse("191ECAED66EEA3B1").is_none());
        assert!(super::ReplacementHash::parse("191ecaed66eea3").is_none());
        assert!(super::ReplacementHash::parse("191ecaed66eea3bZ").is_none());
        let (parsed, stage, _) = super::key("191ecaed66eea3b1.compute.dxil", ".dxil").unwrap();
        assert_eq!(super::ReplacementHash::parse(&parsed), Some(digest));
        assert_eq!(stage, "compute");
        assert!(super::key("191ECAED66EEA3B1.compute.dxil", ".dxil").is_none());
    }

    #[test]
    fn nvidia_shadow_policy_scopes_oom_workaround_to_blackwell_and_selects_od() {
        const H: &str = "191ecaed66eea3b1";
        assert_eq!(
            nvidia_shadow_policy(H, "compute", None, Some(61742), false, true),
            NvidiaShadowPolicy::UseO3
        );
        assert_eq!(
            nvidia_shadow_policy(H, "compute", None, Some(61692), false, false),
            NvidiaShadowPolicy::UseO3
        );

        for drv in [61656, 61664, 61692, 61714] {
            assert_eq!(
                nvidia_shadow_policy(H, "compute", None, Some(drv), true, true),
                NvidiaShadowPolicy::UseOd
            );
            assert_eq!(
                nvidia_shadow_policy(H, "compute", None, Some(drv), true, false),
                NvidiaShadowPolicy::SkipMissingOd
            );
        }

        assert_eq!(
            nvidia_shadow_policy(H, "compute", None, Some(62147), true, true),
            NvidiaShadowPolicy::UseO3
        );
        assert_eq!(
            nvidia_shadow_policy(H, "compute", None, None, true, true),
            NvidiaShadowPolicy::UseO3
        );

        assert_eq!(
            nvidia_shadow_policy(H, "compute", Some("1"), Some(61664), true, true),
            NvidiaShadowPolicy::UseO3
        );
        assert_eq!(
            nvidia_shadow_policy(H, "compute", Some("o3"), Some(61664), true, true),
            NvidiaShadowPolicy::UseO3
        );
        assert_eq!(
            nvidia_shadow_policy(H, "compute", Some("od"), Some(61742), false, true),
            NvidiaShadowPolicy::UseOd
        );
        assert_eq!(
            nvidia_shadow_policy(H, "compute", Some("od"), Some(61742), false, false),
            NvidiaShadowPolicy::UseO3
        );
        assert_eq!(
            nvidia_shadow_policy(H, "compute", Some("0"), Some(61742), false, true),
            NvidiaShadowPolicy::SkipByOverride
        );
        assert_eq!(
            nvidia_shadow_policy(H, "compute", Some("off"), Some(62147), true, true),
            NvidiaShadowPolicy::SkipByOverride
        );
        assert_eq!(
            nvidia_shadow_policy(H, "compute", Some("0"), Some(62147), true, true),
            NvidiaShadowPolicy::SkipByOverride
        );
        assert_eq!(
            nvidia_shadow_policy(
                "07c93bfb77fecebb",
                "compute",
                Some("0"),
                Some(61664),
                true,
                true
            ),
            NvidiaShadowPolicy::UseO3
        );
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn the_folder_identity_follows_every_file_and_subfolder() {
        let folder = std::env::temp_dir().join(format!(
            "velo-shader-replace-identity-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join(AT_6_10)).unwrap();
        std::fs::write(folder.join("0123456789abcdef.ps.dxil"), b"program").unwrap();
        std::fs::write(
            folder.join(AT_6_10).join("0123456789abcdef.ps.dxil"),
            b"program-6-10",
        )
        .unwrap();
        let digest = || {
            let mut hash = blake3::Hasher::new();
            listing_identity(&mut hash, &folder, &folder);
            *hash.finalize().as_bytes()
        };
        let first = digest();
        assert_eq!(digest(), first);
        std::fs::write(
            folder.join(AT_6_10).join("0123456789abcdef.ps.dxil"),
            b"program-6-10-rebuilt",
        )
        .unwrap();
        let rebuilt = digest();
        assert_ne!(rebuilt, first);
        std::fs::write(folder.join("0123456789abcdef.ps.views"), b"heap").unwrap();
        assert_ne!(digest(), rebuilt);
        let _ = std::fs::remove_dir_all(&folder);
    }
}

#[cfg(test)]
mod env_tests {
    use super::{named_folder, off_value};
    use std::ffi::OsStr;
    use std::path::PathBuf;

    #[test]
    fn the_off_values_are_read_whatever_their_case_and_spaces() {
        for item in ["0", "off", "none", "OFF", "Off", " None ", "0 "] {
            assert!(off_value(item), "{item:?} turns the replacements off");
        }
        for item in ["1", r"D:\shaders", "offline"] {
            assert!(!off_value(item), "{item:?} is not an off value");
        }
    }

    #[test]
    fn a_named_folder_is_taken_without_the_spaces_around_it() {
        // `set VELO_SHADER_REPLACE=D:\x && velo ...` in cmd keeps the space
        // before `&&`; Windows names never end in a space.
        assert_eq!(
            named_folder(OsStr::new(r"D:\velo\shader-replace ")),
            Some(PathBuf::from(r"D:\velo\shader-replace"))
        );
        assert_eq!(
            named_folder(OsStr::new(r"D:\velo\shader-replace")),
            Some(PathBuf::from(r"D:\velo\shader-replace"))
        );
        // Only spaces: as if unset, the default folders are looked for.
        assert_eq!(named_folder(OsStr::new("  ")), None);
    }
}

#[cfg(test)]
mod manifest_abi_tests {
    use super::*;
    use velo_shader::emit::StoreProvenance;

    fn dummy_file(
        file_path: &str,
        v1_table_abi: bool,
        packed_shifts: bool,
        quad_fallback: bool,
    ) -> File {
        File {
            store_provenance: StoreProvenance::unknown(),
            path: PathBuf::from(file_path),
            bytes: Arc::from([]),
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            packed_shifts,
            quad_fallback,
            v1_table_abi,
            interface: None,
            wide: None,
            od: None,
            at_6_10: None,
        }
    }

    #[test]
    fn only_complete_compute_metadata_can_bypass_translation() {
        let mut dummy_file_result = dummy_file("example.compute.dxil", false, false, false);
        dummy_file_result.views.push(View {
            k: 0,
            slot: 1,
            dword: 2,
            positions: false,
        });
        assert!(!independent_interface("compute", &dummy_file_result));
        dummy_file_result.interface = Some(Interface::default());
        assert!(independent_interface("compute", &dummy_file_result));
        for stage in ["pixel", "vertex", "mesh"] {
            assert!(!independent_interface(stage, &dummy_file_result));
        }
        dummy_file_result.packed_shifts = true;
        assert!(!independent_interface("compute", &dummy_file_result));
        dummy_file_result.packed_shifts = false;
        dummy_file_result.v1_table_abi = true;
        assert!(!independent_interface("compute", &dummy_file_result));
        dummy_file_result.v1_table_abi = false;
        dummy_file_result.views.clear();
        assert!(!independent_interface("compute", &dummy_file_result));
    }

    const INDEPENDENT_COMPUTE: [&str; 5] = [
        "002e93a6cc2aa355",
        "07c93bfb77fecebb",
        "0e64f14fae060d04",
        "96ccb14ef981fd85",
        "dbdbf36298727135",
    ];

    #[test]
    fn independent_compute_replacements_have_complete_sidecars() {
        let folder =
            std::env::temp_dir().join(format!("velo-independent-sidecars-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file_path = folder.join("002e93a6cc2aa355.compute.dxil");
        std::fs::write(
            file_path.with_extension("interface"),
            "user 2 group-base
strides
",
        )
        .unwrap();
        std::fs::write(
            file_path.with_extension("views"),
            "heap
0 1 0
",
        )
        .unwrap();
        let mut file = dummy_file(file_path.to_str().unwrap(), false, false, false);
        file.interface = Some(read_interface(&file_path.with_extension("interface")).unwrap());
        (file.views, file.heap) = views(&file_path.with_extension("views")).unwrap();
        assert!(independent_interface("compute", &file));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    #[ignore = "requires the five original <hash>.dxbc files in VELO_DETERMINISM_CORPUS"]
    fn independent_compute_originals_now_translate() {
        use velo_shader::emit;
        let folder = PathBuf::from(std::env::var_os("VELO_DETERMINISM_CORPUS").unwrap());
        for digest in INDEPENDENT_COMPUTE {
            let raw_bytes = std::fs::read(folder.join(format!("{digest}.dxbc"))).unwrap();
            assert_eq!(&blake3::hash(&raw_bytes).to_hex()[..16], digest);
            let translated = emit::translate(&raw_bytes);
            assert!(
                translated.is_ok(),
                "{digest} failed native translation: {:?}",
                translated.err()
            );
        }
    }

    #[test]
    fn hash_list_parses_comments_case_and_flags_bad_lines() {
        let (listed, bad) = parse_hash_list(
            "# header comment\n\n0123456789ABCDEF # inline\nnot_a_hash\nfedcba9876543210\n",
        );
        assert_eq!(listed.len(), 2);
        assert!(listed.contains(&ReplacementHash::parse("0123456789abcdef").unwrap()));
        assert!(listed.contains(&ReplacementHash::parse("fedcba9876543210").unwrap()));
        assert_eq!(bad, vec![4]);
    }

    #[test]
    fn is_hash_list_recognizes_all_three_manifest_files() {
        assert!(is_hash_list(Path::new("packed_shifts.txt")));
        assert!(is_hash_list(Path::new("/dir/v1_table_abi.txt")));
        assert!(is_hash_list(Path::new("quad_fallback.txt")));
        assert!(!is_hash_list(Path::new("0123456789abcdef.pixel.dxil")));
        assert!(!is_hash_list(Path::new("notes.txt")));
    }

    #[test]
    fn mark_helpers_respect_plain_and_pixel_invariants() {
        let h1 = "0123456789abcdef".to_owned();
        let h2 = "fedcba9876543210".to_owned();
        let mut files = HashMap::new();
        files.insert(
            (h1.clone(), "pixel"),
            dummy_file("a.pixel.dxil", false, false, false),
        );
        let mut heap_file = dummy_file("b.compute.dxil", false, false, false);
        heap_file.heap = true;
        files.insert((h2.clone(), "compute"), heap_file);

        let listed: HashSet<_> = [
            ReplacementHash::parse(&h1).unwrap(),
            ReplacementHash::parse(&h2).unwrap(),
        ]
        .into_iter()
        .collect();

        mark_packed_shifts(&mut files, &listed);
        mark_v1_table_abi(&mut files, &listed);
        mark_quad_fallback(&mut files, &listed);

        let file = &files[&(h1, "pixel")];
        assert!(file.packed_shifts);
        assert!(file.v1_table_abi);
        assert!(file.quad_fallback);

        let f2 = &files[&(h2, "compute")];
        assert!(f2.packed_shifts);
        assert!(
            !f2.v1_table_abi,
            "heap replacement must not take v1_table_abi"
        );
        assert!(
            !f2.quad_fallback,
            "compute replacement must not take quad_fallback"
        );
    }

    #[test]
    fn settle_tables_preserves_v1_table_abi_and_clears_legacy() {
        let make_host = || HostShader {
            dxil: Vec::new(),
            stage: HwStage::Ps,
            user_data: vec![UserData {
                index: 0,
                slot: 2,
                root: RootType::Table,
                dword: 0,
                sparse: 0,
            }],
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            global_sampler_regs: false,
            half_views: vec![(2, 4)],
            half_accesses: 7,
            slot_views: vec![(2, 0)],
            store_provenance: Default::default(),
            root_indexed_views: Vec::new(),
            lds_meetings: [3, 5],
            constant_reads: Vec::new(),
            flat_tables: Vec::new(),
            promo_cbvs: Vec::new(),
            static_views: Vec::new(),
        };

        let mut v1_host = make_host();
        let v1_file = dummy_file("v1.pixel.dxil", true, true, false);
        settle_tables(&v1_file, &mut v1_host);
        assert_eq!(v1_host.half_views, vec![(2, 4)]);
        assert_eq!(v1_host.half_accesses, 7);
        assert_eq!(v1_host.slot_views, vec![(2, 0)]);
        assert_eq!(v1_host.lds_meetings, [0, 0]);

        let mut legacy_host = make_host();
        let legacy_file = dummy_file("legacy.pixel.dxil", false, false, false);
        settle_tables(&legacy_file, &mut legacy_host);
        assert!(legacy_host.half_views.is_empty());
        assert_eq!(legacy_host.half_accesses, 0);
        assert_eq!(
            legacy_host.slot_views,
            vec![(2, velo_shader::emit::EVERY_ENTRY)]
        );
        assert_eq!(legacy_host.lds_meetings, [0, 0]);
    }

    #[test]
    #[ignore]
    fn real_pack_folder_reads_with_zero_refusals() {
        let folder = PathBuf::from(
            std::env::var("VELO_TEST_SHADERS_DIR")
                .expect("set VELO_TEST_SHADERS_DIR to shader pack folder"),
        );
        let earlier = REFUSED.load(Relaxed);
        let files = read(&folder).expect("shader_replace::read failed on real pack");
        let added_refused = REFUSED.load(Relaxed) - earlier;
        let with_packed = files.values().filter(|file| file.packed_shifts).count();
        let with_v1 = files.values().filter(|file| file.v1_table_abi).count();
        let with_quad = files.values().filter(|file| file.quad_fallback).count();
        eprintln!(
            "REAL_PACK dir={} usable={} refused={} packed_shifts={} v1_table_abi={} quad_fallback={}",
            folder.display(),
            files.len(),
            added_refused,
            with_packed,
            with_v1,
            with_quad
        );
        assert_eq!(added_refused, 0, "expected 0 refused files in real pack");
        assert!(
            files.len() >= 400,
            "expected >=400 usable shaders, got {}",
            files.len()
        );
        assert!(with_packed > 0, "expected packed_shifts.txt shaders");
        assert!(with_v1 > 0, "expected v1_table_abi.txt shaders");
    }

    fn minimal_sig_container(fourcc: Option<[u8; 4]>, comp: u32) -> Vec<u8> {
        let mut pieces: Vec<([u8; 4], Vec<u8>)> = Vec::new();
        if let Some(marker) = fourcc {
            let mut signature = Vec::new();
            signature.extend(1u32.to_le_bytes());
            signature.extend(8u32.to_le_bytes());
            for item in [0u32, 40, 0, 0, comp, 1] {
                signature.extend(item.to_le_bytes());
            }
            signature.extend([0x0f, 0x0f, 0, 0]);
            signature.extend(0u32.to_le_bytes());
            signature.extend_from_slice(b"TEXCOORD\0\0\0\0");
            pieces.push((marker, signature));
        }
        let table = 32 + 4 * pieces.len();
        let total = table + pieces.iter().map(|(_, d)| 8 + d.len()).sum::<usize>();
        let mut output = Vec::with_capacity(total);
        output.extend_from_slice(b"DXBC");
        output.extend([0u8; 16]);
        output.extend(1u16.to_le_bytes());
        output.extend(0u16.to_le_bytes());
        output.extend((total as u32).to_le_bytes());
        output.extend((pieces.len() as u32).to_le_bytes());
        let mut off = table;
        for (_, d) in &pieces {
            output.extend((off as u32).to_le_bytes());
            off += 8 + d.len();
        }
        for (marker, d) in &pieces {
            output.extend_from_slice(marker);
            output.extend((d.len() as u32).to_le_bytes());
            output.extend_from_slice(d);
        }
        output
    }

    #[test]
    fn packed_uint_rows_reject_float_and_missing_channels() {
        let uint = minimal_sig_container(Some(*b"OSG1"), 1);
        let float = minimal_sig_container(Some(*b"OSG1"), 3);
        let mut input = minimal_sig_container(Some(*b"ISG1"), 1);
        assert!(!signatures_compatible("mesh", &uint, &float));
        assert!(!stages_link_compatible(&float, &input));
        assert!(stages_link_compatible(&uint, &input));

        let mut narrow = uint.clone();
        let row_mask = 36 + 8 + 8 + 24;
        narrow[row_mask] = 3;
        assert!(!signatures_compatible("vertex", &uint, &narrow));
        assert!(!stages_link_compatible(&narrow, &input));
        input[row_mask] = 3;
        assert!(stages_link_compatible(&uint, &input));
        assert!(stages_link_compatible(&narrow, &input));
    }

    #[test]
    fn signatures_compatible_rejects_f16_vs_f32_osg1_and_isg1_and_allows_matches() {
        let millis_f32 = minimal_sig_container(Some(*b"OSG1"), 3);
        let millis_f16 = minimal_sig_container(Some(*b"OSG1"), 6);
        let ps_f32 = minimal_sig_container(Some(*b"ISG1"), 3);
        let ps_f16 = minimal_sig_container(Some(*b"ISG1"), 6);
        let cs = minimal_sig_container(None, 0);

        assert!(signatures_compatible("compute", &[], &cs));
        assert!(signatures_compatible("compute", &millis_f32, &millis_f16));
        assert!(signatures_compatible("mesh", &[], &millis_f16));
        assert!(signatures_compatible("mesh", &millis_f32, &millis_f32));
        assert!(signatures_compatible("mesh", &millis_f16, &millis_f16));
        assert!(!signatures_compatible("mesh", &millis_f32, &millis_f16));
        assert!(!signatures_compatible("mesh", &millis_f16, &millis_f32));
        assert!(signatures_compatible("pixel", &ps_f32, &ps_f32));
        assert!(!signatures_compatible("pixel", &ps_f32, &ps_f16));
        assert!(!signatures_compatible("pixel", &ps_f16, &ps_f32));
        // Pixel OSG1 (SV_Target outputs) does not break inter-stage linkage.
        assert!(signatures_compatible("pixel", &millis_f32, &millis_f16));
        // Malformed replacement with huge count (0xFFFFFFFF) must refuse cleanly without OOM.
        let mut corrupt = minimal_sig_container(Some(*b"OSG1"), 3);
        let pos = corrupt.windows(4).position(|pair| pair == b"OSG1").unwrap();
        corrupt[pos + 8..pos + 12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(!signatures_compatible("mesh", &millis_f32, &corrupt));
    }

    #[test]
    fn sig_guard_env_defaults_on_and_disables_explicitly() {
        assert!(parse_env_default_on(None));
        for enabled in ["", "1", "true", "on", "yes"] {
            assert!(parse_env_default_on(Some(enabled)), "{enabled}");
        }
        for off in ["0", "false", "OFF", "No", " 0 "] {
            assert!(!parse_env_default_on(Some(off)), "{off}");
        }
    }
}

#[cfg(test)]
mod hdr_replace_precedence_tests {
    use super::*;
    use crate::tonemap::LAYER_CONSTANTS_SPACE;

    fn minimal_pixel_dxil(with_layer_cbv: bool) -> Vec<u8> {
        let mut dxil = Vec::new();
        dxil.extend_from_slice(&0x0000_0066u32.to_le_bytes()); // Pixel SM 6.6
        dxil.extend_from_slice(&7u32.to_le_bytes()); // 7 dwords = 28 bytes
        dxil.extend_from_slice(b"DXIL");
        dxil.extend_from_slice(&0x0001_0006u32.to_le_bytes());
        dxil.extend_from_slice(&16u32.to_le_bytes()); // offset from byte 8 -> byte 24
        dxil.extend_from_slice(&4u32.to_le_bytes()); // bitcode len
        dxil.extend_from_slice(&[b'B', b'C', 0xC0, 0xDE]);

        let mut psv0 = Vec::new();
        psv0.extend_from_slice(&24u32.to_le_bytes()); // info size
        psv0.extend_from_slice(&[0u8; 24]); // info payload
        if with_layer_cbv {
            psv0.extend_from_slice(&1u32.to_le_bytes()); // resource count
            psv0.extend_from_slice(&24u32.to_le_bytes()); // record stride
            for item in [2u32, LAYER_CONSTANTS_SPACE, 13, 13, 0, 0] {
                psv0.extend_from_slice(&item.to_le_bytes());
            }
        } else {
            psv0.extend_from_slice(&0u32.to_le_bytes());
        }

        let pieces: [([u8; 4], &[u8]); 2] = [(*b"DXIL", &dxil), (*b"PSV0", &psv0)];
        let table = 32 + 4 * pieces.len();
        let total = table + pieces.iter().map(|(_, d)| 8 + d.len()).sum::<usize>();
        let mut output = Vec::with_capacity(total);
        output.extend_from_slice(b"DXBC");
        output.extend([0u8; 16]);
        output.extend_from_slice(&1u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&(total as u32).to_le_bytes());
        output.extend_from_slice(&(pieces.len() as u32).to_le_bytes());
        let mut off = table;
        for (_, d) in &pieces {
            output.extend_from_slice(&(off as u32).to_le_bytes());
            off += 8 + d.len();
        }
        for (marker, d) in &pieces {
            output.extend_from_slice(marker);
            output.extend_from_slice(&(d.len() as u32).to_le_bytes());
            output.extend_from_slice(d);
        }
        let digest = velo_shader::emit::container_digest(&output);
        output[4..20].copy_from_slice(&digest);
        output
    }

    #[test]
    fn appledouble_replacements_and_sidecars_are_ignored_without_a_refusal() {
        let folder = std::env::temp_dir().join(format!("velo-appledouble-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for file in [
            "._1234.dxil",
            "._123456789abcdef0.pixel.dxil",
            "._123456789abcdef0.pixel.views",
        ] {
            std::fs::write(folder.join(file), b"AppleDouble").unwrap();
        }
        std::fs::write(
            folder.join("123456789abcdef0.pixel.dxil"),
            minimal_pixel_dxil(false),
        )
        .unwrap();

        let (files, rejected) = read_with_effects(&folder, false, false, false, |_| None).unwrap();
        assert_eq!(rejected, 0);
        assert!(files.contains_key(&("123456789abcdef0".to_owned(), "pixel")));
        assert_eq!(files.len(), 1);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn every_file_of_a_joined_composite_is_left_to_the_join_and_other_replacements_are_kept() {
        let folder =
            std::env::temp_dir().join(format!("velo-join-replacements-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("heap-2097152")).unwrap();
        let joins = |digest| {
            if velo_shader::emit::hdr_join::PROGRAMS.contains(&digest) {
                Some(41)
            } else {
                velo_shader::emit::hdr_join::BLITS
                    .contains(&digest)
                    .then_some(42)
            }
        };
        let read = || read_with_effects(&folder, true, true, true, joins).unwrap();
        assert!(read().0.is_empty());
        let owned: Vec<String> = velo_shader::emit::hdr_join::PROGRAMS
            .iter()
            .chain(velo_shader::emit::hdr_join::BLITS)
            .map(|digest| format!("{digest:016x}"))
            .collect();
        assert_eq!(owned.len(), 14);
        for digest in &owned {
            for suffix in ["", ".hdr", ".vignette"] {
                std::fs::write(
                    folder.join(format!("{digest}.pixel{suffix}.dxil")),
                    minimal_pixel_dxil(!suffix.is_empty()),
                )
                .unwrap();
            }
            std::fs::write(
                folder
                    .join("heap-2097152")
                    .join(format!("{digest}.pixel.dxil")),
                minimal_pixel_dxil(false),
            )
            .unwrap();
            std::fs::write(folder.join(format!("{digest}.pixel.views")), b"unused").unwrap();
            std::fs::write(folder.join(format!("{digest}.pixel.interface")), b"unused").unwrap();
        }
        let another = "123456789abcdef0";
        let plain = folder.join(format!("{another}.pixel.dxil"));
        std::fs::write(&plain, minimal_pixel_dxil(false)).unwrap();
        let (files, rejected) = read();
        assert_eq!(rejected, 0);
        assert_eq!(files.len(), 1);
        assert_eq!(files[&(another.to_owned(), "pixel")].path, plain);

        let (_, rejected) = read_with_effects(&folder, true, true, true, |_| None).unwrap();
        assert!(
            rejected > 0,
            "with the join off the composites' sidecars are read again"
        );
        for digest in &owned {
            for sidecar in ["views", "interface"] {
                std::fs::remove_file(folder.join(format!("{digest}.pixel.{sidecar}"))).unwrap();
            }
        }
        let (files, rejected) = read_with_effects(&folder, true, true, true, |_| None).unwrap();
        assert_eq!(rejected, 0);
        assert_eq!(files.len(), owned.len() + 1);
        assert!(
            owned
                .iter()
                .all(|digest| files.contains_key(&(digest.clone(), "pixel")))
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_runtime_armed_vignette_on_start_leaves_composites_to_the_translation_and_a_default_start_keeps_them()
     {
        let folder =
            std::env::temp_dir().join(format!("velo-vignette-runtime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("heap-2097152")).unwrap();
        let armed = |digest| {
            velo_shader::emit::hdr_join::PROGRAMS
                .contains(&digest)
                .then_some(43)
        };
        let composites: Vec<String> = velo_shader::emit::hdr_join::PROGRAMS
            .iter()
            .map(|digest| format!("{digest:016x}"))
            .collect();
        for digest in &composites {
            for suffix in ["", ".hdr", ".vignette"] {
                std::fs::write(
                    folder.join(format!("{digest}.pixel{suffix}.dxil")),
                    minimal_pixel_dxil(!suffix.is_empty()),
                )
                .unwrap();
            }
        }
        let another = "123456789abcdef0";
        let plain = folder.join(format!("{another}.pixel.dxil"));
        std::fs::write(&plain, minimal_pixel_dxil(false)).unwrap();

        for (subject, header_output) in [("SDR", false), ("HDR with tone mapping off", true)] {
            let (files, rejected) =
                read_with_effects(&folder, false, false, header_output, armed).unwrap();
            assert_eq!(rejected, 0, "{subject}");
            assert_eq!(
                files.len(),
                1,
                "{subject}: every composite file is left to the hooked translation"
            );
            assert_eq!(
                files[&(another.to_owned(), "pixel")].path,
                plain,
                "{subject}"
            );
        }

        for (subject, header_output) in [("SDR", false), ("HDR with tone mapping off", true)] {
            let (files, rejected) =
                read_with_effects(&folder, false, false, header_output, |_| None).unwrap();
            assert_eq!(rejected, 0, "{subject}");
            assert_eq!(
                files.len(),
                composites.len() + 1,
                "{subject}: a default start keeps its plain replacements"
            );
            for digest in &composites {
                let file = &files[&(digest.clone(), "pixel")];
                assert_eq!(
                    file.path,
                    folder.join(format!("{digest}.pixel.dxil")),
                    "{subject}"
                );
                assert!(!is_hdr_replacement(file), "{subject}");
            }
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_vignette_only_join_drops_the_plain_and_vignette_composites_but_keeps_a_wanted_hdr_one() {
        let folder =
            std::env::temp_dir().join(format!("velo-vignette-join-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let digest = "7c649c422f6208e4";
        let vignette_only = |h| (h == 0x7c64_9c42_2f62_08e4).then_some(43);
        for suffix in ["", ".hdr", ".vignette"] {
            std::fs::write(
                folder.join(format!("{digest}.pixel{suffix}.dxil")),
                minimal_pixel_dxil(!suffix.is_empty()),
            )
            .unwrap();
        }
        let (sdr, rejected) =
            read_with_effects(&folder, false, true, false, vignette_only).unwrap();
        assert_eq!(rejected, 0);
        assert!(
            sdr.is_empty(),
            "SDR with the vignette off: the joined translation draws the composite"
        );
        let (header, rejected) =
            read_with_effects(&folder, true, true, true, vignette_only).unwrap();
        assert_eq!(rejected, 0);
        assert!(is_hdr_replacement(&header[&(digest.to_owned(), "pixel")]));
        assert!(!joined_variant(
            &format!("{digest}.pixel.hdr.dxil"),
            true,
            vignette_only
        ));
        assert!(joined_variant(
            &format!("{digest}.pixel.hdr.dxil"),
            false,
            vignette_only
        ));
        assert!(joined_variant(
            &format!("{digest}.pixel.vignette.dxil"),
            true,
            vignette_only
        ));
        assert!(joined_variant(
            &format!("{digest}.pixel.dxil"),
            true,
            vignette_only
        ));
        assert!(!joined_variant(
            &format!("{digest}.pixel.dxil"),
            true,
            |_| None
        ));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn hdr_replacement_only_loads_when_hdr_tonemap_wanted_and_supersedes_sdr() {
        assert_eq!(
            key("7c649c422f6208e4.pixel.hdr.dxil", ".hdr.dxil").map(|(h, s, _)| (h, s)),
            Some(("7c649c422f6208e4".to_owned(), "pixel"))
        );
        assert_eq!(
            key("7c649c422f6208e4.pixel.dxil", ".dxil").map(|(h, s, _)| (h, s)),
            Some(("7c649c422f6208e4".to_owned(), "pixel"))
        );
        assert!("7c649c422f6208e4.pixel.dxil" < "7c649c422f6208e4.pixel.hdr.dxil");

        let scratch = std::env::temp_dir().join(format!("velo_hdr_prec_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(scratch.join("heap-2097152")).unwrap();

        let sdr_bytes = minimal_pixel_dxil(false);
        let header_bytes = minimal_pixel_dxil(true);
        std::fs::write(scratch.join("7c649c422f6208e4.pixel.dxil"), &sdr_bytes).unwrap();
        std::fs::write(
            scratch.join("7c649c422f6208e4.pixel.hdr.dxil"),
            &header_bytes,
        )
        .unwrap();
        std::fs::write(
            scratch
                .join("heap-2097152")
                .join("7c649c422f6208e4.pixel.dxil"),
            &sdr_bytes,
        )
        .unwrap();
        std::fs::write(
            scratch
                .join("heap-2097152")
                .join("7c649c422f6208e4.pixel.hdr.dxil"),
            &header_bytes,
        )
        .unwrap();

        let (sdr_map, _) = read_with_effects(&scratch, false, false, false, |_| None).unwrap();
        let sdr_file = sdr_map
            .get(&("7c649c422f6208e4".to_owned(), "pixel"))
            .expect("SDR loaded");
        assert!(
            sdr_file
                .path
                .to_string_lossy()
                .ends_with("7c649c422f6208e4.pixel.dxil")
        );
        assert!(!sdr_file.bindings.iter().any(layer_constants_binding));
        assert!(sdr_file.wide.is_some());

        let (header_map, _) = read_with_effects(&scratch, true, false, true, |_| None).unwrap();
        let header_file = header_map
            .get(&("7c649c422f6208e4".to_owned(), "pixel"))
            .expect("HDR loaded");
        assert!(
            header_file
                .path
                .to_string_lossy()
                .ends_with("7c649c422f6208e4.pixel.hdr.dxil")
        );
        assert!(header_file.bindings.iter().any(layer_constants_binding));
        assert!(
            header_file.wide.is_some(),
            "HDR replacement must attach 2M heap-2097152 variant"
        );
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn vignette_override_selects_composites_without_loading_hdr_output_helpers() {
        let scratch = std::env::temp_dir().join(format!("velo_vignette_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch).unwrap();
        let plain = "7c649c422f6208e4";
        let translated = "04162eaed327d750";
        let pq = "6c948c6e56430fb7";
        for (digest, suffix, constants) in [
            (plain, "", false),
            (plain, ".hdr", true),
            (plain, ".vignette", true),
            (translated, ".hdr", true),
            (pq, ".hdr", true),
        ] {
            std::fs::write(
                scratch.join(format!("{digest}.pixel{suffix}.dxil")),
                minimal_pixel_dxil(constants),
            )
            .unwrap();
        }
        let (mapping, _) = read_with_effects(&scratch, false, true, false, |_| None).unwrap();
        assert_eq!(mapping.len(), 1);
        let file = &mapping[&(plain.to_owned(), "pixel")];
        assert!(file.path.to_string_lossy().ends_with(".vignette.dxil"));
        assert!(file.bindings.iter().any(layer_constants_binding));

        let (mapping, _) = read_with_effects(&scratch, false, true, true, |_| None).unwrap();
        assert_eq!(mapping.len(), 2);
        assert!(is_hdr_replacement(&mapping[&(plain.to_owned(), "pixel")]));
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn replacement_application_shares_the_loaded_dxil() {
        let folder =
            std::env::temp_dir().join(format!("velo-shared-replacement-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let digest = "6318f669e4f17d65";
        let file_path = folder.join(format!("{digest}.pixel.dxil"));
        let raw_bytes = minimal_pixel_dxil(false);
        std::fs::write(&file_path, &raw_bytes).unwrap();
        let (_, file) = load(&file_path).unwrap();
        let mut host = HostShader {
            stage: HwStage::Ps,
            dxil: raw_bytes,
            ..super::sparse_layout_tests::dense_pixel_reading_17_then_9()
        };
        let applied = apply_file(digest, "pixel", &mut host, &file).unwrap();
        assert!(Arc::ptr_eq(&applied.bytes, &file.bytes));
        assert!(host.dxil.is_empty());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn hdr_replacement_skips_packed_shifts_and_v1_table_abi_while_sdr_keeps_them() {
        let scratch = std::env::temp_dir().join(format!("velo_hdr_abi_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(scratch.join("heap-2097152")).unwrap();

        let sdr_bytes = minimal_pixel_dxil(false);
        let header_bytes = minimal_pixel_dxil(true);
        std::fs::write(scratch.join("6318f669e4f17d65.pixel.dxil"), &sdr_bytes).unwrap();
        std::fs::write(
            scratch.join("6318f669e4f17d65.pixel.hdr.dxil"),
            &header_bytes,
        )
        .unwrap();
        std::fs::write(
            scratch
                .join("heap-2097152")
                .join("6318f669e4f17d65.pixel.dxil"),
            &sdr_bytes,
        )
        .unwrap();
        std::fs::write(
            scratch
                .join("heap-2097152")
                .join("6318f669e4f17d65.pixel.hdr.dxil"),
            &header_bytes,
        )
        .unwrap();
        std::fs::write(
            scratch.join("packed_shifts.txt"),
            "6318f669e4f17d65
",
        )
        .unwrap();
        std::fs::write(
            scratch.join("v1_table_abi.txt"),
            "6318f669e4f17d65
",
        )
        .unwrap();

        let (sdr_map, _) = read_with_effects(&scratch, false, false, false, |_| None).unwrap();
        let sdr_file = sdr_map
            .get(&("6318f669e4f17d65".to_owned(), "pixel"))
            .expect("SDR loaded");
        assert!(
            sdr_file.packed_shifts,
            "SDR replacement must honor packed_shifts.txt"
        );
        assert!(
            sdr_file.v1_table_abi,
            "SDR replacement must honor v1_table_abi.txt"
        );
        let sdr_wide = sdr_file.wide.as_deref().expect("SDR wide variant");
        assert!(sdr_wide.packed_shifts && sdr_wide.v1_table_abi);

        let (header_map, _) = read_with_effects(&scratch, true, false, true, |_| None).unwrap();
        let header_file = header_map
            .get(&("6318f669e4f17d65".to_owned(), "pixel"))
            .expect("HDR loaded");
        assert!(
            !header_file.packed_shifts,
            "HDR replacement must not inherit packed_shifts.txt"
        );
        assert!(
            !header_file.v1_table_abi,
            "HDR replacement must not inherit v1_table_abi.txt"
        );
        let header_wide = header_file.wide.as_deref().expect("HDR wide variant");
        assert!(!header_wide.packed_shifts && !header_wide.v1_table_abi);
        let _ = std::fs::remove_dir_all(&scratch);
    }
}

#[cfg(test)]
mod sparse_layout_tests {
    use super::*;

    pub(super) fn dense_pixel_reading_17_then_9() -> HostShader {
        let read = |index, sparse, dword| UserData {
            index,
            slot: 0,
            root: RootType::Table,
            dword,
            sparse,
        };
        HostShader {
            stage: HwStage::Ps,
            dxil: Vec::new(),
            user_data: vec![read(0, 17, 4), read(1, 9, 6)],
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            global_sampler_regs: false,
            root_cbvs: Vec::new(),
            root_srvs: vec![SLOT_TABLES],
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

    #[test]
    fn a_replacement_reads_the_translation_user_data_at_its_uncompacted_places() {
        let with =
            with_views_on_sparse_layout(&dense_pixel_reading_17_then_9(), &[], false).unwrap();
        let places: Vec<(u32, u32)> = with
            .user_data
            .iter()
            .map(|this_user_data| (this_user_data.index, this_user_data.dword))
            .collect();
        assert_eq!(places, vec![(9, 6), (17, 4)]);
        assert_eq!(with.user_data_dwords(), 20);
    }

    #[test]
    fn a_view_the_replacement_adds_goes_after_the_uncompacted_places() {
        let resource_view = View {
            k: 0,
            slot: 3,
            dword: 5,
            positions: false,
        };
        let with =
            with_views_on_sparse_layout(&dense_pixel_reading_17_then_9(), &[resource_view], false)
                .unwrap();
        let added = with
            .user_data
            .iter()
            .find(|this_user_data| this_user_data.root == RootType::Other(USER_RTAS))
            .unwrap();
        assert_eq!(
            (added.index, added.sparse, added.slot, added.dword),
            (18, 18, 3, 5)
        );
    }
}

#[cfg(test)]
mod flat_table_space_tests {
    use super::*;
    use crate::pipeline::gfx_canon::{GfxCanonKind, GfxCanonRefusal, PARAM_PS_USER_DATA, try_map};
    use velo_shader::emit::StoreProvenance;
    use velo_shader::emit::{EVERY_ENTRY, FLAT_TABLE_SPACE, PromoCbv};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_SHADER_VISIBILITY_MESH, D3D12_SHADER_VISIBILITY_PIXEL,
    };

    fn binding(category: u32, space: u32, lower: u32, upper: u32) -> Binding {
        Binding {
            kind: category,
            space,
            lower,
            upper,
            structure: false,
        }
    }

    #[test]
    fn any_variant_binding_the_positions_pool_reads_positions() {
        let pool = || binding(7, ROOT_CBV_SPACE, 250, 255);
        let another = || binding(7, ROOT_CBV_SPACE, 0, 3);
        assert!(!reads_positions_in_any_variant(&replacement_file(
            vec![another()],
            false
        )));
        assert!(reads_positions_in_any_variant(&replacement_file(
            vec![pool()],
            false
        )));
        for variant in 0..3 {
            let mut file = replacement_file(vec![another()], false);
            let reader = Some(Box::new(replacement_file(vec![pool()], false)));
            match variant {
                0 => file.wide = reader,
                1 => file.od = reader,
                _ => file.at_6_10 = reader,
            }
            assert!(reads_positions_in_any_variant(&file), "variant {variant}");
        }
    }

    #[test]
    fn the_positions_pool_is_unread_only_by_a_read_folder_without_a_reader() {
        assert!(read_positions_in(None));
        assert!(read_positions_in(Some(&Err("unreadable".to_owned()))));
        assert!(!read_positions_in(Some(&Ok(HashMap::new()))));
        let folder = |reader: bool| {
            let mut files = HashMap::new();
            files.insert(
                (ReplacementHash(1), "compute"),
                replacement_file(vec![binding(7, ROOT_CBV_SPACE, 0, 3)], false),
            );
            let mut tail = replacement_file(Vec::new(), false);
            tail.at_6_10 = reader.then(|| {
                Box::new(replacement_file(
                    vec![binding(7, ROOT_CBV_SPACE, 254, 254)],
                    false,
                ))
            });
            files.insert((ReplacementHash(2), "pixel"), tail);
            Ok(files)
        };
        assert!(!read_positions_in(Some(&folder(false))));
        assert!(read_positions_in(Some(&folder(true))));
    }

    fn replacement_file(bindings: Vec<Binding>, v1_table_abi: bool) -> File {
        File {
            store_provenance: StoreProvenance::unknown(),
            path: PathBuf::from("test.pixel.dxil"),
            bytes: Arc::from([]),
            digest_set: false,
            bindings,
            views: Vec::new(),
            heap: false,
            packed_shifts: false,
            quad_fallback: false,
            v1_table_abi,
            interface: None,
            wide: None,
            od: None,
            at_6_10: None,
        }
    }

    fn pixel_with_flat_tables(
        places: &[(u32, u32, u8)],
        flat_tables: Vec<(u8, u32)>,
        root_srvs: Vec<u8>,
    ) -> HostShader {
        HostShader {
            stage: HwStage::Ps,
            dxil: Vec::new(),
            user_data: places
                .iter()
                .map(|&(index, sparse, slot)| UserData {
                    index,
                    slot,
                    root: RootType::Table,
                    dword: 0,
                    sparse,
                })
                .collect(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            global_sampler_regs: true,
            root_cbvs: Vec::new(),
            root_srvs,
            root_uavs: Vec::new(),
            store_provenance: Default::default(),
            root_indexed_views: Vec::new(),
            half_views: vec![(0, 8)],
            half_accesses: 2,
            lds_meetings: [3, 1],
            constant_reads: Vec::new(),
            slot_views: vec![(0, 4)],
            flat_tables,
            promo_cbvs: vec![PromoCbv {
                reg: 0,
                table_slot: 0,
                entry_idx: 2,
                max_bytes: 256,
            }],
            static_views: Vec::new(),
        }
    }

    #[test]
    fn declared_accepts_flat_table_cbvs_and_refuses_undeclared_slots_kinds_and_t252() {
        let host = pixel_with_flat_tables(&[(0, 1, 1)], vec![(0, 8), (2, 4)], Vec::new());

        let valid = vec![
            binding(2, USER_DATA_SPACE, 0, 0),
            binding(2, FLAT_TABLE_SPACE, 0, 0),
            binding(2, FLAT_TABLE_SPACE, 2, 2),
        ];
        assert!(
            undeclared_binding(&host, &valid).is_none(),
            "declared flat-table CBVs must be accepted"
        );

        // Negative control 1: undeclared space3 slot must be refused.
        let bad_slot = vec![binding(2, FLAT_TABLE_SPACE, 1, 1)];
        assert!(
            undeclared_binding(&host, &bad_slot).is_some(),
            "undeclared space3 slot b1 must be refused"
        );

        // Negative control 2: range spanning an undeclared space3 slot must be refused.
        let bad_range = vec![binding(2, FLAT_TABLE_SPACE, 0, 1)];
        assert!(
            undeclared_binding(&host, &bad_range).is_some(),
            "space3 range covering undeclared b1 must be refused"
        );

        // Negative control 3: non-CBV resource in space3 (SRV/UAV) must be refused.
        let bad_srv = vec![binding(4, FLAT_TABLE_SPACE, 0, 0)];
        let bad_uav = vec![binding(7, FLAT_TABLE_SPACE, 0, 0)];
        assert!(
            undeclared_binding(&host, &bad_srv).is_some(),
            "SRV in FLAT_TABLE_SPACE must be refused"
        );
        assert!(
            undeclared_binding(&host, &bad_uav).is_some(),
            "UAV in FLAT_TABLE_SPACE must be refused"
        );

        // Negative control 4: undeclared t252 (SLOT_TABLES) SRV must still be refused,
        // even when other space1 root SRVs (e.g. SLOT_SHIFTS / SLOT_STRIDES) are declared.
        let host_other_srvs = pixel_with_flat_tables(
            &[(0, 1, 1)],
            vec![(0, 8), (2, 4)],
            vec![SLOT_SHIFTS, velo_shader::emit::SLOT_STRIDES],
        );
        let bad_t252 = vec![binding(
            4,
            ROOT_CBV_SPACE,
            u32::from(SLOT_TABLES),
            u32::from(SLOT_TABLES),
        )];
        assert!(
            undeclared_binding(&host, &bad_t252).is_some(),
            "undeclared t252 SRV must be refused on empty root_srvs"
        );
        assert!(
            undeclared_binding(&host_other_srvs, &bad_t252).is_some(),
            "undeclared t252 SRV must be refused even when other space1 SRVs are declared"
        );
        let ok_shifts = vec![binding(
            4,
            ROOT_CBV_SPACE,
            u32::from(SLOT_SHIFTS),
            u32::from(SLOT_SHIFTS),
        )];
        assert!(
            undeclared_binding(&host_other_srvs, &ok_shifts).is_none(),
            "declared space1 SRV t253 must still be accepted"
        );
    }

    #[test]
    fn settle_tables_retains_only_bound_flat_tables_and_updates_slot_views() {
        // Non-v1_table_abi replacement binding b0 and b2 space3 (slot 0 absent from user_data).
        let file = replacement_file(
            vec![
                binding(2, FLAT_TABLE_SPACE, 0, 0),
                binding(2, FLAT_TABLE_SPACE, 2, 2),
            ],
            false,
        );
        let mut host =
            pixel_with_flat_tables(&[(0, 1, 1)], vec![(0, 8), (1, 4), (2, 16)], Vec::new());
        settle_tables(&file, &mut host);
        assert_eq!(host.flat_tables, vec![(0, 8), (2, 16)]);
        assert!(host.promo_cbvs.is_empty());
        assert_eq!(host.lds_meetings, [0, 0]);
        assert!(!host.global_sampler_regs);
        assert!(host.half_views.is_empty() && host.half_accesses == 0);
        assert_eq!(
            host.slot_views,
            vec![(0, EVERY_ENTRY), (1, EVERY_ENTRY), (2, EVERY_ENTRY)]
        );

        // v1_table_abi replacement keeps translator half_views/slot_views and only bound flat_tables.
        let v1_file = replacement_file(vec![binding(2, FLAT_TABLE_SPACE, 0, 0)], true);
        let mut host_v1 = pixel_with_flat_tables(&[(0, 1, 1)], vec![(0, 8), (2, 16)], Vec::new());
        settle_tables(&v1_file, &mut host_v1);
        assert_eq!(host_v1.flat_tables, vec![(0, 8)]);
        assert_eq!(host_v1.half_views, vec![(0, 8)]);
        assert_eq!(host_v1.slot_views, vec![(0, 4)]);

        // Replacement binding no space3 CBVs clears all flat_tables.
        let no_flat = replacement_file(vec![binding(2, USER_DATA_SPACE, 0, 0)], false);
        let mut host_none = pixel_with_flat_tables(&[(0, 1, 1)], vec![(0, 8), (2, 16)], Vec::new());
        settle_tables(&no_flat, &mut host_none);
        assert!(host_none.flat_tables.is_empty());
    }

    #[test]
    fn replaced_ps_retaining_flat_tables_maps_canon_when_sparse_fits_and_falls_back_when_wide() {
        let host_shader = HostShader {
            stage: HwStage::Ms,
            dxil: Vec::new(),
            user_data: vec![UserData {
                index: 0,
                slot: 0,
                root: RootType::Table,
                dword: 0,
                sparse: 8,
            }],
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            global_sampler_regs: false,
            root_cbvs: Vec::new(),
            root_srvs: vec![SLOT_TABLES],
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
        };
        let file = replacement_file(
            vec![
                binding(2, USER_DATA_SPACE, 0, 0),
                binding(2, FLAT_TABLE_SPACE, 0, 0),
            ],
            false,
        );

        // Case 1: uncompacted sparse user_data fits PS_S23_USER_DATA_MAX (4 DW) -> maps onto MeshS23 (28 DW).
        let dense_narrow =
            pixel_with_flat_tables(&[(0, 2, 1), (1, 1, 2)], vec![(0, 8), (2, 4)], Vec::new());
        let mut ps_narrow = with_views_on_sparse_layout(&dense_narrow, &[], false).unwrap();
        assert!(undeclared_binding(&ps_narrow, &file.bindings).is_none());
        settle_tables(&file, &mut ps_narrow);
        assert_eq!(ps_narrow.user_data_dwords(), 4);
        assert_eq!(ps_narrow.flat_tables, vec![(0, 8)]);
        let mapped = try_map(
            &[
                (&host_shader, D3D12_SHADER_VISIBILITY_MESH, false),
                (&ps_narrow, D3D12_SHADER_VISIBILITY_PIXEL, true),
            ],
            true,
        )
        .expect("narrow sparse replaced PS with retained flat_tables fits MeshS23");
        assert_eq!(mapped.kind, GfxCanonKind::MeshS23);
        assert_eq!(
            mapped.kind.dwords(),
            crate::pipeline::gfx_canon::MS_S23_DWORDS
        );
        assert_eq!(mapped.stages[1].user_data, Some((PARAM_PS_USER_DATA, 4)));
        assert_eq!(
            mapped.stages[1].flat_tables,
            vec![(0, GfxCanonKind::MeshS23.ps_flat_base())]
        );

        // Case 2: uncompacted sparse user_data exceeds 4 DW (sparse 17 -> 20 DW) -> refuses canon cleanly for bespoke root.
        let dense_wide =
            pixel_with_flat_tables(&[(0, 17, 1), (1, 9, 2)], vec![(0, 8), (2, 4)], Vec::new());
        let mut ps_wide = with_views_on_sparse_layout(&dense_wide, &[], false).unwrap();
        assert!(undeclared_binding(&ps_wide, &file.bindings).is_none());
        settle_tables(&file, &mut ps_wide);
        assert_eq!(ps_wide.user_data_dwords(), 20);
        assert_eq!(ps_wide.flat_tables, vec![(0, 8)]);
        assert_eq!(
            try_map(
                &[
                    (&host_shader, D3D12_SHADER_VISIBILITY_MESH, false),
                    (&ps_wide, D3D12_SHADER_VISIBILITY_PIXEL, true)
                ],
                true,
            ),
            Err(GfxCanonRefusal::UserData)
        );
    }
}

/// Snapshot of `shader-replace` status for `state/runtime_truth.json` and `summary.txt`.
#[derive(Clone, Debug)]
pub(crate) struct ShaderReplaceSnapshot {
    pub(crate) switched_off: bool,
    pub(crate) dir_exists: bool,
    pub(crate) identity_hex: String,
    pub(crate) replaced_count: u64,
    pub(crate) refused_count: u64,
    pub(crate) untranslated_count: u64,
    pub(crate) without_translation_count: u64,
    pub(crate) loaded: Vec<String>,
    pub(crate) refused: Vec<String>,
    pub(crate) skipped: Vec<String>,
    pub(crate) excluded_nvidia: Vec<String>,
}

/// Returns the replacement file name if `(hash, stage)` has an active loaded replacement.
pub(crate) fn lookup_replace_file(digest: &str, stage: &str) -> Option<String> {
    if FOLDER.get().and_then(|value| value.as_ref().ok()).is_none() {
        return None;
    }
    let file_result = file(digest, stage)?;
    file_result
        .path
        .file_name()
        .map(|item| item.to_string_lossy().into_owned())
}

pub(crate) fn snapshot() -> ShaderReplaceSnapshot {
    let off = switched_off();
    let folder_exists = !off && folder().ok().flatten().is_some_and(|value| value.is_dir());
    let mut loaded = Vec::new();
    let identity_hex = if let Some(Ok(mapping)) = FOLDER.get() {
        for ((h, stage), f) in mapping {
            let fname = f
                .path
                .file_name()
                .map(|item| item.to_string_lossy().into_owned())
                .unwrap_or_else(|| format!("{:016x}.{stage}", h.0));
            loaded.push(fname);
        }
        loaded.sort();
        let identifier = identity();
        let mut hex = String::with_capacity(64);
        for item in identifier {
            use std::fmt::Write;
            let _ = write!(hex, "{item:02x}");
        }
        hex
    } else {
        String::new()
    };
    let mut rejected = REFUSED_NAMES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    rejected.sort();
    let mut excluded_nvidia = EXCLUDED_NVIDIA_NAMES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    excluded_nvidia.sort();
    let mut skipped: Vec<String> = env::var("VELO_SHADER_REPLACE_SKIP")
        .unwrap_or_default()
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    skipped.sort();
    skipped.dedup();
    ShaderReplaceSnapshot {
        switched_off: off,
        dir_exists: folder_exists,
        identity_hex,
        replaced_count: REPLACED.load(Relaxed),
        refused_count: REFUSED.load(Relaxed),
        untranslated_count: UNTRANSLATED.load(Relaxed),
        without_translation_count: WITHOUT.load(Relaxed),
        loaded,
        refused: rejected,
        skipped,
        excluded_nvidia,
    }
}
