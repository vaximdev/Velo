use super::*;
use crate::launch;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    case: String,
    ram: u64,
    options: String,
    game: String,
    env: String,
    shell: String,
    gpu: String,
    vram: Option<usize>,
    vendor: Option<u32>,
    files: Vec<String>,
    profile: String,
    sync: String,
    frame_rate: Option<String>,
    series_s: bool,
    args: Vec<String>,
    expected: Map<String>,
    mfg_warning: Option<bool>,
    selected: Option<String>,
    screen: Option<String>,
    saved_resolution: Option<String>,
    saved_rr: Option<String>,
    logical: Option<usize>,
    identifier: Option<String>,
    classes: Option<Vec<u8>>,
    linux: Option<bool>,
    tool: Option<String>,
}

fn compare(legacy: &Legacy, c: &Case) -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = resolved_root(tempdir_result.path())?;
    for file in &c.files {
        let file_path = root.join(file);
        fs::create_dir_all(file_path.parent().unwrap())?;
        fs::write(file_path, [])?;
    }
    let mut option = legacy.plan.shipped.clone();
    let ini = Ini::decode(c.options.as_bytes())?;
    if c.identifier.is_some() {
        option.remove("cpu_cores");
    }
    option.extend(launch_options(&ini));
    let mut game = Ini::decode(c.game.as_bytes())?.all_values();
    let mut series_s = c.series_s;
    if !c.profile.is_empty() {
        let preset = legacy
            .quality
            .values()
            .find(|item| item.source == format!("{}.ini", c.profile))
            .unwrap();
        preset.patch(&mut option, &mut game);
        let expected_sync = if c.profile == "High End PC" {
            "default"
        } else {
            c.sync.as_str()
        };
        assert_eq!(game["sync_interval"], expected_sync);
        series_s = option["_console"] == "s";
    }
    if let Some(rate) = &c.frame_rate {
        if c.profile.is_empty() {
            assert_eq!(legacy.preset.set["frame_rate"], rate.as_str());
        } else {
            assert_eq!(&game["frame_rate"], rate);
        }
    }
    let expand = |contents: &str| contents.replace("{root}", root.to_str().unwrap());
    let mut environment = overrides(&Ini::decode(
        c.tool.as_deref().unwrap_or_default().as_bytes(),
    )?);
    environment.extend(overrides(&Ini::decode(expand(&c.env).as_bytes())?));
    let host = Host {
        logical: c.logical.unwrap_or(16),
        intel_hybrid: c.linux == Some(false)
            && c.identifier.as_deref().is_some_and(intel_identifier)
            && mixed_classes(c.classes.as_deref().unwrap_or_default()),
        ram: c.ram,
        free: Some(44),
        series_s,
        inherited: overrides(&Ini::decode(expand(&c.shell).as_bytes())?),
        local: Some(root.join("local")),
        gpu: discover::Hardware {
            gpu: Some(c.gpu.clone()),
            resolution: c
                .screen
                .clone()
                .filter(|this_screen| !this_screen.is_empty()),
            dedicated_mib: Some(c.vram.unwrap_or(16384)),
            vendor: c.vendor.or_else(|| c.gpu.contains("AMD").then_some(0x1002)),
            ..Default::default()
        },
        unlocked: root.join("bin/dlss-unlocked").is_dir(),
        ..Default::default()
    };
    let (mut got, warnings) = scoped_env(&root, legacy, &option, &game, &environment, &host)?;
    let normalize = |contents: &mut String| {
        *contents = contents
            .replace(root.to_str().unwrap(), "{root}")
            .replace('\\', "/")
    };
    let options = validated(legacy, &option)?;
    let seeds = game_seeds(
        &options["resolution"],
        host.gpu.resolution.as_deref(),
        &game,
        &got,
    );
    for (lookup_key, want) in [
        ("resolution", &c.saved_resolution),
        ("rr_mode", &c.saved_rr),
    ] {
        let actual = seeds
            .get(lookup_key)
            .or_else(|| game.get(lookup_key))
            .map(String::as_str)
            .unwrap_or("");
        let expected_saved = if lookup_key == "rr_mode"
            && want.as_deref() == Some("balanced")
            && game.get("rr_mode").is_none_or(|value| {
                value.trim().is_empty() || value.trim().eq_ignore_ascii_case("default")
            }) {
            // Bug Wave 2 (#147): never seed rr_mode = balanced over empty/default.
            game.get("rr_mode").map(String::as_str).unwrap_or("")
        } else {
            want.as_deref().unwrap_or_default()
        };
        ensure!(
            actual == expected_saved,
            "saved {lookup_key} {actual} != {expected_saved:?}"
        );
    }
    let mut selected = find_mfg(
        &root,
        host.local.as_deref(),
        got.get("VELO_MFG_UNLOCKER_DLL").map(String::as_str),
    )
    .unwrap_or_default()
    .to_string_lossy()
    .into_owned();
    normalize(&mut selected);
    ensure!(
        Some(&selected) == c.selected.as_ref(),
        "selected {selected:?} != {:?}",
        c.selected
    );
    ensure!(
        Some(warnings.iter().any(|warning| warning == DUAL_WARNING)) == c.mfg_warning,
        "MFG warning mismatch"
    );
    got.values_mut().for_each(normalize);
    let mut arguments = launch::args(
        &root.join("My Game/title.exe"),
        if series_s { "series-s" } else { "series-x" },
        &validated(legacy, &option)?,
    )?;
    arguments.iter_mut().for_each(normalize);
    ensure!(arguments == c.args, "argv {arguments:?} != {:?}", c.args);
    let mut expected = c.expected.clone();
    if !c.shell.contains("VELO_DESC_WAIT_ON_ADDR=") && !c.env.contains("VELO_DESC_WAIT_ON_ADDR=") {
        expected.remove("VELO_DESC_WAIT_ON_ADDR");
    }
    if matches!(c.case.as_str(), "cinematic" | "ps5-reset" | "native-pro") {
        // Explicit rr_rt_blend = "off" from quality.json is now exported instead of silently dropped.
        expected.insert("VELO_RR_RT_BLEND".into(), "off".into());
    }
    for lookup_key in got.keys().chain(expected.keys()) {
        ensure!(
            got.get(lookup_key) == expected.get(lookup_key),
            "{lookup_key}: {:?} != {:?}",
            got.get(lookup_key),
            expected.get(lookup_key)
        );
    }
    Ok(())
}

#[test]
fn frontier_v06_parity() -> Result<()> {
    let load_result = legacy::load()?;
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../../../../compat/v0.6/parity.json"))?;
    assert_eq!(cases.len(), 206);
    let mut failures = vec![];
    for case in &cases {
        match compare(&load_result, case) {
            Ok(()) => println!(
                "PASS {} env={} argv={}",
                case.case,
                case.expected.len(),
                case.args.len()
            ),
            Err(error) => failures.push(format!("{} {error:#}", case.case)),
        }
    }
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

#[test]
fn efficiency_classes_require_complete_records_and_intel_suffix() {
    let record = |size: u32, class: u8| {
        let mut raw_bytes = vec![0u8; size as usize];
        raw_bytes[4..8].copy_from_slice(&size.to_le_bytes());
        raw_bytes[9] = class;
        raw_bytes
    };
    let mut payload = [record(48, 2), record(56, 1), record(10, 2)].concat();
    assert_eq!(parse_classes(&payload), [2, 1, 2]);
    assert!(mixed_classes(&parse_classes(&payload)));
    assert!(!mixed_classes(&[1, 1]));
    assert!(!mixed_classes(&[]));
    let mut wrong_relation = payload.clone();
    wrong_relation[0] = 1;
    assert!(parse_classes(&wrong_relation).is_empty());
    payload.push(1);
    assert!(parse_classes(&payload).is_empty());
    for length in [0u32, 9, 49, u32::MAX] {
        let mut payload = record(48, 1);
        payload[4..8].copy_from_slice(&length.to_le_bytes());
        assert!(parse_classes(&payload).is_empty());
    }
    for identifier in [
        "GenuineIntel",
        "Intel64 Family 6, genuineINTEL",
        "x86-GenuineIntel",
    ] {
        assert!(intel_identifier(identifier));
    }
    for identifier in [
        "",
        "AuthenticAMD",
        "NotGenuineIntel",
        "_GenuineIntel",
        "GenuineIntel suffix",
    ] {
        assert!(!intel_identifier(identifier));
    }
}

#[test]
fn processor_topology_probe() -> Result<()> {
    let classes = efficiency_classes();
    let folder = tempfile::tempdir()?;
    let host = Host::probe(folder.path(), false, Default::default());
    #[cfg(windows)]
    {
        assert!(
            !classes.is_empty(),
            "GetLogicalProcessorInformationEx returned no core records"
        );
        let identifier = std::env::var("PROCESSOR_IDENTIFIER")?;
        let mixed = classes.iter().any(|&class| class != classes[0]);
        assert_eq!(host.intel_hybrid, mixed && intel_identifier(&identifier));
        println!(
            "GetLogicalProcessorInformationEx records={} classes={:?} Intel={} hybrid={}",
            classes.len(),
            classes.iter().collect::<std::collections::BTreeSet<_>>(),
            intel_identifier(&identifier),
            host.intel_hybrid
        );
    }
    #[cfg(not(windows))]
    assert!(classes.is_empty() && !host.intel_hybrid);
    Ok(())
}

#[test]
fn intel_core_placement_respects_declared_and_effective_values() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let load_result = legacy::load()?;
    let test =
        |hybrid, options: &str, shell: &str, ini: &str, contents: Option<&str>| -> Result<()> {
            let option = launch_options(&Ini::decode(options.as_bytes())?);
            let host = Host {
                intel_hybrid: hybrid,
                inherited: Map::from([("VELO_CORES".into(), shell.into())]),
                ..Host::default()
            };
            let environment = overrides(&Ini::decode(ini.as_bytes())?);
            let (variables, _) = scoped_env(
                folder.path(),
                &load_result,
                &option,
                &Map::new(),
                &environment,
                &host,
            )?;
            assert_eq!(
                variables.get("VELO_CORES").map(String::as_str),
                contents,
                "hybrid={hybrid} {options:?} {shell:?} {ini:?}"
            );
            Ok(())
        };
    for options in [
        "",
        "cpu_cores=",
        "cpu_cores=default",
        "CPU_CORES = FaSt",
        "cpu_cores=spread\ncpu_cores=FAST#last",
        "cpu_cores=title\rcpu_cores=fast; last",
    ] {
        test(true, options, "", "", Some("free"))?;
        test(true, options, "  TiTlE  ", "", Some("  TiTlE  "))?;
        test(false, options, "", "", None)?;
    }
    for options in [
        "cpu_cores=spread",
        "cpu_cores=fast\ncpu_cores=SpReAd",
        "cpu_cores=invalid",
    ] {
        test(true, options, "", "", None)?;
        test(true, options, "title", "", Some("title"))?;
    }
    test(
        true,
        "cpu_cores=title\ncpu_cores=default",
        "free",
        "",
        Some("title"),
    )?;
    test(
        true,
        "cpu_cores=free\ncpu_cores=spread",
        "title",
        "",
        Some("free"),
    )?;
    test(
        true,
        "cpu_cores=free",
        "title",
        "velo_cores = title",
        Some("title"),
    )?;
    test(true, "cpu_cores=title", "free", "VELO_CORES=", None)?;
    test(
        true,
        "cpu_cores=fast",
        "title",
        "VELO_CORES=fast\nvelo_cores =",
        None,
    )?;
    test(true, "", "title", "VELO_CORES=fast", Some("fast"))?;
    Ok(())
}

