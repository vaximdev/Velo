//! Per-shader Blackwell `sm_120` pass-vector tuning table (`Cache: PARTIAL`).
//!
//! Each entry in [`ShaderTuneVec`] overrides a subset of the compiler pass knobs for a single
//! shader hash (exact 16-hex `u64` or 8-hex prefix). Entries default to the compiled-in
//! [`STATIC_TUNE_TABLE`] (yielding to explicit off switches) and may be overridden via a
//! `shader_tune_table.json` next to `velo.exe` or `VELO_SHADER_TUNE_JSON=<path>`. Passing
//! `VELO_SHADER_TUNE_JSON=0`/`off`/`false`/`no` disables all tuning, including [`STATIC_TUNE_TABLE`].
//!
//! Changing or adding an entry for hash `H` ONLY updates `by_hash::rules_for(c)` for `H`,
//! leaving every other shader's cache key bit-identical (`Cache: PARTIAL`).

use super::current_hash;
use crate::det::HashMap;
use crate::emit;
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::{Feed, Rule};

/// Knob 1: Compute Wave64 -> Wave32 lowering mode (`CS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WaveMode {
    Default,
    WaveWide,
    WaveWideMade,
    LocalWaves,
    LanePairs,
}

impl WaveMode {
    pub(super) fn to_rule(self) -> Option<Rule> {
        match self {
            Self::Default => None,
            Self::WaveWide => Some(Rule::WaveWide),
            Self::WaveWideMade => Some(Rule::WaveWideMade),
            Self::LocalWaves => Some(Rule::LocalWaves),
            Self::LanePairs => Some(Rule::LanePairs),
        }
    }

    fn tag(self) -> u64 {
        match self {
            Self::Default => 1,
            Self::WaveWide => 2,
            Self::WaveWideMade => 3,
            Self::LocalWaves => 4,
            Self::LanePairs => 5,
        }
    }

    fn parse(contents: &str) -> Option<Self> {
        match contents {
            "Default" | "default" => Some(Self::Default),
            "WaveWide" | "wave_wide" => Some(Self::WaveWide),
            "WaveWideMade" | "wave_wide_made" => Some(Self::WaveWideMade),
            "LocalWaves" | "local_waves" => Some(Self::LocalWaves),
            "LanePairs" | "lane_pairs" => Some(Self::LanePairs),
            _ => None,
        }
    }
}

/// Knob 2: Mesh workgroup Wave32 folding mode (`MS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MeshFoldMode {
    Off,
    V1,
    V1DynTrip,
    V2UniformHoist,
}

impl MeshFoldMode {
    fn tag(self) -> u64 {
        match self {
            Self::Off => 1,
            Self::V1 => 2,
            Self::V1DynTrip => 3,
            Self::V2UniformHoist => 4,
        }
    }

    fn parse(contents: &str) -> Option<Self> {
        match contents {
            "Off" | "off" => Some(Self::Off),
            "V1" | "v1" => Some(Self::V1),
            "V1DynTrip" | "v1_dyn_trip" => Some(Self::V1DynTrip),
            "V2UniformHoist" | "v2_uniform_hoist" => Some(Self::V2UniformHoist),
            _ => None,
        }
    }
}

/// Knob 3: `licm()` hoisting aggressiveness (All stages).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LicmMode {
    Off,
    PureOnly,
    GuaranteedReads,
}

impl LicmMode {
    fn tag(self) -> u64 {
        match self {
            Self::Off => 1,
            Self::PureOnly => 2,
            Self::GuaranteedReads => 3,
        }
    }

    fn parse(contents: &str) -> Option<Self> {
        match contents {
            "Off" | "off" => Some(Self::Off),
            "PureOnly" | "pure_only" => Some(Self::PureOnly),
            "GuaranteedReads" | "guaranteed_reads" => Some(Self::GuaranteedReads),
            _ => None,
        }
    }
}

/// Knob 4: `d2::pass_deschoist` loop descriptor/CBV hoisting mode (All stages).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum D2DeschoistMode {
    Off,
    HandlesOnly,
    Full,
}

impl D2DeschoistMode {
    fn tag(self) -> u64 {
        match self {
            Self::Off => 1,
            Self::HandlesOnly => 2,
            Self::Full => 3,
        }
    }

    fn parse(contents: &str) -> Option<Self> {
        match contents {
            "Off" | "off" => Some(Self::Off),
            "HandlesOnly" | "handles_only" => Some(Self::HandlesOnly),
            "Full" | "full" => Some(Self::Full),
            _ => None,
        }
    }
}

/// Knob 5: `sink_to_lca()` sinking mode (All stages).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SinkLcaMode {
    Off,
    CbvOnly,
    Full,
}

impl SinkLcaMode {
    fn tag(self) -> u64 {
        match self {
            Self::Off => 1,
            Self::CbvOnly => 2,
            Self::Full => 3,
        }
    }

    fn parse(contents: &str) -> Option<Self> {
        match contents {
            "Off" | "off" => Some(Self::Off),
            "CbvOnly" | "cbv_only" => Some(Self::CbvOnly),
            "Full" | "full" => Some(Self::Full),
            _ => None,
        }
    }
}

/// Knob 6: Pure load-only exit-path sinking (`ALU_sunk == 0`, strict exit-path reduction).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DemandSinkMode {
    Off,
    ExitLoadsOnly,
    CertainLoads,
}

impl DemandSinkMode {
    fn tag(self) -> u64 {
        match self {
            Self::Off => 1,
            Self::ExitLoadsOnly => 2,
            Self::CertainLoads => 3,
        }
    }

    fn parse(contents: &str) -> Option<Self> {
        match contents {
            "Off" | "off" => Some(Self::Off),
            "ExitLoadsOnly" | "exit_loads_only" => Some(Self::ExitLoadsOnly),
            "CertainLoads" | "certain_loads" => Some(Self::CertainLoads),
            _ => None,
        }
    }
}

/// Knob 7: Native SM 6.2 `half` ALU lowering mode (All stages).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeF16Mode {
    Off,
    Basic6,
    ExpandedFma,
}

impl NativeF16Mode {
    fn tag(self) -> u64 {
        match self {
            Self::Off => 1,
            Self::Basic6 => 2,
            Self::ExpandedFma => 3,
        }
    }

    fn parse(contents: &str) -> Option<Self> {
        match contents {
            "Off" | "off" => Some(Self::Off),
            "Basic6" | "basic6" => Some(Self::Basic6),
            "ExpandedFma" | "expanded_fma" => Some(Self::ExpandedFma),
            _ => None,
        }
    }
}

/// Knob 8: `f32 -> f16` narrowing implementation (All stages).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum F16NarrowMode {
    W6Intrinsic,
    ShortExact,
}

impl F16NarrowMode {
    fn tag(self) -> u64 {
        match self {
            Self::W6Intrinsic => 1,
            Self::ShortExact => 2,
        }
    }

    fn parse(contents: &str) -> Option<Self> {
        match contents {
            "W6Intrinsic" | "w6_intrinsic" => Some(Self::W6Intrinsic),
            "ShortExact" | "short_exact" => Some(Self::ShortExact),
            _ => None,
        }
    }
}

/// Per-shader pass vector.
/// `None` on any field preserves the baseline default behavior for that knob.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ShaderTuneVec {
    pub wave_mode: Option<WaveMode>,
    pub mesh_fold: Option<MeshFoldMode>,
    pub licm_mode: Option<LicmMode>,
    pub d2_deschoist: Option<D2DeschoistMode>,
    pub sink_lca: Option<SinkLcaMode>,
    pub demand_sink: Option<DemandSinkMode>,
    pub native_f16: Option<NativeF16Mode>,
    pub f16_narrow: Option<F16NarrowMode>,
    /// Allowed values: `0 | 32 | 64 | 192`.
    pub load_vec_span: Option<u16>,
    /// Allowed values: `0 | 2 | 4 | 8`.
    pub promo_cap: Option<u8>,
    /// Profile input for an explicitly latency-limited sm_120 shader.
    /// Never infer a hardware allocation from IR size or a hash prefix.
    pub sm120_latency_gprs: Option<u8>,
    /// Per-shader override for wave32 pressure-aware loop hoisting (`Cache: PARTIAL`).
    /// `None` preserves the global `VELO_W32_PRESSURE_HOIST` policy without digest drift.
    pub pressure_hoist: Option<bool>,
    /// Native NVIDIA wave32 only. Absent fields inherit the W4 switches.
    pub byte_loop: Option<bool>,
    pub early_counts: Option<bool>,
}

