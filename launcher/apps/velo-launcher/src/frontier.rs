//! Pure Frontier & v0.7.0 `velo.toml` environment projection, smart guardrails,
//! resolution clamping, and dynamic cache path management. Never mutates owner files.
mod pipeline;
mod v06;
use super::*;
use crate::large_pages::ENV_MIMALLOC_LARGE_PAGES;
use crate::migrate;
use crate::mods::ConflictFix;
use crate::mods::ConflictKind;
use crate::mods::ConflictSeverity;
use crate::mods::ModConflict;
use crate::mods::inventory;
pub use pipeline::{
    beer_rr_active, beer_rr_requested, effective_pipeline, override_for, pipeline_features,
    pipeline_intent, rtx_capable, system_caps,
};
use std::env;
use std::io::ErrorKind;
use std::mem;
use std::process;
use std::sync::LazyLock;
use std::thread;
use std::thread::Builder;
use std::thread::JoinHandle;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use velo_settings::conflicts::Preview;
use velo_settings::{
    Value,
    conflicts::solve_mode,
    legacy::{self, Legacy},
    resolve::{Layers, resolve},
    store::Ini,
    velo_config::{ADDON_ULTIMATE_EDITION, ADDON_VICE_CITY_PACK, VeloConfig},
};
use velo_settings_core::pipeline::EffectivePipeline;
use velo_settings_core::pipeline::FixPatch;

pub const RESOLUTION_WHITELIST: &[&str] = &[
    "1280x720",
    "1664x936",
    "1920x1080",
    "1920x1200",
    "2560x1080",
    "2560x1440",
    "2560x1600",
    "3440x1440",
    "3840x1600",
    "3840x2160",
    "5120x1440",
    "5120x2160",
];

pub const HEATWAVE_PIPELINES: [&str; 3] =
    ["0ae87df57872cddb", "a9f81cb27f8acf70", "731a39171b568298"];

#[derive(Default)]
pub struct Host {
    pub logical: usize,
    pub intel_hybrid: bool,
    pub p_cores: usize,
    pub p_lps: usize,
    pub lpe_cores: usize,
    pub ram: u64,
    pub free: Option<u64>,
    pub gpu: discover::Hardware,
    pub inherited: Map<String>,
    pub local: Option<PathBuf>,
    pub series_s: bool,
    pub unlocked: bool,
}
impl Host {
    fn environment() -> Self {
        Self {
            local: env::var_os("LOCALAPPDATA").map(PathBuf::from),
            inherited: env::vars_os()
                .filter_map(|(k, v)| {
                    let ascii_uppercase = k.to_str()?.to_ascii_uppercase();
                    if !ascii_uppercase.starts_with("VELO_")
                        && ascii_uppercase != "MIMALLOC_PURGE_DELAY"
                        && ascii_uppercase != ENV_MIMALLOC_LARGE_PAGES
                    {
                        return None;
                    }
                    Some((ascii_uppercase, v.into_string().ok()?))
                })
                .collect(),
            ..Default::default()
        }
    }
    pub fn probe(root: &Path, series_s: bool, gpu: discover::Hardware) -> Self {
        let topo = hybrid_topology_probe();
        Self {
            logical: thread::available_parallelism()
                .map(usize::from)
                .unwrap_or(0),
            intel_hybrid: topo.intel_hybrid,
            p_cores: topo.p_cores,
            p_lps: topo.p_lps,
            lpe_cores: topo.lpe_cores,
            ram: gpu.ram_mib,
            free: fs2::available_space(root).ok().map(|item| item >> 30),
            gpu,
            series_s,
            unlocked: root.join("bin/dlss-unlocked").is_dir(),
            ..Self::environment()
        }
    }
}

fn intel_identifier(contents: &str) -> bool {
    static INTEL: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)\bGenuineIntel$").unwrap());
    INTEL.is_match(contents)
}

fn mixed_classes(classes: &[u8]) -> bool {
    classes.windows(2).any(|pair| pair[0] != pair[1])
}

pub(crate) fn intel_hybrid() -> bool {
    env::var("PROCESSOR_IDENTIFIER").is_ok_and(|identifier| intel_identifier(&identifier))
        && mixed_classes(&efficiency_classes())
}

#[cfg(any(windows, test))]
fn parse_classes(mut raw_bytes: &[u8]) -> Vec<u8> {
    let mut classes = Vec::new();
    while !raw_bytes.is_empty() {
        if raw_bytes.len() <= 9 || raw_bytes[..4] != [0; 4] {
            return Vec::new();
        }
        let size = u32::from_le_bytes(raw_bytes[4..8].try_into().unwrap()) as usize;
        if size <= 9 || size > raw_bytes.len() {
            return Vec::new();
        }
        classes.push(raw_bytes[9]);
        raw_bytes = &raw_bytes[size..];
    }
    classes
}

#[cfg(not(windows))]
fn efficiency_classes() -> Vec<u8> {
    Vec::new()
}
#[cfg(windows)]
fn efficiency_classes() -> Vec<u8> {
    use windows::Win32::System::SystemInformation::*;
    unsafe {
        let mut n = 0;
        let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut n);
        if n == 0 || n > 1 << 20 {
            return Vec::new();
        }
        let mut payload = vec![0u64; (n as usize).div_ceil(8)];
        if GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            Some(payload.as_mut_ptr().cast()),
            &mut n,
        )
        .is_err()
            || n as usize > size_of_val(payload.as_slice())
        {
            return Vec::new();
        }
        parse_classes(std::slice::from_raw_parts(
            payload.as_ptr().cast::<u8>(),
            n as usize,
        ))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HybridProbe {
    pub intel_hybrid: bool,
    pub p_cores: usize,
    pub p_lps: usize,
    pub lpe_cores: usize,
}

#[cfg(any(windows, test))]
fn classify_hybrid_cores(cores: &[(u8, u64)], l3_masks: &[u64]) -> HybridProbe {
    let classes: Vec<u8> = cores.iter().map(|&(item, _)| item).collect();
    if !mixed_classes(&classes) {
        return HybridProbe::default();
    }
    let maximum_class = classes.into_iter().max().unwrap_or(0);
    let mut p_cores = 0usize;
    let mut p_lps = 0usize;
    let mut p_mask = 0u64;
    for &(class, bit_mask) in cores {
        if class == maximum_class {
            p_cores += 1;
            p_lps += bit_mask.count_ones() as usize;
            p_mask |= bit_mask;
        }
    }
    let p_l3_mask = l3_masks
        .iter()
        .copied()
        .filter(|&l3_mask| (l3_mask & p_mask) != 0)
        .fold(0u64, |accumulated, m| accumulated | m);
    let lpe_cores = if p_l3_mask == 0 {
        0
    } else {
        cores
            .iter()
            .filter(|&&(class, bit_mask)| {
                class < maximum_class && bit_mask != 0 && (bit_mask & p_l3_mask) == 0
            })
            .count()
    };
    HybridProbe {
        intel_hybrid: true,
        p_cores,
        p_lps,
        lpe_cores,
    }
}

#[cfg(not(windows))]
fn hybrid_topology_probe() -> HybridProbe {
    HybridProbe::default()
}

#[cfg(windows)]
fn hybrid_topology_probe() -> HybridProbe {
    use windows::Win32::System::SystemInformation::*;
    if !env::var("PROCESSOR_IDENTIFIER").is_ok_and(|identifier| intel_identifier(&identifier)) {
        return HybridProbe::default();
    }
    let query = |relative: LOGICAL_PROCESSOR_RELATIONSHIP| -> Vec<u8> {
        unsafe {
            let mut n = 0;
            let _ = GetLogicalProcessorInformationEx(relative, None, &mut n);
            if n == 0 || n > 1 << 20 {
                return Vec::new();
            }
            let mut payload = vec![0u64; (n as usize).div_ceil(8)];
            if GetLogicalProcessorInformationEx(relative, Some(payload.as_mut_ptr().cast()), &mut n)
                .is_err()
            {
                return Vec::new();
            }
            std::slice::from_raw_parts(payload.as_ptr().cast::<u8>(), n as usize).to_vec()
        }
    };
    let core_bytes = query(RelationProcessorCore);
    let mut cores = Vec::new();
    let mut this_core_bytes = core_bytes.as_slice();
    while this_core_bytes.len() >= 48 {
        let relative = u32::from_le_bytes(this_core_bytes[0..4].try_into().unwrap());
        let size = u32::from_le_bytes(this_core_bytes[4..8].try_into().unwrap()) as usize;
        if relative != 0 || size < 48 || size > this_core_bytes.len() {
            break;
        }
        let effective_class = this_core_bytes[9];
        let group_count = u16::from_le_bytes(this_core_bytes[30..32].try_into().unwrap()) as usize;
        let mut bit_mask = 0u64;
        if group_count >= 1 && size >= 48 {
            let group = u16::from_le_bytes(this_core_bytes[40..42].try_into().unwrap());
            if group == 0 {
                bit_mask = u64::from_le_bytes(this_core_bytes[32..40].try_into().unwrap());
            }
        }
        cores.push((effective_class, bit_mask));
        this_core_bytes = &this_core_bytes[size..];
    }
    let cache_bytes = query(RelationCache);
    let mut l3_masks = Vec::new();
    let mut cb = cache_bytes.as_slice();
    while cb.len() >= 56 {
        let relative = u32::from_le_bytes(cb[0..4].try_into().unwrap());
        let size = u32::from_le_bytes(cb[4..8].try_into().unwrap()) as usize;
        if relative != 2 || size < 56 || size > cb.len() {
            break;
        }
        let level = cb[8];
        if level == 3 {
            let group = u16::from_le_bytes(cb[48..50].try_into().unwrap());
            if group == 0 {
                let bit_mask = u64::from_le_bytes(cb[40..48].try_into().unwrap());
                if bit_mask != 0 {
                    l3_masks.push(bit_mask);
                }
            }
        }
        cb = &cb[size..];
    }
    let probe = classify_hybrid_cores(&cores, &l3_masks);
    if probe.intel_hybrid {
        probe
    } else {
        HybridProbe {
            intel_hybrid: intel_hybrid(),
            ..Default::default()
        }
    }
}

pub(crate) fn launch_options(ini: &Ini) -> Map<String> {
    let mut options = ini.values("");
    let mut effective = "fast";
    let mut declared = "";
    for text_line in ini.text().split(['\n', '\r']) {
        if let Some((lookup_key, value)) =
            text_line.split([';', '#']).next().unwrap().split_once('=')
            && lookup_key.trim().eq_ignore_ascii_case("cpu_cores")
        {
            declared = value.trim();
            if ["title", "free", "no-lpe", "fast"]
                .iter()
                .any(|item| declared.eq_ignore_ascii_case(item))
            {
                effective = declared;
            }
        }
    }
    let cores = if effective.eq_ignore_ascii_case("fast") {
        declared
    } else {
        effective
    };
    if !cores.is_empty() || options.contains_key("cpu_cores") {
        options.insert("cpu_cores".into(), cores.to_ascii_lowercase());
    }
    options
}

pub(crate) fn core_placement(
    option: &Map<String>,
    environment: &Map<String>,
    mapping: &mut Map<String>,
    hybrid: bool,
) {
    core_placement_with_lpe(option, environment, mapping, hybrid, 0);
}

pub(crate) fn core_placement_with_lpe(
    option: &Map<String>,
    environment: &Map<String>,
    mapping: &mut Map<String>,
    hybrid: bool,
    lpe_cores: usize,
) {
    const KEY: &str = "VELO_CORES";
    if environment.contains_key(KEY) {
        return;
    }
    let raw_value = option
        .get("cpu_cores")
        .map_or("", |this_value| this_value.trim());
    match raw_value.to_ascii_lowercase().as_str() {
        value @ ("title" | "free" | "no-lpe") => {
            mapping.insert(KEY.into(), value.into());
        }
        "" | "default" | "fast" if hybrid && lpe_cores == 0 => {
            mapping.entry(KEY.into()).or_insert_with(|| "free".into());
        }
        _ => {}
    }
}

pub const LOW_RAM: [(&str, &str); 8] = [
    ("VELO_PREWARM_TIER", "essential"),
    ("VELO_KEEP_DRAWN_PIPELINES", "1"),
    ("VELO_KEEP_LASTING_PIPELINES", "0"),
    ("VELO_SHED_DXIL", "1"),
    ("VELO_INFLATE_CACHE_MB", "0"),
    ("VELO_TEX_UPLOAD_BOUND_MB", "64"),
    ("VELO_COPY_SLABS_MB", "64"),
    ("VELO_WC_KEEP", "16"),
];
pub const MEMORY_VARS: [&str; 9] = [
    "VELO_PREWARM_TIER",
    "VELO_KEEP_DRAWN_PIPELINES",
    "VELO_KEEP_LASTING_PIPELINES",
    "VELO_SHED_DXIL",
    "VELO_INFLATE_CACHE_MB",
    "VELO_TEX_UPLOAD_BOUND_MB",
    "VELO_COPY_SLABS_MB",
    "VELO_WC_KEEP",
    "MIMALLOC_PURGE_DELAY",
];
pub fn memory_summary(low_ram: bool, variables: &Map<String>) -> String {
    let values = MEMORY_VARS
        .iter()
        .map(|memory_variable| {
            let map_or_result = variables
                .get(*memory_variable)
                .filter(|variable| !variable.is_empty())
                .map_or("engine default", String::as_str);
            format!("{memory_variable}={map_or_result}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "memory mode: {} ({values})",
        if low_ram { "Low RAM" } else { "Auto" }
    )
}

/// Parse legacy `env.ini` stripping `#` and `;` comments outside quotes and outer quotes.
pub fn overrides(ini: &Ini) -> Map<String> {
    migrate::parse_legacy_env_ini(ini.text())
}

pub fn env_file(root: &Path) -> Result<Map<String>> {
    let join_result = root.join("env.ini");
    clean(&join_result)?;
    if !join_result.try_exists()? {
        return Ok(Map::new());
    }
    Ok(overrides(&Ini::decode(&read(&join_result, 4 << 20)?)?))
}

fn workers(host: &Host, auto: &str) -> usize {
    if auto == "off" {
        8
    } else if host.intel_hybrid && host.p_cores > 0 {
        // Size from P-cores / P-LPs so 6P hybrids (12600K/13600K/14600KF/185H/285H)
        // and 8P no-HT Arrow Lake (265K/275HX/285K) avoid E-core / LP-E barrier stragglers.
        if host.p_cores <= 6 {
            5
        } else if host.p_cores >= 10 || (host.p_cores >= 8 && host.p_lps >= 16) {
            8
        } else {
            6
        }
    } else {
        match host.logical {
            0..=12 => 5,
            13..=15 => 6,
            _ => 8,
        }
    }
}

/// `rr_mode = default` follows `upscaler_mode` in the engine; never force `balanced` (#147).
pub fn needs_rr_default(_upscaler: &str, _game: &Map<String>) -> bool {
    false
}

pub fn parse_resolution(contents: &str) -> Option<(u32, u32)> {
    let (w, h) = contents.trim().split_once(['x', 'X'])?;
    let w = w.parse::<u32>().ok()?;
    let parse_result = h.parse::<u32>().ok()?;
    (w > 0 && parse_result > 0).then_some((w, parse_result))
}

pub fn is_ultrawide(contents: &str) -> bool {
    parse_resolution(contents).is_some_and(|(w, h)| w * 9 > h * 16)
}

pub fn is_16_10(contents: &str) -> bool {
    parse_resolution(contents).is_some_and(|(w, h)| w * 10 == h * 16)
}

/// Clamp `match_monitor` (or explicit resolution on Series S) to a supported mode
/// matching engine `crates/velo-gpu/src/monitor.rs` (commit `81990ae`):
/// - On Series X (`!series_s`), native 16:10 outputs `1920x1200` and `2560x1600` pass through
///   unchanged; unsupported 16:10 sizes (`2880x1800 -> 2560x1440`, `3840x2400 -> 3840x2160`)
///   clamp to the largest inscribed 16:9 standard mode.
/// - On `series_s`, 16:10 and ultrawide (`w * 9 > h * 16`) clamp to the largest inscribed 16:9
///   standard mode at or below `2560x1440`.
pub fn clamp_match_monitor(screen: &str, series_s: bool) -> String {
    let Some((w, h)) = parse_resolution(screen) else {
        return screen.trim().to_string();
    };
    const STANDARD_16_9: [(u32, u32, &str); 5] = [
        (3840, 2160, "3840x2160"),
        (2560, 1440, "2560x1440"),
        (1920, 1080, "1920x1080"),
        (1664, 936, "1664x936"),
        (1280, 720, "1280x720"),
    ];
    let is_16_10_mode = w * 10 == h * 16;
    let is_native_16_10 = matches!((w, h), (1920, 1200) | (2560, 1600));
    if !series_s && is_native_16_10 {
        return format!("{w}x{h}");
    }
    let is_uw = w * 9 > h * 16;
    if is_16_10_mode || (series_s && is_uw) {
        let cap_w = if series_s && is_uw { w.min(2560) } else { w };
        let cap_h = if series_s && is_uw { h.min(1440) } else { h };
        if let Some(&(_, _, chosen_mode)) = STANDARD_16_9
            .iter()
            .find(|&&(mw, mh, _)| mw <= cap_w && mh <= cap_h)
        {
            return chosen_mode.to_string();
        }
        return "1280x720".to_string();
    }
    format!("{w}x{h}")
}

/// The configured resolution after applying the monitor and console constraints.
pub fn effective_resolution(config: &VeloConfig, hardware: &discover::Hardware) -> Option<String> {
    let screen = hardware.selected_resolution(&config.display.monitor);
    display_resolution(
        &config.display.resolution,
        screen.as_deref(),
        config.effective_console() == "series-s",
    )
}

fn display_resolution(choice: &str, screen: Option<&str>, series_s: bool) -> Option<String> {
    match choice {
        "monitor" | "match_monitor" => {
            screen.map(|this_screen| clamp_match_monitor(this_screen, series_s))
        }
        "default" | "" => None,
        resource if series_s && (is_ultrawide(resource) || is_16_10(resource)) => {
            Some(clamp_match_monitor(resource, true))
        }
        resource => Some(resource.into()),
    }
}

fn resolution(
    choice: &str,
    screen: Option<&str>,
    series_s: bool,
) -> (Option<String>, Option<String>) {
    let clamped = display_resolution(choice, screen, series_s);
    let listed = matches!(
        clamped.as_deref(),
        Some("3840x2160" | "2560x1440" | "1920x1080" | "1664x936" | "1280x720")
    );
    if listed {
        (None, clamped)
    } else if series_s {
        (None, None)
    } else {
        (clamped, None)
    }
}

pub(crate) fn game_seeds(
    choice: &str,
    screen: Option<&str>,
    game: &Map<String>,
    variables: &Map<String>,
) -> Map<String> {
    let mut seeds = Map::new();
    if let (_, Some(size)) = resolution(choice, screen, false)
        && game.get("resolution").is_none_or(|value| {
            value.trim().is_empty() || value.trim().eq_ignore_ascii_case("default")
        })
    {
        seeds.insert("resolution".into(), size);
    }
    let upscaler = variables
        .get("VELO_UPSCALER")
        .filter(|variable| !variable.trim().is_empty())
        .or_else(|| game.get("upscaler"));
    if upscaler.is_some_and(|this_upscaler| needs_rr_default(this_upscaler, game)) {
        seeds.insert("rr_mode".into(), "balanced".into());
    }
    seeds
}

pub fn xess_ready(root: &Path) -> bool {
    ["libxess_fg.dll", "libxell.dll"]
        .iter()
        .all(|name| root.join("bin/xess").join(name).is_file())
}

pub fn streamline_ready(root: &Path) -> bool {
    v06::streamline(root, &Map::new())
}

pub fn dlss_nr_ready(root: &Path, build: &str, hardware: &discover::Hardware) -> bool {
    v06::find_dlss_nr_dir(root, build, hardware).is_some()
}

pub fn custom_rate(contents: &str) -> bool {
    contents.bytes().all(|byte| byte.is_ascii_digit())
        && contents
            .parse::<u16>()
            .is_ok_and(|value| (1..=1000).contains(&value))
}

pub(crate) fn legacy_nr_fraction(contents: &str) -> Option<f32> {
    let raw_value = contents.trim();
    let value: f32 = raw_value.trim_end_matches('%').parse().ok()?;
    if !(0.0..=100.0).contains(&value) {
        return None;
    }
    Some(if value > 1.0 || raw_value.ends_with('%') {
        value / 100.0
    } else {
        value
    })
}

pub fn validated(legacy: &Legacy, opt: &Map<String>) -> Result<Map<String>> {
    let mut mapping = Map::new();
    for (k, [default, pattern]) in &legacy.plan.options {
        let mut this_default = default.clone();
        if let Some(raw_value) = opt.get(k) {
            let mut ascii_lowercase = raw_value.to_ascii_lowercase();
            if matches!(
                k.as_str(),
                "dlss_nr_intensity" | "dlss_nr_structure" | "dlss_nr_tone" | "dlss_nr_skin"
            ) && let Some(fraction) = legacy_nr_fraction(&ascii_lowercase)
            {
                ascii_lowercase = fraction.to_string();
            }
            if regex::Regex::new(pattern)
                .with_context(|| format!("option {k}"))?
                .is_match(&ascii_lowercase)
            {
                this_default = ascii_lowercase
            }
        }
        mapping.insert(k.clone(), this_default);
    }
    Ok(mapping)
}

fn warp_backend<'a>(mapping: &'a Map<String>, option: &Map<String>) -> &'a str {
    if mapping["frame_warp"] == "on" {
        "native"
    } else if option.contains_key("frame_warp") {
        "off"
    } else if mapping["reflex2"] == "on" {
        "native"
    } else {
        &mapping["reflex2"]
    }
}