#[test]
fn lpe_hybrids_leave_default_core_placement_to_the_engine() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let load_result = legacy::load()?;
    let cores = |lpe_cores, options: &str| -> Result<Option<String>> {
        let option = launch_options(&Ini::decode(options.as_bytes())?);
        let host = Host {
            intel_hybrid: true,
            lpe_cores,
            ..Host::default()
        };
        let (variables, _) = scoped_env(
            folder.path(),
            &load_result,
            &option,
            &Map::new(),
            &Map::new(),
            &host,
        )?;
        Ok(variables.get("VELO_CORES").cloned())
    };
    for lpe_cores in [2, 4] {
        for options in ["", "cpu_cores=default", "cpu_cores=fast"] {
            assert_eq!(cores(lpe_cores, options)?, None, "{lpe_cores} {options:?}");
        }
        assert_eq!(
            cores(lpe_cores, "cpu_cores=no-lpe")?.as_deref(),
            Some("no-lpe")
        );
        assert_eq!(cores(lpe_cores, "cpu_cores=free")?.as_deref(), Some("free"));
    }
    assert_eq!(cores(0, "")?.as_deref(), Some("free"));
    Ok(())
}

#[test]
fn v06_pins_are_version_and_leaf_specific() -> Result<()> {
    let load_for_result = legacy::load_for(legacy::V06)?;
    assert_eq!(load_for_result.index.files.len(), 2);
    for (leaf, sha, arch) in [
        ("velo.exe", legacy::V06_V3, "x86-64-v3"),
        ("velo-znver5.exe", legacy::V06_ZEN, "znver5"),
    ] {
        assert_eq!(legacy::identify(legacy::V06, leaf, sha), Some(arch));
        for marker in [
            "v0.6",
            "v0.6.0",
            "v0.6.1",
            "v0.6.1-hotfix",
            "v0.6.2",
            "v0.6.2-hotfix",
            "v0.6.3",
            "v0.6.3-hotfix",
            "v0.6-experimental",
        ] {
            assert_eq!(legacy::identify(marker, leaf, sha), Some(arch));
            assert_eq!(legacy::load_for(marker)?.index.release, legacy::V06);
        }
        for another in [
            "v0.5.3", "v0.5.1", "v0.60", "v0.9.0", "v0.6.1.0", "v0.6.2.0", "v0.6.3.0",
        ] {
            assert_eq!(legacy::identify(another, leaf, sha), None);
        }
    }
    for digest in [legacy::V06_ZEN, "fork"] {
        assert_eq!(legacy::identify(legacy::V06, "velo.exe", digest), None);
    }
    Ok(())
}

#[test]
fn auto_requires_a_file_inside_mfg() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let load_for_result = legacy::load_for(legacy::V06)?;
    let validated_result = validated(&load_for_result, &Map::new())?;
    let mut mapping = Map::new();
    fs::create_dir_all(folder.path().join("bin/mfg/winmm.dll"))?;
    fs::write(folder.path().join("MFGUnlocker.dll"), [])?;
    options(
        &validated_result,
        &mut mapping,
        &Mfg::detect(folder.path(), "auto", &Map::new(), &Host::default()),
    );
    assert!(!mapping.contains_key("VELO_MFG_UNLOCKER"));
    fs::write(folder.path().join("bin/mfg/MFGUnlocker.dll"), [])?;
    options(
        &validated_result,
        &mut mapping,
        &Mfg::detect(folder.path(), "auto", &Map::new(), &Host::default()),
    );
    assert_eq!(mapping["VELO_MFG_UNLOCKER"], "1");
    Ok(())
}

#[test]
fn inherited_disabled_survives_auto() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let load_for_result = legacy::load_for(legacy::V06)?;
    let mut mapping = Map::from([("VELO_MFG_UNLOCKER".into(), "off".into())]);
    fs::create_dir_all(folder.path().join("mfg"))?;
    fs::write(folder.path().join("mfg/winmm.dll"), [])?;
    let host = Host {
        inherited: mapping.clone(),
        ..Host::default()
    };
    options(
        &load_for_result.plan.shipped,
        &mut mapping,
        &Mfg::detect(folder.path(), "auto", &Map::new(), &host),
    );
    assert_eq!(mapping["VELO_MFG_UNLOCKER"], "off");
    Ok(())
}

#[test]
fn explicit_runtime_dir_is_authoritative() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    fs::create_dir_all(root.join("bin/dlss"))?;
    for leaf in [
        "sl.interposer.dll",
        "sl.common.dll",
        "sl.dlss_g.dll",
        "sl.reflex.dll",
        "sl.pcl.dll",
    ] {
        fs::write(root.join("bin/dlss").join(leaf), [])?;
    }
    assert!(streamline(root, &Map::new()));
    assert!(!streamline(
        root,
        &Map::from([("VELO_STREAMLINE_DIR".into(), "absent".into())])
    ));
    Ok(())
}

#[test]
fn cinematic_to_ps5_resets_interval() -> Result<()> {
    let load_for_result = legacy::load_for(legacy::V06)?;
    let mut option = load_for_result.plan.shipped.clone();
    let mut game = Map::new();
    load_for_result.quality["Cinematic"].patch(&mut option, &mut game);
    assert_eq!(game["sync_interval"], "default");
    load_for_result.quality["PS5 Pro"].patch(&mut option, &mut game);
    assert_eq!(game["sync_interval"], "default");
    assert_eq!(option["mfg_unlocker"], "auto");
    Ok(())
}

#[test]
fn runtime_keyset_and_nullable_tune() -> Result<()> {
    let load_for_result = legacy::load_for(legacy::V06)?;
    assert_eq!(load_for_result.plan.inherit.len(), 107);
    assert!(
        load_for_result
            .plan
            .inherit
            .iter()
            .any(|this_inherit| this_inherit == SHADER_REPLACE)
    );
    assert!(!load_for_result.plan.paths.contains_key(SHADER_REPLACE));
    assert_eq!(load_for_result.plan.options["shader_replace"][0], "auto");
    assert_eq!(load_for_result.plan.defaults.len(), 75);
    assert!(
        load_for_result
            .plan
            .inherit
            .iter()
            .any(|this_inherit| this_inherit == "VELO_TEXTURE_BIAS")
    );
    assert_eq!(load_for_result.plan.defaults["VELO_TEXTURE_BIAS"], "auto");
    assert_eq!(
        load_for_result.catalog.get("resolution")?.default,
        "default"
    );
    assert!(
        load_for_result
            .catalog
            .get("resolution")?
            .domain
            .accepts(&"5120x2160".into())
    );
    for (lookup_key, value) in [("VELO_CARD_CLOCK", "0"), ("VELO_XMEM_LAZY_COMMIT", "1")] {
        assert!(
            load_for_result
                .plan
                .inherit
                .iter()
                .any(|this_inherit| this_inherit == lookup_key)
        );
        assert_eq!(load_for_result.plan.defaults[lookup_key], value);
    }
    assert_eq!(load_for_result.plan.defaults["VELO_DEEP_BARRIERS"], "0");
    assert_eq!(load_for_result.plan.defaults["VELO_SMT_POLICY"], "prio");
    assert_eq!(
        load_for_result.plan.defaults["VELO_LIGHTING_SPLIT_4WAY"],
        "1"
    );
    assert_eq!(load_for_result.plan.defaults["VELO_NATIVE_FENCE_WAIT"], "0");
    assert_eq!(load_for_result.plan.defaults["VELO_FILL_AT_CLOSE"], "0");
    assert_eq!(load_for_result.catalog.get("frame_cap")?.codec, "shown_fps");
    assert_eq!(
        load_for_result.catalog.get("overlay_style")?.default,
        "quick"
    );
    assert_eq!(
        load_for_result.plan.defaults["VELO_READONLY_EXTENT_CACHE"],
        "0"
    );
    assert_eq!(load_for_result.plan.options["low_memory"][0], "off");
    assert!(!load_for_result.plan.computed.contains_key("memory_saver"));
    for name in [
        "VELO_FRAME_CAP",
        "VELO_CORES",
        "VELO_RECORDER_WORKERS",
        "VELO_SUBRENDER_WORKERS",
        "VELO_INFLATE_CACHE_MB",
        "VELO_ASYNC_RESIDENT",
        "VELO_RAM_TRIM",
        "VELO_STACKS_AT_KILL",
        "VELO_TITLE_WATCHDOG",
        "VELO_FIXUP_MISS_REPORT",
        "VELO_DESC_WAIT_ON_ADDR",
    ] {
        assert!(
            load_for_result
                .plan
                .inherit
                .iter()
                .any(|this_inherit| this_inherit == name)
        );
        assert!(!load_for_result.plan.defaults.contains_key(name));
    }
    for name in [
        "VELO_KEEP_DRAWN_PIPELINES",
        "VELO_SHADER_DENSE_USER_DATA",
        "VELO_JOIN_WAKE",
    ] {
        assert!(
            load_for_result
                .plan
                .inherit
                .iter()
                .any(|this_inherit| this_inherit == name)
        );
        assert_eq!(load_for_result.plan.defaults[name], "1");
    }
    assert!(
        load_for_result
            .plan
            .inherit
            .iter()
            .any(|this_inherit| this_inherit == "VELO_SHADER_TUNE_JSON")
    );
    assert!(
        !load_for_result
            .plan
            .defaults
            .contains_key("VELO_SHADER_TUNE_JSON")
    );
    assert!(
        !load_for_result
            .plan
            .paths
            .contains_key("VELO_SHADER_TUNE_JSON")
    );
    Ok(())
}