impl ShaderTuneVec {
    const EMPTY: Self = Self {
        wave_mode: None,
        mesh_fold: None,
        licm_mode: None,
        d2_deschoist: None,
        sink_lca: None,
        demand_sink: None,
        native_f16: None,
        f16_narrow: None,
        load_vec_span: None,
        promo_cap: None,
        sm120_latency_gprs: None,
        pressure_hoist: None,
        byte_loop: None,
        early_counts: None,
    };

    fn yielding_to(mut self, explicitly_off: impl Fn(&str) -> bool) -> Self {
        if explicitly_off("VELO_E3_DEMAND_SINK")
            && self.demand_sink == Some(DemandSinkMode::ExitLoadsOnly)
        {
            self.demand_sink = None;
        }
        if explicitly_off("VELO_SINK_CERTAIN_LOADS")
            && self.demand_sink == Some(DemandSinkMode::CertainLoads)
        {
            self.demand_sink = None;
        }
        if explicitly_off("VELO_E3_MESH_FOLD_DYN")
            && matches!(
                self.mesh_fold,
                Some(MeshFoldMode::V1DynTrip | MeshFoldMode::V2UniformHoist)
            )
        {
            self.mesh_fold = Some(MeshFoldMode::V1);
        }
        if explicitly_off("VELO_E3_NATIVE_F16_EXT")
            && self.native_f16 == Some(NativeF16Mode::ExpandedFma)
        {
            self.native_f16 = Some(NativeF16Mode::Basic6);
        }
        if explicitly_off("VELO_SHADER_SINK_LCA")
            && matches!(
                self.sink_lca,
                Some(SinkLcaMode::CbvOnly | SinkLcaMode::Full)
            )
        {
            self.sink_lca = None;
        }
        self
    }

    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Canonical digest encoding into `by_hash::rules_for` (`Cache: PARTIAL`).
    pub(super) fn feed(&self, this_feed: &mut Feed) {
        this_feed.u64(12);
        this_feed.u64(self.wave_mode.map_or(0, WaveMode::tag));
        this_feed.u64(self.mesh_fold.map_or(0, MeshFoldMode::tag));
        this_feed.u64(self.licm_mode.map_or(0, LicmMode::tag));
        this_feed.u64(self.d2_deschoist.map_or(0, D2DeschoistMode::tag));
        this_feed.u64(self.sink_lca.map_or(0, SinkLcaMode::tag));
        this_feed.u64(self.demand_sink.map_or(0, DemandSinkMode::tag));
        this_feed.u64(self.native_f16.map_or(0, NativeF16Mode::tag));
        this_feed.u64(self.f16_narrow.map_or(0, F16NarrowMode::tag));
        this_feed.u64(self.load_vec_span.map_or(u64::MAX, u64::from));
        this_feed.u64(self.promo_cap.map_or(u64::MAX, u64::from));
        if let Some(registers) = self.sm120_latency_gprs {
            this_feed.u64(0x12000 + u64::from(registers));
            this_feed.u64(u64::from(emit::w4_cliff()));
        }
        if let Some(ph) = self.pressure_hoist {
            this_feed.u64(0x5048_0000 + u64::from(ph));
        }
        if let Some(enabled) = self.byte_loop {
            this_feed.u64(0x424c_0000 + u64::from(enabled));
        }
        if let Some(enabled) = self.early_counts {
            this_feed.u64(0x4543_0000 + u64::from(enabled));
        }
    }
}

const TUNE_NO_HOIST_SHORT_F16: ShaderTuneVec = ShaderTuneVec {
    licm_mode: Some(LicmMode::Off),
    d2_deschoist: Some(D2DeschoistMode::Off),
    sink_lca: Some(SinkLcaMode::Off),
    f16_narrow: Some(F16NarrowMode::ShortExact),
    load_vec_span: Some(0),
    ..ShaderTuneVec::EMPTY
};

const TUNE_DEMAND_SINK_192: ShaderTuneVec = ShaderTuneVec {
    licm_mode: Some(LicmMode::GuaranteedReads),
    demand_sink: Some(DemandSinkMode::ExitLoadsOnly),
    load_vec_span: Some(192),
    ..ShaderTuneVec::EMPTY
};

const TUNE_NO_PRESSURE_HOIST: ShaderTuneVec = ShaderTuneVec {
    pressure_hoist: Some(false),
    ..ShaderTuneVec::EMPTY
};

const TUNE_WAVE_DEFAULT: ShaderTuneVec = ShaderTuneVec {
    wave_mode: Some(WaveMode::Default),
    ..ShaderTuneVec::EMPTY
};

const TUNE_MESH_BYTE_EARLY: ShaderTuneVec = ShaderTuneVec {
    byte_loop: Some(true),
    early_counts: Some(true),
    ..ShaderTuneVec::EMPTY
};

/// Verified compiled-in tune entries baked from `packaging/shader_tune_table.json` (verified 1:1 by unit test).
const STATIC_TUNE_TABLE: &[(u64, ShaderTuneVec)] = include!("tune_table_entries.rs");

#[derive(Default)]
struct LoadedTable {
    exact: HashMap<u64, ShaderTuneVec>,
    prefix32: HashMap<u32, ShaderTuneVec>,
    static_fallback: HashMap<u64, ShaderTuneVec>,
}

impl LoadedTable {
    fn yielding_to(mut self, explicitly_off: impl Fn(&str) -> bool) -> Self {
        for tv in self.exact.values_mut().chain(self.prefix32.values_mut()) {
            *tv = tv.yielding_to(&explicitly_off);
        }
        self.exact.retain(|_, tv| !tv.is_empty());
        self.prefix32.retain(|_, tv| !tv.is_empty());
        self
    }

    fn with_static_fallback(mut self, explicitly_off: impl Fn(&str) -> bool) -> Self {
        self.static_fallback.reserve(STATIC_TUNE_TABLE.len());
        for &(digest, tv) in STATIC_TUNE_TABLE {
            let tv = tv.yielding_to(&explicitly_off);
            if !tv.is_empty() {
                self.static_fallback.insert(digest, tv);
            }
        }
        self
    }

    fn lookup(&self, digest: u64) -> Option<ShaderTuneVec> {
        self.exact
            .get(&digest)
            .or_else(|| self.static_fallback.get(&digest))
            .or_else(|| self.prefix32.get(&((digest >> 32) as u32)))
            .copied()
    }
}

static LOADED: OnceLock<LoadedTable> = OnceLock::new();

const TUNE_JSON_NEXT_TO_EXE: &str = "shader_tune_table.json";

#[derive(Debug, PartialEq, Eq)]
struct TuneJson {
    path: PathBuf,
    next_to_exe: bool,
}

fn tune_json_disabled(os_text: Option<&OsStr>) -> bool {
    turned_off(os_text.and_then(OsStr::to_str))
}

fn tune_json(os_text: Option<&OsStr>, executable: Option<&Path>) -> Option<TuneJson> {
    if tune_json_disabled(os_text) {
        return None;
    }
    let named = |file_path: PathBuf| {
        Some(TuneJson {
            path: file_path,
            next_to_exe: false,
        })
    };
    match os_text.map(|this_os_text| this_os_text.to_str().map(str::trim).ok_or(this_os_text)) {
        Some(Err(not_unicode)) => named(PathBuf::from(not_unicode)),
        Some(Ok(v)) if !v.is_empty() => named(PathBuf::from(v)),
        _ => executable
            .and_then(Path::parent)
            .map(|folder| folder.join(TUNE_JSON_NEXT_TO_EXE))
            .filter(|item| item.is_file())
            .map(|file_path| TuneJson {
                path: file_path,
                next_to_exe: true,
            }),
    }
}