fn live_xess(xess: bool, warp: &str, environment: &Map<String>) -> bool {
    xess && environment.get("VELO_XESS_FG").map_or_else(
        || {
            !environment
                .get("VELO_FRAME_WARP")
                .map_or_else(|| warp != "off", |value| v06::warp_enabled(value))
        },
        |v| matches!(v.trim(), "2" | "3" | "4"),
    )
}

/// Populate all hardware, install, display, and runtime facts for conflict solving & UI inspection.
pub fn build_facts(
    root: &Path,
    gpu: &discover::Hardware,
    monitor_sel: &str,
    xefg: bool,
    mfg_verified: bool,
    mfg_installed: bool,
) -> Map<Value> {
    let mut known_facts = Map::new();
    let is_rtx50 = v06::rtx50(gpu);
    let vendor = gpu.vendor_name();
    let arch = gpu.arch_name();
    let vram = gpu.dedicated_mib.unwrap_or(0) as u64;
    let sr_folder = root.join("bin/shader-replace");
    let sr_installed = holds_dxil(&sr_folder);
    let sl_installed = streamline_ready(root);
    let xess_installed = xess_ready(root);
    let dlss_nr_installed = dlss_nr_ready(root, "auto", gpu);
    let header_capable = gpu.selected_hdr_capable(monitor_sel).unwrap_or(false);

    known_facts.insert("rtx50".into(), is_rtx50.into());
    known_facts.insert("unlock_verified".into(), mfg_verified.into());
    known_facts.insert("xefg".into(), xefg.into());
    if let Some(hz) = gpu.selected_refresh(monitor_sel) {
        known_facts.insert("hz".into(), hz.into());
    }
    known_facts.insert("vram_mib".into(), vram.into());
    known_facts.insert("gpu_vendor".into(), vendor.into());
    known_facts.insert("gpu_arch".into(), arch.into());
    if let Some(drv) = &gpu.driver_version {
        known_facts.insert("driver_version".into(), drv.clone().into());
    }
    known_facts.insert("streamline_installed".into(), sl_installed.into());
    known_facts.insert("xess_installed".into(), xess_installed.into());
    known_facts.insert("dlss_nr_installed".into(), dlss_nr_installed.into());
    known_facts.insert("mfg_unlocker_installed".into(), mfg_installed.into());
    known_facts.insert("shader_replace_installed".into(), sr_installed.into());
    known_facts.insert("hdr_capable".into(), header_capable.into());
    known_facts.insert("ram_mib".into(), gpu.ram_mib.into());
    if let Some(pf) = gpu.pagefile_mib {
        known_facts.insert("pagefile_mib".into(), pf.into());
    }
    if let Some(hags) = gpu.hags_enabled {
        known_facts.insert("hags_enabled".into(), hags.into());
    }
    known_facts
}

fn facts(
    root: &Path,
    gpu: &discover::Hardware,
    monitor_sel: &str,
    xefg: bool,
    mfg: &v06::Mfg,
) -> Map<Value> {
    build_facts(root, gpu, monitor_sel, xefg, mfg.verified, mfg.installed)
}

fn is_skodar_selected(game: &Map<String>, environment: &Map<String>) -> bool {
    environment
        .get("VELO_FRAME_GENERATOR")
        .map(String::as_str)
        .filter(|item| !item.trim().is_empty())
        .or_else(|| game.get("frame_generator").map(String::as_str))
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("skodar"))
}

pub fn preview(
    root: &Path,
    legacy: &Legacy,
    option: &Map<String>,
    game: &Map<String>,
    env: &Map<String>,
    gpu: &discover::Hardware,
) -> Result<(Preview, Option<&'static str>)> {
    let validated_result = validated(legacy, option)?;
    let skodar = is_skodar_selected(game, env);
    let warp_on = warp_backend(&validated_result, option) != "off"
        || env
            .get("VELO_FRAME_WARP")
            .is_some_and(|value| v06::warp_enabled(value));
    let mfg = v06::Mfg::detect_with_context(
        root,
        &validated_result["mfg_unlocker"],
        env,
        &Host {
            gpu: gpu.clone(),
            ..Host::environment()
        },
        skodar,
        warp_on,
    );
    let xess = validated_result["xess_fg"] != "off" && xess_ready(root);
    let monitor_sel = option
        .get("monitor")
        .map(String::as_str)
        .unwrap_or("primary");
    let known_facts = facts(
        root,
        gpu,
        monitor_sel,
        live_xess(xess, warp_backend(&validated_result, option), env),
        &mfg,
    );
    let (preview, _) = solve(legacy, &validated_result, game, env, &known_facts)?;
    let notice = if preview
        .findings
        .iter()
        .any(|finding| finding == "fg.unlock")
    {
        Some(if known_facts["rtx50"] == true {
            "RTX 50 cards have built-in multi frame generation. Turn off MFG Unlocker."
        } else {
            "MFG Unlocker needs an installed DLL. Check the path or turn it off."
        })
    } else if mfg.dual {
        Some(v06::DUAL_WARNING)
    } else {
        None
    };
    Ok((preview, notice))
}

