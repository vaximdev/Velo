use super::boot;
use super::read;
use super::requested_lod_scale;
use super::velo_config;
use std::env;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::thread::Builder;
use std::time::Duration;
use velo_gpu::dlss;
use velo_gpu::dlssfg;
use velo_gpu::rrraw::state;
use velo_gpu::sampler;
use velo_gpu::slfg;
use velo_gpu::tonemap;
use velo_gpu::tonemap::Field;

use velo_game::settings::{SETTINGS, Target};
use velo_gpu::frame::settings_facts::{self, FrameRateFacts, PresentFacts};
use velo_settings_core::pipeline::{EffectivePipeline, FeatureStatus, FeatureTruth};
use velo_settings_core::registry::{RAW_BLOCK_REGISTRY, REGISTRY};
use velo_settings_core::toml::{VeloDoc, VeloValue};

/// Layout version of `settings_audit.json`.
pub const SCHEMA_VERSION: u32 = 1;
/// A path here turns the audit on, benchmark boots included.
pub const PATH_VAR: &str = "VELO_SETTINGS_AUDIT_PATH";
/// The audit file never grows past this many bytes.
pub const MAX_BYTES: usize = 4096;

const GUARDED_ROWS: [(&str, &str); 6] = [
    ("gi", "global_illumination_quality"),
    ("sun_rt", "rt_directional_shadows"),
    ("local_rt", "rt_local_shadows"),
    ("soft_shadows", "shadow_soft_shadows"),
    ("frame_rate", "frame_rate"),
    ("sync_interval", "sync_interval"),
];

/// One pipeline feature as asked and as resolved, with the reason when it was blocked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Truth {
    pub requested: String,
    pub effective: String,
    pub blocked: Option<String>,
}

/// The boot pipeline the settings resolved to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pipeline {
    pub upscaler: Truth,
    pub upscaler_mode: String,
    pub fg_backend: String,
    pub fg_multiplier: String,
    pub latency: Truth,
    pub frame_warp: Truth,
    pub ray_reconstruction: Truth,
    pub dlss5_nr: Truth,
    pub hdr: Truth,
}

/// What the frame generator does now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FgActual {
    pub active: bool,
    pub backend: String,
    pub effective_multiplier: u32,
}

/// How many `[raw_block]` entries were present in `velo.toml` and how many were refused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RawBlockCounts {
    pub total: usize,
    pub refused: usize,
}

/// The guarded fields of the title's settings block as the title holds them after our apply.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Guarded {
    pub values: Vec<(&'static str, Option<i64>)>,
    pub lod_scale: Option<f32>,
    pub upscaler_mode: Option<String>,
}

/// What the running game actually does, next to what the file asked for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Runtime {
    pub skip_intro: bool,
    pub vignette_hooked: bool,
    pub weather_mode: String,
    pub mip_bias_curve: String,
    pub mip_bias: Option<f32>,
    pub dlss_scale: f32,
    pub rr_preset: String,
    pub lod_scale: Option<f32>,
    pub view_distance: Option<f32>,
    pub sync_interval: Option<u32>,
    pub hdr_peak_nits: Option<f32>,
    pub hdr_paper_white: f32,
    pub rr_raw: bool,
    pub raw_block: RawBlockCounts,
    pub frame_rate: FrameRateFacts,
    pub swapchain: PresentFacts,
    pub fg_actual: FgActual,
    pub guarded_title_block: Option<Guarded>,
    pub env_locked_rows: Vec<String>,
}

/// Everything one `settings_audit.json` holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Audit {
    pub velo_toml_path: Option<PathBuf>,
    pub sparse_keys_present: Vec<String>,
    pub pipeline: Option<Pipeline>,
    pub runtime: Runtime,
}