fn turned_off(contents: Option<&str>) -> bool {
    contents.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn env_explicitly_off(variable: &str) -> bool {
    match variable {
        "VELO_SHADER_SINK_LCA" => !emit::sink_lca(),
        _ => turned_off(env::var(variable).ok().as_deref()),
    }
}

fn table_from(
    json: &TuneJson,
    contents: &str,
    explicitly_off: impl Fn(&str) -> bool,
) -> Result<LoadedTable, String> {
    let table = parse_tune_json(contents)?;
    let table = if json.next_to_exe {
        table.yielding_to(&explicitly_off)
    } else {
        table
    };
    Ok(table.with_static_fallback(explicitly_off))
}

fn load_table(
    os_text: Option<&OsStr>,
    executable: Option<&Path>,
    explicitly_off: impl Fn(&str) -> bool,
) -> LoadedTable {
    if tune_json_disabled(os_text) {
        return LoadedTable::default();
    }
    let Some(json) = tune_json(os_text, executable) else {
        return LoadedTable::default().with_static_fallback(explicitly_off);
    };
    let displayed = json.path.display();
    match fs::read_to_string(&json.path) {
        Ok(txt) => match table_from(&json, &txt, &explicitly_off) {
            Ok(tbl) => tbl,
            Err(error) => {
                eprintln!(
                    "velo-shader: failed to parse the shader tune table ({displayed}): {error}; falling back to compiled-in table"
                );
                LoadedTable::default().with_static_fallback(explicitly_off)
            }
        },
        Err(error) => {
            eprintln!(
                "velo-shader: failed to read the shader tune table ({displayed}): {error}; falling back to compiled-in table"
            );
            LoadedTable::default().with_static_fallback(explicitly_off)
        }
    }
}

fn loaded_table() -> &'static LoadedTable {
    LOADED.get_or_init(|| {
        let executable = env::current_exe().ok();
        load_table(
            env::var_os("VELO_SHADER_TUNE_JSON").as_deref(),
            executable.as_deref(),
            env_explicitly_off,
        )
    })
}

/// Look up the tuning vector for `hash` (exact 16-hex match, then 8-hex prefix, then static table).
pub(crate) fn tune_for(digest: u64) -> Option<ShaderTuneVec> {
    if digest == 0 {
        return None;
    }
    override_for(digest).or_else(|| loaded_table().lookup(digest).filter(|tv| !tv.is_empty()))
}

const OVERRIDES_NEXT_TO_EXE: &str = "shader_overrides";

static OVERRIDES: OnceLock<Vec<(u64, ShaderTuneVec)>> = OnceLock::new();

fn overrides_in(folder: &Path, explicitly_off: impl Fn(&str) -> bool) -> Vec<(u64, ShaderTuneVec)> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|record| record.ok().map(|this_entry| this_entry.path()))
        .filter(|item| {
            item.is_file()
                && item
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("json"))
        })
        .collect();
    files.sort();
    let mut merged = BTreeMap::new();
    for file_path in files {
        match fs::read_to_string(&file_path)
            .map_err(|error| error.to_string())
            .and_then(|value| parse_tune_json(&value))
        {
            Ok(table) => merged.extend(
                table
                    .exact
                    .into_iter()
                    .map(|(h, tv)| (h, tv.yielding_to(&explicitly_off))),
            ),
            Err(error) => eprintln!(
                "velo-shader: ignoring shader override pack {}: {error}",
                file_path.display()
            ),
        }
    }
    merged
        .into_iter()
        .filter(|(h, tv)| *h != 0 && !tv.is_empty())
        .collect()
}

fn overrides() -> &'static [(u64, ShaderTuneVec)] {
    OVERRIDES.get_or_init(|| {
        env::current_exe()
            .ok()
            .and_then(|executable| {
                executable
                    .parent()
                    .map(|folder| folder.join(OVERRIDES_NEXT_TO_EXE))
            })
            .map(|folder| overrides_in(&folder, env_explicitly_off))
            .unwrap_or_default()
    })
}

pub(crate) fn override_for(digest: u64) -> Option<ShaderTuneVec> {
    let table = overrides();
    table
        .binary_search_by_key(&digest, |e| e.0)
        .ok()
        .map(|item| table[item].1)
}

/// Look up the tuning vector for the shader currently being translated on this thread.
pub(crate) fn current_tune() -> Option<ShaderTuneVec> {
    tune_for(current_hash())
}

// ---------------------------------------------------------------------------
// Minimal zero-dependency JSON parser for `VELO_SHADER_TUNE_JSON`
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Debug, Clone)]
enum JVal {
    Null,
    Bool(bool),
    Num(i64),
    Float,
    Str(String),
    Arr(Vec<JVal>),
    Obj(Vec<(String, JVal)>),
}

const MAX_DEPTH: usize = 64;

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn new(contents: &'a str) -> Self {
        Self {
            bytes: contents.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    fn nested(&mut self, parse: fn(&mut Self) -> Result<JVal, String>) -> Result<JVal, String> {
        if self.depth == MAX_DEPTH {
            return Err(format!(
                "nested deeper than {MAX_DEPTH} at byte {}",
                self.pos
            ));
        }
        self.depth += 1;
        let value = parse(self);
        self.depth -= 1;
        value
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_val(&mut self) -> Result<JVal, String> {
        match self.peek() {
            Some(b'{') => self.nested(Self::parse_obj),
            Some(b'[') => self.nested(Self::parse_arr),
            Some(b'"') => self.parse_str().map(JVal::Str),
            Some(b't') => self.expect_lit(b"true", JVal::Bool(true)),
            Some(b'f') => self.expect_lit(b"false", JVal::Bool(false)),
            Some(b'n') => self.expect_lit(b"null", JVal::Null),
            Some(b'-' | b'0'..=b'9') => self.parse_num(),
            another => Err(format!("unexpected token {another:?} at byte {}", self.pos)),
        }
    }

    fn expect_lit(&mut self, lit: &[u8], j_value: JVal) -> Result<JVal, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(j_value)
        } else {
            Err(format!("invalid literal at byte {}", self.pos))
        }
    }

    fn parse_str(&mut self) -> Result<String, String> {
        self.skip_ws();
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(format!("expected '\"' at byte {}", self.pos));
        }
        self.pos += 1;
        let mut output = String::new();
        while self.pos < self.bytes.len() {
            let this_byte = self.bytes[self.pos];
            self.pos += 1;
            match this_byte {
                b'"' => return Ok(output),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos).ok_or("unterminated escape")?;
                    self.pos += 1;
                    match esc {
                        b'"' => output.push('"'),
                        b'\\' => output.push('\\'),
                        b'/' => output.push('/'),
                        b'n' => output.push('\n'),
                        b'r' => output.push('\r'),
                        b't' => output.push('\t'),
                        _ => output.push(esc as char),
                    }
                }
                _ => output.push(this_byte as char),
            }
        }
        Err("unterminated string".to_string())
    }

    fn parse_num(&mut self) -> Result<JVal, String> {
        let begin = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'
            )
        {
            self.pos += 1;
        }
        let map_error_result =
            std::str::from_utf8(&self.bytes[begin..self.pos]).map_err(|error| error.to_string())?;
        if let Ok(v) = map_error_result.parse::<i64>() {
            Ok(JVal::Num(v))
        } else if map_error_result.parse::<f64>().is_ok() {
            Ok(JVal::Float)
        } else {
            Err(format!("invalid number {map_error_result:?}"))
        }
    }

    fn parse_arr(&mut self) -> Result<JVal, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JVal::Arr(items));
        }
        loop {
            items.push(self.parse_val()?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JVal::Arr(items));
                }
                another => return Err(format!("expected ',' or ']' in array, got {another:?}")),
            }
        }
    }

    fn parse_obj(&mut self) -> Result<JVal, String> {
        self.pos += 1; // '{'
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JVal::Obj(entries));
        }
        loop {
            let contents = self.parse_str()?;
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' after key {contents:?}"));
            }
            self.pos += 1;
            let value = self.parse_val()?;
            entries.push((contents, value));
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JVal::Obj(entries));
                }
                another => return Err(format!("expected ',' or '}}' in object, got {another:?}")),
            }
        }
    }
}