#[test]
fn desc_wait_on_addr_uses_engine_default_and_honors_explicit_overrides() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let load_result = legacy::load()?;
    let lookup_key = "VELO_DESC_WAIT_ON_ADDR";

    // Unset -> omitted so the engine R3 default (true) takes effect.
    let mut host = Host::default();
    let (unset, _) = scoped_env(
        tempdir_result.path(),
        &load_result,
        &load_result.plan.shipped,
        &Map::new(),
        &Map::new(),
        &host,
    )?;
    assert!(!unset.contains_key(lookup_key));

    // Explicit shell opt-out ("0") is inherited and preserved.
    host.inherited.insert(lookup_key.into(), "0".into());
    let (shell_off, _) = scoped_env(
        tempdir_result.path(),
        &load_result,
        &load_result.plan.shipped,
        &Map::new(),
        &Map::new(),
        &host,
    )?;
    assert_eq!(shell_off.get(lookup_key).map(String::as_str), Some("0"));

    // Explicit env.ini override wins over shell.
    let ini = Map::from([(lookup_key.into(), "1".into())]);
    let (ini_on, _) = scoped_env(
        tempdir_result.path(),
        &load_result,
        &load_result.plan.shipped,
        &Map::new(),
        &ini,
        &host,
    )?;
    assert_eq!(ini_on.get(lookup_key).map(String::as_str), Some("1"));

    // v0.7 launcher path also leaves it unset by default and honors explicit [overrides].
    let mut config = super::super::VeloConfig::default();
    let (v07_unset, _) = v07_env(tempdir_result.path(), &config, &Host::default())?;
    assert!(!v07_unset.contains_key(lookup_key));
    config.overrides.insert(lookup_key.into(), "0".into());
    let (v07_off, _) = v07_env(tempdir_result.path(), &config, &Host::default())?;
    assert_eq!(v07_off.get(lookup_key).map(String::as_str), Some("0"));
    Ok(())
}

#[test]
fn fixup_miss_reporting_is_inherited_only_when_set() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let load_result = legacy::load()?;
    let lookup_key = "VELO_FIXUP_MISS_REPORT";
    let mut host = Host::default();
    let variables = |host: &Host| {
        scoped_env(
            tempdir_result.path(),
            &load_result,
            &load_result.plan.shipped,
            &Map::new(),
            &Map::new(),
            host,
        )
    };
    assert!(!variables(&host)?.0.contains_key(lookup_key));
    host.inherited.insert(lookup_key.into(), "1".into());
    assert_eq!(variables(&host)?.0[lookup_key], "1");
    Ok(())
}

#[test]
fn card_clock_and_lazy_commit_apply_env_ini_after_shell() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let load_result = legacy::load()?;
    let settings = |clock: &str, lazy: &str| {
        Map::<String>::from([
            ("VELO_CARD_CLOCK".into(), clock.into()),
            ("VELO_XMEM_LAZY_COMMIT".into(), lazy.into()),
        ])
    };
    let host = Host {
        inherited: settings("1", "0"),
        ..Host::default()
    };
    let game = Map::new();
    for (ini, expected) in [
        (Map::new(), settings("1", "0")),
        (settings("0", "1"), settings("0", "1")),
    ] {
        let (variables, _) = scoped_env(
            tempdir_result.path(),
            &load_result,
            &load_result.plan.shipped,
            &game,
            &ini,
            &host,
        )?;
        for (lookup_key, value) in expected {
            assert_eq!(variables[&lookup_key], value);
        }
    }
    Ok(())
}

#[test]
fn mfg_domain_and_default() -> Result<()> {
    let load_for_result = legacy::load_for(legacy::V06)?;
    let definition = load_for_result.catalog.get("mfg_unlocker")?;
    for chosen_mode in ["auto", "on", "off"] {
        assert!(definition.domain.accepts(&chosen_mode.into()));
    }
    assert_eq!(definition.default, "auto");
    assert_eq!(
        validated(
            &load_for_result,
            &Map::from([("mfg_unlocker".into(), "unknown".into())])
        )?["mfg_unlocker"],
        "auto"
    );
    Ok(())
}

#[test]
fn missing_xess_runtime_uses_standard_backend() -> Result<()> {
    let load_for_result = legacy::load_for(legacy::V06)?;
    let tempdir_result = tempfile::tempdir()?;
    let (output, _) = scoped_env(
        tempdir_result.path(),
        &load_for_result,
        &Map::from([("xess_fg".into(), "2".into())]),
        &Map::new(),
        &Map::new(),
        &Host::default(),
    )?;
    assert!(!output.contains_key("VELO_XESS_FG"));
    assert_eq!(output["VELO_FG_BACKEND"], "streamline");
    Ok(())
}

#[test]
fn launcher_prewarm_respects_frontier_precedence() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let load_for_result = legacy::load_for(legacy::V06)?;
    let tier = |choice: &str, shell: &str, ini: &str| -> Result<Option<String>> {
        let mut this_shipped = load_for_result.plan.shipped.clone();
        if !choice.is_empty() {
            this_shipped.insert("launcher_prewarm_tier".into(), choice.into());
        }
        let mut host = Host::default();
        if !shell.is_empty() {
            host.inherited
                .insert("VELO_PREWARM_TIER".into(), shell.into());
        }
        let environment = overrides(&Ini::decode(ini.as_bytes())?);
        let (output, _) = scoped_env(
            folder.path(),
            &load_for_result,
            &this_shipped,
            &Map::new(),
            &environment,
            &host,
        )?;
        assert!(!output.contains_key("VELO_LAUNCHER_PREWARM_TIER"));
        Ok(output.get("VELO_PREWARM_TIER").cloned())
    };
    assert_eq!(tier("", "", "")?.as_deref(), Some("full"));
    assert_eq!(tier("", "essential", "")?.as_deref(), Some("essential"));
    assert_eq!(tier("unknown", "", "")?.as_deref(), Some("full"));
    assert_eq!(tier("essential", "full", "")?.as_deref(), Some("essential"));
    assert_eq!(
        tier("full", "", "VELO_PREWARM_TIER=essential")?.as_deref(),
        Some("essential")
    );
    assert_eq!(
        tier("essential", "", "VELO_PREWARM_TIER=full")?.as_deref(),
        Some("full")
    );
    assert_eq!(tier("essential", "", "VELO_PREWARM_TIER=")?, None);
    Ok(())
}

#[test]
fn heatwave_precedence() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let lookup_key = "VELO_SKIP_PIPELINES";
    let trio = "0ae87df57872cddb,a9f81cb27f8acf70,731a39171b568298";
    let load_result = legacy::load()?;
    let run = |choice: &str, shell: &str, ini: &str| -> Result<Map<String>> {
        let mut this_shipped = load_result.plan.shipped.clone();
        if !choice.is_empty() {
            this_shipped.insert("launcher_heatwave".into(), choice.into());
        }
        let mut host = Host::default();
        if !shell.is_empty() {
            host.inherited.insert(lookup_key.into(), shell.into());
        }
        let environment = overrides(&Ini::decode(ini.as_bytes())?);
        Ok(scoped_env(
            folder.path(),
            &load_result,
            &this_shipped,
            &Map::new(),
            &environment,
            &host,
        )?
        .0)
    };
    assert_eq!(run("", "", "")?, run("on", "", "")?);
    assert!(!run("", "", "")?.contains_key(lookup_key));
    assert_eq!(run("off", "", "")?[lookup_key], trio);
    assert_eq!(
        run("off", "", "VELO_SKIP_PIPELINES = 1111222233334444")?[lookup_key],
        format!("1111222233334444,{trio}")
    );
    assert_eq!(
        run(
            "off",
            "AAAA222233334444,0AE87DF57872CDDB",
            "velo_skip_pipelines=aaaa222233334444,BBBB222233334444"
        )?[lookup_key],
        "aaaa222233334444,0ae87df57872cddb,bbbb222233334444,a9f81cb27f8acf70,731a39171b568298"
    );
    assert!(!run("off", trio, "VELO_SKIP_PIPELINES =")?.contains_key(lookup_key));
    Ok(())
}

#[test]
fn rtx40_auto_requests_mfg_without_claiming_a_verified_dll() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let load_for_result = legacy::load_for(legacy::V06)?;
    let mut host = Host::default();
    host.gpu.gpu = Some("NVIDIA GeForce RTX 4070 Ti".into());
    let mut option = Map::from([("mfg_unlocker".into(), "auto".into())]);
    let lookup_key = "VELO_MFG_UNLOCKER";
    let environment = Map::new();
    let mfg = Mfg::detect(root, "auto", &environment, &host);
    assert_eq!(
        facts(root, &host.gpu, "primary", false, &mfg)["unlock_verified"],
        false
    );
    for mult in ["3x", "4x", "5x", "6x"] {
        let game = Map::from([("frame_generation".into(), mult.into())]);
        let (resource_view, notice) = preview(
            root,
            &load_for_result,
            &option,
            &game,
            &environment,
            &host.gpu,
        )?;
        assert!(
            !resource_view
                .findings
                .iter()
                .any(|finding| finding == "fg.unlock")
        );
        assert!(notice.is_none());
        let (output, warnings) =
            scoped_env(root, &load_for_result, &option, &game, &environment, &host)?;
        assert_eq!(output[lookup_key], "1");
        assert!(!output.contains_key("VELO_MFG_UNLOCKER_DLL"));
        assert!(!warnings.iter().any(|warning| warning == "fg.unlock"));
        for (chosen_mode, shell, override_value, expected) in [
            ("auto", Some("0"), None, Some("0")),
            ("auto", None, Some("0"), Some("0")),
            ("auto", None, Some(""), None),
            ("auto", Some("0"), Some("1"), Some("1")),
            ("off", Some("1"), None, Some("0")),
            ("off", None, Some("1"), Some("1")),
        ] {
            let variables = |contents: Option<&str>| {
                contents
                    .map(|this_text| Map::from([(lookup_key.into(), this_text.into())]))
                    .unwrap_or_default()
            };
            host.inherited = variables(shell);
            option.insert("mfg_unlocker".into(), chosen_mode.into());
            let (output, _) = scoped_env(
                root,
                &load_for_result,
                &option,
                &game,
                &variables(override_value),
                &host,
            )?;
            assert_eq!(
                output.get(lookup_key).map(String::as_str),
                expected,
                "{mult} {chosen_mode} {shell:?} {override_value:?}"
            );
        }
        host.inherited.clear();
        option.insert("mfg_unlocker".into(), "auto".into());
    }
    Ok(())
}