fn solve(
    legacy: &Legacy,
    this_map: &Map<String>,
    game: &Map<String>,
    environment: &Map<String>,
    known_facts: &Map<Value>,
) -> Result<(Preview, Vec<String>)> {
    let mut warnings = vec![];
    let mut layers = Layers::default();
    for setting in &legacy.catalog.settings {
        let source = if setting.owner == "game" {
            game
        } else {
            this_map
        };
        if let Some(v) = source.get(&setting.key) {
            let v = Value::String(v.to_ascii_lowercase());
            if setting.domain.accepts(&v) {
                layers.owner.insert(setting.key.clone(), v);
            } else if setting.key == "frame_rate" {
                ensure!(custom_rate(v.as_str().unwrap()), "invalid frame_rate")
            }
        }
        if let Some(v) = setting
            .env
            .as_ref()
            .and_then(|this_environment| environment.get(this_environment))
        {
            let stored = match (setting.key.as_str(), v.as_str()) {
                ("streamline", "native") => "off",
                ("streamline", "streamline") => "on",
                (_, "1") if setting.codec == "one_zero" => "on",
                (_, "0") if setting.codec == "one_zero" => "off",
                _ => v,
            };
            let value = Value::String(stored.to_ascii_lowercase());
            if setting.domain.accepts(&value) {
                layers.env_ini.insert(setting.key.clone(), value);
            }
        }
    }
    // Filter extended v0.7 metadata facts to those declared in the catalog schema
    // before passing into the strict v0.6 conflict resolver.
    let catalog_facts: Map<Value> = known_facts
        .iter()
        .filter(|(k, _)| legacy.catalog.facts.contains_key(*k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    // Note: Do NOT suppress `fg.warp` by forcibly overwriting `streamline = off` before solve()!
    // Expose the real conflict whenever Frame Warp + Streamline/FG is active.
    let resolved = resolve(&legacy.catalog, &layers, &catalog_facts)?;
    let mut rules = legacy.rules.clone();
    if !catalog_facts.contains_key("supported") && !catalog_facts.contains_key("max_multiplier") {
        rules.rules.retain(|rule| rule.id != "fg.hardware");
        if matches!(
            resolved.effective["frame_generation"].as_str(),
            Some("2x" | "3x" | "4x" | "5x" | "6x")
        ) {
            warnings.push("fg.hardware unknown".into())
        }
    }
    let preview = solve_mode(
        &legacy.catalog,
        &rules,
        &resolved.effective,
        &catalog_facts,
        &resolved.pins,
        true,
    )?;
    Ok((preview, warnings))
}

pub(crate) const SHADER_REPLACE: &str = "VELO_SHADER_REPLACE";

pub(crate) fn shader_overrides(
    root: &Path,
    options: &Map<String>,
    environment: &Map<String>,
    output: &mut Map<String>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    if environment.contains_key(SHADER_REPLACE) || output.contains_key(SHADER_REPLACE) {
        return Ok(());
    }
    let alt = options
        .get("shadow_forms")
        .is_some_and(|option| option.eq_ignore_ascii_case("alt"));
    let chosen_mode = options
        .get("shader_replace")
        .map(|option| option.trim().to_ascii_lowercase());
    let mut value = String::from("off");
    if alt {
        let candidate = inside(root, Path::new("bin/shader-replace-alt"))?;
        if candidate.is_dir() {
            value = candidate.to_string_lossy().into_owned();
        } else {
            warnings.push(format!(
                "shadow_forms = alt: no {}; translated shaders are used",
                candidate.display()
            ));
        }
    } else if chosen_mode.as_deref() != Some("off") {
        let candidate = inside(root, Path::new("bin/shader-replace"))?;
        let usable = if chosen_mode.as_deref() == Some("on") {
            candidate.is_dir()
        } else {
            holds_dxil(&candidate)
        };
        if usable {
            value = candidate.to_string_lossy().into_owned();
        }
    }
    output.insert(SHADER_REPLACE.into(), value);
    Ok(())
}

pub(crate) fn holds_dxil(folder: &Path) -> bool {
    fs::read_dir(folder).is_ok_and(|entries| {
        entries.flatten().any(|item| {
            item.file_type().is_ok_and(|value| value.is_file())
                && item
                    .path()
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("dxil"))
        })
    })
}

// ---------------------------------------------------------------------------
// Smart Guardrails & Auto-Fix API (v0.7.0 `velo.toml`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardrailSeverity {
    Info,
    Warning,
    Conflict,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuardrailFixAction {
    Pipeline(FixPatch),
    SetMovies(String),
    SetShaderReplace(String),
    DisableTreeTessellation,
    DisableRtGiUltra,
    ModConflictFix(ConflictFix),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardrailFix {
    pub label: String,
    pub action: GuardrailFixAction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Guardrail {
    pub id: String,
    pub severity: GuardrailSeverity,
    pub title: String,
    pub detail: String,
    pub fixes: Vec<GuardrailFix>,
}

pub fn apply_guardrail_fix(config: &mut VeloConfig, action: &GuardrailFixAction) {
    match action {
        GuardrailFixAction::Pipeline(patch) => pipeline::apply_pipeline_fix(config, *patch),
        GuardrailFixAction::SetMovies(set_movies) => {
            config.graphics.movies = set_movies.clone();
        }
        GuardrailFixAction::SetShaderReplace(set_shader_replace) => {
            config.graphics.shader_replace = set_shader_replace.clone();
        }
        GuardrailFixAction::DisableTreeTessellation => {
            config.graphics.tree_tessellation_enabled = false;
        }
        GuardrailFixAction::DisableRtGiUltra => {
            config.graphics.rt_gi_ultra = false;
        }
        GuardrailFixAction::ModConflictFix(_) => {}
    }
}

/// Apply either a config guardrail fix or a filesystem-backed mod conflict auto-fix.
pub fn apply_guardrail_fix_with_root(
    root: &Path,
    config: &mut VeloConfig,
    action: &GuardrailFixAction,
) -> Result<Option<String>> {
    match action {
        GuardrailFixAction::ModConflictFix(fix) => {
            let synthetic = ModConflict {
                id: String::new(),
                kind: ConflictKind::DualCopy,
                severity: ConflictSeverity::Warning,
                title: String::new(),
                detail: String::new(),
                fix_label: None,
                fix: Some(fix.clone()),
                related_mod_id: None,
            };
            let note = inventory::resolve_conflict(root, &synthetic, config)?;
            Ok(Some(note))
        }
        another => {
            apply_guardrail_fix(config, another);
            Ok(None)
        }
    }
}

/// Check the shared engine pipeline and launcher-specific installation issues.
pub fn evaluate_guardrails(
    root: &Path,
    config: &VeloConfig,
    hardware: &discover::Hardware,
) -> Vec<Guardrail> {
    guardrails_for_pipeline(
        root,
        config,
        hardware,
        &effective_pipeline(root, config, hardware),
    )
}

pub fn guardrails_for_pipeline(
    root: &Path,
    config: &VeloConfig,
    hardware: &discover::Hardware,
    effective: &EffectivePipeline,
) -> Vec<Guardrail> {
    let mut output = pipeline::pipeline_guardrails(effective, config);

    if config.graphics.rt_gi_ultra
        && let Some(vram) = hardware.dedicated_mib.filter(|vram| *vram < 12288)
    {
        output.push(Guardrail {
            id: "rt_gi_ultra".into(),
            severity: GuardrailSeverity::Warning,
            title: "Ultra RT GI may exceed GPU VRAM".into(),
            detail: format!("Detected {vram} MiB VRAM. Ultra RT GI can add significant VRAM use."),
            fixes: vec![GuardrailFix {
                label: "Turn off Ultra RT GI".into(),
                action: GuardrailFixAction::DisableRtGiUltra,
            }],
        });
    }

    // movies = off warning (breaks in-game TVs)
    if config.graphics.movies == "off" {
        output.push(Guardrail {
            id: "movies.off".into(),
            severity: GuardrailSeverity::Warning,
            title: "Movies = Off breaks in-game TVs".into(),
            detail: "Turning off all movies causes black or silent in-game television screens. Use 'intro' to skip only startup logos.".into(),
            fixes: vec![GuardrailFix {
                label: "Set Movies to Skip Intro Only".into(),
                action: GuardrailFixAction::SetMovies("intro".into()),
            }],
        });
    }

    // 6. shader_replace = on with missing/empty bin/shader-replace
    if config.graphics.shader_replace == "on" && !holds_dxil(&root.join("bin/shader-replace")) {
        output.push(Guardrail {
            id: "shader_replace.missing".into(),
            severity: GuardrailSeverity::Warning,
            title: "Shader Replace is On but bin/shader-replace is empty or missing".into(),
            detail: "No .dxil files were found in bin/shader-replace. Switch to Auto to use translated shaders cleanly.".into(),
            fixes: vec![GuardrailFix {
                label: "Set Shader Replace to Auto".into(),
                action: GuardrailFixAction::SetShaderReplace("auto".into()),
            }],
        });
    }

    // 8. tree_tessellation_enabled carryover warning
    if config.graphics.tree_tessellation_enabled {
        output.push(Guardrail {
            id: "graphics.tree_tessellation".into(),
            severity: GuardrailSeverity::Warning,
            title: "Tree Tessellation is enabled".into(),
            detail: "Tree Tessellation causes severe GPU overhead on foliage and is disabled by default in v0.7.0.".into(),
            fixes: vec![GuardrailFix {
                label: "Disable Tree Tessellation".into(),
                action: GuardrailFixAction::DisableTreeTessellation,
            }],
        });
    }

    // 10. Live mod & proxy conflict guardrails
    if !config.mods.clean_launch {
        let mod_inv = inventory::scan(root, config, None);
        for c in mod_inv.conflicts {
            if matches!(
                c.kind,
                crate::mods::ConflictKind::ViseMnkCollision
                    | crate::mods::ConflictKind::ExternalViceHook
                    | crate::mods::ConflictKind::DuplicatePlugin
                    | crate::mods::ConflictKind::ProxySlotConflict
                    | crate::mods::ConflictKind::ForeignXinput
                    | crate::mods::ConflictKind::DualCopy
            ) {
                let severity = match c.severity {
                    ConflictSeverity::Error => GuardrailSeverity::Conflict,
                    ConflictSeverity::Warning => GuardrailSeverity::Warning,
                    ConflictSeverity::Info => GuardrailSeverity::Info,
                };
                let fixes = match (c.fix_label, c.fix) {
                    (Some(label), Some(fix)) => vec![GuardrailFix {
                        label,
                        action: GuardrailFixAction::ModConflictFix(fix),
                    }],
                    _ => Vec::new(),
                };
                output.push(Guardrail {
                    id: c.id,
                    severity,
                    title: c.title,
                    detail: c.detail,
                    fixes,
                });
            }
        }
    }

    output
}

pub const OWNED_OVERRIDE: &str = "VELO_OWNED";

fn addon_ids(contents: &str) -> impl Iterator<Item = String> + '_ {
    contents
        .split(',')
        .map(|identifier| identifier.trim().to_ascii_uppercase())
        .filter(|identifier| !identifier.is_empty() && identifier != "NONE")
}

pub fn grant_addons(config: &mut VeloConfig, contents: &str) {
    for identifier in addon_ids(contents) {
        if identifier == ADDON_ULTIMATE_EDITION {
            config.addons.ultimate_edition = true;
        } else if identifier == ADDON_VICE_CITY_PACK {
            config.addons.vice_city_pack = true;
        } else if !config.addons.extra_ids.contains(&identifier) {
            config.addons.extra_ids.push(identifier);
        }
    }
}

fn names_owned_override(lookup_key: &str) -> bool {
    lookup_key.trim().eq_ignore_ascii_case(OWNED_OVERRIDE)
}

pub fn owned_override(config: &VeloConfig) -> Option<&str> {
    config
        .overrides
        .iter()
        .filter(|(lookup_key, _)| names_owned_override(lookup_key))
        .last()
        .map(|(_, list)| list.as_str())
}

pub fn addon_owned(config: &VeloConfig, addon: &str) -> bool {
    match owned_override(config) {
        Some(list) => addon_ids(list).any(|identifier| identifier == addon),
        None => config
            .owned_addon_ids()
            .iter()
            .any(|identifier| identifier == addon),
    }
}

pub fn canonicalize_addons(config: &mut VeloConfig) {
    for listed in mem::take(&mut config.addons.extra_ids) {
        grant_addons(config, &listed);
    }
}

pub fn reconcile_addons(config: &mut VeloConfig) {
    canonicalize_addons(config);
    let Some(list) = owned_override(config).map(str::to_owned) else {
        return;
    };
    config.addons.ultimate_edition = false;
    config.addons.vice_city_pack = false;
    grant_addons(config, &list);
    config
        .overrides
        .retain(|lookup_key, _| !names_owned_override(lookup_key));
}

// ---------------------------------------------------------------------------
// Dynamic Cache Path Resolution, Migration, Clear & Move
// ---------------------------------------------------------------------------

pub fn resolved_cache_dir(
    root: &Path,
    config: &VeloConfig,
    local_app_data: Option<&Path>,
) -> PathBuf {
    if !config.meta.cache_dir.trim().is_empty() {
        return PathBuf::from(config.meta.cache_dir.trim());
    }
    if let Some(ovr) = config
        .overrides
        .get("VELO_CACHE_DIR")
        .filter(|item| !item.trim().is_empty())
    {
        return PathBuf::from(ovr.trim());
    }
    managed_cache_dir(root, config, local_app_data)
}

fn managed_cache_dir(root: &Path, config: &VeloConfig, local_app_data: Option<&Path>) -> PathBuf {
    let slot = config.meta.cache_slot.trim();
    if valid_cache_epoch(slot) {
        let name = format!("cache-{slot}");
        return match local_app_data.filter(|this_local_app_data| this_local_app_data.is_absolute())
        {
            Some(local) => local.join("velo").join(name),
            None => root.join(name),
        };
    }
    if let Some(local) =
        local_app_data.filter(|this_local_app_data| this_local_app_data.is_absolute())
    {
        let v07 = local.join("velo/cache-v07");
        if v06::has_pack(&v07, true) {
            return v07;
        }
        // Automatic discovery/reuse of populated v06 cache packs when v07 is not yet populated
        for legacy_folder in [
            local.join("velo/cache-v06"),
            local.join("velo-epoch3-frontier/cache-v06"),
            root.join("cache-v07"),
            root.join("cache-v06"),
        ] {
            if v06::has_pack(&legacy_folder, true) {
                return legacy_folder;
            }
        }
        return v07;
    }
    let local_v07 = root.join("cache-v07");
    if v06::has_pack(&local_v07, true) {
        return local_v07;
    }
    let local_v06 = root.join("cache-v06");
    if v06::has_pack(&local_v06, true) {
        return local_v06;
    }
    local_v07
}

pub const DEFAULT_CACHE_EPOCH: &str = "v070";

pub fn valid_cache_epoch(epoch: &str) -> bool {
    (1..=32).contains(&epoch.len())
        && epoch.as_bytes()[0].is_ascii_alphanumeric()
        && !epoch.ends_with('.')
        && epoch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

#[derive(Clone, Copy, Debug)]
pub struct ReleaseShaders<'a> {
    pub version: &'a str,
    pub cache_epoch: Option<&'a str>,
    pub shader_hash: Option<&'a str>,
}

impl<'a> ReleaseShaders<'a> {
    pub fn of(release: &'a discover::Release) -> Self {
        let version_details = release.version_info.as_ref();
        Self {
            version: &release.version,
            cache_epoch: version_details.and_then(|details| details.cache_epoch.as_deref()),
            shader_hash: version_details.and_then(|details| details.shader_hash.as_deref()),
        }
    }

    pub fn epoch(&self) -> &'a str {
        self.cache_epoch
            .map(str::trim)
            .filter(|item| valid_cache_epoch(item))
            .unwrap_or(DEFAULT_CACHE_EPOCH)
    }

    fn hash(&self) -> &'a str {
        self.shader_hash.map(str::trim).unwrap_or_default()
    }

    pub fn acknowledge(&self, config: &mut VeloConfig) {
        config.meta.cache_epoch = self.epoch().into();
        config.meta.shader_hash = self.hash().into();
        config.meta.last_version = self.version.into();
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct CacheReconcile {
    pub changed: bool,
    pub notice: Option<String>,
    pub carry: Option<CatalogCarry>,
}

fn cleanable_cache(root: &Path, local_app_data: Option<&Path>, folder: &Path) -> bool {
    let named = folder
        .file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|value| {
            value
                .strip_prefix("cache-")
                .is_some_and(|slot| valid_cache_epoch(slot) && !slot.eq_ignore_ascii_case("v06"))
        });
    let managed = local_app_data
        .filter(|this_local_app_data| this_local_app_data.is_absolute())
        .map(|local| local.join("velo"));
    named
        && folder
            .parent()
            .is_some_and(|parent| parent == root || managed.as_deref() == Some(parent))
}

fn legacy_cache(root: &Path, local_app_data: Option<&Path>, folder: &Path) -> bool {
    folder == root.join("cache-v06")
        || local_app_data
            .filter(|this_local_app_data| this_local_app_data.is_absolute())
            .is_some_and(|local| {
                ["velo/cache-v06", "velo-epoch3-frontier/cache-v06"]
                    .into_iter()
                    .any(|legacy| folder == local.join(legacy))
            })
}

fn carry_source(root: &Path, local_app_data: Option<&Path>, folder: &Path) -> bool {
    folder.is_absolute()
        && (cleanable_cache(root, local_app_data, folder)
            || legacy_cache(root, local_app_data, folder))
}

pub fn old_cache_dir(
    root: &Path,
    config: &VeloConfig,
    local_app_data: Option<&Path>,
) -> Option<PathBuf> {
    let path_buffer = PathBuf::from(config.meta.old_cache_dir.trim());
    (path_buffer.is_absolute()
        && cleanable_cache(root, local_app_data, &path_buffer)
        && path_buffer != resolved_cache_dir(root, config, local_app_data))
    .then_some(path_buffer)
}

pub fn remove_old_cache(file_path: &Path) -> Result<u64> {
    let raw_bytes = clear_cache(file_path)?;
    if file_path.try_exists()? {
        fs::remove_dir(file_path)?;
    }
    Ok(raw_bytes)
}

fn custom_cache(config: &VeloConfig) -> bool {
    !config.meta.cache_dir.trim().is_empty()
        || config
            .overrides
            .get("VELO_CACHE_DIR")
            .is_some_and(|value| !value.trim().is_empty())
}

pub fn reconcile_cache_epoch(
    root: &Path,
    config: &mut VeloConfig,
    release: ReleaseShaders,
    local_app_data: Option<&Path>,
) -> CacheReconcile {
    let mut outcome = rotate_cache_slot(root, config, release, local_app_data);
    outcome.carry = outcome
        .carry
        .or_else(|| CatalogCarry::pending(root, config, local_app_data));
    outcome
}

fn rotate_cache_slot(
    root: &Path,
    config: &mut VeloConfig,
    release: ReleaseShaders,
    local_app_data: Option<&Path>,
) -> CacheReconcile {
    let epoch = release.epoch();
    let recorded = config.meta.cache_epoch.trim().to_owned();
    if recorded.is_empty() || config.meta.last_version.trim().is_empty() {
        release.acknowledge(config);
        return CacheReconcile {
            changed: true,
            ..Default::default()
        };
    }
    let bumped = config.meta.last_version != release.version;
    let same_hash = !release.hash().is_empty()
        && release
            .hash()
            .eq_ignore_ascii_case(config.meta.shader_hash.trim());
    if recorded == epoch || same_hash {
        if bumped {
            return CacheReconcile {
                notice: Some(format!(
                    "Updated to {} — saves, settings, and shader cache kept (no recompile needed).",
                    release.version
                )),
                ..Default::default()
            };
        }
        let earlier = config.meta.clone();
        release.acknowledge(config);
        return CacheReconcile {
            changed: config.meta != earlier,
            ..Default::default()
        };
    }
    let custom = custom_cache(config);
    let mut modified = false;
    let mut carry = None;
    if config.meta.cache_slot != epoch {
        let previous = managed_cache_dir(root, config, local_app_data);
        config.meta.cache_slot = epoch.into();
        if !custom {
            carry =
                CatalogCarry::between(&previous, &managed_cache_dir(root, config, local_app_data));
        }
        if carry_source(root, local_app_data, &previous)
            && previous.is_dir()
            && let Some(contents) = previous.to_str()
        {
            config.meta.old_cache_dir = contents.into();
        }
        modified = true;
    }
    let notice = if custom {
        format!(
            "New shader version ({epoch}) — custom shader cache folder kept; shaders recompile on next launch."
        )
    } else if old_cache_dir(root, config, local_app_data).is_some() {
        format!(
            "New shader version ({epoch}) — started a fresh shader cache; old cache can be cleaned up in Tools."
        )
    } else {
        format!("New shader version ({epoch}) — started a fresh shader cache.")
    };
    CacheReconcile {
        changed: modified,
        notice: Some(notice),
        carry,
    }
}

const PIPELINE_CATALOG_DIR: &str = "pipelines";
const PIPELINE_CATALOG: [&str; 2] = ["created-pipelines.bin", "created-shaders.bin"];
const CARRY_SUFFIX: &str = ".carrying";
const SLOT_WAIT: Duration = Duration::from_secs(120);
const COPY_LIMIT: Duration = Duration::from_secs(60);
const STOP_WAIT: Duration = Duration::from_secs(2);
const RETRY_PAUSE: Duration = Duration::from_millis(20);
static CARRY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub struct SlotLock {
    _held: fs::File,
}

impl SlotLock {
    fn open(slot: &Path) -> Result<fs::File> {
        ensure_safe_managed_cache(slot)?;
        let file_path = slot_lock_path(slot)?;
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent)?;
        }
        no_link(&file_path)?;
        Ok(fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(file_path)?)
    }

    fn claim(slot: &Path, until: Instant, current_state: &CarryState) -> Result<Self> {
        let lock = Self::open(slot)?;
        loop {
            match lock.try_lock() {
                Ok(()) => {
                    current_state.live()?;
                    return Ok(Self { _held: lock });
                }
                Err(fs::TryLockError::Error(error)) => return Err(error.into()),
                Err(fs::TryLockError::WouldBlock)
                    if Instant::now() < until && current_state.live().is_ok() =>
                {
                    thread::sleep(RETRY_PAUSE)
                }
                Err(fs::TryLockError::WouldBlock) => {
                    anyhow::bail!("another launcher is using this shader cache")
                }
            }
        }
    }
}