fn parse_hash_key(contents: &str) -> Option<(Option<u64>, Option<u32>)> {
    let mut trim_result = contents.trim();
    if let Some((_, rhs)) = trim_result.split_once(':') {
        trim_result = rhs.trim();
    }
    if let Some(hex) = trim_result
        .strip_prefix("0x")
        .or_else(|| trim_result.strip_prefix("0X"))
    {
        trim_result = hex;
    }
    if trim_result.len() == 16 {
        u64::from_str_radix(trim_result, 16)
            .ok()
            .map(|item| (Some(item), None))
    } else if trim_result.len() == 8 {
        u32::from_str_radix(trim_result, 16)
            .ok()
            .map(|item| (None, Some(item)))
    } else {
        None
    }
}

fn parse_vec(fields: &[(String, JVal)]) -> Result<ShaderTuneVec, String> {
    let mut shader_tune_vec = ShaderTuneVec::default();
    for (k, v) in fields {
        if matches!(v, JVal::Null) {
            continue;
        }
        match k.as_str() {
            "wave_mode" => {
                let JVal::Str(contents) = v else {
                    return Err("wave_mode must be string".into());
                };
                shader_tune_vec.wave_mode = Some(
                    WaveMode::parse(contents)
                        .ok_or_else(|| format!("bad wave_mode {contents:?}"))?,
                );
            }
            "mesh_fold" => {
                let JVal::Str(contents) = v else {
                    return Err("mesh_fold must be string".into());
                };
                shader_tune_vec.mesh_fold = Some(
                    MeshFoldMode::parse(contents)
                        .ok_or_else(|| format!("bad mesh_fold {contents:?}"))?,
                );
            }
            "licm_mode" => {
                let JVal::Str(contents) = v else {
                    return Err("licm_mode must be string".into());
                };
                shader_tune_vec.licm_mode = Some(
                    LicmMode::parse(contents)
                        .ok_or_else(|| format!("bad licm_mode {contents:?}"))?,
                );
            }
            "d2_deschoist" => {
                let JVal::Str(contents) = v else {
                    return Err("d2_deschoist must be string".into());
                };
                shader_tune_vec.d2_deschoist = Some(
                    D2DeschoistMode::parse(contents)
                        .ok_or_else(|| format!("bad d2_deschoist {contents:?}"))?,
                );
            }
            "sink_lca" => {
                let JVal::Str(contents) = v else {
                    return Err("sink_lca must be string".into());
                };
                shader_tune_vec.sink_lca = Some(
                    SinkLcaMode::parse(contents)
                        .ok_or_else(|| format!("bad sink_lca {contents:?}"))?,
                );
            }
            "demand_sink" => {
                let JVal::Str(contents) = v else {
                    return Err("demand_sink must be string".into());
                };
                shader_tune_vec.demand_sink = Some(
                    DemandSinkMode::parse(contents)
                        .ok_or_else(|| format!("bad demand_sink {contents:?}"))?,
                );
            }
            "native_f16" => {
                let JVal::Str(contents) = v else {
                    return Err("native_f16 must be string".into());
                };
                shader_tune_vec.native_f16 = Some(
                    NativeF16Mode::parse(contents)
                        .ok_or_else(|| format!("bad native_f16 {contents:?}"))?,
                );
            }
            "f16_narrow" => {
                let JVal::Str(contents) = v else {
                    return Err("f16_narrow must be string".into());
                };
                shader_tune_vec.f16_narrow = Some(
                    F16NarrowMode::parse(contents)
                        .ok_or_else(|| format!("bad f16_narrow {contents:?}"))?,
                );
            }
            "load_vec_span" => {
                let JVal::Num(n) = v else {
                    return Err("load_vec_span must be integer".into());
                };
                let n = u16::try_from(*n).map_err(|_| format!("bad load_vec_span {n}"))?;
                if !matches!(n, 0 | 32 | 64 | 192) {
                    return Err(format!("load_vec_span={n} not in {{0, 32, 64, 192}}"));
                }
                shader_tune_vec.load_vec_span = Some(n);
            }
            "sm120_latency_gprs" => {
                let JVal::Num(number) = v else {
                    return Err("sm120_latency_gprs must be integer".into());
                };
                shader_tune_vec.sm120_latency_gprs =
                    Some(u8::try_from(*number).map_err(|_| "invalid sm_120 GPR count")?);
            }
            "promo_cap" => {
                let JVal::Num(n) = v else {
                    return Err("promo_cap must be integer".into());
                };
                let n = u8::try_from(*n).map_err(|_| format!("bad promo_cap {n}"))?;
                if !matches!(n, 0 | 2 | 4 | 8) {
                    return Err(format!("promo_cap={n} not in {{0, 2, 4, 8}}"));
                }
                shader_tune_vec.promo_cap = Some(n);
            }
            "byte_loop" => {
                let JVal::Bool(enabled) = v else {
                    return Err("byte_loop must be bool".into());
                };
                shader_tune_vec.byte_loop = Some(*enabled);
            }
            "early_counts" => {
                let JVal::Bool(enabled) = v else {
                    return Err("early_counts must be bool".into());
                };
                shader_tune_vec.early_counts = Some(*enabled);
            }
            "pressure_hoist" => {
                let JVal::Bool(b) = v else {
                    return Err("pressure_hoist must be bool".into());
                };
                shader_tune_vec.pressure_hoist = Some(*b);
            }
            // Ignore non-knob metadata keys (e.g. stage, win_us, note, source)
            _ => {}
        }
    }
    Ok(shader_tune_vec)
}

fn string_field<'a>(fields: &'a [(String, JVal)], lookup_key: &str) -> Option<&'a str> {
    fields.iter().find_map(|(k, v)| match v {
        JVal::Str(contents) if k == lookup_key && !contents.trim().is_empty() => {
            Some(contents.as_str())
        }
        _ => None,
    })
}