#[test]
fn mfg_auto_uses_effective_multiplier_adapter_release_and_dll() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let mut host = Host::default();
    let load_for_result = legacy::load_for(legacy::V06)?;
    let auto = Map::from([("mfg_unlocker".into(), "auto".into())]);
    let library = root.join("bin/mfg/winmm.dll");
    fs::create_dir_all(library.parent().unwrap())?;
    for (gpu, mult, ini, installed, flag, fallback) in [
        ("4090", "off", "", false, None, false),
        ("4090", "2x", "", false, None, false),
        ("4090", "2x", "", true, Some("1"), false),
        ("4090", "2x", "4X", false, Some("1"), false),
        ("4090", "6x", "2x", false, None, false),
        ("  4060 Laptop", "3x", "", false, Some("1"), false),
        ("5090", "3x", "", false, None, false),
        ("5080", "4x", "", false, None, false),
        ("5090", "4x", "", true, None, false),
        ("3080", "3x", "", false, None, true),
        ("3080", "3x", "", true, Some("1"), false),
        ("2060", "4x", "", false, None, true),
    ] {
        host.gpu.gpu = Some(format!("NVIDIA GeForce rTx {gpu}"));
        let game = Map::from([("frame_generation".into(), mult.into())]);
        let mut environment = Map::new();
        if !ini.is_empty() {
            environment.insert("VELO_FRAME_GENERATION".into(), ini.into());
        }
        if installed {
            fs::write(&library, [])?;
        }
        let (output, _) = scoped_env(root, &load_for_result, &auto, &game, &environment, &host)?;
        assert_eq!(
            output.get("VELO_MFG_UNLOCKER").map(String::as_str),
            flag,
            "{gpu} {mult} {ini}"
        );
        assert_eq!(
            output
                .get("VELO_FRAME_GENERATOR")
                .is_some_and(|value| value == "mvfg"),
            fallback,
            "{gpu} {mult}"
        );
        if installed {
            fs::remove_file(&library)?;
        }
    }
    Ok(())
}

#[test]
fn bb7_search_order_and_unlock_facts() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let mut host = Host {
        local: Some(root.join("local")),
        ..Default::default()
    };
    let load_for_result = legacy::load_for(legacy::V06)?;
    let mut validated_result = validated(&load_for_result, &Map::new())?;
    validated_result.insert("mfg_unlocker".into(), "on".into());
    let environment = Map::new();
    let game = Map::new();
    let mut candidates = vec![];
    for folder in [
        "bin/mfg",
        "mfg",
        "local/velo/mfg",
        "local/velo/mfg-unlocker",
    ] {
        fs::create_dir_all(root.join(folder))?;
        for file in ["winmm.dll", "MFGUnlocker.dll"] {
            candidates.push(root.join(folder).join(file));
        }
    }
    candidates.push(root.join("bin/winmm.dll"));
    assert!(find_mfg(root, host.local.as_deref(), None).is_none());
    let check = |host: &Host, missing: bool| -> Result<()> {
        let mfg = Mfg::detect(root, "on", &environment, host);
        let known_facts = facts(root, &host.gpu, "primary", false, &mfg);
        let (resource_view, _) = solve(
            &load_for_result,
            &validated_result,
            &game,
            &environment,
            &known_facts,
        )?;
        assert_eq!(
            resource_view
                .findings
                .iter()
                .any(|finding| finding == "fg.unlock"),
            missing
        );
        if !missing {
            assert!(
                resource_view.initial_blockers.is_empty()
                    && resource_view.changes.is_empty()
                    && resource_view.blockers.is_empty()
            );
        }
        Ok(())
    };
    check(&host, true)?;
    for library in candidates.iter().rev() {
        fs::write(library, [])?;
        assert_eq!(
            find_mfg(root, host.local.as_deref(), None).as_ref(),
            Some(library)
        );
    }
    for library in &candidates {
        assert_eq!(
            find_mfg(root, host.local.as_deref(), None).as_ref(),
            Some(library)
        );
        check(&host, false)?;
        fs::remove_file(library)?;
    }
    for model in ["2060", "3060 Ti", "4090", "5090"] {
        host.gpu.gpu = Some(format!("NVIDIA GeForce RTX {model}"));
        check(&host, true)?;
        fs::write(root.join("bin/winmm.dll"), [])?;
        check(&host, model == "5090")?;
        fs::remove_file(root.join("bin/winmm.dll"))?;
    }
    Ok(())
}

#[test]
fn bb7_preview_explicit_path_and_live_xess() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let load_for_result = legacy::load_for(legacy::V06)?;
    let mut mapping = Map::from([("mfg_unlocker".into(), "on".into())]);
    let game = Map::from([("frame_generation".into(), "3x".into())]);
    let environment = Map::from([("VELO_MFG_UNLOCKER_DLL".into(), "custom.dll".into())]);
    let mut gpu = discover::Hardware::default();
    let (resource_view, notice) =
        preview(root, &load_for_result, &mapping, &game, &environment, &gpu)?;
    assert!(
        resource_view
            .findings
            .iter()
            .any(|finding| finding == "fg.unlock")
    );
    assert!(notice.unwrap().contains("DLL"));
    fs::create_dir(root.join("bin"))?;
    fs::write(root.join("custom.dll"), [])?;
    for dual in [false, true] {
        if dual {
            fs::write(root.join("bin/winmm.dll"), [])?;
        }
        let (resource_view, notice) =
            preview(root, &load_for_result, &mapping, &game, &environment, &gpu)?;
        assert_eq!(notice, dual.then_some(DUAL_WARNING));
        assert!(
            resource_view.initial_blockers.is_empty()
                && resource_view.changes.is_empty()
                && resource_view.blockers.is_empty()
        );
        let (variables, warnings) = scoped_env(
            root,
            &load_for_result,
            &mapping,
            &game,
            &environment,
            &Host::default(),
        )?;
        assert_eq!(variables["VELO_MFG_UNLOCKER"], "1");
        assert_eq!(warnings.iter().any(|warning| warning == DUAL_WARNING), dual);
    }
    gpu.gpu = Some("GeForce RTX 5090".into());
    let (_, notice) = preview(root, &load_for_result, &mapping, &game, &environment, &gpu)?;
    assert!(notice.unwrap().contains("RTX 50"));
    mapping.insert("xess_fg".into(), "2".into());
    let check_owner = |environment: &Map<String>, active| -> Result<()> {
        let (resource_view, _) =
            preview(root, &load_for_result, &mapping, &game, environment, &gpu)?;
        assert_eq!(
            resource_view
                .initial_blockers
                .iter()
                .any(|initial_blocker| initial_blocker == "fg.owner"),
            active
        );
        assert_eq!(
            resource_view
                .changes
                .iter()
                .any(|change| change.key == "frame_generation"),
            active
        );
        let (_, warnings) = scoped_env(
            root,
            &load_for_result,
            &mapping,
            &game,
            environment,
            &Host::default(),
        )?;
        assert_eq!(warnings.iter().any(|warning| warning == "fg.owner"), active);
        Ok(())
    };
    check_owner(&environment, false)?;
    fs::create_dir(root.join("bin/xess"))?;
    fs::write(root.join("bin/xess/libxess_fg.dll"), [])?;
    check_owner(&environment, false)?;
    fs::write(root.join("bin/xess/libxell.dll"), [])?;
    check_owner(&environment, true)?;
    let mut disabled = environment;
    disabled.insert("VELO_FRAME_WARP".into(), "on".into());
    check_owner(&disabled, false)?;
    disabled.remove("VELO_FRAME_WARP");
    disabled.insert("VELO_XESS_FG".into(), "off".into());
    check_owner(&disabled, false)?;
    Ok(())
}

#[test]
fn install_pack_wins_until_shared_cache_has_a_pack() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = resolved_root(tempdir_result.path())?;
    let owned = root.join("cache-v06");
    let local = root.join("local");
    let shared = local.join("velo-epoch3-frontier/cache-v06");
    let host = Host {
        local: Some(local),
        ..Default::default()
    };
    let load_for_result = legacy::load_for(legacy::V06)?;
    let selected = || -> Result<PathBuf> {
        let (environment, _) = scoped_env(
            &root,
            &load_for_result,
            &load_for_result.plan.shipped,
            &Map::new(),
            &Map::new(),
            &host,
        )?;
        Ok(PathBuf::from(&environment["VELO_CACHE_DIR"]))
    };
    assert_eq!(selected()?, shared);
    fs::create_dir(&owned)?;
    for name in ["blobs.data", "shaders.index"] {
        fs::write(owned.join(name), b"pack")?;
        assert_eq!(selected()?, owned);
        fs::remove_file(owned.join(name))?;
    }
    let generation = owned.join("blobs-windows-v1-test/blobs-generation-1");
    fs::create_dir_all(&generation)?;
    fs::write(generation.join("part.data"), b"pack")?;
    let marker = generation.join(".compact.incomplete");
    fs::write(&marker, [])?;
    assert_eq!(selected()?, shared);
    fs::remove_file(marker)?;
    assert_eq!(selected()?, owned);
    fs::write(shared.join("blobs.index"), b"index")?;
    assert_eq!(selected()?, shared);
    Ok(())
}