/// Where this boot writes its audit: the path in [`PATH_VAR`], else `logs\settings_audit.json` beside
/// `velo.exe` unless the boot is a benchmark.
pub fn audit_path(
    bench: bool,
    explicit: Option<&OsStr>,
    executable_folder: &Path,
) -> Option<PathBuf> {
    match explicit.filter(|file_path| !file_path.is_empty()) {
        Some(file_path) => Some(PathBuf::from(file_path)),
        None if bench => None,
        None => Some(executable_folder.join("logs").join("settings_audit.json")),
    }
}

/// Renders the audit as one JSON object of at most [`MAX_BYTES`], dropping trailing sparse keys first.
pub fn render(audit: &Audit) -> String {
    let mut keys = audit.sparse_keys_present.clone();
    loop {
        let contents = render_with(audit, &keys);
        if contents.len() <= MAX_BYTES || keys.is_empty() {
            return contents;
        }
        keys.pop();
    }
}

/// Replaces the audit at `path` in one rename, so a reader never sees half a file.
pub fn write(file_path: &Path, audit: &Audit) -> io::Result<()> {
    velo_config::write_atomic_bytes(file_path, render(audit).as_bytes())
}

static TARGET: Mutex<Option<PathBuf>> = Mutex::new(None);
static GUARDED: Mutex<Option<Guarded>> = Mutex::new(None);
static WAITING: AtomicBool = AtomicBool::new(false);

/// Turns the audit on for this boot when [`audit_path`] names a file.
pub fn arm(bench: bool) {
    let executable_folder = env::current_exe()
        .ok()
        .and_then(|executable| executable.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    *held(&TARGET) = audit_path(bench, env::var_os(PATH_VAR).as_deref(), &executable_folder);
}

/// Rewrites the audit after the settings changed through F10 or a hot swap.
pub fn changed() {
    if held(&TARGET).is_some() {
        refresh();
    }
}

pub(crate) unsafe fn title_applied(block: *const u8) {
    if held(&TARGET).is_none() {
        return;
    }
    *held(&GUARDED) = Some(unsafe { guarded_from(block) });
    if settings_facts::present_facts().size.is_some() {
        refresh();
    } else {
        refresh_once_shown();
    }
}

fn refresh_once_shown() {
    if WAITING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = Builder::new().name("settings audit".into()).spawn(|| {
        for _ in 0..600 {
            if settings_facts::present_facts().size.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        WAITING.store(false, Ordering::Release);
        refresh();
    });
    if spawned.is_err() {
        WAITING.store(false, Ordering::Release);
    }
}

fn refresh() {
    let Some(path) = held(&TARGET).clone() else {
        return;
    };
    if let Err(error) = write(&path, &collect()) {
        tracing::warn!(path = %path.display(), %error, "settings audit: not written");
    }
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

unsafe fn guarded_from(block: *const u8) -> Guarded {
    let field_of = |lookup_key: &str| {
        SETTINGS
            .iter()
            .find(|definition| definition.key == lookup_key)
            .and_then(|definition| match definition.target {
                Target::Field {
                    at: location,
                    kind: category,
                } => Some((location, category)),
                _ => None,
            })
    };
    let values = GUARDED_ROWS
        .iter()
        .map(|(name, lookup_key)| {
            (
                *name,
                field_of(lookup_key).map(|(location, category)| {
                    (unsafe { read(block, location, category) }) as i64
                }),
            )
        })
        .collect();
    let lod_scale = field_of("lod_scale")
        .map(|(location, category)| (unsafe { read(block, location, category) }) as f32);
    Guarded {
        values,
        lod_scale,
        upscaler_mode: mode_label(dlss::current_render_scale()).map(str::to_owned),
    }
}

fn mode_label(factor: f32) -> Option<&'static str> {
    let definition = SETTINGS
        .iter()
        .find(|definition| definition.key == "upscaler_mode")?;
    definition
        .choices
        .iter()
        .min_by(|first, second| {
            (first.value - f64::from(factor))
                .abs()
                .total_cmp(&(second.value - f64::from(factor)).abs())
        })
        .filter(|choice| (choice.value - f64::from(factor)).abs() < 0.02)
        .map(|choice| choice.text)
}

/// Counts how many `[raw_block]` keys `doc` carries and how many fail validation.
pub fn raw_block_counts(document: &VeloDoc) -> RawBlockCounts {
    let total = document.section("raw_block").count();
    let accepted = boot::raw_stamps(document).len();
    RawBlockCounts {
        total,
        refused: total.saturating_sub(accepted),
    }
}

fn collect() -> Audit {
    let velo_toml_path = velo_config::active_path();
    let document = velo_toml_path
        .as_ref()
        .and_then(|file_path| fs::read_to_string(file_path).ok())
        .map_or_else(VeloDoc::new, |contents| VeloDoc::parse(&contents));
    let (displacement, nvidia) = sampler::effective_bias_state();
    let swapchain = settings_facts::present_facts();
    let view_distance = env::var("VELO_LOD_SCALE_DEFAULT")
        .ok()
        .and_then(|this_value| this_value.trim().parse::<f32>().ok());
    let runtime = Runtime {
        skip_intro: env::var("VELO_SKIP_INTRO").is_ok_and(|value| truthy(&value)),
        vignette_hooked: tonemap::vignette_switchable_at_runtime(),
        weather_mode: env::var("VELO_WEATHER").unwrap_or_else(|_| "default".to_owned()),
        mip_bias_curve: bias_curve(displacement, nvidia).to_owned(),
        mip_bias: (displacement >= 0.0).then_some(displacement),
        dlss_scale: dlss::current_render_scale(),
        rr_preset: dlss::effective_rr_preset().to_owned(),
        lod_scale: requested_lod_scale(),
        view_distance,
        sync_interval: swapchain.explicit_sync_interval,
        hdr_peak_nits: tonemap::explicit_peak_nits(),
        hdr_paper_white: tonemap::value(Field::GameNits),
        rr_raw: state::requested(),
        raw_block: raw_block_counts(&document),
        frame_rate: settings_facts::frame_rate_facts(),
        swapchain,
        fg_actual: fg_actual(),
        guarded_title_block: held(&GUARDED).clone(),
        env_locked_rows: boot::boot_overrides().into_iter().collect(),
    };
    Audit {
        velo_toml_path,
        sparse_keys_present: sparse_keys(&document),
        pipeline: boot::boot_effective().map(|effective| pipeline_of(&effective, &document)),
        runtime,
    }
}

fn truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "on" | "yes"
    )
}

