use crate::settings::contract;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use velo_gpu::sysprobe::{DisplayFacts, NvidiaGen};
use velo_settings_core::lock::{LockMarker, format_marker, parse_marker};
use velo_settings_core::pipeline::{
    EffectivePipeline, NvidiaArch, PipelineIntent, RawHardwareProbe, SystemCaps, normalize_caps,
    probe_install_dlls, resolve_pipeline, resolve_pipeline_intent,
};
use velo_settings_core::registry::{REGISTRY, SettingId, setting};
use velo_settings_core::toml::{VeloDoc, VeloValue};

use super::{
    Claim, acquire_with, backup_path, env_value, hardware_probe_caps, lock_path, migrate_file,
    pipeline_env, pipeline_intent, release_lock,
};
use crate::settings::contract::{dense_defaults, typed};
use crate::settings::velo_config::{self, StartupEnv, VeloDocument};

#[derive(Clone, Copy, Debug)]
struct Machine {
    name: &'static str,
    vendor: Option<u32>,
    arch: NvidiaArch,
    vram_mib: u32,
}

const MACHINES: [Machine; 9] = [
    Machine {
        name: "rtx 50",
        vendor: Some(0x10DE),
        arch: NvidiaArch::Blackwell50,
        vram_mib: 32768,
    },
    Machine {
        name: "rtx 40",
        vendor: Some(0x10DE),
        arch: NvidiaArch::Ada40,
        vram_mib: 16384,
    },
    Machine {
        name: "rtx 30",
        vendor: Some(0x10DE),
        arch: NvidiaArch::Ampere30,
        vram_mib: 10240,
    },
    Machine {
        name: "rtx 20",
        vendor: Some(0x10DE),
        arch: NvidiaArch::Turing20,
        vram_mib: 8192,
    },
    Machine {
        name: "gtx 10",
        vendor: Some(0x10DE),
        arch: NvidiaArch::Older,
        vram_mib: 8192,
    },
    Machine {
        name: "radeon",
        vendor: Some(0x1002),
        arch: NvidiaArch::None,
        vram_mib: 16384,
    },
    Machine {
        name: "arc",
        vendor: Some(0x8086),
        arch: NvidiaArch::None,
        vram_mib: 12288,
    },
    Machine {
        name: "other vendor",
        vendor: Some(0x1AF4),
        arch: NvidiaArch::None,
        vram_mib: 2048,
    },
    Machine {
        name: "probe failed",
        vendor: None,
        arch: NvidiaArch::None,
        vram_mib: 0,
    },
];

const REFRESH: [Option<u32>; 5] = [Some(60), Some(120), Some(144), Some(240), None];

const STREAMLINE: [&str; 5] = [
    "sl.interposer.dll",
    "sl.common.dll",
    "sl.dlss_g.dll",
    "sl.reflex.dll",
    "sl.pcl.dll",
];

const SPLIT: [&str; 10] = [
    "bin/streamline/sl.interposer.dll",
    "bin/streamline/sl.common.dll",
    "bin/streamline/sl.dlss_g.dll",
    "bin/streamline/sl.reflex.dll",
    "bin/streamline/sl.pcl.dll",
    "bin/dlss/nvngx_dlssg.dll",
    "bin/xess/libxess_fg.dll",
    "bin/mfg/winmm.dll",
    "bin/dlssnr/fp8/nvngx_dlssnr.dll",
    "bin/dlssnr/fp16/nvngx_dlssnr.dll",
];

fn layouts() -> Vec<(&'static str, Vec<String>)> {
    let split = |missing: &[&str], added: &[&str]| -> Vec<String> {
        SPLIT
            .iter()
            .filter(|file| !missing.contains(file))
            .chain(added)
            .map(|file| (*file).to_owned())
            .collect()
    };
    let colocated = STREAMLINE
        .iter()
        .map(|library| format!("bin/{library}"))
        .chain(
            [
                "bin/nvngx_dlssg.dll",
                "bin/libxess_fg.dll",
                "bin/MFGUnlocker.dll",
                "bin/dlssnr/standard/nvngx_dlssnr.dll",
            ]
            .map(str::to_owned),
        )
        .collect();
    let in_dlss = STREAMLINE
        .iter()
        .map(|library| format!("bin/dlss/{library}"))
        .chain(["bin/dlss/nvngx_dlssg.dll".to_owned()])
        .collect();
    vec![
        ("split", split(&[], &[])),
        ("colocated", colocated),
        ("streamline in dlss", in_dlss),
        (
            "missing sl.dlss_g",
            split(&["bin/streamline/sl.dlss_g.dll"], &[]),
        ),
        (
            "missing provider",
            split(&["bin/dlss/nvngx_dlssg.dll"], &[]),
        ),
        ("missing xess_fg", split(&["bin/xess/libxess_fg.dll"], &[])),
        ("missing sl.pcl", split(&["bin/streamline/sl.pcl.dll"], &[])),
        (
            "root-level mfg",
            split(&["bin/mfg/winmm.dll"], &["mfg/winmm.dll"]),
        ),
        ("bare", Vec::new()),
    ]
}