fn slot_lock_path(slot: &Path) -> Result<PathBuf> {
    let name = slot
        .file_name()
        .and_then(|name| name.to_str())
        .context("Shader cache folder has no name")?;
    Ok(slot.with_file_name(format!(".{name}.catalog.lock")))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogCarry {
    from: PathBuf,
    into: PathBuf,
}

impl CatalogCarry {
    fn between(file_path: &Path, into: &Path) -> Option<Self> {
        (file_path != into).then(|| Self {
            from: file_path.into(),
            into: into.into(),
        })
    }

    pub fn pending(
        root: &Path,
        config: &VeloConfig,
        local_app_data: Option<&Path>,
    ) -> Option<Self> {
        let path_buffer = PathBuf::from(config.meta.old_cache_dir.trim());
        if custom_cache(config) || !carry_source(root, local_app_data, &path_buffer) {
            return None;
        }
        Self::between(
            &path_buffer,
            &managed_cache_dir(root, config, local_app_data),
        )
    }

    fn missing(&self) -> Vec<(&'static str, PathBuf, PathBuf)> {
        let origin = self.from.join(PIPELINE_CATALOG_DIR);
        let into = self.into.join(PIPELINE_CATALOG_DIR);
        PIPELINE_CATALOG
            .into_iter()
            .map(|name| (name, origin.join(name), into.join(name)))
            .filter(|(_, source, target)| {
                fs::symlink_metadata(source).is_ok_and(|located| located.is_file())
                    && fs::symlink_metadata(target).is_err()
            })
            .collect()
    }

    pub fn start(self) -> Result<CarryJob> {
        let slot = self.into.clone();
        let planned = self.clone();
        CarryJob::spawn(
            slot,
            Duration::ZERO,
            COPY_LIMIT,
            move || !planned.missing().is_empty(),
            move |current_state| self.copy_missing(current_state),
        )
    }

    fn copy_missing(&self, current_state: &CarryState) -> Result<()> {
        if self.missing().is_empty() {
            return Ok(());
        }
        let origin = self.from.join(PIPELINE_CATALOG_DIR);
        let into = self.into.join(PIPELINE_CATALOG_DIR);
        ensure_safe_managed_cache(&self.from)?;
        ensure_safe_managed_cache(&self.into)?;
        no_link(&origin)?;
        no_link(&into)?;
        for name in PIPELINE_CATALOG {
            no_link(&origin.join(name))?;
        }
        current_state.live()?;
        remove_stale_partials(&into);
        let missing = self.missing();
        for (_, source, _) in &missing {
            current_state
                .total
                .fetch_add(fs::metadata(source)?.len(), Ordering::Relaxed);
        }
        for (name, source, target) in missing {
            fs::create_dir_all(&into)?;
            let partial = next_partial(&into, name);
            stage_catalog_file(&source, &partial, current_state)
                .and_then(|()| current_state.publish(&partial, &target))
                .with_context(|| format!("copying {name}"))?;
        }
        Ok(())
    }
}

#[derive(Debug)]
struct CarryState {
    done: AtomicU64,
    total: AtomicU64,
    cancelled: AtomicBool,
    deadline: Instant,
}

impl CarryState {
    fn until(deadline: Instant) -> Self {
        Self {
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
            deadline,
        }
    }

    fn percent(&self) -> Option<u8> {
        let total = self.total.load(Ordering::Relaxed);
        let finished = self.done.load(Ordering::Relaxed).min(total);
        (total > 0).then(|| (finished.saturating_mul(100) / total) as u8)
    }

    fn live(&self) -> Result<()> {
        ensure!(
            !self.cancelled.load(Ordering::SeqCst),
            "the pipeline catalog copy was cancelled"
        );
        ensure!(
            Instant::now() < self.deadline,
            "the pipeline catalog copy did not finish in time"
        );
        Ok(())
    }

    fn publish(&self, partial: &Path, target: &Path) -> Result<bool> {
        let linked = self.live().map(|()| fs::hard_link(partial, target));
        let _ = fs::remove_file(partial);
        match linked? {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

#[derive(Debug)]
pub struct CarryJob {
    state: Arc<CarryState>,
    worker: JoinHandle<Result<LaunchClaim>>,
}

impl CarryJob {
    fn spawn(
        slot: PathBuf,
        lock_wait: Duration,
        limit: Duration,
        needs_slot: impl FnOnce() -> bool + Send + 'static,
        workload: impl FnOnce(&CarryState) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let begin = Instant::now();
        let current_state = Arc::new(CarryState::until(begin + limit));
        let shared = current_state.clone();
        let worker_thread = Builder::new().spawn(move || {
            if !needs_slot() || ensure_safe_managed_cache(&slot).is_err() {
                return Ok(LaunchClaim {
                    _slot: None,
                    carried: Ok(()),
                });
            }
            let retained = SlotLock::claim(&slot, begin + lock_wait, &shared)?;
            Ok(LaunchClaim {
                _slot: Some(retained),
                carried: workload(&shared),
            })
        })?;
        Ok(Self {
            state: current_state,
            worker: worker_thread,
        })
    }

    fn hand_off(self, until: Instant) -> Result<LaunchClaim> {
        let current_state = self.state.clone();
        match self.wait_until(until) {
            Ok(Ok(late)) if current_state.live().is_err() => {
                drop(late);
                anyhow::bail!("the shader cache did not respond in time")
            }
            Ok(claim) => claim,
            Err(stalled) => {
                stalled.cancel();
                anyhow::bail!("the shader cache did not respond in time")
            }
        }
    }

    pub fn percent(&self) -> Option<u8> {
        self.state.percent()
    }

    fn cancel(&self) {
        self.state.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn poll(self) -> Result<Result<LaunchClaim>, Self> {
        if !self.worker.is_finished() {
            return Err(self);
        }
        Ok(self.worker.join().unwrap_or_else(|_| {
            Err(anyhow::anyhow!(
                "the pipeline catalog copy stopped unexpectedly"
            ))
        }))
    }

    pub fn stop(self) -> Result<Result<LaunchClaim>, Self> {
        self.cancel();
        self.wait_until(Instant::now() + STOP_WAIT)
    }

    fn wait_until(self, until: Instant) -> Result<Result<LaunchClaim>, Self> {
        let mut task = self;
        loop {
            task = match task.poll() {
                Err(task) if Instant::now() < until => task,
                outcome => return outcome,
            };
            thread::sleep(RETRY_PAUSE);
        }
    }
}

#[cfg(any(test, debug_assertions))]
impl CarryJob {
    #[doc(hidden)]
    pub fn stalled(
        carry: CatalogCarry,
        limit: Duration,
    ) -> Result<(Self, std::sync::mpsc::Sender<()>)> {
        let (holding, held_slot) = std::sync::mpsc::channel();
        let (resume, stalled) = std::sync::mpsc::channel::<()>();
        let task = Self::spawn(
            carry.into.clone(),
            Duration::ZERO,
            limit,
            || true,
            move |current_state| {
                let _ = holding.send(());
                let _ = stalled.recv();
                carry.copy_missing(current_state)
            },
        )?;
        held_slot.recv_timeout(Duration::from_secs(30))?;
        Ok((task, resume))
    }
}

#[derive(Debug)]
pub struct LaunchSlot {
    dir: PathBuf,
    carry: Option<CatalogCarry>,
}

#[derive(Debug)]
pub struct LaunchClaim {
    _slot: Option<SlotLock>,
    pub carried: Result<()>,
}

impl LaunchSlot {
    pub fn of(
        root: &Path,
        config: &VeloConfig,
        local_app_data: Option<&Path>,
        carry: Option<CatalogCarry>,
    ) -> Option<Self> {
        (!custom_cache(config)).then(|| Self {
            dir: managed_cache_dir(root, config, local_app_data),
            carry,
        })
    }

    pub fn claim(self) -> Result<LaunchClaim> {
        self.claim_within(SLOT_WAIT)
    }

    fn claim_within(self, wait: Duration) -> Result<LaunchClaim> {
        let carry = self.carry;
        CarryJob::spawn(
            self.dir,
            wait,
            wait,
            || true,
            move |current_state| carry.map_or(Ok(()), |carry| carry.copy_missing(current_state)),
        )?
        .hand_off(Instant::now() + wait + STOP_WAIT)
    }
}

fn partial_name(name: &str, process: u32, sequence: u64) -> String {
    format!("{name}.pid-{process}.seq-{sequence}{CARRY_SUFFIX}")
}

fn is_partial(file_name: &str) -> bool {
    let numbered = |contents: &str, label: &str| {
        contents.strip_prefix(label).is_some_and(|digits| {
            !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
    };
    PIPELINE_CATALOG.iter().any(|name| {
        file_name
            .strip_prefix(name)
            .and_then(|remainder| remainder.strip_suffix(CARRY_SUFFIX))
            .and_then(|remainder| remainder.strip_prefix('.'))
            .and_then(|remainder| remainder.split_once('.'))
            .is_some_and(|(process, sequence)| {
                numbered(process, "pid-") && numbered(sequence, "seq-")
            })
    })
}

fn remove_stale_partials(catalog: &Path) {
    let Ok(entries) = fs::read_dir(catalog) else {
        return;
    };
    for record in entries.flatten() {
        if record.file_name().to_str().is_some_and(is_partial)
            && record.file_type().is_ok_and(|category| category.is_file())
        {
            let _ = fs::remove_file(record.path());
        }
    }
}

fn next_partial(into: &Path, name: &str) -> PathBuf {
    let sequence = CARRY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    into.join(partial_name(name, process::id(), sequence))
}

fn stage_catalog_file(source: &Path, partial: &Path, current_state: &CarryState) -> Result<()> {
    current_state.live()?;
    let mut reader = fs::File::open(source)?;
    let mut writer = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(partial)?;
    let copied = (|| -> Result<()> {
        let mut chunk = vec![0u8; 1 << 20];
        loop {
            current_state.live()?;
            let read = reader.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            writer.write_all(&chunk[..read])?;
            current_state.done.fetch_add(read as u64, Ordering::Relaxed);
        }
        Ok(writer.sync_all()?)
    })();
    drop(writer);
    if copied.is_err() {
        let _ = fs::remove_file(partial);
    }
    copied
}

fn ensure_safe_managed_cache(file_path: &Path) -> Result<()> {
    // Never touch a bare "cache" directory or any symlink/reparse point.
    clean(file_path)?;
    ensure!(file_path.is_absolute(), "Cache path must be absolute");
    Ok(())
}

fn dir_size_and_clear(folder: &Path, delete: bool) -> Result<u64> {
    if !folder.try_exists()? {
        return Ok(0);
    }
    ensure_safe_managed_cache(folder)?;
    let mut total = 0u64;
    for record in fs::read_dir(folder)? {
        let record = record?;
        let path_result = record.path();
        no_link(&path_result)?;
        let ft = record.file_type()?;
        if ft.is_dir() {
            total = total.saturating_add(dir_size_and_clear(&path_result, delete)?);
            if delete {
                let _ = fs::remove_dir(&path_result);
            }
        } else if ft.is_file() {
            total = total.saturating_add(record.metadata()?.len());
            if delete {
                fs::remove_file(&path_result)?;
            }
        }
    }
    Ok(total)
}

pub fn clear_cache(cache_folder: &Path) -> Result<u64> {
    ensure_safe_managed_cache(cache_folder)?;
    dir_size_and_clear(cache_folder, true)
}

fn copy_dir_recursive(source: &Path, target: &Path) -> Result<u64> {
    ensure_safe_managed_cache(source)?;
    ensure_safe_managed_cache(target)?;
    fs::create_dir_all(target)?;
    let mut raw_bytes = 0u64;
    for record in fs::read_dir(source)? {
        let record = record?;
        let sp = record.path();
        no_link(&sp)?;
        let dp = target.join(record.file_name());
        let ft = record.file_type()?;
        if ft.is_dir() {
            raw_bytes = raw_bytes.saturating_add(copy_dir_recursive(&sp, &dp)?);
        } else if ft.is_file() {
            fs::copy(&sp, &dp)?;
            let size = fs::metadata(&dp)?.len();
            ensure!(size == record.metadata()?.len(), "Incomplete cache copy");
            raw_bytes = raw_bytes.saturating_add(size);
        }
    }
    Ok(raw_bytes)
}

/// Portable shader cache directory placed directly beside the launcher (`<root>/cache-<slot>`
/// or `<root>/cache-v07`, avoiding bare `cache` excluded by `no_cache`).
pub fn portable_cache_dir(root: &Path, config: &VeloConfig) -> PathBuf {
    let slot = config.meta.cache_slot.trim();
    if valid_cache_epoch(slot) {
        root.join(format!("cache-{slot}"))
    } else {
        root.join("cache-v07")
    }
}

/// Recursively sum regular file sizes inside `cache_dir` (read-only, skips symlinks).
pub fn cache_size_bytes(cache_folder: &Path) -> u64 {
    fn walk(folder: &Path, depth: usize) -> u64 {
        if depth > 16 {
            return 0;
        }
        let Ok(metadata) = fs::symlink_metadata(folder) else {
            return 0;
        };
        if metadata.is_symlink() || !metadata.is_dir() {
            return 0;
        }
        let Ok(entries) = fs::read_dir(folder) else {
            return 0;
        };
        let mut total = 0u64;
        for record in entries.flatten() {
            let path_result = record.path();
            let Ok(m) = fs::symlink_metadata(&path_result) else {
                continue;
            };
            if m.is_symlink() {
                continue;
            }
            if m.is_dir() {
                total = total.saturating_add(walk(&path_result, depth + 1));
            } else if m.is_file() {
                total = total.saturating_add(m.len());
            }
        }
        total
    }
    walk(cache_folder, 0)
}

/// Move shader cache contents safely from `src` to `dst` (cross-volume safe).
pub fn move_cache(source: &Path, target: &Path) -> Result<u64> {
    ensure_safe_managed_cache(source)?;
    ensure_safe_managed_cache(target)?;
    if source == target || !source.try_exists()? {
        return Ok(0);
    }
    ensure!(
        !target.starts_with(source) && !source.starts_with(target),
        "Source and destination cache folders must not overlap"
    );
    let copied = copy_dir_recursive(source, target)?;
    let _ = dir_size_and_clear(source, true);
    Ok(copied)
}

// ---------------------------------------------------------------------------
// v0.7.0 Launch Environment Builder (Zero Two-Masters)
// ---------------------------------------------------------------------------

/// Build the minimal process bootstrap + explicit `[overrides]` environment for v0.7.0 `velo.toml`
/// launches.
///
/// Provide bootstrap paths and explicit user overrides. Normal settings travel via --config.
pub fn v07_env(
    root: &Path,
    config: &VeloConfig,
    host: &Host,
) -> Result<(Map<String>, Vec<String>)> {
    let mut output = Map::from([
        (
            "VELO_CACHE_DIR".into(),
            resolved_cache_dir(root, config, host.local.as_deref())
                .to_string_lossy()
                .into_owned(),
        ),
        (
            "VELO_DATA_DIR".into(),
            root.join("data").to_string_lossy().into_owned(),
        ),
    ]);
    // Enable 2 MiB OS large pages for mimalloc v3 by default unless low_memory
    // mode is active (preferring conservative 4 KiB paging) or explicitly set
    // in the parent environment / [overrides]. Mimalloc silently falls back to
    // 4 KiB pages when SeLockMemoryPrivilege is absent.
    let low_memory = config.graphics.low_memory.trim().eq_ignore_ascii_case("on")
        || (config
            .graphics
            .low_memory
            .trim()
            .eq_ignore_ascii_case("auto")
            && (1..=16384).contains(&host.ram));
    if let Some(inherited) = host
        .inherited
        .get(ENV_MIMALLOC_LARGE_PAGES)
        .map(|item| item.trim())
        .filter(|item| !item.is_empty())
    {
        output.insert(ENV_MIMALLOC_LARGE_PAGES.into(), inherited.into());
    } else if !low_memory {
        output.insert(ENV_MIMALLOC_LARGE_PAGES.into(), "1".into());
    }
    let doc = config.document();
    let effective = effective_pipeline(root, config, &host.gpu);
    if beer_rr_requested(&doc) {
        output.insert("VELO_RR_RT_BLEND".into(), "off".into());
        if !beer_rr_active(&doc, &effective) {
            output.insert("VELO_RR_RAW".into(), "0".into());
        }
    }
    pipeline::bootstrap_mfg_unlocker(root, config, &host.gpu, &effective, &mut output);
    for (lookup_key, value) in &config.overrides {
        let lookup_key = lookup_key.trim().to_ascii_uppercase();
        if lookup_key.is_empty() {
            continue;
        }
        if value.is_empty() {
            output.remove(&lookup_key);
        } else {
            output.insert(lookup_key, value.clone());
        }
    }
    let warnings = guardrails_for_pipeline(root, config, &host.gpu, &effective)
        .into_iter()
        .filter(|lock_guard| lock_guard.severity != GuardrailSeverity::Info)
        .map(|lock_guard| format!("{}: {}", lock_guard.title, lock_guard.detail))
        .collect();
    Ok((output, warnings))
}

// ---------------------------------------------------------------------------
// Legacy v0.6 scoped_env (preserved for v0.6 installs and existing test suite)
// ---------------------------------------------------------------------------

pub fn scoped_env(
    root: &Path,
    legacy: &Legacy,
    opt: &Map<String>,
    game: &Map<String>,
    environment: &Map<String>,
    host: &Host,
) -> Result<(Map<String>, Vec<String>)> {
    let this_plan = &legacy.plan;
    let validated_result = validated(legacy, opt)?;
    let mut output = this_plan.defaults.clone();
    let low_ram = validated_result["low_memory"] == "on";
    if low_ram {
        for (k, v) in LOW_RAM {
            output.insert(k.into(), v.into());
        }
    } else {
        let reduced = (1..=32768).contains(&host.ram);
        if reduced || validated_result["pipeline_hold"] == "drawn" {
            output.insert("VELO_KEEP_LASTING_PIPELINES".into(), "0".into());
        }
        if (22528..=32768).contains(&host.ram) {
            output.insert("VELO_INFLATE_CACHE_MB".into(), "192".into());
        }
    }
    v06::adapter_defaults(&host.gpu, &mut output);
    for lookup_key in &this_plan.inherit {
        if let Some(v) = host
            .inherited
            .get(lookup_key)
            .filter(|this_item| !this_item.is_empty())
        {
            output.insert(lookup_key.clone(), v.clone());
        }
    }
    let file_path = |contents: &str| root.join(contents).to_string_lossy().into_owned();
    for (k, v) in &this_plan.paths {
        if k != "VELO_CACHE_DIR" {
            inside(root, Path::new(v))?;
        }
        if k == "VELO_STREAMLINE_DIR" && !root.join(v).join("sl.interposer.dll").is_file() {
            continue;
        }
        if k == "VELO_SHADER_TUNE_JSON" && !root.join(v).is_file() {
            continue;
        }
        output.entry(k.clone()).or_insert_with(|| file_path(v));
    }
    let skodar = is_skodar_selected(game, environment);
    let warp_on = warp_backend(&validated_result, opt) != "off"
        || environment
            .get("VELO_FRAME_WARP")
            .is_some_and(|this_value| v06::warp_enabled(this_value));
    let mfg = v06::Mfg::detect_with_context(
        root,
        &validated_result["mfg_unlocker"],
        environment,
        host,
        skodar,
        warp_on,
    );
    let xess = validated_result["xess_fg"] != "off" && xess_ready(root);
    let monitor_sel = opt.get("monitor").map(String::as_str).unwrap_or("primary");
    let known_facts = facts(
        root,
        &host.gpu,
        monitor_sel,
        live_xess(xess, warp_backend(&validated_result, opt), environment),
        &mfg,
    );
    let mut warnings = {
        let (preview, mut warnings) =
            solve(legacy, &validated_result, game, environment, &known_facts)?;
        warnings.extend(preview.findings);
        warnings.extend(preview.blockers);
        warnings
    };
    shader_overrides(
        root,
        &validated_result,
        environment,
        &mut output,
        &mut warnings,
    )?;
    for table_row in &this_plan.mapping {
        let raw_value = validated_result
            .get(&table_row.key)
            .context("unknown mapping")?;
        if *raw_value == table_row.skip {
            continue;
        }
        let mapped = if table_row.values.is_empty() {
            raw_value
        } else if let Some(value) = table_row.values.get(raw_value) {
            value
        } else {
            continue;
        };
        output
            .entry(table_row.env.clone())
            .or_insert_with(|| mapped.clone());
    }
    let callback = |contents: &str| {
        game.get(contents)
            .map(|this_item| this_item.to_ascii_lowercase())
            .unwrap_or_default()
    };
    let val = |contents: &str| {
        validated_result
            .get(contents)
            .map(String::as_str)
            .unwrap_or("")
    };
    let mut set = |contents: &str, this_text: &str| {
        output.insert(format!("VELO_{contents}"), this_text.to_string());
    };
    let pool = val("stream_pool_12g");
    set(
        "STREAM_POOL_12G",
        if !host.series_s
            && (pool == "on" || pool != "off" && host.gpu.dedicated_mib.unwrap_or(0) >= 11000)
        {
            "1"
        } else {
            "0"
        },
    );
    if host.series_s && val("rt_experimental") == "default" {
        set("RT_EXPERIMENTAL", "off")
    }
    let millis = match val("audio_buffer") {
        "low" => 40,
        "medium" => 80,
        "high" => 120,
        v => v.parse::<u32>().unwrap_or(0).min(200),
    };
    if millis > 0 {
        set("AUDIO_DEVICE_MS", &millis.to_string())
    }
    match val("background_fps") {
        "default" | "" => {}
        "off" => set("UNFOCUSED_FPS", "0"),
        v => set("UNFOCUSED_FPS", v),
    }
    if val("frame_pacing") == "static"
        && val("pacing_fps") != "auto"
        && !host.inherited.contains_key("VELO_FRAME_PACING_FPS")
    {
        set("FRAME_PACING_FPS", val("pacing_fps"))
    }
    let selected_screen = host.gpu.selected_resolution(monitor_sel);
    if let (Some(size), _) =
        resolution(val("resolution"), selected_screen.as_deref(), host.series_s)
        && !host
            .inherited
            .get("VELO_RESOLUTION")
            .is_some_and(|this_value| !this_value.is_empty())
    {
        set("RESOLUTION", &size);
    }
    let chosen_mode = |contents: &str| match contents {
        "on" | "borderless" => Some("borderless"),
        "off" | "windowed" => Some("windowed"),
        _ => None,
    };
    if let Some(v) = chosen_mode(&callback("borderless"))
        .or_else(|| match val("display_mode") {
            "fullscreen" => Some("fullscreen"),
            v => chosen_mode(v),
        })
        .or_else(|| chosen_mode(val("borderless")))
    {
        set("DISPLAY_MODE", v)
    }
    if callback("upscaler") == "dlss-rr" {
        set("RR_HIT_DISTANCE", "1");
        if !matches!(val("rr_rt_blend"), "" | "auto" | "default") {
            set("RR_RT_BLEND", val("rr_rt_blend"))
        }
    }
    if xess {
        set("XESS_FG", val("xess_fg"));
        set("XESS_PATH", &file_path("bin/xess"))
    }
    let warp = warp_backend(&validated_result, opt);
    if warp != "off" {
        set("FRAME_WARP", "on");
        set("FRAME_WARP_BACKEND", warp);
    }
    if let Some(free) = host.free.filter(|this_free| *this_free < 64) {
        set("DSTORAGE_CACHE_GB", &free.saturating_sub(10).to_string())
    }
    let purge = host.inherited.get("MIMALLOC_PURGE_DELAY");
    if let Some(v) = purge
        .map(|this_purge| this_purge.trim())
        .filter(|this_item| !this_item.is_empty())
    {
        output.insert("MIMALLOC_PURGE_DELAY".into(), v.into());
    } else if low_ram || (1..=16384).contains(&host.ram) {
        output.insert("MIMALLOC_PURGE_DELAY".into(), "10".into());
    }
    if let Some(tier) = opt
        .get("launcher_prewarm_tier")
        .map(|this_item| this_item.to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "full" | "essential"))
    {
        output.insert("VELO_PREWARM_TIER".into(), tier);
    }
    // Earlier installations used named strengths and lightbar colors. Keep those
    // projections, and accept the percentage and boolean forms on explicit input.
    if let Some(gain) = opt
        .get("ds_haptics_gain")
        .and_then(|this_value| this_value.parse::<i32>().ok())
        .filter(|this_item| (-12..=24).contains(this_item))
    {
        output.insert("VELO_HAPTICS_GAIN_DB".into(), gain.to_string());
    }
    if let Some(strength) = opt
        .get("ds_trigger_strength")
        .and_then(|this_value| this_value.parse::<u32>().ok())
        .filter(|this_item| *this_item <= 100)
    {
        output.insert("VELO_DS_TRIGGER_STRENGTH".into(), strength.to_string());
    }
    for (option, lookup_key, disabled) in [
        ("ds_trigger_rumble", "VELO_DS_TRIGGER_RUMBLE", "0"),
        ("ds_lightbar", "VELO_DS_LIGHTBAR", "off"),
    ] {
        if opt.get(option).is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "false" | "0" | "off"
            )
        }) {
            output.insert(lookup_key.into(), disabled.into());
        }
    }
    v06::options(&validated_result, &mut output, &mfg);
    v06::dlss_nr(root, &validated_result, &host.gpu, &mut output);
    if opt
        .get("rt_gi_ultra")
        .is_some_and(|this_value| this_value.eq_ignore_ascii_case("on"))
    {
        output
            .entry("VELO_RT_GI_ULTRA".into())
            .or_insert_with(|| "1".into());
    }
    let mut ids = vec![];
    for identifier in val("owned_addons").split(',') {
        let ascii_uppercase = identifier.trim().to_ascii_uppercase();
        if !ascii_uppercase.is_empty()
            && ascii_uppercase != "NONE"
            && !ids.contains(&ascii_uppercase)
        {
            ids.push(ascii_uppercase)
        }
    }
    if !ids.is_empty() {
        output.entry("VELO_OWNED".into()).or_insert(ids.join(","));
    }
    for (k, v) in environment {
        if !legacy
            .catalog
            .settings
            .iter()
            .any(|setting| setting.env.as_ref() == Some(k))
        {
            warnings.push(format!("uncatalogued override {k}"))
        }
        if v.is_empty() {
            output.remove(k);
        } else {
            output.insert(k.clone(), v.clone());
        }
    }
    if mfg.dual {
        warnings.push(v06::DUAL_WARNING.into());
    }
    core_placement_with_lpe(
        opt,
        environment,
        &mut output,
        host.intel_hybrid,
        host.lpe_cores,
    );
    v06::finish(
        root,
        host,
        (&validated_result, &mfg),
        game,
        environment,
        &mut output,
        xess,
    );
    const SKIP: &str = "VELO_SKIP_PIPELINES";
    if opt
        .get("launcher_heatwave")
        .is_some_and(|this_value| this_value.eq_ignore_ascii_case("off"))
        && !environment.get(SKIP).is_some_and(String::is_empty)
    {
        let mut hashes = Vec::new();
        for item in host
            .inherited
            .get(SKIP)
            .into_iter()
            .chain(output.get(SKIP))
            .flat_map(|this_item| this_item.split(','))
            .chain(HEATWAVE_PIPELINES)
        {
            let digest = item.trim().to_ascii_lowercase();
            if !digest.is_empty() && !hashes.contains(&digest) {
                hashes.push(digest);
            }
        }
        output.insert(SKIP.into(), hashes.join(","));
    }
    Ok((output, warnings))
}

pub fn matrix() -> Result<()> {
    let load_result = legacy::load()?;
    ensure!(load_result.plan.shipped["streamline"] == "on");
    for gen_name in ["default", "dlss", "skodar", "fsr", "mvfg", "ditto"] {
        for fg in ["off", "2x", "3x", "4x"] {
            let game = Map::from([
                ("frame_generator".into(), gen_name.into()),
                ("frame_generation".into(), fg.into()),
            ]);
            let (output, _) = scoped_env(
                Path::new("."),
                &load_result,
                &load_result.plan.shipped,
                &game,
                &Map::new(),
                &Host::default(),
            )?;
            ensure!(output.contains_key("VELO_FG_BACKEND") == (gen_name != "skodar"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    #[test]
    fn frame_matrix() {
        matrix().unwrap()
    }
    #[test]
    fn custom_rate_and_workers() {
        assert!(
            custom_rate("75") && custom_rate("1000") && !custom_rate("0") && !custom_rate("1001")
        );
        assert_eq!(workers(&Host::default(), "on"), 5);
        // 6P+8E+2LP-E Core Ultra 9 285H (no-HT): 6 P-cores, 6 P-LPs -> 5 workers
        assert_eq!(
            workers(
                &Host {
                    logical: 16,
                    intel_hybrid: true,
                    p_cores: 6,
                    p_lps: 6,
                    lpe_cores: 2,
                    ..Default::default()
                },
                "on"
            ),
            5
        );
        // 6P+8E i5-14600KF (HT): 6 P-cores, 12 P-LPs -> 5 workers
        assert_eq!(
            workers(
                &Host {
                    logical: 20,
                    intel_hybrid: true,
                    p_cores: 6,
                    p_lps: 12,
                    lpe_cores: 0,
                    ..Default::default()
                },
                "on"
            ),
            5
        );
        // 8P+16E Core Ultra 9 285K / 275HX (no-HT): 8 P-cores, 8 P-LPs -> 6 workers
        assert_eq!(
            workers(
                &Host {
                    logical: 24,
                    intel_hybrid: true,
                    p_cores: 8,
                    p_lps: 8,
                    lpe_cores: 0,
                    ..Default::default()
                },
                "on"
            ),
            6
        );
        // 8P+16E i9-14900K (HT): 8 P-cores, 16 P-LPs -> 8 workers
        assert_eq!(
            workers(
                &Host {
                    logical: 32,
                    intel_hybrid: true,
                    p_cores: 8,
                    p_lps: 16,
                    lpe_cores: 0,
                    ..Default::default()
                },
                "on"
            ),
            8
        );
    }

    #[test]
    fn core_ultra_lpe_leaves_placement_to_the_engine_and_rr_mode_never_seeds_balanced() {
        for lpe_cores in [2, 4] {
            let mut output = Map::new();
            core_placement_with_lpe(&Map::new(), &Map::new(), &mut output, true, lpe_cores);
            assert_eq!(output.get("VELO_CORES"), None, "lpe_cores={lpe_cores}");

            let declared = Map::from([("cpu_cores".into(), "no-lpe".into())]);
            let mut requested = Map::new();
            core_placement_with_lpe(&declared, &Map::new(), &mut requested, true, lpe_cores);
            assert_eq!(
                requested.get("VELO_CORES").map(String::as_str),
                Some("no-lpe")
            );
        }

        let mut out_no_lpe = Map::new();
        core_placement_with_lpe(&Map::new(), &Map::new(), &mut out_no_lpe, true, 0);
        assert_eq!(
            out_no_lpe.get("VELO_CORES").map(String::as_str),
            Some("free")
        );

        // Hybrid core classification separates P-cores, Ring-E (shared L3), and LP-E (no L3 overlap)
        let cores = vec![
            (1, 0b0000_0001u64),
            (1, 0b0000_0010u64),
            (0, 0b0000_0100u64),
            (0, 0b0000_1000u64),
        ];
        let l3 = vec![0b0000_0111u64]; // LP 3 has no L3 overlap -> LP-E
        let probe = classify_hybrid_cores(&cores, &l3);
        assert_eq!(
            probe,
            HybridProbe {
                intel_hybrid: true,
                p_cores: 2,
                p_lps: 2,
                lpe_cores: 1
            }
        );

        // rr_mode = default must never be seeded to balanced when upscaler = dlss-rr
        let game = Map::from([
            ("upscaler".into(), "dlss-rr".into()),
            ("rr_mode".into(), "default".into()),
        ]);
        assert!(!needs_rr_default("dlss-rr", &game));
        let seeds = game_seeds("default", None, &game, &Map::new());
        assert!(!seeds.contains_key("rr_mode"));
    }

    #[test]
    fn match_monitor_16_10_clamp_2560x1080_and_series_s_guard() {
        assert!(RESOLUTION_WHITELIST.contains(&"1920x1200"));
        assert!(RESOLUTION_WHITELIST.contains(&"2560x1080"));
        assert!(RESOLUTION_WHITELIST.contains(&"2560x1600"));
        // Native 16:10 passes through on Series X and clamps to 16:9 on Series S (engine 81990ae).
        assert_eq!(clamp_match_monitor("1920x1200", false), "1920x1200");
        assert_eq!(clamp_match_monitor("2560x1600", false), "2560x1600");
        assert_eq!(clamp_match_monitor("1920x1200", true), "1920x1080");
        assert_eq!(clamp_match_monitor("2560x1600", true), "2560x1440");
        assert_eq!(clamp_match_monitor("2880x1800", false), "2560x1440");
        assert_eq!(clamp_match_monitor("3840x2400", false), "3840x2160");
        assert_eq!(clamp_match_monitor("2560x1080", false), "2560x1080");
        // Ultrawide must NEVER leak onto Series S!
        assert_eq!(clamp_match_monitor("3440x1440", true), "2560x1440");
        assert_eq!(clamp_match_monitor("2560x1080", true), "1920x1080");
    }

    #[test]
    fn mfg_detect_disables_unlocker_under_auto_for_skodar_and_frame_warp() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("bin/mfg"))?;
        fs::write(root.join("bin/mfg/MFGUnlocker.dll"), b"dll")?;
        let host = Host {
            gpu: discover::Hardware {
                vendor: Some(0x10de),
                gpu: Some("NVIDIA GeForce RTX 4090".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        // Normal DLSS -> auto enables when DLL present on non-RTX 50
        let normal = v06::Mfg::detect_with_context(root, "auto", &Map::new(), &host, false, false);
        assert_eq!(normal.flag.as_deref(), Some("1"));
        // Skodar -> MUST stay disabled even when DLL exists on disk!
        let skodar = v06::Mfg::detect_with_context(root, "auto", &Map::new(), &host, true, false);
        assert!(skodar.flag.is_none());
        // Frame Warp -> MUST stay disabled even when DLL exists on disk!
        let warp = v06::Mfg::detect_with_context(root, "auto", &Map::new(), &host, false, true);
        assert!(warp.flag.is_none());
        Ok(())
    }

    #[test]
    fn v07_menu_settings_and_pacing_have_one_owner() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut config = VeloConfig::default();
        config.display.vsync = true;
        config.display.set_hdr_brightness(1.5);
        config.graphics.sharpen_mode = "cas".into();
        config.display.frame_pacing = "auto_vrr".into();
        let mut host = Host::default();
        host.gpu.refresh = Some(144);
        let (variables, _) = v07_env(root.path(), &config, &host)?;
        for lookup_key in [
            "VELO_VSYNC",
            "VELO_SHARPEN_MODE",
            "VELO_SHARPENING",
            "VELO_HDR_BRIGHTNESS",
        ] {
            assert!(!variables.contains_key(lookup_key));
            config.overrides.insert(lookup_key.into(), "1".into());
        }
        assert!(!variables.contains_key("VELO_FRAME_RATE"));
        assert!(!variables.contains_key("VELO_FRAME_PACING"));
        config
            .overrides
            .insert("velo_frame_pacing".into(), "static".into());
        let (variables, _) = v07_env(root.path(), &config, &host)?;
        for lookup_key in [
            "VELO_VSYNC",
            "VELO_SHARPEN_MODE",
            "VELO_SHARPENING",
            "VELO_HDR_BRIGHTNESS",
        ] {
            assert_eq!(variables[lookup_key], "1");
        }
        assert_eq!(variables["VELO_FRAME_PACING"], "static");
        assert!(!variables.contains_key("VELO_FRAME_RATE"));
        Ok(())
    }

    #[test]
    fn v07_env_keeps_game_data_beside_the_launcher_unless_overridden() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let host = Host {
            local: Some(root.join("localapp")),
            ..Default::default()
        };
        let mut config = VeloConfig::default();
        let (variables, _) = v07_env(root, &config, &host)?;
        assert_eq!(Path::new(&variables["VELO_DATA_DIR"]), root.join("data"));
        assert!(!Path::new(&variables["VELO_DATA_DIR"]).starts_with(root.join("localapp")));

        config
            .overrides
            .insert("velo_data_dir".into(), "E:\\Saves\\velo".into());
        let (variables, _) = v07_env(root, &config, &host)?;
        assert_eq!(variables["VELO_DATA_DIR"], "E:\\Saves\\velo");

        config
            .overrides
            .insert("velo_data_dir".into(), String::new());
        let (variables, _) = v07_env(root, &config, &host)?;
        assert!(!variables.contains_key("VELO_DATA_DIR"));
        Ok(())
    }

    #[test]
    fn legacy_frame_warp_reports_its_conflict() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let legacy = legacy::load()?;
        let option = Map::from([
            ("frame_warp".into(), "on".into()),
            ("streamline".into(), "on".into()),
        ]);
        let game = Map::from([("frame_generation".into(), "2x".into())]);
        let (preview, _) = preview(
            tempdir_result.path(),
            &legacy,
            &option,
            &game,
            &Map::new(),
            &Default::default(),
        )?;
        assert!(preview.findings.iter().any(|finding| finding == "fg.warp"));
        Ok(())
    }

    #[test]
    fn v07_leaves_display_overlay_and_dualsense_values_in_the_config() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let host = Host::default();
        let definition = VeloConfig::default();
        let (base_variables, _) = v07_env(root, &definition, &host)?;
        for menu_owned in [
            "VELO_SYNC_INTERVAL",
            "VELO_PERF_OVERLAY_STYLE",
            "VELO_PANEL_CORNER",
            "VELO_SHADER_TOAST",
        ] {
            assert!(
                !base_variables.contains_key(menu_owned),
                "default locked {menu_owned}"
            );
        }

        let mut config = definition;
        config.display.sync_interval = 2;
        config.ui.perf_overlay_style = "classic".into();
        config.ui.panel_corner = "top-center".into();
        config.ui.shader_toast = false;
        config.controls.ds_speaker = false;
        config.controls.ds_speaker_gain = 12;
        let (variables, _) = v07_env(root, &config, &host)?;
        // Menu-owned settings travel via velo.toml so live F10 controls remain unlocked.
        for menu_owned in [
            "VELO_SYNC_INTERVAL",
            "VELO_PERF_OVERLAY_STYLE",
            "VELO_PANEL_CORNER",
            "VELO_SHADER_TOAST",
        ] {
            assert!(
                !variables.contains_key(menu_owned),
                "normal setting locked {menu_owned}"
            );
        }
        assert!(!variables.contains_key("VELO_DS_SPEAKER"));
        assert!(!variables.contains_key("VELO_DS_SPEAKER_GAIN_DB"));
        Ok(())
    }

    #[test]
    fn v07_env_leaves_menu_owned_settings_to_velo_toml() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let host = Host {
            local: Some(root.join("localapp")),
            ..Default::default()
        };
        let defaults = VeloConfig::default();
        let (baseline, _) = v07_env(root, &defaults, &host)?;

        let mut config = defaults.clone();
        config.ui.perf_overlay = "medium".into();
        config.ui.pad_chord = false;
        config.graphics.frame_generation = "2x".into();
        config.graphics.streamline = "on".into();
        config.graphics.upscaler = "dlss".into();
        config.graphics.upscaler_mode = "perf".into();
        config.graphics.reflex = "off".into();
        assert_ne!(config, defaults);
        let (variables, _) = v07_env(root, &config, &host)?;

        assert_eq!(variables, baseline);
        for locking in [
            "VELO_PERF_OVERLAY",
            "VELO_OVERLAY_PAD_CHORD",
            "VELO_FRAME_GENERATION",
            "VELO_FRAME_GENERATOR",
            "VELO_STREAMLINE",
            "VELO_UPSCALER",
            "VELO_UPSCALER_SCALE",
            "VELO_DLSS_RR_SCALE",
            "VELO_REFLEX",
        ] {
            assert!(!variables.contains_key(locking), "{locking}");
        }
        Ok(())
    }

    #[test]
    fn dynamic_cache_resolution_clear_and_move() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let local = root.join("LocalAppData");
        let config = VeloConfig::default();

        // Default points to velo/cache-v07
        let definition = resolved_cache_dir(root, &config, Some(&local));
        assert_eq!(definition, local.join("velo/cache-v07"));

        // If v06 pack exists and v07 doesn't, automatically discovers & reuses v06
        let v06_pack = local.join("velo-epoch3-frontier/cache-v06");
        fs::create_dir_all(&v06_pack)?;
        fs::write(v06_pack.join("pack.data"), b"cached")?;
        assert_eq!(resolved_cache_dir(root, &config, Some(&local)), v06_pack);

        // Move cache to new dir and clear
        let moved_target = root.join("moved-cache-v07");
        let copied = move_cache(&v06_pack, &moved_target)?;
        assert_eq!(copied, 6);
        assert!(moved_target.join("pack.data").is_file());
        assert_eq!(cache_size_bytes(&moved_target), 6);
        assert!(move_cache(&moved_target, &moved_target.join("nested")).is_err());
        let port = portable_cache_dir(root, &config);
        assert_eq!(port, root.join("cache-v07"));
        let freed = clear_cache(&moved_target)?;
        assert_eq!(freed, 6);
        assert_eq!(cache_size_bytes(&moved_target), 0);
        assert!(!moved_target.join("pack.data").exists());
        Ok(())
    }

    fn shaders<'a>(
        version: &'a str,
        cache_epoch: Option<&'a str>,
        shader_hash: Option<&'a str>,
    ) -> ReleaseShaders<'a> {
        ReleaseShaders {
            version,
            cache_epoch,
            shader_hash,
        }
    }

    #[test]
    fn cache_epoch_names_are_safe_folder_suffixes() {
        for good in ["v070", "v070-a", "v0.7.1_b", "9"] {
            assert!(valid_cache_epoch(good), "{good}");
        }
        for bad in [
            "",
            "-a",
            ".hidden",
            "v070.",
            "a/b",
            "a\\b",
            "..",
            "v070 a",
            "v070:a",
            "é",
            "abcdefghijklmnopqrstuvwxyz0123456",
        ] {
            assert!(!valid_cache_epoch(bad), "{bad}");
        }
        assert_eq!(shaders("v1", None, None).epoch(), "v070");
        assert_eq!(shaders("v1", Some("../cache"), None).epoch(), "v070");
        assert_eq!(shaders("v1", Some(" v070-a "), None).epoch(), "v070-a");
    }

    #[test]
    fn first_sight_of_a_cache_epoch_is_recorded_without_a_notice_or_a_new_cache() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let local = root.join("LocalAppData");
        let reused = local.join("velo-epoch3-frontier/cache-v06");
        fs::create_dir_all(&reused)?;
        fs::write(reused.join("pack.data"), b"cached")?;
        let mut config = VeloConfig::default();
        let first = reconcile_cache_epoch(
            root,
            &mut config,
            shaders("v0.7.0", Some("v070-a"), Some("AA")),
            Some(&local),
        );
        assert_eq!(
            first,
            CacheReconcile {
                changed: true,
                notice: None,
                carry: None
            }
        );
        assert_eq!(config.meta.cache_epoch, "v070-a");
        assert_eq!(config.meta.shader_hash, "AA");
        assert_eq!(config.meta.last_version, "v0.7.0");
        assert!(config.meta.cache_slot.is_empty() && config.meta.old_cache_dir.is_empty());
        assert_eq!(resolved_cache_dir(root, &config, Some(&local)), reused);
        let again = reconcile_cache_epoch(
            root,
            &mut config,
            shaders("v0.7.0", Some("v070-a"), Some("AA")),
            Some(&local),
        );
        assert_eq!(again, CacheReconcile::default());
        let contents = config.serialize();
        assert_eq!(VeloConfig::parse(&contents)?, config);
        assert!(!VeloConfig::default().serialize().contains("cache_epoch"));
        assert!(!VeloConfig::default().serialize().contains("last_version"));
        Ok(())
    }

    #[test]
    fn changed_cache_epoch_rotates_only_the_managed_cache() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let local = root.join("LocalAppData");
        let managed = local.join("velo");
        let v07 = managed.join("cache-v07");
        fs::create_dir_all(&v07)?;
        fs::write(v07.join("pack.data"), b"cached")?;
        let mut config = VeloConfig::default();
        reconcile_cache_epoch(
            root,
            &mut config,
            shaders("v0.7.0", None, Some("aa")),
            Some(&local),
        );
        assert_eq!(config.meta.cache_epoch, "v070");

        let same_hash = reconcile_cache_epoch(
            root,
            &mut config,
            shaders("v0.7.1", Some("v070-a"), Some("AA")),
            Some(&local),
        );
        assert!(!same_hash.changed);
        assert_eq!(
            same_hash.notice.as_deref(),
            Some(
                "Updated to v0.7.1 — saves, settings, and shader cache kept (no recompile needed)."
            )
        );
        assert_eq!(resolved_cache_dir(root, &config, Some(&local)), v07);
        shaders("v0.7.1", Some("v070-a"), Some("AA")).acknowledge(&mut config);

        let rotated = reconcile_cache_epoch(
            root,
            &mut config,
            shaders("v0.7.2", Some("v070-b"), Some("bb")),
            Some(&local),
        );
        assert!(rotated.changed);
        assert_eq!(
            rotated.notice.as_deref(),
            Some(
                "New shader version (v070-b) — started a fresh shader cache; old cache can be cleaned up in Tools."
            )
        );
        let renewed = managed.join("cache-v070-b");
        assert_eq!(resolved_cache_dir(root, &config, Some(&local)), renewed);
        assert_eq!(
            old_cache_dir(root, &config, Some(&local)),
            Some(v07.clone())
        );
        assert_eq!(config.meta.cache_epoch, "v070-a");
        let repeat = reconcile_cache_epoch(
            root,
            &mut config,
            shaders("v0.7.2", Some("v070-b"), Some("bb")),
            Some(&local),
        );
        assert!(!repeat.changed);
        assert_eq!(repeat.notice, rotated.notice);

        fs::create_dir_all(&renewed)?;
        fs::write(renewed.join("pack.data"), b"fresh")?;
        assert_eq!(remove_old_cache(&v07)?, 6);
        assert!(!v07.exists() && renewed.join("pack.data").is_file());

        for tampered in [
            renewed.clone(),
            local.join("velo-epoch3-frontier/cache-v06"),
            managed.join("cache-v06"),
            managed.clone(),
            root.join("saves"),
            root.join("nested/cache-v07"),
            PathBuf::from("cache-v07"),
        ] {
            config.meta.old_cache_dir = tampered.to_string_lossy().into_owned();
            assert_eq!(
                old_cache_dir(root, &config, Some(&local)),
                None,
                "{tampered:?}"
            );
        }

        let mut custom = VeloConfig::default();
        shaders("v0.7.0", Some("v070-a"), None).acknowledge(&mut custom);
        custom.meta.cache_dir = root.join("mine").to_string_lossy().into_owned();
        let retained = reconcile_cache_epoch(
            root,
            &mut custom,
            shaders("v0.7.1", Some("v070-b"), None),
            Some(&local),
        );
        assert_eq!(
            retained.notice.as_deref(),
            Some(
                "New shader version (v070-b) — custom shader cache folder kept; shaders recompile on next launch."
            )
        );
        assert_eq!(
            resolved_cache_dir(root, &custom, Some(&local)),
            root.join("mine")
        );
        let mut overridden = VeloConfig::default();
        shaders("v0.7.0", Some("v070-a"), None).acknowledge(&mut overridden);
        overridden
            .overrides
            .insert("VELO_CACHE_DIR".into(), "E:/pinned".into());
        reconcile_cache_epoch(
            root,
            &mut overridden,
            shaders("v0.7.1", Some("v070-b"), None),
            Some(&local),
        );
        assert_eq!(
            resolved_cache_dir(root, &overridden, Some(&local)),
            PathBuf::from("E:/pinned")
        );
        Ok(())
    }

    fn files_under(folder: &Path) -> Result<Vec<(String, Vec<u8>)>> {
        fn walk(base: &Path, folder: &Path, output: &mut Vec<(String, Vec<u8>)>) -> Result<()> {
            for record in fs::read_dir(folder)? {
                let file_path = record?.path();
                if file_path.is_dir() {
                    walk(base, &file_path, output)?;
                } else {
                    let name = file_path
                        .strip_prefix(base)?
                        .to_string_lossy()
                        .replace('\\', "/");
                    output.push((name, fs::read(&file_path)?));
                }
            }
            Ok(())
        }
        let mut output = Vec::new();
        if folder.is_dir() {
            walk(folder, folder, &mut output)?;
        }
        output.sort();
        Ok(output)
    }

    fn slot_with_catalog_and_blobs(folder: &Path) -> Result<()> {
        for (name, raw_bytes) in [
            ("pack.data", &b"translated dxil pack"[..]),
            ("pack.index", b"pack index"),
            ("shaders/0a1b.dxil", b"translated shader"),
            ("pipelines/created-pipelines.bin", b"VICPSOS1 pipeline list"),
            ("pipelines/created-shaders.bin", b"shader container list"),
            ("pipelines/quad-pipelines.txt", b"quad keys"),
            ("pipelines/drawn-pipelines.txt", b"drawn keys"),
            ("pipelines/pipelines.pack", b"driver pipeline blobs"),
            ("dxcache/nv.bin", b"driver cache"),
        ] {
            let file_path = folder.join(name);
            fs::create_dir_all(file_path.parent().unwrap())?;
            fs::write(file_path, raw_bytes)?;
        }
        Ok(())
    }

    fn plan_rotation_from_v070_to_v080(
        root: &Path,
        local: &Path,
        config: &mut VeloConfig,
    ) -> CacheReconcile {
        shaders("v0.7.0", Some("v070-a"), Some("aa")).acknowledge(config);
        reconcile_cache_epoch(
            root,
            config,
            shaders("v0.8.0", Some("v080-a"), Some("bb")),
            Some(local),
        )
    }

    fn rotate_from_v070_to_v080(
        root: &Path,
        local: &Path,
        config: &mut VeloConfig,
    ) -> CacheReconcile {
        let rotated = plan_rotation_from_v070_to_v080(root, local, config);
        if let Some(carry) = rotated.carry.clone() {
            let _ = carry_now(carry);
        }
        rotated
    }

    fn finished(task: CarryJob) -> Result<LaunchClaim> {
        task.wait_until(Instant::now() + COPY_LIMIT)
            .map_err(|_| anyhow::anyhow!("the carry never finished"))?
    }

    fn carry_now(carry: CatalogCarry) -> Result<()> {
        finished(carry.start()?)?.carried
    }

    fn live_state() -> CarryState {
        CarryState::until(Instant::now() + COPY_LIMIT)
    }

    fn held(slot: &Path) -> Result<SlotLock> {
        SlotLock::claim(slot, Instant::now(), &live_state())
    }

    fn reload(config: &VeloConfig) -> VeloConfig {
        VeloConfig::from_document(velo_settings_core::toml::VeloDoc::parse(
            &config.document().to_toml(),
        ))
    }

    fn launch_into(slot: &Path, carry: Option<CatalogCarry>) -> LaunchSlot {
        LaunchSlot {
            dir: slot.into(),
            carry,
        }
    }

    fn catalog_of(folder: &Path, fill: u8, length: usize) -> Result<()> {
        fs::create_dir_all(folder.join(PIPELINE_CATALOG_DIR))?;
        for name in PIPELINE_CATALOG {
            fs::write(
                folder.join(PIPELINE_CATALOG_DIR).join(name),
                vec![fill; length],
            )?;
        }
        Ok(())
    }

    #[test]
    fn a_planned_carry_copies_only_what_is_missing_and_then_skips_the_slot() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let local = root.join("LocalAppData");
        let previous = local.join("velo/cache-v07");
        slot_with_catalog_and_blobs(&previous)?;
        let renewed = local.join("velo/cache-v080-a");
        let mut config = VeloConfig::default();

        let rotated = plan_rotation_from_v070_to_v080(root, &local, &mut config);
        let planned = CatalogCarry {
            from: previous.clone(),
            into: renewed.clone(),
        };
        assert_eq!(rotated.carry, Some(planned.clone()));
        assert!(!renewed.exists());
        assert_eq!(
            fs::read_dir(local.join("velo"))?.count(),
            1,
            "planning must not create a lock or a slot"
        );

        let mut reopened = reload(&config);
        let retried = reconcile_cache_epoch(
            root,
            &mut reopened,
            shaders("v0.8.0", Some("v080-a"), Some("bb")),
            Some(&local),
        );
        assert!(!retried.changed);
        assert_eq!(retried.carry, Some(planned.clone()));

        fs::create_dir_all(renewed.join("pipelines"))?;
        fs::write(
            renewed.join("pipelines/created-shaders.bin"),
            b"written by a launch that got halfway",
        )?;
        assert_eq!(
            CatalogCarry::pending(root, &reopened, Some(&local)),
            Some(planned.clone())
        );

        let task = planned.start()?;
        while !task.worker.is_finished() {
            thread::sleep(RETRY_PAUSE);
        }
        assert_eq!(task.percent(), Some(100));
        finished(task)?.carried?;
        assert_eq!(
            files_under(&renewed)?,
            [
                (
                    "pipelines/created-pipelines.bin".to_owned(),
                    b"VICPSOS1 pipeline list".to_vec()
                ),
                (
                    "pipelines/created-shaders.bin".to_owned(),
                    b"written by a launch that got halfway".to_vec()
                ),
            ]
        );
        let copied = files_under(&renewed)?;
        let playing = held(&renewed)?;
        let again = finished(
            CatalogCarry::pending(root, &reopened, Some(&local))
                .context("carry still planned")?
                .start()?,
        )?;
        again.carried?;
        assert!(
            again._slot.is_none(),
            "a carry with nothing left to copy waited on the slot"
        );
        drop(playing);
        assert_eq!(files_under(&renewed)?, copied);

        reopened.meta.old_cache_dir = root.join("elsewhere").to_string_lossy().into_owned();
        fs::remove_dir_all(&renewed)?;
        assert_eq!(
            CatalogCarry::pending(root, &reopened, Some(&local)),
            None,
            "only a recorded managed slot is a carry source"
        );
        Ok(())
    }

    #[test]
    fn publish_never_replaces_a_catalog_written_while_the_copy_ran() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let slot = tempdir_result.path().join("cache-v080-a");
        let into = slot.join("pipelines");
        fs::create_dir_all(&into)?;
        let source = tempdir_result.path().join("old.bin");
        fs::write(&source, b"carried from the old slot")?;
        let target = into.join(PIPELINE_CATALOG[0]);
        let current_state = live_state();

        let partial = next_partial(&into, PIPELINE_CATALOG[0]);
        stage_catalog_file(&source, &partial, &current_state)?;
        assert_eq!(fs::read(&partial)?, b"carried from the old slot");
        fs::write(&target, b"written by the engine meanwhile")?;
        assert!(!current_state.publish(&partial, &target)?);
        assert_eq!(fs::read(&target)?, b"written by the engine meanwhile");
        assert_eq!(
            files_under(&into)?,
            [(
                PIPELINE_CATALOG[0].to_owned(),
                b"written by the engine meanwhile".to_vec()
            )]
        );

        fs::remove_file(&target)?;
        let partial = next_partial(&into, PIPELINE_CATALOG[0]);
        stage_catalog_file(&source, &partial, &current_state)?;
        assert!(current_state.publish(&partial, &target)?);
        assert_eq!(
            files_under(&into)?,
            [(
                PIPELINE_CATALOG[0].to_owned(),
                b"carried from the old slot".to_vec()
            )]
        );
        Ok(())
    }

    #[test]
    fn only_numbered_partials_of_the_two_catalogs_are_recognized() -> Result<()> {
        assert_eq!(
            partial_name("created-pipelines.bin", 4100, 7),
            "created-pipelines.bin.pid-4100.seq-7.carrying"
        );
        for partial in [
            partial_name("created-pipelines.bin", 4100, 0),
            partial_name("created-shaders.bin", 1, u64::MAX),
        ] {
            assert!(is_partial(&partial), "{partial}");
        }
        for retained in [
            "created-pipelines.bin",
            "created-shaders.bin",
            "pipelines.pack",
            "created-shaders.bin.carrying",
            "created-shaders.bin.4100.7.carrying",
            "created-shaders.bin.pid-.seq-7.carrying",
            "created-shaders.bin.pid-4100.seq-.carrying",
            "created-shaders.bin.pid-4100.seq-7x.carrying",
            "created-shaders.bin.pid-41 00.seq-7.carrying",
            "created-shaders.bin.pid-4100.seq-7.carrying.bak",
            "created-shaders.bin.backup.pid-4100.seq-7.carrying",
            "quad-pipelines.txt.pid-4100.seq-7.carrying",
        ] {
            assert!(!is_partial(retained), "{retained}");
        }

        let tempdir_result = tempfile::tempdir()?;
        let slot = tempdir_result.path().join("cache-v080-a");
        let into = slot.join("pipelines");
        fs::create_dir_all(&into)?;
        let name = PIPELINE_CATALOG[1];
        let target = into.join(name);
        let current_state = live_state();
        let (first_source, second_source) = (
            tempdir_result.path().join("first"),
            tempdir_result.path().join("second"),
        );
        fs::write(&first_source, b"first launcher")?;
        fs::write(&second_source, b"second launcher")?;

        let (first, second) = (next_partial(&into, name), next_partial(&into, name));
        assert_ne!(first, second);
        stage_catalog_file(&first_source, &first, &current_state)?;
        stage_catalog_file(&second_source, &second, &current_state)?;
        assert_eq!(fs::read(&first)?, b"first launcher");
        assert_eq!(fs::read(&second)?, b"second launcher");

        assert!(current_state.publish(&first, &target)?);
        assert!(!current_state.publish(&second, &target)?);
        assert_eq!(
            files_under(&into)?,
            [(name.to_owned(), b"first launcher".to_vec())]
        );

        let claimed = next_partial(&into, name);
        fs::write(&claimed, b"left by an earlier process with this id")?;
        assert!(stage_catalog_file(&first_source, &claimed, &current_state).is_err());
        assert_eq!(
            fs::read(&claimed)?,
            b"left by an earlier process with this id",
            "a stage that never created its file must not delete one"
        );
        Ok(())
    }

    #[test]
    fn concurrent_carries_into_one_slot_leave_one_whole_catalog() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let managed = tempdir_result.path().join("LocalAppData/velo");
        let renewed = managed.join("cache-v080-a");
        let carries: Vec<CatalogCarry> = (1..=8u8)
            .map(|launcher| {
                let previous = managed.join(format!("cache-old{launcher}"));
                catalog_of(&previous, launcher, 300_000)?;
                CatalogCarry::between(&previous, &renewed).context("carry planned")
            })
            .collect::<Result<_>>()?;
        let begin = std::sync::Barrier::new(carries.len());
        let outcomes: Vec<Result<()>> = thread::scope(|scope| {
            let runs: Vec<_> = carries
                .into_iter()
                .map(|carry| {
                    let begin = &begin;
                    scope.spawn(move || {
                        begin.wait();
                        carry_now(carry)
                    })
                })
                .collect();
            runs.into_iter()
                .map(|run| run.join().expect("carry thread"))
                .collect()
        });
        assert!(outcomes.iter().any(Result::is_ok));
        for rejected in outcomes.iter().filter_map(|outcome| outcome.as_ref().err()) {
            assert_eq!(
                rejected.to_string(),
                "another launcher is using this shader cache"
            );
        }

        let carried = files_under(&renewed)?;
        assert_eq!(
            carried
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            [
                "pipelines/created-pipelines.bin",
                "pipelines/created-shaders.bin"
            ]
        );
        let launcher = carried[0].1[0];
        assert!((1..=8).contains(&launcher));
        for (name, raw_bytes) in &carried {
            assert_eq!(raw_bytes.len(), 300_000, "{name}");
            assert!(raw_bytes.iter().all(|byte| *byte == launcher), "{name}");
        }
        Ok(())
    }

    #[test]
    fn a_launch_takes_the_slot_after_a_running_carry_and_keeps_later_carries_out() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let managed = tempdir_result.path().join("LocalAppData/velo");
        let previous = managed.join("cache-v07");
        let renewed = managed.join("cache-v080-a");
        catalog_of(&previous, 7, 4096)?;
        let carry = CatalogCarry::between(&previous, &renewed).context("carry planned")?;

        let (holding, held_slot) = std::sync::mpsc::channel();
        let (resume, stalled) = std::sync::mpsc::channel::<()>();
        let task = CarryJob::spawn(renewed.clone(), Duration::ZERO, COPY_LIMIT, || true, {
            let carry = carry.clone();
            move |current_state| {
                let _ = holding.send(());
                let _ = stalled.recv();
                carry.copy_missing(current_state)
            }
        })?;
        held_slot.recv_timeout(Duration::from_secs(30))?;
        let (launched, launch) = std::sync::mpsc::channel();
        let launcher = {
            let renewed = renewed.clone();
            thread::spawn(move || {
                let claim = launch_into(&renewed, None).claim_within(Duration::from_secs(30));
                let visited = files_under(&renewed).map(|files| files.len());
                let _ = launched.send(visited);
                claim
            })
        };
        assert!(
            launch.recv_timeout(Duration::from_millis(300)).is_err(),
            "the launch went ahead while the carry held the slot"
        );
        resume.send(())?;
        finished(task)?.carried?;
        assert_eq!(
            launch.recv_timeout(Duration::from_secs(30))??,
            2,
            "the launch started before both catalogs were published"
        );
        let running = launcher.join().expect("launch thread")?;

        fs::remove_file(renewed.join("pipelines/created-shaders.bin"))?;
        assert_eq!(
            carry_now(carry.clone()).unwrap_err().to_string(),
            "another launcher is using this shader cache"
        );
        assert_eq!(files_under(&renewed)?.len(), 1);
        assert_eq!(
            launch_into(&renewed, None)
                .claim_within(Duration::from_millis(100))
                .unwrap_err()
                .to_string(),
            "another launcher is using this shader cache"
        );

        drop(running);
        carry_now(carry)?;
        assert_eq!(files_under(&renewed)?.len(), 2);
        Ok(())
    }

    #[test]
    fn only_a_launch_that_carries_sweeps_what_a_crash_left() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let managed = tempdir_result.path().join("LocalAppData/velo");
        let previous = managed.join("cache-v07");
        let renewed = managed.join("cache-v080-a");
        catalog_of(&previous, 7, 4096)?;
        fs::create_dir_all(renewed.join("pipelines"))?;
        let crashed = renewed
            .join("pipelines")
            .join(partial_name(PIPELINE_CATALOG[0], 1, 0));
        let foreign = renewed.join("pipelines/created-shaders.bin.carrying");
        fs::write(&crashed, b"half a copy from a killed launcher")?;
        fs::write(&foreign, b"not a file this launcher names")?;
        let leftovers = files_under(&renewed)?;

        let claim = launch_into(&renewed, None).claim()?;
        claim.carried?;
        assert!(claim._slot.is_some());
        assert_eq!(
            files_under(&renewed)?,
            leftovers,
            "a launch with nothing to carry touched the catalog folder"
        );
        drop(claim._slot);

        let claim = launch_into(&renewed, CatalogCarry::between(&previous, &renewed)).claim()?;
        claim.carried?;
        assert!(!crashed.exists());
        assert_eq!(
            files_under(&renewed)?
                .into_iter()
                .map(|(name, raw_bytes)| (name, raw_bytes.len()))
                .collect::<Vec<_>>(),
            [
                ("pipelines/created-pipelines.bin".to_owned(), 4096),
                ("pipelines/created-shaders.bin".to_owned(), 4096),
                ("pipelines/created-shaders.bin.carrying".to_owned(), 30),
            ]
        );
        Ok(())
    }

    #[test]
    fn a_launch_refuses_when_the_slot_lock_cannot_be_taken() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let managed = tempdir_result.path().join("LocalAppData/velo");
        let renewed = managed.join("cache-v080-a");
        fs::create_dir_all(slot_lock_path(&renewed)?)?;
        assert!(
            launch_into(&renewed, None)
                .claim_within(Duration::from_millis(100))
                .is_err(),
            "a lock that cannot be opened must not let the launch through"
        );
        fs::remove_dir(slot_lock_path(&renewed)?)?;

        let retained = held(&renewed)?;
        assert_eq!(
            launch_into(&renewed, None)
                .claim_within(Duration::from_millis(100))
                .unwrap_err()
                .to_string(),
            "another launcher is using this shader cache"
        );
        drop(retained);
        assert!(launch_into(&renewed, None).claim()?._slot.is_some());

        #[cfg(unix)]
        {
            let linked = managed.join("cache-v080-b");
            fs::create_dir_all(tempdir_result.path().join("elsewhere"))?;
            std::os::unix::fs::symlink(tempdir_result.path().join("elsewhere"), &linked)?;
            let claim = launch_into(&linked, None).claim()?;
            assert!(claim._slot.is_none() && claim.carried.is_ok());
            assert!(!slot_lock_path(&linked)?.exists());
        }
        Ok(())
    }

    #[test]
    fn a_stalled_carry_keeps_the_slot_through_stop_and_never_publishes_after_it() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let managed = tempdir_result.path().join("LocalAppData/velo");
        let previous = managed.join("cache-v07");
        let renewed = managed.join("cache-v080-a");
        catalog_of(&previous, 7, 3 << 20)?;
        let carry = CatalogCarry::between(&previous, &renewed).context("carry planned")?;

        let (task, resume) = CarryJob::stalled(carry.clone(), COPY_LIMIT)?;
        let requested = Instant::now();
        let task = task
            .stop()
            .expect_err("stop reported a stalled carry as finished");
        assert!(requested.elapsed() >= STOP_WAIT);
        assert_eq!(
            launch_into(&renewed, None)
                .claim_within(Duration::from_millis(100))
                .unwrap_err()
                .to_string(),
            "another launcher is using this shader cache",
            "the slot was handed over while the stopped carry still owned it"
        );

        resume.send(())?;
        let claim = finished(task)?;
        assert_eq!(
            claim.carried.unwrap_err().to_string(),
            "the pipeline catalog copy was cancelled"
        );
        assert_eq!(files_under(&renewed)?, [], "a stopped carry published");
        drop(claim._slot);
        assert!(launch_into(&renewed, None).claim()?._slot.is_some());
        carry_now(carry)?;
        assert_eq!(files_under(&renewed)?.len(), 2);
        Ok(())
    }

    #[test]
    fn a_carry_past_its_deadline_publishes_nothing_even_unpolled() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let managed = tempdir_result.path().join("LocalAppData/velo");
        let previous = managed.join("cache-v07");
        let renewed = managed.join("cache-v080-a");
        catalog_of(&previous, 7, 4096)?;
        let carry = CatalogCarry::between(&previous, &renewed).context("carry planned")?;

        let (task, resume) = CarryJob::stalled(carry, Duration::from_millis(50))?;
        thread::sleep(Duration::from_millis(100));
        resume.send(())?;
        let claim = finished(task)?;
        assert_eq!(
            claim.carried.unwrap_err().to_string(),
            "the pipeline catalog copy did not finish in time"
        );
        assert_eq!(files_under(&renewed)?, []);

        let into = renewed.join(PIPELINE_CATALOG_DIR);
        fs::create_dir_all(&into)?;
        let partial = next_partial(&into, PIPELINE_CATALOG[0]);
        let source = previous
            .join(PIPELINE_CATALOG_DIR)
            .join(PIPELINE_CATALOG[0]);
        stage_catalog_file(&source, &partial, &live_state())?;
        assert_eq!(
            CarryState::until(Instant::now())
                .publish(&partial, &into.join(PIPELINE_CATALOG[0]))
                .unwrap_err()
                .to_string(),
            "the pipeline catalog copy did not finish in time"
        );
        assert_eq!(
            files_under(&renewed)?,
            [],
            "a staged copy published past its deadline"
        );
        Ok(())
    }

    fn outlive(task: &CarryJob) {
        while task.state.live().is_ok() {
            thread::sleep(RETRY_PAUSE);
        }
    }

    #[test]
    fn a_claim_won_after_its_deadline_frees_the_slot_and_is_never_handed_off() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let renewed = tempdir_result.path().join("LocalAppData/velo/cache-v080-a");
        let expired = CarryState::until(Instant::now());
        assert_eq!(
            SlotLock::claim(&renewed, Instant::now() + COPY_LIMIT, &expired)
                .unwrap_err()
                .to_string(),
            "the pipeline catalog copy did not finish in time"
        );
        drop(held(&renewed)?);

        let (holding, held_slot) = std::sync::mpsc::channel();
        let (resume, stalled) = std::sync::mpsc::channel::<()>();
        let task = CarryJob::spawn(
            renewed.clone(),
            Duration::ZERO,
            Duration::from_millis(50),
            || true,
            move |_| {
                let _ = holding.send(());
                let _ = stalled.recv();
                Ok(())
            },
        )?;
        held_slot.recv_timeout(Duration::from_secs(30))?;
        outlive(&task);
        resume.send(())?;
        assert_eq!(
            task.hand_off(Instant::now() + Duration::from_secs(30))
                .unwrap_err()
                .to_string(),
            "the shader cache did not respond in time"
        );
        drop(held(&renewed)?);
        Ok(())
    }

    #[test]
    fn catalog_discovery_runs_in_the_worker_under_its_deadline() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let local = root.join("LocalAppData");
        let previous = local.join("velo/cache-v07");
        let renewed = local.join("velo/cache-v080-a");
        fs::create_dir_all(&previous)?;
        let mut config = VeloConfig::default();
        let planned = plan_rotation_from_v070_to_v080(root, &local, &mut config)
            .carry
            .context("the carry was not planned before any catalog existed")?;
        catalog_of(&previous, 7, 4096)?;
        let claim = LaunchSlot::of(root, &config, Some(&local), Some(planned))
            .context("managed slot")?
            .claim()?;
        claim.carried?;
        assert_eq!(files_under(&renewed)?.len(), 2);
        drop(claim._slot);

        let caller = thread::current().id();
        let (visited, discovering) = std::sync::mpsc::channel();
        let (resume, stalled) = std::sync::mpsc::channel::<()>();
        let task = CarryJob::spawn(
            renewed.clone(),
            Duration::ZERO,
            Duration::from_millis(50),
            move || {
                let _ = visited.send(thread::current().id());
                let _ = stalled.recv();
                true
            },
            |_| Ok(()),
        )?;
        assert_ne!(discovering.recv_timeout(Duration::from_secs(30))?, caller);
        outlive(&task);
        resume.send(())?;
        assert_eq!(
            finished(task).unwrap_err().to_string(),
            "the pipeline catalog copy did not finish in time"
        );
        drop(held(&renewed)?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_slot_that_fails_its_safety_check_never_runs_the_carry() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let managed = tempdir_result.path().join("LocalAppData/velo");
        let previous = managed.join("cache-v07");
        catalog_of(&previous, 7, 4096)?;
        let elsewhere = tempdir_result.path().join("elsewhere");
        fs::create_dir_all(&elsewhere)?;
        let linked = managed.join("cache-v080-b");
        std::os::unix::fs::symlink(&elsewhere, &linked)?;
        let run_on = |slot: &Path| -> Result<(LaunchClaim, bool)> {
            let ran = Arc::new(AtomicBool::new(false));
            let task = CarryJob::spawn(slot.into(), Duration::ZERO, COPY_LIMIT, || true, {
                let ran = ran.clone();
                move |_| {
                    ran.store(true, Ordering::SeqCst);
                    Ok(())
                }
            })?;
            let claim = finished(task)?;
            Ok((claim, ran.load(Ordering::SeqCst)))
        };

        let (claim, ran) = run_on(&linked)?;
        assert!(!ran, "carry work ran without the slot lock");
        assert!(claim._slot.is_none() && claim.carried.is_ok());
        assert!(!slot_lock_path(&linked)?.exists());
        launch_into(&linked, CatalogCarry::between(&previous, &linked))
            .claim()?
            .carried?;
        assert_eq!(files_under(&elsewhere)?, []);

        let (claim, ran) = run_on(&managed.join("cache-v080-a"))?;
        assert!(ran && claim._slot.is_some());
        Ok(())
    }

    #[test]
    fn a_cancel_between_staging_and_publishing_drops_the_staged_copy() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let slot = tempdir_result.path().join("cache-v080-a");
        let into = slot.join("pipelines");
        fs::create_dir_all(&into)?;
        let source = tempdir_result.path().join("old.bin");
        fs::write(&source, b"carried from the old slot")?;
        let target = into.join(PIPELINE_CATALOG[0]);
        let current_state = live_state();

        let partial = next_partial(&into, PIPELINE_CATALOG[0]);
        stage_catalog_file(&source, &partial, &current_state)?;
        current_state.cancelled.store(true, Ordering::SeqCst);
        assert_eq!(
            current_state
                .publish(&partial, &target)
                .unwrap_err()
                .to_string(),
            "the pipeline catalog copy was cancelled"
        );
        assert_eq!(files_under(&slot)?, []);
        assert_eq!(
            stage_catalog_file(&source, &partial, &current_state)
                .unwrap_err()
                .to_string(),
            "the pipeline catalog copy was cancelled"
        );
        assert_eq!(files_under(&slot)?, []);
        Ok(())
    }

    #[test]
    fn a_legacy_cache_carry_survives_a_save_and_runs_on_the_retry() -> Result<()> {
        for prior in ["velo/cache-v06", "velo-epoch3-frontier/cache-v06"] {
            let tempdir_result = tempfile::tempdir()?;
            let root = tempdir_result.path();
            let local = root.join("LocalAppData");
            let previous = local.join(prior);
            slot_with_catalog_and_blobs(&previous)?;
            let old_files = files_under(&previous)?;
            let renewed = local.join("velo/cache-v080-a");
            let planned = CatalogCarry {
                from: previous.clone(),
                into: renewed.clone(),
            };
            let mut config = VeloConfig::default();

            let rotated = plan_rotation_from_v070_to_v080(root, &local, &mut config);
            assert_eq!(rotated.carry, Some(planned.clone()), "{prior}");
            assert_eq!(old_cache_dir(root, &config, Some(&local)), None, "{prior}");

            let mut reopened = reload(&config);
            let retried = reconcile_cache_epoch(
                root,
                &mut reopened,
                shaders("v0.8.0", Some("v080-a"), Some("bb")),
                Some(&local),
            );
            assert!(!retried.changed, "{prior}");
            assert_eq!(
                retried.carry,
                Some(planned),
                "{prior}: the carry did not survive the save"
            );
            assert_eq!(
                old_cache_dir(root, &reopened, Some(&local)),
                None,
                "{prior}"
            );

            let claim = LaunchSlot::of(root, &reopened, Some(&local), retried.carry)
                .context("managed slot")?
                .claim()?;
            claim.carried?;
            assert_eq!(
                files_under(&renewed)?,
                [
                    (
                        "pipelines/created-pipelines.bin".to_owned(),
                        b"VICPSOS1 pipeline list".to_vec()
                    ),
                    (
                        "pipelines/created-shaders.bin".to_owned(),
                        b"shader container list".to_vec()
                    ),
                ],
                "{prior}"
            );
            assert_eq!(files_under(&previous)?, old_files, "{prior}");
            drop(claim._slot);

            let mut settled = reload(&reopened);
            let again = reconcile_cache_epoch(
                root,
                &mut settled,
                shaders("v0.8.0", Some("v080-a"), Some("bb")),
                Some(&local),
            );
            let carried = files_under(&renewed)?;
            let claim = LaunchSlot::of(root, &settled, Some(&local), again.carry)
                .context("managed slot")?
                .claim()?;
            claim.carried?;
            assert_eq!(files_under(&renewed)?, carried, "{prior}");
        }
        Ok(())
    }

    #[test]
    fn rotation_carries_only_the_pipeline_catalog_into_the_fresh_slot() -> Result<()> {
        for prior in [
            "velo/cache-v07",
            "velo/cache-v06",
            "velo-epoch3-frontier/cache-v06",
        ] {
            let tempdir_result = tempfile::tempdir()?;
            let root = tempdir_result.path();
            let local = root.join("LocalAppData");
            let previous = local.join(prior);
            slot_with_catalog_and_blobs(&previous)?;
            let old_files = files_under(&previous)?;
            let mut config = VeloConfig::default();

            let rotated = rotate_from_v070_to_v080(root, &local, &mut config);
            assert!(rotated.changed, "{prior}");
            let renewed = local.join("velo/cache-v080-a");
            assert_eq!(resolved_cache_dir(root, &config, Some(&local)), renewed);
            assert_eq!(config.meta.cache_slot, "v080-a");
            assert_eq!(config.meta.cache_epoch, "v070-a", "{prior}");
            assert_eq!(config.meta.shader_hash, "aa", "{prior}");
            assert_eq!(
                files_under(&renewed)?,
                [
                    (
                        "pipelines/created-pipelines.bin".to_owned(),
                        b"VICPSOS1 pipeline list".to_vec()
                    ),
                    (
                        "pipelines/created-shaders.bin".to_owned(),
                        b"shader container list".to_vec()
                    ),
                ],
                "{prior}"
            );
            assert_eq!(files_under(&previous)?, old_files, "{prior}");
        }
        Ok(())
    }

    #[test]
    fn rotation_never_overwrites_a_catalog_file_the_fresh_slot_already_has() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let local = root.join("LocalAppData");
        slot_with_catalog_and_blobs(&local.join("velo/cache-v07"))?;
        let renewed = local.join("velo/cache-v080-a");
        fs::create_dir_all(renewed.join("pipelines"))?;
        fs::write(
            renewed.join("pipelines/created-pipelines.bin"),
            b"written by v0.8.0",
        )?;
        fs::write(
            renewed
                .join("pipelines")
                .join(partial_name(PIPELINE_CATALOG[1], 1, 0)),
            b"half a copy from a crashed run",
        )?;
        let mut config = VeloConfig::default();

        assert!(rotate_from_v070_to_v080(root, &local, &mut config).changed);
        assert_eq!(
            files_under(&renewed)?,
            [
                (
                    "pipelines/created-pipelines.bin".to_owned(),
                    b"written by v0.8.0".to_vec()
                ),
                (
                    "pipelines/created-shaders.bin".to_owned(),
                    b"shader container list".to_vec()
                ),
            ]
        );
        Ok(())
    }

    #[test]
    fn rotation_without_a_usable_catalog_still_starts_the_fresh_slot() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let local = root.join("LocalAppData");
        let previous = local.join("velo/cache-v07");
        fs::create_dir_all(previous.join("pipelines"))?;
        fs::write(previous.join("pack.data"), b"cached")?;
        fs::write(
            previous.join("pipelines/created-shaders.bin"),
            b"shader container list",
        )?;
        #[cfg(unix)]
        {
            fs::write(root.join("elsewhere.bin"), b"not a catalog")?;
            std::os::unix::fs::symlink(
                root.join("elsewhere.bin"),
                previous.join("pipelines/created-pipelines.bin"),
            )?;
        }
        let mut config = VeloConfig::default();

        let rotated = rotate_from_v070_to_v080(root, &local, &mut config);
        assert!(rotated.changed);
        let renewed = local.join("velo/cache-v080-a");
        assert_eq!(resolved_cache_dir(root, &config, Some(&local)), renewed);
        assert_eq!(old_cache_dir(root, &config, Some(&local)), Some(previous));
        let carried: Vec<String> = files_under(&renewed)?
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        #[cfg(unix)]
        assert_eq!(carried, [String::new(); 0]);
        #[cfg(not(unix))]
        assert_eq!(carried, ["pipelines/created-shaders.bin"]);

        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let local = root.join("LocalAppData");
        let mut config = VeloConfig::default();
        assert!(rotate_from_v070_to_v080(root, &local, &mut config).changed);
        assert_eq!(config.meta.cache_slot, "v080-a");
        assert!(!local.join("velo/cache-v080-a").exists());
        Ok(())
    }

    #[test]
    fn reconciling_addons_moves_built_in_ids_out_of_extra_ids() {
        let mut config = VeloConfig::default();
        config.addons.extra_ids = vec![
            "9plvssh8849x, custom77".into(),
            "CUSTOM77".into(),
            "none".into(),
            "9PN4LLBR8RCH".into(),
        ];
        canonicalize_addons(&mut config);
        assert!(config.addons.ultimate_edition && config.addons.vice_city_pack);
        assert_eq!(config.addons.extra_ids, ["CUSTOM77"]);

        let mut config = VeloConfig::default();
        config.addons.extra_ids = vec!["9PLVSSH8849X".into(), "CUSTOM77".into()];
        config
            .overrides
            .insert("velo_owned".into(), "9PN4LLBR8RCH".into());
        config.overrides.insert("VELO_KEEP".into(), "1".into());
        assert!(!addon_owned(&config, ADDON_VICE_CITY_PACK));
        reconcile_addons(&mut config);
        assert!(config.addons.ultimate_edition && !config.addons.vice_city_pack);
        assert!(!addon_owned(&config, ADDON_VICE_CITY_PACK));
        assert_eq!(config.addons.extra_ids, ["CUSTOM77"]);
        assert_eq!(config.overrides.keys().collect::<Vec<_>>(), ["VELO_KEEP"]);

        let mut config = VeloConfig::default();
        config.addons.extra_ids = vec!["9PLVSSH8849X".into(), "CUSTOM77".into()];
        reconcile_addons(&mut config);
        assert!(config.addons.vice_city_pack && !config.addons.ultimate_edition);
        assert_eq!(config.owned_addon_ids(), ["9PLVSSH8849X", "CUSTOM77"]);
        assert_eq!(config.addons.extra_ids, ["CUSTOM77"]);
    }

    #[test]
    fn a_custom_cache_folder_gets_no_catalog_copied_beside_it() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let local = root.join("LocalAppData");
        slot_with_catalog_and_blobs(&local.join("velo/cache-v07"))?;
        let mut config = VeloConfig::default();
        config.meta.cache_dir = root.join("mine").to_string_lossy().into_owned();
        let rotated = rotate_from_v070_to_v080(root, &local, &mut config);
        assert!(rotated.changed && rotated.carry.is_none());
        assert!(!local.join("velo/cache-v080-a").exists());
        assert!(LaunchSlot::of(root, &config, Some(&local), None).is_none());
        assert_eq!(
            fs::read_dir(local.join("velo"))?.count(),
            1,
            "a custom cache folder gets no slot lock"
        );
        Ok(())
    }
}