fn bias_curve(displacement: f32, nvidia: bool) -> &'static str {
    match (displacement >= 0.0, nvidia) {
        (true, _) => "explicit",
        (false, true) => "nvidia",
        (false, false) => "auto",
    }
}

fn fg_actual() -> FgActual {
    use velo_gpu::dlssfg::Generator;
    let running = dlssfg::running();
    let generated = dlssfg::generated_each();
    let active = running.is_some() && generated > 0;
    let backend = match running {
        None => "off".to_owned(),
        Some(Generator::Dlss) if slfg::backend_streamline() => "dlss_streamline".to_owned(),
        Some(Generator::Dlss) => "dlss_ngx".to_owned(),
        Some(another) => snake(&format!("{another:?}")),
    };
    FgActual {
        active,
        backend,
        effective_multiplier: if active { generated + 1 } else { 1 },
    }
}

/// The registry rows and raw block keys the file names, as `section.key`.
pub fn sparse_keys(document: &VeloDoc) -> Vec<String> {
    let table_rows = REGISTRY
        .iter()
        .filter(|definition| document.get(definition.section, definition.key).is_some())
        .map(|definition| format!("{}.{}", definition.section, definition.key));
    let raw_value = RAW_BLOCK_REGISTRY
        .iter()
        .filter(|raw_block_registry| document.get("raw_block", raw_block_registry.key).is_some())
        .map(|raw_block_registry| format!("raw_block.{}", raw_block_registry.key));
    table_rows.chain(raw_value).collect()
}