fn install(name: &str, files: &[String]) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let unique = NEXT.fetch_add(1, Ordering::Relaxed);
    let root = env::temp_dir().join(format!(
        "velo-contract-layout-{}-{unique}-{}",
        process::id(),
        name.replace(' ', "-")
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("bin")).unwrap();
    for file in files {
        let file_path = root.join(file);
        fs::create_dir_all(file_path.parent().unwrap()).unwrap();
        fs::write(file_path, b"").unwrap();
    }
    root
}

fn nvidia_gen(arch: NvidiaArch) -> Option<NvidiaGen> {
    match arch {
        NvidiaArch::Blackwell50 => Some(NvidiaGen::Blackwell),
        NvidiaArch::Ada40 => Some(NvidiaGen::Ada),
        NvidiaArch::Ampere30 => Some(NvidiaGen::Ampere),
        NvidiaArch::Turing20 => Some(NvidiaGen::Turing),
        NvidiaArch::Older => Some(NvidiaGen::Older),
        NvidiaArch::None => None,
    }
}

fn engine_caps(
    root: &Path,
    machine: Machine,
    header: Option<bool>,
    refresh: Option<u32>,
) -> SystemCaps {
    let display = machine.vendor.map(|vendor_id| DisplayFacts {
        vendor_id,
        dedicated_vram: u64::from(machine.vram_mib) * 1024 * 1024,
        nvidia_gen: (vendor_id == 0x10DE)
            .then(|| nvidia_gen(machine.arch))
            .flatten(),
        hdr_capable: header,
        vrr_capable: header,
    });
    hardware_probe_caps(
        &root.join("bin"),
        display,
        || machine.arch,
        true,
        None,
        None,
        None,
        refresh,
    )
}

fn launcher_caps(
    root: &Path,
    machine: Machine,
    header: Option<bool>,
    refresh: Option<u32>,
) -> SystemCaps {
    normalize_caps(&RawHardwareProbe {
        vendor_id: machine.vendor,
        nvidia_arch: (machine.vendor == Some(0x10DE)).then_some(machine.arch),
        vram_mib: machine.vram_mib,
        hags_registry_value: Some(true),
        is_windows_11_or_newer: false,
        dlls: probe_install_dlls(&root.join("bin"), None, None),
        hdr_capable: header,
        vrr_capable: header,
        refresh_hz: refresh,
    })
}

