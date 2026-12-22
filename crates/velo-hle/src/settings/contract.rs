use super::apply_startup_with;
use super::hold_resolved_pipeline;
use super::overlay::Preset;
use super::startup_frame_rate;
use super::take_saved;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::thread;

use velo_game::settings::{BLOCK_SIZE, SETTINGS, Target};
use velo_settings_core::pipeline::{
    GpuVendor, NvidiaArch, PipelineIntent, SystemCaps, resolve_pipeline,
};
use velo_settings_core::registry::{
    Backend, BlockKind, Kind, RAW_BLOCK_REGISTRY, REGISTRY, RawBlockDef, SettingDef, SettingId,
    Surface,
};
use velo_settings_core::toml::{VeloDoc, VeloValue, parse_tolerant_bool};

use super::velo_config::{self, StartupEnv, VeloDocument};
use super::{Opt, State, boot, file, state, store};

pub(super) type Observation = BTreeMap<String, String>;

pub(super) const ALL_CAPS: SystemCaps = SystemCaps {
    gpu_vendor: GpuVendor::Nvidia,
    nvidia_arch: NvidiaArch::Blackwell50,
    vram_mib: 32768,
    hags_enabled: true,
    has_streamline_dll: true,
    has_dlssg_dll: true,
    has_mfg_unlocker_dll: true,
    has_xess_fg_dll: true,
    has_dlss5_fp8: true,
    has_dlss5_fp16: true,
    hdr_capable: true,
    vrr_capable: true,
    refresh_hz: Some(240),
};

pub(super) const LAUNCHER_UI_ONLY: &[&str] = &["updates.check_on_startup", "updates.channel"];
/// Genuine metadata/preset-selector rows: selecting one in F10 stamps the preset's
/// quality keys, whereas on boot the individual quality keys drive engine state.
pub(super) const METADATA_SELECTOR_ROWS: &[&str] = &["meta.profile"];

const NR_ON: &[(&str, &str, &str)] = &[("graphics", "dlss_nr", "true")];

const PREREQUISITES: &[(&str, &[(&str, &str, &str)])] = &[
    ("dlss_nr_intensity", NR_ON),
    ("dlss_nr_structure", NR_ON),
    ("dlss_nr_tone", NR_ON),
    ("dlss_nr_skin", NR_ON),
    ("dlss_nr_build", NR_ON),
];

pub(super) fn typed(definition: &SettingDef, contents: &str) -> Option<VeloValue> {
    match definition.kind {
        Kind::Bool => parse_tolerant_bool(contents).map(VeloValue::Bool),
        Kind::IntRange { .. } => contents.parse().ok().map(VeloValue::Int),
        Kind::FloatStep { .. } => contents.parse().ok().map(VeloValue::Float),
        Kind::Text if definition.id == SettingId::ExtraIds => Some(VeloValue::Array(
            contents
                .split(',')
                .filter(|identifier| !identifier.is_empty())
                .map(|identifier| VeloValue::Str(identifier.to_owned()))
                .collect(),
        )),
        Kind::Enum(_) | Kind::Text => Some(VeloValue::Str(contents.to_owned())),
    }
}

pub(super) fn dense_defaults() -> VeloDoc {
    let mut document = VeloDoc::new();
    for definition in REGISTRY {
        if let Some(value) = typed(definition, definition.default) {
            document.set(definition.section, definition.key, value);
        }
    }
    document
}