/// The audit's view of a resolved boot pipeline, with the upscaler mode the file asked for.
pub fn pipeline_of(effective: &EffectivePipeline, document: &VeloDoc) -> Pipeline {
    Pipeline {
        upscaler: truth(&effective.upscaler),
        upscaler_mode: document
            .get("graphics", "upscaler_mode")
            .and_then(VeloValue::as_str)
            .unwrap_or("default")
            .to_owned(),
        fg_backend: snake(&format!("{:?}", effective.fg_backend)),
        fg_multiplier: snake(&format!("{:?}", effective.fg_multiplier)),
        latency: truth(&effective.latency),
        frame_warp: truth(&effective.frame_warp),
        ray_reconstruction: truth(&effective.ray_reconstruction),
        dlss5_nr: truth(&effective.dlss5_nr),
        hdr: truth(&effective.hdr),
    }
}

fn truth(feature: &FeatureTruth) -> Truth {
    Truth {
        requested: feature.requested.clone(),
        effective: feature.effective.clone(),
        blocked: match &feature.status {
            FeatureStatus::Blocked { reason, .. } => Some(reason.clone()),
            _ => None,
        },
    }
}

fn snake(name: &str) -> String {
    let mut output = String::new();
    for (index, character) in name.chars().enumerate() {
        if character.is_ascii_uppercase() && index > 0 {
            output.push('_');
        }
        output.push(character.to_ascii_lowercase());
    }
    output
}

fn text(value: &str) -> String {
    let mut output = String::with_capacity(value.len() + 2);
    output.push('"');
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            ch if u32::from(ch) < 0x20 => {
                let _ = write!(output, "\\u{:04x}", u32::from(ch));
            }
            ch => output.push(ch),
        }
    }
    output.push('"');
    output
}

fn number(value: f32) -> String {
    if value.is_finite() {
        format!("{value}")
    } else {
        "null".to_owned()
    }
}

fn or_null<T>(value: Option<T>, show: impl FnOnce(T) -> String) -> String {
    value.map_or_else(|| "null".to_owned(), show)
}

fn object(fields: &[(&str, String)]) -> String {
    let content: Vec<String> = fields
        .iter()
        .map(|(lookup_key, value)| format!("{}:{value}", text(lookup_key)))
        .collect();
    format!("{{{}}}", content.join(","))
}

fn list(items: &[String]) -> String {
    let content: Vec<String> = items.iter().map(|item| text(item)).collect();
    format!("[{}]", content.join(","))
}

fn truth_json(truth: &Truth) -> String {
    object(&[
        ("requested", text(&truth.requested)),
        ("effective", text(&truth.effective)),
    ])
}

fn pipeline_json(pipeline: &Pipeline) -> String {
    let features = [
        ("upscaler", &pipeline.upscaler),
        ("latency", &pipeline.latency),
        ("frame_warp", &pipeline.frame_warp),
        ("ray_reconstruction", &pipeline.ray_reconstruction),
        ("dlss5_nr", &pipeline.dlss5_nr),
        ("hdr", &pipeline.hdr),
    ];
    let blocked: Vec<(&str, String)> = features
        .iter()
        .filter_map(|(name, truth)| truth.blocked.as_deref().map(|reason| (*name, text(reason))))
        .collect();
    let truth_of = |name: &str| {
        features
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, truth)| truth_json(truth))
            .unwrap_or_default()
    };
    object(&[
        ("upscaler", truth_of("upscaler")),
        ("upscaler_mode", text(&pipeline.upscaler_mode)),
        ("fg_backend", text(&pipeline.fg_backend)),
        ("fg_multiplier", text(&pipeline.fg_multiplier)),
        ("latency", truth_of("latency")),
        ("frame_warp", truth_of("frame_warp")),
        ("ray_reconstruction", truth_of("ray_reconstruction")),
        ("dlss5_nr", truth_of("dlss5_nr")),
        ("hdr", truth_of("hdr")),
        ("blocked", object(&blocked)),
    ])
}