#[test]
fn option_domains_and_overrides() -> Result<()> {
    let load_result = legacy::load()?;
    for (k, [_default, pattern]) in &load_result.plan.options {
        regex::Regex::new(pattern).with_context(|| k.clone())?;
    }
    let tempdir_result = tempfile::tempdir()?;
    let mut host = Host {
        logical: 12,
        ..Default::default()
    };
    host.gpu.vendor = Some(0x1002);
    host.inherited.insert("VELO_TABLE_MEMO".into(), "9".into());
    host.inherited.insert("VELO_OTHER".into(), "stray".into());
    let environment = overrides(&Ini::decode(
        b"Other=x=y\rVELO_FRAME_RATE=165\nFOO=rm\nfoo=\n9bad=1\nVELO_UNKNOWN=works # note",
    )?);
    let (actual, warnings) = scoped_env(
        tempdir_result.path(),
        &load_result,
        &Map::new(),
        &Map::new(),
        &environment,
        &host,
    )?;
    assert_eq!(actual["VELO_FRAME_RATE"], "165");
    assert_eq!(actual["OTHER"], "x=y");
    assert_eq!(actual["VELO_SUBRENDER_WORKERS"], "5");
    assert_eq!(actual["VELO_UNKNOWN"], "works");
    assert_eq!(actual["VELO_TABLE_MEMO"], "9");
    assert_eq!(actual["VELO_RT_OWN_COMPACTION"], "0");
    assert!(
        !actual.contains_key("FOO")
            && !actual.contains_key("9BAD")
            && !actual.contains_key("VELO_OTHER")
    );
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("VELO_UNKNOWN"))
    );
    Ok(())
}