#[test]
fn compaction_depends_on_adapter_identity_not_vram() -> Result<()> {
    let load_for_result = legacy::load_for(legacy::V06)?;
    let tempdir_result = tempfile::tempdir()?;
    for (name, vendor, mib, expected) in [
        (None, None, 0, None),
        (Some("Display Adapter"), None, 16384, None),
        (Some("NVIDIA"), None, 0, Some("1")),
        (Some("radeon"), None, 12288, Some("0")),
        (Some("Intel(R) Arc"), None, 16384, Some("1")),
        (None, Some(0x1002), 0, Some("0")),
        (None, Some(0x10de), 8192, Some("1")),
        (Some("NotIntel"), None, 8192, None),
    ] {
        let host = Host {
            gpu: discover::Hardware {
                gpu: name.map(str::to_owned),
                vendor,
                dedicated_mib: Some(mib),
                ..Default::default()
            },
            ..Default::default()
        };
        let (variables, _) = scoped_env(
            tempdir_result.path(),
            &load_for_result,
            &load_for_result.plan.shipped,
            &Map::new(),
            &Map::new(),
            &host,
        )?;
        assert_eq!(
            variables.get("VELO_RT_OWN_COMPACTION").map(String::as_str),
            expected,
            "{name:?} {vendor:?} {mib}"
        );
    }
    Ok(())
}

fn memory_env(
    legacy: &Legacy,
    options: &str,
    ram: u64,
    shell: &str,
    ini: &str,
) -> Result<Map<String>> {
    memory_env_in(
        tempfile::tempdir()?.path(),
        legacy,
        options,
        ram,
        shell,
        ini,
    )
}

fn memory_env_in(
    root: &Path,
    legacy: &Legacy,
    options: &str,
    ram: u64,
    shell: &str,
    ini: &str,
) -> Result<Map<String>> {
    let mut this_shipped = legacy.plan.shipped.clone();
    this_shipped.extend(Ini::decode(options.as_bytes())?.values(""));
    let host = Host {
        ram,
        logical: 16,
        inherited: overrides(&Ini::decode(shell.as_bytes())?),
        ..Host::default()
    };
    let environment = overrides(&Ini::decode(ini.as_bytes())?);
    Ok(scoped_env(
        root,
        legacy,
        &this_shipped,
        &Map::new(),
        &environment,
        &host,
    )?
    .0)
}

fn memory_vars(output: &Map<String>) -> Vec<(&'static str, Option<&str>)> {
    MEMORY_VARS
        .iter()
        .map(|memory_variable| {
            (
                *memory_variable,
                output.get(*memory_variable).map(String::as_str),
            )
        })
        .collect()
}

fn expected_memory<'a>(pairs: &[(&'static str, &'a str)]) -> Vec<(&'static str, Option<&'a str>)> {
    MEMORY_VARS
        .iter()
        .map(|memory_variable| {
            (
                *memory_variable,
                pairs
                    .iter()
                    .find(|(name, _)| name == memory_variable)
                    .map(|(_, v)| *v),
            )
        })
        .collect()
}

const LOW_RAM_PURGE: [(&str, &str); 9] = [
    LOW_RAM[0],
    LOW_RAM[1],
    LOW_RAM[2],
    LOW_RAM[3],
    LOW_RAM[4],
    LOW_RAM[5],
    LOW_RAM[6],
    LOW_RAM[7],
    ("MIMALLOC_PURGE_DELAY", "10"),
];

#[test]
fn memory_mode_auto_keeps_the_v06_ram_policy() -> Result<()> {
    let load_for_result = legacy::load_for(legacy::V06)?;
    let base = [
        ("VELO_PREWARM_TIER", "full"),
        ("VELO_KEEP_DRAWN_PIPELINES", "1"),
    ];
    for (ram, lasting, inflate, purge) in [
        (0, "1", None, None),
        (15359, "0", None, Some("10")),
        (15360, "0", None, Some("10")),
        (16384, "0", None, Some("10")),
        (16385, "0", None, None),
        (22527, "0", None, None),
        (22528, "0", Some("192"), None),
        (32768, "0", Some("192"), None),
        (32769, "1", None, None),
    ] {
        let mut expected = base.to_vec();
        expected.push(("VELO_KEEP_LASTING_PIPELINES", lasting));
        expected.extend(inflate.map(|this_inflate| ("VELO_INFLATE_CACHE_MB", this_inflate)));
        expected.extend(purge.map(|this_purge| ("MIMALLOC_PURGE_DELAY", this_purge)));
        for options in [
            "",
            "low_memory=off",
            "low_memory=OFF",
            "low_memory=",
            "low_memory=maybe",
            "memory_saver=on",
            "memory_saver=on\nlow_memory=off",
        ] {
            let output = memory_env(&load_for_result, options, ram, "", "")?;
            assert_eq!(
                memory_vars(&output),
                expected_memory(&expected),
                "{ram} {options:?}"
            );
        }
    }
    let drawn = memory_env(&load_for_result, "pipeline_hold=drawn", 65536, "", "")?;
    assert_eq!(drawn["VELO_KEEP_LASTING_PIPELINES"], "0");
    Ok(())
}