pub(super) fn variants(definition: &SettingDef) -> Vec<String> {
    let candidates: Vec<String> = match definition.kind {
        Kind::Bool => vec!["true".into(), "false".into()],
        Kind::Enum(choices) => choices
            .iter()
            .map(|choice| choice.text.to_owned())
            .collect(),
        Kind::IntRange {
            min: minimum,
            max: maximum,
            step,
            ..
        } => [
            minimum,
            maximum,
            minimum + step,
            maximum - step,
            (minimum + maximum) / 2 / step * step,
            0,
            30,
            40,
            60,
            90,
            120,
            144,
            240,
            4096,
            8192,
        ]
        .iter()
        .map(i64::to_string)
        .collect(),
        Kind::FloatStep { values } => values.iter().map(f64::to_string).collect(),
        Kind::Text if definition.id == SettingId::ExtraIds => {
            vec!["9AAA".into(), "9AAA,9BBB".into()]
        }
        Kind::Text => vec!["DELL U2723QE".into(), "Generic PnP Monitor 2".into()],
    };
    let default = typed(definition, definition.default);
    let mut visited: Vec<VeloValue> = Vec::new();
    candidates
        .into_iter()
        .filter(|contents| definition.accepts(contents))
        .filter(|contents| {
            let value = typed(definition, contents);
            let renewed =
                value.is_some() && value != default && !visited.contains(value.as_ref().unwrap());
            if let Some(value) = value.filter(|_| renewed) {
                visited.push(value);
            }
            renewed
        })
        .collect()
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Row {
    Setting(&'static SettingDef),
    Raw(&'static RawBlockDef),
}

impl Row {
    pub(super) fn all() -> impl Iterator<Item = Row> {
        REGISTRY
            .iter()
            .map(Row::Setting)
            .chain(RAW_BLOCK_REGISTRY.iter().map(Row::Raw))
    }

    pub(super) fn section(self) -> &'static str {
        match self {
            Row::Setting(definition) => definition.section,
            Row::Raw(_) => "raw_block",
        }
    }

    pub(super) fn key(self) -> &'static str {
        match self {
            Row::Setting(definition) => definition.key,
            Row::Raw(raw_value) => raw_value.key,
        }
    }

    pub(super) fn location(self) -> String {
        format!("{}.{}", self.section(), self.key())
    }

    pub(super) fn typed(self, contents: &str) -> Option<VeloValue> {
        match self {
            Row::Setting(definition) => typed(definition, contents),
            Row::Raw(raw_value) if raw_value.kind == BlockKind::Bool => {
                parse_tolerant_bool(contents).map(VeloValue::Bool)
            }
            Row::Raw(_) => Some(VeloValue::Str(contents.to_owned())),
        }
    }

    pub(super) fn variants(self) -> Vec<String> {
        match self {
            Row::Setting(definition) => variants(definition),
            Row::Raw(raw_value) => raw_value
                .choices
                .iter()
                .map(|choice| choice.text.to_owned())
                .filter(|contents| raw_value.accepts(contents))
                .collect(),
        }
    }

    pub(super) fn baseline(self) -> VeloDoc {
        let mut document = dense_defaults();
        let needs = PREREQUISITES
            .iter()
            .find(|(lookup_key, _)| *lookup_key == self.key())
            .map_or(&[][..], |(_, needs)| *needs);
        for (section, lookup_key, value) in needs {
            let needed = REGISTRY
                .iter()
                .find(|registry| registry.section == *section && registry.key == *lookup_key)
                .expect("prerequisite row");
            document.set(
                section,
                lookup_key,
                typed(needed, value).expect("prerequisite value"),
            );
        }
        document
    }

    pub(super) fn with(self, contents: &str) -> VeloDoc {
        let mut document = self.baseline();
        document.set(
            self.section(),
            self.key(),
            self.typed(contents).expect("variant value"),
        );
        document
    }
}

fn applied(
    games: &[(String, String)],
    pipeline_environment: &[(&'static str, String)],
) -> Vec<(String, String)> {
    let mut opts: Vec<Opt> = SETTINGS
        .iter()
        .map(|definition| Opt {
            def: definition,
            wanted: None,
            running: None,
            launch_value: None,
            queued: None,
            title: None,
            env: None,
        })
        .collect();
    let mut output = Vec::new();
    for (lookup_key, value) in games {
        let Some(this_opts) = opts.iter_mut().find(|option| option.def.key == lookup_key) else {
            output.push((format!("unknown {lookup_key}"), value.clone()));
            continue;
        };
        if !take_saved(this_opts, value) {
            output.push((format!("rejected {lookup_key}"), value.clone()));
        }
    }
    hold_resolved_pipeline(&mut opts, |variable| {
        pipeline_environment
            .iter()
            .find(|(name, _)| *name == variable)
            .map(|(_, value)| value.clone())
    });
    apply_startup_with(&mut opts, |_, _| {});
    output.extend(opts.iter().map(|option| {
        (
            format!("apply {}", option.def.key),
            format!("{:?}", option.written()),
        )
    }));
    output.push((
        "apply startup_frame_rate".into(),
        format!("{:?}", startup_frame_rate(&opts)),
    ));
    output
}

pub(super) fn observe(contents: &str) -> Observation {
    let document = VeloDocument::from_file_text(contents);
    let canonical = document.canonical_doc();
    let mut visited = Observation::new();
    let chosen_plan = velo_config::build_startup_plan(&document, false);
    for change in chosen_plan.resolve(|_| false) {
        let (variable, value) = match change {
            StartupEnv::Unset(variable) => (variable, "<unset>".to_owned()),
            StartupEnv::Override(variable, value) => (variable, value),
            StartupEnv::Menu(variable, value) => (variable.to_owned(), value),
        };
        visited.insert(format!("env {variable}"), value);
    }
    visited.insert(
        "plan heatwave_off".into(),
        chosen_plan.heatwave_off.to_string(),
    );
    visited.insert(
        "plan stream_budget_mb".into(),
        format!("{:?}", chosen_plan.stream_budget_mb),
    );
    visited.insert(
        "plan card_budget_mb".into(),
        format!("{:?}", chosen_plan.card_budget_mb),
    );
    visited.insert(
        "plan skodar_at_start".into(),
        chosen_plan.skodar_at_start.to_string(),
    );
    let games = velo_config::read_game_settings(&document);
    visited.extend(
        games
            .iter()
            .map(|(lookup_key, value)| (format!("game {lookup_key}"), value.clone())),
    );
    visited.extend(
        velo_config::read_menu_values(&document)
            .into_iter()
            .map(|(lookup_key, value)| (format!("menu {lookup_key}"), value)),
    );
    let (controls, bindings) = velo_config::read_controls_entries(&document);
    visited.extend(
        controls
            .into_iter()
            .map(|(lookup_key, value)| (format!("controls {lookup_key}"), value)),
    );
    visited.extend(
        bindings
            .into_iter()
            .map(|(lookup_key, value)| (format!("bindings {lookup_key}"), value)),
    );
    visited.insert(
        "achievements".into(),
        format!("{:?}", velo_config::read_achievements_config(&document)),
    );
    for timestamp in boot::raw_stamps(&canonical) {
        visited.insert(
            format!("raw {}@{:#x}", timestamp.key, timestamp.at),
            timestamp.value.to_string(),
        );
    }
    let effective = resolve_pipeline(&PipelineIntent::from_velo(&canonical), &ALL_CAPS);
    visited.insert("pipeline".into(), effective.format_boot_receipt());
    let pipeline_environment =
        boot::pipeline_env(&effective, Path::new("C:/velo-contract-missing"), None);
    visited.extend(
        pipeline_environment
            .iter()
            .map(|(variable, value)| (format!("pipeline {variable}"), value.clone())),
    );
    visited.extend(applied(&games, &pipeline_environment));
    visited.insert(
        "load depth_of_field".into(),
        format!("{:?}", document.get_bool("graphics", "depth_of_field")),
    );
    visited.insert(
        "load rain_fix".into(),
        format!("{:?}", document.get_bool("graphics", "rain_fix")),
    );
    visited.insert(
        "load preset".into(),
        format!("{:?}", Preset::read(&document)),
    );
    visited
}

pub(super) fn changed(earlier: &Observation, later: &Observation) -> BTreeSet<String> {
    earlier
        .keys()
        .chain(later.keys())
        .filter(|lookup_key| earlier.get(*lookup_key) != later.get(*lookup_key))
        .cloned()
        .collect()
}

fn channel(lookup_key: &str) -> String {
    lookup_key
        .split(' ')
        .next()
        .unwrap_or(lookup_key)
        .to_owned()
}

fn refusals(visited: &Observation) -> impl Iterator<Item = (&String, &String)> {
    visited.iter().filter(|(lookup_key, _)| {
        lookup_key.starts_with("rejected ") || lookup_key.starts_with("unknown ")
    })
}

pub(super) struct Sweep {
    pub(super) violations: Vec<String>,
    pub(super) channels: BTreeMap<String, BTreeSet<String>>,
    pub(super) cases: usize,
}

pub(super) fn law2_sweep(
    observe: &dyn Fn(&str) -> Observation,
    keep: &dyn Fn(usize) -> bool,
) -> Sweep {
    let mut sweep = Sweep {
        violations: Vec::new(),
        channels: BTreeMap::new(),
        cases: 0,
    };
    if keep(0) {
        let defaults = observe(&dense_defaults().to_toml());
        for (lookup_key, value) in refusals(&defaults) {
            sweep.violations.push(format!(
                "dense defaults: the engine refuses them ({lookup_key} = {value})"
            ));
        }
    }
    for (_, table_row) in Row::all().enumerate().filter(|(index, _)| keep(*index)) {
        let location = table_row.location();
        let earlier = observe(&table_row.baseline().to_toml());
        let mut effects: Vec<(String, Observation)> = Vec::new();
        let mut any_effect = false;
        for contents in table_row.variants() {
            sweep.cases += 1;
            let later = observe(&table_row.with(&contents).to_toml());
            let moved = changed(&earlier, &later);
            for (lookup_key, value) in
                refusals(&later).filter(|(lookup_key, _)| moved.contains(*lookup_key))
            {
                sweep.violations.push(format!(
                    "{location}={contents}: the engine refuses it ({lookup_key} = {value})"
                ));
            }
            if moved.is_empty() {
                if !LAUNCHER_UI_ONLY.contains(&location.as_str())
                    && !METADATA_SELECTOR_ROWS.contains(&location.as_str())
                {
                    sweep
                        .violations
                        .push(format!("{location}={contents}: no observable effect"));
                }
            } else {
                any_effect = true;
                sweep
                    .channels
                    .entry(location.clone())
                    .or_default()
                    .extend(moved.iter().map(|lookup_key| channel(lookup_key)));
                if let Some((twin, _)) = effects.iter().find(|(_, visited)| *visited == later) {
                    sweep.violations.push(format!(
                        "{location}: {twin} and {contents} have the same effect"
                    ));
                }
            }
            effects.push((contents, later));
        }
        if any_effect && LAUNCHER_UI_ONLY.contains(&location.as_str()) {
            sweep.violations.push(format!(
                "{location}: allowlisted as launcher UI only but it has an effect"
            ));
        }
        if let Row::Setting(definition) = table_row
            && let Backend::GameBlock { offset, .. } = definition.backend
            && !SETTINGS.iter().any(|s| {
                s.key == definition.key
                    || matches!(s.target, Target::Field { at, .. } if at == offset)
            })
        {
            sweep.violations.push(format!(
                "{location}: no engine option owns block offset {offset:#x}"
            ));
        }
    }
    sweep
}

pub(super) fn pinned(texts: &[&str]) -> Vec<String> {
    texts
        .iter()
        .map(|text_line| (*text_line).to_owned())
        .collect()
}

pub(super) fn row_of(text_line: &str) -> usize {
    let location = text_line.split(['=', ':', ' ']).next().unwrap_or(text_line);
    Row::all()
        .position(|table_row| table_row.location() == location)
        .unwrap_or(0)
}

pub(super) fn pinned_for(texts: &[&str], keep: &dyn Fn(usize) -> bool) -> Vec<String> {
    texts
        .iter()
        .filter(|text_line| keep(row_of(text_line)))
        .map(|text_line| (*text_line).to_owned())
        .collect()
}

#[test]
fn law2_the_launcher_ui_allowlist_holds_no_runtime_row() {
    for location in LAUNCHER_UI_ONLY {
        let table_rows: Vec<&SettingDef> = REGISTRY
            .iter()
            .filter(|definition| format!("{}.{}", definition.section, definition.key) == *location)
            .collect();
        assert_eq!(table_rows.len(), 1, "{location}");
        let definition = table_rows[0];
        assert_eq!(definition.surface, Surface::LauncherOnly, "{location}");
        assert_eq!(definition.backend, Backend::LauncherOnly, "{location}");
        assert!(
            !["graphics", "display", "audio", "controls"].contains(&definition.section),
            "{location} is a runtime section"
        );
    }
    assert_eq!(METADATA_SELECTOR_ROWS, &["meta.profile"]);
    for location in METADATA_SELECTOR_ROWS {
        let definition = REGISTRY
            .iter()
            .find(|definition| format!("{}.{}", definition.section, definition.key) == *location)
            .expect("metadata row");
        assert_eq!(definition.section, "meta", "{location}");
        assert_eq!(
            definition.preset_scope,
            velo_settings_core::registry::PresetScope::UserPersonal,
            "{location}"
        );
    }
}

pub(super) fn threaded_sweep(observe: &(dyn Fn(&str) -> Observation + Sync)) -> BTreeSet<String> {
    const THREADS: usize = 8;
    thread::scope(|scope| {
        let shards: Vec<_> = (0..THREADS)
            .map(|shard| {
                scope.spawn(move || {
                    law2_sweep(observe, &|index| index % THREADS == shard).violations
                })
            })
            .collect();
        shards
            .into_iter()
            .flat_map(|shard| shard.join().expect("sweep shard"))
            .collect()
    })
}

#[test]
fn law2_lossy_observers_are_each_caught_on_exactly_their_row() {
    let honest = threaded_sweep(&observe);
    for (section, lookup_key) in [("display", "frame_rate"), ("graphics", "upscaler_mode")] {
        let lossy = |contents: &str| {
            let mut document = VeloDoc::parse(contents);
            document.remove(section, lookup_key);
            observe(&document.to_toml())
        };
        let caught: BTreeSet<String> = threaded_sweep(&lossy)
            .into_iter()
            .filter(|text_line| !honest.contains(text_line))
            .filter_map(|text_line| text_line.split([':', '=']).next().map(str::to_owned))
            .collect();
        assert_eq!(
            caught,
            BTreeSet::from([format!("{section}.{lookup_key}")]),
            "dropping {section}.{lookup_key}"
        );
    }
}

const RAW_BOOL_FORMS: [(&str, Option<bool>); 6] = [
    ("true", Some(true)),
    ("false", Some(false)),
    ("\"on\"", Some(true)),
    ("\"off\"", Some(false)),
    ("\"true\"", Some(true)),
    ("\"false\"", Some(false)),
];

const RAW_BOOLS_REFUSED_ON_11843DA: [&str; 12] = [
    "async_compute_enabled",
    "damage_models_enabled",
    "map_msaa",
    "rt_dynamic_shadows",
    "rt_lod_light_shadows",
    "shadow_alpha_tinted_shadows",
    "shadow_long_shadows",
    "shadow_particle_shadows",
    "transfer_queues_enabled",
    "volumetrics_raymarch_resolution_unclamped",
    "vrs_enabled",
    "water_reflection_ssr",
];

const RAW_STRING_BOOL_FORMS_REFUSED: [&str; 0] = [];

fn raw_bool_findings(forms: &[(&str, Option<bool>)]) -> (Vec<String>, usize) {
    let mut findings = Vec::new();
    let mut checked = 0;
    for raw_value in RAW_BLOCK_REGISTRY
        .iter()
        .filter(|raw_block_registry| raw_block_registry.kind == BlockKind::Bool)
    {
        for &(form, enabled) in forms {
            checked += 1;
            let mut document = Row::Raw(raw_value).baseline();
            let stored = match form.strip_prefix('"') {
                Some(quoted) => VeloValue::Str(quoted.trim_end_matches('"').to_owned()),
                None => VeloValue::Bool(form == "true"),
            };
            document.set("raw_block", raw_value.key, stored);
            let visited = observe(&document.to_toml());
            let timestamp = visited.get(&format!("raw {}@{:#x}", raw_value.key, raw_value.offset));
            let expected = enabled.map(|enabled| f64::from(u8::from(enabled)).to_string());
            if timestamp != expected.as_ref() {
                findings.push(format!(
                    "{} = {form}: the block gets {timestamp:?}, not {expected:?}",
                    raw_value.key
                ));
            }
            for (lookup_key, value) in refusals(&visited)
                .filter(|(lookup_key, _)| lookup_key.ends_with(&format!(" {}", raw_value.key)))
            {
                findings.push(format!(
                    "{} = {form}: the engine refuses it ({lookup_key} = {value})",
                    raw_value.key
                ));
            }
        }
    }
    (findings, checked)
}

fn raw_string_bools_refused() -> Vec<String> {
    let mut lines = Vec::new();
    for raw_value in RAW_BLOCK_REGISTRY
        .iter()
        .filter(|raw_block_registry| RAW_BOOLS_REFUSED_ON_11843DA.contains(&raw_block_registry.key))
    {
        for (form, enabled) in RAW_BOOL_FORMS
            .iter()
            .filter(|(form, _)| RAW_STRING_BOOL_FORMS_REFUSED.contains(form))
        {
            let value = if form.starts_with('"') {
                form.trim_matches('"').to_owned()
            } else {
                enabled.map_or(String::new(), |enabled| enabled.to_string())
            };
            lines.push(format!(
                "{} = {form}: the engine refuses it (rejected {} = {value})",
                raw_value.key, raw_value.key
            ));
        }
    }
    lines
}

#[test]
fn law2_every_raw_block_bool_the_launcher_writes_reaches_the_block_and_only_the_pinned_ones_are_refused()
 {
    let (findings, checked) = raw_bool_findings(&RAW_BOOL_FORMS);
    let bools = RAW_BLOCK_REGISTRY
        .iter()
        .filter(|raw_block_registry| raw_block_registry.kind == BlockKind::Bool)
        .count();
    assert_eq!(checked, bools * RAW_BOOL_FORMS.len());
    assert!(
        bools >= RAW_BOOLS_REFUSED_ON_11843DA.len(),
        "{bools} raw bool rows"
    );
    assert_eq!(findings, raw_string_bools_refused(), "{findings:#?}");
}

#[test]
fn law2_no_raw_block_bool_the_launcher_writes_is_ever_refused() {
    // Launcher writes native TOML booleans (true/false); canonical/legacy on/off strings must also succeed.
    let (findings, _) = raw_bool_findings(&RAW_BOOL_FORMS[..4]);
    assert_eq!(findings, Vec::<String>::new(), "{findings:#?}");
}

fn fresh_state() {
    *state() = Some(State {
        path: PathBuf::new(),
        file: file::File::parse(""),
        opts: SETTINGS
            .iter()
            .map(|definition| Opt {
                def: definition,
                wanted: None,
                running: None,
                launch_value: None,
                queued: None,
                title: None,
                env: None,
            })
            .collect(),
        store: store::Store::default(),
        manager: None,
        live: false,
        applied: false,
    });
}

fn ceiling(lookup_key: &str, raw_value: f64, title: f64, shadows_held: bool) -> f64 {
    match lookup_key {
        "global_illumination_quality" if raw_value.max(title) >= 3.0 => 2.0,
        "rt_directional_shadows" if raw_value.max(title) > 0.0 => 0.0,
        "rt_local_shadows" | "tree_quality" | "imposter_quality" | "alpha_transmission" => {
            raw_value.min(title)
        }
        "shadow_soft_shadows" if shadows_held && raw_value.max(title) > 0.0 => 0.0,
        "directional_shadow_quality" if shadows_held && raw_value.max(title) > 1.0 => 1.0,
        _ => raw_value,
    }
}

const GUARDED: [&str; 8] = [
    "global_illumination_quality",
    "rt_directional_shadows",
    "rt_local_shadows",
    "tree_quality",
    "imposter_quality",
    "alpha_transmission",
    "shadow_soft_shadows",
    "directional_shadow_quality",
];

const CLAMP_CHILD: &str = "VELO_TEST_CONTRACT_RAW_CLAMPS";
const CLAMP_OPT_INS: [&str; 7] = [
    "VELO_RT_GI_ULTRA",
    "VELO_RT_SUN_ABOVE_LOW",
    "VELO_RT_LOCAL_SHADOWS_ABOVE_RETAIL",
    "VELO_TREES_ABOVE_RETAIL",
    "VELO_THIN_LIGHT_ABOVE_RETAIL",
    "VELO_SOFT_SHADOWS_ABOVE_LOW",
    "VELO_SUN_SHADOWS_ABOVE_MEDIUM",
];

#[test]
fn law3_raw_block_writes_never_bypass_the_guarded_clamps() {
    const NAME: &str = "settings::contract::law3_raw_block_writes_never_bypass_the_guarded_clamps";
    if std::env::var_os(CLAMP_CHILD).is_none() {
        for retained in [false, true] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", NAME, "--nocapture"])
                .env(CLAMP_CHILD, if retained { "held" } else { "retail" });
            for variable in CLAMP_OPT_INS
                .iter()
                .chain(&["VELO_SOFT_SHADOWS_LOW", "VELO_SUN_SHADOWS_MEDIUM"])
            {
                child.env_remove(variable);
            }
            if retained {
                child
                    .env("VELO_SOFT_SHADOWS_LOW", "1")
                    .env("VELO_SUN_SHADOWS_MEDIUM", "1");
            }
            assert!(
                child.status().unwrap().success(),
                "shadows held: {retained}"
            );
        }
        return;
    }
    let retained = std::env::var(CLAMP_CHILD).as_deref() == Ok("held");
    let mut cases = 0;
    let mut covered = BTreeSet::new();
    for lookup_key in GUARDED {
        let Some(holder) = SETTINGS
            .iter()
            .find(|definition| definition.key == lookup_key)
        else {
            continue;
        };
        let Target::Field {
            at: location,
            kind: category,
        } = holder.target
        else {
            continue;
        };
        for raw_value in RAW_BLOCK_REGISTRY
            .iter()
            .filter(|raw_block_registry| raw_block_registry.offset == location)
        {
            for choice in raw_value.choices {
                for title in [0.0, 1.0, 2.0, 3.0] {
                    fresh_state();
                    let mut duplicate = vec![0u128; BLOCK_SIZE.div_ceil(16)];
                    let block = duplicate.as_mut_ptr().cast::<u8>();
                    unsafe { super::write(block, location, category, title) };
                    let stamps = boot::raw_stamps(&VeloDoc::parse(&format!(
                        "[raw_block]\n{} = \"{}\"\n",
                        raw_value.key, choice.text
                    )));
                    assert_eq!(stamps.len(), 1, "{} = {}", raw_value.key, choice.text);
                    unsafe { super::apply_ours(block, &stamps) }.expect("settings state");
                    let actual = unsafe { super::read(block, location, category) };
                    let most = ceiling(lookup_key, choice.value, title, retained);
                    assert!(
                        actual <= most,
                        "{} = {} over title {title}: wrote {actual}, guard allows {most} (held {retained})",
                        raw_value.key,
                        choice.text
                    );
                    cases += 1;
                    covered.insert(lookup_key);
                }
            }
        }
    }
    println!("law3 clamps: {cases} raw writes, guarded keys {covered:?}");
    for lookup_key in [
        "global_illumination_quality",
        "rt_directional_shadows",
        "rt_local_shadows",
    ] {
        assert!(
            covered.contains(lookup_key),
            "{lookup_key} has no raw block row reaching its guard"
        );
    }
}

#[test]
fn law3_saved_ultra_rt_rows_never_bypass_the_guards_either() {
    const NAME: &str =
        "settings::contract::law3_saved_ultra_rt_rows_never_bypass_the_guards_either";
    const CHILD: &str = "VELO_TEST_CONTRACT_SAVED_CLAMPS";
    if std::env::var_os(CHILD).is_none() {
        for retained in [false, true] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", NAME])
                .env(CHILD, if retained { "held" } else { "retail" });
            for variable in CLAMP_OPT_INS
                .iter()
                .chain(&["VELO_SOFT_SHADOWS_LOW", "VELO_SUN_SHADOWS_MEDIUM"])
            {
                child.env_remove(variable);
            }
            if retained {
                child
                    .env("VELO_SOFT_SHADOWS_LOW", "1")
                    .env("VELO_SUN_SHADOWS_MEDIUM", "1");
            }
            assert!(
                child.status().unwrap().success(),
                "shadows held: {retained}"
            );
        }
        return;
    }
    let retained = std::env::var(CHILD).as_deref() == Ok("held");
    let mut covered = BTreeSet::new();
    for lookup_key in GUARDED {
        let Some(index) = SETTINGS
            .iter()
            .position(|definition| definition.key == lookup_key)
        else {
            continue;
        };
        let definition = &SETTINGS[index];
        let Target::Field {
            at: location,
            kind: category,
        } = definition.target
        else {
            continue;
        };
        for (pick, choice) in definition.choices.iter().enumerate() {
            for title in [0.0, 1.0, 2.0, 3.0] {
                fresh_state();
                if let Some(s) = state().as_mut() {
                    s.opts[index].wanted = Some(pick);
                    s.opts[index].running = Some(pick);
                }
                let mut duplicate = vec![0u128; BLOCK_SIZE.div_ceil(16)];
                let block = duplicate.as_mut_ptr().cast::<u8>();
                unsafe { super::write(block, location, category, title) };
                unsafe { super::apply_ours(block, &[]) }.expect("settings state");
                let actual = unsafe { super::read(block, location, category) };
                let most = ceiling(lookup_key, choice.value, title, retained);
                assert!(
                    actual <= most,
                    "{lookup_key} = {} over title {title}: wrote {actual}, guard allows {most} (held {retained})",
                    choice.text
                );
                covered.insert(lookup_key);
            }
        }
    }
    assert_eq!(covered.len(), GUARDED.len(), "{covered:?}");
}