fn caps_fields(capabilities: &SystemCaps) -> [(&'static str, String); 13] {
    [
        ("gpu_vendor", format!("{:?}", capabilities.gpu_vendor)),
        ("nvidia_arch", format!("{:?}", capabilities.nvidia_arch)),
        ("vram_mib", capabilities.vram_mib.to_string()),
        ("hags_enabled", capabilities.hags_enabled.to_string()),
        (
            "has_streamline_dll",
            capabilities.has_streamline_dll.to_string(),
        ),
        ("has_dlssg_dll", capabilities.has_dlssg_dll.to_string()),
        (
            "has_mfg_unlocker_dll",
            capabilities.has_mfg_unlocker_dll.to_string(),
        ),
        ("has_xess_fg_dll", capabilities.has_xess_fg_dll.to_string()),
        ("has_dlss5_fp8", capabilities.has_dlss5_fp8.to_string()),
        ("has_dlss5_fp16", capabilities.has_dlss5_fp16.to_string()),
        ("hdr_capable", capabilities.hdr_capable.to_string()),
        ("vrr_capable", capabilities.vrr_capable.to_string()),
        ("refresh_hz", format!("{:?}", capabilities.refresh_hz)),
    ]
}

const CAPS_DIVERGENCES: [(&str, &str, &str); 0] = [];

fn pinned_rule(field: &str, machine: &str, layout: &str) -> Option<usize> {
    CAPS_DIVERGENCES.iter().position(|(f, m, l)| {
        *f == field && (*m == "*" || *m == machine) && (*l == "*" || *l == layout)
    })
}

struct CapsGrid {
    pairs: Vec<(String, usize, SystemCaps, SystemCaps)>,
    unexplained: Vec<String>,
    fired: BTreeSet<usize>,
    cases: usize,
}

fn caps_grid() -> CapsGrid {
    let mut grid = CapsGrid {
        pairs: Vec::new(),
        unexplained: Vec::new(),
        fired: BTreeSet::new(),
        cases: 0,
    };
    for (layout, files) in layouts() {
        let root = install(layout, &files);
        for machine in MACHINES {
            for refresh in REFRESH {
                for header in [Some(true), Some(false)] {
                    let header = machine.vendor.and(header);
                    grid.cases += 1;
                    let engine = engine_caps(&root, machine, header, refresh);
                    let launcher = launcher_caps(&root, machine, header, refresh);
                    let mut rules = BTreeSet::new();
                    for ((field, ours), (_, theirs)) in
                        caps_fields(&engine).into_iter().zip(caps_fields(&launcher))
                    {
                        if ours == theirs {
                            continue;
                        }
                        match pinned_rule(field, machine.name, layout) {
                            Some(rule) => {
                                rules.insert(rule);
                            }
                            None => grid.unexplained.push(format!(
                                "{}/{layout}/{refresh:?}: {field} engine {ours} launcher {theirs}",
                                machine.name
                            )),
                        }
                    }
                    grid.fired.extend(&rules);
                    if let Some(&rule) = rules.first() {
                        grid.pairs.push((
                            format!("{}/{layout}", machine.name),
                            rule,
                            engine,
                            launcher,
                        ));
                    }
                }
            }
        }
        let _ = fs::remove_dir_all(root);
    }
    grid
}

#[test]
fn law3_machine_facts_caps_equal_the_launcher_caps_on_every_gpu_layout_and_refresh() {
    let grid = caps_grid();
    assert_eq!(
        grid.cases,
        layouts().len() * MACHINES.len() * REFRESH.len() * 2
    );
    assert_eq!(
        grid.unexplained,
        Vec::<String>::new(),
        "{:#?}",
        grid.unexplained
    );
    assert_eq!(
        grid.fired,
        (0..CAPS_DIVERGENCES.len()).collect(),
        "a pinned caps divergence no longer happens; unpin it"
    );
}

fn choices(setting_id: SettingId) -> Vec<String> {
    let definition = setting(setting_id);
    let mut values = vec![definition.default.to_owned()];
    values.extend(contract::variants(definition));
    values
}

fn intent_grid() -> Vec<VeloDoc> {
    use SettingId::*;
    let mut docs = Vec::new();
    for upscaler in choices(Upscaler) {
        for backend in choices(FgBackend) {
            for multiplier in choices(FgMultiplier) {
                for latency in choices(LatencyMode) {
                    for warp in ["false", "true"] {
                        for vsync in ["false", "true"] {
                            for frame_rate in ["0", "60", "90"] {
                                let mut document = VeloDoc::new();
                                for (identifier, contents) in [
                                    (Upscaler, upscaler.as_str()),
                                    (FgBackend, &backend),
                                    (FgMultiplier, &multiplier),
                                    (LatencyMode, &latency),
                                    (FrameWarpWithFg, warp),
                                    (Vsync, vsync),
                                    (FrameRate, frame_rate),
                                ] {
                                    let definition = setting(identifier);
                                    document.set(
                                        definition.section,
                                        definition.key,
                                        typed(definition, contents).expect("grid value"),
                                    );
                                }
                                docs.push(document);
                            }
                        }
                    }
                }
            }
        }
    }
    docs
}

fn pipeline_fields(effective: &EffectivePipeline) -> Vec<(&'static str, String)> {
    vec![
        ("upscaler", format!("{:?}", effective.upscaler)),
        (
            "ray_reconstruction",
            format!("{:?}", effective.ray_reconstruction),
        ),
        ("frame_gen", format!("{:?}", effective.frame_gen)),
        ("mfg_unlocker", format!("{:?}", effective.mfg_unlocker)),
        ("dlss5_nr", format!("{:?}", effective.dlss5_nr)),
        ("latency", format!("{:?}", effective.latency)),
        ("frame_warp", format!("{:?}", effective.frame_warp)),
        ("hdr", format!("{:?}", effective.hdr)),
        ("fg_backend", format!("{:?}", effective.fg_backend)),
        ("fg_multiplier", format!("{:?}", effective.fg_multiplier)),
    ]
}

const PIPELINE_CONSEQUENCES: &[&str] = &[];

#[test]
fn law3_resolve_pipeline_matches_on_both_sides_except_where_a_pinned_caps_divergence_moves_it() {
    let grid = caps_grid();
    let intents: Vec<PipelineIntent> = intent_grid()
        .iter()
        .map(|document| pipeline_intent(document, &[]))
        .collect();
    assert!(intents.len() > 3000, "{}", intents.len());
    let mut seen_pairs = BTreeSet::new();
    let mut per_place: BTreeMap<(usize, &str), usize> = BTreeMap::new();
    let pairs: Vec<_> = grid
        .pairs
        .iter()
        .filter(|(_, rule, engine, launcher)| {
            seen_pairs.insert(format!("{rule} {engine:?} {launcher:?}"))
        })
        .filter(|(place, rule, _, _)| {
            let claimed = per_place.entry((*rule, place.as_str())).or_default();
            *claimed += 1;
            *claimed <= 1
        })
        .collect();
    let consequences: BTreeSet<String> = std::thread::scope(|scope| {
        let workers: Vec<_> = pairs
            .chunks(pairs.len().div_ceil(8).max(1))
            .map(|chunk| {
                let intents = &intents;
                scope.spawn(move || {
                    let mut moved = BTreeSet::new();
                    for (_, rule, engine, launcher) in chunk {
                        for intent in intents {
                            let ours = pipeline_fields(&resolve_pipeline(intent, engine));
                            let theirs = pipeline_fields(&resolve_pipeline(intent, launcher));
                            for ((field, left), (_, right)) in ours.iter().zip(&theirs) {
                                if left != right {
                                    let (capabilities_field, machine, layout) =
                                        CAPS_DIVERGENCES[*rule];
                                    moved.insert(format!(
                                        "{capabilities_field}@{machine}/{layout} moves {field}"
                                    ));
                                }
                            }
                        }
                    }
                    moved
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker_thread| worker_thread.join().expect("pipeline worker"))
            .collect()
    });
    println!(
        "law3 pipeline: {} intents over {} divergent caps pairs",
        intents.len(),
        pairs.len()
    );
    assert_eq!(
        consequences,
        PIPELINE_CONSEQUENCES
            .iter()
            .map(|text_line| (*text_line).to_owned())
            .collect(),
        "{consequences:#?}"
    );
}

fn launcher_intent(document: &VeloDoc, overrides: &[(String, String)]) -> PipelineIntent {
    resolve_pipeline_intent(document, |name| env_value(overrides, name))
}

const OVERRIDE_VALUES: &[(&str, &[&str])] = &[
    (
        "VELO_UPSCALER",
        &["dlss", "dlss-rr", "fsr", "xess", "off", "0", "false"],
    ),
    ("VELO_HDR", &["1", "0", "on"]),
    ("VELO_VSYNC", &["1", "0"]),
    ("VELO_MFG_UNLOCKER", &["1", "0", "on", "auto"]),
    ("VELO_FRAME_WARP_WITH_FG", &["1", "0"]),
    ("VELO_DLSS_NR", &["1", "0"]),
    ("VELO_DLSS_NR_BUILD", &["fp8", "fp16"]),
    ("VELO_DLSS_RR", &["1", "0", "true"]),
    ("VELO_FRAME_RATE", &["0", "60", "90"]),
    (
        "VELO_FG_BACKEND",
        &[
            "on",
            "streamline",
            "sl",
            "ngx",
            "native",
            "xess",
            "fsr",
            "off",
        ],
    ),
    ("VELO_XESS_FG", &["0", "2", "4", "off"]),
    ("VELO_FRAME_GENERATOR", &["dlss", "fsr", "xess", "off"]),
    (
        "VELO_FRAME_GENERATION",
        &["2", "3", "4", "2x", "off", "0", "1"],
    ),
    ("VELO_REFLEX", &["on", "boost", "2", "0", "off"]),
    ("VELO_FRAME_WARP", &["1", "0", "on", "native", "yes", "2"]),
];

const FG_VARS: [&str; 6] = [
    "VELO_FG_BACKEND",
    "VELO_XESS_FG",
    "VELO_FRAME_GENERATOR",
    "VELO_FRAME_GENERATION",
    "VELO_REFLEX",
    "VELO_FRAME_WARP",
];

fn override_sets() -> Vec<Vec<(String, String)>> {
    let values = |name: &str| {
        OVERRIDE_VALUES
            .iter()
            .find(|(variable, _)| *variable == name)
            .map_or(&[][..], |(_, values)| *values)
    };
    let mut sets: Vec<Vec<(String, String)>> = OVERRIDE_VALUES
        .iter()
        .flat_map(|(name, values)| {
            values
                .iter()
                .map(move |value| vec![((*name).to_owned(), (*value).to_owned())])
        })
        .collect();
    for (index, first) in FG_VARS.iter().enumerate() {
        for second in &FG_VARS[index + 1..] {
            for item in values(first) {
                for this_item in values(second) {
                    sets.push(vec![
                        ((*first).to_owned(), (*item).to_owned()),
                        ((*second).to_owned(), (*this_item).to_owned()),
                    ]);
                }
            }
        }
    }
    sets
}

fn base_docs() -> Vec<(&'static str, VeloDoc)> {
    let fg_on = VeloDoc::parse(
        "[graphics]\nupscaler = \"dlss\"\nfg_backend = \"dlss_streamline\"\nfg_multiplier = \"3x\"\nlatency_mode = \"reflex\"\n",
    );
    let fg_off = VeloDoc::parse(
        "[graphics]\nupscaler = \"fsr\"\nfg_backend = \"off\"\nfg_multiplier = \"off\"\nlatency_mode = \"frame_warp\"\n",
    );
    vec![
        ("dense", dense_defaults()),
        ("fg on", fg_on),
        ("fg off", fg_off),
        ("sparse", VeloDoc::new()),
    ]
}

const INTENT_DIVERGENCES: &[(&str, &str, &str)] = &[];

fn intent_divergence(environment: &[(String, String)], field: &str) -> Option<usize> {
    INTENT_DIVERGENCES.iter().position(|(variable, value, f)| {
        *f == field
            && environment
                .iter()
                .any(|(name, v)| name == variable && (*value == "*" || v == value))
    })
}

fn intent_fields(intent: &PipelineIntent) -> Vec<(String, String)> {
    let mut plain = intent.clone();
    plain.overridden_keys.clear();
    let contents = format!("{plain:#?}");
    let mut fields: Vec<(String, String)> = contents
        .lines()
        .filter_map(|text_line| text_line.trim().split_once(": "))
        .map(|(field, value)| (field.to_owned(), value.trim_end_matches(',').to_owned()))
        .collect();
    fields.push((
        "overridden_keys".to_owned(),
        format!("{:?}", intent.overridden_keys),
    ));
    fields
}

#[test]
fn law3_engine_and_launcher_overrides_build_the_same_pipeline_intent() {
    let mut unexplained = Vec::new();
    let mut fired = BTreeSet::new();
    let mut cases = 0;
    for (base, document) in base_docs() {
        for environment in override_sets() {
            cases += 1;
            let ours = intent_fields(&pipeline_intent(&document, &environment));
            let theirs = intent_fields(&launcher_intent(&document, &environment));
            for ((field, left), (_, right)) in ours.iter().zip(&theirs) {
                if left == right {
                    continue;
                }
                match intent_divergence(&environment, field) {
                    Some(rule) => {
                        fired.insert(rule);
                    }
                    None => unexplained.push(format!(
                        "{base} {environment:?}: {field} engine {left} launcher {right}"
                    )),
                }
            }
        }
    }
    assert!(cases > 1000, "{cases}");
    assert_eq!(unexplained, Vec::<String>::new(), "{unexplained:#?}");
    assert_eq!(
        fired,
        (0..INTENT_DIVERGENCES.len()).collect(),
        "a pinned intent divergence no longer happens; unpin it"
    );
}

const LEGACY: [(&str, &str); 5] = [
    (
        "legacy game table with the poisoned display rows",
        "[graphics.game]\nsync_interval = 0\nvsync = true\nframe_rate = 90\nupscaler_mode = \"ultra-quality\"\nframe_generator = \"dlss\"\nframe_generation = \"3\"\nreflex = \"on\"\nupscaler = \"dlss\"\n\n[overrides]\nVELO_SKIP_INTRO = \"1\"\nVELO_CONTRACT_SENTINEL = \"kept verbatim\"\n",
    ),
    (
        "flat legacy graphics keys",
        "[meta]\nprofile = \"high-end\"\n\n[graphics]\nupscaler = \"dlss-rr\"\nframe_generator = \"xess\"\nxess_fg = \"2\"\nframe_warp = true\nupscaler_mode = \"ultra-quality\"\n\n[display]\nvsync = true\nsync_interval = 0\nframe_rate = 90\n\n[overrides]\nVELO_FRAME_GENERATION = \"2\"\nVELO_MOVIES = \"\"\n",
    ),
    (
        "canonical file with the poisoned display rows",
        "[display]\nvsync = true\nsync_interval = 0\nframe_rate = 90\nframe_pacing = \"auto_vrr\"\n\n[graphics]\nupscaler_mode = \"ultra-quality\"\nfg_backend = \"dlss_ngx\"\nfg_multiplier = \"4x\"\nlatency_mode = \"frame_warp\"\n\n[overrides]\nVELO_CONTRACT_SENTINEL = \"kept verbatim\"\n",
    ),
    (
        "renamed keys",
        "[graphics]\ngraphics_preset = \"ultra\"\nupscaler_sharpening = 0.4\nshadow_soft_shadows = \"high\"\ntree_tessellation_enabled = true\n\n[display]\nhdr_game_nits = 250\ndisplay_mode = \"windowed\"\n\n[ui]\ncheck_updates = false\noverlay_style = \"classic\"\n\n[overrides]\nVELO_UI_HALF = \"1\"\n",
    ),
    (
        "streamline legacy with a boosted reflex",
        "[graphics]\nupscaler = \"dlss\"\nframe_generator = \"dlss\"\nstreamline = \"on\"\nframe_generation = \"4x\"\nreflex = \"boost\"\nmfg_unlocker = true\n\n[overrides]\nVELO_REFLEX = \"\"\n",
    ),
];

fn temp_dir(name: &str) -> PathBuf {
    let folder = env::temp_dir().join(format!("velo-contract-boot-{name}-{}", process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

fn overrides_of(document: &VeloDoc) -> Vec<(String, String)> {
    document
        .section("overrides")
        .map(|(lookup_key, value)| (lookup_key.to_owned(), format!("{value:?}")))
        .collect()
}

fn boot_env(contents: &str, capabilities: &SystemCaps) -> (BTreeMap<String, String>, Vec<String>) {
    let document = VeloDocument::from_file_text(contents);
    let chosen_plan = velo_config::build_startup_plan(&document, false);
    let mut environment: BTreeMap<String, String> = BTreeMap::new();
    let mut problems = Vec::new();
    for change in chosen_plan.resolve(|_| false) {
        let (variable, value) = match change {
            StartupEnv::Unset(variable) => {
                environment.remove(&variable);
                continue;
            }
            StartupEnv::Override(variable, value) => (variable, value),
            StartupEnv::Menu(variable, value) => (variable.to_owned(), value),
        };
        if let Some(earlier) = environment.insert(variable.clone(), value.clone())
            && earlier != value
        {
            problems.push(format!(
                "the startup plan sets {variable} twice: {earlier} then {value}"
            ));
        }
    }
    let overridden: BTreeSet<String> = chosen_plan
        .overrides
        .iter()
        .map(|(lookup_key, _)| lookup_key.clone())
        .collect();
    let inherited: Vec<(String, String)> = overridden
        .iter()
        .filter_map(|lookup_key| {
            environment
                .get(lookup_key)
                .map(|value| (lookup_key.clone(), value.clone()))
        })
        .collect();
    let mut intent = pipeline_intent(&document.canonical_doc(), &inherited);
    intent.overridden_keys.extend(overridden.iter().cloned());
    let effective = resolve_pipeline(&intent, capabilities);
    for (variable, value) in pipeline_env(&effective, Path::new("C:/velo-contract-missing"), None) {
        if !overridden.contains(variable) {
            environment.insert(variable.to_owned(), value);
        }
    }
    let get = |variable: &str| environment.get(variable).map(String::as_str);
    if get("VELO_FRAME_RATE").is_some() && get("VELO_FRAME_PACING") == Some("auto") {
        problems.push("VELO_FRAME_PACING=auto next to VELO_FRAME_RATE".to_owned());
    }
    if get("VELO_VSYNC") == Some("0")
        && get("VELO_SYNC_INTERVAL").is_some_and(|this_value| this_value != "0")
    {
        problems.push("VELO_VSYNC=0 next to a forced VELO_SYNC_INTERVAL".to_owned());
    }
    if get("VELO_SYNC_INTERVAL") == Some("0") {
        problems.push("VELO_SYNC_INTERVAL=0 is exported".to_owned());
    }
    let generating =
        get("VELO_FRAME_GENERATION").is_some_and(|m| !matches!(m, "off" | "0" | "1" | "1x"));
    if !generating && get("VELO_FRAME_GENERATOR").is_some() {
        problems.push(format!(
            "VELO_FRAME_GENERATOR={} without a multiplier",
            get("VELO_FRAME_GENERATOR").unwrap_or_default()
        ));
    }
    if get("VELO_XESS_FG").is_some_and(|this_value| this_value != "0")
        && get("VELO_FRAME_GENERATOR") != Some("xess")
    {
        problems.push("VELO_XESS_FG on while another generator runs".to_owned());
    }
    if get("VELO_FRAME_WARP") == Some("on") && get("VELO_REFLEX") == Some("off") {
        problems.push("VELO_FRAME_WARP=on with VELO_REFLEX=off".to_owned());
    }
    (environment, problems)
}

const MIGRATION_PINS: &[&str] = &[];

#[test]
fn law4_legacy_files_migrate_once_keep_overrides_and_never_boot_contradictory_env() {
    let folder = temp_dir("migrate");
    let capabilities = crate::settings::contract::ALL_CAPS;
    let mut problems = Vec::new();
    for (index, (name, legacy)) in LEGACY.iter().enumerate() {
        let lmb = folder.join(format!("lmb-{index}.toml"));
        fs::write(&lmb, legacy).unwrap();
        let summary = migrate_file(&lmb).expect("migrate");
        if summary.is_none() {
            problems.push(format!("{name}: migration changed nothing"));
        }
        match &summary {
            Some(_) => assert_eq!(
                fs::read_to_string(backup_path(&lmb)).unwrap(),
                *legacy,
                "{name}: backup"
            ),
            None => {
                assert!(
                    !backup_path(&lmb).exists(),
                    "{name}: an unchanged file left a backup"
                );
                assert_eq!(
                    fs::read_to_string(&lmb).unwrap(),
                    *legacy,
                    "{name}: an unchanged file was rewritten"
                );
            }
        }
        let migrated = fs::read_to_string(&lmb).unwrap();
        if migrate_file(&lmb).expect("again").is_some() {
            problems.push(format!("{name}: a second migration still changes the file"));
        }
        let earlier = VeloDoc::parse(legacy);
        let later = VeloDoc::parse(&migrated);
        if overrides_of(&later) != overrides_of(&earlier) {
            problems.push(format!(
                "{name}: [overrides] {:?} became {:?}",
                overrides_of(&earlier),
                overrides_of(&later)
            ));
        }
        for definition in REGISTRY {
            if let Some(value) = later
                .get(definition.section, definition.key)
                .and_then(VeloValue::scalar_text)
                && !definition.accepts(&value)
            {
                problems.push(format!(
                    "{name}: {}.{} = {value} is not a value of the row",
                    definition.section, definition.key
                ));
            }
        }
        for text_line in boot_env(&migrated, &capabilities).1 {
            problems.push(format!("{name}: {text_line}"));
        }
    }
    let _ = fs::remove_dir_all(folder);
    assert_eq!(
        problems,
        MIGRATION_PINS
            .iter()
            .map(|text_line| (*text_line).to_owned())
            .collect::<Vec<_>>(),
        "{problems:#?}"
    );
}

#[test]
fn law4_poisoned_display_rows_boot_without_a_zero_sync_interval_and_keep_the_cap() {
    let capabilities = crate::settings::contract::ALL_CAPS;
    for vsync in [true, false] {
        let contents = format!(
            "[display]\nvsync = {vsync}\nsync_interval = 0\nframe_rate = 90\nframe_pacing = \"auto_vrr\"\n"
        );
        let (environment, problems) = boot_env(&contents, &capabilities);
        assert_eq!(problems, Vec::<String>::new(), "vsync {vsync}");
        assert_eq!(
            environment.get("VELO_VSYNC").map(String::as_str),
            Some(if vsync { "1" } else { "0" }),
            "{environment:?}"
        );
        assert_eq!(
            environment.get("VELO_SYNC_INTERVAL"),
            None,
            "{environment:?}"
        );
        assert_eq!(
            environment.get("VELO_FRAME_PACING"),
            None,
            "{environment:?}"
        );
    }
}

const LOCK_CHILD: &str = "VELO_TEST_CONTRACT_LOCK";

#[test]
fn law4_a_dead_pid_lock_recovers_and_a_live_pid_lock_blocks_every_write() {
    const NAME: &str = "law4_a_dead_pid_lock_recovers_and_a_live_pid_lock_blocks_every_write";
    if env::var_os(LOCK_CHILD).is_none() {
        let status = std::process::Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("settings::boot::contract::{NAME}"),
                "--nocapture",
            ])
            .env(LOCK_CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success(), "lock child");
        return;
    }
    let holder = LockMarker {
        pid: 4242,
        started_unix: 1,
        image_hint: "velo.exe".to_owned(),
    };
    let lock_marker = LockMarker {
        pid: 7,
        started_unix: 2,
        image_hint: "contract".to_owned(),
    };
    let random_seed =
        "[display]\nframe_rate = 60\n\n[overrides]\nVELO_CONTRACT_SENTINEL = \"kept verbatim\"\n";

    let dead = temp_dir("dead-lock").join("velo.toml");
    fs::write(&dead, random_seed).unwrap();
    fs::write(lock_path(&dead), format_marker(&holder)).unwrap();
    assert_eq!(
        acquire_with(&dead, &lock_marker, |_, _| false).unwrap(),
        Claim::Owned
    );
    assert_eq!(
        fs::read_to_string(lock_path(&dead))
            .ok()
            .and_then(|contents| parse_marker(&contents)),
        Some(lock_marker.clone())
    );
    velo_config::update_canonical_atomic(&dead, |document| {
        document.set("display", "frame_rate", VeloValue::Int(90))
    })
    .unwrap();
    let stored = VeloDoc::parse(&fs::read_to_string(&dead).unwrap());
    assert_eq!(
        stored.get("display", "frame_rate"),
        Some(&VeloValue::Int(90))
    );
    assert_eq!(
        overrides_of(&stored),
        overrides_of(&VeloDoc::parse(random_seed))
    );
    release_lock();

    let alive = temp_dir("live-lock").join("velo.toml");
    fs::write(&alive, random_seed).unwrap();
    fs::write(lock_path(&alive), format_marker(&holder)).unwrap();
    assert_eq!(
        acquire_with(&alive, &lock_marker, |pid, _| pid == holder.pid).unwrap(),
        Claim::HeldBy(holder.pid)
    );
    let canonical = velo_config::update_canonical_atomic(&alive, |document| {
        document.set("display", "frame_rate", VeloValue::Int(90))
    });
    assert_eq!(
        canonical.map_err(|error| error.kind()),
        Err(std::io::ErrorKind::PermissionDenied)
    );
    let layered = velo_config::update_atomic(&alive, |document| {
        document.set("display", "frame_rate", velo_config::VeloValue::Int(30))
    });
    assert_eq!(
        layered.map_err(|error| error.kind()),
        Err(std::io::ErrorKind::PermissionDenied)
    );
    let raw_value = velo_config::write_atomic_bytes(&alive, b"[display]\nframe_rate = 1\n");
    assert_eq!(
        raw_value.map_err(|error| error.kind()),
        Err(std::io::ErrorKind::PermissionDenied)
    );
    assert_eq!(fs::read_to_string(&alive).unwrap(), random_seed);
    assert_eq!(
        fs::read_to_string(lock_path(&alive))
            .ok()
            .and_then(|contents| parse_marker(&contents)),
        Some(holder)
    );
}