fn swapchain_json(known_facts: &PresentFacts) -> String {
    object(&[
        (
            "width",
            or_null(known_facts.size, |[width, _]| width.to_string()),
        ),
        (
            "height",
            or_null(known_facts.size, |[_, height]| height.to_string()),
        ),
        (
            "refresh_hz",
            or_null(known_facts.refresh_hz, |hz| hz.to_string()),
        ),
        ("vsync_on", known_facts.vsync_on.to_string()),
        ("tearing_allowed", known_facts.tearing_allowed.to_string()),
        (
            "explicit_sync_interval",
            or_null(known_facts.explicit_sync_interval, |n| n.to_string()),
        ),
        (
            "last_present_sync_interval",
            known_facts.sync_interval.to_string(),
        ),
        ("last_present_flags", known_facts.flags.to_string()),
    ])
}

fn guarded_json(guarded: &Guarded) -> String {
    let mut fields: Vec<(&str, String)> = guarded
        .values
        .iter()
        .map(|(name, value)| (*name, or_null(*value, |v| v.to_string())))
        .collect();
    fields.push(("lod_scale", or_null(guarded.lod_scale, number)));
    fields.push((
        "upscaler_mode",
        or_null(guarded.upscaler_mode.as_deref(), text),
    ));
    object(&fields)
}

fn runtime_json(runtime: &Runtime) -> String {
    object(&[
        ("skip_intro", runtime.skip_intro.to_string()),
        ("vignette_hooked", runtime.vignette_hooked.to_string()),
        ("weather_mode", text(&runtime.weather_mode)),
        ("mip_bias_curve", text(&runtime.mip_bias_curve)),
        ("mip_bias", or_null(runtime.mip_bias, number)),
        ("dlss_scale", number(runtime.dlss_scale)),
        ("rr_preset", text(&runtime.rr_preset)),
        ("lod_scale", or_null(runtime.lod_scale, number)),
        ("view_distance", or_null(runtime.view_distance, number)),
        (
            "sync_interval",
            or_null(runtime.sync_interval, |n| n.to_string()),
        ),
        ("hdr_peak_nits", or_null(runtime.hdr_peak_nits, number)),
        ("hdr_paper_white", number(runtime.hdr_paper_white)),
        ("rr_raw", runtime.rr_raw.to_string()),
        (
            "raw_block",
            object(&[
                ("total", runtime.raw_block.total.to_string()),
                ("refused", runtime.raw_block.refused.to_string()),
            ]),
        ),
        (
            "frame_rate_effective_us",
            runtime.frame_rate.effective_us.to_string(),
        ),
        (
            "frame_rate_title_asked_us",
            runtime.frame_rate.title_asked_us.to_string(),
        ),
        ("swapchain", swapchain_json(&runtime.swapchain)),
        (
            "fg_actual",
            object(&[
                ("active", runtime.fg_actual.active.to_string()),
                ("backend", text(&runtime.fg_actual.backend)),
                (
                    "effective_multiplier",
                    runtime.fg_actual.effective_multiplier.to_string(),
                ),
            ]),
        ),
        (
            "guarded_title_block",
            or_null(runtime.guarded_title_block.as_ref(), guarded_json),
        ),
        ("env_locked_rows", list(&runtime.env_locked_rows)),
    ])
}

fn render_with(audit: &Audit, keys: &[String]) -> String {
    let file_path = audit
        .velo_toml_path
        .as_ref()
        .map(|file_path| file_path.display().to_string());
    let mut output = object(&[
        ("schema_version", SCHEMA_VERSION.to_string()),
        ("velo_toml_path", or_null(file_path.as_deref(), text)),
        ("sparse_keys_present", list(keys)),
        (
            "sparse_keys_total",
            audit.sparse_keys_present.len().to_string(),
        ),
        ("pipeline", or_null(audit.pipeline.as_ref(), pipeline_json)),
        ("runtime_actual", runtime_json(&audit.runtime)),
    ]);
    output.push('\n');
    output
}

#[cfg(test)]
mod tests;