#[test]
fn memory_mode_low_ram_sets_every_var_at_every_ram_size() -> Result<()> {
    let load_for_result = legacy::load_for(legacy::V06)?;
    for ram in [0, 15359, 16384, 16385, 32768, 32769, 65536] {
        for options in [
            "low_memory=on",
            "low_memory=ON",
            "low_memory=on\npipeline_hold=all",
            "low_memory=on\npipeline_hold=drawn",
            "low_memory=on\nmemory_saver=off",
        ] {
            let output = memory_env(&load_for_result, options, ram, "", "")?;
            assert_eq!(
                memory_vars(&output),
                expected_memory(&LOW_RAM_PURGE),
                "{ram} {options:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn memory_mode_toggle_changes_only_memory_vars() -> Result<()> {
    let load_for_result = legacy::load_for(legacy::V06)?;
    for ram in [0, 16384, 24576, 65536] {
        for extra in [
            "",
            "stream_pool_12g=on\nthreads_auto=4\nframe_warp=on\nxess_fg=2",
            "display_mode=fullscreen\nhdr=on\nrr_mode=quality\nbackground_fps=30",
        ] {
            let folder = tempfile::tempdir()?;
            let auto = memory_env_in(
                folder.path(),
                &load_for_result,
                &format!("{extra}\nlow_memory=off"),
                ram,
                "",
                "",
            )?;
            let low = memory_env_in(
                folder.path(),
                &load_for_result,
                &format!("{extra}\nlow_memory=on"),
                ram,
                "",
                "",
            )?;
            for lookup_key in auto.keys().chain(low.keys()) {
                if !MEMORY_VARS.contains(&lookup_key.as_str()) {
                    assert_eq!(
                        auto.get(lookup_key),
                        low.get(lookup_key),
                        "{ram} {extra:?} {lookup_key}"
                    );
                }
            }
            assert_ne!(memory_vars(&auto), memory_vars(&low), "{ram} {extra:?}");
        }
    }
    Ok(())
}

#[test]
fn memory_mode_shell_env_ini_and_prewarm_choice_win() -> Result<()> {
    let load_for_result = legacy::load_for(legacy::V06)?;
    let shell = "VELO_PREWARM_TIER=full\nVELO_KEEP_LASTING_PIPELINES=1\nVELO_SHED_DXIL=0\nVELO_INFLATE_CACHE_MB=256\nVELO_TEX_UPLOAD_BOUND_MB=512\nVELO_COPY_SLABS_MB=1024\nVELO_WC_KEEP=0\nMIMALLOC_PURGE_DELAY=250";
    let ini = "VELO_PREWARM_TIER=full\nVELO_KEEP_LASTING_PIPELINES=1\nVELO_SHED_DXIL=0\nVELO_INFLATE_CACHE_MB=384\nVELO_TEX_UPLOAD_BOUND_MB=128\nVELO_COPY_SLABS_MB=32\nVELO_WC_KEEP=0\nMIMALLOC_PURGE_DELAY=50";
    let blank = "VELO_PREWARM_TIER=\nVELO_KEEP_LASTING_PIPELINES=\nVELO_SHED_DXIL=\nVELO_INFLATE_CACHE_MB=\nVELO_TEX_UPLOAD_BOUND_MB=\nVELO_COPY_SLABS_MB=\nVELO_WC_KEEP=\nMIMALLOC_PURGE_DELAY=";
    for ram in [0, 16384, 65536] {
        for chosen_mode in ["low_memory=off", "low_memory=on"] {
            let shelled = memory_env(&load_for_result, chosen_mode, ram, shell, "")?;
            for (k, v) in overrides(&Ini::decode(shell.as_bytes())?) {
                assert_eq!(shelled.get(&k), Some(&v), "{ram} {chosen_mode} {k}");
            }
            let ini_wins = memory_env(&load_for_result, chosen_mode, ram, shell, ini)?;
            for (k, v) in overrides(&Ini::decode(ini.as_bytes())?) {
                assert_eq!(ini_wins.get(&k), Some(&v), "{ram} {chosen_mode} {k}");
            }
            let cleared = memory_env(&load_for_result, chosen_mode, ram, shell, blank)?;
            for memory_variable in MEMORY_VARS
                .iter()
                .filter(|memory_variable| **memory_variable != "VELO_KEEP_DRAWN_PIPELINES")
            {
                assert!(
                    !cleared.contains_key(*memory_variable),
                    "{ram} {chosen_mode} {memory_variable}"
                );
            }
        }
        let full = memory_env(
            &load_for_result,
            "low_memory=on\nlauncher_prewarm_tier=full",
            ram,
            "",
            "",
        )?;
        assert_eq!(full["VELO_PREWARM_TIER"], "full");
        assert_eq!(full["VELO_SHED_DXIL"], "1");
        let essential = memory_env(
            &load_for_result,
            "launcher_prewarm_tier=essential",
            ram,
            "",
            "",
        )?;
        assert_eq!(essential["VELO_PREWARM_TIER"], "essential");
        assert!(!essential.contains_key("VELO_SHED_DXIL"));
        let ini_over_choice = memory_env(
            &load_for_result,
            "low_memory=on\nlauncher_prewarm_tier=full",
            ram,
            "",
            "VELO_PREWARM_TIER=essential",
        )?;
        assert_eq!(ini_over_choice["VELO_PREWARM_TIER"], "essential");
    }
    Ok(())
}

fn purge_with(
    legacy: &Legacy,
    options: &str,
    ram: u64,
    shell: Option<&str>,
) -> Result<Option<String>> {
    let folder = tempfile::tempdir()?;
    let mut this_shipped = legacy.plan.shipped.clone();
    this_shipped.extend(Ini::decode(options.as_bytes())?.values(""));
    let inherited = shell
        .map(|this_shell| Map::from([("MIMALLOC_PURGE_DELAY".to_string(), this_shell.to_string())]))
        .unwrap_or_default();
    let host = Host {
        ram,
        logical: 16,
        inherited,
        ..Host::default()
    };
    let mut output = scoped_env(
        folder.path(),
        legacy,
        &this_shipped,
        &Map::new(),
        &Map::new(),
        &host,
    )?
    .0;
    Ok(output.remove("MIMALLOC_PURGE_DELAY"))
}

#[test]
fn memory_mode_shell_purge_delay_matches_frontier() -> Result<()> {
    let load_for_result = legacy::load_for(legacy::V06)?;
    for (options, ram, shell, expected) in [
        ("low_memory=on", 65536, Some(" "), Some("10")),
        ("low_memory=on", 65536, Some(""), Some("10")),
        ("low_memory=on", 65536, Some(" 250 "), Some("250")),
        ("low_memory=on", 65536, None, Some("10")),
        ("low_memory=off", 16384, Some("\t"), Some("10")),
        ("low_memory=off", 16384, Some("250"), Some("250")),
        ("low_memory=off", 65536, Some(" "), None),
        ("low_memory=off", 65536, Some(" 40"), Some("40")),
    ] {
        assert_eq!(
            purge_with(&load_for_result, options, ram, shell)?.as_deref(),
            expected,
            "{options} {ram} {shell:?}"
        );
    }
    Ok(())
}

#[test]
fn memory_summary_names_the_mode_and_every_var() -> Result<()> {
    let variables = Map::from([
        ("VELO_PREWARM_TIER".to_string(), "essential".to_string()),
        ("VELO_WC_KEEP".to_string(), "16".to_string()),
        ("VELO_SHED_DXIL".to_string(), String::new()),
    ]);
    assert_eq!(
        memory_summary(true, &variables),
        "memory mode: Low RAM (VELO_PREWARM_TIER=essential, VELO_KEEP_DRAWN_PIPELINES=engine default, VELO_KEEP_LASTING_PIPELINES=engine default, VELO_SHED_DXIL=engine default, VELO_INFLATE_CACHE_MB=engine default, VELO_TEX_UPLOAD_BOUND_MB=engine default, VELO_COPY_SLABS_MB=engine default, VELO_WC_KEEP=16, MIMALLOC_PURGE_DELAY=engine default)"
    );
    assert!(
        memory_summary(false, &Map::new())
            .starts_with("memory mode: Auto (VELO_PREWARM_TIER=engine default, ")
    );
    let load_for_result = legacy::load_for(legacy::V06)?;
    let shell = "MIMALLOC_PURGE_DELAY=250\nVELO_SHED_DXIL=0";
    let retained = memory_summary(
        false,
        &memory_env(&load_for_result, "low_memory=off", 65536, shell, "")?,
    );
    assert!(retained.ends_with("VELO_WC_KEEP=engine default, MIMALLOC_PURGE_DELAY=250)"));
    assert!(retained.contains("VELO_SHED_DXIL=0"));
    let cleared = memory_env(
        &load_for_result,
        "low_memory=on",
        65536,
        shell,
        "MIMALLOC_PURGE_DELAY=",
    )?;
    assert!(
        memory_summary(true, &cleared)
            .ends_with("VELO_WC_KEEP=16, MIMALLOC_PURGE_DELAY=engine default)")
    );
    Ok(())
}

#[test]
fn memory_mode_fixture_pair_differs_only_in_memory_vars() -> Result<()> {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../../../../compat/v0.6/parity.json"))?;
    let find = |name: &str| {
        cases
            .iter()
            .find(|this_case| this_case.case == name)
            .unwrap()
    };
    let (auto, low) = (find("pair-auto"), find("pair-low"));
    assert_eq!(auto.args, low.args);
    for lookup_key in auto.expected.keys().chain(low.expected.keys()) {
        if !MEMORY_VARS.contains(&lookup_key.as_str()) {
            assert_eq!(
                auto.expected.get(lookup_key),
                low.expected.get(lookup_key),
                "{lookup_key}"
            );
        }
    }
    for (k, v) in LOW_RAM {
        assert_eq!(low.expected[k], v, "{k}");
    }
    assert_eq!(low.expected["MIMALLOC_PURGE_DELAY"], "10");
    assert_eq!(auto.expected["VELO_PREWARM_TIER"], "full");
    assert!(!auto.expected.contains_key("VELO_SHED_DXIL"));
    for name in [
        "low-16",
        "low-32",
        "low-64",
        "low-unknown",
        "low-below",
        "low-start",
    ] {
        let find_result = find(name);
        for (k, v) in LOW_RAM {
            assert_eq!(find_result.expected[k], v, "{name} {k}");
        }
    }
    Ok(())
}

#[test]
fn omitted_shader_replace_loads_a_bundled_pack_only_when_it_holds_dxil() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = resolved_root(tempdir_result.path())?;
    let load_result = legacy::load()?;
    assert!(!load_result.plan.shipped.contains_key("shader_replace"));
    let run = |chosen_mode: Option<&str>| -> Result<String> {
        let mut options = load_result.plan.shipped.clone();
        if let Some(chosen_mode) = chosen_mode {
            options.insert("shader_replace".into(), chosen_mode.into());
        }
        let (variables, _) = scoped_env(
            &root,
            &load_result,
            &options,
            &Map::new(),
            &Map::new(),
            &Host::default(),
        )?;
        Ok(variables[SHADER_REPLACE].clone())
    };
    for chosen_mode in [None, Some("auto"), Some("on"), Some("off")] {
        assert_eq!(run(chosen_mode)?, "off", "{chosen_mode:?}");
    }
    assert!(!root.join("bin").exists());
    let normal = root.join("bin/shader-replace");
    fs::create_dir_all(&normal)?;
    fs::write(normal.join("test"), [])?;
    fs::create_dir(normal.join("nested.dxil"))?;
    assert_eq!(run(None)?, "off");
    assert_eq!(run(Some("auto"))?, "off");
    assert_eq!(PathBuf::from(run(Some("on"))?), normal);
    assert_eq!(run(Some("off"))?, "off");
    fs::write(normal.join("0123456789abcdef.compute.DXIL"), [])?;
    assert_eq!(PathBuf::from(run(None)?), normal);
    assert_eq!(PathBuf::from(run(Some("auto"))?), normal);
    assert_eq!(PathBuf::from(run(Some("on"))?), normal);
    assert_eq!(PathBuf::from(run(Some(" ON "))?), normal);
    assert_eq!(run(Some("off"))?, "off");
    assert_eq!(run(Some("OFF"))?, "off");
    assert_eq!(fs::read_dir(root.join("bin"))?.count(), 1);
    Ok(())
}

#[test]
fn raw_launch_options_follow_the_same_shader_replace_rules() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = resolved_root(tempdir_result.path())?;
    let run = |chosen_mode: Option<&str>| -> Result<String> {
        let options = chosen_mode
            .map(|this_mode| Map::from([("shader_replace".into(), this_mode.to_owned())]))
            .unwrap_or_default();
        let mut output = Map::new();
        let mut warnings = Vec::new();
        shader_overrides(&root, &options, &Map::new(), &mut output, &mut warnings)?;
        assert!(warnings.is_empty());
        Ok(output[SHADER_REPLACE].clone())
    };
    let normal = root.join("bin/shader-replace");
    assert_eq!(run(None)?, "off");
    assert_eq!(run(Some("on"))?, "off");
    fs::create_dir_all(&normal)?;
    assert_eq!(run(None)?, "off");
    assert_eq!(PathBuf::from(run(Some("on"))?), normal);
    fs::write(normal.join("0123456789abcdef.pixel.dxil"), [])?;
    assert_eq!(PathBuf::from(run(None)?), normal);
    assert_eq!(PathBuf::from(run(Some("on"))?), normal);
    assert_eq!(run(Some("off"))?, "off");
    Ok(())
}

#[test]
fn alternate_shadows_take_priority_and_never_fall_back_to_stale_files() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = resolved_root(tempdir_result.path())?;
    let load_result = legacy::load()?;
    fs::create_dir_all(root.join("bin/shader-replace"))?;
    let alt = root.join("bin").join("shader-replace-alt");
    let warning = format!(
        "shadow_forms = alt: no {}; translated shaders are used",
        alt.display()
    );
    for present in [false, true] {
        if present {
            fs::create_dir(&alt)?;
        }
        for chosen_mode in ["off", "on"] {
            let options = Map::from([
                ("shadow_forms".into(), "alt".into()),
                ("shader_replace".into(), chosen_mode.into()),
            ]);
            let (variables, warnings) = scoped_env(
                &root,
                &load_result,
                &options,
                &Map::new(),
                &Map::new(),
                &Host::default(),
            )?;
            if present {
                assert_eq!(PathBuf::from(&variables[SHADER_REPLACE]), alt);
            } else {
                assert_eq!(variables[SHADER_REPLACE], "off");
            }
            assert_eq!(warnings.contains(&warning), !present);
        }
    }
    Ok(())
}

#[test]
fn texture_bias_uses_shell_then_env_ini() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let load_result = legacy::load()?;
    let lookup_key = "VELO_TEXTURE_BIAS";
    for (shell, ini, expected) in [
        ("", None, Some("auto")),
        ("0.75", None, Some("0.75")),
        ("0.75", Some("0.5"), Some("0.5")),
        ("0.75", Some(""), None),
    ] {
        let host = Host {
            inherited: Map::from([(lookup_key.into(), shell.into())]),
            ..Host::default()
        };
        let environment = ini
            .map(|this_ini| Map::from([(lookup_key.into(), this_ini.to_owned())]))
            .unwrap_or_default();
        let (output, _) = scoped_env(
            tempdir_result.path(),
            &load_result,
            &load_result.plan.shipped,
            &Map::new(),
            &environment,
            &host,
        )?;
        assert_eq!(output.get(lookup_key).map(String::as_str), expected);
    }
    Ok(())
}