#[test]
fn legacy_rr_rt_blend_off_exports_explicit_off_and_auto_omits() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let load_result = legacy::load()?;
    let host = Host::default();
    let game = Map::from([("upscaler".into(), "dlss-rr".into())]);

    let mut opts_off = load_result.plan.shipped.clone();
    opts_off.insert("rr_rt_blend".into(), "off".into());
    let (got_off, _) = scoped_env(
        tempdir_result.path(),
        &load_result,
        &opts_off,
        &game,
        &Map::new(),
        &host,
    )?;
    assert_eq!(
        got_off.get("VELO_RR_RT_BLEND").map(String::as_str),
        Some("off")
    );
    assert_eq!(
        got_off.get("VELO_RR_HIT_DISTANCE").map(String::as_str),
        Some("1")
    );

    let mut opts_auto = load_result.plan.shipped.clone();
    opts_auto.insert("rr_rt_blend".into(), "auto".into());
    let (got_auto, _) = scoped_env(
        tempdir_result.path(),
        &load_result,
        &opts_auto,
        &game,
        &Map::new(),
        &host,
    )?;
    assert!(!got_auto.contains_key("VELO_RR_RT_BLEND"));
    Ok(())
}

#[test]
fn low_spec_preset_preserves_explicit_memory_overrides_only() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let host = Host::default();

    let mut config = VeloConfig::default();
    config.apply_profile("low-spec")?;
    assert_eq!(config.graphics.stream_budget, 3600);
    assert_eq!(config.graphics.upscaler, "dlss");
    assert_eq!(config.graphics.upscaler_mode, "quality");
    assert_eq!(config.graphics.rr_rt_blend, "off");

    let (environment, _) = v07_env(root, &config, &host)?;
    // MIMALLOC_PURGE_DELAY stays unset so the engine's <=16 GiB detector uses 10 ms.
    assert!(!environment.contains_key("MIMALLOC_PURGE_DELAY"));
    assert!(!environment.contains_key("VELO_LARGE_PAGES"));

    // User [overrides] always wins (empty value unsets cleanly)
    config
        .overrides
        .insert("MIMALLOC_PURGE_DELAY".into(), "10".into());
    config
        .overrides
        .insert("VELO_LARGE_PAGES".into(), String::new());
    let (overridden, _) = v07_env(root, &config, &host)?;
    assert_eq!(
        overridden.get("MIMALLOC_PURGE_DELAY").map(String::as_str),
        Some("10")
    );
    assert!(!overridden.contains_key("VELO_LARGE_PAGES"));

    // Switching away from low-spec stops exporting those vars
    config.overrides.clear();
    config.apply_profile("ps5-pro")?;
    let (ps5_environment, _) = v07_env(root, &config, &host)?;
    assert!(!ps5_environment.contains_key("MIMALLOC_PURGE_DELAY"));
    assert!(!ps5_environment.contains_key("VELO_LARGE_PAGES"));
    Ok(())
}