fn parse_tune_json(source: &str) -> Result<LoadedTable, String> {
    let mut parser = Parser::new(source);
    let root = parser.parse_val()?;
    if parser.peek().is_some() {
        return Err(format!("trailing garbage at byte {}", parser.pos));
    }
    let JVal::Obj(top) = root else {
        return Err("top-level JSON must be an object".into());
    };
    let entries: &[(String, JVal)] =
        if let Some((_, JVal::Obj(nested))) = top.iter().find(|(k, _)| k == "shaders") {
            nested.as_slice()
        } else {
            top.as_slice()
        };

    let mut tbl = LoadedTable::default();
    for (k, v) in entries {
        let Some((exact, pref)) = parse_hash_key(k) else {
            continue;
        };
        let JVal::Obj(fields) = v else {
            return Err(format!("entry for {k:?} must be an object"));
        };
        // Support nested `"knobs": { ... }` or flat fields directly on the shader object
        let knob_fields =
            if let Some((_, JVal::Obj(nested))) = fields.iter().find(|(fk, _)| fk == "knobs") {
                nested.as_slice()
            } else {
                fields.as_slice()
            };
        let mut tv = match parse_vec(knob_fields) {
            Ok(vec) => vec,
            Err(error) => {
                eprintln!("velo-shader: ignoring malformed tune entry for {k}: {error}");
                continue;
            }
        };
        if let Some(regs) = tv.sm120_latency_gprs {
            let commit = string_field(&top, "base_commit");
            // Never apply a measured budget to a family, or silently
            // override explicit scheduling policies from a different run.
            let eligible = matches!(regs, 81..=88 | 97..=112 | 129..=152 | 169..=192)
                && exact.is_some()
                && commit.is_some_and(|this_commit| {
                    this_commit.len() == 40
                        && this_commit
                            .bytes()
                            .all(|this_byte| this_byte.is_ascii_hexdigit())
                })
                && string_field(fields, "measurement_commit") == commit
                && string_field(fields, "architecture") == Some("sm_120")
                && string_field(fields, "measurement_backend") == Some("D3D12")
                && string_field(fields, "driver").is_some()
                && string_field(fields, "switches").is_some()
                && !matches!(tv.licm_mode, Some(LicmMode::GuaranteedReads))
                && !matches!(tv.sink_lca, Some(SinkLcaMode::Full | SinkLcaMode::CbvOnly))
                && tv.demand_sink != Some(DemandSinkMode::Off);
            if !eligible {
                eprintln!("velo-shader: ignoring ineligible sm_120 budget for {k}");
                tv.sm120_latency_gprs = None;
            }
        }
        if tv.is_empty() {
            continue;
        }
        if let Some(this_exact) = exact {
            tbl.exact.insert(this_exact, tv);
        } else if let Some(p32) = pref {
            tbl.prefix32.insert(p32, tv);
        }
    }
    Ok(tbl)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::fs;
    use std::process;
    use std::time::SystemTime;
    use std::time::UNIX_EPOCH;

    #[test]
    fn override_packs_merge_by_file_order_and_skip_what_does_not_parse() {
        let folder = env::temp_dir().join(format!("velo-overrides-{}", process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.json"), r#"{"1111111122222222":{"wave_mode":"LanePairs"},"3333333344444444":{"licm_mode":"PureOnly"}}"#).unwrap();
        fs::write(
            folder.join("b.json"),
            r#"{"1111111122222222":{"wave_mode":"WaveWide"},"55555555":{"licm_mode":"PureOnly"}}"#,
        )
        .unwrap();
        fs::write(folder.join("c.json"), "{not json").unwrap();
        fs::write(
            folder.join("d.txt"),
            r#"{"6666666677777777":{"licm_mode":"PureOnly"}}"#,
        )
        .unwrap();
        let actual = overrides_in(&folder, |_| false);
        let _ = fs::remove_dir_all(&folder);
        let hashes: Vec<u64> = actual.iter().map(|this_actual| this_actual.0).collect();
        assert_eq!(hashes, [0x1111111122222222, 0x3333333344444444]);
        assert_eq!(actual[0].1.wave_mode, Some(WaveMode::WaveWide));
        assert_eq!(actual[1].1.licm_mode, Some(LicmMode::PureOnly));
        assert!(overrides_in(Path::new("/nonexistent/velo/overrides"), |_| false).is_empty());
    }

    #[test]
    fn blackwell_profiles_require_exact_keys_and_fit_in_one_byte() {
        let sample = r#"{"base_commit":"1111111111111111111111111111111111111111","shaders":{
            "1111111122222222":{"knobs":{"sm120_latency_gprs":134,"licm_mode":"PureOnly"},
            "measurement_commit":"1111111111111111111111111111111111111111",
            "architecture":"sm_120","driver":"test","switches":"default","measurement_backend":"D3D12"}
        }}"#;
        let lookup_key = 0x1111111122222222;
        assert_eq!(
            parse_tune_json(sample)
                .unwrap()
                .lookup(lookup_key)
                .unwrap()
                .sm120_latency_gprs,
            Some(134)
        );
        for invalid in [
            sample.replace("1111111122222222", "11111111"),
            sample.replace("PureOnly", "GuaranteedReads"),
            sample.replace("134", "153"),
            sample.replace("D3D12", "Vulkan"),
            sample.replacen("11111111111111111111", "22222222222222222222", 1),
        ] {
            let lookup_result = parse_tune_json(&invalid)
                .unwrap()
                .lookup(lookup_key)
                .unwrap();
            assert_eq!(lookup_result.sm120_latency_gprs, None);
            assert!(lookup_result.licm_mode.is_some());
        }
        assert!(
            parse_tune_json(&sample.replace("134", "256"))
                .unwrap()
                .lookup(lookup_key)
                .is_none()
        );
    }

    #[test]
    fn clean_101_table_loads_all_exact_overrides() {
        let table = parse_tune_json(include_str!("../../../shader_tune_table_w4.json")).unwrap();
        assert!(table.prefix32.is_empty());
        assert_eq!(table.exact.len(), 92);
        let meshes = table
            .exact
            .values()
            .filter(|item| item.byte_loop == Some(true) && item.early_counts == Some(true));
        assert_eq!(meshes.count(), 78);
        assert_eq!(
            table
                .exact
                .values()
                .filter(|item| item.pressure_hoist == Some(false))
                .count(),
            10
        );
        assert_eq!(
            table.lookup(0x9938c251a313fe28).unwrap().demand_sink,
            Some(DemandSinkMode::ExitLoadsOnly)
        );
    }

    #[test]
    fn tune_json_is_the_named_file_or_the_one_next_to_the_exe_unless_turned_off() {
        let scratch = FreshDir::new();
        let folder = &scratch.0;
        let executable = folder.join("velo.exe");
        let next_to = folder.join(TUNE_JSON_NEXT_TO_EXE);
        let located = |file_path: &Path| {
            Some(TuneJson {
                path: file_path.to_path_buf(),
                next_to_exe: true,
            })
        };
        let named = |file_path: &str| {
            Some(TuneJson {
                path: PathBuf::from(file_path),
                next_to_exe: false,
            })
        };
        assert_eq!(tune_json(None, Some(&executable)), None);
        fs::write(&next_to, "{}").unwrap();
        assert_eq!(tune_json(None, Some(&executable)), located(&next_to));
        assert_eq!(
            tune_json(Some(OsStr::new("  ")), Some(&executable)),
            located(&next_to)
        );
        assert_eq!(tune_json(Some(OsStr::new("0")), Some(&executable)), None);
        assert_eq!(
            tune_json(Some(OsStr::new(" OFF ")), Some(&executable)),
            None
        );
        assert_eq!(
            tune_json(Some(OsStr::new(" other.json ")), Some(&executable)),
            named("other.json")
        );
        assert_eq!(tune_json(None, None), None);
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            let unpaired = std::ffi::OsString::from_wide(&[u16::from(b'x'), 0xD800]);
            assert_eq!(
                tune_json(Some(unpaired.as_os_str()), Some(&executable)),
                Some(TuneJson {
                    path: PathBuf::from(&unpaired),
                    next_to_exe: false
                })
            );
        }
    }

    const EVERY_SWITCHED_KNOB_ON: &str = r#"{"shaders": {
        "0x0123456789abcdef": {"mesh_fold": "V1DynTrip", "sink_lca": "CbvOnly", "demand_sink": "ExitLoadsOnly", "native_f16": "ExpandedFma", "licm_mode": "Off"},
        "0x89abcdef": {"mesh_fold": "V2UniformHoist", "sink_lca": "Full", "demand_sink": "ExitLoadsOnly", "native_f16": "ExpandedFma"}
    }}"#;
    const EXACT: u64 = 0x0123_4567_89ab_cdef;
    const BY_PREFIX: u64 = 0x89ab_cdef_0000_0001;

    fn found_next_to_exe(explicitly_off: impl Fn(&str) -> bool) -> LoadedTable {
        let json = TuneJson {
            path: PathBuf::from(TUNE_JSON_NEXT_TO_EXE),
            next_to_exe: true,
        };
        table_from(&json, EVERY_SWITCHED_KNOB_ON, explicitly_off).unwrap()
    }

    #[test]
    fn a_table_found_next_to_the_exe_yields_to_each_switch_turned_off() {
        const SWITCHES: [&str; 4] = [
            "VELO_E3_DEMAND_SINK",
            "VELO_E3_MESH_FOLD_DYN",
            "VELO_E3_NATIVE_F16_EXT",
            "VELO_SHADER_SINK_LCA",
        ];
        let as_written = found_next_to_exe(|_| false);
        let all_off = found_next_to_exe(|variable| SWITCHES.contains(&variable));
        let yielded = ShaderTuneVec {
            mesh_fold: Some(MeshFoldMode::V1),
            native_f16: Some(NativeF16Mode::Basic6),
            ..ShaderTuneVec::default()
        };
        assert_eq!(
            all_off.lookup(EXACT),
            Some(ShaderTuneVec {
                licm_mode: Some(LicmMode::Off),
                ..yielded
            })
        );
        assert_eq!(all_off.lookup(BY_PREFIX), Some(yielded));
        let only = |switch: &str, shader_tune_vec: ShaderTuneVec, remainder: ShaderTuneVec| {
            ShaderTuneVec {
                demand_sink: if switch == SWITCHES[0] {
                    shader_tune_vec.demand_sink
                } else {
                    remainder.demand_sink
                },
                mesh_fold: if switch == SWITCHES[1] {
                    shader_tune_vec.mesh_fold
                } else {
                    remainder.mesh_fold
                },
                native_f16: if switch == SWITCHES[2] {
                    shader_tune_vec.native_f16
                } else {
                    remainder.native_f16
                },
                sink_lca: if switch == SWITCHES[3] {
                    shader_tune_vec.sink_lca
                } else {
                    remainder.sink_lca
                },
                ..remainder
            }
        };
        for switch in SWITCHES {
            let one_off = found_next_to_exe(|variable| variable == switch);
            for digest in [EXACT, BY_PREFIX] {
                let stored = as_written.lookup(digest).unwrap();
                let masked = one_off.lookup(digest).unwrap();
                assert_ne!(masked, stored, "{switch} off changes shader {digest:#x}");
                assert_eq!(
                    masked,
                    only(switch, all_off.lookup(digest).unwrap(), stored),
                    "{switch} off, shader {digest:#x}"
                );
            }
        }
    }

    #[test]
    fn a_switch_is_turned_off_only_by_one_of_the_four_off_spellings() {
        for off in ["0", "off", " OFF ", "false", "False", "no", "NO"] {
            assert!(turned_off(Some(off)), "{off:?}");
        }
        for not_off in [
            None,
            Some(""),
            Some("1"),
            Some("on"),
            Some("true"),
            Some("yes"),
            Some("nope"),
        ] {
            assert!(!turned_off(not_off), "{not_off:?}");
        }
    }

    #[test]
    fn an_exact_entry_left_empty_by_a_switch_gives_way_to_its_prefix_entry() {
        let contents = r#"{"01234567": {"native_f16": "Off"}, "0123456789abcdef": {"demand_sink": "ExitLoadsOnly"}}"#;
        let json = TuneJson {
            path: PathBuf::from(TUNE_JSON_NEXT_TO_EXE),
            next_to_exe: true,
        };
        let table = table_from(&json, contents, |variable| {
            variable == "VELO_E3_DEMAND_SINK"
        })
        .unwrap();
        let prefix_only = ShaderTuneVec {
            native_f16: Some(NativeF16Mode::Off),
            ..ShaderTuneVec::default()
        };
        assert_eq!(table.lookup(EXACT), Some(prefix_only));
    }

    #[test]
    fn an_entry_asks_for_the_certain_load_sink_until_its_switch_reads_off() {
        let contents = r#"{"0123456789abcdef": {"demand_sink": "CertainLoads"}}"#;
        let json = TuneJson {
            path: PathBuf::from(TUNE_JSON_NEXT_TO_EXE),
            next_to_exe: true,
        };
        let requested = ShaderTuneVec {
            demand_sink: Some(DemandSinkMode::CertainLoads),
            ..ShaderTuneVec::default()
        };
        let as_written = table_from(&json, contents, |_| false).unwrap();
        assert_eq!(as_written.lookup(EXACT), Some(requested));
        let other_switch_off = table_from(&json, contents, |variable| {
            variable == "VELO_E3_DEMAND_SINK"
        })
        .unwrap();
        assert_eq!(other_switch_off.lookup(EXACT), Some(requested));
        let switched_off = table_from(&json, contents, |variable| {
            variable == "VELO_SINK_CERTAIN_LOADS"
        })
        .unwrap();
        assert_eq!(switched_off.lookup(EXACT), None);
    }

    #[test]
    fn a_found_table_yields_sink_lca_exactly_when_sink_lca_reads_off() {
        let json = TuneJson {
            path: PathBuf::from(TUNE_JSON_NEXT_TO_EXE),
            next_to_exe: true,
        };
        let table = table_from(&json, EVERY_SWITCHED_KNOB_ON, env_explicitly_off).unwrap();
        let from_table = table.lookup(EXACT).unwrap().sink_lca;
        assert_eq!(
            from_table.is_none(),
            !crate::emit::sink_lca(),
            "{:?}",
            env::var("VELO_SHADER_SINK_LCA")
        );
    }

    #[test]
    fn every_sink_lca_spelling_yields_a_found_table_exactly_when_sink_lca_reads_off() {
        let (_, here) = module_path!().split_once("::").unwrap();
        let nested =
            format!("{here}::a_found_table_yields_sink_lca_exactly_when_sink_lca_reads_off");
        for spelling in [
            None,
            Some("0"),
            Some("off"),
            Some("OFF"),
            Some(" false "),
            Some("False"),
            Some("no"),
            Some("NO"),
            Some("1"),
        ] {
            let mut run = std::process::Command::new(env::current_exe().unwrap());
            run.args([nested.as_str(), "--exact", "--test-threads=1"]);
            match spelling {
                Some(raw_value) => run.env("VELO_SHADER_SINK_LCA", raw_value),
                None => run.env_remove("VELO_SHADER_SINK_LCA"),
            };
            let out = run.output().unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && said.contains("1 passed"),
                "{spelling:?}: {said}"
            );
        }
    }

    #[test]
    fn a_named_table_is_used_as_written_whatever_the_switches_say() {
        let every_switch_off = |_: &str| true;
        let json = TuneJson {
            path: PathBuf::from("named.json"),
            next_to_exe: false,
        };
        let named = table_from(&json, EVERY_SWITCHED_KNOB_ON, every_switch_off).unwrap();
        let as_written = parse_tune_json(EVERY_SWITCHED_KNOB_ON).unwrap();
        for digest in [EXACT, BY_PREFIX] {
            assert_eq!(named.lookup(digest), as_written.lookup(digest));
        }
        assert_eq!(
            as_written.lookup(EXACT),
            Some(ShaderTuneVec {
                mesh_fold: Some(MeshFoldMode::V1DynTrip),
                sink_lca: Some(SinkLcaMode::CbvOnly),
                demand_sink: Some(DemandSinkMode::ExitLoadsOnly),
                native_f16: Some(NativeF16Mode::ExpandedFma),
                licm_mode: Some(LicmMode::Off),
                ..ShaderTuneVec::default()
            })
        );
    }

    #[test]
    fn a_table_nested_past_the_limit_is_refused_instead_of_overflowing_the_stack() {
        let nested = |depth: usize| {
            format!(
                "{{\"note\": {}{}, \"shaders\": {{}}}}",
                "[".repeat(depth),
                "]".repeat(depth)
            )
        };
        assert!(parse_tune_json(&nested(MAX_DEPTH - 1)).is_ok());
        let error = parse_tune_json(&nested(MAX_DEPTH))
            .err()
            .expect("one level too deep");
        assert!(error.starts_with("nested deeper than 64"), "{error}");
        let error = parse_tune_json(&nested(1_000_000))
            .err()
            .expect("a million levels");
        assert!(error.starts_with("nested deeper than 64"), "{error}");
    }

    struct FreshDir(PathBuf);

    impl FreshDir {
        fn new() -> Self {
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            (0..64)
                .find_map(|index| {
                    let folder = env::temp_dir().join(format!(
                        "velo-tune-next-to-exe-{}-{timestamp}-{index}",
                        process::id()
                    ));
                    fs::create_dir(&folder).ok().map(|()| Self(folder))
                })
                .expect("a fresh temp dir")
        }
    }

    impl Drop for FreshDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parse_flat_and_enveloped_json_and_cache_isolation() {
        let js = r#"{
            "version": 1,
            "shaders": {
                "b7a81f5b": {
                    "mesh_fold": "Off",
                    "licm_mode": "PureOnly",
                    "d2_deschoist": "HandlesOnly",
                    "f16_narrow": "W6Intrinsic",
                    "load_vec_span": 32,
                    "promo_cap": 0
                },
                "4a399c41deadbeef": {
                    "knobs": {
                        "native_f16": "Off",
                        "sink_lca": "CbvOnly",
                        "demand_sink": "ExitLoadsOnly",
                        "wave_mode": "WaveWide"
                    },
                    "note": "pilot test"
                }
            }
        }"#;
        let tbl = parse_tune_json(js).expect("parse ok");
        let tv1 = tbl.lookup(0xb7a8_1f5b_1234_5678).expect("prefix match");
        assert_eq!(tv1.mesh_fold, Some(MeshFoldMode::Off));
        assert_eq!(tv1.licm_mode, Some(LicmMode::PureOnly));
        assert_eq!(tv1.d2_deschoist, Some(D2DeschoistMode::HandlesOnly));
        assert_eq!(tv1.f16_narrow, Some(F16NarrowMode::W6Intrinsic));
        assert_eq!(tv1.load_vec_span, Some(32));
        assert_eq!(tv1.promo_cap, Some(0));

        let tv2 = tbl.lookup(0x4a39_9c41_dead_beef).expect("exact match");
        assert_eq!(tv2.native_f16, Some(NativeF16Mode::Off));
        assert_eq!(tv2.sink_lca, Some(SinkLcaMode::CbvOnly));
        assert_eq!(tv2.demand_sink, Some(DemandSinkMode::ExitLoadsOnly));
        assert_eq!(tv2.wave_mode, Some(WaveMode::WaveWide));

        // Unrelated hash must get None (Cache: PARTIAL isolation!)
        assert_eq!(tbl.lookup(0x1111_2222_3333_4444), None);

        // Distinct vectors must yield distinct Feed digests
        let mut f1 = Feed(blake3::Hasher::new());
        tv1.feed(&mut f1);
        let mut f2 = Feed(blake3::Hasher::new());
        tv2.feed(&mut f2);
        assert_ne!(f1.0.finalize().as_bytes(), f2.0.finalize().as_bytes());
    }

    #[test]
    fn rejects_out_of_domain_span_or_promo_cap_without_poisoning_other_hashes() {
        let mixed = r#"{
            "b7a81f5b": {"load_vec_span": 99},
            "4a399c41": {"promo_cap": 2.9},
            "59b1ba49": {"native_f16": "Off"}
        }"#;
        let tbl = parse_tune_json(mixed).expect("valid root with isolated bad entries");
        assert_eq!(tbl.lookup(0xb7a8_1f5b_0000_0000), None);
        assert_eq!(tbl.lookup(0x4a39_9c41_0000_0000), None);
        assert_eq!(
            tbl.lookup(0x59b1_ba49_0000_0000)
                .and_then(|value| value.native_f16),
            Some(NativeF16Mode::Off)
        );
    }

    #[test]
    fn mesh_switches_have_distinct_partial_cache_tags() {
        let tbl = parse_tune_json(
            r#"{"shaders":{
            "0123456789abcdef":{"knobs":{"early_counts":true,"byte_loop":false}},
            "1111111111111111":{"byte_loop":1},
            "2222222222222222":{"early_counts":"false"}
        }}"#,
        )
        .unwrap();
        let tv = tbl.lookup(0x0123_4567_89ab_cdef).unwrap();
        assert_eq!((tv.byte_loop, tv.early_counts), (Some(false), Some(true)));
        assert!(tbl.lookup(0x1111_1111_1111_1111).is_none());
        assert!(tbl.lookup(0x2222_2222_2222_2222).is_none());
        let mut digests = Vec::new();
        for byte_loop in [None, Some(false), Some(true)] {
            for early_counts in [None, Some(false), Some(true)] {
                let mut f = Feed(blake3::Hasher::new());
                ShaderTuneVec {
                    byte_loop,
                    early_counts,
                    ..Default::default()
                }
                .feed(&mut f);
                let digest = f.0.finalize();
                assert!(!digests.contains(&digest));
                digests.push(digest);
            }
        }
    }

    #[test]
    fn pressure_hoist_override_parses_and_preserves_partial_cache_digest() {
        let raw_value = r#"{
            "shaders": {
                "0123456789abcdef": { "pressure_hoist": true },
                "fedcba9876543210": { "pressure_hoist": false },
                "1111111111111111": { "licm_mode": "off" },
                "2222222222222222": { "pressure_hoist": "bad" }
            }
        }"#;
        let tbl = parse_tune_json(raw_value).expect("valid JSON");
        assert_eq!(
            tbl.lookup(0x0123_4567_89ab_cdef),
            Some(ShaderTuneVec {
                pressure_hoist: Some(true),
                ..ShaderTuneVec::default()
            })
        );
        assert_eq!(
            tbl.lookup(0xfedc_ba98_7654_3210),
            Some(ShaderTuneVec {
                pressure_hoist: Some(false),
                ..ShaderTuneVec::default()
            })
        );
        assert_eq!(
            tbl.lookup(0x1111_1111_1111_1111),
            Some(ShaderTuneVec {
                licm_mode: Some(LicmMode::Off),
                ..ShaderTuneVec::default()
            })
        );
        assert_eq!(tbl.lookup(0x2222_2222_2222_2222), None);

        let digest_of = |shader_tune_vec: ShaderTuneVec| {
            let mut f = Feed(blake3::Hasher::new());
            shader_tune_vec.feed(&mut f);
            *f.0.finalize().as_bytes()
        };
        let d_none = digest_of(ShaderTuneVec::default());
        let d_true = digest_of(ShaderTuneVec {
            pressure_hoist: Some(true),
            ..ShaderTuneVec::default()
        });
        let d_false = digest_of(ShaderTuneVec {
            pressure_hoist: Some(false),
            ..ShaderTuneVec::default()
        });
        assert_ne!(d_none, d_true);
        assert_ne!(d_none, d_false);
        assert_ne!(d_true, d_false);
    }

    #[test]
    fn static_tune_table_matches_packaging_json_1_to_1() {
        let packaging_raw = include_str!("../../../../../packaging/shader_tune_table.json");
        let crate_raw = include_str!("../../../shader_tune_table_w4.json");
        assert_eq!(
            packaging_raw, crate_raw,
            "packaging and crate tune tables must stay identical"
        );

        let parsed =
            parse_tune_json(packaging_raw).expect("packaging shader_tune_table.json must parse");
        assert!(parsed.prefix32.is_empty());
        assert_eq!(STATIC_TUNE_TABLE.len(), 92);
        assert_eq!(parsed.exact.len(), STATIC_TUNE_TABLE.len());

        let mut visited = HashMap::default();
        for &(digest, tv) in STATIC_TUNE_TABLE {
            assert!(
                visited.insert(digest, tv).is_none(),
                "duplicate hash {digest:016x} in STATIC_TUNE_TABLE"
            );
            assert!(!tv.is_empty(), "empty tune vector for {digest:016x}");
            assert_eq!(
                parsed.exact.get(&digest).copied(),
                Some(tv),
                "mismatch for hash {digest:016x}"
            );
        }
        assert_eq!(visited.len(), parsed.exact.len());
    }

    #[test]
    fn three_entry_next_to_exe_json_falls_back_to_all_92_static_entries_with_yielding() {
        let scratch = FreshDir::new();
        let executable = scratch.0.join("velo.exe");
        let next_to = scratch.0.join(TUNE_JSON_NEXT_TO_EXE);
        let legacy_3 = r#"{
            "schema": "velo.shader_tune_table.v1",
            "version": 1,
            "shaders": {
                "5e197ce95da2d6ad": {
                    "knobs": {
                        "licm_mode": "Off",
                        "d2_deschoist": "Off",
                        "sink_lca": "Off",
                        "f16_narrow": "ShortExact",
                        "load_vec_span": 0
                    }
                },
                "6697dff15287e544": {
                    "knobs": {
                        "licm_mode": "Off",
                        "d2_deschoist": "Off",
                        "sink_lca": "Off",
                        "f16_narrow": "ShortExact",
                        "load_vec_span": 0
                    }
                },
                "9938c251a313fe28": {
                    "knobs": {
                        "licm_mode": "GuaranteedReads",
                        "demand_sink": "ExitLoadsOnly",
                        "load_vec_span": 192
                    }
                }
            }
        }"#;
        fs::write(&next_to, legacy_3).unwrap();

        let full = load_table(None, Some(&executable), |_| false);
        assert_eq!(full.exact.len(), 3);
        for &(digest, expected) in STATIC_TUNE_TABLE {
            assert_eq!(full.lookup(digest), Some(expected), "hash {digest:016x}");
        }
        assert_eq!(full.lookup(0x1111_2222_3333_4444), None);

        // Absent JSON next to exe also resolves all 92 static entries and applies yielding_to.
        let absent_executable = scratch.0.join("empty_dir").join("velo.exe");
        let static_only_yielded = load_table(None, Some(&absent_executable), |variable| {
            variable == "VELO_E3_DEMAND_SINK"
        });
        assert!(static_only_yielded.exact.is_empty());
        let expected_9938_yielded = ShaderTuneVec {
            licm_mode: Some(LicmMode::GuaranteedReads),
            demand_sink: None,
            load_vec_span: Some(192),
            ..ShaderTuneVec::EMPTY
        };
        assert_eq!(
            static_only_yielded.lookup(0x9938_c251_a313_fe28),
            Some(expected_9938_yielded)
        );

        // 3-entry JSON next to exe with VELO_E3_DEMAND_SINK=0 yields both JSON and static fallback.
        let legacy_yielded = load_table(None, Some(&executable), |variable| {
            variable == "VELO_E3_DEMAND_SINK"
        });
        assert_eq!(
            legacy_yielded.lookup(0x9938_c251_a313_fe28),
            Some(expected_9938_yielded)
        );
        for &(digest, expected) in STATIC_TUNE_TABLE {
            let want = expected.yielding_to(|variable| variable == "VELO_E3_DEMAND_SINK");
            assert_eq!(
                legacy_yielded.lookup(digest),
                Some(want),
                "yielded hash {digest:016x}"
            );
        }

        // Next-to-exe JSON override beats static for its hash while still yielding to env switches.
        fs::write(
            &next_to,
            r#"{"shaders":{"5e197ce95da2d6ad":{"demand_sink":"ExitLoadsOnly","load_vec_span":64}}}"#,
        )
        .unwrap();
        let next_override = load_table(None, Some(&executable), |variable| {
            variable == "VELO_E3_DEMAND_SINK"
        });
        assert_eq!(
            next_override.lookup(0x5e19_7ce9_5da2_d6ad),
            Some(ShaderTuneVec {
                load_vec_span: Some(64),
                ..ShaderTuneVec::EMPTY
            })
        );
        assert_eq!(
            next_override.lookup(0x9938_c251_a313_fe28),
            Some(expected_9938_yielded)
        );
    }

    #[test]
    fn named_json_overrides_exact_static_exact_beats_prefix_and_errors_fall_back() {
        let scratch = FreshDir::new();
        let named_path = scratch.0.join("override.json");
        let named_json = r#"{
            "shaders": {
                "9938c251a313fe28": {
                    "demand_sink": "ExitLoadsOnly",
                    "load_vec_span": 64
                },
                "89771a8c": {
                    "licm_mode": "Off"
                }
            }
        }"#;
        fs::write(&named_path, named_json).unwrap();

        let tbl = load_table(Some(named_path.as_os_str()), None, |variable| {
            variable == "VELO_E3_DEMAND_SINK"
        });
        // Named exact entry is used as written (not yielded to env off switches) and overrides static.
        assert_eq!(
            tbl.lookup(0x9938_c251_a313_fe28),
            Some(ShaderTuneVec {
                demand_sink: Some(DemandSinkMode::ExitLoadsOnly),
                load_vec_span: Some(64),
                ..ShaderTuneVec::EMPTY
            })
        );
        // Static exact entry (89771a8c9b01b095) beats JSON prefix32 ("89771a8c") just like full JSON.
        assert_eq!(
            tbl.lookup(0x8977_1a8c_9b01_b095),
            Some(TUNE_MESH_BYTE_EARLY)
        );
        // Unlisted hash sharing the prefix hits the JSON prefix32 entry.
        assert_eq!(
            tbl.lookup(0x8977_1a8c_0000_0001),
            Some(ShaderTuneVec {
                licm_mode: Some(LicmMode::Off),
                ..ShaderTuneVec::EMPTY
            })
        );
        // Remaining 91 static hashes fall back cleanly.
        for &(digest, expected) in STATIC_TUNE_TABLE {
            if digest == 0x9938_c251_a313_fe28 {
                continue;
            }
            assert_eq!(tbl.lookup(digest), Some(expected), "hash {digest:016x}");
        }

        // Missing or corrupt named file falls back to all 92 static entries (yielded).
        let missing_path = scratch.0.join("does_not_exist.json");
        let corrupt_path = scratch.0.join("corrupt.json");
        fs::write(&corrupt_path, "{").unwrap();
        for bad_path in [&missing_path, &corrupt_path] {
            let fallback = load_table(Some(bad_path.as_os_str()), None, |variable| {
                variable == "VELO_E3_DEMAND_SINK"
            });
            for &(digest, expected) in STATIC_TUNE_TABLE {
                let want = expected.yielding_to(|variable| variable == "VELO_E3_DEMAND_SINK");
                assert_eq!(
                    fallback.lookup(digest),
                    Some(want),
                    "bad_path={bad_path:?} hash {digest:016x}"
                );
            }
        }
    }

    #[test]
    fn explicit_zero_or_off_disables_all_92_static_entries() {
        let scratch = FreshDir::new();
        let executable = scratch.0.join("velo.exe");
        fs::write(
            scratch.0.join(TUNE_JSON_NEXT_TO_EXE),
            include_str!("../../../../../packaging/shader_tune_table.json"),
        )
        .unwrap();

        for off in ["0", "off", "OFF", " OFF ", " 0 ", "false", "no"] {
            let tbl = load_table(Some(OsStr::new(off)), Some(&executable), |_| false);
            for &(digest, _) in STATIC_TUNE_TABLE {
                assert_eq!(
                    tbl.lookup(digest),
                    None,
                    "off={off:?} must disable {digest:016x}"
                );
            }
        }
    }

    #[test]
    fn tune_for_subprocess_respects_env_disable_and_default_static_table() {
        if let Ok(chosen_mode) = env::var("VELO_TEST_STATIC_TUNE_MODE") {
            match chosen_mode.as_str() {
                "off" => {
                    for &(digest, _) in STATIC_TUNE_TABLE {
                        assert_eq!(tune_for(digest), None, "expected None for {digest:016x}");
                    }
                }
                "default" => {
                    for &(digest, expected) in STATIC_TUNE_TABLE {
                        assert_eq!(
                            tune_for(digest),
                            Some(expected),
                            "expected static for {digest:016x}"
                        );
                    }
                    assert_eq!(tune_for(0x1111_2222_3333_4444), None);
                }
                "demand_sink_off" => {
                    for &(digest, expected) in STATIC_TUNE_TABLE {
                        let want =
                            expected.yielding_to(|variable| variable == "VELO_E3_DEMAND_SINK");
                        assert_eq!(
                            tune_for(digest),
                            Some(want),
                            "expected yielded static for {digest:016x}"
                        );
                    }
                }
                another => panic!("unexpected mode {another}"),
            }
            return;
        }

        let (_, here) = module_path!().split_once("::").unwrap();
        let nested =
            format!("{here}::tune_for_subprocess_respects_env_disable_and_default_static_table");
        let cases: &[(&str, Option<&str>, Option<&str>)] = &[
            ("off", Some("0"), None),
            ("off", Some("off"), None),
            ("off", Some(" OFF "), None),
            ("off", Some("false"), None),
            ("off", Some("no"), None),
            ("default", None, None),
            ("demand_sink_off", None, Some("0")),
        ];
        for &(chosen_mode, tune_environment, demand_sink_environment) in cases {
            let mut run = std::process::Command::new(env::current_exe().unwrap());
            run.args([nested.as_str(), "--exact", "--test-threads=1"]);
            run.env("VELO_TEST_STATIC_TUNE_MODE", chosen_mode);
            for variable in [
                "VELO_SHADER_SINK_LCA",
                "VELO_E3_MESH_FOLD_DYN",
                "VELO_E3_NATIVE_F16_EXT",
            ] {
                run.env_remove(variable);
            }
            match tune_environment {
                Some(this_tune_environment) => {
                    run.env("VELO_SHADER_TUNE_JSON", this_tune_environment)
                }
                None => run.env_remove("VELO_SHADER_TUNE_JSON"),
            };
            match demand_sink_environment {
                Some(v) => run.env("VELO_E3_DEMAND_SINK", v),
                None => run.env_remove("VELO_E3_DEMAND_SINK"),
            };
            let out = run.output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success() && stdout.contains("1 passed"),
                "mode={chosen_mode} tune_env={tune_environment:?} demand_sink_env={demand_sink_environment:?}: stdout={stdout} stderr={stderr}"
            );
        }
    }
}