#[test]
fn explicit_shader_environment_wins_over_both_override_modes() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    fs::create_dir_all(root.join("bin/shader-replace"))?;
    let load_result = legacy::load()?;
    let layer = |value: Option<&str>| {
        value
            .map(|this_value| Map::from([(SHADER_REPLACE.into(), this_value.to_owned())]))
            .unwrap_or_default()
    };
    for (shell, ini, expected) in [
        (Some("custom"), None, Some("custom")),
        (Some("off"), None, Some("off")),
        (None, Some("ini"), Some("ini")),
        (Some("custom"), Some("ini"), Some("ini")),
        (Some("custom"), Some("off"), Some("off")),
        (Some("custom"), Some(""), None),
    ] {
        let host = Host {
            inherited: layer(shell),
            ..Host::default()
        };
        for (lookup_key, value) in [
            ("shadow_forms", "alt"),
            ("shader_replace", "on"),
            ("shader_replace", "off"),
        ] {
            let option = Map::from([(lookup_key.into(), value.into())]);
            let (variables, warnings) =
                scoped_env(root, &load_result, &option, &Map::new(), &layer(ini), &host)?;
            assert_eq!(variables.get(SHADER_REPLACE).map(String::as_str), expected);
            assert!(
                !warnings
                    .iter()
                    .any(|warning| warning.starts_with("shadow_forms = alt:"))
            );
        }
    }
    Ok(())
}

#[test]
fn v06_auto_leaves_the_unlocker_off_for_skodar_on_ada() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let load_for_result = legacy::load_for(legacy::V06)?;
    let mut host = Host::default();
    host.gpu.gpu = Some("NVIDIA GeForce RTX 4090".into());
    let folder = root.join("bin/streamline");
    fs::create_dir_all(&folder)?;
    for file in [
        "sl.interposer.dll",
        "sl.common.dll",
        "sl.dlss_g.dll",
        "sl.reflex.dll",
        "sl.pcl.dll",
    ] {
        fs::write(folder.join(file), [])?;
    }
    let game = Map::from([
        ("frame_generation".into(), "3x".into()),
        ("frame_generator".into(), "skodar".into()),
    ]);
    let (output, warnings) = scoped_env(
        root,
        &load_for_result,
        &Map::new(),
        &game,
        &Map::new(),
        &host,
    )?;
    assert!(!output.contains_key("VELO_MFG_UNLOCKER"));
    assert!(!output.contains_key("VELO_FG_BACKEND"));
    assert!(!warnings.iter().any(|warning| warning == "fg.unlock"));
    let named = Map::from([("VELO_FRAME_GENERATOR".into(), "Skodar".into())]);
    let default_game = Map::from([("frame_generation".into(), "3x".into())]);
    let (output, _) = scoped_env(
        root,
        &load_for_result,
        &Map::new(),
        &default_game,
        &named,
        &host,
    )?;
    assert!(!output.contains_key("VELO_MFG_UNLOCKER"));
    let mapping = Map::from([("mfg_unlocker".into(), "on".into())]);
    let (output, _) = scoped_env(root, &load_for_result, &mapping, &game, &Map::new(), &host)?;
    assert_eq!(output["VELO_MFG_UNLOCKER"], "1");
    assert_eq!(output["VELO_FG_BACKEND"], "native");
    Ok(())
}

#[test]
fn v06_auto_skips_installed_unlocker_on_rtx_50() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let load_for_result = legacy::load_for(legacy::V06)?;
    let mut host = Host::default();
    host.gpu.gpu = Some("NVIDIA GeForce RTX 5090".into());
    fs::create_dir_all(root.join("bin/mfg"))?;
    fs::write(root.join("bin/mfg/winmm.dll"), [])?;
    for mult in ["3x", "4x", "5x", "6x"] {
        let game = Map::from([("frame_generation".into(), mult.into())]);
        let (output, _) = scoped_env(
            root,
            &load_for_result,
            &Map::new(),
            &game,
            &Map::new(),
            &host,
        )?;
        assert!(!output.contains_key("VELO_MFG_UNLOCKER"));
    }
    Ok(())
}

#[test]
fn menu_mfg_uses_last_nonempty_exact_key_for_selected_title() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let folder = root.join("data/ABCDEF12");
    fs::create_dir_all(&folder)?;
    fs::create_dir_all(root.join("data/00000001"))?;
    fs::write(root.join("data/00000001/menu_style.ini"), "mfg_unlocker=0")?;
    fs::write(
        root.join("MicrosoftGame.config"),
        "<TitleId>abcdef12</TitleId>",
    )?;
    assert_eq!(menu_mfg(root), None);
    for (contents, expected) in [
        ("MFG_UNLOCKER=0", None),
        ("#mfg_unlocker=1", None),
        ("mfg_unlocker=on", None),
        ("mfg_unlocker=1 # comment", None),
        ("mfg_unlocker=1\nmfg_unlocker=invalid", None),
        (
            "\u{feff}  mfg_unlocker = 0 \r\nMfg_unlocker = 1",
            Some(false),
        ),
        (
            "mfg_unlocker=0\nmfg_unlocker = 1 \nmfg_unlocker= ",
            Some(true),
        ),
    ] {
        fs::write(folder.join("menu_style.ini"), contents)?;
        assert_eq!(menu_mfg(root), expected, "{contents}");
    }
    Ok(())
}