#[test]
fn v07_keeps_xess_fg_and_dlss_nr_in_the_config() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let host = Host::default();

    // Default config leaves VELO_DLSS_NR and VELO_XESS_FG unset.
    let velo_config = VeloConfig::default();
    let (base_environment, _) = v07_env(root, &velo_config, &host)?;
    assert!(!base_environment.contains_key("VELO_DLSS_NR"));
    assert!(!base_environment.contains_key("VELO_XESS_FG"));

    // XeSS FG is menu-owned in velo.toml; v07_env never exports locking VELO_XESS_FG.
    for fg in ["off", "2x", "3x", "4x", "6x"] {
        let mut config = VeloConfig::default();
        config.graphics.frame_generator = "xess".into();
        config.graphics.frame_generation = fg.into();
        config.graphics.xess_fg = "auto".into();
        let (environment, _) = v07_env(root, &config, &host)?;
        assert!(
            !environment.contains_key("VELO_XESS_FG"),
            "must not lock VELO_XESS_FG for {fg}"
        );
    }

    // Opt-in DLSS 5 and installed SDK binaries do not inject engine settings.
    let nr_folder = root.join("dlssnr");
    fs::create_dir_all(&nr_folder)?;
    fs::write(nr_folder.join("nvngx_dlssnr.dll"), b"signed")?;
    let mut config = VeloConfig::default();
    config.graphics.dlss_nr = true;
    config.graphics.dlss_nr_build = "fp8".into();
    let (environment, _) = v07_env(root, &config, &host)?;
    assert!(!environment.contains_key("VELO_DLSS_NR"));
    assert!(!environment.contains_key("VELO_DLSS_NR_BUILD"));
    assert!(!environment.contains_key("VELO_DLSS_NR_PATH"));
    Ok(())
}

#[test]
fn v07_env_exports_bootstrap_paths_beer_rr_guards_and_explicit_overrides_only() -> Result<()> {
    use velo_settings_core::{
        registry::{Kind, REGISTRY},
        toml::VeloDoc,
    };

    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let mut document = VeloDoc::new();
    for definition in REGISTRY {
        let value = match definition.kind {
            Kind::Bool if definition.default == "on" => "off",
            Kind::Bool => "on",
            Kind::Enum(choices) => choices
                .iter()
                .find(|choice| choice.text != definition.default)
                .map_or(definition.default, |choice| choice.text),
            _ => definition.default,
        };
        document.set(definition.section, definition.key, value);
    }
    document.set("display", "monitor", "2");
    document.set("addons", "extra_ids", "ABCD1234");
    let mut config = VeloConfig::from_document(document);
    let mut host = Host::default();
    host.gpu.refresh = Some(144);
    host.inherited.insert("VELO_HDR".into(), "1".into());
    let (variables, _) = v07_env(root, &config, &host)?;
    assert_eq!(
        variables.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "VELO_CACHE_DIR",
            "VELO_DATA_DIR",
            "VELO_RR_RAW",
            "VELO_RR_RT_BLEND"
        ]
    );
    config.edit_document(|document| document.set("graphics", "rr_raw", "off"));
    let (variables, _) = v07_env(root, &config, &host)?;
    assert_eq!(
        variables.keys().map(String::as_str).collect::<Vec<_>>(),
        ["VELO_CACHE_DIR", "VELO_DATA_DIR"]
    );
    config.overrides.insert("VELO_HDR".into(), "1".into());
    config.overrides.insert("VELO_CACHE_DIR".into(), "".into());
    let (variables, _) = v07_env(root, &config, &host)?;
    assert_eq!(
        variables.keys().map(String::as_str).collect::<Vec<_>>(),
        ["VELO_DATA_DIR", "VELO_HDR"]
    );
    assert_eq!(variables["VELO_HDR"], "1");
    Ok(())
}

#[test]
fn v07_env_leaves_the_mvfg_choice_to_velo_toml() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let config = VeloConfig::from_document(velo_settings_core::toml::VeloDoc::parse(
        "[graphics]\nfg_backend = \"mvfg\"\nfg_multiplier = \"3x\"\n",
    ));
    assert_eq!(config.graphics.frame_generator, "mvfg");
    assert_eq!(config.graphics.frame_generation, "3x");
    let (variables, _) = v07_env(folder.path(), &config, &Host::default())?;
    for variable in ["VELO_FG_BACKEND", "VELO_FRAME_GENERATOR"] {
        assert_eq!(variables.get(variable), None, "{variable}");
    }
    Ok(())
}

#[test]
fn v07_env_sets_mimalloc_large_pages_by_default_and_respects_overrides_and_low_memory() -> Result<()>
{
    let folder = tempfile::tempdir()?;
    let root = folder.path();

    // Default config + 32 GiB RAM: MIMALLOC_ALLOW_LARGE_OS_PAGES=1, VELO_GUEST_LARGE_PAGES unset.
    let mut config = VeloConfig::default();
    let mut host = Host::default();
    host.ram = 32768;
    let (variables, _) = v07_env(root, &config, &host)?;
    assert_eq!(
        variables
            .get("MIMALLOC_ALLOW_LARGE_OS_PAGES")
            .map(String::as_str),
        Some("1")
    );
    assert!(!variables.contains_key("VELO_GUEST_LARGE_PAGES"));

    // Explicit parent env =0 is respected (never overwritten with 1).
    let mut host_zero = Host {
        ram: 32768,
        ..Default::default()
    };
    host_zero
        .inherited
        .insert("MIMALLOC_ALLOW_LARGE_OS_PAGES".into(), "0".into());
    let (variables, _) = v07_env(root, &config, &host_zero)?;
    assert_eq!(
        variables
            .get("MIMALLOC_ALLOW_LARGE_OS_PAGES")
            .map(String::as_str),
        Some("0")
    );

    // Explicit [overrides] =0 and ="" override both default and inherited parent env.
    config
        .overrides
        .insert("MIMALLOC_ALLOW_LARGE_OS_PAGES".into(), "0".into());
    let (variables, _) = v07_env(root, &config, &host)?;
    assert_eq!(
        variables
            .get("MIMALLOC_ALLOW_LARGE_OS_PAGES")
            .map(String::as_str),
        Some("0")
    );
    config
        .overrides
        .insert("MIMALLOC_ALLOW_LARGE_OS_PAGES".into(), String::new());
    let (variables, _) = v07_env(root, &config, &host_zero)?;
    assert!(!variables.contains_key("MIMALLOC_ALLOW_LARGE_OS_PAGES"));

    // Explicit VELO_GUEST_LARGE_PAGES override is honored.
    config.overrides.clear();
    config
        .overrides
        .insert("VELO_GUEST_LARGE_PAGES".into(), "off".into());
    let (variables, _) = v07_env(root, &config, &host)?;
    assert_eq!(
        variables.get("VELO_GUEST_LARGE_PAGES").map(String::as_str),
        Some("off")
    );

    // low_memory = "on" prefers conservative 4 KiB paging (omits default =1).
    config.overrides.clear();
    config.graphics.low_memory = "on".into();
    let (variables, _) = v07_env(root, &config, &host)?;
    assert!(!variables.contains_key("MIMALLOC_ALLOW_LARGE_OS_PAGES"));

    // Explicit [overrides] =1 still wins even when low_memory = "on".
    config
        .overrides
        .insert("MIMALLOC_ALLOW_LARGE_OS_PAGES".into(), "1".into());
    let (variables, _) = v07_env(root, &config, &host)?;
    assert_eq!(
        variables
            .get("MIMALLOC_ALLOW_LARGE_OS_PAGES")
            .map(String::as_str),
        Some("1")
    );

    // low_memory = "auto" on <=16 GiB RAM also omits default =1; low_memory = "off" enables it.
    config.overrides.clear();
    config.graphics.low_memory = "auto".into();
    let mut host_16g = Host::default();
    host_16g.ram = 16384;
    let (variables, _) = v07_env(root, &config, &host_16g)?;
    assert!(!variables.contains_key("MIMALLOC_ALLOW_LARGE_OS_PAGES"));

    config.graphics.low_memory = "off".into();
    let (variables, _) = v07_env(root, &config, &host_16g)?;
    assert_eq!(
        variables
            .get("MIMALLOC_ALLOW_LARGE_OS_PAGES")
            .map(String::as_str),
        Some("1")
    );
    Ok(())
}