#[test]
fn menu_mfg_controls_auto_and_effective_request() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let load_result = legacy::load()?;
    let menu = root.join("data/1234ABCD/menu_style.ini");
    fs::create_dir_all(menu.parent().unwrap())?;
    let library = root.join("bin/mfg/winmm.dll");
    fs::create_dir_all(library.parent().unwrap())?;
    let sdk = root.join("bin/streamline");
    fs::create_dir_all(&sdk)?;
    for name in [
        "sl.interposer.dll",
        "sl.common.dll",
        "sl.dlss_g.dll",
        "sl.reflex.dll",
        "sl.pcl.dll",
    ] {
        fs::write(sdk.join(name), [])?;
    }
    let lookup_key = "VELO_MFG_UNLOCKER";
    for installed in [false, true] {
        if installed {
            fs::write(&library, [])?;
        }
        for (setting, chosen_mode, shell, ini, emitted, requested) in [
            ("0", "auto", None, None, None, false),
            ("1", "auto", None, None, None, installed),
            ("1", "off", Some("1"), None, Some("0"), false),
            ("0", "on", Some("0"), None, Some("1"), true),
            ("1", "auto", Some("0"), None, Some("0"), false),
            ("0", "auto", Some("1"), None, Some("1"), true),
            ("1", "auto", Some("1"), Some("0"), Some("0"), false),
            ("0", "auto", Some("0"), Some("1"), Some("1"), true),
            ("1", "auto", Some("0"), Some(""), None, installed),
        ] {
            fs::write(&menu, format!("mfg_unlocker = {setting}"))?;
            let option = Map::from([("mfg_unlocker".into(), chosen_mode.into())]);
            let layer = |contents: Option<&str>| {
                contents
                    .map(|this_text| Map::from([(lookup_key.into(), this_text.into())]))
                    .unwrap_or_default()
            };
            for (gpu, generator) in [
                ("2060", "default"),
                ("3080", "default"),
                ("4090", "skodar"),
                ("5090", "skodar"),
            ] {
                let mut host = Host {
                    inherited: layer(shell),
                    ..Host::default()
                };
                host.gpu.gpu = Some(format!("NVIDIA GeForce RTX {gpu}"));
                let game = Map::from([
                    ("frame_generation".into(), "4x".into()),
                    ("frame_generator".into(), generator.into()),
                ]);
                let (output, _) =
                    scoped_env(root, &load_result, &option, &game, &layer(ini), &host)?;
                assert_eq!(
                    output.get(lookup_key).map(String::as_str),
                    emitted,
                    "{gpu} {setting} {chosen_mode} {installed}"
                );
                if generator == "default" {
                    assert_eq!(
                        output
                            .get("VELO_FRAME_GENERATOR")
                            .is_some_and(|value| value == "mvfg"),
                        !requested
                    );
                } else {
                    assert_eq!(
                        output
                            .get("VELO_FG_BACKEND")
                            .is_some_and(|value| value == "native"),
                        requested
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn v070_quick_wins_env_exports() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let load_for_result = legacy::load_for(legacy::V06)?;

    // rt_gi_ultra defaults off (unset), exports VELO_RT_GI_ULTRA=1 when on, and env.ini wins.
    let (default_out, _) = scoped_env(
        folder.path(),
        &load_for_result,
        &Map::new(),
        &Map::new(),
        &Map::new(),
        &Host::default(),
    )?;
    assert!(!default_out.contains_key("VELO_RT_GI_ULTRA"));
    assert!(!default_out.contains_key("VELO_DS_SPEAKER"));
    assert!(!default_out.contains_key("VELO_DS_SPEAKER_GAIN_DB"));
    assert!(!default_out.contains_key("VELO_DS_POLICE_RADIO"));

    let option = Map::from([
        ("rt_gi_ultra".into(), "on".into()),
        ("ds_speaker".into(), "off".into()),
        ("ds_speaker_gain".into(), "-6".into()),
        ("ds_police_radio".into(), "off".into()),
        ("view_distance".into(), "1.50".into()),
        ("vignette".into(), "off".into()),
        ("depth_of_field".into(), "off".into()),
    ]);
    let (output, _) = scoped_env(
        folder.path(),
        &load_for_result,
        &option,
        &Map::new(),
        &Map::new(),
        &Host::default(),
    )?;
    assert_eq!(
        output.get("VELO_RT_GI_ULTRA").map(String::as_str),
        Some("1")
    );
    assert_eq!(output.get("VELO_DS_SPEAKER").map(String::as_str), Some("0"));
    assert_eq!(
        output.get("VELO_DS_SPEAKER_GAIN_DB").map(String::as_str),
        Some("-6")
    );
    assert_eq!(
        output.get("VELO_DS_POLICE_RADIO").map(String::as_str),
        Some("0")
    );
    assert_eq!(
        output.get("VELO_LOD_SCALE_DEFAULT").map(String::as_str),
        Some("1.50")
    );
    assert_eq!(output.get("VELO_VIGNETTE").map(String::as_str), Some("0"));
    assert_eq!(
        output.get("VELO_HDR_VIGNETTE").map(String::as_str),
        Some("0")
    );
    assert_eq!(output.get("VELO_DOF").map(String::as_str), Some("0"));

    // env.ini override clears VELO_RT_GI_ULTRA even when rt_gi_ultra=on
    let environment_clear = Map::from([("VELO_RT_GI_ULTRA".into(), String::new())]);
    let (cleared, _) = scoped_env(
        folder.path(),
        &load_for_result,
        &option,
        &Map::new(),
        &environment_clear,
        &Host::default(),
    )?;
    assert!(!cleared.contains_key("VELO_RT_GI_ULTRA"));

    let opt_resource = Map::from([("resolution".into(), "3840x1600".into())]);
    let (resource_out, _) = scoped_env(
        folder.path(),
        &load_for_result,
        &opt_resource,
        &Map::new(),
        &Map::new(),
        &Host::default(),
    )?;
    assert_eq!(
        resource_out.get("VELO_RESOLUTION").map(String::as_str),
        Some("3840x1600")
    );
    Ok(())
}

#[test]
fn dlss5_neural_rendering_is_strictly_opt_in_and_exports_expected_env() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let load_for_result = legacy::load_for(legacy::V06)?;

    let (off_out, _) = scoped_env(
        folder.path(),
        &load_for_result,
        &Map::new(),
        &Map::new(),
        &Map::new(),
        &Host::default(),
    )?;
    for lookup_key in [
        "VELO_DLSS_NR",
        "VELO_DLSS_NR_BUILD",
        "VELO_DLSS_NR_INTENSITY",
        "VELO_DLSS_NR_STRUCTURE",
        "VELO_DLSS_NR_TONE",
        "VELO_DLSS_NR_SKIN",
        "VELO_DLSS_NR_MODEL",
        "VELO_DLSS_NR_PRESET",
        "VELO_DLSS_NR_AUTOMASK",
        "VELO_DLSS_NR_PATH",
    ] {
        assert!(
            !off_out.contains_key(lookup_key),
            "unexpected {lookup_key} when dlss_nr=off"
        );
    }

    let option = Map::from([
        ("dlss_nr".into(), "on".into()),
        ("dlss_nr_build".into(), "fp16".into()),
        ("dlss_nr_intensity".into(), "0.25".into()),
        ("dlss_nr_structure".into(), "0.5".into()),
        ("dlss_nr_tone".into(), "0.3".into()),
        ("dlss_nr_skin".into(), "0.4".into()),
        ("dlss_nr_model".into(), "b".into()),
        ("dlss_nr_network".into(), "a".into()),
        ("dlss_nr_automask".into(), "off".into()),
    ]);
    let (on_out, _) = scoped_env(
        folder.path(),
        &load_for_result,
        &option,
        &Map::new(),
        &Map::new(),
        &Host::default(),
    )?;
    assert_eq!(on_out.get("VELO_DLSS_NR").map(String::as_str), Some("1"));
    assert_eq!(
        on_out.get("VELO_DLSS_NR_BUILD").map(String::as_str),
        Some("fp16")
    );
    assert_eq!(
        on_out.get("VELO_DLSS_NR_INTENSITY").map(String::as_str),
        Some("0.25")
    );
    assert_eq!(
        on_out.get("VELO_DLSS_NR_STRUCTURE").map(String::as_str),
        Some("0.5")
    );
    assert_eq!(
        on_out.get("VELO_DLSS_NR_TONE").map(String::as_str),
        Some("0.3")
    );
    assert_eq!(
        on_out.get("VELO_DLSS_NR_SKIN").map(String::as_str),
        Some("0.4")
    );
    assert_eq!(
        on_out.get("VELO_DLSS_NR_MODEL").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        on_out.get("VELO_DLSS_NR_PRESET").map(String::as_str),
        Some("a")
    );
    assert_eq!(
        on_out.get("VELO_DLSS_NR_AUTOMASK").map(String::as_str),
        Some("0")
    );
    assert!(!on_out.contains_key("VELO_DLSS_NR_PATH"));

    let mut percentages = option.clone();
    for (lookup_key, input, expected) in [
        ("dlss_nr_intensity", "5", "0.05"),
        ("dlss_nr_structure", "50", "0.5"),
        ("dlss_nr_tone", "75", "0.75"),
        ("dlss_nr_skin", "100", "1"),
        ("ds_haptics_gain", "-6", "-6"),
        ("ds_trigger_strength", "50", "50"),
        ("ds_lightbar", "false", "off"),
        ("ds_trigger_rumble", "false", "0"),
    ] {
        percentages.insert(lookup_key.into(), input.into());
        let (projected, _) = scoped_env(
            folder.path(),
            &load_for_result,
            &percentages,
            &Map::new(),
            &Map::new(),
            &Host::default(),
        )?;
        let environment = if lookup_key == "ds_haptics_gain" {
            "VELO_HAPTICS_GAIN_DB".into()
        } else {
            format!("VELO_{}", lookup_key.to_uppercase())
        };
        assert_eq!(projected[&environment], expected);
    }

    let fp16_folder = folder.path().join("bin/dlssnr/fp16");
    fs::create_dir_all(&fp16_folder)?;
    fs::write(fp16_folder.join("nvngx_dlssnr.dll"), b"stub")?;
    let (with_library, _) = scoped_env(
        folder.path(),
        &load_for_result,
        &option,
        &Map::new(),
        &Map::new(),
        &Host::default(),
    )?;
    assert_eq!(
        with_library.get("VELO_DLSS_NR_PATH").map(Path::new),
        Some(fp16_folder.as_path())
    );

    let environment_clear = Map::from([("VELO_DLSS_NR".into(), String::new())]);
    let (cleared, _) = scoped_env(
        folder.path(),
        &load_for_result,
        &option,
        &Map::new(),
        &environment_clear,
        &Host::default(),
    )?;
    assert!(!cleared.contains_key("VELO_DLSS_NR"));
    Ok(())
}

#[test]
fn hdr_max_nits_zero_or_auto_is_omitted_from_frontier_env() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let load_result = legacy::load()?;
    for peak in ["0", "auto", "display", ""] {
        let option = Map::from([
            ("hdr".into(), "on".into()),
            ("hdr_tonemap".into(), "vanilla".into()),
            ("hdr_max_nits".into(), peak.into()),
            ("hdr_paper_white".into(), "203".into()),
        ]);
        let (output, _) = scoped_env(
            folder.path(),
            &load_result,
            &option,
            &Map::new(),
            &Map::new(),
            &Host::default(),
        )?;
        assert!(!output.contains_key("VELO_HDR_MAX_NITS"), "peak={peak:?}");
        assert!(!output.contains_key("VELO_HDR_PEAK_NITS"), "peak={peak:?}");
        // v0.6 signed launch-plan maps unknown/vanilla tonemap to equivalent "game" (0.0).
        assert_eq!(
            output.get("VELO_HDR_TONEMAP").map(String::as_str),
            Some("game")
        );
        assert_eq!(
            output.get("VELO_HDR_PAPER_WHITE").map(String::as_str),
            Some("203")
        );
    }
    // Also verify v06::options directly never emits VELO_HDR_MAX_NITS=0.
    let mut raw_out = Map::new();
    let raw_opt = Map::from([
        ("hdr".into(), "on".into()),
        ("hdr_auto".into(), "on".into()),
        ("hdr_tonemap".into(), "vanilla".into()),
        ("hdr_max_nits".into(), "0".into()),
        ("hdr_paper_white".into(), "203".into()),
    ]);
    super::options(&raw_opt, &mut raw_out, &Mfg::default());
    assert!(!raw_out.contains_key("VELO_HDR_MAX_NITS"));
    assert!(!raw_out.contains_key("VELO_HDR_PEAK_NITS"));
    assert_eq!(
        raw_out.get("VELO_HDR_TONEMAP").map(String::as_str),
        Some("vanilla")
    );
    assert_eq!(
        raw_out.get("VELO_HDR_PAPER_WHITE").map(String::as_str),
        Some("203")
    );

    let opt_pin = Map::from([
        ("hdr".into(), "on".into()),
        ("hdr_max_nits".into(), "1000".into()),
    ]);
    let (output, _) = scoped_env(
        folder.path(),
        &load_result,
        &opt_pin,
        &Map::new(),
        &Map::new(),
        &Host::default(),
    )?;
    assert_eq!(
        output.get("VELO_HDR_MAX_NITS").map(String::as_str),
        Some("1000")
    );
    Ok(())
}

#[test]
fn installed_mfg_unlocker_resolves_legacy_rtx_streamline() -> Result<()> {
    let load_for_result = legacy::load_for(legacy::V06)?;
    let environment = Map::new();
    let option = Map::from([
        ("streamline".into(), "on".into()),
        ("mfg_unlocker".into(), "auto".into()),
    ]);
    for (model, vram_mib) in [("2080", 8192), ("3080", 10240)] {
        let host = Host {
            gpu: discover::Hardware {
                gpu: Some(format!("GeForce RTX {model}")),
                vendor: Some(0x10de),
                hags_enabled: Some(true),
                dedicated_mib: Some(vram_mib),
                ..Default::default()
            },
            ..Default::default()
        };
        for name in ["winmm.dll", "MFGUnlocker.dll"] {
            let tempdir_result = tempfile::tempdir()?;
            let root = tempdir_result.path();
            let picked = root.join(name);
            fs::write(&picked, crate::mods::pe::synthetic_pe(0x8664, true, b""))?;
            crate::mfg_unlocker::install_mfg_unlocker(root, &picked)?;
            for factor in ["2x", "3x"] {
                let game = Map::from([
                    ("frame_generator".into(), "dlss".into()),
                    ("reflex".into(), "on".into()),
                    ("frame_generation".into(), factor.into()),
                ]);
                let (conflicts, notice) = preview(
                    root,
                    &load_for_result,
                    &option,
                    &game,
                    &environment,
                    &host.gpu,
                )?;
                assert!(conflicts.blockers.is_empty(), "{:?}", conflicts.blockers);
                assert!(
                    !conflicts
                        .findings
                        .iter()
                        .any(|finding| finding == "fg.unlock")
                );
                assert!(notice.is_none());
                let (output, _) =
                    scoped_env(root, &load_for_result, &option, &game, &environment, &host)?;
                assert_eq!(output["VELO_MFG_UNLOCKER"], "1");
                assert_eq!(output["VELO_FG_BACKEND"], "streamline");
            }
        }
    }
    Ok(())
}
